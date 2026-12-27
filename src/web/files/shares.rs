//! Public share link management: create, dismiss the banner, revoke.
use actix_web::{HttpRequest, HttpResponse, ResponseError, web};

use crate::{
    config::AppConfig,
    error::AppError,
    web::{auth_error, ui_auth_error, wants_json, web_context},
};

use super::render_files;

/// `POST /files/share` — create a public share link for one file.
///
/// Optional `password` and `expires` (YYYY-MM-DD) fields protect the link;
/// both are enforced on `/s/{token}/download` (403 / 410).
pub async fn create_share(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<ShareForm>,
) -> HttpResponse {
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, _root)) => {
            let rel = form.file.trim_matches('/').to_string();
            let result: Result<String, AppError> = async {
                let password_hash = if form.password.trim().is_empty() {
                    None
                } else {
                    Some(crate::auth::app_passwords::hash_app_password(
                        form.password.trim(),
                    )?)
                };
                let expires_at = parse_share_expiry(&form.expires)?;
                let token = crate::auth::app_passwords::random_token(24);
                let id = uuid::Uuid::now_v7().to_string();
                // Numeric OCS share id (the official clients address shares
                // by integer id); the unique index guards against races.
                let seq: i64 =
                    sqlx::query_scalar("SELECT COALESCE(MAX(seq), 0) + 1 FROM public_shares")
                        .fetch_one(pool.get_ref())
                        .await?;
                // O-5: the existence check folds into the INSERT itself —
                // zero rows inserted means the file is not indexed, and
                // the NOT NULL `file_id` FK keeps a dangling share from
                // ever landing. Same 404 the separate check raised, one
                // round trip fewer (mirrors the OCS create path).
                let inserted = sqlx::query(
                    "INSERT INTO public_shares (id, token, user_id, file_id, password_hash, \
                     expires_at, seq, created_at) \
                     SELECT ?, ?, ?, m.file_id, ?, ?, ?, ? \
                     FROM files_metadata m WHERE m.user_id = ? AND m.rel_path = ?",
                )
                .bind(&id)
                .bind(&token)
                .bind(&user.id)
                .bind(password_hash)
                .bind(expires_at)
                .bind(seq)
                .bind(crate::auth::users::now_utc())
                .bind(&user.id)
                .bind(&rel)
                .execute(pool.get_ref())
                .await?;
                if inserted.rows_affected() == 0 {
                    return Err(AppError::NotFound(format!("'{rel}' is not indexed yet")));
                }
                Ok(token)
            }
            .await;
            match result {
                Ok(token) => {
                    if wants_json(&req) {
                        return HttpResponse::Ok().json(serde_json::json!({
                            "ok": true,
                            "token": token,
                            "url": format!("{}/s/{token}", config.server.external_url),
                        }));
                    }
                    let parent = rel
                        .rsplit_once('/')
                        .map(|(p, _)| p.to_string())
                        .unwrap_or_default();
                    render_files(&user, &parent)
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

/// `POST /files/share-dismiss` — re-render without the share banner.
pub async fn dismiss_share(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<DirOnlyForm>,
) -> HttpResponse {
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, _root)) => {
            let dir = form.dir.trim_matches('/').to_string();
            render_files(&user, &dir)
        }
        Err(err) => ui_auth_error(err, &req),
    }
}

/// Body of `POST /files/share` — the file to link, optional password and
/// optional expiry date.
#[derive(serde::Deserialize)]
pub struct ShareForm {
    #[serde(default)]
    file: String,
    /// Optional share password; stored as an Argon2id hash.
    #[serde(default)]
    password: String,
    /// Optional expiry date (YYYY-MM-DD, end of that day UTC).
    #[serde(default)]
    expires: String,
}

/// Parse an optional share expiry date (`YYYY-MM-DD`) into the same
/// RFC-3339 `Z` shape `now_utc()` produces (end of that day), so the
/// lexicographic comparison in `share_expired` stays correct.
fn parse_share_expiry(value: &str) -> Result<Option<String>, AppError> {
    if value.trim().is_empty() {
        return Ok(None);
    }
    let date = chrono::NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d").map_err(|_| {
        AppError::BadRequest(format!(
            "invalid expiry date '{value}' (expected YYYY-MM-DD)"
        ))
    })?;
    let dt = date
        .and_hms_opt(23, 59, 59)
        .ok_or_else(|| AppError::Internal("invalid expiry time".into()))?;
    Ok(Some(dt.and_utc().format("%Y-%m-%dT%H:%M:%SZ").to_string()))
}

/// Body of `POST /files/share-dismiss` — the directory whose share banner
/// should be hidden.
#[derive(serde::Deserialize)]
pub struct DirOnlyForm {
    #[serde(default)]
    dir: String,
}

/// Body of `POST /files/share-delete` — the public-link token to revoke.
#[derive(serde::Deserialize)]
pub struct ShareDeleteForm {
    token: String,
}

/// `POST /files/share-delete` — revoke one public share link (detail pane).
pub async fn delete_share(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<ShareDeleteForm>,
) -> HttpResponse {
    let token = form.token.trim().to_string();
    if token.is_empty() {
        return AppError::BadRequest("'token' is required".to_string()).error_response();
    }
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, _root)) => {
            let result: Result<bool, AppError> = async {
                let rows = sqlx::query("DELETE FROM public_shares WHERE token = ? AND user_id = ?")
                    .bind(&token)
                    .bind(&user.id)
                    .execute(pool.get_ref())
                    .await?;
                Ok(rows.rows_affected() > 0)
            }
            .await;
            match result {
                Ok(true) => HttpResponse::Ok().json(serde_json::json!({"ok": true})),
                Ok(false) => {
                    AppError::NotFound(format!("share '{token}' not found")).error_response()
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}
