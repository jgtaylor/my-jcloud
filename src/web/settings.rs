//! User settings page: account info, quota, password change, connected
//! devices and the viewer's own public share links.
use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use askama::Template;

use crate::auth::extractor::authenticate_ui;
use crate::auth::users;
use crate::auth::{passwords, sessions};
use crate::config::AppConfig;
use crate::error::AppError;
use crate::web::{
    quota_available_display, quota_over, quota_percent, render, size_display, ui_auth_error,
};

#[derive(Template)]
#[template(path = "settings.html")]
struct SettingsTemplate {
    user_name: String,
    user_display: String,
    user_email: String,
    is_admin: bool,
    active_nav: String,
    used_display: String,
    quota_display: String,
    quota_percent: i64,
    /// Usage exceeds a finite quota — the sidebar bar renders red.
    over_quota: bool,
    quota_available_display: String,
    ssh_host: String,
    app_passwords: Vec<AppPasswordRow>,
    ssh_keys: Vec<SshKeyRow>,
    new_app_password: String,
    has_password: bool,
    password_message: String,
    profile_message: String,
    /// The viewer's own public share links (newest first), for the "My
    /// Public Share Links" card.
    shares: Vec<crate::web::ShareListRow>,
    shares_message: String,
    /// Confirmation banner for the Connected Devices card (revoke/rotate).
    app_password_message: String,
}

/// Resolve the identity for a settings request; `None` from the UI gate
/// (no Authelia headers, no session cookie, no Basic credentials) becomes
/// `Unauthorized`, which the caller maps to a redirect to `/login`.
async fn authenticate_settings(
    req: &HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
) -> Result<users::UserRow, AppError> {
    authenticate_ui(req.headers(), pool, config)
        .await?
        .ok_or_else(|| AppError::Unauthorized("login required".to_string()))
}

