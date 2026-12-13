use futures_util::future::BoxFuture;

use actix_web::FromRequest;
use actix_web::{HttpRequest, web};

use crate::auth::users;
use crate::config::AppConfig;
use crate::error::AppError;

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
                .into_iter()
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

/// Authenticate a WebDAV request.
///
/// Primary path: HTTP Basic auth (`username:app_password`) verified against
/// the `app_passwords` table (Nextcloud clients). Fallback (when
/// `proxy_mode` is enabled): `Remote-User` reverse-proxy headers, useful
/// for admins and local testing.
pub async fn authenticate_dav(
    headers: &actix_web::http::header::HeaderMap,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
) -> Result<users::UserRow, AppError> {
    if let Some(value) = headers
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
    {
        if let Some(rest) = value.strip_prefix("Basic ") {
            use base64::Engine;
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(rest)
                .map_err(|e| {
                    AppError::Unauthorized(format!("invalid basic auth encoding: {e}"))
                })?;
            let credential = String::from_utf8(decoded).map_err(|_| {
                AppError::Unauthorized("invalid basic auth credentials".to_string())
            })?;
            let mut parts = credential.splitn(2, ':');
            let username = parts.next().unwrap_or_default().to_string();
            let password = parts.next().unwrap_or_default();

            let user_id =
                crate::auth::app_passwords::verify_basic_auth(pool, &username, password)
                    .await?;
            let user = users::get_user_by_id(pool, &user_id)
                .await?
                .ok_or_else(|| AppError::Unauthorized("user not found".to_string()))?;
            return Ok(user);
        }
    }

    if config.auth.proxy_mode {
        let remote_user = header(headers, "Remote-User");
        let remote_email = header(headers, "Remote-Email");
        let remote_groups: Vec<String> = headers
            .get_all("Remote-Groups")
            .into_iter()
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