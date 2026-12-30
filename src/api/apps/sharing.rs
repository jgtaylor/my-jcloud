//! OCS "files_sharing" app — public link sharing over the real server's
//! API.
//!
//! The official clients list a file's shares with
//! `GET /ocs/v2.php/apps/files_sharing/api/v1/shares`, create links with
//! `POST .../shares`, and manage them through `.../shares/{id}`. This
//! module implements that surface over my-jcloud's `public_shares` table
//! (the same shares the `/s/{token}` web pages serve). User and group
//! shares are not supported yet — `POST` answers a clear OCS error for
//! them — and the share id is the numeric `seq` column (migration 0007),
//! because clients address shares by integer id. D17: `POST`/`PUT` accept
//! `publicUpload=true` to create/update an upload-only ("file drop") link,
//! and the share JSON reports `public_upload`.

use actix_web::{HttpRequest, HttpResponse, web};
use serde_json::json;

use crate::{
    api::ocs::ocs_response, auth::extractor::authenticate_dav, config::AppConfig, error::AppError,
};

/// A public-link share row joined with its file's metadata.
#[derive(sqlx::FromRow)]
struct ShareRow {
    seq: Option<i64>,
    token: String,
    file_id: i64,
    password_hash: Option<String>,
    expires_at: Option<String>,
    created_at: String,
    /// D17: `1` for an upload-only ("file drop") link.
    upload_only: i64,
    rel_path: String,
    mime_type: String,
    is_dir: i64,
}

/// Query parameters of `GET .../shares`. The client's share-details
/// view sends `path` (list only the shares of that file/folder) and
/// `subfiles` (also shares inside that folder); the remaining filters
/// (`shared_with_me`, `reshares`, `include_tags`, …) this server does
/// not distinguish — serde accepts and ignores them.
#[derive(serde::Deserialize, Default)]
pub struct ListSharesQuery {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    subfiles: Option<bool>,
}

/// Form fields of `POST .../shares` and `PUT .../shares/{id}`. NextcloudKit
/// form-encodes these; only the public-link types (3 and 4) are supported.
/// Fields this server ignores (`shareWith`, `permissions`, `note`, …) are
/// accepted and dropped by serde.
#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ShareForm {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    share_type: Option<String>,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    expire_date: Option<String>,
    /// D17: `publicUpload=true` creates (or turns into) an upload-only
    /// ("file drop") link; `false` turns it back into a normal link.
    #[serde(default)]
    public_upload: Option<bool>,
}

/// `GET /ocs/v2.php/apps/files_sharing/api/v1/shares`
///
/// Lists the authenticated user's public links as the share objects the
/// clients expect (`data` is an array; `shared_with_me` is always empty —
/// user sharing is not implemented yet).
pub async fn list_shares(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    query: web::Query<ListSharesQuery>,
) -> Result<HttpResponse, AppError> {
    let user = authenticate_dav(&req, pool.get_ref(), &config).await?;
    let rows: Vec<ShareRow> = sqlx::query_as(
        "SELECT s.seq, s.token, s.file_id, s.password_hash, s.expires_at, s.created_at, \
         s.upload_only, m.rel_path, m.mime_type, m.is_dir \
         FROM public_shares s JOIN files_metadata m \
           ON m.file_id = s.file_id AND m.user_id = s.user_id \
         WHERE s.user_id = ? ORDER BY s.seq",
    )
    .bind(&user.id)
    .fetch_all(pool.get_ref())
    .await?;
    // NC `path` semantics: shares of exactly that item, plus — when
    // `subfiles=true` — shares inside that folder. Without the filter
    // the share-details view of file B would show file A's links.
    let filter = query
        .path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| p.trim_matches('/').to_string());
    let subfiles = query.subfiles.unwrap_or(false);
    let visible: Vec<&ShareRow> = rows
        .iter()
        .filter(|row| match &filter {
            None => true,
            Some(p) => {
                row.rel_path == *p || (subfiles && row.rel_path.starts_with(&format!("{p}/")))
            }
        })
        .collect();
    let shares: Vec<serde_json::Value> = visible
        .iter()
        .map(|row| share_json(row, &user, &config))
        .collect();
    // The XML arm carries the same shares as `<element>` blocks: the
    // official clients parse `GET .../shares` with ShareXMLParser
    // (no `format=json` is sent), and an empty `data` read as "Got 0
    // shares" even when links existed (IRL Android test 2026-12-29).
    let data_xml = visible
        .iter()
        .map(|row| share_xml_element(row, &user, &config))
        .collect::<Vec<_>>()
        .join("\n");
    let data_json = json!(shares);
    Ok(ocs_response(&req, &data_xml, &data_json, false))
}

