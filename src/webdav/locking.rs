//! D21: WebDAV file locking — advisory `LOCK`/`UNLOCK` with Nextcloud
//! `files_lock` app parity.
//!
//! Two client families talk to this surface, and both gate their lock UI on
//! the `files.locking` capability (desktop: `>= "1.0"`, iOS: non-empty):
//!
//! - The official desktop client drives `LockFileJob` after uploads: it sends
//!   `LOCK` with `X-User-Lock: <user-id>` (+ `X-User-Lock-Type`) and expects
//!   the lock back as `nc:lock*` properties; it reads lock state from
//!   PROPFIND `nc:lock*`.
//! - The iOS app (NextcloudKit `NextcloudKit+FilesLock`) locks/unlocks
//!   through the same `X-User-Lock` surface and parses `nc:lock*` from
//!   PROPFIND and LOCK/UNLOCK responses.
//!
//! Wire semantics (derived from the `files_lock` server app + NextcloudKit
//! sources; see `docs/planning/FEATURE_TRIAGE.md` D21):
//!
//! - `nc:lock-time` is the creation epoch (seconds); `nc:lock-timeout` is the
//!   lifetime in seconds; 0 = never expires.
//! - Lock types: 0 = user, 1 = app, 2 = token (`NKLockType`).
//! - Tokens are `files_lock/<uuid>` and double as the classic `If`-header
//!   refresh/unlock handle.
//! - Enforcement is advisory and exact-path (`files_lock` `LockWrapper`
//!   parity): user locks block writes by non-owners, app locks block writes
//!   by everyone (my-jcloud has no app-lock scope), token locks never block
//!   writes. Violations are 423.
//!
//! Classic RFC 4918 `LOCK`/`UNLOCK` (no `X-User-Lock`; `Lock-Timeout` +
//! `If`/locktoken) is also served, with `d:lockdiscovery` on both the LOCK
//! response and locked PROPFIND entries.
//!
//! Known deviations from the PHP app, all deliberate:
//!
//! - Lock owner is the authenticated user, not the `X-User-Lock` header
//!   value (the header is advisory; the desktop sends its own user id).
//! - No lock propagation into subdirectories: a locked directory locks only
//!   the collection entry itself (files_lock locks by node id; children are
//!   separate nodes there too).
//! - `Depth: infinity` is stored and echoed but not enforced on children.
//! - PROPPATCH is not lock-aware (the files_lock app does not gate it).
//! - Locks are not written to `lifecycle_audit_log`: they are transient UI
//!   state, and the activity feed's action set is curated (D20).

use std::collections::HashMap;
use std::path::Path;

use actix_web::HttpResponse;
use actix_web::http::header::HeaderMap;
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

use crate::auth::users::UserRow;
use crate::config::AppConfig;
use crate::db::activity;
use crate::error::AppError;
use crate::webdav::{handlers, storage};

/// Lock owner type constants (`NKLockType` / files_lock `ILock::TYPE_*`).
pub const TYPE_USER: i64 = 0;
/// Application-owned lock (`NKLockType` app): blocks every writer, owner
/// included, until the owning application releases it.
pub const TYPE_APP: i64 = 1;
/// Token-only lock placeholder: never blocks writers on its own.
pub const TYPE_TOKEN: i64 = 2;

/// An active lock joined with its owner, ready to render as `nc:lock*`
/// properties.
#[derive(Debug, Clone)]
pub struct LockInfo {
    /// Indexed file the lock belongs to (`dav_locks.file_id`).
    pub file_id: i64,
    /// User id of the lock owner.
    pub owner_id: String,
    /// Display name of the lock owner (rendered as `nc:lock-owner` /
    /// `d:owner`).
    pub owner_display_name: String,
    /// One of [`TYPE_USER`](crate::webdav::locking::TYPE_USER),
    /// [`TYPE_APP`](crate::webdav::locking::TYPE_APP) or
    /// [`TYPE_TOKEN`](crate::webdav::locking::TYPE_TOKEN).
    pub lock_type: i64,
    /// Opaque lock token (`files_lock/<uuid>`), echoed to clients in
    /// `nc:lock-token` / `d:locktoken` and required to refresh/unlock.
    pub token: String,
    /// Creation time, epoch seconds (`nc:lock-time`).
    pub created_at: i64,
    /// Expiry, epoch seconds; `None` = never expires.
    pub expires_at: Option<i64>,
    /// `0` = resource only, `-1` = infinity (classic `d:lockdiscovery`).
    pub depth: i64,
}

