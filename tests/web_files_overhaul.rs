//! Standalone integration harness for the Agent A (files) overhaul.
//!
//! Copy of the `tests/web_ui.rs` harness (raw-TCP client, header auth,
//! temp data dirs) kept in its own file so both agents' test files compile
//! and run independently; Phase 2 wires the new routes into `src/main.rs`.

// Helpers for the later overhaul tasks (A2+) land here before their first
// test uses them; keep the file warning-clean in the meantime.
#![allow(dead_code)]

use std::{net::SocketAddr, path::PathBuf};

use actix_web::{App, HttpServer, web};
use my_jcloud::{auth, config, db, web as ui};
use tempfile::{Builder, TempDir};

fn temp_data_dir(name: &str) -> TempDir {
    Builder::new()
        .prefix(&format!("my-jcloud-web-{name}-"))
        .tempdir()
        .expect("create temp data dir")
}

/// Dependency-free HTTP client over raw TCP.
async fn http<K: AsRef<str>, V: AsRef<str>>(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(K, V)],
    body: &[u8],
) -> (u16, Vec<u8>) {
    let raw = http_raw(addr, method, path, headers, body).await;
    let status = raw
        .split("\r\n")
        .next()
        .expect("status line")
        .split_whitespace()
        .nth(1)
        .unwrap_or("0")
        .parse::<u16>()
        .unwrap_or(0);
    let sep = raw.find("\r\n\r\n").map(|i| i + 4).unwrap_or(raw.len());
    (status, raw.as_bytes()[sep..].to_vec())
}

/// Same as [`http`] but returns the full raw response (headers included),
/// for asserting on `Location` / `Set-Cookie` headers.
async fn http_raw<K: AsRef<str>, V: AsRef<str>>(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(K, V)],
    body: &[u8],
) -> String {
    String::from_utf8_lossy(&http_raw_bytes(addr, method, path, headers, body).await).into_owned()
}

/// Byte-level variant of [`http_raw`]: the full response including headers,
/// for asserting on binary payloads (e.g. thumbnail JPEGs).
async fn http_raw_bytes<K: AsRef<str>, V: AsRef<str>>(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(K, V)],
    body: &[u8],
) -> Vec<u8> {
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
    response
}

/// Extract the `Set-Cookie` header value for the session cookie, if any.
fn set_cookie(raw: &str) -> Option<String> {
    raw.lines()
        .find(|line| line.to_lowercase().starts_with("set-cookie:"))
        .and_then(|line| line.split_once(':').map(|(_, v)| v.trim().to_string()))
}

/// Extract the `Location` header value, if any.
fn location(raw: &str) -> Option<String> {
    raw.lines()
        .find(|line| line.to_lowercase().starts_with("location:"))
        .and_then(|line| line.split_once(':').map(|(_, v)| v.trim().to_string()))
}

struct TestServer {
    addr: SocketAddr,
    data_dir: PathBuf,
    _handle: tokio::task::JoinHandle<std::io::Result<()>>,
}