/// `POST /ocs/v2.php/apps/files_sharing/api/v1/shares`
///
/// Creates a public link for `path`. Share types 3 (public link) and 4
/// (email — the link is created; the client does the emailing itself) are
/// treated alike; user (0) and group (1) shares answer a clear OCS error
/// until they are implemented.
pub async fn create_share(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<ShareForm>,
) -> Result<HttpResponse, AppError> {
    let user = authenticate_dav(&req, pool.get_ref(), &config).await?;
    let share_type: i64 = form
        .share_type
        .as_deref()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    if !matches!(share_type, 3 | 4) {
        return Err(AppError::BadRequest(
            "user and group sharing is not supported by this server yet".into(),
        ));
    }
    let rel = form
        .path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| p.trim_matches('/').to_string())
        .ok_or_else(|| AppError::BadRequest("'path' is required".into()))?;
    // The share must point at an indexed file (or folder) of this user.
    let row: Option<ShareRow> = sqlx::query_as(
        "SELECT s.seq, s.token, s.file_id, s.password_hash, s.expires_at, s.created_at, \
         s.upload_only, m.rel_path, m.mime_type, m.is_dir \
         FROM public_shares s JOIN files_metadata m \
           ON m.file_id = s.file_id AND m.user_id = s.user_id \
         WHERE s.user_id = ? AND m.rel_path = ?",
    )
    .bind(&user.id)
    .bind(&rel)
    .fetch_optional(pool.get_ref())
    .await?;
    // Idempotent: an existing link for the same file is returned as-is
    // instead of creating a duplicate.
    if let Some(existing) = row {
        return Ok(share_response(&req, &existing, &user, &config));
    }
    let password_hash = match form.password.as_deref().map(str::trim) {
        Some(p) if !p.is_empty() => Some(crate::auth::app_passwords::hash_app_password(p)?),
        _ => None,
    };
    let upload_only = form.public_upload.unwrap_or(false);
    let expires_at = form
        .expire_date
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(parse_expiry)
        .transpose()?;
    let token = crate::auth::app_passwords::random_token(24);
    let id = uuid::Uuid::now_v7().to_string();
    // Next integer id; the unique index guards against a race.
    let seq: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq), 0) + 1 FROM public_shares")
        .fetch_one(pool.get_ref())
        .await?;
    // O-5: the existence check folds into the INSERT itself — the
    // `INSERT .. SELECT .. FROM files_metadata WHERE user/rel_path`
    // inserts zero rows when the file is not indexed, saving one round
    // trip per create. The NOT NULL `file_id` FK keeps a dangling share
    // from ever landing; zero rows answer the same 404 the separate
    // check used to raise.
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
    let row: ShareRow = sqlx::query_as(
        "SELECT s.seq, s.token, s.file_id, s.password_hash, s.expires_at, s.created_at, \
         s.upload_only, m.rel_path, m.mime_type, m.is_dir \
         FROM public_shares s JOIN files_metadata m \
           ON m.file_id = s.file_id AND m.user_id = s.user_id \
         WHERE s.user_id = ? AND s.token = ?",
    )
    .bind(&user.id)
    .bind(&token)
    .fetch_one(pool.get_ref())
    .await?;
    Ok(share_response(&req, &row, &user, &config))
}

