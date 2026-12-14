use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use askama::Template;

use crate::auth::extractor::authenticate_dav;
use crate::config::AppConfig;
use crate::error::AppError;
use crate::web::{quota_available_display, quota_percent, render, size_display};

#[derive(Template)]
#[template(path = "settings.html")]
struct SettingsTemplate {
    user_name: String,
    user_display: String,
    is_admin: bool,
    active_nav: String,
    used_display: String,
    quota_display: String,
    quota_percent: i64,
    quota_available_display: String,
    ssh_host: String,
    app_passwords: Vec<AppPasswordRow>,
    ssh_keys: Vec<SshKeyRow>,
    new_app_password: String,
}

#[derive(sqlx::FromRow)]
struct AppPasswordRow {
    device_name: String,
    created_at: String,
    last_used_at: String,
}

#[derive(sqlx::FromRow)]
struct SshKeyRow {
    id: String,
    title: String,
    fingerprint: String,
}

async fn load_and_render(
    req: &HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    new_app_password: String,
) -> HttpResponse {
    let user = match authenticate_dav(req.headers(), pool, config).await {
        Ok(user) => user,
        Err(err) => return err.error_response(),
    };
    let app_passwords = sqlx::query_as::<_, AppPasswordRow>(
        "SELECT device_name, created_at, COALESCE(last_used_at, '') AS last_used_at FROM app_passwords WHERE user_id = ? ORDER BY created_at",
    )
    .bind(&user.id)
    .fetch_all(pool)
    .await;
    let ssh_keys = sqlx::query_as::<_, SshKeyRow>(
        "SELECT id, title, fingerprint FROM ssh_keys WHERE user_id = ? ORDER BY created_at",
    )
    .bind(&user.id)
    .fetch_all(pool)
    .await;
    let ssh_host = config
        .server
        .external_url
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split([':', '/'])
        .next()
        .filter(|host| !host.is_empty())
        .unwrap_or("localhost")
        .to_string();
    match (app_passwords, ssh_keys) {
        (Ok(passwords), Ok(keys)) => render(SettingsTemplate {
            user_name: user.username.clone(),
            user_display: user.display_name.clone(),
            is_admin: user.role == "admin",
            active_nav: "settings".to_string(),
            used_display: size_display(user.used_bytes),
            quota_display: size_display(user.quota_bytes),
            quota_percent: quota_percent(user.used_bytes, user.quota_bytes),
            quota_available_display: quota_available_display(user.used_bytes, user.quota_bytes),
            ssh_host,
            app_passwords: passwords,
            ssh_keys: keys,
            new_app_password,
        }),
        (Err(e), _) | (_, Err(e)) => AppError::Database(e).error_response(),
    }
}

/// `GET /settings`
pub async fn show(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    load_and_render(&req, pool.get_ref(), &config, String::new()).await
}

#[derive(serde::Deserialize)]
pub struct AppPasswordForm {
    device_name: String,
}

/// `POST /settings/app-password`
pub async fn create_app_password(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<AppPasswordForm>,
) -> HttpResponse {
    let user = match authenticate_dav(req.headers(), pool.get_ref(), &config).await {
        Ok(user) => user,
        Err(err) => return err.error_response(),
    };
    let device_name = form.device_name.trim();
    if device_name.is_empty() {
        return AppError::BadRequest("device name is required".to_string()).error_response();
    }
    match crate::auth::app_passwords::create_app_password(
        pool.get_ref(),
        &user.id,
        device_name,
    )
    .await
    {
        Ok((_id, plain)) => load_and_render(&req, pool.get_ref(), &config, plain).await,
        Err(err) => err.error_response(),
    }
}

#[derive(serde::Deserialize)]
pub struct SshKeyForm {
    title: String,
    public_key: String,
}

/// `POST /settings/ssh-key`
pub async fn add_ssh_key(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<SshKeyForm>,
) -> HttpResponse {
    let user = match authenticate_dav(req.headers(), pool.get_ref(), &config).await {
        Ok(user) => user,
        Err(err) => return err.error_response(),
    };
    let title = form.title.trim();
    let public_key = form.public_key.trim();
    if title.is_empty() || public_key.is_empty() {
        return AppError::BadRequest("title and public key are required".to_string())
            .error_response();
    }
    if !public_key.starts_with("ssh-") && !public_key.starts_with("ecdsa-") {
        return AppError::BadRequest("public key must start with ssh- or ecdsa-".to_string())
            .error_response();
    }
    // Canonical SSH wire-format fingerprint (SHA256 of the decoded key
    // blob), which is what the SSH server matches against.
    let fingerprint = match crate::ssh_rsync::canonical_fingerprint(public_key) {
        Some(fp) => fp,
        None => {
            return AppError::BadRequest("invalid public key".to_string()).error_response();
        }
    };
    let id = uuid::Uuid::now_v7().to_string();
    let result = sqlx::query(
        "INSERT INTO ssh_keys (id, user_id, title, public_key, fingerprint, created_at) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&user.id)
    .bind(title)
    .bind(public_key)
    .bind(&fingerprint)
    .bind(crate::auth::users::now_utc())
    .execute(pool.get_ref())
    .await;
    match result {
        Ok(_) => load_and_render(&req, pool.get_ref(), &config, String::new()).await,
        Err(err) => AppError::Database(err).error_response(),
    }
}

#[derive(serde::Deserialize)]
pub struct SshKeyDeleteForm {
    id: String,
}

/// `POST /settings/ssh-key-delete`
pub async fn delete_ssh_key(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<SshKeyDeleteForm>,
) -> HttpResponse {
    let user = match authenticate_dav(req.headers(), pool.get_ref(), &config).await {
        Ok(user) => user,
        Err(err) => return err.error_response(),
    };
    let result = sqlx::query("DELETE FROM ssh_keys WHERE id = ? AND user_id = ?")
        .bind(&form.id)
        .bind(&user.id)
        .execute(pool.get_ref())
        .await;
    match result {
        Ok(_) => load_and_render(&req, pool.get_ref(), &config, String::new()).await,
        Err(err) => AppError::Database(err).error_response(),
    }
}