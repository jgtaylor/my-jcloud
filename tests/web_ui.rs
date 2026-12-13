use std::net::SocketAddr;
use std::path::PathBuf;

use actix_web::{App, HttpServer, web};
use my_jcloud::{auth, config, db};
use my_jcloud::web as ui;

fn temp_data_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("my-jcloud-web-{}-{}", name, std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp data dir");
    dir
}

/// Dependency-free HTTP client over raw TCP.
async fn http<K: AsRef<str>, V: AsRef<str>>(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(K, V)],
    body: &[u8],
) -> (u16, Vec<u8>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{}: {}\r\n", name.as_ref(), value.as_ref()));
    }
    request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await.expect("write request");
    if !body.is_empty() {
        stream.write_all(body).await.expect("write body");
    }

    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.expect("read response");
    let status = String::from_utf8_lossy(&response)
        .split("\r\n")
        .next()
        .expect("status line")
        .split_whitespace()
        .nth(1)
        .unwrap_or("0")
        .parse::<u16>()
        .unwrap_or(0);
    let sep = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .unwrap_or(response.len());
    (status, response[sep..].to_vec())
}

struct TestServer {
    addr: SocketAddr,
    data_dir: PathBuf,
    _handle: tokio::task::JoinHandle<std::io::Result<()>>,
}

async fn spawn_server(data_dir: PathBuf) -> TestServer {
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.clone();
    cfg.server.external_url = "http://jcloud.test".to_string();
    let pool = db::init_pool(&data_dir).await.expect("init pool");

    let server = HttpServer::new(move || {
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(cfg.clone()))
            .service(my_jcloud::api::status::healthz)
            .service(web::resource("/").route(web::get().to(|| async { web::Redirect::to("/files") })))
            .service(web::resource("/files").route(web::get().to(ui::files::list)))
            .service(web::resource("/files/download").route(web::get().to(ui::files::download)))
            .service(web::resource("/files/mkdir").route(web::post().to(ui::files::mkdir)))
            .service(web::resource("/files/upload").route(web::post().to(ui::files::upload)))
            .service(web::resource("/files/delete").route(web::post().to(ui::files::delete)))
            .service(web::resource("/files/share").route(web::post().to(ui::files::create_share)))
            .service(web::resource("/files/share-dismiss").route(web::post().to(ui::files::dismiss_share)))
            .service(web::resource("/s/{token}").route(web::get().to(ui::share::show)))
            .service(web::resource("/s/{token}/download").route(web::get().to(ui::share::download)))
            .service(web::resource("/settings").route(web::get().to(ui::settings::show)))
            .service(web::resource("/settings/app-password").route(web::post().to(ui::settings::create_app_password)))
            .service(web::resource("/settings/ssh-key").route(web::post().to(ui::settings::add_ssh_key)))
            .service(web::resource("/settings/ssh-key-delete").route(web::post().to(ui::settings::delete_ssh_key)))
            .service(web::resource("/admin").route(web::get().to(ui::admin::dashboard)))
            .service(web::resource("/admin/user").route(web::post().to(ui::admin::create_user)))
            .service(web::resource("/admin/offboard").route(web::post().to(ui::admin::offboard)))
            .service(web::resource("/admin/onboard").route(web::post().to(ui::admin::onboard)))
            .service(web::resource("/admin/reindex").route(web::post().to(ui::admin::reindex)))
    })
    .bind("127.0.0.1:0")
    .expect("bind");
    let addr = *server.addrs().first().expect("addr");
    let handle = actix_web::rt::spawn(server.run());
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    TestServer {
        addr,
        data_dir,
        _handle: handle,
    }
}

fn headers(user: &str, email: &str) -> Vec<(String, String)> {
    vec![
        ("Remote-User".to_string(), user.to_string()),
        ("Remote-Email".to_string(), email.to_string()),
        (
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        ),
    ]
}

fn form_body(pairs: &[(&str, &str)]) -> Vec<u8> {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", k, v))
        .collect::<Vec<_>>()
        .join("&")
        .into_bytes()
}