/// `PUT /ocs/v2.php/apps/files_sharing/api/v1/shares/{id}`
///
/// Updates a public link's password, expiry and D17 upload-only flag.
/// Omitted fields are left unchanged; an empty `password` removes the
/// password, an empty `expireDate` removes the expiry.
pub async fn update_share(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    id: web::Path<i64>,
    form: web::Form<ShareForm>,
) -> Result<HttpResponse, AppError> {
    let user = authenticate_dav(&req, pool.get_ref(), &config).await?;
    let id = id.into_inner();
    // 404 when the share does not exist; the UPDATE below COALESCEs
    // against the stored row, so the fetched value is not reused.
    fetch_share(pool.get_ref(), &user.id, id)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("share {id} not found")))?;
    // Build the SET clause dynamically: COALESCE(?, col) cannot express
    // "remove the value" (a NULL bind would fall through to the stored
    // one), so an empty password/expireDate must set the column to NULL
    // explicitly while an absent field must not touch it at all.
    let mut set_sql = String::new();
    let mut pw: Option<Option<String>> = None; // None = unchanged
    let mut exp: Option<Option<String>> = None;
    let mut up: Option<i64> = None;
    if let Some(p) = form.password.as_deref().map(str::trim) {
        set_sql.push_str("password_hash = ?, ");
        pw = Some(if p.is_empty() {
            None
        } else {
            Some(crate::auth::app_passwords::hash_app_password(p)?)
        });
    }
    if let Some(d) = form.expire_date.as_deref().map(str::trim) {
        set_sql.push_str("expires_at = ?, ");
        exp = Some(if d.is_empty() {
            None
        } else {
            Some(parse_expiry(d)?)
        });
    }
    if let Some(u) = form.public_upload {
        set_sql.push_str("upload_only = ?, ");
        up = Some(u as i64);
    }
    if set_sql.is_empty() {
        return Err(AppError::BadRequest(
            "'password', 'expireDate' or 'publicUpload' is required".into(),
        ));
    }
    set_sql.truncate(set_sql.len() - 2);
    let sql = format!("UPDATE public_shares SET {set_sql} WHERE user_id = ? AND seq = ?");
    // Injection audit: `set_sql` is assembled only from the fixed
    // literals "password_hash = ?, " / "expires_at = ?, " /
    // "upload_only = ?, "; every value goes in as a bind parameter below.
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
    if let Some(pw) = &pw {
        query = query.bind(pw.as_deref().map(str::to_string));
    }
    if let Some(exp) = &exp {
        query = query.bind(exp.as_deref());
    }
    if let Some(up) = &up {
        query = query.bind(up);
    }
    query
        .bind(&user.id)
        .bind(id)
        .execute(pool.get_ref())
        .await?;
    let row = fetch_share(pool.get_ref(), &user.id, id)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("share {id} not found")))?;
    Ok(share_response(&req, &row, &user, &config))
}

/// `DELETE /ocs/v2.php/apps/files_sharing/api/v1/shares/{id}`
pub async fn delete_share(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    id: web::Path<i64>,
) -> Result<HttpResponse, AppError> {
    let user = authenticate_dav(&req, pool.get_ref(), &config).await?;
    let id = id.into_inner();
    let result = sqlx::query("DELETE FROM public_shares WHERE user_id = ? AND seq = ?")
        .bind(&user.id)
        .bind(id)
        .execute(pool.get_ref())
        .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound(format!("share {id} not found")));
    }
    let data_json = json!({});
    let data_xml = String::new();
    Ok(ocs_response(&req, &data_xml, &data_json, false))
}

