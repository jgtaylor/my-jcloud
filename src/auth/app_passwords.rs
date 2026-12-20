use rand::distr::{Alphanumeric, SampleString};
use rand::rng;
use sqlx::SqlitePool;

use crate::auth::users::now_utc;
use crate::error::AppError;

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

/// Verify a Basic-Auth credential (`username:app_password`) against the
/// `app_passwords` table. Returns the authenticated user row on success.
///
/// `secret` is the session secret, used to match the `lookup_hash` column
/// (migration 0004). Rows created after that migration verify with a single
/// Argon2 check; rows created before it (NULL `lookup_hash`) fall back to
/// the linear scan over the user's device hashes.
pub async fn verify_basic_auth(
    pool: &SqlitePool,
    username: &str,
    password: &str,
    secret: &str,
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

    // Fast path: the lookup digest narrows verification to the single device
    // row whose plaintext matches.
    let digest = lookup_digest(secret, password);
    if let Some(hash) = sqlx::query_scalar::<_, String>(
        "SELECT token_hash FROM app_passwords WHERE user_id = ? AND lookup_hash = ?",
    )
    .bind(&user.id)
    .bind(&digest)
    .fetch_optional(pool)
    .await?
        && verify_app_password(password, &hash)
    {
        return Ok(user);
    }

    // Slow path: rows predating migration 0004 have no lookup digest.
    let hashes: Vec<String> =
        sqlx::query_scalar("SELECT token_hash FROM app_passwords WHERE user_id = ?")
            .bind(&user.id)
            .fetch_all(pool)
            .await?;
    for hash in &hashes {
        if verify_app_password(password, hash) {
            return Ok(user);
        }
    }
    Err(AppError::Unauthorized("invalid credentials".to_string()))
}