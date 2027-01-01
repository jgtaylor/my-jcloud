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

/// Byte-safe variant of [`http`]: [`http_raw`] round-trips through
/// `String::from_utf8_lossy`, which rewrites invalid UTF-8 (every binary
/// download) into U+FFFD. Use this for payloads that must survive intact.
async fn http_bytes<K: AsRef<str>, V: AsRef<str>>(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(K, V)],
    body: &[u8],
) -> (u16, Vec<u8>) {
    let raw = http_raw_bytes(addr, method, path, headers, body).await;
    let status = String::from_utf8_lossy(&raw)
        .split("\r\n")
        .next()
        .expect("status line")
        .split_whitespace()
        .nth(1)
        .unwrap_or("0")
        .parse::<u16>()
        .unwrap_or(0);
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .unwrap_or(raw.len());
    (status, raw[sep..].to_vec())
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
    // Deterministic WOPI signing secret so integration tests can mint
    // tokens the running server verifies (task A5).
    let wopi_key_field = &mut cfg.integrations.collabora_wopi_secret;
    *wopi_key_field = wopi_signing_key();
    auth::sessions::ensure_secret(&mut cfg).expect("session secret");
    let pool = db::init_pool(&data_dir).await.expect("init pool");
    let login_throttle = auth::rate_limit::LoginThrottle::default();
    let wopi_state = my_jcloud::wopi::WopiState::new();

    let server = HttpServer::new(move || {
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(cfg.clone()))
            .app_data(web::Data::new(login_throttle.clone()))
            .app_data(web::Data::new(wopi_state.clone()))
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
            .service(web::resource("/files/compress").route(web::post().to(ui::files::compress)))
            .service(
                web::resource("/files/office-preview")
                    .route(web::get().to(ui::files::office_preview)),
            )
            .service(
                web::resource("/files/image-edit").route(web::post().to(ui::files::image_edit)),
            )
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
            // A6: internal sharing + shared-with-me.
            .service(
                web::resource("/files/share-targets")
                    .route(web::get().to(ui::files::share_targets)),
            )
            .service(web::resource("/files/shares-for").route(web::get().to(ui::files::shares_for)))
            .service(
                web::resource("/files/share-internal")
                    .route(web::post().to(ui::files::share_internal)),
            )
            .service(
                web::resource("/files/share-internal/revoke")
                    .route(web::post().to(ui::files::revoke_internal_share)),
            )
            .service(web::resource("/files/shared").route(web::get().to(ui::files::shared_with_me)))
            .service(
                web::resource("/files/shared/download")
                    .route(web::get().to(ui::files::shared_download)),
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
            .service(web::resource("/s/{token}/upload").route(web::post().to(ui::share::upload)))
            .service(web::resource("/settings").route(web::get().to(ui::settings::show)))
            .service(web::resource("/help").route(web::get().to(ui::help::show)))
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
            .service(
                web::resource("/files/wopi/open")
                    .route(web::get().to(my_jcloud::wopi::handlers::wopi_open)),
            )
            .service(
                web::resource("/files/wopi/status")
                    .route(web::get().to(my_jcloud::wopi::handlers::wopi_status)),
            )
            .service(
                web::resource("/wopi/files/{file_id}")
                    .route(web::get().to(my_jcloud::wopi::handlers::check_file_info))
                    .route(web::post().to(my_jcloud::wopi::handlers::lock_op)),
            )
            .service(
                web::resource("/wopi/files/{file_id}/contents")
                    .route(web::get().to(my_jcloud::wopi::handlers::get_file))
                    .route(web::post().to(my_jcloud::wopi::handlers::put_file)),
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

// ---- A3: GET /files/office-preview -----------------------------------------

/// Build a minimal stored (uncompressed) ZIP in memory from `(name, bytes)`
/// entries — enough structure for the OOXML/ODF extractors.
fn zip_fixture(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::{Cursor, Write};
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let options: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, content) in entries {
            writer.start_file(*name, options).expect("start_file");
            writer.write_all(content).expect("write entry");
        }
        writer.finish().expect("finish zip");
    }
    cursor.into_inner()
}

const DOCX_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello </w:t></w:r><w:r><w:t>World</w:t></w:r></w:p><w:p><w:r><w:t>Second paragraph</w:t></w:r></w:p></w:body></w:document>"#;

/// A .docx previews: runs inside a paragraph concatenate, paragraphs split
/// lines, and the Collabora flags report the unconfigured state (task A3).
#[actix_web::test]
async fn office_preview_docx_extracts_text() {
    let data_dir = temp_data_dir("office-docx");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let jh = json_headers("previewer", "previewer@example.com");

    let fixture = zip_fixture(&[("word/document.xml", DOCX_XML.as_bytes())]);
    let (uh, ubody) = upload_request("previewer", "", "report.docx", &fixture);
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload docx");

    let (status, body) = http(
        server.addr,
        "GET",
        "/files/office-preview?file=report.docx",
        &jh,
        &[],
    )
    .await;
    assert_eq!(status, 200, "office preview");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json body");
    assert_eq!(json["kind"], "office");
    assert_eq!(json["rel"], "report.docx");
    assert_eq!(json["truncated"], false);
    let snippet = json["snippet"].as_str().expect("snippet");
    assert!(
        snippet.contains("Hello World"),
        "runs concatenate: {snippet}"
    );
    assert!(
        snippet.contains("Second paragraph"),
        "paragraphs split lines: {snippet}"
    );
    // Unconfigured Collabora: greyed out consistently.
    assert_eq!(json["collabora_configured"], false);
    assert_eq!(json["collabora_online"], false);
    assert!(json["collabora_open_url"].is_null());
}

/// A .pptx previews slide by slide (task A3).
#[actix_web::test]
async fn office_preview_pptx_extracts_slide_text() {
    let data_dir = temp_data_dir("office-pptx");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let jh = json_headers("previewer", "previewer@example.com");

    let slide = |text: &str| {
        format!(
            r#"<?xml version="1.0"?><p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
        )
        .into_bytes()
    };
    let fixture = zip_fixture(&[
        ("ppt/slides/slide1.xml", &slide("First slide")),
        ("ppt/slides/slide2.xml", &slide("Second slide")),
    ]);
    let (uh, ubody) = upload_request("previewer", "", "deck.pptx", &fixture);
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload pptx");

    let (status, body) = http(
        server.addr,
        "GET",
        "/files/office-preview?file=deck.pptx",
        &jh,
        &[],
    )
    .await;
    assert_eq!(status, 200, "office preview");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json body");
    let snippet = json["snippet"].as_str().expect("snippet");
    assert!(snippet.contains("First slide"), "{snippet}");
    assert!(snippet.contains("Second slide"), "{snippet}");
}

/// A .xlsx previews with shared strings resolved and numeric cells rendered
/// (task A3).
#[actix_web::test]
async fn office_preview_xlsx_resolves_shared_strings() {
    let data_dir = temp_data_dir("office-xlsx");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let jh = json_headers("previewer", "previewer@example.com");

    let shared = r#"<?xml version="1.0"?><sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>alpha</t></si><si><t>beta</t></si></sst>"#;
    let sheet = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row><row r="2"><c r="A2"><v>42</v></c></row></sheetData></worksheet>"#;
    let fixture = zip_fixture(&[
        ("xl/sharedStrings.xml", shared.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
    ]);
    let (uh, ubody) = upload_request("previewer", "", "book.xlsx", &fixture);
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload xlsx");

    let (status, body) = http(
        server.addr,
        "GET",
        "/files/office-preview?file=book.xlsx",
        &jh,
        &[],
    )
    .await;
    assert_eq!(status, 200, "office preview");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json body");
    let snippet = json["snippet"].as_str().expect("snippet");
    assert!(
        snippet.lines().any(|l| l == "alpha\tbeta"),
        "shared strings resolved into a tab-separated row: {snippet}"
    );
    assert!(
        snippet.lines().any(|l| l.trim() == "42"),
        "numeric cell rendered: {snippet}"
    );
}

/// Guards: ODF `.odt` extracts `<text:p>`; the snippet cap reports
/// `truncated`; unsupported extensions and missing files get their proper
/// status codes (task A3).
#[actix_web::test]
async fn office_preview_guards_and_caps() {
    let data_dir = temp_data_dir("office-guards");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let jh = json_headers("previewer", "previewer@example.com");

    // ODF: content.xml <text:p>.
    let odt = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:p>ODF paragraph</text:p></office:text></office:body></office:document-content>"#;
    let fixture = zip_fixture(&[("content.xml", odt.as_bytes())]);
    let (uh, ubody) = upload_request("previewer", "", "note.odt", &fixture);
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload odt");
    let (status, body) = http(
        server.addr,
        "GET",
        "/files/office-preview?file=note.odt",
        &jh,
        &[],
    )
    .await;
    assert_eq!(status, 200, "odt preview");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert!(
        json["snippet"]
            .as_str()
            .expect("snippet")
            .contains("ODF paragraph"),
        "ODF text extracted"
    );

    // Line cap: 600 paragraphs -> truncated, at most 400 lines.
    let mut big = String::from(
        "<?xml version=\"1.0\"?><w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>",
    );
    for i in 0..600 {
        big.push_str(&format!("<w:p><w:r><w:t>Line {i}</w:t></w:r></w:p>"));
    }
    big.push_str("</w:body></w:document>");
    let fixture = zip_fixture(&[("word/document.xml", big.as_bytes())]);
    let (uh, ubody) = upload_request("previewer", "", "big.docx", &fixture);
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload big docx");
    let (status, body) = http(
        server.addr,
        "GET",
        "/files/office-preview?file=big.docx",
        &jh,
        &[],
    )
    .await;
    assert_eq!(status, 200, "big preview");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["truncated"], true, "line cap reports truncation");
    let snippet = json["snippet"].as_str().expect("snippet");
    assert!(snippet.lines().count() <= 400, "at most 400 lines");

    // Unsupported extension: 400.
    let (uh, ubody) = upload_request("previewer", "", "notes.txt", b"just text");
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload txt");
    let (status, _) = http(
        server.addr,
        "GET",
        "/files/office-preview?file=notes.txt",
        &jh,
        &[],
    )
    .await;
    assert_eq!(status, 400, "unsupported extension");

    // Missing file: 404.
    let (status, _) = http(
        server.addr,
        "GET",
        "/files/office-preview?file=Ghost.docx",
        &jh,
        &[],
    )
    .await;
    assert_eq!(status, 404, "missing file");
}

// ---- A4: POST /files/image-edit --------------------------------------------

/// Build a `w`x`h` solid-colour PNG fixture in memory.
fn png_fixture(w: u32, h: u32) -> Vec<u8> {
    use std::io::Cursor;
    let img = image::DynamicImage::new_rgba8(w, h);
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png)
        .expect("encode png fixture");
    buf.into_inner()
}

/// Rotate 90 in overwrite mode swaps the dimensions in place, bumps the
/// ETag and reports the same relative path (task A4).
#[actix_web::test]
async fn image_edit_rotate_overwrites_and_updates_etag() {
    let data_dir = temp_data_dir("image-rotate");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let jh = json_headers("editor", "editor@example.com");

    let (uh, ubody) = upload_request("editor", "", "photo.png", &png_fixture(4, 2));
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload png");

    let (status, body) = http(server.addr, "GET", "/files/meta?file=photo.png", &jh, &[]).await;
    assert_eq!(status, 200, "meta before");
    let etag_before: serde_json::Value = serde_json::from_slice(&body).expect("json");
    let etag_before = etag_before["etag"].as_str().expect("etag").to_string();

    let body = br#"{"file":"photo.png","rotate":90}"#;
    let (status, body) = http(server.addr, "POST", "/files/image-edit", &jh, body).await;
    assert_eq!(status, 200, "image edit");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["ok"], true);
    assert_eq!(json["dest_rel"], "photo.png");
    assert_eq!(json["saved_as_copy"], false);

    // The ETag moved.
    let (status, body) = http(server.addr, "GET", "/files/meta?file=photo.png", &jh, &[]).await;
    assert_eq!(status, 200, "meta after");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_ne!(
        json["etag"].as_str().expect("etag"),
        etag_before.as_str(),
        "ETag updated after overwrite"
    );

    // The stored image is now 2x4 (4x2 rotated clockwise).
    let (status, body) = http_bytes(
        server.addr,
        "GET",
        "/files/download?file=photo.png",
        &jh,
        &[],
    )
    .await;
    assert_eq!(status, 200, "download edited");
    let img = image::load_from_memory(&body).expect("decode edited png");
    assert_eq!((img.width(), img.height()), (2, 4), "rotated dimensions");
}

