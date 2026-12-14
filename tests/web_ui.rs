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
            .service(web::resource("/s/{token}/download").route(web::get().to(ui::share::download)).route(web::post().to(ui::share::download)))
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

/// The web upload form sends the chosen file's `lastModified` alongside the
/// bytes; the server must restore it so `ls -l` shows the source timestamp
/// rather than the upload clock.
#[actix_web::test]
async fn upload_preserves_mtime() {
    let data_dir = temp_data_dir("upload-mtime");
    let server = spawn_server(data_dir.clone()).await;

    let boundary = "----jcloudtestboundary";
    let mut multipart: Vec<u8> = Vec::new();
    multipart.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"dir\"\r\n\r\n\r\n").as_bytes(),
    );
    // 1600000000 = 2020-09-13T08:26:40Z, as File.lastModified/1000.
    multipart.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"mtime\"\r\n\r\n1600000000\r\n").as_bytes(),
    );
    multipart.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"stamped.txt\"\r\nContent-Type: text/plain\r\n\r\n"
        )
        .as_bytes(),
    );
    multipart.extend_from_slice(b"old but real");
    multipart.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let (status, _) = http(
        server.addr,
        "POST",
        "/files/upload",
        &[
            ("Remote-User".to_string(), "upman".to_string()),
            (
                "Content-Type".to_string(),
                format!("multipart/form-data; boundary={boundary}"),
            ),
        ],
        &multipart,
    )
    .await;
    assert_eq!(status, 200, "upload");

    let uploaded = data_dir.join("users/upman/files/stamped.txt");
    assert!(uploaded.is_file(), "file written to disk");
    let meta = std::fs::metadata(&uploaded).expect("uploaded file");
    let expected = std::time::SystemTime::UNIX_EPOCH
        + std::time::Duration::from_secs(1_600_000_000);
    assert_eq!(
        meta.modified().expect("mtime"),
        expected,
        "upload must restore the client-reported mtime"
    );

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
/// Public shares with a password and/or an expiry date: both are persisted
/// on creation and enforced on download (403 / 410).
#[actix_web::test]
async fn share_password_and_expiry() {
    let data_dir = temp_data_dir("share-protect");
    let server = spawn_server(data_dir.clone()).await;
    let h = headers("sharer", "sharer@example.com");

    // mkdir + upload a file to share.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/mkdir",
        &h,
        &form_body(&[("dir", ""), ("name", "Lockers")]),
    )
    .await;
    assert_eq!(status, 200, "mkdir");

    let boundary = "----jcloudtestboundary";
    let mut multipart: Vec<u8> = Vec::new();
    multipart.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"dir\"\r\n\r\nLockers\r\n").as_bytes(),
    );
    multipart.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"lock.txt\"\r\nContent-Type: text/plain\r\n\r\n"
        )
        .as_bytes(),
    );
    multipart.extend_from_slice(b"open sesame");
    multipart.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/upload",
        &[
            ("Remote-User".to_string(), "sharer".to_string()),
            (
                "Content-Type".to_string(),
                format!("multipart/form-data; boundary={boundary}"),
            ),
        ],
        &multipart,
    )
    .await;
    assert_eq!(status, 200, "upload");

    // Share A: password-protected, no expiry.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/share",
        &h,
        &form_body(&[("file", "Lockers/lock.txt"), ("password", "s3cret")]),
    )
    .await;
    assert_eq!(status, 200, "password share created");

    // Share B: expiry only (date in the past).
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/share",
        &h,
        &form_body(&[("file", "Lockers/lock.txt"), ("expires", "2020-01-01")]),
    )
    .await;
    assert_eq!(status, 200, "expiry share created");

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT token, password_hash, expires_at FROM public_shares ORDER BY rowid",
    )
    .fetch_all(&pool)
    .await
    .expect("share rows");
    assert_eq!(rows.len(), 2, "two shares");
    let (token_a, hash_a, exp_a) = &rows[0];
    let (token_b, hash_b, exp_b) = &rows[1];
    assert!(hash_a.is_some(), "share A password_hash persisted");
    assert!(exp_a.is_none(), "share A has no expiry");
    assert!(hash_b.is_none(), "share B has no password");
    assert!(
        exp_b.as_deref().unwrap_or("").starts_with("2020-01-01T23:59:59Z"),
        "share B expiry stored end-of-day UTC: {exp_b:?}"
    );

    // Landing page for the password share shows the unlock form.
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{token_a}"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "password share page");
    assert!(
        String::from_utf8_lossy(&body).contains("password"),
        "landing page prompts for password"
    );

    // Download without password -> 403; wrong password -> 403.
    let (status, _) = http(
        server.addr,
        "GET",
        &format!("/s/{token_a}/download"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 403, "password required -> 403");
    let (status, _) = http(
        server.addr,
        "GET",
        &format!("/s/{token_a}/download?password=wrong"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 403, "wrong password -> 403");

    // Correct password via query parameter -> 200 + content.
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{token_a}/download?password=s3cret"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "correct password -> 200");
    assert_eq!(body, b"open sesame", "shared content");

    // Correct password via POST form (the landing-page flow) -> 200.
    let (status, body) = http(
        server.addr,
        "POST",
        &format!("/s/{token_a}/download"),
        &h,
        &form_body(&[("password", "s3cret")]),
    )
    .await;
    assert_eq!(status, 200, "POST form password -> 200");
    assert_eq!(body, b"open sesame", "shared content via POST");

    // Expired share: landing page says so, download is 410 Gone.
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{token_b}"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "expired share page");
    assert!(
        String::from_utf8_lossy(&body).contains("expired"),
        "landing page marks expiry"
    );
    let (status, _) = http(
        server.addr,
        "GET",
        &format!("/s/{token_b}/download"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 410, "expired share download -> 410");

    server._handle.abort();
    std::fs::remove_dir_all(&data_dir).ok();
}

/// D7 on the web UI: `/files/download` honors byte ranges (206 + exact
/// slice, 416 for unsatisfiable ranges) and advertises Accept-Ranges.
#[actix_web::test]
async fn web_download_ranges() {
    let data_dir = temp_data_dir("web-ranges");
    let server = spawn_server(data_dir.clone()).await;

    // Seed the user's files tree directly on disk (the download handler
    // reads from disk; no index row required).
    let files = data_dir.join("users/rangeman/files");
    std::fs::create_dir_all(&files).expect("files dir");
    std::fs::write(files.join("range.bin"), (b'0'..=b'9').collect::<Vec<u8>>()).expect("write");

    let h = headers("rangeman", "rangeman@example.com");

    // Closed range -> 206 + exact slice.
    let mut h_range = h.clone();
    h_range.push(("Range".to_string(), "bytes=2-4".to_string()));
    let (status, body) = http(
        server.addr,
        "GET",
        "/files/download?file=range.bin",
        &h_range,
        b"",
    )
    .await;
    assert_eq!(status, 206, "closed range");
    assert_eq!(body, &b"234"[..], "closed range body");

    // Suffix range -> last N bytes.
    let mut h_suffix = h.clone();
    h_suffix.push(("Range".to_string(), "bytes=-3".to_string()));
    let (status, body) = http(
        server.addr,
        "GET",
        "/files/download?file=range.bin",
        &h_suffix,
        b"",
    )
    .await;
    assert_eq!(status, 206, "suffix range");
    assert_eq!(body, &b"789"[..], "suffix range body");

    // Unsatisfiable range -> 416.
    let mut h_bad = h.clone();
    h_bad.push(("Range".to_string(), "bytes=50-60".to_string()));
    let (status, _) = http(
        server.addr,
        "GET",
        "/files/download?file=range.bin",
        &h_bad,
        b"",
    )
    .await;
    assert_eq!(status, 416, "unsatisfiable range");

    server._handle.abort();
    std::fs::remove_dir_all(&data_dir).ok();
}
