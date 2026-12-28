//! Admin user notifications page (plan task B6): compose a notification to
//! all active users (`user_id = NULL`) or one specific user, with severity
//! `info | warning | alert`, plus the dispatch history and per-entry delete.
//!
//! When `config.integrations.notifications_webhook_url` is set, every send
//! also fans out a best-effort JSON POST (fire-and-forget; the webhook is a
//! stub per the plan and its failures never block the admin UI).

use actix_web::{HttpRequest, HttpResponse, web};
use askama::Template;
use sqlx::Row;

use crate::{
    auth::users::UserRow,
    config::AppConfig,
    error::AppError,
    web::{PageContext, render, ui_auth_error},
};

use super::require_admin;

/// One notification row joined with its recipient (when there is one).
struct NotificationView {
    id: String,
    title: String,
    body: String,
    level: String,
    target: String,
    created_at: String,
}

/// Recipient dropdown entry.
struct UserOption {
    id: String,
    username: String,
}

#[derive(Template)]
#[template(path = "admin_notifications.html")]
struct NotificationsTemplate {
    page: PageContext,
    admin_tab: &'static str,
    message: String,
    /// Switches the `#notifications-message` banner to its error variant.
    message_error: bool,
    notifications: Vec<NotificationView>,
    users: Vec<UserOption>,
}

/// Load the dispatch history, newest first. Broadcasts render as
/// "All active users".
async fn load_notification_views(
    pool: &sqlx::SqlitePool,
) -> Result<Vec<NotificationView>, AppError> {
    let rows = sqlx::query(
        "SELECT n.id, n.title, n.body, n.level, n.created_at, u.username \
         FROM user_notifications n \
         LEFT JOIN users u ON u.id = n.user_id \
         ORDER BY n.created_at DESC",
    )
    .fetch_all(pool)
    .await
    .map_err(AppError::Database)?;
    let mut views = Vec::with_capacity(rows.len());
    for row in rows {
        let username: Option<String> = row.get("username");
        views.push(NotificationView {
            id: row.get("id"),
            title: row.get("title"),
            body: row.get("body"),
            level: row.get("level"),
            created_at: row.get("created_at"),
            target: username.unwrap_or_else(|| "All active users".to_string()),
        });
    }
    Ok(views)
}

/// Load the recipient dropdown (every user, alphabetical).
async fn load_user_options(pool: &sqlx::SqlitePool) -> Result<Vec<UserOption>, AppError> {
    let rows = sqlx::query("SELECT id, username FROM users ORDER BY username")
        .fetch_all(pool)
        .await
        .map_err(AppError::Database)?;
    Ok(rows
        .into_iter()
        .map(|row| UserOption {
            id: row.get("id"),
            username: row.get("username"),
        })
        .collect())
}

/// Render the notifications page; shared by the page handler and the two
/// action handlers.
async fn render_notifications(
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    admin: &UserRow,
    message: String,
    message_error: bool,
) -> HttpResponse {
    // A failed history/recipient load must not JSON-escape the page (F-4
    // class): degrade to empty lists and surface the error in the banner.
    let mut message = message;
    let mut message_error = message_error;
    let notifications = match load_notification_views(pool).await {
        Ok(notifications) => notifications,
        Err(err) => {
            message = err.user_message();
            message_error = true;
            Vec::new()
        }
    };
    let users = match load_user_options(pool).await {
        Ok(users) => users,
        Err(err) => {
            message = err.user_message();
            message_error = true;
            Vec::new()
        }
    };
    render(NotificationsTemplate {
        page: PageContext::from_user_with_config(admin, "admin", config),
        admin_tab: "notifications",
        message,
        message_error,
        notifications,
        users,
    })
}

/// Body of `POST /admin/notifications/send`.
#[derive(serde::Deserialize)]
pub struct NotificationForm {
    title: String,
    body: String,
    #[serde(default)]
    level: String,
    /// Empty means "all active users" (broadcast).
    #[serde(default)]
    user_id: String,
}

/// Body of `POST /admin/notifications/delete`.
#[derive(serde::Deserialize)]
pub struct DeleteForm {
    id: String,
}