/// Crop + "Save as copy" writes a collision-safe `<stem>-edited.*` sibling
/// and leaves the original byte-for-byte intact (task A4).
#[actix_web::test]
async fn image_edit_crop_save_as_copy_preserves_original() {
    let data_dir = temp_data_dir("image-copy");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let jh = json_headers("editor", "editor@example.com");

    let (uh, ubody) = upload_request("editor", "", "photo.png", &png_fixture(4, 4));
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload png");
    let (status, body) = http(server.addr, "GET", "/files/meta?file=photo.png", &jh, &[]).await;
    assert_eq!(status, 200, "meta before");
    let before: serde_json::Value = serde_json::from_slice(&body).expect("json");
    let size_before = before["size"].as_i64().expect("size");

    let body =
        br#"{"file":"photo.png","crop":{"x":1,"y":1,"width":2,"height":2},"save_mode":"copy"}"#;
    let (status, body) = http(server.addr, "POST", "/files/image-edit", &jh, body).await;
    assert_eq!(status, 200, "image edit copy");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["dest_rel"], "photo-edited.png");
    assert_eq!(json["saved_as_copy"], true);

    // Original untouched.
    let (status, body) = http(server.addr, "GET", "/files/meta?file=photo.png", &jh, &[]).await;
    assert_eq!(status, 200, "meta original");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(
        json["size"].as_i64().expect("size"),
        size_before,
        "original size"
    );

    // The copy exists and is 2x2.
    let (status, body) = http_bytes(
        server.addr,
        "GET",
        "/files/download?file=photo-edited.png",
        &jh,
        &[],
    )
    .await;
    assert_eq!(status, 200, "download copy");
    let img = image::load_from_memory(&body).expect("decode copy");
    assert_eq!((img.width(), img.height()), (2, 2), "cropped dimensions");
}

/// An out-of-bounds crop is a 400 and writes nothing (task A4).
#[actix_web::test]
async fn image_edit_crop_oob_400() {
    let data_dir = temp_data_dir("image-oob");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let jh = json_headers("editor", "editor@example.com");

    let (uh, ubody) = upload_request("editor", "", "photo.png", &png_fixture(4, 4));
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload png");

    let body = br#"{"file":"photo.png","crop":{"x":3,"y":3,"width":4,"height":4}}"#;
    let (status, _) = http(server.addr, "POST", "/files/image-edit", &jh, body).await;
    assert_eq!(status, 400, "out-of-bounds crop");

    // No sibling was written.
    let (status, _) = http(
        server.addr,
        "GET",
        "/files/meta?file=photo-edited.png",
        &jh,
        &[],
    )
    .await;
    assert_eq!(status, 404, "no copy written");
}

/// A copy that does not fit the remaining quota answers 507, leaves the
/// original intact and writes no sibling (task A4).
#[actix_web::test]
async fn image_edit_quota_507() {
    let data_dir = temp_data_dir("image-quota");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let jh = json_headers("editor", "editor@example.com");

    let (uh, ubody) = upload_request("editor", "", "photo.png", &png_fixture(8, 8));
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload png");

    // Shrink the quota to 10 bytes above current usage.
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    sqlx::query("UPDATE users SET quota_bytes = used_bytes + 10 WHERE username = 'editor'")
        .execute(&pool)
        .await
        .expect("shrink quota");

    let body = br#"{"file":"photo.png","save_mode":"copy"}"#;
    let (status, _) = http(server.addr, "POST", "/files/image-edit", &jh, body).await;
    assert_eq!(status, 507, "quota exceeded");

    // Original intact, no sibling.
    let (status, _) = http(server.addr, "GET", "/files/meta?file=photo.png", &jh, &[]).await;
    assert_eq!(status, 200, "original intact");
    let (status, _) = http(
        server.addr,
        "GET",
        "/files/meta?file=photo-edited.png",
        &jh,
        &[],
    )
    .await;
    assert_eq!(status, 404, "no sibling written");
}

// ---------------------------------------------------------------------------
// Task A5 — Collabora Online / WOPI.
// ---------------------------------------------------------------------------