impl LockInfo {
    /// `nc:lock-timeout`: the lifetime in seconds as clients read it; 0 when
    /// the lock never expires (files_lock `davTimeout` parity).
    fn timeout_secs(&self) -> i64 {
        match self.expires_at {
            None => 0,
            Some(exp) => (exp - self.created_at).max(0),
        }
    }
}

/// The lock SELECT shared by every read path (owner display name joined in;
/// `COALESCE` keeps the property non-empty when a user row vanished).
const LOCK_SELECT: &str = "SELECT dl.file_id, dl.owner_id, \
     COALESCE(u.display_name, dl.owner_id) AS owner_display_name, \
     dl.lock_type, dl.token, dl.created_at, dl.expires_at, dl.depth \
     FROM dav_locks dl JOIN users u ON u.id = dl.owner_id";

fn row_to_lock(row: &sqlx::sqlite::SqliteRow) -> Result<LockInfo, AppError> {
    Ok(LockInfo {
        file_id: row.try_get("file_id")?,
        owner_id: row.try_get("owner_id")?,
        owner_display_name: row.try_get("owner_display_name")?,
        lock_type: row.try_get("lock_type")?,
        token: row.try_get("token")?,
        created_at: row.try_get("created_at")?,
        expires_at: row.try_get("expires_at")?,
        depth: row.try_get("depth")?,
    })
}

/// Prefetch the locks on the user's own files for one PROPFIND (single
/// query; expired rows are filtered here so PROPFIND never shows a stale
/// lock). Locks on files shared *to* the user are not listed — the desktop
/// locks files it uploads, which are always its own.
pub async fn user_lock_map(
    pool: &SqlitePool,
    user_id: &str,
) -> Result<HashMap<i64, LockInfo>, AppError> {
    let now = chrono::Utc::now().timestamp();
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{LOCK_SELECT} JOIN files_metadata fm ON fm.file_id = dl.file_id \
         WHERE fm.user_id = ? AND (dl.expires_at IS NULL OR dl.expires_at > ?)"
    )))
    .bind(user_id)
    .bind(now)
    .fetch_all(pool)
    .await?;
    let mut map = HashMap::new();
    for row in rows.iter() {
        let info = row_to_lock(row)?;
        map.insert(info.file_id, info);
    }
    Ok(map)
}

/// The single active lock on a file, if any (expired rows excluded).
pub async fn get_lock(pool: &SqlitePool, file_id: i64) -> Result<Option<LockInfo>, AppError> {
    let now = chrono::Utc::now().timestamp();
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{LOCK_SELECT} WHERE dl.file_id = ? \
         AND (dl.expires_at IS NULL OR dl.expires_at > ?)"
    )))
    .bind(file_id)
    .bind(now)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(row_to_lock).transpose()
}

/// Resolve the `files_metadata` row for a resource, indexing it on demand so
/// `LOCK` works on files that exist on disk but were never indexed (files
/// tree only — staging entries are never indexed, matching `DavTree`).
/// Returns `None` when the path does not exist or is the tree root.
async fn ensure_file_id(
    pool: &SqlitePool,
    user: &UserRow,
    root: &Path,
    abs: &Path,
    tree_is_files: bool,
) -> Result<Option<i64>, AppError> {
    let rel = abs
        .strip_prefix(root)
        .unwrap_or(abs)
        .to_string_lossy()
        .to_string();
    if rel.is_empty() {
        return Ok(None); // the tree root itself is not an indexable row
    }
    if let Some(id) = activity::file_id_for(pool, &user.id, &rel).await {
        return Ok(Some(id));
    }
    if !tree_is_files || !abs.exists() {
        return Ok(None);
    }
    storage::sync_entry(pool, &user.id, root, abs).await?;
    Ok(activity::file_id_for(pool, &user.id, &rel).await)
}

