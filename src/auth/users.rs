//! The `users` table: row type, lookups, provisioning, quota and status
//! helpers used by every auth path.
use chrono::Utc;
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::{config::AppConfig, error::AppError};

/// Row shape for the `users` table (see `docs/reference/DATABASE_SCHEMA.md`).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct UserRow {
    /// UUIDv7 primary key (`users.id`).
    pub id: String,
    /// Login name; unique, case-insensitive.
    pub username: String,
    /// Contact email (used for notifications and password resets).
    pub email: String,
    /// Name shown in the UI and to sync clients; defaults to the username.
    pub display_name: String,
    /// Preferred UI language (e.g. `de_DE`); `None` = unset (D12).
    pub language: Option<String>,
    /// IANA timezone name (e.g. `Europe/Berlin`); `None` = unset (D12).
    pub timezone: Option<String>,
    /// JSON array of additional mail addresses; `None` = unset (D12).
    pub additional_mail: Option<String>,
    /// `admin` or `user` — gates the admin console.
    pub role: String,
    /// `active`, `suspended`, or an offboarding-lifecycle state
    /// (`offboarding`/`archived`/`purged`) — non-`active` accounts cannot log
    /// in (D23).
    pub status: String,
    /// Storage quota in bytes (`quota_bytes` from config when unset).
    pub quota_bytes: i64,
    /// Bytes currently counted against the quota.
    pub used_bytes: i64,
    /// Creation timestamp (ISO-8601 UTC).
    pub created_at: String,
    /// Last-update timestamp (ISO-8601 UTC).
    pub updated_at: String,
}

impl UserRow {
    /// Whether this user's role is `admin` (gates the admin console and the
    /// admin-only routes).
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }

    /// Whether the account's status is `active` — suspended and
    /// offboarding-lifecycle accounts (`offboarding`/`archived`/`purged`)
    /// fail to log in and are excluded from the user list's active actions.
    pub fn is_active(&self) -> bool {
        self.status == "active"
    }
}

/// ISO-8601 UTC timestamp used for all `*_at` columns.
pub fn now_utc() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Provision `<data_dir>/users/<username>/{files,uploads,trashbin}` on disk.
///
/// # Errors
///
/// `AppError::Io` when any of the three subdirectories cannot be created
/// under the user's root.
pub fn provision_directories(config: &AppConfig, username: &str) -> Result<(), AppError> {
    let root = config.server.data_dir.join("users").join(username);
    for sub in ["files", "uploads", "trashbin"] {
        std::fs::create_dir_all(root.join(sub))?;
    }
    Ok(())
}

/// Look up a user by primary key (UUIDv7 id).
pub async fn get_user_by_id(pool: &SqlitePool, id: &str) -> Result<Option<UserRow>, AppError> {
    let row = sqlx::query_as::<_, UserRow>(
        "SELECT id, username, email, display_name, language, timezone, additional_mail, \
         role, status, quota_bytes, used_bytes, created_at, updated_at FROM users WHERE id = ?",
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
        "SELECT id, username, email, display_name, language, timezone, additional_mail, \
         role, status, quota_bytes, used_bytes, created_at, updated_at FROM users WHERE username = ?",
    )
    .bind(username)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Validate a username for filesystem and wire use (SEC-ARCH review #5).
///
/// Usernames are joined straight onto `<data_dir>/users/<username>`, so an
/// unvalidated name (`../evil`, a bare `.`, an embedded slash) breaks the
/// per-user directory layout and every path computation that derives from
/// it. Rules: non-empty, at most 64 characters, `[A-Za-z0-9._-]` only, and
/// not `.` or `..`.
pub fn valid_username(username: &str) -> bool {
    !username.is_empty()
        && username.len() <= 64
        && username != "."
        && username != ".."
        && username
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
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
    if !valid_username(username) {
        return Err(AppError::BadRequest(format!(
            "invalid username '{username}' (allowed: [A-Za-z0-9._-], not '.' or '..', max 64 characters)"
        )));
    }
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
        language: None,
        timezone: None,
        additional_mail: None,
        role: role.to_string(),
        status: "active".to_string(),
        quota_bytes,
        used_bytes: 0,
        created_at: now.clone(),
        updated_at: now,
    })
}

