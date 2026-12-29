//! Browser session cookies for the local-login fallback auth channel.
//!
//! The session is a signed cookie — no server-side state, no per-request DB
//! writes beyond the user lookup itself. The cookie value is
//! `base64url("<user_id>|<expiry_epoch>") + "." + hex(hmac-sha256(payload))`
//! keyed with `auth.session_secret` (auto-generated and persisted to
//! `<data_dir>/db/session_secret` when not configured).

use base64::Engine;
// hmac 0.13 moved `new_from_slice` onto the `KeyInit` trait.
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::{config::AppConfig, error::AppError};

/// Name of the session cookie.
pub const COOKIE_NAME: &str = "jcloud_session";

/// Session lifetime: 24 hours (re-issued on every successful login).
pub const SESSION_TTL_SECS: i64 = 24 * 3600;

/// Path (relative to `server.data_dir`) of the persisted session secret.
const SECRET_FILE: &str = "db/session_secret";

/// Ensure `auth.session_secret` is populated.
///
/// Uses the configured value when present; otherwise reads the persisted
/// secret file, or generates a fresh 256-bit one and writes it (mode 0600).
/// Called once at startup (and in tests) before the config is shared.
///
/// # Errors
///
/// `AppError::Io` when the secret file's parent directory cannot be created
/// or the secret file cannot be written. Reading an existing secret file is
/// best-effort and never fails the call.
pub fn ensure_secret(config: &mut AppConfig) -> Result<(), AppError> {
    if !config.auth.session_secret.trim().is_empty() {
        return Ok(());
    }

    let path = config.server.data_dir.join(SECRET_FILE);
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let trimmed = existing.trim().to_string();
        if !trimmed.is_empty() {
            config.auth.session_secret = trimmed;
            return Ok(());
        }
    }

    let secret = app_passwords_random(64);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_secret_file(&path, &secret)?;
    config.auth.session_secret = secret;
    tracing::info!("generated session secret at {}", path.display());
    Ok(())
}

#[cfg(unix)]
/// Write the session secret to `path` with mode 0600 so only the server's
/// owner can read it; the secret authenticates every session cookie.
pub(crate) fn write_secret_file(path: &std::path::Path, secret: &str) -> Result<(), AppError> {
    use std::{io::Write, os::unix::fs::PermissionsExt};
    let mut file = std::fs::File::create(path)?;
    file.write_all(secret.as_bytes())?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
/// Write the session secret to `path`; Windows has no per-file permission
/// model here, so the secret is written with default permissions.
pub(crate) fn write_secret_file(path: &std::path::Path, secret: &str) -> Result<(), AppError> {
    std::fs::write(path, secret)?;
    Ok(())
}

fn app_passwords_random(len: usize) -> String {
    use rand::distr::{Alphanumeric, SampleString};
    Alphanumeric.sample_string(&mut rand::rng(), len)
}

/// Build the `Set-Cookie` value for a freshly issued session.
pub fn set_cookie_value(user_id: &str, secret: &str, secure: bool) -> String {
    let now = chrono::Utc::now().timestamp();
    let expiry = now + SESSION_TTL_SECS;
    let payload = format!("{user_id}|{now}|{expiry}");
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload);
    let signature = sign(&encoded, secret);
    let mut value = format!(
        "{}={}.{}; Path=/; HttpOnly; SameSite=Lax; Max-Age={SESSION_TTL_SECS}",
        COOKIE_NAME, encoded, signature
    );
    if secure {
        value.push_str("; Secure");
    }
    value
}

/// Build a `Set-Cookie` header value that expires the session now.
pub fn clear_cookie_value() -> String {
    format!("{COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")
}

