use std::path::PathBuf;

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use askama::Template;

use crate::auth::extractor::authenticate_dav;
use crate::auth::users::UserRow;
use crate::config::AppConfig;
use crate::error::AppError;
use crate::web::{quota_available_display, quota_percent, render, size_display};

#[derive(Template)]
#[template(path = "admin.html")]
struct AdminTemplate {
    user_name: String,
    user_display: String,
    is_admin: bool,
    active_nav: String,
    used_display: String,
    quota_display: String,
    quota_percent: i64,
    quota_available_display: String,
    total_users: usize,
    active_users: usize,
    offboarded_users: usize,
    total_used_display: String,
    total_quota_display: String,
    users: Vec<UserAdminRow>,
    message: String,
}

struct UserAdminRow {
    id: String,
    username: String,
    initials: String,
    email: String,
    role: String,
    status: String,
    quota_display: String,
    used_display: String,
    quota_percent: i64,
}

async fn require_admin(
    req: &HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
) -> Result<UserRow, AppError> {
    let user = authenticate_dav(req.headers(), pool, config).await?;
    if user.role != "admin" {
        return Err(AppError::Forbidden("admin access required".to_string()));
    }
    Ok(user)
}

async fn load_and_render(
    req: &HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    message: String,
) -> HttpResponse {
    let admin = match require_admin(req, pool, config).await {
        Ok(admin) => admin,
        Err(err) => return err.error_response(),
    };
    let rows = sqlx::query_as::<_, (String, String, String, String, String, i64, i64)>(
        "SELECT id, username, email, role, status, quota_bytes, used_bytes FROM users ORDER BY username",
    )
    .fetch_all(pool)
    .await;
    match rows {
        Ok(rows) => {
            let total_users = rows.len();
            let active_users = rows.iter().filter(|r| r.4 == "active").count();
            let offboarded_users = total_users - active_users;
            let total_used: i64 = rows.iter().map(|r| r.6.max(0)).sum();
            let total_quota: i64 = rows.iter().map(|r| r.5).sum();
            render(AdminTemplate {
                user_name: admin.username.clone(),
                user_display: admin.display_name.clone(),
                is_admin: true,
                active_nav: "admin".to_string(),
                used_display: size_display(admin.used_bytes),
                quota_display: size_display(admin.quota_bytes),
                quota_percent: quota_percent(admin.used_bytes, admin.quota_bytes),
                quota_available_display: quota_available_display(
                    admin.used_bytes,
                    admin.quota_bytes,
                ),
                total_users,
                active_users,
                offboarded_users,
                total_used_display: size_display(total_used),
                total_quota_display: size_display(total_quota),
                users: rows
                    .into_iter()
                    .map(
                        |(id, username, email, role, status, quota_bytes, used_bytes)| UserAdminRow {
                            id,
                            initials: username.chars().take(2).collect::<String>().to_uppercase(),
                            username,
                            email,
                            role,
                            status,
                            quota_display: size_display(quota_bytes),
                            used_display: size_display(used_bytes),
                            quota_percent: quota_percent(used_bytes, quota_bytes),
                        },
                    )
                    .collect(),
                message,
            })
        }
        Err(err) => AppError::Database(err).error_response(),
    }
}

/// `GET /admin`
pub async fn dashboard(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    load_and_render(&req, pool.get_ref(), &config, String::new()).await
}

#[derive(serde::Deserialize)]
pub struct CreateUserForm {
    username: String,
    email: String,
    #[serde(default)]
    quota_gb: Option<u64>,
}

/// `POST /admin/user`
pub async fn create_user(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<CreateUserForm>,
) -> HttpResponse {
    if let Err(err) = require_admin(&req, pool.get_ref(), &config).await {
        return err.error_response();
    }
    let username = form.username.trim().to_string();
    let email = form.email.trim().to_string();
    if username.is_empty() || email.is_empty() {
        return AppError::BadRequest("username and email are required".to_string())
            .error_response();
    }
    match crate::auth::users::create_user(
        pool.get_ref(),
        &config,
        &username,
        &email,
        "user",
    )
    .await
    {
        Ok(user) => {
            if let Some(quota_gb) = form.quota_gb {
                let _ = sqlx::query("UPDATE users SET quota_bytes = ? WHERE id = ?")
                    .bind(quota_gb as i64 * 1024 * 1024 * 1024)
                    .bind(&user.id)
                    .execute(pool.get_ref())
                    .await;
            }
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                format!("user '{username}' created"),
            )
            .await
        }
        Err(err) => err.error_response(),
    }
}

#[derive(serde::Deserialize)]
pub struct UserActionForm {
    id: String,
}

