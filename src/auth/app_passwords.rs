//! Per-device Nextcloud app passwords: generation, Argon2id hashing,
//! verification and lookup for the Login Flow v2 credential.
use chrono::{Duration, Utc};
use rand::{
    distr::{Alphanumeric, SampleString},
    rng,
};
use sqlx::SqlitePool;

use crate::{auth::users::now_utc, error::AppError};

/// Generate a Nextcloud-style app password: 5 groups of 5 alphanumeric
/// characters (e.g. `AB3DE-4FGHJ-KLMNQ-7RS8T-9UVWX`).
pub fn generate_app_password() -> String {
    (0..5)
        .map(|_| Alphanumeric.sample_string(&mut rng(), 5).to_uppercase())
        .collect::<Vec<_>>()
        .join("-")
}

/// Generate a URL-safe random token of `len` alphanumeric characters
/// (used for Login Flow v2 poll/login tokens).
pub fn random_token(len: usize) -> String {
    Alphanumeric.sample_string(&mut rng(), len)
}

/// Hash an app password with Argon2id (argon2 0.6 PHC string format).
///
/// # Errors
///
/// `AppError::Internal` when Argon2id fails (delegated to
/// [`passwords::hash_password`](crate::auth::passwords::hash_password)).
pub fn hash_app_password(plain: &str) -> Result<String, AppError> {
    crate::auth::passwords::hash_password(plain)
}

/// Verify an app password against its stored Argon2id PHC hash.
pub fn verify_app_password(plain: &str, phc_hash: &str) -> bool {
    crate::auth::passwords::verify_password(plain, phc_hash)
}

/// HMAC-SHA256 (hex) of `plain` keyed with the session secret — stored as
/// `app_passwords.lookup_hash` (migration 0004) so Basic-auth verification
/// argon2-checks exactly one device row instead of scanning every stored
/// hash for the user. See `crate::auth::sessions::lookup_digest`.
pub fn lookup_digest(secret: &str, plain: &str) -> String {
    crate::auth::sessions::lookup_digest(secret, plain)
}