/// `GET /admin/notifications` — compose form plus dispatch history.
pub async fn notifications_page(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    let admin = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(admin) => admin,
        Err(err) => return ui_auth_error(err, &req),
    };
    render_notifications(pool.get_ref(), &config, &admin, String::new(), false).await
}

/// `POST /admin/notifications/send` — dispatch a notification.
pub async fn send_notification(
    req: HttpRequest,
    form: web::Form<NotificationForm>,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    let admin = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(admin) => admin,
        Err(err) => return ui_auth_error(err, &req),
    };
    let title = form.title.trim().to_string();
    let body = form.body.trim().to_string();
    if title.is_empty() || body.is_empty() {
        return render_notifications(
            pool.get_ref(),
            &config,
            &admin,
            "title and body are required".to_string(),
            true,
        )
        .await;
    }
    let level = match form.level.trim() {
        "info" | "warning" | "alert" => form.level.trim().to_string(),
        _ => {
            return render_notifications(
                pool.get_ref(),
                &config,
                &admin,
                "level must be info, warning or alert".to_string(),
                true,
            )
            .await;
        }
    };
    let user_id = form.user_id.trim();
    let target: Option<String> = if user_id.is_empty() {
        None
    } else {
        let known = sqlx::query("SELECT id FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(pool.get_ref())
            .await;
        match known {
            Ok(Some(_)) => Some(user_id.to_string()),
            Ok(None) => {
                return render_notifications(
                    pool.get_ref(),
                    &config,
                    &admin,
                    "unknown target user".to_string(),
                    true,
                )
                .await;
            }
            Err(err) => {
                let message = AppError::Database(err).user_message();
                return render_notifications(pool.get_ref(), &config, &admin, message, true).await;
            }
        }
    };

    let id = uuid::Uuid::now_v7().to_string();
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let inserted = sqlx::query(
        "INSERT INTO user_notifications \
         (id, user_id, title, body, level, created_by, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(target.as_deref())
    .bind(&title)
    .bind(&body)
    .bind(&level)
    .bind(&admin.username)
    .bind(&now)
    .execute(pool.get_ref())
    .await;
    if let Err(err) = inserted {
        let message = AppError::Database(err).user_message();
        return render_notifications(pool.get_ref(), &config, &admin, message, true).await;
    }

    // Webhook stub: best-effort fan-out when one is configured.
    let webhook = config
        .integrations
        .notifications_webhook_url
        .trim()
        .to_string();
    if !webhook.is_empty() {
        let payload = serde_json::json!({
            "title": title,
            "body": body,
            "level": level,
            "user_id": target,
        });
        actix_web::rt::spawn(async move {
            let _ = reqwest::Client::new()
                .post(&webhook)
                .header("content-type", "application/json")
                .body(payload.to_string())
                .send()
                .await;
        });
    }

    let message = match &target {
        Some(_) => format!("Notification sent to {user_id}."),
        None => "Notification sent to all active users.".to_string(),
    };
    render_notifications(pool.get_ref(), &config, &admin, message, false).await
}

/// `POST /admin/notifications/delete` — remove one notification.
pub async fn delete_notification(
    req: HttpRequest,
    form: web::Form<DeleteForm>,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    let admin = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(admin) => admin,
        Err(err) => return ui_auth_error(err, &req),
    };
    let deleted = sqlx::query("DELETE FROM user_notifications WHERE id = ?")
        .bind(&form.id)
        .execute(pool.get_ref())
        .await;
    match deleted {
        Ok(result) if result.rows_affected() == 0 => {
            return render_notifications(
                pool.get_ref(),
                &config,
                &admin,
                "notification not found".to_string(),
                true,
            )
            .await;
        }
        Ok(_) => {}
        Err(err) => {
            let message = AppError::Database(err).user_message();
            return render_notifications(pool.get_ref(), &config, &admin, message, true).await;
        }
    }
    render_notifications(
        pool.get_ref(),
        &config,
        &admin,
        "Notification deleted".to_string(),
        false,
    )
    .await
}
