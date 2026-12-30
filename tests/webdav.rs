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
/// response headers (e.g. `X-OC-MTime: accepted`).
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
    // Pin the instance id so tests can compute canonical <oc:id> values
    // (`{file_id:08}{instance_id}`) — see `dav_oc_id`.
    cfg.server.instance_id = "ocb1smt20ext3".to_string();
    let pool = db::init_pool(&data_dir).await.expect("init pool");
    let login_throttle = auth::rate_limit::LoginThrottle::default();

    let server = HttpServer::new(move || {
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(cfg.clone()))
            .app_data(web::Data::new(login_throttle.clone()))
            .service(my_jcloud::api::status::healthz)
            .service(my_jcloud::api::status::status_php)
            .service(my_jcloud::api::status::walled_garden_probe)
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
                    .route(web::put().to(my_jcloud::api::apps::misc::push_register))
                    .route(web::delete().to(my_jcloud::api::apps::misc::push_unregister)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/notifications/api/v2/notifications")
                    .route(web::get().to(my_jcloud::api::apps::misc::notifications_list)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/recommendations/api/v1/recommendations")
                    .route(web::get().to(my_jcloud::api::apps::misc::recommendations_list)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/activity/api/v2/activity")
                    .route(web::get().to(my_jcloud::api::apps::activity::list)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/activity/api/v2/activity/{tail:.*}")
                    .route(web::get().to(my_jcloud::api::apps::activity::list)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/dav/api/v1/direct")
                    .route(web::post().to(my_jcloud::api::apps::misc::direct)),
            )
            // D16 file versions (mirrors main.rs; must precede the
            // unknown-app catch-all below).
            .service(
                web::resource("/ocs/v2.php/apps/files/api/v1/versions")
                    .route(web::get().to(my_jcloud::api::apps::versions::list)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/files/api/v1/versions/download")
                    .route(web::get().to(my_jcloud::api::apps::versions::download)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/files/api/v1/versions/restore")
                    .route(web::post().to(my_jcloud::api::apps::versions::restore)),
            )
            // Public-link sharing (mirrors main.rs — the harness App
            // previously lacked these, so every shares probe fell through
            // to the unknown-app catch-all).
            .service(
                web::resource("/ocs/v2.php/apps/files_sharing/api/v1/shares")
                    .route(web::get().to(my_jcloud::api::apps::sharing::list_shares))
                    .route(web::post().to(my_jcloud::api::apps::sharing::create_share)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/files_sharing/api/v1/shares/{id}")
                    .route(web::get().to(my_jcloud::api::apps::sharing::get_share))
                    .route(web::put().to(my_jcloud::api::apps::sharing::update_share))
                    .route(web::delete().to(my_jcloud::api::apps::sharing::delete_share)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/files_sharing/api/v1/sharees")
                    .route(web::get().to(my_jcloud::api::apps::sharing::sharees)),
            )
            .service(
                web::resource("/files/share")
                    .route(web::post().to(my_jcloud::web::files::create_share)),
            )
            .service(
                web::resource("/files/thumb").route(web::get().to(my_jcloud::web::files::thumb)),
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
            // POST-only logout (batch-2 CSRF item): GET /logout was a
            // state-changing GET any <img src> could trigger.
            .service(web::resource("/logout").route(web::post().to(my_jcloud::web::login::logout)))
            .service(
                web::resource("/login")
                    .route(web::get().to(my_jcloud::web::login::show))
                    .route(web::post().to(my_jcloud::web::login::submit)),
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

/// Create a user with an app password; returns (username, password, user_id, pool).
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

/// Full WebDAV round trip: MKCOL, PUT, GET, PROPFIND, MOVE, COPY, DELETE,
/// plus files_metadata indexing and used_bytes accounting.
#[actix_web::test]
async fn webdav_roundtrip() {
    let data_dir = temp_data_dir("webdav-roundtrip");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    // MKCOL
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/files/walter/Documents",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 201, "MKCOL");

    // PUT a file
    let contents = b"# Hello from jcloud\n";
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/Documents/notes.md",
        &auth_slice,
        contents,
    )
    .await;
    assert_eq!(status, 201, "PUT");

    // GET verifies content + headers
    let (status, body) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/walter/Documents/notes.md",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "GET");
    assert_eq!(body, contents);

    // HEAD returns headers without body
    let (status, body) = http(
        server.addr,
        "HEAD",
        "/remote.php/dav/files/walter/Documents/notes.md",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "HEAD");
    assert!(body.is_empty(), "HEAD body should be empty");

    // PROPFIND depth 1 -> multistatus with Nextcloud properties
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        "/remote.php/dav/files/walter/Documents",
        &[("Depth", "1"), (auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND");
    let xml = String::from_utf8_lossy(&body);
    assert!(xml.contains("<d:multistatus"), "multistatus root: {xml}");
    assert!(xml.contains("notes.md"), "lists notes.md");
    assert!(xml.contains("<oc:fileid>"), "oc:fileid present");
    assert!(xml.contains("<oc:id>"), "oc:id present");
    assert!(xml.contains("<oc:permissions>"), "oc:permissions present");
    assert!(
        xml.contains("<oc:permissions>RGDNVCK</oc:permissions>"),
        "directory permission letters: {xml}"
    );
    assert!(
        xml.contains("<oc:permissions>RGDNVW</oc:permissions>"),
        "file permission letters: {xml}"
    );
    assert!(xml.contains("<d:getetag>"), "getetag present");

    // files_metadata indexed with correct attributes
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let row: (i64, String, String, i64, i8) = sqlx::query_as(
        "SELECT file_id, rel_path, parent_path, size_bytes, is_dir FROM files_metadata WHERE user_id = ? AND rel_path = ?",
    )
    .bind(&user_id)
    .bind("Documents/notes.md")
    .fetch_one(&pool)
    .await
    .expect("metadata row");
    assert!(row.0 > 0, "file_id assigned");
    assert_eq!(row.2, "Documents");
    assert_eq!(row.3, contents.len() as i64);
    assert_eq!(row.4, 0);

    // used_bytes updated
    let used: i64 = sqlx::query_scalar("SELECT used_bytes FROM users WHERE id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("used_bytes");
    assert_eq!(used, contents.len() as i64);

    // MOVE
    let (status, _) = http(
        server.addr,
        "MOVE",
        "/remote.php/dav/files/walter/Documents/notes.md",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            (
                "Destination",
                "/remote.php/dav/files/walter/Documents/notes2.md",
            ),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 201, "MOVE");

    let (status, body) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/walter/Documents/notes2.md",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "GET moved file");
    assert_eq!(body, contents);

    let (status, _) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/walter/Documents/notes.md",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 404, "old path gone");

    // COPY
    let (status, _) = http(
        server.addr,
        "COPY",
        "/remote.php/dav/files/walter/Documents/notes2.md",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            (
                "Destination",
                "/remote.php/dav/files/walter/Documents/notes3.md",
            ),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 201, "COPY");

    // DELETE the copy; metadata row must go too
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/files/walter/Documents/notes3.md",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 204, "DELETE");
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM files_metadata WHERE user_id = ? AND rel_path = ?",
    )
    .bind(&user_id)
    .bind("Documents/notes3.md")
    .fetch_one(&pool)
    .await
    .expect("count");
    assert_eq!(count, 0, "metadata removed");

    // Share preservation across MOVE: a share row pointing at the moved
    // file must survive another MOVE, re-pointed at the item's new index
    // row (the old row cascade-deletes, so restore must re-insert it).
    let moved_id: i64 =
        sqlx::query_scalar("SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?")
            .bind(&user_id)
            .bind("Documents/notes2.md")
            .fetch_one(&pool)
            .await
            .expect("moved row id");
    sqlx::query(
        "INSERT INTO public_shares (id, token, user_id, file_id, password_hash, \
         expires_at, download_count, created_at) \
         VALUES (?, ?, ?, ?, NULL, NULL, 0, ?)",
    )
    .bind("share-move-test")
    .bind("movesurvive")
    .bind(&user_id)
    .bind(moved_id)
    .bind(crate::auth::users::now_utc())
    .execute(&pool)
    .await
    .expect("share row");
    let (status, _) = http(
        server.addr,
        "MOVE",
        "/remote.php/dav/files/walter/Documents/notes2.md",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            (
                "Destination",
                "/remote.php/dav/files/walter/Documents/notes4.md",
            ),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 201, "MOVE for share test");
    let share_row: Option<(i64, String)> = sqlx::query_as(
        "SELECT ps.file_id, fm.rel_path FROM public_shares ps \
         JOIN files_metadata fm ON fm.file_id = ps.file_id \
         WHERE ps.token = ?",
    )
    .bind("movesurvive")
    .fetch_optional(&pool)
    .await
    .expect("share lookup");
    let (file_id, rel_path) = share_row.expect("share survived the MOVE");
    assert_eq!(rel_path, "Documents/notes4.md", "share follows the move");
    assert_ne!(file_id, moved_id, "share re-pointed at the new row");

    server._handle.abort();
}

/// NG chunked upload (chunked v2), as the desktop client performs it for
/// files > initialChunkSize: MKCOL-with-destination session, zero-padded
/// chunk PUTs, PROPFIND on staging for resume, and the final assembly MOVE
/// of the synthesized `.file` node, which must return an OC-FileID header.
#[actix_web::test]
async fn chunked_upload_assembly() {
    let data_dir = temp_data_dir("chunked");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "chunky").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let half1 = b"AAAA".repeat(100);
    let half2 = b"BBBB".repeat(100);
    let total = (half1.len() + half2.len()).to_string();

    // 1. MKCOL the staging dir (client sends OC-Total-Length + Destination).
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/uploads/chunky/upload-1",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("OC-Total-Length", total.as_str()),
            ("Destination", "/remote.php/dav/files/chunky/big.bin"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 201, "MKCOL staging session");

    // 2. PUT the chunks with NG zero-padded names.
    for (part, offset, data) in [
        ("00001", "0", &half1[..]),
        ("00002", half1.len().to_string().as_str(), &half2[..]),
    ] {
        let path = format!("/remote.php/dav/uploads/chunky/upload-1/{part}");
        let (status, _) = http(
            server.addr,
            "PUT",
            &path,
            &[
                (auth.0.as_str(), auth.1.as_str()),
                ("OC-Chunk-Offset", offset),
                ("OC-Total-Length", total.as_str()),
            ],
            data,
        )
        .await;
        assert_eq!(status, 201, "PUT part {part}");
    }

    // 3. Staging is invisible to the files tree (sibling directory).
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        "/remote.php/dav/files/chunky",
        &[("Depth", "1"), (auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND files root");
    let xml = String::from_utf8_lossy(&body);
    assert!(
        !xml.contains("uploads"),
        "staging must not appear in the files tree: {xml}"
    );

    // 3b. Resume listing: PROPFIND Depth:1 on the staging dir (what the
    //     client's LsColJob sends) returns 207 with the chunk names.
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        "/remote.php/dav/uploads/chunky/upload-1",
        &[("Depth", "1"), (auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 207, "staging PROPFIND (resume)");
    let xml = String::from_utf8_lossy(&body);
    assert!(
        xml.contains("00001") && xml.contains("00002"),
        "chunks listed: {xml}"
    );
    assert!(
        xml.contains("/remote.php/dav/uploads/chunky/upload-1/00001"),
        "staging hrefs stay under the uploads path: {xml}"
    );

    // 4. Final assembly MOVE of the virtual `.file` node -> 201 + OC-FileID.
    let (status, headers, _) = http_with_headers(
        server.addr,
        "MOVE",
        "/remote.php/dav/uploads/chunky/upload-1/.file",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("Destination", "/remote.php/dav/files/chunky/big.bin"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 201, "MOVE .file");
    assert!(
        headers.to_lowercase().contains("oc-fileid:"),
        "OC-FileID response header required by the client: {headers}"
    );

    // 5. Assembled content, indexed metadata, correct quota accounting.
    let (status, body) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/chunky/big.bin",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "GET assembled file");
    let expected = [half1, half2].concat();
    assert_eq!(body, expected, "parts concatenated in order");

    // Staging directory removed
    let (status, _) = http(
        server.addr,
        "GET",
        "/remote.php/dav/uploads/chunky/upload-1",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 404, "staging removed");

    // Metadata indexed
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM files_metadata WHERE user_id = ? AND rel_path = 'big.bin'",
    )
    .bind(&user_id)
    .fetch_one(&pool)
    .await
    .expect("count");
    assert_eq!(count, 1, "big.bin indexed");

    // used_bytes counts the assembled file only (staging never counted)
    let used: i64 = sqlx::query_scalar("SELECT used_bytes FROM users WHERE id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("used_bytes");
    assert_eq!(used, expected.len() as i64, "quota reflects assembled file");

    server._handle.abort();
}

/// The assembly MOVE itself must honour the quota (batch-2 item: chunked
/// -assembly quota bypass, SEC-ARCH-REVIEW.md:79). Chunks stage without
/// counting; if the quota shrinks below the assembled total before the
/// final MOVE, the MOVE rejects 507, removes the assembled file, and
/// leaks no quota (C-4's `try_adjust_used_bytes` gate).
#[actix_web::test]
async fn chunked_assembly_over_quota_rejected() {
    let data_dir = temp_data_dir("chunkquota");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "chunkquota").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    // 100-byte quota; stage an 80-byte upload, then shrink the quota to
    // 50 before the assembly MOVE (simulates concurrent consumption).
    sqlx::query("UPDATE users SET quota_bytes = 100 WHERE id = ?")
        .bind(&user_id)
        .execute(&pool)
        .await
        .expect("set quota");

    let chunk = b"C".repeat(40);
    let total = (chunk.len() * 2).to_string();
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/uploads/chunkquota/merge-1",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("OC-Total-Length", total.as_str()),
            ("Destination", "/remote.php/dav/files/chunkquota/merged.bin"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 201, "MKCOL staging session");

    for (part, offset) in [("00001", "0"), ("00002", "40")] {
        let path = format!("/remote.php/dav/uploads/chunkquota/merge-1/{part}");
        let (status, _) = http(
            server.addr,
            "PUT",
            &path,
            &[
                (auth.0.as_str(), auth.1.as_str()),
                ("OC-Chunk-Offset", offset),
                ("OC-Total-Length", total.as_str()),
            ],
            &chunk,
        )
        .await;
        assert_eq!(status, 201, "PUT part {part}");
    }

    // Staging never counted toward quota.
    let used: i64 = sqlx::query_scalar("SELECT used_bytes FROM users WHERE id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("used_bytes");
    assert_eq!(used, 0, "staging chunks never counted");

    sqlx::query("UPDATE users SET quota_bytes = 50 WHERE id = ?")
        .bind(&user_id)
        .execute(&pool)
        .await
        .expect("shrink quota");

    // 80-byte assembly against a 50-byte quota -> 507 at the MOVE.
    let (status, _) = http(
        server.addr,
        "MOVE",
        "/remote.php/dav/uploads/chunkquota/merge-1/.file",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("Destination", "/remote.php/dav/files/chunkquota/merged.bin"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 507, "assembly over quota -> 507, got {status}");

    // No quota leak, no phantom file or index row.
    let used: i64 = sqlx::query_scalar("SELECT used_bytes FROM users WHERE id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("used_bytes");
    assert_eq!(used, 0, "no quota leak after rejected assembly");

    let (status, _) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/chunkquota/merged.bin",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 404, "rejected assembly leaves no file");

    let rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM files_metadata WHERE user_id = ? AND rel_path = 'merged.bin'",
    )
    .bind(&user_id)
    .fetch_one(&pool)
    .await
    .expect("count");
    assert_eq!(rows, 0, "no phantom index row");

    server._handle.abort();
}

/// X-OC-Mtime overflow edge (batch-2 item S-2/C-6): a client-supplied
/// value outside i64 range must be rejected deterministically (400)
/// instead of saturating into the `-i64::MIN` debug panic or a silently
/// absurd mtime (NaN -> epoch 0, 1e30 -> i64::MAX).
#[actix_web::test]
async fn x_oc_mtime_out_of_range_rejected() {
    let data_dir = temp_data_dir("ocmtime");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "ocmtime").await;
    let auth = basic(&username, &password);

    // Control: a normal epoch-seconds value is accepted.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/ocmtime/control.bin",
        &[
            ("Authorization", auth.1.as_str()),
            ("X-OC-Mtime", "1700000000"),
        ],
        b"control",
    )
    .await;
    assert_eq!(status, 201, "normal X-OC-Mtime accepted, got {status}");

    for (value, name) in [
        ("-1e30", "neg-overflow.bin"), // saturates to i64::MIN; -i64::MIN panics
        ("1e30", "pos-overflow.bin"),  // saturates to i64::MAX; absurd mtime
        ("NaN", "nan.bin"),            // silently becomes epoch 0
        ("inf", "inf.bin"),            // saturates to i64::MAX
    ] {
        let path = format!("/remote.php/dav/files/ocmtime/{name}");
        let (status, _) = http(
            server.addr,
            "PUT",
            &path,
            &[("Authorization", auth.1.as_str()), ("X-OC-Mtime", value)],
            b"x",
        )
        .await;
        assert_eq!(status, 400, "X-OC-Mtime {value} -> 400, got {status}");
    }

    server._handle.abort();
}

/// S-3: the paginate arithmetic must saturate — an `X-NC-Paginate-Count`
/// at i64::MAX used to overflow `count + 1` and panic the handler instead
/// of answering 207 with the full result set.
#[actix_web::test]
async fn report_search_paginate_count_saturates() {
    let data_dir = temp_data_dir("s3-paginate");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "s3pag").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    for name in ["alpha.txt", "beta.txt"] {
        let (status, _) = http(
            server.addr,
            "PUT",
            &format!("/remote.php/dav/files/s3pag/{name}"),
            &auth_slice,
            b"x",
        )
        .await;
        assert_eq!(status, 201, "PUT {name}, got {status}");
    }

    let body = br#"<?xml version="1.0" encoding="utf-8" ?>
<oc:searchrequest xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
  <oc:search>
    <d:where>
      <d:like>
        <d:prop><d:displayname/></d:prop>
        <d:literal>%txt%</d:literal>
      </d:like>
    </d:where>
  </oc:search>
</oc:searchrequest>"#
        .to_vec();
    let (status, resp_headers, resp) = http_with_headers(
        server.addr,
        "REPORT",
        "/remote.php/dav/files/s3pag",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("X-NC-Paginate", "true"),
            ("X-NC-Paginate-Count", "9223372036854775807"),
        ],
        &body,
    )
    .await;
    assert_eq!(
        status, 207,
        "i64::MAX paginate count -> 207, got {status} ({resp_headers})"
    );
    let xml = String::from_utf8_lossy(&resp);
    assert!(
        xml.contains("alpha.txt") && xml.contains("beta.txt"),
        "both hits: {xml}"
    );
    // The page covers every row, so no next-page token may be emitted.
    assert!(
        !resp_headers.contains("X-NC-Paginate-Token"),
        "no pagination token when the page is complete: {resp_headers}"
    );

    server._handle.abort();
}

/// O-6: the trashbin listing is capped; a truncated multistatus reports
/// the full entry count via `X-OC-Total-Files` (Nextcloud's convention).
#[actix_web::test]
async fn trashbin_listing_capped_with_total_header() {
    let data_dir = temp_data_dir("o6-trashbin");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "o6trash").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    // One real entry via DELETE, then enough direct rows to exceed the cap.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/o6trash/victim.txt",
        &auth_slice,
        b"data",
    )
    .await;
    assert_eq!(status, 201, "PUT, got {status}");
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/files/o6trash/victim.txt",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 204, "DELETE, got {status}");

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    for i in 0..1000 {
        sqlx::query(
            "INSERT INTO trashbin (user_id, original_path, storage_path, is_dir, \
             size_bytes, deleted_at, expires_at) VALUES (?, ?, ?, 0, 1, ?, '2099-01-01T00:00:00Z')",
        )
        .bind(&user_id)
        .bind(format!("fake-{i}.txt"))
        .bind(format!("/tmp/o6-trashbin/{i}"))
        .bind(format!("2026-12-27T00:{:02}:{:02}Z", i / 60, i % 60))
        .execute(&pool)
        .await
        .expect("insert trashbin row");
    }

    let (status, head, body) = http_with_headers(
        server.addr,
        "PROPFIND",
        "/remote.php/dav/trashbin/o6trash/trash",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND, got {status}");
    let xml = String::from_utf8_lossy(&body);
    let responses = xml.matches("<d:response>").count();
    assert_eq!(responses, 1001, "entry responses, got {responses}");

    // 1001 entries exceed the 1000 cap: the listing truncates and says so.
    let total = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("x-oc-total-files")
                .then(|| v.trim().to_string())
        })
        .expect("X-OC-Total-Files header on a truncated listing");
    assert_eq!(total, "1001", "total count, got {total}");

    server._handle.abort();
}

/// C-10: token collisions on restore must resolve deterministically
/// (first-wins) — this pins the resolution the `tracing::warn` reports: a
/// token duplicated inside a snapshot keeps the first share; a token
/// already held by an existing row keeps that row.
#[actix_web::test]
async fn restore_shares_token_collisions_first_wins() {
    let data_dir = temp_data_dir("c10-shares");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "c10shares").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    // An indexed file for the share FK.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/c10shares/doc.txt",
        &auth_slice,
        b"data",
    )
    .await;
    assert_eq!(status, 201, "PUT, got {status}");

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let file_id: i64 =
        sqlx::query_scalar("SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?")
            .bind(&user_id)
            .bind("doc.txt")
            .fetch_one(&pool)
            .await
            .expect("file id");

    let snap = |id: &str, token: &str| webdav::storage::ShareSnapshot {
        id: id.to_string(),
        token: token.to_string(),
        seq: None,
        rel_path: "doc.txt".to_string(),
        password_hash: None,
        expires_at: None,
        download_count: 0,
        created_at: "2026-12-27T00:00:00Z".to_string(),
    };

    // An existing row already holds token "taken" (id "old").
    sqlx::query(
        "INSERT INTO public_shares (id, token, user_id, file_id, download_count, \
         created_at) VALUES ('old', 'taken', ?, ?, 0, '2026-01-01T00:00:00Z')",
    )
    .bind(&user_id)
    .bind(file_id)
    .execute(&pool)
    .await
    .expect("seed existing share");

    let restored = webdav::storage::restore_shares(
        &pool,
        &user_id,
        &[
            snap("new", "taken"), // collides with the existing row
            snap("a", "dup"),     // duplicated inside the snapshot …
            snap("b", "dup"),     // … first-wins keeps "a"
        ],
        "",
        "",
    )
    .await
    .expect("restore_shares");

    // Only the first-wins row lands: "old" keeps "taken", "a" keeps "dup";
    // "new" and "b" both lose their ON CONFLICT.
    assert_eq!(restored, 1, "restored count, got {restored}");
    let ids: Vec<String> =
        sqlx::query_scalar("SELECT id FROM public_shares WHERE user_id = ? ORDER BY token")
            .bind(&user_id)
            .fetch_all(&pool)
            .await
            .expect("share ids");
    assert_eq!(
        ids,
        vec!["a".to_string(), "old".to_string()],
        "collision resolution"
    );

    server._handle.abort();
}

/// P-8: the ETag a client sees must be stable across GET/PROPFIND — the
/// index-served etag and the stat-computed one must agree byte-for-byte,
/// and conditional GETs must 304 against them.
#[actix_web::test]
async fn etag_stable_across_get_and_propfind() {
    let data_dir = temp_data_dir("p8-etag");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "p8etag").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/p8etag/stable.txt",
        &auth_slice,
        b"hello",
    )
    .await;
    assert_eq!(status, 201, "PUT, got {status}");

    // The GET ETag is stable across repeated requests.
    let get_etag = || {
        let (addr, auth_slice) = (server.addr, &auth_slice);
        async move {
            let (status, head, _) = http_with_headers(
                addr,
                "GET",
                "/remote.php/dav/files/p8etag/stable.txt",
                auth_slice,
                b"",
            )
            .await;
            assert_eq!(status, 200, "GET, got {status}");
            head.lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("etag").then(|| v.trim().to_string())
                })
                .expect("ETag header on GET")
        }
    };
    let etag1 = get_etag().await;
    let etag2 = get_etag().await;
    assert_eq!(etag1, etag2, "ETag stable across GETs");

    // A conditional GET 304s against it.
    let (status, _, _) = http_with_headers(
        server.addr,
        "GET",
        "/remote.php/dav/files/p8etag/stable.txt",
        &[
            ("If-None-Match", etag1.as_str()),
            (auth.0.as_str(), auth.1.as_str()),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 304, "conditional GET, got {status}");

    // PROPFIND reports the same etag for the same file.
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        "/remote.php/dav/files/p8etag",
        &[("Depth", "1"), (auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND, got {status}");
    let xml = String::from_utf8_lossy(&body);
    assert!(
        xml.contains(&etag1),
        "PROPFIND oc:etag == GET ETag ({etag1}): {xml}"
    );

    server._handle.abort();
}

/// C-7: `Depth: infinity` used to walk exactly one level, so nested
/// children never appeared in the response. It must now return the full
/// nested subtree (bounded at PROPFIND_INFINITY_MAX_DEPTH levels).
#[actix_web::test]
async fn propfind_infinity_returns_nested_children() {
    let data_dir = temp_data_dir("depthinf");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "depthinf").await;
    let auth = basic(&username, &password);

    // Nested structure written straight to disk: a/b/c.txt.
    let files = data_dir.path().join("users/depthinf/files");
    std::fs::create_dir_all(files.join("a/b")).expect("mkdir");
    std::fs::write(files.join("a/b/c.txt"), b"deep").expect("write");

    // Depth: 1 lists the immediate child directory only.
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        "/remote.php/dav/files/depthinf/a",
        &[("Depth", "1"), (auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND Depth:1, got {status}");
    let xml = String::from_utf8_lossy(&body);
    assert!(xml.contains("<d:collection"), "Depth:1 lists the child dir");
    assert!(!xml.contains("c.txt"), "Depth:1 must not recurse: {xml}");

    // Depth: infinity returns the nested child too.
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        "/remote.php/dav/files/depthinf/a",
        &[("Depth", "infinity"), (auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND Depth:infinity, got {status}");
    let xml = String::from_utf8_lossy(&body);
    assert!(
        xml.contains("c.txt"),
        "Depth:infinity returns the nested child: {xml}"
    );

    server._handle.abort();
}

/// Quota enforcement: mid-write PUT over the limit is rejected with 507,
/// and a chunked upload whose declared OC-Total-Length exceeds the quota is
/// rejected up front (also 507, per real Nextcloud's QuotaPlugin).
#[actix_web::test]
async fn quota_enforced() {
    let data_dir = temp_data_dir("quota");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "small").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    // 10-byte quota
    sqlx::query("UPDATE users SET quota_bytes = 10 WHERE id = ?")
        .bind(&user_id)
        .execute(&db::init_pool(&server.data_dir).await.expect("pool"))
        .await
        .expect("set quota");

    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/small/too-big.txt",
        &auth_slice,
        b"this is definitely longer than ten bytes",
    )
    .await;
    assert!(status == 507, "quota exceeded -> 507, got {status}");

    // File not left behind
    let (status, _) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/small/too-big.txt",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 404, "partial file cleaned up");

    // Chunked upload declaring more than the quota in OC-Total-Length -> 507
    // before any bytes are written.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/small/claim-big.txt",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("OC-Total-Length", "1000"),
        ],
        b"tiny body",
    )
    .await;
    assert_eq!(status, 507, "OC-Total-Length over quota -> 507");
    let (status, _) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/small/claim-big.txt",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 404, "oversized claim not written");

    // A chunked upload that fits is accepted even though the chunks alone
    // are small (OC-Total-Length governs the whole upload).
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/small/fits.txt",
        &[(auth.0.as_str(), auth.1.as_str()), ("OC-Total-Length", "8")],
        b"1234567",
    )
    .await;
    assert_eq!(status, 201, "within-quota upload accepted");

    server._handle.abort();
}

/// Auth required for WebDAV; OCS capabilities + user endpoints.
#[actix_web::test]
async fn auth_and_ocs() {
    let data_dir = temp_data_dir("ocs");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "ocsuser").await;
    let auth = basic(&username, &password);

    // No credentials -> 401 carrying the Basic challenge (WebDAV clients
    // like KIO/Dolphin need `WWW-Authenticate` to know to resend their
    // credentials; without it they never retry and report a bare failure).
    let (status, headers, _) = http_with_headers(
        server.addr,
        "GET",
        "/remote.php/dav/files/ocsuser/",
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 401, "unauthenticated -> 401");
    assert!(
        headers
            .to_lowercase()
            .contains("www-authenticate: basic realm=\"nextcloud\""),
        "401 advertises the Basic challenge: {headers}"
    );

    // Wrong password -> 401
    let wrong = basic("ocsuser", "WRONG");
    let (status, _) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/ocsuser/",
        &[(wrong.0, wrong.1)],
        b"",
    )
    .await;
    assert_eq!(status, 401, "bad credentials -> 401");

    // Cross-user path -> 403
    let (other, other_pw, _) = seed_user(&server, "otheruser").await;
    let other_auth = basic(&other, &other_pw);
    let (status, _) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/ocsuser/",
        &[(other_auth.0, other_auth.1)],
        b"",
    )
    .await;
    assert_eq!(status, 403, "other user's path -> 403");

    // Capabilities (v1 and v2): desktop gates on `<statuscode>100</statuscode>`
    // for v1 and parses `ocs.data.capabilities` from either format. Both
    // official clients send `OCS-APIRequest: true` on every OCS call.
    for (path, statuscode) in [
        ("/ocs/v1.php/cloud/capabilities", 100),
        ("/ocs/v2.php/cloud/capabilities", 200),
    ] {
        let (status, body) =
            http(server.addr, "GET", path, &[("OCS-APIRequest", "true")], b"").await;
        assert_eq!(status, 200, "capabilities {path}");
        let xml = String::from_utf8_lossy(&body);
        assert!(
            xml.contains(&format!("<statuscode>{statuscode}</statuscode>")),
            "statuscode {statuscode} in {path}: {xml}"
        );
        assert!(
            xml.contains("<bigfilechunking>true</bigfilechunking>"),
            "bigfilechunking in {path}"
        );
        assert!(xml.contains("remote.php/dav"), "webdav-root in {path}");
        assert!(
            xml.contains("<chunking>1.0</chunking>"),
            "dav.chunking in {path}"
        );
        assert!(
            xml.contains("<undelete>true</undelete>"),
            "trashbin-backed undelete=true in {path}"
        );
        assert!(
            xml.contains("<locking>1.0</locking>"),
            "files.locking in {path}"
        );
    }

    // User endpoint (v2): single (not double-nested) <data>, both the
    // camelCase `displayname` and the hyphenated `display-name` keys.
    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/user",
        &[
            ("OCS-APIRequest", "true"),
            (auth.0.as_str(), auth.1.as_str()),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 200, "ocs user");
    let xml = String::from_utf8_lossy(&body);
    assert!(xml.contains("<id>ocsuser</id>"), "user id in {xml}");
    assert!(xml.contains("<quota>"), "quota block in {xml}");
    assert_eq!(
        xml.matches("<data>").count(),
        1,
        "single <data> element in {xml}"
    );
    assert!(xml.contains("<displayname>"), "displayname key in {xml}");
    assert!(xml.contains("<display-name>"), "display-name key in {xml}");

    // D12: `language`/`timezone` are always present (empty when unset);
    // `additional_mail` follows the `groups` array pattern and is omitted
    // entirely when empty.
    assert!(
        xml.contains("<language></language>"),
        "empty language key in {xml}"
    );
    assert!(
        xml.contains("<timezone></timezone>"),
        "empty timezone key in {xml}"
    );
    assert!(
        !xml.contains("<additional_mail>"),
        "empty additional_mail omitted in {xml}"
    );

    // D12: populate the profile fields through a second pool (the server
    // task owns the first one) and re-read them on both wire formats.
    let profile_pool = db::init_pool(data_dir.path())
        .await
        .expect("second pool for D12 profile seed");
    sqlx::query(
        "UPDATE users SET language = ?, timezone = ?, additional_mail = ? WHERE username = ?",
    )
    .bind("de_DE")
    .bind("Europe/Berlin")
    .bind(r#"["alt@example.org","work@example.org"]"#)
    .bind("ocsuser")
    .execute(&profile_pool)
    .await
    .expect("seed D12 profile fields");

    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/user",
        &[
            ("OCS-APIRequest", "true"),
            (auth.0.as_str(), auth.1.as_str()),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 200, "ocs user after D12 profile seed");
    let xml = String::from_utf8_lossy(&body);
    assert!(
        xml.contains("<language>de_DE</language>"),
        "language value in {xml}"
    );
    assert!(
        xml.contains("<timezone>Europe/Berlin</timezone>"),
        "timezone value in {xml}"
    );
    assert!(
        xml.contains("<additional_mail><element>alt@example.org</element><element>work@example.org</element></additional_mail>"),
        "additional_mail elements in {xml}"
    );

    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/user?format=json",
        &[
            ("OCS-APIRequest", "true"),
            (auth.0.as_str(), auth.1.as_str()),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 200, "ocs user json after D12 profile seed");
    let json: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&body)).expect("user json body");
    assert_eq!(json["ocs"]["data"]["language"], "de_DE");
    assert_eq!(json["ocs"]["data"]["timezone"], "Europe/Berlin");
    assert_eq!(json["ocs"]["data"]["additional_mail"][0], "alt@example.org");
    assert_eq!(
        json["ocs"]["data"]["additional_mail"][1],
        "work@example.org"
    );

    // User endpoint (v1): route exists and carries statuscode 100.
    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v1.php/cloud/user",
        &[
            ("OCS-APIRequest", "true"),
            (auth.0.as_str(), auth.1.as_str()),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 200, "ocs user v1");
    let xml = String::from_utf8_lossy(&body);
    assert!(
        xml.contains("<statuscode>100</statuscode>"),
        "v1 statuscode in {xml}"
    );
    assert!(xml.contains("<id>ocsuser</id>"), "v1 user id in {xml}");

    // `?format=json` on capabilities: desktop's JsonApiJob parses this shape.
    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/capabilities?format=json",
        &[("OCS-APIRequest", "true")],
        b"",
    )
    .await;
    assert_eq!(status, 200, "capabilities json");
    let json: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&body)).expect("capabilities json body");
    assert_eq!(json["ocs"]["meta"]["statuscode"], 200);
    assert_eq!(
        json["ocs"]["data"]["capabilities"]["dav"]["chunking"],
        "1.0"
    );
    assert_eq!(
        json["ocs"]["data"]["capabilities"]["files"]["undelete"],
        true
    );
    assert_eq!(
        json["ocs"]["data"]["capabilities"]["files"]["locking"],
        "1.0"
    );
    assert_eq!(
        json["ocs"]["data"]["capabilities"]["files"]["api-feature-lock-type"],
        true
    );
    assert_eq!(
        json["ocs"]["data"]["capabilities"]["core"]["webdav-root"],
        "remote.php/dav"
    );

    // `?format=json` on v1 user: statuscode 100 inside the envelope.
    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v1.php/cloud/user?format=json",
        &[
            ("OCS-APIRequest", "true"),
            (auth.0.as_str(), auth.1.as_str()),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 200, "ocs user json");
    let json: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&body)).expect("user json body");
    assert_eq!(json["ocs"]["meta"]["statuscode"], 100);
    assert_eq!(json["ocs"]["data"]["id"], "ocsuser");
    assert!(json["ocs"]["data"]["display-name"].is_string());

    server._handle.abort();
}

