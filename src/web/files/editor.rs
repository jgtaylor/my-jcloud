//! The in-browser text editor: preview/save pages and the textual-file gate.
use std::path::Path;

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use askama::Template;
use jcloud_media::media_kind;

use crate::{
    auth::users::UserRow,
    config::AppConfig,
    error::AppError,
    web::{PageContext, auth_error, render, size_display, wants_json, web_context},
    webdav::storage,
};

use super::{Crumb, FileQuery, breadcrumbs_for, media::media_page, resolve_dir};

/// Largest text file the in-browser editor accepts (2 MiB).
pub(crate) const EDIT_MAX_BYTES: i64 = 2 * 1024 * 1024;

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
    TEXTUAL_MIMES.contains(&mime)
        || matches!(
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
                    | "pl"
                    | "pm"
            )
        )
}

#[derive(Template)]
#[template(path = "file_edit.html")]
struct FileEditTemplate {
    /// Shared chrome (identity + nav + quota widget) rendered by `base.html`.
    page: PageContext,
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

struct EditLoad {
    content: String,
    size_display: String,
}

async fn load_editable(root: &Path, rel: &str) -> Result<EditLoad, String> {
    if rel.is_empty() {
        return Err("no file selected".to_string());
    }
    let abs = resolve_dir(root, rel)
        .await
        .map_err(|err| err.to_string())?;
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

/// Render the editor page with the shared chrome folded in. The entry's
/// display name is derived from `rel`; `config` feeds the live branding /
/// external URL into the chrome (same contract as `render_files`).
#[allow(clippy::too_many_arguments)] // per-argument page state; a struct wrapper would add indirection without clarity
fn edit_page(
    user: &UserRow,
    rel: String,
    content: String,
    size_display: String,
    error: String,
    saved: bool,
    download_href: String,
    config: &AppConfig,
) -> HttpResponse {
    let chrome = PageContext::from_user_with_config(user, "files", config);
    let name = rel.rsplit('/').next().unwrap_or("file").to_string();
    let breadcrumbs = breadcrumbs_for(&rel);
    render(FileEditTemplate {
        page: chrome,
        rel,
        name,
        breadcrumbs,
        content,
        size_display,
        error,
        saved,
        download_href,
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
            if let Ok(abs) = resolve_dir(&root, &rel).await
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
                    return media_page(
                        &user,
                        rel,
                        kind,
                        meta.len() as i64,
                        mime,
                        download_href,
                        &config,
                    );
                }
            }
            match load_editable(&root, &rel).await {
                Ok(load) => edit_page(
                    &user,
                    rel,
                    load.content,
                    load.size_display,
                    String::new(),
                    false,
                    download_href,
                    &config,
                ),
                Err(message) => edit_page(
                    &user,
                    rel,
                    String::new(),
                    String::new(),
                    message,
                    false,
                    download_href,
                    &config,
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
                let abs = resolve_dir(&root, &rel).await?;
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
                        &config,
                    )
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}