/// Store a newly generated app password for a user.
///
/// The plaintext is returned once for display to the user; only the
/// Argon2id hash (and the lookup digest) are persisted.
pub async fn create_app_password(
    pool: &SqlitePool,
    user_id: &str,
    device_name: &str,
    secret: &str,
) -> Result<(String, String), AppError> {
    let plain = generate_app_password();
    let hash = hash_app_password(&plain)?;
    let lookup_hash = lookup_digest(secret, &plain);
    let id = uuid::Uuid::now_v7().to_string();
    let now = now_utc();

    sqlx::query(
        "INSERT INTO app_passwords (id, user_id, device_name, token_hash, lookup_hash, \
         created_at) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(user_id)
    .bind(device_name)
    .bind(&hash)
    .bind(&lookup_hash)
    .bind(&now)
    .execute(pool)
    .await?;

    Ok((id, plain))
}

/// Rotate a device's app password in place: a fresh token is generated, the
/// stored Argon2id hash and lookup digest are replaced, and the new plaintext
/// is returned once (the old token stops working immediately — clients
/// re-pair through Login Flow v2 or manual re-entry). The device row keeps
/// its id, name, and creation time, so revocation history stays meaningful.
pub async fn rotate_app_password(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
    secret: &str,
) -> Result<String, AppError> {
    let plain = generate_app_password();
    let hash = hash_app_password(&plain)?;
    let lookup_hash = lookup_digest(secret, &plain);
    let rows = sqlx::query(
        "UPDATE app_passwords SET token_hash = ?, lookup_hash = ? \
         WHERE id = ? AND user_id = ?",
    )
    .bind(&hash)
    .bind(&lookup_hash)
    .bind(id)
    .bind(user_id)
    .execute(pool)
    .await?
    .rows_affected();
    if rows == 0 {
        return Err(AppError::NotFound(format!("app password '{id}' not found")));
    }
    // P-1: the old token must stop working at once even though the user's
    // credential may be cached — evict every entry for this user.
    crate::auth::verify_cache::VerifyCache::default_cache().evict_user(user_id);
    Ok(plain)
}

/// Revoke one device's app password: the row is deleted, so its token stops
/// working immediately. Scoped to the user — a forged id from another
/// account 404s.
pub async fn delete_app_password(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
) -> Result<(), AppError> {
    let rows = sqlx::query("DELETE FROM app_passwords WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(user_id)
        .execute(pool)
        .await?
        .rows_affected();
    if rows == 0 {
        return Err(AppError::NotFound(format!("app password '{id}' not found")));
    }
    // P-1: revocation must take effect at once even though the credential
    // may be cached — evict every entry for this user.
    crate::auth::verify_cache::VerifyCache::default_cache().evict_user(user_id);
    Ok(())
}

/// Best-effort `last_used_at` refresh, throttled to at most once per hour so
/// bulk transfers (one WebDAV request per file) never write on every request.
/// Timestamps are `%Y-%m-%dT%H:%M:%SZ` throughout, so the string comparison
/// against the one-hour-ago bound is exact. Failures are swallowed: usage
/// bookkeeping must never break authentication.
async fn touch_last_used(pool: &SqlitePool, id: &str) {
    let hour_ago = (Utc::now() - Duration::hours(1))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    let _ = sqlx::query(
        "UPDATE app_passwords SET last_used_at = ? WHERE id = ? \
         AND (last_used_at IS NULL OR last_used_at < ?)",
    )
    .bind(now_utc())
    .bind(id)
    .bind(&hour_ago)
    .execute(pool)
    .await;
}

/// Verify a Basic-Auth credential (`username:app_password`) against the
/// `app_passwords` table. Returns the authenticated user row on success.
///
/// `secret` is the session secret, used to match the `lookup_hash` column
/// (migration 0004). Rows created after that migration verify with a single
/// Argon2 check; rows created before it (NULL `lookup_hash`) fall back to
/// the linear scan over the user's device hashes.
///
/// A successful verification refreshes the device row's `last_used_at`
/// (throttled), which is what the settings page's "Last Used" column reports.
///
/// # Caching (hardening item P-1)
///
/// Verification runs through the process-wide [`VerifyCache`]: a credential
/// that verified within [`VERIFY_CACHE_TTL`][verify_cache::VERIFY_CACHE_TTL]
/// skips the Argon2 check on subsequent requests — a desktop sync issues one
/// request per file, so this removes the per-file Argon2 cost. The user row
/// is always re-fetched, so suspend/activate, quota, and `used_bytes` changes
/// apply on the next request; only the credential→user verification is
/// cached. Rotation and revocation evict the user's entries eagerly, so
/// those take effect at once; a credential revoked directly in the database
/// keeps working for at most one TTL.
pub async fn verify_basic_auth(
    pool: &SqlitePool,
    username: &str,
    password: &str,
    secret: &str,
) -> Result<crate::auth::users::UserRow, AppError> {
    verify_basic_auth_with_cache(
        pool,
        username,
        password,
        secret,
        crate::auth::verify_cache::VerifyCache::default_cache(),
    )
    .await
}

/// [`verify_basic_auth`] against an explicit cache. The cache is injectable
/// so tests can observe how many Argon2 verifies a burst of requests costs:
/// the P-1 contract is that N requests carrying one credential perform
/// exactly one verify within the TTL.
pub async fn verify_basic_auth_with_cache(
    pool: &SqlitePool,
    username: &str,
    password: &str,
    secret: &str,
    cache: &crate::auth::verify_cache::VerifyCache,
) -> Result<crate::auth::users::UserRow, AppError> {
    let user = crate::auth::users::get_user_by_username(pool, username)
        .await?
        .ok_or_else(|| AppError::Unauthorized("invalid credentials".to_string()))?;

    if !user.is_active() {
        return Err(AppError::Forbidden(format!(
            "user '{}' is not active (status: {})",
            username, user.status
        )));
    }

    let digest = lookup_digest(secret, password);
    if cache.is_verified(&user.id, &digest) {
        // Verified within the TTL: skip the Argon2 check. `last_used_at` is
        // refreshed on cache misses only — the one-hour throttle makes the
        // difference unobservable, and it keeps bulk syncs write-free.
        return Ok(user);
    }

    // Fast path: the lookup digest narrows verification to the single device
    // row whose plaintext matches.
    if let Some((id, hash)) = sqlx::query_as::<_, (String, String)>(
        "SELECT id, token_hash FROM app_passwords WHERE user_id = ? AND lookup_hash = ?",
    )
    .bind(&user.id)
    .bind(&digest)
    .fetch_optional(pool)
    .await?
    {
        cache.note_verify();
        if verify_app_password(password, &hash) {
            cache.mark_verified(&user.id, &digest);
            touch_last_used(pool, &id).await;
            return Ok(user);
        }
    }

    // Slow path: rows predating migration 0004 have no lookup digest.
    let rows: Vec<(String, String)> = sqlx::query_as::<_, (String, String)>(
        "SELECT id, token_hash FROM app_passwords WHERE user_id = ?",
    )
    .bind(&user.id)
    .fetch_all(pool)
    .await?;
    for (id, hash) in &rows {
        cache.note_verify();
        if verify_app_password(password, hash) {
            cache.mark_verified(&user.id, &digest);
            touch_last_used(pool, id).await;
            return Ok(user);
        }
    }
    Err(AppError::Unauthorized("invalid credentials".to_string()))
}
