use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use askama::Template;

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
    needs_password: bool,
    downloads_note: String,
}

/// Row shape of the public-share lookup query
/// (`owner, rel_path, size_bytes, expires_at, download_count, password_hash`).
type ShareQueryRow = (String, String, i64, Option<String>, i64, Option<String>);

fn share_expired(expires_at: &Option<String>) -> bool {
    match expires_at {
        Some(v) => v < &crate::auth::users::now_utc(),
        None => false,
    }
}

/// Extract the share password from the request: a `?password=` query
/// parameter (URL-decoded) or a form-encoded POST body.
fn share_password_from(req: &HttpRequest, body: &[u8]) -> Option<String> {
    if let Some(query) = req.uri().query() {
        for pair in query.split('&') {
            if let Some((key, value)) = pair.split_once('=')
                && key.eq_ignore_ascii_case("password") && !value.is_empty() {
                    return Some(storage::percent_decode(value));
                }
        }
    }
    if req.method() == actix_web::http::Method::POST && !body.is_empty()
        && let Ok(form) = serde_urlencoded::from_bytes::<SharePasswordForm>(body)
            && !form.password.is_empty() {
                return Some(form.password);
            }
    None
}

#[derive(serde::Deserialize)]
struct SharePasswordForm {
    #[serde(default)]
    password: String,
}

/// `GET /s/{token}` — public share landing page.
pub async fn show(
    pool: web::Data<sqlx::SqlitePool>,
    _config: web::Data<AppConfig>,
    token: web::Path<String>,
) -> HttpResponse {
    let token = token.into_inner();
    let result: Result<ShareQueryRow, AppError> = async {
        let row = sqlx::query_as::<_, ShareQueryRow>(
            "SELECT u.username, fm.rel_path, fm.size_bytes, ps.expires_at, \
             ps.download_count, ps.password_hash \
             FROM public_shares ps \
             JOIN users u ON u.id = ps.user_id \
             JOIN files_metadata fm ON fm.file_id = ps.file_id \
             WHERE ps.token = ?",
        )
        .bind(&token)
        .fetch_optional(pool.get_ref())
        .await?
        .ok_or_else(|| AppError::NotFound("share not found or revoked".to_string()))?;
        Ok(row)
    }
    .await;
    match result {
        Ok((owner, rel_path, size_bytes, expires_at, downloads, password_hash)) => {
            let file_name = rel_path
                .rsplit('/')
                .next()
                .unwrap_or(&rel_path)
                .to_string();
            let expired = share_expired(&expires_at);
            render(ShareTemplate {
                token: token.clone(),
                file_name: storage::percent_decode(&file_name),
                file_size_display: size_display(size_bytes),
                owner,
                expired,
                needs_password: password_hash.is_some() && !expired,
                downloads_note: if downloads == 1 {
                    "1 download so far".to_string()
                } else {
                    format!("{downloads} downloads so far")
                },
            })
        }
        Err(err) => err.error_response(),
    }
}

/// `GET|POST /s/{token}/download` — stream the shared file.
///
/// Enforces share expiry (410 Gone) and password protection (403) that the
/// landing page collects; the password arrives as a `?password=` query
/// parameter or a form-encoded POST body.
pub async fn download(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    _config: web::Data<AppConfig>,
    token: web::Path<String>,
    body: web::Bytes,
) -> HttpResponse {
    let token = token.into_inner();
    let result: Result<(String, String, Option<String>, Option<String>), AppError> = async {
        let row = sqlx::query_as::<_, (String, String, Option<String>, Option<String>)>(
            "SELECT u.username, fm.rel_path, ps.password_hash, ps.expires_at \
             FROM public_shares ps \
             JOIN users u ON u.id = ps.user_id \
             JOIN files_metadata fm ON fm.file_id = ps.file_id \
             WHERE ps.token = ?",
        )
        .bind(&token)
        .fetch_optional(pool.get_ref())
        .await?
        .ok_or_else(|| AppError::NotFound("share not found or revoked".to_string()))?;
        Ok(row)
    }
    .await;
    let (owner, rel_path, password_hash, expires_at) = match result {
        Ok(row) => row,
        Err(err) => return err.error_response(),
    };

    // Expired shares are gone, matching Nextcloud semantics.
    if share_expired(&expires_at) {
        return AppError::Gone("this share link has expired".to_string()).error_response();
    }

    // Password-protected shares require the password.
    if let Some(hash) = password_hash {
        let ok = share_password_from(&req, &body)
            .is_some_and(|plain| app_passwords::verify_app_password(&plain, &hash));
        if !ok {
            return AppError::Forbidden("this share is password protected".to_string())
                .error_response();
        }
    }

    let abs = storage::user_root(&_config, &owner).join(&rel_path);
    let meta = match std::fs::metadata(&abs) {
        Ok(m) => m,
        Err(_) => return AppError::NotFound("shared file is missing".to_string()).error_response(),
    };
    if meta.is_dir() {
        return AppError::NotFound("shared item is a directory".to_string()).error_response();
    }

    // Bump the download counter.
    let _ = sqlx::query("UPDATE public_shares SET download_count = download_count + 1 WHERE token = ?")
        .bind(&token)
        .execute(pool.get_ref())
        .await;

    let file_name = abs.file_name().unwrap_or_default().to_string_lossy().to_string();
    let total = meta.len();
    // ETag + Last-Modified so repeat downloads can be validated instead of
    // re-transferred (matches the authenticated download endpoint).
    let etag = storage::etag_of(&abs).await.unwrap_or_default();
    if !etag.is_empty()
        && let Some(inm) = req.headers().get("If-None-Match").and_then(|v| v.to_str().ok())
        && crate::webdav::handlers::etag_list_matches(inm, &etag)
    {
        let mut not_modified = HttpResponse::NotModified();
        not_modified
            .insert_header(("ETag", etag))
            .insert_header(("Last-Modified", storage::http_date(&meta)));
        return not_modified.finish();
    }
    let mut response = HttpResponse::Ok();
    response
        .content_type(storage::mime_for(&abs))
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
        && let Some(plan) = storage::parse_range(range_value, total) {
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
                    let file = match tokio::fs::File::open(&abs).await {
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

    let file = match tokio::fs::File::open(&abs).await {
        Ok(f) => f,
        Err(err) => return AppError::Io(err).error_response(),
    };
    response.streaming(tokio_util::io::ReaderStream::new(file))
}