/// Fetch the stored local-login password hash (Argon2id PHC) for a user.
///
/// `None` means the user has never set a local password: they can only
/// authenticate via reverse-proxy headers or app-password Basic auth.
pub async fn get_password_hash(
    pool: &SqlitePool,
    user_id: &str,
) -> Result<Option<String>, AppError> {
    let row =
        sqlx::query_scalar::<_, Option<String>>("SELECT password_hash FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(pool)
            .await?;
    Ok(row.flatten())
}

/// Store (or replace) a user's local-login password hash.
pub async fn set_password(pool: &SqlitePool, user_id: &str, hash: &str) -> Result<(), AppError> {
    let now = now_utc();
    sqlx::query(
        "UPDATE users SET password_hash = ?, password_updated_at = ?, updated_at = ? WHERE id = ?",
    )
    .bind(hash)
    .bind(&now)
    .bind(&now)
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Atomically claim the instance's first local password.
///
/// The claim is a single conditional UPDATE: it succeeds (returns `true`)
/// only while no OTHER user already has a password. Concurrent bootstrap
/// logins are serialised by SQLite's write lock, so exactly one claimant
/// wins (SEC-ARCH bootstrap race: the previous check-then-set sequence let
/// two concurrent first logins both become admin).
///
/// # Errors
///
/// Propagates database errors as [`AppError::Database`].
pub async fn claim_first_password(
    pool: &SqlitePool,
    user_id: &str,
    hash: &str,
) -> Result<bool, AppError> {
    let now = now_utc();
    let result = sqlx::query(
        "UPDATE users SET password_hash = ?, password_updated_at = ?, updated_at = ? \
         WHERE id = ? \
           AND NOT EXISTS (SELECT 1 FROM users WHERE password_hash IS NOT NULL AND id != ?)",
    )
    .bind(hash)
    .bind(&now)
    .bind(&now)
    .bind(user_id)
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Whether any user has a local-login password configured yet.
///
/// While this is false the login page runs in bootstrap mode: the first
/// successful login creates/claims an admin account (see `web::login`).
pub async fn any_password_configured(pool: &SqlitePool) -> Result<bool, AppError> {
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE password_hash IS NOT NULL")
            .fetch_one(pool)
            .await?;
    Ok(count > 0)
}

/// Record a local-password (re)set in the lifecycle audit trail.
pub async fn audit_password_set(
    pool: &SqlitePool,
    actor_username: &str,
    target_username: &str,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO lifecycle_audit_log (actor_username, target_username, action, \
         details_json, created_at) VALUES (?, ?, 'SET_PASSWORD', ?, ?)",
    )
    .bind(actor_username)
    .bind(target_username)
    .bind("{}")
    .bind(now_utc())
    .execute(pool)
    .await?;
    Ok(())
}

/// Record a profile/role/status/quota edit in the lifecycle audit trail.
///
/// `details_json` carries an old→new diff of only the fields that changed,
/// so administrators can reconstruct what an edit did.
pub async fn audit_user_edit(
    pool: &SqlitePool,
    actor_username: &str,
    target_username: &str,
    details_json: &str,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO lifecycle_audit_log (actor_username, target_username, action, \
         details_json, created_at) VALUES (?, ?, 'USER_EDIT', ?, ?)",
    )
    .bind(actor_username)
    .bind(target_username)
    .bind(details_json)
    .bind(now_utc())
    .execute(pool)
    .await?;
    Ok(())
}

/// Record an offboarding-lifecycle transition (D23) in the audit trail.
///
/// `action` is one of `OFFBOARD`, `ARCHIVE`, `PURGE`, `REINDEX` (uppercase,
/// matching the other lifecycle actions); `details_json` carries the
/// transition context (archive path, checksum, counts) as a JSON object.
pub async fn audit_lifecycle(
    pool: &SqlitePool,
    actor_username: &str,
    target_username: &str,
    action: &str,
    details_json: &str,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO lifecycle_audit_log (actor_username, target_username, action, \
         details_json, created_at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(actor_username)
    .bind(target_username)
    .bind(action)
    .bind(details_json)
    .bind(now_utc())
    .execute(pool)
    .await?;
    Ok(())
}

/// Resolve an authenticated browser identity from reverse-proxy headers.
///
/// When `auth.proxy_mode` is enabled, trusts `Remote-User` /
/// `Remote-Email` / `Remote-Groups` injected by Caddy + Authelia and
/// auto-provisions the user on first login if `auth.auto_create_users`.
/// Returns an error when the identity is missing or not permitted.
pub async fn authenticate_from_headers(
    pool: &SqlitePool,
    config: &AppConfig,
    remote_user: Option<&str>,
    remote_email: Option<&str>,
    remote_groups: &[String],
) -> Result<UserRow, AppError> {
    let username = remote_user
        .ok_or_else(|| AppError::Unauthorized("missing Remote-User header".to_string()))?;

    match get_user_by_username(pool, username).await? {
        Some(mut user) => {
            if !user.is_active() {
                return Err(AppError::Forbidden(format!(
                    "user '{}' is not active (status: {})",
                    username, user.status
                )));
            }
            // Role follows admin_group membership on every header login
            // (SEC-ARCH review #4): a user removed from the admin group is
            // demoted, a new member is promoted. The last active admin is
            // never demoted, mirroring the Admin Console rule.
            let in_admin_group = remote_groups.iter().any(|g| g == &config.auth.admin_group);
            if in_admin_group != (user.role == "admin") {
                let other_admins: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM users WHERE role = 'admin' AND status = 'active' AND id <> ?",
                )
                .bind(&user.id)
                .fetch_one(pool)
                .await?;
                let demoting = user.role == "admin";
                if !(demoting && other_admins == 0) {
                    let new_role = if in_admin_group { "admin" } else { "user" };
                    sqlx::query("UPDATE users SET role = ?, updated_at = ? WHERE id = ?")
                        .bind(new_role)
                        .bind(now_utc())
                        .bind(&user.id)
                        .execute(pool)
                        .await?;
                    let _ = audit_user_edit(
                        pool,
                        username,
                        username,
                        &format!(
                            "{{\"role\":\"{}->{}\",\"source\":\"remote-groups\"}}",
                            user.role, new_role
                        ),
                    )
                    .await;
                    user.role = new_role.to_string();
                }
            }
            Ok(user)
        }
        None if config.auth.auto_create_users => {
            let email = remote_email
                .filter(|e| !e.is_empty())
                .map(|e| e.to_string())
                .unwrap_or_else(|| format!("{username}@users.local"));
            // Admin rights follow the admin_group membership.
            let role = if remote_groups.iter().any(|g| g == &config.auth.admin_group) {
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
    config
        .server
        .data_dir
        .join("users")
        .join(username)
        .join("files")
}

use std::path::PathBuf;