/// Advisory write enforcement (files_lock `LockWrapper` parity): a user lock
/// held by another user, or any app lock, blocks writes with 423; token
/// locks never block. Called from the PUT/DELETE/MOVE/COPY paths before the
/// mutation.
pub async fn check_write_lock(
    pool: &SqlitePool,
    user: &UserRow,
    root: &Path,
    abs: &Path,
    tree_is_files: bool,
) -> Result<(), AppError> {
    let Some(file_id) = ensure_file_id(pool, user, root, abs, tree_is_files).await? else {
        return Ok(()); // never indexed (or the root): nothing to lock
    };
    if let Some(lock) = get_lock(pool, file_id).await? {
        let blocks = match lock.lock_type {
            TYPE_TOKEN => false,           // token locks gate unlocks, not writes
            TYPE_APP => true,              // no app-lock scope in my-jcloud: always blocks
            _ => lock.owner_id != user.id, // user lock: the owner may write
        };
        if blocks {
            return Err(AppError::Locked(format!(
                "{} is locked by {}",
                lock.owner_id, lock.owner_display_name
            )));
        }
    }
    Ok(())
}

/// The default lock expiry from config (`-1` = never expires, files_lock
/// `files.locking.default_timeout` parity).
fn config_expiry(config: &AppConfig) -> Option<i64> {
    let minutes = config.server.lock_timeout_minutes;
    if minutes > 0 {
        Some(chrono::Utc::now().timestamp() + minutes.saturating_mul(60))
    } else {
        None
    }
}

/// Extract the lock tokens from an `If` header: every `(<...>)` condition
/// that is not a state-carrying `[...]` clause, plus bare angle-bracketed
/// tokens (`<token>`, RFC 4918 §9.4.2 conditionals).
fn parse_if_tokens(headers: &HeaderMap) -> Vec<String> {
    let Some(raw) = headers.get("If").and_then(|v| v.to_str().ok()) else {
        return Vec::new();
    };
    let mut tokens = Vec::new();
    let mut rest = raw;
    while let Some(start) = rest.find('(') {
        let Some(rel_end) = rest[start..].find(')') else {
            break;
        };
        let end = start + rel_end;
        let inner = rest[start + 1..end].trim();
        if !inner.starts_with('[') {
            let token = inner.trim_start_matches('<').trim_end_matches('>').trim();
            if !token.is_empty() && !tokens.iter().any(|t| t == token) {
                tokens.push(token.to_string());
            }
        }
        rest = &rest[end + 1..];
    }
    // Bare angle-bracketed tokens (RFC 4918 §9.4.2 token conditionals):
    // `<token>` or `<tok1>, <tok2>` outside any parentheses.
    for segment in raw.split(',') {
        let segment = segment.trim();
        if segment.starts_with('<') && segment.ends_with('>') && segment.len() > 2 {
            let token = segment[1..segment.len() - 1].trim();
            if !token.is_empty() && !tokens.iter().any(|t| t == token) {
                tokens.push(token.to_string());
            }
        }
    }
    tokens
}

/// Detect a pure lock-token conditional in an `If` header value: either the
/// bare RFC 4918 form (`<token>`, `<tok1>, <tok2>`) or the parenthesized
/// form (`(<token>)`, `(<tok1>, <tok2>)`). Every comma-separated item must
/// be an angle-bracketed token; etag lists, state conditionals (`[ID, tag]`)
/// and mixed forms return `None` and keep the etag precondition gate.
fn pure_token_condition(raw: &str) -> Option<Vec<String>> {
    let trimmed = raw.trim();
    let inner = if let Some(rest) = trimmed.strip_prefix('(') {
        rest.strip_suffix(')')?
    } else if trimmed.starts_with('<') && trimmed.ends_with('>') {
        trimmed
    } else {
        return None;
    };
    let mut tokens = Vec::new();
    for item in inner.split(',') {
        let item = item.trim();
        if !(item.starts_with('<') && item.ends_with('>') && item.len() > 2) {
            return None;
        }
        tokens.push(item[1..item.len() - 1].to_string());
    }
    (!tokens.is_empty()).then_some(tokens)
}