/// OCS format negotiation the way the official mobile clients drive it:
/// NextcloudKit sends `Accept: application/json` on every OCS request and
/// parses the body as JSON unconditionally (`getUserProfile(json:)` in
/// NextcloudKit; the app then reports "The server sent an unexpected
/// response" when the body does not decode). Real Nextcloud honours that
/// header (`IRequest::getFormat`: format parameter, else Accept, else XML),
/// so the OCS endpoints must negotiate the same way. Also covers the
/// per-user metadata endpoint the app calls right after login
/// (`getUserMetadata`), whose visibility mirrors the real server.
#[actix_web::test]
async fn ocs_accept_header_negotiation_and_user_metadata() {
    let data_dir = temp_data_dir("ocs-negotiation");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "iosuser").await;
    let auth = basic(&username, &password);

    // An admin account, to prove cross-user visibility later on.
    let pool = db::init_pool(&server.data_dir).await.expect("admin pool");
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = server.data_dir.clone();
    let admin = auth::users::create_user(&pool, &cfg, "iosadmin", "iosadmin@example.com", "admin")
        .await
        .expect("create admin");
    let (_admin_id, admin_plain) = auth::app_passwords::create_app_password(
        &pool,
        &admin.id,
        "Admin Client",
        &cfg.auth.session_secret,
    )
    .await
    .expect("admin app password");
    let admin_auth = basic("iosadmin", &admin_plain);

    // 1. The exact iOS request shape: Accept: application/json, no format
    //    parameter -> JSON carrying every field NextcloudKit decodes.
    let (status, headers, body) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/user",
        &[
            ("Accept", "application/json"),
            (auth.0.as_str(), auth.1.as_str()),
            ("OCS-APIRequest", "true"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 200, "accept-json -> 200");
    assert!(
        headers
            .to_lowercase()
            .contains("content-type: application/json"),
        "json content-type negotiated from the Accept header: {headers}"
    );
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json body");
    assert_eq!(json["ocs"]["meta"]["statuscode"], 200, "v2 statuscode 200");
    assert_eq!(json["ocs"]["data"]["id"], username.as_str(), "profile id");
    assert!(
        json["ocs"]["data"]["display-name"].is_string(),
        "display-name"
    );
    assert_eq!(
        json["ocs"]["data"]["enabled"], true,
        "enabled for active user"
    );
    assert!(json["ocs"]["data"]["groups"].is_array(), "groups array");
    for key in ["free", "used", "total", "relative", "quota"] {
        assert!(
            json["ocs"]["data"]["quota"][key].is_number(),
            "quota.{key} present for the iOS profile parse"
        );
    }

    // 2. No Accept, no format parameter -> XML, the real server's default.
    let (status, headers, body) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/user",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("OCS-APIRequest", "true"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 200, "no negotiation -> 200");
    assert!(
        headers.to_lowercase().contains("content-type: text/xml"),
        "default format stays XML: {headers}"
    );
    let xml = String::from_utf8_lossy(&body);
    assert!(
        xml.contains("<enabled>true</enabled>"),
        "enabled in XML: {xml}"
    );
    assert!(xml.contains("<quota>"), "quota block in XML: {xml}");

    // 3. An explicit format parameter still wins over the Accept header.
    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/user?format=json",
        &[
            ("Accept", "text/xml"),
            (auth.0.as_str(), auth.1.as_str()),
            ("OCS-APIRequest", "true"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 200, "format=json -> 200");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("format=json body");
    assert_eq!(json["ocs"]["meta"]["statuscode"], 200);

    // 4. Per-user metadata (the app's post-login profile refresh): own row
    //    is readable, another user's row is not — unless you are an admin.
    let own = format!("/ocs/v2.php/cloud/users/{username}");
    let other = "/ocs/v2.php/cloud/users/iosadmin";
    let (status, _) = http(
        server.addr,
        "GET",
        &own,
        &[
            ("Accept", "application/json"),
            (auth.0.as_str(), auth.1.as_str()),
            ("OCS-APIRequest", "true"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 200, "own metadata readable");
    let (status, _) = http(
        server.addr,
        "GET",
        other,
        &[
            ("Accept", "application/json"),
            (auth.0.as_str(), auth.1.as_str()),
            ("OCS-APIRequest", "true"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 404, "non-admin reading someone else -> 404");
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/ocs/v2.php/cloud/users/{username}"),
        &[
            ("Accept", "application/json"),
            (admin_auth.0.as_str(), admin_auth.1.as_str()),
            ("OCS-APIRequest", "true"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 200, "admin reads any row");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("admin json body");
    assert_eq!(
        json["ocs"]["data"]["id"],
        username.as_str(),
        "admin sees target row"
    );
    assert_eq!(
        json["ocs"]["data"]["groups"].as_array().map(|g| g.len()),
        Some(0),
        "target is not an admin"
    );

    // The admin's own profile carries the admin group.
    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/users/iosadmin",
        &[
            ("Accept", "application/json"),
            (admin_auth.0.as_str(), admin_auth.1.as_str()),
            ("OCS-APIRequest", "true"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 200, "admin reads own row");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("admin own body");
    assert_eq!(
        json["ocs"]["data"]["groups"][0], "admin",
        "admin profile carries the admin group"
    );

    server._handle.abort();
}

/// D6 OCS hardening: the `OCS-APIRequest: true` request header is enforced
/// (412 otherwise), capabilities responses are ETagged with 304 support, no
/// stray `OCS-ApiRequest` response header is emitted, and the reported
/// version is configurable.
#[actix_web::test]
async fn ocs_hardening() {
    let data_dir = temp_data_dir("ocs-hardening");
    let server = spawn_server_with(data_dir.path().to_path_buf(), Some("9.8.7.6")).await;
    let (username, password, _user_id) = seed_user(&server, "hardening").await;
    let auth = basic(&username, &password);

    // Missing header -> 412 (real server precondition).
    let (status, _) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/capabilities",
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 412, "missing OCS-APIRequest -> 412");

    // Header present but not "true" -> 412.
    let (status, _) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/capabilities",
        &[("OCS-APIRequest", "false")],
        b"",
    )
    .await;
    assert_eq!(status, 412, "OCS-APIRequest: false -> 412");

    // With the header: 200, no ETag on the unconditional response (O-8 —
    // the content hash is only paid for when the client sent INM), and no
    // stray response header.
    let (status, headers, body) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/capabilities",
        &[("OCS-APIRequest", "true")],
        b"",
    )
    .await;
    assert_eq!(status, 200, "capabilities with header");
    assert!(
        !headers.to_lowercase().contains("ocs-apirequest:"),
        "no stray OCS-ApiRequest response header: {headers}"
    );
    assert!(
        !headers.to_lowercase().contains("etag:"),
        "unconditional capabilities carry no ETag (O-8): {headers}"
    );
    let _ = body;

    // A conditional request pays for the hash: a stale INM -> 200 with the
    // fresh ETag so caching can start.
    let (status, headers, _) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/capabilities",
        &[
            ("OCS-APIRequest", "true"),
            ("If-None-Match", "\"deadbeef\""),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 200, "stale If-None-Match -> 200");
    let etag = headers
        .lines()
        .find(|l| l.to_lowercase().starts_with("etag:"))
        .and_then(|l| l.split_once(':').map(|(_, v)| v.trim().to_string()))
        .expect("ETag header on conditional capabilities");
    assert!(
        etag.starts_with('"') && etag.ends_with('"'),
        "quoted etag: {etag}"
    );

    // If-None-Match with the current etag -> 304.
    let (status, _, _) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/capabilities",
        &[("OCS-APIRequest", "true"), ("If-None-Match", etag.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 304, "matching If-None-Match -> 304");

    // If-None-Match: * matches any current representation (RFC 9110).
    // The OCS path now shares the RFC-correct `etag_list_matches` from
    // `webdav::handlers` (batch-2 item 3), so the wildcard answers 304
    // instead of being compared as a literal etag.
    let (status, _, _) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/capabilities",
        &[("OCS-APIRequest", "true"), ("If-None-Match", "*")],
        b"",
    )
    .await;
    assert_eq!(status, 304, "If-None-Match: * -> 304");

    // The configured version surfaces on status.php and capabilities.
    let (status, body) = http(
        server.addr,
        "GET",
        "/status.php",
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "status.php");
    let json: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&body)).expect("status json");
    assert_eq!(json["version"], "9.8.7.6");
    assert_eq!(json["versionstring"], "9.8.7");

    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/capabilities",
        &[("OCS-APIRequest", "true")],
        b"",
    )
    .await;
    assert_eq!(status, 200, "capabilities");
    let xml = String::from_utf8_lossy(&body);
    assert!(
        xml.contains("<version>9.8.7.6</version>"),
        "configurable version in capabilities: {xml}"
    );

    // The user endpoint enforces the header too.
    let (status, _) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/user",
        &[(auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 412, "ocs user without OCS-APIRequest -> 412");

    server._handle.abort();
}
/// X-OC-Mtime handling on PUT and MOVE, plus the synthesized `oc:id` for the
/// user files root (no files_metadata row).
#[actix_web::test]
async fn mtime_and_root_propfind() {
    let data_dir = temp_data_dir("mtime");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "mtimeman").await;
    let auth = basic(&username, &password);
    let auth_slice: Vec<(String, String)> = vec![(auth.0.clone(), auth.1.clone())];

    // PUT with X-OC-Mtime -> acknowledged and applied.
    // 1600000000 = 2020-09-13T08:26:40Z
    let mut put_headers: Vec<(String, String)> = auth_slice.clone();
    put_headers.push(("X-OC-Mtime".to_string(), "1600000000".to_string()));
    let (status, headers, _) = http_with_headers(
        server.addr,
        "PUT",
        "/remote.php/dav/files/mtimeman/old.txt",
        &put_headers,
        b"mtime me",
    )
    .await;
    assert_eq!(status, 201, "PUT with X-OC-Mtime");
    assert!(
        headers.to_lowercase().contains("x-oc-mtime: accepted"),
        "X-OC-MTime acceptance header: {headers}"
    );

    // GET reports the restored mtime, not the upload time.
    let (status, headers, _) = http_with_headers(
        server.addr,
        "GET",
        "/remote.php/dav/files/mtimeman/old.txt",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "GET");
    assert!(
        headers.contains("Sep 2020"),
        "Last-Modified honors X-OC-Mtime: {headers}"
    );

    // PROPFIND on the tracked file -> 207 with non-empty oc:id and file perms.
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        "/remote.php/dav/files/mtimeman/old.txt",
        &[("Depth", "0"), (auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND file");
    let xml = String::from_utf8_lossy(&body);
    assert!(
        xml.contains("<oc:permissions>RGDNVW</oc:permissions>"),
        "file permission letters: {xml}"
    );
    let after = xml.split("<oc:id>").nth(1).expect("oc:id tag");
    let id_value = after.split("</oc:id>").next().expect("oc:id close tag");
    assert!(!id_value.is_empty(), "oc:id must be non-empty: {xml}");

    // PROPFIND on the user root -> 207 with the -1 sentinel oc:id.
    // Android 35.x `OCFile.getLocalId()` parses `remoteId.substring(0, 8)`
    // as a Long whenever the value exceeds 8 characters (the 2026-12-30
    // on-device crash: `root-mtimeman` -> "root-mtim" ->
    // NumberFormatException inside RefreshFolderOperation), so the
    // sentinel must keep the `{8-char numeric}{instance_id}` shape.
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        "/remote.php/dav/files/mtimeman",
        &[("Depth", "0"), (auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND root");
    let xml = String::from_utf8_lossy(&body);
    let after = xml.split("<oc:id>").nth(1).expect("oc:id tag");
    let id_value = after.split("</oc:id>").next().expect("oc:id close tag");
    assert_eq!(
        id_value, "-0000001ocb1smt20ext3",
        "root oc:id sentinel: {xml}"
    );
    // Mirror OCFile.getLocalId(): first 8 chars, leading zeros stripped,
    // must parse as a Long (Java trimStart('0') + Long.parseLong).
    let prefix: String = id_value.chars().take(8).collect();
    assert_eq!(
        prefix.trim_start_matches('0').parse::<i64>().ok(),
        Some(-1),
        "Android getLocalId() must parse the sentinel prefix: {xml}"
    );
    assert!(
        xml.contains("<oc:permissions>RGDNVCK</oc:permissions>"),
        "root directory permission letters: {xml}"
    );

    // MOVE with X-OC-Mtime -> applied to the destination, echoed on the response.
    // 1500000000 = 2017-07-14T02:40:00Z
    let mut move_headers: Vec<(String, String)> = auth_slice.clone();
    move_headers.push((
        "Destination".to_string(),
        "/remote.php/dav/files/mtimeman/new.txt".to_string(),
    ));
    move_headers.push(("X-OC-Mtime".to_string(), "1500000000".to_string()));
    let (status, headers, _) = http_with_headers(
        server.addr,
        "MOVE",
        "/remote.php/dav/files/mtimeman/old.txt",
        &move_headers,
        b"",
    )
    .await;
    assert_eq!(status, 201, "MOVE with X-OC-Mtime");
    assert!(
        headers.to_lowercase().contains("x-oc-mtime: accepted"),
        "MOVE acceptance header: {headers}"
    );
    let (status, headers, _) = http_with_headers(
        server.addr,
        "GET",
        "/remote.php/dav/files/mtimeman/new.txt",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "GET moved file");
    assert!(headers.contains("Jul 2017"), "moved file mtime: {headers}");

    server._handle.abort();
}

/// Server-side COPY must carry the source's timestamps onto the copy so
/// `ls -l` on the destination shows the original modify time, not the copy
/// clock (real Nextcloud preserves them).
#[actix_web::test]
async fn copy_preserves_mtime() {
    let data_dir = temp_data_dir("copy-mtime");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "copyman").await;
    let auth = basic(&username, &password);
    let auth_slice: Vec<(String, String)> = vec![(auth.0.clone(), auth.1.clone())];

    // Source with a distinctive mtime (1600000000 = 2020-09-13T08:26:40Z).
    let mut put_headers: Vec<(String, String)> = auth_slice.clone();
    put_headers.push(("X-OC-Mtime".to_string(), "1600000000".to_string()));
    let (status, _, _) = http_with_headers(
        server.addr,
        "PUT",
        "/remote.php/dav/files/copyman/origin.txt",
        &put_headers,
        b"original content",
    )
    .await;
    assert_eq!(status, 201, "PUT source");

    // COPY without any mtime header.
    let (status, _, _) = http_with_headers(
        server.addr,
        "COPY",
        "/remote.php/dav/files/copyman/origin.txt",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("Destination", "/remote.php/dav/files/copyman/copy.txt"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 201, "COPY");

    let src_meta = std::fs::metadata(server.data_dir.join("users/copyman/files/origin.txt"))
        .expect("source on disk");
    let dst_meta = std::fs::metadata(server.data_dir.join("users/copyman/files/copy.txt"))
        .expect("copy on disk");
    assert_eq!(
        dst_meta.modified().expect("copy mtime"),
        src_meta.modified().expect("source mtime"),
        "file COPY must preserve mtime on disk (ls -l view)"
    );

    // Recursive directory COPY keeps child timestamps as well.
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/files/copyman/dirsrc",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 201, "MKCOL dirsrc");
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/copyman/dirsrc/child.txt",
        &auth_slice,
        b"child",
    )
    .await;
    assert_eq!(status, 201, "PUT child");

    let (status, _, _) = http_with_headers(
        server.addr,
        "COPY",
        "/remote.php/dav/files/copyman/dirsrc",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("Destination", "/remote.php/dav/files/copyman/dircopy"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 201, "COPY directory");

    let src_child = std::fs::metadata(server.data_dir.join("users/copyman/files/dirsrc/child.txt"))
        .expect("child on disk");
    let dst_child = std::fs::metadata(
        server
            .data_dir
            .join("users/copyman/files/dircopy/child.txt"),
    )
    .expect("copied child on disk");
    assert_eq!(
        dst_child.modified().expect("child mtime"),
        src_child.modified().expect("source child mtime"),
        "directory COPY must preserve child mtimes"
    );

    server._handle.abort();
}

/// D7 range requests: single-range GETs answer 206 with correct
/// `Content-Range` (closed, open-ended, and suffix forms), unsatisfiable
/// ranges answer 416, and `Accept-Ranges: bytes` is advertised on
/// GET/HEAD/OPTIONS.
#[actix_web::test]
async fn range_requests() {
    let data_dir = temp_data_dir("ranges");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "ranger").await;
    let auth = basic(&username, &password);
    let auth_slice: Vec<(String, String)> = vec![(auth.0.clone(), auth.1.clone())];
    let path = "/remote.php/dav/files/ranger/range.bin";

    let contents: Vec<u8> = (b'0'..=b'9').collect(); // 10 bytes
    let (status, _) = http(server.addr, "PUT", path, &auth_slice, &contents).await;
    assert_eq!(status, 201, "PUT source");

    // Closed range -> 206 + exact slice.
    let (status, headers, body) = http_with_headers(
        server.addr,
        "GET",
        path,
        &[(auth.0.as_str(), auth.1.as_str()), ("Range", "bytes=0-3")],
        b"",
    )
    .await;
    assert_eq!(status, 206, "closed range");
    assert_eq!(body, &b"0123"[..], "closed range body");
    assert!(
        header_value(&headers, "Content-Range").as_deref() == Some("bytes 0-3/10"),
        "content-range: {:?}",
        header_value(&headers, "Content-Range")
    );
    assert_eq!(
        header_value(&headers, "Accept-Ranges").as_deref(),
        Some("bytes"),
        "accept-ranges on GET"
    );

    // Open-ended range -> from offset to EOF.
    let (status, headers, body) = http_with_headers(
        server.addr,
        "GET",
        path,
        &[(auth.0.as_str(), auth.1.as_str()), ("Range", "bytes=7-")],
        b"",
    )
    .await;
    assert_eq!(status, 206, "open-ended range");
    assert_eq!(body, &b"789"[..], "open-ended range body");
    assert!(
        header_value(&headers, "Content-Range").as_deref() == Some("bytes 7-9/10"),
        "content-range open-ended: {:?}",
        header_value(&headers, "Content-Range")
    );

    // Suffix range -> last N bytes.
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        path,
        &[(auth.0.as_str(), auth.1.as_str()), ("Range", "bytes=-2")],
        b"",
    )
    .await;
    assert_eq!(status, 206, "suffix range");
    assert_eq!(body, &b"89"[..], "suffix range body");

    // Unsatisfiable range -> 416 + Content-Range: bytes */10.
    let (status, headers, _) = http_with_headers(
        server.addr,
        "GET",
        path,
        &[(auth.0.as_str(), auth.1.as_str()), ("Range", "bytes=20-25")],
        b"",
    )
    .await;
    assert_eq!(status, 416, "unsatisfiable range");
    assert!(
        header_value(&headers, "Content-Range").as_deref() == Some("bytes */10"),
        "content-range unsatisfiable: {:?}",
        header_value(&headers, "Content-Range")
    );

    // Malformed Range values fall back to the whole entity.
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        path,
        &[(auth.0.as_str(), auth.1.as_str()), ("Range", "items=0-3")],
        b"",
    )
    .await;
    assert_eq!(status, 200, "unknown range unit -> 200");
    assert_eq!(body, contents, "whole entity served");

    // HEAD advertises Accept-Ranges.
    let (status, headers, _) = http_with_headers(server.addr, "HEAD", path, &auth_slice, b"").await;
    assert_eq!(status, 200, "HEAD");
    assert_eq!(
        header_value(&headers, "Accept-Ranges").as_deref(),
        Some("bytes"),
        "accept-ranges on HEAD"
    );

    // OPTIONS advertises Accept-Ranges.
    let (status, headers, _) =
        http_with_headers(server.addr, "OPTIONS", path, &auth_slice, b"").await;
    assert_eq!(status, 200, "OPTIONS");
    assert_eq!(
        header_value(&headers, "Accept-Ranges").as_deref(),
        Some("bytes"),
        "accept-ranges on OPTIONS"
    );

    server._handle.abort();
}

async fn row_etag(pool: &sqlx::SqlitePool, user_id: &str, rel: &str) -> String {
    sqlx::query_scalar::<_, String>(
        "SELECT etag FROM files_metadata WHERE user_id = ? AND rel_path = ?",
    )
    .bind(user_id)
    .bind(rel)
    .fetch_optional(pool)
    .await
    .expect("row etag query")
    .unwrap_or_default()
}

async fn used_bytes(pool: &sqlx::SqlitePool, user_id: &str) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT used_bytes FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_one(pool)
        .await
        .expect("used_bytes query")
}

/// Extract one response header's value (case-insensitive) from a raw header
/// block.
fn header_value(headers: &str, name: &str) -> Option<String> {
    headers
        .lines()
        .find(|l| {
            l.to_lowercase()
                .starts_with(&format!("{}:", name.to_lowercase()))
        })
        .and_then(|l| l.split_once(':').map(|(_, v)| v.trim().to_string()))
}

/// D2 conditional requests: stale `If-Match` on PUT -> 412 with the body
/// untouched, matching `If-Match` succeeds, a stateless `If` entity-tag list
/// is honored, `If-None-Match` on GET -> 304, and MOVE honors `If-Match`.
#[actix_web::test]
async fn conditional_requests() {
    let data_dir = temp_data_dir("cond");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "conduser").await;
    let auth = basic(&username, &password);
    let auth_slice: Vec<(String, String)> = vec![(auth.0.clone(), auth.1.clone())];
    let path = "/remote.php/dav/files/conduser/cond.txt";

    // Create the file and capture its ETag.
    let (status, headers, _) =
        http_with_headers(server.addr, "PUT", path, &auth_slice, b"one").await;
    assert_eq!(status, 201, "initial PUT");
    let etag1 = header_value(&headers, "ETag").expect("ETag on PUT response");

    // Stale If-Match -> 412; the stored body must be untouched.
    let (status, _, _) = http_with_headers(
        server.addr,
        "PUT",
        path,
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("If-Match", "\"0000dead\""),
        ],
        b"two",
    )
    .await;
    assert_eq!(status, 412, "stale If-Match -> 412");
    let (status, body) = http(server.addr, "GET", path, &auth_slice, b"").await;
    assert_eq!(status, 200, "GET after failed precondition");
    assert_eq!(body, b"one", "body unchanged after 412");

    // Matching If-Match -> 204 and the ETag moves.
    let (status, headers, _) = http_with_headers(
        server.addr,
        "PUT",
        path,
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("If-Match", etag1.as_str()),
        ],
        b"two-longer-body",
    )
    .await;
    assert_eq!(status, 204, "matching If-Match PUT");
    let etag2 = header_value(&headers, "ETag").expect("ETag on matching PUT");
    assert_ne!(etag2, etag1, "etag advanced");
    let (_, body) = http(server.addr, "GET", path, &auth_slice, b"").await;
    assert_eq!(body, b"two-longer-body");

    // Stateful-looking If header: a stateless entity-tag list is honored.
    let (status, _, _) = http_with_headers(
        server.addr,
        "PUT",
        path,
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("If", format!("({etag1})").as_str()),
        ],
        b"v3",
    )
    .await;
    assert_eq!(status, 412, "stale If list -> 412");
    let (status, _, _) = http_with_headers(
        server.addr,
        "PUT",
        path,
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("If", format!("({etag2})").as_str()),
        ],
        b"v3",
    )
    .await;
    assert_eq!(status, 204, "matching If list PUT");

    // Wildcard If-Match always passes on an existing resource.
    let (status, _, _) = http_with_headers(
        server.addr,
        "PUT",
        path,
        &[(auth.0.as_str(), auth.1.as_str()), ("If-Match", "*")],
        b"v4",
    )
    .await;
    assert_eq!(status, 204, "If-Match: * passes");

    // Conditional GET: If-None-Match with the current etag -> 304.
    let (_, headers, _) = http_with_headers(server.addr, "GET", path, &auth_slice, b"").await;
    let current = header_value(&headers, "ETag").expect("ETag");
    let (status, _, _) = http_with_headers(
        server.addr,
        "GET",
        path,
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("If-None-Match", current.as_str()),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 304, "matching If-None-Match -> 304");
    let (status, body) = http(
        server.addr,
        "GET",
        path,
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("If-None-Match", "\"nope\""),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 200, "stale If-None-Match -> 200");
    assert_eq!(body, b"v4");

    // MOVE honors If-Match on the source.
    let (status, _, _) = http_with_headers(
        server.addr,
        "MOVE",
        path,
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("Destination", "/remote.php/dav/files/conduser/moved.txt"),
            ("If-Match", "\"stale\""),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 412, "MOVE stale If-Match -> 412");
    let (status, _, _) = http_with_headers(
        server.addr,
        "MOVE",
        path,
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("Destination", "/remote.php/dav/files/conduser/moved.txt"),
            ("If-Match", current.as_str()),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 201, "MOVE matching If-Match");

    server._handle.abort();
}

/// Incremental index maintenance: directory ETags propagate on every write
/// (and stop at unchanged ancestors), parent rows are auto-created for
/// PUT-into-new-directories, and used_bytes stays exact across overwrites
/// and subtree deletes via O(1) deltas.
#[actix_web::test]
async fn incremental_etags_and_quota_deltas() {
    let data_dir = temp_data_dir("incr-index");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    // Two sibling directories.
    for name in ["dirA", "dirB"] {
        let (status, _) = http(
            server.addr,
            "MKCOL",
            &format!("/remote.php/dav/files/walter/{name}"),
            &auth_slice,
            b"",
        )
        .await;
        assert_eq!(status, 201, "MKCOL {name}");
    }
    // Give dirB a file so the two siblings have distinct, comparable etags.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/dirB/f0.txt",
        &auth_slice,
        b"x",
    )
    .await;
    assert_eq!(status, 201, "PUT f0");
    let etag_b0 = row_etag(&pool, &user_id, "dirB").await;
    assert_eq!(used_bytes(&pool, &user_id).await, 1, "quota after f0");

    // PUT into a directory that was never MKCOL'd: propagation must
    // auto-create the parent row from disk (old recursive sync_entry did).
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/dirA/sub/f1.txt",
        &auth_slice,
        b"hello",
    )
    .await;
    assert_eq!(status, 201, "PUT f1");
    let sub_row: Option<(i64, i8)> = sqlx::query_as(
        "SELECT file_id, is_dir FROM files_metadata WHERE user_id = ? AND rel_path = ?",
    )
    .bind(&user_id)
    .bind("dirA/sub")
    .fetch_optional(&pool)
    .await
    .expect("sub query");
    assert!(sub_row.is_some(), "auto-created parent row for dirA/sub");
    assert_eq!(used_bytes(&pool, &user_id).await, 6, "quota after f1");
    let etag_b1 = row_etag(&pool, &user_id, "dirB").await;
    assert_eq!(etag_b1, etag_b0, "sibling dirB untouched (early exit)");

    // Second file in dirA: quota delta; dirA's etag must have moved.
    let etag_a_before = row_etag(&pool, &user_id, "dirA").await;
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/dirA/f2.txt",
        &auth_slice,
        b"world!!",
    )
    .await;
    assert_eq!(status, 201, "PUT f2");
    assert_eq!(used_bytes(&pool, &user_id).await, 13, "quota after f2");
    let etag_a_after = row_etag(&pool, &user_id, "dirA").await;
    assert_ne!(etag_a_after, etag_a_before, "dirA etag propagated");

    // Overwrite (D16): the old 5 bytes are RETAINED as a version and stay
    // charged, so the settle is the full written size (not the net delta):
    // used = 13 + 4 = 17 = live 12 (1 + 4 + 7) + version 5.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/dirA/sub/f1.txt",
        &auth_slice,
        b"hiii",
    )
    .await;
    assert_eq!(status, 204, "PUT overwrite");
    assert_eq!(
        used_bytes(&pool, &user_id).await,
        17,
        "quota after overwrite (version retained)"
    );

    // Delete one file: it moves to the trashbin, so quota is unchanged
    // (Nextcloud semantics — trashbin bytes count until purged).
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/files/walter/dirA/sub/f1.txt",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 204, "DELETE f1");
    assert_eq!(
        used_bytes(&pool, &user_id).await,
        17,
        "quota unchanged (trashbin counts)"
    );
    let trash: i64 =
        sqlx::query_scalar("SELECT COALESCE(SUM(size_bytes), 0) FROM trashbin WHERE user_id = ?")
            .bind(&user_id)
            .fetch_one(&pool)
            .await
            .expect("trashbin sum");
    assert_eq!(trash, 4, "trashed file recorded with its size");

    // Delete the whole subtree: also to the trashbin, quota unchanged.
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/files/walter/dirA",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 204, "DELETE dirA");
    assert_eq!(
        used_bytes(&pool, &user_id).await,
        17,
        "quota unchanged (subtree in trashbin)"
    );
    let gone: Option<i64> = sqlx::query_scalar(
        "SELECT file_id FROM files_metadata WHERE user_id = ? AND (rel_path = ? OR rel_path LIKE ?)",
    )
    .bind(&user_id)
    .bind("dirA")
    .bind("dirA/%")
    .fetch_optional(&pool)
    .await
    .expect("gone query");
    assert!(gone.is_none(), "dirA subtree rows removed");

    // Emptying the trashbin frees the trashed bytes, but the retained
    // version outlives it.
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/trashbin/walter",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 204, "DELETE trashbin root");
    assert_eq!(
        used_bytes(&pool, &user_id).await,
        6,
        "quota after trash purge (versions outlive the trashbin)"
    );
    let trash_left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM trashbin WHERE user_id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("trashbin count");
    assert_eq!(trash_left, 0, "trashbin emptied");

    server._handle.abort();
}

