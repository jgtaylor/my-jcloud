//! Integration tests for the Agent B admin/analytics track
//! (`docs/planning/WEBUI-OVERHAUL-2026-12-27-PLAN.md`, tasks B1-B7).
//!
//! Self-contained harness (cloned from `tests/web_ui.rs`) so this branch
//! compiles and passes `cargo test --workspace` independently, before
//! Phase 2 wires the new modules/routes into `src/main.rs`.

use std::time::Duration;

use my_jcloud::{db, telemetry};
use sqlx::Row;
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

// ---------------------------------------------------------------------------
// B4: traffic & attack logs dashboard (src/web/admin/logs.rs).
//
// The `/admin/logs*` routes are not wired into `src/main.rs` until Phase 2,
// so every test builds its own actix test app exposing the three handlers and
// authenticates with proxy-mode headers, exactly like the production UI gate.
// ---------------------------------------------------------------------------

/// Proxy-mode identity of an admin-group member (Authelia-style headers).
fn logs_admin_headers() -> Vec<(&'static str, &'static str)> {
    vec![
        ("remote-user", "logsadmin"),
        ("remote-groups", "jcloud-admins"),
    ]
}

/// GET request for `uri` with the given headers. A macro because the
/// concrete request type is not nameable without a direct actix_http dep.
macro_rules! logs_get {
    ($uri:expr, $headers:expr) => {{
        let mut req = actix_web::test::TestRequest::get().uri($uri);
        let headers: &[(&str, &str)] = $headers;
        for (name, value) in headers {
            req = req.insert_header((*name, *value));
        }
        req.to_request()
    }};
}

/// POST request for `uri` with the given headers and a urlencoded form body.
macro_rules! logs_post {
    ($uri:expr, $headers:expr, $body:expr) => {{
        let mut req = actix_web::test::TestRequest::post().uri($uri);
        let headers: &[(&str, &str)] = $headers;
        for (name, value) in headers {
            req = req.insert_header((*name, *value));
        }
        req.insert_header(("content-type", "application/x-www-form-urlencoded"))
            .set_payload($body)
            .to_request()
    }};
}

/// Insert one classified access row straight into `http_access_log` (the
/// telemetry writer is not involved: these tests target the read path).
#[allow(clippy::too_many_arguments)]
async fn seed_access_row(
    pool: &sqlx::SqlitePool,
    minutes_ago: i64,
    ip: &str,
    method: &str,
    path: &str,
    status: i64,
    traffic_class: &str,
    attack_tag: Option<&str>,
) {
    let ts = (chrono::Utc::now() - chrono::Duration::minutes(minutes_ago))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    sqlx::query(
        "INSERT INTO http_access_log (ts, ip, method, path, status, latency_ms, \
         bytes_sent, user_agent, username, traffic_class, attack_tag) \
         VALUES (?, ?, ?, ?, ?, 3, 100, 'test-agent', 'logsadmin', ?, ?)",
    )
    .bind(ts)
    .bind(ip)
    .bind(method)
    .bind(path)
    .bind(status)
    .bind(traffic_class)
    .bind(attack_tag)
    .execute(pool)
    .await
    .expect("seed access row");
}

/// Insert one auth event straight into `auth_events`.
async fn seed_auth_event(
    pool: &sqlx::SqlitePool,
    minutes_ago: i64,
    ip: &str,
    username: &str,
    outcome: &str,
) {
    let ts = (chrono::Utc::now() - chrono::Duration::minutes(minutes_ago))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    sqlx::query(
        "INSERT INTO auth_events (ts, ip, username, channel, outcome, detail, user_agent) \
         VALUES (?, ?, ?, 'web_login', ?, '', 'test-agent')",
    )
    .bind(ts)
    .bind(ip)
    .bind(username)
    .bind(outcome)
    .execute(pool)
    .await
    .expect("seed auth event");
}