async fn spawn_server(data_dir: PathBuf) -> TestServer {
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.clone();
    // The tests simulate the Caddy + Authelia deployment: header auth must
    // be explicitly enabled now that it defaults to off (SEC-ARCH #4).
    cfg.auth.proxy_mode = true;
    cfg.server.external_url = "http://jcloud.test".to_string();
    auth::sessions::ensure_secret(&mut cfg).expect("session secret");
    let pool = db::init_pool(&data_dir).await.expect("init pool");
    let login_throttle = auth::rate_limit::LoginThrottle::default();

    let server = HttpServer::new(move || {
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(cfg.clone()))
            .app_data(web::Data::new(login_throttle.clone()))
            .service(my_jcloud::api::status::healthz)
            .service(
                web::resource("/").route(web::get().to(|| async { web::Redirect::to("/files") })),
            )
            .service(
                web::resource("/login")
                    .route(web::get().to(ui::login::show))
                    .route(web::post().to(ui::login::submit)),
            )
            .service(
                web::resource("/logout")
                    .route(web::get().to(ui::login::logout))
                    .route(web::post().to(ui::login::logout)),
            )
            .service(web::resource("/files").route(web::get().to(ui::files::list)))
            .service(web::resource("/files/download").route(web::get().to(ui::files::download)))
            .service(web::resource("/files/thumb").route(web::get().to(ui::files::thumb)))
            .service(
                web::resource("/files/details").route(web::get().to(ui::files::details_fragment)),
            )
            .service(web::resource("/files/mkdir").route(web::post().to(ui::files::mkdir)))
            .service(web::resource("/files/upload").route(web::post().to(ui::files::upload)))
            .service(web::resource("/files/rename").route(web::post().to(ui::files::rename)))
            .service(web::resource("/files/move").route(web::post().to(ui::files::move_entry)))
            .service(web::resource("/files/compress").route(web::post().to(ui::files::compress)))
            .service(web::resource("/files/delete").route(web::post().to(ui::files::delete)))
            .service(web::resource("/files/trash").route(web::get().to(ui::trashbin::trash)))
            .service(
                web::resource("/files/trash/restore").route(web::post().to(ui::trashbin::restore)),
            )
            .service(web::resource("/files/trash/purge").route(web::post().to(ui::trashbin::purge)))
            .service(web::resource("/files/trash/empty").route(web::post().to(ui::trashbin::empty)))
            .service(web::resource("/files/share").route(web::post().to(ui::files::create_share)))
            .service(
                web::resource("/files/share-dismiss")
                    .route(web::post().to(ui::files::dismiss_share)),
            )
            .service(web::resource("/files/tree").route(web::get().to(ui::files::tree_json)))
            .service(web::resource("/files/meta").route(web::get().to(ui::files::meta_json)))
            .service(
                web::resource("/files/edit")
                    .app_data(
                        web::FormConfig::default().limit(my_jcloud::web::files::EDIT_FORM_MAX_BODY),
                    )
                    .route(web::get().to(ui::files::edit_form))
                    .route(web::post().to(ui::files::edit_save)),
            )
            .service(
                web::resource("/files/share-delete").route(web::post().to(ui::files::delete_share)),
            )
            .service(
                web::resource("/s/{token}")
                    .route(web::get().to(ui::share::show))
                    .route(web::post().to(ui::share::show)),
            )
            .service(web::resource("/s/{token}/children").route(web::get().to(ui::share::children)))
            .service(
                web::resource("/s/{token}/download")
                    .route(web::get().to(ui::share::download))
                    .route(web::post().to(ui::share::download)),
            )
            .service(
                web::resource("/s/{token}/download.zip")
                    .route(web::get().to(ui::share::download_zip)),
            )
            .service(web::resource("/settings").route(web::get().to(ui::settings::show)))
            .service(
                web::resource("/settings/app-password")
                    .route(web::post().to(ui::settings::create_app_password)),
            )
            .service(
                web::resource("/settings/password")
                    .route(web::post().to(ui::settings::change_password)),
            )
            .service(
                web::resource("/settings/profile")
                    .route(web::post().to(ui::settings::save_profile)),
            )
            .service(
                web::resource("/settings/ssh-key").route(web::post().to(ui::settings::add_ssh_key)),
            )
            .service(
                web::resource("/settings/ssh-key-delete")
                    .route(web::post().to(ui::settings::delete_ssh_key)),
            )
            .service(
                web::resource("/settings/share-delete")
                    .route(web::post().to(ui::settings::share_delete)),
            )
            .service(
                web::resource("/settings/app-password-delete")
                    .route(web::post().to(ui::settings::delete_app_password)),
            )
            .service(
                web::resource("/settings/app-password-rotate")
                    .route(web::post().to(ui::settings::rotate_app_password)),
            )
            .service(web::resource("/admin").route(web::get().to(ui::admin::dashboard)))
            .service(
                web::resource("/admin/edit")
                    .route(web::get().to(ui::admin::edit_user_form))
                    .route(web::post().to(ui::admin::edit_user_save)),
            )
            .service(web::resource("/admin/user").route(web::post().to(ui::admin::create_user)))
            .service(
                web::resource("/admin/password").route(web::post().to(ui::admin::set_password)),
            )
            .service(
                web::resource("/admin/share-delete").route(web::post().to(ui::admin::share_delete)),
            )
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

/// Header auth for a member of the configured admin group. Role now follows
/// `admin_group` membership on every header login (SEC-ARCH #4), so an admin
/// authenticating without the group would be demoted; real Authelia always
/// injects `Remote-Groups`, and these tests simulate that deployment.
fn admin_headers(user: &str, email: &str) -> Vec<(String, String)> {
    let mut h = headers(user, email);
    h.push(("Remote-Groups".to_string(), "jcloud-admins".to_string()));
    h
}

fn form_body(pairs: &[(&str, &str)]) -> Vec<u8> {
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
        .into_bytes()
}

/// JSON + JSON-Accept headers: the `/files/move` endpoint answers with JSON
/// (not the rendered files page) when the client asks for it.
fn json_headers(user: &str, email: &str) -> Vec<(String, String)> {
    vec![
        ("Remote-User".to_string(), user.to_string()),
        ("Remote-Email".to_string(), email.to_string()),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

/// Multipart upload request (dir field + one file), mirroring the
/// `file_browser_flow` upload in `tests/web_ui.rs`.
fn upload_request(
    user: &str,
    dir: &str,
    filename: &str,
    content: &[u8],
) -> (Vec<(String, String)>, Vec<u8>) {
    let boundary = "----jcloudtestboundary";
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"dir\"\r\n\r\n{dir}\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: text/plain\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let headers = vec![
        ("Remote-User".to_string(), user.to_string()),
        (
            "Content-Type".to_string(),
            format!("multipart/form-data; boundary={boundary}"),
        ),
    ];
    (headers, body)
}

// ---- A1: POST /files/move -------------------------------------------------

/// Moving a file across directories updates disk + the SQLite index, and the
/// public share, internal share and album membership attached to it survive
/// (re-pointed at the new `file_id`, not deleted by the metadata cascade).
#[actix_web::test]
async fn move_file_across_dirs_updates_disk_db_and_preserves_shares() {
    let data_dir = temp_data_dir("move-file");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("mover", "mover@example.com");
    let files = data_dir.path().join("users/mover/files");

    for name in ["Reports", "Archive"] {
        let (status, _) = http(
            server.addr,
            "POST",
            "/files/mkdir",
            &h,
            &form_body(&[("dir", ""), ("name", name)]),
        )
        .await;
        assert_eq!(status, 200, "mkdir {name}");
    }

    let (uh, ubody) = upload_request("mover", "Reports", "quarter.txt", b"Q3 numbers");
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload");

    // Public share on the file.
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
        .expect("share token");
    let user_id: String = sqlx::query_scalar("SELECT id FROM users WHERE username = 'mover'")
        .fetch_one(&pool)
        .await
        .expect("user id");
    let old_file_id: i64 = sqlx::query_scalar(
        "SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = 'Reports/quarter.txt'",
    )
    .bind(&user_id)
    .fetch_one(&pool)
    .await
    .expect("file row");

    // Internal share + album membership, created directly via SQL because
    // the A6 endpoints land later in this overhaul.
    sqlx::query(
        "INSERT INTO internal_shares \
         (id, owner_user_id, file_id, target_type, target_id, permission, created_at) \
         VALUES ('isnap-1', ?, ?, 'user', ?, 'read', '2026-12-27T00:00:00Z')",
    )
    .bind(&user_id)
    .bind(old_file_id)
    .bind(&user_id)
    .execute(&pool)
    .await
    .expect("internal share insert");
    sqlx::query(
        "INSERT INTO photos_albums (id, user_id, name, created_at) \
                 VALUES (1, ?, 'Trip', '2026-12-27T00:00:00Z')",
    )
    .bind(&user_id)
    .execute(&pool)
    .await
    .expect("album insert");
    sqlx::query(
        "INSERT INTO photos_album_members (album_id, file_id, added_at) \
         VALUES (1, ?, '2026-12-27T00:00:00Z')",
    )
    .bind(old_file_id)
    .execute(&pool)
    .await
    .expect("member insert");

    // Move the file (JSON body; the endpoint answers with JSON).
    let (status, body) = http(
        server.addr,
        "POST",
        "/files/move",
        &json_headers("mover", "mover@example.com"),
        br#"{"src":"Reports/quarter.txt","dest_dir":"Archive"}"#,
    )
    .await;
    assert_eq!(status, 200, "move");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("json response");
    assert_eq!(value["ok"], serde_json::json!(true));
    assert_eq!(value["from"], "Reports/quarter.txt");
    assert_eq!(value["to"], "Archive/quarter.txt");

    // Disk: the file lives at the new path.
    assert!(files.join("Archive/quarter.txt").is_file(), "moved on disk");
    assert!(
        !files.join("Reports/quarter.txt").exists(),
        "old path gone from disk"
    );

    // Index: the metadata row moved with it, under a fresh file_id.
    let new_file_id: i64 = sqlx::query_scalar(
        "SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = 'Archive/quarter.txt'",
    )
    .bind(&user_id)
    .fetch_one(&pool)
    .await
    .expect("new file row");
    assert_ne!(new_file_id, old_file_id, "re-indexed under a new file_id");
    let stale: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM files_metadata WHERE user_id = ? AND rel_path = 'Reports/quarter.txt'",
    )
    .bind(&user_id)
    .fetch_one(&pool)
    .await
    .expect("stale count");
    assert_eq!(stale, 0, "old metadata row removed");

    // Public share survived and resolves to the moved file.
    let share_file_id: i64 =
        sqlx::query_scalar("SELECT file_id FROM public_shares WHERE token = ?")
            .bind(&token)
            .fetch_one(&pool)
            .await
            .expect("share row after move");
    assert_eq!(share_file_id, new_file_id, "public share re-pointed");
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{token}/download"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "share download after move");
    assert_eq!(body, b"Q3 numbers");

    // Internal share survived and was re-pointed.
    let internal_file_id: i64 =
        sqlx::query_scalar("SELECT file_id FROM internal_shares WHERE id = 'isnap-1'")
            .fetch_one(&pool)
            .await
            .expect("internal share after move");
    assert_eq!(internal_file_id, new_file_id, "internal share re-pointed");

    // Album membership survived and was re-pointed.
    let member_file_id: i64 =
        sqlx::query_scalar("SELECT file_id FROM photos_album_members WHERE album_id = 1")
            .fetch_one(&pool)
            .await
            .expect("membership after move");
    assert_eq!(member_file_id, new_file_id, "membership re-pointed");
}

/// Moving a directory into itself or one of its own descendants is a 400;
/// moving into the current parent is a 200 no-op (`unchanged: true`).
#[actix_web::test]
async fn move_dir_into_self_or_descendant_400() {
    let data_dir = temp_data_dir("move-descendant");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("mover", "mover@example.com");
    let jh = json_headers("mover", "mover@example.com");

    for (dir, name) in [("", "Proj"), ("Proj", "Sub")] {
        let (status, _) = http(
            server.addr,
            "POST",
            "/files/mkdir",
            &h,
            &form_body(&[("dir", dir), ("name", name)]),
        )
        .await;
        assert_eq!(status, 200, "mkdir {dir}/{name}");
    }

    // Into itself.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/move",
        &jh,
        br#"{"src":"Proj","dest_dir":"Proj"}"#,
    )
    .await;
    assert_eq!(status, 400, "move into itself");

    // Into its own descendant.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/move",
        &jh,
        br#"{"src":"Proj","dest_dir":"Proj/Sub"}"#,
    )
    .await;
    assert_eq!(status, 400, "move into descendant");

    // Nothing moved on disk.
    let files = data_dir.path().join("users/mover/files");
    assert!(files.join("Proj/Sub").is_dir(), "subtree untouched");

    // Into the current parent: a 200 no-op.
    let (status, body) = http(
        server.addr,
        "POST",
        "/files/move",
        &jh,
        br#"{"src":"Proj/Sub","dest_dir":"Proj"}"#,
    )
    .await;
    assert_eq!(status, 200, "move into current parent");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("json response");
    assert_eq!(value["ok"], serde_json::json!(true));
    assert_eq!(value["unchanged"], serde_json::json!(true));
    assert_eq!(value["rel"], "Proj/Sub");
    assert!(files.join("Proj/Sub").is_dir(), "still on disk");
}

