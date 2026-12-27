//! Trashbin: soft-deleted files (D1).
//!
//! A WebDAV `DELETE` on the files tree moves the entry here instead of
//! erasing it, matching Nextcloud: the bytes count toward the user quota
//! until the entry is restored or purged after the configured retention
//! (default 30 days, lazily purged on trashbin access — there is no
//! background job). The DAV API:
//!
//! - `PROPFIND /remote.php/dav/trashbin/<user>` and
//!   `PROPFIND /remote.php/dav/trashbin/<user>/trash` — list entries
//!   (the `trash/` collection is the shape the iOS client asks for).
//! - `GET    /remote.php/dav/trashbin/<user>/trash/<id>` — download an
//!   entry.
//! - `PUT    /remote.php/dav/trashbin/<user>/trash/<id>` — restore to its
//!   original path (409 if the path is occupied again).
//! - `DELETE /remote.php/dav/trashbin/<user>/trash/<id>` — permanent
//!   delete (frees quota); `DELETE` on the trashbin root empties it.
use std::path::PathBuf;

use actix_web::{HttpRequest, HttpResponse, ResponseError, http::header::HeaderMap, web};
use chrono::Utc;

use crate::{
    auth::{
        extractor::authenticate_dav,
        users::{UserRow, now_utc},
    },
    config::AppConfig,
    error::AppError,
    webdav::{handlers::xml_escape, storage},
};

/// One `trashbin` row (as listed by PROPFIND).
struct TrashRow {
    id: i64,
    original_path: String,
    is_dir: bool,
    size_bytes: i64,
    deleted_at: String,
}

/// O-6: cap on a single trashbin listing. Nextcloud clients cope with a
/// truncated multistatus reported via `X-OC-Total-Files`.
const TRASHBIN_LIST_LIMIT: i64 = 1000;

/// Fetch a user's trashbin rows, newest first, capped at
/// [`TRASHBIN_LIST_LIMIT`]. Returns the capped rows plus the *total* entry
/// count (`COUNT(*) OVER ()`), so the caller can report truncation.
async fn fetch_rows(
    pool: &sqlx::SqlitePool,
    user_id: &str,
) -> Result<(Vec<TrashRow>, i64), AppError> {
    let rows = sqlx::query_as::<_, (i64, String, i8, i64, String, i64)>(
        "SELECT id, original_path, is_dir, size_bytes, deleted_at, \
         COUNT(*) OVER () AS total \
         FROM trashbin WHERE user_id = ? \
         ORDER BY deleted_at DESC LIMIT ?",
    )
    .bind(user_id)
    .bind(TRASHBIN_LIST_LIMIT)
    .fetch_all(pool)
    .await?;
    let total = rows.first().map_or(0, |row| row.5);
    Ok((
        rows.into_iter()
            .map(
                |(id, original_path, is_dir, size_bytes, deleted_at, _)| TrashRow {
                    id,
                    original_path,
                    is_dir: is_dir == 1,
                    size_bytes,
                    deleted_at,
                },
            )
            .collect(),
        total,
    ))
}

/// Absolute path of a user's trashbin root
/// (`<data>/users/<user>/trashbin` — a sibling of the files tree, provisioned
/// alongside it). Entries live at `<trashbin>/<id>` so original names and
/// paths can contain anything.
pub fn user_trashbin_root(config: &AppConfig, username: &str) -> PathBuf {
    config
        .server
        .data_dir
        .join("users")
        .join(username)
        .join("trashbin")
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
    purge_scan(pool, user_id).await
}

/// Throttled variant for the opportunistic purge inside `move_to_trash`:
/// at most one scan per hour per user. Files-tree deletes run this on every
/// delete, and rescanning the trashbin that often was wasted work — entries
/// expire to the day, so an hour of granularity changes nothing observable.
/// Explicit trashbin accesses always use [`purge_expired`] (unthrottled),
/// matching Nextcloud's purge-on-access semantics.
const PURGE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(3600);

static LAST_PURGE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, std::time::SystemTime>>,
> = std::sync::OnceLock::new();

