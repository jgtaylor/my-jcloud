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
    wopi::WopiState,
};

use super::{
    DirQuery, FileQuery, editor::EDIT_MAX_BYTES, editor::is_textual, mtime_epoch, resolve_dir,
    shares::InternalShareJson,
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
    /// POSIX permission bits in octal (e.g. `"644"`, `"755"`) — the Cyber
    /// Dead skin's terminal tree renders an `ls -l` style mode column from
    /// it. Computed from the stat the tree walk already does (free).
    mode: String,
    /// Inode number for the skin's inspector footer (`0` where the platform
    /// does not expose one).
    inode: u64,
    /// `""` `"image"` `"video"` `"audio"`, or empty — the tree renders a
    /// thumbnail for images and a Preview menu entry for all media.
    media_kind: String,
    /// A6: server mime-database content type (empty for directories).
    mime: String,
    /// A6: `image|video|audio|pdf|office|text|none` — which preview route
    /// the UI offers for this entry.
    preview_kind: String,
    /// A6: the inline image editor can open this entry (image within the
    /// editor's size cap).
    editable_image: bool,
    /// A6: the built-in text editor can open this entry (textual within the
    /// editor's size cap).
    editable_text: bool,
    /// A6: Collabora can open this entry (office extension, A6 spec list).
    wopi_supported: bool,
    /// A6: `wopi_supported && Collabora currently online` — false greys the
    /// "Edit File" action out; `/files/meta` carries the reason.
    wopi_ready: bool,
}

/// Office extensions Collabora Online can open via WOPI (A6 spec).
const WOPI_EXTENSIONS: [&str; 8] = ["docx", "xlsx", "pptx", "odt", "ods", "odp", "rtf", "csv"];

/// True when Collabora could open `name` — extension-based, per the A6 spec.
pub(super) fn wopi_supported_ext(name: &str) -> bool {
    name.rsplit_once('.')
        .map(|(_, ext)| {
            WOPI_EXTENSIONS
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        })
        .unwrap_or(false)
}

/// Preview classification for the tree/detail UI: media kinds first (from
/// `jcloud_media`), then PDF, then WOPI-editable office documents, then
/// plain text — mirroring the menu entries a file row offers.
pub(super) fn preview_kind_for(name: &str, mime: &str) -> String {
    if let Some(kind) = media_kind(name, mime) {
        return kind.to_string();
    }
    if mime == "application/pdf" {
        return "pdf".to_string();
    }
    if wopi_supported_ext(name) {
        return "office".to_string();
    }
    if is_textual(name, mime) {
        return "text".to_string();
    }
    "none".to_string()
}

/// POSIX permission bits in octal (`"644"`, `"755"`) — drives the skin's
/// terminal-tree mode column and the inspector's APPROVED stamp.
#[cfg(unix)]
fn mode_of(meta: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    format!("{:o}", meta.mode() & 0o7777)
}
#[cfg(not(unix))]
fn mode_of(meta: &std::fs::Metadata) -> String {
    if meta.readonly() {
        "444".to_string()
    } else {
        "666".to_string()
    }
}

/// Inode number for the inspector footer; `0` where the platform does not
/// expose one.
#[cfg(unix)]
fn ino_of(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.ino()
}
#[cfg(not(unix))]
fn ino_of(_meta: &std::fs::Metadata) -> u64 {
    0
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
    wopi_state: web::Data<WopiState>,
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

        // A6: one Collabora health snapshot per request drives the
        // `wopi_ready` grey-out for every entry. WopiState TTL-caches the
        // probe, so repeat listings never re-probe Collabora.
        let wopi_online = wopi_state
            .status_snapshot(pool.get_ref(), &config)
            .await
            .online;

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
            // A6 enrichment: mime + preview classification computed once per
            // entry; `wopi_ready` greys the edit action out while Collabora
            // is offline or unconfigured.
            let mime = if is_dir {
                String::new()
            } else {
                storage::mime_for(&path)
            };
            let media_kind = if is_dir {
                String::new()
            } else {
                media_kind(&name, &mime).unwrap_or("").to_string()
            };
            let preview_kind = if is_dir {
                "none".to_string()
            } else {
                preview_kind_for(&name, &mime)
            };
            let wopi_supported = !is_dir && wopi_supported_ext(&name);
            let editable_image = !is_dir && preview_kind == "image" && size <= EDIT_MAX_BYTES;
            let editable_text = !is_dir && is_textual(&name, &mime) && size <= EDIT_MAX_BYTES;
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
                mode: meta
                    .as_ref()
                    .map(mode_of)
                    .unwrap_or_else(|| "644".to_string()),
                inode: meta.as_ref().map(ino_of).unwrap_or(0),
                media_kind,
                mime,
                preview_kind,
                editable_image,
                editable_text,
                wopi_supported,
                wopi_ready: wopi_supported && wopi_online,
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
    /// A9: renderer class for the lightbox (`image`/`video`/`audio`/`pdf`/
    /// `text`/`office`/`none`) — mirrors the tree enrichment so the
    /// lightbox can decide its layout from /files/meta alone.
    preview_kind: String,
    /// A9: the inline image editor can handle this entry (image preview,
    /// under the editor's size cap).
    editable_image: bool,
    /// A9: the built-in text editor can handle this entry (textual, under
    /// the editor's size cap).
    editable_text: bool,
    mode: String,
    /// Inode number for the skin's inspector footer (`0` where the platform
    /// does not expose one).
    inode: u64,
    shares: Vec<ShareJson>,
    /// A6: Collabora can open this entry (office extension).
    wopi_supported: bool,
    /// A6: `wopi_supported && Collabora online`.
    wopi_ready: bool,
    /// A6: why the WOPI edit action is greyed out (`""` when ready).
    wopi_reason: String,
    /// A6: active (unexpired) internal shares pointing at this entry.
    internal_share_count: i64,
    /// A6: active (unexpired) public link shares pointing at this entry.
    external_share_count: i64,
    /// Direct children one level deep — directories only, `0` for files.
    /// Counted from the filesystem so children the index hasn't seen still
    /// count (matches what the tree lists).
    child_count: i64,
    /// Internal (user/group) shares on this entry, owner view — the details
    /// pane lists these alongside the public links.
    internal_shares: Vec<InternalShareJson>,
}

