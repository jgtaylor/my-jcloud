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

/// B2: the classifier must tag every documented attack probe (manual
/// substring matching, no regex) and assign the documented traffic classes.
/// Probe-type tags collapse to `scanner_attack` ("bad traffic");
/// `auth_bruteforce` keeps its natural class so login analysis stays
/// coherent.
#[test]
fn classifier_tags_probes_and_classes_traffic() {
    use telemetry::classifier::classify;

    // --- attack tags -------------------------------------------------------
    assert_eq!(
        classify("GET", "/files/../../etc/passwd", 404, "").attack_tag,
        Some("path_traversal")
    );
    assert_eq!(
        classify("GET", "/index.php?dir=%2e%2e%2f%2e%2e", 404, "").attack_tag,
        Some("path_traversal")
    );
    for sql in [
        "/files?q=union%20select%201",
        "/files?q=%27%20or%20%271%27%3d%271",
        "/files?q=sleep(5)",
        "/files?q=information_schema.tables",
    ] {
        // The classifier lowercases the URI itself, so feed raw probes:
        let uri = match sql {
            "/files?q=union%20select%201" => "/files?q=union select 1",
            "/files?q=%27%20or%20%271%27%3d%271" => "/files?q=' or '1'='1",
            other => other,
        };
        assert_eq!(
            classify("GET", uri, 200, "").attack_tag,
            Some("sqli_probe"),
            "probe {uri}"
        );
    }
    assert_eq!(
        classify("GET", "/files?q=<script>alert(1)</script>", 200, "").attack_tag,
        Some("xss_probe")
    );
    assert_eq!(
        classify("GET", "/files?q=javascript:alert(1)", 200, "").attack_tag,
        Some("xss_probe")
    );
    assert_eq!(
        classify("GET", "/files?q=x%20onerror=alert(1)", 200, "").attack_tag,
        Some("xss_probe")
    );
    for probe in [
        "/.env",
        "/.git/config",
        "/wp-login.php",
        "/wp-admin/",
        "/phpmyadmin/",
        "/xmlrpc.php",
        "/actuator/health",
        "/cgi-bin/test.sh",
    ] {
        assert_eq!(
            classify("GET", probe, 404, "").attack_tag,
            Some("scanner_probe"),
            "probe {probe}"
        );
    }
    for bot in [
        "sqlmap/1.7",
        "Nikto/2.5",
        "masscan/1.3",
        "zgrab/0.1",
        "nuclei",
        "WpScan/3.8",
    ] {
        assert_eq!(
            classify("GET", "/files", 200, bot).attack_tag,
            Some("bad_bot"),
            "bot {bot}"
        );
    }
    assert_eq!(
        classify("POST", "/login", 401, "").attack_tag,
        Some("auth_bruteforce")
    );
    assert_eq!(
        classify("POST", "/login", 429, "").attack_tag,
        Some("auth_bruteforce")
    );
    assert_eq!(
        classify("PROPFIND", "/remote.php/dav/files/alice", 401, "").attack_tag,
        Some("auth_bruteforce")
    );
    // A 401 on an unrelated path is not brute force.
    assert_eq!(classify("GET", "/files", 401, "").attack_tag, None);

    // --- traffic classes ---------------------------------------------------
    // Probe-type attacks are "bad traffic".
    assert_eq!(
        classify("GET", "/.env", 404, "").traffic_class,
        "scanner_attack"
    );
    assert_eq!(
        classify("GET", "/files?q=<script>", 200, "").traffic_class,
        "scanner_attack"
    );
    assert_eq!(
        classify("GET", "/files", 200, "sqlmap").traffic_class,
        "scanner_attack"
    );
    // auth_bruteforce keeps its natural class.
    assert_eq!(classify("POST", "/login", 401, "").traffic_class, "auth");
    assert_eq!(
        classify("PROPFIND", "/remote.php/dav/files/alice/x", 401, "").traffic_class,
        "webdav_sync"
    );
    // DAV methods are sync traffic even off the /remote.php/dav prefix.
    assert_eq!(
        classify("REPORT", "/some/album", 207, "").traffic_class,
        "webdav_sync"
    );
    assert_eq!(
        classify("GET", "/remote.php/dav/files/alice/x", 200, "").traffic_class,
        "webdav_sync"
    );
    assert_eq!(
        classify("GET", "/ocs/v2.php/cloud/user", 200, "").traffic_class,
        "ocs_api"
    );
    assert_eq!(
        classify("GET", "/s/abc123/token/file.txt", 200, "").traffic_class,
        "public_share"
    );
    assert_eq!(
        classify("GET", "/wopi/files/42/contents", 200, "").traffic_class,
        "wopi"
    );
    assert_eq!(classify("GET", "/login", 200, "").traffic_class, "auth");
    assert_eq!(
        classify("GET", "/index.php/login/v2", 200, "").traffic_class,
        "auth"
    );
    assert_eq!(classify("GET", "/healthz", 200, "").traffic_class, "health");
    assert_eq!(
        classify("GET", "/status.php", 200, "").traffic_class,
        "health"
    );
    assert_eq!(classify("GET", "/files", 200, "").traffic_class, "web_ui");
    assert_eq!(classify("GET", "/", 200, "").traffic_class, "web_ui");
    assert_eq!(classify("GET", "/admin", 200, "").traffic_class, "web_ui");
    assert_eq!(
        classify("GET", "/index.php/core/preview", 200, "").traffic_class,
        "web_ui"
    );
    assert_eq!(
        classify("GET", "/totally-unknown-path", 200, "").traffic_class,
        "other"
    );
}