/// B4: every `/admin/logs*` route is admin-gated — a header-authenticated
/// plain user gets 403, an unauthenticated caller is redirected to the login
/// page, and the admin identity renders the dashboard.
#[actix_web::test]
async fn admin_logs_403_for_non_admin() {
    let dir = temp_data_dir("logs-403");
    let pool = db::init_pool(dir.path()).await.expect("init pool");
    let mut config = my_jcloud::config::AppConfig::default();
    config.auth.proxy_mode = true;
    config.server.data_dir = dir.path().to_path_buf();
    my_jcloud::auth::users::create_user(&pool, &config, "logsuser", "logsuser@example.com", "user")
        .await
        .expect("create plain user");

    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(actix_web::web::Data::new(pool.clone()))
            .app_data(actix_web::web::Data::new(config.clone()))
            .route(
                "/admin/logs",
                actix_web::web::get().to(my_jcloud::web::admin::logs::logs_page),
            )
            .route(
                "/admin/logs/table",
                actix_web::web::get().to(my_jcloud::web::admin::logs::logs_table),
            )
            .route(
                "/admin/logs/export",
                actix_web::web::get().to(my_jcloud::web::admin::logs::logs_export),
            ),
    )
    .await;

    for uri in ["/admin/logs", "/admin/logs/table", "/admin/logs/export"] {
        let req = logs_get!(
            uri,
            &[
                ("remote-user", "logsuser"),
                ("remote-groups", "jcloud-users")
            ]
        );
        let res = actix_web::test::call_service(&app, req).await;
        assert_eq!(res.status(), 403, "plain user must get 403 on {uri}");
    }

    // No identity at all -> the UI gate redirects to /login (302).
    let req = logs_get!("/admin/logs", &[]);
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(
        res.status(),
        302,
        "unauthenticated callers must be redirected"
    );

    // The admin identity itself must render the dashboard.
    let req = logs_get!("/admin/logs", &logs_admin_headers());
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200, "admin must see the logs dashboard");
}

/// B4: the dashboard computes KPI cards over in-app telemetry rows, and the
/// HTMX table fragment honours the traffic-class and IP/path filters.
#[actix_web::test]
async fn admin_logs_kpis_and_filters() {
    let dir = temp_data_dir("logs-kpis");
    let pool = db::init_pool(dir.path()).await.expect("init pool");
    let mut config = my_jcloud::config::AppConfig::default();
    config.auth.proxy_mode = true;
    config.server.data_dir = dir.path().to_path_buf();
    my_jcloud::auth::users::create_user(
        &pool,
        &config,
        "logsadmin",
        "logsadmin@example.com",
        "admin",
    )
    .await
    .expect("create admin");

    seed_access_row(&pool, 5, "10.0.0.1", "GET", "/files", 200, "web_ui", None).await;
    seed_access_row(&pool, 4, "10.0.0.1", "GET", "/files", 200, "web_ui", None).await;
    seed_access_row(
        &pool,
        3,
        "10.0.0.2",
        "GET",
        "/.env",
        404,
        "scanner_attack",
        Some("scanner_probe"),
    )
    .await;

    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(actix_web::web::Data::new(pool.clone()))
            .app_data(actix_web::web::Data::new(config.clone()))
            .route(
                "/admin/logs",
                actix_web::web::get().to(my_jcloud::web::admin::logs::logs_page),
            )
            .route(
                "/admin/logs/table",
                actix_web::web::get().to(my_jcloud::web::admin::logs::logs_table),
            ),
    )
    .await;

    let req = logs_get!("/admin/logs", &logs_admin_headers());
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200);
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(body.contains("Total Requests"), "KPI cards must render");
    assert!(body.contains(">3<"), "total-requests KPI must count 3 rows");
    assert!(body.contains(">66%<"), "good-traffic KPI must render 66%");
    assert!(
        body.contains("scanner_probe"),
        "attack-tag breakdown must list the tag"
    );
    assert!(
        body.contains("10.0.0.2"),
        "offending-IP breakdown must list the IP"
    );

    // class=scanner_attack keeps only the probe row in the table fragment.
    let req = logs_get!(
        "/admin/logs/table?class=scanner_attack",
        &logs_admin_headers()
    );
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200);
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("/.env"),
        "filtered table must keep the probe row"
    );
    assert!(
        !body.contains("/files"),
        "filtered table must drop the good rows"
    );
    assert!(
        body.contains("1 matched rows"),
        "caption must report the match count"
    );

    // q=10.0.0.1 matches both good rows only.
    let req = logs_get!("/admin/logs/table?q=10.0.0.1", &logs_admin_headers());
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200);
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(body.contains("/files"), "IP filter must keep matching rows");
    assert!(!body.contains("/.env"), "IP filter must drop the probe row");
}

