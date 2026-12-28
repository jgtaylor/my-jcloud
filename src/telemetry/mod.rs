//! Non-blocking telemetry ingestion for the admin analytics surface.
//!
//! Request-path code enqueues [`TelemetryMsg`] events through a bounded
//! channel ([`TelemetryHandle`], capacity [`CHANNEL_CAPACITY`]) using
//! `try_send`, so a scanner flood can never slow or fail the request path.
//! A background writer ([`spawn_writer`]) persists events in batches of up
//! to [`BATCH_SIZE`] rows or every [`FLUSH_INTERVAL`], whichever comes
//! first, inside a single SQLite transaction per batch. Traffic and attack
//! classification lives in [`classifier`]; external proxy-log reading in
//! [`external_logs`]; retention pruning (age window + hard row cap) in
//! [`pruner`].

pub mod classifier;
pub mod external_logs;
/// Non-blocking request middleware recording classified access events.
pub mod middleware;
pub mod pruner;

use sqlx::SqlitePool;
use tokio::sync::mpsc;

/// Maximum number of telemetry events buffered before `try_send` starts
/// dropping (bounded channel capacity).
pub const CHANNEL_CAPACITY: usize = 4096;

/// Maximum number of events persisted per writer batch.
pub const BATCH_SIZE: usize = 200;

/// Interval between writer flushes when the batch has not reached
/// [`BATCH_SIZE`] yet.
pub const FLUSH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

/// One queued telemetry event destined for the SQLite telemetry tables.
#[derive(Debug, Clone)]
pub enum TelemetryMsg {
    /// An HTTP access-log row (`http_access_log`).
    Access(AccessEvent),
    /// An authentication event row (`auth_events`).
    Auth(AuthEvent),
}

/// An HTTP access-log row, mirroring `http_access_log` (migration 0011).
#[derive(Debug, Clone)]
pub struct AccessEvent {
    /// ISO-8601 UTC timestamp (`%Y-%m-%dT%H:%M:%SZ`).
    pub ts: String,
    /// Client IP (leftmost `X-Forwarded-For` entry when behind a proxy).
    pub ip: String,
    /// HTTP method.
    pub method: String,
    /// Request path with the query string stripped.
    pub path: String,
    /// Response status code.
    pub status: u16,
    /// Server-side latency in milliseconds.
    pub latency_ms: i64,
    /// Response body size in bytes (0 when unknown).
    pub bytes_sent: i64,
    /// User-Agent header (empty when absent).
    pub user_agent: String,
    /// Authenticated user name, when known.
    pub username: Option<String>,
    /// Traffic class from the classifier (e.g. `web_ui`, `scanner_attack`).
    pub traffic_class: String,
    /// Attack tag from the classifier, when the request was tagged.
    pub attack_tag: Option<String>,
}

/// An authentication event row, mirroring `auth_events` (migration 0011).
#[derive(Debug, Clone)]
pub struct AuthEvent {
    /// ISO-8601 UTC timestamp (`%Y-%m-%dT%H:%M:%SZ`).
    pub ts: String,
    /// Client IP.
    pub ip: String,
    /// Attempted/actual user name (empty when unknown).
    pub username: String,
    /// Auth channel (`web_login`, `webdav_basic`, `login_flow_v2`,
    /// `proxy_header`, `share_unlock`).
    pub channel: String,
    /// Outcome (`success`, `failure`, `rate_limited`).
    pub outcome: String,
    /// Free-form detail text (never secrets).
    pub detail: String,
    /// User-Agent header (empty when absent).
    pub user_agent: String,
}

/// Non-blocking handle used by request handlers and middleware to enqueue
/// telemetry events. Cloning is cheap (the underlying `mpsc::Sender` is
/// cloneable), so each subsystem can hold its own copy; the writer exits
/// once every clone has been dropped.
#[derive(Debug, Clone)]
pub struct TelemetryHandle {
    tx: mpsc::Sender<TelemetryMsg>,
}

impl TelemetryHandle {
    /// Build a handle plus the receiver side that [`spawn_writer`] consumes.
    #[must_use]
    pub fn channel() -> (Self, mpsc::Receiver<TelemetryMsg>) {
        let (tx, rx) = mpsc::channel(CHANNEL_CAPACITY);
        (Self { tx }, rx)
    }

    /// Enqueue an event without blocking. Returns `false` when the bounded
    /// channel is full — the event is dropped, because telemetry must never
    /// slow or fail the request path.
    pub fn try_send(&self, msg: TelemetryMsg) -> bool {
        self.tx.try_send(msg).is_ok()
    }

    /// Convenience: enqueue an HTTP access-log event.
    pub fn record_access(&self, event: AccessEvent) -> bool {
        self.try_send(TelemetryMsg::Access(event))
    }

    /// Convenience: enqueue an authentication event.
    pub fn record_auth(&self, event: AuthEvent) -> bool {
        self.try_send(TelemetryMsg::Auth(event))
    }

