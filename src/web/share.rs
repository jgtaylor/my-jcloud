//! Public share landing pages (`/s/{token}`): password gate, folder/file
//! listing and downloads for anonymous visitors.
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};

use actix_web::web::Bytes;
use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use askama::Template;
use futures_core::stream::Stream;

use crate::auth::app_passwords;
use crate::config::AppConfig;
use crate::error::AppError;
use crate::web::{render, size_display};
use crate::webdav::storage;

#[derive(Template)]
#[template(path = "share.html")]
struct ShareTemplate {
    token: String,
    file_name: String,
    file_size_display: String,
    owner: String,
    expired: bool,
    /// True when the shared item is a folder: the landing page switches to a
    /// folder icon and its password form posts back to `/s/{token}` (an
    /// unlocked folder share renders `ShareFolderTemplate` instead).
    is_dir: bool,
    needs_password: bool,
    downloads_note: String,
}

#[derive(Template)]
#[template(path = "share_folder.html")]
struct ShareFolderTemplate {
    token: String,
    folder_name: String,
    owner: String,
    items_note: String,
    downloads_note: String,
    /// Replaces the listing when the folder is empty.
    message: String,
    entries: Vec<ShareEntry>,
}

/// One listing row, shared by the folder page and the `/children` fragment.
struct ShareEntry {
    name: String,
    is_dir: bool,
    size_display: String,
    /// Percent-encoded path relative to the share root (used for the
    /// `/children?dir=` and `/download?path=` URLs).
    rel_enc: String,
}

#[derive(Template)]
#[template(path = "share_entries.html")]
struct ShareEntriesTemplate {
    token: String,
    message: String,
    entries: Vec<ShareEntry>,
}

/// Row shape of the public-share lookup
/// (`owner, rel_path, size_bytes, expires_at, download_count, password_hash`).
type ShareQueryRow = (String, String, i64, Option<String>, i64, Option<String>);

async fn lookup_share(pool: &sqlx::SqlitePool, token: &str) -> Result<ShareQueryRow, AppError> {
    sqlx::query_as::<_, ShareQueryRow>(
        "SELECT u.username, fm.rel_path, fm.size_bytes, ps.expires_at, \
         ps.download_count, ps.password_hash \
         FROM public_shares ps \
         JOIN users u ON u.id = ps.user_id \
         JOIN files_metadata fm ON fm.file_id = ps.file_id \
         WHERE ps.token = ?",
    )
    .bind(token)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::NotFound("share not found or revoked".to_string()))
}

fn share_expired(expires_at: &Option<String>) -> bool {
    match expires_at {
        Some(v) => v < &crate::auth::users::now_utc(),
        None => false,
    }
}

fn downloads_note(downloads: i64) -> String {
    if downloads == 1 {
        "1 download so far".to_string()
    } else {
        format!("{downloads} downloads so far")
    }
}

fn items_note(count: usize) -> String {
    if count == 1 {
        "1 item".to_string()
    } else {
        format!("{count} items")
    }
}

/// Percent-encode a value for use inside a URL query parameter or a
/// `filename*` header parameter: only unreserved characters stay literal, so
/// the result survives both HTML-attribute escaping (askama) and cookie
/// parsing (`;`/space become `%3B`/`%20`).
fn pct_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn unlock_cookie_name(token: &str) -> String {
    format!("mj_share_{token}")
}

fn unlock_cookie_value(token: &str, password: &str) -> String {
    format!(
        "{}={}; Path=/s/{}; HttpOnly; SameSite=Lax",
        unlock_cookie_name(token),
        pct_encode(password),
        token
    )
}

/// Extract the share password: a `?password=` query parameter (URL-decoded),
/// a urlencoded POST body, or the unlock cookie a previous successful unlock
/// set for this share.
fn share_password_from(req: &HttpRequest, body: &[u8], token: &str) -> Option<String> {
    if let Some(query) = req.uri().query() {
        for pair in query.split('&') {
            if let Some((key, value)) = pair.split_once('=')
                && key.eq_ignore_ascii_case("password")
                && !value.is_empty()
            {
                return Some(storage::percent_decode(value));
            }
        }
    }
    if req.method() == actix_web::http::Method::POST
        && !body.is_empty()
        && let Ok(form) = serde_urlencoded::from_bytes::<SharePasswordForm>(body)
        && !form.password.is_empty()
    {
        return Some(form.password);
    }
    let name = unlock_cookie_name(token);
    req.headers()
        .get("Cookie")
        .and_then(|value| value.to_str().ok())
        .and_then(|cookies| {
            cookies.split(';').find_map(|pair| {
                pair.trim()
                    .split_once('=')
                    .filter(|(key, _)| *key == name)
                    .map(|(_, value)| storage::percent_decode(value))
            })
        })
}