/// B4: `source=external` fuses the configured Caddy JSON proxy log into the
/// same KPI/table pipeline; the reader classifies probe lines on the fly.
#[actix_web::test]
async fn admin_logs_external_caddy_json() {
    let dir = temp_data_dir("logs-external");
    let pool = db::init_pool(dir.path()).await.expect("init pool");
    let mut config = my_jcloud::config::AppConfig::default();
    config.auth.proxy_mode = true;
    config.server.data_dir = dir.path().to_path_buf();
    my_jcloud::auth::users::create_user(
        &pool,
        &config,
        "logsadmin",
        "logsadmin@example.com",
        "admin",
    )
    .await
    .expect("create admin");

    let recent = (chrono::Utc::now() - chrono::Duration::hours(1))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    let log_path = dir.path().join("caddy.log");
    std::fs::write(
        &log_path,
        format!(
            "{{\"ts\":\"{recent}\",\"remote_ip\":\"10.0.0.7\",\"request>method\":\"GET\",\"request>uri\":\"/files\",\"status\":200,\"user_agent\":\"Nextcloud-client\",\"size\":1234}}\n\
             {{\"ts\":\"{recent}\",\"remote_ip\":\"10.0.0.8\",\"request>method\":\"GET\",\"request>uri\":\"/.env\",\"status\":404,\"user_agent\":\"curl/8\",\"size\":0}}\n"
        ),
    )
    .expect("write caddy log");
    config.admin_logs.external_log_path = log_path.to_string_lossy().to_string();
    config.admin_logs.external_log_format = "caddy_json".to_string();

    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(actix_web::web::Data::new(pool.clone()))
            .app_data(actix_web::web::Data::new(config.clone()))
            .route(
                "/admin/logs",
                actix_web::web::get().to(my_jcloud::web::admin::logs::logs_page),
            )
            .route(
                "/admin/logs/table",
                actix_web::web::get().to(my_jcloud::web::admin::logs::logs_table),
            ),
    )
    .await;

    let req = logs_get!("/admin/logs/table?source=external", &logs_admin_headers());
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200);
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("10.0.0.7"),
        "external records must reach the table"
    );
    assert!(body.contains("10.0.0.8"));
    assert!(
        body.contains("scanner_probe"),
        "external probes must be classified on the fly"
    );

    // The dashboard must render with the external source fused in.
    let req = logs_get!("/admin/logs?source=combined", &logs_admin_headers());
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200);
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(body.contains("Total Requests"));
    assert!(
        body.contains(">2<"),
        "combined KPI must count both external records"
    );
}

/// B4: the export endpoint honours the same filters as the table and emits
/// the documented CSV / JSON payloads.
#[actix_web::test]
async fn admin_logs_csv_export() {
    let dir = temp_data_dir("logs-export");
    let pool = db::init_pool(dir.path()).await.expect("init pool");
    let mut config = my_jcloud::config::AppConfig::default();
    config.auth.proxy_mode = true;
    config.server.data_dir = dir.path().to_path_buf();
    my_jcloud::auth::users::create_user(
        &pool,
        &config,
        "logsadmin",
        "logsadmin@example.com",
        "admin",
    )
    .await
    .expect("create admin");

    seed_access_row(&pool, 5, "10.0.0.1", "GET", "/files", 200, "web_ui", None).await;
    seed_access_row(
        &pool,
        4,
        "10.0.0.2",
        "GET",
        "/.env",
        404,
        "scanner_attack",
        Some("scanner_probe"),
    )
    .await;

    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(actix_web::web::Data::new(pool.clone()))
            .app_data(actix_web::web::Data::new(config.clone()))
            .route(
                "/admin/logs/export",
                actix_web::web::get().to(my_jcloud::web::admin::logs::logs_export),
            ),
    )
    .await;

    let req = logs_get!("/admin/logs/export?format=csv", &logs_admin_headers());
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200);
    let content_type = res
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        content_type.starts_with("text/csv"),
        "csv export content type, got {content_type}"
    );
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.starts_with("ts,ip,method,path,status,latency_ms,bytes_sent,user_agent,username,traffic_class,attack_tag,source\n"),
        "csv header row"
    );
    assert!(body.contains("/.env"));
    assert!(body.contains("scanner_probe"));
    assert!(body.contains("in-app"));

    // The export honours the same filters as the table.
    let req = logs_get!(
        "/admin/logs/export?format=csv&class=web_ui",
        &logs_admin_headers()
    );
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200);
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(body.contains("/files"));
    assert!(
        !body.contains("/.env"),
        "filtered export must drop the probe row"
    );

    // JSON export parses and carries both rows.
    let req = logs_get!("/admin/logs/export?format=json", &logs_admin_headers());
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200);
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("valid json export");
    assert_eq!(parsed.as_array().expect("json array").len(), 2);
}

