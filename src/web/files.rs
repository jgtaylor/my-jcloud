//! File actions for the web UI: listing, upload, download, thumbnails,
//! metadata, the inline editor and share management.
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use askama::Template;
use futures_util::StreamExt;
use jcloud_media::{cover_art, gather, media_kind};

use crate::auth::extractor::authenticate_ui;
use crate::auth::users::UserRow;
use crate::config::AppConfig;
use crate::error::AppError;
use crate::web::{
    quota_available_display, quota_over, quota_percent, render, size_display, ui_auth_error,
};
use crate::webdav::storage;

#[derive(Template)]
#[template(path = "files.html")]
struct FilesTemplate {
    user_name: String,
    user_display: String,
    is_admin: bool,
    active_nav: String,
    /// Directory the client-side tree auto-expands to on load (`?dir=`).
    initial_dir: String,
    used_display: String,
    quota_display: String,
    quota_percent: i64,
    /// Usage exceeds a finite quota — the sidebar bar renders red.
    over_quota: bool,
    quota_available_display: String,
}

/// Authenticated web context shared by every web handler.
///
/// Resolves the identity via the UI gate (Authelia headers, Basic app
/// passwords, or the local-login session cookie); `None` from the gate is
/// surfaced as `Unauthorized` so the caller redirects to `/login`.
pub(crate) async fn web_context(
    req: &HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
) -> Result<(UserRow, PathBuf), AppError> {
    match authenticate_ui(req.headers(), pool, config).await? {
        Some(user) => {
            let root = storage::user_root(config, &user.username);
            if !root.exists() {
                std::fs::create_dir_all(&root)?;
            }
            Ok((user, root))
        }
        None => Err(AppError::Unauthorized("login required".to_string())),
    }
}

/// Re-resolve the identity after a successful mutation (used to render a
/// fresh page from up-to-date quota/usage numbers).
async fn reauthenticate(
    req: HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
) -> Result<UserRow, AppError> {
    authenticate_ui(req.headers(), pool, config)
        .await?
        .ok_or_else(|| AppError::Unauthorized("login required".to_string()))
}

fn render_files(user: &UserRow, initial_dir: &str) -> HttpResponse {
    render(FilesTemplate {
        user_name: user.username.clone(),
        user_display: user.display_name.clone(),
        is_admin: user.role == "admin",
        active_nav: "files".to_string(),
        initial_dir: initial_dir.to_string(),
        used_display: size_display(user.used_bytes),
        quota_display: size_display(user.quota_bytes),
        quota_percent: quota_percent(user.used_bytes, user.quota_bytes),
        over_quota: quota_over(user.used_bytes, user.quota_bytes),
        quota_available_display: quota_available_display(user.used_bytes, user.quota_bytes),
    })
}

/// Mutations answer with JSON when the client asks for it (`Accept:
/// application/json`); the tree UI uses this for its fetch calls, while the
/// classic form posts (and the test suite) keep the HTML rendering.
pub(crate) fn wants_json(req: &HttpRequest) -> bool {
    req.headers()
        .get("Accept")
        .and_then(|v| v.to_str().ok())
        .map(|accept| accept.contains("application/json"))
        .unwrap_or(false)
}

/// Auth failure for JSON-capable endpoints: the plain 401 that `AppError`
/// already renders as JSON, instead of the 302-to-login the HTML pages use.
pub(crate) fn auth_error(err: AppError, req: &HttpRequest) -> HttpResponse {
    if wants_json(req) {
        err.error_response()
    } else {
        ui_auth_error(err, req)
    }
}

/// Decode one request-supplied relative path exactly once.
///
/// Query and form parameters are already decoded by actix (it runs
/// `form_urlencoded` on them), so handlers pass those through untouched;
/// multipart `dir`/`dname` fields arrive raw and the UI sends them
/// `encodeURIComponent`-encoded, so this is the single decode point for
/// them. Either way a path component containing a literal `%XX` survives —
/// the old layering decoded query/form values two-to-three times and the
/// multipart `dir` zero times, so `notes%20final`-style names mis-resolved
/// (errors-audit finding 2 / triage #9).
fn decode_rel(raw: &str) -> String {
    storage::percent_decode(raw).trim_matches('/').to_string()
}

/// Jail-resolve an already-decoded relative path. `rel` arrives decoded by
/// its transport boundary (actix for query/form params via the handlers'
/// untouched values, `decode_rel` for multipart fields) — this function
/// only resolves, never decodes, so decoding happens exactly once.
fn resolve_dir(root: &Path, rel: &str) -> Result<PathBuf, AppError> {
    // The shared normalise-first resolver (webdav::storage) rejects `..`
    // lexically and canonicalises the nearest existing ancestor, so paths
    // that do not exist yet cannot escape the jail (SEC-ARCH review #2).
    storage::resolve_within(root, rel.trim_matches('/'))
}

/// Sanitize a client-supplied relative path into safe `/`-separated
/// segments: empty segments, `.` and `..` are dropped (so a hostile
/// `../secret` cannot escape the jail, and Windows-style `\` separators are
/// normalized). Returns `""` when nothing survives.
fn sanitize_rel_path(raw: &str) -> String {
    raw.split(['/', '\\'])
        .filter(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
        .collect::<Vec<_>>()
        .join("/")
}

/// `GET /files?dir=<rel>` — renders the tree-view shell; the tree itself is
/// populated client-side from `/files/tree`.
pub async fn list(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    dir: web::Query<DirQuery>,
) -> HttpResponse {
    let dir = dir.dir.clone();
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, root)) => {
            // actix already decoded `dir` (form_urlencoded); pass it through
            // untouched — one decode per transport boundary (triage #9).
            let rel = dir.trim_matches('/').to_string();
            match resolve_dir(&root, &rel) {
                Ok(_dir_path) => render_files(&user, &rel),
                Err(err) => err.error_response(),
            }
        }
        Err(err) => ui_auth_error(err, &req),
    }
}

/// `GET /files/download?file=<rel>`
pub async fn download(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    file: web::Query<FileQuery>,
) -> HttpResponse {
    let rel = file.file.trim_matches('/').to_string();
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((_user, root)) => {
            // Through the shared jail resolver (SEC-ARCH review #1): without
            // it, `?file=../../../db/session_secret` read the HMAC key and
            // any user could stream any other user's files.
            let abs = match storage::resolve_within(&root, &rel) {
                Ok(p) => p,
                Err(err) => return err.error_response(),
            };
            let meta = match std::fs::metadata(&abs) {
                Ok(m) => m,
                Err(e) => return storage::fs_error(e, &abs).error_response(),
            };
            if meta.is_dir() {
                return AppError::NotFound("download expects a file".to_string()).error_response();
            }
            let content_type = storage::mime_for(&abs);
            let total = meta.len();
            // ETag + Last-Modified so repeat downloads (and range resumes
            // after an interrupt) can be validated instead of re-transferred.
            let etag = storage::etag_of(&abs).await.unwrap_or_default();
            if !etag.is_empty()
                && let Some(inm) = req
                    .headers()
                    .get("If-None-Match")
                    .and_then(|v| v.to_str().ok())
                && crate::webdav::handlers::etag_list_matches(inm, &etag)
            {
                let mut response = HttpResponse::NotModified();
                response
                    .insert_header(("ETag", etag))
                    .insert_header(("Last-Modified", storage::http_date(&meta)));
                return response.finish();
            }
            let disposition = if file.inline == "1" {
                "inline"
            } else {
                "attachment"
            };
            let mut response = HttpResponse::Ok();
            response.content_type(content_type.clone()).insert_header((
                "Content-Disposition",
                format!(
                    "{}; filename=\"{}\"",
                    disposition,
                    // Escape quotes so a crafted filename cannot break
                    // out of the header value.
                    abs.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .replace('"', "\\\"")
                ),
            ));
            if file.inline == "1" && storage::inline_xss_risk(&content_type) {
                // Uploaded HTML/SVG rendered in the app origin: a script-less
                // CSP kills the stored XSS without breaking previews
                // (SEC-ARCH review #7).
                response.insert_header(("Content-Security-Policy", storage::INLINE_XSS_CSP));
            }
            response
                .insert_header(("ETag", etag))
                .insert_header(("Last-Modified", storage::http_date(&meta)))
                .insert_header(("Accept-Ranges", "bytes"))
                .insert_header(("Content-Length", total));
            // Byte-range support so interrupted browser downloads can resume.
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
                        response.insert_header((
                            "Content-Range",
                            format!("bytes {start}-{end}/{total}"),
                        ));
                        response.insert_header(("Content-Length", len));
                        let mut file = match tokio::fs::File::open(&abs).await {
                            Ok(f) => f,
                            Err(err) => return AppError::Io(err).error_response(),
                        };
                        use tokio::io::{AsyncReadExt, AsyncSeekExt};
                        if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
                            return AppError::Internal("range seek failed".into()).error_response();
                        }
                        return response
                            .status(actix_web::http::StatusCode::PARTIAL_CONTENT)
                            .streaming(tokio_util::io::ReaderStream::new(file.take(len)));
                    }
                }
            }
            match tokio::fs::File::open(&abs).await {
                Ok(tokio_file) => {
                    Ok(response.streaming(tokio_util::io::ReaderStream::new(tokio_file)))
                }
                Err(err) => Err(AppError::Io(err)),
            }
            .error_response_fallback()
        }
        Err(err) => ui_auth_error(err, &req),
    }
}

