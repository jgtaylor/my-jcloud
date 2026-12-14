//! Trashbin: soft-deleted files (D1).
//!
//! A WebDAV `DELETE` on the files tree moves the entry here instead of
//! erasing it, matching Nextcloud: the bytes count toward the user quota
//! until the entry is restored or purged after the configured retention
//! (default 30 days, lazily purged on trashbin access — there is no
//! background job). The DAV API:
//!
//! - `PROPFIND /remote.php/dav/trashbin/<user>` — list entries.
//! - `GET    /remote.php/dav/trashbin/<user>/<id>` — download an entry.
//! - `PUT    /remote.php/dav/trashbin/<user>/<id>` — restore to its original
//!   path (409 if the path is occupied again).
//! - `DELETE /remote.php/dav/trashbin/<user>/<id>` — permanent delete
//!   (frees quota); `DELETE` on the trashbin root empties it.
use std::path::PathBuf;

use actix_web::{HttpRequest, HttpResponse, ResponseError, http::header::HeaderMap, web};
use chrono::Utc;

use crate::auth::extractor::authenticate_dav;
use crate::auth::users::{UserRow, now_utc};
use crate::config::AppConfig;
use crate::error::AppError;
use crate::webdav::storage;

/// One `trashbin` row (as listed by PROPFIND).
struct TrashRow {
    id: i64,
    original_path: String,
    is_dir: bool,
    size_bytes: i64,
    deleted_at: String,
}

async fn fetch_rows(pool: &sqlx::SqlitePool, user_id: &str) -> Result<Vec<TrashRow>, AppError> {
    let rows = sqlx::query_as::<
        _,
        (i64, String, i8, i64, String),
    >(
        "SELECT id, original_path, is_dir, size_bytes, deleted_at \
         FROM trashbin WHERE user_id = ? ORDER BY deleted_at DESC",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, original_path, is_dir, size_bytes, deleted_at)| TrashRow {
            id,
            original_path,
            is_dir: is_dir == 1,
            size_bytes,
            deleted_at,
        })
        .collect())
}

/// Absolute path of a user's trashbin root
/// (`<data>/users/<user>/trashbin` — a sibling of the files tree, provisioned
/// alongside it). Entries live at `<trashbin>/<id>` so original names and
/// paths can contain anything.
pub fn user_trashbin_root(config: &AppConfig, username: &str) -> PathBuf {
    config.server.data_dir.join("users").join(username).join("trashbin")
}

/// ISO-8601 timestamp `retention_days` in the future (for retention).
/// Stored in the same format as `deleted_at`/`now_utc()` so the
/// `expires_at <= now` comparison is a correct lexicographic sort.
fn expires_at(retention_days: u32) -> String {
    let dt = Utc::now() + chrono::Duration::days(i64::from(retention_days));
    dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Remove expired entries (retention purge). Lazy: runs on trashbin access
/// rather than on a background timer, matching the zero-daemon design.
/// Purged bytes are freed from the quota.
pub async fn purge_expired(pool: &sqlx::SqlitePool, user_id: &str) -> Result<(), AppError> {
    let expired: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT id, size_bytes, storage_path FROM trashbin WHERE user_id = ? AND expires_at <= ?",
    )
    .bind(user_id)
    .bind(now_utc())
    .fetch_all(pool)
    .await?;
    for (id, size, storage_path) in expired {
        let path = PathBuf::from(&storage_path);
        match std::fs::metadata(&path) {
            Ok(m) if m.is_dir() => {
                let _ = std::fs::remove_dir_all(&path);
            }
            _ => {
                let _ = std::fs::remove_file(&path);
            }
        }
        sqlx::query("DELETE FROM trashbin WHERE id = ?")
            .bind(id)
            .execute(pool)
            .await?;
        storage::adjust_used_bytes(pool, user_id, -size).await?;
    }
    Ok(())
}

/// Move one files-tree entry into the trashbin (D1). The entry is relocated
/// to `<trashbin>/<id>`, indexed out of `files_metadata` (ancestors' ETags
/// propagate), and its bytes keep counting toward `used_bytes` — exactly
/// Nextcloud's semantics: quota is only freed by restore-then-overwrite,
/// permanent delete, or retention purge.
pub async fn move_to_trash(
    pool: &sqlx::SqlitePool,
    user: &UserRow,
    config: &AppConfig,
    files_root: &std::path::Path,
    rel: &str,
    abs: &std::path::Path,
) -> Result<(), AppError> {
    let trash_root = user_trashbin_root(config, &user.username);
    std::fs::create_dir_all(&trash_root)?;
    purge_expired(pool, &user.id).await?;

    let size = storage::subtree_used_bytes(pool, &user.id, rel).await?;
    let is_dir = abs.is_dir();

    let now = now_utc();
    let expires = expires_at(config.retention.trashbin_retention_days);
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO trashbin (user_id, original_path, storage_path, is_dir, size_bytes, \
         deleted_at, expires_at) \
         VALUES (?, ?, '', ?, ?, ?, ?) RETURNING id",
    )
    .bind(&user.id)
    .bind(rel)
    .bind(is_dir as i8)
    .bind(size)
    .bind(&now)
    .bind(&expires)
    .fetch_one(pool)
    .await?;

    let storage_path = trash_root.join(id.to_string());
    std::fs::rename(abs, &storage_path)?;
    sqlx::query("UPDATE trashbin SET storage_path = ? WHERE id = ?")
        .bind(storage_path.to_string_lossy().to_string())
        .bind(id)
        .execute(pool)
        .await?;

    storage::remove_metadata(pool, &user.id, rel).await?;
    storage::propagate_etags(pool, &user.id, files_root, rel).await?;
    Ok(())
}

