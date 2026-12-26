//! Round-2 regression tests (docs/planning/PHOTOS_ALBUMS_PLAN.md B1/B3).
//!
//! B1 — the Nextcloud iOS client sends every media SEARCH with
//! `X-NC-Paginate: true`, `X-NC-Paginate-Count: 200` and
//! `X-NC-Paginate-Offset: 0`, plus a body `d:nresults` of 1000 (or 300),
//! but never returns the `X-NC-Paginate-Token` — it pages the timeline
//! with a date cursor (`d:lte` on `d:getlastmodified`) in the request
//! body. The server overrode the body's nresults with the header's 200,
//! so a 9,318-file library needed ~47 round trips instead of ~10. The
//! effective page size must be `max(X-NC-Paginate-Count, d:nresults)`;
//! requests without `d:nresults` keep the token protocol unchanged.
//!
//! The harness below is copied from tests/webdav.rs (raw-TCP client +
//! self-built actix app) so this file owns its fixtures and can seed a
//! 250-file library without touching the shared suite.

use std::{net::SocketAddr, path::PathBuf};

use actix_web::{App, HttpServer, web};
use my_jcloud::{auth, config, db, webdav};
use tempfile::{Builder, TempDir};

fn temp_data_dir(name: &str) -> TempDir {
    Builder::new()
        .prefix(&format!("my-jcloud-test-{name}-"))
        .tempdir()
        .expect("create temp data dir")
}

/// Minimal dependency-free HTTP client over a raw TCP socket.
async fn http<K: AsRef<str>, V: AsRef<str>>(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(K, V)],
    body: &[u8],
) -> (u16, Vec<u8>) {
    let (status, _, body) = http_with_headers(addr, method, path, headers, body).await;
    (status, body)
}

/// Like [`http`], but also returns the raw header section for assertions on
/// response headers (e.g. `X-NC-Paginate-Token`).
async fn http_with_headers<K: AsRef<str>, V: AsRef<str>>(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(K, V)],
    body: &[u8],
) -> (u16, String, Vec<u8>) {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{}: {}\r\n", name.as_ref(), value.as_ref()));
    }
    request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write request");
    if !body.is_empty() {
        stream.write_all(body).await.expect("write body");
    }

    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("read response");
    // Split on raw bytes: binary bodies (JPEG thumbnails) must not go
    // through from_utf8_lossy, which replaces invalid bytes with U+FFFD.
    let header_end = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .unwrap_or(response.len());
    let head = String::from_utf8_lossy(&response[..header_end]).into_owned();
    let status = head
        .split("\r\n")
        .next()
        .expect("status line")
        .split_whitespace()
        .nth(1)
        .unwrap_or("0")
        .parse::<u16>()
        .unwrap_or(0);
    let headers = head;
    let body = response[header_end..].to_vec();
    (status, headers, body)
}

fn basic(username: &str, password: &str) -> (String, String) {
    use base64::Engine;
    (
        "Authorization".to_string(),
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"))
        ),
    )
}

struct TestServer {
    addr: SocketAddr,
    data_dir: PathBuf,
    _handle: tokio::task::JoinHandle<std::io::Result<()>>,
}

async fn spawn_server(data_dir: PathBuf) -> TestServer {
    spawn_server_with(data_dir, None).await
}

