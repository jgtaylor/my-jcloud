//! JSON endpoints backing the client-side file tree (E1) and the details
//! pane.
use std::collections::HashMap;

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use jcloud_media::media_kind;

use crate::{
    config::AppConfig,
    error::AppError,
    web::{size_display, web_context},
    webdav::storage,
};

use super::{
    DirQuery, FileQuery, editor::EDIT_MAX_BYTES, editor::is_textual, mtime_epoch, resolve_dir,
};

#[derive(serde::Serialize)]
struct TreeEntryJson {
    name: String,
    rel: String,
    is_dir: bool,
    size: i64,
    size_display: String,
    mtime: i64,
    share_count: i64,
    /// `"image"`, `"video"`, `"audio"`, or empty — the tree renders a
    /// thumbnail for images and a Preview menu entry for all media.
    media_kind: String,
}

/// `GET /files/tree?dir=<rel>` — one directory level as JSON for the
/// client-side tree view. Folders first, then case-insensitive name order
/// (the order the server-rendered browser used). `share_count` counts the
/// public link shares pointing at each entry — folders included, so a shared
/// folder shows its link icon like a shared file.
pub async fn tree_json(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    dir: web::Query<DirQuery>,
) -> HttpResponse {
    let dir = dir.dir.clone();
    let result: Result<Vec<TreeEntryJson>, AppError> = async {
        let (user, root) = web_context(&req, pool.get_ref(), &config).await?;
        let rel = dir.trim_matches('/').to_string();
        let dir_path = resolve_dir(&root, &rel).await?;
        if !dir_path.is_dir() {
            return Err(AppError::NotFound(format!("'{rel}' is not a directory")));
        }

        // Level-scoped lookups: one indexed query for this directory's
        // children (the old version loaded every file_id in the user's tree
        // on each folder listing) and one share-count query restricted to
        // the file ids actually visible here.
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT file_id, rel_path FROM files_metadata WHERE user_id = ? AND parent_path = ?",
        )
        .bind(&user.id)
        .bind(&rel)
        .fetch_all(pool.get_ref())
        .await?;
        let mut file_id_of: HashMap<String, i64> = HashMap::with_capacity(rows.len());
        for (file_id, rel_path) in rows {
            file_id_of.insert(rel_path, file_id);
        }
        let mut share_counts: HashMap<i64, i64> = HashMap::new();
        if !file_id_of.is_empty() {
            let ids: Vec<i64> = file_id_of.values().copied().collect();
            let mut sql = String::from(
                "SELECT file_id, COUNT(*) FROM public_shares WHERE user_id = ? AND file_id IN (",
            );
            for (i, _) in ids.iter().enumerate() {
                sql.push_str(if i == 0 { "?" } else { ", ?" });
            }
            sql.push_str(") GROUP BY file_id");
            // The string contains only placeholders (one per visible file
            // id), never user data — AssertSqlSafe documents that audit.
            let mut query =
                sqlx::query_as::<_, (i64, i64)>(sqlx::AssertSqlSafe(sql)).bind(&user.id);
            for id in &ids {
                query = query.bind(id);
            }
            share_counts = query.fetch_all(pool.get_ref()).await?.into_iter().collect();
        }

        // The directory walk (readdir + one stat per entry) is pure fs work:
        // run it on a blocking thread so a large directory does not stall the
        // actix worker.
        let dir_scan = std::fs::read_dir(&dir_path).ok().map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .collect::<Vec<_>>()
        });
        let scanned = tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            for path in dir_scan.unwrap_or_default() {
                let meta = std::fs::metadata(&path).ok();
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                out.push((path, name, meta));
            }
            out
        })
        .await
        .map_err(|e| AppError::Internal(format!("tree scan task join error: {e}")))?;

        let mut entries: Vec<TreeEntryJson> = Vec::new();
        for (path, name, meta) in scanned {
            let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
            let size = meta
                .as_ref()
                .map(|m| if m.is_dir() { 0 } else { m.len() as i64 })
                .unwrap_or(0);
            let child_rel = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            // Shares point at a file_id, and directories are indexed too —
            // a shared folder must show its link icon like a shared file.
            let share_count = file_id_of
                .get(&child_rel)
                .and_then(|fid| share_counts.get(fid))
                .copied()
                .unwrap_or(0);
            let media_kind = if is_dir {
                String::new()
            } else {
                media_kind(&name, &storage::mime_for(&path))
                    .unwrap_or("")
                    .to_string()
            };
            entries.push(TreeEntryJson {
                name,
                rel: child_rel,
                is_dir,
                size,
                size_display: if is_dir {
                    String::new()
                } else {
                    size_display(size)
                },
                mtime: meta.as_ref().map(mtime_epoch).unwrap_or(0),
                share_count,
                media_kind,
            });
        }
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(entries)
    }
    .await;

    match result {
        Ok(entries) => HttpResponse::Ok().json(serde_json::json!({"entries": entries})),
        Err(err) => err.error_response(),
    }
}