/// B2: the external proxy-log reader must parse Caddy JSON lines, Apache
/// Combined lines and jcloud's own JSON-lines export, classify every record,
/// honour the newest-5,000-lines cap over a >2 MiB tail, and degrade
/// gracefully (inline warning, no panic) on empty/unreadable paths.
#[actix_web::test]
async fn external_log_reader_parses_all_formats_and_degrades_gracefully() {
    let dir = temp_data_dir("extlogs");

    // --- Caddy JSON lines ---------------------------------------------------
    let log_path = dir.path().join("caddy-access.log");
    let lines = [
        r#"{"ts":"2026-12-27T10:00:00Z","remote_ip":"10.0.0.7","request>method":"GET","request>uri":"/files","status":200,"user_agent":"Nextcloud-client","size":1234}"#,
        r#"{"ts":"2026-12-27T10:00:01Z","remote_ip":"10.0.0.8","request>method":"GET","request>uri":"/.env","status":404,"user_agent":"curl/8","size":0}"#,
        r#"{"ts":"2026-12-27T10:00:02Z","remote_ip":"10.0.0.9","request>method":"GET","request>uri":"/wp-login.php","status":404,"user_agent":"wpscan","size":0}"#,
        "not json at all",
    ];
    std::fs::write(&log_path, lines.join("\n")).expect("write caddy log");
    let path_str = log_path.to_string_lossy().to_string();

    let page = telemetry::external_logs::read_external_logs(&path_str, "caddy_json").await;
    assert!(page.warning.is_none(), "readable file must not warn");
    assert_eq!(page.records.len(), 3, "the malformed line must be skipped");
    assert_eq!(page.records[0].ip, "10.0.0.7");
    assert_eq!(page.records[0].method, "GET");
    assert_eq!(page.records[0].uri, "/files");
    assert_eq!(page.records[0].status, 200);
    assert_eq!(page.records[0].bytes_sent, 1234);
    assert_eq!(
        page.records[0].classification.traffic_class, "web_ui",
        "every record must be classified"
    );
    assert_eq!(
        page.records[1].classification.attack_tag,
        Some("scanner_probe")
    );
    assert_eq!(
        page.records[1].classification.traffic_class,
        "scanner_attack"
    );
    assert_eq!(page.records[2].classification.attack_tag, Some("bad_bot"));

    // auto-detection must find the same records.
    let auto = telemetry::external_logs::read_external_logs(&path_str, "auto").await;
    assert_eq!(auto.records.len(), 3);
    assert_eq!(auto.records[0].ip, "10.0.0.7");

    // --- Apache Combined ----------------------------------------------------
    let apache_path = dir.path().join("apache.log");
    std::fs::write(
        &apache_path,
        concat!(
            "10.0.0.7 - - [27/Dec/2026:10:00:00 +0000] \"GET /files HTTP/1.1\" 200 1234 \"-\" \"Mozilla/5.0\"\n",
            "10.0.0.8 - - [27/Dec/2026:10:00:01 +0000] \"GET /.env HTTP/1.1\" 404 0 \"-\" \"curl/8\"\n",
        ),
    )
    .expect("write apache log");
    let apache = telemetry::external_logs::read_external_logs(
        &apache_path.to_string_lossy(),
        "apache_combined",
    )
    .await;
    assert_eq!(apache.records.len(), 2);
    assert_eq!(apache.records[0].ip, "10.0.0.7");
    assert_eq!(apache.records[0].method, "GET");
    assert_eq!(apache.records[0].status, 200);
    assert_eq!(apache.records[0].bytes_sent, 1234);
    assert_eq!(apache.records[0].user_agent, "Mozilla/5.0");
    assert_eq!(
        apache.records[1].classification.attack_tag,
        Some("scanner_probe")
    );

    // --- jcloud JSON-lines export -------------------------------------------
    let jcloud_path = dir.path().join("jcloud.jsonl");
    std::fs::write(
        &jcloud_path,
        "{\"ts\":\"2026-12-27T10:00:00Z\",\"ip\":\"10.0.0.7\",\"method\":\"GET\",\"path\":\"/files\",\"status\":200,\"user_agent\":\"test\"}\n",
    )
    .expect("write jcloud log");
    let jcloud =
        telemetry::external_logs::read_external_logs(&jcloud_path.to_string_lossy(), "jcloud_json")
            .await;
    assert_eq!(jcloud.records.len(), 1);
    assert_eq!(jcloud.records[0].ip, "10.0.0.7");
    assert_eq!(jcloud.records[0].uri, "/files");

    // --- tail bound: >2 MiB file, newest 5,000 lines ------------------------
    let big_path = dir.path().join("big.jsonl");
    let mut big = String::new();
    for i in 0..40_000 {
        big.push_str(&format!(
            "{{\"ts\":\"2026-12-27T10:00:00Z\",\"ip\":\"10.0.0.1\",\"method\":\"GET\",\"path\":\"/files/f{i}.txt\",\"status\":200,\"user_agent\":\"bench\"}}\n"
        ));
    }
    assert!(big.len() > 2 * 1024 * 1024, "fixture must exceed 2 MiB");
    std::fs::write(&big_path, big).expect("write big log");
    let tail =
        telemetry::external_logs::read_external_logs(&big_path.to_string_lossy(), "jcloud_json")
            .await;
    assert_eq!(
        tail.records.len(),
        telemetry::external_logs::MAX_LINES,
        "line cap must keep only the newest 5,000 records"
    );
    assert!(tail.truncated, "the 2 MiB tail bound must be reported");
    assert!(
        tail.records
            .last()
            .expect("last record")
            .uri
            .ends_with("f39999.txt"),
        "the newest line must survive"
    );

    // --- graceful degradation ------------------------------------------------
    let empty = telemetry::external_logs::read_external_logs("", "auto").await;
    assert!(empty.records.is_empty());
    assert!(
        empty.warning.is_some(),
        "empty path must degrade with an inline message"
    );

    let missing = telemetry::external_logs::read_external_logs(
        &dir.path().join("nope.log").to_string_lossy(),
        "auto",
    )
    .await;
    assert!(missing.records.is_empty());
    assert!(
        missing.warning.is_some(),
        "unreadable file must degrade with an inline message"
    );

    let garbage_path = dir.path().join("garbage.log");
    std::fs::write(&garbage_path, "%%%\n!!!\n").expect("write garbage log");
    let garbage =
        telemetry::external_logs::read_external_logs(&garbage_path.to_string_lossy(), "auto").await;
    assert!(garbage.records.is_empty());
    assert!(
        garbage.warning.is_some(),
        "unparseable file must degrade with an inline message"
    );
}

