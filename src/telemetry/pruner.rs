//! Retention pruning for the telemetry tables (`http_access_log`,
//! `auth_events`): an age window plus a hard row cap, so long-running
//! instances cannot grow the analytics tables without bound.

use sqlx::SqlitePool;

/// Outcome of one pruning pass: rows removed from each telemetry table
/// (age-based deletes plus row-cap deletes combined).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PruneReport {
    /// Rows removed from `http_access_log`.
    pub access_rows: u64,
    /// Rows removed from `auth_events`.
    pub auth_rows: u64,
}

/// Enforce retention on both telemetry tables in one pass.
///
/// 1. Deletes rows older than `retention_days` (ISO-8601 `ts` comparison).
/// 2. Enforces a hard cap: keeps only the newest `max_rows` rows per table.
///
/// Returns the total rows removed per table.
pub async fn prune_once(
    pool: &SqlitePool,
    retention_days: u32,
    max_rows: u64,
) -> Result<PruneReport, sqlx::Error> {
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(i64::from(retention_days)))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();

    let access_old = sqlx::query("DELETE FROM http_access_log WHERE ts < ?1")
        .bind(&cutoff)
        .execute(pool)
        .await?
        .rows_affected();
    let auth_old = sqlx::query("DELETE FROM auth_events WHERE ts < ?1")
        .bind(&cutoff)
        .execute(pool)
        .await?
        .rows_affected();

    // Hard row cap: keep only the newest `max_rows` rows per table.
    let access_capped = sqlx::query(
        "DELETE FROM http_access_log WHERE id NOT IN \
         (SELECT id FROM http_access_log ORDER BY id DESC LIMIT ?1)",
    )
    .bind(i64::try_from(max_rows).unwrap_or(i64::MAX))
    .execute(pool)
    .await?
    .rows_affected();
    let auth_capped = sqlx::query(
        "DELETE FROM auth_events WHERE id NOT IN \
         (SELECT id FROM auth_events ORDER BY id DESC LIMIT ?1)",
    )
    .bind(i64::try_from(max_rows).unwrap_or(i64::MAX))
    .execute(pool)
    .await?
    .rows_affected();

    Ok(PruneReport {
        access_rows: access_old + access_capped,
        auth_rows: auth_old + auth_capped,
    })
}

/// Spawn a background task that runs [`prune_once`] every 15 minutes
/// (starting immediately, so a restart also clears stale rows).
#[must_use]
pub fn spawn_pruner(
    pool: SqlitePool,
    retention_days: u32,
    max_rows: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(15 * 60));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            match prune_once(&pool, retention_days, max_rows).await {
                Ok(report) => {
                    let removed = report.access_rows + report.auth_rows;
                    if removed > 0 {
                        tracing::info!(
                            access_rows = report.access_rows,
                            auth_rows = report.auth_rows,
                            "telemetry retention pruned old rows"
                        );
                    }
                }
                Err(err) => tracing::warn!(%err, "telemetry prune failed"),
            }
        }
    })
}
