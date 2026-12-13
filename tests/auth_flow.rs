use std::net::SocketAddr;
use std::path::PathBuf;

use actix_web::{App, HttpResponse, HttpServer, Responder, web};
use my_jcloud::auth::extractor::AuthenticatedUser;
use my_jcloud::{auth, config, db};
use serde_json::json;

fn temp_data_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("my-jcloud-test-{}-{}", name, std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp data dir");
    dir
}

/// Minimal dependency-free HTTP client over a raw TCP socket.
async fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let mut request = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    if !body.is_empty() {
        request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream.write_all(request.as_bytes()).await.expect("write request");

    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.expect("read response");
    let text = String::from_utf8_lossy(&response);

    let status_line = text
        .split("\r\n")
        .next()
        .expect("status line")
        .split_whitespace()
        .nth(1)
        .unwrap_or("0")
        .parse::<u16>()
        .unwrap_or(0);
    let body = text.split("\r\n\r\n").nth(1).unwrap_or_default().to_string();
    (status_line, body)
}

fn test_config(data_dir: PathBuf) -> config::AppConfig {
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir;
    cfg.server.external_url = "http://jcloud.test".to_string();
    cfg
}

/// Full Login Flow v2 handshake: start -> browser approval (simulated
/// Authelia headers) -> poll returns app password -> session consumed.
#[actix_web::test]
async fn login_flow_v2_end_to_end() {
    let data_dir = temp_data_dir("login-flow");
    let cfg = test_config(data_dir.clone());
    let pool = db::init_pool(&data_dir).await.expect("init pool");
    let pool_for_checks = pool.clone();

    let server = HttpServer::new(move || {
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(cfg.clone()))
            .service(auth::login_flow::login_v2_start)
            .service(auth::login_flow::login_v2_browser)
            .service(auth::login_flow::login_v2_poll)
    })
    .bind("127.0.0.1:0")
    .expect("bind");
    let addr = *server.addrs().first().expect("addr");
    let handle = actix_web::rt::spawn(server.run());
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    // 1. Client starts the flow.
    let (status, body) = http_request(
        addr,
        "POST",
        "/index.php/login/v2",
        &[("User-Agent", "Nextcloud Desktop Test")],
        "",
    )
    .await;
    assert_eq!(status, 200, "start: {body}");
    let start: serde_json::Value = serde_json::from_str(&body).expect("start json");
    let login_url = start["login"].as_str().expect("login url");
    let poll_token = start["poll"]["token"].as_str().expect("poll token").to_string();
    assert!(login_url.contains("loginToken="), "login url: {login_url}");

    // 2. Poll before browser approval -> pending payload.
    let (status, body) = http_request(
        addr,
        "POST",
        "/index.php/login/v2/poll",
        &[("Content-Type", "application/json")],
        &format!(r#"{{"token":"{poll_token}"}}"#),
    )
    .await;
    assert_eq!(status, 200, "pending poll: {body}");
    let pending: serde_json::Value = serde_json::from_str(&body).expect("pending json");
    assert!(pending["poll"]["token"].is_string(), "pending poll payload: {pending}");

    // 3. Browser approval with simulated Authelia headers.
    let token_param = login_url
        .split("loginToken=")
        .nth(1)
        .expect("loginToken query param");
    let (status, body) = http_request(
        addr,
        "GET",
        &format!("/index.php/login/v2?loginToken={token_param}"),
        &[
            ("Remote-User", "alice"),
            ("Remote-Email", "alice@example.com"),
            ("Remote-Groups", "jcloud-admins"),
        ],
        "",
    )
    .await;
    assert_eq!(status, 200, "browser approval: {body}");
    assert!(body.contains("Signed in as"), "approval page: {body}");

    // 4. Poll after approval -> app password delivered once.
    let (status, body) = http_request(
        addr,
        "POST",
        "/index.php/login/v2/poll",
        &[("Content-Type", "application/json")],
        &format!(r#"{{"token":"{poll_token}"}}"#),
    )
    .await;
    assert_eq!(status, 200, "final poll: {body}");
    let result: serde_json::Value = serde_json::from_str(&body).expect("final json");
    assert_eq!(result["server"], "http://jcloud.test");
    assert_eq!(result["loginName"], "alice");
    let app_password = result["appPassword"].as_str().expect("app password");
    assert_eq!(app_password.matches('-').count(), 4, "app password format: {app_password}");

    // 5. Session consumed: second poll -> 404.
    let (status, _) = http_request(
        addr,
        "POST",
        "/index.php/login/v2/poll",
        &[("Content-Type", "application/json")],
        &format!(r#"{{"token":"{poll_token}"}}"#),
    )
    .await;
    assert_eq!(status, 404, "second poll should 404");

    // 6. User auto-provisioned with admin role (in admin group), quota,
    //    and on-disk directories.
    let user = auth::users::get_user_by_username(&pool_for_checks, "alice")
        .await
        .expect("query user")
        .expect("alice exists");
    assert_eq!(user.role, "admin");
    assert_eq!(user.email, "alice@example.com");
    assert_eq!(user.quota_bytes, 25i64 * 1024 * 1024 * 1024);
    assert!(data_dir.join("users/alice/files").is_dir());
    assert!(data_dir.join("users/alice/uploads").is_dir());
    assert!(data_dir.join("users/alice/trashbin").is_dir());

    // The stored app password hash must verify against the plaintext.
    let hashes: Vec<String> = sqlx::query_scalar(
        "SELECT token_hash FROM app_passwords WHERE user_id = ?",
    )
    .bind(&user.id)
    .fetch_all(&pool_for_checks)
    .await
    .expect("query app passwords");
    assert_eq!(hashes.len(), 1);
    assert!(auth::app_passwords::verify_app_password(app_password, &hashes[0]));

    handle.abort();
    std::fs::remove_dir_all(&data_dir).ok();
}

/// Header-auth extractor: auto-provisions a regular user and exposes it
/// to protected handlers.
#[actix_web::get("/whoami")]
async fn whoami(user: AuthenticatedUser) -> impl Responder {
    HttpResponse::Ok().json(json!({
        "username": user.username,
        "role": user.role,
        "quota_bytes": user.quota_bytes,
    }))
}

#[actix_web::test]
async fn header_auth_extractor_provisions_user() {
    let data_dir = temp_data_dir("header-auth");
    let cfg = test_config(data_dir.clone());
    let pool = db::init_pool(&data_dir).await.expect("init pool");

    let app = actix_web::test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(cfg))
            .service(whoami),
    )
    .await;

    let req = actix_web::test::TestRequest::get().uri("/whoami")
        .insert_header(("Remote-User", "bob"))
        .insert_header(("Remote-Email", "bob@example.com"))
        .to_request();
    let resp = actix_web::test::call_service(&app, req).await;
    assert_eq!(resp.status(), 200);

    let bytes = actix_web::test::read_body(resp).await;
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json body");
    assert_eq!(body["username"], "bob");
    assert_eq!(body["role"], "user"); // no admin group header
    assert_eq!(body["quota_bytes"], 25i64 * 1024 * 1024 * 1024);

    // A second request must not duplicate the user.
    let req = actix_web::test::TestRequest::get().uri("/whoami")
        .insert_header(("Remote-User", "bob"))
        .to_request();
    let resp = actix_web::test::call_service(&app, req).await;
    assert_eq!(resp.status(), 200);

    // Missing identity -> 401.
    let req = actix_web::test::TestRequest::get().uri("/whoami").to_request();
    let resp = actix_web::test::call_service(&app, req).await;
    assert_eq!(resp.status(), 401);

    // Suspended user -> 403.
    sqlx::query("UPDATE users SET status = 'suspended' WHERE username = 'bob'")
        .execute(&pool)
        .await
        .expect("suspend bob");
    let req = actix_web::test::TestRequest::get().uri("/whoami")
        .insert_header(("Remote-User", "bob"))
        .to_request();
    let resp = actix_web::test::call_service(&app, req).await;
    assert_eq!(resp.status(), 403);

    std::fs::remove_dir_all(&data_dir).ok();
}