/// `GET /ocs/v2.php/apps/files_sharing/api/v1/sharees`
///
/// User search for the share sheet (`shareType=0`/`1`). Returns the local
/// users; creating a user/group share is not supported yet, so this only
/// feeds the client's autocomplete.
pub async fn sharees(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    query: web::Query<std::collections::HashMap<String, String>>,
) -> Result<HttpResponse, AppError> {
    let user = authenticate_dav(&req, pool.get_ref(), &config).await?;
    let search = query.get("search").map(String::as_str).unwrap_or("");
    let share_type = query.get("shareType").map(String::as_str).unwrap_or("0");
    let share_type_num: i64 = share_type.parse().unwrap_or(0);
    let like = format!("%{}%", search.trim().trim_start_matches('@'));
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT username, display_name FROM users \
         WHERE status = 'active' AND (username LIKE ? OR display_name LIKE ?) \
         ORDER BY username LIMIT 50",
    )
    .bind(&like)
    .bind(&like)
    .fetch_all(pool.get_ref())
    .await?;
    let items: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|(username, display_name)| {
            json!({
                "value": {
                    "shareType": share_type_num,
                    "shareWith": username,
                },
                "label": if share_type_num == 1 { "Group" } else { "User" },
                "shareWithDisplayname": if display_name.trim().is_empty() {
                    username.clone()
                } else {
                    display_name
                },
                "icon": "",
                "isRemote": false,
                "isAnonymous": false,
            })
        })
        .collect();
    // The official clients parse the sharees result as an OCS object:
    // `data.exact.{users,groups,remotes,remote_groups,emails}` (exact
    // matches) plus `data.{users,groups,remotes,remote_groups}` (partial
    // matches) — every array is read unguarded (`getJSONArray`), so all
    // ten must be present; a flat array threw "Exception while getting
    // users/groups" (IRL Android test 2026-12-29, R-3). Matches go into
    // the `exact` arrays only — the client concatenates all arrays, so
    // duplicating them in the partial ones would double every row.
    let exact_users = if share_type_num == 0 {
        items.clone()
    } else {
        Vec::new()
    };
    let exact_groups = if share_type_num == 1 {
        items.clone()
    } else {
        Vec::new()
    };
    let empty: Vec<serde_json::Value> = Vec::new();
    let data_json = json!({
        "exact": {
            "users": exact_users,
            "groups": exact_groups,
            "remotes": empty,
            "remote_groups": empty,
            "emails": empty,
        },
        "users": empty,
        "groups": empty,
        "remotes": empty,
        "remote_groups": empty,
    });
    let data_xml = String::new();
    let _ = user;
    Ok(ocs_response(&req, &data_xml, &data_json, false))
}

/// `GET /ocs/v2.php/apps/files_sharing/api/v1/shares/{id}`
///
/// One share's details. The resource previously registered PUT/DELETE
/// only, so the client's `GetShareRemoteOperation` (GET) hit actix's
/// bare 405 on the path-matched resource (IRL Android test 2026-12-29).
/// The answer carries the full `<element>` XML the client's
/// `ShareToRemoteOperationResultParser` requires.
pub async fn get_share(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    id: web::Path<i64>,
) -> Result<HttpResponse, AppError> {
    let user = authenticate_dav(&req, pool.get_ref(), &config).await?;
    let id = id.into_inner();
    let row = fetch_share(pool.get_ref(), &user.id, id)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("share {id} not found")))?;
    Ok(share_response(&req, &row, &user, &config))
}

