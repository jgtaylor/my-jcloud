//! OCS v2 controllers (server capabilities and friends), gated on the
//! `OCS-APIRequest: true` header the way real Nextcloud gates them.
use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    auth::{extractor::authenticate_dav, users::UserRow},
    config::AppConfig,
    error::AppError,
    webdav::handlers::xml_escape,
};

/// The wire format the client asked for, negotiated exactly the way real
/// Nextcloud does (`OC\AppFramework\Http\Request::getFormat`):
///
/// 1. the `format` query parameter wins;
/// 2. otherwise the first `application/<suffix>` entry of the `Accept`
///    header (quality parameters stripped);
/// 3. `None` when the client asked for neither — the caller defaults to XML.
///
/// NextcloudKit — the networking library behind the official iOS and Android
/// apps — sends `Accept: application/json` on every OCS request and parses
/// the body as JSON unconditionally (`getUserProfile(json:)`), so this header
/// negotiation is what makes the mobile clients work. The desktop client
/// always appends `?format=json` explicitly, which rule 1 covers.
fn requested_format(req: &HttpRequest) -> Option<String> {
    if let Some(query) = req.uri().query() {
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && k.eq_ignore_ascii_case("format")
                && !v.is_empty()
            {
                return Some(v.to_ascii_lowercase());
            }
        }
    }
    let accept = req.headers().get("accept")?.to_str().ok()?;
    for token in accept.split(',') {
        let media_type = token
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if let Some(suffix) = media_type.strip_prefix("application/") {
            return Some(suffix.to_string());
        }
    }
    None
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
pub(crate) fn ocs_response(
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

    // Real Nextcloud renders JSON only when the negotiated format is `json`
    // and falls back to the XML envelope for everything else, labelling
    // unknown formats `application/octet-stream` (OCS\ApiHelper::
    // setContentType). Mirror that so header-negotiating clients get what
    // the official server would have answered.
    let format = requested_format(req).unwrap_or_else(|| "xml".to_string());

    if format == "json" {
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
        let content_type = if format == "xml" {
            "text/xml; charset=UTF-8"
        } else {
            "application/octet-stream; charset=utf-8"
        };
        ocs_reply(req, content_type, xml, with_etag)
    }
}