/// Must match `cfg.integrations.collabora_wopi_secret` in `spawn_server`.
fn wopi_signing_key() -> String {
    "wopi-integration-test-secret".to_string()
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("time")
        .as_secs()
}

/// Extract a response header value (case-insensitive) from a raw response.
fn header_of(raw: &str, name: &str) -> Option<String> {
    let lower = name.to_lowercase();
    raw.lines()
        .find(|line| line.to_lowercase().starts_with(&format!("{lower}:")))
        .and_then(|line| line.split_once(':').map(|(_, v)| v.trim().to_string()))
}

/// Status code of a raw HTTP response (first status line).
fn raw_status(raw: &str) -> u16 {
    raw.split("\r\n")
        .next()
        .expect("status line")
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("numeric status")
}

/// Typed empty header list: the `http` helpers are generic over header
/// tuple types, so a bare `&[]` cannot be inferred.
fn no_headers() -> Vec<(&'static str, &'static str)> {
    Vec::new()
}

/// WOPI callback URL carrying the access token as a query parameter.
fn wopi_url(base: &str, token: &str) -> String {
    let mut url = String::with_capacity(base.len() + 32);
    url.push_str(base);
    url.push_str("?access_token");
    url.push('=');
    url.push_str(token);
    url
}

fn mint_wopi_token(uid: &str, fid: i64, rw: bool, ttl_secs: u64) -> String {
    let payload = my_jcloud::wopi::tokens::WopiTokenPayload {
        uid: uid.to_string(),
        fid,
        rw,
        exp: now_unix() + ttl_secs,
    };
    my_jcloud::wopi::tokens::sign(&wopi_signing_key(), &payload)
}

async fn file_id_for(data_dir: &std::path::Path, rel: &str) -> i64 {
    let pool = db::init_pool(data_dir).await.expect("pool");
    sqlx::query_scalar::<_, i64>("SELECT file_id FROM files_metadata WHERE rel_path = ?")
        .bind(rel)
        .fetch_one(&pool)
        .await
        .expect("file row")
}

async fn user_id_for(data_dir: &std::path::Path, username: &str) -> String {
    let pool = db::init_pool(data_dir).await.expect("pool");
    sqlx::query_scalar::<_, String>("SELECT id FROM users WHERE username = ?")
        .bind(username)
        .fetch_one(&pool)
        .await
        .expect("user row")
}

/// Uploads `rel` for `user` and returns `(file_id, owner_user_id)`.
async fn seed_wopi_file(server: &TestServer, user: &str, rel: &str, bytes: &[u8]) -> (i64, String) {
    let (uh, ubody) = upload_request(user, "", rel, bytes);
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload {rel}");
    let fid = file_id_for(&server.data_dir, rel).await;
    let uid = user_id_for(&server.data_dir, user).await;
    (fid, uid)
}

/// `/files/wopi/status` answers the session user with the unconfigured
/// snapshot when no Collabora URL is set (task A5).
#[actix_web::test]
async fn wopi_status_reports_unconfigured() {
    let data_dir = temp_data_dir("wopi-status");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let jh = json_headers("wopiuser", "wopi@example.com");

    let (status, body) = http(server.addr, "GET", "/files/wopi/status", &jh, &[]).await;
    assert_eq!(status, 200, "wopi status");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["configured"], false);
    assert_eq!(json["online"], false);
}

/// `/files/wopi/open` requires a session and an existing file (task A5).
#[actix_web::test]
async fn wopi_open_requires_session_and_file() {
    let data_dir = temp_data_dir("wopi-open-auth");
    let server = spawn_server(data_dir.path().to_path_buf()).await;

    // No session: redirected/401, never a launch page.
    let (status, _) = http(
        server.addr,
        "GET",
        "/files/wopi/open?file=report.docx",
        &no_headers(),
        &[],
    )
    .await;
    assert!(
        status == 302 || status == 401,
        "unauthenticated open -> {status}"
    );

    // Session, but the file does not exist: 404.
    let jh = json_headers("wopiuser", "wopi@example.com");
    let (status, _) = http(
        server.addr,
        "GET",
        "/files/wopi/open?file=missing.docx",
        &jh,
        &[],
    )
    .await;
    assert_eq!(status, 404, "missing file");
}

/// `/files/wopi/open` answers 503 while Collabora is unconfigured
/// (task A5).
#[actix_web::test]
async fn wopi_open_unconfigured_503() {
    let data_dir = temp_data_dir("wopi-open-503");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let jh = json_headers("wopiuser", "wopi@example.com");
    seed_wopi_file(&server, "wopiuser", "report.docx", b"docx bytes").await;

    let (status, body) = http(
        server.addr,
        "GET",
        "/files/wopi/open?file=report.docx",
        &jh,
        &[],
    )
    .await;
    assert_eq!(status, 503, "unconfigured collabora");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["configured"], false);
    assert_eq!(json["online"], false);
}

/// CheckFileInfo + GetFile round-trip a signed token (task A5).
#[actix_web::test]
async fn wopi_check_file_info_and_getfile() {
    let data_dir = temp_data_dir("wopi-cfi");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let original = b"original docx bytes".to_vec();
    let (fid, uid) = seed_wopi_file(&server, "wopiuser", "report.docx", &original).await;
    let token = mint_wopi_token(&uid, fid, true, 3600);

    let (status, body) = http(
        server.addr,
        "GET",
        &wopi_url(&format!("/wopi/files/{fid}"), &token),
        &no_headers(),
        &[],
    )
    .await;
    assert_eq!(
        status,
        200,
        "check file info: {}",
        String::from_utf8_lossy(&body)
    );
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["BaseFileName"], "report.docx");
    assert_eq!(json["Size"], original.len() as i64);
    assert_eq!(json["UserCanWrite"], true);
    assert_eq!(json["SupportsLocks"], true);

    let (status, body) = http(
        server.addr,
        "GET",
        &wopi_url(&format!("/wopi/files/{fid}/contents"), &token),
        &no_headers(),
        &[],
    )
    .await;
    assert_eq!(status, 200, "get file");
    assert_eq!(body, original);
}

/// PutFile replaces the bytes, updates the etag, and bumps used_bytes
/// (task A5).
#[actix_web::test]
async fn wopi_putfile_replaces_bytes() {
    let data_dir = temp_data_dir("wopi-put");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (fid, uid) = seed_wopi_file(&server, "wopiuser", "report.docx", b"v1").await;
    let token = mint_wopi_token(&uid, fid, true, 3600);

    let jh = json_headers("wopiuser", "wopi@example.com");
    let (status, before) = http(server.addr, "GET", "/files/meta?file=report.docx", &jh, &[]).await;
    assert_eq!(status, 200);
    let before: serde_json::Value = serde_json::from_slice(&before).expect("json");
    let etag_before = before["etag"].as_str().expect("etag").to_string();

    let raw = http_raw(
        server.addr,
        "POST",
        &wopi_url(&format!("/wopi/files/{fid}/contents"), &token),
        &[("Authorization", format!("Bearer {token}"))],
        b"longer-v2-bytes",
    )
    .await;
    assert_eq!(raw_status(&raw), 200, "put file");
    let etag_after = header_of(&raw, "X-WOPI-ItemVersion").unwrap_or_default();
    assert!(!etag_after.is_empty(), "X-WOPI-ItemVersion present");

    // Bytes replaced on disk.
    let (status, body) = http(
        server.addr,
        "GET",
        &wopi_url(&format!("/wopi/files/{fid}/contents"), &token),
        &no_headers(),
        &[],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body, b"longer-v2-bytes");

    // DB etag advanced.
    let (status, body) = http(server.addr, "GET", "/files/meta?file=report.docx", &jh, &[]).await;
    assert_eq!(status, 200);
    let after: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_ne!(after["etag"].as_str().expect("etag"), etag_before);
}

/// A token without write access cannot PutFile (task A5).
#[actix_web::test]
async fn wopi_readonly_token_putfile_403() {
    let data_dir = temp_data_dir("wopi-ro");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (fid, uid) = seed_wopi_file(&server, "wopiuser", "report.docx", b"v1").await;
    let token = mint_wopi_token(&uid, fid, false, 3600);

    let (status, _) = http(
        server.addr,
        "POST",
        &wopi_url(&format!("/wopi/files/{fid}/contents"), &token),
        &no_headers(),
        b"v2",
    )
    .await;
    assert_eq!(status, 403, "read-only token");
}

