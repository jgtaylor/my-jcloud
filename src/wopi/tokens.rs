//! HMAC-SHA256-signed, expiring WOPI access tokens (task A5).
//!
//! `/files/wopi/open` mints a token for `(user, file_id, rw)` with a 4-hour
//! expiry; every WOPI callback verifies the token before touching the file.
//! The wire format is `<base64url(payload_json)>.<base64url(hmac)>` with
//! constant-time signature comparison.

use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

/// Claims carried by a WOPI access token.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WopiTokenPayload {
    /// Accessing user's `users.id`.
    pub uid: String,
    /// Target `files_metadata.file_id`.
    pub fid: i64,
    /// Whether the accessing user may write.
    pub rw: bool,
    /// Unix expiry in seconds (exclusive).
    pub exp: u64,
}

fn b64(input: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(input)
}

fn unb64(input: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(input)
        .ok()
}

/// Sign `payload` with `secret`, returning `<b64>.<b64sig>`.
#[must_use]
pub fn sign(secret: &str, payload: &WopiTokenPayload) -> String {
    let body = b64(&serde_json::to_vec(payload).expect("serialise wopi token payload"));
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(body.as_bytes());
    format!("{body}.{}", b64(&mac.finalize().into_bytes()))
}

/// Verify a token against `secret` at unix time `now`; `None` when the
/// signature is wrong, the encoding is malformed, or the token expired.
#[must_use]
pub fn verify(secret: &str, token: &str, now: u64) -> Option<WopiTokenPayload> {
    let (body, sig) = token.split_once('.')?;
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(body.as_bytes());
    let expected = mac.finalize().into_bytes();
    let given = unb64(sig)?;
    if !constant_time_eq(&given, expected.as_slice()) {
        return None;
    }
    let payload: WopiTokenPayload = serde_json::from_slice(&unb64(body)?).ok()?;
    if payload.exp <= now {
        return None;
    }
    Some(payload)
}

/// Constant-time slice equality (length included) — avoids leaking the
/// signature byte-by-byte through early-exit comparison.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(exp: u64) -> WopiTokenPayload {
        WopiTokenPayload {
            uid: "user-1".to_string(),
            fid: 42,
            rw: true,
            exp,
        }
    }

    #[test]
    fn roundtrip_verifies() {
        let token = sign("secret", &payload(1_000));
        assert_eq!(verify("secret", &token, 999), Some(payload(1_000)));
    }

    #[test]
    fn wrong_secret_rejected() {
        let token = sign("secret", &payload(1_000));
        assert_eq!(verify("other", &token, 999), None);
    }

    #[test]
    fn tampered_payload_rejected() {
        let token = sign("secret", &payload(1_000));
        let (body, sig) = token.split_once('.').expect("dot");
        // Forge a payload claiming a different file, keep the old signature.
        let forged = WopiTokenPayload {
            uid: "user-1".to_string(),
            fid: 43,
            rw: true,
            exp: 1_000,
        };
        let forged_token = format!(
            "{}.{sig}",
            b64(&serde_json::to_vec(&forged).expect("serialise"))
        );
        assert_eq!(verify("secret", &forged_token, 999), None);
        let _ = body;
    }

    #[test]
    fn expired_rejected() {
        let token = sign("secret", &payload(1_000));
        assert_eq!(verify("secret", &token, 1_000), None);
        assert_eq!(verify("secret", &token, 1_001), None);
    }

    #[test]
    fn malformed_rejected() {
        assert_eq!(verify("secret", "", 0), None);
        assert_eq!(verify("secret", "no-dot", 0), None);
        assert_eq!(verify("secret", "!!!.###", 0), None);
    }
}
