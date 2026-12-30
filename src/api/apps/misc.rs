//! OCS stubs for apps my-jcloud does not run: push-notification
//! registration answers protocol-valid empty data so official clients
//! stop logging failures instead of getting a bare 404/405 from the
//! unknown-app catch-all. (The activity feed moved to
//! `crate::api::apps::activity` — D20 made it a real endpoint.) Plus the
//! `dav/api/v1/direct` probe NextcloudKit fires before a media
//! download, which we answer with the plain WebDAV URL.

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use serde_json::json;

use crate::{
    api::ocs::ocs_response, auth::extractor::authenticate_dav, config::AppConfig, error::AppError,
};

/// `POST /ocs/v2.php/apps/dav/api/v1/direct` — NextcloudKit probes this
/// before downloading media (dogfood 2026-12-26: the unknown-app catch-all
/// answered 404). The request is form-encoded (`fileId=<id>&format=json`);
/// the response is an OCS v2 envelope whose `data.url` is the direct
/// download URL. The URL carries a signed `nc-token` query parameter: the
/// media player (VLC on iOS) fetches it with NO Authorization header, so a
/// bare WebDAV URL 401'd (V5 on-device, 2026-12-27). The token is bound to
/// this exact file and expires after `direct_token::DIRECT_TTL_SECS`.
pub async fn direct(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    body: web::Bytes,
) -> HttpResponse {
    let user = match authenticate_dav(&req, pool.get_ref(), &config).await {
        Ok(user) => user,
        Err(err) => return err.error_response(),
    };
    let body = String::from_utf8_lossy(&body);
    let file_id: Option<i64> = body
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == "fileId")
        .and_then(|(_, value)| value.trim().parse().ok());
    let Some(file_id) = file_id else {
        return AppError::BadRequest("fileId is required".to_string()).error_response();
    };
    let rel: Option<String> =
        sqlx::query_scalar("SELECT rel_path FROM files_metadata WHERE user_id = ? AND file_id = ?")
            .bind(&user.id)
            .bind(file_id)
            .fetch_optional(pool.get_ref())
            .await
            .unwrap_or(None);
    let Some(rel) = rel else {
        return AppError::NotFound(format!("no file with id {file_id}")).error_response();
    };
    let encoded: Vec<String> = rel
        .split('/')
        .map(crate::webdav::storage::percent_encode_segment)
        .collect();
    // The player fetches this URL without Authorization headers; the token
    // stands in for Basic auth on the follow-up GET (see `direct_token`).
    let token = crate::auth::direct_token::issue(
        config.auth.session_secret.trim(),
        &user.id,
        file_id,
        chrono::Utc::now().timestamp(),
    );
    let url = format!(
        "{}/remote.php/dav/files/{}/{}?nc-token={}",
        config.server.external_url,
        user.username,
        encoded.join("/"),
        token
    );
    // NCK sends `Accept: application/json` (getStandardHeaders), so the
    // OCS renderer picks JSON; the XML fallback carries <url> too.
    ocs_response(
        &req,
        &format!("<url>{url}</url>"),
        &json!({"url": url}),
        false,
    )
}

/// `POST|PUT /ocs/v2.php/apps/notifications/api/v2/push` — push
/// registration. No push backend exists, so the subscription is
/// accepted and dropped (the app keeps polling instead).
pub async fn push_register(req: HttpRequest) -> HttpResponse {
    ocs_response(&req, "", &json!({}), false)
}

/// `DELETE /ocs/v2.php/apps/notifications/api/v2/push` — push
/// unregistration. `push_register` accepted and dropped the
/// subscription, so there is nothing to remove; the answer is the 2xx
/// the client's `UnregisterAccountDeviceForNotificationsOperation`
/// requires (`delete.isSuccess()`). The route previously answered a
/// bare 405 from the method-unmatched resource (IRL Android test
/// 2026-12-29: `UNHANDLED_HTTP_CODE: 405`).
pub async fn push_unregister(req: HttpRequest) -> HttpResponse {
    ocs_response(&req, "", &json!({}), false)
}

/// `GET /ocs/v2.php/apps/notifications/api/v2/notifications` — the
/// notification list. my-jcloud has no notification backend, so the
/// answer is a protocol-valid empty list: the client's
/// `GetNotificationsRemoteOperation` parses `ocs.data` with an
/// unguarded `getAsJsonArray`, so `data` MUST be a JSON array. The
/// unknown-app catch-all used to answer 404, which the client logged
/// as a failed request on every poll cycle (IRL Android test
/// 2026-12-29: 27x per session).
pub async fn notifications_list(req: HttpRequest) -> HttpResponse {
    ocs_response(&req, "", &json!([]), false)
}

/// `GET /ocs/v2.php/apps/recommendations/api/v1/recommendations` —
/// the "Files recommendations" feed. No recommendation engine exists,
/// so the answer is a disabled, empty feed in the shape the client's
/// `RecommendationResponse` decoder expects (`enabled` +
/// `recommendations`). IRL Android test 2026-12-29: 404 x25 from the
/// unknown-app catch-all.
pub async fn recommendations_list(req: HttpRequest) -> HttpResponse {
    ocs_response(
        &req,
        "",
        &json!({"enabled": false, "recommendations": []}),
        false,
    )
}