/// B4: the login-analysis panel aggregates `auth_events` — outcome counts by
/// channel, top failed usernames/IPs — and feeds the auth-failure KPI.
#[actix_web::test]
async fn admin_logs_login_analysis() {
    let dir = temp_data_dir("logs-login");
    let pool = db::init_pool(dir.path()).await.expect("init pool");
    let mut config = my_jcloud::config::AppConfig::default();
    config.auth.proxy_mode = true;
    config.server.data_dir = dir.path().to_path_buf();
    my_jcloud::auth::users::create_user(
        &pool,
        &config,
        "logsadmin",
        "logsadmin@example.com",
        "admin",
    )
    .await
    .expect("create admin");

    seed_auth_event(&pool, 10, "10.0.0.9", "mallory", "failure").await;
    seed_auth_event(&pool, 9, "10.0.0.9", "mallory", "failure").await;
    seed_auth_event(&pool, 8, "10.0.0.1", "logsadmin", "success").await;

    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(actix_web::web::Data::new(pool.clone()))
            .app_data(actix_web::web::Data::new(config.clone()))
            .route(
                "/admin/logs",
                actix_web::web::get().to(my_jcloud::web::admin::logs::logs_page),
            ),
    )
    .await;

    let req = logs_get!("/admin/logs", &logs_admin_headers());
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200);
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(body.contains("Login Analysis"), "panel must render");
    assert!(
        body.contains("2 auth failures in window"),
        "auth-failure KPI must count failures"
    );
    assert!(
        body.contains("web_login"),
        "outcomes by channel must render"
    );
    assert!(body.contains("mallory"), "top failed username must render");
    assert!(body.contains("10.0.0.9"), "top failing IP must render");
}

// ---------------------------------------------------------------------------
// B5: user groups (plan task B5)
// ---------------------------------------------------------------------------

