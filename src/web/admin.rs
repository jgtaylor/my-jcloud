//! Admin pages: user management, offboarding with archives, and the admin
//! view of public share links.
use std::path::PathBuf;

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use askama::Template;

use crate::auth::extractor::authenticate_ui;
use crate::auth::sessions;
use crate::auth::users;
use crate::auth::users::UserRow;
use crate::config::AppConfig;
use crate::error::AppError;
use crate::web::{
    quota_available_display, quota_over, quota_percent, render, size_display, ui_auth_error,
};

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
    /// Usage exceeds a finite quota — the sidebar bar renders red.
    over_quota: bool,
    quota_available_display: String,
    total_users: usize,
    active_users: usize,
    offboarded_users: usize,
    total_used_display: String,
    total_quota_display: String,
    users: Vec<UserAdminRow>,
    message: String,
    /// Every public share link across all users (newest first), for the
    /// "Public Share Links" panel — the admin view into public access.
    shares: Vec<crate::web::ShareListRow>,
    share_total: usize,
    /// Shares whose expiry is in the future (or none).
    share_active: usize,
    /// Shares protected by a password.
    share_protected: usize,
    share_expired: usize,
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
    /// Usage exceeds the quota (quota is finite). Drives the red bar.
    over_quota: bool,
    /// Hover detail for the quota cell: exact percentage and, when over
    /// quota, the amount by which it is exceeded.
    quota_tooltip: String,
    has_password: bool,
}

async fn require_admin(
    req: &HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
) -> Result<UserRow, AppError> {
    // UI gate: Authelia headers, Basic app passwords, or local session.
    // `None` becomes Unauthorized, which the callers map to a redirect to
    // `/login` (via `ui_auth_error`).
    let user = authenticate_ui(req.headers(), pool, config)
        .await?
        .ok_or_else(|| AppError::Unauthorized("login required".to_string()))?;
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
        Err(err) => return ui_auth_error(err, req),
    };
    render_dashboard(&admin, pool, message).await
}

/// Render the admin dashboard for an already-authenticated admin row.
///
/// Split out from [`load_and_render`] so handlers that can change the
/// acting admin's own role (e.g. a self-demotion via the edit form) can
/// still render the dashboard without re-running the admin check.
async fn render_dashboard(
    admin: &UserRow,
    pool: &sqlx::SqlitePool,
    message: String,
) -> HttpResponse {
    let rows = sqlx::query_as::<_, (String, String, String, String, String, i64, i64, bool)>(
        "SELECT id, username, email, role, status, quota_bytes, used_bytes, \
         (password_hash IS NOT NULL) AS has_password FROM users ORDER BY username",
    )
    .fetch_all(pool)
    .await;
    let shares = crate::web::load_share_rows(pool, None)
        .await
        .unwrap_or_default();
    let share_total = shares.len();
    let share_active = shares.iter().filter(|s| !s.expired).count();
    let share_protected = shares.iter().filter(|s| s.password_set).count();
    let share_expired = share_total - share_active;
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
                over_quota: quota_over(admin.used_bytes, admin.quota_bytes),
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
                        |(id, username, email, role, status, quota_bytes, used_bytes, has_password)| {
                            let used = used_bytes.max(0);
                            let over_quota = quota_bytes >= 0 && used > quota_bytes;
                            // Uncapped percentage for the tooltip (the bar
                            // itself clamps to 100% via `quota_percent`).
                            let percent = if quota_bytes > 0 {
                                (used as i128 * 100) / quota_bytes as i128
                            } else {
                                0
                            };
                            let quota_tooltip = if quota_bytes < 0 {
                                String::new()
                            } else if over_quota {
                                format!(
                                    "Over quota by {} ({}% of limit) — uploads rejected until usage drops below {}",
                                    size_display(used - quota_bytes),
                                    percent,
                                    size_display(quota_bytes)
                                )
                            } else {
                                format!("{}% of quota used", percent)
                            };
                            UserAdminRow {
                                id,
                                initials: username
                                    .chars()
                                    .take(2)
                                    .collect::<String>()
                                    .to_uppercase(),
                                username,
                                email,
                                role,
                                status,
                                quota_display: size_display(quota_bytes),
                                used_display: size_display(used_bytes),
                                quota_percent: quota_percent(used_bytes, quota_bytes),
                                over_quota,
                                quota_tooltip,
                                has_password,
                            }
                        },
                    )
                    .collect(),
                message,
                shares,
                share_total,
                share_active,
                share_protected,
                share_expired,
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