fn sign(message: &str, secret: &str) -> String {
    let mut mac =
        <Hmac<Sha256>>::new_from_slice(secret.as_bytes()).expect("hmac accepts any key length");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// HMAC-SHA256 (hex) of `plain` keyed with the session secret. Stored as
/// `app_passwords.lookup_hash` (migration 0004) so Basic-auth verification
/// argon2-checks exactly one device row instead of scanning every stored
/// hash for the user.
pub fn lookup_digest(secret: &str, plain: &str) -> String {
    let mut mac =
        <Hmac<Sha256>>::new_from_slice(secret.as_bytes()).expect("hmac accepts any key length");
    mac.update(plain.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Extract `(user_id, issued_epoch)` from a session cookie, if present and
/// valid (correct signature and not expired).
pub fn cookie_claims(cookie_header: &str, secret: &str) -> Option<(String, i64)> {
    for pair in cookie_header.split(';') {
        let pair = pair.trim();
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        if name != COOKIE_NAME {
            continue;
        }
        // Splitting on '.' is infallible here; `?` unwraps the Option like
        // the previous let-else did (the function returns Option).
        let (encoded, signature) = value.split_once('.')?;
        let expected = sign(encoded, secret);
        if signature.len() != expected.len() {
            return None;
        }
        // Constant-time-ish comparison: both are fixed-width hex strings.
        if expected
            .chars()
            .zip(signature.chars())
            .fold(0u8, |acc, (a, b)| acc | (a as u8 ^ b as u8))
            != 0
        {
            return None;
        }
        let Ok(payload_bytes) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded)
        else {
            return None;
        };
        let payload = String::from_utf8_lossy(&payload_bytes).into_owned();
        let mut parts = payload.split('|');
        let user_id = parts.next()?;
        let issued: i64 = parts.next()?.parse().ok()?;
        let expiry: i64 = parts.next()?.parse().ok()?;
        if user_id.is_empty() || expiry <= chrono::Utc::now().timestamp() {
            return None;
        }
        return Some((user_id.to_string(), issued));
    }
    None
}

/// Invalidate every session of a user issued at or before `epoch` (used by
/// logout and password changes). Idempotent; at most one row per user.
pub async fn revoke_sessions_before(
    pool: &sqlx::SqlitePool,
    user_id: &str,
    epoch: i64,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO session_revocations (user_id, revoked_epoch) VALUES (?, ?) \
         ON CONFLICT(user_id) DO UPDATE SET \
         revoked_epoch = MAX(revoked_epoch, excluded.revoked_epoch)",
    )
    .bind(user_id)
    .bind(epoch)
    .execute(pool)
    .await?;
    Ok(())
}

/// Whether the user's sessions were revoked at or after `issued_epoch`.
///
/// `user_from_request` folds this check into its single JOIN query; the
/// standalone helper remains for the unit test below.
#[cfg(test)]
async fn revoked_at_or_after(
    pool: &sqlx::SqlitePool,
    user_id: &str,
    issued_epoch: i64,
) -> Result<bool, AppError> {
    let revoked: Option<i64> =
        sqlx::query_scalar("SELECT revoked_epoch FROM session_revocations WHERE user_id = ?")
            .bind(user_id)
            .fetch_optional(pool)
            .await?;
    Ok(revoked.is_some_and(|r| r >= issued_epoch))
}

/// Row shape for the combined session lookup: the user columns plus the
/// revocation watermark (NULL when the user has no revocation row).
#[derive(sqlx::FromRow)]
struct SessionUserRow {
    id: String,
    username: String,
    email: String,
    display_name: String,
    language: Option<String>,
    timezone: Option<String>,
    additional_mail: Option<String>,
    role: String,
    status: String,
    quota_bytes: i64,
    used_bytes: i64,
    created_at: String,
    updated_at: String,
    revoked_epoch: Option<i64>,
}

/// Resolve the signed-in user from the request's cookies, if any.
///
/// Returns `None` for a missing/invalid/expired cookie, a user revoked by a
/// later logout, or an unknown/inactive user (the caller then falls through
/// to the next auth channel).
pub async fn user_from_request(
    headers: &actix_web::http::header::HeaderMap,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
) -> Result<Option<crate::auth::users::UserRow>, AppError> {
    let Some(cookie_value) = headers
        .get("Cookie")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let secret = config.auth.session_secret.trim();
    if secret.is_empty() {
        return Ok(None);
    }
    let Some((user_id, issued)) = cookie_claims(cookie_value, secret) else {
        return Ok(None);
    };
    // One query: the user row plus the revocation watermark. Separate
    // lookups used to cost every cookie-authenticated UI request a second
    // round trip (and the UI fires one request per thumbnail/tree poll).
    let row: Option<SessionUserRow> = sqlx::query_as(
        "SELECT u.id, u.username, u.email, u.display_name, u.language, u.timezone, \
         u.additional_mail, u.role, u.status, u.quota_bytes, u.used_bytes, \
         u.created_at, u.updated_at, r.revoked_epoch \
         FROM users u LEFT JOIN session_revocations r ON r.user_id = u.id \
         WHERE u.id = ?",
    )
    .bind(&user_id)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    if row.revoked_epoch.is_some_and(|r| r >= issued) {
        return Ok(None);
    }
    let user = crate::auth::users::UserRow {
        id: row.id,
        username: row.username,
        email: row.email,
        display_name: row.display_name,
        language: row.language,
        timezone: row.timezone,
        additional_mail: row.additional_mail,
        role: row.role,
        status: row.status,
        quota_bytes: row.quota_bytes,
        used_bytes: row.used_bytes,
        created_at: row.created_at,
        updated_at: row.updated_at,
    };
    Ok(if user.is_active() { Some(user) } else { None })
}

/// Whether this deployment should mark session cookies `Secure`
/// (external URL is HTTPS).
pub fn cookies_should_be_secure(config: &AppConfig) -> bool {
    config.server.external_url.starts_with("https://")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_round_trip() {
        let secret = "0123456789abcdef0123456789abcdef";
        let value = set_cookie_value("user-123", secret, false);
        assert!(value.starts_with("jcloud_session="));
        assert!(value.contains("HttpOnly"));
        assert!(value.contains("SameSite=Lax"));

        // Extract just the cookie pair from the full header value.
        let pair = value.split(';').next().unwrap();
        assert_eq!(
            cookie_claims(pair, secret).map(|(id, _)| id).as_deref(),
            Some("user-123")
        );
    }

    #[test]
    fn cookie_rejects_tampering() {
        let secret = "deadbeefdeadbeef";
        let value = set_cookie_value("user-1", secret, false);
        let pair = value.split(';').next().unwrap();
        let (encoded, signature) = pair.split_once('.').unwrap();

        // Wrong secret -> rejected.
        assert!(cookie_claims(pair, "wrong-secret-wrong-secret").is_none());

        // Tampered signature -> rejected.
        let mut sig_bytes: Vec<u8> = signature.as_bytes().to_vec();
        let last = sig_bytes.last_mut().unwrap();
        *last = if *last == b'a' { b'b' } else { b'a' };
        let tampered = format!("{encoded}.{}", String::from_utf8_lossy(&sig_bytes));
        assert!(cookie_claims(&tampered, secret).is_none());

        // Tampered payload with the old signature -> rejected.
        let mut payload: Vec<u8> = encoded.as_bytes().to_vec();
        let first = payload.first_mut().unwrap();
        *first = if *first == b'A' { b'B' } else { b'A' };
        let tampered = format!("{}.{}", String::from_utf8_lossy(&payload), signature);
        assert!(cookie_claims(&tampered, secret).is_none());
    }

    #[test]
    fn cookie_expiry_is_enforced() {
        let secret = "cafe1234cafe1234";
        let now = chrono::Utc::now().timestamp();
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!(
            "user-9|{}|{}",
            now - 10,
            now + SESSION_TTL_SECS
        ));
        let sig = sign(&payload, secret);
        assert!(cookie_claims(&format!("jcloud_session={payload}.{sig}"), secret).is_some());

        // Expired payload.
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!(
            "user-9|{}|{}",
            now - 120,
            now - 60
        ));
        let sig = sign(&payload, secret);
        assert!(cookie_claims(&format!("jcloud_session={payload}.{sig}"), secret).is_none());
    }

    #[test]
    fn unrelated_cookies_are_ignored() {
        let secret = "aabbccdd";
        let value = set_cookie_value("user-5", secret, false);
        let pair = value.split(';').next().unwrap();
        assert!(cookie_claims(&format!("other=1; {pair}"), secret).is_some());
        assert!(cookie_claims("other=1", secret).is_none());
    }

    #[actix_web::test]
    async fn revoke_blocks_older_tokens() {
        let pool = sqlx::sqlite::SqlitePool::connect("sqlite::memory:")
            .await
            .expect("in-memory pool");
        sqlx::query(
            "CREATE TABLE session_revocations (
                user_id TEXT PRIMARY KEY,
                revoked_epoch INTEGER NOT NULL
            )",
        )
        .execute(&pool)
        .await
        .expect("create table");

        let issued = chrono::Utc::now().timestamp();
        // A token issued before the revocation watermark is blocked...
        revoke_sessions_before(&pool, "user-7", issued + 5)
            .await
            .expect("revoke");
        assert!(revoked_at_or_after(&pool, "user-7", issued).await.unwrap());
        // ...and a later one is not.
        assert!(
            !revoked_at_or_after(&pool, "user-7", issued + 10)
                .await
                .unwrap()
        );
        // Unknown users are never revoked.
        assert!(!revoked_at_or_after(&pool, "user-8", issued).await.unwrap());
    }

    #[test]
    fn ensure_secret_persists() {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::create_dir_all(dir.path().join("db")).expect("db dir");
        let mut config = AppConfig::default();
        config.server.data_dir = dir.path().to_path_buf();
        ensure_secret(&mut config).expect("generate");
        let first = config.auth.session_secret.clone();
        assert_eq!(first.len(), 64);

        // Second run reads the persisted secret.
        let mut config2 = AppConfig::default();
        config2.server.data_dir = dir.path().to_path_buf();
        ensure_secret(&mut config2).expect("reload");
        assert_eq!(config2.auth.session_secret, first);
    }
}
