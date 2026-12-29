//! Admin console module tree (plan task B4).
//!
//! Shared plumbing for the admin UI lives here: [`require_admin`] gates
//! every admin handler, [`load_and_render`] / [`render_dashboard`] render
//! the admin dashboard, and [`AdminTemplate`] / [`UserAdminRow`] are the
//! dashboard's display types. The handlers live in sub-modules:
//!
//! - [`users`] — user management, offboarding with archives, share-link
//!   administration, and the `/admin` dashboard.
//! - [`logs`] — traffic / attack / login analytics over `http_access_log`
//!   and `auth_events` (`/admin/logs`, `/admin/logs/table`,
//!   `/admin/logs/export`).
//!
//! `src/main.rs` binds handlers through `crate::web::admin::*`; the glob
//! re-export below keeps those paths working unchanged.

use actix_web::{HttpRequest, HttpResponse};
use askama::Template;

use crate::{
    auth::{extractor::authenticate_ui, users::UserRow},
    config::AppConfig,
    error::AppError,
    web::{PageContext, quota_percent, render, size_display, ui_auth_error},
};

pub mod groups;
pub mod integrations;
pub mod logs;
pub mod notifications;
pub mod users;

// Keep the `crate::web::admin::<handler>` paths used by `src/main.rs`
// working unchanged while the handlers live in a sub-module.
pub use groups::*;
pub use integrations::*;
pub use notifications::*;
pub use users::*;

#[derive(Template)]
#[template(path = "admin.html")]
struct AdminTemplate {
    /// Shared chrome (identity + nav + quota widget) rendered by `base.html`.
    page: PageContext,
    /// Which admin tab is active; drives the tab-nav highlight in
    /// `partials/_admin_nav.html`.
    admin_tab: &'static str,
    total_users: usize,
    active_users: usize,
    offboarded_users: usize,
    total_used_display: String,
    total_quota_display: String,
    users: Vec<UserAdminRow>,
    message: String,
    /// Switches the `#admin-message` banner to its error variant.
    message_error: bool,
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
    let user = authenticate_ui(req, pool, config)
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
    message_error: bool,
) -> HttpResponse {
    let admin = match require_admin(req, pool, config).await {
        Ok(admin) => admin,
        Err(err) => return ui_auth_error(err, req),
    };
    // D23: purge archived users whose retention deadline has passed before
    // rendering (lazy sweep — the trashbin lazy-purge precedent).
    users::sweep_expired_archives(pool, &admin).await;
    render_dashboard(&admin, pool, config, message, message_error).await
}

/// Render the admin dashboard for an already-authenticated admin row.
///
/// Split out from [`load_and_render`] so handlers that can change the
/// acting admin's own role (e.g. a self-demotion via the edit form) can
/// still render the dashboard without re-running the admin check.
async fn render_dashboard(
    admin: &UserRow,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    message: String,
    message_error: bool,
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
                page: PageContext::from_user_with_config(admin, "admin", config),
                admin_tab: "users",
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
                message_error,
                shares,
                share_total,
                share_active,
                share_protected,
                share_expired,
            })
        }
        Err(err) => {
            // A failed user-list query must not JSON-escape the dashboard
            // (F-4 class): render it with empty rows and the error in the
            // banner. The share stats above already degrade to defaults.
            render(AdminTemplate {
                page: PageContext::from_user_with_config(admin, "admin", config),
                admin_tab: "users",
                total_users: 0,
                active_users: 0,
                offboarded_users: 0,
                total_used_display: size_display(0),
                total_quota_display: size_display(0),
                users: Vec::new(),
                message: AppError::Database(err).user_message(),
                message_error: true,
                shares,
                share_total,
                share_active,
                share_protected,
                share_expired,
            })
        }
    }
}