/// B5: full group lifecycle — create (plus duplicate and invalid-name error
/// flashes), add and remove members, and delete must cascade memberships and
/// prune internal shares that targeted the group.
#[actix_web::test]
async fn admin_groups_create_add_remove_member_and_delete_cascades_shares() {
    let dir = temp_data_dir("groups-lifecycle");
    let pool = db::init_pool(dir.path()).await.expect("init pool");
    let mut config = my_jcloud::config::AppConfig::default();
    config.auth.proxy_mode = true;
    config.server.data_dir = dir.path().to_path_buf();
    my_jcloud::auth::users::create_user(
        &pool,
        &config,
        "groupsadmin",
        "groupsadmin@example.com",
        "admin",
    )
    .await
    .expect("create admin");
    my_jcloud::auth::users::create_user(&pool, &config, "grpuser", "grpuser@example.com", "user")
        .await
        .expect("create plain user");

    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(actix_web::web::Data::new(pool.clone()))
            .app_data(actix_web::web::Data::new(config.clone()))
            .route(
                "/admin/groups",
                actix_web::web::get().to(my_jcloud::web::admin::groups::groups_page),
            )
            .route(
                "/admin/groups/create",
                actix_web::web::post().to(my_jcloud::web::admin::groups::create_group),
            )
            .route(
                "/admin/groups/delete",
                actix_web::web::post().to(my_jcloud::web::admin::groups::delete_group),
            )
            .route(
                "/admin/groups/members",
                actix_web::web::post().to(my_jcloud::web::admin::groups::add_member),
            )
            .route(
                "/admin/groups/members/remove",
                actix_web::web::post().to(my_jcloud::web::admin::groups::remove_member),
            ),
    )
    .await;
    let admin_headers = logs_admin_headers();

    // Create a valid group; the page re-renders with the new group listed.
    let req = logs_post!(
        "/admin/groups/create",
        &admin_headers,
        "name=eng&description=Engineering+team"
    );
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200, "create must re-render the groups page");
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(body.contains("eng"), "new group must render");
    assert!(
        body.contains("Group &#39;eng&#39; created."),
        "success message must render (askama escapes apostrophes)"
    );

    // Duplicate name -> re-rendered page with an error flash (F-4 fix-B: no
    // JSON body; askama escapes the apostrophes).
    let req = logs_post!("/admin/groups/create", &admin_headers, "name=eng");
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(
        res.status(),
        200,
        "duplicate must re-render the groups page"
    );
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("a group named &#39;eng&#39; already exists"),
        "duplicate must show the error flash"
    );
    assert!(
        body.contains("id=\"groups-message\" role=\"alert\""),
        "duplicate flash must carry the error styling"
    );

    // Invalid name -> re-rendered page with the validation error flash.
    let req = logs_post!("/admin/groups/create", &admin_headers, "name=Bad%20Name%21");
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200, "invalid name must re-render the page");
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains(
            "group name must be 1-64 characters of letters, digits, hyphens, or underscores"
        ),
        "invalid name must show the validation flash"
    );

    let group_id: String = sqlx::query("SELECT id FROM groups WHERE name = 'eng'")
        .fetch_one(&pool)
        .await
        .expect("fetch group id")
        .get::<String, usize>(0);
    let user_id: String = sqlx::query("SELECT id FROM users WHERE username = 'grpuser'")
        .fetch_one(&pool)
        .await
        .expect("fetch user id")
        .get::<String, usize>(0);

    // Add the member; the page re-renders with the member listed.
    let req = logs_post!(
        "/admin/groups/members",
        &admin_headers,
        format!("group_id={group_id}&user_id={user_id}&role=member")
    );
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200, "add member must re-render the page");
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(body.contains("grpuser"), "member must render");
    assert!(
        body.contains("Member added to the group."),
        "add-member success message must render"
    );

    // Duplicate membership -> re-rendered page with the error flash.
    let req = logs_post!(
        "/admin/groups/members",
        &admin_headers,
        format!("group_id={group_id}&user_id={user_id}")
    );
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(
        res.status(),
        200,
        "duplicate membership must re-render the page"
    );
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("that user is already a member of the group"),
        "duplicate membership must show the error flash"
    );

    // Seed a file owned by grpuser plus an internal share targeting the group.
    sqlx::query(
        "INSERT INTO files_metadata (user_id, rel_path, parent_path, etag, mime_type, \
         size_bytes, is_dir, updated_at) VALUES (?, 'shared.txt', '/', 'e1', 'text/plain', \
         10, 0, '2026-12-27T00:00:00Z')",
    )
    .bind(&user_id)
    .execute(&pool)
    .await
    .expect("seed file");
    let file_id: i64 =
        sqlx::query("SELECT file_id FROM files_metadata WHERE rel_path = 'shared.txt'")
            .fetch_one(&pool)
            .await
            .expect("fetch file id")
            .get::<i64, usize>(0);
    sqlx::query(
        "INSERT INTO internal_shares (id, owner_user_id, file_id, target_type, target_id, \
         permission, created_at) VALUES ('share-1', ?, ?, 'group', ?, 'read', \
         '2026-12-27T00:00:00Z')",
    )
    .bind(&user_id)
    .bind(file_id)
    .bind(&group_id)
    .execute(&pool)
    .await
    .expect("seed internal share");

    // Remove the member; the page re-renders without it.
    let req = logs_post!(
        "/admin/groups/members/remove",
        &admin_headers,
        format!("group_id={group_id}&user_id={user_id}")
    );
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200, "remove member must re-render the page");
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("No members yet."),
        "removed member must leave the member list empty (dropdown options aside)"
    );

    // Delete the group: memberships and group-targeted shares must be pruned.
    let req = logs_post!(
        "/admin/groups/delete",
        &admin_headers,
        format!("group_id={group_id}")
    );
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200, "delete must re-render the page");
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("Group deleted"),
        "delete confirmation must render"
    );

    let groups: i64 = sqlx::query("SELECT COUNT(*) FROM groups")
        .fetch_one(&pool)
        .await
        .expect("count groups")
        .get::<i64, usize>(0);
    assert_eq!(groups, 0, "group row must be gone");
    let members: i64 = sqlx::query("SELECT COUNT(*) FROM group_members")
        .fetch_one(&pool)
        .await
        .expect("count members")
        .get::<i64, usize>(0);
    assert_eq!(members, 0, "memberships must cascade with the group");
    let shares: i64 = sqlx::query("SELECT COUNT(*) FROM internal_shares")
        .fetch_one(&pool)
        .await
        .expect("count shares")
        .get::<i64, usize>(0);
    assert_eq!(
        shares, 0,
        "internal shares targeting the group must be pruned"
    );
}