/// Lock lifecycle: LOCK -> conflicting PUT 409 -> matching PUT 200 ->
/// UNLOCK -> PUT 200 (task A5).
#[actix_web::test]
async fn wopi_lock_lifecycle() {
    let data_dir = temp_data_dir("wopi-lock");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (fid, uid) = seed_wopi_file(&server, "wopiuser", "report.docx", b"v1").await;
    let token = mint_wopi_token(&uid, fid, true, 3600);
    let auth = [("Authorization", format!("Bearer {token}"))];

    let mut headers: Vec<(String, String)> = auth
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    headers.push(("X-WOPI-Override".to_string(), "LOCK".to_string()));

    let raw = http_raw(
        server.addr,
        "POST",
        &format!("/wopi/files/{fid}"),
        &headers,
        &[],
    )
    .await;
    assert_eq!(raw_status(&raw), 200, "acquire lock");
    let lock_id = header_of(&raw, "X-WOPI-Lock").expect("X-WOPI-Lock returned");
    assert!(!lock_id.is_empty(), "X-WOPI-Lock returned");

    // PUT without the lock -> 409.
    let (status, _) = http(
        server.addr,
        "POST",
        &format!("/wopi/files/{fid}/contents"),
        &auth
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect::<Vec<_>>(),
        b"v2",
    )
    .await;
    assert_eq!(status, 409, "locked, no lock header");

    // PUT with a WRONG lock -> 409.
    let mut wrong = auth
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect::<Vec<_>>();
    wrong.push(("X-WOPI-Lock".to_string(), "wrong-lock".to_string()));
    let (status, _) = http(
        server.addr,
        "POST",
        &format!("/wopi/files/{fid}/contents"),
        &wrong,
        b"v2",
    )
    .await;
    assert_eq!(status, 409, "locked, wrong lock");

    // PUT with the right lock -> 200.
    let mut right = wrong.clone();
    right[1].1 = lock_id.clone();
    let (status, _) = http(
        server.addr,
        "POST",
        &format!("/wopi/files/{fid}/contents"),
        &right,
        b"v2",
    )
    .await;
    assert_eq!(status, 200, "locked, right lock");

    // UNLOCK -> 200; then PUT without a lock succeeds again.
    let mut unlock = auth
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect::<Vec<_>>();
    unlock.push(("X-WOPI-Override".to_string(), "UNLOCK".to_string()));
    unlock.push(("X-WOPI-Lock".to_string(), lock_id.clone()));
    let (status, _) = http(
        server.addr,
        "POST",
        &format!("/wopi/files/{fid}"),
        &unlock,
        &[],
    )
    .await;
    assert_eq!(status, 200, "unlock");

    let (status, _) = http(
        server.addr,
        "POST",
        &format!("/wopi/files/{fid}/contents"),
        &auth
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect::<Vec<_>>(),
        b"v3",
    )
    .await;
    assert_eq!(status, 200, "unlocked put");
}

/// Expired, tampered, and wrong-file tokens are rejected (task A5).
#[actix_web::test]
async fn wopi_bad_tokens_rejected() {
    use base64::Engine as _;

    let data_dir = temp_data_dir("wopi-tokens");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (fid, uid) = seed_wopi_file(&server, "wopiuser", "report.docx", b"v1").await;

    // Expired.
    let expired = mint_wopi_token(&uid, fid, true, 0);
    let (status, _) = http(
        server.addr,
        "GET",
        &wopi_url(&format!("/wopi/files/{fid}"), &expired),
        &no_headers(),
        &[],
    )
    .await;
    assert_eq!(status, 401, "expired token");

    // Tampered payload (forged write claim, old signature).
    let good = mint_wopi_token(&uid, fid, true, 3600);
    let (body_b64, sig) = good.split_once('.').expect("dot");
    let forged_payload = my_jcloud::wopi::tokens::WopiTokenPayload {
        uid: uid.to_string(),
        fid,
        rw: false,
        exp: now_unix() + 3600,
    };
    let forged = format!(
        "{}.{sig}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&forged_payload).expect("json"))
    );
    let (status, _) = http(
        server.addr,
        "GET",
        &wopi_url(&format!("/wopi/files/{fid}"), &forged),
        &no_headers(),
        &[],
    )
    .await;
    assert_eq!(status, 401, "tampered token");
    let _ = body_b64;

    // Token for a different file_id.
    let other_fid = fid + 1000;
    let other = mint_wopi_token(&uid, other_fid, true, 3600);
    let (status, _) = http(
        server.addr,
        "GET",
        &wopi_url(&format!("/wopi/files/{fid}"), &other),
        &no_headers(),
        &[],
    )
    .await;
    assert_eq!(status, 403, "wrong file_id token");

    // No token at all.
    let (status, _) = http(
        server.addr,
        "GET",
        &format!("/wopi/files/{fid}"),
        &no_headers(),
        &[],
    )
    .await;
    assert_eq!(status, 401, "no token");
}

// ---- A6: internal sharing + enriched tree/meta JSON ------------------------

/// Provision a user via header auth (the first `/files` request auto-creates
/// the account) and return its auth headers.
async fn provision_user(server: &TestServer, user: &str, email: &str) -> Vec<(String, String)> {
    let h = headers(user, email);
    let (status, _) = http(server.addr, "GET", "/files", &h, b"").await;
    assert_eq!(status, 200, "provision {user}");
    h
}

async fn user_id(pool: &sqlx::SqlitePool, username: &str) -> String {
    sqlx::query_scalar::<_, String>("SELECT id FROM users WHERE username = ?")
        .bind(username)
        .fetch_one(pool)
        .await
        .unwrap_or_else(|e| panic!("user id for {username}: {e}"))
}

/// Seed a group with members directly via SQL. Group management UI is B2 on
/// the B branch; A6 only consumes groups as share targets.
async fn seed_group(pool: &sqlx::SqlitePool, group_id: &str, name: &str, members: &[&str]) {
    sqlx::query(
        "INSERT INTO groups (id, name, description, created_at) \
         VALUES (?, ?, '', '2026-12-28T00:00:00Z')",
    )
    .bind(group_id)
    .bind(name)
    .execute(pool)
    .await
    .expect("insert group");
    for member in members {
        let uid = user_id(pool, member).await;
        sqlx::query(
            "INSERT INTO group_members (group_id, user_id, role, added_at) \
             VALUES (?, ?, 'member', '2026-12-28T00:00:00Z')",
        )
        .bind(group_id)
        .bind(&uid)
        .execute(pool)
        .await
        .expect("insert group member");
    }
}