/// One `public_shares` row as fetched for the detail pane:
/// `(token, password_hash, expires_at, created_at, download_count)`.
type ShareRow = (String, Option<String>, Option<String>, String, i64);

#[derive(serde::Serialize)]
struct ShareJson {
    token: String,
    url: String,
    password_protected: bool,
    expires_at: Option<String>,
    created_at: String,
    download_count: i64,
}

#[derive(serde::Serialize)]
struct MetaJson {
    name: String,
    rel: String,
    parent_dir: String,
    is_dir: bool,
    mime: String,
    size: i64,
    size_display: String,
    mtime: i64,
    mtime_iso: String,
    etag: Option<String>,
    indexed: bool,
    editable: bool,
    too_large: bool,
    /// `"image"`, `"video"`, `"audio"`, or empty — drives the Preview button.
    media_kind: String,
    mode: String,
    shares: Vec<ShareJson>,
}

/// `GET /files/meta?file=<rel>` — everything the detail pane shows for one
/// entry: metadata, human-readable size, ETag, permissions mode, and the
/// public shares attached to it.
pub async fn meta_json(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    file: web::Query<FileQuery>,
) -> HttpResponse {
    let file = file.file.clone();
    let result: Result<MetaJson, AppError> = async {
        let (user, root) = web_context(&req, pool.get_ref(), &config).await?;
        let rel = file.trim_matches('/').to_string();
        if rel.is_empty() {
            return Err(AppError::BadRequest("'file' is required".to_string()));
        }
        let abs = resolve_dir(&root, &rel).await?;
        let meta = std::fs::metadata(&abs).map_err(|e| storage::fs_error(e, &abs))?;
        let name = abs
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let is_dir = meta.is_dir();
        let mime = storage::mime_for(&abs);
        let size = if is_dir { 0 } else { meta.len() as i64 };
        let mtime = mtime_epoch(&meta);
        let mtime_iso = chrono::DateTime::<chrono::Utc>::from_timestamp(mtime, 0)
            .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
            .unwrap_or_default();
        let mode = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                format!("{:o}", meta.mode() & 0o7777)
            }
            #[cfg(not(unix))]
            format!("{}", if meta.readonly() { "444" } else { "666" })
        };

        let indexed_row: Option<(i64, String)> = sqlx::query_as(
            "SELECT file_id, etag FROM files_metadata WHERE user_id = ? AND rel_path = ?",
        )
        .bind(&user.id)
        .bind(&rel)
        .fetch_optional(pool.get_ref())
        .await?;

        let etag = indexed_row.as_ref().map(|(_, e)| e.clone());
        let indexed = indexed_row.is_some();

        let shares: Vec<ShareJson> = match indexed_row {
            Some((file_id, _)) => {
                let rows: Vec<ShareRow> = sqlx::query_as(
                    "SELECT token, password_hash, expires_at, created_at, download_count \
                     FROM public_shares WHERE file_id = ?",
                )
                .bind(file_id)
                .fetch_all(pool.get_ref())
                .await?;
                rows.into_iter()
                    .map(
                        |(token, password_hash, expires_at, created_at, download_count)| {
                            ShareJson {
                                url: format!("{}/s/{}", config.server.external_url, token),
                                token,
                                password_protected: password_hash.is_some(),
                                expires_at,
                                created_at,
                                download_count,
                            }
                        },
                    )
                    .collect()
            }
            None => Vec::new(),
        };

        let editable = !is_dir && is_textual(&name, &mime);
        let too_large = !is_dir && size > EDIT_MAX_BYTES;
        let media_kind = if is_dir {
            String::new()
        } else {
            media_kind(&name, &mime).unwrap_or("").to_string()
        };

        Ok(MetaJson {
            name,
            rel: rel.clone(),
            parent_dir: rel
                .rsplit_once('/')
                .map(|(parent, _)| parent.to_string())
                .unwrap_or_default(),
            is_dir,
            mime,
            size,
            size_display: if is_dir {
                String::new()
            } else {
                size_display(size)
            },
            mtime,
            mtime_iso,
            etag,
            indexed,
            editable,
            too_large,
            media_kind,
            mode,
            shares,
        })
    }
    .await;

    match result {
        Ok(meta) => HttpResponse::Ok().json(meta),
        Err(err) => err.error_response(),
    }
}