fn last_purge_cache()
-> &'static std::sync::Mutex<std::collections::HashMap<String, std::time::SystemTime>> {
    LAST_PURGE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

pub(crate) async fn purge_expired_throttled(
    pool: &sqlx::SqlitePool,
    user_id: &str,
) -> Result<(), AppError> {
    let now = std::time::SystemTime::now();
    if let Ok(guard) = last_purge_cache().lock()
        && let Some(last) = guard.get(user_id)
        && now.duration_since(*last).is_ok_and(|d| d < PURGE_INTERVAL)
    {
        return Ok(());
    }
    purge_scan(pool, user_id).await?;
    if let Ok(mut guard) = last_purge_cache().lock() {
        guard.insert(user_id.to_string(), now);
    }
    Ok(())
}

async fn purge_scan(pool: &sqlx::SqlitePool, user_id: &str) -> Result<(), AppError> {
    let expired: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT id, size_bytes, storage_path FROM trashbin WHERE user_id = ? AND expires_at <= ?",
    )
    .bind(user_id)
    .bind(now_utc())
    .fetch_all(pool)
    .await?;
    if expired.is_empty() {
        return Ok(());
    }
    // Batch the filesystem removals into one worker-thread task, then free
    // all purged bytes with a single quota delta (the old per-row delete +
    // per-row UPDATE of `users` scaled with the number of expired entries).
    let rows: Vec<(i64, i64, String)> = expired.clone();
    let results: Vec<(i64, std::io::Result<()>)> = tokio::task::spawn_blocking(move || {
        let mut results = Vec::with_capacity(rows.len());
        for (id, _, p) in &rows {
            let path = PathBuf::from(p);
            let r = match std::fs::metadata(&path) {
                Ok(m) if m.is_dir() => std::fs::remove_dir_all(&path),
                _ => std::fs::remove_file(&path),
            };
            // An entry already missing from disk counts as purged — the goal
            // state (no bytes, no row) is reached either way.
            let r = match r {
                Err(ref e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                other => other,
            };
            results.push((*id, r));
        }
        results
    })
    .await
    .map_err(|e| AppError::Internal(format!("purge task join error: {e}")))?;
    // triage #11: drop rows and free quota only for entries whose filesystem
    // removal actually succeeded; a failed delete leaves the row (and its
    // bytes) in place for the next purge cycle instead of drifting quota
    // downward.
    let size_of = |id: i64| {
        expired
            .iter()
            .find(|(i, _, _)| *i == id)
            .map(|(_, s, _)| *s)
            .unwrap_or(0)
    };
    let mut freed: i64 = 0;
    for (id, r) in &results {
        match r {
            Ok(()) => {
                freed += size_of(*id);
                sqlx::query("DELETE FROM trashbin WHERE user_id = ? AND id = ?")
                    .bind(user_id)
                    .bind(id)
                    .execute(pool)
                    .await?;
            }
            Err(e) => {
                tracing::warn!(%e, id = *id, "trashbin purge: removal failed; row kept for retry");
            }
        }
    }
    storage::adjust_used_bytes(pool, user_id, -freed).await?;
    Ok(())
}