/// `GET /files/meta?file=<rel>` — everything the detail pane shows for one
/// entry: metadata, human-readable size, ETag, permissions mode, the
/// public shares attached to it, and the A6 WOPI editability state.
pub async fn meta_json(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    wopi_state: web::Data<WopiState>,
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
        let mode = mode_of(&meta);

        let indexed_row: Option<(i64, String)> = sqlx::query_as(
            "SELECT file_id, etag FROM files_metadata WHERE user_id = ? AND rel_path = ?",
        )
        .bind(&user.id)
        .bind(&rel)
        .fetch_optional(pool.get_ref())
        .await?;

        let etag = indexed_row.as_ref().map(|(_, e)| e.clone());
        let indexed = indexed_row.is_some();

        // A6: active share counts — unexpired internal shares and unexpired
        // public links pointing at this entry (both zero when unindexed).
        let now = crate::auth::users::now_utc();
        let mut internal_share_count: i64 = 0;
        let mut external_share_count: i64 = 0;
        if let Some((file_id, _)) = indexed_row.as_ref() {
            internal_share_count = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM internal_shares \
                 WHERE file_id = ? AND (expires_at IS NULL OR expires_at > ?)",
            )
            .bind(*file_id)
            .bind(&now)
            .fetch_one(pool.get_ref())
            .await?;
            external_share_count = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM public_shares \
                 WHERE file_id = ? AND (expires_at IS NULL OR expires_at > ?)",
            )
            .bind(*file_id)
            .bind(&now)
            .fetch_one(pool.get_ref())
            .await?;
        }

        // Direct children one level deep — directories only. Counted from
        // the filesystem (not the index) so it matches what the tree lists,
        // including children the index hasn't seen.
        let child_count: i64 = if is_dir {
            std::fs::read_dir(&abs)
                .map(|rd| rd.filter_map(|e| e.ok()).count())
                .unwrap_or(0) as i64
        } else {
            0
        };

        // Internal (user/group) shares on this entry, owner view — the
        // details pane lists them alongside the public links. Same query the
        // Share modal uses; empty when the entry isn't indexed.
        let internal_shares: Vec<InternalShareJson> = match indexed_row.as_ref() {
            Some((file_id, _)) => {
                sqlx::query_as(
                    "SELECT s.id, s.target_type, s.target_id, s.permission, \
                 s.expires_at, s.created_at, \
                 COALESCE(u.display_name, g.name, s.target_id) AS target_name \
                 FROM internal_shares s \
                 LEFT JOIN users u ON s.target_type = 'user' AND u.id = s.target_id \
                 LEFT JOIN groups g ON s.target_type = 'group' AND g.id = s.target_id \
                 WHERE s.file_id = ? ORDER BY s.created_at",
                )
                .bind(file_id)
                .fetch_all(pool.get_ref())
                .await?
            }
            None => Vec::new(),
        };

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
        // A9: preview classification + editor eligibility, mirroring the
        // tree enrichment — the lightbox picks its renderer from these,
        // and the details pane gates Edit Image / Edit Text on them.
        let preview_kind = if is_dir {
            "none".to_string()
        } else {
            preview_kind_for(&name, &mime)
        };
        let editable_image = !is_dir && preview_kind == "image" && !too_large;
        let editable_text = !is_dir && is_textual(&name, &mime) && !too_large;

        // A6: WOPI editability + the reason shown when the edit action is
        // greyed out (unconfigured vs. currently offline).
        let wopi_status = wopi_state.status_snapshot(pool.get_ref(), &config).await;
        let wopi_supported = !is_dir && wopi_supported_ext(&name);
        let wopi_ready = wopi_supported && wopi_status.online;
        let wopi_reason = if !wopi_supported || wopi_ready {
            String::new()
        } else if wopi_status.configured {
            "Collabora Online is currently offline".to_string()
        } else {
            "Collabora Online is not configured".to_string()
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
            preview_kind,
            editable_image,
            editable_text,
            mode,
            inode: ino_of(&meta),
            shares,
            wopi_supported,
            wopi_ready,
            wopi_reason,
            internal_share_count,
            external_share_count,
            child_count,
            internal_shares,
        })
    }
    .await;

    match result {
        Ok(meta) => HttpResponse::Ok().json(meta),
        Err(err) => err.error_response(),
    }
}