/// B3: the traffic telemetry middleware must record one classified access
/// event per request: client IP (leftmost `X-Forwarded-For` entry only in
/// proxy mode, else `peer_addr`), query-stripped path in storage, status,
/// latency, UA capped at 256 chars, and full-URI classification (so probes
/// hidden in the query string are still tagged).
#[actix_web::test]
async fn middleware_records_classified_access_events() {
    use actix_web::{App, HttpResponse, test, web};
    use my_jcloud::config::AppConfig;
    use std::net::SocketAddr;

    let dir = temp_data_dir("middleware");
    let pool = db::init_pool(dir.path()).await.expect("init pool");
    let (handle, rx) = telemetry::TelemetryHandle::channel();
    let writer = telemetry::spawn_writer(pool.clone(), rx);

    let mut config = AppConfig::default();
    config.auth.proxy_mode = true;
    let middleware = telemetry::middleware::TrafficTelemetry::new(handle.clone(), &config);

    let app = test::init_service(
        App::new()
            .wrap(middleware)
            .route(
                "/files",
                web::get().to(|| async { HttpResponse::Ok().body("ok") }),
            )
            .default_service(web::route().to(|| async { HttpResponse::NotFound().finish() })),
    )
    .await;

    let peer: SocketAddr = "127.0.0.1:5555".parse().expect("socket addr");

    // 1. Legitimate in-app request (proxy mode + Remote-User header, 300-char
    //    UA that must be capped at 256 chars).
    let long_ua = "x".repeat(300);
    let req = test::TestRequest::get()
        .uri("/files")
        .peer_addr(peer)
        .insert_header(("user-agent", long_ua))
        .insert_header(("remote-user", "alice"))
        .to_request();
    let res = test::call_service(&app, req).await;
    assert_eq!(res.status(), 200);

    // 2. Scanner probe.
    let req = test::TestRequest::get()
        .uri("/.env")
        .peer_addr(peer)
        .to_request();
    let res = test::call_service(&app, req).await;
    assert_eq!(res.status(), 404);

    // 3. Traversal probe behind a proxy chain: leftmost XFF entry wins.
    let req = test::TestRequest::get()
        .uri("/files/../../etc/passwd")
        .peer_addr(peer)
        .insert_header(("x-forwarded-for", "203.0.113.9, 10.0.0.1"))
        .to_request();
    let res = test::call_service(&app, req).await;
    assert_eq!(res.status(), 404);

    // 4. Probe hidden in the query string: the stored path must be
    //    query-stripped, but classification sees the full URI.
    let req = test::TestRequest::get()
        .uri("/files?cmd=sleep(5)")
        .peer_addr(peer)
        .to_request();
    let res = test::call_service(&app, req).await;
    assert_eq!(res.status(), 200);

    // 5. proxy_mode off: XFF must be ignored, peer address wins.
    let mut offline = config.clone();
    offline.auth.proxy_mode = false;
    let middleware_offline = telemetry::middleware::TrafficTelemetry::new(handle.clone(), &offline);
    let app_offline = test::init_service(
        App::new()
            .wrap(middleware_offline)
            .route(
                "/files",
                web::get().to(|| async { HttpResponse::Ok().body("ok") }),
            )
            .default_service(web::route().to(|| async { HttpResponse::NotFound().finish() })),
    )
    .await;
    let peer2: SocketAddr = "10.9.8.7:4444".parse().expect("socket addr");
    let req = test::TestRequest::get()
        .uri("/files")
        .peer_addr(peer2)
        .insert_header(("x-forwarded-for", "1.2.3.4"))
        .to_request();
    let res = test::call_service(&app_offline, req).await;
    assert_eq!(res.status(), 200);

    // Let the 500 ms writer tick persist everything.
    tokio::time::sleep(Duration::from_millis(900)).await;

    type AccessRow = (
        String,
        String,
        i32,
        Option<String>,
        String,
        Option<String>,
        String,
    );
    let rows: Vec<AccessRow> = sqlx::query_as(
        "SELECT path, ip, status, username, traffic_class, attack_tag, user_agent \
             FROM http_access_log ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .expect("fetch access rows");

    assert_eq!(rows.len(), 5, "one access event per request");

    // 1. Legitimate request: web_ui, no tag, proxy username, UA capped.
    assert_eq!(rows[0].0, "/files");
    assert_eq!(rows[0].1, "127.0.0.1");
    assert_eq!(rows[0].2, 200);
    assert_eq!(rows[0].3.as_deref(), Some("alice"));
    assert_eq!(rows[0].4, "web_ui");
    assert_eq!(rows[0].5, None);
    assert_eq!(
        rows[0].6.len(),
        256,
        "user-agent must be capped at 256 chars"
    );

    // 2. Scanner probe.
    assert_eq!(rows[1].0, "/.env");
    assert_eq!(rows[1].4, "scanner_attack");
    assert_eq!(rows[1].5.as_deref(), Some("scanner_probe"));

    // 3. Traversal probe: leftmost XFF entry, not the peer address.
    assert_eq!(rows[2].1, "203.0.113.9");
    assert_eq!(rows[2].5.as_deref(), Some("path_traversal"));

    // 4. Query string stripped from storage; full URI classified.
    assert_eq!(rows[3].0, "/files");
    assert_eq!(rows[3].5.as_deref(), Some("sqli_probe"));

    // 5. proxy_mode off: XFF ignored, peer address wins.
    assert_eq!(rows[4].1, "10.9.8.7");

    // The wrapped apps hold handle clones; dropping them releases every
    // sender so the writer can drain and exit.
    drop(app);
    drop(app_offline);
    drop(handle);
    tokio::time::timeout(Duration::from_secs(5), writer)
        .await
        .expect("writer must exit after all senders drop")
        .expect("writer task must not panic");
}
