use std::net::SocketAddr;

use actix_web::{App, HttpServer};
use my_jcloud::{api, config, db};
use tempfile::{Builder, TempDir};

/// Minimal dependency-free HTTP GET over a raw TCP socket.
/// Returns (status_code, body).
async fn http_get(addr: SocketAddr, path: &str) -> (u16, String) {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write request");

    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("read response");

    let text = String::from_utf8_lossy(&response);
    let mut lines = text.split("\r\n");
    let status_line = lines
        .next()
        .expect("status line")
        .split_whitespace()
        .nth(1)
        .unwrap_or("0")
        .parse::<u16>()
        .unwrap_or(0);
    let body = text
        .split("\r\n\r\n")
        .nth(1)
        .unwrap_or_default()
        .trim_start_matches("Transfer-Encoding: chunked\r\n")
        .to_string();
    (status_line, body)
}

fn temp_data_dir(name: &str) -> TempDir {
    Builder::new()
        .prefix(&format!("my-jcloud-test-{name}-"))
        .tempdir()
        .expect("create temp data dir")
}

/// Integration test: boot a real server against a tempdir SQLite instance
/// and verify `/healthz` and `/status.php` responses.
#[actix_web::test]
async fn discovery_endpoints_over_tempdir_database() {
    let data_dir = temp_data_dir("discovery");
    let pool = db::init_pool(data_dir.path()).await.expect("init pool");

    // Verify the pool actually works.
    db::check_connectivity(&pool)
        .await
        .expect("db connectivity");

    // Verify the startup pragmas took effect (WAL journal mode).
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode;")
        .fetch_one(&pool)
        .await
        .expect("query journal_mode");
    assert_eq!(mode, "wal");

    // Start a real HTTP server on an ephemeral port.
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.path().to_path_buf();
    let server = HttpServer::new(move || {
        App::new()
            .app_data(actix_web::web::Data::new(pool.clone()))
            .app_data(actix_web::web::Data::new(cfg.clone()))
            .service(api::status::healthz)
            .service(api::status::status_php)
            .service(api::status::walled_garden_probe)
    })
    .bind("127.0.0.1:0")
    .expect("bind ephemeral port");

    let addr: SocketAddr = *server.addrs().first().expect("one bound address");

    // The HttpServer factory is !Send, so run it on the current (single-threaded)
    // actix runtime instead of tokio::spawn.
    let handle = actix_web::rt::spawn(server.run());
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    let (status, body) = http_get(addr, "/healthz").await;
    assert_eq!(status, 200, "healthz status");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).expect("healthz json"),
        serde_json::json!({"status": "ok"})
    );

    let (status, body) = http_get(addr, "/status.php").await;
    assert_eq!(status, 200, "status.php status");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).expect("status php json"),
        serde_json::json!({
            "installed": true,
            "maintenance": false,
            "needsDbUpgrade": false,
            "version": "33.0.0.1",
            "versionstring": "33.0.0",
            "edition": "",
            "productname": "my-jcloud",
            "extendedSupport": false,
        })
    );

    // The walled-garden probe must answer `204 + empty body`: the
    // official clients treat anything else as "walled" and gate every
    // upload with NO_NETWORK_CONNECTION before sending a byte (the
    // Android IRL test of 2026-12-29 failed all uploads on the 404
    // this route used to get from the unknown-path fallback).
    let (status, body) = http_get(addr, "/index.php/204").await;
    assert_eq!(status, 204, "walled-garden probe status");
    assert!(body.trim().is_empty(), "walled-garden probe body");

    handle.abort();
}

/// Unit tests for the configuration loader: defaults and MYJCLOUD_* overrides.
#[test]
fn config_defaults_and_env_overrides() {
    unsafe {
        std::env::remove_var("MYJCLOUD_SERVER__PORT");
        std::env::remove_var("MYJCLOUD_AUTH__PROXY_MODE");
    }

    let cfg = config::AppConfig::load(None).expect("load default config");
    assert_eq!(cfg.server.port, 8080);
    assert_eq!(cfg.server.bind_address, "0.0.0.0");
    assert_eq!(cfg.auth.default_quota_gb, 25);
    assert_eq!(cfg.auth.admin_group, "jcloud-admins");
    assert!(cfg.ssh_rsync.enabled);
    assert_eq!(cfg.ssh_rsync.port, 2222);
    assert_eq!(cfg.retention.default_archive_days, 90);

    unsafe {
        std::env::set_var("MYJCLOUD_SERVER__PORT", "9999");
        std::env::set_var("MYJCLOUD_AUTH__PROXY_MODE", "false");
    }
    let cfg2 = config::AppConfig::load(None).expect("load env-overridden config");
    assert_eq!(cfg2.server.port, 9999);
    assert!(!cfg2.auth.proxy_mode);

    unsafe {
        std::env::remove_var("MYJCLOUD_SERVER__PORT");
        std::env::remove_var("MYJCLOUD_AUTH__PROXY_MODE");
    }
}

/// Unit test: --config argument parsing.
#[test]
fn parses_config_argument() {
    use std::path::Path;
    assert_eq!(
        config::parse_config_arg(vec![
            "my-jcloud".to_string(),
            "--config".to_string(),
            "/tmp/custom.toml".to_string()
        ])
        .unwrap(),
        Some(Path::new("/tmp/custom.toml").to_path_buf())
    );
    assert_eq!(
        config::parse_config_arg(vec![
            "my-jcloud".to_string(),
            "--config=/etc/jcloud.toml".to_string()
        ])
        .unwrap(),
        Some(Path::new("/etc/jcloud.toml").to_path_buf())
    );
    assert_eq!(
        config::parse_config_arg(vec!["my-jcloud".to_string()]).unwrap(),
        None
    );
    // triage E9: flag present, value missing or empty → error, not a silent
    // fallback to the defaults.
    assert!(
        config::parse_config_arg(vec!["my-jcloud".to_string(), "--config".to_string()]).is_err()
    );
    assert!(config::parse_config_arg(vec!["--config=".to_string()]).is_err());
}