async fn spawn_server_with(data_dir: PathBuf, version: Option<&str>) -> TestServer {
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.clone();
    cfg.server.external_url = "http://jcloud.test".to_string();
    if let Some(v) = version {
        cfg.server.version = v.to_string();
    }
    let pool = db::init_pool(&data_dir).await.expect("init pool");

    let server = HttpServer::new(move || {
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(cfg.clone()))
            .service(my_jcloud::api::status::healthz)
            .service(my_jcloud::api::status::status_php)
            .service(
                web::resource("/index.php/core/preview")
                    .route(web::get().to(my_jcloud::web::files::preview)),
            )
            .service(my_jcloud::api::avatar::avatar_index_php)
            .service(my_jcloud::api::avatar::avatar_legacy)
            .service(my_jcloud::api::avatar::avatar_dav)
            .service(my_jcloud::api::apps::dashboard::widgets)
            .service(my_jcloud::api::apps::dashboard::widget_items)
            .service(my_jcloud::api::apps::search_providers::providers)
            .service(my_jcloud::api::apps::search_providers::provider_search)
            .service(
                web::resource("/ocs/v2.php/apps/notifications/api/v2/push")
                    .route(web::post().to(my_jcloud::api::apps::misc::push_register))
                    .route(web::put().to(my_jcloud::api::apps::misc::push_register)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/activity/api/v2/activity/{tail:.*}")
                    .route(web::get().to(my_jcloud::api::apps::misc::activity_list)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/{tail:.*}")
                    .route(web::route().to(my_jcloud::api::apps::unknown_app)),
            )
            .service(
                web::resource("/ocs/v1.php/apps/{tail:.*}")
                    .route(web::route().to(my_jcloud::api::apps::unknown_app)),
            )
            .service(
                web::resource("/remote.php/dav/files/{username}")
                    .route(web::route().to(webdav::handlers::files_root)),
            )
            .service(
                web::resource("/remote.php/dav/files/{username}/{path:.*}")
                    .route(web::route().to(webdav::handlers::files_path)),
            )
            .service(
                web::resource("/remote.php/dav").route(web::route().to(webdav::handlers::dav_root)),
            )
            .service(
                web::resource("/remote.php/dav/")
                    .route(web::route().to(webdav::handlers::dav_root)),
            )
            .service(
                web::resource("/remote.php/dav/files")
                    .route(web::route().to(webdav::handlers::dav_root)),
            )
            .service(
                web::resource("/remote.php/dav/files/")
                    .route(web::route().to(webdav::handlers::dav_root)),
            )
            .service(web::resource("/").route(web::route().to(webdav::handlers::site_root)))
            .service(
                web::resource("/remote.php/dav/uploads/{username}")
                    .route(web::route().to(webdav::handlers::uploads_root)),
            )
            .service(
                web::resource("/remote.php/dav/uploads/{username}/{upload_id}")
                    .route(web::route().to(webdav::handlers::uploads_id)),
            )
            .service(
                web::resource("/remote.php/dav/uploads/{username}/{upload_id}/{path:.*}")
                    .route(web::route().to(webdav::handlers::uploads_path)),
            )
            .service(
                web::resource("/remote.php/dav/trashbin/{username}")
                    .route(web::route().to(webdav::trashbin::trashbin_root)),
            )
            .service(
                web::resource("/remote.php/dav/trashbin/{username}/trash")
                    .route(web::route().to(webdav::trashbin::trashbin_collection)),
            )
            .service(
                web::resource("/remote.php/dav/trashbin/{username}/trash/")
                    .route(web::route().to(webdav::trashbin::trashbin_collection)),
            )
            .service(
                web::resource("/remote.php/dav/trashbin/{username}/{entry:.*}")
                    .route(web::route().to(webdav::trashbin::trashbin_entry)),
            )
            // Photos albums (F-2): mirror of the src/main.rs registration —
            // the test harness builds its own App.
            .service(
                web::resource("/remote.php/dav/photos/{username}/albums")
                    .route(web::route().to(webdav::albums::albums_collection)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/albums/")
                    .route(web::route().to(webdav::albums::albums_collection)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/albums/{album}")
                    .route(web::route().to(webdav::albums::album_entry)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/albums/{album}/")
                    .route(web::route().to(webdav::albums::album_entry)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/albums/{album}/{tail:.*}")
                    .route(web::route().to(webdav::albums::member_entry)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}")
                    .route(web::route().to(webdav::handlers::photos_collection)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/{collection}")
                    .route(web::route().to(webdav::handlers::photos_collection)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/{collection}/")
                    .route(web::route().to(webdav::handlers::photos_collection)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/{collection}/{tail:.*}")
                    .route(web::route().to(webdav::handlers::photos_not_found)),
            )
            .service(
                web::resource("/ocs/v1.php/cloud/capabilities")
                    .route(web::get().to(my_jcloud::api::ocs::capabilities)),
            )
            .service(
                web::resource("/ocs/v2.php/cloud/capabilities")
                    .route(web::get().to(my_jcloud::api::ocs::capabilities)),
            )
            .service(
                web::resource("/ocs/v2.php/cloud/user")
                    .route(web::get().to(my_jcloud::api::ocs::ocs_user)),
            )
            .service(
                web::resource("/ocs/v1.php/cloud/user")
                    .route(web::get().to(my_jcloud::api::ocs::ocs_user)),
            )
            .service(
                web::resource("/ocs/v2.php/cloud/users/{user_id}")
                    .route(web::get().to(my_jcloud::api::ocs::ocs_user_by_id)),
            )
            .service(
                web::resource("/ocs/v1.php/cloud/users/{user_id}")
                    .route(web::get().to(my_jcloud::api::ocs::ocs_user_by_id)),
            )
            .service(
                web::resource("/{path:.*}").route(web::route().to(webdav::handlers::path_fallback)),
            )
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

/// Create a user with an app password; returns (username, password, user_id).
async fn seed_user(server: &TestServer, username: &str) -> (String, String, String) {
    let pool = db::init_pool(&server.data_dir).await.expect("second pool");
    let cfg = config::AppConfig::default();
    let mut cfg = cfg;
    cfg.server.data_dir = server.data_dir.clone();
    let user = auth::users::create_user(
        &pool,
        &cfg,
        username,
        &format!("{username}@example.com"),
        "user",
    )
    .await
    .expect("create user");
    let (_id, plain) = auth::app_passwords::create_app_password(
        &pool,
        &user.id,
        "Test Client",
        &cfg.auth.session_secret,
    )
    .await
    .expect("app password");
    (username.to_string(), plain, user.id)
}

/// Seed `count` tiny distinct .jpg files under the user's `Photos/`
/// folder. PUT creates parent directories and indexes every file
/// immediately (files_metadata), so no re-index pass is required.
async fn seed_photos(
    server: &TestServer,
    auth_slice: &[(String, String)],
    username: &str,
    count: usize,
) {
    for i in 0..count {
        let path = format!("/remote.php/dav/files/{username}/Photos/photo_{i:03}.jpg");
        let (status, _) = http(
            server.addr,
            "PUT",
            &path,
            auth_slice,
            format!("tiny-distinct-jpeg-{i:03}").as_bytes(),
        )
        .await;
        assert_eq!(status, 201, "PUT {path}");
    }
}

/// The iOS client's media-search body: user-root scope, `image/%` like
/// filter, optional body `d:nresults`. Shape copied from the client's
/// production requests (plan B1 evidence: nresults 1000 / 300).
fn search_body(username: &str, nresults: Option<&str>) -> Vec<u8> {
    let limit = match nresults {
        Some(n) => format!("<d:limit><d:nresults>{n}</d:nresults></d:limit>"),
        None => String::new(),
    };
    format!(
        "<?xml version=\"1.0\"?><d:searchrequest xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\"><d:basicsearch><d:select><d:prop><d:getcontenttype/></d:prop></d:select><d:from><d:scope><d:href>/files/{username}</d:href><d:depth>infinity</d:depth></d:scope></d:from><d:where><d:and><d:or><d:like><d:prop><d:getcontenttype/></d:prop><d:literal>image/%</d:literal></d:like></d:or></d:and></d:where>{limit}</d:basicsearch></d:searchrequest>"
    )
    .into_bytes()
}

/// Expectation table row 1: `X-NC-Paginate-Count: 200` + body
/// `nresults=1000` -> the whole 250-file library in one page, NO token
/// (250 <= 1000). The header's 200 is a floor, not a ceiling.
#[actix_web::test]
async fn search_paginate_nresults_1000_returns_whole_library() {
    let data_dir = temp_data_dir("media-backfill-1000");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "backfill").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    seed_photos(&server, &auth_slice, &username, 250).await;
    let mut headers = auth_slice.to_vec();
    headers.push(("X-NC-Paginate".to_string(), "true".to_string()));
    headers.push(("X-NC-Paginate-Count".to_string(), "200".to_string()));
    headers.push(("X-NC-Paginate-Offset".to_string(), "0".to_string()));
    let body = search_body(&username, Some("1000"));
    let (status, head, body_out) =
        http_with_headers(server.addr, "SEARCH", "/remote.php/dav", &headers, &body).await;
    assert_eq!(status, 207);
    let head_lower = head.to_lowercase();
    assert!(
        !head_lower.contains("x-nc-paginate-token"),
        "250 <= 1000: whole library fits one page, no token: {head}"
    );
    assert_eq!(
        String::from_utf8_lossy(&body_out)
            .matches("<d:response>")
            .count(),
        250,
        "nresults=1000 must win over X-NC-Paginate-Count: 200"
    );
    server._handle.abort();
}

/// Expectation table row 2: same, but `nresults=300` -> still the whole
/// library, no token (250 <= 300).
#[actix_web::test]
async fn search_paginate_nresults_300_returns_whole_library() {
    let data_dir = temp_data_dir("media-backfill-300");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "backfill300").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    seed_photos(&server, &auth_slice, &username, 250).await;
    let mut headers = auth_slice.to_vec();
    headers.push(("X-NC-Paginate".to_string(), "true".to_string()));
    headers.push(("X-NC-Paginate-Count".to_string(), "200".to_string()));
    headers.push(("X-NC-Paginate-Offset".to_string(), "0".to_string()));
    let body = search_body(&username, Some("300"));
    let (status, head, body_out) =
        http_with_headers(server.addr, "SEARCH", "/remote.php/dav", &headers, &body).await;
    assert_eq!(status, 207);
    let head_lower = head.to_lowercase();
    assert!(
        !head_lower.contains("x-nc-paginate-token"),
        "250 <= 300: whole library fits one page, no token: {head}"
    );
    assert_eq!(
        String::from_utf8_lossy(&body_out)
            .matches("<d:response>")
            .count(),
        250,
        "nresults=300 must win over X-NC-Paginate-Count: 200"
    );
    server._handle.abort();
}

/// Expectation table row 3 (regression guard): no `d:nresults` -> the
/// token protocol is unchanged: page truncates to the header's 200 and
/// sets `X-NC-Paginate-Token: 200`.
#[actix_web::test]
async fn search_paginate_without_nresults_tokens_at_count() {
    let data_dir = temp_data_dir("media-backfill-token");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "backfillas").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    seed_photos(&server, &auth_slice, &username, 250).await;
    let mut headers = auth_slice.to_vec();
    headers.push(("X-NC-Paginate".to_string(), "true".to_string()));
    headers.push(("X-NC-Paginate-Count".to_string(), "200".to_string()));
    headers.push(("X-NC-Paginate-Offset".to_string(), "0".to_string()));
    let body = search_body(&username, None);
    let (status, head, body_out) =
        http_with_headers(server.addr, "SEARCH", "/remote.php/dav", &headers, &body).await;
    assert_eq!(status, 207);
    let head_lower = head.to_lowercase();
    assert!(
        head_lower.contains("x-nc-paginate-token: 200"),
        "no nresults: token protocol unchanged: {head}"
    );
    assert_eq!(
        String::from_utf8_lossy(&body_out)
            .matches("<d:response>")
            .count(),
        200,
        "page truncates to X-NC-Paginate-Count"
    );
    server._handle.abort();
}

/// RC-1 date cursor: the client pages the timeline backwards with
/// `d:lte` on `d:getlastmodified` (the oldest loaded date). The filter
/// must return only files at or before the cursor (inclusive) — this is
/// what makes the larger pages above safe: the client keeps its own
/// cursor and never re-walks the same page.
#[actix_web::test]
async fn search_date_cursor_lte_returns_only_older_files() {
    let data_dir = temp_data_dir("media-date-cursor");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "cursor").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    // old.jpg: mtime 2020; mid.jpg: 2021; new.jpg: 2024.
    for (name, mtime) in [
        ("old.jpg", "1577836800"),
        ("mid.jpg", "1609459200"),
        ("new.jpg", "1704067200"),
    ] {
        let mut headers = auth_slice.to_vec();
        headers.push(("X-OC-Mtime".to_string(), mtime.to_string()));
        let (status, _) = http(
            server.addr,
            "PUT",
            &format!("/remote.php/dav/files/{username}/{name}"),
            &headers,
            b"bytes",
        )
        .await;
        assert_eq!(status, 201, "PUT {name}");
    }
    // Byte-exact client shape: unclosed inner prop element in lte, as
    // emitted by the iOS client for the backwards date cursor.
    let body = format!(
        "<?xml version=\"1.0\"?>\n<d:searchrequest xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\" xmlns:nc=\"http://nextcloud.org/ns\">\n<d:basicsearch>\n<d:select><d:prop><d:getcontenttype/></d:prop></d:select>\n<d:from><d:scope><d:href>/files/{username}</d:href><d:depth>infinity</d:depth></d:scope></d:from>\n<d:where><d:and><d:or><d:like><d:prop><d:getcontenttype/></d:prop><d:literal>image/%</d:literal></d:like></d:or>\n<d:or><d:and><d:lte><d:prop><d:getlastmodified></d:prop><d:literal>2022-01-01T00:00:00+01:00</d:literal></d:lte></d:and></d:or></d:and></d:where>\n<d:limit><d:nresults>50</d:nresults></d:limit>\n</d:basicsearch>\n</d:searchrequest>"
    )
    .into_bytes();
    let (status, resp) = http(server.addr, "SEARCH", "/remote.php/dav", &auth_slice, &body).await;
    assert_eq!(status, 207);
    let xml = String::from_utf8_lossy(&resp).into_owned();
    assert!(
        xml.contains("old.jpg"),
        "cursor bound must include older files: {xml}"
    );
    assert!(
        xml.contains("mid.jpg"),
        "d:lte is inclusive of files before the cursor: {xml}"
    );
    assert!(
        !xml.contains("new.jpg"),
        "cursor bound must exclude newer files: {xml}"
    );
    server._handle.abort();
}

/// B3: a real production HEIC (42 KB, HEVC Main Still Picture) previews as
/// JPEG. The `image` 0.25 tree cannot decode HEIF, so this failed with
/// 400 before jcloud-media gained the heic-rs fallback; it now returns
/// 200 image/jpeg.
#[actix_web::test]
async fn preview_heic_fixture_returns_jpeg() {
    let data_dir = temp_data_dir("media-heic-preview");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "heic").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    let heic = include_bytes!("fixtures/heic_sample.heic");
    let (status, _) = http(
        server.addr,
        "PUT",
        &format!("/remote.php/dav/files/{username}/photo.heic"),
        &auth_slice,
        heic,
    )
    .await;
    assert_eq!(status, 201, "PUT heic");
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let file_id: i64 = sqlx::query_scalar::<_, i64>(
        "SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?",
    )
    .bind(user_id)
    .bind("photo.heic")
    .fetch_one(&pool)
    .await
    .expect("heic file_id");
    let (status, head, body) = http_with_headers(
        server.addr,
        "GET",
        &format!("/index.php/core/preview?fileId={file_id}&x=256&y=256"),
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "HEIC preview failed: {head}");
    assert!(
        head.to_lowercase().contains("content-type: image/jpeg"),
        "preview content type: {head}"
    );
    assert_eq!(&body[..2], &[0xFF, 0xD8], "JPEG magic");
    server._handle.abort();
}

/// B3: bytes no decoder recognises -> 404 "no preview available" (the
/// client renders a placeholder). Was 400 BadRequest before B3, which
/// surfaced as a failed request in the iOS app.
#[actix_web::test]
async fn preview_undecodable_bytes_returns_404() {
    let data_dir = temp_data_dir("media-garbage-preview");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "garbage").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    let (status, _) = http(
        server.addr,
        "PUT",
        &format!("/remote.php/dav/files/{username}/garbage.jpg"),
        &auth_slice,
        b"definitely not an image, just bytes",
    )
    .await;
    assert_eq!(status, 201, "PUT garbage");
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let file_id: i64 = sqlx::query_scalar::<_, i64>(
        "SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?",
    )
    .bind(user_id)
    .bind("garbage.jpg")
    .fetch_one(&pool)
    .await
    .expect("garbage file_id");
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        &format!("/index.php/core/preview?fileId={file_id}&x=256&y=256"),
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(
        status,
        404,
        "undecodable bytes -> 404 placeholder, body: {}",
        String::from_utf8_lossy(&body)
    );
    server._handle.abort();
}
