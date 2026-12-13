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
    use argon2::PasswordHasher;
    Ok(argon2::Argon2::default()
        .hash_password(plain.as_bytes())
        .map_err(|e| AppError::Internal(format!("argon2 hash failed: {e}")))?
        .to_string())
}

/// Verify an app password against its stored Argon2id PHC hash.
pub fn verify_app_password(plain: &str, phc_hash: &str) -> bool {
    use argon2::PasswordVerifier;
    argon2::Argon2::default()
        .verify_password(plain.as_bytes(), phc_hash)
        .is_ok()
}

/// Store a newly generated app password for a user.
///
/// The plaintext is returned once for display to the user; only the
/// Argon2id hash is persisted.
pub async fn create_app_password(
    pool: &SqlitePool,
    user_id: &str,
    device_name: &str,
) -> Result<(String, String), AppError> {
    let plain = generate_app_password();
    let hash = hash_app_password(&plain)?;
    let id = uuid::Uuid::now_v7().to_string();
    let now = now_utc();

    sqlx::query(
        "INSERT INTO app_passwords (id, user_id, device_name, token_hash, created_at) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(user_id)
    .bind(device_name)
    .bind(&hash)
    .bind(&now)
    .execute(pool)
    .await?;

    Ok((id, plain))
}

/// Verify a Basic-Auth credential (`username:app_password`) against the
/// `app_passwords` table. Returns the authenticated user id on success.
pub async fn verify_basic_auth(
    pool: &SqlitePool,
    username: &str,
    password: &str,
) -> Result<String, AppError> {
    let user = crate::auth::users::get_user_by_username(pool, username)
        .await?
        .ok_or_else(|| AppError::Unauthorized("invalid credentials".to_string()))?;

    if !user.is_active() {
        return Err(AppError::Forbidden(format!(
            "user '{}' is not active (status: {})",
            username, user.status
        )));
    }

    let hashes: Vec<String> = sqlx::query_scalar(
        "SELECT token_hash FROM app_passwords WHERE user_id = ? AND token_hash IS NOT NULL",
    )
    .bind(&user.id)
    .fetch_all(pool)
    .await?;

    // Argon2 verification is intentionally linear over matching rows;
    // typical deployments have only a handful of devices per user.
    for hash in &hashes {
        if verify_app_password(password, hash) {
            return Ok(user.id);
        }
    }
    Err(AppError::Unauthorized("invalid credentials".to_string()))
}