/// F-4 fix-A: group names accept mixed case but are case-folded to lowercase
/// before storage, so the folded name is the uniqueness key — "Family" and
/// "FAMILY" collide with an existing "family" instead of creating a second
/// row (SQLite compares TEXT with BINARY collation, so the fold is what
/// enforces case-insensitive uniqueness).
#[actix_web::test]
async fn admin_groups_names_are_case_folded_and_unique_case_insensitively() {
    let dir = temp_data_dir("groups-case-fold");
    let pool = db::init_pool(dir.path()).await.expect("init pool");
    let mut config = my_jcloud::config::AppConfig::default();
    config.auth.proxy_mode = true;
    config.server.data_dir = dir.path().to_path_buf();
    my_jcloud::auth::users::create_user(
        &pool,
        &config,
        "logsadmin",
        "logsadmin@example.com",
        "admin",
    )
    .await
    .expect("create admin");

    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(actix_web::web::Data::new(pool.clone()))
            .app_data(actix_web::web::Data::new(config.clone()))
            .route(
                "/admin/groups",
                actix_web::web::get().to(my_jcloud::web::admin::groups::groups_page),
            )
            .route(
                "/admin/groups/create",
                actix_web::web::post().to(my_jcloud::web::admin::groups::create_group),
            ),
    )
    .await;
    let admin_headers = logs_admin_headers();

    // A mixed-case name is accepted and stored case-folded; the success flash
    // reports the stored lowercase name.
    let req = logs_post!("/admin/groups/create", &admin_headers, "name=Family");
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200, "mixed-case name must be accepted");
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("Group &#39;family&#39; created."),
        "success flash must report the folded name (askama escapes apostrophes)"
    );

    let stored: String = sqlx::query("SELECT name FROM groups")
        .fetch_one(&pool)
        .await
        .expect("fetch stored name")
        .get::<String, usize>(0);
    assert_eq!(stored, "family", "name must be stored lowercase");

    // The same name in a different case collides with the stored row via the
    // UNIQUE constraint on the folded name, and the error flash names it.
    let req = logs_post!("/admin/groups/create", &admin_headers, "name=FAMILY");
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(
        res.status(),
        200,
        "case-variant duplicate must re-render the page"
    );
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("a group named &#39;family&#39; already exists"),
        "case-variant duplicate must show the error flash with the folded name"
    );

    let count: i64 = sqlx::query("SELECT COUNT(*) FROM groups")
        .fetch_one(&pool)
        .await
        .expect("count groups")
        .get::<i64, usize>(0);
    assert_eq!(count, 1, "case variants must not create a second row");
}

/// B5: group routes are admin-gated — plain users get 403, anonymous callers
/// are redirected to the login page, and the admin identity renders the page.
#[actix_web::test]
async fn admin_groups_403_for_non_admin() {
    let dir = temp_data_dir("groups-403");
    let pool = db::init_pool(dir.path()).await.expect("init pool");
    let mut config = my_jcloud::config::AppConfig::default();
    config.auth.proxy_mode = true;
    config.server.data_dir = dir.path().to_path_buf();
    my_jcloud::auth::users::create_user(
        &pool,
        &config,
        "grpuser403",
        "grpuser403@example.com",
        "user",
    )
    .await
    .expect("create plain user");

    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(actix_web::web::Data::new(pool.clone()))
            .app_data(actix_web::web::Data::new(config.clone()))
            .route(
                "/admin/groups",
                actix_web::web::get().to(my_jcloud::web::admin::groups::groups_page),
            )
            .route(
                "/admin/groups/create",
                actix_web::web::post().to(my_jcloud::web::admin::groups::create_group),
            ),
    )
    .await;

    // Plain user on GET and POST -> 403.
    let req = logs_get!(
        "/admin/groups",
        &[
            ("remote-user", "grpuser403"),
            ("remote-groups", "jcloud-users")
        ]
    );
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 403, "plain user must get 403 on GET");
    let req = logs_post!(
        "/admin/groups/create",
        &[
            ("remote-user", "grpuser403"),
            ("remote-groups", "jcloud-users")
        ],
        "name=sneaky"
    );
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 403, "plain user must get 403 on POST");

    // No identity at all -> the UI gate redirects to /login (302).
    let req = logs_get!("/admin/groups", &[]);
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(
        res.status(),
        302,
        "unauthenticated callers must be redirected"
    );

    // The admin identity itself must render the page.
    let req = logs_get!("/admin/groups", &logs_admin_headers());
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200, "admin must see the groups page");
}

// ---------------------------------------------------------------------------
// B6: integrations (Collabora/WOPI + app configs) and notifications
// ---------------------------------------------------------------------------