/// File browser, mkdir, upload, download round trip over header auth.
#[actix_web::test]
async fn file_browser_flow() {
    let data_dir = temp_data_dir("browser");
    let server = spawn_server(data_dir.clone()).await;
    let h = headers("browser", "browser@example.com");

    // File browser renders for a header-authenticated user.
    let (status, body) = http(server.addr, "GET", "/files", &h, b"").await;
    assert_eq!(status, 200, "GET /files");
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("Files"), "page rendered");
    assert!(html.contains("browser"), "user shown");

    // Create a folder.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/mkdir",
        &h,
        &form_body(&[("dir", ""), ("name", "Reports")]),
    )
    .await;
    assert_eq!(status, 200, "mkdir");
    assert!(data_dir
        .join("users/browser/files/Reports")
        .is_dir(), "folder created on disk");

    // Upload a file into it (multipart).
    let boundary = "----jcloudtestboundary";
    let mut multipart: Vec<u8> = Vec::new();
    multipart.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"dir\"\r\n\r\nReports\r\n").as_bytes(),
    );
    multipart.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"quarter.txt\"\r\nContent-Type: text/plain\r\n\r\n"
        )
        .as_bytes(),
    );
    multipart.extend_from_slice(b"Q3 numbers look good");
    multipart.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let (status, _) = http(
        server.addr,
        "POST",
        "/files/upload",
        &[
            (
                "Remote-User".to_string(),
                "browser".to_string(),
            ),
            (
                "Content-Type".to_string(),
                format!("multipart/form-data; boundary={boundary}"),
            ),
        ],
        &multipart,
    )
    .await;
    assert_eq!(status, 200, "upload");
    let uploaded = data_dir.join("users/browser/files/Reports/quarter.txt");
    assert!(uploaded.is_file(), "file written to disk");
    assert_eq!(std::fs::read(&uploaded).unwrap(), b"Q3 numbers look good");

    // Download it back through the UI.
    let (status, body) = http(
        server.addr,
        "GET",
        "/files/download?file=Reports%2Fquarter.txt",
        &h,
        b"",
    )
    .await;
    assert_eq!(status, 200, "download");
    assert_eq!(body, b"Q3 numbers look good");

    // Share the file; fetch the public link.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/share",
        &h,
        &form_body(&[("file", "Reports/quarter.txt")]),
    )
    .await;
    assert_eq!(status, 200, "share created");
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let token: String = sqlx::query_scalar("SELECT token FROM public_shares")
        .fetch_one(&pool)
        .await
        .expect("share row");

    let (status, body) = http(server.addr, "GET", &format!("/s/{token}"), &[] as &[(&str, &str)], b"").await;
    assert_eq!(status, 200, "share page (public)");
    assert!(String::from_utf8_lossy(&body).contains("quarter.txt"));

    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{token}/download"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "share download");
    assert_eq!(body, b"Q3 numbers look good");

    // Delete the file.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/delete",
        &h,
        &form_body(&[("dir", "Reports"), ("name", "quarter.txt")]),
    )
    .await;
    assert_eq!(status, 200, "delete");
    assert!(!uploaded.exists(), "file removed");

    // Unauthenticated access is rejected.
    let (status, _) = http(server.addr, "GET", "/files", &[] as &[(&str, &str)], b"").await;
    assert_eq!(status, 401, "no credentials");

    server._handle.abort();
    std::fs::remove_dir_all(&data_dir).ok();
}

/// Settings: generate app passwords and manage SSH keys.
#[actix_web::test]
async fn settings_flow() {
    let data_dir = temp_data_dir("settings");
    let server = spawn_server(data_dir.clone()).await;
    let h = headers("settling", "settling@example.com");

    let (status, _) = http(server.addr, "POST", "/settings/app-password", &h, &form_body(&[("device_name", "Laptop")])).await;
    assert_eq!(status, 200, "app password generated");

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM app_passwords")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(count, 1, "app password stored");

    let (status, _) = http(
        server.addr,
        "POST",
        "/settings/ssh-key",
        &h,
        &form_body(&[("title", "workstation"), ("public_key", "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GkUL")]),
    )
    .await;
    assert_eq!(status, 200, "ssh key added");

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ssh_keys")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(count, 1, "ssh key stored");

    server._handle.abort();
    std::fs::remove_dir_all(&data_dir).ok();
}

/// Admin dashboard: onboarding, reindex, offboarding, and role enforcement.
#[actix_web::test]
async fn admin_flow() {
    let data_dir = temp_data_dir("admin");
    let server = spawn_server(data_dir.clone()).await;
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    // Seed an admin user.
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.clone();
    let admin = auth::users::create_user(&pool, &cfg, "overlord", "overlord@example.com", "admin")
        .await
        .expect("admin");
    let h = headers("overlord", "overlord@example.com");
    let _ = admin;

    let (status, body) = http(server.addr, "GET", "/admin", &h, b"").await;
    assert_eq!(status, 200, "admin dashboard");
    assert!(String::from_utf8_lossy(&body).contains("overlord"));

    // Onboard a user through the dashboard.
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/user",
        &h,
        &form_body(&[("username", "newbie"), ("email", "newbie@example.com"), ("quota_gb", "7")]),
    )
    .await;
    assert_eq!(status, 200, "create user");
    let quota: i64 = sqlx::query_scalar("SELECT quota_bytes FROM users WHERE username = 'newbie'")
        .fetch_one(&pool)
        .await
        .expect("quota");
    assert_eq!(quota, 7 * 1024 * 1024 * 1024, "quota applied");

    // Re-index.
    let (status, body) = http(server.addr, "POST", "/admin/reindex", &h, b"").await;
    assert_eq!(status, 200, "reindex");
    assert!(String::from_utf8_lossy(&body).contains("re-indexed"));

    // Non-admin is forbidden.
    let plain = headers("newbie", "newbie@example.com");
    let (status, _) = http(server.addr, "GET", "/admin", &plain, b"").await;
    assert_eq!(status, 403, "non-admin forbidden");

    // Offboard the new user: archive stored + status flipped.
    let user_id: String = sqlx::query_scalar("SELECT id FROM users WHERE username = 'newbie'")
        .fetch_one(&pool)
        .await
        .expect("id");
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/offboard",
        &h,
        &form_body(&[("id", &user_id)]),
    )
    .await;
    assert_eq!(status, 200, "offboard");
    let status_row: String =
        sqlx::query_scalar("SELECT status FROM users WHERE id = ?")
            .bind(&user_id)
            .fetch_one(&pool)
            .await
            .expect("status");
    assert_eq!(status_row, "offboarded");
    let archives = data_dir.join("archives");
    assert!(archives.is_dir() && std::fs::read_dir(archives).unwrap().count() == 1, "archive stored");

    // Re-enable.
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/onboard",
        &h,
        &form_body(&[("id", &user_id)]),
    )
    .await;
    assert_eq!(status, 200, "onboard");
    let status_row: String =
        sqlx::query_scalar("SELECT status FROM users WHERE id = ?")
            .bind(&user_id)
            .fetch_one(&pool)
            .await
            .expect("status");
    assert_eq!(status_row, "active");

    server._handle.abort();
    std::fs::remove_dir_all(&data_dir).ok();
}