//! WOPI protocol endpoints + the session-authenticated open/status pair
//! (task A5).
//!
//! Callback endpoints (`/wopi/files/{file_id}*`) authenticate with a signed
//! access token only — no session cookie — because Collabora calls them
//! server-to-server. The launch page (`/files/wopi/open`) and the status
//! probe (`/files/wopi/status`) use the normal session auth.

use std::time::{SystemTime, UNIX_EPOCH};

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use askama::Template;
use sqlx::{Row, SqlitePool};

use crate::{
    config::AppConfig,
    error::AppError,
    web::{PageContext, render, web_context},
    webdav::storage,
};

use super::{
    WopiState, snapshot_json,
    tokens::{self, WopiTokenPayload},
};

/// Lock TTL for WOPI document locks (task A5 spec: 30 minutes).
const LOCK_TTL_SECS: i64 = 30 * 60;
/// Access-token TTL minted by `/files/wopi/open` (task A5 spec: 4 hours).
const OPEN_TOKEN_TTL_SECS: u64 = 4 * 3600;

/// Launch-page template: full-viewport host that auto-submits a hidden form
/// to the Collabora urlsrc.
#[derive(Template)]
#[template(path = "file_wopi.html")]
struct FileWopiPage {
    /// Shared chrome (identity + nav + quota widget) rendered by `base.html`.
    page: PageContext,
    name: String,
    urlsrc: String,
    wopi_src: String,
    token: String,
    ttl_ms: i64,
}

/// Query parameters accepted by `/files/wopi/open`.
#[derive(serde::Deserialize, Default)]
struct OpenQuery {
    file: Option<String>,
    share_id: Option<String>,
}

