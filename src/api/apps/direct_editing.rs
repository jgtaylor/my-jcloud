//! OCS "files" app — direct editing endpoints.
//!
//! The official clients discover text editors through
//! `GET /ocs/v2.php/apps/files/api/v1/directEditing` and open or create
//! files through `.../directEditing/open` and `.../directEditing/create`;
//! both return a URL the app loads in a web view. my-jcloud's editor is
//! the built-in `/files/edit?file=…` page, so this module advertises that
//! page in the real server's wire format.

use actix_web::{HttpRequest, HttpResponse, web};
use serde_json::json;

use crate::api::ocs::ocs_response;
use crate::auth::extractor::authenticate_dav;
use crate::config::AppConfig;
use crate::error::AppError;
use crate::web::files::is_textual;
use crate::web::url_encode_path;
use crate::webdav::storage;

/// The editor id the built-in page is advertised under. Clients look for
/// an editor named `text` to show the "Text" settings row and the "Open
/// in Text" context-menu entry.
const EDITOR_ID: &str = "text";
/// The creator id for new markdown documents.
const CREATOR_ID: &str = "markdown";

/// Query parameters of `directEditing/open`. NextcloudKit sends the path
/// percent-encoded with a leading slash, plus the editor id and, for
/// file-id lookups, the numeric file id.
#[derive(serde::Deserialize)]
pub struct OpenQuery {
    path: String,
    #[serde(rename = "fileId", default)]
    file_id: Option<String>,
    #[serde(rename = "editorId", default)]
    editor_id: Option<String>,
}

/// Query parameters of `directEditing/create` — the same shape plus the
/// creator and (optionally) template ids.
#[derive(serde::Deserialize)]
pub struct CreateQuery {
    path: String,
    #[serde(rename = "editorId", default)]
    editor_id: Option<String>,
    #[serde(rename = "creatorId", default)]
    creator_id: Option<String>,
    #[serde(rename = "templateId", default)]
    template_id: Option<String>,
}