/// A name collision at the destination is a 409 (form-encoded body this
/// time — the endpoint accepts both transports).
#[actix_web::test]
async fn move_collision_409() {
    let data_dir = temp_data_dir("move-collision");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("mover", "mover@example.com");
    let files = data_dir.path().join("users/mover/files");

    for name in ["A", "B"] {
        let (status, _) = http(
            server.addr,
            "POST",
            "/files/mkdir",
            &h,
            &form_body(&[("dir", ""), ("name", name)]),
        )
        .await;
        assert_eq!(status, 200, "mkdir {name}");
    }
    for dir in ["A", "B"] {
        let (uh, ubody) = upload_request("mover", dir, "f.txt", b"content");
        let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
        assert_eq!(status, 200, "upload into {dir}");
    }

    let (status, _) = http(
        server.addr,
        "POST",
        "/files/move",
        &h,
        &form_body(&[("src", "A/f.txt"), ("dest_dir", "B")]),
    )
    .await;
    assert_eq!(status, 409, "collision");

    // Both files still on disk.
    assert!(files.join("A/f.txt").is_file());
    assert!(files.join("B/f.txt").is_file());
}

/// `..` segments in `src` or `dest_dir` are 400s, an empty `src` (moving the
/// files root) is a 400, and a missing source is a 404.
#[actix_web::test]
async fn move_traversal_400() {
    let data_dir = temp_data_dir("move-traversal");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("mover", "mover@example.com");
    let jh = json_headers("mover", "mover@example.com");

    let (status, _) = http(
        server.addr,
        "POST",
        "/files/mkdir",
        &h,
        &form_body(&[("dir", ""), ("name", "Reports")]),
    )
    .await;
    assert_eq!(status, 200, "mkdir");

    // ".." in the source.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/move",
        &jh,
        br#"{"src":"../secret","dest_dir":""}"#,
    )
    .await;
    assert_eq!(status, 400, "traversal in src");

    // ".." in the destination.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/move",
        &jh,
        br#"{"src":"Reports","dest_dir":"../.."}"#,
    )
    .await;
    assert_eq!(status, 400, "traversal in dest_dir");

    // Empty source: the files root cannot move.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/move",
        &jh,
        br#"{"src":"","dest_dir":"Reports"}"#,
    )
    .await;
    assert_eq!(status, 400, "empty src");

    // Missing source: 404, not 400.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/move",
        &jh,
        br#"{"src":"Ghost","dest_dir":""}"#,
    )
    .await;
    assert_eq!(status, 404, "missing src");

    // The jail is intact.
    let files = data_dir.path().join("users/mover/files");
    assert!(files.join("Reports").is_dir());
}

