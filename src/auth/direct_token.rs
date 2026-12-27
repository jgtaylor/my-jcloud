//! Signed, stateless tokens for `dav/api/v1/direct` download URLs.
//!
//! The iOS video player (VLC) fetches the URL the `direct` endpoint
//! returns with NO Authorization header, so the bare WebDAV URL 401s
//! (V5 on-device, 2026-12-27: five 401s per clip — "videos do not
//! play"). `direct` therefore appends `?nc-token=<payload>.<signature>`
//! — the same shape as the session cookie — and the files-tree dispatch
//! accepts it in place of Basic auth. Stateless by design: no token row
//! to expire, just an HMAC keyed with `auth.session_secret`, bound to
//! one `(user, file)` pair and to a two-hour expiry window.

use base64::Engine;
// hmac 0.13 moved `new_from_slice` onto the `KeyInit` trait.
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

/// Playback tokens outlive one viewing session but are not standing
/// credentials: two hours covers a full-length clip plus the player's
/// retries (VLC re-requests on seek failures) without outliving the app
/// session that started the playback.
pub const DIRECT_TTL_SECS: i64 = 2 * 3600;

fn sign(message: &str, secret: &str) -> String {
    let mut mac =
        <Hmac<Sha256>>::new_from_slice(secret.as_bytes()).expect("hmac accepts any key length");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Issue the token for `(user_id, file_id)`; valid until
/// `now_epoch + DIRECT_TTL_SECS`. The payload is `user_id|file_id|expiry`,
/// base64url'd and HMAC-signed exactly like the session cookie.
pub fn issue(secret: &str, user_id: &str, file_id: i64, now_epoch: i64) -> String {
    let expiry = now_epoch + DIRECT_TTL_SECS;
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(format!("{user_id}|{file_id}|{expiry}"));
    let signature = sign(&payload, secret);
    format!("{payload}.{signature}")
}

/// Extract `(user_id, file_id)` from a token when the signature checks out
/// and the expiry has not passed. `None` on tampering, expiry, or any
/// malformed shape — callers map that to the same 401 the unauthenticated
/// request would have gotten.
pub fn verify(secret: &str, token: &str, now_epoch: i64) -> Option<(String, i64)> {
    let (payload, signature) = token.split_once('.')?;
    let expected = sign(payload, secret);
    if signature.len() != expected.len() {
        return None;
    }
    // Constant-time-ish comparison: both sides are fixed-width hex.
    if expected
        .chars()
        .zip(signature.chars())
        .fold(0u8, |acc, (a, b)| acc | (a as u8 ^ b as u8))
        != 0
    {
        return None;
    }
    let payload_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    let payload = String::from_utf8(payload_bytes).ok()?;
    // The payload is `user_id|file_id|expiry`; user ids may themselves
    // contain '|', so parse from the right.
    let (head, expiry_s) = payload.rsplit_once('|')?;
    let (user_id, file_id_s) = head.rsplit_once('|')?;
    let expiry: i64 = expiry_s.parse().ok()?;
    let file_id: i64 = file_id_s.parse().ok()?;
    if user_id.is_empty() || expiry <= now_epoch {
        return None;
    }
    Some((user_id.to_string(), file_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_verify_round_trip() {
        let secret = "s3cret-s3cret";
        let now = 1_700_000_000;
        let token = issue(secret, "user-1", 42, now);
        assert_eq!(
            verify(secret, &token, now),
            Some(("user-1".to_string(), 42))
        );
    }

    #[test]
    fn verify_rejects_wrong_secret_and_tampering() {
        let secret = "s3cret-s3cret";
        let now = 1_700_000_000;
        let token = issue(secret, "user-1", 42, now);
        assert!(verify("other-secret", &token, now).is_none());
        // Tamper with the signature.
        let (payload, sig) = token.split_once('.').unwrap();
        let mut sig = sig.as_bytes().to_vec();
        let last = sig.last_mut().unwrap();
        *last = if *last == b'a' { b'b' } else { b'a' };
        let tampered = format!("{payload}.{}", String::from_utf8_lossy(&sig));
        assert!(verify(secret, &tampered, now).is_none());
        // Garbage.
        assert!(verify(secret, "not-a-token", now).is_none());
        assert!(verify(secret, "", now).is_none());
    }

    #[test]
    fn verify_enforces_expiry() {
        let secret = "s3cret-s3cret";
        let now = 1_700_000_000;
        let token = issue(secret, "user-1", 42, now);
        // Valid inside the TTL window...
        assert!(verify(secret, &token, now + DIRECT_TTL_SECS - 1).is_some());
        // ...expired after it.
        assert!(verify(secret, &token, now + DIRECT_TTL_SECS + 1).is_none());
    }

    #[test]
    fn user_ids_may_contain_pipes() {
        let secret = "s3cret-s3cret";
        let now = 1_700_000_000;
        let token = issue(secret, "weird|user|id", 7, now);
        assert_eq!(
            verify(secret, &token, now),
            Some(("weird|user|id".to_string(), 7))
        );
    }
}