/// Small helper so the Ok/Err branches above stay readable.
trait ResponseResult {
    fn error_response_fallback(self) -> HttpResponse;
}
impl ResponseResult for Result<HttpResponse, AppError> {
    fn error_response_fallback(self) -> HttpResponse {
        match self {
            Ok(response) => response,
            Err(err) => err.error_response(),
        }
    }
}

/// Query params for `GET /files` and `GET /files/tree` — the directory
/// being listed (percent-encoded; jail-checked server-side).
#[derive(serde::Deserialize)]
pub struct DirQuery {
    #[serde(default)]
    dir: String,
}

/// Query params for `GET /files/download`, `/files/meta`, `/files/details`
/// and `/files/edit` — the target file, plus the `inline` flag that serves
/// media in place instead of downloading.
#[derive(serde::Deserialize)]
pub struct FileQuery {
    #[serde(default)]
    file: String,
    /// `inline=1` — serve with `Content-Disposition: inline` so media
    /// elements (and images) render in place instead of triggering a
    /// download. Range requests still apply, which video seeking needs.
    #[serde(default)]
    inline: String,
}

/// Body of `POST /files/mkdir` — the parent directory and new folder name.
#[derive(serde::Deserialize)]
pub struct MkdirForm {
    #[serde(default)]
    dir: String,
    name: String,
}

/// Body of `POST /files/delete` — the directory and the file/folder to
/// move to the trashbin.
#[derive(serde::Deserialize)]
pub struct DeleteForm {
    #[serde(default)]
    dir: String,
    name: String,
}

