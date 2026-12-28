//! Phase 2.2 wiring tests: the pieces that only exist once the B-track
//! modules are connected to the real application (`src/main.rs`).
//!
//! `tests/admin_analytics.rs` proves the B handlers work in isolation; this
//! file proves the *wiring* decisions made in Phase 2.2 hold:
//!
//! 1. `[admin_logs] enabled = false` disables the telemetry middleware
//!    entirely (no capture, no classification, no queueing).
//! 2. Basic-auth verification failures are recorded as `webdav_basic` auth
//!    events by the DAV extractor.
//! 3. Web-login submit records `web_login` events (failure + success).
//! 4. Public-share unlock records `share_unlock` events (failure + success),
//!    with the share token in the username column.
//! 5. A full app mirroring `src/main.rs`'s Phase 2.2 stack (telemetry
//!    app_data + outermost middleware wrap + all sixteen B routes) serves
//!    every admin page and records access events.

use std::time::Duration;

use actix_web::{App, HttpRequest, HttpResponse, ResponseError, test, web};
use my_jcloud::{auth::extractor::authenticate_dav, config::AppConfig, db, telemetry, wopi};
use sqlx::Row;
use tempfile::{Builder, TempDir};

fn temp_data_dir(name: &str) -> TempDir {
    Builder::new()
        .prefix(&format!("my-jcloud-phase2-{name}-"))
        .tempdir()
        .expect("create temp data dir")
}

/// Wait for the telemetry writer's 500 ms flush tick to persist enqueued
/// rows, then read all `auth_events` back in insertion order.
async fn drain_and_read_auth_events(pool: &sqlx::SqlitePool) -> Vec<(String, String, String)> {
    tokio::time::sleep(Duration::from_millis(900)).await;
    let rows = sqlx::query("SELECT channel, outcome, username FROM auth_events ORDER BY ts, rowid")
        .fetch_all(pool)
        .await
        .expect("read auth events");
    rows.into_iter()
        .map(|r| {
            (
                r.try_get::<String, _>("channel").expect("channel"),
                r.try_get::<String, _>("outcome").expect("outcome"),
                r.try_get::<String, _>("username").expect("username"),
            )
        })
        .collect()
}

fn base64_basic(user: &str, pass: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"))
}

/// Minimal route exercising the DAV extractor directly (the real WebDAV
/// dispatcher needs the full files tree; the extractor is the choke point).
async fn dav_probe(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    match authenticate_dav(&req, pool.get_ref(), &config).await {
        Ok(user) => HttpResponse::Ok().body(user.username),
        Err(err) => err.error_response(),
    }
}

/// 1. The middleware's enabled gate: with `[admin_logs] enabled = false` the
/// middleware must pass requests through untouched and record nothing.
#[actix_web::test]
async fn middleware_disabled_by_admin_logs_config() {
    let dir = temp_data_dir("middleware-disabled");
    let pool = db::init_pool(dir.path()).await.expect("init pool");
    let (handle, rx) = telemetry::TelemetryHandle::channel();
    let writer = telemetry::spawn_writer(pool.clone(), rx);

    let mut config = AppConfig::default();
    config.auth.proxy_mode = true;
    config.admin_logs.enabled = false;
    let middleware = telemetry::middleware::TrafficTelemetry::new(handle.clone(), &config);

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(handle.clone()))
            .wrap(middleware)
            .route(
                "/files",
                web::get().to(|| async { HttpResponse::Ok().body("ok") }),
            ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/files")
        .peer_addr("127.0.0.1:5555".parse().expect("socket addr"))
        .to_request();
    let res = test::call_service(&app, req).await;
    assert_eq!(
        res.status(),
        200,
        "disabled middleware must not alter responses"
    );
    let body = test::read_body(res).await;
    assert_eq!(body.as_ref(), b"ok");

    tokio::time::sleep(Duration::from_millis(900)).await;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM http_access_log")
        .fetch_one(&pool)
        .await
        .expect("count access rows");
    assert_eq!(
        count, 0,
        "disabled middleware must not record access events"
    );
    drop((handle, writer));
}