/// The owner's internal shares — one direct to a user, one to a group — are
/// both visible on the recipients' Shared-with-me pages (the group share
/// reaches every member), with owner name and permission badge.
#[actix_web::test]
async fn internal_share_to_user_and_group_visible_in_shared_with_me() {
    let data_dir = temp_data_dir("share-visible");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let owner_json = json_headers("owner", "owner@example.com");

    let (uh, ubody) = upload_request("owner", "", "doc.txt", b"shared doc");
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload doc.txt");

    let alice = provision_user(&server, "alice", "alice@example.com").await;
    let bob = provision_user(&server, "bob", "bob@example.com").await;

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    seed_group(&pool, "grp-team", "team", &["alice", "bob"]).await;
    let alice_id = user_id(&pool, "alice").await;

    // Share targets: every active user except the owner, plus all groups.
    let (status, body) = http(server.addr, "GET", "/files/share-targets", &owner_json, b"").await;
    assert_eq!(status, 200, "share-targets");
    let targets: serde_json::Value = serde_json::from_slice(&body).expect("share-targets json");
    let usernames: Vec<&str> = targets["users"]
        .as_array()
        .expect("users array")
        .iter()
        .map(|u| u["username"].as_str().expect("username"))
        .collect();
    assert!(usernames.contains(&"alice"), "alice listed: {usernames:?}");
    assert!(usernames.contains(&"bob"), "bob listed: {usernames:?}");
    assert!(
        !usernames.contains(&"owner"),
        "owner excluded: {usernames:?}"
    );
    let team = targets["groups"]
        .as_array()
        .expect("groups array")
        .iter()
        .find(|g| g["name"] == "team")
        .expect("team group listed");
    assert_eq!(team["member_count"], serde_json::json!(2), "member count");

    // Owner shares doc.txt with alice (read) and with the team (write).
    let (status, body) = http(
        server.addr,
        "POST",
        "/files/share-internal",
        &headers("owner", "owner@example.com"),
        &form_body(&[
            ("file", "doc.txt"),
            ("target_type", "user"),
            ("target_id", alice_id.as_str()),
            ("permission", "read"),
        ]),
    )
    .await;
    assert_eq!(
        status,
        200,
        "user share: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).expect("json")["ok"],
        serde_json::json!(true)
    );
    let (status, body) = http(
        server.addr,
        "POST",
        "/files/share-internal",
        &headers("owner", "owner@example.com"),
        &form_body(&[
            ("file", "doc.txt"),
            ("target_type", "group"),
            ("target_id", "grp-team"),
            ("permission", "write"),
        ]),
    )
    .await;
    assert_eq!(
        status,
        200,
        "group share: {}",
        String::from_utf8_lossy(&body)
    );

    // Alice sees both shares (direct + group); bob sees only the group one.
    let (status, body) = http(server.addr, "GET", "/files/shared", &alice, b"").await;
    assert_eq!(status, 200, "alice shared-with-me");
    let page = String::from_utf8_lossy(&body).to_string();
    assert!(page.contains("doc.txt"), "doc listed: {page}");
    assert!(page.contains(">owner<"), "owner name shown: {page}");
    assert!(page.contains(">Read<"), "read badge: {page}");
    assert!(page.contains("Read &#38; Write"), "write badge: {page}");
    assert!(page.contains(">team<"), "group name shown: {page}");

    let (status, body) = http(server.addr, "GET", "/files/shared", &bob, b"").await;
    assert_eq!(status, 200, "bob shared-with-me");
    let page = String::from_utf8_lossy(&body).to_string();
    assert!(page.contains("doc.txt"), "doc listed for bob: {page}");
    assert!(
        page.contains("Read &#38; Write"),
        "write badge for bob: {page}"
    );
    assert!(
        !page.contains(">Read<"),
        "bob has no read-only share: {page}"
    );
}

/// Shared-with-me download enforces membership (a stranger gets 404) and
/// expiry (an expired share returns 410 and leaves the page).
#[actix_web::test]
async fn internal_share_download_enforces_membership_and_expiry() {
    let data_dir = temp_data_dir("share-download");
    let server = spawn_server(data_dir.path().to_path_buf()).await;

    let (uh, ubody) = upload_request("owner", "", "secret.txt", b"top secret");
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload secret.txt");

    let alice = provision_user(&server, "alice", "alice@example.com").await;
    let carol = provision_user(&server, "carol", "carol@example.com").await;

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let alice_id = user_id(&pool, "alice").await;

    let (status, body) = http(
        server.addr,
        "POST",
        "/files/share-internal",
        &headers("owner", "owner@example.com"),
        &form_body(&[
            ("file", "secret.txt"),
            ("target_type", "user"),
            ("target_id", alice_id.as_str()),
            ("permission", "read"),
        ]),
    )
    .await;
    assert_eq!(status, 200, "share: {}", String::from_utf8_lossy(&body));
    let share_id = serde_json::from_slice::<serde_json::Value>(&body).expect("json")["id"]
        .as_str()
        .expect("share id")
        .to_string();

    // The target downloads the shared bytes.
    let url = format!("/files/shared/download?share_id={share_id}");
    let (status, body) = http(server.addr, "GET", &url, &alice, b"").await;
    assert_eq!(status, 200, "target download");
    assert_eq!(&body[..], b"top secret");

    // A stranger gets 404 — the share is invisible to them.
    let (status, _) = http(server.addr, "GET", &url, &carol, b"").await;
    assert_eq!(status, 404, "stranger download");

    // Expiry: a past-dated share 410s and leaves the page.
    let expired = (chrono::Utc::now() - chrono::Duration::days(1))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    sqlx::query("UPDATE internal_shares SET expires_at = ? WHERE id = ?")
        .bind(&expired)
        .bind(&share_id)
        .execute(&pool)
        .await
        .expect("expire share");
    let (status, _) = http(server.addr, "GET", &url, &alice, b"").await;
    assert_eq!(status, 410, "expired download");
    let (status, body) = http(server.addr, "GET", "/files/shared", &alice, b"").await;
    assert_eq!(status, 200, "alice shared-with-me");
    let page = String::from_utf8_lossy(&body).to_string();
    assert!(
        !page.contains("secret.txt"),
        "expired share off the page: {page}"
    );
}

/// Revoking an internal share removes it from the recipient's page and blocks
/// download; only the owner may revoke.
#[actix_web::test]
async fn internal_share_revoke_blocks_access() {
    let data_dir = temp_data_dir("share-revoke");
    let server = spawn_server(data_dir.path().to_path_buf()).await;

    let (uh, ubody) = upload_request("owner", "", "notes.txt", b"private notes");
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload notes.txt");

    let alice = provision_user(&server, "alice", "alice@example.com").await;

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let alice_id = user_id(&pool, "alice").await;

    let (status, body) = http(
        server.addr,
        "POST",
        "/files/share-internal",
        &headers("owner", "owner@example.com"),
        &form_body(&[
            ("file", "notes.txt"),
            ("target_type", "user"),
            ("target_id", alice_id.as_str()),
            ("permission", "read"),
        ]),
    )
    .await;
    assert_eq!(status, 200, "share: {}", String::from_utf8_lossy(&body));
    let share_id = serde_json::from_slice::<serde_json::Value>(&body).expect("json")["id"]
        .as_str()
        .expect("share id")
        .to_string();

    let url = format!("/files/shared/download?share_id={share_id}");
    let (status, body) = http(server.addr, "GET", &url, &alice, b"").await;
    assert_eq!(status, 200, "download before revoke");
    assert_eq!(&body[..], b"private notes");

    // Alice cannot revoke the owner's share.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/share-internal/revoke",
        &headers("alice", "alice@example.com"),
        &form_body(&[("share_id", share_id.as_str())]),
    )
    .await;
    assert_eq!(status, 404, "non-owner revoke");

    // The owner revokes; access disappears.
    let (status, body) = http(
        server.addr,
        "POST",
        "/files/share-internal/revoke",
        &headers("owner", "owner@example.com"),
        &form_body(&[("share_id", share_id.as_str())]),
    )
    .await;
    assert_eq!(
        status,
        200,
        "owner revoke: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).expect("json")["ok"],
        serde_json::json!(true)
    );

    let (status, _) = http(server.addr, "GET", &url, &alice, b"").await;
    assert_eq!(status, 404, "download after revoke");
    let (status, body) = http(server.addr, "GET", "/files/shared", &alice, b"").await;
    assert_eq!(status, 200, "alice shared-with-me");
    let page = String::from_utf8_lossy(&body).to_string();
    assert!(
        !page.contains("notes.txt"),
        "revoked share off the page: {page}"
    );
}