/// Basic-auth verification against app_passwords (WebDAV path).
#[actix_web::test]
async fn basic_auth_against_app_passwords() {
    let data_dir = temp_data_dir("basic-auth");
    let cfg = test_config(data_dir.clone());
    let pool = db::init_pool(&data_dir).await.expect("init pool");

    let user = auth::users::create_user(&pool, &cfg, "carol", "carol@example.com", "user")
        .await
        .expect("create carol");

    let (_id, plain) = auth::app_passwords::create_app_password(&pool, &user.id, "Test Device")
        .await
        .expect("create app password");

    // Correct credentials resolve to the user id.
    let verified = auth::app_passwords::verify_basic_auth(&pool, "carol", &plain)
        .await
        .expect("verify basic auth");
    assert_eq!(verified, user.id);

    // Wrong password rejected.
    let err = auth::app_passwords::verify_basic_auth(&pool, "carol", "WRONG-PASSWORD")
        .await
        .expect_err("wrong password must fail");
    assert!(matches!(err, my_jcloud::error::AppError::Unauthorized(_)));

    // Unknown user rejected.
    let err = auth::app_passwords::verify_basic_auth(&pool, "dave", &plain)
        .await
        .expect_err("unknown user must fail");
    assert!(matches!(err, my_jcloud::error::AppError::Unauthorized(_)));

    std::fs::remove_dir_all(&data_dir).ok();
}