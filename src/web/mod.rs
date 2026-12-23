//! Server-rendered UI: shared page context, template rendering helpers and
//! the auth-gated layout used by every UI module.
pub mod admin;
pub mod files;
pub mod login;
pub mod settings;
pub mod share;
pub mod trashbin;

use actix_web::HttpRequest;
use actix_web::{HttpResponse, ResponseError};
use askama::Template;

use crate::auth::users::UserRow;
use crate::error::AppError;

/// Render an askama template into an HTML response.
pub fn render<T: Template>(tpl: T) -> HttpResponse {
    match tpl.render() {
        Ok(html) => HttpResponse::Ok()
            .content_type("text/html; charset=utf-8")
            .body(html),
        Err(err) => AppError::Internal(format!("template error: {err}")).error_response(),
    }
}

/// Human-readable byte size.
pub fn size_display(bytes: i64) -> String {
    if bytes < 0 {
        return "unlimited".to_string();
    }
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{:.1} {}", value, UNITS[unit])
    }
}

/// Quota used percentage (0–100); `-1` when the quota is unlimited.
pub fn quota_percent(used_bytes: i64, quota_bytes: i64) -> i64 {
    if quota_bytes < 0 {
        -1
    } else {
        ((used_bytes.max(0) as i128 * 100) / quota_bytes as i128).clamp(0, 100) as i64
    }
}

/// True when a finite quota is strictly exceeded. `quota_percent` clamps at
/// 100%, so the UI needs this flag to render over-quota users distinctly
/// (red bar) instead of looking identical to a user exactly at the limit.
pub fn quota_over(used_bytes: i64, quota_bytes: i64) -> bool {
    quota_bytes >= 0 && used_bytes.max(0) > quota_bytes
}

/// Human-readable space remaining on the quota; empty when unlimited.
pub fn quota_available_display(used_bytes: i64, quota_bytes: i64) -> String {
    if quota_bytes < 0 {
        String::new()
    } else {
        size_display(quota_bytes - used_bytes.max(0))
    }
}

/// Percent-encode a path for use inside HTML href attributes.
pub fn url_encode_path(rel: &str) -> String {
    let mut out = String::with_capacity(rel.len());
    for (i, segment) in rel.split('/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        for byte in segment.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(byte as char)
                }
                _ => out.push_str(&format!("%{byte:02X}")),
            }
        }
    }
    out
}

/// Percent-encode a single query-string component (RFC 3986 unreserved set).
pub fn url_encode_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `302` redirect to the login page, preserving the originally requested URL
/// in `?redirect=` so the user lands back where they were after signing in.
pub fn login_redirect(req: &HttpRequest) -> HttpResponse {
    let uri = req.uri().to_string();
    HttpResponse::Found()
        .insert_header((
            "Location",
            format!("/login?redirect={}", url_encode_component(&uri)),
        ))
        .finish()
}

/// Map an auth failure of a browser-UI request to the login redirect.
///
/// `Unauthorized` (no Authelia headers and no valid local session) becomes a
/// `302` to `/login?redirect=<uri>`; requests that carry explicit
/// `Authorization` credentials keep the plain `401` so scripted clients are
/// not bounced to an HTML page. Every other error renders as usual.
pub fn ui_auth_error(err: AppError, req: &HttpRequest) -> HttpResponse {
    match &err {
        AppError::Unauthorized(_)
            if req
                .headers()
                .get("Authorization")
                .and_then(|v| v.to_str().ok())
                .map(|s| !s.is_empty())
                .unwrap_or(false) =>
        {
            err.error_response()
        }
        AppError::Unauthorized(_) => login_redirect(req),
        _ => err.error_response(),
    }
}

/// Shared context fields for authenticated pages.
pub struct PageContext {
    /// Login name, shown in the nav bar.
    pub user_name: String,
    /// Display name, preferred over the login name everywhere else.
    pub user_display: String,
    /// Whether to render the admin console link.
    pub is_admin: bool,
}