/// Decode an HTTP/1.1 chunked transfer body. The streaming tar.gz has no
/// Content-Length, so actix frames it in chunks; the tar/gzip decoders need
/// the raw bytes back.
fn dechunk(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < body.len() {
        let Some(pos) = body[i..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size = usize::from_str_radix(
            std::str::from_utf8(&body[i..i + pos]).unwrap_or("0").trim(),
            16,
        )
        .unwrap_or(0);
        i += pos + 2;
        if size == 0 {
            break; // terminal chunk
        }
        let end = (i + size).min(body.len());
        out.extend_from_slice(&body[i..end]);
        i = end + 2; // skip the trailing CRLF
    }
    out
}

/// 0.1.0-37: directories download as an on-the-fly tar.gz. The owner's
/// `/files/download` and the recipient's `/files/shared/download` both
/// stream a valid gzip'd tar of the folder — entries and bytes intact —
/// with the gzip content type and a `.tar.gz` disposition.
#[actix_web::test]
async fn directory_downloads_stream_tar_gz() {
    use std::io::Read;

    let data_dir = temp_data_dir("dir-tar-gz");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("owner", "owner@example.com");

    // Projects/notes.txt + Projects/Archive/old.txt (one nested level).
    for (dir, name) in [("", "Projects"), ("Projects", "Archive")] {
        let (status, _) = http(
            server.addr,
            "POST",
            "/files/mkdir",
            &h,
            &form_body(&[("dir", dir), ("name", name)]),
        )
        .await;
        assert_eq!(status, 200, "mkdir {name}");
    }
    let (uh, ubody) = upload_request("owner", "Projects", "notes.txt", b"project notes");
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload notes.txt");
    let (uh, ubody) = upload_request("owner", "Projects/Archive", "old.txt", b"archived");
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload old.txt");

    // The owner downloads the folder: 200, gzip content type, tar.gz name.
    let raw = http_raw_bytes(server.addr, "GET", "/files/download?file=Projects", &h, b"").await;
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .unwrap_or(raw.len());
    let head = String::from_utf8_lossy(&raw[..sep]).to_lowercase();
    assert!(head.starts_with("http/1.1 200"), "dir download 200: {head}");
    assert!(
        head.contains("content-type: application/gzip"),
        "gzip content type: {head}"
    );
    assert!(
        head.contains("filename=\"projects.tar.gz\""),
        "tar.gz disposition: {head}"
    );

    // The body is a valid tar.gz whose entries carry the folder's bytes.
    let bytes = dechunk(&raw[sep..]);
    let gz = flate2::read::MultiGzDecoder::new(bytes.as_slice());
    let mut archive = tar::Archive::new(gz);
    let mut files: std::collections::BTreeMap<String, Vec<u8>> = Default::default();
    for entry in archive.entries().expect("tar entries") {
        let mut entry = entry.expect("tar entry");
        let path = entry.path().unwrap().to_string_lossy().to_string();
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf).expect("read entry");
        files.insert(path, buf);
    }
    assert_eq!(
        files.get("Projects/notes.txt").map(Vec::as_slice),
        Some(&b"project notes"[..])
    );
    assert_eq!(
        files.get("Projects/Archive/old.txt").map(Vec::as_slice),
        Some(&b"archived"[..])
    );

    // Internal-share the folder; the recipient gets the same bundle (it
    // used to answer 400 without a `sub` parameter).
    let alice = provision_user(&server, "alice", "alice@example.com").await;
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let alice_id = user_id(&pool, "alice").await;
    let (status, body) = http(
        server.addr,
        "POST",
        "/files/share-internal",
        &headers("owner", "owner@example.com"),
        &form_body(&[
            ("file", "Projects"),
            ("target_type", "user"),
            ("target_id", alice_id.as_str()),
            ("permission", "read"),
        ]),
    )
    .await;
    assert_eq!(
        status,
        200,
        "share folder: {}",
        String::from_utf8_lossy(&body)
    );
    let share_id = serde_json::from_slice::<serde_json::Value>(&body).expect("json")["id"]
        .as_str()
        .expect("share id")
        .to_string();

    let url = format!("/files/shared/download?share_id={share_id}");
    let raw = http_raw_bytes(server.addr, "GET", &url, &alice, b"").await;
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .unwrap_or(raw.len());
    assert!(
        String::from_utf8_lossy(&raw[..sep])
            .to_lowercase()
            .starts_with("http/1.1 200"),
        "recipient dir download 200"
    );
    let bytes = dechunk(&raw[sep..]);
    let gz = flate2::read::MultiGzDecoder::new(bytes.as_slice());
    let mut archive = tar::Archive::new(gz);
    let mut found = false;
    for entry in archive.entries().expect("tar entries") {
        let mut entry = entry.expect("tar entry");
        if entry.path().unwrap().to_str() == Some("Projects/notes.txt") {
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).expect("read entry");
            assert_eq!(buf, b"project notes");
            found = true;
        }
    }
    assert!(found, "the shared folder's bytes arrive intact");

    server._handle.abort();
}

/// The tree JSON flags WOPI-editable entries: office extensions are
/// `wopi_supported` but greyed out (`wopi_ready: false`) while Collabora is
/// unconfigured, and the meta endpoint explains the reason and carries the
/// internal/external share counts.
#[actix_web::test]
async fn tree_json_exposes_wopi_supported_and_greyed_out_when_offline() {
    let data_dir = temp_data_dir("tree-wopi");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let owner_json = json_headers("owner", "owner@example.com");

    let (uh, ubody) = upload_request("owner", "", "report.docx", b"PK fake office doc");
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload report.docx");
    let (uh, ubody) = upload_request("owner", "", "notes.txt", b"hello");
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload notes.txt");

    let (status, body) = http(server.addr, "GET", "/files/tree?dir=", &owner_json, b"").await;
    assert_eq!(status, 200, "tree");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("tree json");
    let entries = value["entries"].as_array().expect("entries array");
    let docx = entries
        .iter()
        .find(|e| e["name"] == "report.docx")
        .expect("docx entry");
    assert_eq!(
        docx["wopi_supported"],
        serde_json::json!(true),
        "docx wopi_supported"
    );
    assert_eq!(
        docx["wopi_ready"],
        serde_json::json!(false),
        "greyed out while offline"
    );
    assert_eq!(
        docx["preview_kind"],
        serde_json::json!("office"),
        "office preview kind"
    );
    assert!(
        docx["mime"].as_str().is_some_and(|m| !m.is_empty()),
        "mime present"
    );
    let notes = entries
        .iter()
        .find(|e| e["name"] == "notes.txt")
        .expect("notes entry");
    assert_eq!(
        notes["preview_kind"],
        serde_json::json!("text"),
        "text preview kind"
    );
    assert_eq!(
        notes["editable_text"],
        serde_json::json!(true),
        "text editable"
    );
    assert_eq!(
        notes["wopi_supported"],
        serde_json::json!(false),
        "txt not wopi"
    );

    // The meta endpoint explains the grey-out and carries share counts.
    let (status, body) = http(
        server.addr,
        "GET",
        "/files/meta?file=report.docx",
        &owner_json,
        b"",
    )
    .await;
    assert_eq!(status, 200, "meta");
    let meta: serde_json::Value = serde_json::from_slice(&body).expect("meta json");
    assert_eq!(
        meta["wopi_supported"],
        serde_json::json!(true),
        "meta wopi_supported"
    );
    assert_eq!(
        meta["wopi_ready"],
        serde_json::json!(false),
        "meta greyed out"
    );
    assert_eq!(
        meta["wopi_reason"],
        serde_json::json!("Collabora Online is not configured"),
        "meta reason"
    );
    assert_eq!(
        meta["internal_share_count"],
        serde_json::json!(0),
        "internal count"
    );
    assert_eq!(
        meta["external_share_count"],
        serde_json::json!(0),
        "external count"
    );
}

// ---- A9: lightbox + inline image editor -----------------------------------

/// The rendered files page carries the A9 lightbox overlay and the inline
/// image editor: the overlay shell (`id="files-lightbox"`), the nested
/// editor (`id="files-image-editor"`), the video renderer bound to the
/// custom transport deck (`x-ref="lbVideo"`, `preload="metadata"`, no
/// native controls), the audio renderer with native `controls`, no
/// `autoplay` attribute anywhere, the arrow-key stepping bindings, and
/// the greyed-out "Edit in Collabora" action (opacity class + wopi_ready
/// gate).
#[actix_web::test]
async fn files_page_renders_lightbox_and_image_editor_shell() {
    let data_dir = temp_data_dir("lightbox-shell");
    let server = spawn_server(data_dir.path().to_path_buf()).await;

    let (status, body) = http(
        server.addr,
        "GET",
        "/files",
        &headers("owner", "owner@example.com"),
        b"",
    )
    .await;
    assert_eq!(status, 200, "files page");
    let page = String::from_utf8_lossy(&body).to_string();

    // The overlay shell and the nested editor partial.
    assert!(page.contains("id=\"files-lightbox\""), "lightbox shell");
    assert!(page.contains("id=\"files-image-editor\""), "editor shell");

    // Media renderers: video rides the custom transport deck (no native
    // controls), audio keeps native controls; both preload metadata, and
    // the no-autoplay rule is enforced by the attribute never appearing.
    assert!(
        page.contains("<video x-ref=\"lbVideo\" preload=\"metadata\""),
        "video tag bound to the transport deck"
    );
    assert!(
        !page.contains("<video controls"),
        "video uses the custom deck, not native controls"
    );
    assert!(
        page.contains("<audio controls preload=\"metadata\""),
        "audio tag"
    );
    assert!(!page.contains("autoplay="), "no autoplay attribute");

    // Arrow-key stepping and the close chain (editor first, then lightbox).
    assert!(page.contains("ArrowRight"), "arrow right binding");
    assert!(page.contains("ArrowLeft"), "arrow left binding");
    assert!(page.contains("lightboxStep"), "step function");
    assert!(page.contains("closeImageEditor"), "editor close");

    // "Edit in Collabora" greys out via wopi_ready + the opacity class.
    assert!(page.contains("Edit in Collabora"), "collabora action");
    assert!(page.contains("opacity-45"), "greyed-out class");
}

