//! TTL cache of verified Basic-auth credentials (hardening item P-1).
//!
//! Every WebDAV request authenticates with a full Argon2id verify
//! (`app_passwords::verify_basic_auth` → `passwords::verify_password`,
//! ~12.7 ms measured locally at the argon2 0.6 defaults: m=19 MiB, t=2,
//! p=1). A desktop sync issues one request per file, so bulk transfers are
//! Argon2-bound. This cache remembers that a credential
//! (`user_id`, `lookup_digest`) verified successfully within
//! [`VERIFY_CACHE_TTL`], so repeat requests skip the Argon2 verify.
//!
//! # Trade-off
//!
//! A credential revoked *out of band* (direct database edit) keeps working
//! for at most one TTL. Revocations performed through
//! [`rotate_app_password`] / [`delete_app_password`] evict the user's
//! entries eagerly, so those take effect immediately. User status changes
//! (suspend/activate) and deletions are never cached: the user row is
//! re-fetched on every request, so those apply on the next request.
//!
//! # Concurrency
//!
//! A plain [`std::sync::Mutex`] over a small [`HashMap`] is used — the
//! critical sections are map lookups only (the Argon2 verify and the SQL
//! run outside any lock), so contention is negligible next to the ~13 ms
//! verify it elides. No `dashmap` dependency was added.
use std::{
    collections::HashMap,
    sync::{
        Mutex, MutexGuard, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// How long a successful credential verification stays cached. The audit
/// plan specifies 30–60 s; 45 s is the midpoint.
pub const VERIFY_CACHE_TTL: Duration = Duration::from_secs(45);

/// Cap on cached entries. Entries expire lazily (on access and on insert
/// overflow); the sweep only runs when the cap is reached, so a long-running
/// server cannot grow the map without bound.
const MAX_ENTRIES: usize = 4096;

/// A TTL cache of successfully verified Basic-auth credentials.
///
/// Keyed by `(user_id, lookup_digest)`: the lookup digest is the HMAC-SHA256
/// of the plaintext keyed with the session secret (the `app_passwords.
/// lookup_hash` column), so two users or two devices never collide, and the
/// plaintext itself is never stored.
#[derive(Debug, Default)]
pub struct VerifyCache {
    entries: Mutex<HashMap<(String, String), Instant>>,
    verifies: AtomicU64,
}

impl VerifyCache {
    /// Create an empty cache. Prefer [`VerifyCache::default_cache`] for the
    /// process-wide instance; construct one directly only for tests that
    /// need an isolated counter.
    pub fn new() -> Self {
        Self::default()
    }

    /// Process-wide default cache used by
    /// [`verify_basic_auth`](crate::auth::app_passwords::verify_basic_auth)
    /// and by the revoke/rotate eviction paths.
    pub fn default_cache() -> &'static VerifyCache {
        static CACHE: OnceLock<VerifyCache> = OnceLock::new();
        CACHE.get_or_init(VerifyCache::new)
    }

    /// Number of Argon2 verifications actually performed through this cache
    /// (one per cache miss that reaches a verify). Used by the P-1 test to
    /// assert that a second auth within the TTL performs no additional
    /// verify; also meaningful as an observability counter.
    pub fn verify_count(&self) -> u64 {
        self.verifies.load(Ordering::Relaxed)
    }

    /// Record that one Argon2 verification is being performed. Called from
    /// the credential-verification path on every cache miss that reaches a
    /// verify; crate-internal (tests observe via [`verify_count`]).
    pub(crate) fn note_verify(&self) {
        self.verifies.fetch_add(1, Ordering::Relaxed);
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<(String, String), Instant>> {
        // A poisoned map still holds valid data; recover instead of panicking
        // (request path must not .unwrap()).
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether `(user_id, digest)` verified within the TTL. Expired entries
    /// are dropped lazily.
    pub fn is_verified(&self, user_id: &str, digest: &str) -> bool {
        let key = (user_id.to_string(), digest.to_string());
        let mut entries = self.lock();
        match entries.get(&key) {
            Some(&expiry) if expiry > Instant::now() => true,
            Some(_) => {
                entries.remove(&key);
                false
            }
            None => false,
        }
    }

    /// Mark `(user_id, digest)` as verified as of now.
    pub fn mark_verified(&self, user_id: &str, digest: &str) {
        let mut entries = self.lock();
        if entries.len() >= MAX_ENTRIES {
            let now = Instant::now();
            entries.retain(|_, expiry| *expiry > now);
        }
        entries.insert(
            (user_id.to_string(), digest.to_string()),
            Instant::now() + VERIFY_CACHE_TTL,
        );
    }

    /// Evict every cached credential for `user_id` — called eagerly when an
    /// app password is rotated or revoked so those changes take effect
    /// immediately rather than after one TTL.
    pub fn evict_user(&self, user_id: &str) {
        self.lock().retain(|(uid, _), _| uid != user_id);
    }
}
