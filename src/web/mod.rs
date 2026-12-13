pub mod admin;
pub mod files;
pub mod settings;
pub mod share;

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