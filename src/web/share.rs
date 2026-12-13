use actix_web::{HttpResponse, ResponseError, web};
use askama::Template;

use crate::config::AppConfig;
use crate::error::AppError;
use crate::web::{render, size_display};
use crate::webdav::storage;

#[derive(Template)]
#[template(path = "share.html")]
struct ShareTemplate {
    user_name: String,
    user_display: String,
    is_admin: bool,
    token: String,
    file_name: String,
    file_size_display: String,
    owner: String,
    expired: bool,
    downloads_note: String,
}

fn share_expired(expires_at: &Option<String>) -> bool {
    match expires_at {
        Some(v) => v < &crate::auth::users::now_utc(),
        None => false,
    }
}

/// `GET /s/{token}` — public share landing page.
pub async fn show(
    pool: web::Data<sqlx::SqlitePool>,
    _config: web::Data<AppConfig>,
    token: web::Path<String>,
) -> HttpResponse {
    let token = token.into_inner();
    let result: Result<(String, String, i64, Option<String>, i64), AppError> = async {
        let row = sqlx::query_as::<
            _,
            (String, String, i64, Option<String>, i64),
        >(
            "SELECT u.username, fm.rel_path, fm.size_bytes, ps.expires_at, ps.download_count \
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
        Ok((owner, rel_path, size_bytes, expires_at, downloads)) => {
            let file_name = rel_path
                .rsplit('/')
                .next()
                .unwrap_or(&rel_path)
                .to_string();
            let expired = share_expired(&expires_at);
            render(ShareTemplate {
                user_name: String::new(),
                user_display: String::new(),
                is_admin: false,
                token: token.clone(),
                file_name: storage::percent_decode(&file_name),
                file_size_display: size_display(size_bytes),
                owner,
                expired,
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

/// `GET /s/{token}/download` — stream the shared file.
pub async fn download(
    pool: web::Data<sqlx::SqlitePool>,
    _config: web::Data<AppConfig>,
    token: web::Path<String>,
) -> HttpResponse {
    let token = token.into_inner();
    let result: Result<(String, String), AppError> = async {
        let row = sqlx::query_as::<_, (String, String)>(
            "SELECT u.username, fm.rel_path \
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
    let (owner, rel_path) = match result {
        Ok(row) => row,
        Err(err) => return err.error_response(),
    };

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
    HttpResponse::Ok()
        .content_type(storage::mime_for(&abs))
        .insert_header((
            "Content-Disposition",
            format!("attachment; filename=\"{file_name}\""),
        ))
        .insert_header(("Content-Length", meta.len()))
        .streaming(tokio_util::io::ReaderStream::new(
            match tokio::fs::File::open(&abs).await {
                Ok(f) => f,
                Err(err) => return AppError::Io(err).error_response(),
            },
        ))
}