/// 2. A wrong Basic password against the DAV extractor records one
/// `webdav_basic` failure event carrying the attempted username.
#[actix_web::test]
async fn basic_auth_failure_recorded_webdav_channel() {
    let dir = temp_data_dir("basic-failure");
    let pool = db::init_pool(dir.path()).await.expect("init pool");
    let (handle, rx) = telemetry::TelemetryHandle::channel();
    let writer = telemetry::spawn_writer(pool.clone(), rx);

    let mut config = AppConfig::default();
    config.auth.proxy_mode = false;
    config.server.data_dir = dir.path().to_path_buf();
    let user =
        my_jcloud::auth::users::create_user(&pool, &config, "p2dav", "p2dav@example.com", "user")
            .await
            .expect("create user");
    let hash = my_jcloud::auth::passwords::hash_password("p2-secret").expect("hash password");
    my_jcloud::auth::users::set_password(&pool, &user.id, &hash)
        .await
        .expect("set password");

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(config.clone()))
            .app_data(web::Data::new(handle.clone()))
            .route("/dav-probe", web::get().to(dav_probe)),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/dav-probe")
        .peer_addr("127.0.0.1:5555".parse().expect("socket addr"))
        .insert_header((
            "authorization",
            format!("Basic {}", base64_basic("p2dav", "wrong-password")),
        ))
        .to_request();
    let res = test::call_service(&app, req).await;
    assert_eq!(res.status(), 401, "wrong password must be rejected");

    let events = drain_and_read_auth_events(&pool).await;
    assert_eq!(
        events,
        vec![(
            "webdav_basic".to_string(),
            "failure".to_string(),
            "p2dav".to_string()
        )],
        "exactly one webdav_basic failure event is expected"
    );
    drop((handle, writer));
}

/// 3. `login::submit` records `web_login` events for both outcomes.
#[actix_web::test]
async fn login_submit_records_web_login_events() {
    let dir = temp_data_dir("login-events");
    let pool = db::init_pool(dir.path()).await.expect("init pool");
    let (handle, rx) = telemetry::TelemetryHandle::channel();
    let writer = telemetry::spawn_writer(pool.clone(), rx);

    let mut config = AppConfig::default();
    config.auth.proxy_mode = false;
    config.server.data_dir = dir.path().to_path_buf();
    let user = my_jcloud::auth::users::create_user(
        &pool,
        &config,
        "p2login",
        "p2login@example.com",
        "user",
    )
    .await
    .expect("create user");
    let hash = my_jcloud::auth::passwords::hash_password("p2-secret").expect("hash password");
    my_jcloud::auth::users::set_password(&pool, &user.id, &hash)
        .await
        .expect("set password");

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(config.clone()))
            .app_data(web::Data::new(handle.clone()))
            .app_data(web::Data::new(
                my_jcloud::auth::rate_limit::LoginThrottle::default(),
            ))
            .route("/login", web::post().to(my_jcloud::web::login::submit)),
    )
    .await;

    // Failure: wrong password re-renders the login page (200), not an error.
    let req = test::TestRequest::post()
        .uri("/login")
        .peer_addr("127.0.0.1:5555".parse().expect("socket addr"))
        .insert_header(("content-type", "application/x-www-form-urlencoded"))
        .set_payload("username=p2login&password=wrong-password")
        .to_request();
    let res = test::call_service(&app, req).await;
    assert_eq!(res.status(), 200, "failed login re-renders the login page");

    // Success: correct credentials issue a session.
    let req = test::TestRequest::post()
        .uri("/login")
        .peer_addr("127.0.0.1:5555".parse().expect("socket addr"))
        .insert_header(("content-type", "application/x-www-form-urlencoded"))
        .set_payload("username=p2login&password=p2-secret")
        .to_request();
    let res = test::call_service(&app, req).await;
    assert!(
        res.status().is_redirection() || res.status().is_success(),
        "successful login must issue a session, got {}",
        res.status()
    );

    let events = drain_and_read_auth_events(&pool).await;
    assert_eq!(
        events,
        vec![
            (
                "web_login".to_string(),
                "failure".to_string(),
                "p2login".to_string()
            ),
            (
                "web_login".to_string(),
                "success".to_string(),
                "p2login".to_string()
            ),
        ],
        "one failure then one success web_login event is expected"
    );
    drop((handle, writer));
}