#[derive(serde::Deserialize)]
struct SharePasswordForm {
    #[serde(default)]
    password: String,
}

/// Verify the share password (query, POST body, or unlock cookie) and return
/// the plaintext on success. `None` means "no password required"; for
/// protected shares `Some(hash)` requires a correct password, and the
/// returned plaintext lets the caller re-set the unlock cookie.
fn share_unlocked(
    req: &HttpRequest,
    body: &[u8],
    token: &str,
    password_hash: &Option<String>,
) -> Option<String> {
    match password_hash {
        None => Some(String::new()),
        Some(hash) => share_password_from(req, body, token)
            .filter(|plain| app_passwords::verify_app_password(plain, hash)),
    }
}

/// One directory level of the shared tree as listing rows. Directories first,
/// then case-insensitive name order — the order the owner's tree uses.
fn list_level(root: &Path, rel_prefix: &str) -> Result<Vec<ShareEntry>, AppError> {
    let read = std::fs::read_dir(root)
        .map_err(|_| AppError::NotFound("shared item is missing".to_string()))?;
    let mut entries: Vec<ShareEntry> = Vec::new();
    for dir_entry in read.filter_map(|e| e.ok()) {
        let path = dir_entry.path();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let rel = if rel_prefix.is_empty() {
            name.clone()
        } else {
            format!("{rel_prefix}/{name}")
        };
        let meta = std::fs::metadata(&path).ok();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        entries.push(ShareEntry {
            name,
            is_dir,
            size_display: if is_dir {
                String::new()
            } else {
                size_display(meta.map(|m| m.len()).unwrap_or(0) as i64)
            },
            rel_enc: pct_encode(&rel),
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

/// `GET|POST /s/{token}` — public share landing page.
///
/// File shares render the single-file card (password form posts straight to
/// `/s/{token}/download`). Folder shares render a browsable listing: the
/// first level is server-rendered, subfolders lazy-load from `/children`,
/// every file downloads via `/download?path=`, and the whole tree streams as
/// a zip from `/download.zip`. A folder-password unlock POSTs here and sets
/// an HttpOnly unlock cookie so later child requests stay unlocked.
pub async fn show(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    token: web::Path<String>,
    body: web::Bytes,
) -> HttpResponse {
    let token = token.into_inner();
    let result = async { lookup_share(pool.get_ref(), &token).await }.await;
    let (owner, rel_path, size_bytes, expires_at, downloads, password_hash) = match result {
        Ok(row) => row,
        Err(err) => return err.error_response(),
    };

    let file_name = storage::percent_decode(rel_path.rsplit('/').next().unwrap_or(&rel_path));

    if share_expired(&expires_at) {
        return render(ShareTemplate {
            token: token.clone(),
            file_name,
            file_size_display: String::new(),
            owner,
            expired: true,
            is_dir: false,
            needs_password: false,
            downloads_note: String::new(),
        });
    }

    // The filesystem is the source of truth for what the share points at
    // now; the index only ever supplied the original path.
    let root = storage::user_root(&config, &owner).join(&rel_path);
    let is_dir = std::fs::metadata(&root)
        .map(|m| m.is_dir())
        .unwrap_or(false);
    let unlocked = share_unlocked(&req, &body, &token, &password_hash);

    if is_dir {
        if password_hash.is_some() && unlocked.is_none() {
            // Protected folder that is not unlocked yet (wrong password on a
            // POST, or no password supplied): show the unlock form, which
            // posts back here.
            return render(ShareTemplate {
                token: token.clone(),
                file_name: file_name.clone(),
                file_size_display: String::new(),
                owner,
                expired: false,
                is_dir: true,
                needs_password: true,
                downloads_note: downloads_note(downloads),
            });
        }
        let root_for_walk = root.clone();
        let listing = tokio::task::spawn_blocking(move || list_level(&root_for_walk, ""))
            .await
            .map_err(|e| AppError::Internal(format!("share listing task join error: {e}")));
        let entries = match listing {
            Ok(Ok(entries)) => entries,
            Ok(Err(err)) => return err.error_response(),
            Err(err) => return err.error_response(),
        };
        let message = if entries.is_empty() {
            "This folder is empty.".to_string()
        } else {
            String::new()
        };
        let mut response = render(ShareFolderTemplate {
            token: token.clone(),
            folder_name: file_name,
            owner,
            items_note: items_note(entries.len()),
            downloads_note: downloads_note(downloads),
            message,
            entries,
        });
        set_unlock_cookie(&mut response, &req, &token, &unlocked);
        return response;
    }

    // File share: single-file card (unchanged behaviour).
    let needs_password = password_hash.is_some() && unlocked.is_none();
    let mut response = render(ShareTemplate {
        token: token.clone(),
        file_name,
        file_size_display: size_display(size_bytes),
        owner,
        expired: false,
        is_dir: false,
        needs_password,
        downloads_note: downloads_note(downloads),
    });
    set_unlock_cookie(&mut response, &req, &token, &unlocked);
    response
}

/// Re-set the unlock cookie when this very request supplied the password
/// (`?password=` query or POST body), so every later request to the share —
/// child listings, individual downloads, the zip — stays unlocked.
fn set_unlock_cookie(
    response: &mut HttpResponse,
    req: &HttpRequest,
    token: &str,
    unlocked: &Option<String>,
) {
    let supplied_now = req.method() == actix_web::http::Method::POST
        || req.uri().query().is_some_and(|q| q.contains("password="));
    if supplied_now
        && let Some(plain) = unlocked.clone().filter(|p| !p.is_empty())
        && let Ok(value) =
            actix_web::http::header::HeaderValue::from_str(&unlock_cookie_value(token, &plain))
    {
        response
            .headers_mut()
            .insert(actix_web::http::header::SET_COOKIE, value);
    }
}

/// Query params for `GET /s/{token}/children` — the path inside the shared
/// tree to list (percent-decoded by actix).
#[derive(serde::Deserialize)]
pub struct ChildrenQuery {
    /// Path relative to the shared folder (actix percent-decodes it).
    #[serde(default)]
    dir: String,
}

/// `GET /s/{token}/children?dir=<rel>` — one level of a shared folder as an
/// HTML fragment. The folder page lazy-loads each subfolder into it on first
/// open; `?dir=` is the subfolder path relative to the share root (empty =
/// the share root itself).
pub async fn children(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    token: web::Path<String>,
    dir: web::Query<ChildrenQuery>,
) -> HttpResponse {
    let token = token.into_inner();
    let result = async { lookup_share(pool.get_ref(), &token).await }.await;
    let row = match result {
        Ok(row) => row,
        Err(err) => return err.error_response(),
    };
    let (owner, rel_path, _size, expires_at, _downloads, password_hash) = row;
    if share_expired(&expires_at) {
        return AppError::Gone("this share link has expired".to_string()).error_response();
    }

    let root = storage::user_root(&config, &owner).join(&rel_path);
    if password_hash.is_some() && share_unlocked(&req, &[], &token, &password_hash).is_none() {
        // Locked: answer with a message fragment rather than a bare 403
        // that would leave an empty expanded folder in the page.
        return render(ShareEntriesTemplate {
            token,
            message: "This folder is password protected — open the share link to unlock it."
                .to_string(),
            entries: Vec::new(),
        });
    }

    let rel = dir.dir.trim_matches('/').to_string();
    let target = match storage::resolve_within(&root, &rel) {
        Ok(target) => target,
        Err(err) => return err.error_response(),
    };
    let target_meta = match std::fs::metadata(&target) {
        Ok(meta) => meta,
        Err(_) => return AppError::NotFound("shared item is missing".to_string()).error_response(),
    };
    if !target_meta.is_dir() {
        return AppError::BadRequest("'dir' is not a directory".to_string()).error_response();
    }

    let listing = tokio::task::spawn_blocking(move || list_level(&target, &rel))
        .await
        .map_err(|e| AppError::Internal(format!("share children task join error: {e}")));
    let entries = match listing {
        Ok(Ok(entries)) => entries,
        Ok(Err(err)) => return err.error_response(),
        Err(err) => return err.error_response(),
    };
    let message = if entries.is_empty() {
        "Empty folder.".to_string()
    } else {
        String::new()
    };
    render(ShareEntriesTemplate {
        token,
        message,
        entries,
    })
}

/// Query params for `GET /s/{token}/download` — for folder shares, the path
/// of one file inside the shared tree (percent-decoded by actix); ignored
/// for file shares.
#[derive(serde::Deserialize)]
pub struct ChildPathQuery {
    /// For folder shares: the path of one file inside the shared tree
    /// (actix percent-decodes it). Ignored for file shares.
    #[serde(default)]
    path: String,
}

/// `GET|POST /s/{token}/download` — stream the shared file.
///
/// File shares stream their single file (ranges supported). Folder shares
/// stream the file at `?path=<rel-within-the-share>`; without `path` the
/// browser is redirected to the folder listing. Enforces share expiry
/// (410 Gone) and password protection (403): the password arrives as a
/// `?password=` query parameter, a urlencoded POST body, or the unlock
/// cookie set when the share was unlocked.
pub async fn download(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    token: web::Path<String>,
    query: web::Query<ChildPathQuery>,
    body: web::Bytes,
) -> HttpResponse {
    let token = token.into_inner();
    let result = async { lookup_share(pool.get_ref(), &token).await }.await;
    let row = match result {
        Ok(row) => row,
        Err(err) => return err.error_response(),
    };
    let (owner, rel_path, _size, expires_at, _downloads, password_hash) = row;

    if share_expired(&expires_at) {
        return AppError::Gone("this share link has expired".to_string()).error_response();
    }
    if password_hash.is_some() && share_unlocked(&req, &body, &token, &password_hash).is_none() {
        return AppError::Forbidden("this share is password protected".to_string())
            .error_response();
    }

    let root = storage::user_root(&config, &owner).join(&rel_path);
    let root_meta = match std::fs::metadata(&root) {
        Ok(meta) => meta,
        Err(_) => return AppError::NotFound("shared file is missing".to_string()).error_response(),
    };

    let target: PathBuf = if root_meta.is_dir() {
        let rel = query.path.trim_matches('/').to_string();
        if rel.is_empty() {
            // No file named: send the browser to the folder listing.
            return HttpResponse::Found()
                .insert_header(("Location", format!("/s/{token}")))
                .finish();
        }
        let target = match storage::resolve_within(&root, &rel) {
            Ok(target) => target,
            Err(err) => return err.error_response(),
        };
        let meta = match std::fs::metadata(&target) {
            Ok(meta) => meta,
            Err(_) => {
                return AppError::NotFound("shared file is missing".to_string()).error_response();
            }
        };
        if meta.is_dir() {
            return AppError::BadRequest("path points to a folder — pick a file".to_string())
                .error_response();
        }
        target
    } else {
        // File share: ignore `path` (the share root *is* the file).
        root
    };

    // Bump the download counter (root files and children alike).
    let _ =
        sqlx::query("UPDATE public_shares SET download_count = download_count + 1 WHERE token = ?")
            .bind(&token)
            .execute(pool.get_ref())
            .await;

    stream_file(&req, &target).await
}

/// Stream one file with ETag/304 revalidation and byte ranges (extracted
/// verbatim from the previous single-purpose download handler).
async fn stream_file(req: &HttpRequest, abs: &Path) -> HttpResponse {
    let meta = match std::fs::metadata(abs) {
        Ok(m) => m,
        Err(err) => return AppError::Io(err).error_response(),
    };
    let file_name = abs
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let total = meta.len();
    // ETag + Last-Modified so repeat downloads can be validated instead of
    // re-transferred (matches the authenticated download endpoint).
    let etag = storage::etag_of(abs).await.unwrap_or_default();
    if !etag.is_empty()
        && let Some(inm) = req
            .headers()
            .get("If-None-Match")
            .and_then(|v| v.to_str().ok())
        && crate::webdav::handlers::etag_list_matches(inm, &etag)
    {
        let mut not_modified = HttpResponse::NotModified();
        not_modified
            .insert_header(("ETag", etag.clone()))
            .insert_header(("Last-Modified", storage::http_date(&meta)));
        return not_modified.finish();
    }
    let mut response = HttpResponse::Ok();
    response
        .content_type(storage::mime_for(abs))
        .insert_header((
            "Content-Disposition",
            format!("attachment; filename=\"{file_name}\""),
        ))
        .insert_header(("ETag", etag))
        .insert_header(("Last-Modified", storage::http_date(&meta)))
        .insert_header(("Accept-Ranges", "bytes"))
        .insert_header(("Content-Length", total));

    // Byte-range support so interrupted downloads can resume.
    if let Some(range_value) = req.headers().get("Range").and_then(|v| v.to_str().ok())
        && let Some(plan) = storage::parse_range(range_value, total)
    {
        match plan {
            storage::RangePlan::Unsatisfiable => {
                response.insert_header(("Content-Range", format!("bytes */{total}")));
                response.insert_header(("Content-Length", 0));
                return response
                    .status(actix_web::http::StatusCode::RANGE_NOT_SATISFIABLE)
                    .finish();
            }
            storage::RangePlan::Single { start, end } => {
                let len = end - start + 1;
                response.insert_header(("Content-Range", format!("bytes {start}-{end}/{total}")));
                response.insert_header(("Content-Length", len));
                let file = match tokio::fs::File::open(abs).await {
                    Ok(f) => f,
                    Err(err) => return AppError::Io(err).error_response(),
                };
                use tokio::io::{AsyncReadExt, AsyncSeekExt};
                let mut file = file;
                if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
                    return AppError::Internal("range seek failed".into()).error_response();
                }
                return response
                    .status(actix_web::http::StatusCode::PARTIAL_CONTENT)
                    .streaming(tokio_util::io::ReaderStream::new(file.take(len)));
            }
        }
    }

    let file = match tokio::fs::File::open(abs).await {
        Ok(f) => f,
        Err(err) => return AppError::Io(err).error_response(),
    };
    response.streaming(tokio_util::io::ReaderStream::new(file))
}

/// `GET /s/{token}/download.zip` — stream the whole shared folder as a zip.
///
/// STORE-only (no compression): media is already compressed, and storing
/// keeps the walk CPU-cheap; a folder of mixed media transfers at disk speed.
/// Files over 4 GiB (or folders over 65 535 entries) get zip64 extensions;
/// an empty folder produces a valid empty archive. Symlinks are skipped.
pub async fn download_zip(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    token: web::Path<String>,
) -> HttpResponse {
    let token = token.into_inner();
    let result = async { lookup_share(pool.get_ref(), &token).await }.await;
    let row = match result {
        Ok(row) => row,
        Err(err) => return err.error_response(),
    };
    let (owner, rel_path, _size, expires_at, _downloads, password_hash) = row;

    if share_expired(&expires_at) {
        return AppError::Gone("this share link has expired".to_string()).error_response();
    }
    if password_hash.is_some() && share_unlocked(&req, &[], &token, &password_hash).is_none() {
        return AppError::Forbidden("this share is password protected".to_string())
            .error_response();
    }

    let root = storage::user_root(&config, &owner).join(&rel_path);
    let root_meta = match std::fs::metadata(&root) {
        Ok(meta) => meta,
        Err(_) => return AppError::NotFound("shared file is missing".to_string()).error_response(),
    };
    if !root_meta.is_dir() {
        return AppError::BadRequest("this share is not a folder".to_string()).error_response();
    }

    // Bump the download counter (a folder zip counts as one download).
    let _ =
        sqlx::query("UPDATE public_shares SET download_count = download_count + 1 WHERE token = ?")
            .bind(&token)
            .execute(pool.get_ref())
            .await;

    let dir_name = root
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    // The zip is written on a blocking thread into a bounded channel; the
    // reader side maps chunks into actix's streaming body (backpressure via
    // `blocking_send` keeps memory flat regardless of folder size).
    let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(8);
    tokio::task::spawn_blocking(move || {
        if let Err(err) = zip_tree(&root, tx) {
            tracing::debug!("folder zip failed for share {token}: {err}");
        }
    });

    HttpResponse::Ok()
        .content_type("application/zip")
        .insert_header(("Content-Disposition", zip_disposition(&dir_name)))
        .streaming(ChannelStream(rx))
}

/// `Content-Disposition` for a zip: an ASCII fallback plus the RFC 5987
/// UTF-8 form so non-ASCII folder names survive every browser.
fn zip_disposition(dir_name: &str) -> String {
    let ascii: String = dir_name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!(
        "attachment; filename=\"{ascii}.zip\"; filename*=UTF-8''{}.zip",
        pct_encode(dir_name)
    )
}

/// Chunk size for zip payload streaming.
const ZIP_CHUNK: usize = 64 * 1024;

/// Central-directory record for one archived file.
struct ZipCentral {
    name: String,
    crc: u32,
    size: u64,
    offset: u64,
    mtime: std::time::SystemTime,
    mode: u32,
}

/// Bridges the zip-writer thread into actix's streaming body: chunks arrive
/// on a bounded mpsc channel and map to `io::Result<Bytes>` — the exact item
/// shape `HttpResponseBuilder::streaming` consumes (same as
/// `tokio_util::io::ReaderStream`).
struct ChannelStream(tokio::sync::mpsc::Receiver<Vec<u8>>);

impl Stream for ChannelStream {
    type Item = io::Result<Bytes>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut()
            .0
            .poll_recv(cx)
            .map(|received| received.map(|value| io::Result::Ok(Bytes::from(value))))
    }
}

/// Write the complete STORE-only zip of `root` into `tx`, then the central
/// directory and EOCD. Returns `Ok(())` early when the receiver is dropped
/// (client disconnected mid-download).
fn zip_tree(root: &Path, mut tx: tokio::sync::mpsc::Sender<Vec<u8>>) -> io::Result<()> {
    let mut central: Vec<ZipCentral> = Vec::new();
    let mut written: u64 = 0;
    zip_walk(root, "", &mut central, &mut tx, &mut written)?;

    let cd_start = written;
    for record in &central {
        let blob = central_entry(record);
        let len = blob.len() as u64;
        if tx.blocking_send(blob).is_err() {
            return Ok(());
        }
        written += len;
    }
    let cd_size = written - cd_start;

    let zip64 = central.len() > 0xFFFF || written > u32::MAX as u64 || cd_start > u32::MAX as u64;
    if zip64 {
        // ZIP64 end-of-central-directory record (56 bytes).
        let mut record = Vec::with_capacity(56);
        record.extend_from_slice(&0x06064b50u32.to_le_bytes());
        record.extend_from_slice(&44u64.to_le_bytes()); // size of this record's data
        record.extend_from_slice(&45u16.to_le_bytes()); // version made by (4.5)
        record.extend_from_slice(&45u16.to_le_bytes()); // version needed (4.5)
        record.extend_from_slice(&0u32.to_le_bytes()); // this disk
        record.extend_from_slice(&0u32.to_le_bytes()); // central-directory start disk
        record.extend_from_slice(&(central.len() as u64).to_le_bytes());
        record.extend_from_slice(&(central.len() as u64).to_le_bytes());
        record.extend_from_slice(&cd_size.to_le_bytes());
        record.extend_from_slice(&cd_start.to_le_bytes());
        let zip64_eocd_offset = written;
        if tx.blocking_send(record).is_err() {
            return Ok(());
        }

        // ZIP64 end-of-central-directory locator (20 bytes).
        let mut locator = Vec::with_capacity(20);
        locator.extend_from_slice(&0x07064b50u32.to_le_bytes());
        locator.extend_from_slice(&0u32.to_le_bytes()); // disk carrying the zip64 record
        locator.extend_from_slice(&zip64_eocd_offset.to_le_bytes());
        locator.extend_from_slice(&1u32.to_le_bytes()); // total disks
        if tx.blocking_send(locator).is_err() {
            return Ok(());
        }
    }

    // End-of-central-directory record (22 bytes); overflow fields are
    // clamped and carry their real values in the ZIP64 record above.
    let entries = central.len().min(0xFFFF) as u16;
    let mut eocd = Vec::with_capacity(22);
    eocd.extend_from_slice(&0x06054b50u32.to_le_bytes());
    eocd.extend_from_slice(&0u16.to_le_bytes()); // this disk
    eocd.extend_from_slice(&0u16.to_le_bytes()); // central-directory start disk
    eocd.extend_from_slice(&entries.to_le_bytes());
    eocd.extend_from_slice(&entries.to_le_bytes());
    eocd.extend_from_slice(&if zip64 { u32::MAX } else { cd_size as u32 }.to_le_bytes());
    eocd.extend_from_slice(&if zip64 { u32::MAX } else { cd_start as u32 }.to_le_bytes());
    eocd.extend_from_slice(&0u16.to_le_bytes()); // comment length
    if tx.blocking_send(eocd).is_err() {
        return Ok(());
    }
    Ok(())
}

/// Recursively archive the files under `dir` (symlinks skipped). Directories
/// need no entries of their own — zip readers reconstruct them from the
/// stored paths.
fn zip_walk(
    dir: &Path,
    prefix: &str,
    central: &mut Vec<ZipCentral>,
    tx: &mut tokio::sync::mpsc::Sender<Vec<u8>>,
    written: &mut u64,
) -> io::Result<()> {
    let read = std::fs::read_dir(dir)?;
    let mut paths: Vec<PathBuf> = read.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let zip_name = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        // `symlink_metadata`: a symlink is archived as-is, never followed —
        // loop-proof and cheap.
        let sym = std::fs::symlink_metadata(&path)?;
        if sym.is_symlink() {
            continue;
        }
        if sym.is_dir() {
            zip_walk(&path, &zip_name, central, tx, written)?;
            continue;
        }
        if !sym.is_file() {
            continue;
        }
        let meta = std::fs::metadata(&path)?;
        let offset = *written;

        let header = local_header(&zip_name, &meta);
        let header_len = header.len() as u64;
        if tx.blocking_send(header).is_err() {
            return Ok(());
        }
        *written += header_len;

        let mut file = std::fs::File::open(&path)?;
        let mut hasher = crc32fast::Hasher::new();
        let mut buf = vec![0u8; ZIP_CHUNK];
        let mut total: u64 = 0;
        use std::io::Read;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            total += n as u64;
            *written += n as u64;
            if tx.blocking_send(buf[..n].to_vec()).is_err() {
                return Ok(());
            }
        }

        let crc = hasher.finalize();
        let descriptor = data_descriptor(crc, total);
        let descriptor_len = descriptor.len() as u64;
        if tx.blocking_send(descriptor).is_err() {
            return Ok(());
        }
        *written += descriptor_len;

        central.push(ZipCentral {
            name: zip_name,
            crc,
            size: total,
            offset,
            mtime: meta.modified().unwrap_or(std::time::UNIX_EPOCH),
            mode: unix_mode(&meta),
        });
    }
    Ok(())
}

