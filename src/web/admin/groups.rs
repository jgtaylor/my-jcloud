//! B5 — user-group management (plan task B5).
//!
//! Groups back internal sharing: a group can be the `target_type` of an
//! `internal_shares` row, so deleting a group must also drop the shares
//! that point at it (migration 0011 does not FK `internal_shares` to
//! `groups`). Membership changes are form POSTs that redirect back to the
//! groups page with a status message.
use std::collections::HashMap;

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use askama::Template;
use uuid::Uuid;

use crate::{
    auth::users as auth_users,
    config::AppConfig,
    error::AppError,
    web::{PageContext, render, ui_auth_error},
};

use super::require_admin;

/// One group plus its member rows, as rendered on the groups page.
struct GroupView {
    id: String,
    name: String,
    description: String,
    created_at: String,
    members: Vec<MemberView>,
}

/// A group member (user + membership role), as rendered on the groups page.
struct MemberView {
    user_id: String,
    username: String,
    role: String,
    added_at: String,
}

/// One selectable user in the "add member" dropdowns.
struct UserOption {
    id: String,
    username: String,
}

/// Template model for `templates/admin_groups.html`.
#[derive(Template)]
#[template(path = "admin_groups.html")]
struct AdminGroupsTemplate {
    page: PageContext,
    admin_tab: &'static str,
    groups: Vec<GroupView>,
    users: Vec<UserOption>,
    message: String,
}

/// `GET /admin/groups` — list groups, members, and add-member forms.
pub async fn groups_page(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    let admin = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(admin) => admin,
        Err(err) => return ui_auth_error(err, &req),
    };
    let groups = match load_group_views(pool.get_ref()).await {
        Ok(groups) => groups,
        Err(err) => return err.error_response(),
    };
    let users = match load_user_options(pool.get_ref()).await {
        Ok(users) => users,
        Err(err) => return err.error_response(),
    };
    render(AdminGroupsTemplate {
        page: PageContext::from_user_with_config(&admin, "admin", &config),
        admin_tab: "groups",
        groups,
        users,
        message: String::new(),
    })
}

/// Body of `POST /admin/groups/create`.
#[derive(serde::Deserialize)]
pub struct CreateGroupForm {
    name: String,
    #[serde(default)]
    description: String,
}

/// `POST /admin/groups/create` — create a group.
///
/// Names must be lowercase alphanumerics, hyphens, or underscores
/// (1–64 chars); a duplicate name answers 409 Conflict.
pub async fn create_group(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<CreateGroupForm>,
) -> HttpResponse {
    let admin = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(admin) => admin,
        Err(err) => return ui_auth_error(err, &req),
    };
    let name = form.name.trim().to_string();
    if !valid_group_name(&name) {
        return AppError::BadRequest(
            "group name must be 1-64 characters of lowercase letters, digits, hyphens, or underscores"
                .to_string(),
        )
        .error_response();
    }
    let description = form.description.trim().to_string();
    let id = Uuid::now_v7().to_string();
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let result =
        sqlx::query("INSERT INTO groups (id, name, description, created_at) VALUES (?, ?, ?, ?)")
            .bind(&id)
            .bind(&name)
            .bind(&description)
            .bind(&now)
            .execute(pool.get_ref())
            .await;
    match result {
        Ok(_) => {
            render_groups(
                &admin,
                pool.get_ref(),
                &config,
                format!("Group '{name}' created."),
            )
            .await
        }
        Err(err) if is_unique_violation(&err) => {
            AppError::Conflict(format!("a group named '{name}' already exists")).error_response()
        }
        Err(err) => AppError::Database(err).error_response(),
    }
}

/// Body of `POST /admin/groups/{id}/delete`.
#[derive(serde::Deserialize)]
pub struct GroupActionForm {
    #[serde(default)]
    group_id: String,
}

/// `POST /admin/groups/delete` — delete a group, its memberships, and any
/// internal shares that targeted it.
pub async fn delete_group(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<GroupActionForm>,
) -> HttpResponse {
    let admin = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(admin) => admin,
        Err(err) => return ui_auth_error(err, &req),
    };
    let group_id = form.group_id.trim().to_string();
    if group_id.is_empty() {
        return AppError::BadRequest("group id required".to_string()).error_response();
    }
    let result =
        sqlx::query("DELETE FROM internal_shares WHERE target_type = 'group' AND target_id = ?")
            .bind(&group_id)
            .execute(pool.get_ref())
            .await;
    if let Err(err) = result {
        return AppError::Database(err).error_response();
    }
    let result = sqlx::query("DELETE FROM groups WHERE id = ?")
        .bind(&group_id)
        .execute(pool.get_ref())
        .await;
    match result {
        Ok(res) if res.rows_affected() == 0 => {
            AppError::NotFound("group not found".to_string()).error_response()
        }
        Ok(_) => {
            render_groups(
                &admin,
                pool.get_ref(),
                &config,
                "Group deleted; its shares and memberships were removed.".to_string(),
            )
            .await
        }
        Err(err) => AppError::Database(err).error_response(),
    }
}

