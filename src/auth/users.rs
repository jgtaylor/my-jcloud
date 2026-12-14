use chrono::Utc;
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::config::AppConfig;
use crate::error::AppError;

/// Row shape for the `users` table (see `docs/DATABASE_SCHEMA.md`).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct UserRow {
    pub id: String,
    pub username: String,
    pub email: String,
    pub display_name: String,
    pub role: String,
    pub status: String,
    pub quota_bytes: i64,
    pub used_bytes: i64,
    pub created_at: String,
    pub updated_at: String,
}

impl UserRow {
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }

    pub fn is_active(&self) -> bool {
        self.status == "active"
    }
}

/// ISO-8601 UTC timestamp used for all `*_at` columns.
pub fn now_utc() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Provision `<data_dir>/users/<username>/{files,uploads,trashbin}` on disk.
pub fn provision_directories(config: &AppConfig, username: &str) -> Result<(), AppError> {
    let root = config.server.data_dir.join("users").join(username);
    for sub in ["files", "uploads", "trashbin"] {
        std::fs::create_dir_all(root.join(sub))?;
    }
    Ok(())
}

/// Look up a user by primary key (UUIDv7 id).
pub async fn get_user_by_id(
    pool: &SqlitePool,
    id: &str,
) -> Result<Option<UserRow>, AppError> {
    let row = sqlx::query_as::<_, UserRow>(
        "SELECT id, username, email, display_name, role, status, quota_bytes, used_bytes, \
         created_at, updated_at FROM users WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Look up a user by username (case-sensitive, matching the on-disk layout).
pub async fn get_user_by_username(
    pool: &SqlitePool,
    username: &str,
) -> Result<Option<UserRow>, AppError> {
    let row = sqlx::query_as::<_, UserRow>(
        "SELECT id, username, email, display_name, role, status, quota_bytes, used_bytes, \
         created_at, updated_at FROM users WHERE username = ?",
    )
    .bind(username)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Create a `users` row, provision its directories, and write the
/// `ONBOARD` lifecycle audit entry.
pub async fn create_user(
    pool: &SqlitePool,
    config: &AppConfig,
    username: &str,
    email: &str,
    role: &str,
) -> Result<UserRow, AppError> {
    let id = Uuid::now_v7().to_string();
    let now = now_utc();
    let quota_bytes = config.auth.default_quota_gb as i64 * 1024 * 1024 * 1024;

    sqlx::query(
        "INSERT INTO users (id, username, email, display_name, role, status, quota_bytes, \
         used_bytes, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, 'active', ?, 0, ?, ?)",
    )
    .bind(&id)
    .bind(username)
    .bind(email)
    .bind(username) // display_name defaults to username
    .bind(role)
    .bind(quota_bytes)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await?;

    provision_directories(config, username)?;

    sqlx::query(
        "INSERT INTO lifecycle_audit_log (actor_username, target_username, action, \
         details_json, created_at) VALUES ('system', ?, 'ONBOARD', ?, ?)",
    )
    .bind(username)
    .bind("{}")
    .bind(&now)
    .execute(pool)
    .await?;

    tracing::info!(username, role, "user created");
    Ok(UserRow {
        id,
        username: username.to_string(),
        email: email.to_string(),
        display_name: username.to_string(),
        role: role.to_string(),
        status: "active".to_string(),
        quota_bytes,
        used_bytes: 0,
        created_at: now.clone(),
        updated_at: now,
    })
}

/// Resolve an authenticated browser identity from reverse-proxy headers.
///
/// When `auth.proxy_mode` is enabled, trusts `Remote-User` /
/// `Remote-Email` / `Remote-Groups` injected by Caddy + Authelia and
/// auto-provisions the user on first login if `auth.auto_create_users`.
/// Returns an error when the identity is missing or not permitted.
///
/// When no headers are present and `auth.dev_user` is configured, that
/// username is used instead (with admin rights) so the web UI works on a
/// bare localhost without a reverse proxy.
pub async fn authenticate_from_headers(
    pool: &SqlitePool,
    config: &AppConfig,
    remote_user: Option<&str>,
    remote_email: Option<&str>,
    remote_groups: &[String],
) -> Result<UserRow, AppError> {
    let dev_fallback = remote_user.is_none() && config.auth.dev_user.is_some();
    let username = match (remote_user, config.auth.dev_user.as_deref()) {
        (Some(u), _) => Some(u),
        (None, Some(dev)) => Some(dev),
        (None, None) => None,
    }
    .ok_or_else(|| AppError::Unauthorized("missing Remote-User header".to_string()))?;

    match get_user_by_username(pool, username).await? {
        Some(user) => {
            if !user.is_active() {
                return Err(AppError::Forbidden(format!(
                    "user '{}' is not active (status: {})",
                    username, user.status
                )));
            }
            Ok(user)
        }
        None if config.auth.auto_create_users => {
            let email = remote_email
                .filter(|e| !e.is_empty())
                .map(|e| e.to_string())
                .unwrap_or_else(|| format!("{username}@users.local"));
            // The dev fallback always gets admin rights (no proxy supplies
            // groups); header auth follows the admin_group membership.
            let role = if dev_fallback
                || remote_groups
                    .iter()
                    .any(|g| g == &config.auth.admin_group)
            {
                "admin"
            } else {
                "user"
            };
            create_user(pool, config, username, &email, role).await
        }
        None => Err(AppError::Forbidden(format!(
            "unknown user '{}' (auto_create_users disabled)",
            username
        ))),
    }
}

/// Path to a user's WebDAV/Rsync files root.
pub fn user_files_root(config: &AppConfig, username: &str) -> PathBuf {
    config.server.data_dir.join("users").join(username).join("files")
}

use std::path::PathBuf;