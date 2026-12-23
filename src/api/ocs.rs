//! OCS v2 controllers (server capabilities and friends), gated on the
//! `OCS-APIRequest: true` header the way real Nextcloud gates them.
use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::auth::extractor::authenticate_dav;
use crate::config::AppConfig;
use crate::error::AppError;

/// Whether the request asked for the JSON OCS format (`?format=json`).
///
/// The desktop client's `JsonApiJob` always appends `format=json` and
/// parses the body as JSON; the Android app does the same for capabilities.
fn wants_json(req: &HttpRequest) -> bool {
    req.uri()
        .query()
        .unwrap_or_default()
        .split('&')
        .any(|pair| {
            pair.split_once('=').is_some_and(|(k, v)| {
                k.eq_ignore_ascii_case("format") && v.eq_ignore_ascii_case("json")
            })
        })
}

/// Real Nextcloud gates every OCS controller on the `OCS-APIRequest: true`
/// request header and answers 412 Precondition Failed otherwise (browsers
/// hitting the endpoints directly with curl-style GETs are rejected; both
/// official clients always send it).
fn ocs_api_request_satisfied(req: &HttpRequest) -> bool {
    req.headers()
        .get("OCS-APIRequest")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

/// Compare a client-supplied entity-tag list (`If-None-Match`, possibly
/// `W/`-prefixed and comma-separated) against the current ETag. Weak
/// prefixes and surrounding quotes are ignored — our ETags are weak by
/// construction.
fn etag_list_matches(requested: &str, current: &str) -> bool {
    requested.split(',').any(|token| {
        token
            .trim()
            .trim_start_matches("W/")
            .trim_matches('"')
            .trim()
            .eq_ignore_ascii_case(current.trim_matches('"'))
    })
}

/// Render an OCS envelope (`<ocs><meta>...</meta><data>...</data></ocs>`) in
/// either XML or JSON wire format.
///
/// v1 requests (`/ocs/v1.php/*`) carry `<statuscode>100</statuscode>` — the
/// legacy numeric code the Nextcloud desktop client expects before it will
/// apply the returned capabilities. v2 requests carry the HTTP-equivalent
/// `200`. `?format=json` renders `{"ocs":{"meta":{...},"data":{...}}}`.
///
/// When `with_etag` is set, the response carries an `ETag` derived from the
/// rendered body and a matching `If-None-Match` request answers 304 — the
/// capabilities document changes only with configuration, so clients can
/// cache it aggressively.
fn ocs_response(
    req: &HttpRequest,
    data_xml: &str,
    data_json: &Value,
    with_etag: bool,
) -> HttpResponse {
    if !ocs_api_request_satisfied(req) {
        return AppError::PreconditionFailed(
            "OCS-APIRequest header must be set to true".to_string(),
        )
        .error_response();
    }

    let status_code = if req.uri().path().starts_with("/ocs/v1.php") {
        100
    } else {
        200
    };

    if wants_json(req) {
        let body = json!({
            "ocs": {
                "meta": {
                    "status": "ok",
                    "statuscode": status_code,
                    "message": "OK",
                },
                "data": data_json,
            }
        });
        let rendered = body.to_string();
        ocs_reply(req, "application/json; charset=utf-8", rendered, with_etag)
    } else {
        let xml = format!(
            "<?xml version=\"1.0\"?>\n<ocs>\n \
             <meta>\n  \
              <status>ok</status>\n  \
              <statuscode>{status_code}</statuscode>\n  \
              <message>OK</message>\n \
             </meta>\n \
             <data>\n{data_xml}\n \
             </data>\n\
            </ocs>\n"
        );
        ocs_reply(req, "application/xml; charset=utf-8", xml, with_etag)
    }
}

/// Final OCS response construction: optional ETag/304 handling. Real
/// Nextcloud sends no `OCS-ApiRequest` response header (clients signal the
/// requirement on the request side only), so none is emitted here.
fn ocs_reply(req: &HttpRequest, content_type: &str, body: String, with_etag: bool) -> HttpResponse {
    let etag = format!("\"{}\"", hex::encode(&Sha256::digest(body.as_bytes())[..8]));

    if with_etag {
        if let Some(inm) = req
            .headers()
            .get("If-None-Match")
            .and_then(|v| v.to_str().ok())
            && etag_list_matches(inm, &etag)
        {
            return HttpResponse::NotModified()
                .content_type(content_type)
                .insert_header(("ETag", etag))
                .finish();
        }
        return HttpResponse::Ok()
            .content_type(content_type)
            .insert_header(("ETag", etag))
            .body(body);
    }

    HttpResponse::Ok().content_type(content_type).body(body)
}

/// `GET /ocs/v1.php/cloud/capabilities` and `/ocs/v2.php/cloud/capabilities`
///
/// Advertises the server capabilities Nextcloud clients use to decide how
/// to sync: chunked uploads (`dav.chunking`), WebDAV root, no locking, and
/// honest trashbin state. Responses are ETagged; a cached `If-None-Match`
/// that still matches answers 304.
///
/// The payload depends only on immutable configuration, so it is rendered
/// once and memoized (the desktop client re-fetches capabilities on every
/// sync start and poll cycle).
fn capabilities_payload(config: &AppConfig) -> &'static (String, Value) {
    static PAYLOAD: std::sync::OnceLock<(String, Value)> = std::sync::OnceLock::new();
    PAYLOAD.get_or_init(|| {
        let unlimited = config.auth.default_quota_gb == 0;
        let url = config.server.external_url.clone();
        let version = config.server.version.clone();
        let data_xml = format!(
            "<capabilities>\n \
             <core>\n  \
              <pollinterval>60</pollinterval>\n  \
              <webdav-root>remote.php/dav</webdav-root>\n  \
              <server><version>{version}</version><product name=\"my-jcloud\" version=\"{version}\" url=\"{url}\" /></server>\n \
             </core>\n \
             <files>\n  \
              <bigfilechunking>true</bigfilechunking>\n  \
              <unlimited_quota>{unlimited}</unlimited_quota>\n  \
              <undelete>true</undelete>\n \
             </files>\n \
             <dav>\n  \
              <chunking>1.0</chunking>\n \
             </dav>\n \
             <passwords>\n  \
              <recovery_methods>email</recovery_methods>\n \
             </passwords>\n\
            </capabilities>",
        );
        let data_json = json!({
            "capabilities": {
                "core": {
                    "pollinterval": 60,
                    "webdav-root": "remote.php/dav",
                    "server": {
                        "version": version,
                        "product": {
                            "name": "my-jcloud",
                            "version": version,
                            "url": url,
                        },
                    },
                },
                "files": {
                    "bigfilechunking": true,
                    "unlimited_quota": unlimited,
                    "undelete": true,
                },
                "dav": { "chunking": "1.0" },
                "passwords": { "recovery_methods": ["email"] },
            }
        });
        (data_xml, data_json)
    })
}