/// Permanently delete one trashbin entry, freeing its quota.
pub async fn purge_entry(
    pool: &sqlx::SqlitePool,
    user_id: &str,
    id: i64,
) -> Result<(), AppError> {
    let row: Option<(i64, String)> = sqlx::query_as(
        "SELECT size_bytes, storage_path FROM trashbin WHERE id = ? AND user_id = ?",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    let (size, storage_path) = row.ok_or_else(|| AppError::NotFound("trashbin entry not found".into()))?;
    let path = PathBuf::from(&storage_path);
    match std::fs::metadata(&path) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(&path)?,
        _ => std::fs::remove_file(&path)?,
    }
    sqlx::query("DELETE FROM trashbin WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    storage::adjust_used_bytes(pool, user_id, -size).await?;
    Ok(())
}

/// Empty the user's trashbin; frees all remaining quota.
pub async fn empty_trash(pool: &sqlx::SqlitePool, user_id: &str) -> Result<(), AppError> {
    let rows: Vec<(i64, i64, String)> =
        sqlx::query_as("SELECT id, size_bytes, storage_path FROM trashbin WHERE user_id = ?")
            .bind(user_id)
            .fetch_all(pool)
            .await?;
    for (id, size, storage_path) in rows {
        let path = PathBuf::from(&storage_path);
        match std::fs::metadata(&path) {
            Ok(m) if m.is_dir() => {
                let _ = std::fs::remove_dir_all(&path);
            }
            _ => {
                let _ = std::fs::remove_file(&path);
            }
        }
        sqlx::query("DELETE FROM trashbin WHERE id = ?")
            .bind(id)
            .execute(pool)
            .await?;
        storage::adjust_used_bytes(pool, user_id, -size).await?;
    }
    Ok(())
}

/// Restore one trashbin entry to its original path. Fails with 409 if the
/// path is occupied again. Quota is unaffected (the bytes were counted all
/// along).
pub async fn restore(
    pool: &sqlx::SqlitePool,
    user: &UserRow,
    config: &AppConfig,
    id: i64,
) -> Result<(), AppError> {
    let row: Option<(String, String, i8, i64)> = sqlx::query_as(
        "SELECT original_path, storage_path, is_dir, size_bytes FROM trashbin WHERE id = ? AND user_id = ?",
    )
    .bind(id)
    .bind(&user.id)
    .fetch_optional(pool)
    .await?;
    let (original_path, storage_path, is_dir, _size) =
        row.ok_or_else(|| AppError::NotFound("trashbin entry not found".into()))?;

    let files_root = storage::user_root(config, &user.username);
    std::fs::create_dir_all(&files_root)?;
    let dest = files_root.join(&original_path);
    if dest.exists() {
        return Err(AppError::Conflict(format!(
            "original path '{}' is occupied; delete it first",
            original_path
        )));
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(&storage_path, &dest)?;
    // Remove the now-empty trashbin entry directory.
    let entry_dir = PathBuf::from(&storage_path);
    let _ = std::fs::remove_dir(&entry_dir);

    if is_dir == 1 {
        storage::sync_tree(pool, &user.id, &files_root).await?;
    } else {
        storage::sync_entry(pool, &user.id, &files_root, &dest).await?;
    }
    sqlx::query("DELETE FROM trashbin WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Authenticate a trashbin request and verify path ownership.
async fn authorize(
    req: &HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    username: &str,
) -> Result<UserRow, AppError> {
    let headers: HeaderMap = req.headers().clone();
    let user = authenticate_dav(&headers, pool, config).await?;
    if user.username != username {
        return Err(AppError::Forbidden(format!(
            "path belongs to '{username}' but authenticated as '{}'",
            user.username
        )));
    }
    Ok(user)
}

/// `PROPFIND|DELETE /remote.php/dav/trashbin/<user>`
pub async fn trashbin_root(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    username: web::Path<String>,
) -> HttpResponse {
    let username = username.into_inner();
    let result: Result<HttpResponse, AppError> = async {
        let user = authorize(&req, pool.get_ref(), &config, &username).await?;
        let trash_root = user_trashbin_root(&config, &username);
        std::fs::create_dir_all(&trash_root)?;
        purge_expired(pool.get_ref(), &user.id).await?;

        match req.method().as_str() {
            "PROPFIND" => {
                let base = format!("/remote.php/dav/trashbin/{username}");
                let mut xml = String::from(
                    "<?xml version=\"1.0\" encoding=\"utf-8\" ?>\n<d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\">\n",
                );
                xml.push_str(&format!(
                    "<d:response><d:href>{base}/</d:href><d:propstat><d:prop>\
                     <d:resourcetype><d:collection/></d:resourcetype>\
                     <d:getcontenttype>httpd/unix-directory</d:getcontenttype>\
                     </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>\n"
                ));
                for row in fetch_rows(pool.get_ref(), &user.id).await? {
                    let name = row
                        .original_path
                        .rsplit('/')
                        .next()
                        .unwrap_or(&row.original_path)
                        .to_string();
                    let resourcetype = if row.is_dir {
                        "<d:resourcetype><d:collection/></d:resourcetype>"
                    } else {
                        "<d:resourcetype/>"
                    };
                    xml.push_str(&format!(
                        "<d:response><d:href>{base}/{}</d:href><d:propstat><d:prop>\
                         {resourcetype}\
                         <d:displayname>{name}</d:displayname>\
                         <d:getcontentlength>{size}</d:getcontentlength>\
                         <d:getlastmodified>{deleted}</d:getlastmodified>\
                         <oc:original-path>{original}</oc:original-path>\
                         </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>\n",
                        row.id,
                        name = xml_escape(&name),
                        size = row.size_bytes,
                        deleted = xml_escape(&row.deleted_at),
                        original = xml_escape(&row.original_path),
                    ));
                }
                xml.push_str("</d:multistatus>");
                Ok(HttpResponse::Ok()
                    .status(actix_web::http::StatusCode::MULTI_STATUS)
                    .content_type("application/xml; charset=utf-8")
                    .body(xml))
            }
            "DELETE" => {
                empty_trash(pool.get_ref(), &user.id).await?;
                Ok(HttpResponse::NoContent().finish())
            }
            "OPTIONS" => Ok(HttpResponse::Ok()
                .insert_header(("Allow", "PROPFIND, GET, PUT, DELETE, OPTIONS"))
                .finish()),
            other => Err(AppError::NotFound(format!(
                "method {other} not supported on the trashbin"
            ))),
        }
    }
    .await;
    match result {
        Ok(response) => response,
        Err(err) => err.error_response(),
    }
}

/// `GET|PUT|DELETE /remote.php/dav/trashbin/<user>/<entry_id>`
pub async fn trashbin_entry(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    path: web::Path<(String, String)>,
) -> HttpResponse {
    let (username, entry_str) = path.into_inner();
    let entry: i64 = match entry_str.parse() {
        Ok(id) => id,
        Err(_) => return AppError::NotFound("trashbin entry not found".into()).error_response(),
    };
    let result: Result<HttpResponse, AppError> = async {
        let user = authorize(&req, pool.get_ref(), &config, &username).await?;
        match req.method().as_str() {
            "GET" => {
                let storage_path = sqlx::query_scalar::<_, String>(
                    "SELECT storage_path FROM trashbin WHERE id = ? AND user_id = ?",
                )
                .bind(entry)
                .bind(&user.id)
                .fetch_optional(pool.get_ref())
                .await?
                .ok_or_else(|| AppError::NotFound("trashbin entry not found".into()))?;
                let path = std::path::Path::new(&storage_path);
                if std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(true) {
                    return Err(AppError::NotFound(format!(
                        "{storage_path} is a directory (use PROPFIND)"
                    )));
                }
                let meta = std::fs::metadata(path)?;
                Ok(HttpResponse::Ok()
                    .content_type(storage::mime_for(path))
                    .insert_header(("Accept-Ranges", "bytes"))
                    .insert_header(("Content-Length", meta.len()))
                    .streaming(tokio_util::io::ReaderStream::new(
                        tokio::fs::File::open(path).await?,
                    )))
            }
            "PUT" => {
                restore(pool.get_ref(), &user, &config, entry).await?;
                Ok(HttpResponse::NoContent().finish())
            }
            "DELETE" => {
                purge_entry(pool.get_ref(), &user.id, entry).await?;
                Ok(HttpResponse::NoContent().finish())
            }
            other => Err(AppError::NotFound(format!(
                "method {other} not supported on the trashbin"
            ))),
        }
    }
    .await;
    match result {
        Ok(response) => response,
        Err(err) => err.error_response(),
    }
}