/// `POST /files/mkdir`
pub async fn mkdir(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<MkdirForm>,
) -> HttpResponse {
    let name = form.name.trim();
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return AppError::BadRequest(
            "folder name must not be empty, contain '/', or be '.' / '..'".to_string(),
        )
        .error_response();
    }
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, root)) => {
            let dir = form.dir.trim_matches('/').to_string();
            let parent = resolve_dir(&root, &dir);
            let result: Result<(), AppError> = async {
                let parent = parent?;
                let target = parent.join(name);
                if target.exists() {
                    return Err(AppError::Conflict(format!("'{name}' already exists")));
                }
                std::fs::create_dir(&target)?;
                crate::webdav::storage::sync_entry(pool.get_ref(), &user.id, &root, &target)
                    .await?;
                Ok(())
            }
            .await;
            match result {
                Ok(()) => {
                    if wants_json(&req) {
                        return HttpResponse::Ok()
                            .json(serde_json::json!({"ok": true, "name": name, "dir": dir}));
                    }
                    render_files(&user, &dir)
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

/// `POST /files/rename` — rename an entry within its parent directory.
///
/// Renames on disk, then re-points the index: the old `files_metadata` row
/// is removed, the new path is synced, and both sides' ancestor ETags
/// propagate. Quota is untouched (same bytes). JSON mode:
/// `{"ok":true,"from":…,"to":…,"rel":…}`; HTML mode: the files page.
/// Body of `POST /files/rename` — the directory, old name and new name.
#[derive(serde::Deserialize)]
pub struct RenameForm {
    #[serde(default)]
    dir: String,
    from: String,
    to: String,
}

/// `POST /files/rename` — rename an entry within its parent directory.
///
/// See [`RenameForm`] for the request shape. Renames on disk, re-points the
/// metadata index, propagates ETags on both sides and re-points any public
/// shares that referenced the old path. JSON clients get
/// `{"ok":true,…}`; the browser gets the files page back.
pub async fn rename(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<RenameForm>,
) -> HttpResponse {
    let from = form.from.trim();
    let to = form.to.trim();
    if from.is_empty() || to.is_empty() {
        return AppError::BadRequest("'from' and 'to' must not be empty".to_string())
            .error_response();
    }
    // Single-level renames only (the UI prompts for a name); a path or a
    // dot-segment would make the old/new relative paths ambiguous.
    for value in [from, to] {
        if value.contains('/') || value == "." || value == ".." {
            return AppError::BadRequest(format!(
                "'{value}' must be a single name (no '/' or '.' segments)"
            ))
            .error_response();
        }
    }
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, root)) => {
            let result: Result<String, AppError> = async {
                let dir = form.dir.trim_matches('/');
                let base = if dir.is_empty() {
                    root.to_path_buf()
                } else {
                    resolve_dir(&root, dir)?
                };
                let source = base.join(from);
                if !source.exists() {
                    return Err(AppError::NotFound(format!("'{from}' not found")));
                }
                let dest = base.join(to);
                if dest.exists() {
                    return Err(AppError::Conflict(format!("'{to}' already exists")));
                }
                std::fs::rename(&source, &dest)?;
                let join = |name: &str| {
                    if dir.is_empty() {
                        name.to_string()
                    } else {
                        format!("{dir}/{name}")
                    }
                };
                let old_rel = join(from);
                let new_rel = join(to);
                // Shares on the renamed item (and inside it, for a directory
                // rename) would cascade-delete with the old index rows;
                // re-insert them against the new paths after the re-sync.
                let shares = storage::snapshot_shares(pool.get_ref(), &user.id, &old_rel).await?;
                storage::remove_metadata(pool.get_ref(), &user.id, &old_rel).await?;
                if dest.is_dir() {
                    // A directory rename moves every descendant's path;
                    // re-index the whole tree so their rows follow (the old
                    // rows were just removed, so nothing stale survives).
                    storage::sync_tree(pool.get_ref(), &user.id, &root).await?;
                } else {
                    storage::sync_entry(pool.get_ref(), &user.id, &root, &dest).await?;
                }
                // triage #10: the share rows were already cascade-deleted by
                // `remove_metadata` above; a failed re-insertion used to
                // vanish silently. Surface it — the rename has landed, but
                // the caller must learn the public link is gone.
                storage::restore_shares(pool.get_ref(), &user.id, &shares, &old_rel, &new_rel)
                    .await?;
                storage::propagate_etags(pool.get_ref(), &user.id, &root, &old_rel).await?;
                Ok(new_rel)
            }
            .await;
            match result {
                Ok(new_rel) => {
                    if wants_json(&req) {
                        return HttpResponse::Ok().json(serde_json::json!({
                            "ok": true,
                            "from": from,
                            "to": to,
                            "rel": new_rel,
                        }));
                    }
                    match reauthenticate(req, pool.get_ref(), &config).await {
                        Ok(user) => render_files(&user, &form.dir),
                        Err(err) => err.error_response(),
                    }
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

/// `POST /files/delete`
pub async fn delete(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<DeleteForm>,
) -> HttpResponse {
    // `name` is joined straight onto the (jailed) parent directory, and
    // `move_to_trash` *renames* the target — so without validation a crafted
    // `name=../../<victim>/files/secret` relocated another user's file into
    // the attacker's trashbin (SEC-ARCH review #3).
    let name = form.name.trim().to_string();
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return AppError::BadRequest(
            "entry name must be a single name (no '/' or '.' segments)".to_string(),
        )
        .error_response();
    }
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, root)) => {
            let dir = form.dir.trim_matches('/').to_string();
            let result: Result<(), AppError> = async {
                let parent = resolve_dir(&root, &dir)?;
                let target = parent.join(&name);
                // triage #13: existence gate via the shared translator —
                // ENOENT → 404 (the entry is gone), other io errors surface
                // instead of collapsing into a misleading "not found".
                std::fs::metadata(&target).map_err(|e| storage::fs_error(e, &target))?;
                let rel = if dir.is_empty() {
                    name.clone()
                } else {
                    format!("{dir}/{name}")
                };
                // Soft delete (D1): move to the trashbin instead of erasing;
                // bytes keep counting toward quota until restore/purge.
                crate::webdav::trashbin::move_to_trash(
                    pool.get_ref(),
                    &user,
                    &config,
                    &root,
                    &rel,
                    &target,
                )
                .await?;
                Ok(())
            }
            .await;
            match result {
                Ok(()) => {
                    if wants_json(&req) {
                        return HttpResponse::Ok().json(serde_json::json!({
                            "ok": true,
                            "name": name,
                            "trashed": true,
                        }));
                    }
                    match reauthenticate(req, pool.get_ref(), &config).await {
                        Ok(user) => render_files(&user, &dir),
                        Err(err) => err.error_response(),
                    }
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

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
                let file_id: Option<i64> = sqlx::query_scalar(
                    "SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?",
                )
                .bind(&user.id)
                .bind(&rel)
                .fetch_optional(pool.get_ref())
                .await?;
                let file_id = file_id
                    .ok_or_else(|| AppError::NotFound(format!("'{rel}' is not indexed yet")))?;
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
                sqlx::query(
                    "INSERT INTO public_shares (id, token, user_id, file_id, password_hash, \
                     expires_at, seq, created_at) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(&id)
                .bind(&token)
                .bind(&user.id)
                .bind(file_id)
                .bind(password_hash)
                .bind(expires_at)
                .bind(seq)
                .bind(crate::auth::users::now_utc())
                .execute(pool.get_ref())
                .await?;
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

/// Remove the staging directories the upload created under its target:
/// each staged file lives at `target/.{first-segment}/{rest}/<name>.<nanos>.part`,
/// so every directory between the target and the staged file is staging
/// (the first segment is hidden, deeper segments keep their user-chosen
/// names). Only directories that are now empty are removed, deepest first
/// so a parent becomes empty before its turn. A directory still holding
/// content — user content merged with staging, or another in-flight upload's
/// files — is left alone (its rmdir fails on ENOTEMPTY).
fn prune_empty_staging_dirs(staged: &[PathBuf], target: &Path) {
    let mut dirs: Vec<&Path> = Vec::new();
    for p in staged {
        let mut dir = p.parent();
        while let Some(d) = dir {
            if d == target {
                break;
            }
            dirs.push(d);
            dir = d.parent();
        }
    }
    dirs.sort_unstable_by_key(|d| std::cmp::Reverse(d.components().count()));
    dirs.dedup();
    for dir in dirs {
        let empty = std::fs::read_dir(dir)
            .map(|mut it| it.next().is_none())
            .unwrap_or(false);
        if empty {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// Record the parent directory of a just-upserted entry (if any and not yet
/// tracked) so the upload commit can propagate ETags once per touched
/// directory instead of once per entry.
fn track_touched_parent(touched: &mut Vec<String>, root: &Path, abs: &Path) {
    if let Ok(rel) = abs.strip_prefix(root)
        && let Some(parent) = rel.parent()
        && !parent.as_os_str().is_empty()
    {
        let p = parent.to_string_lossy().to_string();
        if !touched.contains(&p) {
            touched.push(p);
        }
    }
}

/// `POST /files/upload` — multipart upload into a directory.
///
/// The `dir` field travels inside the multipart body (the tree UI's XHR and
/// the classic upload form both encode it first), so it is consumed from the
/// stream before the file fields. Each `file` field is paired positionally
/// with an `mtime` field (epoch seconds, `File.lastModified`), which the
/// server restores on disk before indexing. JSON clients (`Accept:
/// application/json`, used by the tree UI's drag-and-drop) get
/// `{"ok":true,"dir":…,"saved":[…]}`; HTML clients get the rendered page.
///
/// **Directory trees:** a `file` field's *filename* may carry a relative path
/// (`filename="Photos/2024/beach.jpg"`, as the tree UI sends when a whole
/// folder is dropped). Intermediate directories are created on demand and
/// indexed; the response's `saved` entries then contain those relative paths.
/// Empty folders (which carry no file bytes) travel as `dname` fields with a
/// relative path; each is created and indexed too. A plain filename
/// (`filename="note.md"`) behaves exactly as before.
pub async fn upload(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    mut multipart: actix_multipart::Multipart,
) -> HttpResponse {
    let ctx = match web_context(&req, pool.get_ref(), &config).await {
        Ok(ctx) => ctx,
        Err(err) => return auth_error(err, &req),
    };
    let (user, root) = ctx;

    // Every staging file created during this request, so one cleanup on the
    // error path can remove them all: a request that dies mid-stream (client
    // cancel, stalled transfer, EOF without the closing boundary) would
    // otherwise orphan its `.part` files — and a re-index in between would
    // then index them as real files. The staging *directories* created
    // between the upload target and those files are pruned by the same
    // cleanup, which needs the target as the walk's boundary.
    let mut staged: Vec<PathBuf> = Vec::new();
    let mut target_dir: Option<PathBuf> = None;

    let result: Result<(Vec<String>, String), AppError> = async {
        let mut dir = String::new();
        // Browsers cannot put per-file metadata in a multipart body except as
        // extra fields, so the template sends one `mtime` (epoch seconds,
        // `File.lastModified`) per file; pair them with written files by order.
        let mut mtimes: Vec<String> = Vec::new();
        // File parts stream to staging temp files next to their final paths
        // (O(1) RAM per request) and commit via rename only after the quota
        // check passes, so an over-quota upload leaves no partial state.
        let mut files: Vec<(String, PathBuf, PathBuf, i64)> = Vec::new();
        // Empty-folder markers (`dname` fields), created + indexed after the
        // file writes so directory etags reflect any files inside them.
        let mut dnames: Vec<PathBuf> = Vec::new();
        // Overwritten bytes of every target come off the books (same
        // accounting as the DAV PUT path); `incoming_so_far` accumulates the
        // bytes streamed this request for the mid-stream quota check.
        let mut overwritten: i64 = 0;
        let mut incoming_so_far: i64 = 0;
        while let Some(field) = multipart.next().await {
            let mut field = field.map_err(|e| AppError::BadRequest(e.to_string()))?;
            let disposition_name = field
                .content_disposition()
                .and_then(|cd| cd.get_name().map(str::to_string));
            let disposition_filename = field
                .content_disposition()
                .and_then(|cd| cd.get_filename().map(str::to_string));
            match disposition_name.as_deref() {
                Some("dir") | Some("mtime") | Some("dname") => {
                    // Non-file fields are tiny; buffer them.
                    let mut buf = Vec::new();
                    while let Some(chunk) = field.next().await {
                        let chunk = chunk.map_err(|e| AppError::Internal(e.to_string()))?;
                        buf.extend_from_slice(&chunk);
                    }
                    match disposition_name.as_deref() {
                        Some("dir") => {
                            // The UI sends `dir`/`dname` percent-encoded (the
                            // query/form paths already arrive actix-decoded);
                            // decode exactly once here — the single decode
                            // point for multipart fields (triage #9).
                            dir = decode_rel(&String::from_utf8_lossy(&buf));
                            target_dir = Some(resolve_dir(&root, &dir)?);
                        }
                        Some("mtime") => {
                            mtimes.push(String::from_utf8_lossy(&buf).trim().to_string());
                        }
                        _ => {
                            let target_dir = target_dir.as_ref().ok_or_else(|| {
                                AppError::BadRequest("'dir' field missing".to_string())
                            })?;
                            let rel =
                                sanitize_rel_path(&decode_rel(&String::from_utf8_lossy(&buf)));
                            if rel.is_empty() {
                                continue;
                            }
                            let path = target_dir.join(&rel);
                            if !dnames.contains(&path) {
                                dnames.push(path);
                            }
                        }
                    }
                }
                Some("file") => {
                    let target_dir = target_dir
                        .as_ref()
                        .ok_or_else(|| AppError::BadRequest("'dir' field missing".to_string()))?
                        .clone();
                    let raw_name = disposition_filename.unwrap_or_else(|| "upload.bin".to_string());
                    // Accept relative paths so a dropped folder tree lands
                    // with its structure intact; plain names behave as before.
                    let file_name = sanitize_rel_path(&raw_name);
                    if file_name.is_empty() {
                        // Still drain the field so the multipart stream stays aligned.
                        while let Some(chunk) = field.next().await {
                            let _ = chunk;
                        }
                        continue;
                    }
                    let path = target_dir.join(&file_name);
                    // triage E11: only a missing target counts as zero
                    // overwritten bytes; a real stat failure must not
                    // silently under-count the overwrite in the quota math.
                    overwritten += match std::fs::metadata(&path) {
                        Ok(m) => m.len() as i64,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
                        Err(e) => return Err(storage::fs_error(e, &path)),
                    };
                    // Stream to a staging temp file beside the destination:
                    // one chunk in memory at a time instead of the whole file.
                    // The staged name embeds the (possibly relative) file
                    // name, so its first path segment may be a hidden
                    // directory (e.g. `.Invoices/`) that does not exist yet.
                    let nanos = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_nanos())
                        .unwrap_or(0);
                    let tmp = target_dir.join(format!(".{file_name}.{nanos}.part"));
                    if let Some(parent) = tmp.parent()
                        && !parent.exists()
                    {
                        std::fs::create_dir_all(parent)?;
                    }
                    let mut tmp_file = tokio::fs::File::create(&tmp).await?;
                    staged.push(tmp.clone());
                    let mut written: i64 = 0;
                    let quota_hit = loop {
                        match field.next().await {
                            Some(Ok(chunk)) => {
                                written += chunk.len() as i64;
                                incoming_so_far += chunk.len() as i64;
                                if user.quota_bytes >= 0
                                    && user.used_bytes + incoming_so_far - overwritten
                                        > user.quota_bytes
                                {
                                    break true;
                                }
                                use tokio::io::AsyncWriteExt;
                                tmp_file.write_all(&chunk).await?;
                                // Ordering fix, same as the DAV PUT path.
                                tmp_file.flush().await?;
                            }
                            Some(Err(e)) => {
                                drop(tmp_file);
                                return Err(AppError::Internal(e.to_string()));
                            }
                            None => break false,
                        }
                    };
                    drop(tmp_file);
                    if quota_hit {
                        // 507: reject before any commit; the error-path
                        // cleanup below drops every staging file.
                        return Err(AppError::InsufficientStorage(format!(
                            "upload exceeds quota (limit {} bytes, {} used)",
                            user.quota_bytes, user.used_bytes
                        )));
                    }
                    files.push((file_name, path, tmp, written));
                }
                _ => {
                    while let Some(chunk) = field.next().await {
                        let _ = chunk;
                    }
                }
            }
        }
        if files.is_empty() && dnames.is_empty() {
            return Err(AppError::BadRequest("no file received".to_string()));
        }

        // Final quota check (D3): the incoming bytes must fit once the
        // overwritten bytes of every target are accounted for. Overwrites
        // that shrink a file may pass even when the user is already over
        // quota.
        let incoming: i64 = files.iter().map(|(_, _, _, w)| *w).sum();
        if user.quota_bytes >= 0 && user.used_bytes + incoming - overwritten > user.quota_bytes {
            return Err(AppError::InsufficientStorage(format!(
                "upload of {incoming} bytes exceeds quota (limit {} bytes, {} used)",
                user.quota_bytes, user.used_bytes
            )));
        }

        // Commit the staged files now that quota is guaranteed: rename each
        // temp over its final path (same directory, so atomic).
        let mut saved: Vec<String> = Vec::new();
        let mut saved_paths: Vec<PathBuf> = Vec::new();
        for (file_name, path, tmp, _) in &files {
            if let Some(parent) = path.parent()
                && !parent.exists()
            {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::rename(tmp, path).map_err(|e| {
                let _ = std::fs::remove_file(tmp);
                AppError::Io(e)
            })?;
            saved.push(file_name.clone());
            saved_paths.push(path.clone());
        }
        // The renames emptied the staging directories created for this
        // upload (the first path segment of each relative file name, e.g.
        // `.2025/`, plus any intermediate segments): remove them so a
        // successful upload leaves nothing behind. `target_dir` is always
        // `Some` here — a file can only be staged after `dir` was seen — but
        // the root is the conservative boundary if that ever changes.
        prune_empty_staging_dirs(&staged, target_dir.as_deref().unwrap_or(&root));
        for path in &dnames {
            std::fs::create_dir_all(path)?;
        }
        // Restore the client-supplied modification times before indexing, so
        // stored etags and `ls -l`/PROPFIND reflect the source file, not the
        // upload clock.
        // triage E10: warn instead of silently zip-truncating the pair list
        // when the client sent a different number of mtimes than files.
        if saved_paths.len() != mtimes.len() {
            tracing::warn!(
                files = saved_paths.len(),
                mtimes = mtimes.len(),
                "upload mtime/file count mismatch; applying the overlapping prefix only"
            );
        }
        for (path, m) in saved_paths.iter().zip(mtimes.iter()) {
            if let Ok(secs) = m.parse::<i64>() {
                let st = if secs >= 0 {
                    std::time::SystemTime::UNIX_EPOCH
                        .checked_add(std::time::Duration::from_secs(secs as u64))
                } else {
                    std::time::SystemTime::UNIX_EPOCH
                        .checked_sub(std::time::Duration::from_secs((-secs) as u64))
                };
                if let Some(st) = st
                    && let Ok(file) = std::fs::File::open(path)
                {
                    let _ = file.set_times(std::fs::FileTimes::new().set_modified(st));
                }
            }
        }
        // Upsert rows without per-entry propagation: each file's propagate
        // used to re-read every sibling of its directory and rewrite the
        // directory ETag — O(files × children) per drop, and every file
        // changes the digest, so nothing short-circuited. One bottom-up pass
        // per touched directory afterwards converges to the same ETags.
        let mut touched: Vec<String> = Vec::new();
        for path in &saved_paths {
            // Index the committed path, not a re-join of `dir` onto root: the
            // re-join used the raw multipart value, so a name containing `%`
            // indexed a path that was never committed (503 after the bytes
            // were written — triage #9).
            crate::webdav::storage::sync_entry_row(pool.get_ref(), &user.id, &root, path).await?;
            track_touched_parent(&mut touched, &root, path);
        }
        // Index empty folders (their etag is the digest of no children).
        for dir_path in &dnames {
            crate::webdav::storage::sync_entry_row(pool.get_ref(), &user.id, &root, dir_path)
                .await?;
            track_touched_parent(&mut touched, &root, dir_path);
        }
        // Deepest directories first: each pass refreshes the directory and
        // settles its ancestors; later passes find the digests unchanged and
        // stop immediately. Intermediate directories of this upload get their
        // rows from the refresh's create-if-missing branch, as before.
        touched.sort_by_key(|d| std::cmp::Reverse(d.matches('/').count()));
        for d in &touched {
            crate::webdav::storage::propagate_dir_etags(pool.get_ref(), &user.id, &root, d).await?;
        }
        // Net delta: replaced bytes of overwritten files come off the books,
        // so an overwrite can neither inflate nor deflate `used_bytes`.
        crate::webdav::storage::adjust_used_bytes(pool.get_ref(), &user.id, incoming - overwritten)
            .await?;
        Ok((saved, dir))
    }
    .await;

    // A failed request must not leave `.part` orphans behind (the client
    // re-sends the whole drop). On a partial commit the staging temps have
    // already been renamed onto their targets, so these removes are no-ops
    // and the committed files stay.
    if result.is_err() {
        for p in &staged {
            let _ = tokio::fs::remove_file(p).await;
        }
        // The deletions emptied the staging directories: same cleanup, so an
        // aborted upload leaves no staging dirs behind either.
        if let Some(target) = target_dir.as_deref() {
            prune_empty_staging_dirs(&staged, target);
        }
    }

    match result {
        Ok((saved, dir)) => {
            if wants_json(&req) {
                return HttpResponse::Ok().json(serde_json::json!({
                    "ok": true,
                    "dir": dir,
                    "saved": saved,
                }));
            }
            match reauthenticate(req, pool.get_ref(), &config).await {
                Ok(user) => render_files(&user, &dir),
                Err(err) => err.error_response(),
            }
        }
        Err(err) => err.error_response(),
    }
}

// ---------------------------------------------------------------------------
// JSON endpoints backing the client-side file tree (E1)
// ---------------------------------------------------------------------------

/// Largest text file the in-browser editor accepts (2 MiB).
pub const EDIT_MAX_BYTES: i64 = 2 * 1024 * 1024;

/// Maximum *urlencoded* body size `POST /files/edit` will accept.
///
/// The editor posts `file=<rel>&content=<text>` with
/// `encodeURIComponent`, whose worst-case expansion is 3× (every byte →
/// `%XX`), so this must cover `EDIT_MAX_BYTES` at full expansion plus
/// envelope overhead. actix-web's `FormConfig` defaults to 32 KiB
/// (`actix-web-4.23.0/src/types/form.rs`), which silently capped saves far
/// below the advertised editor limit (errors-audit finding 1 / triage #8):
/// any text file between ~32 KiB and 2 MiB opened, rendered, and then
/// failed on save with a bare 413. Set per-route in `main.rs` via
/// `web::FormConfig::default().limit(EDIT_FORM_MAX_BODY)`.
pub const EDIT_FORM_MAX_BODY: usize = 3 * 2 * 1024 * 1024 + 64 * 1024;

/// Last-modified time of a path as Unix epoch seconds (0 when unknown).
fn mtime_epoch(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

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
        let dir_path = resolve_dir(&root, &rel)?;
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

/// Application mimetypes the web editor treats as text alongside the
/// `text/*` family. Shared with the direct-editing OCS API so the
/// official clients only offer "Open in Text" for files that really
/// open in the editor.
pub(crate) const TEXTUAL_MIMES: &[&str] = &[
    "application/json",
    "application/xml",
    "application/javascript",
    "application/x-sh",
    "application/yaml",
];

/// Whether a file is a reasonable candidate for the in-browser text editor.
pub(crate) fn is_textual(name: &str, mime: &str) -> bool {
    if mime.starts_with("text/") {
        return true;
    }
    TEXTUAL_MIMES.contains(&mime) || matches!(
        name.rsplit_once('.')
            .map(|(_, ext)| ext.to_lowercase())
            .as_deref(),
        Some(
            "txt"
                | "md"
                | "markdown"
                | "json"
                | "xml"
                | "yml"
                | "yaml"
                | "toml"
                | "ini"
                | "cfg"
                | "conf"
                | "log"
                | "csv"
                | "tsv"
                | "rst"
                | "html"
                | "css"
                | "js"
                | "ts"
                | "py"
                | "rs"
                | "go"
                | "java"
                | "c"
                | "cpp"
                | "h"
                | "hpp"
                | "sh"
                | "sql"
                | "php"
                | "rb"
        )
    )
}

/// Server-side thumbnails (D26). Images are decoded and downscaled; audio
/// files with embedded cover art run through the same path. Results are
/// cached as JPEG under `<data_dir>/thumbs/` keyed by
/// (rel-path hash, mtime, size, width), so edits invalidate the entry
/// naturally. Video frame grabs arrive with the ffmpeg follow-up.
const THUMB_MIN: u32 = 32;
const THUMB_MAX: u32 = 2048;
const THUMB_DEFAULT: i64 = 240;

/// Query params for `GET /files/thumb` — the target file and requested
/// thumbnail width.
#[derive(serde::Deserialize)]
pub struct ThumbQuery {
    #[serde(default)]
    file: String,
    /// Requested width in pixels; clamped to 32..=2048 (default 240).
    #[serde(default)]
    w: Option<i64>,
}

/// Deterministic FNV-1a hash of the relative path — a cache-key fragment that
/// stays stable across restarts (unlike a per-process-seeded hash).
fn thumb_key(rel: &str, mtime: i64, size: i64, w: u32) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in rel.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}-{mtime}-{size}-{w}")
}

/// Per-user cache partition: the cache key is built from the file path, but
/// two accounts with identical rsync'd paths (same mtime + size) must not
/// serve each other's thumbnails. Partition the cache directory by a hash of
/// the user id instead.
fn thumb_partition(user_id: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in user_id.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Single-flight guards: at most one in-flight decode per cache key, so a
/// burst of parallel thumb requests (the grid view fires one per visible
/// row) decodes each image once instead of N times.
static THUMB_FLIGHTS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
> = std::sync::OnceLock::new();

fn thumb_flight(key: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let map = THUMB_FLIGHTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(key.to_string())
        .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// What the thumb endpoint serves: the JPEG bytes plus their cache key as
/// the ETag (the key changes whenever rel/mtime/size/width change, so it is
/// a valid content validator).
struct ThumbServed {
    etag: String,
    bytes: Vec<u8>,
}

/// `GET /files/thumb?file=<rel>&w=<px>` — cached JPEG thumbnail for the
/// details box and the media page. 404s for missing files, directories,
/// non-media types, and audio without cover art; the caller hides the image.
///
/// The cached copy is checked BEFORE the source file is read (the old order
/// read the whole source on every request even when the thumbnail was
/// cached — a 1 GB image re-read per grid poll). Repeat requests validate
/// through `If-None-Match` and get 304s.
pub async fn thumb(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    file: web::Query<ThumbQuery>,
) -> HttpResponse {
    // triage E12: clamp in the wide (i64) domain — casting first would wrap
    // negative or huge widths into the valid range instead of clamping.
    let width = file
        .w
        .unwrap_or(THUMB_DEFAULT)
        .clamp(THUMB_MIN as i64, THUMB_MAX as i64) as u32;
    serve_thumb(
        req,
        pool,
        config,
        file.file.trim_matches('/').to_string(),
        width,
    )
    .await
}

/// Parse a jcloud-media `Duration` metadata value ("H:MM:SS" or "M:SS")
/// into seconds. `None` on anything unparseable.
fn parse_duration_secs(value: &str) -> Option<f64> {
    let nums: Vec<f64> = value
        .split(':')
        .filter_map(|p| p.trim().parse().ok())
        .collect();
    match nums.len() {
        3 => Some(nums[0] * 3600.0 + nums[1] * 60.0 + nums[2]),
        2 => Some(nums[0] * 60.0 + nums[1]),
        1 => Some(nums[0]),
        _ => None,
    }
}

/// One representative video frame as JPEG via the system `ffmpeg`
/// (debian/control Recommends; absent ffmpeg → the caller's error
/// mapping degrades the grid to a placeholder, as before). Seeks to ~10%
/// of the container duration (jcloud-media metadata) so the frame skips
/// the fade-in; 1s when the duration is unknown or unparseable.
fn video_frame_jpeg(abs: &Path, width: u32) -> Result<Vec<u8>, AppError> {
    let seek = gather(abs)
        .iter()
        .find(|e| e.label == "Duration")
        .and_then(|e| parse_duration_secs(&e.value))
        .map(|d| (d * 0.1).clamp(0.5, 30.0))
        .unwrap_or(1.0);
    let out = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-ss", &format!("{seek:.2}"), "-i"])
        .arg(abs)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &format!("scale={width}:-2"),
            "-q:v",
            "5",
            "-f",
            "image2pipe",
            "-vcodec",
            "mjpeg",
            "-",
        ])
        .output()
        .map_err(|e| AppError::Internal(format!("ffmpeg spawn failed: {e}")))?;
    if out.stdout.is_empty() {
        return Err(AppError::NotFound("no video frame extracted".to_string()));
    }
    Ok(out.stdout)
}

/// Rasterize an SVG source at `width` px (aspect preserved) and
/// JPEG-encode it, so SVG entries get grid thumbnails like real
/// Nextcloud. resvg is pure Rust; render failures map through the
/// caller's error mapping (400/404) exactly like undecodable images.
fn svg_to_jpeg(source: &[u8], width: u32) -> Result<Vec<u8>, AppError> {
    let opt = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(source, &opt, &resvg::usvg::Resolvers::default())
        .map_err(|e| AppError::BadRequest(format!("could not decode: {e}")))?;
    let size = tree.size();
    let tree_w = size.width().max(1.0);
    let tree_h = size.height().max(1.0);
    let scale = width as f32 / tree_w;
    let out_h = (tree_h * scale).round().clamp(1.0, 8192.0) as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, out_h)
        .ok_or_else(|| AppError::BadRequest("svg render surface too large".to_string()))?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let rgba = image::RgbaImage::from_raw(width, out_h, pixmap.data().to_vec())
        .ok_or_else(|| AppError::Internal("svg raster buffer mismatch".to_string()))?;
    // The JPEG encoder takes RGB8, not RGBA8.
    let img = image::DynamicImage::from(rgba).to_rgb8();
    let mut jpeg: Vec<u8> = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut jpeg),
        image::ImageFormat::Jpeg,
    )
    .map_err(|e| AppError::Internal(format!("jpeg encode failed: {e}")))?;
    Ok(jpeg)
}

/// Serve a JPEG thumbnail for `rel` at `width`, from the shared cache.
/// Images render directly; audio renders embedded cover art; video
/// renders one frame via the system ffmpeg; SVG rasterizes via resvg.
async fn serve_thumb(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    rel: String,
    width: u32,
) -> HttpResponse {
    let result: Result<ThumbServed, AppError> = async {
        let (user, root) = web_context(&req, pool.get_ref(), &config).await?;
        if rel.is_empty() {
            return Err(AppError::BadRequest("'file' is required".to_string()));
        }
        let abs = resolve_dir(&root, &rel)?;
        let meta = std::fs::metadata(&abs).map_err(|e| storage::fs_error(e, &abs))?;
        if meta.is_dir() {
            return Err(AppError::NotFound("thumb expects a file".to_string()));
        }
        let name = abs
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let mime = storage::mime_for(&abs);

        let mtime = mtime_epoch(&meta);
        let size = meta.len() as i64;
        let key = thumb_key(&rel, mtime, size, width);
        let etag = format!("\"{key}\"");
        let cache_dir = config
            .server
            .data_dir
            .join("thumbs")
            .join(thumb_partition(&user.id));
        let cache_path = cache_dir.join(format!("{key}.jpg"));

        // Cache hit — before the source is touched at all.
        if let Ok(cached) = std::fs::read(&cache_path) {
            return Ok(ThumbServed {
                etag,
                bytes: cached,
            });
        }

        // Single-flight: one decode per key at a time; latecomers re-check
        // the cache after acquiring the flight and usually find the fresh
        // copy instead of decoding again.
        let flight = thumb_flight(&key);
        let _guard = flight.lock().await;
        if let Ok(cached) = std::fs::read(&cache_path) {
            return Ok(ThumbServed {
                etag,
                bytes: cached,
            });
        }

        // Source bytes: the file itself for images, the first embedded
        // picture for audio that carries cover art. Validated here so a
        // non-media type costs no I/O; the read itself moves into the
        // blocking task below (a large image is heavy I/O on the worker).
        let kind = media_kind(&name, &mime);
        match kind {
            Some("image") | Some("audio") | Some("video") => {}
            _ => {
                return Err(AppError::NotFound(
                    "no thumbnail for this file type".to_string(),
                ));
            }
        }
        let want_cover = kind == Some("audio");
        let is_video = kind == Some("video");

        // Read source, check dimensions, decode, downscale (never upscale),
        // JPEG-encode — all on a blocking thread: decoding a multi-megapixel
        // photo is milliseconds of CPU and a large image read is heavy I/O.
        let jpeg: Vec<u8> = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, AppError> {
            // Video: one representative frame via the system ffmpeg
            // (Recommends in debian/control). Absent ffmpeg or an
            // undecodable frame maps to the caller's 404/400 — the grid
            // degrades to a placeholder exactly as before.
            if is_video {
                return video_frame_jpeg(&abs, width);
            }
            let source: Vec<u8> = if want_cover {
                cover_art(&abs)
                    .map(|(_, bytes)| bytes)
                    .ok_or_else(|| AppError::NotFound("no cover art".to_string()))?
            } else {
                std::fs::read(&abs).map_err(AppError::Io)?
            };
            // SVG: the `image` crate has no SVG decoder; rasterize with
            // resvg so SVG entries get grid thumbnails too.
            if mime == "image/svg+xml" {
                return svg_to_jpeg(&source, width);
            }
            let reader = image::ImageReader::new(std::io::Cursor::new(&source))
                .with_guessed_format()
                .map_err(|err| AppError::BadRequest(format!("could not decode: {err}")))?;
            // Header-only dimensions: reject absurd sizes up front instead
            // of allocating a multi-gigabyte RGBA buffer inside decode().
            let (src_w, src_h) = reader
                .into_dimensions()
                .map_err(|err| AppError::BadRequest(format!("could not decode: {err}")))?;
            if src_w as u64 * src_h as u64 > 400_000_000 {
                return Err(AppError::BadRequest(format!(
                    "image too large to thumbnail ({src_w}x{src_h})"
                )));
            }
            let reader = image::ImageReader::new(std::io::Cursor::new(&source))
                .with_guessed_format()
                .map_err(|err| AppError::BadRequest(format!("could not decode: {err}")))?;
            let img = reader
                .decode()
                .map_err(|err| AppError::BadRequest(format!("could not decode: {err}")))?;
            let img = if img.width() > width {
                let height =
                    ((img.height() as f64) * (width as f64) / (img.width() as f64)).max(1.0) as u32;
                img.resize(width, height, image::imageops::FilterType::Lanczos3)
            } else {
                img
            };
            let mut jpeg: Vec<u8> = Vec::new();
            img.write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .map_err(|err| AppError::Internal(format!("jpeg encode failed: {err}")))?;
            Ok(jpeg)
        })
        .await
        .map_err(|e| AppError::Internal(format!("thumb task join error: {e}")))??;

        // Best-effort atomic cache publish: unique temp name + rename over
        // the final path (the key alone can collide across concurrent
        // single-flight misses in different processes).
        if std::fs::create_dir_all(&cache_dir).is_ok() {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let tmp = cache_dir.join(format!(".{key}.{nanos}.jpg.tmp"));
            if std::fs::write(&tmp, &jpeg).is_ok() {
                let _ = std::fs::rename(&tmp, &cache_path);
            }
        }
        Ok(ThumbServed { etag, bytes: jpeg })
    }
    .await;

    match result {
        Ok(served) => {
            // Conditional revalidation: the grid polls these URLs on every
            // folder switch; a matching ETag answers 304 with no body.
            if let Some(inm) = req
                .headers()
                .get("If-None-Match")
                .and_then(|v| v.to_str().ok())
                && crate::webdav::handlers::etag_list_matches(inm, &served.etag)
            {
                let mut response = HttpResponse::NotModified();
                response
                    .insert_header(("ETag", served.etag.clone()))
                    .insert_header(("Cache-Control", "private, max-age=86400"));
                return response.finish();
            }
            HttpResponse::Ok()
                .content_type("image/jpeg")
                .insert_header(("ETag", served.etag))
                .insert_header(("Cache-Control", "private, max-age=86400"))
                .body(served.bytes)
        }
        Err(err) => err.error_response(),
    }
}

/// Query for `GET /index.php/core/preview` (Nextcloud core preview).
#[derive(serde::Deserialize, Debug, Default)]
pub struct PreviewQuery {
    /// `oc:fileid` of the file to preview.
    #[serde(rename = "fileId")]
    file_id: Option<i64>,
    /// Requested width (default 1024).
    #[serde(default)]
    x: Option<i64>,
    /// Requested height (default 1024).
    #[serde(default)]
    y: Option<i64>,
}

/// `GET /index.php/core/preview?fileId=…&x=…&y=…` — JPEG preview for
/// the iOS Photos grid. Resolves the file id against the index, then
/// serves through the shared thumbnail cache. Images, audio (cover art),
/// SVG (rasterized via resvg) and video (one frame via the system
/// ffmpeg) can be previewed; anything else answers 404, matching
/// Nextcloud when no preview provider exists for the type.
pub async fn preview(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    query: web::Query<PreviewQuery>,
) -> HttpResponse {
    let Some(file_id) = query.file_id else {
        return AppError::BadRequest("'fileId' is required".to_string()).error_response();
    };
    let width = query
        .x
        .unwrap_or(1024)
        .max(query.y.unwrap_or(1024))
        .clamp(THUMB_MIN as i64, THUMB_MAX as i64) as u32;
    let (user, _root) = match web_context(&req, pool.get_ref(), &config).await {
        Ok(ctx) => ctx,
        Err(err) => return err.error_response(),
    };
    let rel: Option<String> = sqlx::query_scalar(
        "SELECT rel_path FROM files_metadata WHERE file_id = ? AND user_id = ? AND is_dir = 0",
    )
    .bind(file_id)
    .bind(&user.id)
    .fetch_optional(pool.get_ref())
    .await
    .map_err(AppError::from)
    .unwrap_or(None);
    match rel {
        Some(rel) => serve_thumb(req, pool, config, rel, width).await,
        None => AppError::NotFound("no preview for this file".to_string()).error_response(),
    }
}

/// Sweep the thumbnail cache at startup: drop entries (and stale temp files)
/// older than 30 days. The cache is unbounded otherwise — every distinct
/// (path, mtime, size, width) ever requested stays on disk forever.
///
/// Handles both layouts: per-user partition directories under `thumbs/`
/// (current) and the legacy flat `<key>.jpg` files written directly into
/// `thumbs/` before partitions existed.
pub fn sweep_thumb_cache(data_dir: &std::path::Path) {
    let root = data_dir.join("thumbs");
    let Ok(entries) = std::fs::read_dir(&root) else {
        return;
    };
    let cutoff = std::time::Duration::from_secs(30 * 86400);
    let is_stale = |e: &std::fs::DirEntry| {
        e.metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| {
                std::time::SystemTime::now()
                    .duration_since(t)
                    .ok()
                    .map(|d| d > cutoff)
            })
            .unwrap_or(false)
    };
    for entry in entries.filter_map(|e| e.ok()) {
        if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            // Legacy flat cache entry: drop it when it aged out.
            if is_stale(&entry) {
                let _ = std::fs::remove_file(entry.path());
            }
            continue;
        }
        let Ok(files) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        for f in files.filter_map(|e| e.ok()) {
            if is_stale(&f) {
                let _ = std::fs::remove_file(f.path());
            }
        }
        // Remove the partition when it emptied out.
        let _ = std::fs::remove_dir(entry.path());
    }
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
        let abs = resolve_dir(&root, &rel)?;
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

#[derive(Template)]
#[template(path = "file_edit.html")]
struct FileEditTemplate {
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
    rel: String,
    name: String,
    /// Path breadcrumb: one segment per ancestor directory + the file itself.
    breadcrumbs: Vec<Crumb>,
    content: String,
    size_display: String,
    /// Non-empty: why the file cannot be edited (binary, too large, missing).
    error: String,
    /// Set after a successful save (HTML mode only).
    saved: bool,
    download_href: String,
}

/// Media preview page (images / HTML5 video / HTML5 audio). Same chrome as
/// the editor; players never autoplay (`preload="metadata"`).
#[derive(Template)]
#[template(path = "file_media.html")]
struct MediaTemplate {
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
    rel: String,
    name: String,
    /// Path breadcrumb: one segment per ancestor directory + the file itself.
    breadcrumbs: Vec<Crumb>,
    /// `"image"`, `"video"`, or `"audio"` — selects the player markup.
    media_kind: String,
    /// Inline-streaming URL (`/files/download?file=…&inline=1`).
    src: String,
    download_href: String,
    size_display: String,
    mime: String,
    /// Lazy details-box fragment URL (`/files/details?file=…`): the media
    /// page renders a placeholder that HTMX swaps for the real box when it
    /// scrolls into view, so container parsing never blocks the page load.
    details_href: String,
    /// Server-side thumbnail URL (`/files/thumb?…`) when one can be generated
    /// — images always, audio when it carries cover art. Videos wait for the
    /// ffmpeg frame-grab follow-up.
    thumbnail_href: Option<String>,
}

/// The lazy details-box fragment (`GET /files/details`): the complete
/// replacement for the media page's details container.
#[derive(Template)]
#[template(path = "file_media_details.html")]
struct DetailsTemplate {
    name: String,
    /// Server-side thumbnail URL when one can be generated.
    thumbnail_href: Option<String>,
    /// `(label, value)` metadata pairs; empty when the format carries
    /// nothing parseable or the file is not media.
    meta_entries: Vec<(String, String)>,
}

/// Sidecar cache for `gather()` results: `<data>/thumbs/gather/`, keyed by
/// (path hash, mtime, size) — the same invalidation as thumbnails. The 30-day
/// startup sweep treats the gather directory like a user partition.
fn gather_cache_path(
    data_dir: &std::path::Path,
    abs: &std::path::Path,
    mtime: i64,
    size: i64,
) -> std::path::PathBuf {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in abs.to_string_lossy().as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    data_dir
        .join("thumbs")
        .join("gather")
        .join(format!("{hash:016x}-{mtime}-{size}.json"))
}

fn gather_cache_read(path: &std::path::Path) -> Option<Vec<(String, String)>> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn gather_cache_write(path: &std::path::Path, entries: &[(String, String)]) {
    if let Some(parent) = path.parent()
        && std::fs::create_dir_all(parent).is_ok()
    {
        let json = serde_json::to_vec(entries).unwrap_or_default();
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, &json).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

/// `GET /files/details?file=<rel>` — HTMX fragment: the media page's details
/// box (thumbnail + EXIF/tags/codec info), loaded lazily when the box
/// scrolls into view. `gather()` runs behind the JSON sidecar cache and, on
/// a miss, on a blocking thread — parsing a large video's container takes
/// seconds and must not run on the page's critical path.
pub async fn details_fragment(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    file: web::Query<FileQuery>,
) -> HttpResponse {
    let result: Result<DetailsTemplate, AppError> = async {
        let (_user, root) = web_context(&req, pool.get_ref(), &config).await?;
        let rel = file.file.trim_matches('/').to_string();
        if rel.is_empty() {
            return Err(AppError::BadRequest("'file' is required".to_string()));
        }
        let abs = resolve_dir(&root, &rel)?;
        let meta = std::fs::metadata(&abs).map_err(|e| storage::fs_error(e, &abs))?;
        if meta.is_dir() {
            return Err(AppError::NotFound("details expect a file".to_string()));
        }
        let name = abs
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let mime = storage::mime_for(&abs);
        let thumbnail_href = match media_kind(&name, &mime) {
            Some("image") | Some("audio") => Some(format!(
                "/files/thumb?file={}&w=240",
                crate::web::url_encode_path(&rel)
            )),
            _ => None,
        };

        let mut meta_entries: Vec<(String, String)> = Vec::new();
        if media_kind(&name, &mime).is_some() {
            let mtime = mtime_epoch(&meta);
            let size = meta.len() as i64;
            let cache_path = gather_cache_path(&config.server.data_dir, &abs, mtime, size);
            if let Some(entries) = gather_cache_read(&cache_path) {
                meta_entries = entries;
            } else {
                let abs2 = abs.clone();
                let gathered = tokio::task::spawn_blocking(move || gather(&abs2))
                    .await
                    .map_err(|e| AppError::Internal(format!("gather task join error: {e}")))?;
                meta_entries = gathered.into_iter().map(|e| (e.label, e.value)).collect();
                gather_cache_write(&cache_path, &meta_entries);
            }
        }
        Ok(DetailsTemplate {
            name,
            thumbnail_href,
            meta_entries,
        })
    }
    .await;

    match result {
        Ok(fragment) => {
            // Nothing to show (no thumbnail, no parseable metadata): answer
            // with an empty body so HTMX removes the placeholder box — the
            // same hide-when-empty behavior the inline box had before the
            // details became lazy.
            if fragment.thumbnail_href.is_none() && fragment.meta_entries.is_empty() {
                return HttpResponse::Ok().body("");
            }
            render(fragment)
        }
        Err(err) => err.error_response(),
    }
}

fn media_page(
    user: &UserRow,
    rel: String,
    media_kind: &str,
    size: i64,
    mime: String,
    download_href: String,
) -> HttpResponse {
    let chrome = edit_chrome(user);
    let name = rel.rsplit('/').next().unwrap_or("file").to_string();
    let breadcrumbs = breadcrumbs_for(&rel);
    let src = format!(
        "/files/download?file={}&inline=1",
        crate::web::url_encode_path(&rel)
    );
    let thumbnail_href = if media_kind == "image" || media_kind == "audio" {
        Some(format!(
            "/files/thumb?file={}&w=240",
            crate::web::url_encode_path(&rel)
        ))
    } else {
        None
    };
    let details_href = format!("/files/details?file={}", crate::web::url_encode_path(&rel));
    render(MediaTemplate {
        rel,
        name,
        breadcrumbs,
        media_kind: media_kind.to_string(),
        src,
        download_href,
        size_display: size_display(size),
        mime,
        details_href,
        thumbnail_href,
        user_name: chrome.user_name,
        user_display: chrome.user_display,
        is_admin: chrome.is_admin,
        active_nav: chrome.active_nav,
        used_display: chrome.used_display,
        quota_display: chrome.quota_display,
        quota_percent: chrome.quota_percent,
        over_quota: chrome.over_quota,
        quota_available_display: chrome.quota_available_display,
    })
}

/// One breadcrumb segment of the editor page: `label` plus the deep-link
/// target (empty for the current page, which renders as plain text).
struct Crumb {
    label: String,
    href: String,
}

/// Build the editor breadcrumb from a file's relative path: every ancestor
/// directory links to the All Files tree deep-linked to that directory, and
/// the final segment (the file) is the current page. This keeps nested files
/// (`Photos/notes.txt`) showing their full path instead of just the basename.
fn breadcrumbs_for(rel: &str) -> Vec<Crumb> {
    let mut crumbs = Vec::new();
    let segments: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    let mut path = String::new();
    for (index, segment) in segments.iter().enumerate() {
        path = if path.is_empty() {
            (*segment).to_string()
        } else {
            format!("{path}/{segment}")
        };
        let is_current = index + 1 == segments.len();
        crumbs.push(Crumb {
            label: (*segment).to_string(),
            href: if is_current {
                String::new()
            } else {
                format!("/files?dir={}", crate::web::url_encode_path(&path))
            },
        });
    }
    crumbs
}

struct EditLoad {
    content: String,
    size_display: String,
}

fn load_editable(root: &Path, rel: &str) -> Result<EditLoad, String> {
    if rel.is_empty() {
        return Err("no file selected".to_string());
    }
    let abs = resolve_dir(root, rel).map_err(|err| err.to_string())?;
    // triage #13: only a missing file is "not found"; EACCES/ELOOP/etc.
    // surface their real cause instead of masquerading as a 404.
    let meta = std::fs::metadata(&abs).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "file not found".to_string(),
        _ => format!("cannot read file: {e}"),
    })?;
    if meta.is_dir() {
        return Err("directories are not editable".to_string());
    }
    let size = meta.len() as i64;
    if size > EDIT_MAX_BYTES {
        return Err(format!(
            "file is too large to edit ({}; download it instead)",
            size_display(size)
        ));
    }
    let name = abs
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let mime = storage::mime_for(&abs);
    let content = match std::fs::read_to_string(&abs) {
        Ok(content) => content,
        Err(_) if is_textual(&name, &mime) => {
            return Err("could not read the file as text".to_string());
        }
        Err(_) => return Err("binary or unreadable file — nothing to edit".to_string()),
    };
    Ok(EditLoad {
        content,
        size_display: size_display(size),
    })
}

/// Shared page-chrome fields for the editor template (identity + quota
/// widget rendered by `base.html`).
struct EditChrome {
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
}

fn edit_chrome(user: &UserRow) -> EditChrome {
    EditChrome {
        user_name: user.username.clone(),
        user_display: user.display_name.clone(),
        is_admin: user.role == "admin",
        active_nav: "files".to_string(),
        used_display: size_display(user.used_bytes),
        quota_display: size_display(user.quota_bytes),
        quota_percent: quota_percent(user.used_bytes, user.quota_bytes),
        over_quota: quota_over(user.used_bytes, user.quota_bytes),
        quota_available_display: quota_available_display(user.used_bytes, user.quota_bytes),
    }
}

/// Render the editor page with the shared chrome folded in. The entry's
/// display name is derived from `rel`.
fn edit_page(
    user: &UserRow,
    rel: String,
    content: String,
    size_display: String,
    error: String,
    saved: bool,
    download_href: String,
) -> HttpResponse {
    let chrome = edit_chrome(user);
    let name = rel.rsplit('/').next().unwrap_or("file").to_string();
    let breadcrumbs = breadcrumbs_for(&rel);
    render(FileEditTemplate {
        rel,
        name,
        breadcrumbs,
        content,
        size_display,
        error,
        saved,
        download_href,
        user_name: chrome.user_name,
        user_display: chrome.user_display,
        is_admin: chrome.is_admin,
        active_nav: chrome.active_nav,
        used_display: chrome.used_display,
        quota_display: chrome.quota_display,
        quota_percent: chrome.quota_percent,
        over_quota: chrome.over_quota,
        quota_available_display: chrome.quota_available_display,
    })
}

/// `GET /files/edit?file=<rel>` — in-browser preview for text files (the
/// editor) and media files (image / HTML5 video / HTML5 audio player).
pub async fn edit_form(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    file: web::Query<FileQuery>,
) -> HttpResponse {
    let file = file.file.clone();
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, root)) => {
            let rel = file.trim_matches('/').to_string();
            let download_href = crate::web::url_encode_path(&rel);
            // Media files (images / video / audio) get an HTML5 preview
            // player instead of the text editor.
            if let Ok(abs) = resolve_dir(&root, &rel)
                && let Ok(meta) = std::fs::metadata(&abs)
                && !meta.is_dir()
            {
                let name = abs
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                let mime = storage::mime_for(&abs);
                if let Some(kind) = media_kind(&name, &mime) {
                    // The thumbnail is generated on demand by /files/thumb;
                    // the details box (EXIF / tags / codec info) lazy-loads
                    // from /files/details, so the page never pays for
                    // container parsing.
                    return media_page(&user, rel, kind, meta.len() as i64, mime, download_href);
                }
            }
            match load_editable(&root, &rel) {
                Ok(load) => edit_page(
                    &user,
                    rel,
                    load.content,
                    load.size_display,
                    String::new(),
                    false,
                    download_href,
                ),
                Err(message) => edit_page(
                    &user,
                    rel,
                    String::new(),
                    String::new(),
                    message,
                    false,
                    download_href,
                ),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

/// Body of `POST /files/edit` — the target file and its full replacement
/// content (bounded by `EDIT_MAX_BYTES`).
#[derive(serde::Deserialize)]
pub struct EditForm {
    file: String,
    content: String,
}

/// `POST /files/edit` — persist editor changes. JSON clients get
/// `{"ok":true,"size":N}`; the classic form gets the editor page with a
/// confirmation banner. The write goes through `sync_entry`, so the stored
/// ETag (and its parents) are refreshed exactly like an upload.
pub async fn edit_save(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<EditForm>,
) -> HttpResponse {
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, root)) => {
            let rel = form.file.trim_matches('/').to_string();
            let result: Result<i64, AppError> = async {
                let abs = resolve_dir(&root, &rel)?;
                let meta = std::fs::metadata(&abs).map_err(|e| storage::fs_error(e, &abs))?;
                if meta.is_dir() {
                    return Err(AppError::BadRequest(
                        "directories are not editable".to_string(),
                    ));
                }
                let old_size = meta.len() as i64;
                let new_size = form.content.len() as i64;
                // Load/save symmetry (triage #8): the editor advertises
                // EDIT_MAX_BYTES, so reject oversize saves here too — the
                // transport limit (EDIT_FORM_MAX_BODY) only bounds the
                // *encoded* body, and a heavily-escaped payload could slip
                // decoded content past it.
                if new_size > EDIT_MAX_BYTES {
                    return Err(AppError::BadRequest(format!(
                        "file is too large to edit ({}; download it instead)",
                        size_display(new_size)
                    )));
                }
                // Same quota rule as uploads/DAV PUT: the rewritten file's
                // size delta counts against the quota, enforced before the
                // write so a rejected save leaves the old content intact.
                if user.quota_bytes >= 0 && user.used_bytes - old_size + new_size > user.quota_bytes
                {
                    return Err(AppError::InsufficientStorage(format!(
                        "saving {} bytes exceeds quota (limit {} bytes, {} used)",
                        new_size, user.quota_bytes, user.used_bytes
                    )));
                }
                std::fs::write(&abs, form.content.as_bytes())?;
                crate::webdav::storage::sync_entry(pool.get_ref(), &user.id, &root, &abs).await?;
                crate::webdav::storage::adjust_used_bytes(
                    pool.get_ref(),
                    &user.id,
                    new_size - old_size,
                )
                .await?;
                Ok(new_size)
            }
            .await;
            match result {
                Ok(size) => {
                    if wants_json(&req) {
                        return HttpResponse::Ok()
                            .json(serde_json::json!({"ok": true, "size": size}));
                    }
                    edit_page(
                        &user,
                        rel.clone(),
                        form.content.clone(),
                        size_display(size),
                        String::new(),
                        true,
                        crate::web::url_encode_path(&rel),
                    )
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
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