// ---- A2: POST /files/compress ----------------------------------------------

/// Decompress a gzip payload (used to validate `.gz`/`.tar.gz` bodies).
fn gunzip(bytes: &[u8]) -> Vec<u8> {
    use std::io::Read;
    let mut decoder = flate2::read::GzDecoder::new(bytes);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).expect("gunzip");
    out
}

/// Pseudo-random, effectively incompressible bytes of `len` bytes.
fn noisy_bytes(len: usize) -> Vec<u8> {
    (0..len as u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect()
}

/// A single file compresses to a sibling `.gz` whose payload round-trips to
/// the original content (task A2, plan: file -> `.gz`).
#[actix_web::test]
async fn compress_file_produces_valid_gz() {
    let data_dir = temp_data_dir("compress-file");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let jh = json_headers("compressor", "compressor@example.com");

    let (uh, ubody) = upload_request("compressor", "", "a.txt", b"hello compress world");
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload");

    let (status, body) = http(
        server.addr,
        "POST",
        "/files/compress",
        &jh,
        br#"{"path":"a.txt"}"#,
    )
    .await;
    assert_eq!(status, 200, "compress file");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json body");
    assert_eq!(json["ok"], true);
    assert_eq!(json["archive_rel"], "a.txt.gz");
    let size = json["size"].as_i64().expect("size");
    assert!(size > 0, "archive size reported");

    // The archive exists on disk and gunzips back to the original content.
    let archive = data_dir.path().join("users/compressor/files/a.txt.gz");
    let raw = std::fs::read(&archive).expect("read archive");
    assert_eq!(raw.len() as i64, size, "reported size matches disk");
    assert_eq!(gunzip(&raw), b"hello compress world".to_vec());
    // The source is untouched.
    assert!(
        data_dir
            .path()
            .join("users/compressor/files/a.txt")
            .is_file()
    );
}

/// A directory compresses to a sibling `.tar.gz` containing every entry with
/// its original content (task A2, plan: directory -> `.tar.gz`).
#[actix_web::test]
async fn compress_dir_produces_valid_tar_gz() {
    let data_dir = temp_data_dir("compress-dir");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let jh = json_headers("compressor", "compressor@example.com");
    let h = headers("compressor", "compressor@example.com");

    let (status, _) = http(
        server.addr,
        "POST",
        "/files/mkdir",
        &h,
        &form_body(&[("dir", ""), ("name", "Proj")]),
    )
    .await;
    assert_eq!(status, 200, "mkdir");

    for (name, content) in [("a.txt", &b"alpha"[..]), ("sub/b.txt", &b"beta"[..])] {
        let (uh, ubody) = upload_request("compressor", "Proj", name, content);
        let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
        assert_eq!(status, 200, "upload {name}");
    }

    let (status, body) = http(
        server.addr,
        "POST",
        "/files/compress",
        &jh,
        br#"{"path":"Proj"}"#,
    )
    .await;
    assert_eq!(status, 200, "compress dir");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json body");
    assert_eq!(json["archive_rel"], "Proj.tar.gz");

    let archive = data_dir.path().join("users/compressor/files/Proj.tar.gz");
    let tarball = gunzip(&std::fs::read(&archive).expect("read archive"));

    // Extract and verify every entry.
    use std::io::Read;
    let mut archive = tar::Archive::new(std::io::Cursor::new(tarball));
    let mut entries: std::collections::HashMap<String, Vec<u8>> = Default::default();
    for entry in archive.entries().expect("tar entries") {
        let mut entry = entry.expect("tar entry");
        let path = entry.path().expect("entry path").display().to_string();
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf).expect("read entry");
        entries.insert(path, buf);
    }
    assert!(entries.contains_key("Proj"), "directory entry present");
    assert_eq!(
        entries.get("Proj/a.txt").map(|v| v.as_slice()),
        Some(&b"alpha"[..])
    );
    assert_eq!(
        entries.get("Proj/sub/b.txt").map(|v| v.as_slice()),
        Some(&b"beta"[..])
    );
}

