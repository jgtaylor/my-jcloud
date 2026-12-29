//! Nextcloud Login Flow v2: the client handshake (start/poll) and the
//! browser-side claim step that mints a per-device app password.
use actix_web::{HttpRequest, HttpResponse, http::StatusCode, web};
use serde::Deserialize;
use serde_json::json;

use crate::{
    auth::{app_passwords, users},
    config::AppConfig,
    error::AppError,
};

/// Login Flow v2 session TTL. The official Nextcloud server keeps the
/// handshake alive for 20 minutes ("The token will be valid for 20
/// minutes" - developer manual, Login Flow v2); match it so slow human
/// approvals never expire mid-flow.
const LOGIN_FLOW_TTL_SECS: i64 = 20 * 60;

/// `POST /index.php/login/v2` — start a Login Flow v2 handshake.
///
/// Called by Nextcloud desktop/mobile clients. Generates a short-lived
/// `poll_token` (held by the client) and a `login_token` embedded in the
/// browser login URL, then returns both to the client.
#[actix_web::post("/index.php/login/v2")]
pub async fn login_v2_start(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> Result<HttpResponse, AppError> {
    let poll_token = app_passwords::random_token(128);
    let login_token = app_passwords::random_token(128);
    let device_name = req
        .headers()
        .get("User-Agent")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "Unknown device".to_string());

    // Prune expired sessions opportunistically.
    sqlx::query("DELETE FROM login_flow_sessions WHERE expires_at < ?")
        .bind(users::now_utc())
        .execute(pool.get_ref())
        .await?;

    let now = users::now_utc();
    let expires = (chrono::Utc::now() + chrono::Duration::seconds(LOGIN_FLOW_TTL_SECS))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();

    sqlx::query(
        "INSERT INTO login_flow_sessions (poll_token, login_token, user_id, device_name, \
         generated_app_password, expires_at, created_at) \
         VALUES (?, ?, NULL, ?, NULL, ?, ?)",
    )
    .bind(&poll_token)
    .bind(&login_token)
    .bind(&device_name)
    .bind(&expires)
    .bind(&now)
    .execute(pool.get_ref())
    .await?;

    let base = config.server.external_url.trim_end_matches('/');
    Ok(HttpResponse::Ok().json(json!({
        "login": format!("{base}/index.php/login/v2/flow/{login_token}"),
        "poll": {
            "token": poll_token,
            "endpoint": format!("{base}/index.php/login/v2/poll"),
            "longpoll": { "token": poll_token },
            "poll": { "token": poll_token, "relocate": format!("{base}/index.php/login/v2/poll"), "interval": 5 },
        },
    })))
}

/// `GET /index.php/login/v2?loginToken=...` — browser approval step.
///
/// The user arrives here either through Caddy + Authelia (`Remote-User`
/// headers already injected) or, when no SSO identity is provided, through
/// the local login page: without a resolvable identity the request is
/// redirected to `/login?redirect=<this url>`, and the local-login session
/// cookie issued there approves the handshake on return. On a resolved
/// identity the session is approved, a plaintext app password is generated
/// and stored (hash persisted, plaintext held until polled once), and a
/// confirmation page is shown.
#[actix_web::get("/index.php/login/v2")]
pub async fn login_v2_browser(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    query: web::Query<LoginBrowserQuery>,
) -> Result<HttpResponse, AppError> {
    approve_login_flow(req, pool, config, query.login_token.trim()).await
}

/// Path-style browser approval step: the shape the official server
/// returns in the start response's `login` URL, which the iOS client
/// opens in its system browser.
#[actix_web::get("/index.php/login/v2/flow/{login_token}")]
pub async fn login_v2_browser_path(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    path: web::Path<String>,
) -> Result<HttpResponse, AppError> {
    approve_login_flow(req, pool, config, path.as_str().trim()).await
}

