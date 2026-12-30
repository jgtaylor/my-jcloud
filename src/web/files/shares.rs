//! Public share link management: create, dismiss the banner, revoke — plus
//! (A6) internal user/group sharing and the Shared-with-me page.
use actix_web::{HttpRequest, HttpResponse, ResponseError, web};

use crate::{
    config::AppConfig,
    error::AppError,
    web::{PageContext, auth_error, ui_auth_error, wants_json, web_context},
    webdav::storage,
    wopi::WopiState,
};

use super::render_files;

/// `POST /files/share` — create a public share link for one file.
///
/// Optional `password` and `expires` (YYYY-MM-DD) fields protect the link;
/// both are enforced on `/s/{token}/download` (403 / 410). The optional
/// `upload_only` flag (D17) turns the link into a "file drop": uploads are
/// accepted, listing and downloads are refused.
pub async fn create_share(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<ShareForm>,
) -> HttpResponse {
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, _root)) => {
            let rel = form.file.trim_matches('/').to_string();
            let result: Result<String, AppError> = async {
                let password_hash = if form.password.trim().is_empty() {
                    None
                } else {
                    Some(crate::auth::app_passwords::hash_app_password(
                        form.password.trim(),
                    )?)
                };
                let expires_at = parse_share_expiry(&form.expires)?;
                let upload_only = matches!(form.upload_only.trim(), "true" | "1" | "on");
                let token = crate::auth::app_passwords::random_token(24);
                let id = uuid::Uuid::now_v7().to_string();
                // Numeric OCS share id (the official clients address shares
                // by integer id); the unique index guards against races.
                let seq: i64 =
                    sqlx::query_scalar("SELECT COALESCE(MAX(seq), 0) + 1 FROM public_shares")
                        .fetch_one(pool.get_ref())
                        .await?;
                // 0.1.0-35: index the shared path on demand so a link can be
                // created for an entry the index hasn't seen (e.g. a folder
                // created outside the DAV API) without a full re-index —
                // "index only the path being shared". The INSERT's existence
                // fold below still guards against a dangling FK.
                let target = _root.join(&rel);
                let indexed: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM files_metadata WHERE user_id = ? AND rel_path = ?)",
                )
                .bind(&user.id)
                .bind(&rel)
                .fetch_one(pool.get_ref())
                .await?;
                if !indexed && target.exists() {
                    storage::sync_entry(pool.get_ref(), &user.id, &_root, &target).await?;
                    if target.is_dir() {
                        storage::sync_subtree(pool.get_ref(), &user.id, &_root, &target, None)
                            .await?;
                    }
                }
                // O-5: the existence check folds into the INSERT itself —
                // zero rows inserted means the file is not indexed, and
                // the NOT NULL `file_id` FK keeps a dangling share from
                // ever landing. Same 404 the separate check raised, one
                // round trip fewer (mirrors the OCS create path).
                let inserted = sqlx::query(
                    "INSERT INTO public_shares (id, token, user_id, file_id, password_hash, \
                     expires_at, seq, upload_only, created_at) \
                     SELECT ?, ?, ?, m.file_id, ?, ?, ?, ?, ? \
                     FROM files_metadata m WHERE m.user_id = ? AND m.rel_path = ?",
                )
                .bind(&id)
                .bind(&token)
                .bind(&user.id)
                .bind(password_hash)
                .bind(expires_at)
                .bind(seq)
                .bind(upload_only as i64)
                .bind(crate::auth::users::now_utc())
                .bind(&user.id)
                .bind(&rel)
                .execute(pool.get_ref())
                .await?;
                if inserted.rows_affected() == 0 {
                    return Err(AppError::NotFound(format!("'{rel}' is not indexed yet")));
                }
                // D20: a new link is a feed event on the shared file.
                crate::db::activity::record_file_event(
                    pool.get_ref(),
                    &user.id,
                    &user.username,
                    crate::db::activity::action::FILE_SHARED,
                    &rel,
                    None,
                )
                .await;
                Ok(token)
            }
            .await;
            match result {
                Ok(token) => {
                    if wants_json(&req) {
                        return HttpResponse::Ok().json(serde_json::json!({
                            "ok": true,
                            "token": token,
                            "url": format!("{}/s/{token}", config.server.external_url),
                        }));
                    }
                    let parent = rel
                        .rsplit_once('/')
                        .map(|(p, _)| p.to_string())
                        .unwrap_or_default();
                    render_files(&user, &parent, &config)
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

/// `POST /files/share-dismiss` — re-render without the share banner.
pub async fn dismiss_share(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<DirOnlyForm>,
) -> HttpResponse {
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, _root)) => {
            let dir = form.dir.trim_matches('/').to_string();
            render_files(&user, &dir, &config)
        }
        Err(err) => ui_auth_error(err, &req),
    }
}