/// Final OCS response construction: optional ETag/304 handling. Real
/// Nextcloud sends no `OCS-ApiRequest` response header (clients signal the
/// requirement on the request side only), so none is emitted here.
///
/// O-8: the content hash is only paid for when the client actually sent
/// `If-None-Match` — an unconditional response carries no ETag, so hashing
/// one is pure waste. A matching INM still gets its 304; a non-matching one
/// a 200 with the fresh ETag so conditional caching can start.
fn ocs_reply(req: &HttpRequest, content_type: &str, body: String, with_etag: bool) -> HttpResponse {
    if with_etag
        && let Some(inm) = req
            .headers()
            .get("If-None-Match")
            .and_then(|v| v.to_str().ok())
    {
        let etag = format!("\"{}\"", hex::encode(&Sha256::digest(body.as_bytes())[..8]));
        if crate::webdav::handlers::etag_list_matches(inm, &etag) {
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
/// to sync: chunked uploads (`dav.chunking`), WebDAV root, advisory file
/// locking (`files.locking`), and honest trashbin state. Responses are
/// ETagged; a cached `If-None-Match` that still matches answers 304.
///
/// Rendered per request (cheap string formatting); the ETag/304 path in
/// `ocs_response` is what keeps re-fetches cheap.
fn capabilities_payload(config: &AppConfig) -> (String, Value) {
    let unlimited = config.auth.default_quota_gb == 0;
    let url = config.server.external_url.clone();
    let version = config.server.version.clone();
    // The OCS `data` object must carry a `version` sibling of
    // `capabilities` (string/major/minor/micro) — NextcloudKit's
    // capabilities decoder requires both, and fails with "the data
    // couldn't be read because it is missing" when `version` is absent.
    let mut parts = version.split('.');
    let num = |parts: &mut std::str::Split<'_, char>| {
        parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0)
    };
    let major = num(&mut parts);
    let minor = num(&mut parts);
    let micro = num(&mut parts);
    let version_string = format!("{major}.{minor}.{micro}");
    // Operator-controlled config values are interpolated into the XML
    // envelope as text AND as attribute values (`version="..."`,
    // `url="..."`) — escape them so a quote/ampersand in the config
    // cannot corrupt the document (S-4). The JSON arm keeps the raw
    // values (serde_json escapes for its own wire).
    let version_esc = crate::webdav::handlers::xml_escape(&version);
    let url_esc = crate::webdav::handlers::xml_escape(&url);
    let data_xml = format!(
        "<version>{version_esc}</version>\n \
             <versionstring>{version_string}</versionstring>\n \
             <edition></edition>\n \
             <vendor>my-jcloud</vendor>\n \
             <capabilities>\n \
             <core>\n  \
              <pollinterval>60</pollinterval>\n  \
              <webdav-root>remote.php/dav</webdav-root>\n  \
              <server><version>{version_esc}</version><product name=\"my-jcloud\" version=\"{version_esc}\" url=\"{url_esc}\" /></server>\n \
             </core>\n \
             <files>\n  \
              <bigfilechunking>true</bigfilechunking>\n  \
              <unlimited_quota>{unlimited}</unlimited_quota>\n  \
              <undelete>true</undelete>\n  \
              <locking>1.0</locking>\n  \
              <windows_compatible_filenames>true</windows_compatible_filenames>\n  \
              <api-feature-lock-type>true</api-feature-lock-type>\n \
             </files>\n \
             <files_sharing>\n  \
              <api_enabled>true</api_enabled>\n  \
              <group_sharing>false</group_sharing>\n  \
              <resharing>false</resharing>\n  \
              <default_permissions>31</default_permissions>\n  \
              <public>\n   \
               <enabled>true</enabled>\n   \
               <password><enforced>false</enforced></password>\n   \
               <expire_date><enabled>true</enabled><enforced>false</enforced><days>7</days></expire_date>\n  \
              </public>\n \
             </files_sharing>\n \
             <activity>\n \
              <apiv2>filters</apiv2>\n \
              <apiv2>previews</apiv2>\n \
              <apiv2>rich-strings</apiv2>\n \
             </activity>\n \
             <dav>\n  \
              <chunking>1.0</chunking>\n \
             </dav>\n \
             <passwords>\n  \
              <recovery_methods>email</recovery_methods>\n \
             </passwords>\n\
            </capabilities>",
    );
    let data_json = json!({
        "version": {
            "string": version_string,
            "major": major,
            "minor": minor,
            "micro": micro,
        },
        "versionstring": version_string,
        "edition": "",
        "vendor": "my-jcloud",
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
                // D21: advisory file locking. `files.locking` is the gate the
                // desktop client reads (`capabilities.cpp` requires >= "1.0")
                // and the one NextcloudKit decodes into `filesLockVersion`
                // (the iOS lock/unlock menu needs it non-empty). Shape and
                // values mirror the `files_lock` server app's Capability.php.
                "locking": "1.0",
                "windows_compatible_filenames": true,
                "api-feature-lock-type": true,
            },
            "files_sharing": {
                "api_enabled": true,
                "group_sharing": false,
                "resharing": false,
                "default_permissions": 31,
                "public": {
                    "enabled": true,
                    "password": {"enforced": false},
                    "expire_date": {"enabled": true, "enforced": false, "days": 7},
                },
            },
            "activity": {
                "apiv2": ["filters", "previews", "rich-strings"],
            },
            "dav": { "chunking": "1.0" },
            "passwords": { "recovery_methods": ["email"] },
        }
    });
    (data_xml, data_json)
}

/// 404 in the OCS envelope for an unknown OCS route — the shape real
/// Nextcloud answers for a disabled or uninstalled app
/// (`<status>failed</status>`, `<statuscode>404</statuscode>`), so clients
/// degrade quietly instead of logging a bare files-tree 404. Shared by the
/// `path_fallback` hygiene guard (CS5) and the unknown-app catch-all (CS4).
/// Gate-free: this is a catch-all for routes that do not exist, not a
/// controller; registered real OCS routes still gate themselves.
pub(crate) fn ocs_not_found_response(req: &HttpRequest) -> HttpResponse {
    let format = requested_format(req).unwrap_or_else(|| "xml".to_string());
    if format == "json" {
        let body = json!({
            "ocs": {
                "meta": {
                    "status": "failed",
                    "statuscode": 404,
                    "message": "Not Found",
                },
                "data": Value::Null,
            }
        })
        .to_string();
        return HttpResponse::NotFound()
            .content_type("application/json; charset=utf-8")
            .body(body);
    }
    let xml = "<?xml version=\"1.0\"?>\n<ocs>\n \
             <meta>\n  \
              <status>failed</status>\n  \
              <statuscode>404</statuscode>\n  \
              <message>Not Found</message>\n \
             </meta>\n \
             <data/>\n\
            </ocs>\n";
    HttpResponse::NotFound()
        .content_type("text/xml; charset=UTF-8")
        .body(xml)
}

/// `GET /ocs/v1.php/cloud/capabilities` and `/ocs/v2.php/cloud/capabilities`
///
/// Reports server capabilities (version, dav, webdav, files sharing, …) in
/// both OCS XML and JSON forms; desktop clients use it for feature gates.
pub async fn capabilities(req: HttpRequest, config: web::Data<AppConfig>) -> HttpResponse {
    let (data_xml, data_json) = capabilities_payload(&config);
    ocs_response(&req, &data_xml, &data_json, true)
}

