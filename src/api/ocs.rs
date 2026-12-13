use actix_web::{HttpRequest, HttpResponse, web};
use serde_json::{Value, json};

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
            pair.split_once('=')
                .is_some_and(|(k, v)| k.eq_ignore_ascii_case("format") && v.eq_ignore_ascii_case("json"))
        })
}

/// Render an OCS envelope (`<ocs><meta>...</meta><data>...</data></ocs>`) in
/// either XML or JSON wire format.
///
/// v1 requests (`/ocs/v1.php/*`) carry `<statuscode>100</statuscode>` — the
/// legacy numeric code the Nextcloud desktop client expects before it will
/// apply the returned capabilities. v2 requests carry the HTTP-equivalent
/// `200`. `?format=json` renders `{"ocs":{"meta":{...},"data":{...}}}`.
fn ocs_response(req: &HttpRequest, data_xml: &str, data_json: &Value) -> HttpResponse {
    let status_code = if req.uri().path().starts_with("/ocs/v1.php") {
        100
    } else {
        200
    };
    let header = ("OCS-ApiRequest", "true");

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
        HttpResponse::Ok()
            .content_type("application/json; charset=utf-8")
            .insert_header(header)
            .body(body.to_string())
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
        HttpResponse::Ok()
            .content_type("application/xml; charset=utf-8")
            .insert_header(header)
            .body(xml)
    }
}

/// `GET /ocs/v1.php/cloud/capabilities` and `/ocs/v2.php/cloud/capabilities`
///
/// Advertises the server capabilities Nextcloud clients use to decide how
/// to sync: chunked uploads (`dav.chunking`), WebDAV root, no locking, no
/// trashbin (so `files.undelete` is honestly `false`).
pub async fn capabilities(req: HttpRequest, config: web::Data<AppConfig>) -> HttpResponse {
    let unlimited = config.auth.default_quota_gb == 0;
    let url = config.server.external_url.clone();
    let data_xml = format!(
        "<capabilities>\n \
         <core>\n  \
          <pollinterval>60</pollinterval>\n  \
          <webdav-root>remote.php/dav</webdav-root>\n  \
          <server><version>30.0.0.1</version><product name=\"my-jcloud\" version=\"30.0.0.1\" url=\"{url}\" /></server>\n \
         </core>\n \
         <files>\n  \
          <bigfilechunking>true</bigfilechunking>\n  \
          <unlimited_quota>{unlimited}</unlimited_quota>\n  \
          <undelete>false</undelete>\n \
         </files>\n \
         <dav>\n  \
          <chunking>1.0</chunking>\n \
         </dav>\n \
         <passwords>\n  \
          <recovery_methods>email</recovery_methods>\n \
         </passwords>\n\
        </capabilities>"
    );
    let data_json = json!({
        "capabilities": {
            "core": {
                "pollinterval": 60,
                "webdav-root": "remote.php/dav",
                "server": {
                    "version": "30.0.0.1",
                    "product": {
                        "name": "my-jcloud",
                        "version": "30.0.0.1",
                        "url": url,
                    },
                },
            },
            "files": {
                "bigfilechunking": true,
                "unlimited_quota": unlimited,
                "undelete": false,
            },
            "dav": { "chunking": "1.0" },
            "passwords": { "recovery_methods": ["email"] },
        }
    });
    ocs_response(&req, &data_xml, &data_json)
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
    Ok(ocs_response(&req, &data_xml, &data_json))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}