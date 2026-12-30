//! Public share landing pages (`/s/{token}`): password gate, folder/file
//! listing and downloads for anonymous visitors.
use std::path::{Path, PathBuf};

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use askama::Template;

use crate::{
    auth::{app_passwords, users},
    config::AppConfig,
    error::AppError,
    telemetry,
    web::{render, size_display, wants_json},
    webdav::storage,
};

// D17: the anonymous file-drop upload reuses the authenticated upload
// pipeline (stage → quota check → commit) against the share owner's files
// tree and quota.
use super::files::upload::{
    StagingScratch, check_upload_quota, commit_upload, prune_empty_staging_dirs, stage_multipart,
};

use super::zip::{ChannelStream, zip_tree};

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

#[derive(Template)]
#[template(path = "share_upload.html")]
/// D17 upload-only ("file drop") landing page: an upload form for the
/// shared item. `needs_password` renders the password form instead of the
/// upload form; `message` carries the post-upload confirmation.
struct ShareUploadTemplate {
    token: String,
    /// Name of the shared item — the folder uploads go into, or the file
    /// uploads land next to.
    item_name: String,
    owner: String,
    needs_password: bool,
    message: String,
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

/// Row shape of the public-share lookup (`owner_id, owner, rel_path,
/// size_bytes, expires_at, download_count, password_hash, upload_only`).
type ShareQueryRow = (
    String,
    String,
    String,
    i64,
    Option<String>,
    i64,
    Option<String>,
    i64,
);

async fn lookup_share(pool: &sqlx::SqlitePool, token: &str) -> Result<ShareQueryRow, AppError> {
    sqlx::query_as::<_, ShareQueryRow>(
        "SELECT u.id, u.username, fm.rel_path, fm.size_bytes, ps.expires_at, \
         ps.download_count, ps.password_hash, ps.upload_only \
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
/// parsing (`;`/space become `%3B`/`%20`). `pub(crate)`: the tar.gz download
/// disposition ([`crate::web::files::compress`]) reuses it.
pub(crate) fn pct_encode(value: &str) -> String {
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

fn unlock_cookie_value(token: &str, value: &str) -> String {
    format!(
        "{}={}; Path=/s/{}; HttpOnly; SameSite=Lax",
        unlock_cookie_name(token),
        pct_encode(value),
        token
    )
}

/// Extract the plaintext share password from the `?password=` query
/// parameter or the urlencoded POST body (percent-decoded where needed).
/// The unlock cookie is not a plaintext source anymore — see
/// [`share_unlocked`].
fn share_password_supplied(req: &HttpRequest, body: &[u8]) -> Option<String> {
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
    None
}

/// The unlock cookie value this request carries, if any (percent-decoded).
fn unlock_cookie_from_request(req: &HttpRequest, token: &str) -> Option<String> {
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

/// Verify the unlock state of a share. Returns `Some(value)` when
/// unlocked — the stored password hash, which is the bearer token written
/// back into the unlock cookie — or `None` while locked.
///
/// The unlock cookie carries the stored Argon2 hash (percent-encoded) as a
/// bearer token, so the plaintext password no longer sits at rest in the
/// cookie jar (batch-2 item). Cookie verification is a direct comparison
/// against the stored hash; plaintext arriving via `?password=` or the
/// unlock form is verified against the Argon2 hash as before. A share
/// password change therefore invalidates previously issued cookies.
fn share_unlocked(
    req: &HttpRequest,
    body: &[u8],
    token: &str,
    password_hash: &Option<String>,
    config: &AppConfig,
) -> Option<String> {
    let hash = password_hash.as_ref()?;

    // Cookie bearer: compare the stored hash directly.
    if unlock_cookie_from_request(req, token).as_deref() == Some(hash) {
        return Some(hash.clone());
    }

    // Plaintext unlock (query or form): verify against the Argon2 hash.
    let plain = share_password_supplied(req, body)?;
    let verified = app_passwords::verify_app_password(&plain, hash);
    // Telemetry (Phase 2.2): an explicit plaintext unlock is a share_unlock
    // auth event, recorded as success or failure. Cookie-bearer continuations
    // above are deliberately not recorded — re-recording them would emit one
    // row per page view of an already-unlocked share. The username column
    // carries the share token (shares have no user identity), and `detail`
    // never includes the password itself.
    if let Some(handle) = req.app_data::<web::Data<telemetry::TelemetryHandle>>() {
        handle.record_auth_now(
            &telemetry::client_ip(req, config.auth.proxy_mode),
            token,
            "share_unlock",
            if verified { "success" } else { "failure" },
            "share password attempt",
            &telemetry::user_agent(req),
        );
    }
    verified.then(|| hash.clone())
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
    let (_owner_id, owner, rel_path, size_bytes, expires_at, downloads, password_hash, upload_only) =
        match result {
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
    let unlocked = share_unlocked(&req, &body, &token, &password_hash, config.get_ref());

    // D17 upload-only ("file drop"): the recipient may add files to the
    // shared folder but never list or download it. The landing page becomes
    // an upload form (the password form included when the link is
    // protected); `/children`, `/download` and `/download.zip` refuse
    // below. A file share collects uploads next to the shared file.
    if upload_only == 1 {
        let needs_password = password_hash.is_some() && unlocked.is_none();
        let mut response = render(ShareUploadTemplate {
            token: token.clone(),
            item_name: file_name,
            owner,
            needs_password,
            message: String::new(),
        });
        set_unlock_cookie(&mut response, &req, &token, &unlocked);
        return response;
    }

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
        && let Some(value) = unlocked.clone()
        && let Ok(header) =
            actix_web::http::header::HeaderValue::from_str(&unlock_cookie_value(token, &value))
    {
        response
            .headers_mut()
            .insert(actix_web::http::header::SET_COOKIE, header);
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
    let (_owner_id, owner, rel_path, _size, expires_at, _downloads, password_hash, upload_only) =
        row;
    if share_expired(&expires_at) {
        return AppError::Gone("this share link has expired".to_string()).error_response();
    }

    let root = storage::user_root(&config, &owner).join(&rel_path);
    if password_hash.is_some()
        && share_unlocked(&req, &[], &token, &password_hash, config.get_ref()).is_none()
    {
        // Locked: answer with a message fragment rather than a bare 403
        // that would leave an empty expanded folder in the page.
        return render(ShareEntriesTemplate {
            token,
            message: "This folder is password protected — open the share link to unlock it."
                .to_string(),
            entries: Vec::new(),
        });
    }

    // D17: an upload-only share never lists its contents — recipients get
    // the upload page, not the folder.
    if upload_only == 1 {
        return render(ShareEntriesTemplate {
            token,
            message: "This folder is upload-only — its contents are hidden.".to_string(),
            entries: Vec::new(),
        });
    }

    let rel = dir.dir.trim_matches('/').to_string();
    let target = match storage::resolve_within(&root, &rel).await {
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
    let (_owner_id, owner, rel_path, _size, expires_at, _downloads, password_hash, upload_only) =
        row;

    if share_expired(&expires_at) {
        return AppError::Gone("this share link has expired".to_string()).error_response();
    }
    // D17: an upload-only share accepts uploads but never serves downloads.
    if upload_only == 1 {
        return AppError::Forbidden("this share is upload-only".to_string()).error_response();
    }
    if password_hash.is_some()
        && share_unlocked(&req, &body, &token, &password_hash, config.get_ref()).is_none()
    {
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
        let target = match storage::resolve_within(&root, &rel).await {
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
                    .streaming(tokio_util::io::ReaderStream::with_capacity(
                        file.take(len),
                        256 * 1024,
                    ));
            }
        }
    }

    let file = match tokio::fs::File::open(abs).await {
        Ok(f) => f,
        Err(err) => return AppError::Io(err).error_response(),
    };
    response.streaming(tokio_util::io::ReaderStream::with_capacity(
        file,
        256 * 1024,
    ))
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
    let (_owner_id, owner, rel_path, _size, expires_at, _downloads, password_hash, upload_only) =
        row;

    if share_expired(&expires_at) {
        return AppError::Gone("this share link has expired".to_string()).error_response();
    }
    // D17: an upload-only share accepts uploads but never serves zips.
    if upload_only == 1 {
        return AppError::Forbidden("this share is upload-only".to_string()).error_response();
    }
    if password_hash.is_some()
        && share_unlocked(&req, &[], &token, &password_hash, config.get_ref()).is_none()
    {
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

/// `POST /s/{token}/upload` — D17 file drop: an anonymous multipart upload
/// into an upload-only share's drop folder.
///
/// The share must be upload-only (403 otherwise), unexpired (410) and, when
/// password-protected, unlocked — the multipart body is not parsed as a
/// form, so the unlock arrives as the unlock cookie set by the landing page
/// or as `?password=<pw> The bytes are staged and committed through the
/// authenticated upload pipeline ([`stage_multipart`] with a locked target,
/// then [`check_upload_quota`] and [`commit_upload`]) against the share
/// **owner's** files tree and quota. A folder share collects uploads into
/// the shared folder; a file share collects them next to the shared file.
pub async fn upload(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    token: web::Path<String>,
    mut multipart: actix_multipart::Multipart,
) -> HttpResponse {
    let token = token.into_inner();
    let result = async { lookup_share(pool.get_ref(), &token).await }.await;
    let (owner_id, owner, rel_path, _size, expires_at, _downloads, password_hash, upload_only) =
        match result {
            Ok(row) => row,
            Err(err) => return err.error_response(),
        };

    if upload_only != 1 {
        return AppError::Forbidden("this share accepts no uploads".to_string()).error_response();
    }
    if share_expired(&expires_at) {
        return AppError::Gone("this share link has expired".to_string()).error_response();
    }
    if password_hash.is_some()
        && share_unlocked(&req, &[], &token, &password_hash, config.get_ref()).is_none()
    {
        return AppError::Forbidden("this share is password protected".to_string())
            .error_response();
    }

    // The drop folder: the shared entry itself for a folder share, else the
    // shared file's parent (a file-drop link on a single file collects
    // uploads next to it). The owner's files tree is the source of truth.
    let owner_root = storage::user_root(&config, &owner);
    let share_path = owner_root.join(&rel_path);
    let drop_root = if std::fs::metadata(&share_path)
        .map(|m| m.is_dir())
        .unwrap_or(false)
    {
        share_path
    } else {
        share_path
            .parent()
            .unwrap_or(owner_root.as_path())
            .to_path_buf()
    };

    // Anonymous uploads are charged to the share owner's quota.
    let owner_user = match users::get_user_by_id(pool.get_ref(), &owner_id).await {
        Ok(Some(user)) => user,
        Ok(None) => {
            return AppError::NotFound("share owner is missing".to_string()).error_response();
        }
        Err(err) => return err.error_response(),
    };

    let mut scratch = StagingScratch::default();
    let result: Result<Vec<String>, AppError> = async {
        let upload = stage_multipart(
            &mut multipart,
            &owner_user,
            &owner_root,
            Some(&drop_root),
            &mut scratch,
        )
        .await?;
        check_upload_quota(&owner_user, upload.incoming, upload.overwritten)?;
        commit_upload(pool.get_ref(), &owner_user, &owner_root, &upload, &scratch).await
    }
    .await;

    // Mirror the authenticated upload handler's error path: a failed request
    // must not leave `.part` orphans behind (the client re-sends the whole
    // drop). On a partial commit the staging temps have already been renamed
    // onto their targets, so these removes are no-ops and the committed
    // files stay.
    if result.is_err() {
        for path in &scratch.staged {
            let _ = tokio::fs::remove_file(path).await;
        }
        prune_empty_staging_dirs(&scratch.staged, &drop_root);
    }

    match result {
        Ok(saved) => {
            if wants_json(&req) {
                return HttpResponse::Ok().json(serde_json::json!({
                    "ok": true,
                    "saved": saved,
                }));
            }
            let count = saved.len();
            let message = if count == 1 {
                "1 file uploaded.".to_string()
            } else {
                format!("{count} files uploaded.")
            };
            render(ShareUploadTemplate {
                token,
                item_name: storage::percent_decode(
                    rel_path.rsplit('/').next().unwrap_or(rel_path.as_str()),
                ),
                owner,
                needs_password: false,
                message,
            })
        }
        Err(err) => err.error_response(),
    }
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