/// D1 trashbin: DELETE soft-deletes into the trashbin (quota preserved,
/// entry listed with its original path, downloadable, restorable to its
/// original location); permanent DELETE and trashbin-root DELETE free the
/// quota; restoring over an occupied path is a 409.
#[actix_web::test]
async fn trashbin_soft_delete_and_restore() {
    let data_dir = temp_data_dir("trashbin");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "trashman").await;
    let auth = basic(&username, &password);
    let auth_slice: Vec<(String, String)> = vec![(auth.0.clone(), auth.1.clone())];
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    // A file in a subdirectory.
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/files/trashman/docs",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 201, "MKCOL");
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/trashman/docs/keep.txt",
        &auth_slice,
        b"keep me",
    )
    .await;
    assert_eq!(status, 201, "PUT");
    assert_eq!(used_bytes(&pool, &user_id).await, 7, "quota after put");

    // DELETE soft-deletes: 204, file gone from the tree, quota unchanged.
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/files/trashman/docs/keep.txt",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 204, "DELETE to trashbin");
    let (status, _) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/trashman/docs/keep.txt",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 404, "gone from the files tree");
    assert_eq!(
        used_bytes(&pool, &user_id).await,
        7,
        "quota unchanged (trashbin counts)"
    );

    // The entry is listed with its original path.
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        "/remote.php/dav/trashbin/trashman",
        &[("Depth", "1"), (auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 207, "trashbin PROPFIND");
    let xml = String::from_utf8_lossy(&body);
    assert!(
        xml.contains("<oc:original-path>docs/keep.txt</oc:original-path>"),
        "original path advertised: {xml}"
    );
    assert!(
        xml.contains("<d:displayname>keep.txt</d:displayname>"),
        "display name: {xml}"
    );

    let entry_id: i64 = sqlx::query_scalar("SELECT id FROM trashbin WHERE user_id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("trashbin row");

    // Download the trashed bytes.
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/remote.php/dav/trashbin/trashman/{entry_id}"),
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "GET trashed file");
    assert_eq!(body, b"keep me", "trashed bytes intact");

    // Restore over an occupied path -> 409.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/trashman/docs/keep.txt",
        &auth_slice,
        b"blocker",
    )
    .await;
    assert_eq!(status, 201, "PUT blocker");
    let (status, _) = http(
        server.addr,
        "PUT",
        &format!("/remote.php/dav/trashbin/trashman/{entry_id}"),
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 409, "restore over occupied path -> 409");

    // Free the path and restore for real.
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/files/trashman/docs/keep.txt",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 204, "DELETE blocker (also to trashbin)");
    let (status, _) = http(
        server.addr,
        "PUT",
        &format!("/remote.php/dav/trashbin/trashman/{entry_id}"),
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 204, "restore");
    let (status, body) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/trashman/docs/keep.txt",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "restored file");
    assert_eq!(body, b"keep me", "restored bytes");
    // Re-indexed.
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM files_metadata WHERE user_id = ? AND rel_path = ?",
    )
    .bind(&user_id)
    .bind("docs/keep.txt")
    .fetch_one(&pool)
    .await
    .expect("count");
    assert_eq!(count, 1, "restored file re-indexed");
    // Restoring the blocker (now in the trashbin) back would collide again;
    // empty the trash instead and verify quota accounting.
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/trashbin/trashman",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 204, "empty trashbin");
    // keep.txt (7) remains; blocker (7) was purged; docs dir row (0).
    assert_eq!(
        used_bytes(&pool, &user_id).await,
        7,
        "quota after trash purge"
    );

    // Permanent delete of a trashed entry frees its quota immediately.
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/files/trashman/docs/keep.txt",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 204, "DELETE keep.txt");
    let entry_id2: i64 =
        sqlx::query_scalar("SELECT id FROM trashbin WHERE user_id = ? ORDER BY id DESC")
            .bind(&user_id)
            .fetch_one(&pool)
            .await
            .expect("new trashbin row");
    let (status, _) = http(
        server.addr,
        "DELETE",
        &format!("/remote.php/dav/trashbin/trashman/{entry_id2}"),
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 204, "permanent delete");
    assert_eq!(used_bytes(&pool, &user_id).await, 0, "quota freed");
    let (status, _) = http(
        server.addr,
        "GET",
        &format!("/remote.php/dav/trashbin/trashman/{entry_id2}"),
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 404, "entry gone");

    // Directory delete goes to the trashbin whole.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/trashman/docs/nested.txt",
        &auth_slice,
        b"abcd",
    )
    .await;
    assert_eq!(status, 201, "PUT nested");
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/files/trashman/docs",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 204, "DELETE directory");
    assert_eq!(
        used_bytes(&pool, &user_id).await,
        4,
        "directory bytes still counted"
    );
    let dir_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM trashbin WHERE user_id = ? AND is_dir = 1")
            .bind(&user_id)
            .fetch_one(&pool)
            .await
            .expect("dir trash rows");
    assert!(dir_rows >= 1, "directory trashed as a unit");

    // Retention purge (lazy): an expired entry is dropped on the next
    // trashbin access, freeing its quota.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/trashman/expired.txt",
        &auth_slice,
        b"xx",
    )
    .await;
    assert_eq!(status, 201, "PUT expired.txt");
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/files/trashman/expired.txt",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 204, "DELETE expired.txt to trashbin");
    assert_eq!(
        used_bytes(&pool, &user_id).await,
        6,
        "trashed file still counted"
    );

    // Backdate its retention deadline (the docs entry stays unexpired).
    sqlx::query("UPDATE trashbin SET expires_at = ? WHERE user_id = ? AND original_path = ?")
        .bind("2020-01-01T00:00:00Z")
        .bind(&user_id)
        .bind("expired.txt")
        .execute(&pool)
        .await
        .expect("backdate expiry");

    // Any trashbin access triggers the lazy purge.
    let (status, _) = http(
        server.addr,
        "PROPFIND",
        "/remote.php/dav/trashbin/trashman",
        &[("Depth", "1"), (auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND triggers purge");
    let expired_left: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM trashbin WHERE user_id = ? AND original_path = ?")
            .bind(&user_id)
            .bind("expired.txt")
            .fetch_one(&pool)
            .await
            .expect("expired row gone");
    assert_eq!(expired_left, 0, "expired entry purged");
    assert_eq!(
        used_bytes(&pool, &user_id).await,
        4,
        "purged bytes freed from quota"
    );
    let doc_left: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM trashbin WHERE user_id = ? AND is_dir = 1")
            .bind(&user_id)
            .fetch_one(&pool)
            .await
            .expect("docs row kept");
    assert!(doc_left >= 1, "unexpired entries survive the purge");

    server._handle.abort();
}

/// The Nextcloud desktop client's connection check HEADs the user root and,
/// on 404, falls back to MKCOL'ing it — and treats a 403 from that MKCOL as
/// fatal. HEAD on a collection must answer 200 (real-Nextcloud behaviour) so
/// the client sees the root as present, and MKCOL on an existing path must
/// answer 405 (Sabre convention, D4 partial).
#[actix_web::test]
async fn head_on_collection_200_and_mkcol_exists_405() {
    let data_dir = temp_data_dir("head-collection");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "headroot").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    // The user root exists from the start: HEAD on it answers 200, no body.
    let (status, body) = http(
        server.addr,
        "HEAD",
        "/remote.php/dav/files/headroot/",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "HEAD on collection");
    assert!(body.is_empty(), "HEAD on collection body empty");

    // MKCOL on the existing root answers 405 (not 403).
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/files/headroot/",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 405, "MKCOL exists");

    // A freshly created subfolder: HEAD 200, MKCOL-exists 405.
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/files/headroot/sub",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 201, "MKCOL sub");
    let (status, _) = http(
        server.addr,
        "HEAD",
        "/remote.php/dav/files/headroot/sub",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "HEAD on subfolder");
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/files/headroot/sub",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 405, "MKCOL sub exists");

    // GET on a collection stays 404 (unchanged behaviour).
    let (status, _) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/headroot/sub",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 404, "GET on collection");

    server._handle.abort();
}

/// D4 (sabre error-code alignment): the codes sabre's `CorePlugin` and
/// `Server::getCopyAndMoveInfo`/`createCollection` answer — PUT onto a
/// collection is 409, MKCOL with a missing or non-collection parent is 409,
/// and MOVE/COPY with a missing destination parent is 409 or a
/// non-collection destination parent is 415. Verified against the sabre
/// sources (`CorePlugin.php:486-487`, `Server.php:726-800`,
/// `Server.php:1175-1205`).
#[actix_web::test]
async fn d4_sabre_error_codes() {
    let data_dir = temp_data_dir("d4-codes");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "d4user").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    // PUT onto an existing directory: 409 Conflict (was 403).
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/files/d4user/dir",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 201, "MKCOL dir");
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/d4user/dir",
        &auth_slice,
        b"payload",
    )
    .await;
    assert_eq!(status, 409, "PUT onto directory");

    // MKCOL with a missing parent: 409 (was 404).
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/files/d4user/nope/deep",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 409, "MKCOL missing parent");

    // A file to use as a non-collection parent below.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/d4user/afile",
        &auth_slice,
        b"x",
    )
    .await;
    assert_eq!(status, 201, "PUT afile");

    // MKCOL whose parent exists but is a file: 409 (sabre: the parent node
    // is not a collection).
    let (status, body) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/files/d4user/afile/child",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 409, "MKCOL non-collection parent");
    assert!(
        String::from_utf8_lossy(&body).contains("not a collection"),
        "MKCOL 409 body: {body:?}"
    );

    // COPY with a missing destination parent: 409 (was 404).
    let (status, body) = http(
        server.addr,
        "COPY",
        "/remote.php/dav/files/d4user/afile",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("Destination", "/remote.php/dav/files/d4user/nope/copy"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 409, "COPY missing dest parent");
    assert!(
        String::from_utf8_lossy(&body).contains("\"conflict\""),
        "COPY 409 body: {body:?}"
    );

    // COPY whose destination parent is a file: 415.
    let (status, body) = http(
        server.addr,
        "COPY",
        "/remote.php/dav/files/d4user/afile",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("Destination", "/remote.php/dav/files/d4user/afile/copy"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 415, "COPY non-collection dest parent");
    assert!(
        String::from_utf8_lossy(&body).contains("unsupported media type"),
        "COPY 415 body: {body:?}"
    );

    // MOVE with a missing destination parent: 409 (the parent used to be
    // auto-created, answering 201).
    let (status, _) = http(
        server.addr,
        "MOVE",
        "/remote.php/dav/files/d4user/afile",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("Destination", "/remote.php/dav/files/d4user/nope/moved"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 409, "MOVE missing dest parent");

    // MOVE whose destination parent is a file: 415.
    let (status, _) = http(
        server.addr,
        "MOVE",
        "/remote.php/dav/files/d4user/afile",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("Destination", "/remote.php/dav/files/d4user/afile/moved"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 415, "MOVE non-collection dest parent");

    // The failed operations left the tree untouched.
    let (status, _) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/d4user/afile",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "afile survives the failed MOVE/COPY");

    server._handle.abort();
}

/// DAV-root discovery: `/` and the `/remote.php/dav[/files[/]]` anchors answer
/// DAV methods as the authenticated user's files root (anonymous → 401 +
/// Basic challenge, so KIO/Dolphin's credential prompt fires), and storage
/// methods on any other path resolve into the user's tree — the way a stock
/// Nextcloud front controller folds them in. GET `/` keeps the UI redirect.
#[actix_web::test]
async fn dav_root_discovery() {
    let data_dir = temp_data_dir("davroot");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "davroot").await;
    let auth = basic(&username, &password);
    let auth_slice: Vec<(String, String)> = vec![(auth.0.clone(), auth.1.clone())];

    // Anonymous DAV methods on every discovery anchor -> 401 carrying the
    // Basic challenge (without it KIO never retries with credentials).
    for path in [
        "/",
        "/remote.php/dav",
        "/remote.php/dav/",
        "/remote.php/dav/files",
        "/remote.php/dav/files/",
    ] {
        let (status, headers, _) =
            http_with_headers(server.addr, "PROPFIND", path, &[("Depth", "0")], b"").await;
        assert_eq!(status, 401, "anon PROPFIND {path} -> 401");
        assert!(
            headers
                .to_lowercase()
                .contains("www-authenticate: basic realm=\"nextcloud\""),
            "401 on {path} advertises the Basic challenge: {headers}"
        );
    }

    // Authenticated PROPFIND on every anchor -> 207 multistatus whose hrefs
    // point at the real per-user DAV root, so clients that follow hrefs land
    // on working URLs.
    for path in [
        "/",
        "/remote.php/dav",
        "/remote.php/dav/",
        "/remote.php/dav/files",
        "/remote.php/dav/files/",
    ] {
        let mut headers: Vec<(String, String)> = auth_slice.clone();
        headers.push(("Depth".to_string(), "0".to_string()));
        let (status, body) = http(server.addr, "PROPFIND", path, &headers, b"").await;
        assert_eq!(status, 207, "PROPFIND {path} authed -> 207");
        let xml = String::from_utf8_lossy(&body);
        assert!(
            xml.contains("multistatus"),
            "{path} returns a DAV multistatus: {xml}"
        );
        assert!(
            xml.contains(&format!("/remote.php/dav/files/{username}")),
            "{path} hrefs point at the per-user DAV root: {xml}"
        );
    }

    // GET `/` keeps redirecting to the web UI (unchanged behaviour).
    let (status, headers, _) =
        http_with_headers(server.addr, "GET", "/", &[] as &[(&str, &str)], b"").await;
    assert_eq!(status, 307, "GET / redirects");
    assert!(
        headers.to_lowercase().contains("location: /files"),
        "GET / Location: {headers}"
    );

    // OPTIONS `/` authed advertises WebDAV capability.
    let (status, headers, _) =
        http_with_headers(server.addr, "OPTIONS", "/", &auth_slice, b"").await;
    assert_eq!(status, 200, "OPTIONS / authed");
    assert!(
        headers.to_lowercase().contains("dav: 1, 2"),
        "OPTIONS advertises DAV: {headers}"
    );

    // Root-mounted writes: a client mounted at `webdav://host/` creates
    // children directly against the host root. MKCOL + PUT + GET + DELETE
    // through the catch-all all resolve into the user's tree.
    let (status, _) = http(server.addr, "MKCOL", "/davdir", &auth_slice, b"").await;
    assert_eq!(status, 201, "MKCOL via root mount");
    let (status, _) = http(
        server.addr,
        "PUT",
        "/davdir/file.txt",
        &auth_slice,
        b"root-mounted",
    )
    .await;
    assert_eq!(status, 201, "PUT via root mount");
    let (status, _) = http(server.addr, "GET", "/davdir/file.txt", &auth_slice, b"").await;
    assert_eq!(status, 200, "GET via root mount");

    // The root-mounted entries show up in the tree listing (one level per
    // PROPFIND, as with Nextcloud): the dir from the root, the file from
    // inside it, both with indexed file ids.
    let mut depth: Vec<(String, String)> = auth_slice.clone();
    depth.push(("Depth".to_string(), "infinity".to_string()));
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        &format!("/remote.php/dav/files/{username}/"),
        &depth,
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND user root");
    let xml = String::from_utf8_lossy(&body);
    assert!(xml.contains("davdir"), "root-mounted dir listed: {xml}");

    let (status, body) = http(
        server.addr,
        "PROPFIND",
        &format!("/remote.php/dav/files/{username}/davdir"),
        &depth,
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND root-mounted dir");
    let xml = String::from_utf8_lossy(&body);
    assert!(xml.contains("file.txt"), "root-mounted file indexed: {xml}");
    assert!(xml.contains("<oc:fileid>"), "indexed file id: {xml}");

    // Cross-user isolation on the path-less anchors: another user's `/`
    // shows their own (empty) tree, not this one's.
    let (other, other_pw, _oid) = seed_user(&server, "otherroot").await;
    let other_auth = basic(&other, &other_pw);
    let other_slice: Vec<(String, String)> = vec![(other_auth.0.clone(), other_auth.1.clone())];
    let mut depth2: Vec<(String, String)> = other_slice.clone();
    depth2.push(("Depth".to_string(), "infinity".to_string()));
    let (status, body) = http(server.addr, "PROPFIND", "/", &depth2, b"").await;
    assert_eq!(status, 207, "other user PROPFIND /");
    let xml = String::from_utf8_lossy(&body);
    assert!(
        !xml.contains("davdir"),
        "other user sees their own tree: {xml}"
    );

    // DELETE via the catch-all cleans up.
    let (status, _) = http(server.addr, "DELETE", "/davdir/file.txt", &auth_slice, b"").await;
    assert_eq!(status, 204, "DELETE file via root mount");
    let (status, _) = http(server.addr, "DELETE", "/davdir", &auth_slice, b"").await;
    assert_eq!(status, 204, "DELETE dir via root mount");

    // Unknown GET on the storage surface behaves like the rest of it:
    // anonymous -> 401 challenge (the server is auth-walled), authenticated
    // -> 404 (no such file). Non-storage methods (POST/…) on unknown paths
    // keep the plain empty 404 the default router gives, so the web UI's
    // unknown-URL behaviour is unchanged.
    let (status, headers, _) = http_with_headers(
        server.addr,
        "GET",
        "/no-such-page",
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 401, "anon unknown GET -> 401");
    assert!(
        headers.to_lowercase().contains("www-authenticate"),
        "401 carries the Basic challenge: {headers}"
    );
    let (status, _) = http(server.addr, "GET", "/no-such-page", &auth_slice, b"").await;
    assert_eq!(status, 404, "authed unknown GET -> 404");
    let (status, _, body) = http_with_headers(
        server.addr,
        "POST",
        "/no-such-page",
        &[] as &[(&str, &str)],
        b"x",
    )
    .await;
    assert_eq!(status, 404, "unknown POST -> 404");
    assert!(body.is_empty(), "unknown POST keeps the empty 404 body");

    server._handle.abort();
}

/// CS5: API prefixes never resolve into the files tree. Unknown `ocs/`
/// URLs answer the OCS 404 envelope; unknown `index.php/` / `apps/` /
/// `core/` URLs answer a plain 404. Bare storage paths (KIO mounts) keep
/// resolving into the files tree.
#[actix_web::test]
async fn path_fallback_api_prefixes_404_structured() {
    let data_dir = temp_data_dir("cs5-api-prefixes");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    // Unknown OCS route -> OCS 404 envelope (status failed, statuscode 404).
    // (The dashboard app is a real route now — CS4 — so probe an
    // unimplemented app instead.)
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/apps/gallery/api/v1/photos",
        &[
            (auth.0.clone(), auth.1.clone()),
            ("OCS-APIRequest".to_string(), "true".to_string()),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 404, "unknown OCS route -> 404");
    let text = String::from_utf8_lossy(&body);
    assert!(
        text.contains("<status>failed</status>") && text.contains("<statuscode>404</statuscode>"),
        "OCS 404 envelope: {text}"
    );

    // Unknown index.php / apps / core URLs -> plain 404.
    for path in [
        "/index.php/nonexistent/page",
        "/apps/someapp/page",
        "/core/js/oc.js",
    ] {
        let (status, _, body) = http_with_headers(server.addr, "GET", path, &auth_slice, b"").await;
        assert_eq!(status, 404, "{path} -> 404");
        assert!(body.is_empty(), "{path} keeps the empty 404 body");
    }

    // KIO regression: bare storage paths still resolve into the files tree.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/kio-mounted.txt",
        &auth_slice,
        b"from the mount",
    )
    .await;
    assert_eq!(status, 201, "bare PUT still lands in the files tree");
    let (status, body) = http(server.addr, "GET", "/kio-mounted.txt", &auth_slice, b"").await;
    assert_eq!(status, 200, "bare GET still downloads from the files tree");
    assert_eq!(body, b"from the mount");

    server._handle.abort();
}

fn search_request_body(href: &str, depth: &str, literal: &str) -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="utf-8" ?>
<d:searchrequest xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns">
  <d:basicsearch>
    <d:select><d:prop><d:displayname/><d:getcontenttype/><oc:fileid/></d:prop></d:select>
    <d:from><d:scope><d:href>{href}</d:href><d:depth>{depth}</d:depth></d:scope></d:from>
    <d:where><d:like><d:prop><d:displayname/></d:prop><d:literal>{literal}</d:literal></d:like></d:where>
  </d:basicsearch>
</d:searchrequest>"#
    )
    .into_bytes()
}

async fn seed_search_tree(server: &TestServer, username: &str, password: &str) {
    let auth = basic(username, password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    let (status, _) = http(
        server.addr,
        "MKCOL",
        &format!("/remote.php/dav/files/{username}/Documents"),
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 201, "MKCOL Documents");
    let (status, _) = http(
        server.addr,
        "PUT",
        &format!("/remote.php/dav/files/{username}/Documents/notes.md"),
        &auth_slice,
        b"# notes",
    )
    .await;
    assert_eq!(status, 201, "PUT notes.md");
    let (status, _) = http(
        server.addr,
        "PUT",
        &format!("/remote.php/dav/files/{username}/other.txt"),
        &auth_slice,
        b"other",
    )
    .await;
    assert_eq!(status, 201, "PUT other.txt");
}

/// CS1: SEARCH (RFC 5323) finds files by name from the index, honoring
/// scope and depth.
#[actix_web::test]
async fn search_finds_files_by_name_with_scope_and_depth() {
    let data_dir = temp_data_dir("cs1-search-name");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "walter").await;
    seed_search_tree(&server, &username, &password).await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let body = search_request_body("/remote.php/dav/files/walter", "infinity", "%notes%");
    let (status, resp) = http(
        server.addr,
        "SEARCH",
        "/remote.php/dav/files/walter",
        &auth_slice,
        &body,
    )
    .await;
    assert_eq!(status, 207, "SEARCH -> 207");
    let xml = String::from_utf8_lossy(&resp);
    assert!(xml.contains("Documents/notes.md"), "hit: {xml}");
    assert!(!xml.contains("other.txt"), "no false hit: {xml}");
    assert!(xml.contains("<oc:fileid>"), "fileid present: {xml}");

    // Scoped to Documents with depth 0: the collection itself only.
    let body = search_request_body("/remote.php/dav/files/walter/Documents", "0", "%notes%");
    let (status, resp) = http(
        server.addr,
        "SEARCH",
        "/remote.php/dav/files/walter",
        &auth_slice,
        &body,
    )
    .await;
    assert_eq!(status, 207);
    assert!(
        !String::from_utf8_lossy(&resp).contains("<d:response>"),
        "depth 0 on the collection finds no file: {}",
        String::from_utf8_lossy(&resp)
    );

    server._handle.abort();
}

/// CS1: SEARCH by exact oc:fileid.
#[actix_web::test]
async fn search_by_file_id() {
    let data_dir = temp_data_dir("cs1-search-fileid");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "walter").await;
    seed_search_tree(&server, &username, &password).await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let file_id: i64 =
        sqlx::query_scalar("SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?")
            .bind(&user_id)
            .bind("Documents/notes.md")
            .fetch_one(&pool)
            .await
            .expect("file_id");

    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8" ?>
<d:searchrequest xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
  <d:basicsearch>
    <d:select><d:prop><d:displayname/></d:prop></d:select>
    <d:from><d:scope><d:href>/remote.php/dav/files/walter</d:href><d:depth>infinity</d:depth></d:scope></d:from>
    <d:where><d:eq><d:prop><oc:fileid/></d:prop><d:literal>{file_id}</d:literal></d:eq></d:where>
  </d:basicsearch>
</d:searchrequest>"#
    )
    .into_bytes();
    let (status, resp) = http(
        server.addr,
        "SEARCH",
        "/remote.php/dav/files/walter",
        &auth_slice,
        &body,
    )
    .await;
    assert_eq!(status, 207);
    let xml = String::from_utf8_lossy(&resp);
    assert!(xml.contains("Documents/notes.md"), "id hit: {xml}");
    assert!(!xml.contains("other.txt"), "only the id hit: {xml}");

    server._handle.abort();
}

/// V5: SEARCH by canonical `<oc:id>` (`{file_id:08}{instance_id}`) resolves
/// to exactly that file — the iOS client's album-tap re-fetch path. Before
/// the branch existed the `d:eq` condition was ignored and the whole tree
/// came back instead of one file (the reverse-sync loop behind the
/// "try again later" banner). The legacy bare-number shape from
/// pre-canonical client caches must still resolve; a foreign-instance
/// suffix must resolve to nothing, not to the whole tree.
#[actix_web::test]
async fn search_by_oc_id_resolves_single_file() {
    let data_dir = temp_data_dir("cs1-search-ocid");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "walter").await;
    seed_search_tree(&server, &username, &password).await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let file_id: i64 =
        sqlx::query_scalar("SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?")
            .bind(&user_id)
            .bind("Documents/notes.md")
            .fetch_one(&pool)
            .await
            .expect("file_id");

    let search = |literal: String| {
        format!(
            r#"<?xml version="1.0" encoding="utf-8" ?>
<d:searchrequest xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
  <d:basicsearch>
    <d:select><d:prop><d:displayname/></d:prop></d:select>
    <d:from><d:scope><d:href>/remote.php/dav/files/walter</d:href><d:depth>infinity</d:depth></d:scope></d:from>
    <d:where><d:eq><d:prop><oc:id/></d:prop><d:literal>{literal}</d:literal></d:eq></d:where>
  </d:basicsearch>
</d:searchrequest>"#
        )
        .into_bytes()
    };

    // Canonical shape: `{file_id:08}` + the instance id pinned by the
    // test harness config.
    let body = search(format!("{file_id:08}ocb1smt20ext3"));
    let (status, resp) = http(
        server.addr,
        "SEARCH",
        "/remote.php/dav/files/walter",
        &auth_slice,
        &body,
    )
    .await;
    assert_eq!(status, 207);
    let xml = String::from_utf8_lossy(&resp);
    assert!(
        xml.contains("Documents/notes.md"),
        "canonical oc:id hit: {xml}"
    );
    assert!(!xml.contains("other.txt"), "only the oc:id hit: {xml}");

    // Legacy bare-number shape (pre-canonical client caches).
    let body = search(format!("{file_id}"));
    let (status, resp) = http(
        server.addr,
        "SEARCH",
        "/remote.php/dav/files/walter",
        &auth_slice,
        &body,
    )
    .await;
    assert_eq!(status, 207);
    let xml = String::from_utf8_lossy(&resp);
    assert!(
        xml.contains("Documents/notes.md"),
        "legacy oc:id hit: {xml}"
    );
    assert!(!xml.contains("other.txt"), "only the legacy hit: {xml}");

    // Foreign-instance suffix: matches nothing, never the whole tree.
    let body = search(format!("{file_id:08}oczzzzzzzzzz"));
    let (status, resp) = http(
        server.addr,
        "SEARCH",
        "/remote.php/dav/files/walter",
        &auth_slice,
        &body,
    )
    .await;
    assert_eq!(status, 207);
    let xml = String::from_utf8_lossy(&resp);
    assert!(
        !xml.contains("<d:response>"),
        "foreign instance resolves to no hits, not the whole tree: {xml}"
    );

    server._handle.abort();
}

/// CS1: REPORT oc:search-files with pattern + limit.
#[actix_web::test]
async fn report_search_files_pattern_and_limit() {
    let data_dir = temp_data_dir("cs1-report-search-files");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "walter").await;
    seed_search_tree(&server, &username, &password).await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let body = br#"<?xml version="1.0" encoding="utf-8" ?>
<oc:search-files xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
  <d:prop><d:displayname/></d:prop>
  <oc:search><oc:pattern>notes</oc:pattern></oc:search>
  <oc:limit>1</oc:limit>
</oc:search-files>"#
        .to_vec();
    let (status, resp) = http(
        server.addr,
        "REPORT",
        "/remote.php/dav/files/walter",
        &auth_slice,
        &body,
    )
    .await;
    assert_eq!(status, 207, "REPORT search-files -> 207");
    let xml = String::from_utf8_lossy(&resp);
    assert!(xml.contains("Documents/notes.md"), "hit: {xml}");
    assert_eq!(xml.matches("<d:response>").count(), 1, "limit 1: {xml}");

    let body = br#"<?xml version="1.0" encoding="utf-8" ?>
<oc:search-files xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
  <d:prop><d:displayname/></d:prop>
  <oc:search><oc:pattern>zzz-no-match</oc:pattern></oc:search>
</oc:search-files>"#
        .to_vec();
    let (status, resp) = http(
        server.addr,
        "REPORT",
        "/remote.php/dav/files/walter",
        &auth_slice,
        &body,
    )
    .await;
    assert_eq!(status, 207);
    assert!(
        !String::from_utf8_lossy(&resp).contains("<d:response>"),
        "no match -> empty multistatus: {}",
        String::from_utf8_lossy(&resp)
    );

    server._handle.abort();
}

/// CS1: REPORT oc:filter-files (favorites) parses and answers an empty
/// multistatus until CS2 adds the favorite column.
#[actix_web::test]
async fn report_filter_files_favorites_empty_before_cs2() {
    let data_dir = temp_data_dir("cs1-report-filter-files");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "walter").await;
    seed_search_tree(&server, &username, &password).await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let body = br#"<?xml version="1.0" encoding="utf-8" ?>
<oc:filter-files xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
  <d:prop><d:displayname/></d:prop>
  <oc:filter-rules><oc:favorite>1</oc:favorite></oc:filter-rules>
</oc:filter-files>"#
        .to_vec();
    let (status, resp) = http(
        server.addr,
        "REPORT",
        "/remote.php/dav/files/walter",
        &auth_slice,
        &body,
    )
    .await;
    assert_eq!(status, 207, "filter-files -> 207");
    assert!(
        !String::from_utf8_lossy(&resp).contains("<d:response>"),
        "no favorites yet: {}",
        String::from_utf8_lossy(&resp)
    );

    server._handle.abort();
}

/// CS1: malformed / empty bodies answer 400; unauthenticated SEARCH 401.
#[actix_web::test]
async fn search_bad_body_and_unauthenticated() {
    let data_dir = temp_data_dir("cs1-search-bad");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let (status, _) = http(
        server.addr,
        "SEARCH",
        "/remote.php/dav/files/walter",
        &auth_slice,
        b"<garbage/>",
    )
    .await;
    assert_eq!(status, 400, "unknown root element -> 400");

    let (status, _) = http(
        server.addr,
        "SEARCH",
        "/remote.php/dav/files/walter",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 400, "empty body -> 400");

    let (status, _) = http(
        server.addr,
        "SEARCH",
        "/remote.php/dav/files/walter",
        &[] as &[(&str, &str)],
        &search_request_body("/remote.php/dav/files/walter", "infinity", "%x%"),
    )
    .await;
    assert_eq!(status, 401, "no credentials -> 401");

    server._handle.abort();
}

