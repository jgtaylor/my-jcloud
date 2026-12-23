//! User password hashing (Argon2id) and verification for local login.
use crate::error::AppError;

/// Hash a password with Argon2id (argon2 0.6, PHC string format).
///
/// Shared by app passwords (Nextcloud clients) and local login passwords
/// (the Authelia-less fallback auth channel).
///
/// # Errors
///
/// `AppError::Internal` when Argon2id fails to produce a hash — the only
/// failure mode is an allocation or parameter problem inside argon2 itself.
pub fn hash_password(plain: &str) -> Result<String, AppError> {
    use argon2::PasswordHasher;
    Ok(argon2::Argon2::default()
        .hash_password(plain.as_bytes())
        .map_err(|e| AppError::Internal(format!("argon2 hash failed: {e}")))?
        .to_string())
}

/// Verify a password against a stored Argon2id PHC hash.
pub fn verify_password(plain: &str, phc_hash: &str) -> bool {
    use argon2::PasswordVerifier;
    argon2::Argon2::default()
        .verify_password(plain.as_bytes(), phc_hash)
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argon2_round_trip() {
        let hash = hash_password("correct horse battery staple").expect("hash");
        assert!(hash.starts_with("$argon2"), "PHC format: {hash}");
        assert!(verify_password("correct horse battery staple", &hash));
        assert!(!verify_password("wrong password", &hash));
        assert!(!verify_password("", &hash));
    }

    #[test]
    fn hashes_are_salted() {
        let a = hash_password("same").expect("hash a");
        let b = hash_password("same").expect("hash b");
        assert_ne!(a, b, "argon2 must salt per-hash");
        assert!(verify_password("same", &a) && verify_password("same", &b));
    }
}