/// Shared approval logic behind both browser routes.
async fn approve_login_flow(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    login_token: &str,
) -> Result<HttpResponse, AppError> {
    if login_token.is_empty() {
        return Ok(render_page(
            StatusCode::BAD_REQUEST,
            "Missing login token",
            "This link is missing its login token. Re-initiate login from your Nextcloud client.",
        ));
    }

    let session: Option<(String, String)> = sqlx::query_as(
        "SELECT poll_token, device_name FROM login_flow_sessions WHERE login_token = ?",
    )
    .bind(login_token)
    .fetch_optional(pool.get_ref())
    .await?;

    let Some((poll_token, device_name)) = session else {
        return Ok(render_page(
            StatusCode::NOT_FOUND,
            "Session expired",
            "This login session has expired or is invalid. Re-initiate login from your Nextcloud client.",
        ));
    };

    // Identity: reverse-proxy headers (Caddy + Authelia) or a local-login
    // session cookie. Without either, bounce to the login page and come back
    // here after sign-in.
    let user = match crate::auth::extractor::authenticate_ui(&req, pool.get_ref(), &config).await {
        Ok(Some(user)) => user,
        Ok(None) => {
            let uri = req.uri().to_string();
            return Ok(HttpResponse::Found()
                .insert_header((
                    "Location",
                    format!("/login?redirect={}", crate::web::url_encode_component(&uri)),
                ))
                .finish());
        }
        Err(other) => return Err(other),
    };

    // Generate the app password once; persist hash + lookup digest + temporary
    // plaintext (consumed exactly once by the poll endpoint).
    let plain = app_passwords::generate_app_password();
    let hash = app_passwords::hash_app_password(&plain)?;
    let lookup_hash = app_passwords::lookup_digest(config.auth.session_secret.trim(), &plain);
    let ap_id = uuid::Uuid::now_v7().to_string();
    sqlx::query(
        "INSERT INTO app_passwords (id, user_id, device_name, token_hash, lookup_hash, \
         created_at) VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&ap_id)
    .bind(&user.id)
    .bind(&device_name)
    .bind(&hash)
    .bind(&lookup_hash)
    .bind(users::now_utc())
    .execute(pool.get_ref())
    .await?;

    sqlx::query(
        "UPDATE login_flow_sessions SET user_id = ?, generated_app_password = ? \
         WHERE poll_token = ?",
    )
    .bind(&user.id)
    .bind(&plain)
    .bind(&poll_token)
    .execute(pool.get_ref())
    .await?;

    tracing::info!(username = %user.username, device = %device_name, "login flow approved");

    Ok(render_page(
        StatusCode::OK,
        "Authorization complete",
        &format!(
            "Signed in as {}. You can close this window and return to your Nextcloud client.",
            user.display_name
        ),
    ))
}

/// Poll result row: the login session plus the resolved user identity.
#[derive(sqlx::FromRow)]
struct PollSession {
    poll_token: String,
    generated_app_password: Option<String>,
    username: Option<String>,
}

/// `POST /index.php/login/v2/poll` — client polling endpoint.
///
/// Returns `{"poll": ...}` while the browser approval is pending, or the
/// final `{"server", "loginName", "appPassword"}` payload once approved
/// (the session row is then deleted, exposing the plaintext password once).
#[actix_web::post("/index.php/login/v2/poll")]
pub async fn login_v2_poll(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    body: web::Bytes,
) -> Result<HttpResponse, AppError> {
    let body_str = String::from_utf8_lossy(&body);

    // Accept JSON (`{"token": "..."}`) or form-encoded (`token=...`).
    let token: Option<String> = serde_json::from_str::<serde_json::Value>(&body_str)
        .ok()
        .and_then(|v| v.get("token").and_then(|t| t.as_str()).map(str::to_string))
        .or_else(|| {
            serde_urlencoded::from_str::<PollForm>(&body_str)
                .ok()
                .map(|f| f.token)
        })
        .or_else(|| {
            req.uri()
                .query()
                .and_then(|q| serde_urlencoded::from_str::<PollForm>(q).ok())
                .map(|f| f.token)
        });

    let Some(token) = token.filter(|t| !t.is_empty()) else {
        return Err(AppError::BadRequest(
            "missing poll token in request body".to_string(),
        ));
    };

    let session: Option<PollSession> = sqlx::query_as(
        "SELECT l.poll_token, l.generated_app_password, u.username \
         FROM login_flow_sessions l \
         LEFT JOIN users u ON u.id = l.user_id \
         WHERE l.poll_token = ?",
    )
    .bind(&token)
    .fetch_optional(pool.get_ref())
    .await?;

    let Some(session) = session else {
        return Err(AppError::NotFound(
            "login session not found or expired".to_string(),
        ));
    };

    let Some(plain) = session.generated_app_password else {
        // Browser approval still pending. Real Nextcloud answers with 404 and
        // an empty body until the flow is approved; clients poll on the
        // status code. Returning 200 with a pending JSON payload makes the
        // Android app deserialise a null `server` field and raise a spurious
        // error alert, so mirror the 404 semantics here.
        return Ok(HttpResponse::NotFound().body(""));
    };

    let Some(username) = session.username else {
        return Err(AppError::Internal(
            "login session approved without a resolved user".to_string(),
        ));
    };

    // Consume the session row so the plaintext password is exposed once.
    sqlx::query("DELETE FROM login_flow_sessions WHERE poll_token = ?")
        .bind(&session.poll_token)
        .execute(pool.get_ref())
        .await?;

    tracing::info!(username = %username, "login flow completed");

    Ok(HttpResponse::Ok().json(json!({
        "server": config.server.external_url,
        "loginName": username,
        "appPassword": plain,
    })))
}

#[derive(Deserialize)]
struct PollForm {
    token: String,
}

/// Browser-side Nextcloud Login Flow v2 query: the one-time
/// `login_token` (camelCase `loginToken` also accepted) identifying the
/// pending login the desktop client started.
#[derive(Deserialize)]
pub struct LoginBrowserQuery {
    /// Nextcloud clients use `loginToken` (camelCase); `login_token` is the
    /// field name itself and also accepted.
    #[serde(alias = "loginToken", default)]
    pub login_token: String,
}

/// Render a standalone HTML page for the browser-side login-flow steps
/// (missing token, expired session, approval confirmation).
///
/// The content type is set here, once: actix's `.body(String)` sends no
/// `Content-Type` header at all, and a type-less document renders
/// unreliably in the iOS client's web view (raw markup or a blank page) —
/// the official server answers these pages as `text/html`.
fn render_page(status: StatusCode, title: &str, message: &str) -> HttpResponse {
    HttpResponse::build(status)
        .content_type("text/html; charset=utf-8")
        .body(page_html(title, message))
}

/// Render the login-flow status document.
///
/// SEC-ARCH: the approval-complete page interpolates the user display
/// name, so both fields are escaped as HTML text — a crafted name must
/// not be able to inject markup (or a script) into the page.
fn page_html(title: &str, message: &str) -> String {
    let title = crate::webdav::handlers::xml_escape(title);
    let message = crate::webdav::handlers::xml_escape(message);
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <title>my-jcloud — {title}</title></head>\
         <body style=\"font-family: sans-serif; display: grid; place-items: center; height: 100vh; margin: 0;\">\
         <div style=\"text-align: center; max-width: 32rem; padding: 2rem;\">\
         <h1 style=\"font-size: 1.5rem;\">{title}</h1>\
         <p>{message}</p>\
         <p style=\"color: #666;\">my-jcloud</p></div></body></html>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SEC-ARCH: the approval page interpolates the display name; the
    /// fields must be HTML-escaped, not passed through raw.
    #[test]
    fn page_html_escapes_title_and_message() {
        let html = page_html("Ti<tle>", "Signed in as <b>admin</b> & friends.");
        assert!(html.contains("Ti&lt;tle&gt;"), "title escaped: {html}");
        assert!(
            html.contains("Signed in as &lt;b&gt;admin&lt;/b&gt; &amp; friends."),
            "message escaped: {html}"
        );
        assert!(!html.contains("<b>admin</b>"), "no raw markup: {html}");
    }
}