/// Local-file header (30 bytes + name + optional zip64 extra). Sizes live in
/// the data descriptor after the payload (flag bit 3), so the header is
/// written before the file is read.
fn local_header(name: &str, meta: &Metadata) -> Vec<u8> {
    let len = meta.len();
    let zip64 = len > u32::MAX as u64;
    let name_bytes = name.as_bytes();
    let mut extra: Vec<u8> = Vec::new();
    if zip64 {
        extra.extend_from_slice(&0x0001u16.to_le_bytes());
        extra.extend_from_slice(&16u16.to_le_bytes());
        extra.extend_from_slice(&len.to_le_bytes());
        extra.extend_from_slice(&len.to_le_bytes());
    }
    let mut out = Vec::with_capacity(30 + name_bytes.len() + extra.len());
    out.extend_from_slice(&0x04034b50u32.to_le_bytes());
    out.extend_from_slice(&if zip64 { 45u16 } else { 20u16 }.to_le_bytes()); // version needed
    out.extend_from_slice(&0x0008u16.to_le_bytes()); // flags: data descriptor
    out.extend_from_slice(&0u16.to_le_bytes()); // method: store
    let (date, time) = dos_datetime(meta);
    out.extend_from_slice(&time.to_le_bytes());
    out.extend_from_slice(&date.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // CRC lives in the descriptor
    if zip64 {
        out.extend_from_slice(&0xFFFFFFFFu32.to_le_bytes());
        out.extend_from_slice(&0xFFFFFFFFu32.to_le_bytes());
    } else {
        out.extend_from_slice(&(len as u32).to_le_bytes());
        out.extend_from_slice(&(len as u32).to_le_bytes());
    }
    out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(&(extra.len() as u16).to_le_bytes());
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(&extra);
    out
}

/// Data descriptor written after each file's payload (flag bit 3).
fn data_descriptor(crc: u32, len: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    out.extend_from_slice(&0x08074b50u32.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    if len > u32::MAX as u64 {
        out.extend_from_slice(&0xFFFFFFFFu32.to_le_bytes());
        out.extend_from_slice(&0xFFFFFFFFu32.to_le_bytes());
    } else {
        out.extend_from_slice(&(len as u32).to_le_bytes());
        out.extend_from_slice(&(len as u32).to_le_bytes());
    }
    out
}

/// Central-directory entry (46 bytes + name + optional zip64 extra).
fn central_entry(record: &ZipCentral) -> Vec<u8> {
    let zip64 = record.size > u32::MAX as u64 || record.offset > u32::MAX as u64;
    let name_bytes = record.name.as_bytes();
    let mut extra: Vec<u8> = Vec::new();
    if zip64 {
        extra.extend_from_slice(&0x0001u16.to_le_bytes());
        extra.extend_from_slice(&24u16.to_le_bytes());
        extra.extend_from_slice(&record.offset.to_le_bytes());
        extra.extend_from_slice(&record.size.to_le_bytes());
        extra.extend_from_slice(&record.size.to_le_bytes());
    }
    let mut out = Vec::with_capacity(46 + name_bytes.len() + extra.len());
    out.extend_from_slice(&0x02014b50u32.to_le_bytes());
    out.extend_from_slice(&0x0314u16.to_le_bytes()); // version made by: unix 3.x
    out.extend_from_slice(&if zip64 { 45u16 } else { 20u16 }.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // flags
    out.extend_from_slice(&0u16.to_le_bytes()); // method: store
    let (date, time) = dos_datetime_from(&record.mtime);
    out.extend_from_slice(&time.to_le_bytes());
    out.extend_from_slice(&date.to_le_bytes());
    out.extend_from_slice(&record.crc.to_le_bytes());
    if zip64 {
        out.extend_from_slice(&0xFFFFFFFFu32.to_le_bytes());
        out.extend_from_slice(&0xFFFFFFFFu32.to_le_bytes());
    } else {
        out.extend_from_slice(&(record.size as u32).to_le_bytes());
        out.extend_from_slice(&(record.size as u32).to_le_bytes());
    }
    out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(&(extra.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment length
    out.extend_from_slice(&0u16.to_le_bytes()); // start disk
    out.extend_from_slice(&0u16.to_le_bytes()); // internal attributes
    out.extend_from_slice(&((record.mode << 16) | 0x20).to_le_bytes()); // unix mode + archive bit
    if zip64 {
        out.extend_from_slice(&0xFFFFFFFFu32.to_le_bytes());
    } else {
        out.extend_from_slice(&(record.offset as u32).to_le_bytes());
    }
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(&extra);
    out
}

/// DOS date/time pair for a filesystem timestamp (clamped to 1980–2107, the
/// representable range; earlier files are stored as 1980-01-01).
fn dos_datetime(meta: &Metadata) -> (u16, u16) {
    dos_datetime_from(&meta.modified().unwrap_or(std::time::UNIX_EPOCH))
}

fn dos_datetime_from(mtime: &std::time::SystemTime) -> (u16, u16) {
    use chrono::{Datelike, Timelike};
    let epoch = mtime
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let Some(dt) = chrono::DateTime::<chrono::Utc>::from_timestamp(epoch, 0) else {
        return (1, 0); // 1980-01-01 midnight
    };
    let year = dt.year().clamp(1980, 2107) as u16;
    let date = ((year - 1980) << 9) | ((dt.month() as u16) << 5) | dt.day() as u16;
    let time = (dt.hour() as u16) << 11 | (dt.minute() as u16) << 5 | (dt.second() as u16 / 2);
    (date, time)
}

#[cfg(unix)]
fn unix_mode(meta: &Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt;
    meta.mode() & 0xFFFF
}

#[cfg(not(unix))]
fn unix_mode(_meta: &Metadata) -> u32 {
    0o644
}