/// Body of `POST /files/share` — the file to link, optional password,
/// optional expiry date and the D17 upload-only ("file drop") flag.
#[derive(serde::Deserialize)]
pub struct ShareForm {
    #[serde(default)]
    file: String,
    /// Optional share password; stored as an Argon2id hash.
    #[serde(default)]
    password: String,
    /// Optional expiry date (YYYY-MM-DD, end of that day UTC).
    #[serde(default)]
    expires: String,
    /// D17: `true`/`1`/`on` marks the link upload-only ("file drop") — the
    /// recipient may add files but never list or download them. Absent or
    /// any other value keeps the normal read-only-downloadable link.
    #[serde(default)]
    upload_only: String,
}

/// Parse an optional share expiry date (`YYYY-MM-DD`) into the same
/// RFC-3339 `Z` shape `now_utc()` produces (end of that day), so the
/// lexicographic comparison in `share_expired` stays correct.
fn parse_share_expiry(value: &str) -> Result<Option<String>, AppError> {
    if value.trim().is_empty() {
        return Ok(None);
    }
    let date = chrono::NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d").map_err(|_| {
        AppError::BadRequest(format!(
            "invalid expiry date '{value}' (expected YYYY-MM-DD)"
        ))
    })?;
    let dt = date
        .and_hms_opt(23, 59, 59)
        .ok_or_else(|| AppError::Internal("invalid expiry time".into()))?;
    Ok(Some(dt.and_utc().format("%Y-%m-%dT%H:%M:%SZ").to_string()))
}

/// Body of `POST /files/share-dismiss` — the directory whose share banner
/// should be hidden.
#[derive(serde::Deserialize)]
pub struct DirOnlyForm {
    #[serde(default)]
    dir: String,
}

/// Body of `POST /files/share-delete` — the public-link token to revoke.
#[derive(serde::Deserialize)]
pub struct ShareDeleteForm {
    token: String,
}