/// CS3: generated avatars are public, PNG, ETag-cached, and clamp size.
#[actix_web::test]
async fn avatar_public_png_etag_and_clamp() {
    let data_dir = temp_data_dir("cs3-avatar");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, _, _) = seed_user(&server, "walter").await;

    // Anonymous fetch: no credentials needed.
    let (status, headers, body) = http_with_headers(
        server.addr,
        "GET",
        &format!("/index.php/avatar/{username}/64"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "avatar -> 200");
    assert!(
        headers.contains("image/png"),
        "content type image/png: {headers}"
    );
    assert!(
        headers.to_lowercase().contains("etag:"),
        "ETag present: {headers}"
    );
    assert!(
        headers
            .to_lowercase()
            .contains("cache-control: private, max-age=86400"),
        "cache header: {headers}"
    );
    assert!(body.len() > 100, "PNG payload present");

    // Extract the ETag and revalidate.
    let etag = headers
        .lines()
        .find_map(|line| {
            line.strip_prefix("etag:")
                .or_else(|| line.strip_prefix("ETag:"))
                .map(str::trim)
        })
        .expect("ETag header");
    let (status, _, _) = http_with_headers(
        server.addr,
        "GET",
        &format!("/index.php/avatar/{username}/64"),
        &[("If-None-Match", etag)],
        b"",
    )
    .await;
    assert_eq!(status, 304, "If-None-Match -> 304");

    // Legacy shape works too.
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        &format!("/avatar/{username}/32"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "legacy avatar -> 200");
    assert!(body.len() > 100, "legacy PNG payload present");

    // Unknown user -> 404; unparsable size -> 400; huge size clamps.
    let (status, _, _) = http_with_headers(
        server.addr,
        "GET",
        "/index.php/avatar/ghost/64",
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 404, "unknown user -> 404");
    let (status, _, _) = http_with_headers(
        server.addr,
        "GET",
        &format!("/index.php/avatar/{username}/abc"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 400, "non-numeric size -> 400");
    let (status, _, _) = http_with_headers(
        server.addr,
        "GET",
        &format!("/index.php/avatar/{username}/99999"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "oversize clamps to 1024");

    server._handle.abort();
}

/// CS4: dashboard stub answers protocol-valid empty data; search
/// providers list `files` and search returns NKSearchResult entries
/// from the CS1 engine; unknown apps/providers answer the OCS 404.
#[actix_web::test]
async fn ocs_apps_dashboard_search_providers_and_unknown_app() {
    let data_dir = temp_data_dir("cs4-ocs-apps");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "walter").await;
    seed_search_tree(&server, &username, &password).await;
    let auth = basic(&username, &password);
    let ocs_headers: [(String, String); 2] = [
        (auth.0.clone(), auth.1.clone()),
        ("OCS-APIRequest".to_string(), "true".to_string()),
    ];

    // Dashboard widgets: empty object, JSON and XML.
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/apps/dashboard/api/v1/widgets?format=json",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200);
    assert!(
        String::from_utf8_lossy(&body).contains(r#""data":{}"#),
        "empty widgets data: {}",
        String::from_utf8_lossy(&body)
    );
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/apps/dashboard/api/v1/widgets",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200);
    assert!(
        String::from_utf8_lossy(&body).contains("<statuscode>200</statuscode>"),
        "XML widgets envelope: {}",
        String::from_utf8_lossy(&body)
    );

    // Missing OCS-APIRequest header -> 412, like every OCS controller.
    let (status, _, _) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/apps/dashboard/api/v1/widgets",
        &[(auth.0.clone(), auth.1.clone())],
        b"",
    )
    .await;
    assert_eq!(status, 412, "OCS gate applies to app controllers");

    // Providers list.
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/search/providers?format=json",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200);
    let text = String::from_utf8_lossy(&body);
    assert!(
        text.contains(r#""id":"files""#) && text.contains(r#""name":"Files""#),
        "files provider: {text}"
    );

    // Provider search finds the seeded file, NKSearchResult-shaped.
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/search/providers/files/search?term=notes&format=json",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200);
    let text = String::from_utf8_lossy(&body);
    assert!(
        text.contains(r#""title":"notes.md""#),
        "entry title: {text}"
    );
    assert!(
        text.contains(r#""resourceUrl":"/remote.php/dav/files/walter/Documents/notes.md""#),
        "resourceUrl: {text}"
    );
    assert!(
        text.contains(r#""fileId""#) && text.contains(r#""path":"Documents/notes.md""#),
        "attributes: {text}"
    );
    assert!(!text.contains("other.txt"), "only matching entries: {text}");

    // Pagination: limit=1 over two matches is paginated with a cursor.
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/search/providers/files/search?term=s&limit=1&format=json",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200);
    let text = String::from_utf8_lossy(&body);
    assert!(
        text.contains(r#""isPaginated":true"#) && text.contains(r#""cursor":"1""#),
        "paginated cursor: {text}"
    );

    // Unknown provider and unknown app -> OCS 404 envelope.
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/search/providers/gallery/search?term=x",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 404, "unknown provider -> 404");
    assert!(
        String::from_utf8_lossy(&body).contains("<status>failed</status>"),
        "provider 404 envelope: {}",
        String::from_utf8_lossy(&body)
    );
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/apps/gallery/api/v1/photos",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 404, "unknown app -> 404");
    let text = String::from_utf8_lossy(&body);
    assert!(
        text.contains("<status>failed</status>") && text.contains("<statuscode>404</statuscode>"),
        "app 404 envelope: {text}"
    );

    server._handle.abort();
}

/// CS2: PROPPATCH toggles oc:favorite; PROPFIND reports it; REPORT
/// oc:filter-files lists only favorites.
#[actix_web::test]
async fn favorites_proppatch_and_filter_files() {
    let data_dir = temp_data_dir("cs2-favorites");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "walter").await;
    seed_search_tree(&server, &username, &password).await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    let target = format!("/remote.php/dav/files/{username}/Documents/notes.md");

    // Mark favorite.
    let body = br#"<?xml version="1.0" encoding="utf-8" ?>
<d:propertyupdate xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
  <d:set><d:prop><oc:favorite>1</oc:favorite></d:prop></d:set>
</d:propertyupdate>"#
        .to_vec();
    let (status, resp) = http(server.addr, "PROPPATCH", &target, &auth_slice, &body).await;
    assert_eq!(status, 207, "PROPPATCH favorite -> 207");
    assert!(
        String::from_utf8_lossy(&resp).contains("HTTP/1.1 200 OK"),
        "set accepted: {}",
        String::from_utf8_lossy(&resp)
    );

    // PROPFIND shows the flag.
    let (status, resp) = http(
        server.addr,
        "PROPFIND",
        &target,
        &[(auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 207);
    assert!(
        String::from_utf8_lossy(&resp).contains("<oc:favorite>1</oc:favorite>"),
        "favorite in propstat: {}",
        String::from_utf8_lossy(&resp)
    );

    // Favorites REPORT lists it, and only it.
    let body = br#"<?xml version="1.0" encoding="utf-8" ?>
<oc:filter-files xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
  <d:prop><d:displayname/></d:prop>
  <oc:filter-rules><oc:favorite>1</oc:favorite></oc:filter-rules>
</oc:filter-files>"#
        .to_vec();
    let (status, resp) = http(
        server.addr,
        "REPORT",
        &format!("/remote.php/dav/files/{username}"),
        &auth_slice,
        &body,
    )
    .await;
    assert_eq!(status, 207);
    let xml = String::from_utf8_lossy(&resp);
    assert!(xml.contains("Documents/notes.md"), "favorite listed: {xml}");
    assert!(!xml.contains("other.txt"), "non-favorite excluded: {xml}");

    // Read-only property -> 403 in its propstat; unknown path -> 404.
    let body = br#"<?xml version="1.0" encoding="utf-8" ?>
<d:propertyupdate xmlns:d="DAV:">
  <d:set><d:prop><d:displayname>renamed</d:displayname></d:prop></d:set>
</d:propertyupdate>"#
        .to_vec();
    let (status, resp) = http(server.addr, "PROPPATCH", &target, &auth_slice, &body).await;
    assert_eq!(status, 207);
    assert!(
        String::from_utf8_lossy(&resp).contains("HTTP/1.1 403 Forbidden"),
        "read-only prop -> 403: {}",
        String::from_utf8_lossy(&resp)
    );
    let (status, _) = http(
        server.addr,
        "PROPPATCH",
        &format!("/remote.php/dav/files/{username}/ghost.txt"),
        &auth_slice,
        &body,
    )
    .await;
    assert_eq!(status, 404, "PROPPATCH unknown path -> 404");

    // Unmark: favorites REPORT goes empty again.
    let body = br#"<?xml version="1.0" encoding="utf-8" ?>
<d:propertyupdate xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
  <d:set><d:prop><oc:favorite>0</oc:favorite></d:prop></d:set>
</d:propertyupdate>"#
        .to_vec();
    let (status, _) = http(server.addr, "PROPPATCH", &target, &auth_slice, &body).await;
    assert_eq!(status, 207);
    let body = br#"<?xml version="1.0" encoding="utf-8" ?>
<oc:filter-files xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
  <d:prop><d:displayname/></d:prop>
  <oc:filter-rules><oc:favorite>1</oc:favorite></oc:filter-rules>
</oc:filter-files>"#
        .to_vec();
    let (status, resp) = http(
        server.addr,
        "REPORT",
        &format!("/remote.php/dav/files/{username}"),
        &auth_slice,
        &body,
    )
    .await;
    assert_eq!(status, 207);
    assert!(
        !String::from_utf8_lossy(&resp).contains("<d:response>"),
        "unmarked -> empty: {}",
        String::from_utf8_lossy(&resp)
    );

    server._handle.abort();
}

/// Byte-exact NextcloudKit `getRequestBodySearchFileName` body: full
/// `NKProperties` list in `d:select`, href `/files/<user>`, sent to
/// `/remote.php/dav` (the shape iOS 35.3.1 actually sends).
#[actix_web::test]
async fn search_nextcloudkit_exact_body() {
    let data_dir = temp_data_dir("cs1-search-nckit");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "walter").await;
    seed_search_tree(&server, &username, &password).await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let props = "<d:displayname /><nc:share-download-limits /><d:getlastmodified /><d:getetag /><d:getcontenttype /><d:resourcetype /><d:quota-available-bytes /><d:quota-used-bytes /><d:getcontentlength /><permissions xmlns=\"http://owncloud.org/ns\"/><id xmlns=\"http://owncloud.org/ns\"/><fileid xmlns=\"http://owncloud.org/ns\"/><size xmlns=\"http://owncloud.org/ns\"/><favorite xmlns=\"http://owncloud.org/ns\"/><share-types xmlns=\"http://owncloud.org/ns\"/><owner-id xmlns=\"http://owncloud.org/ns\"/><owner-display-name xmlns=\"http://owncloud.org/ns\"/><comments-unread xmlns=\"http://owncloud.org/ns\"/><checksums xmlns=\"http://owncloud.org/ns\"/><downloadURL xmlns=\"http://owncloud.org/ns\"/><data-fingerprint xmlns=\"http://owncloud.org/ns\"/><creation_time xmlns=\"http://nextcloud.org/ns\"/><upload_time xmlns=\"http://nextcloud.org/ns\"/><is-encrypted xmlns=\"http://nextcloud.org/ns\"/><has-preview xmlns=\"http://nextcloud.org/ns\"/><mount-type xmlns=\"http://nextcloud.org/ns\"/><rich-workspace xmlns=\"http://nextcloud.org/ns\"/><note xmlns=\"http://nextcloud.org/ns\"/><lock xmlns=\"http://nextcloud.org/ns\"/><lock-owner xmlns=\"http://nextcloud.org/ns\"/><lock-owner-editor xmlns=\"http://nextcloud.org/ns\"/><lock-owner-displayname xmlns=\"http://nextcloud.org/ns\"/><lock-owner-type xmlns=\"http://nextcloud.org/ns\"/><lock-time xmlns=\"http://nextcloud.org/ns\"/><lock-timeout xmlns=\"http://nextcloud.org/ns\"/><system-tags xmlns=\"http://nextcloud.org/ns\"/><file-metadata-size xmlns=\"http://nextcloud.org/ns\"/><file-metadata-gps xmlns=\"http://nextcloud.org/ns\"/><metadata-photos-exif xmlns=\"http://nextcloud.org/ns\"/><metadata-photos-gps xmlns=\"http://nextcloud.org/ns\"/><metadata-photos-original_date_time xmlns=\"http://nextcloud.org/ns\"/><metadata-photos-place xmlns=\"http://nextcloud.org/ns\"/><metadata-photos-size xmlns=\"http://nextcloud.org/ns\"/><metadata-files-live-photo xmlns=\"http://nextcloud.org/ns\"/><hidden xmlns=\"http://nextcloud.org/ns\"/><share-permissions xmlns=\"http://open-collaboration-services.org/ns\"/><share-permissions xmlns=\"http://open-cloud-mesh.org/ns\"/>";
    let body = format!(
        "<?xml version=\"1.0\"?>\n<d:searchrequest xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\" xmlns:nc=\"http://nextcloud.org/ns\">\n<d:basicsearch>\n    <d:select>\n        <d:prop>\n{props}\n        </d:prop>\n    </d:select>\n    <d:from>\n        <d:scope>\n            <d:href>/files/{username}</d:href>\n            <d:depth>infinity</d:depth>\n        </d:scope>\n    </d:from>\n    <d:where>\n        <d:like>\n            <d:prop><d:displayname/></d:prop>\n            <d:literal>%notes%</d:literal>\n        </d:like>\n    </d:where>\n</d:basicsearch>\n</d:searchrequest>"
    )
    .into_bytes();
    let (status, resp) = http(server.addr, "SEARCH", "/remote.php/dav", &auth_slice, &body).await;
    assert_eq!(status, 207, "SEARCH -> 207");
    let xml = String::from_utf8_lossy(&resp);
    assert!(
        xml.contains("Documents/notes.md"),
        "exact client body finds notes.md: {xml}"
    );

    server._handle.abort();
}

/// `getRequestBodySearchMedia` shape: nested `d:and`/`d:or` with
/// `d:like` on `d:getcontenttype` (`image/%`, `video/%`) plus
/// `d:lt`/`d:gt` date bounds and `<d:limit><d:nresults>`.
#[actix_web::test]
async fn search_media_by_content_type_and_date_range() {
    let data_dir = temp_data_dir("cs1-search-media");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    for (path, body) in [
        (
            "/remote.php/dav/files/walter/photo.jpg",
            b"jpeg-bytes".as_slice(),
        ),
        (
            "/remote.php/dav/files/walter/clip.mp4",
            b"mp4-bytes".as_slice(),
        ),
        (
            "/remote.php/dav/files/walter/notes.md",
            b"# notes".as_slice(),
        ),
    ] {
        let (status, _) = http(server.addr, "PUT", path, &auth_slice, body).await;
        assert_eq!(status, 201, "PUT {path}");
    }

    let body = format!(
        "<?xml version=\"1.0\"?>\n<d:searchrequest xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\" xmlns:nc=\"http://nextcloud.org/ns\">\n<d:basicsearch>\n<d:select>\n    <d:prop>\n<d:displayname /><d:getcontenttype /><d:getlastmodified />\n    </d:prop>\n</d:select>\n    <d:from>\n        <d:scope>\n            <d:href>/files/{username}</d:href>\n            <d:depth>infinity</d:depth>\n        </d:scope>\n    </d:from>\n    <d:orderby>\n        <d:order>\n            <d:prop><d:getlastmodified/></d:prop>\n            <d:descending/>\n        </d:order>\n    </d:orderby>\n    <d:where>\n        <d:and>\n        <d:or>\n            <d:like>\n                <d:prop><d:getcontenttype/></d:prop>\n                <d:literal>image/%</d:literal>\n            </d:like>\n            <d:like>\n                <d:prop><d:getcontenttype/></d:prop>\n                <d:literal>video/%</d:literal>\n            </d:like>\n        </d:or>\n        <d:or>\n            <d:and>\n                <d:lt>\n                    <d:prop><d:getlastmodified/></d:prop>\n                    <d:literal>2099-01-01T00:00:00Z</d:literal>\n                </d:lt>\n                <d:gt>\n                    <d:prop><d:getlastmodified/></d:prop>\n                    <d:literal>2000-01-01T00:00:00Z</d:literal>\n                </d:gt>\n            </d:and>\n        </d:or>\n        </d:and>\n    </d:where>\n    <d:limit>\n        <d:nresults>50</d:nresults>\n    </d:limit>\n</d:basicsearch>\n</d:searchrequest>"
    )
    .into_bytes();
    let (status, resp) = http(server.addr, "SEARCH", "/remote.php/dav", &auth_slice, &body).await;
    assert_eq!(status, 207, "SEARCH -> 207");
    let xml = String::from_utf8_lossy(&resp);
    assert!(xml.contains("photo.jpg"), "image hit: {xml}");
    assert!(xml.contains("clip.mp4"), "video hit: {xml}");
    assert!(!xml.contains("notes.md"), "text excluded: {xml}");

    server._handle.abort();
}

/// RC-1 regression: `d:getlastmodified` must carry the file's real date
/// (filesystem mtime — the source of truth), not the index-write stamp,
/// and result ordering must follow it. `nc:upload_time` is the property
/// that carries the server-side write stamp ("when it appeared here").
/// The two used to be emitted swapped, so a re-indexed library made every
/// photo look like it was taken today and reshuffled the Photos timeline.
#[actix_web::test]
async fn search_getlastmodified_is_filesystem_mtime_not_index_time() {
    let data_dir = temp_data_dir("search-mtime-vs-index");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    // Two photos; `older.jpg` gets the LOWER file_id but the NEWER mtime,
    // so index order and mtime order disagree — the exact disagreement
    // that broke the iOS Photos timeline.
    for name in ["older.jpg", "newer.jpg"] {
        let (status, _) = http(
            server.addr,
            "PUT",
            &format!("/remote.php/dav/files/walter/{name}"),
            &auth_slice,
            b"jpeg-bytes",
        )
        .await;
        assert_eq!(status, 201, "PUT {name}");
    }

    // Back-date on disk: a file from a customer dated ten years ago must
    // keep that date — the filesystem is the source of truth.
    let files_root = data_dir.path().join("users").join("walter").join("files");
    let backdate = |name: &str, epoch: i64| {
        std::fs::OpenOptions::new()
            .write(true)
            .open(files_root.join(name))
            .expect("open for backdate")
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(epoch as u64))
            .expect("set_modified");
    };
    backdate("older.jpg", 1_577_836_800); // 2020-01-01T00:00:00Z
    backdate("newer.jpg", 1_462_320_000); // 2016-05-04T00:00:00Z

    // Re-index (as `POST /admin/reindex` or an rsync reconciliation would):
    // filesystem mtimes land in `mtime`, write stamps move to now.
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    webdav::storage::sync_tree(&pool, &user_id, &files_root, None)
        .await
        .expect("reindex");

    let body = format!(
        "<?xml version=\"1.0\"?>\n<d:searchrequest xmlns:d=\"DAV:\" xmlns:nc=\"http://nextcloud.org/ns\">\n<d:basicsearch>\n<d:select>\n    <d:prop>\n<d:getlastmodified />\n<nc:upload_time />\n    </d:prop>\n</d:select>\n    <d:from>\n        <d:scope>\n            <d:href>/files/{username}</d:href>\n            <d:depth>infinity</d:depth>\n        </d:scope>\n    </d:from>\n    <d:orderby>\n        <d:order>\n            <d:prop><d:getlastmodified/></d:prop>\n            <d:descending/>\n        </d:order>\n    </d:orderby>\n    <d:where>\n        <d:and>\n        <d:or>\n            <d:like>\n                <d:prop><d:getcontenttype/></d:prop>\n                <d:literal>image/%</d:literal>\n            </d:like>\n        </d:or>\n        </d:and>\n    </d:where>\n    <d:limit>\n        <d:nresults>50</d:nresults>\n    </d:limit>\n</d:basicsearch>\n</d:searchrequest>"
    )
    .into_bytes();
    let (status, resp) = http(server.addr, "SEARCH", "/remote.php/dav", &auth_slice, &body).await;
    assert_eq!(status, 207, "SEARCH -> 207");
    let xml = String::from_utf8_lossy(&resp).into_owned();

    let block_of = |needle: &str| -> String {
        xml.split("<d:response>")
            .find(|b| b.contains(needle))
            .unwrap_or_else(|| panic!("{needle} missing from {xml}"))
            .to_string()
    };
    let older_block = block_of("older.jpg");
    let newer_block = block_of("newer.jpg");

    // getlastmodified = the file's real date, not the re-index date.
    assert!(
        older_block.contains("Wed, 01 Jan 2020 00:00:00 GMT"),
        "older.jpg getlastmodified must be its filesystem mtime: {older_block}"
    );
    assert!(
        newer_block.contains("Wed, 04 May 2016 00:00:00 GMT"),
        "newer.jpg getlastmodified must be its filesystem mtime: {newer_block}"
    );

    // nc:upload_time = the server-side write stamp (now), not the file's
    // own date.
    let upload_epoch = |block: &str| -> i64 {
        let open = "<nc:upload_time>";
        let start = block.find(open).expect("upload_time tag") + open.len();
        let end = start + block[start..].find('<').expect("upload_time close");
        block[start..end].parse().expect("upload_time digits")
    };
    assert!(
        upload_epoch(&older_block) > 1_700_000_000,
        "older.jpg upload_time must be the index stamp: {older_block}"
    );
    assert!(
        upload_epoch(&newer_block) > 1_700_000_000,
        "newer.jpg upload_time must be the index stamp: {newer_block}"
    );

    // ORDER BY getlastmodified DESC: the 2020 file sorts ahead of the 2016
    // one despite carrying the LOWER file_id. Pre-fix, ordering by the
    // index stamp with the file_id tie-break put `newer.jpg` first.
    let older_pos = xml.find("older.jpg").expect("older in response");
    let newer_pos = xml.find("newer.jpg").expect("newer in response");
    assert!(
        older_pos < newer_pos,
        "the 2020 photo must sort ahead of the 2016 photo: {xml}"
    );

    // Date bounds keep filtering on the filesystem date (unchanged
    // contract — the 2016 file falls outside a 2017..2021 window).
    let bounded_body = format!(
        "<?xml version=\"1.0\"?>\n<d:searchrequest xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\">\n<d:basicsearch>\n<d:select>\n    <d:prop>\n<d:getlastmodified />\n    </d:prop>\n</d:select>\n    <d:from>\n        <d:scope>\n            <d:href>/files/{username}</d:href>\n            <d:depth>infinity</d:depth>\n        </d:scope>\n    </d:from>\n    <d:where>\n        <d:and>\n        <d:or>\n            <d:like>\n                <d:prop><d:getcontenttype/></d:prop>\n                <d:literal>image/%</d:literal>\n            </d:like>\n        </d:or>\n        <d:or>\n            <d:and>\n                <d:lt>\n                    <d:prop><d:getlastmodified/></d:prop>\n                    <d:literal>2021-01-01T00:00:00Z</d:literal>\n                </d:lt>\n                <d:gt>\n                    <d:prop><d:getlastmodified/></d:prop>\n                    <d:literal>2017-01-01T00:00:00Z</d:literal>\n                </d:gt>\n            </d:and>\n        </d:or>\n        </d:and>\n    </d:where>\n    <d:limit>\n        <d:nresults>50</d:nresults>\n    </d:limit>\n</d:basicsearch>\n</d:searchrequest>"
    )
    .into_bytes();
    let (status, resp) = http(
        server.addr,
        "SEARCH",
        "/remote.php/dav",
        &auth_slice,
        &bounded_body,
    )
    .await;
    assert_eq!(status, 207, "bounded SEARCH -> 207");
    let bounded = String::from_utf8_lossy(&resp).into_owned();
    assert!(
        bounded.contains("older.jpg"),
        "2020 file inside bound: {bounded}"
    );
    assert!(
        !bounded.contains("newer.jpg"),
        "2016 file outside the bound: {bounded}"
    );

    server._handle.abort();
}

/// Hardening batch 2, item 1 (O-1 batching + C-3 resilience): a large
/// re-index must (a) survive an entry that raced away between read_dir and
/// stat — a dangling symlink is skipped, not fatal — (b) index every
/// statted entry across 500-row multi-row INSERT chunk boundaries, and
/// (c) carry public shares and album memberships through the
/// snapshot -> remove -> sync -> restore cycle (C-1 ordering) at scale.
#[actix_web::test]
async fn reindex_batched_survives_races_at_scale() {
    let data_dir = temp_data_dir("reindex-batched");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (_username, _password, user_id) = seed_user(&server, "walter").await;
    let files_root = data_dir.path().join("users").join("walter").join("files");
    std::fs::create_dir_all(files_root.join("sub")).expect("mkdir sub");

    // 1200 files written straight to disk (no HTTP round trips): this
    // crosses two 500-row multi-row INSERT chunk boundaries plus a
    // remainder, and exercises the single-stat ETag path.
    for i in 0..1200 {
        std::fs::write(
            files_root.join(format!("bulk-{i:04}.txt")),
            format!("body {i}"),
        )
        .expect("write bulk file");
    }
    // One nested directory with one file inside it: the bottom-up
    // directory-digest pass has work to do.
    std::fs::write(files_root.join("sub").join("nested.txt"), "nested").expect("write nested");
    // A dangling symlink: `metadata` follows it and fails with ENOENT.
    // Pre-fix this aborts the whole sync; post-fix it is skipped (C-3).
    std::os::unix::fs::symlink("nowhere-at-all", files_root.join("dangling.lnk")).expect("symlink");

    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    // First sync: index everything so the share and membership have real
    // file ids to point at.
    webdav::storage::sync_tree(&pool, &user_id, &files_root, None)
        .await
        .expect("first sync");
    let etag_before: String =
        sqlx::query_scalar("SELECT etag FROM files_metadata WHERE user_id = ? AND rel_path = ?")
            .bind(&user_id)
            .bind("bulk-0000.txt")
            .fetch_one(&pool)
            .await
            .expect("etag before");

    // A public share and an album membership on bulk-0000.txt: both
    // reference files_metadata.file_id and die with the rows when the
    // re-index removes them (FK cascades, migrations 0001/0008).
    let file_id: i64 =
        sqlx::query_scalar("SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?")
            .bind(&user_id)
            .bind("bulk-0000.txt")
            .fetch_one(&pool)
            .await
            .expect("file_id");
    let now = auth::users::now_utc();
    sqlx::query(
        "INSERT INTO public_shares (id, token, user_id, file_id, password_hash, \
         expires_at, download_count, seq, created_at) \
         VALUES (?, ?, ?, ?, NULL, NULL, 0, ?, ?)",
    )
    .bind("share-batch-1")
    .bind("tok-batch-1")
    .bind(&user_id)
    .bind(file_id)
    .bind(1i64)
    .bind(&now)
    .execute(&pool)
    .await
    .expect("share insert");
    sqlx::query("INSERT INTO photos_albums (user_id, name, created_at) VALUES (?, ?, ?)")
        .bind(&user_id)
        .bind("BatchAlbum")
        .bind(&now)
        .execute(&pool)
        .await
        .expect("album insert");
    let album_id: i64 = sqlx::query_scalar(
        "SELECT id FROM photos_albums WHERE user_id = ? AND name = 'BatchAlbum'",
    )
    .bind(&user_id)
    .fetch_one(&pool)
    .await
    .expect("album_id");
    sqlx::query("INSERT INTO photos_album_members (album_id, file_id, added_at) VALUES (?, ?, ?)")
        .bind(album_id)
        .bind(file_id)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("member insert");

    // The destructive cycle the admin reindex runs (C-1 ordering):
    // snapshot -> remove (cascades shares + members away) -> sync ->
    // restore.
    let shares = webdav::storage::snapshot_shares(&pool, &user_id, "")
        .await
        .expect("snapshot shares");
    let members = webdav::albums::snapshot_memberships(&pool, &user_id)
        .await
        .expect("snapshot memberships");
    webdav::storage::remove_metadata(&pool, &user_id, "")
        .await
        .expect("remove");
    // RED pre-fix: the dangling symlink aborts the whole walk here.
    webdav::storage::sync_tree(&pool, &user_id, &files_root, None)
        .await
        .expect("re-index");
    let restored_shares = webdav::storage::restore_shares(&pool, &user_id, &shares, "", "")
        .await
        .expect("restore shares");
    let restored_members = webdav::albums::restore_memberships(&pool, &user_id, &members)
        .await
        .expect("restore memberships");

    assert_eq!(restored_shares, 1, "the share must survive the re-index");
    assert_eq!(
        restored_members, 1,
        "the membership must survive the re-index"
    );

    // Every statted entry is indexed exactly once; the unreadable one is
    // skipped, not fatal and not indexed either: 1200 bulk + 1 nested file
    // + 1 directory row.
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM files_metadata WHERE user_id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("row count");
    assert_eq!(
        count, 1202,
        "1201 files + 1 directory, dangling symlink skipped"
    );
    let dangling: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM files_metadata WHERE user_id = ? AND rel_path = ?",
    )
    .bind(&user_id)
    .bind("dangling.lnk")
    .fetch_one(&pool)
    .await
    .expect("dangling count");
    assert_eq!(dangling, 0);

    // The single-stat refactor must not change file ETags (same formula).
    let etag_after: String =
        sqlx::query_scalar("SELECT etag FROM files_metadata WHERE user_id = ? AND rel_path = ?")
            .bind(&user_id)
            .bind("bulk-0000.txt")
            .fetch_one(&pool)
            .await
            .expect("etag after");
    assert_eq!(
        etag_before, etag_after,
        "re-index ETags must stay wire-identical"
    );

    // The share still resolves to the recreated row.
    let share_rel: Option<String> = sqlx::query_scalar(
        "SELECT fm.rel_path FROM public_shares ps \
         JOIN files_metadata fm ON fm.file_id = ps.file_id WHERE ps.token = ?",
    )
    .bind("tok-batch-1")
    .fetch_optional(&pool)
    .await
    .expect("share join");
    assert_eq!(share_rel.as_deref(), Some("bulk-0000.txt"));

    // Directory ETags: the bottom-up pass fills them with real digests,
    // not the empty placeholder.
    let dir_etag: String =
        sqlx::query_scalar("SELECT etag FROM files_metadata WHERE user_id = ? AND rel_path = ?")
            .bind(&user_id)
            .bind("sub")
            .fetch_one(&pool)
            .await
            .expect("dir etag");
    assert!(
        dir_etag.starts_with('"') && dir_etag.len() > 2,
        "bottom-up pass must fill directory ETags"
    );

    server._handle.abort();
}

/// F-2: album CRUD on the photos DAV tree. MKCOL creates (201), PROPFIND
/// lists with `nc:nbItems`, DELETE removes (204). Membership is DB-side:
/// inserted directly (the add-member wire format is a post-deploy discovery).
#[actix_web::test]
async fn photos_albums_crud_and_membership() {
    let data_dir = temp_data_dir("photos-albums");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    // A photo in the library.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/pic.jpg",
        &auth_slice,
        b"jpeg",
    )
    .await;
    assert_eq!(status, 201);

    // MKCOL creates the album.
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 201, "MKCOL album -> 201");

    // Duplicate MKCOL -> 405 (DAV: collection already exists).
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 405, "duplicate MKCOL -> 405");

    // PROPFIND the albums collection: the album is listed with nc:nbItems.
    // NOTE: the real http_with_headers takes ONE header slice and returns a
    // 3-tuple (u16, String, Vec<u8>) — combine Depth + Basic auth into a
    // single slice and take the body from element [2] (copy the existing
    // Depth-test call shape at tests/webdav.rs:338). The closure must be
    // `async move` (E0373), so the auth slice is cloned per call.
    let addr = server.addr;
    let propfind = |path: &'static str, depth: &'static str| {
        let auth_slice = auth_slice.clone();
        async move {
            let mut headers: Vec<(String, String)> = vec![("Depth".to_string(), depth.to_string())];
            headers.extend(auth_slice.iter().cloned());
            let (status, _text, resp) =
                http_with_headers(addr, "PROPFIND", path, &headers, &[]).await;
            assert_eq!(status, 207, "PROPFIND {path} -> 207");
            String::from_utf8_lossy(&resp).into_owned()
        }
    };
    let list = propfind("/remote.php/dav/photos/walter/albums/", "1").await;
    assert!(list.contains("Doggies"), "album listed: {list}");
    assert!(
        list.contains("<nc:nbItems>0</nc:nbItems>"),
        "nbItems: {list}"
    );

    // Round 2 (F-2a): the XML prolog must sit directly against the root
    // element. A stray character between `?>` and `<d:multistatus` is
    // character data before the root — a well-formedness error that makes
    // strict parsers reject the whole document (the iOS album list
    // rendered empty because of exactly that).
    assert!(
        list.contains("?>\n<d:multistatus"),
        "prolog adjacency to root element: {list}"
    );

    // Round 4 (F-2c): a SINGLE 200 propstat per response. NextcloudKit
    // 7.8.2's parseAlbumsXML (the version shipped with iOS 35.3.1) does
    // `element["d:propstat"]["d:prop"]` — with two <d:propstat> children
    // SwiftyXMLParser yields an .sequence accessor, every further
    // subscript fails ("cannot access ..., because of multiple elements"),
    // `.element?.text` is nil, `status` becomes "" and EVERY album is
    // silently skipped — the Albums tab renders its empty state even
    // though the server listed them. Value-less properties therefore go
    // in as EMPTY elements inside the 200 propstat (the real Nextcloud
    // shape — a 404 propstat would break the shipped parser), never in a
    // separate 404 propstat.
    assert!(
        list.contains("<nc:last-photo/><nc:location/><nc:dateRange/><nc:collaborators/>"),
        "value-less props as empty elements: {list}"
    );
    assert!(
        !list.contains("HTTP/1.1 404 Not Found"),
        "no 404 propstat — NK 7.8.2 cannot parse multi-propstat responses: {list}"
    );
    assert_eq!(
        list.matches("<d:propstat>").count(),
        2,
        "exactly one propstat per response (collection + Doggies): {list}"
    );

    // Add a membership directly (DB side; wire format discovered post-deploy).
    // NOTE: sqlx 0.9.1 — an INSERT...SELECT yields no row, so query_scalar
    // + fetch_one() returns Err(RowNotFound); use execute + rows_affected.
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let res = sqlx::query(
        "INSERT INTO photos_album_members (album_id, file_id, added_at) \
         SELECT a.id, f.file_id, strftime('%Y-%m-%dT%H:%M:%SZ','now') \
         FROM photos_albums a, files_metadata f \
         WHERE a.user_id = ? AND a.name = 'Doggies' \
           AND f.user_id = ? AND f.rel_path = 'pic.jpg'",
    )
    .bind(&user_id)
    .bind(&user_id)
    .execute(&pool)
    .await
    .expect("insert membership");
    assert_eq!(res.rows_affected(), 1);

    // Album PROPFIND now lists the member with its file id.
    let album = propfind("/remote.php/dav/photos/walter/albums/Doggies/", "1").await;
    assert!(album.contains("pic.jpg"), "member listed: {album}");
    assert!(
        album.contains("<oc:fileid>"),
        "member carries fileid: {album}"
    );
    assert!(
        album.contains("<nc:nbItems>1</nc:nbItems>"),
        "nbItems=1: {album}"
    );

    // Round 2 (F-2b): the client-requested album properties. nc:last-photo
    // is the newest member's FILE_ID (not a date); nc:dateRange is the real
    // Nextcloud serialisation — photos/lib/Sabre/PropFindPlugin.php does
    // json_encode($node->getDateRange()) and AlbumRootBase::getDateRange()
    // returns ['start' => earliest, 'end' => latest] over member mtimes,
    // i.e. {"start":<epoch>,"end":<epoch>} — NOT RFC 3339.
    let (pic_file_id, pic_mtime): (i64, i64) = sqlx::query_as(
        "SELECT file_id, mtime FROM files_metadata WHERE user_id = ? AND rel_path = 'pic.jpg'",
    )
    .bind(&user_id)
    .fetch_one(&pool)
    .await
    .expect("pic.jpg metadata");
    assert!(
        album.contains(&format!("<nc:last-photo>{pic_file_id}</nc:last-photo>")),
        "nc:last-photo = newest member file_id: {album}"
    );
    let dr_tag = "<nc:dateRange>";
    let dr_start = album.find(dr_tag).expect("dateRange tag") + dr_tag.len();
    let dr_end = dr_start + album[dr_start..].find('<').expect("dateRange close");
    let date_range: serde_json::Value =
        serde_json::from_str(&album[dr_start..dr_end]).expect("dateRange JSON");
    assert_eq!(
        date_range["start"].as_i64(),
        Some(pic_mtime),
        "dateRange start = member mtime: {album}"
    );
    assert_eq!(
        date_range["end"].as_i64(),
        Some(pic_mtime),
        "dateRange end = member mtime: {album}"
    );
    // Non-empty album: location/collaborators have no data source yet —
    // they stay as empty elements in the single 200 propstat (Round 4:
    // no 404 propstat, see the F-2c note above).
    assert!(
        album.contains("<nc:location/>") && album.contains("<nc:collaborators/>"),
        "non-empty album empty elements: {album}"
    );
    assert!(
        !album.contains("HTTP/1.1 404 Not Found"),
        "no 404 propstat on the album entry either: {album}"
    );

    // DELETE removes the album; members cascade.
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 204, "DELETE album -> 204");
    let orphaned: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM photos_album_members")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(orphaned, 0, "members cascaded with the album");

    // DELETE a missing album -> 404.
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 404);

    // Round 2 (F-2c): MKCOL with a percent-encoded name — exactly what the
    // iOS client sends (`Test%204ish`) — must store the DECODED name; the
    // href then carries the single encoding, not the double one that left
    // the live DB holding a literal `Test%204ish` row.
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/photos/walter/albums/Test%204ish/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 201, "MKCOL percent-encoded album name -> 201");
    let listed = propfind("/remote.php/dav/photos/walter/albums/", "1").await;
    assert!(
        listed.contains("Test%204ish"),
        "href single-encoded: {listed}"
    );
    assert!(
        !listed.contains("Test%25204ish"),
        "no double encoding in href: {listed}"
    );
    // The stored name is decoded: PROPFIND on the encoded path finds the
    // album and the displayname carries the human name.
    let found = propfind("/remote.php/dav/photos/walter/albums/Test%204ish/", "1").await;
    assert!(
        found.contains("<d:displayname>Test 4ish</d:displayname>"),
        "decoded stored name: {found}"
    );

    // Round 2 (F-2b): an album WITH a member answers the full client
    // property set — in the collection listing and in the album entry.
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/photos/walter/albums/Kitties/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 201, "MKCOL Kitties -> 201");
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/kitten.jpg",
        &auth_slice,
        b"jpeg",
    )
    .await;
    assert_eq!(status, 201, "PUT kitten.jpg");
    let res = sqlx::query(
        "INSERT INTO photos_album_members (album_id, file_id, added_at) \
         SELECT a.id, f.file_id, strftime('%Y-%m-%dT%H:%M:%SZ','now') \
         FROM photos_albums a, files_metadata f \
         WHERE a.user_id = ? AND a.name = 'Kitties' \
           AND f.user_id = ? AND f.rel_path = 'kitten.jpg'",
    )
    .bind(&user_id)
    .bind(&user_id)
    .execute(&pool)
    .await
    .expect("insert membership");
    assert_eq!(res.rows_affected(), 1);
    let kitten_id: i64 = sqlx::query_scalar(
        "SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = 'kitten.jpg'",
    )
    .bind(&user_id)
    .fetch_one(&pool)
    .await
    .expect("kitten.jpg file id");

    let collection = propfind("/remote.php/dav/photos/walter/albums/", "1").await;
    assert!(
        collection.contains(&format!("<nc:last-photo>{kitten_id}</nc:last-photo>")),
        "collection entry carries last-photo: {collection}"
    );
    assert!(
        collection.contains("<nc:nbItems>1</nc:nbItems>"),
        "collection entry nbItems=1: {collection}"
    );

    let kitties = propfind("/remote.php/dav/photos/walter/albums/Kitties/", "1").await;
    assert!(
        kitties.contains(&format!("<nc:last-photo>{kitten_id}</nc:last-photo>")),
        "album entry carries last-photo: {kitties}"
    );
    assert!(
        kitties.contains("<nc:nbItems>1</nc:nbItems>"),
        "album entry nbItems=1: {kitties}"
    );
    let kdr_tag = "<nc:dateRange>";
    let kdr_start = kitties.find(kdr_tag).expect("dateRange tag") + kdr_tag.len();
    let kdr_end = kdr_start + kitties[kdr_start..].find('<').expect("dateRange close");
    let kitties_range: serde_json::Value =
        serde_json::from_str(&kitties[kdr_start..kdr_end]).expect("dateRange JSON");
    assert!(
        kitties_range["start"].as_i64().is_some() && kitties_range["end"].as_i64().is_some(),
        "dateRange start/end present: {kitties_range}"
    );

    server._handle.abort();
}