/// B6: saving the Collabora/WOPI card and the app-configs card must
/// persist both to `admin_kv` and round-trip through the page, with the
/// discovery badge reflecting the (unreachable) configured URL.
#[actix_web::test]
async fn admin_integrations_save_collabora_and_app_configs() {
    let dir = temp_data_dir("integrations");
    let pool = db::init_pool(dir.path()).await.expect("init pool");
    let mut config = my_jcloud::config::AppConfig::default();
    config.auth.proxy_mode = true;
    config.server.data_dir = dir.path().to_path_buf();
    my_jcloud::auth::users::create_user(
        &pool,
        &config,
        "logsadmin",
        "logsadmin@example.com",
        "admin",
    )
    .await
    .expect("create admin");
    my_jcloud::auth::users::create_user(&pool, &config, "intuser", "intuser@example.com", "user")
        .await
        .expect("create plain user");

    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(actix_web::web::Data::new(pool.clone()))
            .app_data(actix_web::web::Data::new(config.clone()))
            .app_data(actix_web::web::Data::new(my_jcloud::wopi::WopiState::new()))
            .route(
                "/admin/integrations",
                actix_web::web::get().to(my_jcloud::web::admin::integrations::integrations_page),
            )
            .route(
                "/admin/integrations/collabora",
                actix_web::web::post().to(my_jcloud::web::admin::integrations::save_collabora),
            )
            .route(
                "/admin/integrations/collabora/test",
                actix_web::web::post().to(my_jcloud::web::admin::integrations::test_discovery),
            )
            .route(
                "/admin/integrations/apps",
                actix_web::web::post().to(my_jcloud::web::admin::integrations::save_app_configs),
            ),
    )
    .await;
    let admin_headers = logs_admin_headers();

    // Fresh install: no saved config and no config.toml URL -> Unconfigured.
    let req = logs_get!("/admin/integrations", &admin_headers);
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200, "admin must see the integrations page");
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("Unconfigured"),
        "empty collabora url must render the Unconfigured badge"
    );

    // Save the Collabora card (URL on a closed port -> deterministically Offline).
    let form = "collabora_url=http%3A%2F%2F127.0.0.1%3A9%2F&collabora_public_url=https%3A%2F%2Fcloud.example%3A9980&collabora_wopi_enabled=true";
    let req = logs_post!("/admin/integrations/collabora", &admin_headers, form);
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(
        res.status(),
        200,
        "saving must re-render the integrations page"
    );
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("Collabora settings saved"),
        "success message must render"
    );

    let kv = sqlx::query("SELECT value_json FROM admin_kv WHERE key = 'collabora_wopi'")
        .fetch_optional(&pool)
        .await
        .expect("query collabora kv");
    let json = kv
        .expect("collabora_wopi row must exist")
        .get::<String, _>("value_json");
    assert!(json.contains("127.0.0.1:9"), "saved URL must round-trip");
    assert!(
        json.contains("\"collabora_wopi_enabled\":true"),
        "enabled flag must persist"
    );

    // The page must echo the saved values and probe the unreachable URL.
    let req = logs_get!("/admin/integrations", &admin_headers);
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200);
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("127.0.0.1:9"),
        "saved URL must render in the form"
    );
    assert!(
        body.contains("Offline"),
        "unreachable discovery URL must render the Offline badge"
    );

    // The inline discovery probe must report the failure without a reload.
    let req = logs_post!("/admin/integrations/collabora/test", &admin_headers, "");
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200, "discovery probe must answer inline");
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("Offline"),
        "discovery probe must report the offline status"
    );

    // Save the app-configs card.
    let form = "image_editor_max_mp=25&archive_compression=true&share_expiry_days=30";
    let req = logs_post!("/admin/integrations/apps", &admin_headers, form);
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200);
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("App configs saved"),
        "app-config success message must render"
    );

    let kv = sqlx::query("SELECT value_json FROM admin_kv WHERE key = 'app_configs'")
        .fetch_optional(&pool)
        .await
        .expect("query app configs kv");
    let json = kv
        .expect("app_configs row must exist")
        .get::<String, _>("value_json");
    assert!(json.contains("25"), "max megapixels must persist");
    assert!(
        json.contains("\"archive_compression\":true"),
        "compression flag must persist"
    );

    // Out-of-range values re-render the page with an error banner (F-4
    // class: a native form POST must never come back as raw JSON).
    let req = logs_post!(
        "/admin/integrations/apps",
        &admin_headers,
        "image_editor_max_mp=0&share_expiry_days=30"
    );
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200, "zero megapixels must re-render the page");
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("image_editor_max_mp must be between 1 and 100"),
        "the range error must render in the banner"
    );

    // Non-admin -> 403.
    let user_headers = vec![
        ("remote-user", "intuser"),
        ("remote-groups", "jcloud-users"),
    ];
    let req = logs_get!("/admin/integrations", &user_headers);
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 403, "plain user must be forbidden");
}