/// Parse the classic `Lock-Timeout` header into an expiry epoch. `None`
/// return = never expires; absent header falls back to the config default;
/// malformed values are 400.
fn parse_lock_timeout(headers: &HeaderMap, config: &AppConfig) -> Result<Option<i64>, AppError> {
    let Some(raw) = headers.get("Lock-Timeout").and_then(|v| v.to_str().ok()) else {
        return Ok(config_expiry(config));
    };
    let raw = raw.trim();
    if raw.eq_ignore_ascii_case("infinite") {
        return Ok(None);
    }
    let Some(secs) = raw
        .strip_prefix("Second-")
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|s| *s >= 0)
    else {
        return Err(AppError::BadRequest(format!(
            "malformed Lock-Timeout header: {raw}"
        )));
    };
    Ok(Some(chrono::Utc::now().timestamp().saturating_add(secs)))
}

/// Parse the `Depth` header for a classic LOCK: `0` (default) or the `-1`
/// infinity sentinel. Stored and echoed, not enforced on children.
fn parse_depth(headers: &HeaderMap) -> i64 {
    match headers
        .get("Depth")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
    {
        Some(d) if d.eq_ignore_ascii_case("infinity") => -1,
        _ => 0,
    }
}

fn xml_response(status: actix_web::http::StatusCode, body: String) -> HttpResponse {
    HttpResponse::build(status)
        .content_type("application/xml; charset=utf-8")
        .body(body)
}

/// Render one `nc:lock*` + `d:lockdiscovery` property block for a locked
/// PROPFIND entry (files_lock `getLockProperties` shape plus the classic
/// discovery element the D21 title promises).
pub fn lock_props_xml(lock: &LockInfo) -> String {
    let owner = handlers::xml_escape(&lock.owner_id);
    let display = handlers::xml_escape(&lock.owner_display_name);
    let token = handlers::xml_escape(&lock.token);
    let editor = if lock.lock_type == TYPE_APP {
        owner.clone()
    } else {
        String::new()
    };
    let depth = if lock.depth == -1 { "infinity" } else { "0" };
    let timeout = if lock.expires_at.is_none() {
        "Second-Infinite".to_string()
    } else {
        format!("Second-{}", lock.timeout_secs())
    };
    format!(
        "<nc:lock>1</nc:lock>\n\
         <nc:lock-owner>{owner}</nc:lock-owner>\n\
         <nc:lock-owner-type>{lock_type}</nc:lock-owner-type>\n\
         <nc:lock-owner-displayname>{display}</nc:lock-owner-displayname>\n\
         <nc:lock-owner-editor>{editor}</nc:lock-owner-editor>\n\
         <nc:lock-time>{created}</nc:lock-time>\n\
         <nc:lock-timeout>{timeout_secs}</nc:lock-timeout>\n\
         <nc:lock-token>{token}</nc:lock-token>\n\
         <d:lockdiscovery><d:activelock>\n\
         <d:locktype><d:write/></d:locktype>\n\
         <d:lockscope><d:exclusive/></d:lockscope>\n\
         <d:depth>{depth}</d:depth>\n\
         <d:owner>{owner}</d:owner>\n\
         <d:timeout>{timeout}</d:timeout>\n\
         <d:locktoken><d:href>{token}</d:href></d:locktoken>\n\
         </d:activelock></d:lockdiscovery>",
        lock_type = lock.lock_type,
        created = lock.created_at,
        timeout_secs = lock.timeout_secs(),
    )
}

/// The unlocked `<d:prop>` body files_lock returns after a successful unlock
/// (or on `LockNotFoundException`): the etag plus every lock property empty.
fn unlocked_props_xml(etag: &str) -> String {
    format!(
        "<d:prop xmlns:d=\"DAV:\" xmlns:nc=\"http://nextcloud.org/ns\">\n\
         <d:getetag>{etag}</d:getetag>\n\
         <nc:lock/>\n\
         <nc:lock-owner/>\n\
         <nc:lock-owner-type/>\n\
         <nc:lock-owner-displayname/>\n\
         <nc:lock-owner-editor/>\n\
         <nc:lock-time/>\n\
         <nc:lock-timeout/>\n\
         <nc:lock-token/>\n\
         </d:prop>",
        etag = handlers::xml_escape(etag)
    )
}

