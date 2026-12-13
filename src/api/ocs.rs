use actix_web::{HttpRequest, HttpResponse, web};

use crate::auth::extractor::authenticate_dav;
use crate::config::AppConfig;
use crate::error::AppError;

/// Render an OCS envelope (`<ocs><meta>...</meta><data>...</data></ocs>`).
fn ocs_response(status: &str, status_code: u16, message: &str, data_xml: &str) -> HttpResponse {
    let body = format!(
        "<?xml version=\"1.0\"?>\n<ocs>\n \
         <meta>\n  \
          <status>{status}</status>\n  \
          <statuscode>{status_code}</statuscode>\n  \
          <message>{message}</message>\n \
         </meta>\n \
         <data>\n{data_xml}\n \
         </data>\n\
        </ocs>\n"
    );
    HttpResponse::Ok()
        .content_type("application/xml; charset=utf-8")
        .insert_header(("OCS-ApiRequest", "true"))
        .body(body)
}

/// `GET /ocs/v1.php/cloud/capabilities` and `/ocs/v2.php/cloud/capabilities`
///
/// Advertises the server capabilities Nextcloud clients use to decide how
/// to sync (chunked uploads enabled, WebDAV root, no locking).
pub async fn capabilities(
    _req: HttpRequest,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    let unlimited = config.auth.default_quota_gb == 0;
    let url = config.server.external_url.clone();
    let data = format!(
        "  <capabilities>\n   \
         <core>\n    \
          <pollinterval>60</pollinterval>\n    \
          <webdav-root>remote.php/dav</webdav-root>\n    \
          <server><version>30.0.0.1</version><product name=\"my-jcloud\" version=\"30.0.0.1\" url=\"{url}\" /></server>\n   \
         </core>\n   \
         <files>\n    \
          <bigfilechunking>true</bigfilechunking>\n    \
          <unlimited_quota>{unlimited}</unlimited_quota>\n    \
          <undelete>true</undelete>\n   \
         </files>\n   \
         <passwords>\n    \
          <recovery_methods>email</recovery_methods>\n   \
         </passwords>\n  \
         </capabilities>"
    );
    ocs_response("ok", 200, "OK", &data)
}

/// `GET /ocs/v2.php/cloud/user`
///
/// Returns the authenticated user's identity and quota usage.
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
    let data = format!(
        "  <data>\n   \
         <id>{id}</id>\n   \
         <displayName>{display}</displayName>\n   \
         <quota>\n    \
          <used>{used}</used>\n    \
          <total>{total}</total>\n    \
          <free>{free}</free>\n    \
          <relative>0</relative>\n   \
         </quota>\n   \
         <email>{email}</email>\n  \
         </data>",
        id = user.username,
        display = xml_escape(&user.display_name),
        used = user.used_bytes,
        total = user.quota_bytes,
        free = free,
        email = xml_escape(&user.email),
    );
    Ok(ocs_response("ok", 200, "OK", &data))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}