/// `GET /index.php/core/preview` (Nextcloud core preview) resolves a
/// file id to a cached JPEG thumbnail for the iOS Photos grid.
#[actix_web::test]
async fn core_preview_serves_jpeg_by_file_id() {
    let data_dir = temp_data_dir("core-preview");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let mut img = image::ImageBuffer::new(8, 8);
    for y in 0..8 {
        for x in 0..8 {
            img.put_pixel(x, y, image::Rgb([(x * 30) as u8, (y * 30) as u8, 128]));
        }
    }
    let mut png: Vec<u8> = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("encode fixture png");
    let (status, _) = http(
        server.addr,
        "PUT",
        &format!("/remote.php/dav/files/{username}/pic.png"),
        &auth_slice,
        &png,
    )
    .await;
    assert_eq!(status, 201, "PUT pic.png");

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let file_id: i64 =
        sqlx::query_scalar("SELECT file_id FROM files_metadata WHERE rel_path = 'pic.png'")
            .fetch_one(&pool)
            .await
            .expect("pic.png indexed");

    let (status, resp) = http(
        server.addr,
        "GET",
        &format!("/index.php/core/preview?fileId={file_id}&x=64&y=64"),
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "preview 200");
    assert_eq!(&resp[..2], &[0xFF, 0xD8], "preview is JPEG");

    let (status, _) = http(
        server.addr,
        "GET",
        "/index.php/core/preview?fileId=999999&x=64&y=64",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 404, "unknown fileId -> 404");
    let (status, _) = http(
        server.addr,
        "GET",
        "/index.php/core/preview?x=64",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 400, "missing fileId -> 400");

    server._handle.abort();
}

/// Capabilities JSON must carry `ocs.data.version` alongside
/// `ocs.data.capabilities` — NextcloudKit's decoder requires both.
#[actix_web::test]
async fn capabilities_json_has_version_object() {
    let data_dir = temp_data_dir("capabilities");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v1.php/cloud/capabilities?format=json",
        &[("OCS-APIRequest", "true"), ("Accept", "application/json")],
        b"",
    )
    .await;
    assert_eq!(status, 200);
    let v: serde_json::Value = serde_json::from_slice(&body).expect("capabilities JSON");
    let version = &v["ocs"]["data"]["version"];
    assert!(version["string"].is_string(), "version.string: {v}");
    assert!(version["major"].is_number(), "version.major: {v}");
    assert!(version["minor"].is_number(), "version.minor: {v}");
    assert!(version["micro"].is_number(), "version.micro: {v}");
    assert!(
        v["ocs"]["data"]["capabilities"]["core"].is_object(),
        "v: {v}"
    );
    server._handle.abort();
}

/// PUT with a float `X-OC-Mtime` (NextcloudKit sends
/// `\(date.timeIntervalSince1970)`) must be accepted, not 400.
#[actix_web::test]
async fn put_accepts_float_oc_mtime() {
    let data_dir = temp_data_dir("float-mtime");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "floaty").await;
    let auth = basic(&username, &password);
    let headers: [(String, String); 2] = [
        (auth.0.clone(), auth.1.clone()),
        ("X-OC-Mtime".to_string(), "1766655033.123456".to_string()),
    ];
    let (status, _) = http(
        server.addr,
        "PUT",
        &format!("/remote.php/dav/files/{username}/photo.jpg"),
        &headers,
        b"jpeg-bytes",
    )
    .await;
    assert_eq!(status, 201, "float X-OC-Mtime accepted");
    server._handle.abort();
}

/// The iOS client lists `trashbin/<user>/trash/`; it must answer 207
/// and show entries under the `trash/` prefix.
#[actix_web::test]
async fn trashbin_trash_collection_lists_entries() {
    let data_dir = temp_data_dir("trash-collection");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "trasher").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    let (status, _) = http(
        server.addr,
        "PUT",
        &format!("/remote.php/dav/files/{username}/doomed.txt"),
        &auth_slice,
        b"bye",
    )
    .await;
    assert_eq!(status, 201);
    let (status, _) = http(
        server.addr,
        "DELETE",
        &format!("/remote.php/dav/files/{username}/doomed.txt"),
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 204);

    let (status, body) = http(
        server.addr,
        "PROPFIND",
        &format!("/remote.php/dav/trashbin/{username}/trash/"),
        &auth_slice,
        b"<d:propfind xmlns:d=\"DAV:\"><d:allprop/></d:propfind>",
    )
    .await;
    assert_eq!(status, 207, "trash/ collection answers 207");
    let xml = String::from_utf8_lossy(&body).into_owned();
    assert!(
        xml.contains(&format!("/trashbin/{username}/trash/")),
        "{xml}"
    );
    assert!(xml.contains("doomed.txt"), "{xml}");
    server._handle.abort();
}

/// The DB-backed albums collection (F-2) answers PROPFIND with a 207
/// multistatus listing the collection itself; a user with no albums gets
/// exactly that empty listing instead of a 404.
#[actix_web::test]
async fn photos_albums_collection_is_empty_207() {
    let data_dir = temp_data_dir("photos-albums");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "shooter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        &format!("/remote.php/dav/photos/{username}/albums/"),
        &auth_slice,
        b"<d:propfind xmlns:d=\"DAV:\"><d:allprop/></d:propfind>",
    )
    .await;
    assert_eq!(status, 207);
    assert!(String::from_utf8_lossy(&body).contains("<d:collection/>"));
    server._handle.abort();
}

/// F-2 + trashbin: trashing a member file deletes its files_metadata row
/// (trashbin.rs move_to_trash), so the FK cascade removes the membership.
/// Permanent delete keeps it gone. Restore re-indexes with a NEW file_id and
/// does NOT re-add the member (documented decision, migration 0008).
/// Directory trash cascades all descendant memberships.
#[actix_web::test]
async fn photos_album_membership_trashbin_cascade() {
    let data_dir = temp_data_dir("albums-trashbin");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    for name in ["a.jpg", "sub/b.jpg"] {
        let (status, _) = http(
            server.addr,
            "PUT",
            &format!("/remote.php/dav/files/walter/{name}"),
            &auth_slice,
            b"jpeg",
        )
        .await;
        assert_eq!(status, 201, "PUT {name}");
    }
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 201);

    // Both files into the album (direct SQL — see Task 1 note).
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    for rel in ["a.jpg", "sub/b.jpg"] {
        sqlx::query(
            "INSERT INTO photos_album_members (album_id, file_id, added_at) \
             SELECT a.id, f.file_id, strftime('%Y-%m-%dT%H:%M:%SZ','now') \
             FROM photos_albums a, files_metadata f \
             WHERE a.user_id = ? AND a.name = 'Doggies' AND f.user_id = ? AND f.rel_path = ?",
        )
        .bind(&user_id)
        .bind(&user_id)
        .bind(rel)
        .execute(&pool)
        .await
        .expect("insert membership");
    }
    let count = || async {
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM photos_album_members")
            .fetch_one(&pool)
            .await
            .expect("count");
        n
    };
    assert_eq!(count().await, 2);

    // Trash one file via DAV -> move_to_trash deletes its files_metadata
    // row -> cascade removes exactly that membership.
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/files/walter/a.jpg",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 204, "DELETE file -> 204 (trashed)");
    assert_eq!(count().await, 1, "trashed file's membership cascaded");

    // Restore FIRST, then empty: empty_trash deletes ALL of the user's
    // trashbin rows, so emptying before restoring destroys the entry the
    // restore needs. Restore is DAV-reachable: PUT on the trashbin entry.
    let entry_id: i64 =
        sqlx::query_scalar("SELECT id FROM trashbin WHERE user_id = ? AND original_path = 'a.jpg'")
            .bind(&user_id)
            .fetch_one(&pool)
            .await
            .expect("trashbin row for a.jpg");
    let (status, _) = http(
        server.addr,
        "PUT",
        &format!("/remote.php/dav/trashbin/walter/{entry_id}"),
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 204, "restore -> 204");
    let (status, _) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/walter/a.jpg",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 200, "restored file is back in the files tree");
    assert_eq!(count().await, 1, "restore does not re-add the member");

    // Re-trash the restored file (now a NON-member) so the empty-trash step
    // actually purges something; permanent delete keeps the membership count
    // unchanged (the row died at trash time, not purge time).
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/files/walter/a.jpg",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 204, "re-trash non-member -> 204");
    assert_eq!(count().await, 1, "trashing a non-member changes nothing");

    // Empty trash (permanent delete) -> count unchanged (row was already gone).
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/trashbin/walter/trash/",
        &auth_slice,
        &[],
    )
    .await;
    assert!(status == 204 || status == 200, "empty trash -> {status}");
    assert_eq!(count().await, 1, "permanent delete keeps the member gone");

    // Directory trash cascades every descendant membership. b.jpg's
    // membership was never removed (only a.jpg was trashed), so the re-add
    // is INSERT OR IGNORE — a plain INSERT would violate
    // UNIQUE(album_id, file_id).
    sqlx::query(
        "INSERT OR IGNORE INTO photos_album_members (album_id, file_id, added_at) \
         SELECT a.id, f.file_id, strftime('%Y-%m-%dT%H:%M:%SZ','now') \
         FROM photos_albums a, files_metadata f \
         WHERE a.user_id = ? AND a.name = 'Doggies' AND f.user_id = ? AND f.rel_path = 'sub/b.jpg'",
    )
    .bind(&user_id)
    .bind(&user_id)
    .execute(&pool)
    .await
    .expect("re-add membership");
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/files/walter/sub/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 204, "DELETE dir -> 204");
    assert_eq!(count().await, 0, "dir trash cascaded all members");

    server._handle.abort();
}

/// F-2: a full re-index deletes and recreates every files_metadata row;
/// album memberships survive via snapshot/restore keyed on rel_path
/// (the public_shares pattern). Files that vanished stay gone.
#[actix_web::test]
async fn photos_album_memberships_survive_reindex() {
    let data_dir = temp_data_dir("albums-reindex");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/pic.jpg",
        &auth_slice,
        b"jpeg",
    )
    .await;
    assert_eq!(status, 201);
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 201);

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let file_id: i64 = sqlx::query_scalar(
        "SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = 'pic.jpg'",
    )
    .bind(&user_id)
    .fetch_one(&pool)
    .await
    .expect("file id");
    sqlx::query(
        "INSERT INTO photos_album_members (album_id, file_id, added_at) \
         VALUES ((SELECT id FROM photos_albums WHERE user_id = ? AND name = 'Doggies'), \
                 ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(&user_id)
    .bind(file_id)
    .execute(&pool)
    .await
    .expect("insert membership");

    // Simulate the admin/rsync full re-index cycle at the storage layer:
    // snapshot -> remove all -> sync_tree -> restore.
    let snaps = webdav::albums::snapshot_memberships(&pool, &user_id)
        .await
        .expect("snapshot");
    assert_eq!(snaps.len(), 1);
    webdav::storage::remove_metadata(&pool, &user_id, "")
        .await
        .expect("remove all");
    let after_wipe: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM photos_album_members")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(after_wipe, 0, "cascade wiped memberships (expected)");
    let root = data_dir.path().join("users").join("walter").join("files");
    webdav::storage::sync_tree(&pool, &user_id, &root, None)
        .await
        .expect("sync_tree");
    let restored = webdav::albums::restore_memberships(&pool, &user_id, &snaps)
        .await
        .expect("restore");
    assert_eq!(restored, 1);

    // And through the real admin endpoint if it is test-reachable
    // (check how admin reindex is authenticated — session cookie vs header;
    // if cheap, hit it here and assert the count is still 1; otherwise the
    // post-deploy checklist covers it with curl).

    server._handle.abort();
}

/// F-3 follow-up: the WebDAV MOVE handler deletes the old
/// `files_metadata` row — whose cascade also wipes album memberships — and
/// re-syncs under the new path. Without snapshot/restore around it,
/// renaming an album member through a sync client (mirall MOVE) silently
/// drops it from the album: the same bug class `adee3a5` fixed for the
/// re-index and web-UI rename paths.
#[actix_web::test]
async fn photos_album_member_survives_webdav_move() {
    let data_dir = temp_data_dir("albums-move");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/pic.jpg",
        &auth_slice,
        b"jpeg",
    )
    .await;
    assert_eq!(status, 201);
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 201);

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let file_id: i64 = sqlx::query_scalar(
        "SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = 'pic.jpg'",
    )
    .bind(&user_id)
    .fetch_one(&pool)
    .await
    .expect("file id");
    sqlx::query(
        "INSERT INTO photos_album_members (album_id, file_id, added_at) \
         VALUES ((SELECT id FROM photos_albums WHERE user_id = ? AND name = 'Doggies'), \
                 ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(&user_id)
    .bind(file_id)
    .execute(&pool)
    .await
    .expect("insert membership");

    // Rename the member through the sync client's MOVE path.
    let (status, _) = http(
        server.addr,
        "MOVE",
        "/remote.php/dav/files/walter/pic.jpg",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("Destination", "/remote.php/dav/files/walter/renamed.jpg"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 201, "MOVE");

    // The membership must survive, re-pointed at the renamed file's new row.
    let members: Vec<(i64, String)> = sqlx::query_as(
        "SELECT m.album_id, f.rel_path FROM photos_album_members m \
         JOIN files_metadata f ON f.file_id = m.file_id",
    )
    .fetch_all(&pool)
    .await
    .expect("members");
    assert_eq!(members.len(), 1, "membership survived the MOVE");
    assert_eq!(members[0].1, "renamed.jpg");

    server._handle.abort();
}

/// F-2: the rename remap prefix-rewrites snapshot rel_paths
/// (`old_rel` → `new_rel`, `old_rel/...` → `new_rel/...`) and re-inserts
/// against the renamed file's new row. Unaffected memberships survive as
/// INSERT-OR-IGNORE no-ops; the rewritten member points at the new path.
#[actix_web::test]
async fn photos_album_membership_rename_remap() {
    let data_dir = temp_data_dir("albums-rename-remap");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/sub/a.jpg",
        &auth_slice,
        b"jpeg",
    )
    .await;
    assert_eq!(status, 201);
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/other.jpg",
        &auth_slice,
        b"jpeg",
    )
    .await;
    assert_eq!(status, 201);
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 201);

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let album_id: i64 =
        sqlx::query_scalar("SELECT id FROM photos_albums WHERE user_id = ? AND name = 'Doggies'")
            .bind(&user_id)
            .fetch_one(&pool)
            .await
            .expect("album id");
    for rel in ["sub/a.jpg", "other.jpg"] {
        sqlx::query(
            "INSERT INTO photos_album_members (album_id, file_id, added_at) \
             SELECT ?, f.file_id, strftime('%Y-%m-%dT%H:%M:%SZ','now') \
             FROM files_metadata f WHERE f.user_id = ? AND f.rel_path = ?",
        )
        .bind(album_id)
        .bind(&user_id)
        .bind(rel)
        .execute(&pool)
        .await
        .expect("insert membership");
    }

    // Snapshot, then run the actions.rs rename sequence: the old row
    // cascade-deletes its membership, the file is re-indexed under the new
    // path with a fresh file_id, and the remap re-points the snapshot.
    let snaps = webdav::albums::snapshot_memberships(&pool, &user_id)
        .await
        .expect("snapshot");
    assert_eq!(snaps.len(), 2);
    webdav::storage::remove_metadata(&pool, &user_id, "sub")
        .await
        .expect("remove old");
    let root = data_dir.path().join("users").join("walter").join("files");
    std::fs::rename(root.join("sub"), root.join("folder")).expect("fs rename");
    webdav::storage::sync_tree(&pool, &user_id, &root, None)
        .await
        .expect("sync_tree");
    let remapped =
        webdav::albums::restore_memberships_renamed(&pool, &user_id, &snaps, "sub", "folder")
            .await
            .expect("remap");
    assert_eq!(
        remapped, 1,
        "only the renamed member was re-inserted; the unaffected one is a no-op"
    );

    let member_paths: Vec<String> = sqlx::query_scalar(
        "SELECT f.rel_path FROM photos_album_members m \
         JOIN files_metadata f ON f.file_id = m.file_id \
         WHERE f.user_id = ? ORDER BY f.rel_path",
    )
    .bind(&user_id)
    .fetch_all(&pool)
    .await
    .expect("member paths");
    assert_eq!(
        member_paths,
        vec!["folder/a.jpg".to_string(), "other.jpg".to_string()],
        "prefix rewrite re-pointed the renamed member; the other is untouched"
    );

    server._handle.abort();
}

/// Push registration answers protocol-valid empty OCS data instead of
/// 405/404, and the D20 activity feed answers an authenticated request
/// with a valid (empty) feed instead of 404/405.
#[actix_web::test]
async fn push_and_activity_stubs_answer_ocs() {
    let data_dir = temp_data_dir("push-activity");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (status, body) = http(
        server.addr,
        "POST",
        "/ocs/v2.php/apps/notifications/api/v2/push",
        &[("OCS-APIRequest", "true"), ("Accept", "application/json")],
        b"{}",
    )
    .await;
    assert_eq!(status, 200);
    assert!(String::from_utf8_lossy(&body).contains("\"ocs\""));
    let (username, password, _user_id) = seed_user(&server, "pushuser").await;
    let auth = basic(&username, &password);
    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/apps/activity/api/v2/activity/all?format=json&limit=200&since=0",
        &[auth, ("OCS-APIRequest".to_string(), "true".to_string())],
        b"",
    )
    .await;
    assert_eq!(status, 200);
    let v: serde_json::Value = serde_json::from_slice(&body).expect("activity JSON");
    assert_eq!(v["ocs"]["data"], serde_json::json!([]));
    server._handle.abort();
}

/// NextcloudKit's media-search template emits
/// `<d:prop><d:getlastmodified></d:prop>` — the inner element is
/// never closed. The parser must still attribute the following
/// `<d:literal>` to the comparison, or date-bounded paging drops
/// the bounds and returns the same first page forever.
#[actix_web::test]
async fn search_media_malformed_unclosed_date_prop() {
    let data_dir = temp_data_dir("search-malformed");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "malformed").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    // old.jpg: mtime 2020; new.jpg: mtime 2024.
    for (path, mtime) in [
        ("/remote.php/dav/files/malformed/old.jpg", "1577836800"),
        ("/remote.php/dav/files/malformed/new.jpg", "1704067200"),
    ] {
        let mut headers = auth_slice.to_vec();
        headers.push(("X-OC-Mtime".to_string(), mtime.to_string()));
        let (status, _) = http(server.addr, "PUT", path, &headers, b"bytes").await;
        assert_eq!(status, 201, "PUT {path}");
    }
    // Byte-exact client shape: unclosed inner prop element in lt/gt.
    let body = format!(
        "<?xml version=\"1.0\"?>\n<d:searchrequest xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\" xmlns:nc=\"http://nextcloud.org/ns\">\n<d:basicsearch>\n<d:select><d:prop><d:getcontenttype/></d:prop></d:select>\n<d:from><d:scope><d:href>/files/{username}</d:href><d:depth>infinity</d:depth></d:scope></d:from>\n<d:where><d:and><d:or><d:like><d:prop><d:getcontenttype/></d:prop><d:literal>image/%</d:literal></d:like></d:or>\n<d:or><d:and><d:lt><d:prop><d:getlastmodified></d:prop><d:literal>2021-01-01T00:00:00+01:00</d:literal></d:lt>\n<d:gt><d:prop><d:getlastmodified></d:prop><d:literal>2019-01-01T00:00:00+01:00</d:literal></d:gt></d:and></d:or></d:and></d:where>\n<d:limit><d:nresults>50</d:nresults></d:limit>\n</d:basicsearch>\n</d:searchrequest>"
    )
    .into_bytes();
    let (status, resp) = http(server.addr, "SEARCH", "/remote.php/dav", &auth_slice, &body).await;
    assert_eq!(status, 207);
    let xml = String::from_utf8_lossy(&resp).into_owned();
    assert!(xml.contains("old.jpg"), "old hit: {xml}");
    assert!(!xml.contains("new.jpg"), "gt/lt bound applied: {xml}");
    server._handle.abort();
}

/// `X-NC-Paginate` paging: page 1 sets `X-NC-Paginate: true` +
/// token, page 2 (offset) returns only the remainder.
#[actix_web::test]
async fn search_paginate_headers_page_through() {
    let data_dir = temp_data_dir("search-paginate");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "pager").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    for name in ["a.jpg", "b.jpg", "c.jpg"] {
        let (status, _) = http(
            server.addr,
            "PUT",
            &format!("/remote.php/dav/files/pager/{name}"),
            &auth_slice,
            b"bytes",
        )
        .await;
        assert_eq!(status, 201);
    }
    let body = format!(
        "<?xml version=\"1.0\"?><d:searchrequest xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\"><d:basicsearch><d:select><d:prop><d:getcontenttype/></d:prop></d:select><d:from><d:scope><d:href>/files/{username}</d:href><d:depth>infinity</d:depth></d:scope></d:from><d:where><d:and><d:or><d:like><d:prop><d:getcontenttype/></d:prop><d:literal>image/%</d:literal></d:like></d:or></d:and></d:where></d:basicsearch></d:searchrequest>"
    )
    .into_bytes();
    let mut headers = auth_slice.to_vec();
    headers.push(("X-NC-Paginate".to_string(), "true".to_string()));
    headers.push(("X-NC-Paginate-Count".to_string(), "2".to_string()));
    headers.push(("X-NC-Paginate-Offset".to_string(), "0".to_string()));
    let (status, head, body_out) =
        http_with_headers(server.addr, "SEARCH", "/remote.php/dav", &headers, &body).await;
    assert_eq!(status, 207);
    let head_lower = head.to_lowercase();
    assert!(
        head_lower.contains("x-nc-paginate: true"),
        "paginate header: {head}"
    );
    assert!(
        head_lower.contains("x-nc-paginate-token: 2"),
        "token: {head}"
    );
    assert_eq!(
        String::from_utf8_lossy(&body_out)
            .matches("<d:response>")
            .count(),
        2,
        "page 1 has 2 rows"
    );
    headers[3].1 = "2".to_string();
    let (status, head, body_out) =
        http_with_headers(server.addr, "SEARCH", "/remote.php/dav", &headers, &body).await;
    assert_eq!(status, 207);
    assert!(
        !head.to_lowercase().contains("x-nc-paginate: true"),
        "last page: {head}"
    );
    assert_eq!(
        String::from_utf8_lossy(&body_out)
            .matches("<d:response>")
            .count(),
        1,
        "page 2 has 1 row"
    );
    server._handle.abort();
}

/// IRL test 2026-12-25: PROPFIND hrefs must percent-encode reserved
/// characters so a name carrying a literal `%` survives the client's
/// decode → re-encode → GET round trip (the bare `e%12.dat` href 404'd
/// on the follow-up GET).
#[actix_web::test]
async fn propfind_href_percent_encoding() {
    let data_dir = temp_data_dir("href-encoding");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    // PUT two awkward names: a literal `%` and a space.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/e%2512.dat",
        &auth_slice,
        b"x",
    )
    .await;
    assert_eq!(status, 201, "PUT e%2512.dat");
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/two%20words.txt",
        &auth_slice,
        b"y",
    )
    .await;
    assert_eq!(status, 201, "PUT two words");

    // PROPFIND the parent: the hrefs must be fully encoded.
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        "/remote.php/dav/files/walter",
        &[("Depth", "1"), (auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND");
    let xml = String::from_utf8_lossy(&body);
    assert!(
        xml.contains("e%2512.dat"),
        "literal % stays double-encoded in the href: {xml}"
    );
    assert!(
        xml.contains("two%20words.txt"),
        "space encoded in the href: {xml}"
    );

    // The encoded hrefs resolve on GET.
    let (status, body) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/walter/e%2512.dat",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "GET encoded href");
    assert_eq!(body, b"x");
    let (status, _) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/walter/two%20words.txt",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "GET space href");

    server._handle.abort();
}

/// IRL test 2026-12-25: the unknown-app OCS catch-all answers probes of
/// ANY method with the OCS 404 envelope — the iOS client's POST to
/// `apps/dav/api/v1/direct` previously got actix's bare 405.
#[actix_web::test]
async fn ocs_unknown_app_envelope_for_all_methods() {
    let data_dir = temp_data_dir("ocs-envelope");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "ocsprobe").await;
    let auth = basic(&username, &password);

    for method in ["POST", "PUT", "DELETE"] {
        let (status, body) = http(
            server.addr,
            method,
            "/ocs/v2.php/apps/unknownprobe/api/v1/thing",
            &[(auth.0.as_str(), auth.1.as_str())],
            b"{}",
        )
        .await;
        assert_eq!(status, 404, "{method} → OCS envelope 404");
        let text = String::from_utf8_lossy(&body);
        assert!(
            text.contains("404"),
            "{method} body carries the OCS status: {text}"
        );
    }

    server._handle.abort();
}

/// The iOS share sheet probes `/remote.php/dav/avatars/{user}/{size}`
/// and `{size}.png`; both shapes render the avatar.
#[actix_web::test]
async fn avatar_dav_alias() {
    let data_dir = temp_data_dir("avatar-dav");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    // The avatar renders from the username even when display_name is NULL.
    let (status, body) = http(
        server.addr,
        "GET",
        "/remote.php/dav/avatars/walter/128.png",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "dav avatar shape with .png");
    assert_eq!(&body[..4], b"\x89PNG", "PNG payload");

    let (status, body) = http(
        server.addr,
        "GET",
        "/remote.php/dav/avatars/walter/64",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "dav avatar shape without extension");
    assert_eq!(&body[..4], b"\x89PNG", "PNG payload");

    server._handle.abort();
}

/// 0.1.0-10: `core/preview` renders SVG (resvg) and video (system
/// ffmpeg) — previously .svg answered 400 and .mov 404, so the iOS
/// media grid showed placeholders. The video half is skipped when
/// ffmpeg is absent from the test host.
#[actix_web::test]
async fn svg_and_video_previews() {
    let data_dir = temp_data_dir("svg-video-preview");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    // SVG → rasterized JPEG.
    let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"50\"><rect width=\"100\" height=\"50\" fill=\"#3366cc\"/></svg>";
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/logo.svg",
        &auth_slice,
        svg,
    )
    .await;
    assert_eq!(status, 201, "PUT svg");
    let svg_id: i64 = sqlx::query_scalar::<_, i64>(
        "SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?",
    )
    .bind(user_id.clone())
    .bind("logo.svg")
    .fetch_one(&pool)
    .await
    .expect("svg file_id");
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/index.php/core/preview?fileId={svg_id}&x=64"),
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(
        status,
        200,
        "svg preview body: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(&body[..2], &[0xFF, 0xD8], "JPEG magic");

    // SVGZ (IF-8): gzipped SVG → gunzip → the same resvg path. The
    // server derives the format from the stored name (.svgz), not the
    // upload content type.
    let mut svgz = Vec::new();
    {
        use std::io::Write;
        let mut enc = flate2::write::GzEncoder::new(&mut svgz, flate2::Compression::default());
        enc.write_all(svg).unwrap();
        enc.finish().unwrap();
    }
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/logo.svgz",
        &auth_slice,
        &svgz,
    )
    .await;
    assert_eq!(status, 201, "PUT svgz");
    let svgz_id: i64 = sqlx::query_scalar::<_, i64>(
        "SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?",
    )
    .bind(user_id.clone())
    .bind("logo.svgz")
    .fetch_one(&pool)
    .await
    .expect("svgz file_id");
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/index.php/core/preview?fileId={svgz_id}&x=64"),
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(
        status,
        200,
        "svgz preview body: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(&body[..2], &[0xFF, 0xD8], "JPEG magic");

    // Video → one frame via ffmpeg (skip the half when absent).
    let has_ffmpeg = std::process::Command::new("ffmpeg")
        .args(["-version"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !has_ffmpeg {
        eprintln!("ffmpeg absent — video preview half untested");
        server._handle.abort();
        return;
    }
    let clip = data_dir.path().join("clip.mp4");
    let gen_out = std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=2:size=320x240:rate=10",
            "-y",
        ])
        .arg(&clip)
        .output()
        .expect("spawn ffmpeg");
    assert!(gen_out.status.success(), "clip generation: {gen_out:?}");
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/clip.mp4",
        &auth_slice,
        &std::fs::read(&clip).expect("clip bytes"),
    )
    .await;
    assert_eq!(status, 201, "PUT mp4");
    let vid_id: i64 = sqlx::query_scalar::<_, i64>(
        "SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?",
    )
    .bind(user_id.clone())
    .bind("clip.mp4")
    .fetch_one(&pool)
    .await
    .expect("clip file_id");
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/index.php/core/preview?fileId={vid_id}&x=64"),
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(
        status,
        200,
        "video preview body: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(&body[..2], &[0xFF, 0xD8], "JPEG magic");

    server._handle.abort();
}

/// Every surface that emits `<oc:id>` must emit the canonical
/// `{file_id:08}{instance_id}` shape — `00234663ocb1smt20ext3`. The iOS
/// client stores `<oc:id>` and recovers the file id with
/// `NCUtility.splitOcId` (split on `"oc"`, exactly two parts required);
/// the album photo tap guard (`PhotosGridView.swift`) fails silently
/// otherwise — the 2026-12-27 "try again later" banner. The desktop client
/// maps the same property to `RemoteInfo.fileId` (`discoveryphase.cpp`).
#[actix_web::test]
async fn ocid_is_canonical_fileid_plus_instance_id_on_every_surface() {
    // `spawn_server_with` pins this value on the test config.
    let instance_id = "ocb1smt20ext3";
    let data_dir = temp_data_dir("ocid");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "ocidman").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    // V5 shape: a photo in a nested year/month directory, copied into an
    // album — the three ways the client can learn about the same file.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/ocidman/Photos/2026/12/IMG_5686.DNG",
        &auth_slice,
        b"raw",
    )
    .await;
    assert_eq!(status, 201, "PUT photo");
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/photos/ocidman/albums/Animals/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 201, "MKCOL album");
    let mut copy_headers: Vec<(String, String)> = vec![(
        "Destination".to_string(),
        format!(
            "http://{}/remote.php/dav/photos/ocidman/albums/Animals/IMG_5686.DNG",
            server.addr
        ),
    )];
    copy_headers.extend(auth_slice.iter().cloned());
    let (status, _, body) = http_with_headers(
        server.addr,
        "COPY",
        "/remote.php/dav/files/ocidman/Photos/2026/12/IMG_5686.DNG",
        &copy_headers,
        &[],
    )
    .await;
    assert_eq!(
        status,
        201,
        "COPY into album: {}",
        String::from_utf8_lossy(&body)
    );

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let file_id: i64 =
        sqlx::query_scalar("SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?")
            .bind(&user_id)
            .bind("Photos/2026/12/IMG_5686.DNG")
            .fetch_one(&pool)
            .await
            .expect("photo indexed");
    let canonical = format!("{file_id:08}{instance_id}");

    // 1. Album member PROPFIND — the iOS `fetchAlbumPhotos` path.
    let (status, xml) = propfind_body(
        &server,
        &auth_slice,
        "/remote.php/dav/photos/ocidman/albums/Animals/",
    )
    .await;
    assert_eq!(status, 207, "album PROPFIND");
    assert!(
        xml.contains(&format!("<oc:id>{canonical}</oc:id>")),
        "album member carries canonical oc:id: {xml}"
    );

    // 2. Tree PROPFIND — desktop discovery and the iOS library.
    let (status, xml) = propfind_body(
        &server,
        &auth_slice,
        "/remote.php/dav/files/ocidman/Photos/2026/12",
    )
    .await;
    assert_eq!(status, 207, "tree PROPFIND");
    assert!(
        xml.contains(&format!("<oc:id>{canonical}</oc:id>")),
        "tree entry carries canonical oc:id: {xml}"
    );

    // 3. SEARCH — the iOS search UI.
    let search_body = format!(
        "<?xml version=\"1.0\"?><d:searchrequest xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\"><d:basicsearch><d:select><d:prop><d:getcontenttype/></d:prop></d:select><d:from><d:scope><d:href>/files/{username}</d:href><d:depth>infinity</d:depth></d:scope></d:from><d:where><d:like><d:prop><d:displayname/></d:prop><d:literal>%IMG_5686%</d:literal></d:like></d:where></d:basicsearch></d:searchrequest>"
    );
    let (status, _, body) = http_with_headers(
        server.addr,
        "SEARCH",
        "/remote.php/dav",
        &auth_slice,
        search_body.as_bytes(),
    )
    .await;
    assert_eq!(status, 207, "SEARCH");
    let xml = String::from_utf8_lossy(&body);
    assert!(
        xml.contains(&format!("<oc:id>{canonical}</oc:id>")),
        "search hit carries canonical oc:id: {xml}"
    );

    // 4. The iOS `splitOcId` contract itself (NCUtility.swift): splitting on
    // "oc" yields exactly two parts, and the prefix parses as the file id.
    let parts: Vec<&str> = canonical.split("oc").collect();
    assert_eq!(parts.len(), 2, "splitOcId yields two parts: {canonical}");
    assert_eq!(
        parts[0].parse::<i64>().ok(),
        Some(file_id),
        "prefix parses as the file id"
    );

    server._handle.abort();
}

/// PROPFIND helper for the Round-5 album tests (the existing album tests
/// carry a local `propfind` closure; these share one): Depth 0, raw body
/// for XML substring assertions.
async fn propfind_body(
    server: &TestServer,
    auth_slice: &[(String, String)],
    path: &str,
) -> (u16, String) {
    let mut headers: Vec<(String, String)> = vec![(
        "Depth".to_string(),
        "1".to_string(), // member listing needs Depth != 0
    )];
    headers.extend(auth_slice.iter().cloned());
    let (status, _, body) = http_with_headers(server.addr, "PROPFIND", path, &headers, &[]).await;
    (status, String::from_utf8_lossy(&body).into_owned())
}

