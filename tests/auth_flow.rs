use std::{net::SocketAddr, path::PathBuf};

use actix_web::{App, HttpResponse, HttpServer, Responder, web};
use my_jcloud::{auth, auth::extractor::AuthenticatedUser, config, db, web as ui};
use serde_json::json;
use tempfile::{Builder, TempDir};

fn temp_data_dir(name: &str) -> TempDir {
    Builder::new()
        .prefix(&format!("my-jcloud-test-{name}-"))
        .tempdir()
        .expect("create temp data dir")
}

/// Minimal dependency-free HTTP client over a raw TCP socket.
async fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    if !body.is_empty() {
        request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    request.push_str("\r\n");
    request.push_str(body);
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

    let status_line = text
        .split("\r\n")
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
        .to_string();
    (status_line, body)
}

fn test_config(data_dir: PathBuf) -> config::AppConfig {
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir;
    cfg.server.external_url = "http://jcloud.test".to_string();
    // The tests simulate the Caddy + Authelia deployment: header auth must
    // be explicitly enabled now that it defaults to off (SEC-ARCH #4).
    cfg.auth.proxy_mode = true;
    cfg
}

/// Full Login Flow v2 handshake: start -> browser approval (simulated
/// Authelia headers) -> poll returns app password -> session consumed.
#[actix_web::test]
async fn login_flow_v2_end_to_end() {
    let data_dir = temp_data_dir("login-flow");
    let cfg = test_config(data_dir.path().to_path_buf());
    let pool = db::init_pool(data_dir.path()).await.expect("init pool");
    let pool_for_checks = pool.clone();
    let login_throttle = auth::rate_limit::LoginThrottle::default();

    let server = HttpServer::new(move || {
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(cfg.clone()))
            .app_data(web::Data::new(login_throttle.clone()))
            .service(auth::login_flow::login_v2_start)
            .service(auth::login_flow::login_v2_browser)
            .service(auth::login_flow::login_v2_browser_path)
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
    let poll_token = start["poll"]["token"]
        .as_str()
        .expect("poll token")
        .to_string();
    assert!(
        login_url.contains("/index.php/login/v2/flow/"),
        "path-style login url: {login_url}"
    );

    // 2. Poll before browser approval -> real Nextcloud semantics: 404 with
    //    an empty body (client retries on the status code).
    let (status, body) = http_request(
        addr,
        "POST",
        "/index.php/login/v2/poll",
        &[("Content-Type", "application/json")],
        &format!(r#"{{"token":"{poll_token}"}}"#),
    )
    .await;
    assert_eq!(status, 404, "pending poll: {body}");
    assert!(
        body.trim().is_empty(),
        "pending poll body must be empty: {body}"
    );

    // 3. Browser approval with simulated Authelia headers, using the
    //    path-style URL the client was handed.
    let flow_path = login_url
        .split_once("/index.php/")
        .map(|(_, rest)| format!("/index.php/{rest}"))
        .expect("login url contains a path");
    let (status, body) = http_request(
        addr,
        "GET",
        &flow_path,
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
    assert_eq!(
        app_password.matches('-').count(),
        4,
        "app password format: {app_password}"
    );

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
    assert!(data_dir.path().join("users/alice/files").is_dir());
    assert!(data_dir.path().join("users/alice/uploads").is_dir());
    assert!(data_dir.path().join("users/alice/trashbin").is_dir());

    // The stored app password hash must verify against the plaintext.
    let hashes: Vec<String> =
        sqlx::query_scalar("SELECT token_hash FROM app_passwords WHERE user_id = ?")
            .bind(&user.id)
            .fetch_all(&pool_for_checks)
            .await
            .expect("query app passwords");
    assert_eq!(hashes.len(), 1);
    assert!(auth::app_passwords::verify_app_password(
        app_password,
        &hashes[0]
    ));

    handle.abort();
}

/// iOS-shaped Login Flow v2: the start response hands out a path-style
/// login URL with 128-char tokens, and the client polls with the token in
/// the QUERY STRING and an empty body — exactly what the iOS client sends
/// (nextcloud/server#50619: without the query fallback the poll answered
/// 400 and the app spun forever). The legacy query-style approval route is
/// exercised here too, for in-flight-session compatibility.
#[actix_web::test]
async fn login_flow_v2_ios_query_poll() {
    let data_dir = temp_data_dir("login-v2-ios");
    let cfg = test_config(data_dir.path().to_path_buf());
    let pool = db::init_pool(data_dir.path()).await.expect("init pool");
    let login_throttle = auth::rate_limit::LoginThrottle::default();

    let server = HttpServer::new(move || {
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(cfg.clone()))
            .app_data(web::Data::new(login_throttle.clone()))
            .service(auth::login_flow::login_v2_start)
            .service(auth::login_flow::login_v2_browser)
            .service(auth::login_flow::login_v2_browser_path)
            .service(auth::login_flow::login_v2_poll)
    })
    .bind("127.0.0.1:0")
    .expect("bind");
    let addr = *server.addrs().first().expect("addr");
    let handle = actix_web::rt::spawn(server.run());
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    // 1. Start: path-style login URL, 128-char tokens, documented endpoint.
    let (status, body) = http_request(
        addr,
        "POST",
        "/index.php/login/v2",
        &[("User-Agent", "Nextcloud iOS Test")],
        "",
    )
    .await;
    assert_eq!(status, 200, "start: {body}");
    let start: serde_json::Value = serde_json::from_str(&body).expect("start json");
    let login_url = start["login"].as_str().expect("login url");
    let login_token = login_url
        .rsplit_once("/index.php/login/v2/flow/")
        .map(|(_, t)| t)
        .expect("path-style login url");
    assert_eq!(login_token.len(), 128, "128-char login token");
    let poll_token = start["poll"]["token"]
        .as_str()
        .expect("poll token")
        .to_string();
    assert_eq!(poll_token.len(), 128, "128-char poll token");
    assert!(
        start["poll"]["endpoint"]
            .as_str()
            .expect("endpoint")
            .ends_with("/index.php/login/v2/poll"),
        "poll endpoint shape"
    );

    // 2. iOS-style poll: token in the query string, empty body, pending
    //    approval -> 404 (this used to be a 400, which killed the handshake).
    let (status, body) = http_request(
        addr,
        "POST",
        &format!("/index.php/login/v2/poll?token={poll_token}"),
        &[],
        "",
    )
    .await;
    assert_eq!(status, 404, "iOS pending poll: {body}");

    // 3. Approval through the legacy query-style route (simulated Authelia
    //    headers) — in-flight sessions must keep working.
    let (status, body) = http_request(
        addr,
        "GET",
        &format!("/index.php/login/v2?loginToken={login_token}"),
        &[
            ("Remote-User", "ios-user"),
            ("Remote-Email", "ios-user@example.com"),
        ],
        "",
    )
    .await;
    assert_eq!(status, 200, "browser approval: {body}");
    assert!(body.contains("Signed in as"), "approval page: {body}");

    // 4. iOS-style poll after approval -> one-shot app password delivery.
    let (status, body) = http_request(
        addr,
        "POST",
        &format!("/index.php/login/v2/poll?token={poll_token}"),
        &[],
        "",
    )
    .await;
    assert_eq!(status, 200, "iOS final poll: {body}");
    let result: serde_json::Value = serde_json::from_str(&body).expect("final json");
    assert_eq!(result["loginName"], "ios-user");
    assert!(result["appPassword"].as_str().is_some());

    handle.abort();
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
    let cfg = test_config(data_dir.path().to_path_buf());
    let pool = db::init_pool(data_dir.path()).await.expect("init pool");

    let app = actix_web::test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(cfg))
            .service(whoami),
    )
    .await;

    let req = actix_web::test::TestRequest::get()
        .uri("/whoami")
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
    let req = actix_web::test::TestRequest::get()
        .uri("/whoami")
        .insert_header(("Remote-User", "bob"))
        .to_request();
    let resp = actix_web::test::call_service(&app, req).await;
    assert_eq!(resp.status(), 200);

    // Missing identity -> 401.
    let req = actix_web::test::TestRequest::get()
        .uri("/whoami")
        .to_request();
    let resp = actix_web::test::call_service(&app, req).await;
    assert_eq!(resp.status(), 401);

    // Suspended user -> 403.
    sqlx::query("UPDATE users SET status = 'suspended' WHERE username = 'bob'")
        .execute(&pool)
        .await
        .expect("suspend bob");
    let req = actix_web::test::TestRequest::get()
        .uri("/whoami")
        .insert_header(("Remote-User", "bob"))
        .to_request();
    let resp = actix_web::test::call_service(&app, req).await;
    assert_eq!(resp.status(), 403);
}

