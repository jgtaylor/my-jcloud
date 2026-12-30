//! File actions for the web UI: the All Files page shell, downloads and the
//! shared plumbing the sub-modules build on.
//!
//! Sub-modules: [`actions`] (mkdir / rename / delete), [`shares`] (public
//! share links), [`upload`] (multipart uploads), [`api`] (the tree and
//! metadata JSON endpoints), [`thumbs`] (thumbnails and previews),
//! [`media`] (the media preview page and its lazy details fragment) and
//! [`editor`] (the inline text editor).
mod actions;
mod api;
mod compress;
mod editor;
mod image_edit;
mod media;
mod office;
mod shares;
mod thumbs;
// D17: `pub(crate)` so the anonymous file-drop upload handler in
// `crate::web::share` can reuse the staging/commit pipeline.
pub(crate) mod upload;

pub use actions::{delete, mkdir, move_entry, rename};
pub use api::{meta_json, tree_json};
pub use compress::compress;
pub use editor::{EDIT_FORM_MAX_BODY, edit_form, edit_save};
pub(crate) use editor::{TEXTUAL_MIMES, is_textual};
pub use image_edit::image_edit;
pub use media::details_fragment;
pub use office::office_preview;
pub use shares::{
    create_share, delete_share, dismiss_share, revoke_internal_share, share_internal,
    share_targets, shared_download, shared_with_me, shares_for,
};
pub use thumbs::{preview, sweep_thumb_cache, thumb};
pub use upload::upload;

use std::path::{Path, PathBuf};

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use askama::Template;

use crate::{
    auth::{extractor::authenticate_ui, users::UserRow},
    config::AppConfig,
    error::AppError,
    web::{PageContext, render, ui_auth_error, web_context},
    webdav::storage,
};

#[derive(Template)]
#[template(path = "files.html")]
struct FilesTemplate {
    /// Shared chrome (identity + nav + quota widget) rendered by `base.html`.
    page: PageContext,
    /// Directory the client-side tree auto-expands to on load (`?dir=`).
    initial_dir: String,
}

/// Re-resolve the identity after a successful mutation (used to render a
/// fresh page from up-to-date quota/usage numbers).
pub(crate) async fn reauthenticate(
    req: HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
) -> Result<UserRow, AppError> {
    authenticate_ui(&req, pool, config)
        .await?
        .ok_or_else(|| AppError::Unauthorized("login required".to_string()))
}

/// Escape a value for embedding inside the single-quoted JavaScript string
/// literal that `templates/files.html` renders into
/// `x-init="startTree('{{ initial_dir }}')"`.
///
/// HTML escaping alone is not enough: the browser decodes entities before
/// Alpine evaluates the attribute, so a `'` in `?dir=` would close the JS
/// string and inject. Escape for the JS parser itself (quote, backslash,
/// line separators); askama then HTML-escapes the attribute layer, and the
/// browser's decode restores the JS-escaped text — so Alpine evaluates back
/// to the exact original path.
fn js_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(c),
        }
    }
    out
}

pub(crate) fn render_files(user: &UserRow, initial_dir: &str, config: &AppConfig) -> HttpResponse {
    render(FilesTemplate {
        page: PageContext::from_user_with_config(user, "files", config),
        // SEC-ARCH: the value lands in a JS string inside `x-init`; HTML
        // escaping alone lets the browser decode a `'` back into the JS
        // parser (reflected XSS via `?dir=`). Escape for the JS parser.
        initial_dir: js_escape(initial_dir),
    })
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
            match resolve_dir(&root, &rel).await {
                Ok(_dir_path) => render_files(&user, &rel, &config),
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
            let abs = match storage::resolve_within(&root, &rel).await {
                Ok(p) => p,
                Err(err) => return err.error_response(),
            };
            let meta = match std::fs::metadata(&abs) {
                Ok(m) => m,
                Err(e) => return storage::fs_error(e, &abs).error_response(),
            };
            if meta.is_dir() {
                // 0.1.0-37: a directory downloads as an on-the-fly tar.gz
                // instead of 404 — streamed straight from the walk, never
                // written to disk, so no quota charge and no sibling entry.
                return compress::stream_dir_tar_gz(&abs);
            }
            serve_file(
                &req,
                &abs,
                &meta,
                if file.inline == "1" {
                    "inline"
                } else {
                    "attachment"
                },
            )
            .await
        }
        Err(err) => ui_auth_error(err, &req),
    }
}