/// V5: the album member PROPFIND carries the same per-file property set
/// the main tree emits — `oc:permissions`, `d:getetag` (quoted, identical
/// to the tree's value for the same file), `d:getcontenttype`, `oc:size`,
/// `oc:favorite`, `oc:owner-id`, `d:resourcetype`. NextcloudKit parses
/// `oc:permissions` into `file.permissions` and strips etag quotes
/// (FROM_GOOGLE.md 2026-12-27; the member propstat used to carry only
/// displayname/getlastmodified/getcontentlength/fileid/id/has-preview).
#[actix_web::test]
async fn album_member_propfind_carries_full_file_properties() {
    let data_dir = temp_data_dir("album-member-props");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    // A photo in the library, copied into an album.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/pic.jpg",
        &auth_slice,
        b"jpeg",
    )
    .await;
    assert_eq!(status, 201, "PUT pic.jpg");
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 201, "MKCOL album");
    let mut copy_headers: Vec<(String, String)> = vec![(
        "Destination".to_string(),
        format!(
            "http://{}/remote.php/dav/photos/walter/albums/Doggies/pic.jpg",
            server.addr
        ),
    )];
    copy_headers.extend(auth_slice.iter().cloned());
    let (status, _, body) = http_with_headers(
        server.addr,
        "COPY",
        "/remote.php/dav/files/walter/pic.jpg",
        &copy_headers,
        &[],
    )
    .await;
    assert_eq!(
        status,
        201,
        "COPY into album: {}",
        String::from_utf8_lossy(&body)
    );

    // The member listing must carry the full file property set.
    let (status, xml) = propfind_body(
        &server,
        &auth_slice,
        "/remote.php/dav/photos/walter/albums/Doggies/",
    )
    .await;
    assert_eq!(status, 207, "album PROPFIND");
    assert!(
        xml.contains("<oc:permissions>RGDNVW</oc:permissions>"),
        "member permissions: {xml}"
    );
    assert!(
        xml.contains("<d:getcontenttype>image/jpeg</d:getcontenttype>"),
        "member content type: {xml}"
    );
    assert!(
        xml.contains("<oc:size>4</oc:size>"),
        "member oc:size: {xml}"
    );
    assert!(
        xml.contains("<oc:favorite>0</oc:favorite>"),
        "member favorite: {xml}"
    );
    assert!(
        xml.contains("<oc:owner-id>walter</oc:owner-id>"),
        "member owner: {xml}"
    );
    assert!(
        xml.contains("<d:resourcetype/>"),
        "member resourcetype: {xml}"
    );

    // The member etag must be quoted and identical to the main tree's
    // value for the same file (same index row, same wire contract).
    let (_, tree_xml) = propfind_body(&server, &auth_slice, "/remote.php/dav/files/walter/").await;
    let pos = tree_xml.find("pic.jpg").expect("pic.jpg in tree listing");
    let etag_start = tree_xml[pos..]
        .find("<d:getetag>\"")
        .map(|i| i + pos)
        .expect("tree etag");
    let etag_end = tree_xml[etag_start..]
        .find("</d:getetag>")
        .map(|i| i + etag_start)
        .expect("tree etag end");
    let tree_etag = &tree_xml[etag_start..etag_end];
    assert!(
        xml.contains(tree_etag),
        "member carries the tree's quoted etag: {tree_etag} not in {xml}"
    );

    server._handle.abort();
}

/// Round 5 (F-2d): the iOS client adds photos to an album with
/// `COPY <files-tree source>` + `Destination: <photos album path>`
/// (live dogfood 2026-12-26: all 13 such COPYs answered 404 — the
/// photos destination resolved against the files root, whose `photos/…`
/// parent does not exist). Albums are pure metadata, so the wire format
/// maps to a membership insert; the bytes stay in the files tree.
/// Idempotent via UNIQUE(album_id, file_id).
#[actix_web::test]
async fn photos_album_copy_adds_membership() {
    let data_dir = temp_data_dir("albums-copy-member");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/pic.jpg",
        &auth_slice,
        b"jpeg",
    )
    .await;
    assert_eq!(status, 201, "PUT pic.jpg");
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/sub/dir.jpg",
        &auth_slice,
        b"jpeg",
    )
    .await;
    assert_eq!(status, 201, "PUT sub/dir.jpg (creates sub/)");
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 201, "MKCOL Doggies");

    let copy_to_album = |dest: String, src: &'static str| {
        let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
        let addr = server.addr;
        async move {
            let mut headers: Vec<(String, String)> = vec![("Destination".to_string(), dest)];
            headers.extend(auth_slice.iter().cloned());
            http_with_headers(addr, "COPY", src, &headers, &[]).await
        }
    };

    // The client's exact wire format: COPY a files-tree photo onto an
    // album destination.
    let (status, _, body) = copy_to_album(
        format!(
            "http://{}/remote.php/dav/photos/walter/albums/Doggies/pic.jpg",
            server.addr
        ),
        "/remote.php/dav/files/walter/pic.jpg",
    )
    .await;
    assert_eq!(
        status,
        201,
        "COPY into album: {}",
        String::from_utf8_lossy(&body)
    );

    // The member shows up in the album listing with the files-tree href.
    let (status, body) = propfind_body(
        &server,
        &auth_slice,
        "/remote.php/dav/photos/walter/albums/Doggies/",
    )
    .await;
    assert_eq!(status, 207);
    assert!(body.contains("pic.jpg"), "member listed: {body}");
    assert!(
        body.contains("<nc:nbItems>1</nc:nbItems>"),
        "nbItems counts the member: {body}"
    );

    // Idempotent: re-copying the same file keeps exactly one member and
    // answers 204 (Nextcloud semantics for an already-present member).
    let (status, _, body) = copy_to_album(
        format!(
            "http://{}/remote.php/dav/photos/walter/albums/Doggies/pic.jpg",
            server.addr
        ),
        "/remote.php/dav/files/walter/pic.jpg",
    )
    .await;
    assert_eq!(status, 204, "re-COPY: {}", String::from_utf8_lossy(&body));
    let (status, body) = propfind_body(
        &server,
        &auth_slice,
        "/remote.php/dav/photos/walter/albums/Doggies/",
    )
    .await;
    assert_eq!(status, 207);
    assert!(
        body.contains("<nc:nbItems>1</nc:nbItems>"),
        "still one member: {body}"
    );

    // A directory destination is rejected (albums hold files only).
    let (status, _, body) = copy_to_album(
        format!(
            "http://{}/remote.php/dav/photos/walter/albums/Doggies/sub",
            server.addr
        ),
        "/remote.php/dav/files/walter/sub",
    )
    .await;
    assert_eq!(
        status,
        409,
        "directory COPY into album: {}",
        String::from_utf8_lossy(&body)
    );

    // An unknown album is a 404.
    let (status, _, body) = copy_to_album(
        format!(
            "http://{}/remote.php/dav/photos/walter/albums/None/pic.jpg",
            server.addr
        ),
        "/remote.php/dav/files/walter/pic.jpg",
    )
    .await;
    assert_eq!(
        status,
        404,
        "unknown album: {}",
        String::from_utf8_lossy(&body)
    );

    // MOVE into an album is the same membership add — and the source
    // file stays in the files tree (albums are views, not copies).
    let (status, _, body) = {
        let mut headers: Vec<(String, String)> = vec![(
            "Destination".to_string(),
            format!(
                "http://{}/remote.php/dav/photos/walter/albums/Doggies/dir.jpg",
                server.addr
            ),
        )];
        headers.extend(auth_slice.iter().cloned());
        http_with_headers(
            server.addr,
            "MOVE",
            "/remote.php/dav/files/walter/sub/dir.jpg",
            &headers,
            &[],
        )
        .await
    };
    assert_eq!(
        status,
        201,
        "MOVE into album: {}",
        String::from_utf8_lossy(&body)
    );
    let (status, _) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/walter/sub/dir.jpg",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(
        status, 200,
        "MOVE-into-album leaves the file in the files tree"
    );
    let (status, body) = propfind_body(
        &server,
        &auth_slice,
        "/remote.php/dav/photos/walter/albums/Doggies/",
    )
    .await;
    assert_eq!(status, 207);
    assert!(body.contains("dir.jpg"), "moved file is a member: {body}");
    assert!(
        body.contains("<nc:nbItems>2</nc:nbItems>"),
        "two members: {body}"
    );

    server._handle.abort();
}

/// Round 5 (F-2d): the iOS client renames an album with MOVE on the
/// album collection (live dogfood: "Doggies" → "Puppies!" answered 405
/// and the rename never persisted). Members reference album_id, so they
/// survive a rename untouched.
#[actix_web::test]
async fn photos_album_move_renames() {
    let data_dir = temp_data_dir("albums-move-rename");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/seed.jpg",
        &auth_slice,
        b"jpeg",
    )
    .await;
    assert_eq!(status, 201, "PUT seed.jpg");
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 201, "MKCOL Doggies");

    // A member via direct SQL — the COPY wire format is covered by
    // photos_album_copy_adds_membership.
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    sqlx::query(
        "INSERT INTO photos_album_members (album_id, file_id, added_at) \
         SELECT a.id, f.file_id, ? FROM photos_albums a \
         JOIN files_metadata f ON f.user_id = a.user_id \
         WHERE a.name = 'Doggies' AND f.rel_path = 'seed.jpg'",
    )
    .bind(auth::users::now_utc())
    .execute(&pool)
    .await
    .expect("insert member");

    let rename = |from: &'static str, to: String| {
        let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
        let addr = server.addr;
        let dest = format!("http://{addr}/remote.php/dav/photos/walter/albums/{to}");
        async move {
            let mut headers: Vec<(String, String)> = vec![("Destination".to_string(), dest)];
            headers.extend(auth_slice.iter().cloned());
            http_with_headers(addr, "MOVE", from, &headers, &[]).await
        }
    };

    // Rename Doggies → Puppies! — the client's MOVE with a Destination.
    let (status, _, body) = rename(
        "/remote.php/dav/photos/walter/albums/Doggies/",
        "Puppies!".to_string(),
    )
    .await;
    assert_eq!(
        status,
        201,
        "MOVE rename: {}",
        String::from_utf8_lossy(&body)
    );

    // The listing shows the new name; the old one is gone.
    let (status, body) = propfind_body(
        &server,
        &auth_slice,
        "/remote.php/dav/photos/walter/albums/",
    )
    .await;
    assert_eq!(status, 207);
    assert!(body.contains(">Puppies!<"), "renamed listing: {body}");
    assert!(!body.contains(">Doggies<"), "old name gone: {body}");

    // Members survived the rename (they reference album_id).
    let (status, body) = propfind_body(
        &server,
        &auth_slice,
        "/remote.php/dav/photos/walter/albums/Puppies!/",
    )
    .await;
    assert_eq!(status, 207);
    assert!(body.contains("seed.jpg"), "member survived: {body}");
    assert!(
        body.contains("<nc:nbItems>1</nc:nbItems>"),
        "nbItems: {body}"
    );

    // Percent-encoded destination names decode on store.
    let (status, _, body) = rename(
        "/remote.php/dav/photos/walter/albums/Puppies!/",
        "New%20Name".to_string(),
    )
    .await;
    assert_eq!(
        status,
        201,
        "percent-encoded rename: {}",
        String::from_utf8_lossy(&body)
    );
    let (status, body) = propfind_body(
        &server,
        &auth_slice,
        "/remote.php/dav/photos/walter/albums/",
    )
    .await;
    assert_eq!(status, 207);
    assert!(body.contains(">New Name<"), "decoded name: {body}");

    // Renaming onto an existing album honours the DAV `Overwrite`
    // header (nextcloud-ios-albums skill): `Overwrite: F` → 412;
    // overwrite (the default) merges the source memberships into the
    // target and answers 204.
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/photos/walter/albums/Selfies/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 201, "MKCOL Selfies");
    let (status, _, body) = {
        let mut headers: Vec<(String, String)> = vec![
            (
                "Destination".to_string(),
                format!(
                    "http://{}/remote.php/dav/photos/walter/albums/Selfies",
                    server.addr
                ),
            ),
            ("Overwrite".to_string(), "F".to_string()),
        ];
        headers.extend(auth_slice.iter().cloned());
        http_with_headers(
            server.addr,
            "MOVE",
            "/remote.php/dav/photos/walter/albums/New%20Name/",
            &headers,
            &[],
        )
        .await
    };
    assert_eq!(
        status,
        412,
        "rename onto existing with Overwrite:F: {}",
        String::from_utf8_lossy(&body)
    );
    // Default (no Overwrite header) merges instead: 204.
    let (status, _, body) = rename(
        "/remote.php/dav/photos/walter/albums/New%20Name/",
        "Selfies".to_string(),
    )
    .await;
    assert_eq!(
        status,
        204,
        "merge rename: {}",
        String::from_utf8_lossy(&body)
    );
    // The merged album keeps the target name and the member.
    let (status, body) = propfind_body(
        &server,
        &auth_slice,
        "/remote.php/dav/photos/walter/albums/Selfies/",
    )
    .await;
    assert_eq!(status, 207);
    assert!(body.contains("seed.jpg"), "merged member: {body}");
    assert!(
        body.contains("<nc:nbItems>1</nc:nbItems>"),
        "merged nbItems: {body}"
    );
    let (status, body) = propfind_body(
        &server,
        &auth_slice,
        "/remote.php/dav/photos/walter/albums/",
    )
    .await;
    assert_eq!(status, 207);
    assert!(
        !body.contains(">New Name<"),
        "source album gone after merge: {body}"
    );

    // Renaming a non-existent album is a 404.
    let (status, _, body) = rename(
        "/remote.php/dav/photos/walter/albums/Nonexistent/",
        "Whatever".to_string(),
    )
    .await;
    assert_eq!(
        status,
        404,
        "rename non-existent: {}",
        String::from_utf8_lossy(&body)
    );

    // A destination outside the albums tree is a 400 (uses an album that
    // still exists — the merge above consumed `New Name`).
    let (status, _, body) = {
        let mut headers: Vec<(String, String)> = vec![(
            "Destination".to_string(),
            format!(
                "http://{}/remote.php/dav/files/walter/elsewhere",
                server.addr
            ),
        )];
        headers.extend(auth_slice.iter().cloned());
        http_with_headers(
            server.addr,
            "MOVE",
            "/remote.php/dav/photos/walter/albums/Selfies/",
            &headers,
            &[],
        )
        .await
    };
    assert_eq!(
        status,
        400,
        "destination outside albums tree: {}",
        String::from_utf8_lossy(&body)
    );

    server._handle.abort();
}

/// Round 5 (F-2d): clips shorter than the frame-seek point (10% of
/// duration, clamped to >= 0.5 s; 1.0 s when duration is unknown) made
/// ffmpeg emit nothing → 404 (live dogfood: a 0.3 s .mov and a 1 s .MPG
/// answered `no video frame extracted`). The preview now retries from
/// frame 0 when the seek yields no frame.
#[actix_web::test]
async fn short_video_preview_falls_back_to_frame_zero() {
    let data_dir = temp_data_dir("short-video-preview");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let has_ffmpeg = tokio::process::Command::new("sh")
        .arg("-c")
        .arg("command -v ffmpeg")
        .output()
        .await
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !has_ffmpeg {
        eprintln!("ffmpeg not available - skipping");
        return;
    }

    // A 0.3 s clip: the 0.5 s minimum seek lands past the last frame.
    let clip = data_dir.path().join("short.mp4");
    let out = tokio::process::Command::new("sh")
        .arg("-c")
        .arg(format!(
            "ffmpeg -hide_banner -loglevel error -f lavfi -i testsrc=duration=0.3:size=320x240:rate=10 -y '{}'",
            clip.display()
        ))
        .output()
        .await
        .expect("spawn ffmpeg");
    assert!(
        out.status.success(),
        "ffmpeg fixture: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let bytes = std::fs::read(&clip).expect("read clip");

    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/short.mp4",
        &auth_slice,
        &bytes,
    )
    .await;
    assert_eq!(status, 201);

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let file_id: i64 =
        sqlx::query_scalar("SELECT file_id FROM files_metadata WHERE rel_path = 'short.mp4'")
            .fetch_one(&pool)
            .await
            .expect("file_id");
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/index.php/core/preview?fileId={file_id}&x=256"),
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(
        status,
        200,
        "short video preview: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(&body[..2], &[0xFF, 0xD8], "JPEG magic");

    server._handle.abort();
}

/// Round 5 (nextcloud-ios-albums skill): removing a file from an album
/// DELETEs the member URL under the photos tree; the membership row goes,
/// the bytes stay in the files tree, and the album answers 204. A second
/// DELETE (no longer a member) is a 404.
#[actix_web::test]
async fn photos_album_member_delete_removes_membership() {
    let data_dir = temp_data_dir("albums-member-delete");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/pic.jpg",
        &auth_slice,
        b"jpeg",
    )
    .await;
    assert_eq!(status, 201, "PUT pic.jpg");
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 201, "MKCOL Doggies");

    // Add the member via the client's COPY wire format.
    let (status, _, _) = {
        let mut headers: Vec<(String, String)> = vec![(
            "Destination".to_string(),
            format!(
                "http://{}/remote.php/dav/photos/walter/albums/Doggies/pic.jpg",
                server.addr
            ),
        )];
        headers.extend(auth_slice.iter().cloned());
        http_with_headers(
            server.addr,
            "COPY",
            "/remote.php/dav/files/walter/pic.jpg",
            &headers,
            &[],
        )
        .await
    };
    assert_eq!(status, 201, "COPY into album");

    // Remove the member: DELETE the photos-tree member URL -> 204.
    let (status, body) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/photos/walter/albums/Doggies/pic.jpg",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(
        status,
        204,
        "member DELETE: {}",
        String::from_utf8_lossy(&body)
    );

    // The bytes stay in the files tree (albums are views).
    let (status, _) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/walter/pic.jpg",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "file survives the member removal");

    // The album is empty again.
    let (status, body) = propfind_body(
        &server,
        &auth_slice,
        "/remote.php/dav/photos/walter/albums/Doggies/",
    )
    .await;
    assert_eq!(status, 207);
    assert!(
        body.contains("<nc:nbItems>0</nc:nbItems>"),
        "nbItems back to 0: {body}"
    );

    // Removing again is a 404 (no membership row left to delete).
    let (status, body) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/photos/walter/albums/Doggies/pic.jpg",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(
        status,
        404,
        "second member DELETE: {}",
        String::from_utf8_lossy(&body)
    );

    server._handle.abort();
}

/// V5 on-device (2026-12-27): the iOS client removes album members through
/// the flat album view, so it DELETEs the member's FILE NAME
/// (`.../albums/V5 Test Rename/IMG_5686.DNG`) while the indexed rel_path
/// carries directories (`Photos/2026-12/IMG_5686.DNG`). The rel_path-only
/// lookup 404'd and the membership row survived — the photo reappeared on
/// the next album sync.
#[actix_web::test]
async fn photos_album_member_delete_by_basename_nested() {
    let data_dir = temp_data_dir("albums-member-basename");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    // A member nested below the files root — the real client's shape.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/Photos/2026/12/IMG_5686.DNG",
        &auth_slice,
        b"dng-bytes",
    )
    .await;
    assert_eq!(status, 201, "PUT nested file");
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice,
        &[],
    )
    .await;
    assert_eq!(status, 201, "MKCOL Doggies");

    // Add the member via COPY (the client's wire format).
    let (status, _, _) = {
        let mut headers: Vec<(String, String)> = vec![(
            "Destination".to_string(),
            format!(
                "http://{}/remote.php/dav/photos/walter/albums/Doggies/IMG_5686.DNG",
                server.addr
            ),
        )];
        headers.extend(auth_slice.iter().cloned());
        http_with_headers(
            server.addr,
            "COPY",
            "/remote.php/dav/files/walter/Photos/2026/12/IMG_5686.DNG",
            &headers,
            &[],
        )
        .await
    };
    assert_eq!(status, 201, "COPY into album");

    // Remove by BASE NAME — exactly what the iOS client sends.
    let (status, body) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/photos/walter/albums/Doggies/IMG_5686.DNG",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(
        status,
        204,
        "basename member DELETE: {}",
        String::from_utf8_lossy(&body)
    );

    // The bytes stay in the files tree (albums are views).
    let (status, _) = http(
        server.addr,
        "GET",
        "/remote.php/dav/files/walter/Photos/2026/12/IMG_5686.DNG",
        &auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "file survives the member removal");

    // The album is empty again.
    let (status, body) = propfind_body(
        &server,
        &auth_slice,
        "/remote.php/dav/photos/walter/albums/Doggies/",
    )
    .await;
    assert_eq!(status, 207);
    assert!(
        body.contains("<nc:nbItems>0</nc:nbItems>"),
        "nbItems back to 0: {body}"
    );

    server._handle.abort();
}

/// Round 5 (nextcloud-ios-albums skill): NextcloudKit probes
/// `POST /ocs/v2.php/apps/dav/api/v1/direct` with a form-encoded
/// `fileId=<id>` before downloading media; the endpoint answers an OCS v2
/// envelope whose `data.url` is the authenticated WebDAV files URL.
#[actix_web::test]
async fn direct_endpoint_returns_webdav_url() {
    let data_dir = temp_data_dir("ocs-direct");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);

    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/pic.jpg",
        &[(auth.0.clone(), auth.1.clone())],
        b"jpeg",
    )
    .await;
    assert_eq!(status, 201, "PUT pic.jpg");

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let file_id: i64 =
        sqlx::query_scalar("SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?")
            .bind(&user_id)
            .bind("pic.jpg")
            .fetch_one(&pool)
            .await
            .expect("file_id");

    let post_direct = |body: &str| {
        let addr = server.addr;
        let body = body.to_string();
        let auth = basic(&username, &password);
        let headers = vec![
            ("OCS-APIRequest".to_string(), "true".to_string()),
            // NCK's getStandardHeaders sends this; it drives the OCS
            // renderer's JSON negotiation.
            ("Accept".to_string(), "application/json".to_string()),
            (
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ),
            (auth.0, auth.1),
        ];
        async move {
            http_with_headers(
                addr,
                "POST",
                "/ocs/v2.php/apps/dav/api/v1/direct",
                &headers,
                body.as_bytes(),
            )
            .await
        }
    };

    // The client's exact request shape -> 200 with the WebDAV URL.
    let (status, _, body) = post_direct(&format!("fileId={file_id}&format=json")).await;
    assert_eq!(
        status,
        200,
        "direct probe: {}",
        String::from_utf8_lossy(&body)
    );
    let json: serde_json::Value =
        serde_json::from_slice(&body).unwrap_or_else(|e| panic!("json body: {e}: {body:?}"));
    assert_eq!(json["ocs"]["meta"]["statuscode"], 200);
    let url = json["ocs"]["data"]["url"].as_str().expect("data.url");
    assert!(
        url.starts_with("http://jcloud.test/remote.php/dav/files/walter/pic.jpg"),
        "data.url is the WebDAV files URL: {url}"
    );
    assert!(
        url.contains("nc-token="),
        "data.url carries the signed playback token: {url}"
    );

    // An unknown fileId -> OCS 404; a missing fileId -> OCS 400.
    let (status, _, body) = post_direct("fileId=999999&format=json").await;
    assert_eq!(
        status,
        404,
        "unknown fileId: {}",
        String::from_utf8_lossy(&body)
    );
    let (status, _, body) = post_direct("format=json").await;
    assert_eq!(
        status,
        400,
        "missing fileId: {}",
        String::from_utf8_lossy(&body)
    );

    server._handle.abort();
}

/// V5 on-device (2026-12-27): the iOS video player (VLC) fetches the
/// `direct` endpoint's URL with NO Authorization header, so the bare
/// WebDAV URL 401'd five times per clip ("videos do not play"). The
/// endpoint now appends a signed, file-bound `nc-token` that the
/// files-tree dispatch accepts in place of Basic auth.
#[actix_web::test]
async fn direct_url_token_plays_without_auth_headers() {
    let data_dir = temp_data_dir("ocs-direct-token");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);

    let clip = b"quicktime-bytes".to_vec();
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/clip.mov",
        &[(auth.0.clone(), auth.1.clone())],
        &clip,
    )
    .await;
    assert_eq!(status, 201, "PUT clip.mov");

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let file_id: i64 =
        sqlx::query_scalar("SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?")
            .bind(&user_id)
            .bind("clip.mov")
            .fetch_one(&pool)
            .await
            .expect("file_id");

    let (status, _, body) = http_with_headers(
        server.addr,
        "POST",
        "/ocs/v2.php/apps/dav/api/v1/direct",
        &[
            ("OCS-APIRequest".to_string(), "true".to_string()),
            // NCK sends this; it drives the OCS renderer's JSON negotiation.
            ("Accept".to_string(), "application/json".to_string()),
            (
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ),
            (auth.0.clone(), auth.1.clone()),
        ],
        format!("fileId={file_id}&format=json").as_bytes(),
    )
    .await;
    assert_eq!(status, 200, "direct probe");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    let url = json["ocs"]["data"]["url"].as_str().expect("data.url");
    let token = url
        .split_once("nc-token=")
        .map(|(_, t)| t.split('&').next().unwrap_or(t).to_string())
        .unwrap_or_else(|| panic!("direct url carries nc-token: {url}"));

    // VLC's fetch: the exact path+query, NO Authorization header.
    let path_with_query = &url[url.find("/remote.php").expect("path in url")..];
    let (status, body) = http(
        server.addr,
        "GET",
        path_with_query,
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "tokenized GET: {body:?}");
    assert_eq!(body, clip, "tokenized GET returns the clip bytes");

    // Range works too (VLC seeks with Range requests).
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        path_with_query,
        &[("Range".to_string(), "bytes=9-12".to_string())],
        b"",
    )
    .await;
    assert_eq!(status, 206, "tokenized range GET");
    assert_eq!(&body, &clip[9..13], "range body");

    // Tampered token -> 401, the exact failure the player hit.
    let mut sig: Vec<u8> = token.as_bytes().to_vec();
    let last = sig.last_mut().unwrap();
    *last = if *last == b'a' { b'b' } else { b'a' };
    let tampered = format!(
        "{}nc-token={}",
        &path_with_query[..path_with_query.find("nc-token=").unwrap()],
        String::from_utf8_lossy(&sig)
    );
    let (status, _) = http(server.addr, "GET", &tampered, &[] as &[(&str, &str)], b"").await;
    assert_eq!(status, 401, "tampered token is rejected");

    // The token is bound to its file: replaying it on another path 403s.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/other.mov",
        &[(auth.0.clone(), auth.1.clone())],
        b"x",
    )
    .await;
    assert_eq!(status, 201, "PUT other.mov");
    let (status, _) = http(
        server.addr,
        "GET",
        &format!("/remote.php/dav/files/walter/other.mov?nc-token={token}"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 403, "token bound to its file");

    server._handle.abort();
}

/// C-4: two concurrent PUTs that jointly exceed a small quota — the atomic
/// reserve lets exactly one through and `used_bytes` never overshoots, even
/// though both requests started from the same stale in-memory snapshot.
#[actix_web::test]
async fn concurrent_puts_cannot_overshoot_quota() {
    let data_dir = temp_data_dir("quota-race");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "racer").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    // 100 KB quota; two 64 KiB uploads jointly exceed it.
    sqlx::query("UPDATE users SET quota_bytes = 100000 WHERE id = ?")
        .bind(&user_id)
        .execute(&pool)
        .await
        .expect("set quota");

    let body = vec![b'x'; 65536];
    let (a, b) = tokio::join!(
        http(
            server.addr,
            "PUT",
            "/remote.php/dav/files/racer/a.bin",
            &auth_slice,
            &body
        ),
        http(
            server.addr,
            "PUT",
            "/remote.php/dav/files/racer/b.bin",
            &auth_slice,
            &body
        ),
    );
    let mut statuses = [a.0, b.0];
    statuses.sort_unstable();
    assert_eq!(
        statuses,
        [201, 507],
        "exactly one concurrent PUT fits the quota: {statuses:?}"
    );
    assert_eq!(
        used_bytes(&pool, &user_id).await,
        65536,
        "used_bytes stays clamped — no joint overshoot"
    );

    server._handle.abort();
}

/// C-4: an upload interrupted mid-body must not leak the reserved quota —
/// the unused reservation is rolled back and only the bytes that actually
/// landed stay counted.
#[actix_web::test]
async fn aborted_upload_releases_reserved_quota() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let data_dir = temp_data_dir("quota-abort");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "aborter").await;
    let auth = basic(&username, &password);
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    sqlx::query("UPDATE users SET quota_bytes = 1000000 WHERE id = ?")
        .bind(&user_id)
        .execute(&pool)
        .await
        .expect("set quota");

    // Declare 500 bytes, send only 200, then hang up mid-body.
    let mut stream = tokio::net::TcpStream::connect(server.addr)
        .await
        .expect("connect");
    let head = format!(
        "PUT /remote.php/dav/files/aborter/half.bin HTTP/1.1\r\n\
         Host: localhost\r\nAuthorization: {}\r\n\
         Content-Length: 500\r\n\
         Connection: close\r\n\r\n",
        auth.1
    );
    stream.write_all(head.as_bytes()).await.expect("write head");
    stream.write_all(&[b'y'; 200]).await.expect("write body");
    // Let the server read and write the 200-byte chunk before hanging up,
    // so "bytes that landed" is unambiguous.
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    // Hang up the write side so the server sees the body end early.
    let (mut reader, writer) = stream.into_split();
    drop(writer);
    // Drain whatever the server sends back; the status is not the contract
    // here (the socket is already half-closed), the quota ledger is.
    let mut sink = Vec::new();
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        reader.read_to_end(&mut sink),
    )
    .await;
    eprintln!(
        "abort-test: response={:?} file={:?}",
        String::from_utf8_lossy(&sink)
            .lines()
            .next()
            .unwrap_or("(none)"),
        std::fs::metadata(data_dir.path().join("users/aborter/files/half.bin"))
            .map(|m| m.len().to_string())
            .unwrap_or_else(|_| "missing".to_string()),
    );

    // The 500-byte reservation must be released down to the 200 bytes that
    // actually landed. Poll briefly: the abort is processed asynchronously
    // after the disconnect.
    let mut used = 0;
    for _ in 0..60 {
        used = used_bytes(&pool, &user_id).await;
        if used == 200 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(
        used, 200,
        "aborted upload releases the unused reservation, keeps the written bytes"
    );

    server._handle.abort();
}

/// P-3/C-2: PROPFIND listings are built from `files_metadata`, not from a
/// per-child stat. A file resized/re-dated on disk after its last index
/// still lists with the indexed values — the index is the listing's source
/// of truth and divergence is repaired by the next re-index. Entries
/// created on disk since the last index (never indexed) still list, via the
/// non-blocking stat fallback.
#[actix_web::test]
async fn propfind_index_is_listing_source_of_truth() {
    let data_dir = temp_data_dir("propfind-index-truth");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);

    // PUT a 5-byte file with a client mtime: the index records 5 bytes,
    // dated Fri, 14 Jul 2017 02:40:00 GMT.
    let mut put_headers: Vec<(String, String)> = vec![auth.clone()];
    put_headers.push(("X-OC-Mtime".to_string(), "1500000000".to_string()));
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/truth.txt",
        &put_headers,
        b"hello",
    )
    .await;
    assert_eq!(status, 201, "PUT truth.txt");

    // Diverge on disk WITHOUT re-indexing: 500 bytes, dated Sep 2001.
    let files_root = data_dir.path().join("users").join("walter").join("files");
    let stale = files_root.join("truth.txt");
    std::fs::write(&stale, vec![b'x'; 500]).expect("rewrite on disk");
    std::fs::OpenOptions::new()
        .write(true)
        .open(&stale)
        .expect("open stale file")
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000))
        .expect("backdate on disk");

    let mut list_headers: Vec<(String, String)> = vec![("Depth".to_string(), "1".to_string())];
    list_headers.push(auth.clone());
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        "/remote.php/dav/files/walter",
        &list_headers,
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND");
    let xml = String::from_utf8_lossy(&body).into_owned();
    assert!(
        xml.contains("<d:getcontentlength>5</d:getcontentlength>"),
        "the indexed size wins over the diverged disk size: {xml}"
    );
    assert!(
        xml.contains("Fri, 14 Jul 2017"),
        "the indexed mtime wins over the diverged disk mtime: {xml}"
    );
    assert!(
        !xml.contains("Sep 2001"),
        "the diverged disk mtime must not leak into the listing: {xml}"
    );

    // An entry created on disk after the last index has no row; it must
    // still list, via the non-blocking stat fallback, with its on-disk
    // values.
    std::fs::write(files_root.join("fresh.txt"), b"fresh!!").expect("create on disk");
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        "/remote.php/dav/files/walter",
        &list_headers,
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND with never-indexed entry");
    let xml = String::from_utf8_lossy(&body).into_owned();
    assert!(
        xml.contains("fresh.txt"),
        "never-indexed entries still list: {xml}"
    );
    assert!(
        xml.contains("<d:getcontentlength>7</d:getcontentlength>"),
        "the stat fallback reports on-disk sizes: {xml}"
    );

    server._handle.abort();
}