#[derive(sqlx::FromRow)]
struct AppPasswordRow {
    id: String,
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
    password_message: String,
    profile_message: String,
    shares_message: String,
) -> HttpResponse {
    load_and_render_with(
        req,
        pool,
        config,
        new_app_password,
        password_message,
        profile_message,
        shares_message,
        String::new(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn load_and_render_with(
    req: &HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    new_app_password: String,
    password_message: String,
    profile_message: String,
    shares_message: String,
    app_password_message: String,
) -> HttpResponse {
    let user = match authenticate_settings(req, pool, config).await {
        Ok(user) => user,
        Err(err) => return ui_auth_error(err, req),
    };
    let has_password = users::get_password_hash(pool, &user.id)
        .await
        .map(|h| h.is_some())
        .unwrap_or(false);
    let app_passwords = sqlx::query_as::<_, AppPasswordRow>(
        "SELECT id, device_name, created_at, COALESCE(last_used_at, '') AS last_used_at FROM app_passwords WHERE user_id = ? ORDER BY created_at",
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
    let shares = crate::web::load_share_rows(pool, Some(&user.id))
        .await
        .unwrap_or_default();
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
            user_email: user.email.clone(),
            is_admin: user.role == "admin",
            active_nav: "settings".to_string(),
            used_display: size_display(user.used_bytes),
            quota_display: size_display(user.quota_bytes),
            quota_percent: quota_percent(user.used_bytes, user.quota_bytes),
            over_quota: quota_over(user.used_bytes, user.quota_bytes),
            quota_available_display: quota_available_display(user.used_bytes, user.quota_bytes),
            ssh_host,
            app_passwords: passwords,
            ssh_keys: keys,
            new_app_password,
            has_password,
            password_message,
            profile_message,
            shares,
            shares_message,
            app_password_message,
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
    load_and_render(
        &req,
        pool.get_ref(),
        &config,
        String::new(),
        String::new(),
        String::new(),
        String::new(),
    )
    .await
}

/// Body of `POST /settings/app-password` — the device name for the new
/// per-device app password.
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
    let user = match authenticate_settings(&req, pool.get_ref(), &config).await {
        Ok(user) => user,
        Err(err) => return ui_auth_error(err, &req),
    };
    let device_name = form.device_name.trim();
    if device_name.is_empty() {
        return AppError::BadRequest("device name is required".to_string()).error_response();
    }
    match crate::auth::app_passwords::create_app_password(
        pool.get_ref(),
        &user.id,
        device_name,
        config.auth.session_secret.trim(),
    )
    .await
    {
        Ok((_id, plain)) => {
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                plain,
                String::new(),
                String::new(),
                String::new(),
            )
            .await
        }
        Err(err) => err.error_response(),
    }
}

/// Body of `POST /settings/app-password-delete` — the `app_passwords.id`
/// to revoke.
#[derive(serde::Deserialize)]
pub struct AppPasswordIdForm {
    id: String,
}

/// `POST /settings/app-password-delete` — revoke one device's app password.
///
/// Scoped to the authenticated user, so a forged id from another account
/// 404s. The confirmation message names the device (fetched before the
/// delete), because with several devices registered it matters which token
/// just stopped working.
pub async fn delete_app_password(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<AppPasswordIdForm>,
) -> HttpResponse {
    let user = match authenticate_settings(&req, pool.get_ref(), &config).await {
        Ok(user) => user,
        Err(err) => return ui_auth_error(err, &req),
    };
    let id = form.id.trim();
    if id.is_empty() {
        return AppError::BadRequest("'id' is required".to_string()).error_response();
    }
    let result: Result<String, AppError> = async {
        let device_name: Option<String> = sqlx::query_scalar(
            "SELECT device_name FROM app_passwords WHERE id = ? AND user_id = ?",
        )
        .bind(id)
        .bind(&user.id)
        .fetch_optional(pool.get_ref())
        .await?;
        let device_name = device_name
            .ok_or_else(|| AppError::NotFound(format!("app password '{id}' not found")))?;
        crate::auth::app_passwords::delete_app_password(pool.get_ref(), &user.id, id).await?;
        Ok(device_name)
    }
    .await;
    match result {
        Ok(device_name) => {
            load_and_render_with(
                &req,
                pool.get_ref(),
                &config,
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                format!("app password for '{device_name}' revoked"),
            )
            .await
        }
        Err(err) => err.error_response(),
    }
}

/// `POST /settings/app-password-rotate` — rotate one device's app password
/// in place.
///
/// The old token stops working immediately; the new plaintext is shown once
/// in the token banner (same one-time display as generation). The device
/// entry keeps its name and creation time, so the re-pairing history stays
/// meaningful — this is the "lost or stale token" fix that doesn't require
/// revoke-and-recreate.
pub async fn rotate_app_password(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<AppPasswordIdForm>,
) -> HttpResponse {
    let user = match authenticate_settings(&req, pool.get_ref(), &config).await {
        Ok(user) => user,
        Err(err) => return ui_auth_error(err, &req),
    };
    let id = form.id.trim();
    if id.is_empty() {
        return AppError::BadRequest("'id' is required".to_string()).error_response();
    }
    let result: Result<(String, String), AppError> = async {
        let device_name: Option<String> = sqlx::query_scalar(
            "SELECT device_name FROM app_passwords WHERE id = ? AND user_id = ?",
        )
        .bind(id)
        .bind(&user.id)
        .fetch_optional(pool.get_ref())
        .await?;
        let device_name = device_name
            .ok_or_else(|| AppError::NotFound(format!("app password '{id}' not found")))?;
        let plain = crate::auth::app_passwords::rotate_app_password(
            pool.get_ref(),
            &user.id,
            id,
            config.auth.session_secret.trim(),
        )
        .await?;
        Ok((device_name, plain))
    }
    .await;
    match result {
        Ok((device_name, plain)) => {
            load_and_render_with(
                &req,
                pool.get_ref(),
                &config,
                plain,
                String::new(),
                String::new(),
                String::new(),
                format!("password for '{device_name}' rotated — the old token no longer works"),
            )
            .await
        }
        Err(err) => err.error_response(),
    }
}

/// Body of `POST /settings/password` — current password plus the new one
/// and its confirmation.
#[derive(serde::Deserialize)]
pub struct PasswordForm {
    #[serde(default)]
    current: String,
    password: String,
    #[serde(default)]
    confirm: String,
}

/// `POST /settings/password` — set or change the local login password.
///
/// Users without a password yet can set one directly (this also covers the
/// accounts provisioned through reverse-proxy auth); users with a password
/// must supply the current one.
pub async fn change_password(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<PasswordForm>,
) -> HttpResponse {
    let user = match authenticate_settings(&req, pool.get_ref(), &config).await {
        Ok(user) => user,
        Err(err) => return ui_auth_error(err, &req),
    };
    let password = form.password.trim();
    if password.is_empty() {
        return AppError::BadRequest("password must not be empty".to_string()).error_response();
    }
    if !form.confirm.trim().is_empty() && form.confirm.trim() != password {
        return AppError::BadRequest("password confirmation does not match".to_string())
            .error_response();
    }

    // Keep the current session alive across a password change: revoke every
    // older session token but not the one issuing this request.
    let keep_from = req
        .headers()
        .get("Cookie")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            sessions::cookie_claims(v, config.auth.session_secret.trim()).map(|(_, issued)| issued)
        });

    let result: Result<(), AppError> = async {
        // A user with no local password yet may set one without proving the
        // current password (they are already authenticated).
        if let Some(hash) = users::get_password_hash(pool.get_ref(), &user.id).await?
            && !passwords::verify_password(form.current.trim(), &hash)
        {
            return Err(AppError::Forbidden(
                "current password is incorrect".to_string(),
            ));
        }
        let hash = passwords::hash_password(password)?;
        users::set_password(pool.get_ref(), &user.id, &hash).await?;
        users::audit_password_set(pool.get_ref(), &user.username, &user.username).await?;
        let revoke_epoch = keep_from.unwrap_or_else(|| chrono::Utc::now().timestamp());
        sessions::revoke_sessions_before(pool.get_ref(), &user.id, (revoke_epoch - 1).max(0)).await
    }
    .await;

    match result {
        Ok(()) => {
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                String::new(),
                "Local password updated.".to_string(),
                String::new(),
                String::new(),
            )
            .await
        }
        Err(err) => err.error_response(),
    }
}