/// Move one files-tree entry into the trashbin (D1). The entry is relocated
/// under `<trashbin>/.trash-<nanos>` (the row stores that exact path), indexed
/// out of `files_metadata` (ancestors' ETags propagate), and its bytes keep
/// counting toward `used_bytes` — exactly Nextcloud's semantics: quota is
/// only freed by restore-then-overwrite, permanent delete, or retention purge.
pub async fn move_to_trash(
    pool: &sqlx::SqlitePool,
    user: &UserRow,
    config: &AppConfig,
    files_root: &std::path::Path,
    rel: &str,
    abs: &std::path::Path,
) -> Result<(), AppError> {
    let trash_root = user_trashbin_root(config, &user.username);
    tokio::fs::create_dir_all(&trash_root).await?;
    purge_expired_throttled(pool, &user.id).await?;

    let size = storage::subtree_used_bytes(pool, &user.id, rel).await?;
    let is_dir = abs.is_dir();

    // Rename first, insert second: the entry lands under a unique staging
    // name before any row exists, so a failed insert can only orphan the
    // on-disk entry (cleaned up below), never a row counted against quota
    // forever — the old insert-then-rename-then-update sequence could orphan
    // rows on either failure.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| AppError::Internal("clock is before the unix epoch".into()))?
        .as_nanos();
    let storage_path = trash_root.join(format!(".trash-{nanos}"));
    tokio::fs::rename(abs, &storage_path).await?;

    let now = now_utc();
    let expires = expires_at(config.retention.trashbin_retention_days);
    let inserted: Result<i64, sqlx::Error> = sqlx::query_scalar(
        "INSERT INTO trashbin (user_id, original_path, storage_path, is_dir, size_bytes, \
         deleted_at, expires_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(&user.id)
    .bind(rel)
    .bind(storage_path.to_string_lossy().to_string())
    .bind(is_dir as i8)
    .bind(size)
    .bind(&now)
    .bind(&expires)
    .fetch_one(pool)
    .await;
    if inserted.is_err() {
        // The rename succeeded but the row did not: drop the orphaned entry
        // so its bytes do not linger unreferenced.
        if is_dir {
            let _ = tokio::fs::remove_dir_all(&storage_path).await;
        } else {
            let _ = tokio::fs::remove_file(&storage_path).await;
        }
    }
    let _id = inserted?;

    storage::remove_metadata(pool, &user.id, rel).await?;
    storage::propagate_etags(pool, &user.id, files_root, rel).await?;
    Ok(())
}

/// Permanently delete one trashbin entry, freeing its quota.
pub async fn purge_entry(pool: &sqlx::SqlitePool, user_id: &str, id: i64) -> Result<(), AppError> {
    let row: Option<(i64, String)> = sqlx::query_as(
        "SELECT size_bytes, storage_path FROM trashbin WHERE id = ? AND user_id = ?",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    let (size, storage_path) =
        row.ok_or_else(|| AppError::NotFound("trashbin entry not found".into()))?;
    let path = PathBuf::from(&storage_path);
    match tokio::fs::metadata(&path).await {
        Ok(m) if m.is_dir() => tokio::fs::remove_dir_all(&path).await?,
        _ => tokio::fs::remove_file(&path).await?,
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
    // Batch the filesystem removals into one worker-thread task and free all
    // bytes with a single quota delta instead of one UPDATE per entry.
    let paths: Vec<String> = rows.iter().map(|(_, _, p)| p.clone()).collect();
    tokio::task::spawn_blocking(move || {
        for p in &paths {
            let path = PathBuf::from(p);
            match std::fs::metadata(&path) {
                Ok(m) if m.is_dir() => {
                    let _ = std::fs::remove_dir_all(&path);
                }
                _ => {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    })
    .await
    .map_err(|e| AppError::Internal(format!("empty-trash task join error: {e}")))?;
    let freed: i64 = rows.iter().map(|(_, s, _)| *s).sum();
    sqlx::query("DELETE FROM trashbin WHERE user_id = ?")
        .bind(user_id)
        .execute(pool)
        .await?;
    storage::adjust_used_bytes(pool, user_id, -freed).await?;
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
    tokio::fs::create_dir_all(&files_root).await?;
    let dest = files_root.join(&original_path);
    if dest.exists() {
        return Err(AppError::Conflict(format!(
            "original path '{}' is occupied; delete it first",
            original_path
        )));
    }
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::rename(&storage_path, &dest).await?;
    // Remove the now-empty trashbin entry directory.
    let entry_dir = PathBuf::from(&storage_path);
    let _ = tokio::fs::remove_dir(&entry_dir).await;

    if is_dir == 1 {
        // Re-index only the restored subtree, then update the parents above
        // it; a full-tree re-index per restore was needless work.
        storage::sync_subtree(pool, &user.id, &files_root, &dest).await?;
        storage::propagate_etags(pool, &user.id, &files_root, &original_path).await?;
    } else {
        storage::sync_entry(pool, &user.id, &files_root, &dest).await?;
    }
    sqlx::query("DELETE FROM trashbin WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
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

/// Render a `PROPFIND` multistatus listing `user_id`'s trash entries
/// under `base` (the collection href, e.g.
/// `/remote.php/dav/trashbin/<user>/trash`).
async fn list_trash(
    pool: &sqlx::SqlitePool,
    user_id: &str,
    base: &str,
) -> Result<HttpResponse, AppError> {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\" ?>\n<d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\">\n",
    );
    xml.push_str(&format!(
        "<d:response><d:href>{base}/</d:href><d:propstat><d:prop>\
         <d:resourcetype><d:collection/></d:resourcetype>\
         <d:getcontenttype>httpd/unix-directory</d:getcontenttype>\
         </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>\n"
    ));
    let (rows, total) = fetch_rows(pool, user_id).await?;
    for row in &rows {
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
            "<d:response><d:href>{base}/{}</d:href><d:propstat><d:prop>\\\n             {resourcetype}\\n         \\\n             <d:displayname>{name}</d:displayname>\\n         \\\n             <d:getcontentlength>{size}</d:getcontentlength>\\n         \\\n             <d:getlastmodified>{deleted}</d:getlastmodified>\\n         \\\n             <oc:original-path>{original}</oc:original-path>\\n         \\\n             </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>\\n",
            row.id,
            name = xml_escape(&name),
            size = row.size_bytes,
            deleted = xml_escape(&row.deleted_at),
            original = xml_escape(&row.original_path),
        ));
    }
    xml.push_str("</d:multistatus>");
    let mut resp = HttpResponse::Ok();
    resp.status(actix_web::http::StatusCode::MULTI_STATUS);
    resp.content_type("application/xml; charset=utf-8");
    // O-6: a truncated listing reports the true entry count.
    if total > rows.len() as i64 {
        resp.insert_header(("X-OC-Total-Files", total.to_string()));
    }
    Ok(resp.body(xml))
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
        tokio::fs::create_dir_all(&trash_root).await?;
        purge_expired(pool.get_ref(), &user.id).await?;
        match req.method().as_str() {
            "PROPFIND" => {
                let base = format!("/remote.php/dav/trashbin/{username}");
                list_trash(pool.get_ref(), &user.id, &base).await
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

/// `PROPFIND|DELETE /remote.php/dav/trashbin/<user>/trash` — the
/// `trash/` collection the iOS client lists (entries live under
/// `trash/<id>` there).
pub async fn trashbin_collection(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    username: web::Path<String>,
) -> HttpResponse {
    let username = username.into_inner();
    let result: Result<HttpResponse, AppError> = async {
        let user = authorize(&req, pool.get_ref(), &config, &username).await?;
        let trash_root = user_trashbin_root(&config, &username);
        tokio::fs::create_dir_all(&trash_root).await?;
        purge_expired(pool.get_ref(), &user.id).await?;
        match req.method().as_str() {
            "PROPFIND" => {
                let base = format!("/remote.php/dav/trashbin/{username}/trash");
                list_trash(pool.get_ref(), &user.id, &base).await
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

/// `GET|PUT|DELETE /remote.php/dav/trashbin/<user>/<id>` and
/// `/remote.php/dav/trashbin/<user>/trash/<id>`
pub async fn trashbin_entry(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    path: web::Path<(String, String)>,
) -> HttpResponse {
    let (username, entry_str) = path.into_inner();
    // Accept the `trash/<id>` form the iOS client uses.
    let entry_str = entry_str.strip_prefix("trash/").unwrap_or(&entry_str);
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
                // Route through the shared file server so the download
                // carries ETag/Last-Modified and honors `Range` (the old
                // hand-rolled response advertised Accept-Ranges but ignored
                // Range, so resume-after-interrupt restarted from scratch).
                crate::webdav::handlers::serve(
                    req.headers(),
                    path,
                    crate::webdav::handlers::ServeMode::Get,
                    // Trashbin entries are not in `files_metadata` under the
                    // user's tree; always compute from the stat.
                    None,
                )
                .await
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