/// Resolved WOPI access: token claims + file row + owner, with the
/// effective write permission.
struct WopiAccess {
    uid: String,
    accessing_display: String,
    owner_id: String,
    owner_username: String,
    file_id: i64,
    rel_path: String,
    etag: String,
    size: i64,
    can_write: bool,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn iso8601_offset(seconds: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::seconds(seconds))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

fn iso8601(t: SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(t)
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

fn header_str(req: &HttpRequest, name: &str) -> Option<String> {
    req.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(String::from)
}

fn filename_of(rel: &str) -> String {
    rel.rsplit('/').next().unwrap_or(rel).to_string()
}

fn extension_of(rel: &str) -> Option<String> {
    let name = filename_of(rel);
    name.rsplit_once('.').map(|(_, ext)| ext.to_lowercase())
}

/// Extract the WOPI access token from `?access_token=` or
/// `Authorization: Bearer <token>`.
fn extract_token(req: &HttpRequest) -> Option<String> {
    if let Some(query) = req.uri().query() {
        for pair in query.split('&') {
            if let Some((key, value)) = pair.split_once('=')
                && key == "access_token"
                && !value.is_empty()
            {
                return Some(value.to_string());
            }
        }
    }
    let auth = header_str(req, "authorization")?;
    let (_, token) = auth.split_once(' ')?;
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

/// Verify the token and resolve file + owner + effective write permission.
/// Supports owner files and `internal_shares` rows (user or group target,
/// not expired).
async fn resolve_access(
    req: &HttpRequest,
    pool: &SqlitePool,
    config: &AppConfig,
    state: &WopiState,
    path_fid: i64,
) -> Result<WopiAccess, AppError> {
    let token = extract_token(req)
        .ok_or_else(|| AppError::Unauthorized("missing WOPI access token".into()))?;
    let eff = state.effective(pool, config).await;
    let payload = tokens::verify(&eff.secret, &token, unix_now())
        .ok_or_else(|| AppError::Unauthorized("invalid or expired WOPI access token".into()))?;
    if payload.fid != path_fid {
        return Err(AppError::Forbidden(
            "token file_id does not match the requested file".into(),
        ));
    }

    let file: Option<(String, String, String, i64)> = sqlx::query(
        "SELECT user_id, rel_path, etag, size_bytes FROM files_metadata \
         WHERE file_id = ? AND is_dir = 0",
    )
    .bind(path_fid)
    .fetch_optional(pool)
    .await
    .map_err(AppError::from)?
    .map(|r| {
        (
            r.get("user_id"),
            r.get("rel_path"),
            r.get("etag"),
            r.get("size_bytes"),
        )
    });
    let (owner_id, rel_path, etag, size) =
        file.ok_or_else(|| AppError::NotFound("file not found".into()))?;

    let owner: Option<String> = sqlx::query("SELECT username FROM users WHERE id = ?")
        .bind(&owner_id)
        .fetch_optional(pool)
        .await
        .map_err(AppError::from)?
        .map(|r| r.get("username"));
    let owner_username = owner.ok_or_else(|| AppError::NotFound("file owner not found".into()))?;

    let accessing_display: Option<String> =
        sqlx::query("SELECT display_name FROM users WHERE id = ?")
            .bind(&payload.uid)
            .fetch_optional(pool)
            .await
            .map_err(AppError::from)?
            .map(|r| r.get("display_name"));
    let accessing_display = accessing_display
        .ok_or_else(|| AppError::Unauthorized("token user no longer exists".into()))?;

    let mut can_write = payload.rw;
    if owner_id != payload.uid {
        let share: Option<String> = sqlx::query(
            "SELECT s.permission FROM internal_shares s \
             WHERE s.file_id = ? \
               AND (s.expires_at IS NULL OR s.expires_at > datetime('now')) \
               AND ((s.target_type = 'user' AND s.target_id = ?) \
                 OR (s.target_type = 'group' AND EXISTS ( \
                      SELECT 1 FROM group_members gm \
                      WHERE gm.group_id = s.target_id AND gm.user_id = ?))) \
             LIMIT 1",
        )
        .bind(path_fid)
        .bind(&payload.uid)
        .bind(&payload.uid)
        .fetch_optional(pool)
        .await
        .map_err(AppError::from)?
        .map(|r| r.get("permission"));
        match share {
            None => {
                return Err(AppError::Forbidden(
                    "no internal share grants access to this file".into(),
                ));
            }
            Some(permission) => can_write = payload.rw && permission == "write",
        }
    }

    Ok(WopiAccess {
        uid: payload.uid,
        accessing_display,
        owner_id,
        owner_username,
        file_id: path_fid,
        rel_path,
        etag,
        size,
        can_write,
    })
}

fn error_response(err: AppError, _req: &HttpRequest) -> HttpResponse {
    // WOPI peers are machines: never redirect to an HTML login page.
    err.error_response()
}

/// `GET /wopi/files/{file_id}` — CheckFileInfo (task A5 spec).
pub async fn check_file_info(
    req: HttpRequest,
    pool: web::Data<SqlitePool>,
    config: web::Data<AppConfig>,
    state: web::Data<WopiState>,
    fid: web::Path<i64>,
) -> HttpResponse {
    let access = match resolve_access(&req, &pool, &config, &state, fid.into_inner()).await {
        Ok(access) => access,
        Err(err) => return error_response(err, &req),
    };
    let abs = storage::user_root(&config, &access.owner_username).join(&access.rel_path);
    let last_modified = tokio::fs::metadata(&abs)
        .await
        .ok()
        .and_then(|m| m.modified().ok())
        .map(iso8601)
        .unwrap_or_default();

    HttpResponse::Ok().json(serde_json::json!({
        "BaseFileName": filename_of(&access.rel_path),
        "OwnerId": access.owner_id,
        "Size": access.size,
        "UserId": access.uid,
        "UserFriendlyName": access.accessing_display,
        "Version": access.etag,
        "LastModifiedTime": last_modified,
        "UserCanWrite": access.can_write,
        "UserCanNotWriteRelative": true,
        "SupportsLocks": true,
        "SupportsGetLock": true,
        "SupportsUpdate": true,
    }))
}

/// `GET /wopi/files/{file_id}/contents` — GetFile (task A5 spec).
pub async fn get_file(
    req: HttpRequest,
    pool: web::Data<SqlitePool>,
    config: web::Data<AppConfig>,
    state: web::Data<WopiState>,
    fid: web::Path<i64>,
) -> HttpResponse {
    let access = match resolve_access(&req, &pool, &config, &state, fid.into_inner()).await {
        Ok(access) => access,
        Err(err) => return error_response(err, &req),
    };
    let abs = storage::user_root(&config, &access.owner_username).join(&access.rel_path);
    match tokio::fs::read(&abs).await {
        Ok(bytes) => HttpResponse::Ok()
            .content_type(storage::mime_for(&abs))
            .insert_header(("X-WOPI-ItemVersion", access.etag.clone()))
            .body(bytes),
        Err(err) => error_response(storage::fs_error(err, &abs), &req),
    }
}

/// `POST /wopi/files/{file_id}/contents` — PutFile (task A5 spec). Requires
/// write access and a matching (or absent) lock; writes via the same
/// reserve-then-publish quota discipline as the other write endpoints.
#[allow(clippy::too_many_arguments)]
pub async fn put_file(
    req: HttpRequest,
    pool: web::Data<SqlitePool>,
    config: web::Data<AppConfig>,
    state: web::Data<WopiState>,
    fid: web::Path<i64>,
    body: web::Bytes,
) -> HttpResponse {
    let access = match resolve_access(&req, &pool, &config, &state, fid.into_inner()).await {
        Ok(access) => access,
        Err(err) => return error_response(err, &req),
    };
    if !access.can_write {
        return error_response(
            AppError::Forbidden("token grants read-only access".into()),
            &req,
        );
    }

    // Lock check: an active lock must be presented and match.
    let lock = match sqlx::query("SELECT lock_id, expires_at FROM wopi_locks WHERE file_id = ?")
        .bind(access.file_id)
        .fetch_optional(pool.get_ref())
        .await
    {
        Ok(Some(r)) => Some((
            r.get::<String, _>("lock_id"),
            r.get::<String, _>("expires_at"),
        )),
        Ok(None) => None,
        Err(err) => return error_response(AppError::from(err), &req),
    };
    if let Some((lock_id, expires_at)) = lock
        && expires_at > now_iso()
    {
        let presented = header_str(&req, "x-wopi-lock");
        if presented.as_deref() != Some(lock_id.as_str()) {
            return HttpResponse::Conflict()
                .insert_header(("X-WOPI-Lock", lock_id))
                .finish();
        }
    }

    let root = storage::user_root(&config, &access.owner_username);
    let abs = root.join(&access.rel_path);
    let tmp = abs.with_file_name(format!(".jcloud-wopi-{}.tmp", uuid::Uuid::now_v7()));

    // Reserve the quota delta up front (C-4 discipline).
    let delta = body.len() as i64 - access.size;
    if delta != 0
        && let Err(err) = storage::try_adjust_used_bytes(&pool, &access.owner_id, delta).await
    {
        return error_response(err, &req);
    }

    if let Err(err) = tokio::fs::write(&tmp, &body).await {
        if delta != 0 {
            let _ = storage::try_adjust_used_bytes(&pool, &access.owner_id, -delta).await;
        }
        return error_response(storage::fs_error(err, &tmp), &req);
    }
    if let Err(err) = std::fs::rename(&tmp, &abs) {
        if delta != 0 {
            let _ = storage::try_adjust_used_bytes(&pool, &access.owner_id, -delta).await;
        }
        return error_response(storage::fs_error(err, &abs), &req);
    }
    if let Err(err) = storage::sync_entry(&pool, &access.owner_id, &root, &abs).await {
        return error_response(err, &req);
    }

    let new_etag = storage::etag_of(&abs)
        .await
        .unwrap_or_else(|_| access.etag.clone());
    HttpResponse::Ok()
        .insert_header(("X-WOPI-ItemVersion", new_etag))
        .finish()
}

/// `POST /wopi/files/{file_id}` — lock operations driven by the
/// `X-WOPI-Override` header (task A5 spec).
#[allow(clippy::too_many_arguments)]
pub async fn lock_op(
    req: HttpRequest,
    pool: web::Data<SqlitePool>,
    config: web::Data<AppConfig>,
    state: web::Data<WopiState>,
    fid: web::Path<i64>,
) -> HttpResponse {
    let access = match resolve_access(&req, &pool, &config, &state, fid.into_inner()).await {
        Ok(access) => access,
        Err(err) => return error_response(err, &req),
    };
    let override_header = header_str(&req, "x-wopi-override").unwrap_or_default();
    let lock_hdr = header_str(&req, "x-wopi-lock");
    let old_lock_hdr = header_str(&req, "x-wopi-old-lock");
    let now = now_iso();
    let expiry = iso8601_offset(LOCK_TTL_SECS);

    let current = match sqlx::query("SELECT lock_id, expires_at FROM wopi_locks WHERE file_id = ?")
        .bind(access.file_id)
        .fetch_optional(pool.get_ref())
        .await
    {
        Ok(Some(r)) => Some((
            r.get::<String, _>("lock_id"),
            r.get::<String, _>("expires_at"),
        )),
        Ok(None) => None,
        Err(err) => return error_response(AppError::from(err), &req),
    };
    // An expired lock row is treated as unlocked.
    let active = current
        .as_ref()
        .filter(|(_, expires_at)| expires_at.as_str() > now.as_str())
        .cloned();

    let upsert_lock = |lock_id: String| {
        let pool = pool.clone();
        let file_id = access.file_id;
        let uid = access.uid.clone();
        let now = now.clone();
        let expiry = expiry.clone();
        async move {
            sqlx::query(
                "INSERT INTO wopi_locks \
                   (file_id, lock_id, user_id, expires_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?) \
                 ON CONFLICT(file_id) DO UPDATE SET \
                   lock_id = excluded.lock_id, \
                   user_id = excluded.user_id, \
                   expires_at = excluded.expires_at, \
                   updated_at = excluded.updated_at",
            )
            .bind(file_id)
            .bind(lock_id)
            .bind(uid)
            .bind(&expiry)
            .bind(&now)
            .execute(pool.get_ref())
            .await
            .map_err(AppError::from)
        }
    };

    let conflict = |lock: Option<&(String, String)>| -> HttpResponse {
        match lock {
            Some((lock_id, _)) => HttpResponse::Conflict()
                .insert_header(("X-WOPI-Lock", lock_id.clone()))
                .finish(),
            None => HttpResponse::Conflict().finish(),
        }
    };

    match override_header.as_str() {
        "LOCK" => match &active {
            None => {
                let new_lock = lock_hdr.unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
                if let Err(err) = upsert_lock(new_lock.clone()).await {
                    return error_response(err, &req);
                }
                HttpResponse::Ok()
                    .insert_header(("X-WOPI-Lock", new_lock))
                    .finish()
            }
            Some((lock_id, _)) if lock_hdr.as_deref() == Some(lock_id.as_str()) => {
                // Same lock re-acquired: refresh the expiry.
                let refresh = sqlx::query(
                    "UPDATE wopi_locks SET expires_at = ?, updated_at = ? WHERE file_id = ?",
                )
                .bind(&expiry)
                .bind(&now)
                .bind(access.file_id)
                .execute(pool.get_ref())
                .await
                .map_err(AppError::from);
                match refresh {
                    Ok(_) => HttpResponse::Ok()
                        .insert_header(("X-WOPI-Lock", lock_id.clone()))
                        .finish(),
                    Err(err) => error_response(err, &req),
                }
            }
            Some(_) => conflict(active.as_ref()),
        },
        "GET_LOCK" => {
            let lock_id = active.map(|(lock_id, _)| lock_id).unwrap_or_default();
            HttpResponse::Ok()
                .insert_header(("X-WOPI-Lock", lock_id))
                .finish()
        }
        "REFRESH_LOCK" => match &active {
            Some((lock_id, _)) if lock_hdr.as_deref() == Some(lock_id.as_str()) => {
                let refresh = sqlx::query(
                    "UPDATE wopi_locks SET expires_at = ?, updated_at = ? WHERE file_id = ?",
                )
                .bind(&expiry)
                .bind(&now)
                .bind(access.file_id)
                .execute(pool.get_ref())
                .await
                .map_err(AppError::from);
                match refresh {
                    Ok(_) => HttpResponse::Ok()
                        .insert_header(("X-WOPI-Lock", lock_id.clone()))
                        .finish(),
                    Err(err) => error_response(err, &req),
                }
            }
            _ => conflict(active.as_ref()),
        },
        "UNLOCK" => match &active {
            None => HttpResponse::Ok().finish(),
            Some((lock_id, _)) if lock_hdr.as_deref() == Some(lock_id.as_str()) => {
                let delete = sqlx::query("DELETE FROM wopi_locks WHERE file_id = ?")
                    .bind(access.file_id)
                    .execute(pool.get_ref())
                    .await
                    .map_err(AppError::from);
                match delete {
                    Ok(_) => HttpResponse::Ok().finish(),
                    Err(err) => error_response(err, &req),
                }
            }
            Some(_) => conflict(active.as_ref()),
        },
        "UNLOCK_AND_RELOCK" => {
            let old_matches = match &active {
                None => old_lock_hdr.is_none(),
                Some((lock_id, _)) => old_lock_hdr.as_deref() == Some(lock_id.as_str()),
            };
            if !old_matches {
                return conflict(active.as_ref());
            }
            let new_lock = lock_hdr.unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
            if let Err(err) = upsert_lock(new_lock.clone()).await {
                return error_response(err, &req);
            }
            HttpResponse::Ok()
                .insert_header(("X-WOPI-Lock", new_lock))
                .finish()
        }
        _ => error_response(
            AppError::BadRequest(format!("unsupported X-WOPI-Override: {override_header}")),
            &req,
        ),
    }
}

/// `GET /files/wopi/open?file=<rel>` (or `?share_id=<id>`) — session
/// auth; checks Collabora online, mints a 4-hour token, renders the
/// auto-submitting host page (task A5 spec).
pub async fn wopi_open(
    req: HttpRequest,
    pool: web::Data<SqlitePool>,
    config: web::Data<AppConfig>,
    state: web::Data<WopiState>,
) -> HttpResponse {
    let (user, _root) = match web_context(&req, &pool, &config).await {
        Ok(value) => value,
        Err(err) => return error_response(err, &req),
    };
    let query: OpenQuery = web::Query::from_query(req.query_string())
        .map(|q| q.0)
        .unwrap_or_default();

    // Resolve the target (file_id, owner, rw).
    let (file_id, _owner_id, rw) = if let Some(share_id) = query.share_id.as_deref() {
        let reachable = match sqlx::query(
            "SELECT COUNT(*) FROM internal_shares s \
             WHERE s.id = ? \
               AND (s.expires_at IS NULL OR s.expires_at > datetime('now')) \
               AND ((s.target_type = 'user' AND s.target_id = ?) \
                 OR (s.target_type = 'group' AND EXISTS ( \
                      SELECT 1 FROM group_members gm \
                      WHERE gm.group_id = s.target_id AND gm.user_id = ?)))",
        )
        .bind(share_id)
        .bind(&user.id)
        .bind(&user.id)
        .fetch_optional(pool.get_ref())
        .await
        {
            Ok(Some(r)) => r.get::<i64, _>(0) > 0,
            Ok(None) => false,
            Err(err) => return error_response(AppError::from(err), &req),
        };
        if !reachable {
            return error_response(
                AppError::NotFound("share not found or not addressed to you".into()),
                &req,
            );
        }
        let row: Result<Option<(String, i64, String)>, sqlx::Error> = sqlx::query(
            "SELECT owner_user_id, file_id, permission FROM internal_shares WHERE id = ?",
        )
        .bind(share_id)
        .fetch_optional(pool.get_ref())
        .await
        .map(|opt| {
            opt.map(|r| {
                (
                    r.get("owner_user_id"),
                    r.get("file_id"),
                    r.get("permission"),
                )
            })
        });
        match row {
            Ok(Some((owner, fid, permission))) => (fid, owner, permission == "write"),
            Ok(None) => return error_response(AppError::NotFound("share".into()), &req),
            Err(err) => return error_response(AppError::from(err), &req),
        }
    } else if let Some(rel) = query.file.as_deref() {
        let rel = rel.trim_start_matches('/');
        let row: Result<Option<i64>, sqlx::Error> = sqlx::query(
            "SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ? AND is_dir = 0",
        )
        .bind(&user.id)
        .bind(rel)
        .fetch_optional(pool.get_ref())
        .await
        .map(|opt| opt.map(|r| r.get("file_id")));
        match row {
            Ok(Some(fid)) => (fid, user.id.clone(), true),
            Ok(None) => return error_response(AppError::NotFound("file".into()), &req),
            Err(err) => return error_response(AppError::from(err), &req),
        }
    } else {
        return error_response(
            AppError::BadRequest("provide ?file=<rel> or ?share_id=<id>".into()),
            &req,
        );
    };

    let rel_row: Result<Option<String>, sqlx::Error> =
        sqlx::query("SELECT rel_path FROM files_metadata WHERE file_id = ?")
            .bind(file_id)
            .fetch_optional(pool.get_ref())
            .await
            .map(|opt| opt.map(|r| r.get("rel_path")));
    let rel_path = match rel_row {
        Ok(Some(rel)) => rel,
        Ok(None) => return error_response(AppError::NotFound("file".into()), &req),
        Err(err) => return error_response(AppError::from(err), &req),
    };
    let ext = extension_of(&rel_path).unwrap_or_default();

    let snapshot = state.status_snapshot(&pool, &config).await;
    if !snapshot.online {
        return HttpResponse::ServiceUnavailable()
            .content_type("application/json")
            .body(snapshot_json(&snapshot).to_string());
    }
    let action = match state.action(&pool, &config, &ext).await {
        Some(action) => action,
        None => {
            return error_response(
                AppError::NotFound(format!("Collabora has no action registered for .{ext}")),
                &req,
            );
        }
    };
    let urlsrc = if rw {
        action.edit_url.or(action.view_url)
    } else {
        action.view_url.or(action.edit_url)
    };
    let Some(urlsrc) = urlsrc else {
        return error_response(
            AppError::NotFound("Collabora urlsrc missing for this action".into()),
            &req,
        );
    };

    let eff = state.effective(&pool, &config).await;
    let token = tokens::sign(
        &eff.secret,
        &WopiTokenPayload {
            uid: user.id.clone(),
            fid: file_id,
            rw,
            exp: unix_now() + OPEN_TOKEN_TTL_SECS,
        },
    );
    let external = config.server.external_url.trim_end_matches('/');
    let wopi_src = format!("{external}/wopi/files/{file_id}");

    let chrome = PageContext::from_user_with_config(&user, "files", &config);
    render(FileWopiPage {
        page: chrome,
        name: filename_of(&rel_path),
        urlsrc,
        wopi_src,
        token,
        ttl_ms: i64::try_from(OPEN_TOKEN_TTL_SECS).unwrap_or(i64::MAX) * 1000,
    })
}

/// `GET /files/wopi/status` — session auth; JSON status snapshot
/// (task A5 spec).
pub async fn wopi_status(
    req: HttpRequest,
    pool: web::Data<SqlitePool>,
    config: web::Data<AppConfig>,
    state: web::Data<WopiState>,
) -> HttpResponse {
    let (_user, _root) = match web_context(&req, &pool, &config).await {
        Ok(value) => value,
        Err(err) => return error_response(err, &req),
    };
    let snapshot = state.status_snapshot(&pool, &config).await;
    HttpResponse::Ok().json(snapshot_json(&snapshot))
}