/// `GET /ocs/v2.php/apps/files/api/v1/directEditing`
///
/// Editors and creators in the real server's shape: `data.editors` and
/// `data.creators` are dictionaries keyed by id. The clients offer "Open
/// in Text" in the context menu when a file's content type matches an
/// editor's mimetypes, and the "Text" settings row when an editor named
/// `text` exists.
pub async fn capabilities(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> Result<HttpResponse, AppError> {
    authenticate_dav(req.headers(), pool.get_ref(), &config).await?;
    // Advertise the `text/*` family plus the structured-text application
    // types the built-in editor accepts (kept in sync with the web UI's
    // `is_textual` set).
    let mut mimetypes: Vec<&str> = vec![
        "text/plain",
        "text/markdown",
        "text/x-markdown",
        "text/csv",
        "text/tab-separated-values",
        "text/html",
        "text/css",
        "text/javascript",
        "text/xml",
    ];
    mimetypes.extend_from_slice(crate::web::files::TEXTUAL_MIMES);
    let data_json = json!({
        "editors": {
            EDITOR_ID: {
                "id": EDITOR_ID,
                "name": "Text",
                "mimetypes": mimetypes,
                "optionalMimetypes": [],
                "secure": true,
            },
        },
        "creators": {
            CREATOR_ID: {
                "id": CREATOR_ID,
                "name": "Markdown",
                "templates": false,
                "mimetype": "text/markdown",
                "editor": EDITOR_ID,
                "extension": "md",
            },
        },
    });
    let mime_xml: String = mimetypes
        .iter()
        .map(|m| format!("<mimetypes>{m}</mimetypes>"))
        .collect();
    let data_xml = format!(
        "<editors><element id=\"{EDITOR_ID}\" name=\"Text\" secure=\"true\">{mime_xml}</element></editors>\n \
         <creators><element id=\"{CREATOR_ID}\" name=\"Markdown\" editor=\"{EDITOR_ID}\" \
         mimetype=\"text/markdown\" extension=\"md\" templates=\"false\"/></creators>"
    );
    Ok(ocs_response(&req, &data_xml, &data_json, false))
}

/// `POST /ocs/v2.php/apps/files/api/v1/directEditing/open`
///
/// Returns the URL of the built-in editor for an existing file, in the
/// shape NextcloudKit expects (`data.url`). The path arrives as a
/// leading-slash path relative to the user's files root.
pub async fn open(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    query: web::Query<OpenQuery>,
) -> Result<HttpResponse, AppError> {
    let user = authenticate_dav(req.headers(), pool.get_ref(), &config).await?;
    let editor_id = query.editor_id.as_deref().unwrap_or(EDITOR_ID);
    if editor_id != EDITOR_ID {
        return Err(AppError::NotFound(format!(
            "unknown editor '{editor_id}'"
        )));
    }
    let root = storage::user_root(&config, &user.username);
    // Resolve the file: by file id when given, otherwise by path. Either
    // way the editor only accepts text-like files.
    let rel = match &query.file_id {
        Some(fid) => {
            let file_id: i64 = fid
                .parse()
                .map_err(|_| AppError::BadRequest(format!("invalid file id '{fid}'")))?;
            sqlx::query_scalar::<_, String>(
                "SELECT rel_path FROM files_metadata \
                 WHERE user_id = ? AND file_id = ? AND is_dir = 0",
            )
            .bind(&user.id)
            .bind(file_id)
            .fetch_optional(pool.get_ref())
            .await?
            .ok_or_else(|| AppError::NotFound(format!("file {file_id} not found")))?
        }
        None => {
            let rel = query.path.trim_matches('/').to_string();
            if rel.is_empty() {
                return Err(AppError::BadRequest("'path' is required".into()));
            }
            let abs = storage::resolve_within(&root, &rel)?;
            let meta = std::fs::metadata(&abs).map_err(|e| storage::fs_error(e, &abs))?;
            if meta.is_dir() {
                return Err(AppError::BadRequest(
                    "direct editing expects a file, not a folder".into(),
                ));
            }
            let name = abs
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(rel.as_str());
            let mime = storage::mime_for(&abs);
            if !is_textual(name, &mime) {
                return Err(AppError::BadRequest(format!(
                    "'{name}' ({mime}) is not editable text"
                )));
            }
            rel
        }
    };
    Ok(editor_url_response(&req, &config, &rel))
}

/// `POST /ocs/v2.php/apps/files/api/v1/directEditing/create`
///
/// Creates the (initially empty) file at `path` when it does not exist
/// yet and returns the editor URL. The clients generate a unique name
/// before calling this, so an existing path is answered idempotently
/// without touching the file.
pub async fn create(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    query: web::Query<CreateQuery>,
) -> Result<HttpResponse, AppError> {
    let user = authenticate_dav(req.headers(), pool.get_ref(), &config).await?;
    let editor_id = query.editor_id.as_deref().unwrap_or(EDITOR_ID);
    if editor_id != EDITOR_ID {
        return Err(AppError::NotFound(format!(
            "unknown editor '{editor_id}'"
        )));
    }
    let creator_id = query.creator_id.as_deref().unwrap_or(CREATOR_ID);
    if creator_id != CREATOR_ID {
        return Err(AppError::NotFound(format!(
            "unknown creator '{creator_id}'"
        )));
    }
    let rel = query.path.trim_matches('/').to_string();
    if rel.is_empty() {
        return Err(AppError::BadRequest("'path' is required".into()));
    }
    let root = storage::user_root(&config, &user.username);
    let abs = storage::resolve_within(&root, &rel)?;
    if !abs.exists() {
        if let Some(parent) = abs.parent() {
            std::fs::create_dir_all(parent).map_err(|e| storage::fs_error(e, parent))?;
        }
        tokio::fs::File::create(&abs)
            .await
            .map_err(|e| storage::fs_error(e, &abs))?;
        // Index the new file (also propagates the directory etags).
        storage::sync_entry(pool.get_ref(), &user.id, &root, &abs).await?;
    }
    Ok(editor_url_response(&req, &config, &rel))
}

/// The `data.url` response pointing at the built-in editor page.
fn editor_url_response(req: &HttpRequest, config: &AppConfig, rel: &str) -> HttpResponse {
    let url = format!(
        "{}/files/edit?file={}",
        config.server.external_url,
        url_encode_path(rel)
    );
    let data_json = json!({ "url": url });
    let data_xml = format!("<url>{url}</url>");
    ocs_response(req, &data_xml, &data_json, false)
}