/// S-1/C-9: the subtree clauses must not treat `%`/`_` inside folder names
/// as LIKE wildcards. `100%_test` as a LIKE pattern also matches
/// `100X0_test` (% = any run, _ = any single char), so operations on
/// `100%_test` must not touch its sibling: no over-delete of the sibling's
/// index rows (remove_metadata), no quota drift (subtree_used_bytes), and
/// no silent loss of the sibling's public share
/// (snapshot_shares/restore_shares remap).
#[actix_web::test]
async fn like_wildcards_do_not_match_siblings() {
    let data_dir = temp_data_dir("like-siblings");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    // Two sibling folders whose names differ only at LIKE-wildcard
    // positions. `%` is percent-encoded as `%25` in the request path.
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/files/walter/100%25_test",
        &[(auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 201, "MKCOL 100%_test");
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/100%25_test/f.txt",
        &[(auth.0.as_str(), auth.1.as_str())],
        b"0123456789",
    )
    .await;
    assert_eq!(status, 201, "PUT 100%_test/f.txt");
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/files/walter/100X0_test",
        &[(auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 201, "MKCOL 100X0_test");
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/100X0_test/f.txt",
        &[(auth.0.as_str(), auth.1.as_str())],
        b"01234567890123456789",
    )
    .await;
    assert_eq!(status, 201, "PUT 100X0_test/f.txt");

    let used: i64 = sqlx::query_scalar("SELECT used_bytes FROM users WHERE id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("used_bytes");
    assert_eq!(used, 30, "quota counts both subtrees");

    // A public share on the sibling's file (seeded directly, as in the
    // share-preservation test above).
    let sib_id: i64 =
        sqlx::query_scalar("SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?")
            .bind(&user_id)
            .bind("100X0_test/f.txt")
            .fetch_one(&pool)
            .await
            .expect("sibling row id");
    sqlx::query(
        "INSERT INTO public_shares (id, token, user_id, file_id, password_hash, \
         expires_at, download_count, created_at) \
         VALUES (?, ?, ?, ?, NULL, NULL, 0, ?)",
    )
    .bind("like-sib-share")
    .bind("sibshare")
    .bind(&user_id)
    .bind(sib_id)
    .bind(crate::auth::users::now_utc())
    .execute(&pool)
    .await
    .expect("share row");

    // DELETE '100%_test' -> trashbin.
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/files/walter/100%25_test",
        &[(auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 204, "DELETE 100%_test");

    // 1. Quota drift: the trashbin row records the deleted subtree's size.
    //    An unescaped LIKE also sums '100X0_test' (30 instead of 10), so
    //    the retention purge would free too much later.
    let trash_size: i64 = sqlx::query_scalar(
        "SELECT size_bytes FROM trashbin WHERE user_id = ? AND original_path = ?",
    )
    .bind(&user_id)
    .bind("100%_test")
    .fetch_one(&pool)
    .await
    .expect("trashbin row");
    assert_eq!(
        trash_size, 10,
        "quota delta counts only the deleted subtree, not its wildcard twin"
    );

    // 2. Over-delete: the sibling's index rows must survive; the file must
    //    still list (the listing is index-driven after P-3/C-2).
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        "/remote.php/dav/files/walter",
        &[("Depth", "1"), (auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND");
    let xml = String::from_utf8_lossy(&body).into_owned();
    assert!(
        xml.contains("100X0_test"),
        "the sibling survives an operation on its wildcard twin: {xml}"
    );

    // 3. Silent loss: the sibling's public share must survive (its
    //    files_metadata row would cascade-delete with an over-matched
    //    subtree).
    let share_row: Option<(i64, String)> = sqlx::query_as(
        "SELECT ps.file_id, fm.rel_path FROM public_shares ps \
         JOIN files_metadata fm ON fm.file_id = ps.file_id \
         WHERE ps.token = ?",
    )
    .bind("sibshare")
    .fetch_optional(&pool)
    .await
    .expect("share lookup");
    let (_file_id, rel_path) = share_row.expect("the sibling's share survived the DELETE");
    assert_eq!(rel_path, "100X0_test/f.txt", "share stays on the sibling");

    // 4. restore_shares remap: recreate '100%_test' with its own share and
    //    MOVE it. snapshot_shares must capture only the moved subtree, and
    //    restore_shares must re-point the moved share without dropping the
    //    sibling's.
    let (status, _) = http(
        server.addr,
        "MKCOL",
        "/remote.php/dav/files/walter/100%25_test",
        &[(auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 201, "MKCOL 100%_test again");
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/walter/100%25_test/g.txt",
        &[(auth.0.as_str(), auth.1.as_str())],
        b"12345",
    )
    .await;
    assert_eq!(status, 201, "PUT 100%_test/g.txt");
    let own_id: i64 =
        sqlx::query_scalar("SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?")
            .bind(&user_id)
            .bind("100%_test/g.txt")
            .fetch_one(&pool)
            .await
            .expect("own row id");
    sqlx::query(
        "INSERT INTO public_shares (id, token, user_id, file_id, password_hash, \
         expires_at, download_count, created_at) \
         VALUES (?, ?, ?, ?, NULL, NULL, 0, ?)",
    )
    .bind("like-own-share")
    .bind("ownshare")
    .bind(&user_id)
    .bind(own_id)
    .bind(crate::auth::users::now_utc())
    .execute(&pool)
    .await
    .expect("own share row");

    let (status, _) = http(
        server.addr,
        "MOVE",
        "/remote.php/dav/files/walter/100%25_test",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("Destination", "/remote.php/dav/files/walter/moved"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 201, "MOVE 100%_test -> moved");

    let own_row: Option<String> = sqlx::query_scalar(
        "SELECT fm.rel_path FROM public_shares ps \
         JOIN files_metadata fm ON fm.file_id = ps.file_id \
         WHERE ps.token = ?",
    )
    .bind("ownshare")
    .fetch_optional(&pool)
    .await
    .expect("own share lookup");
    assert_eq!(
        own_row.as_deref(),
        Some("moved/g.txt"),
        "the moved subtree's share is re-pointed"
    );
    let sib_row: Option<String> = sqlx::query_scalar(
        "SELECT fm.rel_path FROM public_shares ps \
         JOIN files_metadata fm ON fm.file_id = ps.file_id \
         WHERE ps.token = ?",
    )
    .bind("sibshare")
    .fetch_optional(&pool)
    .await
    .expect("sib share lookup");
    assert_eq!(
        sib_row.as_deref(),
        Some("100X0_test/f.txt"),
        "the sibling's share survived the MOVE (restore_shares remap)"
    );

    server._handle.abort();
}

/// Hardening batch 2, item 12 (symlink-loop guard): a self-referential
/// symlink (`loop -> .`) used to make every re-index walk descend through
/// the link once per path length — `sync_subtree` stat'ed through it, saw a
/// directory, and pushed it again. PATH_MAX eventually stops that with an
/// ENAMETOOLONG, but only after indexing ~800 phantom `loop/...` levels per
/// cycle. The walk now recognises canonicalised-path revisits and stops at
/// the first one, indexing the real entries around the cycle.
#[actix_web::test]
async fn symlink_cycle_reindex_terminates() {
    let data_dir = temp_data_dir("symlink-cycle");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, _password, user_id) = seed_user(&server, "loopuser").await;
    let files_root = data_dir.path().join("users").join(&username).join("files");
    std::fs::write(files_root.join("real.txt"), b"real").expect("real file");
    std::os::unix::fs::symlink(".", files_root.join("loop")).expect("self-referential symlink");

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let reindex = webdav::storage::sync_tree(&pool, &user_id, &files_root, None);
    tokio::time::timeout(std::time::Duration::from_secs(20), reindex)
        .await
        .expect("re-index must not hang on the symlink cycle")
        .expect("re-index completes");

    // The real entry is indexed...
    let indexed: Option<String> = sqlx::query_scalar(
        "SELECT rel_path FROM files_metadata WHERE user_id = ? AND rel_path = ?",
    )
    .bind(&user_id)
    .bind("real.txt")
    .fetch_optional(&pool)
    .await
    .expect("index lookup");
    assert_eq!(indexed.as_deref(), Some("real.txt"), "real.txt indexed");

    // ...and the cycle produces no phantom levels below `loop` (the walk
    // stops at the canonicalised revisit instead of chasing the path limit).
    let phantom: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM files_metadata WHERE user_id = ? AND rel_path LIKE 'loop/%'",
    )
    .bind(&user_id)
    .fetch_one(&pool)
    .await
    .expect("phantom count");
    assert_eq!(phantom, 0, "no phantom rows under the symlink cycle");

    server._handle.abort();
}

/// P-10: the SEARCH ORDER BY (`mtime-epoch DESC, file_id DESC`) must be
/// index-backed by `idx_files_search_sort` (migration 0010) so timeline
/// queries read rows in order via an index scan instead of filesorting
/// the whole subtree with a TEMP B-TREE.
#[actix_web::test]
async fn search_sort_plan_is_index_backed() {
    let data_dir = temp_data_dir("search-sort");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (_username, _password, user_id) = seed_user(&server, "searchsort").await;
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    for i in 0..20 {
        sqlx::query(
            "INSERT INTO files_metadata (user_id, rel_path, parent_path, etag, mime_type, size_bytes, is_dir, updated_at, mtime)
             VALUES (?, 'sortprobe' || ? || '.txt', '', 'probe-etag', 'application/octet-stream', 1, 0, '2026-01-01T00:00:00Z', ?)",
        )
        .bind(&user_id)
        .bind(i)
        .bind(1700000000 + i64::from(i))
        .execute(&pool)
        .await
        .expect("seed row");
    }
    // The exact sort shape `reports::query_files` emits.
    let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(
        "EXPLAIN QUERY PLAN SELECT file_id, rel_path FROM files_metadata \
         WHERE user_id = ? \
         ORDER BY COALESCE(NULLIF(mtime, 0), CAST(strftime('%s', updated_at) AS INTEGER)) DESC, file_id DESC \
         LIMIT 10",
    )
    .bind(&user_id)
    .fetch_all(&pool)
    .await
    .expect("explain");
    let detail = plan
        .iter()
        .map(|(_, _, _, d)| d.as_str())
        .collect::<Vec<_>>()
        .join(" | ");
    assert!(
        detail.contains("idx_files_search_sort"),
        "sort must use the search-sort index: {detail}"
    );
    assert!(
        !detail.contains("TEMP B-TREE"),
        "sort must not filesort: {detail}"
    );

    server._handle.abort();
}

/// S-4: config values interpolated into OCS XML responses must be escaped
/// — a version/URL containing `<>&"'` still yields a well-formed document,
/// and the escaped text decodes back to the configured value.
#[actix_web::test]
async fn ocs_config_values_are_xml_escaped() {
    let data_dir = temp_data_dir("ocs-escape");
    let tricky = "9.8<&\"'7";
    let server = spawn_server_with(data_dir.path().to_path_buf(), Some(tricky)).await;
    seed_user(&server, "escuser").await;

    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/capabilities",
        &[("OCS-APIRequest", "true")],
        b"",
    )
    .await;
    assert_eq!(status, 200, "capabilities");
    let xml = String::from_utf8_lossy(&body).into_owned();

    // quick-xml 0.43 emits entities as separate `GeneralRef` events, so
    // element text must be reassembled across Text + GeneralRef events
    // before comparing.
    fn decode_ref(inner: &str) -> String {
        let inner = inner.trim_end_matches(';');
        if let Some(cp) = inner.strip_prefix('#') {
            let (radix, digits) = match cp.strip_prefix(['x', 'X'].as_slice()) {
                Some(rest) => (16, rest.to_string()),
                None => (10, cp.to_string()),
            };
            u32::from_str_radix(&digits, radix)
                .ok()
                .and_then(char::from_u32)
                .map(|c| c.to_string())
                .unwrap_or_default()
        } else {
            match inner {
                "lt" => "<".into(),
                "gt" => ">".into(),
                "amp" => "&".into(),
                "quot" => "\"".into(),
                "apos" => "'".into(),
                _ => format!("&{inner};"),
            }
        }
    }

    let mut reader = quick_xml::Reader::from_str(&xml);
    let mut texts: Vec<String> = Vec::new();
    let mut cur = String::new();
    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Eof) => {
                texts.push(std::mem::take(&mut cur));
                break;
            }
            Ok(quick_xml::events::Event::Text(e)) => {
                cur.push_str(e.as_ref());
            }
            Ok(quick_xml::events::Event::GeneralRef(r)) => {
                cur.push_str(&decode_ref(&r.into_inner()));
            }
            Ok(quick_xml::events::Event::End(_)) | Ok(quick_xml::events::Event::Empty(_)) => {
                if !cur.is_empty() {
                    texts.push(std::mem::take(&mut cur));
                }
            }
            Ok(_) => {}
            Err(e) => panic!("malformed XML in {xml}: {e}"),
        }
    }
    assert!(
        texts.iter().any(|t| t.trim() == tricky),
        "configured version round-trips through escaping: {texts:?} in {xml}"
    );

    server._handle.abort();
}

/// O-5 coverage for the OCS files_sharing create path: creating a link
/// returns its token/url, repeating the create is idempotent (the same
/// link comes back, no duplicate), and an unindexed path answers 404.
/// The create path folds its existence check into the INSERT itself;
/// this locks the observable behaviour around that.
#[actix_web::test]
async fn ocs_share_create_idempotent_and_404() {
    let data_dir = temp_data_dir("ocs-share");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "shareowner").await;
    let auth = basic(&username, &password);
    let ocs_headers = vec![
        auth.clone(),
        ("OCS-APIRequest".to_string(), "true".to_string()),
        (
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        ),
    ];

    // Index a file through the WebDAV upload path.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/shareowner/shared.txt",
        std::slice::from_ref(&auth),
        b"share me",
    )
    .await;
    assert_eq!(status, 201, "PUT indexes the file");

    // Create a public link (JSON wire for easy assertions).
    let (status, _, body) = http_with_headers(
        server.addr,
        "POST",
        "/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json",
        &ocs_headers,
        b"path=shared.txt",
    )
    .await;
    assert_eq!(
        status,
        200,
        "create share: {}",
        String::from_utf8_lossy(&body)
    );
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json envelope");
    let token = json["ocs"]["data"]["token"]
        .as_str()
        .expect("token in ocs.data")
        .to_string();
    assert!(!token.is_empty(), "token present");
    assert!(
        json["ocs"]["data"]["url"]
            .as_str()
            .unwrap_or("")
            .contains(&token),
        "url carries the token"
    );

    // Repeat: idempotent — the same link comes back.
    let (status, _, body2) = http_with_headers(
        server.addr,
        "POST",
        "/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json",
        &ocs_headers,
        b"path=shared.txt",
    )
    .await;
    assert_eq!(status, 200, "repeat create");
    let json2: serde_json::Value = serde_json::from_slice(&body2).expect("json envelope");
    assert_eq!(
        json2["ocs"]["data"]["token"].as_str(),
        Some(token.as_str()),
        "idempotent create returns the same link"
    );

    // Unindexed path -> 404.
    let (status, _, body3) = http_with_headers(
        server.addr,
        "POST",
        "/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json",
        &ocs_headers,
        b"path=missing.txt",
    )
    .await;
    assert_eq!(status, 404, "unindexed path -> 404");
    let body3 = String::from_utf8_lossy(&body3);
    assert!(
        body3.contains("not found"),
        "404 body explains the miss: {body3}"
    );

    server._handle.abort();
}

/// O-5 (web-UI path): `POST /files/share` creates a public link and
/// answers 404 for an unindexed path — the existence check folded into
/// the INSERT must keep both behaviours.
#[actix_web::test]
async fn ui_share_create_and_404() {
    let data_dir = temp_data_dir("ui-share");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "uiowner").await;
    let auth = basic(&username, &password);

    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/uiowner/link-me.txt",
        std::slice::from_ref(&auth),
        b"link me",
    )
    .await;
    assert_eq!(status, 201, "PUT indexes the file");

    let headers = vec![
        auth,
        ("Accept".to_string(), "application/json".to_string()),
        (
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        ),
    ];
    let (status, _, body) = http_with_headers(
        server.addr,
        "POST",
        "/files/share",
        &headers,
        b"file=link-me.txt",
    )
    .await;
    assert_eq!(
        status,
        200,
        "create share: {}",
        String::from_utf8_lossy(&body)
    );
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json envelope");
    assert_eq!(json["ok"], true, "ok flag");
    let token = json["token"].as_str().expect("token").to_string();
    assert!(
        json["url"].as_str().unwrap_or("").contains(&token),
        "url carries the token"
    );

    // Unindexed path -> 404.
    let (status, _, _) = http_with_headers(
        server.addr,
        "POST",
        "/files/share",
        &headers,
        b"file=nope.txt",
    )
    .await;
    assert_eq!(status, 404, "unindexed path -> 404");

    server._handle.abort();
}

/// P-13: a pathological source file is rejected before it is read — a
/// sparse 600 MB "photo" answers 400 without a 600 MB allocation.
/// Real photos are tens of MB and never reach the cap.
#[actix_web::test]
async fn thumb_oversized_source_rejected() {
    let data_dir = temp_data_dir("thumb-huge");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "thumbowner").await;
    let auth = basic(&username, &password);

    // Sparse 600 MB file — no disk blocks, instant to create.
    let files = data_dir.path().join("users").join(&username).join("files");
    std::fs::create_dir_all(&files).unwrap();
    let huge = std::fs::File::create(files.join("huge.jpg")).unwrap();
    huge.set_len(600 * 1024 * 1024).unwrap();
    drop(huge);

    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        "/files/thumb?file=huge.jpg&w=240",
        std::slice::from_ref(&auth),
        b"",
    )
    .await;
    assert_eq!(
        status,
        400,
        "oversized source: {}",
        String::from_utf8_lossy(&body)
    );

    server._handle.abort();
}

/// P-11: DAV XML bodies are capped — a SEARCH body past the configured
/// maximum answers 413 instead of buffering without limit. (Uploads
/// stream to disk and never touch this cap.)
#[actix_web::test]
async fn search_body_over_cap_rejected() {
    let data_dir = temp_data_dir("body-cap");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "capowner").await;
    let auth = basic(&username, &password);

    // Default cap is 16 MiB; send 17 MiB of padding inside a valid-ish
    // search envelope. The cap fires in read_body before parsing.
    let mut body = b"<o:searchrequest xmlns:o='http://owncloud.org/ns'>".to_vec();
    body.extend(std::iter::repeat_n(b'a', 17 * 1024 * 1024));
    body.extend_from_slice(b"</o:searchrequest>");

    let (status, _, _) = http_with_headers(
        server.addr,
        "SEARCH",
        "/remote.php/dav/files/capowner/",
        std::slice::from_ref(&auth),
        &body,
    )
    .await;
    assert_eq!(status, 413, "oversized body -> 413");

    server._handle.abort();
}

