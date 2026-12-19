pub mod admin;
pub mod files;
pub mod login;
pub mod settings;
pub mod share;
pub mod trashbin;

use actix_web::{HttpResponse, ResponseError};
use actix_web::HttpRequest;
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
        .insert_header(("Location", format!("/login?redirect={}", url_encode_component(&uri))))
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
    pub user_name: String,
    pub user_display: String,
    pub is_admin: bool,
}

impl PageContext {
    pub fn from_user(user: &UserRow) -> Self {
        Self {
            user_name: user.username.clone(),
            user_display: user.display_name.clone(),
            is_admin: user.role == "admin",
        }
    }
}