/// `GET /ocs/v1.php/cloud/capabilities` and `/ocs/v2.php/cloud/capabilities`
///
/// Reports server capabilities (version, dav, webdav, files sharing, …) in
/// both OCS XML and JSON forms; desktop clients use it for feature gates.
pub async fn capabilities(req: HttpRequest, config: web::Data<AppConfig>) -> HttpResponse {
    let (data_xml, data_json) = capabilities_payload(&config);
    ocs_response(&req, data_xml, data_json, true)
}

/// `GET /ocs/v1.php/cloud/user` and `/ocs/v2.php/cloud/user`
///
/// Returns the authenticated user's identity and quota usage. Emits both
/// `displayname` and `display-name`: the desktop client reads the
/// hyphenated key (`userinfo.cpp`), the Android app reads the camelCase one.
pub async fn ocs_user(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> Result<HttpResponse, AppError> {
    let user = authenticate_dav(req.headers(), pool.get_ref(), &config).await?;
    let free = if user.quota_bytes < 0 {
        -1
    } else {
        (user.quota_bytes - user.used_bytes).max(0)
    };
    let display = xml_escape(&user.display_name);
    let data_xml = format!(
        "<id>{id}</id>\n \
         <displayname>{display}</displayname>\n \
         <display-name>{display}</display-name>\n \
         <quota>\n  \
          <used>{used}</used>\n  \
          <total>{total}</total>\n  \
          <free>{free}</free>\n  \
          <relative>0</relative>\n \
         </quota>\n \
         <email>{email}</email>",
        id = user.username,
        used = user.used_bytes,
        total = user.quota_bytes,
        free = free,
        email = xml_escape(&user.email),
    );
    let data_json = json!({
        "id": user.username,
        "displayname": user.display_name,
        "display-name": user.display_name,
        "quota": {
            "used": user.used_bytes,
            "total": user.quota_bytes,
            "free": free,
            "relative": 0,
        },
        "email": user.email,
    });
    Ok(ocs_response(&req, &data_xml, &data_json, true))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