    /// Convenience: enqueue an authentication event stamped with the current
    /// UTC time. Same drop-on-full semantics as [`TelemetryHandle::record_auth`].
    pub fn record_auth_now(
        &self,
        ip: &str,
        username: &str,
        channel: &str,
        outcome: &str,
        detail: &str,
        user_agent: &str,
    ) -> bool {
        self.record_auth(AuthEvent {
            ts: crate::auth::users::now_utc(),
            ip: ip.to_string(),
            username: username.to_string(),
            channel: channel.to_string(),
            outcome: outcome.to_string(),
            detail: detail.to_string(),
            user_agent: user_agent.to_string(),
        })
    }
}

/// Best-effort client address for auth-event rows, following the same trust
/// model as the access-log middleware: the leftmost `X-Forwarded-For` entry
/// when `proxy_mode` is on (Caddy + Authelia inject it), else the TCP peer,
/// else `"unknown"`.
#[must_use]
pub fn client_ip(req: &actix_web::HttpRequest, proxy_mode: bool) -> String {
    if proxy_mode
        && let Some(value) = req
            .headers()
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .map(str::trim)
            .filter(|value| !value.is_empty())
    {
        return value.to_string();
    }
    req.peer_addr()
        .map(|addr| addr.ip().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// User-Agent header for auth-event rows, truncated to the middleware's
/// [`middleware::MAX_USER_AGENT`] cap (empty when absent).
#[must_use]
pub fn user_agent(req: &actix_web::HttpRequest) -> String {
    req.headers()
        .get("user-agent")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(middleware::MAX_USER_AGENT)
        .collect()
}

const INSERT_ACCESS: &str = "INSERT INTO http_access_log \
     (ts, ip, method, path, status, latency_ms, bytes_sent, user_agent, \
      username, traffic_class, attack_tag) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)";

const INSERT_AUTH: &str = "INSERT INTO auth_events \
     (ts, ip, username, channel, outcome, detail, user_agent) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";

/// Spawn the background batch writer. The task persists queued events in
/// batches of up to [`BATCH_SIZE`] rows or every [`FLUSH_INTERVAL`], inside
/// a single SQLite transaction per batch, and exits once every
/// [`TelemetryHandle`] clone has been dropped (after a final flush).
#[must_use]
pub fn spawn_writer(
    pool: SqlitePool,
    mut rx: mpsc::Receiver<TelemetryMsg>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut batch: Vec<TelemetryMsg> = Vec::with_capacity(BATCH_SIZE);
        let mut ticker = tokio::time::interval(FLUSH_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                msg = rx.recv() => match msg {
                    Some(m) => {
                        batch.push(m);
                        if batch.len() >= BATCH_SIZE {
                            flush_batch(&pool, &mut batch).await;
                        }
                    }
                    // Every sender dropped: `recv` yields buffered messages
                    // before `None`, so the batch already holds the remainder.
                    None => break,
                },
                _ = ticker.tick() => {
                    if !batch.is_empty() {
                        flush_batch(&pool, &mut batch).await;
                    }
                }
            }
        }
        flush_batch(&pool, &mut batch).await;
    })
}

/// Persist one batch inside a single SQLite transaction. Individual row
/// failures are logged and skipped; the remaining rows still commit.
async fn flush_batch(pool: &SqlitePool, batch: &mut Vec<TelemetryMsg>) {
    if batch.is_empty() {
        return;
    }
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(err) => {
            tracing::warn!(%err, "telemetry: could not begin write transaction; dropping batch");
            batch.clear();
            return;
        }
    };
    for msg in batch.drain(..) {
        let result = match msg {
            TelemetryMsg::Access(a) => {
                sqlx::query(INSERT_ACCESS)
                    .bind(&a.ts)
                    .bind(&a.ip)
                    .bind(&a.method)
                    .bind(&a.path)
                    .bind(i32::from(a.status))
                    .bind(a.latency_ms)
                    .bind(a.bytes_sent)
                    .bind(&a.user_agent)
                    .bind(a.username.as_deref())
                    .bind(&a.traffic_class)
                    .bind(a.attack_tag.as_deref())
                    .execute(&mut *tx)
                    .await
            }
            TelemetryMsg::Auth(a) => {
                sqlx::query(INSERT_AUTH)
                    .bind(&a.ts)
                    .bind(&a.ip)
                    .bind(&a.username)
                    .bind(&a.channel)
                    .bind(&a.outcome)
                    .bind(&a.detail)
                    .bind(&a.user_agent)
                    .execute(&mut *tx)
                    .await
            }
        };
        if let Err(err) = result {
            tracing::warn!(%err, "telemetry: row insert failed; skipping row");
        }
    }
    if let Err(err) = tx.commit().await {
        tracing::warn!(%err, "telemetry: transaction commit failed");
    }
}