/// Compressing into a full quota answers 507, leaves the source intact and
/// does not leak the reserved delta (task A2, plan: quota 507).
#[actix_web::test]
async fn compress_respects_quota_507() {
    let data_dir = temp_data_dir("compress-quota");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let jh = json_headers("compressor", "compressor@example.com");

    // First request auto-creates the user, then shrink the quota.
    let (status, _) = http(server.addr, "GET", "/files", &jh, &[]).await;
    assert_eq!(status, 200, "trigger user creation");
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    sqlx::query("UPDATE users SET quota_bytes = 1100 WHERE username = 'compressor'")
        .execute(&pool)
        .await
        .expect("shrink quota");

    // A 1000-byte incompressible file fits (used 1000 <= 1100)...
    let content = noisy_bytes(1000);
    let (uh, ubody) = upload_request("compressor", "", "big.bin", &content);
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload big.bin");

    // ...but its gzip (>= 1000 bytes) cannot fit the remaining 100 bytes.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/compress",
        &jh,
        br#"{"path":"big.bin"}"#,
    )
    .await;
    assert_eq!(status, 507, "quota exceeded");

    // No archive, no leaked temp file, and the used-bytes delta rolled back.
    let files = data_dir.path().join("users/compressor/files");
    assert!(!files.join("big.bin.gz").exists(), "no archive published");
    assert!(files.join("big.bin").is_file(), "source intact");
    let temps: Vec<_> = std::fs::read_dir(&files)
        .expect("read dir")
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(temps.is_empty(), "no temp leak: {temps:?}");
    let used: i64 =
        sqlx::query_scalar("SELECT used_bytes FROM users WHERE username = 'compressor'")
            .fetch_one(&pool)
            .await
            .expect("used bytes");
    assert_eq!(used, 1000, "quota delta rolled back");
}

/// A second compress of the same entry collides 409; `..` is rejected 400;
/// a missing path is 404 (task A2 error contract).
#[actix_web::test]
async fn compress_collision_409_and_bad_paths() {
    let data_dir = temp_data_dir("compress-collision");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let jh = json_headers("compressor", "compressor@example.com");
    let h = headers("compressor", "compressor@example.com");

    let (uh, ubody) = upload_request("compressor", "", "c.txt", b"collide me");
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload");

    // First compress via the urlencoded form body: 200, HTML re-render.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/compress",
        &h,
        &form_body(&[("path", "c.txt")]),
    )
    .await;
    assert_eq!(status, 200, "form compress");

    // Second compress (JSON body) collides with the existing c.txt.gz.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/compress",
        &jh,
        br#"{"path":"c.txt"}"#,
    )
    .await;
    assert_eq!(status, 409, "collision");

    // `..` segments: 400, not a jail escape.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/compress",
        &jh,
        br#"{"path":"../evil"}"#,
    )
    .await;
    assert_eq!(status, 400, "traversal");

    // Missing entry: 404.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/compress",
        &jh,
        br#"{"path":"Ghost"}"#,
    )
    .await;
    assert_eq!(status, 404, "missing path");
}