/// Body of `POST /admin/groups/members` — add a user to a group.
#[derive(serde::Deserialize)]
pub struct AddMemberForm {
    group_id: String,
    user_id: String,
    #[serde(default)]
    role: String,
}

/// `POST /admin/groups/members` — add a membership row.
pub async fn add_member(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<AddMemberForm>,
) -> HttpResponse {
    let admin = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(admin) => admin,
        Err(err) => return ui_auth_error(err, &req),
    };
    let group_id = form.group_id.trim().to_string();
    let user_id = form.user_id.trim().to_string();
    let role = if form.role.trim() == "manager" {
        "manager"
    } else {
        "member"
    };
    if group_id.is_empty() || user_id.is_empty() {
        return AppError::BadRequest("group and user are required".to_string()).error_response();
    }
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let result = sqlx::query(
        "INSERT INTO group_members (group_id, user_id, role, added_at) VALUES (?, ?, ?, ?)",
    )
    .bind(&group_id)
    .bind(&user_id)
    .bind(role)
    .bind(&now)
    .execute(pool.get_ref())
    .await;
    match result {
        Ok(_) => {
            render_groups(
                &admin,
                pool.get_ref(),
                &config,
                "Member added to the group.".to_string(),
            )
            .await
        }
        Err(err) if is_unique_violation(&err) => {
            AppError::Conflict("that user is already a member of the group".to_string())
                .error_response()
        }
        Err(err) => AppError::Database(err).error_response(),
    }
}

/// Body of `POST /admin/groups/members/remove`.
#[derive(serde::Deserialize)]
pub struct RemoveMemberForm {
    group_id: String,
    user_id: String,
}

/// `POST /admin/groups/members/remove` — remove a membership row.
pub async fn remove_member(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<RemoveMemberForm>,
) -> HttpResponse {
    let admin = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(admin) => admin,
        Err(err) => return ui_auth_error(err, &req),
    };
    let group_id = form.group_id.trim().to_string();
    let user_id = form.user_id.trim().to_string();
    if group_id.is_empty() || user_id.is_empty() {
        return AppError::BadRequest("group and user are required".to_string()).error_response();
    }
    let result = sqlx::query("DELETE FROM group_members WHERE group_id = ? AND user_id = ?")
        .bind(&group_id)
        .bind(&user_id)
        .execute(pool.get_ref())
        .await;
    match result {
        Ok(res) if res.rows_affected() == 0 => {
            AppError::NotFound("membership not found".to_string()).error_response()
        }
        Ok(_) => {
            render_groups(
                &admin,
                pool.get_ref(),
                &config,
                "Member removed from the group.".to_string(),
            )
            .await
        }
        Err(err) => AppError::Database(err).error_response(),
    }
}

/// Renders the groups page with a status message (shared by all mutations).
async fn render_groups(
    admin: &auth_users::UserRow,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    message: String,
) -> HttpResponse {
    let groups = match load_group_views(pool).await {
        Ok(groups) => groups,
        Err(err) => return err.error_response(),
    };
    let users = match load_user_options(pool).await {
        Ok(users) => users,
        Err(err) => return err.error_response(),
    };
    render(AdminGroupsTemplate {
        page: PageContext::from_user_with_config(admin, "admin", config),
        admin_tab: "groups",
        groups,
        users,
        message,
    })
}

/// Loads every group with its members, ordered by name.
async fn load_group_views(pool: &sqlx::SqlitePool) -> Result<Vec<GroupView>, AppError> {
    let group_rows: Vec<(String, String, String, String)> =
        sqlx::query_as("SELECT id, name, description, created_at FROM groups ORDER BY name")
            .fetch_all(pool)
            .await?;
    let member_rows: Vec<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT gm.group_id, gm.user_id, u.username, gm.role, gm.added_at \
         FROM group_members gm JOIN users u ON u.id = gm.user_id \
         ORDER BY u.username",
    )
    .fetch_all(pool)
    .await?;
    let mut by_group: HashMap<String, Vec<MemberView>> = HashMap::new();
    for (group_id, user_id, username, role, added_at) in member_rows {
        by_group.entry(group_id).or_default().push(MemberView {
            user_id,
            username,
            role,
            added_at,
        });
    }
    Ok(group_rows
        .into_iter()
        .map(|(id, name, description, created_at)| GroupView {
            members: by_group.remove(&id).unwrap_or_default(),
            id,
            name,
            description,
            created_at,
        })
        .collect())
}

/// Loads every active user for the add-member dropdowns.
async fn load_user_options(pool: &sqlx::SqlitePool) -> Result<Vec<UserOption>, AppError> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT id, username FROM users WHERE status = 'active' ORDER BY username")
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(id, username)| UserOption { id, username })
        .collect())
}

/// True when `name` is a valid group slug (1–64 lowercase slug chars).
fn valid_group_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// True when a sqlx error is a UNIQUE-constraint violation.
fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db_err) if db_err.is_unique_violation())
}