/// Batch-2 CSRF item: logout is POST-only. `GET /logout` was a
/// state-changing GET that any embedded resource (`<img src="/logout">`)
/// could trigger; it now answers 405 while POST still redirects to the
/// login page.
#[actix_web::test]
async fn logout_requires_post() {
    let data_dir = temp_data_dir("logout-csrf");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "logoutuser").await;
    let auth = basic(&username, &password);

    // GET -> 405 (method not routed on the resource).
    let (status, _) = http(
        server.addr,
        "GET",
        "/logout",
        &[(auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 405, "GET /logout -> 405");

    // POST -> 302 to /login with the cookie cleared.
    let (status, headers, _) = http_with_headers(
        server.addr,
        "POST",
        "/logout",
        &[(auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 302, "POST /logout -> 302");
    assert!(
        header_value(&headers, "Location").as_deref() == Some("/login"),
        "redirects to /login: {headers}"
    );

    server._handle.abort();
}

/// Batch-2 security item: the login form throttles password attempts.
/// Generous defaults (20 failures / 5-minute window): 20 bad passwords
/// still re-render the login page, the 21st answers with the lockout
/// message instead. Success resets the counter, so the next good login
/// works immediately after the lockout text appears only for the key.
#[actix_web::test]
async fn login_rate_limit_locks_out_after_threshold() {
    let data_dir = temp_data_dir("login-throttle");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "throttleuser").await;
    let addr = server.addr;

    let post_login = move |pass: &str| {
        let body = format!("username={username}&password={pass}").into_bytes();
        async move {
            http(
                addr,
                "POST",
                "/login",
                &[("Content-Type", "application/x-www-form-urlencoded")],
                &body,
            )
            .await
        }
    };

    // Bootstrap: seed_user leaves users.password_hash NULL, so the first
    // successful submission claims the account (302 + session cookie).
    let (status, _) = post_login(&password).await;
    assert_eq!(status, 302, "bootstrap claim -> 302");

    // 20 wrong-password attempts: all within the budget, so all re-render
    // the login page with the invalid-credentials message.
    for i in 0..20 {
        let (status, body) = post_login("wrong-password").await;
        let body = String::from_utf8_lossy(&body).into_owned();
        assert_eq!(status, 200, "failure {i} within the window stays 200");
        assert!(body.contains("Invalid username or password"));
    }

    // The 21st attempt is locked out: lockout message, not the generic one.
    let (status, body) = post_login("wrong-password").await;
    let body = String::from_utf8_lossy(&body).into_owned();
    assert_eq!(status, 200);
    assert!(
        body.contains("Too many failed attempts"),
        "over-threshold failure shows the lockout message: {}",
        body.chars().take(400).collect::<String>()
    );

    // A good password while locked out still shows the lockout (the key is
    // locked regardless of credential validity).
    let (status, body) = post_login(&password).await;
    let body = String::from_utf8_lossy(&body).into_owned();
    assert_eq!(status, 200);
    assert!(body.contains("Too many failed attempts"));

    server._handle.abort();
}

/// D13: PROPFIND exposes `oc:checksums` (SHA-256 over the file content,
/// computed at index time) and `d:quota-used-bytes` /
/// `d:quota-available-bytes` (unlimited = `-3`). A client `OC-Checksum`
/// PUT header is stored verbatim, as Nextcloud does.
#[actix_web::test]
async fn d13_checksums_and_quota_properties() {
    let data_dir = temp_data_dir("d13checksum");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "d13checksum").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    let body = b"d13 checksum probe\n";
    let expected = "SHA256:a7ab2e34f8ab8f76745e359b6e34512b993cd1a1b6b1fcde05fd05b68177d318";

    // PUT a file; the index writer must compute the content checksum.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/d13checksum/probe.bin",
        &auth_slice,
        body,
    )
    .await;
    assert_eq!(status, 201, "PUT probe file, got {status}");

    let stored: Option<String> = sqlx::query_scalar(
        "SELECT checksum FROM files_metadata WHERE user_id = ? AND rel_path = ?",
    )
    .bind(&user_id)
    .bind("probe.bin")
    .fetch_one(&pool)
    .await
    .expect("checksum row");
    assert_eq!(
        stored.as_deref(),
        Some(expected),
        "indexed checksum matches content hash"
    );

    // PROPFIND exposes the checksum and the quota properties.
    let (status, resp) = http(
        server.addr,
        "PROPFIND",
        "/remote.php/dav/files/d13checksum",
        &[("Depth", "1"), (auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND, got {status}");
    let xml = String::from_utf8_lossy(&resp);
    assert!(
        xml.contains(&format!(
            "<oc:checksums><oc:checksum>{expected}</oc:checksum></oc:checksums>"
        )),
        "oc:checksums carries the content hash: {xml}"
    );
    // Directories carry no checksum: exactly one element for one file.
    assert_eq!(
        xml.matches("<oc:checksums>").count(),
        1,
        "only the file carries a checksum element: {xml}"
    );
    assert!(
        xml.contains("<d:quota-used-bytes>19</d:quota-used-bytes>"),
        "quota-used-bytes reflects the uploaded size: {xml}"
    );
    assert!(
        xml.contains("<d:quota-available-bytes>"),
        "quota-available-bytes present: {xml}"
    );

    // Unlimited quota is reported as -3 — the same negative sentinel the
    // server's own quota checks use (`quota_bytes < 0` = unlimited).
    sqlx::query("UPDATE users SET quota_bytes = -1 WHERE id = ?")
        .bind(&user_id)
        .execute(&pool)
        .await
        .expect("unlimited quota");
    let (status, resp) = http(
        server.addr,
        "PROPFIND",
        "/remote.php/dav/files/d13checksum",
        &[("Depth", "1"), (auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND after unlimited quota, got {status}");
    let xml = String::from_utf8_lossy(&resp);
    assert!(
        xml.contains("<d:quota-available-bytes>-3</d:quota-available-bytes>"),
        "unlimited quota reports -3: {xml}"
    );

    // A client-supplied OC-Checksum header is stored verbatim (Nextcloud
    // parity); the next re-index recomputes from content and replaces it.
    let (status, _head, _resp) = http_with_headers(
        server.addr,
        "PUT",
        "/remote.php/dav/files/d13checksum/client.bin",
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("OC-Checksum", "SHA1:deadbeefdeadbeefdeadbeefdeadbeefdeadbe"),
        ],
        b"client checksum probe\n",
    )
    .await;
    assert_eq!(status, 201, "PUT with OC-Checksum, got {status}");
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT checksum FROM files_metadata WHERE user_id = ? AND rel_path = ?",
    )
    .bind(&user_id)
    .bind("client.bin")
    .fetch_one(&pool)
    .await
    .expect("checksum row");
    assert_eq!(
        stored.as_deref(),
        Some("SHA1:deadbeefdeadbeefdeadbeefdeadbeefdeadbe"),
        "OC-Checksum stored verbatim"
    );

    server._handle.abort();
}

/// D14: MOVE/COPY `Overwrite` header parity with sabre — `Overwrite: F`
/// onto an existing destination answers 412 instead of clobbering it; a
/// missing header or `T` overwrites; and the replaced destination's bytes
/// leave the quota instead of staying charged.
#[actix_web::test]
async fn d14_overwrite_header_on_move_and_copy() {
    let data_dir = temp_data_dir("d14-overwrite");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "d14overwrite").await;
    let auth = basic(&username, &password);
    let auth_slice: &[(&str, &str)] = &[(auth.0.as_str(), auth.1.as_str())];
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    let used = || async {
        let used: i64 = sqlx::query_scalar("SELECT used_bytes FROM users WHERE id = ?")
            .bind(&user_id)
            .fetch_one(&pool)
            .await
            .expect("used_bytes");
        used
    };

    // Five files: a=10, b=7, c=9, x=10, y=8 -> used 44.
    for (name, body) in [
        ("a.txt", &b"aaaaaaaaaa"[..]),
        ("b.txt", &b"bbbbbbb"[..]),
        ("c.txt", &b"ccccccccc"[..]),
        ("x.txt", &b"xxxxxxxxxx"[..]),
        ("y.txt", &b"yyyyyyyy"[..]),
    ] {
        let (status, _) = http(
            server.addr,
            "PUT",
            &format!("/remote.php/dav/files/{username}/{name}"),
            auth_slice,
            body,
        )
        .await;
        assert_eq!(status, 201, "PUT {name}");
    }
    assert_eq!(used().await, 44, "five files charged");

    // `Overwrite: F` onto a NON-existent destination is not gated — the
    // header only guards existing destinations. The rename is
    // quota-neutral (files-tree DELETEs go to the trashbin, which keeps
    // the bytes charged, so this test avoids deleting outright).
    let (status, _, _) = http_with_headers(
        server.addr,
        "MOVE",
        &format!("/remote.php/dav/files/{username}/c.txt"),
        &[
            (auth.0.as_str(), auth.1.as_str()),
            (
                "Destination",
                format!("/remote.php/dav/files/{username}/fresh.txt").as_str(),
            ),
            ("Overwrite", "F"),
        ],
        b"",
    )
    .await;
    assert_eq!(
        status, 201,
        "MOVE with Overwrite:F onto a fresh destination"
    );
    assert_eq!(used().await, 44, "rename is quota-neutral");

    // MOVE file-over-file with NO header still overwrites (unchanged
    // behaviour), and the clobbered destination's bytes leave the quota.
    let (status, _, _) = http_with_headers(
        server.addr,
        "MOVE",
        &format!("/remote.php/dav/files/{username}/x.txt"),
        &[
            (auth.0.as_str(), auth.1.as_str()),
            (
                "Destination",
                format!("/remote.php/dav/files/{username}/y.txt").as_str(),
            ),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 201, "MOVE x.txt -> y.txt (no header, overwrite)");
    assert_eq!(used().await, 36, "clobbered destination freed from quota");

    // MOVE file-over-file with `Overwrite: F` -> 412, destination intact.
    let (status, _, _) = http_with_headers(
        server.addr,
        "MOVE",
        &format!("/remote.php/dav/files/{username}/b.txt"),
        &[
            (auth.0.as_str(), auth.1.as_str()),
            (
                "Destination",
                format!("/remote.php/dav/files/{username}/y.txt").as_str(),
            ),
            ("Overwrite", "F"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 412, "MOVE with Overwrite:F onto existing -> 412");
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/remote.php/dav/files/{username}/y.txt"),
        auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "y.txt still present");
    assert_eq!(&body[..], &b"xxxxxxxxxx"[..], "y.txt untouched");

    // MOVE with `Overwrite: T` overwrites; quota reflects the swap.
    let (status, _, _) = http_with_headers(
        server.addr,
        "MOVE",
        &format!("/remote.php/dav/files/{username}/b.txt"),
        &[
            (auth.0.as_str(), auth.1.as_str()),
            (
                "Destination",
                format!("/remote.php/dav/files/{username}/y.txt").as_str(),
            ),
            ("Overwrite", "T"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 201, "MOVE with Overwrite:T overwrites");
    assert_eq!(used().await, 26, "quota: a(10) + fresh(9) + y(7)");

    // COPY onto an existing destination: 412 with `Overwrite: F`,
    // overwrite with no header or `T`, and the replaced bytes leave the
    // quota (copy-over-copy must not double-charge).
    async fn copy_to(
        server: &TestServer,
        username: &str,
        auth: &(String, String),
        hdr: Option<&str>,
    ) -> (u16, String, Vec<u8>) {
        let dest = format!("/remote.php/dav/files/{username}/copy.txt");
        let mut headers: Vec<(&str, &str)> = vec![
            (auth.0.as_str(), auth.1.as_str()),
            ("Destination", dest.as_str()),
        ];
        if let Some(v) = hdr {
            headers.push(("Overwrite", v));
        }
        http_with_headers(
            server.addr,
            "COPY",
            &format!("/remote.php/dav/files/{username}/y.txt"),
            &headers,
            b"",
        )
        .await
    }
    let (status, _, _) = copy_to(&server, &username, &auth, None).await;
    assert_eq!(status, 201, "COPY fresh destination (no header)");
    assert_eq!(used().await, 33, "copy charged");
    let (status, _, _) = copy_to(&server, &username, &auth, Some("F")).await;
    assert_eq!(status, 412, "COPY with Overwrite:F onto existing -> 412");
    let (status, _, _) = copy_to(&server, &username, &auth, Some("T")).await;
    assert_eq!(status, 201, "COPY with Overwrite:T overwrites");
    assert_eq!(used().await, 33, "copy-over-copy does not double-charge");

    server._handle.abort();
}

/// D16: a WebDAV PUT that overwrites a non-empty file in the files tree
/// snapshots the old content into the version store (a sibling of the files
/// tree, invisible to PROPFIND), keeps the version bytes charged to quota,
/// and exposes them through the OCS versions API — list, download, restore.
#[actix_web::test]
async fn d16_versions_snapshot_list_download_restore() {
    let data_dir = temp_data_dir("d16-versions");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "d16versions").await;
    let auth = basic(&username, &password);
    let auth_slice: &[(&str, &str)] = &[(auth.0.as_str(), auth.1.as_str())];
    let ocs_headers: Vec<(&str, &str)> = vec![
        ("OCS-APIRequest", "true"),
        (auth.0.as_str(), auth.1.as_str()),
    ];
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    let used = || async {
        let used: i64 = sqlx::query_scalar("SELECT used_bytes FROM users WHERE id = ?")
            .bind(&user_id)
            .fetch_one(&pool)
            .await
            .expect("used_bytes");
        used
    };
    let version_count = || async {
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM files_versions WHERE user_id = ?")
            .bind(&user_id)
            .fetch_one(&pool)
            .await
            .expect("version count");
        n
    };
    let put = |body: &'static [u8]| async {
        http(
            server.addr,
            "PUT",
            &format!("/remote.php/dav/files/{username}/note.txt"),
            auth_slice,
            body,
        )
        .await
    };

    // 1. The first PUT creates the file; there is nothing to version yet.
    let (status, _) = put(b"first").await;
    assert_eq!(status, 201, "first PUT");
    assert_eq!(used().await, 5, "quota after first PUT");
    assert_eq!(version_count().await, 0, "first PUT versions nothing");

    // 2. Overwriting a non-empty file snapshots the old content. The old
    //    bytes stay charged (they moved to the version store), so the settle
    //    is the full written size: used = live 6 + version 5 = 11.
    let (status, _) = put(b"second").await;
    assert_eq!(status, 204, "overwrite PUT");
    assert_eq!(used().await, 11, "version bytes stay charged");
    assert_eq!(version_count().await, 1, "one version stored");

    // 3. The version store is a sibling of the files tree and invisible to
    //    PROPFIND; the stored bytes are the pre-overwrite content.
    let vroot = server
        .data_dir
        .join("users")
        .join(&username)
        .join("files_versions");
    let stored: Vec<String> = std::fs::read_dir(&vroot)
        .expect("files_versions dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(stored.len(), 1, "one stored version: {stored:?}");
    assert!(
        stored[0].starts_with("note.txt.v"),
        "Nextcloud .v<ts> layout: {stored:?}"
    );
    let (status, _, body) = http_with_headers(
        server.addr,
        "PROPFIND",
        &format!("/remote.php/dav/files/{username}/"),
        &[("Depth", "1"), (auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND root");
    let text = String::from_utf8_lossy(&body).into_owned();
    assert!(
        !text.contains("files_versions"),
        "the version store is invisible to PROPFIND"
    );

    // 4. The DB row records the snapshot.
    let row: (i64, i64, String) = sqlx::query_as(
        "SELECT version_ts, size_bytes, storage_path FROM files_versions \
         WHERE user_id = ? AND rel_path = ?",
    )
    .bind(&user_id)
    .bind("note.txt")
    .fetch_one(&pool)
    .await
    .expect("version row");
    let (version_ts, size_bytes, storage_path) = row;
    assert_eq!(size_bytes, 5, "the version records the old size");
    assert_eq!(
        std::fs::read(&storage_path).expect("version bytes"),
        b"first",
        "the version holds the pre-overwrite content"
    );

    // 5. OCS list (v2 envelope, JSON): one entry, newest first.
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/apps/files/api/v1/versions?path=note.txt&format=json",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200, "versions list");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("versions json");
    assert_eq!(json["ocs"]["meta"]["statuscode"], 200, "v2 statuscode");
    let data = json["ocs"]["data"].as_array().expect("data array");
    assert_eq!(data.len(), 1, "one version listed");
    assert_eq!(data[0]["filename"], "note.txt");
    assert_eq!(data[0]["version"], version_ts);
    assert_eq!(data[0]["filesize"], 5);

    // 6. OCS download streams the stored bytes raw.
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        &format!(
            "/ocs/v2.php/apps/files/api/v1/versions/download?path=note.txt&version={version_ts}"
        ),
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200, "version download");
    assert_eq!(body, b"first", "download returns the stored bytes");

    // 7. The OCS gate: without `OCS-APIRequest: true` the list answers 412.
    let (status, _, _) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/apps/files/api/v1/versions?path=note.txt",
        auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 412, "OCS gate without OCS-APIRequest");

    // 8. Restore: the live content becomes a version, the requested version
    //    returns to the live path, and the operation is quota-neutral.
    let (status, _, body) = http_with_headers(
        server.addr,
        "POST",
        &format!(
            "/ocs/v2.php/apps/files/api/v1/versions/restore?path=note.txt&version={version_ts}&format=json"
        ),
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200, "restore");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("restore json");
    assert_eq!(json["ocs"]["meta"]["statuscode"], 200, "restore statuscode");

    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/remote.php/dav/files/{username}/note.txt"),
        auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "GET after restore");
    assert_eq!(body, b"first", "restore brings the version back");

    // Quota-neutral: live "first" (5) + version "second" (6) = 11, and the
    // pre-restore content is now the stored version.
    assert_eq!(used().await, 11, "restore is quota-neutral");
    assert_eq!(version_count().await, 1, "one version after restore");
    let (status, _, _) = http_with_headers(
        server.addr,
        "GET",
        &format!(
            "/ocs/v2.php/apps/files/api/v1/versions/download?path=note.txt&version={version_ts}"
        ),
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 404, "the restored version is gone");
    let remaining: (i64, i64) =
        sqlx::query_as("SELECT version_ts, size_bytes FROM files_versions WHERE user_id = ?")
            .bind(&user_id)
            .fetch_one(&pool)
            .await
            .expect("remaining version");
    let (new_ts, new_size) = remaining;
    assert_eq!(new_size, 6, "the pre-restore content is the new version");
    assert_ne!(new_ts, version_ts, "the new version has its own timestamp");

    server._handle.abort();
}

/// D16 retention rule 1: a file keeps at most `versions_per_file` (the
/// shipped default is 30) versions; the snapshot that would exceed the cap
/// evicts the oldest one — row, stored bytes and quota charge — while the
/// newest versions and the live file are untouched.
#[actix_web::test]
async fn d16_versions_per_file_retention_evicts_oldest() {
    let data_dir = temp_data_dir("d16-retention");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "d16retention").await;
    let auth = basic(&username, &password);
    let auth_slice: &[(&str, &str)] = &[(auth.0.as_str(), auth.1.as_str())];
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    // 32 PUTs of 3-byte bodies: one create plus 31 overwrites, each of which
    // snapshots the previous content. versions_per_file defaults to 30, so
    // the 31st snapshot evicts the oldest.
    for i in 0..32u8 {
        let body = format!("v{i:02}");
        let (status, _) = http(
            server.addr,
            "PUT",
            &format!("/remote.php/dav/files/{username}/hot.txt"),
            auth_slice,
            body.as_bytes(),
        )
        .await;
        assert_eq!(status, if i == 0 { 201 } else { 204 }, "PUT v{i:02}");
    }

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM files_versions WHERE user_id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("version count");
    assert_eq!(count, 30, "the per-file cap keeps the newest 30");

    // live "v31" (3) + 30 versions x 3 bytes = 93; the evicted oldest
    // version's bytes left the quota with it.
    let used: i64 = sqlx::query_scalar("SELECT used_bytes FROM users WHERE id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("used_bytes");
    assert_eq!(used, 93, "evicted versions release their quota");

    // The version store holds exactly one file per retained version.
    let vroot = server
        .data_dir
        .join("users")
        .join(&username)
        .join("files_versions");
    let on_disk: Vec<String> = std::fs::read_dir(&vroot)
        .expect("files_versions dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(on_disk.len(), 30, "one stored file per retained version");

    // Oldest retained is the snapshot of "v01" (the "v00" snapshot was
    // evicted); newest is the snapshot of "v30"; the live file is "v31".
    let oldest: (i64, String) = sqlx::query_as(
        "SELECT version_ts, storage_path FROM files_versions \
         WHERE user_id = ? ORDER BY version_ts ASC LIMIT 1",
    )
    .bind(&user_id)
    .fetch_one(&pool)
    .await
    .expect("oldest version");
    assert_eq!(
        std::fs::read(oldest.1.as_str()).expect("oldest bytes"),
        b"v01",
        "the oldest retained version is the v01 snapshot"
    );
    let newest: (i64, String) = sqlx::query_as(
        "SELECT version_ts, storage_path FROM files_versions \
         WHERE user_id = ? ORDER BY version_ts DESC LIMIT 1",
    )
    .bind(&user_id)
    .fetch_one(&pool)
    .await
    .expect("newest version");
    assert_eq!(
        std::fs::read(newest.1.as_str()).expect("newest bytes"),
        b"v30",
        "the newest retained version is the v30 snapshot"
    );

    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/remote.php/dav/files/{username}/hot.txt"),
        auth_slice,
        b"",
    )
    .await;
    assert_eq!(status, 200, "GET live file");
    assert_eq!(body, b"v31", "the live file is the latest content");

    server._handle.abort();
}

/// D17 OCS parity: `publicUpload=true` on share creation flags the link
/// upload-only (and the share JSON reports `public_upload`), `PUT` with
/// `publicUpload=false` flips it back, and a `PUT` with no settable field
/// is rejected.
#[actix_web::test]
async fn ocs_public_upload_flags_file_drop_and_flips_back() {
    let data_dir = temp_data_dir("ocs-public-upload");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "dropowner").await;
    let auth = basic(&username, &password);
    let ocs_headers = vec![
        auth.clone(),
        ("OCS-APIRequest".to_string(), "true".to_string()),
        (
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        ),
    ];

    // Index a file through the WebDAV upload path.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/dropowner/shared.txt",
        std::slice::from_ref(&auth),
        b"share me",
    )
    .await;
    assert_eq!(status, 201, "PUT indexes the file");

    // Create a file-drop link.
    let (status, _, body) = http_with_headers(
        server.addr,
        "POST",
        "/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json",
        &ocs_headers,
        b"path=shared.txt&publicUpload=true",
    )
    .await;
    assert_eq!(
        status,
        200,
        "create file-drop share: {}",
        String::from_utf8_lossy(&body)
    );
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json envelope");
    assert_eq!(
        json["ocs"]["data"]["public_upload"],
        serde_json::Value::Bool(true),
        "share JSON reports the file-drop flag"
    );
    let share_id = json["ocs"]["data"]["id"].as_i64().expect("share id");

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let upload_only: i64 = sqlx::query_scalar("SELECT upload_only FROM public_shares")
        .fetch_one(&pool)
        .await
        .expect("upload_only");
    assert_eq!(upload_only, 1, "the flag persists in the database");

    // Flip it back with a PUT.
    let (status, _, body) = http_with_headers(
        server.addr,
        "PUT",
        &format!("/ocs/v2.php/apps/files_sharing/api/v1/shares/{share_id}?format=json"),
        &ocs_headers,
        b"publicUpload=false",
    )
    .await;
    assert_eq!(status, 200, "flip back: {}", String::from_utf8_lossy(&body));
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json envelope");
    assert_eq!(
        json["ocs"]["data"]["public_upload"],
        serde_json::Value::Bool(false),
        "the flag is cleared"
    );
    let upload_only: i64 = sqlx::query_scalar("SELECT upload_only FROM public_shares")
        .fetch_one(&pool)
        .await
        .expect("upload_only");
    assert_eq!(upload_only, 0, "the flag clears in the database");

    // A PUT with no settable field is rejected.
    let (status, _, body) = http_with_headers(
        server.addr,
        "PUT",
        &format!("/ocs/v2.php/apps/files_sharing/api/v1/shares/{share_id}?format=json"),
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 400, "empty PUT rejected");
    assert!(
        String::from_utf8_lossy(&body).contains("publicUpload"),
        "the error mentions the accepted fields"
    );

    server._handle.abort();
}

/// D20: the activity feed tracks the file lifecycle — DAV PUT/MOVE/COPY/
/// DELETE and OCS share creation land as feed events and are served with
/// the NextcloudKit wire contract: desc order, integer timestamps,
/// `X-Activity-Last-Given` for `?since=` scrolling, the per-file
/// `filter` endpoint and the `filters` menu.
#[actix_web::test]
async fn activity_feed_tracks_file_lifecycle() {
    let data_dir = temp_data_dir("activity-feed");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "feeduser").await;
    let auth = basic(&username, &password);
    let ocs_headers = vec![
        auth.clone(),
        ("OCS-APIRequest".to_string(), "true".to_string()),
    ];

    // A full lifecycle on one file: create, change, rename, copy, delete.
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/feeduser/a.txt",
        std::slice::from_ref(&auth),
        b"v1",
    )
    .await;
    assert_eq!(status, 201, "fresh PUT creates");
    let (status, _) = http(
        server.addr,
        "PUT",
        "/remote.php/dav/files/feeduser/a.txt",
        std::slice::from_ref(&auth),
        b"v2-longer",
    )
    .await;
    assert_eq!(status, 204, "overwrite updates");
    let (status, _) = http(
        server.addr,
        "MOVE",
        "/remote.php/dav/files/feeduser/a.txt",
        &[
            auth.clone(),
            (
                "Destination".to_string(),
                "http://jcloud.test/remote.php/dav/files/feeduser/b.txt".to_string(),
            ),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 201, "rename moves");
    let (status, _) = http(
        server.addr,
        "COPY",
        "/remote.php/dav/files/feeduser/b.txt",
        &[
            auth.clone(),
            (
                "Destination".to_string(),
                "http://jcloud.test/remote.php/dav/files/feeduser/c.txt".to_string(),
            ),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 201, "copy creates");
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/remote.php/dav/files/feeduser/c.txt",
        std::slice::from_ref(&auth),
        b"",
    )
    .await;
    assert_eq!(status, 204, "delete removes");

    // The share link on b.txt is the sixth event.
    let mut share_headers = ocs_headers.clone();
    share_headers.push((
        "Content-Type".to_string(),
        "application/x-www-form-urlencoded".to_string(),
    ));
    let (status, _, share_body) = http_with_headers(
        server.addr,
        "POST",
        "/ocs/v2.php/apps/files_sharing/api/v1/shares",
        &share_headers,
        b"path=b.txt&share_type=3",
    )
    .await;
    assert_eq!(
        status,
        200,
        "share creation answers OCS 200: {}",
        String::from_utf8_lossy(&share_body)
    );

    // The global feed: six events, newest first, integer timestamps.
    let (status, headers, body) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/apps/activity/api/v2/activity?format=json&limit=50",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200);
    let v: serde_json::Value = serde_json::from_slice(&body).expect("feed JSON");
    let items = v["ocs"]["data"].as_array().expect("data array");
    assert_eq!(items.len(), 6, "one event per lifecycle step");
    let ids: Vec<i64> = items
        .iter()
        .map(|i| i["activity_id"].as_i64().expect("activity_id"))
        .collect();
    assert!(
        ids.windows(2).all(|w| w[0] > w[1]),
        "feed is newest-first: {ids:?}"
    );
    assert!(
        items.iter().all(|i| i["timestamp"].as_i64().is_some()),
        "timestamps are unix seconds"
    );
    // Newest first: the share event; the subject reads from the
    // viewer's own perspective.
    assert_eq!(items[0]["type"], "file_shared");
    assert_eq!(items[0]["subject"], "You shared b.txt");
    assert_eq!(items[0]["object_type"], "files");
    // The scroll-back header carries the lowest id on the page.
    let min_id = ids.iter().copied().min().expect("min id");
    assert!(
        headers
            .to_lowercase()
            .contains(&format!("x-activity-last-given: {min_id}")),
        "X-Activity-Last-Given missing: {headers}"
    );

    // `?since=` scrolls to strictly older items only.
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        &format!(
            "/ocs/v2.php/apps/activity/api/v2/activity?format=json&since={}",
            min_id + 2
        ),
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200);
    let v: serde_json::Value = serde_json::from_slice(&body).expect("feed JSON");
    let older = v["ocs"]["data"].as_array().expect("data array");
    assert_eq!(older.len(), 2, "since filters to older items");
    assert!(
        older
            .iter()
            .all(|i| i["activity_id"].as_i64().expect("id") < min_id + 2),
        "since boundary honoured"
    );

    // The per-file filter answers only that file's events (the rename
    // and the share — both point at b.txt).
    let pool = db::init_pool(&server.data_dir).await.expect("second pool");
    let b_id: i64 = sqlx::query_scalar(
        "SELECT file_id FROM files_metadata WHERE user_id = \
         (SELECT id FROM users WHERE username = 'feeduser') AND rel_path = 'b.txt'",
    )
    .fetch_one(&pool)
    .await
    .expect("b.txt indexed");
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        &format!(
            "/ocs/v2.php/apps/activity/api/v2/activity/filter?format=json&object_type=files&object_id={b_id}"
        ),
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200);
    let v: serde_json::Value = serde_json::from_slice(&body).expect("feed JSON");
    let per_file = v["ocs"]["data"].as_array().expect("data array");
    assert_eq!(per_file.len(), 2, "rename + share on b.txt");
    let types: Vec<&str> = per_file
        .iter()
        .map(|i| i["type"].as_str().expect("type"))
        .collect();
    assert!(
        types.contains(&"file_renamed") && types.contains(&"file_shared"),
        "per-file events: {types:?}"
    );

    // The `self` filter matches the viewer's own events (all of them).
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/apps/activity/api/v2/activity/self?format=json",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200);
    let v: serde_json::Value = serde_json::from_slice(&body).expect("feed JSON");
    assert_eq!(v["ocs"]["data"].as_array().expect("data array").len(), 6);

    // The filters menu lists the server-side filters.
    let (status, _, body) = http_with_headers(
        server.addr,
        "GET",
        "/ocs/v2.php/apps/activity/api/v2/activity/filters?format=json",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200);
    let v: serde_json::Value = serde_json::from_slice(&body).expect("filters JSON");
    let filters = v["ocs"]["data"].as_array().expect("data array");
    let filter_ids: Vec<&str> = filters
        .iter()
        .map(|f| f["id"].as_str().expect("filter id"))
        .collect();
    assert!(
        filter_ids.contains(&"all") && filter_ids.contains(&"files"),
        "filters menu: {filter_ids:?}"
    );

    server._handle.abort();
}

/// D21: files_lock app protocol — `X-User-Lock` LOCK/UNLOCK, `nc:lock*`
/// properties on the LOCK response and on PROPFIND, and the advisory 423
/// enforcement (files_lock `LockWrapper` parity: a user lock never blocks
/// its owner; an app lock blocks every writer).
#[actix_web::test]
async fn dav_lock_files_lock_app_protocol() {
    let data_dir = temp_data_dir("dav-lock-app");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "lockuser").await;
    let auth = basic(&username, &password);
    let file = "/remote.php/dav/files/lockuser/locked.txt";
    // Request headers for the app protocol: `X-User-Lock` (+ optional
    // `X-User-Lock-Type`) plus Basic auth.
    fn with_lock<'a>(
        auth: &'a (String, String),
        extra: &'a [(&'a str, &'a str)],
    ) -> Vec<(&'a str, &'a str)> {
        let mut v = vec![("X-User-Lock", "lockuser")];
        v.extend_from_slice(extra);
        v.push((auth.0.as_str(), auth.1.as_str()));
        v
    }

    // PUT a file to lock (201: created).
    let (status, _) = http(
        server.addr,
        "PUT",
        file,
        &[(auth.0.as_str(), auth.1.as_str())],
        b"v1",
    )
    .await;
    assert_eq!(status, 201, "PUT seed");

    // LOCK (app protocol): 200 + the `nc:lock*` properties + discovery.
    let req = with_lock(&auth, &[]);
    let (status, body) = http(server.addr, "LOCK", file, &req, b"").await;
    assert_eq!(status, 200, "LOCK app protocol");
    let xml = String::from_utf8_lossy(&body);
    assert!(xml.contains("<nc:lock>1</nc:lock>"), "nc:lock in {xml}");
    assert!(xml.contains("<nc:lock-owner>"), "nc:lock-owner in {xml}");
    assert!(xml.contains("<nc:lock-token>files_lock/"), "token in {xml}");
    assert!(xml.contains("<d:lockdiscovery>"), "discovery in {xml}");

    // PROPFIND on the locked file carries the same lock state.
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        file,
        &[("Depth", "0"), (auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND");
    let xml = String::from_utf8_lossy(&body);
    assert!(xml.contains("<nc:lock>1</nc:lock>"), "nc:lock in PROPFIND");
    assert!(xml.contains("files_lock/"), "lock token in PROPFIND");

    // The owner's own user lock does not block their writes (204: overwrite).
    let (status, _) = http(
        server.addr,
        "PUT",
        file,
        &[(auth.0.as_str(), auth.1.as_str())],
        b"v2",
    )
    .await;
    assert_eq!(status, 204, "owner PUT under own user lock");

    // A different lock type on the same file: 423 + the existing lock's
    // properties (files_lock `OwnerLockedException` parity).
    let req = with_lock(&auth, &[("X-User-Lock-Type", "1")]);
    let (status, body) = http(server.addr, "LOCK", file, &req, b"").await;
    assert_eq!(status, 423, "LOCK type conflict");
    assert!(
        String::from_utf8_lossy(&body).contains("<nc:lock>1</nc:lock>"),
        "existing lock properties on the 423"
    );

    // UNLOCK: 200 + every lock property emptied.
    let req = with_lock(&auth, &[]);
    let (status, body) = http(server.addr, "UNLOCK", file, &req, b"").await;
    assert_eq!(status, 200, "UNLOCK");
    assert!(
        String::from_utf8_lossy(&body).contains("<nc:lock/>"),
        "emptied nc:lock after unlock"
    );

    // UNLOCK with no lock: 412 (clients read that as "already unlocked").
    let req = with_lock(&auth, &[]);
    let (status, _) = http(server.addr, "UNLOCK", file, &req, b"").await;
    assert_eq!(status, 412, "UNLOCK without a lock");

    // An app lock blocks every writer (my-jcloud has no app-lock scope).
    let req = with_lock(&auth, &[("X-User-Lock-Type", "1")]);
    let (status, _) = http(server.addr, "LOCK", file, &req, b"").await;
    assert_eq!(status, 200, "app LOCK");

    let (status, _) = http(
        server.addr,
        "PUT",
        file,
        &[(auth.0.as_str(), auth.1.as_str())],
        b"v3",
    )
    .await;
    assert_eq!(status, 423, "PUT under app lock");

    let (status, _) = http(
        server.addr,
        "DELETE",
        file,
        &[(auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 423, "DELETE under app lock");

    let (status, _) = http(
        server.addr,
        "MOVE",
        file,
        &[
            (auth.0.as_str(), auth.1.as_str()),
            ("Destination", "/remote.php/dav/files/lockuser/moved.txt"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 423, "MOVE under app lock");

    // UNLOCK releases; writes work again.
    let req = with_lock(&auth, &[]);
    let (status, _) = http(server.addr, "UNLOCK", file, &req, b"").await;
    assert_eq!(status, 200, "UNLOCK app lock");
    let (status, _) = http(
        server.addr,
        "PUT",
        file,
        &[(auth.0.as_str(), auth.1.as_str())],
        b"v3",
    )
    .await;
    assert_eq!(status, 204, "PUT after unlock");

    // LOCK on a missing file: 404.
    let req = with_lock(&auth, &[]);
    let (status, _) = http(
        server.addr,
        "LOCK",
        "/remote.php/dav/files/lockuser/nope.txt",
        &req,
        b"",
    )
    .await;
    assert_eq!(status, 404, "LOCK missing file");

    // OPTIONS advertises the locking methods.
    let (status, headers, _) = http_with_headers(
        server.addr,
        "OPTIONS",
        "/remote.php/dav/files/lockuser/",
        &[(auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 200, "OPTIONS");
    let allow = header_value(&headers, "Allow").expect("Allow header");
    assert!(allow.contains("LOCK"), "Allow advertises LOCK: {allow}");
    assert!(allow.contains("UNLOCK"), "Allow advertises UNLOCK: {allow}");

    server._handle.abort();
}

/// D21: classic RFC 4918 `LOCK`/`UNLOCK` — `Lock-Timeout` parsing, `If`
/// lock-token conditionals (bare and parenthesized forms refresh when the
/// token matches the held lock; stale tokens 412), `d:lockdiscovery`
/// responses, and the unconditional UNLOCK when no `If` is present.
#[actix_web::test]
async fn dav_lock_classic_rfc4918() {
    let data_dir = temp_data_dir("dav-lock-classic");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _) = seed_user(&server, "lockclassic").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];
    let file = "/remote.php/dav/files/lockclassic/classic.txt";

    let (status, _) = http(server.addr, "PUT", file, &auth_slice, b"v1").await;
    assert_eq!(status, 201, "PUT seed");

    // The current etag, for the `If` precondition probes below.
    let (status, headers, _) = http_with_headers(server.addr, "GET", file, &auth_slice, b"").await;
    assert_eq!(status, 200, "GET");
    let etag = header_value(&headers, "ETag").expect("ETag header");

    // LOCK with `Lock-Timeout: Second-3600`: 201 + discovery + token.
    let (status, body) = http(
        server.addr,
        "LOCK",
        file,
        &[
            ("Lock-Timeout", "Second-3600"),
            (auth.0.as_str(), auth.1.as_str()),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 201, "classic LOCK create");
    let xml = String::from_utf8_lossy(&body);
    assert!(xml.contains("<d:lockdiscovery>"), "discovery: {xml}");
    assert!(
        xml.contains("<d:locktoken><d:href>files_lock/"),
        "token: {xml}"
    );
    assert!(
        xml.contains("<d:timeout>Second-3600</d:timeout>"),
        "timeout"
    );
    assert!(xml.contains("<d:depth>0</d:depth>"), "depth");
    let token = xml
        .split("<d:locktoken><d:href>")
        .nth(1)
        .and_then(|rest| rest.split("</d:href>").next())
        .expect("lock token href")
        .to_string();

    // Refresh with the bare RFC 4918 token conditional: the token matches
    // the held lock, the gate passes, and the refresh succeeds — 200 +
    // discovery carrying the same token.
    let if_token = format!("<{token}>");
    let (status, refresh_body) = http(
        server.addr,
        "LOCK",
        file,
        &[
            ("If", if_token.as_str()),
            (auth.0.as_str(), auth.1.as_str()),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 200, "token-only If refreshes the lock");
    let refresh_xml = String::from_utf8_lossy(&refresh_body);
    assert!(
        refresh_xml.contains("<d:lockdiscovery>"),
        "discovery: {refresh_xml}"
    );
    assert!(
        refresh_xml.contains(&token),
        "refresh keeps the same token: {refresh_xml}"
    );

    // The parenthesized token form (`(<token>)`) behaves identically.
    let if_token_paren = format!("(<{token}>)");
    let (status, _) = http(
        server.addr,
        "LOCK",
        file,
        &[
            ("If", if_token_paren.as_str()),
            (auth.0.as_str(), auth.1.as_str()),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 200, "parenthesized token If refreshes");

    // A stale token conditional 412s — the gate evaluates it against the
    // held lock, and the presented token is not the held one.
    let (status, _) = http(
        server.addr,
        "LOCK",
        file,
        &[
            ("If", "<files_lock/00000000-0000-0000-0000-000000000000>"),
            (auth.0.as_str(), auth.1.as_str()),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 412, "stale token If 412s");

    // Refresh with an etag-only `If`: the gate passes, but the token list
    // does not carry the lock token, so 423.
    let if_etag = format!("({etag})");
    let (status, _) = http(
        server.addr,
        "LOCK",
        file,
        &[("If", if_etag.as_str()), (auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 423, "etag-only If passes the gate, token missing");

    // UNLOCK with the token: 204.
    let (status, _) = http(
        server.addr,
        "UNLOCK",
        file,
        &[
            ("If", if_token.as_str()),
            (auth.0.as_str(), auth.1.as_str()),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 204, "classic UNLOCK with token");

    // UNLOCK again (no lock): 409.
    let (status, _) = http(
        server.addr,
        "UNLOCK",
        file,
        &[(auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 409, "UNLOCK without a lock");

    // Malformed `Lock-Timeout`: 400.
    let (status, _) = http(
        server.addr,
        "LOCK",
        file,
        &[
            ("Lock-Timeout", "Second-abc"),
            (auth.0.as_str(), auth.1.as_str()),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 400, "malformed Lock-Timeout");

    // `Lock-Timeout: Infinite` re-locks with no expiry.
    let (status, body) = http(
        server.addr,
        "LOCK",
        file,
        &[
            ("Lock-Timeout", "Infinite"),
            (auth.0.as_str(), auth.1.as_str()),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 201, "Infinite LOCK");
    assert!(
        String::from_utf8_lossy(&body).contains("<d:timeout>Infinite</d:timeout>"),
        "infinite timeout"
    );

    // UNLOCK with no `If` unlocks unconditionally (documented deviation).
    let (status, _) = http(
        server.addr,
        "UNLOCK",
        file,
        &[(auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 204, "unconditional UNLOCK");

    server._handle.abort();
}

/// D23: the suspend step of offboarding rejects the user's app password on
/// the WebDAV channel — the status gate applies to every auth channel.
#[actix_web::test]
async fn dav_offboarding_user_forbidden() {
    let data_dir = temp_data_dir("dav-offboarding");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "suspendme").await;
    let pool = db::init_pool(&server.data_dir).await.expect("second pool");
    // Suspend step: flip to `offboarding` (the offboard handler's status flip).
    sqlx::query("UPDATE users SET status = 'offboarding' WHERE id = ?")
        .bind(&user_id)
        .execute(&pool)
        .await
        .expect("suspend");
    let auth = basic(&username, &password);
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/remote.php/dav/files/{username}/hello.txt"),
        &[(auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 403, "offboarding user forbidden on DAV");
    let text = String::from_utf8_lossy(&body);
    assert!(
        text.contains("not active"),
        "body explains the gate: {text}"
    );

    // Re-enabling restores access (the file itself does not exist → 404,
    // which proves the auth gate let the request through).
    sqlx::query("UPDATE users SET status = 'active' WHERE id = ?")
        .bind(&user_id)
        .execute(&pool)
        .await
        .expect("re-enable");
    let (status, _) = http(
        server.addr,
        "GET",
        &format!("/remote.php/dav/files/{username}/hello.txt"),
        &[(auth.0.as_str(), auth.1.as_str())],
        b"",
    )
    .await;
    assert_eq!(status, 404, "active user reaches the resource");

    server._handle.abort();
}

/// Android IRL 2026-12-29 server-side fix set (R-1..R-7 + the EOL
/// version gate): locks the behaviours the official client actually
/// depends on — the walled-garden probe, the capabilities version and
/// `expire_date.enabled`/WCF nodes, the notifications/recommendations/
/// push-unregister stubs, the sharees OCS envelope, the share XML wire
/// shape + `path` filter, `GET shares/{id}`, and PUT parent
/// auto-indexing for version-gated (>= 32) clients.
#[actix_web::test]
async fn android_irl_2026_12_29_server_side_fixes() {
    let data_dir = temp_data_dir("android-irl");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, _user_id) = seed_user(&server, "androidirl").await;
    let auth = basic(&username, &password);
    let ocs_headers = vec![
        auth.clone(),
        ("OCS-APIRequest".to_string(), "true".to_string()),
    ];

    // R-1: the walled-garden probe answers `204 + empty body` —
    // anything else made the client cache "walled" and abort every
    // upload with NO_NETWORK_CONNECTION before a byte was sent.
    let (status, body) = http(
        server.addr,
        "GET",
        "/index.php/204",
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 204, "walled-garden probe");
    assert!(body.is_empty(), "the 204 body is empty");

    // EOL banner gate + R-2 + WCF: capabilities report a major the
    // clients consider supported, `expire_date.enabled` (the unguarded
    // client read that threw "Exception while getting capabilities"),
    // and the WCF node that keeps client-side filename restrictions on
    // at >= 32.
    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/cloud/capabilities?format=json",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200, "capabilities");
    let caps: serde_json::Value = serde_json::from_slice(&body).expect("caps json");
    let data = &caps["ocs"]["data"];
    assert_eq!(
        data["version"]["major"], 33,
        "the reported major clears the EOL banner"
    );
    let capabilities = &data["capabilities"];
    assert_eq!(
        capabilities["files_sharing"]["public"]["expire_date"]["enabled"],
        serde_json::Value::Bool(true),
        "expire_date.enabled is present (R-2)"
    );
    assert_eq!(
        capabilities["files"]["windows_compatible_filenames"],
        serde_json::Value::Bool(true),
        "the WCF node keeps filename restrictions on at >= 32"
    );

    // R-5: the notifications list answers 200 with an empty JSON array
    // (the client parses `ocs.data` with an unguarded getAsJsonArray).
    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/apps/notifications/api/v2/notifications?format=json",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200, "notifications list (R-5)");
    let v: serde_json::Value = serde_json::from_slice(&body).expect("notif json");
    assert_eq!(v["ocs"]["data"], serde_json::json!([]), "empty array data");

    // R-6: recommendations answer a disabled, empty feed.
    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/apps/recommendations/api/v1/recommendations?format=json",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200, "recommendations (R-6)");
    let v: serde_json::Value = serde_json::from_slice(&body).expect("rec json");
    assert_eq!(v["ocs"]["data"]["enabled"], serde_json::Value::Bool(false));
    assert_eq!(v["ocs"]["data"]["recommendations"], serde_json::json!([]));

    // R-7: push unregister answers 2xx (was a bare 405).
    let (status, _) = http(
        server.addr,
        "DELETE",
        "/ocs/v2.php/apps/notifications/api/v2/push?format=json",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200, "push unregister (R-7)");

    // R-3: sharees answer the OCS envelope with every array the client
    // reads unguarded present; the seeded user is an exact match.
    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/apps/files_sharing/api/v1/sharees?format=json&search=androidirl",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200, "sharees (R-3)");
    let v: serde_json::Value = serde_json::from_slice(&body).expect("sharees json");
    let data = &v["ocs"]["data"];
    for key in ["users", "groups", "remotes", "remote_groups"] {
        assert!(data[key].is_array(), "data.{key} array present");
    }
    for key in ["users", "groups", "remotes", "remote_groups", "emails"] {
        assert!(data["exact"][key].is_array(), "exact.{key} array present");
    }
    let users = data["exact"]["users"].as_array().expect("exact.users");
    assert!(
        users
            .iter()
            .any(|u| u["value"]["shareWith"] == serde_json::Value::String(username.clone())),
        "the seeded user is an exact match"
    );

    // R-4: the share wire shape. Index a file, create a link, then the
    // XML list carries the share as an <element> block, `GET
    // shares/{id}` answers 200 with the same block, and the `path`
    // filter excludes other files' shares.
    let (status, _) = http(
        server.addr,
        "PUT",
        &format!("/remote.php/dav/files/{username}/irl.txt"),
        std::slice::from_ref(&auth),
        b"irl",
    )
    .await;
    assert_eq!(status, 201, "PUT indexes the file");
    let form_headers = {
        let mut h = ocs_headers.clone();
        h.push((
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        ));
        h
    };
    let (status, _, body) = http_with_headers(
        server.addr,
        "POST",
        "/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json",
        &form_headers,
        b"path=irl.txt",
    )
    .await;
    assert_eq!(status, 200, "create share");
    let created: serde_json::Value = serde_json::from_slice(&body).expect("share json");
    let share_id = created["ocs"]["data"]["id"].as_i64().expect("share id");

    // The XML list (the client sends no format=json on this call).
    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/apps/files_sharing/api/v1/shares?path=irl.txt",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200, "shares list (XML)");
    let xml = String::from_utf8_lossy(&body);
    assert!(xml.contains("<element>"), "element block present: {xml}");
    assert!(
        xml.contains(&format!("<id>{share_id}</id>")),
        "share id in XML"
    );
    assert!(xml.contains("<share_type>3</share_type>"), "share type");
    assert!(xml.contains("<token>"), "token present");
    assert!(xml.contains("/s/"), "public URL present");

    // The path filter: a second file's share is excluded.
    let (status, _) = http(
        server.addr,
        "PUT",
        &format!("/remote.php/dav/files/{username}/other.txt"),
        std::slice::from_ref(&auth),
        b"other",
    )
    .await;
    assert_eq!(status, 201, "second file");
    let (status, _, _) = http_with_headers(
        server.addr,
        "POST",
        "/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json",
        &form_headers,
        b"path=other.txt",
    )
    .await;
    assert_eq!(status, 200, "second share");
    let (status, body) = http(
        server.addr,
        "GET",
        "/ocs/v2.php/apps/files_sharing/api/v1/shares?path=irl.txt",
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200, "filtered list");
    let xml = String::from_utf8_lossy(&body);
    assert_eq!(
        xml.matches("<element>").count(),
        1,
        "only the requested file's share: {xml}"
    );

    // GET shares/{id} answers 200 with the element block (was 405).
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/ocs/v2.php/apps/files_sharing/api/v1/shares/{share_id}"),
        &ocs_headers,
        b"",
    )
    .await;
    assert_eq!(status, 200, "GET shares/{{id}} (R-4)");
    let xml = String::from_utf8_lossy(&body);
    assert!(xml.contains("<element>"), "element block: {xml}");
    assert!(xml.contains(&format!("<id>{share_id}</id>")));

    // The >= 32 client path: a PUT into a never-created nested path
    // auto-indexes the parents, so listings see the new hierarchy
    // (the client skips its MKCOL chain at this version).
    let (status, _) = http(
        server.addr,
        "PUT",
        &format!("/remote.php/dav/files/{username}/deep/nested/irl2.txt"),
        std::slice::from_ref(&auth),
        b"deep",
    )
    .await;
    assert_eq!(status, 201, "PUT creates parents");
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        &format!("/remote.php/dav/files/{username}/deep/"),
        &[("Depth".to_string(), "1".to_string()), auth.clone()],
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND deep/");
    let xml = String::from_utf8_lossy(&body);
    assert!(
        xml.contains("nested"),
        "auto-created folder is listed: {xml}"
    );
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        &format!("/remote.php/dav/files/{username}/deep/nested/"),
        &[("Depth".to_string(), "1".to_string()), auth.clone()],
        b"",
    )
    .await;
    assert_eq!(status, 207, "PROPFIND deep/nested/");
    let xml = String::from_utf8_lossy(&body);
    assert!(xml.contains("irl2.txt"), "uploaded file is listed: {xml}");
    let (status, body) = http(
        server.addr,
        "PROPFIND",
        &format!("/remote.php/dav/files/{username}/deep/nested/"),
        &[("Depth".to_string(), "0".to_string()), auth.clone()],
        b"",
    )
    .await;
    assert_eq!(
        status, 207,
        "PROPFIND deep/nested/ answers on the indexed target row"
    );
    let xml = String::from_utf8_lossy(&body);
    assert!(
        xml.contains("fileid"),
        "the auto-indexed target carries an oc:fileid: {xml}"
    );

    server._handle.abort();
}