/// Create a user, one file, and one password-protected public share; return
/// the share token.
async fn seed_password_share(pool: &sqlx::SqlitePool, config: &AppConfig) -> String {
    let user =
        my_jcloud::auth::users::create_user(pool, config, "p2share", "p2share@example.com", "user")
            .await
            .expect("create user");
    let now = my_jcloud::auth::users::now_utc();
    let file_id: i64 = sqlx::query_scalar(
        "INSERT INTO files_metadata \
         (user_id, rel_path, parent_path, etag, mime_type, size_bytes, is_dir, updated_at) \
         VALUES (?, 'secret.txt', '/', 'p2etag', 'text/plain', 5, 0, ?) \
         RETURNING file_id",
    )
    .bind(&user.id)
    .bind(&now)
    .fetch_one(pool)
    .await
    .expect("seed file metadata");
    let password_hash =
        my_jcloud::auth::passwords::hash_password("correct horse").expect("hash password");
    let token = "p2sharetoken";
    sqlx::query(
        "INSERT INTO public_shares \
         (id, token, user_id, file_id, password_hash, expires_at, download_count, created_at) \
         VALUES (?, ?, ?, ?, ?, NULL, 0, ?)",
    )
    .bind("p2share-id")
    .bind(token)
    .bind(&user.id)
    .bind(file_id)
    .bind(&password_hash)
    .bind(&now)
    .execute(pool)
    .await
    .expect("seed public share");
    token.to_string()
}

/// 4. Public-share unlock records `share_unlock` events for wrong and right
/// passwords, with the share token in the username column.
#[actix_web::test]
async fn share_unlock_records_success_and_failure() {
    let dir = temp_data_dir("share-events");
    let pool = db::init_pool(dir.path()).await.expect("init pool");
    let (handle, rx) = telemetry::TelemetryHandle::channel();
    let writer = telemetry::spawn_writer(pool.clone(), rx);

    let mut config = AppConfig::default();
    config.auth.proxy_mode = false;
    config.server.data_dir = dir.path().to_path_buf();
    let token = seed_password_share(&pool, &config).await;

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(config.clone()))
            .app_data(web::Data::new(handle.clone()))
            .route("/s/{token}", web::get().to(my_jcloud::web::share::show)),
    )
    .await;

    // Wrong password: the locked page renders (200) and a failure is
    // recorded.
    let req = test::TestRequest::get()
        .uri(&format!("/s/{token}?password=wrong-password"))
        .peer_addr("127.0.0.1:5555".parse().expect("socket addr"))
        .to_request();
    let res = test::call_service(&app, req).await;
    assert_eq!(
        res.status(),
        200,
        "locked share page renders for a wrong password"
    );

    // Right password: the share contents render and a success is recorded.
    let req = test::TestRequest::get()
        .uri(&format!("/s/{token}?password=correct%20horse"))
        .peer_addr("127.0.0.1:5555".parse().expect("socket addr"))
        .to_request();
    let res = test::call_service(&app, req).await;
    assert_eq!(
        res.status(),
        200,
        "unlocked share renders for the right password"
    );

    let events = drain_and_read_auth_events(&pool).await;
    assert_eq!(
        events,
        vec![
            (
                "share_unlock".to_string(),
                "failure".to_string(),
                token.clone()
            ),
            (
                "share_unlock".to_string(),
                "success".to_string(),
                token.clone()
            ),
        ],
        "one failure then one success share_unlock event is expected"
    );
    drop((handle, writer));
}

