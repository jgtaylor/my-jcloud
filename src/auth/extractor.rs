//! Request extractor for browser/admin-UI identity: reads the
//! `Remote-User`/`Remote-Email`/`Remote-Groups` headers injected by the
//! reverse proxy and resolves (or auto-provisions) the user.
use futures_util::future::BoxFuture;

use actix_web::{FromRequest, HttpRequest, web};

use crate::{auth::users, config::AppConfig, error::AppError, telemetry};

/// Extractor for browser/admin-UI identity (Caddy + Authelia header auth).
///
/// Reads `Remote-User`, `Remote-Email`, and `Remote-Groups` headers injected
/// by the reverse proxy, resolves (or auto-provisions) the corresponding
/// user, and rejects non-`active` accounts. Requires `web::Data<SqlitePool>`
/// and `web::Data<AppConfig>` to be registered on the app.
pub struct AuthenticatedUser(pub users::UserRow);

impl std::ops::Deref for AuthenticatedUser {
    type Target = users::UserRow;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl FromRequest for AuthenticatedUser {
    type Error = AppError;
    type Future = BoxFuture<'static, Result<Self, AppError>>;

    fn from_request(req: &HttpRequest, _payload: &mut actix_web::dev::Payload) -> Self::Future {
        // HttpRequest itself is !Send (holds an Rc), so extract the
        // Send-able pieces up front.
        let pool = req.app_data::<web::Data<sqlx::SqlitePool>>().cloned();
        let config = req.app_data::<web::Data<AppConfig>>().cloned();
        let headers = req.headers().clone();

        Box::pin(async move {
            let (Some(pool), Some(config)) = (pool, config) else {
                return Err(AppError::Internal(
                    "SqlitePool and AppConfig must be registered on the app".into(),
                ));
            };

            if !config.auth.proxy_mode {
                // Header auth disabled: only Basic auth (WebDAV clients)
                // is accepted in this deployment.
                return Err(AppError::Unauthorized(
                    "proxy_mode disabled; header auth unavailable".into(),
                ));
            }

            let remote_user = header(&headers, "Remote-User");
            let remote_email = header(&headers, "Remote-Email");
            let remote_groups = headers
                .get_all("Remote-Groups")
                .map(|v| v.to_str().unwrap_or_default().to_string())
                .collect::<Vec<_>>();

            let user = users::authenticate_from_headers(
                pool.get_ref(),
                config.get_ref(),
                remote_user.as_deref(),
                remote_email.as_deref(),
                &remote_groups,
            )
            .await?;

            Ok(AuthenticatedUser(user))
        })
    }
}

fn header(headers: &actix_web::http::header::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
}

/// Decode an `Authorization: Basic <credentials>` header, if present.
fn basic_credentials(
    headers: &actix_web::http::header::HeaderMap,
) -> Result<Option<(String, String)>, AppError> {
    let Some(value) = headers
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
    else {
        return Ok(None);
    };
    let Some(rest) = value.strip_prefix("Basic ") else {
        return Ok(None);
    };
    use base64::Engine;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(rest)
        .map_err(|e| AppError::Unauthorized(format!("invalid basic auth encoding: {e}")))?;
    let credential = String::from_utf8(decoded)
        .map_err(|_| AppError::Unauthorized("invalid basic auth credentials".to_string()))?;
    let mut parts = credential.splitn(2, ':');
    let username = parts.next().unwrap_or_default().to_string();
    let password = parts.next().unwrap_or_default().to_string();
    Ok(Some((username, password)))
}

/// Record a failed Basic-auth verification into the telemetry queue when the
/// app registered a [`telemetry::TelemetryHandle`] (production registers one
/// in `main.rs`; test harnesses that do not simply record nothing). Telemetry
/// must never fail the auth path itself, so a full or absent channel is
/// silently ignored.
///
/// `channel` attributes the failure to the surface that received it:
/// `"web_login"` for the UI extractor's Basic-auth fallback and
/// `"webdav_basic"` for the WebDAV extractor, so the auth-events table can
/// separate browser-side from sync-client-side failures.
fn record_basic_auth_failure(
    req: &HttpRequest,
    username: &str,
    channel: &str,
    detail: &str,
    config: &AppConfig,
) {
    let Some(handle) = req.app_data::<web::Data<telemetry::TelemetryHandle>>() else {
        return;
    };
    handle.record_auth_now(
        &telemetry::client_ip(req, config.auth.proxy_mode),
        username,
        channel,
        "failure",
        detail,
        &telemetry::user_agent(req),
    );
}

/// Resolve the identity behind a browser-UI request.
///
/// The web UI must work with or without Authelia, so channels are tried in
/// order and `None` means "show the login page":
///
/// 1. `Remote-User` reverse-proxy headers (Caddy + Authelia), when
///    `auth.proxy_mode` is enabled and the header is present.
/// 2. HTTP Basic credentials verified against `app_passwords` (curl/scripts,
///    Nextcloud app passwords).
/// 3. The local-login session cookie issued by `POST /login`
///    (`auth::sessions`).
///
/// Takes the whole request (not just its headers) so the Basic-auth
/// failure telemetry recorded below can resolve the client address and
/// User-Agent with the same trust model the access-log middleware uses.
pub async fn authenticate_ui(
    req: &HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
) -> Result<Option<users::UserRow>, AppError> {
    let headers = req.headers();
    // 1. Reverse-proxy identity (Caddy + Authelia), when enabled.
    if config.auth.proxy_mode
        && let Some(remote_user) = header(headers, "Remote-User")
    {
        let remote_email = header(headers, "Remote-Email");
        let remote_groups: Vec<String> = headers
            .get_all("Remote-Groups")
            .map(|v| v.to_str().unwrap_or_default().to_string())
            .collect();
        return Ok(Some(
            users::authenticate_from_headers(
                pool,
                config,
                Some(&remote_user),
                remote_email.as_deref(),
                &remote_groups,
            )
            .await?,
        ));
    }

    // 2. HTTP Basic (app passwords) — explicit credentials win so scripted
    //    clients are never bounced to the login page.
    if let Some((username, password)) = basic_credentials(headers)? {
        let user = crate::auth::app_passwords::verify_basic_auth(
            pool,
            &username,
            &password,
            config.auth.session_secret.trim(),
        )
        .await;
        // Telemetry (Phase 2.2): a wrong password is a failed UI auth
        // attempt. Malformed-header errors from `basic_credentials` above
        // are deliberately not recorded — they are scanner noise the
        // access-log `attack_tag` already covers.
        match user {
            Ok(user) => return Ok(Some(user)),
            Err(err) => {
                record_basic_auth_failure(req, &username, "web_login", &err.to_string(), config);
                return Err(err);
            }
        }
    }

    // 3. Local-login session cookie.
    if let Some(user) = crate::auth::sessions::user_from_request(headers, pool, config).await? {
        return Ok(Some(user));
    }

    Ok(None)
}

/// Authenticate a WebDAV request.
///
/// Primary path: HTTP Basic auth (`username:app_password`) verified against
/// the `app_passwords` table (Nextcloud clients). Fallback (when
/// `proxy_mode` is enabled): `Remote-User` reverse-proxy headers, useful
/// for admins and local testing.
///
/// Takes the whole request (not just its headers) so the Basic-auth
/// failure telemetry recorded below can resolve the client address and
/// User-Agent with the same trust model the access-log middleware uses.
pub async fn authenticate_dav(
    req: &HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
) -> Result<users::UserRow, AppError> {
    let headers = req.headers();
    if let Some(value) = headers
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        && let Some(rest) = value.strip_prefix("Basic ")
    {
        use base64::Engine;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(rest)
            .map_err(|e| AppError::Unauthorized(format!("invalid basic auth encoding: {e}")))?;
        let credential = String::from_utf8(decoded)
            .map_err(|_| AppError::Unauthorized("invalid basic auth credentials".to_string()))?;
        let mut parts = credential.splitn(2, ':');
        let username = parts.next().unwrap_or_default().to_string();
        let password = parts.next().unwrap_or_default();

        let user = crate::auth::app_passwords::verify_basic_auth(
            pool,
            &username,
            password,
            config.auth.session_secret.trim(),
        )
        .await;
        // Telemetry (Phase 2.2): a wrong app password is a failed WebDAV
        // auth attempt. Malformed-header errors above are deliberately not
        // recorded — they are scanner noise the access-log `attack_tag`
        // already covers.
        match user {
            Ok(user) => return Ok(user),
            Err(err) => {
                record_basic_auth_failure(req, &username, "webdav_basic", &err.to_string(), config);
                return Err(err);
            }
        }
    }

    if config.auth.proxy_mode {
        let remote_user = header(headers, "Remote-User");
        let remote_email = header(headers, "Remote-Email");
        let remote_groups: Vec<String> = headers
            .get_all("Remote-Groups")
            .map(|v| v.to_str().unwrap_or_default().to_string())
            .collect();
        return users::authenticate_from_headers(
            pool,
            config,
            remote_user.as_deref(),
            remote_email.as_deref(),
            &remote_groups,
        )
        .await;
    }

    Err(AppError::Unauthorized(
        "no credentials provided".to_string(),
    ))
}