/// Body of `POST /admin/users` — creates a new local user account.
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
        return ui_auth_error(err, &req);
    }
    let username = form.username.trim().to_string();
    let email = form.email.trim().to_string();
    if username.is_empty() || email.is_empty() {
        return AppError::BadRequest("username and email are required".to_string())
            .error_response();
    }
    match crate::auth::users::create_user(pool.get_ref(), &config, &username, &email, "user").await
    {
        Ok(user) => {
            if let Some(quota_gb) = form.quota_gb {
                // triage #12: the admin asked for an explicit quota; a
                // failed write must not report success while the user
                // silently keeps the default.
                if let Err(err) = sqlx::query("UPDATE users SET quota_bytes = ? WHERE id = ?")
                    .bind(quota_gb as i64 * 1024 * 1024 * 1024)
                    .bind(&user.id)
                    .execute(pool.get_ref())
                    .await
                {
                    return AppError::from(err).error_response();
                }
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

/// Body of `POST /admin/offboard` and `POST /admin/onboard` — the target
/// `users.id`.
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
        return ui_auth_error(err, &req);
    }
    let user: Option<(String, String)> =
        sqlx::query_as("SELECT id, username FROM users WHERE id = ?")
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
        Ok((archive_path, checksum)) => {
            // triage #12: propagate the archive-record and status writes —
            // the admin must not see "offboarded" while the user stays
            // `active`, the archive row is missing, or it is recorded at
            // size 0 for a real archive.
            let write_result: Result<(), AppError> = async {
                let size = std::fs::metadata(&archive_path)?.len() as i64;
                sqlx::query(
                    "INSERT INTO user_archives (id, user_id, username, archive_path, sha256_checksum, size_bytes, created_at) \
                     VALUES (?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(uuid::Uuid::now_v7().to_string())
                .bind(&user_id)
                .bind(&username)
                .bind(archive_path.to_string_lossy().to_string())
                .bind(checksum)
                .bind(size)
                .bind(crate::auth::users::now_utc())
                .execute(pool.get_ref())
                .await?;
                sqlx::query(
                    "UPDATE users SET status = 'offboarded', offboarded_at = ?, updated_at = ? WHERE id = ?",
                )
                .bind(crate::auth::users::now_utc())
                .bind(crate::auth::users::now_utc())
                .bind(&user_id)
                .execute(pool.get_ref())
                .await?;
                Ok(())
            }
            .await;
            match write_result {
                Ok(()) => {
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
        Err(err) => err.error_response(),
    }
}

/// Writer that hashes every byte on its way to the wrapped writer — the
/// archive's SHA-256 is computed while it is being written, so the offboard
/// flow never reads the finished archive back off disk.
struct Sha256Writer<W: std::io::Write> {
    inner: W,
    hasher: sha2::Sha256,
}

use sha2::Digest;

impl<W: std::io::Write> Sha256Writer<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            hasher: sha2::Sha256::new(),
        }
    }

    fn into_inner(self) -> (W, [u8; 32]) {
        (self.inner, self.hasher.finalize().into())
    }
}

impl<W: std::io::Write> std::io::Write for Sha256Writer<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.hasher.update(buf);
        self.inner.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Tar + zstd the user's files tree into `<data>/archives/`. Returns the
/// archive path and its SHA-256 (hex), computed while writing.
async fn archive_user(
    config: &AppConfig,
    _user_id: &str,
    username: &str,
) -> Result<(PathBuf, String), AppError> {
    let root = crate::webdav::storage::user_root(config, username);
    let archives_dir = config.server.data_dir.join("archives");
    std::fs::create_dir_all(&archives_dir)?;
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let archive_path = archives_dir.join(format!("{username}-{stamp}.tar.zstd"));

    let file = std::fs::File::create(&archive_path)?;
    let encoder = zstd::Encoder::new(file, 3)?;
    let mut hasher = Sha256Writer::new(encoder);
    {
        let mut archive = tar::Builder::new(&mut hasher);
        if root.exists() {
            archive.append_dir_all(username, &root)?;
        }
        archive.finish()?;
    }
    let (encoder, digest) = hasher.into_inner();
    let _file = encoder.finish()?;
    Ok((archive_path, hex::encode(digest)))
}

/// `POST /admin/onboard` — re-enable an offboarded user.
pub async fn onboard(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<UserActionForm>,
) -> HttpResponse {
    if let Err(err) = require_admin(&req, pool.get_ref(), &config).await {
        return ui_auth_error(err, &req);
    }
    let result = sqlx::query(
        "UPDATE users SET status = 'active', offboarded_at = NULL, updated_at = ? WHERE id = ?",
    )
    .bind(crate::auth::users::now_utc())
    .bind(&form.id)
    .execute(pool.get_ref())
    .await;
    match result {
        Ok(_) => {
            load_and_render(&req, pool.get_ref(), &config, "user re-enabled".to_string()).await
        }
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
        return ui_auth_error(err, &req);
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
            // API) before rebuilding from what is on disk now. Snapshot the
            // user's shares first — `public_shares.file_id` cascades on
            // delete, so without this every share would die with the old
            // rows even though the files survive.
            let shares = crate::webdav::storage::snapshot_shares(pool.get_ref(), &user_id, "")
                .await
                .unwrap_or_default();
            if crate::webdav::storage::remove_metadata(pool.get_ref(), &user_id, "")
                .await
                .is_ok()
                && crate::webdav::storage::sync_tree(pool.get_ref(), &user_id, &root)
                    .await
                    .is_ok()
            {
                // triage #10: fire-and-forget context — log the failure
                // instead of swallowing it silently.
                if let Err(err) = crate::webdav::storage::restore_shares(
                    pool.get_ref(),
                    &user_id,
                    &shares,
                    "",
                    "",
                )
                .await
                {
                    tracing::warn!(%err, %user_id, "share restore after offboard re-index failed");
                }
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

/// Body of `POST /admin/password` — the target user and their new local
/// login password.
#[derive(serde::Deserialize)]
pub struct SetPasswordForm {
    id: String,
    password: String,
}

/// `POST /admin/password` — set or reset a user's local login password.
///
/// This is the admin-side escape hatch for accounts provisioned through
/// reverse-proxy auth (or with no password yet): the new Argon2id hash is
/// stored on the `users` row and enables the local-login fallback channel.
pub async fn set_password(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<SetPasswordForm>,
) -> HttpResponse {
    if let Err(err) = require_admin(&req, pool.get_ref(), &config).await {
        return ui_auth_error(err, &req);
    }
    let password = form.password.trim();
    if password.is_empty() {
        return AppError::BadRequest("password must not be empty".to_string()).error_response();
    }
    let target: Option<(String, String)> =
        sqlx::query_as("SELECT id, username FROM users WHERE id = ?")
            .bind(&form.id)
            .fetch_optional(pool.get_ref())
            .await
            .ok()
            .flatten();
    let Some((user_id, username)) = target else {
        return AppError::NotFound("user not found".to_string()).error_response();
    };

    let result: Result<(), AppError> = async {
        let hash = crate::auth::passwords::hash_password(password)?;
        users::set_password(pool.get_ref(), &user_id, &hash).await?;
        users::audit_password_set(pool.get_ref(), &username, &username).await?;
        // A password change ends all existing sessions for that user.
        sessions::revoke_sessions_before(pool.get_ref(), &user_id, chrono::Utc::now().timestamp())
            .await
    }
    .await;

    match result {
        Ok(()) => {
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                format!("local password set for '{username}'"),
            )
            .await
        }
        Err(err) => err.error_response(),
    }
}

// ---------------------------------------------------------------------------
// Share links (admin view of public access)
// ---------------------------------------------------------------------------

/// Body of `POST /admin/share-delete` — the public-link token to revoke.
#[derive(serde::Deserialize)]
pub struct ShareActionForm {
    token: String,
}

/// `POST /admin/share-delete` — revoke any user's public share link from the
/// admin console (the token scopes the delete; no owner check — admins see
/// everything). Re-renders the dashboard with a confirmation message.
pub async fn share_delete(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<ShareActionForm>,
) -> HttpResponse {
    if let Err(err) = require_admin(&req, pool.get_ref(), &config).await {
        return ui_auth_error(err, &req);
    }
    let token = form.token.trim().to_string();
    if token.is_empty() {
        return AppError::BadRequest("'token' is required".to_string()).error_response();
    }
    let result = sqlx::query("DELETE FROM public_shares WHERE token = ?")
        .bind(&token)
        .execute(pool.get_ref())
        .await;
    match result {
        Ok(rows) if rows.rows_affected() > 0 => {
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                format!("share '{token}' revoked"),
            )
            .await
        }
        Ok(_) => AppError::NotFound(format!("share '{token}' not found")).error_response(),
        Err(err) => AppError::Database(err).error_response(),
    }
}

// ---------------------------------------------------------------------------
// Edit user (profile / role / status / quota)
// ---------------------------------------------------------------------------

const GIB: i64 = 1024 * 1024 * 1024;

/// Row shape of the target-user lookup used by the edit handlers:
/// `(id, username, email, display_name, role, status, quota_bytes, used_bytes)`.
type EditTargetRow = (String, String, String, String, String, String, i64, i64);

/// Field values for rendering the edit form — either the stored values (GET)
/// or the submitted values (POST validation-error re-render).
struct EditFormView {
    id: String,
    username: String,
    email: String,
    display_name: String,
    role: String,
    status: String,
    quota_gib_input: String,
    used_display: String,
}

#[derive(Template)]
#[template(path = "admin_edit.html")]
struct AdminEditTemplate {
    // base.html context (the acting admin's own identity/quota)
    user_name: String,
    user_display: String,
    is_admin: bool,
    active_nav: String,
    used_display: String,
    quota_display: String,
    quota_percent: i64,
    /// Usage exceeds a finite quota — the sidebar bar renders red.
    over_quota: bool,
    quota_available_display: String,
    // the edited user
    target: EditFormView,
    target_offboarded: bool,
    message: String,
}

async fn load_edit_target(pool: &sqlx::SqlitePool, id: &str) -> Option<EditTargetRow> {
    sqlx::query_as::<_, EditTargetRow>(
        "SELECT id, username, email, display_name, role, status, quota_bytes, used_bytes \
         FROM users WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

fn render_edit_page(
    admin: &UserRow,
    target: EditFormView,
    offboarded: bool,
    message: String,
) -> HttpResponse {
    render(AdminEditTemplate {
        user_name: admin.username.clone(),
        user_display: admin.display_name.clone(),
        is_admin: true,
        active_nav: "admin".to_string(),
        used_display: size_display(admin.used_bytes),
        quota_display: size_display(admin.quota_bytes),
        quota_percent: quota_percent(admin.used_bytes, admin.quota_bytes),
        over_quota: quota_over(admin.used_bytes, admin.quota_bytes),
        quota_available_display: quota_available_display(admin.used_bytes, admin.quota_bytes),
        target,
        target_offboarded: offboarded,
        message,
    })
}

/// `GET /admin/edit?id=<uuid>` — render the edit form pre-filled with the
/// target user's current values. Admin-only (`require_admin` → 403).
pub async fn edit_user_form(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    query: web::Query<EditUserQuery>,
) -> HttpResponse {
    let admin = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(admin) => admin,
        Err(err) => return ui_auth_error(err, &req),
    };
    let target = match load_edit_target(pool.get_ref(), &query.id).await {
        Some(target) => target,
        None => return AppError::NotFound("user not found".to_string()).error_response(),
    };
    let (id, username, email, display_name, role, status, quota_bytes, used_bytes) = target;
    let quota_gib_input = if quota_bytes < 0 {
        String::new()
    } else {
        (quota_bytes / GIB).to_string()
    };
    render_edit_page(
        &admin,
        EditFormView {
            id,
            username,
            email,
            display_name,
            role,
            status: status.clone(),
            quota_gib_input,
            used_display: size_display(used_bytes),
        },
        status == "offboarded",
        String::new(),
    )
}

/// Query params for `GET /admin/users/edit` — which `users.id` to edit.
#[derive(serde::Deserialize)]
pub struct EditUserQuery {
    id: String,
}

/// Body of `POST /admin/users/edit` — the profile fields replacing the
/// user's row.
#[derive(serde::Deserialize)]
pub struct EditUserForm {
    id: String,
    display_name: String,
    email: String,
    role: String,
    /// Empty when the target is offboarded (the select is disabled client-side).
    #[serde(default)]
    status: String,
    /// GiB as text; empty means unlimited.
    #[serde(default)]
    quota_gb: String,
}

/// `POST /admin/edit` — validate and apply the edit, then return to the
/// dashboard with a confirmation message.
///
/// Guardrails: email must stay unique (excluding the target); role must be
/// `admin`/`user`; status must be `active`/`suspended` (offboarded targets
/// keep their status — use Offboard/Re-enable for the lifecycle); demoting or
/// suspending the last active admin is rejected. Every applied change is
/// audit-logged as `USER_EDIT` with an old→new diff; suspending also revokes
/// the target's existing sessions.
pub async fn edit_user_save(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<EditUserForm>,
) -> HttpResponse {
    let admin = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(admin) => admin,
        Err(err) => return ui_auth_error(err, &req),
    };
    let target = match load_edit_target(pool.get_ref(), &form.id).await {
        Some(target) => target,
        None => return AppError::NotFound("user not found".to_string()).error_response(),
    };
    let (t_id, t_username, t_email, t_display, t_role, t_status, t_quota, t_used) = target;

    let display_name = form.display_name.trim().to_string();
    let email = form.email.trim().to_string();
    let role = form.role.trim().to_string();
    let status = form.status.trim().to_string();
    let quota_raw = form.quota_gb.trim().to_string();

    // Re-render helper: submitted values on validation failure, stored values
    // otherwise (only the stored path needs the used-bytes display).
    let render_with_error = |message: String| {
        render_edit_page(
            &admin,
            EditFormView {
                id: t_id.clone(),
                username: t_username.clone(),
                email: if email.is_empty() {
                    t_email.clone()
                } else {
                    email.clone()
                },
                display_name: if display_name.is_empty() {
                    t_display.clone()
                } else {
                    display_name.clone()
                },
                role: if role.is_empty() {
                    t_role.clone()
                } else {
                    role.clone()
                },
                status: if status.is_empty() {
                    t_status.clone()
                } else {
                    status.clone()
                },
                quota_gib_input: quota_raw.clone(),
                used_display: size_display(t_used),
            },
            t_status == "offboarded",
            message,
        )
    };

    if display_name.is_empty() {
        return render_with_error("display name is required".to_string());
    }
    if email.is_empty() {
        return render_with_error("email is required".to_string());
    }
    if role != "admin" && role != "user" {
        return render_with_error("role must be admin or user".to_string());
    }

    // Offboarded targets keep their lifecycle status here; the dashboard's
    // Offboard/Re-enable buttons remain the way to change it.
    let effective_status = if t_status == "offboarded" || status.is_empty() {
        t_status.clone()
    } else {
        status.clone()
    };
    if effective_status != "active" && effective_status != "suspended" {
        return render_with_error("status must be active or suspended".to_string());
    }

    // Email uniqueness (excluding the target's own row).
    let email_taken: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE email = ? AND id != ?")
            .bind(&email)
            .bind(&t_id)
            .fetch_one(pool.get_ref())
            .await
            .unwrap_or(1);
    if email_taken > 0 {
        return render_with_error("email is already used by another account".to_string());
    }

    // Quota: blank = unlimited (-1 bytes); otherwise a whole number of GiB.
    let quota_bytes = if quota_raw.is_empty() {
        -1i64
    } else {
        match quota_raw.parse::<i64>() {
            Ok(gib) if gib > 0 => match gib.checked_mul(GIB) {
                Some(bytes) => bytes,
                None => return render_with_error("quota is too large".to_string()),
            },
            _ => {
                return render_with_error(
                    "quota must be a positive whole number of GiB (or blank for unlimited)"
                        .to_string(),
                );
            }
        }
    };

    // Last-active-admin protection: demoting or suspending the only active
    // admin would lock everyone out of the Admin Console.
    if t_role == "admin"
        && t_status == "active"
        && (role != "admin" || effective_status != "active")
    {
        let other_admins: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM users WHERE role = 'admin' AND status = 'active' AND id != ?",
        )
        .bind(&t_id)
        .fetch_one(pool.get_ref())
        .await
        .unwrap_or(0);
        if other_admins == 0 {
            return render_with_error("cannot demote or suspend the last active admin".to_string());
        }
    }

    // Apply the edit.
    let update = sqlx::query(
        "UPDATE users SET display_name = ?, email = ?, role = ?, status = ?, \
         quota_bytes = ?, updated_at = ? WHERE id = ?",
    )
    .bind(&display_name)
    .bind(&email)
    .bind(&role)
    .bind(&effective_status)
    .bind(quota_bytes)
    .bind(crate::auth::users::now_utc())
    .bind(&t_id)
    .execute(pool.get_ref())
    .await;
    if let Err(err) = update {
        return AppError::Database(err).error_response();
    }

    // Audit only the fields that actually changed.
    let mut changes = serde_json::Map::new();
    if display_name != t_display {
        changes.insert(
            "display_name".to_string(),
            serde_json::json!({ "from": t_display, "to": display_name }),
        );
    }
    if email != t_email {
        changes.insert(
            "email".to_string(),
            serde_json::json!({ "from": t_email, "to": email }),
        );
    }
    if role != t_role {
        changes.insert(
            "role".to_string(),
            serde_json::json!({ "from": t_role, "to": role }),
        );
    }
    if effective_status != t_status {
        changes.insert(
            "status".to_string(),
            serde_json::json!({ "from": t_status, "to": effective_status }),
        );
    }
    if quota_bytes != t_quota {
        changes.insert(
            "quota_bytes".to_string(),
            serde_json::json!({ "from": t_quota, "to": quota_bytes }),
        );
    }

    let change_count = changes.len();
    let audit_result: Result<(), AppError> = async {
        if change_count > 0 {
            users::audit_user_edit(
                pool.get_ref(),
                &admin.username,
                &t_username,
                &serde_json::Value::Object(changes).to_string(),
            )
            .await?;
            // Suspending ends the user's existing sessions immediately.
            if effective_status == "suspended" && t_status != "suspended" {
                sessions::revoke_sessions_before(
                    pool.get_ref(),
                    &t_id,
                    chrono::Utc::now().timestamp(),
                )
                .await?;
            }
        }
        Ok(())
    }
    .await;
    if let Err(err) = audit_result {
        return err.error_response();
    }

    let message = if change_count == 0 {
        format!("user '{t_username}' unchanged")
    } else {
        format!("user '{t_username}' updated ({change_count} field(s) changed)")
    };

    // Re-read the acting admin before rendering: the edit may have changed
    // the admin's own role/quota (e.g. a self-demotion), and rendering via
    // `load_and_render` would re-run the admin check and 403 the demoted
    // self. On lookup failure the stale row is good enough to render.
    let fresh_admin = users::get_user_by_id(pool.get_ref(), &admin.id)
        .await
        .ok()
        .flatten();
    render_dashboard(
        fresh_admin.as_ref().unwrap_or(&admin),
        pool.get_ref(),
        message,
    )
    .await
}