/// `POST /files/share-delete` — revoke one public share link (detail pane).
pub async fn delete_share(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<ShareDeleteForm>,
) -> HttpResponse {
    let token = form.token.trim().to_string();
    if token.is_empty() {
        return AppError::BadRequest("'token' is required".to_string()).error_response();
    }
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, _root)) => {
            let result: Result<bool, AppError> = async {
                let rows = sqlx::query("DELETE FROM public_shares WHERE token = ? AND user_id = ?")
                    .bind(&token)
                    .bind(&user.id)
                    .execute(pool.get_ref())
                    .await?;
                Ok(rows.rows_affected() > 0)
            }
            .await;
            match result {
                Ok(true) => HttpResponse::Ok().json(serde_json::json!({"ok": true})),
                Ok(false) => {
                    AppError::NotFound(format!("share '{token}' not found")).error_response()
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

// ---- A6: internal (user/group) sharing + Shared-with-me ---------------------

/// One selectable share target row: an active user (the caller excluded).
#[derive(serde::Serialize, sqlx::FromRow)]
struct ShareTargetUser {
    id: String,
    username: String,
    display_name: String,
}

/// One selectable share target row: a group with its member count.
#[derive(serde::Serialize, sqlx::FromRow)]
struct ShareTargetGroup {
    id: String,
    name: String,
    member_count: i64,
}

/// `GET /files/share-targets` — the Share modal's target list: every active
/// user except the caller, plus every group with its member count.
pub async fn share_targets(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, _root)) => {
            let result: Result<(Vec<ShareTargetUser>, Vec<ShareTargetGroup>), AppError> = async {
                let users: Vec<ShareTargetUser> = sqlx::query_as(
                    "SELECT id, username, display_name FROM users \
                     WHERE status = 'active' AND id != ? ORDER BY username",
                )
                .bind(&user.id)
                .fetch_all(pool.get_ref())
                .await?;
                let groups: Vec<ShareTargetGroup> = sqlx::query_as(
                    "SELECT g.id, g.name, \
                        (SELECT COUNT(*) FROM group_members gm WHERE gm.group_id = g.id) \
                        AS member_count \
                     FROM groups g ORDER BY g.name",
                )
                .fetch_all(pool.get_ref())
                .await?;
                Ok((users, groups))
            }
            .await;
            match result {
                Ok((users, groups)) => HttpResponse::Ok().json(serde_json::json!({
                    "users": users,
                    "groups": groups,
                })),
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

/// Query for `GET /files/shares-for?file=<rel>`.
#[derive(serde::Deserialize)]
pub struct SharesForQuery {
    file: String,
}

/// One internal share row for the owner's Share modal. `pub(crate)` so the
/// details-pane metadata endpoint (`api::meta_json`) can reuse the exact
/// same shape.
#[derive(serde::Serialize, sqlx::FromRow)]
pub(crate) struct InternalShareJson {
    id: String,
    target_type: String,
    target_id: String,
    /// Display name (user) or group name; falls back to the raw id.
    target_name: String,
    permission: String,
    expires_at: Option<String>,
    created_at: String,
}

/// `GET /files/shares-for?file=<rel>` — internal + external shares on one
/// file, for the owner's Share modal. Unindexed or unknown files return
/// empty lists (the modal still opens).
pub async fn shares_for(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    query: web::Query<SharesForQuery>,
) -> HttpResponse {
    let rel = query.file.trim_matches('/').to_string();
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, _root)) => {
            let result: Result<(Vec<InternalShareJson>, Vec<serde_json::Value>), AppError> =
                async {
                    let file_id: Option<i64> = sqlx::query_scalar(
                        "SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?",
                    )
                    .bind(&user.id)
                    .bind(&rel)
                    .fetch_optional(pool.get_ref())
                    .await?;
                    let Some(file_id) = file_id else {
                        return Ok((Vec::new(), Vec::new()));
                    };
                    let internal: Vec<InternalShareJson> = sqlx::query_as(
                        "SELECT s.id, s.target_type, s.target_id, s.permission, \
                            s.expires_at, s.created_at, \
                            COALESCE(u.display_name, g.name, s.target_id) AS target_name \
                         FROM internal_shares s \
                         LEFT JOIN users u ON s.target_type = 'user' AND u.id = s.target_id \
                         LEFT JOIN groups g ON s.target_type = 'group' AND g.id = s.target_id \
                         WHERE s.file_id = ? ORDER BY s.created_at",
                    )
                    .bind(file_id)
                    .fetch_all(pool.get_ref())
                    .await?;
                    let external: Vec<serde_json::Value> =
                        sqlx::query_as::<_, (String, Option<String>, Option<String>, String, i64, i64)>(
                            "SELECT token, password_hash, expires_at, created_at, download_count, upload_only \
                         FROM public_shares WHERE file_id = ? ORDER BY created_at",
                        )
                        .bind(file_id)
                        .fetch_all(pool.get_ref())
                        .await?
                        .into_iter()
                        .map(
                            |(token, password_hash, expires_at, created_at, download_count, upload_only)| {
                                serde_json::json!({
                                    "token": token,
                                    "url": format!("{}/s/{}", config.server.external_url, token),
                                    "password_protected": password_hash.is_some(),
                                    "expires_at": expires_at,
                                    "created_at": created_at,
                                    "download_count": download_count,
                                    "upload_only": upload_only == 1,
                                })
                            },
                        )
                        .collect();
                    Ok((internal, external))
                }
                .await;
            match result {
                Ok((internal, external)) => HttpResponse::Ok().json(serde_json::json!({
                    "internal": internal,
                    "external": external,
                })),
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

/// Form for `POST /files/share-internal` — create or update an internal
/// share. `permission` is `read` (default) or `write`; `expires` is an
/// optional `YYYY-MM-DD` date (same parsing as public link expiry).
#[derive(serde::Deserialize)]
pub struct ShareInternalForm {
    file: String,
    target_type: String,
    target_id: String,
    #[serde(default)]
    permission: String,
    #[serde(default)]
    expires: String,
}

/// `POST /files/share-internal` — share a file or folder with one user or
/// one group. The caller must own `file`; the target must exist (active
/// user or group). Re-sharing the same file + target updates the permission
/// and expiry in place (`UNIQUE (file_id, target_type, target_id)`).
pub async fn share_internal(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<ShareInternalForm>,
) -> HttpResponse {
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, _root)) => {
            let result: Result<String, AppError> = async {
                let rel = form.file.trim_matches('/').to_string();
                if rel.is_empty() {
                    return Err(AppError::BadRequest("'file' is required".to_string()));
                }
                let permission = match form.permission.trim() {
                    "" | "read" => "read",
                    "write" => "write",
                    other => {
                        return Err(AppError::BadRequest(format!(
                            "invalid permission '{other}' (expected read or write)"
                        )))
                    }
                };
                let target_type = match form.target_type.trim() {
                    "user" | "group" => form.target_type.trim().to_string(),
                    other => {
                        return Err(AppError::BadRequest(format!(
                            "invalid target_type '{other}' (expected user or group)"
                        )))
                    }
                };
                let target_id = form.target_id.trim().to_string();
                if target_id.is_empty() {
                    return Err(AppError::BadRequest("'target_id' is required".to_string()));
                }
                // Target existence: active users and groups only.
                let target_exists: bool = if target_type == "user" {
                    sqlx::query_scalar::<_, i64>(
                        "SELECT COUNT(*) FROM users WHERE id = ? AND status = 'active'",
                    )
                    .bind(&target_id)
                    .fetch_one(pool.get_ref())
                    .await?
                        > 0
                } else {
                    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM groups WHERE id = ?")
                        .bind(&target_id)
                        .fetch_one(pool.get_ref())
                        .await?
                        > 0
                };
                if !target_exists {
                    return Err(AppError::NotFound(format!(
                        "{target_type} '{target_id}' not found"
                    )));
                }
                let expires_at = parse_share_expiry(&form.expires)?;
                // O-5 pattern: the ownership check folds into the INSERT —
                // zero rows means the caller does not own (or has not
                // indexed) the file. Upsert on (file_id, target_type,
                // target_id) so re-sharing updates in place.
                let rows_affected = sqlx::query(
                    "INSERT INTO internal_shares \
                        (id, owner_user_id, file_id, target_type, target_id, permission, expires_at, created_at) \
                     SELECT ?, ?, m.file_id, ?, ?, ?, ?, ? \
                     FROM files_metadata m \
                     WHERE m.user_id = ? AND m.rel_path = ? \
                     ON CONFLICT(file_id, target_type, target_id) \
                     DO UPDATE SET permission = excluded.permission, \
                                   expires_at = excluded.expires_at",
                )
                .bind(uuid::Uuid::now_v7().to_string())
                .bind(&user.id)
                .bind(&target_type)
                .bind(&target_id)
                .bind(permission)
                .bind(expires_at)
                .bind(crate::auth::users::now_utc())
                .bind(&user.id)
                .bind(&rel)
                .execute(pool.get_ref())
                .await?
                .rows_affected();
                if rows_affected == 0 {
                    return Err(AppError::NotFound(format!(
                        "'{rel}' is not indexed or not owned by you"
                    )));
                }
                // Return the stored row id (unchanged by an upsert).
                let id: String = sqlx::query_scalar(
                    "SELECT s.id FROM internal_shares s \
                     JOIN files_metadata m ON m.file_id = s.file_id \
                     WHERE m.user_id = ? AND m.rel_path = ? \
                       AND s.target_type = ? AND s.target_id = ?",
                )
                .bind(&user.id)
                .bind(&rel)
                .bind(&target_type)
                .bind(&target_id)
                .fetch_one(pool.get_ref())
                .await?;
                Ok(id)
            }
            .await;
            match result {
                Ok(id) => HttpResponse::Ok().json(serde_json::json!({ "ok": true, "id": id })),
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

/// Form for `POST /files/share-internal/revoke`.
#[derive(serde::Deserialize)]
pub struct RevokeForm {
    share_id: String,
}

/// `POST /files/share-internal/revoke` — delete one internal share. Only
/// the owner may revoke; a stranger's or nonexistent id gets 404.
pub async fn revoke_internal_share(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<RevokeForm>,
) -> HttpResponse {
    let share_id = form.share_id.trim().to_string();
    if share_id.is_empty() {
        return AppError::BadRequest("'share_id' is required".to_string()).error_response();
    }
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, _root)) => {
            let result: Result<bool, AppError> = async {
                let rows =
                    sqlx::query("DELETE FROM internal_shares WHERE id = ? AND owner_user_id = ?")
                        .bind(&share_id)
                        .bind(&user.id)
                        .execute(pool.get_ref())
                        .await?;
                Ok(rows.rows_affected() > 0)
            }
            .await;
            match result {
                Ok(true) => HttpResponse::Ok().json(serde_json::json!({"ok": true})),
                Ok(false) => {
                    AppError::NotFound(format!("share '{share_id}' not found")).error_response()
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

/// Raw row of the shared-with-me visibility query: share id, rel_path, owner
/// display name, permission, target label (group name or `'directly'`),
/// expiry, is_dir, size, mime. Named so the 9-tuple stays readable and
/// clippy's `type_complexity` stays satisfied without an allow.
type InternalShareRow = (
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    bool,
    i64,
    String,
);

/// One row of the Shared-with-me page.
#[derive(serde::Serialize)]
struct SharedRow {
    share_id: String,
    name: String,
    /// Owner's display name — who shared this.
    owner_name: String,
    /// Group name for group shares, otherwise `"directly"`.
    target_label: String,
    /// `"Read"` or `"Read & Write"` (askama escapes the ampersand).
    permission_label: String,
    is_dir: bool,
    size_display: String,
    /// `"never"` or the ISO-8601 expiry instant.
    expires_display: String,
    /// `image|video|audio|pdf|office|text|none` — drives the lightbox hook.
    preview_kind: String,
    mime: String,
    wopi_supported: bool,
    /// Collabora edit offered only on write shares while online.
    can_edit: bool,
    /// Tooltip for the greyed-out edit action (`""` when not greyed out).
    wopi_reason: String,
    download_url: String,
    edit_url: String,
}

#[derive(askama::Template)]
#[template(path = "shared_with_me.html")]
struct SharedWithMeTemplate {
    page: PageContext,
    rows: Vec<SharedRow>,
}

/// `GET /files/shared` — the Shared-with-me page: files and folders shared
/// directly with the signed-in user or with any group they belong to,
/// expiry-respecting. The caller's own shares stay on `/files`.
pub async fn shared_with_me(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    wopi_state: web::Data<WopiState>,
) -> HttpResponse {
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, _root)) => {
            let result: Result<Vec<SharedRow>, AppError> = async {
                let now = crate::auth::users::now_utc();
                let wopi_online = wopi_state
                    .status_snapshot(pool.get_ref(), &config)
                    .await
                    .online;
                // Shares visible to this user: direct user targets or groups
                // they belong to; expired rows drop off.
                let rows: Vec<InternalShareRow> = sqlx::query_as(
                    "SELECT s.id, m.rel_path, u.display_name, s.permission, \
                        COALESCE(g.name, 'directly') AS target_label, \
                        s.expires_at, m.is_dir, m.size_bytes, m.mime_type \
                     FROM internal_shares s \
                     JOIN files_metadata m ON m.file_id = s.file_id \
                     JOIN users u ON u.id = s.owner_user_id \
                     LEFT JOIN groups g ON s.target_type = 'group' AND g.id = s.target_id \
                     LEFT JOIN group_members gm \
                        ON gm.group_id = s.target_id AND gm.user_id = ? \
                     WHERE ((s.target_type = 'user' AND s.target_id = ?) \
                        OR (s.target_type = 'group' AND gm.user_id IS NOT NULL)) \
                       AND (s.expires_at IS NULL OR s.expires_at > ?) \
                     ORDER BY m.rel_path",
                )
                .bind(&user.id)
                .bind(&user.id)
                .bind(&now)
                .fetch_all(pool.get_ref())
                .await?;
                Ok(rows
                    .into_iter()
                    .map(
                        |(
                            share_id,
                            rel,
                            owner_name,
                            permission,
                            target_label,
                            expires_at,
                            is_dir,
                            size,
                            mime,
                        )| {
                            let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
                            let wopi_supported = super::api::wopi_supported_ext(&name);
                            let can_edit = wopi_supported && permission == "write" && wopi_online;
                            let wopi_reason = if wopi_supported && !can_edit {
                                if wopi_online {
                                    "Shared read-only — the owner must grant write access to edit"
                                        .to_string()
                                } else {
                                    "Collabora Online is currently offline".to_string()
                                }
                            } else {
                                String::new()
                            };
                            // Computed before the literal moves `share_id`
                            // and `name` into it.
                            let download_url =
                                format!("/files/shared/download?share_id={share_id}");
                            let edit_url = format!("/files/wopi/open?share_id={share_id}");
                            let preview_kind = super::api::preview_kind_for(&name, &mime);
                            SharedRow {
                                share_id,
                                download_url,
                                edit_url,
                                name,
                                owner_name,
                                target_label,
                                permission_label: if permission == "write" {
                                    "Read & Write".to_string()
                                } else {
                                    "Read".to_string()
                                },
                                is_dir,
                                size_display: if is_dir {
                                    String::new()
                                } else {
                                    crate::web::size_display(size)
                                },
                                expires_display: expires_at.unwrap_or_else(|| "never".to_string()),
                                preview_kind,
                                mime,
                                wopi_supported,
                                can_edit,
                                wopi_reason,
                            }
                        },
                    )
                    .collect())
            }
            .await;
            match result {
                Ok(rows) => crate::web::render(SharedWithMeTemplate {
                    page: PageContext::from_user_with_config(&user, "shared", &config),
                    rows,
                }),
                Err(err) => err.error_response(),
            }
        }
        Err(err) => ui_auth_error(err, &req),
    }
}

/// Query for `GET /files/shared/download?share_id=<id>&sub=<rel>`.
#[derive(serde::Deserialize)]
pub struct SharedDownloadQuery {
    share_id: String,
    /// Relative path inside a shared folder (optional).
    #[serde(default)]
    sub: String,
}

/// `GET /files/shared/download?share_id=<id>[&sub=<rel>]` — download one
/// internal share. Membership is enforced (404 for strangers), expired
/// shares return 410. The `sub` parameter browses inside a shared folder;
/// a directory (the share itself or a `sub` target) streams as an on-the-fly
/// tar.gz (0.1.0-37) — the same bundle the owner's `/files/download` serves.
pub async fn shared_download(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    query: web::Query<SharedDownloadQuery>,
) -> HttpResponse {
    let result: Result<HttpResponse, AppError> = async {
        let (user, _root) = web_context(&req, pool.get_ref(), &config).await?;
        let share_id = query.share_id.trim().to_string();
        if share_id.is_empty() {
            return Err(AppError::BadRequest("'share_id' is required".to_string()));
        }
        // Load the share with the owner's file row; the JOIN on file_id
        // guarantees the metadata belongs to the shared item.
        let share: Option<(String, String, String, String, Option<String>)> = sqlx::query_as(
            "SELECT s.target_type, s.target_id, s.owner_user_id, m.rel_path, s.expires_at \
             FROM internal_shares s \
             JOIN files_metadata m ON m.file_id = s.file_id \
             WHERE s.id = ?",
        )
        .bind(&share_id)
        .fetch_optional(pool.get_ref())
        .await?;
        let Some((target_type, target_id, owner_id, rel_path, expires_at)) = share else {
            return Err(AppError::NotFound("share not found".to_string()));
        };
        // Membership: direct user target, or a group the caller belongs to.
        let member: bool = if target_type == "user" {
            target_id == user.id
        } else {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM group_members WHERE group_id = ? AND user_id = ?",
            )
            .bind(&target_id)
            .bind(&user.id)
            .fetch_one(pool.get_ref())
            .await?
                > 0
        };
        if !member {
            return Err(AppError::NotFound("share not found".to_string()));
        }
        // Expiry: 410, matching the public-link semantics.
        if let Some(exp) = &expires_at
            && exp <= &crate::auth::users::now_utc()
        {
            return Err(AppError::Gone("this share has expired".to_string()));
        }
        // Resolve inside the OWNER's jail — the recipient never gets a path
        // into their own tree here (SEC-ARCH review #1 applies verbatim).
        let owner_name: String = sqlx::query_scalar("SELECT username FROM users WHERE id = ?")
            .bind(&owner_id)
            .fetch_one(pool.get_ref())
            .await?;
        let owner_root = storage::user_root(&config, &owner_name);
        let sub = query.sub.trim_matches('/').to_string();
        let rel = if sub.is_empty() {
            rel_path
        } else {
            format!("{rel_path}/{sub}")
        };
        let abs = storage::resolve_within(&owner_root, &rel).await?;
        let meta = std::fs::metadata(&abs).map_err(|e| storage::fs_error(e, &abs))?;
        // 0.1.0-37: a directory downloads as an on-the-fly tar.gz — the
        // same bundle the owner's `/files/download` serves. It used to
        // demand a `sub` pointing at a file inside the folder.
        if meta.is_dir() {
            return Ok(super::compress::stream_dir_tar_gz(&abs));
        }
        Ok(super::serve_file(&req, &abs, &meta, "attachment").await)
    }
    .await;
    match result {
        Ok(response) => response,
        Err(err) => err.error_response(),
    }
}