/// The meta endpoint carries the same preview classification as the tree
/// (A9: the lightbox renderer choice and the details-pane editor buttons
/// gate on it): images are `image` and editor-eligible, text files are
/// `text` and editor-eligible, and the flags are mutually exclusive.
#[actix_web::test]
async fn meta_endpoint_exposes_preview_flags_for_lightbox() {
    let data_dir = temp_data_dir("meta-preview-flags");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let jh = json_headers("owner", "owner@example.com");

    let png = png_fixture(4, 2);
    let (uh, ubody) = upload_request("owner", "", "photo.png", &png);
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload photo.png");
    let (uh, ubody) = upload_request("owner", "", "notes.txt", b"hello a9");
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload notes.txt");

    let (status, body) = http(server.addr, "GET", "/files/meta?file=photo.png", &jh, b"").await;
    assert_eq!(status, 200, "meta png");
    let meta: serde_json::Value = serde_json::from_slice(&body).expect("meta json");
    assert_eq!(
        meta["preview_kind"],
        serde_json::json!("image"),
        "image kind"
    );
    assert_eq!(
        meta["editable_image"],
        serde_json::json!(true),
        "image editable"
    );
    assert_eq!(
        meta["editable_text"],
        serde_json::json!(false),
        "image not text"
    );

    let (status, body) = http(server.addr, "GET", "/files/meta?file=notes.txt", &jh, b"").await;
    assert_eq!(status, 200, "meta txt");
    let meta: serde_json::Value = serde_json::from_slice(&body).expect("meta json");
    assert_eq!(meta["preview_kind"], serde_json::json!("text"), "text kind");
    assert_eq!(
        meta["editable_text"],
        serde_json::json!(true),
        "text editable"
    );
    assert_eq!(
        meta["editable_image"],
        serde_json::json!(false),
        "text not image"
    );
}

// ---- A10: help center -------------------------------------------------------

/// `GET /help` renders the anchor-navigable help center inside the app
/// shell: one anchored section per plan topic (quick reference, tree,
/// compression, preview/image editor, Collabora/WOPI setup, sharing,
/// sync clients, admin logs), the filter box, and the client-side
/// filter registration.
#[actix_web::test]
async fn help_page_renders_all_documentation_sections() {
    let data_dir = temp_data_dir("help-page");
    let server = spawn_server(data_dir.path().to_path_buf()).await;

    let (status, body) = http(
        server.addr,
        "GET",
        "/help",
        &headers("owner", "owner@example.com"),
        b"",
    )
    .await;
    assert_eq!(status, 200, "help page");
    let page = String::from_utf8_lossy(&body).to_string();

    // One anchor per plan section.
    for id in [
        "quick-reference",
        "file-tree",
        "compression",
        "lightbox",
        "collabora",
        "sharing",
        "sync-clients",
        "admin-logs",
    ] {
        assert!(
            page.contains(&format!("id=\"{id}\"")),
            "missing section anchor {id}"
        );
    }

    // The plan's TDD checklist keywords: Compress, Lightbox/preview,
    // Image Editor, Collabora/WOPI setup, Groups & Sharing, Admin Logs.
    for needle in [
        "Compress",
        "preview layer",
        "Image editor",
        "Collabora Online",
        "aliasgroup1",
        "collabora_wopi_secret",
        "Shared with Me",
        "Traffic/Attack Log Analysis",
    ] {
        assert!(page.contains(needle), "missing content {needle:?}");
    }

    // The filter box + its client-side registration.
    assert!(page.contains("Filter topics"), "filter placeholder");
    assert!(page.contains("helpFilter"), "filter registration");

    // The sync-clients section interpolates the configured server URL.
    assert!(
        page.contains("http://jcloud.test"),
        "external_url interpolated"
    );
}

// ---- D17: upload-only public shares ("file drop") -------------------------

/// Anonymous file-drop upload: a multipart POST with only `file` fields —
/// the landing form has no `dir` field because the drop folder is pinned
/// server-side.
fn drop_upload_request(filename: &str, content: &[u8]) -> (Vec<(String, String)>, Vec<u8>) {
    let boundary = "----jclouddropboundary";
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: text/plain\r\n\r\n").as_bytes(),
    );
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let headers = vec![(
        "Content-Type".to_string(),
        format!("multipart/form-data; boundary={boundary}"),
    )];
    (headers, body)
}

/// Like [`drop_upload_request`] but also sends a `dir` field — a client
/// trying to redirect the upload elsewhere; the locked target must win.
fn drop_upload_request_with_dir(
    dir: &str,
    filename: &str,
    content: &[u8],
) -> (Vec<(String, String)>, Vec<u8>) {
    let boundary = "----jclouddropboundary";
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"dir\"\r\n\r\n{dir}\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: text/plain\r\n\r\n").as_bytes(),
    );
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let headers = vec![(
        "Content-Type".to_string(),
        format!("multipart/form-data; boundary={boundary}"),
    )];
    (headers, body)
}

/// Creates one public share from the given form fields and returns its
/// token (the share table is the only place the token surfaces).
async fn create_share_token(
    server: &TestServer,
    user: &str,
    email: &str,
    pairs: &[(&str, &str)],
) -> String {
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/share",
        &headers(user, email),
        &form_body(pairs),
    )
    .await;
    assert_eq!(status, 200, "share created");
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    sqlx::query_scalar::<_, String>("SELECT token FROM public_shares")
        .fetch_one(&pool)
        .await
        .expect("share token")
}

/// The upload-only landing page is an upload form: it renders the drop form
/// (posting to `/s/{token}/upload`) and never lists or offers the contents.
#[actix_web::test]
async fn upload_only_share_landing_renders_upload_form() {
    let data_dir = temp_data_dir("d17-landing");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("dropper", "dropper@example.com");

    // A folder with a file inside — the contents must stay hidden.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/mkdir",
        &h,
        &form_body(&[("dir", ""), ("name", "Drop")]),
    )
    .await;
    assert_eq!(status, 200, "mkdir");
    let (uh, ubody) = upload_request("dropper", "Drop", "inside.txt", b"hidden");
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload");

    let token = create_share_token(
        &server,
        "dropper",
        "dropper@example.com",
        &[("file", "Drop"), ("upload_only", "true")],
    )
    .await;

    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{token}"),
        &[] as &[(String, String)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "landing page");
    let page = String::from_utf8_lossy(&body);
    assert!(
        page.contains(&format!("action=\"/s/{token}/upload\"")),
        "upload form posts to the file-drop route"
    );
    assert!(
        page.contains("accepts uploads only"),
        "upload-only footer explains the restriction"
    );
    assert!(
        !page.contains("inside.txt"),
        "the folder contents are not listed"
    );

    // The listing endpoint answers with a message fragment, not the contents.
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{token}/children"),
        &[] as &[(String, String)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "children fragment");
    assert!(
        String::from_utf8_lossy(&body).contains("upload-only"),
        "children fragment explains the share is upload-only"
    );

    server._handle.abort();
}

/// `/download` and `/download.zip` refuse an upload-only share with 403.
#[actix_web::test]
async fn upload_only_share_refuses_downloads() {
    let data_dir = temp_data_dir("d17-refuse");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("dropper", "dropper@example.com");

    let (status, _) = http(
        server.addr,
        "POST",
        "/files/mkdir",
        &h,
        &form_body(&[("dir", ""), ("name", "Drop")]),
    )
    .await;
    assert_eq!(status, 200, "mkdir");

    let token = create_share_token(
        &server,
        "dropper",
        "dropper@example.com",
        &[("file", "Drop"), ("upload_only", "true")],
    )
    .await;

    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{token}/download"),
        &[] as &[(String, String)],
        b"",
    )
    .await;
    assert_eq!(status, 403, "download refused on an upload-only share");
    assert!(
        String::from_utf8_lossy(&body).contains("upload-only"),
        "403 body explains the restriction"
    );

    let (status, _) = http(
        server.addr,
        "GET",
        &format!("/s/{token}/download.zip"),
        &[] as &[(String, String)],
        b"",
    )
    .await;
    assert_eq!(status, 403, "zip refused on an upload-only share");

    server._handle.abort();
}

