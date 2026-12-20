//! Trashbin management page + JSON endpoints for the All Files sidebar.
//!
//! Web-UI counterpart of the DAV trashbin API (`remote.php/dav/trashbin`):
//! the page lists the user's soft-deleted entries as a tree (grouped by the
//! directories in each entry's original path) with per-entry restore /
//! permanent-delete actions and an "empty trash" control. All storage-level
//! work is delegated to [`crate::webdav::trashbin`]; this module only handles
//! auth, JSON contracts, and page rendering.

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use askama::Template;

use crate::auth::users::UserRow;
use crate::config::AppConfig;
use crate::error::AppError;
use crate::web::{quota_available_display, quota_over, quota_percent, render, size_display};
use crate::web::files::{auth_error, wants_json, web_context};
use crate::webdav::trashbin;

#[derive(Template)]
#[template(path = "trashbin.html")]
struct TrashbinTemplate {
    user_name: String,
    user_display: String,
    is_admin: bool,
    active_nav: String,
    used_display: String,
    quota_display: String,
    quota_percent: i64,
    /// Usage exceeds a finite quota — the sidebar bar renders red.
    over_quota: bool,
    quota_available_display: String,
    /// Retention configured for the trashbin (informational only — the lazy
    /// purge on this page's data load enforces it).
    retention_days: u32,
}

fn render_trashbin(user: &UserRow, config: &AppConfig) -> HttpResponse {
    render(TrashbinTemplate {
        user_name: user.username.clone(),
        user_display: user.display_name.clone(),
        is_admin: user.role == "admin",
        active_nav: "trash".to_string(),
        used_display: size_display(user.used_bytes),
        quota_display: size_display(user.quota_bytes),
        quota_percent: quota_percent(user.used_bytes, user.quota_bytes),
        over_quota: quota_over(user.used_bytes, user.quota_bytes),
        quota_available_display: quota_available_display(user.used_bytes, user.quota_bytes),
        retention_days: config.retention.trashbin_retention_days,
    })
}

/// Render the trashbin page with freshly-read quota numbers. The
/// restore/purge/empty handlers mutate quota and the trashbin, and the
/// pre-mutation `user` row captured at auth time would otherwise render
/// stale usage (files.rs handlers re-read after mutations; this page did
/// not). Falls back to the stale row if the re-read fails.
async fn render_trashbin_fresh(
    user: &UserRow,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
) -> HttpResponse {
    let fresh = crate::auth::users::get_user_by_id(pool, &user.id).await.ok().flatten();
    render_trashbin(fresh.as_ref().unwrap_or(user), config)
}

/// One trashbin entry as sent to the tree UI.
struct TrashEntry {
    id: i64,
    name: String,
    parent: String,
    original_path: String,
    is_dir: bool,
    size_bytes: i64,
    size_display: String,
    deleted_at: String,
    expires_at: String,
}

impl TrashEntry {
    fn from_row(
        id: i64,
        original_path: String,
        _storage_path: String,
        is_dir: i8,
        size_bytes: i64,
        deleted_at: String,
        expires_at: String,
    ) -> Self {
        let (name, parent) = match original_path.rsplit_once('/') {
            Some((parent, name)) => (name.to_string(), parent.to_string()),
            None => (original_path.clone(), String::new()),
        };
        TrashEntry {
            id,
            name,
            parent,
            original_path,
            is_dir: is_dir == 1,
            size_bytes,
            size_display: size_display(size_bytes),
            deleted_at,
            expires_at,
        }
    }
}

/// `GET /files/trash` — management page, or JSON entry list in JSON mode
/// (`Accept: application/json`, used by the page's own fetch). Expired
/// entries are purged first (the lazy retention purge Nextcloud performs on
/// trashbin access).
pub async fn trash(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, _root)) => {
            if wants_json(&req) {
                let result: Result<Vec<serde_json::Value>, AppError> = async {
                    trashbin::purge_expired(pool.get_ref(), &user.id).await?;
                    let rows: Vec<(
                        i64,
                        String,
                        String,
                        i8,
                        i64,
                        String,
                        String,
                    )> = sqlx::query_as(
                        "SELECT id, original_path, storage_path, is_dir, size_bytes, \
                         deleted_at, expires_at FROM trashbin WHERE user_id = ? \
                         ORDER BY original_path",
                    )
                    .bind(&user.id)
                    .fetch_all(pool.get_ref())
                    .await?;
                    Ok(rows
                        .into_iter()
                        .map(|(id, op, sp, is_dir, size, del, exp)| {
                            let entry = TrashEntry::from_row(
                                id, op, sp, is_dir, size, del, exp,
                            );
                            serde_json::json!({
                                "id": entry.id,
                                "name": entry.name,
                                "parent": entry.parent,
                                "original_path": entry.original_path,
                                "is_dir": entry.is_dir,
                                "size_bytes": entry.size_bytes,
                                "size_display": entry.size_display,
                                "deleted_at": entry.deleted_at,
                                "expires_at": entry.expires_at,
                            })
                        })
                        .collect())
                }
                .await;
                return match result {
                    Ok(entries) => HttpResponse::Ok().json(serde_json::json!({
                        "ok": true,
                        "entries": entries,
                        "retention_days": config.retention.trashbin_retention_days,
                    })),
                    Err(err) => err.error_response(),
                };
            }
            render_trashbin(&user, &config)
        }
        Err(err) => auth_error(err, &req),
    }
}

#[derive(serde::Deserialize)]
pub struct IdForm {
    id: i64,
}

/// `POST /files/trash/restore` — restore one entry to its original path.
/// 409 when the path is occupied again.
pub async fn restore(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<IdForm>,
) -> HttpResponse {
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, _root)) => {
            let result =
                trashbin::restore(pool.get_ref(), &user, &config, form.id).await;
            match result {
                Ok(()) => {
                    if wants_json(&req) {
                        HttpResponse::Ok().json(serde_json::json!({
                            "ok": true,
                            "id": form.id,
                        }))
                    } else {
                        render_trashbin_fresh(&user, pool.get_ref(), &config).await
                    }
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

/// `POST /files/trash/purge` — permanently delete one entry (frees quota).
pub async fn purge(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<IdForm>,
) -> HttpResponse {
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, _root)) => {
            let result =
                trashbin::purge_entry(pool.get_ref(), &user.id, form.id).await;
            match result {
                Ok(()) => {
                    if wants_json(&req) {
                        HttpResponse::Ok().json(serde_json::json!({
                            "ok": true,
                            "id": form.id,
                        }))
                    } else {
                        render_trashbin_fresh(&user, pool.get_ref(), &config).await
                    }
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

/// `POST /files/trash/empty` — empty the whole trashbin (frees all quota).
pub async fn empty(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, _root)) => {
            let result = trashbin::empty_trash(pool.get_ref(), &user.id).await;
            match result {
                Ok(()) => {
                    if wants_json(&req) {
                        HttpResponse::Ok().json(serde_json::json!({ "ok": true }))
                    } else {
                        render_trashbin_fresh(&user, pool.get_ref(), &config).await
                    }
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