/// `POST /admin/offboard` — archive the user's files and disable the account.
pub async fn offboard(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<UserActionForm>,
) -> HttpResponse {
    if let Err(err) = require_admin(&req, pool.get_ref(), &config).await {
        return err.error_response();
    }
    let user: Option<(String, String)> = sqlx::query_as(
        "SELECT id, username FROM users WHERE id = ?",
    )
    .bind(&form.id)
    .fetch_optional(pool.get_ref())
    .await
    .ok()
    .flatten();
    let Some((user_id, username)) = user else {
        return AppError::NotFound("user not found".to_string()).error_response();
    };

    let result = archive_user(&config, &user_id, &username).await;
    match result {
        Ok(archive_path) => {
            let size = std::fs::metadata(&archive_path)
                .map(|m| m.len() as i64)
                .unwrap_or(0);
            let checksum = std::fs::read(&archive_path)
                .map(|b| hex::encode(sha256_of(&b)))
                .unwrap_or_default();
            let _ = sqlx::query(
                "INSERT INTO user_archives (id, user_id, username, archive_path, sha256_checksum, size_bytes, created_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&uuid::Uuid::now_v7().to_string())
            .bind(&user_id)
            .bind(&username)
            .bind(archive_path.to_string_lossy().to_string())
            .bind(checksum)
            .bind(size)
            .bind(crate::auth::users::now_utc())
            .execute(pool.get_ref())
            .await;
            let _ = sqlx::query(
                "UPDATE users SET status = 'offboarded', offboarded_at = ?, updated_at = ? WHERE id = ?",
            )
            .bind(crate::auth::users::now_utc())
            .bind(crate::auth::users::now_utc())
            .bind(&user_id)
            .execute(pool.get_ref())
            .await;
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                format!("'{username}' offboarded; archive stored"),
            )
            .await
        }
        Err(err) => err.error_response(),
    }
}

fn sha256_of(bytes: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).into()
}

/// Tar + zstd the user's files tree into `<data>/archives/`.
async fn archive_user(
    config: &AppConfig,
    _user_id: &str,
    username: &str,
) -> Result<PathBuf, AppError> {
    let root = crate::webdav::storage::user_root(config, username);
    let archives_dir = config.server.data_dir.join("archives");
    std::fs::create_dir_all(&archives_dir)?;
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let archive_path = archives_dir.join(format!("{username}-{stamp}.tar.zstd"));

    let file = std::fs::File::create(&archive_path)?;
    let mut encoder = zstd::Encoder::new(file, 3)?;
    {
        let mut archive = tar::Builder::new(&mut encoder);
        if root.exists() {
            archive.append_dir_all(username, &root)?;
        }
        archive.finish()?;
    }
    let _file = encoder.finish()?;
    Ok(archive_path)
}

/// `POST /admin/onboard` — re-enable an offboarded user.
pub async fn onboard(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<UserActionForm>,
) -> HttpResponse {
    if let Err(err) = require_admin(&req, pool.get_ref(), &config).await {
        return err.error_response();
    }
    let result = sqlx::query(
        "UPDATE users SET status = 'active', offboarded_at = NULL, updated_at = ? WHERE id = ?",
    )
    .bind(crate::auth::users::now_utc())
    .bind(&form.id)
    .execute(pool.get_ref())
    .await;
    match result {
        Ok(_) => load_and_render(
            &req,
            pool.get_ref(),
            &config,
            "user re-enabled".to_string(),
        )
        .await,
        Err(err) => AppError::Database(err).error_response(),
    }
}

/// `POST /admin/reindex` — rebuild the metadata index for every user.
pub async fn reindex(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    if let Err(err) = require_admin(&req, pool.get_ref(), &config).await {
        return err.error_response();
    }
    let users = sqlx::query_as::<_, (String, String)>(
        "SELECT id, username FROM users WHERE status = 'active'",
    )
    .fetch_all(pool.get_ref())
    .await;
    let mut count = 0usize;
    if let Ok(users) = users {
        for (user_id, username) in users {
            let root = crate::webdav::storage::user_root(&config, &username);
            // Full re-index: drop stale rows (files deleted outside the DAV
            // API) before rebuilding from what is on disk now.
            if crate::webdav::storage::remove_metadata(pool.get_ref(), &user_id, "")
                .await
                .is_ok()
                && crate::webdav::storage::sync_tree(pool.get_ref(), &user_id, &root)
                    .await
                    .is_ok()
            {
                let _ =
                    crate::webdav::storage::recompute_used_bytes(pool.get_ref(), &user_id).await;
                count += 1;
            }
        }
    }
    load_and_render(
        &req,
        pool.get_ref(),
        &config,
        format!("re-indexed {count} users"),
    )
    .await
}