/// Basic-auth verification against app_passwords (WebDAV path).
#[actix_web::test]
async fn basic_auth_against_app_passwords() {
    let data_dir = temp_data_dir("basic-auth");
    let cfg = test_config(data_dir.path().to_path_buf());
    let pool = db::init_pool(data_dir.path()).await.expect("init pool");

    let user = auth::users::create_user(&pool, &cfg, "carol", "carol@example.com", "user")
        .await
        .expect("create carol");

    let secret = cfg.auth.session_secret.clone();
    let (_id, plain) =
        auth::app_passwords::create_app_password(&pool, &user.id, "Test Device", &secret)
            .await
            .expect("create app password");

    // Correct credentials resolve to the user id.
    let verified = auth::app_passwords::verify_basic_auth(&pool, "carol", &plain, &secret)
        .await
        .expect("verify basic auth");
    assert_eq!(verified.id, user.id);

    // Wrong password rejected.
    let err = auth::app_passwords::verify_basic_auth(&pool, "carol", "WRONG-PASSWORD", &secret)
        .await
        .expect_err("wrong password must fail");
    assert!(matches!(err, my_jcloud::error::AppError::Unauthorized(_)));

    // Unknown user rejected.
    let err = auth::app_passwords::verify_basic_auth(&pool, "dave", &plain, &secret)
        .await
        .expect_err("unknown user must fail");
    assert!(matches!(err, my_jcloud::error::AppError::Unauthorized(_)));
}
/// Raw TCP client that keeps the full response (headers included).
async fn http_raw(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> String {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    if !body.is_empty() {
        request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write request");

    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("read response");
    String::from_utf8_lossy(&response).into_owned()
}

fn status_of(raw: &str) -> u16 {
    raw.split("\r\n")
        .next()
        .expect("status line")
        .split_whitespace()
        .nth(1)
        .unwrap_or("0")
        .parse::<u16>()
        .unwrap_or(0)
}

fn header_value(raw: &str, name: &str) -> Option<String> {
    raw.lines()
        .find(|line| line.to_lowercase().starts_with(&format!("{name}:")))?
        .split_once(':')
        .map(|(_, v)| v.trim().to_string())
}

/// Login Flow v2 browser step **without** Authelia headers: the request is
/// bounced to the local login page, signing in (bootstrap mode) approves the
/// handshake on return, and the client receives its app password.
#[actix_web::test]
async fn login_flow_v2_local_login_fallback() {
    let data_dir = temp_data_dir("login-flow-local");
    let mut cfg = test_config(data_dir.path().to_path_buf());
    auth::sessions::ensure_secret(&mut cfg).expect("session secret");
    let pool = db::init_pool(data_dir.path()).await.expect("init pool");
    let pool_for_checks = pool.clone();
    let login_throttle = auth::rate_limit::LoginThrottle::default();

    let server = HttpServer::new(move || {
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(cfg.clone()))
            .app_data(web::Data::new(login_throttle.clone()))
            .service(auth::login_flow::login_v2_start)
            .service(auth::login_flow::login_v2_browser)
            .service(auth::login_flow::login_v2_browser_path)
            .service(auth::login_flow::login_v2_poll)
            .service(
                web::resource("/login")
                    .route(web::get().to(ui::login::show))
                    .route(web::post().to(ui::login::submit)),
            )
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
    assert_eq!(status, 200);
    let start: serde_json::Value = serde_json::from_str(&body).expect("start json");
    let login_url = start["login"].as_str().expect("login url").to_string();
    let poll_token = start["poll"]["token"]
        .as_str()
        .expect("poll token")
        .to_string();
    // Path portion of the browser login URL (the redirect target).
    let login_path = {
        let after_scheme = login_url
            .split_once("://")
            .map(|(_, rest)| rest)
            .unwrap_or("");
        let slash = after_scheme.find('/').expect("login url has a path");
        format!("/{}", &after_scheme[slash + 1..])
    };
    assert!(login_path.starts_with("/index.php/login/v2/flow/"));

    // 2. Browser opens the login URL with no SSO headers -> redirected to
    //    the local login page, preserving the target.
    let raw = http_raw(addr, "GET", &login_path, &[], "").await;
    assert_eq!(status_of(&raw), 302, "no headers -> redirect to /login");
    let location = header_value(&raw, "location").expect("Location header");
    assert!(
        location.starts_with("/login?redirect="),
        "redirect target preserved: {location}"
    );

    // 3. Sign in through the local login page (bootstrap creates the admin),
    //    redirecting back to the login-flow URL.
    let raw = http_raw(
        addr,
        "POST",
        "/login",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        &format!(
            "username=flow-admin&email=flow-admin%40example.com&password=flow-password&redirect={}",
            login_path
                .replace('?', "%3F")
                .replace('&', "%26")
                .replace('=', "%3D")
        ),
    )
    .await;
    assert_eq!(status_of(&raw), 302, "login redirects back");
    assert_eq!(
        header_value(&raw, "location").as_deref(),
        Some(login_path.as_str())
    );
    let cookie = header_value(&raw, "set-cookie").expect("session cookie");
    let cookie_pair = cookie.split(';').next().unwrap().to_string();

    // 4. Reopening the login URL with the session cookie approves the flow.
    let raw = http_raw(addr, "GET", &login_path, &[("Cookie", &cookie_pair)], "").await;
    assert_eq!(status_of(&raw), 200, "approval page with session");
    assert!(raw.contains("Signed in as"), "approval confirmed");
    // The approval page must be served as text/html: actix's .body(String)
    // sends no Content-Type, and the iOS client's web view renders a
    // type-less document unreliably (the official server sends text/html).
    let ctype = header_value(&raw, "content-type").unwrap_or_default();
    assert!(
        ctype.starts_with("text/html"),
        "approval page served as text/html, got {ctype:?}"
    );

    // 5. The client polls and receives its app password.
    let (status, body) = http_request(
        addr,
        "POST",
        "/index.php/login/v2/poll",
        &[("Content-Type", "application/json")],
        &format!(r#"{{"token":"{poll_token}"}}"#),
    )
    .await;
    assert_eq!(status, 200, "final poll");
    let result: serde_json::Value = serde_json::from_str(&body).expect("final json");
    assert_eq!(result["loginName"], "flow-admin");
    let app_password = result["appPassword"].as_str().expect("app password");
    assert!(app_password.matches('-').count() == 4);

    // 6. The bootstrap account is an admin with a stored local password.
    let user = auth::users::get_user_by_username(&pool_for_checks, "flow-admin")
        .await
        .expect("query")
        .expect("flow-admin exists");
    assert_eq!(user.role, "admin");
    let hashed: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id = ? AND password_hash IS NOT NULL")
            .bind(&user.id)
            .fetch_one(&pool_for_checks)
            .await
            .expect("count");
    assert_eq!(hashed, 1);

    handle.abort();
}

/// App-password lifecycle at the domain level (what the settings card's
/// revoke/rotate actions drive): verification refreshes `last_used_at` and
/// the refresh is throttled, rotation swaps the token in place (the old one
/// dies at once while the row keeps its identity), revocation deletes it,
/// and a foreign owner or forged id 404s.
#[actix_web::test]
async fn app_password_revoke_rotate() {
    let data_dir = temp_data_dir("apwlifecycle");
    let cfg = test_config(data_dir.path().to_path_buf());
    let pool = db::init_pool(data_dir.path()).await.expect("init pool");
    let secret = cfg.auth.session_secret.clone();

    let carol = auth::users::create_user(&pool, &cfg, "carol", "carol@example.com", "user")
        .await
        .expect("create carol");
    let dave = auth::users::create_user(&pool, &cfg, "dave", "dave@example.com", "user")
        .await
        .expect("create dave");

    let (id, plain) = auth::app_passwords::create_app_password(&pool, &carol.id, "Laptop", &secret)
        .await
        .expect("create app password");
    auth::app_passwords::verify_basic_auth(&pool, "carol", &plain, &secret)
        .await
        .expect("original token verifies");

    // Verification recorded `last_used_at`...
    let used: String = sqlx::query_scalar("SELECT last_used_at FROM app_passwords WHERE id = ?")
        .bind(&id)
        .fetch_one(&pool)
        .await
        .expect("last used");
    assert!(!used.is_empty(), "verification recorded last_used_at");

    // ...and the refresh is throttled: another verification a second later
    // must not move the timestamp (the bound is one hour).
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    auth::app_passwords::verify_basic_auth(&pool, "carol", &plain, &secret)
        .await
        .expect("token still verifies");
    let used2: String = sqlx::query_scalar("SELECT last_used_at FROM app_passwords WHERE id = ?")
        .bind(&id)
        .fetch_one(&pool)
        .await
        .expect("last used again");
    assert_eq!(used, used2, "last_used_at refresh is throttled");

    // Rotation swaps the token in place: the old one dies at once, the new
    // one works, and the row keeps its device identity and creation time.
    let created_before: String =
        sqlx::query_scalar("SELECT created_at FROM app_passwords WHERE id = ?")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .expect("created_at");
    let plain2 = auth::app_passwords::rotate_app_password(&pool, &carol.id, &id, &secret)
        .await
        .expect("rotate");
    assert_ne!(plain2, plain, "rotation produces a fresh token");
    auth::app_passwords::verify_basic_auth(&pool, "carol", &plain, &secret)
        .await
        .expect_err("old token stops working");
    auth::app_passwords::verify_basic_auth(&pool, "carol", &plain2, &secret)
        .await
        .expect("new token works");
    let (name, created_after): (String, String) = sqlx::query_as::<_, (String, String)>(
        "SELECT device_name, created_at FROM app_passwords WHERE id = ?",
    )
    .bind(&id)
    .fetch_one(&pool)
    .await
    .expect("row intact");
    assert_eq!(name, "Laptop", "rotation keeps the device identity");
    assert_eq!(created_after, created_before, "rotation keeps created_at");

    // A foreign owner cannot rotate or revoke someone else's password.
    let err = auth::app_passwords::rotate_app_password(&pool, &dave.id, &id, &secret)
        .await
        .expect_err("dave cannot rotate carol's password");
    assert!(matches!(err, my_jcloud::error::AppError::NotFound(_)));
    let err = auth::app_passwords::delete_app_password(&pool, &dave.id, &id)
        .await
        .expect_err("dave cannot revoke carol's password");
    assert!(matches!(err, my_jcloud::error::AppError::NotFound(_)));

    // Revocation deletes the row and the token dies with it.
    auth::app_passwords::delete_app_password(&pool, &carol.id, &id)
        .await
        .expect("revoke");
    auth::app_passwords::verify_basic_auth(&pool, "carol", &plain2, &secret)
        .await
        .expect_err("revoked token stops working");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM app_passwords")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(count, 0, "row deleted");

    // A forged id 404s too.
    let err = auth::app_passwords::delete_app_password(&pool, &carol.id, "no-such-id")
        .await
        .expect_err("forged id");
    assert!(matches!(err, my_jcloud::error::AppError::NotFound(_)));
}

/// P-1: the verified-auth TTL cache. Two Basic-auth verifications with the
/// same credential within the TTL perform exactly one Argon2 verify — the
/// second is served from the cache — while a different credential is a
/// different cache key and still verifies independently.
#[actix_web::test]
async fn verify_cache_second_auth_within_ttl_performs_one_verify() {
    let data_dir = temp_data_dir("verify-cache");
    let cfg = test_config(data_dir.path().to_path_buf());
    let pool = db::init_pool(data_dir.path()).await.expect("init pool");
    let secret = cfg.auth.session_secret.clone();

    let carol = auth::users::create_user(&pool, &cfg, "carol", "carol@example.com", "user")
        .await
        .expect("create carol");
    let (_id, plain) =
        auth::app_passwords::create_app_password(&pool, &carol.id, "Laptop", &secret)
            .await
            .expect("create app password");

    let cache = auth::verify_cache::VerifyCache::new();

    // First auth: full Argon2 verification, cached on success.
    let first =
        auth::app_passwords::verify_basic_auth_with_cache(&pool, "carol", &plain, &secret, &cache)
            .await
            .expect("first verify");
    assert_eq!(first.id, carol.id);
    assert_eq!(cache.verify_count(), 1, "first auth performs one verify");

    // Second auth within the TTL: cache hit — no additional verify. The 45 s
    // TTL dwarfs this test's runtime, so the hit cannot be timing-flaky.
    let second =
        auth::app_passwords::verify_basic_auth_with_cache(&pool, "carol", &plain, &secret, &cache)
            .await
            .expect("second verify");
    assert_eq!(second.id, carol.id);
    assert_eq!(
        cache.verify_count(),
        1,
        "second auth within the TTL is a cache hit — exactly one verify"
    );

    // A different credential is a different cache key: it verifies (and is
    // counted) independently of the first device's entry.
    let (_id2, plain2) =
        auth::app_passwords::create_app_password(&pool, &carol.id, "Phone", &secret)
            .await
            .expect("create second app password");
    let third =
        auth::app_passwords::verify_basic_auth_with_cache(&pool, "carol", &plain2, &secret, &cache)
            .await
            .expect("third verify");
    assert_eq!(third.id, carol.id);
    assert_eq!(
        cache.verify_count(),
        2,
        "the second credential verifies independently"
    );
}
