use std::path::{Path, PathBuf};

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use askama::Template;
use futures_util::StreamExt;

use crate::auth::extractor::authenticate_dav;
use crate::auth::users::UserRow;
use crate::config::AppConfig;
use crate::error::AppError;
use crate::web::{quota_available_display, quota_percent, render, size_display, url_encode_path};
use crate::webdav::storage;

/// One row in the file browser.
struct Entry {
    name: String,
    is_dir: bool,
    size_display: String,
    href: String,
}

#[derive(Template)]
#[template(path = "files.html")]
struct FilesTemplate {
    user_name: String,
    user_display: String,
    is_admin: bool,
    active_nav: String,
    dir: String,
    dir_name: String,
    crumbs: Vec<Crumb>,
    entries: Vec<Entry>,
    used_display: String,
    quota_display: String,
    quota_percent: i64,
    quota_available_display: String,
    share_token: String,
    base_url: String,
}

struct Crumb {
    name: String,
    path: String,
}

/// Authenticated web context shared by every web handler.
async fn web_context(
    req: &HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
) -> Result<(UserRow, PathBuf), AppError> {
    let user = authenticate_dav(req.headers(), pool, config).await?;
    let root = storage::user_root(config, &user.username);
    if !root.exists() {
        std::fs::create_dir_all(&root)?;
    }
    Ok((user, root))
}

fn render_files(
    user: &UserRow,
    root: &Path,
    dir: &str,
    share_token: Option<String>,
    base_url: &str,
) -> HttpResponse {
    let dir_path = if dir.is_empty() {
        root.to_path_buf()
    } else {
        root.join(dir)
    };
    let mut entries: Vec<Entry> = Vec::new();
    if let Ok(read_dir) = std::fs::read_dir(&dir_path) {
        for entry in read_dir.filter_map(|e| e.ok()) {
            let path = entry.path();
            let meta = std::fs::metadata(&path).ok();
            let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
            let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
            let size = meta
                .as_ref()
                .map(|m| if m.is_dir() { 0 } else { m.len() as i64 })
                .unwrap_or(0);
            let rel = if dir.is_empty() {
                name.clone()
            } else {
                format!("{dir}/{name}")
            };
            entries.push(Entry {
                name,
                is_dir,
                size_display: if is_dir {
                    String::new()
                } else {
                    size_display(size)
                },
                href: url_encode_path(&rel),
            });
        }
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    // Breadcrumbs: every parent directory of `dir`.
    let mut crumbs: Vec<Crumb> = Vec::new();
    let mut prefix = String::new();
    for segment in dir.split('/').filter(|s| !s.is_empty()) {
        prefix = if prefix.is_empty() {
            segment.to_string()
        } else {
            format!("{prefix}/{segment}")
        };
        crumbs.push(Crumb {
            name: segment.to_string(),
            path: url_encode_path(&prefix),
        });
    }

    let dir_name = dir
        .rsplit('/')
        .next()
        .unwrap_or("root")
        .to_string();

    render(FilesTemplate {
        user_name: user.username.clone(),
        user_display: user.display_name.clone(),
        is_admin: user.role == "admin",
        active_nav: "files".to_string(),
        dir: dir.to_string(),
        dir_name,
        crumbs,
        entries,
        used_display: size_display(user.used_bytes),
        quota_display: size_display(user.quota_bytes),
        quota_percent: quota_percent(user.used_bytes, user.quota_bytes),
        quota_available_display: quota_available_display(user.used_bytes, user.quota_bytes),
        share_token: share_token.unwrap_or_default(),
        base_url: base_url.to_string(),
    })
}

fn resolve_dir(root: &Path, dir: &str) -> Result<PathBuf, AppError> {
    let dir = storage::percent_decode(dir).trim_matches('/').to_string();
    let candidate = if dir.is_empty() {
        root.to_path_buf()
    } else {
        root.join(&dir)
    };
    let root_canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let canonical = candidate.canonicalize().unwrap_or_else(|_| candidate.clone());
    if !canonical.starts_with(&root_canonical) {
        return Err(AppError::NotFound(format!("'{dir}' escapes the user jail")));
    }
    Ok(candidate)
}

/// `GET /files?dir=<rel>`
pub async fn list(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    dir: web::Query<DirQuery>,
) -> HttpResponse {
    let dir = dir.dir.clone();
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, root)) => {
            match resolve_dir(&root, &dir) {
                Ok(_dir_path) => {
                    let rel = storage::percent_decode(&dir).trim_matches('/').to_string();
                    render_files(&user, &root, &rel, None, &config.server.external_url)
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => err.error_response(),
    }
}

/// `GET /files/download?file=<rel>`
pub async fn download(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    file: web::Query<FileQuery>,
) -> HttpResponse {
    let rel = storage::percent_decode(&file.file).trim_matches('/').to_string();
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((_user, root)) => {
            let abs = root.join(&rel);
            let meta = match std::fs::metadata(&abs) {
                Ok(m) => m,
                Err(_) => return AppError::NotFound(rel.clone()).error_response(),
            };
            if meta.is_dir() {
                return AppError::NotFound("download expects a file".to_string()).error_response();
            }
            let content_type = storage::mime_for(&abs);
            let total = meta.len();
            let mut response = HttpResponse::Ok();
            response
                .content_type(content_type)
                .insert_header((
                    "Content-Disposition",
                    format!(
                        "attachment; filename=\"{}\"",
                        abs.file_name().unwrap_or_default().to_string_lossy()
                    ),
                ))
                .insert_header(("Accept-Ranges", "bytes"))
                .insert_header(("Content-Length", total));
            // Byte-range support so interrupted browser downloads can resume.
            if let Some(range_value) =
                req.headers().get("Range").and_then(|v| v.to_str().ok())
            {
                if let Some(plan) = storage::parse_range(range_value, total) {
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
                                Err(err) => {
                                    return AppError::Io(err).error_response()
                                }
                            };
                            use tokio::io::{AsyncReadExt, AsyncSeekExt};
                            if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
                                return AppError::Internal("range seek failed".into())
                                    .error_response();
                            }
                            return response
                                .status(actix_web::http::StatusCode::PARTIAL_CONTENT)
                                .streaming(tokio_util::io::ReaderStream::new(file.take(len)));
                        }
                    }
                }
            }
            match tokio::fs::File::open(&abs).await {
                Ok(tokio_file) => Ok(response.streaming(tokio_util::io::ReaderStream::new(
                    tokio_file,
                ))),
                Err(err) => Err(AppError::Io(err)),
            }
            .error_response_fallback()
        }
        Err(err) => err.error_response(),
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