/// B6: composing a notification (broadcast and per-user), listing the
/// dispatch history, and deleting entries.
#[actix_web::test]
async fn admin_notifications_send_and_delete() {
    let dir = temp_data_dir("notifications");
    let pool = db::init_pool(dir.path()).await.expect("init pool");
    let mut config = my_jcloud::config::AppConfig::default();
    config.auth.proxy_mode = true;
    config.server.data_dir = dir.path().to_path_buf();
    my_jcloud::auth::users::create_user(
        &pool,
        &config,
        "logsadmin",
        "logsadmin@example.com",
        "admin",
    )
    .await
    .expect("create admin");
    my_jcloud::auth::users::create_user(
        &pool,
        &config,
        "notifuser",
        "notifuser@example.com",
        "user",
    )
    .await
    .expect("create plain user");

    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(actix_web::web::Data::new(pool.clone()))
            .app_data(actix_web::web::Data::new(config.clone()))
            .route(
                "/admin/notifications",
                actix_web::web::get().to(my_jcloud::web::admin::notifications::notifications_page),
            )
            .route(
                "/admin/notifications/send",
                actix_web::web::post().to(my_jcloud::web::admin::notifications::send_notification),
            )
            .route(
                "/admin/notifications/delete",
                actix_web::web::post()
                    .to(my_jcloud::web::admin::notifications::delete_notification),
            ),
    )
    .await;
    let admin_headers = logs_admin_headers();

    // Fresh page: empty history and the compose form.
    let req = logs_get!("/admin/notifications", &admin_headers);
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200);
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("No notifications sent yet"),
        "empty history must render the empty state"
    );
    assert!(
        body.contains("All active users"),
        "broadcast recipient option must render"
    );

    // Broadcast notification.
    let form =
        "title=Maintenance+window&body=The+server+reboots+at+02%3A00+UTC&level=warning&user_id=";
    let req = logs_post!("/admin/notifications/send", &admin_headers, form);
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200);
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("Notification sent"),
        "success message must render"
    );
    assert!(
        body.contains("Maintenance window"),
        "history must render the title"
    );

    let count_row = sqlx::query("SELECT COUNT(*) FROM user_notifications WHERE user_id IS NULL")
        .fetch_one(&pool)
        .await
        .expect("count broadcasts");
    let count: i64 = count_row.get(0);
    assert_eq!(count, 1, "broadcast row must be stored with NULL user_id");

    // Per-user notification.
    let user_id_row = sqlx::query("SELECT id FROM users WHERE username = 'notifuser'")
        .fetch_one(&pool)
        .await
        .expect("fetch user id");
    let user_id: String = user_id_row.get(0);
    let form = format!(
        "title=Quota+warning&body=Your+quota+is+80%25+used&level=alert&user_id={}",
        user_id
    );
    let req = logs_post!("/admin/notifications/send", &admin_headers, form);
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200);
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("notifuser"),
        "target user must render in the history"
    );

    // Unknown severity re-renders the page with an error banner (F-4 class).
    let req = logs_post!(
        "/admin/notifications/send",
        &admin_headers,
        "title=Maintenance+window&body=x&level=verbose"
    );
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(
        res.status(),
        200,
        "unknown severity must re-render the page"
    );
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("level must be info, warning or alert"),
        "the severity error must render in the banner"
    );

    // Delete the broadcast row.
    let id_row = sqlx::query("SELECT id FROM user_notifications WHERE user_id IS NULL")
        .fetch_one(&pool)
        .await
        .expect("fetch broadcast id");
    let id: String = id_row.get(0);
    let req = logs_post!(
        "/admin/notifications/delete",
        &admin_headers,
        format!("id={}", id)
    );
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 200);
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("Notification deleted"),
        "success message must render"
    );
    assert!(
        !body.contains("Maintenance window"),
        "deleted row must leave the history"
    );

    // Deleting a missing row re-renders with an error banner (F-4 class).
    let req = logs_post!(
        "/admin/notifications/delete",
        &admin_headers,
        "id=does-not-exist"
    );
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(
        res.status(),
        200,
        "missing notification must re-render the page"
    );
    let body = String::from_utf8(actix_web::test::read_body(res).await.to_vec()).expect("utf8");
    assert!(
        body.contains("notification not found"),
        "the not-found error must render in the banner"
    );

    // Non-admin -> 403.
    let user_headers = vec![
        ("remote-user", "notifuser"),
        ("remote-groups", "jcloud-users"),
    ];
    let req = logs_get!("/admin/notifications", &user_headers);
    let res = actix_web::test::call_service(&app, req).await;
    assert_eq!(res.status(), 403, "plain user must be forbidden");
}