/// Body of `POST /settings/profile` — display name and email.
#[derive(serde::Deserialize)]
pub struct ProfileForm {
    display_name: String,
    email: String,
}

/// `POST /settings/profile` — update your own display name and email.
///
/// Available to every role (no role/quota fields here); the email must stay
/// unique across accounts. The change is audit-logged as `USER_EDIT` with the
/// acting user as both actor and target.
pub async fn save_profile(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<ProfileForm>,
) -> HttpResponse {
    let user = match authenticate_settings(&req, pool.get_ref(), &config).await {
        Ok(user) => user,
        Err(err) => return ui_auth_error(err, &req),
    };
    let display_name = form.display_name.trim().to_string();
    let email = form.email.trim().to_string();
    if display_name.is_empty() {
        return AppError::BadRequest("display name is required".to_string()).error_response();
    }
    if email.is_empty() {
        return AppError::BadRequest("email is required".to_string()).error_response();
    }
    let email_taken: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE email = ? AND id != ?")
            .bind(&email)
            .bind(&user.id)
            .fetch_one(pool.get_ref())
            .await
            .unwrap_or(1);
    if email_taken > 0 {
        return AppError::BadRequest("email is already used by another account".to_string())
            .error_response();
    }

    let result: Result<(), AppError> = async {
        let mut changes = serde_json::Map::new();
        if display_name != user.display_name {
            changes.insert(
                "display_name".to_string(),
                serde_json::json!({ "from": user.display_name, "to": display_name }),
            );
        }
        if email != user.email {
            changes.insert(
                "email".to_string(),
                serde_json::json!({ "from": user.email, "to": email }),
            );
        }
        if !changes.is_empty() {
            sqlx::query(
                "UPDATE users SET display_name = ?, email = ?, updated_at = ? WHERE id = ?",
            )
            .bind(&display_name)
            .bind(&email)
            .bind(crate::auth::users::now_utc())
            .bind(&user.id)
            .execute(pool.get_ref())
            .await?;
            users::audit_user_edit(
                pool.get_ref(),
                &user.username,
                &user.username,
                &serde_json::Value::Object(changes).to_string(),
            )
            .await?;
        }
        Ok(())
    }
    .await;

    match result {
        Ok(()) => {
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                String::new(),
                String::new(),
                "Profile updated.".to_string(),
                String::new(),
            )
            .await
        }
        Err(err) => err.error_response(),
    }
}

/// Body of `POST /settings/ssh-key` — the key title and its OpenSSH
/// public-key line.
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
    let user = match authenticate_settings(&req, pool.get_ref(), &config).await {
        Ok(user) => user,
        Err(err) => return ui_auth_error(err, &req),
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
        Ok(_) => {
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            )
            .await
        }
        Err(err) => AppError::Database(err).error_response(),
    }
}

/// Body of `POST /settings/ssh-key-delete` — the `ssh_keys.id` to remove.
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
    let user = match authenticate_settings(&req, pool.get_ref(), &config).await {
        Ok(user) => user,
        Err(err) => return ui_auth_error(err, &req),
    };
    let result = sqlx::query("DELETE FROM ssh_keys WHERE id = ? AND user_id = ?")
        .bind(&form.id)
        .bind(&user.id)
        .execute(pool.get_ref())
        .await;
    match result {
        Ok(_) => {
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            )
            .await
        }
        Err(err) => AppError::Database(err).error_response(),
    }
}

/// Body of `POST /settings/share-delete` — one of the viewer's own
/// public-link tokens to revoke.
#[derive(serde::Deserialize)]
pub struct ShareDeleteForm {
    token: String,
}

/// `POST /settings/share-delete` — revoke one of the viewer's own public
/// share links. The delete is scoped to the authenticated user (`user_id`),
/// so a forged token from another account 404s. Re-renders the settings page
/// with a confirmation message.
pub async fn share_delete(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<ShareDeleteForm>,
) -> HttpResponse {
    let user = match authenticate_settings(&req, pool.get_ref(), &config).await {
        Ok(user) => user,
        Err(err) => return ui_auth_error(err, &req),
    };
    let token = form.token.trim().to_string();
    if token.is_empty() {
        return AppError::BadRequest("'token' is required".to_string()).error_response();
    }
    let result = sqlx::query("DELETE FROM public_shares WHERE token = ? AND user_id = ?")
        .bind(&token)
        .bind(&user.id)
        .execute(pool.get_ref())
        .await;
    match result {
        Ok(rows) if rows.rows_affected() > 0 => {
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                String::new(),
                String::new(),
                String::new(),
                format!("share '{token}' revoked"),
            )
            .await
        }
        Ok(_) => AppError::NotFound(format!("share '{token}' not found")).error_response(),
        Err(err) => AppError::Database(err).error_response(),
    }
}
