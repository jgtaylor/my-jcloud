//! In-memory login throttling (batch-2 security item).
//!
//! `POST /login` counts failed password attempts per (client IP, username)
//! inside a generous window; exhausting the budget locks that key out for a
//! fixed cooldown. A successful login resets the counter. State is
//! process-local and deliberately not persisted: a restart clears lockouts,
//! which is the right trade for a single-node deployment behind one reverse
//! proxy (and keeps the hot path allocation-light).
//!
//! Interaction with the bootstrap path (recorded per the plan's decision
//! protocol): the proxy-mode admin bootstrap rides `authenticate_ui`
//! headers and never reaches `submit`, so header-driven provisioning is
//! unaffected by form throttling. The form bootstrap shares the same
//! (IP, username) budget as normal logins; the 20-failure budget is far
//! above what a first claim needs. The lockout check runs BEFORE credential
//! verification, so a locked key cannot be probed with good passwords
//! either — deliberate, so a stolen-credential spray cannot enumerate.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::Mutex,
    time::{Duration, Instant},
};

/// Failed attempts allowed inside [`WINDOW`] before the key locks out.
pub const MAX_FAILURES: u32 = 20;
/// Window in which failures count; a failure arriving after the window
/// elapsed starts a fresh budget.
pub const WINDOW: Duration = Duration::from_secs(300);
/// Cooldown applied once the budget is exhausted.
pub const LOCKOUT: Duration = Duration::from_secs(900);
/// Prune expired keys once the map grows past this many entries, so a
/// username-spraying attack cannot grow the map without bound.
const PRUNE_THRESHOLD: usize = 4096;

/// Process-local per-(IP, username) failed-attempt budgets; see the module
/// docs for the policy and the bootstrap interaction.
#[derive(Clone, Default)]
pub struct LoginThrottle {
    // Shared across actix worker threads: `HttpServer::new` runs its
    // factory once per worker, so the state lives behind an inner Arc and
    // clones of the struct share one budget map.
    entries: std::sync::Arc<Mutex<HashMap<(IpAddr, String), Entry>>>,
}

#[derive(Clone, Copy)]
struct Entry {
    failures: u32,
    window_start: Instant,
    locked_until: Option<Instant>,
}

impl LoginThrottle {
    /// Remaining lockout for this key, if it is currently locked. An
    /// expired lockout is cleared on sight (the key gets a fresh budget).
    pub fn retry_after(&self, ip: IpAddr, username: &str) -> Option<Duration> {
        let now = Instant::now();
        let mut entries = self.entries.lock().expect("throttle lock");
        let entry = entries.get(&(ip, username.to_string()))?;
        let locked_until = entry.locked_until?;
        if now < locked_until {
            Some(locked_until - now)
        } else {
            // Lockout expired: drop the key so the next attempt starts
            // clean.
            entries.retain(|_, e| match e.locked_until {
                Some(until) => now < until,
                None => now.duration_since(e.window_start) < WINDOW,
            });
            None
        }
    }

    /// Count one failed password attempt; lock the key once the budget is
    /// exhausted.
    pub fn record_failure(&self, ip: IpAddr, username: &str) {
        let now = Instant::now();
        let mut entries = self.entries.lock().expect("throttle lock");
        let entry = entries.entry((ip, username.to_string())).or_insert(Entry {
            failures: 0,
            window_start: now,
            locked_until: None,
        });
        if now.duration_since(entry.window_start) >= WINDOW {
            // Stale window: start a fresh budget.
            entry.failures = 1;
            entry.window_start = now;
            entry.locked_until = None;
        } else {
            entry.failures += 1;
            if entry.failures >= MAX_FAILURES {
                entry.locked_until = Some(now + LOCKOUT);
            }
        }
        if entries.len() > PRUNE_THRESHOLD {
            entries.retain(|_, e| match e.locked_until {
                Some(until) => now < until,
                None => now.duration_since(e.window_start) < WINDOW,
            });
        }
    }

    /// Reset the counter for this key (successful login).
    pub fn record_success(&self, ip: IpAddr, username: &str) {
        self.entries
            .lock()
            .expect("throttle lock")
            .remove(&(ip, username.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lockout_after_budget_and_reset_on_success() {
        let t = LoginThrottle::default();
        let ip = "203.0.113.7".parse().unwrap();
        for _ in 0..MAX_FAILURES {
            assert_eq!(t.retry_after(ip, "u"), None, "within budget");
            t.record_failure(ip, "u");
        }
        assert!(
            t.retry_after(ip, "u").is_some(),
            "locked after exhausting the budget"
        );
        // A different username on the same IP has its own budget.
        assert_eq!(t.retry_after(ip, "other"), None);
        // Success resets the key.
        t.record_success(ip, "u");
        assert_eq!(t.retry_after(ip, "u"), None);
    }

    #[test]
    fn different_ips_do_not_share_budgets() {
        let t = LoginThrottle::default();
        let a = "203.0.113.7".parse().unwrap();
        let b = "203.0.113.8".parse().unwrap();
        for _ in 0..MAX_FAILURES {
            t.record_failure(a, "u");
        }
        assert!(t.retry_after(a, "u").is_some());
        assert_eq!(t.retry_after(b, "u"), None);
    }
}