/// An anonymous multipart upload lands in the share's drop folder and is
/// charged to the owner's quota; a client-supplied `dir` field cannot
/// redirect it.
#[actix_web::test]
async fn upload_only_anonymous_upload_lands_in_drop_folder() {
    let data_dir = temp_data_dir("d17-drop");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("dropper", "dropper@example.com");
    let files = data_dir.path().join("users/dropper/files");

    for name in ["Drop", "Reports"] {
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

    let token = create_share_token(
        &server,
        "dropper",
        "dropper@example.com",
        &[("file", "Drop"), ("upload_only", "true")],
    )
    .await;

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let used_before: i64 =
        sqlx::query_scalar("SELECT used_bytes FROM users WHERE username = 'dropper'")
            .fetch_one(&pool)
            .await
            .expect("used_bytes");

    // The plain drop upload.
    let (uh, ubody) = drop_upload_request("note.txt", b"hello drop");
    let (status, body) = http(
        server.addr,
        "POST",
        &format!("/s/{token}/upload"),
        &uh,
        &ubody,
    )
    .await;
    assert_eq!(
        status,
        200,
        "drop upload: {}",
        String::from_utf8_lossy(&body)
    );
    let landed = std::fs::read(files.join("Drop/note.txt")).expect("dropped file");
    assert_eq!(landed, b"hello drop", "bytes land intact");

    // A `dir` field cannot redirect the upload out of the drop folder.
    let (uh, ubody) = drop_upload_request_with_dir("Reports", "sneaky.txt", b"sneak");
    let (status, body) = http(
        server.addr,
        "POST",
        &format!("/s/{token}/upload"),
        &uh,
        &ubody,
    )
    .await;
    assert_eq!(
        status,
        200,
        "dir-redirected upload: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(
        std::fs::read(files.join("Drop/sneaky.txt")).expect("redirected file"),
        b"sneak",
        "the locked target wins over the client `dir` field"
    );
    assert!(
        !files.join("Reports/sneaky.txt").exists(),
        "the client `dir` field did not redirect the upload"
    );

    // Both uploads charge the share owner's quota.
    let used_after: i64 =
        sqlx::query_scalar("SELECT used_bytes FROM users WHERE username = 'dropper'")
            .fetch_one(&pool)
            .await
            .expect("used_bytes");
    assert_eq!(
        used_after - used_before,
        ("hello drop".len() + "sneak".len()) as i64,
        "the drop bytes charge the share owner"
    );

    server._handle.abort();
}

/// A password-protected file drop: the landing page shows the password
/// form, uploads refuse until unlocked, and the unlock cookie then carries
/// the anonymous upload.
#[actix_web::test]
async fn upload_only_password_protected_file_drop() {
    let data_dir = temp_data_dir("d17-pw");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("dropper", "dropper@example.com");
    let files = data_dir.path().join("users/dropper/files");

    let (status, _) = http(
        server.addr,
        "POST",
        "/files/mkdir",
        &h,
        &form_body(&[("dir", ""), ("name", "Drop")]),
    )
    .await;
    assert_eq!(status, 200, "mkdir");

    let token = create_share_token(
        &server,
        "dropper",
        "dropper@example.com",
        &[
            ("file", "Drop"),
            ("password", "drop-pw"),
            ("upload_only", "true"),
        ],
    )
    .await;

    // Locked landing page: the password form, not the upload form.
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{token}"),
        &[] as &[(String, String)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "locked landing page");
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("name=\"password\""), "password form rendered");
    assert!(page.contains("Unlock Uploads"), "unlock submit label");
    assert!(
        !page.contains("action=\"/s/{token}/upload\""),
        "no upload form while locked"
    );

    // Upload refuses while locked.
    let (uh, ubody) = drop_upload_request("note.txt", b"locked");
    let (status, _) = http(
        server.addr,
        "POST",
        &format!("/s/{token}/upload"),
        &uh,
        &ubody,
    )
    .await;
    assert_eq!(status, 403, "upload refuses while locked");

    // Unlock via the landing-page POST: the response sets the unlock cookie.
    let unlock_headers = vec![(
        "Content-Type".to_string(),
        "application/x-www-form-urlencoded".to_string(),
    )];
    let raw = http_raw(
        server.addr,
        "POST",
        &format!("/s/{token}"),
        &unlock_headers,
        b"password=drop-pw",
    )
    .await;
    let cookie = set_cookie(&raw).expect("unlock cookie set on POST");
    assert_eq!(
        status_check(&raw),
        200,
        "unlock POST re-renders the landing page"
    );

    // The cookie carries the upload through.
    let mut uh2 = uh.clone();
    uh2.push((
        "Cookie".to_string(),
        cookie.split(';').next().unwrap().trim().to_string(),
    ));
    let (status, body) = http(
        server.addr,
        "POST",
        &format!("/s/{token}/upload"),
        &uh2,
        &ubody,
    )
    .await;
    assert_eq!(
        status,
        200,
        "unlocked drop upload: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(
        std::fs::read(files.join("Drop/note.txt")).expect("dropped file"),
        b"locked",
        "bytes land intact"
    );

    server._handle.abort();
}

fn status_check(raw: &str) -> u16 {
    raw.split("\r\n")
        .next()
        .unwrap_or("0")
        .split_whitespace()
        .nth(1)
        .unwrap_or("0")
        .parse::<u16>()
        .unwrap_or(0)
}

/// An upload-only share on a single FILE collects uploads next to it (the
/// file-drop variant for a file link).
#[actix_web::test]
async fn upload_only_file_share_collects_uploads_next_to_the_file() {
    let data_dir = temp_data_dir("d17-file-share");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("dropper", "dropper@example.com");
    let files = data_dir.path().join("users/dropper/files");

    let (status, _) = http(
        server.addr,
        "POST",
        "/files/mkdir",
        &h,
        &form_body(&[("dir", ""), ("name", "Reports")]),
    )
    .await;
    assert_eq!(status, 200, "mkdir");
    let (uh, ubody) = upload_request("dropper", "Reports", "quarter.txt", b"Q3");
    let (status, _) = http(server.addr, "POST", "/files/upload", &uh, &ubody).await;
    assert_eq!(status, 200, "upload");

    let token = create_share_token(
        &server,
        "dropper",
        "dropper@example.com",
        &[("file", "Reports/quarter.txt"), ("upload_only", "true")],
    )
    .await;

    let (uh, ubody) = drop_upload_request("sibling.txt", b"next to it");
    let (status, body) = http(
        server.addr,
        "POST",
        &format!("/s/{token}/upload"),
        &uh,
        &ubody,
    )
    .await;
    assert_eq!(
        status,
        200,
        "file-share drop upload: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(
        std::fs::read(files.join("Reports/sibling.txt")).expect("sibling file"),
        b"next to it",
        "uploads land next to the shared file"
    );

    server._handle.abort();
}

/// A normal (non-upload-only) share refuses the file-drop route with 403.
#[actix_web::test]
async fn normal_share_refuses_uploads() {
    let data_dir = temp_data_dir("d17-normal");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("dropper", "dropper@example.com");

    let (status, _) = http(
        server.addr,
        "POST",
        "/files/mkdir",
        &h,
        &form_body(&[("dir", ""), ("name", "Drop")]),
    )
    .await;
    assert_eq!(status, 200, "mkdir");

    let token = create_share_token(
        &server,
        "dropper",
        "dropper@example.com",
        &[("file", "Drop")],
    )
    .await;

    let (uh, ubody) = drop_upload_request("note.txt", b"nope");
    let (status, body) = http(
        server.addr,
        "POST",
        &format!("/s/{token}/upload"),
        &uh,
        &ubody,
    )
    .await;
    assert_eq!(status, 403, "a normal share accepts no uploads");
    assert!(
        String::from_utf8_lossy(&body).contains("upload"),
        "403 body explains the refusal"
    );
    assert!(
        !data_dir
            .path()
            .join("users/dropper/files/Drop/note.txt")
            .exists(),
        "nothing landed"
    );

    server._handle.abort();
}