/// 5. A full app mirroring `src/main.rs`'s Phase 2.2 stack: telemetry handle
/// as app_data, the middleware as the outermost wrap, and all sixteen B-track
/// admin routes registered before the catch-all. Every admin page must render
/// for an admin, and access events must land in the log.
#[actix_web::test]
async fn b_routes_and_telemetry_wired_like_main_rs() {
    let dir = temp_data_dir("b-wiring");
    let pool = db::init_pool(dir.path()).await.expect("init pool");
    let (handle, rx) = telemetry::TelemetryHandle::channel();
    let writer = telemetry::spawn_writer(pool.clone(), rx);
    let pruner = telemetry::pruner::spawn_pruner(
        pool.clone(),
        config_default().admin_logs.retention_days,
        config_default().admin_logs.max_rows,
    );

    let mut config = AppConfig::default();
    config.auth.proxy_mode = true;
    config.server.data_dir = dir.path().to_path_buf();
    my_jcloud::auth::users::create_user(&pool, &config, "p2admin", "p2admin@example.com", "admin")
        .await
        .expect("create admin");

    let wopi_state = wopi::WopiState::new();
    let admin_headers = [
        ("remote-user", "p2admin"),
        ("remote-groups", "jcloud-admins"),
    ];

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(config.clone()))
            .app_data(web::Data::new(
                my_jcloud::auth::rate_limit::LoginThrottle::default(),
            ))
            .app_data(web::Data::new(wopi_state.clone()))
            .app_data(web::Data::new(handle.clone()))
            .wrap(telemetry::middleware::TrafficTelemetry::new(
                handle.clone(),
                &config,
            ))
            // B-track routes, exactly as `src/main.rs` registers them.
            .service(
                web::resource("/admin/logs")
                    .route(web::get().to(my_jcloud::web::admin::logs::logs_page)),
            )
            .service(
                web::resource("/admin/logs/table")
                    .route(web::get().to(my_jcloud::web::admin::logs::logs_table)),
            )
            .service(
                web::resource("/admin/logs/export")
                    .route(web::get().to(my_jcloud::web::admin::logs::logs_export)),
            )
            .service(
                web::resource("/admin/groups")
                    .route(web::get().to(my_jcloud::web::admin::groups::groups_page)),
            )
            .service(
                web::resource("/admin/groups/create")
                    .route(web::post().to(my_jcloud::web::admin::groups::create_group)),
            )
            .service(
                web::resource("/admin/groups/delete")
                    .route(web::post().to(my_jcloud::web::admin::groups::delete_group)),
            )
            .service(
                web::resource("/admin/groups/members")
                    .route(web::post().to(my_jcloud::web::admin::groups::add_member)),
            )
            .service(
                web::resource("/admin/groups/members/remove")
                    .route(web::post().to(my_jcloud::web::admin::groups::remove_member)),
            )
            .service(
                web::resource("/admin/integrations")
                    .route(web::get().to(my_jcloud::web::admin::integrations::integrations_page)),
            )
            .service(
                web::resource("/admin/integrations/collabora")
                    .route(web::post().to(my_jcloud::web::admin::integrations::save_collabora)),
            )
            .service(
                web::resource("/admin/integrations/collabora/test")
                    .route(web::post().to(my_jcloud::web::admin::integrations::test_discovery)),
            )
            .service(
                web::resource("/admin/integrations/apps")
                    .route(web::post().to(my_jcloud::web::admin::integrations::save_app_configs)),
            )
            .service(
                web::resource("/admin/notifications")
                    .route(web::get().to(my_jcloud::web::admin::notifications::notifications_page)),
            )
            .service(
                web::resource("/admin/notifications/send")
                    .route(web::post().to(my_jcloud::web::admin::notifications::send_notification)),
            )
            .service(
                web::resource("/admin/notifications/delete").route(
                    web::post().to(my_jcloud::web::admin::notifications::delete_notification),
                ),
            ),
    )
    .await;

    for uri in [
        "/admin/logs",
        "/admin/logs/table",
        "/admin/logs/export",
        "/admin/groups",
        "/admin/integrations",
        "/admin/notifications",
    ] {
        let mut req = test::TestRequest::get().uri(uri);
        for (name, value) in admin_headers {
            req = req.insert_header((name, value));
        }
        let res = test::call_service(&app, req.to_request()).await;
        assert_eq!(res.status(), 200, "admin page {uri} must render");
    }

    // The save-collabora route must work with the full app_data stack
    // (including the WopiState refresh added in Phase 2.2).
    let mut req = test::TestRequest::post()
        .uri("/admin/integrations/collabora")
        .insert_header(("content-type", "application/x-www-form-urlencoded"))
        .set_payload("collabora_url=http%3A%2F%2F127.0.0.1%3A9&collabora_wopi_enabled=true");
    for (name, value) in admin_headers {
        req = req.insert_header((name, value));
    }
    let res = test::call_service(&app, req.to_request()).await;
    assert_eq!(
        res.status(),
        200,
        "saving Collabora settings must succeed (WopiState refresh included)"
    );
    let kv: (String,) =
        sqlx::query_as("SELECT value_json FROM admin_kv WHERE key = 'collabora_wopi'")
            .fetch_one(&pool)
            .await
            .expect("collabora kv row");
    assert!(
        kv.0.contains("127.0.0.1"),
        "saved config must persist: {}",
        kv.0
    );

    tokio::time::sleep(Duration::from_millis(900)).await;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM http_access_log")
        .fetch_one(&pool)
        .await
        .expect("count access rows");
    assert!(
        count >= 7,
        "the outermost telemetry wrap must record one access row per request, got {count}"
    );

    drop((handle, writer, pruner));
}

fn config_default() -> AppConfig {
    AppConfig::default()
}