/// `GET /ocs/v1.php/cloud/user` and `/ocs/v2.php/cloud/user`
///
/// Returns the authenticated user's identity and quota usage.
pub async fn ocs_user(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> Result<HttpResponse, AppError> {
    let user = authenticate_dav(&req, pool.get_ref(), &config).await?;
    Ok(render_user_profile(&req, &user))
}

/// Render the OCS user profile for one user — shared by `cloud/user` and
/// `cloud/users/{user_id}`.
///
/// Emits both `displayname` and `display-name`: the desktop client reads
/// the hyphenated key (`userinfo.cpp`), the Android app reads the
/// camelCase one. The JSON shape matches what NextcloudKit's
/// `getUserProfile(json:)` decodes — `display-name`, `id`, `email`,
/// `enabled`, `groups`, the five quota keys `free`/`used`/`total`/
/// `relative`/`quota`, and the D12 profile fields `language`, `timezone`
/// and `additional_mail` (an array of strings, matching the provisioning
/// API's UserDetails shape) — because the official mobile clients parse the
/// body as JSON no matter which wire format was negotiated.
fn render_user_profile(req: &HttpRequest, user: &UserRow) -> HttpResponse {
    let free = if user.quota_bytes < 0 {
        -1
    } else {
        (user.quota_bytes - user.used_bytes).max(0)
    };
    let relative = if user.quota_bytes > 0 {
        (user.used_bytes as f64 / user.quota_bytes as f64) * 100.0
    } else {
        0.0
    };
    let enabled = if user.status == "active" {
        "true"
    } else {
        "false"
    };
    let groups: Vec<&str> = if user.is_admin() {
        vec!["admin"]
    } else {
        vec![]
    };
    let groups_xml = if user.is_admin() {
        "<groups><element>admin</element></groups>\n"
    } else {
        ""
    };
    // D12: `language`/`timezone` are always emitted (empty when unset, like
    // the real server); `additional_mail` follows the `groups` array pattern
    // — `<element>` children, omitted entirely when empty.
    let language = user.language.clone().unwrap_or_default();
    let timezone = user.timezone.clone().unwrap_or_default();
    let additional_mail: Vec<String> = user
        .additional_mail
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    let additional_mail_xml = if additional_mail.is_empty() {
        String::new()
    } else {
        let elements: String = additional_mail
            .iter()
            .map(|addr| format!("<element>{}</element>", xml_escape(addr)))
            .collect();
        format!("<additional_mail>{elements}</additional_mail>\n ")
    };
    let display = xml_escape(&user.display_name);
    let data_xml = format!(
        "<id>{id}</id>\n \
         <displayname>{display}</displayname>\n \
         <display-name>{display}</display-name>\n \
         <enabled>{enabled}</enabled>\n \
         <language>{language}</language>\n \
         <timezone>{timezone}</timezone>\n \
         {groups_xml}\
         {additional_mail_xml}\
         <quota>\n  \
          <used>{used}</used>\n  \
          <total>{total}</total>\n  \
          <quota>{total}</quota>\n  \
          <free>{free}</free>\n  \
          <relative>{relative:.6}</relative>\n \
         </quota>\n \
         <email>{email}</email>",
        id = crate::webdav::handlers::xml_escape(&user.username),
        display = display,
        enabled = enabled,
        language = xml_escape(&language),
        timezone = xml_escape(&timezone),
        groups_xml = groups_xml,
        additional_mail_xml = additional_mail_xml,
        used = user.used_bytes,
        total = user.quota_bytes,
        free = free,
        relative = relative,
        email = xml_escape(&user.email),
    );
    let data_json = json!({
        "id": user.username,
        "displayname": user.display_name,
        "display-name": user.display_name,
        "enabled": user.status == "active",
        "groups": groups,
        "language": language,
        "timezone": timezone,
        "additional_mail": additional_mail,
        "quota": {
            "used": user.used_bytes,
            "total": user.quota_bytes,
            "quota": user.quota_bytes,
            "free": free,
            "relative": relative,
        },
        "email": user.email,
    });
    ocs_response(req, &data_xml, &data_json, true)
}

/// `GET /ocs/v1.php|v2.php/cloud/users/{user_id}`
///
/// Metadata for a specific user — the provisioning endpoint the official
/// clients call right after login to refresh the stored profile
/// (NextcloudKit `getUserMetadata`). Visibility mirrors the real server:
/// admins may read any row, everyone else only their own; unknown users
/// answer 404.
pub async fn ocs_user_by_id(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    target: web::Path<String>,
) -> Result<HttpResponse, AppError> {
    let requester = authenticate_dav(&req, pool.get_ref(), &config).await?;
    let target_username = target.into_inner();
    if !(requester.is_admin() || requester.username == target_username) {
        return Err(AppError::NotFound(format!(
            "user {target_username} not found"
        )));
    }
    let user = crate::auth::users::get_user_by_username(pool.get_ref(), &target_username)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("user {target_username} not found")))?;
    Ok(render_user_profile(&req, &user))
}
