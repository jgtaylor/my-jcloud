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

    /// Timing measurement for audit item P-1: one Argon2id verify at the
    /// production parameters (argon2 0.6 defaults: m=19 MiB, t=2, p=1 —
    /// measured ≈12.7 ms/verify; the audit's t=3 claim was wrong).
    /// Not part of the default gate; run with
    /// `cargo test --lib auth::passwords -- --ignored --nocapture`.
    #[test]
    #[ignore = "timing measurement for P-1, not a gate test"]
    fn measure_verify_time() {
        const PASSWORD: &str = "measure-target-password-9UVWX";
        let hash = hash_password(PASSWORD).expect("hash");
        eprintln!("phc (encodes m/t/p params): {hash}");
        const N: usize = 20;
        let start = std::time::Instant::now();
        for _ in 0..N {
            assert!(verify_password(PASSWORD, &hash));
        }
        let elapsed = start.elapsed();
        eprintln!(
            "argon2id verify_password: {:?} average over {N} verifies (total {elapsed:?})",
            elapsed / N as u32
        );
    }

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