#[derive(serde::Deserialize)]
pub struct DirQuery {
    #[serde(default)]
    dir: String,
}

#[derive(serde::Deserialize)]
pub struct FileQuery {
    #[serde(default)]
    file: String,
}

#[derive(serde::Deserialize)]
pub struct MkdirForm {
    #[serde(default)]
    dir: String,
    name: String,
}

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
    if name.is_empty() || name.contains('/') {
        return AppError::BadRequest("folder name must not be empty or contain '/'".to_string())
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
                Ok(()) => render_files(&user, &root, &dir, None, &config.server.external_url),
                Err(err) => err.error_response(),
            }
        }
        Err(err) => err.error_response(),
    }
}

/// `POST /files/delete`
pub async fn delete(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<DeleteForm>,
) -> HttpResponse {
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, root)) => {
            let dir = form.dir.trim_matches('/').to_string();
            let result: Result<(), AppError> = async {
                let parent = resolve_dir(&root, &dir)?;
                let target = parent.join(&form.name);
                let meta = std::fs::metadata(&target)?;
                if meta.is_dir() {
                    std::fs::remove_dir_all(&target)?;
                } else {
                    std::fs::remove_file(&target)?;
                }
                let rel = if dir.is_empty() {
                    form.name.clone()
                } else {
                    format!("{dir}/{}", form.name)
                };
                let removed =
                    crate::webdav::storage::subtree_used_bytes(pool.get_ref(), &user.id, &rel)
                        .await?;
                crate::webdav::storage::remove_metadata(pool.get_ref(), &user.id, &rel).await?;
                crate::webdav::storage::propagate_etags(pool.get_ref(), &user.id, &root, &rel)
                    .await?;
                crate::webdav::storage::adjust_used_bytes(pool.get_ref(), &user.id, -removed)
                    .await?;
                Ok(())
            }
            .await;
            match result {
                Ok(()) => {
                    let fresh = authenticate_dav(req.headers(), pool.get_ref(), &config).await;
                    match fresh {
                        Ok(user) => {
                            render_files(&user, &root, &dir, None, &config.server.external_url)
                        }
                        Err(err) => err.error_response(),
                    }
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => err.error_response(),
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
        Ok((user, root)) => {
            let rel = storage::percent_decode(&form.file).trim_matches('/').to_string();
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
                    Some(crate::auth::app_passwords::hash_app_password(form.password.trim())?)
                };
                let expires_at = parse_share_expiry(&form.expires)?;
                let token = crate::auth::app_passwords::random_token(24);
                let id = uuid::Uuid::now_v7().to_string();
                sqlx::query(
                    "INSERT INTO public_shares (id, token, user_id, file_id, password_hash, \
                     expires_at, created_at) \
                     VALUES (?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(&id)
                .bind(&token)
                .bind(&user.id)
                .bind(file_id)
                .bind(password_hash)
                .bind(expires_at)
                .bind(crate::auth::users::now_utc())
                .execute(pool.get_ref())
                .await?;
                Ok(token)
            }
            .await;
            match result {
                Ok(token) => {
                    let dir = rel
                        .rsplit_once('/')
                        .map(|(parent, _)| parent.to_string())
                        .unwrap_or_default();
                    render_files(&user, &root, &dir, Some(token), &config.server.external_url)
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => err.error_response(),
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
        Ok((user, root)) => {
            let dir = form.dir.trim_matches('/').to_string();
            render_files(&user, &root, &dir, None, &config.server.external_url)
        }
        Err(err) => err.error_response(),
    }
}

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
    let date = chrono::NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d")
        .map_err(|_| {
            AppError::BadRequest(format!(
                "invalid expiry date '{value}' (expected YYYY-MM-DD)"
            ))
        })?;
    let dt = date
        .and_hms_opt(23, 59, 59)
        .ok_or_else(|| AppError::Internal("invalid expiry time".into()))?;
    Ok(Some(
        dt.and_utc()
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string(),
    ))
}

#[derive(serde::Deserialize)]
pub struct DirOnlyForm {
    #[serde(default)]
    dir: String,
}

/// `POST /files/upload` — multipart upload into the current directory.
///
/// The `dir` field travels inside the multipart body (HTMX encodes the
/// whole form), so it is consumed from the stream before the file fields.
pub async fn upload(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    mut multipart: actix_multipart::Multipart,
) -> HttpResponse {
    let ctx = match web_context(&req, pool.get_ref(), &config).await {
        Ok(ctx) => ctx,
        Err(err) => return err.error_response(),
    };
    let (user, root) = ctx;

    let result: Result<(Vec<String>, String), AppError> = async {
        let mut dir = String::new();
        let mut saved: Vec<String> = Vec::new();
        let mut saved_paths: Vec<PathBuf> = Vec::new();
        // Browsers cannot put per-file metadata in a multipart body except as
        // extra fields, so the template sends one `mtime` (epoch seconds,
        // `File.lastModified`) per file; pair them with written files by order.
        let mut mtimes: Vec<String> = Vec::new();
        let mut target_dir: Option<PathBuf> = None;
        while let Some(field) = multipart.next().await {
            let mut field = field.map_err(|e| AppError::BadRequest(e.to_string()))?;
            let disposition_name = field
                .content_disposition()
                .and_then(|cd| cd.get_name().map(str::to_string));
            let disposition_filename = field
                .content_disposition()
                .and_then(|cd| cd.get_filename().map(str::to_string));
            let mut buf = Vec::new();
            while let Some(chunk) = field.next().await {
                let chunk = chunk.map_err(|e| AppError::Internal(e.to_string()))?;
                buf.extend_from_slice(&chunk);
            }
            match disposition_name.as_deref() {
                Some("dir") => {
                    dir = String::from_utf8_lossy(&buf).trim_matches('/').to_string();
                    target_dir = Some(resolve_dir(&root, &dir)?);
                }
                Some("mtime") => {
                    mtimes.push(String::from_utf8_lossy(&buf).trim().to_string());
                }
                Some("file") => {
                    let target_dir = target_dir
                        .as_ref()
                        .ok_or_else(|| AppError::BadRequest("'dir' field missing".to_string()))?;
                    let file_name = disposition_filename
                        .unwrap_or_else(|| "upload.bin".to_string());
                    let file_name = Path::new(&file_name)
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    if file_name.is_empty() {
                        continue;
                    }
                    let path = target_dir.join(&file_name);
                    std::fs::write(&path, &buf)?;
                    saved.push(file_name);
                    saved_paths.push(path);
                }
                _ => {}
            }
        }
        if saved.is_empty() {
            return Err(AppError::BadRequest("no file received".to_string()));
        }
        // Restore the client-supplied modification times before indexing, so
        // stored etags and `ls -l`/PROPFIND reflect the source file, not the
        // upload clock.
        for (path, m) in saved_paths.iter().zip(mtimes.iter()) {
            if let Ok(secs) = m.parse::<i64>() {
                let st = if secs >= 0 {
                    std::time::SystemTime::UNIX_EPOCH
                        .checked_add(std::time::Duration::from_secs(secs as u64))
                } else {
                    std::time::SystemTime::UNIX_EPOCH
                        .checked_sub(std::time::Duration::from_secs((-secs) as u64))
                };
                if let Some(st) = st {
                    let _ = std::fs::set_times(
                        path,
                        std::fs::FileTimes::new().set_modified(st),
                    );
                }
            }
        }
        let mut added: i64 = 0;
        for name in &saved {
            let abs = root.join(&dir).join(name);
            crate::webdav::storage::sync_entry(pool.get_ref(), &user.id, &root, &abs).await?;
            if let Ok(meta) = std::fs::metadata(&abs) {
                added += meta.len() as i64;
            }
        }
        crate::webdav::storage::adjust_used_bytes(pool.get_ref(), &user.id, added).await?;
        Ok((saved, dir))
    }
    .await;

    match result {
        Ok((_saved, dir)) => {
            let fresh = authenticate_dav(req.headers(), pool.get_ref(), &config).await;
            match fresh {
                Ok(user) => {
                    render_files(&user, &root, &dir, None, &config.server.external_url)
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => err.error_response(),
    }
}