/// Fetch one share row by its numeric `seq`.
async fn fetch_share(
    pool: &sqlx::SqlitePool,
    user_id: &str,
    id: i64,
) -> Result<Option<ShareRow>, AppError> {
    let row = sqlx::query_as(
        "SELECT s.seq, s.token, s.file_id, s.password_hash, s.expires_at, s.created_at, \
         s.upload_only, m.rel_path, m.mime_type, m.is_dir \
         FROM public_shares s JOIN files_metadata m \
           ON m.file_id = s.file_id AND m.user_id = s.user_id \
         WHERE s.user_id = ? AND s.seq = ?",
    )
    .bind(user_id)
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Build the `207`-style OCS envelope for one share.
fn share_response(
    req: &HttpRequest,
    row: &ShareRow,
    user: &crate::auth::users::UserRow,
    config: &AppConfig,
) -> HttpResponse {
    let data_json = share_json(row, user, config);
    let data_xml = share_xml_element(row, user, config);
    ocs_response(req, &data_xml, &data_json, false)
}

/// One share as the `<element>` block of the OCS XML envelope — the node
/// names `ShareXMLParser` reads on the official clients (booleans are
/// `"1"`/`"0"`; `password` counts as set when non-empty). Field values
/// mirror [`share_json`]; operator/file-controlled text is XML-escaped.
fn share_xml_element(
    row: &ShareRow,
    user: &crate::auth::users::UserRow,
    config: &AppConfig,
) -> String {
    let esc = crate::webdav::handlers::xml_escape;
    let stime = chrono::DateTime::parse_from_rfc3339(&row.created_at)
        .map(|dt| dt.timestamp())
        .unwrap_or(0);
    // The client parses `expiration` as "YYYY-MM-dd HH:mm:ss" (same
    // shape as `share_json`).
    let expiration = row.expires_at.as_deref().and_then(|raw| {
        chrono::DateTime::parse_from_rfc3339(raw)
            .ok()
            .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
    });
    let mut xml = format!(
        "<element>\n \
         <id>{}</id>\n \
         <item_type>{}</item_type>\n \
         <item_source>{}</item_source>\n \
         <file_source>{}</file_source>\n \
         <path>{}</path>\n \
         <share_type>3</share_type>\n \
         <share_with></share_with>\n \
         <permissions>1</permissions>\n \
         <stime>{}</stime>{}",
        row.seq.unwrap_or(0),
        if row.is_dir == 1 { "folder" } else { "file" },
        row.file_id,
        row.file_id,
        esc(&row.rel_path),
        stime,
        expiration
            .map(|e| format!("\n  \n         <expiration>{e}</expiration>"))
            .unwrap_or_default()
    );
    let url = format!("{}/s/{}", config.server.external_url, row.token);
    xml.push_str(&format!(
        "\n  \
         <token>{}</token>\n  \
         <storage>0</storage>\n  \
         <mail_send>0</mail_send>\n  \
         <password>{}</password>\n  \
         <share_with_displayname></share_with_displayname>\n  \
         <note></note>\n  \
         <hide_download>0</hide_download>\n  \
         <send_password_by_talk>0</send_password_by_talk>\n  \
         <uid_owner>{}</uid_owner>\n  \
         <label></label>\n  \
         <has_preview>1</has_preview>\n  \
         <mimetype>{}</mimetype>\n  \
         <displayname_file_owner>{}</displayname_file_owner>\n  \
         <url>{}</url>\n  \
         <attributes></attributes>\n \
        </element>",
        esc(&row.token),
        if row.password_hash.is_some() { "1" } else { "" },
        esc(&user.username),
        esc(&row.mime_type),
        esc(&user.display_name),
        url,
    ));
    xml
}

/// The share object in the real server's JSON shape (NextcloudKit maps
/// `id`, `share_type`, `path`, `file_source`, `token`, `url`,
/// `permissions`, `expiration`, `stime`, …).
fn share_json(
    row: &ShareRow,
    user: &crate::auth::users::UserRow,
    config: &AppConfig,
) -> serde_json::Value {
    let stime = chrono::DateTime::parse_from_rfc3339(&row.created_at)
        .map(|dt| dt.timestamp())
        .unwrap_or(0);
    // The client parses `expiration` as "YYYY-MM-dd HH:mm:ss".
    let expiration = row.expires_at.as_deref().and_then(|raw| {
        chrono::DateTime::parse_from_rfc3339(raw)
            .ok()
            .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
    });
    json!({
        "id": row.seq.unwrap_or(0),
        "share_type": 3,
        "uid_owner": user.username,
        "displayname_owner": user.display_name,
        "file_source": row.file_id,
        "file_parent": 0,
        "file_target": format!("/{}", row.rel_path),
        "path": row.rel_path,
        "permissions": 1,
        "token": row.token,
        "url": format!("{}/s/{}", config.server.external_url, row.token),
        "stime": stime,
        "expiration": expiration,
        "note": "",
        "mimetype": row.mime_type,
        "item_source": row.file_id,
        "item_type": if row.is_dir == 1 { "folder" } else { "file" },
        "storage": 0,
        "storage_id": format!("shared::{}", user.username),
        "share_with": null,
        "share_with_displayname": null,
        "label": "",
        "can_edit": row.password_hash.is_some(),
        "can_delete": true,
        "hide_download": false,
        "password_used": row.password_hash.is_some(),
        "public_upload": row.upload_only == 1,
        "attributes": "",
    })
}

/// Parse an `expireDate` form value into a stored timestamp. Accepts the
/// client's `YYYY-MM-dd` and RFC 3339 shapes; anything else is an error.
fn parse_expiry(raw: &str) -> Result<String, AppError> {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(raw) {
        return Ok(dt
            .with_timezone(&chrono::Utc)
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string());
    }
    if let Ok(date) = chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        let dt = date.and_hms_opt(23, 59, 59).expect("valid time");
        return Ok(format!(
            "{}",
            chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(dt, chrono::Utc)
                .format("%Y-%m-%dT%H:%M:%SZ")
        ));
    }
    Err(AppError::BadRequest(format!("invalid expireDate '{raw}'")))
}
