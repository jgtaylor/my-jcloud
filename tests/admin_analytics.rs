//! Integration tests for the Agent B admin/analytics track
//! (`docs/planning/WEBUI-OVERHAUL-2026-12-27-PLAN.md`, tasks B1-B7).
//!
//! Self-contained harness (cloned from `tests/web_ui.rs`) so this branch
//! compiles and passes `cargo test --workspace` independently, before
//! Phase 2 wires the new modules/routes into `src/main.rs`.

use std::time::Duration;

use my_jcloud::{db, telemetry};
use tempfile::{Builder, TempDir};

fn temp_data_dir(name: &str) -> TempDir {
    Builder::new()
        .prefix(&format!("my-jcloud-admin-{name}-"))
        .tempdir()
        .expect("create temp data dir")
}

/// B1: the batched writer must persist both access and auth events without
/// any manual flush (the 500 ms timer alone), and field values must
/// round-trip intact. Dropping every handle must let the writer drain and
/// exit cleanly.
#[actix_web::test]
async fn telemetry_writer_flushes_access_and_auth_events() {
    let dir = temp_data_dir("telemetry-writer");
    let pool = db::init_pool(dir.path()).await.expect("init pool");

    let (handle, rx) = telemetry::TelemetryHandle::channel();
    let writer = telemetry::spawn_writer(pool.clone(), rx);

    let ok_access = handle.try_send(telemetry::TelemetryMsg::Access(telemetry::AccessEvent {
        ts: "2026-12-27T19:00:00Z".to_string(),
        ip: "10.0.0.5".to_string(),
        method: "GET".to_string(),
        path: "/files".to_string(),
        status: 200,
        latency_ms: 3,
        bytes_sent: 0,
        user_agent: "test-agent".to_string(),
        username: Some("alice".to_string()),
        traffic_class: "web_ui".to_string(),
        attack_tag: None,
    }));
    assert!(ok_access, "bounded channel must accept the event");
    let ok_auth = handle.try_send(telemetry::TelemetryMsg::Auth(telemetry::AuthEvent {
        ts: "2026-12-27T19:00:01Z".to_string(),
        ip: "10.0.0.5".to_string(),
        username: "alice".to_string(),
        channel: "web_login".to_string(),
        outcome: "success".to_string(),
        detail: String::new(),
        user_agent: "test-agent".to_string(),
    }));
    assert!(ok_auth, "bounded channel must accept the event");

    // The 500 ms flush tick must persist both rows on its own.
    tokio::time::sleep(Duration::from_millis(900)).await;

    let access_rows: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM http_access_log")
        .fetch_one(&pool)
        .await
        .expect("count access rows");
    assert_eq!(
        access_rows.0, 1,
        "access event must be persisted by the timer flush"
    );
    let auth_rows: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM auth_events")
        .fetch_one(&pool)
        .await
        .expect("count auth rows");
    assert_eq!(
        auth_rows.0, 1,
        "auth event must be persisted by the timer flush"
    );

    let row: (String, String, i32, Option<String>, String, Option<String>) = sqlx::query_as(
        "SELECT ip, path, status, username, traffic_class, attack_tag FROM http_access_log",
    )
    .fetch_one(&pool)
    .await
    .expect("fetch access row");
    assert_eq!(row.0, "10.0.0.5");
    assert_eq!(row.1, "/files");
    assert_eq!(row.2, 200);
    assert_eq!(row.3.as_deref(), Some("alice"));
    assert_eq!(row.4, "web_ui");
    assert_eq!(row.5, None);

    // Dropping the handle closes the channel: the writer must drain and exit.
    drop(handle);
    tokio::time::timeout(Duration::from_secs(5), writer)
        .await
        .expect("writer must exit after all senders drop")
        .expect("writer task must not panic");
}

/// B1: retention pruning enforces both the age window and the hard row cap,
/// on both telemetry tables, newest rows first.
#[actix_web::test]
async fn pruner_enforces_retention_days_and_max_rows() {
    let dir = temp_data_dir("pruner");
    let pool = db::init_pool(dir.path()).await.expect("init pool");

    let now = chrono::Utc::now();
    let ts = |days_ago: i64, hours_ago: i64| {
        (now - chrono::Duration::days(days_ago) - chrono::Duration::hours(hours_ago))
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string()
    };

    // 3 rows older than the 2-day retention window + 5 fresh rows.
    for days in [7, 8, 9] {
        sqlx::query(
            "INSERT INTO http_access_log (ts, ip, method, path, status, latency_ms, traffic_class) \
             VALUES (?, '10.0.0.9', 'GET', '/probe', 404, 1, 'scanner_attack')",
        )
        .bind(ts(days, 0))
        .execute(&pool)
        .await
        .expect("insert old access row");
    }
    for hour in [1, 2, 3, 4, 5] {
        sqlx::query(
            "INSERT INTO http_access_log (ts, ip, method, path, status, latency_ms, traffic_class) \
             VALUES (?, '10.0.0.1', 'GET', '/files', 200, 2, 'web_ui')",
        )
        .bind(ts(0, hour))
        .execute(&pool)
        .await
        .expect("insert fresh access row");
    }
    sqlx::query(
        "INSERT INTO auth_events (ts, ip, username, channel, outcome, detail, user_agent) \
         VALUES (?, '10.0.0.9', 'old-timer', 'web_login', 'failure', '', '')",
    )
    .bind(ts(7, 0))
    .execute(&pool)
    .await
    .expect("insert old auth row");

    // Retention 2 days + cap 3 rows: the 3 old rows go first, then the
    // oldest 2 of the 5 fresh rows.
    let report = telemetry::pruner::prune_once(&pool, 2, 3)
        .await
        .expect("prune once");
    assert_eq!(report.access_rows, 5);
    assert_eq!(report.auth_rows, 1);

    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM http_access_log")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(remaining, 3, "row cap must keep only the newest 3 rows");
    let newest: (String,) =
        sqlx::query_as("SELECT path FROM http_access_log ORDER BY id DESC LIMIT 1")
            .fetch_one(&pool)
            .await
            .expect("fetch newest");
    assert_eq!(newest.0, "/files", "the newest rows must survive");

    let auth_remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM auth_events")
        .fetch_one(&pool)
        .await
        .expect("count auth");
    assert_eq!(auth_remaining, 0, "old auth events must be pruned");
}