/// The locked `<d:prop>` body files_lock returns from LOCK (200/423) and
/// UNLOCK-unauthorized (423): the etag plus every `nc:lock*` property.
fn locked_props_xml(lock: &LockInfo, etag: &str) -> String {
    format!(
        "<d:prop xmlns:d=\"DAV:\" xmlns:nc=\"http://nextcloud.org/ns\">\n\
         <d:getetag>{etag}</d:getetag>\n\
         {props}\n\
         </d:prop>",
        etag = handlers::xml_escape(etag),
        props = lock_props_xml(lock)
    )
}

/// The classic RFC 4918 `d:lockdiscovery` body for a LOCK/refresh response.
fn lockdiscovery_xml(lock: &LockInfo) -> String {
    let token = handlers::xml_escape(&lock.token);
    let owner = handlers::xml_escape(&lock.owner_id);
    let depth = if lock.depth == -1 { "infinity" } else { "0" };
    let timeout = if lock.expires_at.is_none() {
        "Infinite".to_string()
    } else {
        format!("Second-{}", lock.timeout_secs())
    };
    format!(
        "<d:prop xmlns:d=\"DAV:\" xmlns:nc=\"http://nextcloud.org/ns\">\n\
         <d:lockdiscovery><d:activelock>\n\
         <d:locktype><d:write/></d:locktype>\n\
         <d:lockscope><d:exclusive/></d:lockscope>\n\
         <d:depth>{depth}</d:depth>\n\
         <d:owner>{owner}</d:owner>\n\
         <d:timeout>{timeout}</d:timeout>\n\
         <d:locktoken><d:href>{token}</d:href></d:locktoken>\n\
         </d:activelock></d:lockdiscovery>\n\
         </d:prop>"
    )
}