impl PageContext {
    /// Build the per-request template context from an authenticated
    /// `UserRow`: display name, quota state and the admin flag.
    pub fn from_user(user: &UserRow) -> Self {
        Self {
            user_name: user.username.clone(),
            user_display: user.display_name.clone(),
            is_admin: user.role == "admin",
        }
    }
}

/// One row of the public-share listings: everything an operator (admin
/// console) or the owner (settings page) needs to see about public access —
/// who owns the link, what it points at, whether a password protects it,
/// when it expires, and how often it has been downloaded.
pub struct ShareListRow {
    /// The public link's token (also its URL path segment).
    pub token: String,
    /// Owner's username.
    pub owner: String,
    /// Path of the shared item relative to the owner's root.
    pub path: String,
    /// Whether the shared item is a folder (folder shares list children;
    /// file shares serve the file directly).
    pub is_dir: bool,
    /// Whether an Argon2id password protects the link.
    pub password_set: bool,
    /// Human-readable expiry: `Never`, `expires YYYY-MM-DD`, or
    /// `expired YYYY-MM-DD`.
    pub expiry_display: String,
    /// Whether the expiry date has passed.
    pub expired: bool,
    /// Number of successful downloads through the link.
    pub downloads: i64,
    /// Creation date (`YYYY-MM-DD`).
    pub created_display: String,
}

/// Format a share's expiry for the listing panels. Stored values are
/// `%Y-%m-%dT%H:%M:%SZ`, so the date is the first ten characters; comparing
/// the full timestamp against now decides `expired`.
pub fn share_expiry_display(expires_at: Option<&str>) -> (String, bool) {
    match expires_at {
        None => ("Never".to_string(), false),
        Some(value) => {
            let date = value.get(..10).unwrap_or(value);
            let expired = value < crate::auth::users::now_utc().as_str();
            if expired {
                (format!("expired {date}"), true)
            } else {
                (format!("expires {date}"), false)
            }
        }
    }
}

/// Load share rows for the listing panels: `Some(user_id)` scopes to one
/// user's shares (the settings page), `None` loads every share (the admin
/// console). Newest first.
pub async fn load_share_rows(
    pool: &sqlx::SqlitePool,
    user_id: Option<&str>,
) -> Result<Vec<ShareListRow>, sqlx::Error> {
    type Row = (
        String,
        String,
        String,
        bool,
        bool,
        Option<String>,
        i64,
        String,
    );
    let rows: Vec<Row> = match user_id {
        Some(id) => {
            sqlx::query_as::<_, Row>(
                "SELECT ps.token, u.username, fm.rel_path, fm.is_dir, \
             (ps.password_hash IS NOT NULL) AS password_set, \
             ps.expires_at, ps.download_count, ps.created_at \
             FROM public_shares ps \
             JOIN users u ON u.id = ps.user_id \
             JOIN files_metadata fm ON fm.file_id = ps.file_id \
             WHERE ps.user_id = ? ORDER BY ps.created_at DESC",
            )
            .bind(id)
            .fetch_all(pool)
            .await?
        }
        None => {
            sqlx::query_as::<_, Row>(
                "SELECT ps.token, u.username, fm.rel_path, fm.is_dir, \
             (ps.password_hash IS NOT NULL) AS password_set, \
             ps.expires_at, ps.download_count, ps.created_at \
             FROM public_shares ps \
             JOIN users u ON u.id = ps.user_id \
             JOIN files_metadata fm ON fm.file_id = ps.file_id \
             ORDER BY ps.created_at DESC",
            )
            .fetch_all(pool)
            .await?
        }
    };
    Ok(rows
        .into_iter()
        .map(
            |(token, owner, path, is_dir, password_set, expires_at, downloads, created_at)| {
                let (expiry_display, expired) = share_expiry_display(expires_at.as_deref());
                ShareListRow {
                    token,
                    owner,
                    path,
                    is_dir,
                    password_set,
                    expiry_display,
                    expired,
                    downloads,
                    created_display: created_at.get(..10).unwrap_or(&created_at).to_string(),
                }
            },
        )
        .collect())
}