/// Serve a resolved file path: ETag/304 validation, inline-vs-attachment
/// disposition, inline XSS CSP for HTML/SVG, and byte-range resume support.
/// Shared by `GET /files/download` (the owner) and
/// `GET /files/shared/download` (internal-share recipients) so both paths
/// behave identically.
pub(crate) async fn serve_file(
    req: &HttpRequest,
    abs: &std::path::Path,
    meta: &std::fs::Metadata,
    disposition: &str,
) -> HttpResponse {
    let content_type = storage::mime_for(abs);
    let total = meta.len();
    // ETag + Last-Modified so repeat downloads (and range resumes
    // after an interrupt) can be validated instead of re-transferred.
    let etag = storage::etag_of(abs).await.unwrap_or_default();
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
            .insert_header(("Last-Modified", storage::http_date(meta)));
        return response.finish();
    }
    let mut response = HttpResponse::Ok();
    response.content_type(content_type.clone()).insert_header((
        "Content-Disposition",
        format!(
            "{disposition}; filename=\"{}\"",
            // Escape quotes so a crafted filename cannot break
            // out of the header value.
            abs.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .replace('"', "\\\"")
        ),
    ));
    if disposition == "inline" && storage::inline_xss_risk(&content_type) {
        // Uploaded HTML/SVG rendered in the app origin: a script-less
        // CSP kills the stored XSS without breaking previews
        // (SEC-ARCH review #7).
        response.insert_header(("Content-Security-Policy", storage::INLINE_XSS_CSP));
    }
    response
        .insert_header(("ETag", etag))
        .insert_header(("Last-Modified", storage::http_date(meta)))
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
                response.insert_header(("Content-Range", format!("bytes {start}-{end}/{total}")));
                response.insert_header(("Content-Length", len));
                let mut file = match tokio::fs::File::open(abs).await {
                    Ok(f) => f,
                    Err(err) => return err.error_response(),
                };
                use tokio::io::{AsyncReadExt, AsyncSeekExt};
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
    match tokio::fs::File::open(abs).await {
        Ok(tokio_file) => response.streaming(tokio_util::io::ReaderStream::with_capacity(
            tokio_file,
            256 * 1024,
        )),
        Err(err) => err.error_response(),
    }
}

/// Query params for `GET /files` and `GET /files/tree` — the directory
/// being listed (percent-encoded; jail-checked server-side).
#[derive(serde::Deserialize)]
pub struct DirQuery {
    #[serde(default)]
    pub(crate) dir: String,
}

/// Query params for `GET /files/download`, `/files/meta`, `/files/details`
/// and `/files/edit` — the target file, plus the `inline` flag that serves
/// media in place instead of downloading.
#[derive(serde::Deserialize)]
pub struct FileQuery {
    #[serde(default)]
    pub(crate) file: String,
    /// `inline=1` — serve with `Content-Disposition: inline` so media
    /// elements (and images) render in place instead of triggering a
    /// download. Range requests still apply, which video seeking needs.
    #[serde(default)]
    pub(crate) inline: String,
}

/// Last-modified time of a path as Unix epoch seconds (0 when unknown).
pub(crate) fn mtime_epoch(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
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
pub(crate) fn decode_rel(raw: &str) -> String {
    storage::percent_decode(raw).trim_matches('/').to_string()
}

/// Jail-resolve an already-decoded relative path. `rel` arrives decoded by
/// its transport boundary (actix for query/form params via the handlers'
/// untouched values, `decode_rel` for multipart fields) — this function
/// only resolves, never decodes, so decoding happens exactly once.
pub(crate) async fn resolve_dir(root: &Path, rel: &str) -> Result<PathBuf, AppError> {
    // The shared normalise-first resolver (webdav::storage) rejects `..`
    // lexically and canonicalises the nearest existing ancestor, so paths
    // that do not exist yet cannot escape the jail (SEC-ARCH review #2).
    storage::resolve_within(root, rel.trim_matches('/')).await
}

/// Sanitize a client-supplied relative path into safe `/`-separated
/// segments: empty segments, `.` and `..` are dropped (so a hostile
/// `../secret` cannot escape the jail, and Windows-style `\` separators are
/// normalized). Returns `""` when nothing survives.
pub(crate) fn sanitize_rel_path(raw: &str) -> String {
    raw.split(['/', '\\'])
        .filter(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
        .collect::<Vec<_>>()
        .join("/")
}

/// One breadcrumb segment of the editor page: `label` plus the deep-link
/// target (empty for the current page, which renders as plain text).
pub(crate) struct Crumb {
    pub label: String,
    pub href: String,
}

/// Build the editor breadcrumb from a file's relative path: every ancestor
/// directory links to the All Files tree deep-linked to that directory, and
/// the final segment (the file) is the current page. This keeps nested files
/// (`Photos/notes.txt`) showing their full path instead of just the basename.
pub(crate) fn breadcrumbs_for(rel: &str) -> Vec<Crumb> {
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