/// `LOCK /remote.php/dav/files/<user>/<path>` — advisory lock.
///
/// `X-User-Lock` present: the files_lock app protocol (desktop/iOS); the
/// response carries `nc:lock*` properties (200 on lock/refresh, 423 + the
/// existing lock's properties on `OwnerLockedException`). Without it: classic
/// RFC 4918 — `Lock-Timeout` parsing plus `If` lock-token conditionals (a
/// pure token conditional refreshes when it matches the held lock, 412s
/// when stale); the response carries `d:lockdiscovery` (201 create, 200
/// refresh, 423 when refreshing a held lock without carrying its token).
pub async fn handle_lock(
    headers: &HeaderMap,
    pool: &SqlitePool,
    config: &AppConfig,
    user: &UserRow,
    root: &Path,
    abs: &Path,
    tree_is_files: bool,
) -> Result<HttpResponse, AppError> {
    if !abs.exists() {
        return Err(AppError::NotFound(format!(
            "no such file: {}",
            abs.display()
        )));
    }
    // Precondition parity with PUT (D2): If-Match/If etag lists are honored.
    // On the classic path the `If` header may also carry lock-token
    // conditionals (RFC 4918 §9.4.2), which `check_precondition` does not
    // understand (stateless etag lists only). A pure token conditional is
    // evaluated here against the currently held lock instead: a matching
    // token passes the gate — the refresh path below verifies it again —
    // and a stale one 412s. Every other `If` form keeps the etag gate.
    if let Some(current) = handlers::current_etag(pool, user, root, abs).await? {
        let token_conditional = headers
            .get("If")
            .and_then(|v| v.to_str().ok())
            .and_then(pure_token_condition);
        match token_conditional {
            Some(tokens) => {
                let rel = abs
                    .strip_prefix(root)
                    .unwrap_or(abs)
                    .to_string_lossy()
                    .to_string();
                let file_id = if rel.is_empty() {
                    None
                } else {
                    activity::file_id_for(pool, &user.id, &rel).await
                };
                let held = match file_id {
                    Some(file_id) => get_lock(pool, file_id).await?.map(|lock| lock.token),
                    None => None,
                };
                let passes = match &held {
                    Some(token) => tokens.iter().any(|c| c == token),
                    None => false,
                };
                if !passes {
                    return Err(AppError::PreconditionFailed(format!(
                        "If token precondition failed for {}",
                        abs.display()
                    )));
                }
            }
            None => {
                if !handlers::check_precondition(headers, &current)? {
                    return Err(AppError::PreconditionFailed(format!(
                        "If-Match/If precondition failed for {}",
                        abs.display()
                    )));
                }
            }
        }
    } else if headers.contains_key("If-Match") || headers.contains_key("If") {
        return Err(AppError::PreconditionFailed(format!(
            "precondition failed: {} does not exist",
            abs.display()
        )));
    }

    let Some(file_id) = ensure_file_id(pool, user, root, abs, tree_is_files).await? else {
        return Err(AppError::NotFound(format!(
            "no indexed file: {}",
            abs.display()
        )));
    };
    let etag = handlers::current_etag(pool, user, root, abs)
        .await?
        .unwrap_or_default();

    // ---- files_lock app protocol (X-User-Lock) ----
    if let Some(_user_lock) = headers.get("X-User-Lock").and_then(|v| v.to_str().ok()) {
        let lock_type = match headers
            .get("X-User-Lock-Type")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
        {
            None => TYPE_USER,
            Some(raw) => match raw.parse::<i64>() {
                Ok(t @ (TYPE_USER | TYPE_APP | TYPE_TOKEN)) => t,
                _ => {
                    return Err(AppError::BadRequest(format!(
                        "invalid X-User-Lock-Type: {raw}"
                    )));
                }
            },
        };
        let expiry = config_expiry(config);
        let now = chrono::Utc::now().timestamp();
        let existing = get_lock(pool, file_id).await?;
        let (lock, status) = match existing {
            // files_lock parity: same owner + same type extends the lock.
            Some(lock) if lock.owner_id == user.id && lock.lock_type == lock_type => {
                sqlx::query(
                    "UPDATE dav_locks SET created_at = ?, expires_at = ? WHERE file_id = ?",
                )
                .bind(now)
                .bind(expiry)
                .bind(file_id)
                .execute(pool)
                .await?;
                let mut lock = lock;
                lock.created_at = now;
                lock.expires_at = expiry;
                (lock, actix_web::http::StatusCode::OK)
            }
            // OwnerLockedException parity: 423 + the existing lock's props.
            Some(lock) => {
                return Ok(xml_response(
                    actix_web::http::StatusCode::LOCKED,
                    locked_props_xml(&lock, &etag),
                ));
            }
            None => {
                let token = format!("files_lock/{}", Uuid::now_v7());
                sqlx::query(
                    "INSERT INTO dav_locks (file_id, owner_id, lock_type, token, created_at, expires_at, depth) \
                     VALUES (?, ?, ?, ?, ?, ?, 0)",
                )
                .bind(file_id)
                .bind(&user.id)
                .bind(lock_type)
                .bind(&token)
                .bind(now)
                .bind(expiry)
                .execute(pool)
                .await?;
                (
                    LockInfo {
                        file_id,
                        owner_id: user.id.clone(),
                        owner_display_name: user.display_name.clone(),
                        lock_type,
                        token,
                        created_at: now,
                        expires_at: expiry,
                        depth: 0,
                    },
                    actix_web::http::StatusCode::OK,
                )
            }
        };
        return Ok(xml_response(status, locked_props_xml(&lock, &etag)));
    }

    // ---- classic RFC 4918 ----
    let expiry = parse_lock_timeout(headers, config)?;
    let depth = parse_depth(headers);
    let now = chrono::Utc::now().timestamp();
    let existing = get_lock(pool, file_id).await?;
    let (lock, status) = match existing {
        Some(lock) => {
            // Refresh requires the `If` header to carry the current token.
            let tokens = parse_if_tokens(headers);
            if !tokens.iter().any(|t| t == &lock.token) {
                return Ok(xml_response(
                    actix_web::http::StatusCode::LOCKED,
                    lockdiscovery_xml(&lock),
                ));
            }
            sqlx::query("UPDATE dav_locks SET expires_at = ? WHERE file_id = ?")
                .bind(expiry)
                .bind(file_id)
                .execute(pool)
                .await?;
            let mut lock = lock;
            lock.expires_at = expiry;
            (lock, actix_web::http::StatusCode::OK)
        }
        None => {
            let token = format!("files_lock/{}", Uuid::now_v7());
            sqlx::query(
                "INSERT INTO dav_locks (file_id, owner_id, lock_type, token, created_at, expires_at, depth) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(file_id)
            .bind(&user.id)
            .bind(TYPE_USER)
            .bind(&token)
            .bind(now)
            .bind(expiry)
            .bind(depth)
            .execute(pool)
            .await?;
            (
                LockInfo {
                    file_id,
                    owner_id: user.id.clone(),
                    owner_display_name: user.display_name.clone(),
                    lock_type: TYPE_USER,
                    token,
                    created_at: now,
                    expires_at: expiry,
                    depth,
                },
                actix_web::http::StatusCode::CREATED,
            )
        }
    };
    Ok(xml_response(status, lockdiscovery_xml(&lock)))
}

/// `UNLOCK /remote.php/dav/files/<user>/<path>` — release the lock.
///
/// `X-User-Lock` present: the files_lock app protocol. Success is 200 + the
/// unlocked `<d:prop>` body; no lock is 412 + the same body (NextcloudKit
/// maps both to "unlock succeeded"); a lock held by another user (and not
/// force-unlocked by the file's owner) is 423 + the existing lock's props.
///
/// Classic: the `If` header must carry the lock token (absent `If` unlocks
/// unconditionally — documented deviation); success is 204; no lock or a
/// token mismatch is 409.
pub async fn handle_unlock(
    headers: &HeaderMap,
    pool: &SqlitePool,
    config: &AppConfig,
    user: &UserRow,
    root: &Path,
    abs: &Path,
    tree_is_files: bool,
) -> Result<HttpResponse, AppError> {
    let _ = config; // the classic path needs no default timeout on unlock
    if !abs.exists() {
        return Err(AppError::NotFound(format!(
            "no such file: {}",
            abs.display()
        )));
    }
    let Some(file_id) = ensure_file_id(pool, user, root, abs, tree_is_files).await? else {
        return Err(AppError::NotFound(format!(
            "no indexed file: {}",
            abs.display()
        )));
    };
    let etag = handlers::current_etag(pool, user, root, abs)
        .await?
        .unwrap_or_default();

    let Some(lock) = get_lock(pool, file_id).await? else {
        // No lock: the app protocol answers 412 + unlocked props (clients
        // treat that as "already unlocked"); the classic path 409s.
        if headers.contains_key("X-User-Lock") {
            return Ok(xml_response(
                actix_web::http::StatusCode::PRECONDITION_FAILED,
                unlocked_props_xml(&etag),
            ));
        }
        return Err(AppError::Conflict(format!("no lock on {}", abs.display())));
    };

    if headers.contains_key("X-User-Lock") {
        // files_lock `canUnlock` with user override always enabled
        // (`enableUserOverride` in httpUnlock): the lock owner unlocks, and
        // the file's owner may force-unlock a user-type lock.
        let request_type = match headers
            .get("X-User-Lock-Type")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
        {
            None => TYPE_USER,
            Some(raw) => raw.parse::<i64>().unwrap_or(TYPE_USER),
        };
        let file_owner: Option<String> =
            sqlx::query_scalar("SELECT user_id FROM files_metadata WHERE file_id = ?")
                .bind(file_id)
                .fetch_optional(pool)
                .await?;
        let allowed = lock.owner_id == user.id
            || (file_owner.as_deref() == Some(user.id.as_str()) && request_type == TYPE_USER);
        if !allowed {
            return Ok(xml_response(
                actix_web::http::StatusCode::LOCKED,
                locked_props_xml(&lock, &etag),
            ));
        }
        sqlx::query("DELETE FROM dav_locks WHERE file_id = ?")
            .bind(file_id)
            .execute(pool)
            .await?;
        return Ok(xml_response(
            actix_web::http::StatusCode::OK,
            unlocked_props_xml(&etag),
        ));
    }

    // Classic: token match required when an `If` header is present.
    let tokens = parse_if_tokens(headers);
    if !tokens.is_empty() && !tokens.iter().any(|t| t == &lock.token) {
        return Err(AppError::Conflict(format!(
            "lock token mismatch for {}",
            abs.display()
        )));
    }
    sqlx::query("DELETE FROM dav_locks WHERE file_id = ?")
        .bind(file_id)
        .execute(pool)
        .await?;
    Ok(HttpResponse::NoContent().finish())
}
