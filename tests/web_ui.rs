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
    // A6 enriched /files/tree + /files/meta read the WOPI online state via a
    // Data<WopiState> extractor, so every harness must register one.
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
                // Mirrors main.rs: actix's FormConfig defaults to 32 KiB,
                // which capped editor saves below the 2 MiB the editor
                // advertises (triage #8). Keep in sync with main.rs.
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
            .service(web::resource("/admin/archive").route(web::post().to(ui::admin::archive)))
            .service(web::resource("/admin/purge").route(web::post().to(ui::admin::purge)))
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
        .map(|(k, v)| format!("{}={}", k, v))
        .collect::<Vec<_>>()
        .join("&")
        .into_bytes()
}

/// File browser, mkdir, upload, download round trip over header auth.
#[actix_web::test]
async fn file_browser_flow() {
    let data_dir = temp_data_dir("browser");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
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
    assert!(
        data_dir.path().join("users/browser/files/Reports").is_dir(),
        "folder created on disk"
    );

    // Upload a file into it (multipart).
    let boundary = "----jcloudtestboundary";
    let mut multipart: Vec<u8> = Vec::new();
    multipart.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"dir\"\r\n\r\nReports\r\n")
            .as_bytes(),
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
            ("Remote-User".to_string(), "browser".to_string()),
            (
                "Content-Type".to_string(),
                format!("multipart/form-data; boundary={boundary}"),
            ),
        ],
        &multipart,
    )
    .await;
    assert_eq!(status, 200, "upload");
    let uploaded = data_dir
        .path()
        .join("users/browser/files/Reports/quarter.txt");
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

    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{token}"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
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

    // Unauthenticated access redirects to the login page (no Authelia
    // headers, no session cookie, no Basic credentials).
    let raw = http_raw(server.addr, "GET", "/files", &[] as &[(&str, &str)], b"").await;
    assert_eq!(
        raw.lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap_or("0"),
        "302",
        "no credentials -> redirect"
    );
    let loc = location(&raw).expect("Location header");
    assert!(
        loc.starts_with("/login?redirect="),
        "redirects to /login with the original target: {loc}"
    );

    server._handle.abort();
}

/// `application/x-www-form-urlencoded` body with proper percent-encoding
/// (the shared `form_body` only covers safe characters).
fn urlencoded_body(pairs: &[(&str, &str)]) -> Vec<u8> {
    fn enc(value: &str) -> String {
        let mut out = String::with_capacity(value.len());
        for byte in value.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(byte as char)
                }
                _ => out.push_str(&format!("%{byte:02X}")),
            }
        }
        out
    }
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&")
        .into_bytes()
}

/// Build a `multipart/form-data` upload body. The `dir` field always comes
/// first (as every client sends it); `parts` are `(name, filename, bytes)`
/// in wire order — the tree UI interleaves `file` + `mtime` parts per file.
fn multipart(dir: &str, parts: &[(&str, Option<&str>, Vec<u8>)]) -> (String, Vec<u8>) {
    let boundary = "----jcloudmultitest";
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"dir\"\r\n\r\n{dir}\r\n")
            .as_bytes(),
    );
    for (name, filename, content) in parts {
        let disposition = match filename {
            Some(f) => format!("form-data; name=\"{name}\"; filename=\"{f}\""),
            None => format!("form-data; name=\"{name}\""),
        };
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: {disposition}\r\n\r\n").as_bytes(),
        );
        body.extend_from_slice(content);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// JSON endpoints backing the client-side file tree: directory listings
/// (folders first, share counts) and the metadata payload for one file.
#[actix_web::test]
async fn files_tree_and_meta_json() {
    let data_dir = temp_data_dir("tree-json");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("treemaster", "treemaster@example.com");
    let mut json_h = h.clone();
    json_h.push(("Accept".to_string(), "application/json".to_string()));

    // A folder with one text file, plus a binary at the root.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/mkdir",
        &h,
        &form_body(&[("dir", ""), ("name", "Docs")]),
    )
    .await;
    assert_eq!(status, 200, "mkdir");

    let note = b"# Original\n\nFirst draft.\n".to_vec();
    let (ctype, body) = multipart("Docs", &[("file", Some("note.md"), note.clone())]);
    let upload_h: Vec<(String, String)> = vec![
        ("Remote-User".to_string(), "treemaster".to_string()),
        (
            "Remote-Email".to_string(),
            "treemaster@example.com".to_string(),
        ),
        ("Content-Type".to_string(), ctype),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &upload_h, &body).await;
    assert_eq!(status, 200, "upload into Docs");

    let (ctype, body) = multipart(
        "",
        &[("file", Some("blob.bin"), vec![0x00, 0x01, 0x02, 0xFF])],
    );
    let upload_h2: Vec<(String, String)> = vec![
        ("Remote-User".to_string(), "treemaster".to_string()),
        (
            "Remote-Email".to_string(),
            "treemaster@example.com".to_string(),
        ),
        ("Content-Type".to_string(), ctype),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &upload_h2, &body).await;
    assert_eq!(status, 200, "upload to root");

    // Root listing: the folder sorts before the files.
    let (status, body) = http(server.addr, "GET", "/files/tree?dir=", &json_h, b"").await;
    assert_eq!(status, 200, "tree root");
    let root: serde_json::Value = serde_json::from_slice(&body).expect("tree json");
    let entries = root["entries"].as_array().expect("entries array");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["name"], "Docs");
    assert!(entries[0]["is_dir"].as_bool().unwrap());
    assert_eq!(entries[1]["name"], "blob.bin");

    // Subdirectory listing with human-readable size + timestamps.
    let (status, body) = http(server.addr, "GET", "/files/tree?dir=Docs", &json_h, b"").await;
    assert_eq!(status, 200, "tree subdir");
    let sub: serde_json::Value = serde_json::from_slice(&body).expect("tree json");
    let sub_entries = sub["entries"].as_array().expect("entries");
    assert_eq!(sub_entries.len(), 1);
    assert_eq!(sub_entries[0]["name"], "note.md");
    assert!(!sub_entries[0]["is_dir"].as_bool().unwrap());
    assert_eq!(sub_entries[0]["size"].as_i64().unwrap(), note.len() as i64);
    assert!(!sub_entries[0]["size_display"].as_str().unwrap().is_empty());
    assert!(sub_entries[0]["mtime"].as_i64().unwrap() > 0);
    assert_eq!(sub_entries[0]["share_count"], serde_json::json!(0));

    // Metadata for the text file: indexed, editable, human size + timestamps.
    let (status, body) = http(
        server.addr,
        "GET",
        "/files/meta?file=Docs%2Fnote.md",
        &json_h,
        b"",
    )
    .await;
    assert_eq!(status, 200, "meta");
    let meta: serde_json::Value = serde_json::from_slice(&body).expect("meta json");
    assert_eq!(meta["name"], "note.md");
    assert_eq!(meta["rel"], "Docs/note.md");
    assert_eq!(meta["parent_dir"], "Docs");
    assert!(!meta["is_dir"].as_bool().unwrap());
    assert!(meta["mime"].as_str().unwrap().starts_with("text/"));
    assert_eq!(meta["size"].as_i64().unwrap(), note.len() as i64);
    assert!(!meta["size_display"].as_str().unwrap().is_empty());
    assert!(meta["mtime"].as_i64().unwrap() > 0);
    assert!(meta["mtime_iso"].as_str().unwrap().ends_with('Z'));
    assert!(meta["indexed"].as_bool().unwrap());
    assert!(meta["etag"].as_str().unwrap().starts_with('"'));
    assert!(meta["editable"].as_bool().unwrap());
    assert!(!meta["too_large"].as_bool().unwrap());
    assert!(!meta["mode"].as_str().unwrap().is_empty());
    assert_eq!(meta["shares"].as_array().unwrap().len(), 0);

    // The binary is not editable.
    let (status, body) = http(
        server.addr,
        "GET",
        "/files/meta?file=blob.bin",
        &json_h,
        b"",
    )
    .await;
    assert_eq!(status, 200, "meta binary");
    let bin: serde_json::Value = serde_json::from_slice(&body).expect("meta json");
    assert!(!bin["editable"].as_bool().unwrap());

    // Unknown directory / file -> 404 JSON.
    let (status, _) = http(server.addr, "GET", "/files/tree?dir=Nope", &json_h, b"").await;
    assert_eq!(status, 404, "tree of missing dir");
    let (status, _) = http(server.addr, "GET", "/files/meta?file=nope.md", &json_h, b"").await;
    assert_eq!(status, 404, "meta of missing file");

    server._handle.abort();
}

/// The in-browser editor: the page pre-fills text files, the JSON save
/// rewrites the file and refreshes its ETag, and binaries are refused.
#[actix_web::test]
async fn file_editor_roundtrip() {
    let data_dir = temp_data_dir("editor");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("editorman", "editorman@example.com");
    let mut json_h = h.clone();
    json_h.push(("Accept".to_string(), "application/json".to_string()));
    // `headers()` already carries the urlencoded Content-Type.
    let mut form_json = h.clone();
    form_json.push(("Accept".to_string(), "application/json".to_string()));

    let (ctype, body) = multipart(
        "",
        &[
            (
                "file",
                Some("note.md"),
                b"# Original\n\nFirst draft.\n".to_vec(),
            ),
            // 0xFF is invalid UTF-8 — a genuinely binary payload.
            ("file", Some("blob.bin"), vec![0xFF, 0xFE, 0xFD, 0x00]),
        ],
    );
    let upload_h: Vec<(String, String)> = vec![
        ("Remote-User".to_string(), "editorman".to_string()),
        (
            "Remote-Email".to_string(),
            "editorman@example.com".to_string(),
        ),
        ("Content-Type".to_string(), ctype),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &upload_h, &body).await;
    assert_eq!(status, 200, "upload");

    // The editor page pre-fills the file.
    let (status, body) = http(server.addr, "GET", "/files/edit?file=note.md", &h, b"").await;
    assert_eq!(status, 200, "editor page");
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("# Original"), "content pre-filled");
    assert!(html.contains("note.md"), "file named");

    // Capture the pre-edit ETag.
    let (status, body) = http(server.addr, "GET", "/files/meta?file=note.md", &json_h, b"").await;
    assert_eq!(status, 200);
    let before: serde_json::Value = serde_json::from_slice(&body).expect("meta json");
    let etag_before = before["etag"].as_str().unwrap().to_string();

    // Save through the JSON endpoint.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/edit",
        &form_json,
        &urlencoded_body(&[
            ("file", "note.md"),
            (
                "content",
                "# Edited\n\nSecond draft, much longer than before.\n",
            ),
        ]),
    )
    .await;
    assert_eq!(status, 200, "save");
    assert_eq!(
        std::fs::read_to_string(data_dir.path().join("users/editorman/files/note.md"))
            .expect("saved file"),
        "# Edited\n\nSecond draft, much longer than before.\n"
    );

    // The ETag changed (the content length changed).
    let (status, body) = http(server.addr, "GET", "/files/meta?file=note.md", &json_h, b"").await;
    assert_eq!(status, 200);
    let after: serde_json::Value = serde_json::from_slice(&body).expect("meta json");
    assert_ne!(
        after["etag"].as_str().unwrap(),
        etag_before,
        "etag refreshed by the save"
    );

    // Binaries are refused by the editor page.
    let (status, body) = http(server.addr, "GET", "/files/edit?file=blob.bin", &h, b"").await;
    assert_eq!(status, 200, "editor page for binary");
    assert!(String::from_utf8_lossy(&body).contains("Cannot edit this file"));

    // A nested file's breadcrumb shows its full path: each ancestor
    // directory links to the All Files tree deep-linked to that directory.
    let (ctype, body) = multipart(
        "Docs",
        &[("file", Some("Invoices/inv.txt"), b"invoice\n".to_vec())],
    );
    let upload_h: Vec<(String, String)> = vec![
        ("Remote-User".to_string(), "editorman".to_string()),
        (
            "Remote-Email".to_string(),
            "editorman@example.com".to_string(),
        ),
        ("Content-Type".to_string(), ctype),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &upload_h, &body).await;
    assert_eq!(status, 200, "nested upload");
    let (status, body) = http(
        server.addr,
        "GET",
        "/files/edit?file=Docs%2FInvoices%2Finv.txt",
        &h,
        b"",
    )
    .await;
    assert_eq!(status, 200, "nested editor page");
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains(">Docs</span>"), "Docs crumb links");
    assert!(
        page.contains("/files?dir=Docs/Invoices"),
        "Invoices crumb deep-links"
    );
    assert!(page.contains(">Invoices</span>"), "Invoices crumb links");
    assert!(
        page.contains("aria-current=\"page\""),
        "file name is the current page"
    );
    // The single-level file from earlier keeps the simple breadcrumb.
    let (status, body) = http(server.addr, "GET", "/files/edit?file=note.md", &h, b"").await;
    assert_eq!(status, 200);
    let simple = String::from_utf8_lossy(&body);
    assert!(simple.contains("All Files"));
    assert!(simple.contains("edit_note"));

    // Saving to a missing file is a 404.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/edit",
        &form_json,
        &urlencoded_body(&[("file", "nope.md"), ("content", "x")]),
    )
    .await;
    assert_eq!(status, 404, "save to missing file");

    server._handle.abort();
}

/// Editor saves above actix's 32 KiB `FormConfig` default: the errors audit
/// (finding 1 / triage #8) found the editor advertised a 2 MiB limit while
/// every urlencoded save above ~32 KiB failed with a bare 413 and no test
/// covered it. A ~100 KiB save must succeed (200 + exact content) and an
/// oversize (> 2 MiB) save must be rejected by the app (400), proving the
/// load/save symmetry the audit asked for.
#[actix_web::test]
async fn editor_roundtrip_over_32k() {
    let data_dir = temp_data_dir("editor-big");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("editorbig", "editorbig@example.com");
    let mut json_h = h.clone();
    json_h.push(("Accept".to_string(), "application/json".to_string()));

    // ~112 KiB of text — above the old 32 KiB transport cap, below the
    // 2 MiB editor limit.
    let big: String = "lorem ipsum dolor sit amet, consectetur adipiscing elit.\n".repeat(2048);
    assert!(big.len() > 32 * 1024 && big.len() < 2 * 1024 * 1024);

    let (ctype, body) = multipart("", &[("file", Some("big.txt"), big.as_bytes().to_vec())]);
    let upload_h: Vec<(String, String)> = vec![
        ("Remote-User".to_string(), "editorbig".to_string()),
        (
            "Remote-Email".to_string(),
            "editorbig@example.com".to_string(),
        ),
        ("Content-Type".to_string(), ctype),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &upload_h, &body).await;
    assert_eq!(status, 200, "upload");

    // Save different content of a comparable size through the editor form.
    let replacement: String = "EDITED-LINE\n"
        .repeat(big.len() / 12 + 1)
        .chars()
        .take(big.len())
        .collect();
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/edit",
        &json_h,
        &urlencoded_body(&[("file", "big.txt"), ("content", &replacement)]),
    )
    .await;
    assert_eq!(status, 200, "save over the old 32 KiB cap");
    assert_eq!(
        std::fs::read_to_string(data_dir.path().join("users/editorbig/files/big.txt"))
            .expect("saved file"),
        replacement
    );

    // The editor page pre-fills an oversize file's *content* past 2 MiB:
    // the save must be rejected by the app with 400 (load/save symmetry),
    // not silently written.
    let oversize: String = "x".repeat(2 * 1024 * 1024 + 16);
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/edit",
        &json_h,
        &urlencoded_body(&[("file", "big.txt"), ("content", &oversize)]),
    )
    .await;
    assert_eq!(status, 400, "oversize save rejected");
    assert_eq!(
        std::fs::read_to_string(data_dir.path().join("users/editorbig/files/big.txt"))
            .expect("saved file"),
        replacement,
        "oversize save left the old content intact"
    );

    server._handle.abort();
}

/// Share creation in JSON mode (as the detail pane uses it) returns the
/// link; the metadata payload lists it; revoking removes it everywhere.
#[actix_web::test]
async fn share_json_create_and_revoke() {
    let data_dir = temp_data_dir("share-json");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("sharer", "sharer@example.com");
    let mut json_h = h.clone();
    json_h.push(("Accept".to_string(), "application/json".to_string()));
    // `headers()` already carries the urlencoded Content-Type.
    let mut form_json = h.clone();
    form_json.push(("Accept".to_string(), "application/json".to_string()));

    let (ctype, body) = multipart(
        "",
        &[("file", Some("shared.txt"), b"shared payload\n".to_vec())],
    );
    let upload_h: Vec<(String, String)> = vec![
        ("Remote-User".to_string(), "sharer".to_string()),
        ("Remote-Email".to_string(), "sharer@example.com".to_string()),
        ("Content-Type".to_string(), ctype),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &upload_h, &body).await;
    assert_eq!(status, 200, "upload");

    // Create a password-protected share through the JSON endpoint.
    let (status, body) = http(
        server.addr,
        "POST",
        "/files/share",
        &form_json,
        &urlencoded_body(&[("file", "shared.txt"), ("password", "s3cret")]),
    )
    .await;
    assert_eq!(status, 200, "share created");
    let created: serde_json::Value = serde_json::from_slice(&body).expect("share json");
    let token = created["token"].as_str().unwrap().to_string();
    let url = created["url"].as_str().unwrap().to_string();
    assert!(
        url.ends_with(&format!("/s/{token}")),
        "url points at the share"
    );

    // The detail payload lists the share as password-protected.
    let (status, body) = http(
        server.addr,
        "GET",
        "/files/meta?file=shared.txt",
        &json_h,
        b"",
    )
    .await;
    assert_eq!(status, 200);
    let meta: serde_json::Value = serde_json::from_slice(&body).expect("meta json");
    let shares = meta["shares"].as_array().expect("shares array");
    assert_eq!(shares.len(), 1);
    assert_eq!(shares[0]["token"].as_str().unwrap(), token);
    assert!(shares[0]["password_protected"].as_bool().unwrap());
    assert!(
        shares[0]["url"]
            .as_str()
            .unwrap()
            .ends_with(&format!("/s/{token}"))
    );

    // The public page works.
    let (status, _) = http(
        server.addr,
        "GET",
        &format!("/s/{token}"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "public share page");

    // Revoke it.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/share-delete",
        &form_json,
        &urlencoded_body(&[("token", token.as_str())]),
    )
    .await;
    assert_eq!(status, 200, "revoke");

    // Gone from the detail payload and the public URL; revoking again 404s.
    let (status, body) = http(
        server.addr,
        "GET",
        "/files/meta?file=shared.txt",
        &json_h,
        b"",
    )
    .await;
    assert_eq!(status, 200);
    let meta: serde_json::Value = serde_json::from_slice(&body).expect("meta json");
    assert_eq!(meta["shares"].as_array().unwrap().len(), 0);
    let (status, _) = http(
        server.addr,
        "GET",
        &format!("/s/{token}"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 404, "revoked share page");
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/share-delete",
        &form_json,
        &urlencoded_body(&[("token", token.as_str())]),
    )
    .await;
    assert_eq!(status, 404, "revoking twice");

    server._handle.abort();
}

/// Directory share: server-rendered top-level listing, lazy `/children`
/// fragments, `?path=` child downloads (jail-contained), the streaming
/// folder zip, cookie-based password unlocks, and the tree's share count
/// for the folder row.
#[actix_web::test]
async fn share_directory_tree() {
    let data_dir = temp_data_dir("share-dir");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let owner_h = headers("dirowner", "dirowner@example.com");

    // Reports/ with a nested file tree.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/mkdir",
        &owner_h,
        &form_body(&[("dir", ""), ("name", "Reports")]),
    )
    .await;
    assert_eq!(status, 200, "mkdir Reports");
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/mkdir",
        &owner_h,
        &form_body(&[("dir", "Reports"), ("name", "Sub")]),
    )
    .await;
    assert_eq!(status, 200, "mkdir Reports/Sub");

    let upload = |dir: &'static str, name: &'static str, content: &'static str| async move {
        let (ctype, body) = multipart(dir, &[("file", Some(name), content.as_bytes().to_vec())]);
        let hdrs = vec![
            ("Remote-User".to_string(), "dirowner".to_string()),
            ("Content-Type".to_string(), ctype),
        ];
        http(server.addr, "POST", "/files/upload", &hdrs, &body).await
    };
    let (status, _) = upload("Reports", "quarter.txt", "Q3 numbers look good").await;
    assert_eq!(status, 200, "upload quarter.txt");
    let (status, _) = upload("Reports/Sub", "deep.txt", "deep payload").await;
    assert_eq!(status, 200, "upload deep.txt");

    /// Create a share through the JSON endpoint and return its token.
    async fn create_share(addr: SocketAddr, file: &str, password: &str, expires: &str) -> String {
        let mut h = headers("dirowner", "dirowner@example.com");
        h.push(("Accept".to_string(), "application/json".to_string()));
        let mut pairs: Vec<(&str, &str)> = vec![("file", file)];
        if !password.is_empty() {
            pairs.push(("password", password));
        }
        if !expires.is_empty() {
            pairs.push(("expires", expires));
        }
        let (status, body) = http(addr, "POST", "/files/share", &h, &urlencoded_body(&pairs)).await;
        assert_eq!(status, 200, "share created");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("share json");
        json["token"].as_str().unwrap_or_default().to_string()
    }

    let token = create_share(server.addr, "Reports", "", "").await;
    assert!(!token.is_empty(), "folder share token");

    // Landing page: server-rendered top-level listing, zip button, lazy hooks.
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{token}"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "folder share landing");
    let html = String::from_utf8_lossy(&body).to_string();
    assert!(html.contains("Shared folder"), "folder title");
    assert!(html.contains(">Sub<"), "top-level folder listed");
    assert!(html.contains("quarter.txt"), "top-level file listed");
    assert!(html.contains("data-kids"), "subfolder lazy-load hook");
    assert!(html.contains("download.zip"), "zip download button");
    assert!(!html.contains("deep.txt"), "children load lazily");

    // /children fragments list one level; no full page in the markup.
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{token}/children?dir="),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "children of share root");
    let frag = String::from_utf8_lossy(&body).to_string();
    assert!(frag.contains("quarter.txt"), "root children list files");
    assert!(frag.contains("data-kids"), "root children list folders");
    assert!(!frag.contains("<html"), "fragment is markup only");

    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{token}/children?dir=Sub"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "children of Sub");
    assert!(
        String::from_utf8_lossy(&body).contains("deep.txt"),
        "nested file listed"
    );

    // Individual child download; jail traversal is rejected.
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{token}/download?path=Sub%2Fdeep.txt"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "child download");
    assert_eq!(body, b"deep payload");

    let (status, _) = http(
        server.addr,
        "GET",
        &format!("/s/{token}/download?path=..%2F..%2F.."),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 404, "traversal clamped to the share");

    // Folder root without ?path redirects to the listing.
    let raw = http_raw(
        server.addr,
        "GET",
        &format!("/s/{token}/download"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert!(
        raw.starts_with("HTTP/1.1 302"),
        "folder root download redirects"
    );
    assert_eq!(
        location(&raw).map(|l| l.trim().to_string()),
        Some(format!("/s/{token}"))
    );

    // The folder zip streams the whole tree.
    let raw = http_raw_bytes(
        server.addr,
        "GET",
        &format!("/s/{token}/download.zip"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert!(
        String::from_utf8_lossy(&raw)
            .to_ascii_lowercase()
            .contains("content-disposition"),
        "zip disposition"
    );
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .unwrap_or(raw.len());
    let zip = &raw[sep..];
    assert!(
        zip.windows(4).any(|w| w == b"PK\x03\x04"),
        "zip local file header"
    );
    assert!(
        zip.windows(4).any(|w| w == b"PK\x05\x06"),
        "zip end-of-central-directory"
    );
    let text = String::from_utf8_lossy(zip);
    assert!(
        text.contains("quarter.txt"),
        "zip contains the top-level file"
    );
    assert!(
        text.contains("Sub/deep.txt"),
        "zip contains the nested file"
    );

    // The owner's tree counts the folder share on the folder row.
    let (status, body) = http(server.addr, "GET", "/files/tree?dir=", &owner_h, b"").await;
    assert_eq!(status, 200, "tree");
    let tree: serde_json::Value = serde_json::from_slice(&body).expect("tree json");
    let entries = tree["entries"].as_array().expect("entries array");
    let reports = entries
        .iter()
        .find(|e| e["name"] == "Reports")
        .expect("Reports entry");
    assert_eq!(
        reports["share_count"],
        serde_json::json!(1),
        "folder share counted"
    );

    // Password-protected folder share: locked landing, gated children and
    // downloads, cookie-based unlock.
    let locked = create_share(server.addr, "Reports", "s3cret", "").await;
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{locked}"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "locked folder landing");
    let html = String::from_utf8_lossy(&body).to_string();
    assert!(html.contains("Access Password"), "password form shown");
    assert!(
        !html.contains("quarter.txt"),
        "contents hidden while locked"
    );

    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{locked}/children?dir="),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "locked children answer with a message");
    assert!(
        String::from_utf8_lossy(&body).contains("password protected"),
        "locked children message"
    );

    let (status, _) = http(
        server.addr,
        "GET",
        &format!("/s/{locked}/download?path=quarter.txt"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 403, "locked download");
    let (status, _) = http(
        server.addr,
        "GET",
        &format!("/s/{locked}/download.zip"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 403, "locked zip");

    // Query unlock renders the listing and sets the unlock cookie.
    let raw = http_raw(
        server.addr,
        "GET",
        &format!("/s/{locked}?password=s3cret"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert!(raw.starts_with("HTTP/1.1 200"), "query unlock renders");
    assert!(raw.contains("quarter.txt"), "query unlock lists contents");
    let cookie = set_cookie(&raw).expect("unlock cookie on query unlock");
    assert!(
        cookie.starts_with(&format!("mj_share_{locked}=")),
        "cookie name scoped to the share"
    );
    // Batch-2 item: the unlock cookie carries the stored hash, not the
    // plaintext password (hash-at-rest in the cookie jar).
    assert!(
        !cookie.contains("s3cret"),
        "cookie value is the hash, not the plaintext password: {cookie}"
    );

    // The cookie alone unlocks later requests — no password in any URL.
    let cookie_pair = cookie.split(';').next().unwrap_or_default();
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{locked}/children?dir="),
        &[("Cookie", cookie_pair)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "cookie unlocks children");
    assert!(String::from_utf8_lossy(&body).contains("quarter.txt"));
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{locked}/download?path=quarter.txt"),
        &[("Cookie", cookie_pair)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "cookie unlocks download");
    assert_eq!(body, b"Q3 numbers look good");

    // The unlock form POSTs back to /s/{token} and sets the cookie too; a
    // wrong password re-shows the form.
    let raw = http_raw(
        server.addr,
        "POST",
        &format!("/s/{locked}"),
        &owner_h,
        &form_body(&[("password", "s3cret")]),
    )
    .await;
    assert!(raw.starts_with("HTTP/1.1 200"), "POST unlock renders");
    assert!(raw.contains("quarter.txt"));
    assert!(
        raw.contains(&format!("mj_share_{locked}=")),
        "POST unlock sets the cookie"
    );
    let (status, body) = http(
        server.addr,
        "POST",
        &format!("/s/{locked}"),
        &owner_h,
        &form_body(&[("password", "nope")]),
    )
    .await;
    assert_eq!(status, 200, "wrong password re-shows the form");
    assert!(String::from_utf8_lossy(&body).contains("Access Password"));

    // Expiry: an expired folder share is gone everywhere.
    let expired = create_share(server.addr, "Reports", "", "2000-01-01").await;
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{expired}"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "expired page renders");
    assert!(String::from_utf8_lossy(&body).contains("expired"));
    let (status, _) = http(
        server.addr,
        "GET",
        &format!("/s/{expired}/download"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 410, "expired download is gone");
    let (status, _) = http(
        server.addr,
        "GET",
        &format!("/s/{expired}/download.zip"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 410, "expired zip is gone");

    server._handle.abort();
}

/// Re-indexing (and renaming) must not destroy public shares: the files
/// survive, so the shares must survive with them — pointing at the item's
/// new index row after the rebuild.
#[actix_web::test]
async fn reindex_preserves_shares() {
    let data_dir = temp_data_dir("reindex-shares");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    // Seed an admin (the first user bootstraps as one, but be explicit).
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.path().to_path_buf();
    // The tests simulate the Caddy + Authelia deployment: header auth must
    // be explicitly enabled now that it defaults to off (SEC-ARCH #4).
    cfg.auth.proxy_mode = true;
    auth::users::create_user(&pool, &cfg, "reidxadmin", "reidxadmin@example.com", "admin")
        .await
        .expect("admin");
    let admin_h = headers("reidxadmin", "reidxadmin@example.com");

    // A shared file and a shared directory with a nested file.
    let (ctype, body) = multipart("", &[("file", Some("top.txt"), b"top payload".to_vec())]);
    let upload_h = vec![
        ("Remote-User".to_string(), "reidxadmin".to_string()),
        ("Content-Type".to_string(), ctype),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &upload_h, &body).await;
    assert_eq!(status, 200, "upload top.txt");

    let (ctype, body) = multipart(
        "Reports",
        &[
            ("file", Some("quarter.txt"), b"Q3 numbers".to_vec()),
            ("file", Some("Sub/deep.txt"), b"deep payload".to_vec()),
        ],
    );
    let upload_sub = vec![
        ("Remote-User".to_string(), "reidxadmin".to_string()),
        ("Content-Type".to_string(), ctype),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &upload_sub, &body).await;
    assert_eq!(status, 200, "upload Reports tree");

    /// Create a share and return its token.
    async fn create_share(addr: SocketAddr, file: &str) -> String {
        let mut h = headers("reidxadmin", "reidxadmin@example.com");
        h.push(("Accept".to_string(), "application/json".to_string()));
        let (status, body) = http(
            addr,
            "POST",
            "/files/share",
            &h,
            &urlencoded_body(&[("file", file)]),
        )
        .await;
        assert_eq!(status, 200, "share created");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("share json");
        json["token"].as_str().unwrap_or_default().to_string()
    }
    let file_token = create_share(server.addr, "top.txt").await;
    let dir_token = create_share(server.addr, "Reports").await;

    // Baseline: both shares serve their content.
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{file_token}/download"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "baseline file download");
    assert_eq!(body, b"top payload");

    // Re-index all users from the admin console.
    let (status, _) = http(server.addr, "POST", "/admin/reindex", &admin_h, b"").await;
    assert_eq!(status, 200, "reindex");

    // The file share survived — same token, same content.
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{file_token}/download"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "file share survives reindex");
    assert_eq!(body, b"top payload");

    // The directory share survived — landing lists the child, the child
    // downloads, and the zip streams.
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{dir_token}"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "dir share landing");
    assert!(
        String::from_utf8_lossy(&body).contains("quarter.txt"),
        "dir share lists children"
    );
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{dir_token}/download?path=Sub%2Fdeep.txt"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "dir child download");
    assert_eq!(body, b"deep payload");

    // No duplicate share rows: exactly two shares exist.
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public_shares")
        .fetch_one(&pool)
        .await
        .expect("share count");
    assert_eq!(count, 2, "no duplicate shares after reindex");

    // Renaming the shared file keeps its share working (the share follows
    // the item to its new path).
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/rename",
        &admin_h,
        &form_body(&[("dir", ""), ("from", "top.txt"), ("to", "top2.txt")]),
    )
    .await;
    assert_eq!(status, 200, "rename file");
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{file_token}/download"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "file share survives rename");
    assert_eq!(body, b"top payload");

    // Renaming the shared directory keeps its share working at the same
    // relative child paths.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/rename",
        &admin_h,
        &form_body(&[("dir", ""), ("from", "Reports"), ("to", "Reports2")]),
    )
    .await;
    assert_eq!(status, 200, "rename dir");
    let (status, body) = http(
        server.addr,
        "GET",
        &format!("/s/{dir_token}/download?path=Sub%2Fdeep.txt"),
        &[] as &[(&str, &str)],
        b"",
    )
    .await;
    assert_eq!(status, 200, "dir share survives directory rename");
    assert_eq!(body, b"deep payload");

    server._handle.abort();
}

/// A request that dies mid-stream (client cancel, stalled transfer) must not
/// leave `.part` staging orphans behind: the upload handler's error path
/// deletes every staging file it created, even when the body ends without
/// the closing boundary.
#[actix_web::test]
async fn aborted_upload_leaves_no_orphans() {
    let data_dir = temp_data_dir("abort-upload");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.path().to_path_buf();
    // The tests simulate the Caddy + Authelia deployment: header auth must
    // be explicitly enabled now that it defaults to off (SEC-ARCH #4).
    cfg.auth.proxy_mode = true;
    auth::users::create_user(&pool, &cfg, "abortadmin", "abortadmin@example.com", "admin")
        .await
        .expect("user");
    let root = my_jcloud::webdav::storage::user_root(&cfg, "abortadmin");
    std::fs::create_dir_all(&root).expect("root");

    // Headers first, then a multipart body whose file part never finishes:
    // the client vanishes mid-stream (EOF without the closing boundary),
    // exactly like a cancelled or stalled upload.
    let mut stream = std::net::TcpStream::connect(server.addr).expect("connect");
    stream.set_nodelay(true).ok();
    let mut body: Vec<u8> = concat!(
        "--bx\r\n",
        "Content-Disposition: form-data; name=\"dir\"\r\n\r\n",
        "dropdir\r\n",
        "--bx\r\n",
        "Content-Disposition: form-data; name=\"file\"; filename=\"deep/huge.bin\"\r\n\r\n",
    )
    .as_bytes()
    .to_vec();
    body.extend(std::iter::repeat_n(0xABu8, 64 * 1024));
    let head: Vec<u8> = format!(
        "POST /files/upload HTTP/1.1\r\nHost: localhost\r\nRemote-User: abortadmin\r\nRemote-Email: abortadmin@example.com\r\nContent-Type: multipart/form-data; boundary=bx\r\nContent-Length: {}\r\n\r\n",
        body.len(),
    )
    .into_bytes();
    use std::io::Write as _;
    stream.write_all(&head).expect("write head");
    stream.write_all(&body).expect("write body");
    drop(stream); // client aborts

    // The handler must notice the EOF, delete the staged .part files, and
    // remove the staging directories it emptied.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let mut stack = vec![root.clone()];
        let mut orphans = Vec::new();
        let mut hidden = Vec::new();
        while let Some(dir) = stack.pop() {
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        if entry.file_name().to_string_lossy().starts_with('.') {
                            hidden.push(path.clone());
                        }
                        stack.push(path);
                    } else if path
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().ends_with(".part"))
                    {
                        orphans.push(path);
                    }
                }
            }
        }
        if orphans.is_empty() && hidden.is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "abort left staging debris: orphans {orphans:?}, hidden dirs {hidden:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    server._handle.abort();
}

/// A successful upload of relative-path files leaves no hidden staging
/// directories behind: the commit's renames empty them (`.Staging/` and its
/// nested `.Staging/Deep/`), and the handler removes them — while a flat
/// upload's target directory (not hidden) stays.
#[actix_web::test]
async fn upload_leaves_no_staging_dirs() {
    let data_dir = temp_data_dir("staging-prune");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.path().to_path_buf();
    // The tests simulate the Caddy + Authelia deployment: header auth must
    // be explicitly enabled now that it defaults to off (SEC-ARCH #4).
    cfg.auth.proxy_mode = true;
    auth::users::create_user(&pool, &cfg, "pruneadmin", "pruneadmin@example.com", "admin")
        .await
        .expect("user");
    let root = my_jcloud::webdav::storage::user_root(&cfg, "pruneadmin");

    let (ctype, body) = multipart(
        "",
        &[
            (
                "file",
                Some("Staging/Deep/note.txt"),
                b"staged content".to_vec(),
            ),
            ("file", Some("flat.txt"), b"flat content".to_vec()),
        ],
    );
    let h = vec![
        ("Remote-User".to_string(), "pruneadmin".to_string()),
        ("Content-Type".to_string(), ctype),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &h, &body).await;
    assert_eq!(status, 200, "upload");

    // Committed at their relative paths...
    assert_eq!(
        std::fs::read(root.join("Staging/Deep/note.txt")).expect("committed file"),
        b"staged content"
    );
    assert_eq!(
        std::fs::read(root.join("flat.txt")).expect("flat file"),
        b"flat content"
    );
    // ...and no hidden staging dirs remain (`.Staging/` and `.Staging/Deep/`).
    let mut stack = vec![root.clone()];
    let mut hidden = Vec::new();
    while let Some(dir) = stack.pop() {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if entry.file_name().to_string_lossy().starts_with('.') {
                        hidden.push(path.clone());
                    }
                    stack.push(path);
                }
            }
        }
    }
    assert!(hidden.is_empty(), "staging dirs left behind: {hidden:?}");

    server._handle.abort();
}

/// The upload commit's batched ETag propagation converges to the same
/// ETags the re-index's bottom-up pass produces: upload a folder tree
/// (including an empty folder), record every row's ETag, re-index through
/// the admin route, and assert nothing moved.
#[actix_web::test]
async fn upload_batched_etags_match_reindex() {
    let data_dir = temp_data_dir("etag-converge");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.path().to_path_buf();
    // The tests simulate the Caddy + Authelia deployment: header auth must
    // be explicitly enabled now that it defaults to off (SEC-ARCH #4).
    cfg.auth.proxy_mode = true;
    auth::users::create_user(&pool, &cfg, "etaguser", "etaguser@example.com", "admin")
        .await
        .expect("user");

    let (ctype, body) = multipart(
        "",
        &[
            ("file", Some("Tree/Deep/a.txt"), b"aaa".to_vec()),
            ("file", Some("Tree/Deep/b.txt"), b"bbb".to_vec()),
            ("file", Some("Tree/c.txt"), b"ccc".to_vec()),
            ("file", Some("flat.txt"), b"ddd".to_vec()),
            ("dname", None, b"EmptyDir".to_vec()),
        ],
    );
    let h = vec![
        ("Remote-User".to_string(), "etaguser".to_string()),
        ("Content-Type".to_string(), ctype),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &h, &body).await;
    assert_eq!(status, 200, "upload");

    async fn all_etags(pool: &sqlx::SqlitePool) -> std::collections::BTreeMap<String, String> {
        sqlx::query_as::<_, (String, String)>(
            "SELECT rel_path, etag FROM files_metadata WHERE \
             user_id = (SELECT id FROM users WHERE username = 'etaguser')",
        )
        .fetch_all(pool)
        .await
        .expect("etags")
        .into_iter()
        .collect()
    }

    let before = all_etags(&pool).await;
    for dir in ["Tree", "Tree/Deep", "EmptyDir"] {
        assert!(
            before.contains_key(dir),
            "directory row '{dir}' exists (found: {:?})",
            before.keys().collect::<Vec<_>>()
        );
    }

    // Re-index through the admin console's route (sync_tree's bottom-up pass).
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/reindex",
        &[
            ("Remote-User", "etaguser"),
            ("Content-Type", "application/x-www-form-urlencoded"),
        ],
        b"",
    )
    .await;
    assert_eq!(status, 200, "reindex");

    let after = all_etags(&pool).await;
    assert_eq!(
        before, after,
        "batched upload propagation converges with the re-index"
    );

    server._handle.abort();
}

/// The periodic staging sweep removes orphaned `.part` files (and the empty
/// hidden directories they lived in), drops their index rows, and recomputes
/// the quota; fresh staging files (an upload in flight) and genuine user
/// files that merely end in `.part` stay.
#[actix_web::test]
async fn sweep_stale_parts_deletes_orphans() {
    let data_dir = temp_data_dir("sweep-parts");
    let pool = db::init_pool(data_dir.path()).await.expect("pool");
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.path().to_path_buf();
    // The tests simulate the Caddy + Authelia deployment: header auth must
    // be explicitly enabled now that it defaults to off (SEC-ARCH #4).
    cfg.auth.proxy_mode = true;
    auth::users::create_user(&pool, &cfg, "sweepuser", "sweepuser@example.com", "admin")
        .await
        .expect("user");
    let root = my_jcloud::webdav::storage::user_root(&cfg, "sweepuser");
    std::fs::create_dir_all(root.join(".Old")).expect("staging dir");
    std::fs::create_dir_all(root.join("sub")).expect("user dir");
    std::fs::write(root.join("sub").join("keep.txt"), b"keep").expect("user file");

    // An orphaned staging file, older than the 6-hour cutoff.
    let old = root.join(".Old").join("IMG_9.1797691729274737080.part");
    std::fs::write(&old, b"orphan bytes").expect("old part");
    let old_time = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(7 * 3600))
        .unwrap();
    std::fs::File::open(&old)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(old_time))
        .unwrap();
    // An empty hidden directory older than the cutoff (aborted-upload leftover).
    let empty_hidden = root.join(".Empty");
    std::fs::create_dir_all(&empty_hidden).expect("empty hidden");
    std::fs::File::open(&empty_hidden)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(old_time))
        .unwrap();
    // A fresh staging file: an upload could be in flight — must survive.
    std::fs::write(root.join("fresh.1797691729000000000.part"), b"in flight").expect("fresh part");
    // A genuine user file that merely ends in .part — must survive.
    std::fs::write(root.join("archive.part"), b"user data").expect("user file");

    // Index the orphan and inflate the quota figure, so the sweep's row
    // deletion + recompute are both observable.
    let user_id: String = sqlx::query_scalar("SELECT id FROM users WHERE username = ?")
        .bind("sweepuser")
        .fetch_one(&pool)
        .await
        .expect("user id");
    my_jcloud::webdav::storage::sync_entry(&pool, &user_id, &root, &old)
        .await
        .expect("index orphan");
    sqlx::query("UPDATE users SET used_bytes = 500 WHERE id = ?")
        .bind(&user_id)
        .execute(&pool)
        .await
        .expect("inflate used");

    let removed = my_jcloud::webdav::storage::sweep_stale_parts(&pool, &cfg)
        .await
        .expect("sweep");
    assert_eq!(
        removed, 3,
        "stale file + its emptied hidden dir + the pre-existing empty hidden dir"
    );
    assert!(!old.exists(), "stale staging file removed");
    assert!(
        !root.join(".Old").exists(),
        "its emptied hidden dir removed"
    );
    assert!(!empty_hidden.exists(), "empty hidden dir removed");
    assert!(
        root.join("fresh.1797691729000000000.part").exists(),
        "fresh staging file survives"
    );
    assert!(
        root.join("archive.part").exists(),
        "user .part file survives"
    );
    assert!(
        root.join("sub").join("keep.txt").exists(),
        "untouched user dir survives"
    );

    let after: i64 = sqlx::query_scalar("SELECT used_bytes FROM users WHERE id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("used after");
    assert_eq!(after, 0, "index row dropped and quota recomputed");
}

/// The admin console's "Public Share Links" panel shows every share across
/// all users; the settings page shows only the viewer's own; revocation works
/// from both sides (and is scoped correctly).
#[actix_web::test]
async fn share_listing_panels() {
    let data_dir = temp_data_dir("share-panels");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    // Seed an admin and a regular user.
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.path().to_path_buf();
    // The tests simulate the Caddy + Authelia deployment: header auth must
    // be explicitly enabled now that it defaults to off (SEC-ARCH #4).
    cfg.auth.proxy_mode = true;
    auth::users::create_user(&pool, &cfg, "overlord", "overlord@example.com", "admin")
        .await
        .expect("admin");
    auth::users::create_user(&pool, &cfg, "mallory", "mallory@example.com", "user")
        .await
        .expect("user");

    let admin_h = headers("overlord", "overlord@example.com");
    let mallory_h = headers("mallory", "mallory@example.com");

    /// Upload one file as a given user and return nothing (the index picks
    /// the file up synchronously, so the share can point at it immediately).
    async fn upload(addr: SocketAddr, user: &str, name: &str) {
        let (ctype, body) = multipart("", &[("file", Some(name), b"payload".to_vec())]);
        let hdrs = vec![
            ("Remote-User".to_string(), user.to_string()),
            ("Content-Type".to_string(), ctype),
        ];
        let (status, _) = http(addr, "POST", "/files/upload", &hdrs, &body).await;
        assert_eq!(status, 200, "upload {name} as {user}");
    }
    upload(server.addr, "mallory", "mallory-report.txt").await;
    upload(server.addr, "overlord", "overlord-notes.txt").await;

    /// Create a share through the JSON endpoint and return its token.
    async fn create_share(
        addr: SocketAddr,
        user: &str,
        file: &str,
        password: &str,
        expires: &str,
    ) -> String {
        let mut h = headers(user, &format!("{user}@example.com"));
        h.push(("Accept".to_string(), "application/json".to_string()));
        let mut pairs: Vec<(&str, &str)> = vec![("file", file)];
        if !password.is_empty() {
            pairs.push(("password", password));
        }
        if !expires.is_empty() {
            pairs.push(("expires", expires));
        }
        let (status, body) = http(addr, "POST", "/files/share", &h, &urlencoded_body(&pairs)).await;
        assert_eq!(status, 200, "share created for {user}");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("share json");
        json["token"].as_str().unwrap_or_default().to_string()
    }

    let m_password = create_share(
        server.addr,
        "mallory",
        "mallory-report.txt",
        "pw1",
        "2099-01-02",
    )
    .await;
    let m_expired = create_share(
        server.addr,
        "mallory",
        "mallory-report.txt",
        "",
        "2000-01-01",
    )
    .await;
    let o_open = create_share(server.addr, "overlord", "overlord-notes.txt", "", "").await;

    // Admin console: every share, every owner, with password/expiry state.
    let (status, body) = http(server.addr, "GET", "/admin", &admin_h, b"").await;
    assert_eq!(status, 200, "admin dashboard");
    let html = String::from_utf8_lossy(&body).to_string();
    assert!(html.contains("Public Share Links"), "shares panel heading");
    assert!(html.contains("mallory-report.txt"), "mallory's item listed");
    assert!(
        html.contains("overlord-notes.txt"),
        "overlord's item listed"
    );
    assert!(
        html.contains(&format!("/s/{m_password}")),
        "mallory share link"
    );
    assert!(
        html.contains(&format!("/s/{o_open}")),
        "overlord share link"
    );
    // Password state badges.
    assert!(html.contains(">Set<"), "password-set badge");
    assert!(html.contains(">Open<"), "open badge");
    // Expiry rendering: future, past, none.
    assert!(html.contains("expires 2099-01-02"), "future expiry shown");
    assert!(html.contains("expired 2000-01-01"), "past expiry shown");
    assert!(html.contains("Never"), "no-expiry share shown");
    assert!(html.contains("3 links"), "share count summary");
    assert!(
        html.contains("2 active"),
        "active count (the expired one excluded)"
    );

    // Settings page: only mallory's own shares.
    let (status, body) = http(server.addr, "GET", "/settings", &mallory_h, b"").await;
    assert_eq!(status, 200, "settings page");
    let html = String::from_utf8_lossy(&body).to_string();
    assert!(
        html.contains("My Public Share Links"),
        "shares card heading"
    );
    assert!(
        html.contains(&format!("/s/{m_password}")),
        "own share listed"
    );
    assert!(
        html.contains(&format!("/s/{m_expired}")),
        "expired own share listed"
    );
    assert!(
        !html.contains(&format!("/s/{o_open}")),
        "other user's share hidden"
    );
    assert!(
        !html.contains("overlord-notes.txt"),
        "other user's item hidden"
    );

    // A non-admin cannot reach the admin console.
    let (status, _) = http(server.addr, "GET", "/admin", &mallory_h, b"").await;
    assert_eq!(status, 403, "non-admin forbidden");

    // Admin revokes another user's share.
    let (status, body) = http(
        server.addr,
        "POST",
        "/admin/share-delete",
        &admin_h,
        &urlencoded_body(&[("token", m_password.as_str())]),
    )
    .await;
    assert_eq!(status, 200, "admin revoke");
    assert!(
        String::from_utf8_lossy(&body).contains("revoked"),
        "revoke confirmation"
    );
    let (status, body) = http(server.addr, "GET", "/settings", &mallory_h, b"").await;
    assert_eq!(status, 200);
    let html = String::from_utf8_lossy(&body).to_string();
    assert!(
        !html.contains(&format!("/s/{m_password}")),
        "revoked share gone"
    );
    assert!(
        html.contains(&format!("/s/{m_expired}")),
        "sibling share remains"
    );

    // Settings revoke is owner-scoped: another user's token 404s.
    let (status, _) = http(
        server.addr,
        "POST",
        "/settings/share-delete",
        &mallory_h,
        &urlencoded_body(&[("token", o_open.as_str())]),
    )
    .await;
    assert_eq!(status, 404, "other user's share not revocable via settings");

    // Own settings revoke works.
    let (status, body) = http(
        server.addr,
        "POST",
        "/settings/share-delete",
        &mallory_h,
        &urlencoded_body(&[("token", m_expired.as_str())]),
    )
    .await;
    assert_eq!(status, 200, "settings revoke");
    assert!(
        String::from_utf8_lossy(&body).contains("revoked"),
        "revoke confirmation"
    );
    let (status, body) = http(server.addr, "GET", "/settings", &mallory_h, b"").await;
    assert_eq!(status, 200);
    let html = String::from_utf8_lossy(&body).to_string();
    assert!(
        html.contains("No public share links yet."),
        "empty state after revokes"
    );

    // Admin console empty state for the revoked shares.
    let (status, body) = http(server.addr, "GET", "/admin", &admin_h, b"").await;
    assert_eq!(status, 200);
    let html = String::from_utf8_lossy(&body).to_string();
    assert!(html.contains("1 links"), "only overlord's share remains");
    assert!(
        !html.contains(&format!("/s/{m_password}")),
        "revoked share gone from admin view"
    );

    server._handle.abort();
}

/// The tree UI's drag-and-drop posts several files with per-file `mtime`
/// parts interleaved; the server must pair each file with its own timestamp
/// and answer in JSON mode.
#[actix_web::test]
async fn upload_multi_file_interleaved_mtimes() {
    let data_dir = temp_data_dir("upload-multi");
    let server = spawn_server(data_dir.path().to_path_buf()).await;

    let old: i64 = 1_500_000_000;
    let new: i64 = 1_600_000_000;
    let (ctype, body) = multipart(
        "",
        &[
            ("file", Some("alpha.txt"), b"aaa".to_vec()),
            ("mtime", None, old.to_string().into_bytes()),
            ("file", Some("beta.txt"), b"bbbbb".to_vec()),
            ("mtime", None, new.to_string().into_bytes()),
        ],
    );
    let hdrs: Vec<(String, String)> = vec![
        ("Remote-User".to_string(), "uploadmaster".to_string()),
        ("Content-Type".to_string(), ctype),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    let (status, resp) = http(server.addr, "POST", "/files/upload", &hdrs, &body).await;
    assert_eq!(status, 200, "upload");
    let ok: serde_json::Value = serde_json::from_slice(&resp).expect("upload json");
    assert!(ok["ok"].as_bool().unwrap());
    assert_eq!(ok["saved"].as_array().unwrap().len(), 2);

    for (name, want) in [("alpha.txt", old), ("beta.txt", new)] {
        let path = data_dir.path().join("users/uploadmaster/files").join(name);
        let meta = std::fs::metadata(&path).unwrap();
        let secs = meta
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert_eq!(secs, want, "{name} kept its own mtime");
    }

    server._handle.abort();
}

/// Dragging a whole folder tree posts every file with its relative path as
/// the part filename (plus `dname` markers for empty folders). The server
/// must recreate the structure faithfully, keep per-file mtimes, index the
/// intermediate + empty directories, and sanitize jail escapes.
#[actix_web::test]
async fn upload_directory_tree_preserves_structure() {
    let data_dir = temp_data_dir("upload-tree");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let files_root = data_dir.path().join("users/foldermaster/files");

    let readme_mtime: i64 = 1_400_000_000;
    let beach_mtime: i64 = 1_500_000_000;
    let notes_mtime: i64 = 1_600_000_000;
    let (ctype, body) = multipart(
        "",
        &[
            // Empty-folder marker first (as the tree UI sends them).
            ("dname", None, b"EmptyFolder".to_vec()),
            ("file", Some("README.md"), b"# top level\n".to_vec()),
            ("mtime", None, readme_mtime.to_string().into_bytes()),
            ("file", Some("Photos/2024/beach.jpg"), b"jpeg-ish".to_vec()),
            ("mtime", None, beach_mtime.to_string().into_bytes()),
            ("file", Some("Photos/notes.txt"), b"field notes\n".to_vec()),
            ("mtime", None, notes_mtime.to_string().into_bytes()),
            // A `..` segment must not escape the jail; the file lands in root.
            ("file", Some("../trav.txt"), b"escaped?\n".to_vec()),
            ("mtime", None, readme_mtime.to_string().into_bytes()),
        ],
    );
    let hdrs: Vec<(String, String)> = vec![
        ("Remote-User".to_string(), "foldermaster".to_string()),
        ("Content-Type".to_string(), ctype),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    let (status, resp) = http(server.addr, "POST", "/files/upload", &hdrs, &body).await;
    assert_eq!(status, 200, "tree upload");
    let ok: serde_json::Value = serde_json::from_slice(&resp).expect("upload json");
    assert!(ok["ok"].as_bool().unwrap());
    let saved = ok["saved"].as_array().expect("saved array");
    let expected: serde_json::Value = serde_json::json!([
        "README.md",
        "Photos/2024/beach.jpg",
        "Photos/notes.txt",
        "trav.txt"
    ]);
    assert_eq!(
        saved,
        expected.as_array().unwrap(),
        "saved paths carry the relative structure"
    );

    // On-disk structure recreated faithfully.
    assert!(files_root.join("EmptyFolder").is_dir());
    assert!(files_root.join("Photos").is_dir());
    assert!(files_root.join("Photos/2024").is_dir());
    assert_eq!(
        std::fs::read_to_string(files_root.join("Photos/2024/beach.jpg")).unwrap(),
        "jpeg-ish"
    );
    assert_eq!(
        std::fs::read_to_string(files_root.join("Photos/notes.txt")).unwrap(),
        "field notes\n"
    );
    assert_eq!(
        std::fs::read_to_string(files_root.join("README.md")).unwrap(),
        "# top level\n"
    );
    // The `../trav.txt` segment was sanitized to `trav.txt` in the root.
    assert!(files_root.join("trav.txt").is_file());
    assert!(!data_dir.path().join("users/foldermaster/trav.txt").exists());

    // Per-file mtimes survived the nesting.
    for (rel, want) in [
        ("README.md", readme_mtime),
        ("Photos/2024/beach.jpg", beach_mtime),
        ("Photos/notes.txt", notes_mtime),
    ] {
        let meta = std::fs::metadata(files_root.join(rel)).unwrap();
        let secs = meta
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert_eq!(secs, want, "{rel} kept its own mtime");
    }

    // The tree lists the recreated structure.
    let json_h = vec![
        ("Remote-User".to_string(), "foldermaster".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    let (status, body) = http(server.addr, "GET", "/files/tree?dir=", &json_h, b"").await;
    assert_eq!(status, 200, "root tree");
    let root: serde_json::Value = serde_json::from_slice(&body).expect("tree json");
    let root_entries = root["entries"].as_array().expect("entries");
    let names: Vec<&str> = root_entries
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"Photos"), "folder present: {names:?}");
    assert!(
        names.contains(&"EmptyFolder"),
        "empty folder present: {names:?}"
    );
    assert!(names.contains(&"README.md"));
    assert!(names.contains(&"trav.txt"));

    let (status, body) = http(
        server.addr,
        "GET",
        "/files/tree?dir=Photos%2F2024",
        &json_h,
        b"",
    )
    .await;
    assert_eq!(status, 200, "nested tree");
    let nested: serde_json::Value = serde_json::from_slice(&body).expect("tree json");
    let nested_entries = nested["entries"].as_array().expect("entries");
    assert_eq!(nested_entries.len(), 1);
    assert_eq!(nested_entries[0]["name"], "beach.jpg");

    // Intermediate directories are indexed (their metadata rows exist).
    let (status, body) = http(
        server.addr,
        "GET",
        "/files/meta?file=Photos%2F2024",
        &json_h,
        b"",
    )
    .await;
    assert_eq!(status, 200, "dir meta");
    let dir_meta: serde_json::Value = serde_json::from_slice(&body).expect("meta json");
    assert!(dir_meta["is_dir"].as_bool().unwrap());
    assert!(
        dir_meta["indexed"].as_bool().unwrap(),
        "intermediate dir indexed"
    );
    // 0.1.0-36: the details pane reports a directory's direct children.
    assert_eq!(
        dir_meta["child_count"].as_i64(),
        Some(1),
        "Photos/2024 has exactly one direct child (beach.jpg)"
    );
    assert!(
        dir_meta["internal_shares"].as_array().unwrap().is_empty(),
        "no internal shares on a fresh directory"
    );

    // Empty folder is indexed too.
    let (status, body) = http(
        server.addr,
        "GET",
        "/files/meta?file=EmptyFolder",
        &json_h,
        b"",
    )
    .await;
    assert_eq!(status, 200, "empty dir meta");
    let empty_meta: serde_json::Value = serde_json::from_slice(&body).expect("meta json");
    assert!(empty_meta["is_dir"].as_bool().unwrap());
    assert!(
        empty_meta["indexed"].as_bool().unwrap(),
        "empty folder indexed"
    );
    // 0.1.0-36: an empty folder reports zero children.
    assert_eq!(
        empty_meta["child_count"].as_i64(),
        Some(0),
        "empty folder reports zero children"
    );

    server._handle.abort();
}

/// The web upload form sends the chosen file's `lastModified` alongside the
/// bytes; the server must restore it so `ls -l` shows the source timestamp
/// rather than the upload clock.
#[actix_web::test]
async fn upload_preserves_mtime() {
    let data_dir = temp_data_dir("upload-mtime");
    let server = spawn_server(data_dir.path().to_path_buf()).await;

    let boundary = "----jcloudtestboundary";
    let mut multipart: Vec<u8> = Vec::new();
    multipart.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"dir\"\r\n\r\n\r\n")
            .as_bytes(),
    );
    // 1600000000 = 2020-09-13T08:26:40Z, as File.lastModified/1000.
    multipart.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"mtime\"\r\n\r\n1600000000\r\n"
        )
        .as_bytes(),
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

    let uploaded = data_dir.path().join("users/upman/files/stamped.txt");
    assert!(uploaded.is_file(), "file written to disk");
    let meta = std::fs::metadata(&uploaded).expect("uploaded file");
    let expected =
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    assert_eq!(
        meta.modified().expect("mtime"),
        expected,
        "upload must restore the client-reported mtime"
    );

    server._handle.abort();
}

/// Settings: generate app passwords and manage SSH keys.
#[actix_web::test]
async fn settings_flow() {
    let data_dir = temp_data_dir("settings");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("settling", "settling@example.com");

    let (status, _) = http(
        server.addr,
        "POST",
        "/settings/app-password",
        &h,
        &form_body(&[("device_name", "Laptop")]),
    )
    .await;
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
        &form_body(&[
            ("title", "workstation"),
            (
                "public_key",
                "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GkUL",
            ),
        ]),
    )
    .await;
    assert_eq!(status, 200, "ssh key added");

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ssh_keys")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(count, 1, "ssh key stored");

    server._handle.abort();
}

/// The Connected Devices card manages app passwords end to end: the page
/// offers per-row rotate/revoke actions, rotation swaps the stored token in
/// place (shown once, old hash replaced), revocation deletes the row — both
/// scoped to the owner, so a foreign id 404s.
#[actix_web::test]
async fn app_password_management() {
    let data_dir = temp_data_dir("appmgmt");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("deviceman", "deviceman@example.com");
    let other = headers("outsider", "outsider@example.com");

    let (status, _) = http(
        server.addr,
        "POST",
        "/settings/app-password",
        &h,
        &form_body(&[("device_name", "Laptop")]),
    )
    .await;
    assert_eq!(status, 200, "first app password generated");
    let (status, _) = http(
        server.addr,
        "POST",
        "/settings/app-password",
        &h,
        &form_body(&[("device_name", "Phone")]),
    )
    .await;
    assert_eq!(status, 200, "second app password generated");

    // The page lists both devices with per-row action buttons.
    let (status, body) = http(server.addr, "GET", "/settings", &h, b"").await;
    assert_eq!(status, 200);
    let html = String::from_utf8_lossy(&body).to_string();
    assert!(
        html.contains("Laptop") && html.contains("Phone"),
        "both devices listed"
    );
    assert!(
        html.contains("/settings/app-password-rotate"),
        "rotate action offered"
    );
    assert!(
        html.contains("/settings/app-password-delete"),
        "revoke action offered"
    );

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let laptop_id: String =
        sqlx::query_scalar("SELECT id FROM app_passwords WHERE device_name = 'Laptop'")
            .fetch_one(&pool)
            .await
            .expect("laptop row");
    let phone_id: String =
        sqlx::query_scalar("SELECT id FROM app_passwords WHERE device_name = 'Phone'")
            .fetch_one(&pool)
            .await
            .expect("phone row");
    let laptop_hash: String =
        sqlx::query_scalar("SELECT token_hash FROM app_passwords WHERE id = ?")
            .bind(&laptop_id)
            .fetch_one(&pool)
            .await
            .expect("hash before rotate");

    // Rotate: confirmation banner, new token shown once, stored hash swapped.
    let (status, body) = http(
        server.addr,
        "POST",
        "/settings/app-password-rotate",
        &h,
        &form_body(&[("id", laptop_id.as_str())]),
    )
    .await;
    assert_eq!(status, 200, "rotate");
    let html = String::from_utf8_lossy(&body).to_string();
    assert!(html.contains("rotated"), "rotation confirmation");
    assert!(
        html.contains("generated-password-code"),
        "new token shown once"
    );
    let laptop_hash2: String =
        sqlx::query_scalar("SELECT token_hash FROM app_passwords WHERE id = ?")
            .bind(&laptop_id)
            .fetch_one(&pool)
            .await
            .expect("hash after rotate");
    assert_ne!(laptop_hash2, laptop_hash, "stored token swapped");
    assert!(
        laptop_hash2.starts_with("$argon2"),
        "stored as an argon2 hash"
    );

    // A foreign owner cannot rotate.
    let (status, _) = http(
        server.addr,
        "POST",
        "/settings/app-password-rotate",
        &other,
        &form_body(&[("id", laptop_id.as_str())]),
    )
    .await;
    assert_eq!(status, 404, "foreign id not rotatable");

    // Revoke the Phone row: confirmation, row gone, sibling untouched.
    let (status, body) = http(
        server.addr,
        "POST",
        "/settings/app-password-delete",
        &h,
        &form_body(&[("id", phone_id.as_str())]),
    )
    .await;
    assert_eq!(status, 200, "revoke");
    let html = String::from_utf8_lossy(&body).to_string();
    assert!(html.contains("revoked"), "revoke confirmation");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM app_passwords")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(count, 1, "only the laptop remains");
    let (status, body) = http(server.addr, "GET", "/settings", &h, b"").await;
    assert_eq!(status, 200);
    let html = String::from_utf8_lossy(&body).to_string();
    assert!(!html.contains("Phone"), "revoked device gone");
    assert!(html.contains("Laptop"), "sibling device remains");

    // A foreign owner cannot revoke either.
    let (status, _) = http(
        server.addr,
        "POST",
        "/settings/app-password-delete",
        &other,
        &form_body(&[("id", phone_id.as_str())]),
    )
    .await;
    assert_eq!(status, 404, "foreign id not revocable");

    server._handle.abort();
}

/// Admin dashboard: onboarding, reindex, offboarding, and role enforcement.
#[actix_web::test]
async fn admin_flow() {
    let data_dir = temp_data_dir("admin");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    // Seed an admin user.
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.path().to_path_buf();
    // The tests simulate the Caddy + Authelia deployment: header auth must
    // be explicitly enabled now that it defaults to off (SEC-ARCH #4).
    cfg.auth.proxy_mode = true;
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
        &form_body(&[
            ("username", "newbie"),
            ("email", "newbie@example.com"),
            ("quota_gb", "7"),
        ]),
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
    // D23: one REINDEX audit row per reindex call.
    let reindex_audit: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM lifecycle_audit_log WHERE action = 'REINDEX'")
            .fetch_one(&pool)
            .await
            .expect("reindex audit");
    assert_eq!(reindex_audit, 1, "REINDEX audit row");

    // Non-admin is forbidden.
    let plain = headers("newbie", "newbie@example.com");
    let (status, _) = http(server.addr, "GET", "/admin", &plain, b"").await;
    assert_eq!(status, 403, "non-admin forbidden");

    // D23 lifecycle, part 1 — suspend step: `active` → `offboarding`, app
    // passwords revoked, OFFBOARD audit row.
    let user_id: String = sqlx::query_scalar("SELECT id FROM users WHERE username = 'newbie'")
        .fetch_one(&pool)
        .await
        .expect("id");
    // Seed an app password so the revocation is observable.
    sqlx::query(
        "INSERT INTO app_passwords (id, user_id, device_name, token_hash, created_at) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind("seeded-password")
    .bind(&user_id)
    .bind("Test Client")
    .bind("deadbeef")
    .bind("2026-01-01T00:00:00Z")
    .execute(&pool)
    .await
    .expect("seed app password");
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/offboard",
        &h,
        &form_body(&[("id", &user_id)]),
    )
    .await;
    assert_eq!(status, 200, "offboard");
    let status_row: String = sqlx::query_scalar("SELECT status FROM users WHERE id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("status");
    assert_eq!(status_row, "offboarding");
    let passwords: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM app_passwords WHERE user_id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("passwords");
    assert_eq!(passwords, 0, "app passwords revoked");
    let offboard_audit: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM lifecycle_audit_log WHERE action = 'OFFBOARD' AND target_username = 'newbie'",
    )
    .fetch_one(&pool)
    .await
    .expect("offboard audit");
    assert_eq!(offboard_audit, 1, "OFFBOARD audit row");

    // Put a file in the tree so the archive and the wipe have something to
    // chew on.
    let files_dir = data_dir.path().join("users").join("newbie").join("files");
    std::fs::create_dir_all(&files_dir).expect("files dir");
    std::fs::write(files_dir.join("hello.txt"), b"hello from newbie\n").expect("file");

    // D23 lifecycle, part 2 — archive step: verified archive + manifest
    // sidecar + retention deadline + wiped live data.
    let (status, body) = http(
        server.addr,
        "POST",
        "/admin/archive",
        &h,
        &form_body(&[("id", &user_id)]),
    )
    .await;
    assert_eq!(status, 200, "archive");
    assert!(
        String::from_utf8_lossy(&body).contains("archived"),
        "archive flash"
    );
    let status_row: String = sqlx::query_scalar("SELECT status FROM users WHERE id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("status");
    assert_eq!(status_row, "archived");
    let archives = data_dir.path().join("archives");
    let mut archive_files = 0;
    let mut manifest_files = 0;
    for entry in std::fs::read_dir(&archives).expect("archives dir") {
        let name = entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        if name.ends_with(".sha256") {
            manifest_files += 1;
        } else {
            archive_files += 1;
        }
    }
    assert_eq!(archive_files, 1, "archive stored");
    assert_eq!(manifest_files, 1, "manifest sidecar");
    let retain_until: String =
        sqlx::query_scalar("SELECT retain_until FROM user_archives WHERE user_id = ?")
            .bind(&user_id)
            .fetch_one(&pool)
            .await
            .expect("retain_until");
    let now: String = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    assert!(
        retain_until > now,
        "retain_until in the future: {retain_until}"
    );
    assert!(
        std::fs::read_dir(&files_dir).expect("files dir").count() == 0,
        "files tree wiped"
    );
    let meta_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM files_metadata WHERE user_id = ?")
            .bind(&user_id)
            .fetch_one(&pool)
            .await
            .expect("metadata");
    assert_eq!(meta_rows, 0, "metadata rows cleared");
    let archive_audit: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM lifecycle_audit_log WHERE action = 'ARCHIVE' AND target_username = 'newbie'",
    )
    .fetch_one(&pool)
    .await
    .expect("archive audit");
    assert_eq!(archive_audit, 1, "ARCHIVE audit row");

    // D23 lifecycle, part 3 — purge step: artifacts deleted, terminal.
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/purge",
        &h,
        &form_body(&[("id", &user_id)]),
    )
    .await;
    assert_eq!(status, 200, "purge");
    let status_row: String = sqlx::query_scalar("SELECT status FROM users WHERE id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("status");
    assert_eq!(status_row, "purged");
    let archive_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM user_archives WHERE user_id = ?")
            .bind(&user_id)
            .fetch_one(&pool)
            .await
            .expect("archive rows");
    assert_eq!(archive_rows, 0, "archive rows deleted");
    assert_eq!(
        std::fs::read_dir(&archives).expect("archives dir").count(),
        0,
        "archive artifacts deleted"
    );
    let purge_audit: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM lifecycle_audit_log WHERE action = 'PURGE' AND target_username = 'newbie'",
    )
    .fetch_one(&pool)
    .await
    .expect("purge audit");
    assert_eq!(purge_audit, 1, "PURGE audit row");

    // Purged is terminal: re-enable is rejected.
    let (status, body) = http(
        server.addr,
        "POST",
        "/admin/onboard",
        &h,
        &form_body(&[("id", &user_id)]),
    )
    .await;
    assert_eq!(status, 200, "onboard rejected");
    assert!(
        String::from_utf8_lossy(&body).contains("purged"),
        "purged explains the rejection"
    );
    let status_row: String = sqlx::query_scalar("SELECT status FROM users WHERE id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("status");
    assert_eq!(status_row, "purged", "purged stays purged");

    // Re-enable works from `archived`: offboard → archive → onboard → active.
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/user",
        &h,
        &form_body(&[
            ("username", "ghost"),
            ("email", "ghost@example.com"),
            ("quota_gb", "5"),
        ]),
    )
    .await;
    assert_eq!(status, 200, "create ghost");
    let ghost_id: String = sqlx::query_scalar("SELECT id FROM users WHERE username = 'ghost'")
        .fetch_one(&pool)
        .await
        .expect("ghost id");
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/offboard",
        &h,
        &form_body(&[("id", &ghost_id)]),
    )
    .await;
    assert_eq!(status, 200, "ghost offboard");
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/archive",
        &h,
        &form_body(&[("id", &ghost_id)]),
    )
    .await;
    assert_eq!(status, 200, "ghost archive");
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/onboard",
        &h,
        &form_body(&[("id", &ghost_id)]),
    )
    .await;
    assert_eq!(status, 200, "ghost onboard");
    let status_row: String = sqlx::query_scalar("SELECT status FROM users WHERE id = ?")
        .bind(&ghost_id)
        .fetch_one(&pool)
        .await
        .expect("status");
    assert_eq!(status_row, "active", "re-enabled from archived");

    server._handle.abort();
}

/// Admin user management: offboarding lifecycle status gates (D23 state
/// machine) and the lazy retention auto-purge.
#[actix_web::test]
async fn offboard_status_gates() {
    let data_dir = temp_data_dir("offboard-gates");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.path().to_path_buf();
    cfg.auth.proxy_mode = true;
    let admin = auth::users::create_user(&pool, &cfg, "overlord", "overlord@example.com", "admin")
        .await
        .expect("admin");
    let h = headers("overlord", "overlord@example.com");
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/user",
        &h,
        &form_body(&[
            ("username", "gates"),
            ("email", "gates@example.com"),
            ("quota_gb", "5"),
        ]),
    )
    .await;
    assert_eq!(status, 200, "create gates");
    let user_id: String = sqlx::query_scalar("SELECT id FROM users WHERE username = 'gates'")
        .fetch_one(&pool)
        .await
        .expect("id");
    async fn status_of(pool: &sqlx::SqlitePool, id: &str) -> Result<String, sqlx::Error> {
        sqlx::query_scalar::<_, String>("SELECT status FROM users WHERE id = ?")
            .bind(id)
            .fetch_one(pool)
            .await
    }

    // Archive before the suspend step: rejected, status unchanged.
    let (status, body) = http(
        server.addr,
        "POST",
        "/admin/archive",
        &h,
        &form_body(&[("id", &user_id)]),
    )
    .await;
    assert_eq!(status, 200, "archive rejected");
    assert!(
        String::from_utf8_lossy(&body).contains("not offboarding"),
        "explains the gate"
    );
    let current: String = status_of(&pool, &user_id).await.expect("status");
    assert_eq!(current, "active", "status unchanged");

    // Suspend step.
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/offboard",
        &h,
        &form_body(&[("id", &user_id)]),
    )
    .await;
    assert_eq!(status, 200, "offboard");
    let current: String = status_of(&pool, &user_id).await.expect("status");
    assert_eq!(current, "offboarding");

    // Suspend twice: rejected.
    let (status, body) = http(
        server.addr,
        "POST",
        "/admin/offboard",
        &h,
        &form_body(&[("id", &user_id)]),
    )
    .await;
    assert_eq!(status, 200, "offboard rejected");
    assert!(
        String::from_utf8_lossy(&body).contains("not active"),
        "explains the gate"
    );
    let current: String = status_of(&pool, &user_id).await.expect("status");
    assert_eq!(current, "offboarding", "status unchanged");

    // Purge before the archive step: rejected.
    let (status, body) = http(
        server.addr,
        "POST",
        "/admin/purge",
        &h,
        &form_body(&[("id", &user_id)]),
    )
    .await;
    assert_eq!(status, 200, "purge rejected");
    assert!(
        String::from_utf8_lossy(&body).contains("not archived"),
        "explains the gate"
    );
    let current: String = status_of(&pool, &user_id).await.expect("status");
    assert_eq!(current, "offboarding", "status unchanged");

    // Archive → purge → re-enable rejected (terminal).
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/archive",
        &h,
        &form_body(&[("id", &user_id)]),
    )
    .await;
    assert_eq!(status, 200, "archive");
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/purge",
        &h,
        &form_body(&[("id", &user_id)]),
    )
    .await;
    assert_eq!(status, 200, "purge");
    let current: String = status_of(&pool, &user_id).await.expect("status");
    assert_eq!(current, "purged");
    let (status, body) = http(
        server.addr,
        "POST",
        "/admin/onboard",
        &h,
        &form_body(&[("id", &user_id)]),
    )
    .await;
    assert_eq!(status, 200, "onboard rejected");
    assert!(
        String::from_utf8_lossy(&body).contains("purged"),
        "explains the terminal state"
    );
    let current: String = status_of(&pool, &user_id).await.expect("status");
    assert_eq!(current, "purged", "status unchanged");

    // Every transition landed an audit row.
    for (action, expected) in [("OFFBOARD", 1), ("ARCHIVE", 1), ("PURGE", 1)] {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM lifecycle_audit_log WHERE action = ? AND target_username = 'gates'",
        )
        .bind(action)
        .fetch_one(&pool)
        .await
        .expect("audit count");
        assert_eq!(count, expected, "{action} audit rows");
    }
    // The last admin is untouched.
    let current: String = status_of(&pool, &admin.id).await.expect("status");
    assert_eq!(current, "active");

    server._handle.abort();
}

/// D23 lazy auto-purge: an archived user whose retention deadline has passed
/// is purged on the next admin-page render (the trashbin lazy-purge
/// precedent — no background scheduler).
#[actix_web::test]
async fn offboard_retention_auto_purge() {
    let data_dir = temp_data_dir("auto-purge");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.path().to_path_buf();
    cfg.auth.proxy_mode = true;
    auth::users::create_user(&pool, &cfg, "overlord", "overlord@example.com", "admin")
        .await
        .expect("admin");
    let h = headers("overlord", "overlord@example.com");
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/user",
        &h,
        &form_body(&[
            ("username", "dust"),
            ("email", "dust@example.com"),
            ("quota_gb", "5"),
        ]),
    )
    .await;
    assert_eq!(status, 200, "create dust");
    let user_id: String = sqlx::query_scalar("SELECT id FROM users WHERE username = 'dust'")
        .fetch_one(&pool)
        .await
        .expect("id");
    for endpoint in ["/admin/offboard", "/admin/archive"] {
        let (status, _) = http(
            server.addr,
            "POST",
            endpoint,
            &h,
            &form_body(&[("id", &user_id)]),
        )
        .await;
        assert_eq!(status, 200, "{endpoint}");
    }
    let status_row: String = sqlx::query_scalar("SELECT status FROM users WHERE id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("status");
    assert_eq!(status_row, "archived");

    // Backdate the retention deadline — the deadline has passed.
    sqlx::query("UPDATE user_archives SET retain_until = '2020-01-01T00:00:00Z' WHERE user_id = ?")
        .bind(&user_id)
        .execute(&pool)
        .await
        .expect("backdate");

    // Render the admin page — the lazy sweep purges the expired archive.
    let (status, _) = http(server.addr, "GET", "/admin", &h, b"").await;
    assert_eq!(status, 200, "admin render");

    let status_row: String = sqlx::query_scalar("SELECT status FROM users WHERE id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("status");
    assert_eq!(status_row, "purged", "expired archive auto-purged");
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM user_archives WHERE user_id = ?")
        .bind(&user_id)
        .fetch_one(&pool)
        .await
        .expect("rows");
    assert_eq!(rows, 0, "archive rows deleted");
    let archives = data_dir.path().join("archives");
    assert_eq!(
        std::fs::read_dir(&archives).expect("archives dir").count(),
        0,
        "archive artifacts deleted"
    );
    let purge_audit: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM lifecycle_audit_log WHERE action = 'PURGE' AND target_username = 'dust'",
    )
    .fetch_one(&pool)
    .await
    .expect("purge audit");
    assert_eq!(purge_audit, 1, "PURGE audit row");

    server._handle.abort();
}

/// Admin edit page: RBAC, field validation, last-admin protection, audit
/// trail, suspend/re-enable, lifecycle status retention, and the Settings
/// self-profile edit (Part C).
#[actix_web::test]
async fn admin_edit_flow() {
    let data_dir = temp_data_dir("admin-edit");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.path().to_path_buf();
    // The tests simulate the Caddy + Authelia deployment: header auth must
    // be explicitly enabled now that it defaults to off (SEC-ARCH #4).
    cfg.auth.proxy_mode = true;
    let admin = auth::users::create_user(&pool, &cfg, "overlord", "overlord@example.com", "admin")
        .await
        .expect("admin");
    let newbie = auth::users::create_user(&pool, &cfg, "newbie", "newbie@example.com", "user")
        .await
        .expect("user");
    let h = admin_headers("overlord", "overlord@example.com");
    let plain = headers("newbie", "newbie@example.com");

    // --- GET /admin/edit: pre-filled form for admins, 403 for everyone else.
    let edit_url = format!("/admin/edit?id={}", newbie.id);
    let (status, body) = http(server.addr, "GET", &edit_url, &h, b"").await;
    assert_eq!(status, 200, "edit page renders");
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("newbie@example.com"), "email pre-filled");
    assert!(page.contains("name=\"display_name\""), "display name field");
    assert!(page.contains("name=\"quota_gb\""), "quota field");

    let (status, _) = http(server.addr, "GET", &edit_url, &plain, b"").await;
    assert_eq!(status, 403, "non-admin forbidden");

    // --- POST /admin/edit: display name, email, and quota applied.
    let (status, body) = http(
        server.addr,
        "POST",
        "/admin/edit",
        &h,
        &form_body(&[
            ("id", &newbie.id),
            ("display_name", "Newton Newbie"),
            ("email", "newton@example.com"),
            ("role", "user"),
            ("status", "active"),
            ("quota_gb", "11"),
        ]),
    )
    .await;
    assert_eq!(status, 200, "edit saved");
    assert!(
        String::from_utf8_lossy(&body).contains("updated"),
        "confirmation message"
    );
    let row: (String, String, i64) =
        sqlx::query_as("SELECT display_name, email, quota_bytes FROM users WHERE id = ?")
            .bind(&newbie.id)
            .fetch_one(&pool)
            .await
            .expect("row");
    assert_eq!(row.0, "Newton Newbie", "display name changed");
    assert_eq!(row.1, "newton@example.com", "email changed");
    assert_eq!(row.2, 11 * 1024 * 1024 * 1024, "quota changed");

    // Audit trail: USER_EDIT row carrying the old→new diff.
    let audit: (String, String) = sqlx::query_as(
        "SELECT action, details_json FROM lifecycle_audit_log \
         WHERE target_username = 'newbie' AND action = 'USER_EDIT' \
         ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("audit row");
    assert!(audit.1.contains("display_name"), "diff records the field");
    assert!(
        audit.1.contains("Newton Newbie"),
        "diff records the new value"
    );
    assert!(audit.1.contains("quota_bytes"), "diff records the quota");

    // Blank quota means unlimited.
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/edit",
        &h,
        &form_body(&[
            ("id", &newbie.id),
            ("display_name", "Newton Newbie"),
            ("email", "newton@example.com"),
            ("role", "user"),
            ("status", "active"),
            ("quota_gb", ""),
        ]),
    )
    .await;
    assert_eq!(status, 200, "blank-quota edit saved");
    let quota: i64 = sqlx::query_scalar("SELECT quota_bytes FROM users WHERE id = ?")
        .bind(&newbie.id)
        .fetch_one(&pool)
        .await
        .expect("quota");
    assert_eq!(quota, -1, "blank quota = unlimited");

    // --- Duplicate email rejected, target unchanged.
    let (status, body) = http(
        server.addr,
        "POST",
        "/admin/edit",
        &h,
        &form_body(&[
            ("id", &newbie.id),
            ("display_name", "Newton Newbie"),
            ("email", "overlord@example.com"),
            ("role", "user"),
            ("status", "active"),
            ("quota_gb", ""),
        ]),
    )
    .await;
    assert_eq!(status, 200, "error re-rendered");
    assert!(
        String::from_utf8_lossy(&body).contains("already used by another account"),
        "duplicate email message"
    );
    let email: String = sqlx::query_scalar("SELECT email FROM users WHERE id = ?")
        .bind(&newbie.id)
        .fetch_one(&pool)
        .await
        .expect("email");
    assert_eq!(email, "newton@example.com", "unchanged on rejection");

    // --- Settings self-profile edit (Part C).
    let (status, body) = http(
        server.addr,
        "POST",
        "/settings/profile",
        &plain,
        &form_body(&[
            ("display_name", "N. Newbie"),
            ("email", "newton2@example.com"),
            ("language", "de_DE"),
            ("timezone", "Europe/Berlin"),
            ("additional_mail", "alt@example.org, work@example.org"),
        ]),
    )
    .await;
    assert_eq!(status, 200, "profile saved");
    assert!(
        String::from_utf8_lossy(&body).contains("Profile updated"),
        "confirmation message"
    );
    let row: (String, String, String, String, String) = sqlx::query_as(
        "SELECT display_name, email, COALESCE(language, ''), COALESCE(timezone, ''), COALESCE(additional_mail, '') FROM users WHERE id = ?",
    )
    .bind(&newbie.id)
    .fetch_one(&pool)
    .await
    .expect("row");
    assert_eq!(row.0, "N. Newbie");
    assert_eq!(row.1, "newton2@example.com");
    // D12: the new profile fields are persisted and the additional mail
    // list is stored as a JSON array.
    assert_eq!(row.2, "de_DE");
    assert_eq!(row.3, "Europe/Berlin");
    let additional: Vec<String> = serde_json::from_str(&row.4).expect("additional_mail json");
    assert_eq!(
        additional,
        vec![
            "alt@example.org".to_string(),
            "work@example.org".to_string()
        ]
    );

    // The prefilled fields render on a fresh GET of the settings page.
    let (status, body) = http(server.addr, "GET", "/settings", &plain, b"").await;
    assert_eq!(status, 200, "settings page");
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("value=\"de_DE\""), "language prefilled");
    assert!(
        page.contains("value=\"Europe/Berlin\""),
        "timezone prefilled"
    );

    // D12: an additional-mail entry without an @ is rejected and leaves
    // the stored row untouched.
    let (status, body) = http(
        server.addr,
        "POST",
        "/settings/profile",
        &plain,
        &form_body(&[
            ("display_name", "N. Newbie"),
            ("email", "newton2@example.com"),
            ("additional_mail", "not-an-address"),
        ]),
    )
    .await;
    assert_eq!(status, 400, "invalid additional mail rejected");
    assert!(
        String::from_utf8_lossy(&body).contains("invalid additional mail address"),
        "rejection message"
    );
    let stored: String =
        sqlx::query_scalar("SELECT COALESCE(additional_mail, '') FROM users WHERE id = ?")
            .bind(&newbie.id)
            .fetch_one(&pool)
            .await
            .expect("stored additional_mail");
    assert_eq!(stored, row.4, "unchanged on rejection");

    // Duplicate email rejected for self-profile too.
    let (status, body) = http(
        server.addr,
        "POST",
        "/settings/profile",
        &plain,
        &form_body(&[
            ("display_name", "N. Newbie"),
            ("email", "overlord@example.com"),
        ]),
    )
    .await;
    assert_eq!(status, 400, "duplicate email rejected");
    assert!(
        String::from_utf8_lossy(&body).contains("already used"),
        "duplicate email message"
    );

    // --- Suspend flips the status and blocks header auth; re-enable restores.
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/edit",
        &h,
        &form_body(&[
            ("id", &newbie.id),
            ("display_name", "N. Newbie"),
            ("email", "newton2@example.com"),
            ("role", "user"),
            ("status", "suspended"),
            ("quota_gb", ""),
        ]),
    )
    .await;
    assert_eq!(status, 200, "suspend saved");
    let status_row: String = sqlx::query_scalar("SELECT status FROM users WHERE id = ?")
        .bind(&newbie.id)
        .fetch_one(&pool)
        .await
        .expect("status");
    assert_eq!(status_row, "suspended");
    let (status, _) = http(server.addr, "GET", "/files", &plain, b"").await;
    assert_eq!(status, 403, "suspended user blocked");

    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/edit",
        &h,
        &form_body(&[
            ("id", &newbie.id),
            ("display_name", "N. Newbie"),
            ("email", "newton2@example.com"),
            ("role", "user"),
            ("status", "active"),
            ("quota_gb", ""),
        ]),
    )
    .await;
    assert_eq!(status, 200, "re-enable saved");

    // --- Offboarded targets keep their lifecycle status via the edit form.
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/offboard",
        &h,
        &form_body(&[("id", &newbie.id)]),
    )
    .await;
    assert_eq!(status, 200, "offboard");
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/edit",
        &h,
        &form_body(&[
            ("id", &newbie.id),
            ("display_name", "N. Newbie"),
            ("email", "newton2@example.com"),
            ("role", "user"),
            ("status", "active"),
            ("quota_gb", ""),
        ]),
    )
    .await;
    assert_eq!(status, 200, "offboarded edit saved");
    let status_row: String = sqlx::query_scalar("SELECT status FROM users WHERE id = ?")
        .bind(&newbie.id)
        .fetch_one(&pool)
        .await
        .expect("status");
    assert_eq!(
        status_row, "offboarding",
        "status retained while offboarding"
    );
    let (status, _) = http(
        server.addr,
        "POST",
        "/admin/onboard",
        &h,
        &form_body(&[("id", &newbie.id)]),
    )
    .await;
    assert_eq!(status, 200, "onboard");

    // --- Last-active-admin protection.
    let (status, body) = http(
        server.addr,
        "POST",
        "/admin/edit",
        &h,
        &form_body(&[
            ("id", &admin.id),
            ("display_name", "Overlord"),
            ("email", "overlord@example.com"),
            ("role", "user"),
            ("status", "active"),
            ("quota_gb", ""),
        ]),
    )
    .await;
    assert_eq!(status, 200, "error re-rendered");
    assert!(
        String::from_utf8_lossy(&body).contains("last active admin"),
        "demoting the only admin is blocked"
    );
    let role: String = sqlx::query_scalar("SELECT role FROM users WHERE id = ?")
        .bind(&admin.id)
        .fetch_one(&pool)
        .await
        .expect("role");
    assert_eq!(role, "admin", "still admin");

    // With a second admin around, the demotion goes through.
    auth::users::create_user(&pool, &cfg, "minion", "minion@example.com", "admin")
        .await
        .expect("second admin");
    let (status, body) = http(
        server.addr,
        "POST",
        "/admin/edit",
        &h,
        &form_body(&[
            ("id", &admin.id),
            ("display_name", "Overlord"),
            ("email", "overlord@example.com"),
            ("role", "user"),
            ("status", "active"),
            ("quota_gb", ""),
        ]),
    )
    .await;
    assert_eq!(status, 200, "demotion saved");
    assert!(
        String::from_utf8_lossy(&body).contains("updated"),
        "confirmation message"
    );
    let role: String = sqlx::query_scalar("SELECT role FROM users WHERE id = ?")
        .bind(&admin.id)
        .fetch_one(&pool)
        .await
        .expect("role");
    assert_eq!(role, "user", "demoted");

    server._handle.abort();
}

/// Public shares with a password and/or an expiry date: both are persisted
/// on creation and enforced on download (403 / 410).
#[actix_web::test]
async fn share_password_and_expiry() {
    let data_dir = temp_data_dir("share-protect");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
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
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"dir\"\r\n\r\nLockers\r\n")
            .as_bytes(),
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
    let rows: Vec<(String, Option<String>, Option<String>)> =
        sqlx::query_as("SELECT token, password_hash, expires_at FROM public_shares ORDER BY rowid")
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
        exp_b
            .as_deref()
            .unwrap_or("")
            .starts_with("2020-01-01T23:59:59Z"),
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
}

/// D7 on the web UI: `/files/download` honors byte ranges (206 + exact
/// slice, 416 for unsatisfiable ranges) and advertises Accept-Ranges.
#[actix_web::test]
async fn web_download_ranges() {
    let data_dir = temp_data_dir("web-ranges");
    let server = spawn_server(data_dir.path().to_path_buf()).await;

    // Seed the user's files tree directly on disk (the download handler
    // reads from disk; no index row required).
    let files = data_dir.path().join("users/rangeman/files");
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
}

/// Local-login fallback: wrong password rejected, correct password issues a
/// session cookie that grants access to the web UI, logout revokes it, and
/// the settings page can change the password (verified by re-login).
#[actix_web::test]
async fn local_login_and_session() {
    let data_dir = temp_data_dir("local-login");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    // Provision a user and give them a local password directly in the DB.
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.path().to_path_buf();
    // The tests simulate the Caddy + Authelia deployment: header auth must
    // be explicitly enabled now that it defaults to off (SEC-ARCH #4).
    cfg.auth.proxy_mode = true;
    let user = auth::users::create_user(&pool, &cfg, "loginny", "loginny@example.com", "user")
        .await
        .expect("create user");
    let hash = auth::passwords::hash_password("s3cret-pass").expect("hash");
    auth::users::set_password(&pool, &user.id, &hash)
        .await
        .expect("set password");

    // Wrong password -> login page re-rendered with an error, no cookie.
    let raw = http_raw(
        server.addr,
        "POST",
        "/login",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        &form_body(&[("username", "loginny"), ("password", "nope")]),
    )
    .await;
    assert_eq!(
        raw.lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap_or("0"),
        "200",
        "wrong password re-renders the login page"
    );
    assert!(raw.contains("Invalid username or password"));
    assert!(set_cookie(&raw).is_none(), "no session cookie on failure");

    // Correct password -> 302 to /files + session cookie.
    let raw = http_raw(
        server.addr,
        "POST",
        "/login",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        &form_body(&[("username", "loginny"), ("password", "s3cret-pass")]),
    )
    .await;
    assert_eq!(
        raw.lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap_or("0"),
        "302",
        "successful login redirects"
    );
    assert_eq!(location(&raw).as_deref(), Some("/files"));
    let cookie = set_cookie(&raw).expect("session cookie issued");
    assert!(cookie.starts_with("jcloud_session="));
    let cookie_pair = cookie.split(';').next().unwrap().to_string();
    let auth_cookie = [("Cookie".to_string(), cookie_pair.clone())];

    // The session cookie grants web-UI access.
    let (status, body) = http(server.addr, "GET", "/files", &auth_cookie, b"").await;
    assert_eq!(status, 200, "session cookie authorizes /files");
    assert!(String::from_utf8_lossy(&body).contains("loginny"));

    // GET /login while already signed in -> straight to /files.
    let raw = http_raw(server.addr, "GET", "/login", &auth_cookie, b"").await;
    assert_eq!(
        raw.lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap_or("0"),
        "302",
        "already signed in"
    );
    assert_eq!(location(&raw).as_deref(), Some("/files"));

    // Change the password through the settings page (session auth).
    let raw = http_raw(
        server.addr,
        "POST",
        "/settings/password",
        &[
            ("Cookie".to_string(), cookie_pair.clone()),
            (
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ),
        ],
        &form_body(&[("current", "wrong"), ("password", "brand-new-1")]),
    )
    .await;
    assert_eq!(
        raw.lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap_or("0"),
        "403",
        "wrong current password rejected"
    );
    let raw = http_raw(
        server.addr,
        "POST",
        "/settings/password",
        &[
            ("Cookie".to_string(), cookie_pair.clone()),
            (
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ),
        ],
        &form_body(&[("current", "s3cret-pass"), ("password", "brand-new-1")]),
    )
    .await;
    assert_eq!(
        raw.lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap_or("0"),
        "200",
        "password changed"
    );

    // Logout revokes the session; the old cookie no longer works.
    let raw = http_raw(server.addr, "GET", "/logout", &auth_cookie, b"").await;
    assert_eq!(
        raw.lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap_or("0"),
        "302",
        "logout redirects"
    );
    assert_eq!(location(&raw).as_deref(), Some("/login"));
    let (status, _) = http(server.addr, "GET", "/files", &auth_cookie, b"").await;
    assert_eq!(status, 302, "revoked cookie no longer authorizes");

    // Re-login with the new password works.
    let raw = http_raw(
        server.addr,
        "POST",
        "/login",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        &form_body(&[("username", "loginny"), ("password", "brand-new-1")]),
    )
    .await;
    assert_eq!(
        raw.lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap_or("0"),
        "302",
        "re-login with new password"
    );

    server._handle.abort();
}

/// Bootstrap promotion: an existing password-less user that claims the first
/// local password becomes the admin account — a pre-existing install (users
/// provisioned via header auth before any password existed) must not be
/// locked out of the Admin Console.
#[actix_web::test]
async fn bootstrap_claims_existing_user_as_admin() {
    let data_dir = temp_data_dir("bootstrap-claim");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    // An existing user provisioned before any local password was set.
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.path().to_path_buf();
    // The tests simulate the Caddy + Authelia deployment: header auth must
    // be explicitly enabled now that it defaults to off (SEC-ARCH #4).
    cfg.auth.proxy_mode = true;
    let user = auth::users::create_user(
        &pool,
        &cfg,
        "preexisting",
        "preexisting@example.com",
        "user",
    )
    .await
    .expect("create user");
    assert_eq!(user.role, "user");

    // The login page offers bootstrap mode (no password configured yet).
    let raw = http_raw(server.addr, "GET", "/login", &[] as &[(&str, &str)], b"").await;
    assert!(raw.contains("Create admin account"), "bootstrap login form");

    // The first login claims the account: password stored + promoted to admin.
    let raw = http_raw(
        server.addr,
        "POST",
        "/login",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        &form_body(&[("username", "preexisting"), ("password", "claim-pass")]),
    )
    .await;
    assert_eq!(
        raw.lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap_or("0"),
        "302",
        "bootstrap login succeeds"
    );
    let cookie = set_cookie(&raw).expect("session cookie issued");
    let auth_cookie = [(
        "Cookie".to_string(),
        cookie.split(';').next().unwrap().to_string(),
    )];

    let row: (String, bool) = sqlx::query_as(
        "SELECT role, password_hash IS NOT NULL FROM users WHERE username = 'preexisting'",
    )
    .fetch_one(&pool)
    .await
    .expect("row");
    assert_eq!(row.0, "admin", "claimed the admin account");
    assert!(row.1, "password stored");

    // The Admin Console is reachable with the claimed session.
    let (status, _) = http(server.addr, "GET", "/admin", &auth_cookie, b"").await;
    assert_eq!(status, 200, "admin console reachable");

    // Bootstrap is now closed: a second password-less user cannot claim one.
    auth::users::create_user(&pool, &cfg, "latecomer", "latecomer@example.com", "user")
        .await
        .expect("second user");
    let raw = http_raw(
        server.addr,
        "POST",
        "/login",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        &form_body(&[("username", "latecomer"), ("password", "late-pass")]),
    )
    .await;
    assert!(
        raw.contains("Invalid username or password"),
        "bootstrap closed"
    );
    let latecomer_role: String =
        sqlx::query_scalar("SELECT role FROM users WHERE username = 'latecomer'")
            .fetch_one(&pool)
            .await
            .expect("latecomer role");
    assert_eq!(latecomer_role, "user", "latecomer untouched");

    server._handle.abort();
}

/// Bootstrap mode: while no user has a local password, the first successful
/// login creates the admin account; afterwards the login page returns to
/// normal mode and password-less users cannot log in locally.
#[actix_web::test]
async fn bootstrap_first_user_becomes_admin() {
    let data_dir = temp_data_dir("bootstrap");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let pool = db::init_pool(&server.data_dir).await.expect("pool");

    // Fresh install: the login page offers account creation.
    let raw = http_raw(server.addr, "GET", "/login", &[] as &[(&str, &str)], b"").await;
    assert_eq!(
        raw.lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap_or("0"),
        "200",
        "login page renders"
    );
    assert!(raw.contains("Create admin account"), "bootstrap mode shown");

    // First submission creates the admin account and signs it in.
    let raw = http_raw(
        server.addr,
        "POST",
        "/login",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        &form_body(&[
            ("username", "root-admin"),
            ("email", "root@example.com"),
            ("password", "first-password"),
        ]),
    )
    .await;
    assert_eq!(
        raw.lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap_or("0"),
        "302",
        "bootstrap login redirects"
    );
    let cookie_pair = set_cookie(&raw)
        .expect("cookie")
        .split(';')
        .next()
        .unwrap()
        .to_string();
    assert_eq!(location(&raw).as_deref(), Some("/files"));

    // Account exists as admin with a stored hash and an audit row.
    let role: String = sqlx::query_scalar("SELECT role FROM users WHERE username = 'root-admin'")
        .fetch_one(&pool)
        .await
        .expect("role");
    assert_eq!(role, "admin");
    let hashed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM users WHERE username = 'root-admin' AND password_hash IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .expect("hash count");
    assert_eq!(hashed, 1, "argon2 hash stored");
    let audits: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM lifecycle_audit_log WHERE action = 'SET_PASSWORD'",
    )
    .fetch_one(&pool)
    .await
    .expect("audit count");
    assert_eq!(audits, 1, "audit trail records the password set");

    // The new admin can use the UI with the session cookie.
    let (status, _) = http(
        server.addr,
        "GET",
        "/admin",
        &[("Cookie".to_string(), cookie_pair.clone())],
        b"",
    )
    .await;
    assert_eq!(status, 200, "bootstrapped admin reaches /admin");

    // A second, password-less user cannot log in locally anymore.
    let mut cfg = config::AppConfig::default();
    cfg.server.data_dir = data_dir.path().to_path_buf();
    // The tests simulate the Caddy + Authelia deployment: header auth must
    // be explicitly enabled now that it defaults to off (SEC-ARCH #4).
    cfg.auth.proxy_mode = true;
    auth::users::create_user(&pool, &cfg, "plain-joe", "joe@example.com", "user")
        .await
        .expect("create plain user");
    let raw = http_raw(
        server.addr,
        "POST",
        "/login",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        &form_body(&[("username", "plain-joe"), ("password", "whatever")]),
    )
    .await;
    assert!(
        raw.contains("Invalid username or password"),
        "password-less user rejected after bootstrap"
    );

    // The login page is back in normal (non-bootstrap) mode.
    let raw = http_raw(server.addr, "GET", "/login", &[] as &[(&str, &str)], b"").await;
    assert!(!raw.contains("Create admin account"), "normal login mode");

    // The admin can set a password for the password-less user.
    let user_id: String = sqlx::query_scalar("SELECT id FROM users WHERE username = 'plain-joe'")
        .fetch_one(&pool)
        .await
        .expect("id");
    let raw = http_raw(
        server.addr,
        "POST",
        "/admin/password",
        &[
            ("Cookie".to_string(), cookie_pair),
            (
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ),
        ],
        &form_body(&[("id", &user_id), ("password", "joes-new-pass")]),
    )
    .await;
    assert_eq!(
        raw.lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap_or("0"),
        "200",
        "admin set password"
    );
    // ...and that user can now log in locally.
    let raw = http_raw(
        server.addr,
        "POST",
        "/login",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        &form_body(&[("username", "plain-joe"), ("password", "joes-new-pass")]),
    )
    .await;
    assert_eq!(
        raw.lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap_or("0"),
        "302",
        "user logs in with admin-assigned password"
    );

    server._handle.abort();
}

/// The All Files interface must be able to create, rename, and remove
/// directories (and files): mkdir + rel-path upload build a tree, `/files/
/// rename` renames a file and a directory (descendant index rows must follow
/// the directory), and delete moves entries to the trashbin.
#[actix_web::test]
async fn files_create_rename_delete_flow() {
    let data_dir = temp_data_dir("rename-flow");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let files_root = data_dir.path().join("users/flowmaster/files");
    let h = headers("flowmaster", "flowmaster@example.com");
    let mut json_h: Vec<(String, String)> = headers("flowmaster", "flowmaster@example.com");
    json_h.push(("Accept".to_string(), "application/json".to_string()));

    // Create nested folders through the UI endpoint.
    for (dir, name) in [("", "Projects"), ("Projects", "2026")] {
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
    assert!(
        files_root.join("Projects/2026").is_dir(),
        "nested folder on disk"
    );

    // Upload a file into the deepest folder (relative-path filename).
    let (ctype, body) = multipart(
        "Projects/2026",
        &[("file", Some("spec.md"), b"# spec v1\n".to_vec())],
    );
    let mut up_h: Vec<(String, String)> = headers("flowmaster", "flowmaster@example.com");
    up_h[2].1 = ctype;
    let (status, _) = http(server.addr, "POST", "/files/upload", &up_h, &body).await;
    assert_eq!(status, 200, "upload");
    assert!(files_root.join("Projects/2026/spec.md").is_file());

    // Rename the file (single-level name).
    let (status, resp) = http(
        server.addr,
        "POST",
        "/files/rename",
        &json_h,
        &form_body(&[
            ("dir", "Projects/2026"),
            ("from", "spec.md"),
            ("to", "spec-v2.md"),
        ]),
    )
    .await;
    assert_eq!(status, 200, "rename file");
    let ok: serde_json::Value = serde_json::from_slice(&resp).expect("rename json");
    assert_eq!(ok["rel"], "Projects/2026/spec-v2.md");
    assert!(
        files_root.join("Projects/2026/spec-v2.md").is_file(),
        "file renamed on disk"
    );
    assert!(
        !files_root.join("Projects/2026/spec.md").exists(),
        "old name gone"
    );

    // Renaming onto an existing name is a conflict; a missing source is 404.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/mkdir",
        &h,
        &form_body(&[("dir", "Projects/2026"), ("name", "blocker")]),
    )
    .await;
    assert_eq!(status, 200, "mkdir blocker");
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/rename",
        &json_h,
        &form_body(&[
            ("dir", "Projects/2026"),
            ("from", "spec-v2.md"),
            ("to", "blocker"),
        ]),
    )
    .await;
    assert_eq!(status, 409, "rename onto existing name conflicts");
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/rename",
        &json_h,
        &form_body(&[
            ("dir", "Projects/2026"),
            ("from", "ghost.md"),
            ("to", "x.md"),
        ]),
    )
    .await;
    assert_eq!(status, 404, "rename missing source");

    // Rename the directory: every descendant's index row must follow.
    let (status, resp) = http(
        server.addr,
        "POST",
        "/files/rename",
        &json_h,
        &form_body(&[("dir", "Projects"), ("from", "2026"), ("to", "FY2026")]),
    )
    .await;
    assert_eq!(status, 200, "rename directory");
    let ok: serde_json::Value = serde_json::from_slice(&resp).expect("rename json");
    assert_eq!(ok["rel"], "Projects/FY2026");
    assert!(
        files_root.join("Projects/FY2026/spec-v2.md").is_file(),
        "tree moved on disk"
    );

    // The renamed descendant is still reachable through the JSON API.
    let (status, body) = http(
        server.addr,
        "GET",
        "/files/meta?file=Projects%2FFY2026%2Fspec-v2.md",
        &json_h,
        b"",
    )
    .await;
    assert_eq!(status, 200, "meta of renamed descendant");
    let meta: serde_json::Value = serde_json::from_slice(&body).expect("meta json");
    assert!(
        meta["indexed"].as_bool().unwrap(),
        "descendant row followed the rename"
    );

    // The tree lists the renamed folder.
    let (status, body) = http(server.addr, "GET", "/files/tree?dir=Projects", &json_h, b"").await;
    assert_eq!(status, 200, "tree after rename");
    let tree: serde_json::Value = serde_json::from_slice(&body).expect("tree json");
    let names: Vec<&str> = tree["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"FY2026"),
        "renamed folder listed: {names:?}"
    );
    assert!(!names.contains(&"2026"), "old folder name gone: {names:?}");

    // Delete the folder from the interface: it lands in the trashbin.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/delete",
        &json_h,
        &form_body(&[("dir", "Projects"), ("name", "FY2026")]),
    )
    .await;
    assert_eq!(status, 200, "delete directory");
    assert!(
        !files_root.join("Projects/FY2026").exists(),
        "gone from the files tree"
    );
    let (status, body) = http(server.addr, "GET", "/files/trash", &json_h, b"").await;
    assert_eq!(status, 200, "trashbin list");
    let trash: serde_json::Value = serde_json::from_slice(&body).expect("trash json");
    let entries = trash["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 1, "one trashed entry");
    assert_eq!(entries[0]["original_path"], "Projects/FY2026");
    assert!(
        entries[0]["is_dir"].as_bool().unwrap(),
        "trashed as a directory"
    );

    server._handle.abort();
}

/// The web-UI upload path must enforce the quota like the DAV PUT path:
/// over-quota uploads are rejected with 507 *before* anything is written
/// (including `dname` empty-folder markers), overwrites are accounted as a
/// net delta (shrinking overwrites pass, growing ones that no longer fit
/// fail and keep the old content), and the editor save obeys the same rule.
#[actix_web::test]
async fn upload_quota_enforcement() {
    let data_dir = temp_data_dir("quota-ui");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let files_root = data_dir.path().join("users/quotaman/files");
    let h = headers("quotaman", "quotaman@example.com");
    let mut json_h: Vec<(String, String)> = headers("quotaman", "quotaman@example.com");
    json_h.push(("Accept".to_string(), "application/json".to_string()));

    // Create the user, then clamp the quota to 1000 bytes.
    let (status, _) = http(server.addr, "GET", "/files", &h, b"").await;
    assert_eq!(status, 200, "user bootstrapped");
    let pool = db::init_pool(data_dir.path()).await.expect("pool");
    let user_id: String = sqlx::query_scalar("SELECT id FROM users WHERE username = 'quotaman'")
        .fetch_one(&pool)
        .await
        .expect("user id");
    sqlx::query("UPDATE users SET quota_bytes = 1000, used_bytes = 0 WHERE id = ?")
        .bind(&user_id)
        .execute(&pool)
        .await
        .expect("set quota");
    let used = || async {
        sqlx::query_scalar::<_, i64>("SELECT used_bytes FROM users WHERE id = ?")
            .bind(&user_id)
            .fetch_one(&pool)
            .await
            .expect("used_bytes")
    };

    // 1. A 100-byte upload fits.
    let (ctype, body) = multipart("", &[("file", Some("data.txt"), vec![b'a'; 100])]);
    let up_h: Vec<(String, String)> = vec![
        ("Remote-User".to_string(), "quotaman".to_string()),
        (
            "Remote-Email".to_string(),
            "quotaman@example.com".to_string(),
        ),
        ("Content-Type".to_string(), ctype),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &up_h, &body).await;
    assert_eq!(status, 200, "in-quota upload");
    assert_eq!(used().await, 100);

    // 2. A 2000-byte upload (plus an empty-folder marker) does not fit:
    // 507, nothing on disk — not even the marker's directory.
    let (ctype, body) = multipart(
        "",
        &[
            ("dname", None, b"NeverCreated".to_vec()),
            ("file", Some("extra.txt"), vec![b'b'; 2000]),
        ],
    );
    let up2_h: Vec<(String, String)> = vec![
        ("Remote-User".to_string(), "quotaman".to_string()),
        (
            "Remote-Email".to_string(),
            "quotaman@example.com".to_string(),
        ),
        ("Content-Type".to_string(), ctype),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    let (status, resp) = http(server.addr, "POST", "/files/upload", &up2_h, &body).await;
    assert_eq!(status, 507, "over-quota upload -> 507");
    let err: serde_json::Value = serde_json::from_slice(&resp).expect("507 json");
    assert_eq!(err["error"], "insufficient storage");
    assert!(
        !files_root.join("extra.txt").exists(),
        "rejected file not written"
    );
    assert!(
        !files_root.join("NeverCreated").exists(),
        "rejected dname not created"
    );
    assert_eq!(used().await, 100, "quota accounting untouched");

    // 3. Overwriting data.txt with 300 bytes is a net +200: fits.
    let (ctype, body) = multipart("", &[("file", Some("data.txt"), vec![b'c'; 300])]);
    let up3_h: Vec<(String, String)> = vec![
        ("Remote-User".to_string(), "quotaman".to_string()),
        (
            "Remote-Email".to_string(),
            "quotaman@example.com".to_string(),
        ),
        ("Content-Type".to_string(), ctype),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &up3_h, &body).await;
    assert_eq!(status, 200, "shrinking overwrite");
    assert_eq!(
        std::fs::read(files_root.join("data.txt")).unwrap(),
        vec![b'c'; 300]
    );
    assert_eq!(used().await, 300, "overwrite accounted as net delta");

    // 4. Growing the overwrite to 900 bytes still fits (300 - 300 + 900).
    let (ctype, body) = multipart("", &[("file", Some("data.txt"), vec![b'd'; 900])]);
    let up4_h: Vec<(String, String)> = vec![
        ("Remote-User".to_string(), "quotaman".to_string()),
        (
            "Remote-Email".to_string(),
            "quotaman@example.com".to_string(),
        ),
        ("Content-Type".to_string(), ctype),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &up4_h, &body).await;
    assert_eq!(status, 200, "growing overwrite within quota");
    assert_eq!(used().await, 900);

    // 5. A 1100-byte overwrite would need 900 - 900 + 1100 > 1000: 507,
    // and the old content survives.
    let (ctype, body) = multipart("", &[("file", Some("data.txt"), vec![b'e'; 1100])]);
    let up5_h: Vec<(String, String)> = vec![
        ("Remote-User".to_string(), "quotaman".to_string()),
        (
            "Remote-Email".to_string(),
            "quotaman@example.com".to_string(),
        ),
        ("Content-Type".to_string(), ctype),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &up5_h, &body).await;
    assert_eq!(status, 507, "over-quota overwrite -> 507");
    assert_eq!(
        std::fs::read(files_root.join("data.txt")).unwrap(),
        vec![b'd'; 900],
        "old content kept on rejected overwrite"
    );
    assert_eq!(used().await, 900);

    // 6. Filling the quota exactly (100 bytes) is accepted.
    let (ctype, body) = multipart("", &[("file", Some("small.txt"), vec![b'f'; 100])]);
    let up6_h: Vec<(String, String)> = vec![
        ("Remote-User".to_string(), "quotaman".to_string()),
        (
            "Remote-Email".to_string(),
            "quotaman@example.com".to_string(),
        ),
        ("Content-Type".to_string(), ctype),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &up6_h, &body).await;
    assert_eq!(status, 200, "exact-fill upload");
    assert_eq!(used().await, 1000);

    // 7. The editor obeys the same quota rule: growing small.txt to 1000
    // bytes would need 1000 - 100 + 1000 > 1000 -> 507, old content kept.
    let (status, resp) = http(
        server.addr,
        "POST",
        "/files/edit",
        &json_h,
        &form_body(&[("file", "small.txt"), ("content", &"g".repeat(1000))]),
    )
    .await;
    assert_eq!(status, 507, "over-quota editor save -> 507");
    let err: serde_json::Value = serde_json::from_slice(&resp).expect("507 json");
    assert_eq!(err["error"], "insufficient storage");
    assert_eq!(
        std::fs::read(files_root.join("small.txt")).unwrap(),
        vec![b'f'; 100],
        "editor rejection keeps old content"
    );
    assert_eq!(used().await, 1000);

    // 8. A shrinking editor save (50 bytes) fits: net -50.
    let (status, resp) = http(
        server.addr,
        "POST",
        "/files/edit",
        &json_h,
        &form_body(&[("file", "small.txt"), ("content", &"h".repeat(50))]),
    )
    .await;
    assert_eq!(status, 200, "shrinking editor save");
    let ok: serde_json::Value = serde_json::from_slice(&resp).expect("save json");
    assert_eq!(ok["size"], 50);
    assert_eq!(used().await, 950, "editor delta accounted");

    server._handle.abort();
}

/// Media files open an HTML5 preview instead of the text editor: images
/// render as `<img>`, video/audio as players with `controls` and
/// `preload="metadata"` but never `autoplay`. `media_kind` (metadata +
/// tree entries) drives the Preview button, row thumbnails, and the
/// `Content-Disposition: inline` mode of the download endpoint.
#[actix_web::test]
async fn media_preview_players() {
    let data_dir = temp_data_dir("media");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("mediaman", "mediaman@example.com");

    // Extension-based detection only needs plausible magic bytes.
    let png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mp4 = b"\0\0\0 ftypisom".to_vec();
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&[36, 0, 0, 0]);
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&[0, 0, 0, 0]);

    let (ctype, body) = multipart(
        "",
        &[
            ("file", Some("photo.png"), png),
            ("file", Some("clip.mp4"), mp4),
            ("file", Some("tone.wav"), wav),
        ],
    );
    let up: Vec<(String, String)> = vec![
        ("Remote-User".to_string(), "mediaman".to_string()),
        (
            "Remote-Email".to_string(),
            "mediaman@example.com".to_string(),
        ),
        ("Content-Type".to_string(), ctype),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &up, &body).await;
    assert_eq!(status, 200, "media uploaded");

    // Metadata reports the media kind per file.
    for (rel, kind) in [
        ("photo.png", "image"),
        ("clip.mp4", "video"),
        ("tone.wav", "audio"),
    ] {
        let (status, body) = http(
            server.addr,
            "GET",
            &format!("/files/meta?file={rel}"),
            &h,
            b"",
        )
        .await;
        assert_eq!(status, 200, "meta for {rel}");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("meta json");
        assert_eq!(json["media_kind"], kind, "media_kind for {rel}");
    }

    // Tree entries carry media_kind too (row thumbnails / Preview menu).
    let (status, body) = http(server.addr, "GET", "/files/tree?dir=", &h, b"").await;
    assert_eq!(status, 200, "tree");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("tree json");
    let kinds: Vec<(String, String)> = json["entries"]
        .as_array()
        .expect("entries array")
        .iter()
        .map(|e| {
            (
                e["name"].as_str().unwrap_or("").to_string(),
                e["media_kind"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    assert!(kinds.contains(&("photo.png".to_string(), "image".to_string())));
    assert!(kinds.contains(&("clip.mp4".to_string(), "video".to_string())));
    assert!(kinds.contains(&("tone.wav".to_string(), "audio".to_string())));

    // The preview page renders the right player — and never autoplays.
    let (status, body) = http(server.addr, "GET", "/files/edit?file=clip.mp4", &h, b"").await;
    assert_eq!(status, 200, "video preview page");
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("<video"), "video element rendered");
    assert!(html.contains("preload=\"metadata\""), "no eager preloading");
    assert!(!html.contains("autoplay"), "video must not autoplay");

    let (status, body) = http(server.addr, "GET", "/files/edit?file=tone.wav", &h, b"").await;
    assert_eq!(status, 200, "audio preview page");
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("<audio"), "audio element rendered");
    assert!(!html.contains("autoplay"), "audio must not autoplay");

    let (status, body) = http(server.addr, "GET", "/files/edit?file=photo.png", &h, b"").await;
    assert_eq!(status, 200, "image preview page");
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("<img"), "image element rendered");

    // Text files keep the editor (sanity: media detection is disjoint).
    let (ctype, body) = multipart("", &[("file", Some("notes.txt"), b"hello".to_vec())]);
    let up: Vec<(String, String)> = vec![
        ("Remote-User".to_string(), "mediaman".to_string()),
        (
            "Remote-Email".to_string(),
            "mediaman@example.com".to_string(),
        ),
        ("Content-Type".to_string(), ctype),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &up, &body).await;
    assert_eq!(status, 200, "text uploaded");
    let (status, body) = http(server.addr, "GET", "/files/edit?file=notes.txt", &h, b"").await;
    assert_eq!(status, 200, "text editor page");
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("editor-content"), "text file still edits");

    // Download defaults to attachment; `inline=1` serves it in place.
    let raw = http_raw(
        server.addr,
        "GET",
        "/files/download?file=photo.png",
        &h,
        b"",
    )
    .await;
    assert!(
        raw.to_lowercase()
            .contains("content-disposition: attachment"),
        "default download is an attachment"
    );
    let raw = http_raw(
        server.addr,
        "GET",
        "/files/download?file=photo.png&inline=1",
        &h,
        b"",
    )
    .await;
    assert!(
        raw.to_lowercase().contains("content-disposition: inline"),
        "inline=1 serves in place"
    );

    server._handle.abort();
}

/// D26 server-side thumbnails: the endpoint returns a cached JPEG, the cache
/// is hit on the second request, and the media preview page surfaces
/// extracted metadata (EXIF-free text tags in these fixtures) plus a
/// thumbnail for images.
#[actix_web::test]
async fn server_side_thumbnails_and_page_metadata() {
    let data_dir = temp_data_dir("thumb");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("thumbber", "thumbber@example.com");

    // --- fixtures ---------------------------------------------------------
    fn tiny_png() -> Vec<u8> {
        // Smallest valid PNG via the image crate's own encoder: 2×1, red+blue.
        let mut img = image::ImageBuffer::new(2, 1);
        img.put_pixel(0, 0, image::Rgb([0xFF, 0x00, 0x00]));
        img.put_pixel(1, 0, image::Rgb([0x00, 0x00, 0xFF]));
        let mut png: Vec<u8> = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("encode fixture png");
        png
    }
    // WAV carrying a LIST/INFO INAM title.
    fn tagged_wav() -> Vec<u8> {
        let mut body = Vec::new();
        let mut fmt = [0u8; 16];
        fmt[0..2].copy_from_slice(&1u16.to_le_bytes()); // PCM
        fmt[2..4].copy_from_slice(&1u16.to_le_bytes()); // mono
        fmt[4..8].copy_from_slice(&22_050u32.to_le_bytes());
        fmt[14..16].copy_from_slice(&16u16.to_le_bytes());
        body.extend_from_slice(b"fmt ");
        body.extend_from_slice(&16u32.to_le_bytes());
        body.extend_from_slice(&fmt);
        let mut info = Vec::new();
        info.extend_from_slice(b"INFO");
        info.extend_from_slice(b"INAM");
        info.extend_from_slice(&10u32.to_le_bytes());
        info.extend_from_slice(b"Wave Song\0"); // 10 bytes, word-aligned
        body.extend_from_slice(b"LIST");
        body.extend_from_slice(&(info.len() as u32).to_le_bytes());
        body.extend_from_slice(&info);
        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
        v.extend_from_slice(b"WAVE");
        v.extend_from_slice(&body);
        v
    }
    // MP3 with an ID3v2.3 TIT2 frame (plus a few junk audio bytes).
    fn tagged_mp3() -> Vec<u8> {
        let title = "Probe Title";
        let mut frames = Vec::new();
        frames.extend_from_slice(b"TIT2");
        frames.extend_from_slice(&((title.len() as u32) + 2).to_be_bytes());
        frames.extend_from_slice(&[0, 0]); // flags
        frames.push(0); // latin1
        frames.extend_from_slice(title.as_bytes());
        frames.push(0);
        let mut v = Vec::new();
        v.extend_from_slice(b"ID3");
        v.extend_from_slice(&[3, 0, 0]);
        let s = frames.len() as u32;
        v.extend_from_slice(&[
            (s >> 21) as u8 & 0x7f,
            (s >> 14) as u8 & 0x7f,
            (s >> 7) as u8 & 0x7f,
            s as u8 & 0x7f,
        ]);
        v.extend_from_slice(&frames);
        v.extend_from_slice(&[0u8; 64]); // fake audio body
        v
    }

    let (ctype, body) = multipart(
        "",
        &[
            ("file", Some("pic.png"), tiny_png()),
            ("file", Some("song.wav"), tagged_wav()),
            ("file", Some("tune.mp3"), tagged_mp3()),
        ],
    );
    let up: Vec<(String, String)> = vec![
        ("Remote-User".to_string(), "thumbber".to_string()),
        (
            "Remote-Email".to_string(),
            "thumbber@example.com".to_string(),
        ),
        ("Content-Type".to_string(), ctype),
    ];
    let (status, _) = http(server.addr, "POST", "/files/upload", &up, &body).await;
    assert_eq!(status, 200, "fixtures uploaded");

    // --- thumbnails --------------------------------------------------------
    let raw = http_raw_bytes(
        server.addr,
        "GET",
        "/files/thumb?file=pic.png&w=32",
        &h,
        b"",
    )
    .await;
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .unwrap_or(raw.len());
    let header_text = String::from_utf8_lossy(&raw[..sep]).to_lowercase();
    assert!(
        header_text.contains("content-type: image/jpeg"),
        "thumb serves JPEG"
    );
    let jpeg = &raw[sep..];
    assert!(jpeg.starts_with(&[0xFF, 0xD8]), "JPEG magic bytes");

    // Second request: cache hit — byte-identical JPEG body, and exactly one
    // cache file in the requesting user's own `thumbs/` tree. The cache is
    // per user (two accounts with identical rsync'd paths must not serve
    // each other's thumbnails), so the entry lives under
    // users/<username>/thumbs/ — next to their files/, uploads/, trashbin/.
    let raw2 = http_raw_bytes(
        server.addr,
        "GET",
        "/files/thumb?file=pic.png&w=32",
        &h,
        b"",
    )
    .await;
    let sep2 = raw2
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .unwrap_or(raw2.len());
    assert_eq!(&raw2[sep2..], jpeg, "cached thumb is byte-identical");
    let user_thumbs = data_dir
        .path()
        .join("users")
        .join("thumbber")
        .join("thumbs");
    let cached: Vec<_> = std::fs::read_dir(&user_thumbs)
        .expect("per-user thumbs cache dir")
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .collect();
    assert_eq!(cached.len(), 1, "one cache entry for one file");
    assert!(
        !data_dir.path().join("thumbs").exists(),
        "no shared top-level thumbs directory is created anymore"
    );

    // Unknown file and wrong width handling.
    let (status, _) = http(
        server.addr,
        "GET",
        "/files/thumb?file=nope.png&w=32",
        &h,
        b"",
    )
    .await;
    assert_eq!(status, 404, "missing file 404s");
    let (status, _) = http(
        server.addr,
        "GET",
        "/files/thumb?file=pic.png&w=99999",
        &h,
        b"",
    )
    .await;
    assert_eq!(status, 200, "oversized width clamps, still 200");

    // --- preview page + lazy details fragment ------------------------------
    // The media page no longer carries the metadata inline: gathering is
    // lazy (the details box loads from /files/details on scroll). The page
    // wires the fragment URL and the thumbnail; the titles surface from the
    // fragment itself.
    let (status, body) = http(server.addr, "GET", "/files/edit?file=tune.mp3", &h, b"").await;
    assert_eq!(status, 200, "mp3 preview page");
    let html = String::from_utf8_lossy(&body);
    assert!(
        html.contains("/files/details?file=tune.mp3"),
        "details fragment wired"
    );

    let (status, body) = http(server.addr, "GET", "/files/details?file=tune.mp3", &h, b"").await;
    assert_eq!(status, 200, "details fragment");
    let frag = String::from_utf8_lossy(&body);
    assert!(frag.contains("Probe Title"), "ID3 title surfaced");
    assert!(
        frag.contains("/files/thumb?file=tune.mp3"),
        "audio thumbnail wired"
    );

    // The gather result is cached in a JSON sidecar under the user's own
    // thumbs/gather/ directory.
    let gather_dir = data_dir
        .path()
        .join("users")
        .join("thumbber")
        .join("thumbs")
        .join("gather");
    let gather_entries: Vec<_> = std::fs::read_dir(&gather_dir)
        .expect("gather cache dir")
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(gather_entries.len(), 1, "one gather sidecar for one file");

    let (status, _) = http(server.addr, "GET", "/files/edit?file=song.wav", &h, b"").await;
    assert_eq!(status, 200, "wav preview page");

    let (status, body) = http(server.addr, "GET", "/files/details?file=song.wav", &h, b"").await;
    assert_eq!(status, 200, "details fragment");
    let frag = String::from_utf8_lossy(&body);
    assert!(frag.contains("Wave Song"), "RIFF INFO title surfaced");

    let (status, _) = http(server.addr, "GET", "/files/edit?file=pic.png", &h, b"").await;
    assert_eq!(status, 200, "png preview page");

    // The image thumbnail is wired through the lazy details fragment too.
    let (status, body) = http(server.addr, "GET", "/files/details?file=pic.png", &h, b"").await;
    assert_eq!(status, 200, "details fragment");
    let frag = String::from_utf8_lossy(&body);
    assert!(
        frag.contains("/files/thumb?file=pic.png"),
        "image thumbnail wired"
    );

    server._handle.abort();
}
/// The legacy shared layout (`<data>/thumbs/<fnv(user-id)>/`) migrates
/// lazily: the first thumbnail request renames the old partition into the
/// user's own `thumbs/` tree — one O(1) rename, no re-decode of the library.
#[actix_web::test]
async fn thumb_cache_migrates_legacy_partition() {
    let data_dir = temp_data_dir("thumb-migrate");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("migrater", "migrater@example.com");

    // A tiny PNG fixture for the user.
    let mut img = image::ImageBuffer::new(2, 1);
    img.put_pixel(0, 0, image::Rgb([0x00, 0xFF, 0x00]));
    let mut png: Vec<u8> = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("encode fixture png");
    let (ctype, body) = multipart("", &[("file", Some("pic.png"), png)]);
    let mut up: Vec<(String, String)> = headers("migrater", "migrater@example.com");
    up[2].1 = ctype;
    let (status, _) = http(server.addr, "POST", "/files/upload", &up, &body).await;
    assert_eq!(status, 200, "fixture uploaded");

    // Pre-create the legacy shared partition for this user, aged out.
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let user_id: String = sqlx::query_scalar("SELECT id FROM users WHERE username = ?")
        .bind("migrater")
        .fetch_one(&pool)
        .await
        .expect("user row");
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in user_id.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let legacy = data_dir.path().join("thumbs").join(format!("{hash:016x}"));
    std::fs::create_dir_all(&legacy).expect("legacy partition");
    let stale = legacy.join("stale.jpg");
    std::fs::write(&stale, b"legacy cache entry").expect("legacy entry");
    std::fs::File::open(&stale)
        .expect("open stale")
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 86400))
        .expect("age stale entry");

    // First thumbnail request migrates the partition into the user's tree.
    // (http_raw_bytes: the lossy `http` helper would corrupt the JPEG body.)
    let raw = http_raw_bytes(
        server.addr,
        "GET",
        "/files/thumb?file=pic.png&w=32",
        &h,
        b"",
    )
    .await;
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .unwrap_or(raw.len());
    let status: u16 = raw
        .split(|b| *b == b'\r' || *b == b'\n')
        .next()
        .and_then(|line| std::str::from_utf8(line).ok())
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    assert_eq!(status, 200, "thumb after migration");
    assert!(raw[sep..].starts_with(&[0xFF, 0xD8]), "JPEG magic bytes");

    let user_thumbs = data_dir
        .path()
        .join("users")
        .join("migrater")
        .join("thumbs");
    assert!(
        !legacy.exists(),
        "legacy partition renamed away, not copied"
    );
    assert!(
        user_thumbs.join("stale.jpg").exists(),
        "migrated entry preserved in the user's tree"
    );
    let cached: Vec<_> = std::fs::read_dir(&user_thumbs)
        .expect("user thumbs dir")
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .collect();
    assert!(cached.len() >= 2, "migrated entry + fresh cache entry");

    server._handle.abort();
}
/// The 30-day sweep walks the per-user thumbnail trees (including their
/// gather sidecars) and still drains the legacy shared tree: aged-out
/// entries go, fresh ones stay, and emptied legacy partitions are removed.
#[actix_web::test]
async fn sweep_thumb_cache_walks_per_user_trees() {
    let data_dir = temp_data_dir("thumb-sweep");
    let root = data_dir.path();

    fn write(dir: &std::path::Path, name: &str, aged: bool) {
        std::fs::create_dir_all(dir).expect("mkdir");
        let path = dir.join(name);
        std::fs::write(&path, name.as_bytes()).expect("write");
        if aged {
            std::fs::File::open(&path)
                .expect("open")
                .set_modified(
                    std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 86400),
                )
                .expect("age");
        }
    }

    // Per-user caches: fresh entries survive, aged entries are dropped.
    let alpha = root.join("users").join("alpha").join("thumbs");
    write(&alpha, "fresh.jpg", false);
    write(&alpha, "stale.jpg", true);
    write(&alpha.join("gather"), "fresh.json", false);
    write(&alpha.join("gather"), "stale.json", true);
    let beta = root.join("users").join("beta").join("thumbs");
    write(&beta, "stale.jpg", true);

    // Legacy shared tree: stale flat entries go, partitions drain.
    let legacy = root.join("thumbs");
    write(&legacy, "flat-old.jpg", true);
    write(&legacy, "flat-new.jpg", false);
    write(&legacy.join("part-empty"), "stale.jpg", true); // removed when empty
    write(&legacy.join("part-live"), "fresh.jpg", false); // survives

    my_jcloud::web::files::sweep_thumb_cache(root);

    assert!(
        alpha.join("fresh.jpg").exists(),
        "fresh per-user entry kept"
    );
    assert!(
        !alpha.join("stale.jpg").exists(),
        "stale per-user entry dropped"
    );
    assert!(
        alpha.join("gather").join("fresh.json").exists(),
        "fresh gather sidecar kept"
    );
    assert!(
        !alpha.join("gather").join("stale.json").exists(),
        "stale gather sidecar dropped"
    );
    assert!(
        !beta.join("stale.jpg").exists(),
        "beta's stale entry dropped"
    );
    assert!(beta.exists(), "the user's tree itself stays");
    assert!(
        !legacy.join("flat-old.jpg").exists(),
        "legacy flat stale entry dropped"
    );
    assert!(
        legacy.join("flat-new.jpg").exists(),
        "legacy flat fresh entry kept"
    );
    assert!(
        !legacy.join("part-empty").exists(),
        "emptied legacy partition removed"
    );
    assert!(
        legacy.join("part-live").join("fresh.jpg").exists(),
        "legacy partition with fresh entries survives"
    );
}
#[actix_web::test]
async fn trashbin_restore_and_purge() {
    let data_dir = temp_data_dir("trash-manage");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let files_root = data_dir.path().join("users/trashmaster/files");
    let trash_root = data_dir.path().join("users/trashmaster/trashbin");
    let mut json_h: Vec<(String, String)> = headers("trashmaster", "trashmaster@example.com");
    json_h.push(("Accept".to_string(), "application/json".to_string()));

    // Build content: a root file, a nested file, and an empty folder.
    let (ctype, body) = multipart(
        "",
        &[
            ("dname", None, b"EmptyDir".to_vec()),
            ("file", Some("keep.txt"), b"keep me".to_vec()),
            (
                "file",
                Some("Docs/report.txt"),
                b"quarterly report".to_vec(),
            ),
        ],
    );
    let mut up_h: Vec<(String, String)> = headers("trashmaster", "trashmaster@example.com");
    up_h[2].1 = ctype;
    let (status, _) = http(server.addr, "POST", "/files/upload", &up_h, &body).await;
    assert_eq!(status, 200, "setup upload");

    // The management page renders (HTML mode) with the trashbin nav active.
    let (status, body) = http(
        server.addr,
        "GET",
        "/files/trash",
        &headers("trashmaster", "trashmaster@example.com"),
        b"",
    )
    .await;
    assert_eq!(status, 200, "trashbin page");
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("Trashbin"), "page title");
    assert!(html.contains("Empty Trash"), "empty button");
    assert!(html.contains("aria-current=\"page\""), "nav active state");

    // Delete all three entries through the All Files delete endpoint.
    for (dir, name) in [("", "keep.txt"), ("Docs", "report.txt"), ("", "EmptyDir")] {
        let (status, _) = http(
            server.addr,
            "POST",
            "/files/delete",
            &json_h,
            &form_body(&[("dir", dir), ("name", name)]),
        )
        .await;
        assert_eq!(status, 200, "delete {dir}/{name}");
    }
    assert!(!files_root.join("keep.txt").exists());
    assert!(!files_root.join("Docs/report.txt").exists());
    assert!(!files_root.join("EmptyDir").exists());

    // The JSON list describes all three entries with their original paths.
    let (status, body) = http(server.addr, "GET", "/files/trash", &json_h, b"").await;
    assert_eq!(status, 200, "trash list reload");
    assert_eq!(status, 200, "trash list");
    let trash: serde_json::Value = serde_json::from_slice(&body).expect("trash json");
    assert!(trash["ok"].as_bool().unwrap());
    let entries = trash["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 3, "three trashed entries");
    let find = |name: &str| entries.iter().find(|e| e["name"] == name).cloned();
    let report = find("report.txt").expect("report entry");
    assert_eq!(report["original_path"], "Docs/report.txt");
    assert_eq!(
        report["parent"], "Docs",
        "nested entry carries its parent path"
    );
    let empty_dir = find("EmptyDir").expect("empty dir entry");
    assert!(empty_dir["is_dir"].as_bool().unwrap());
    for entry in entries {
        assert!(!entry["deleted_at"].as_str().unwrap().is_empty());
        assert!(!entry["expires_at"].as_str().unwrap().is_empty());
        assert!(!entry["size_display"].as_str().unwrap().is_empty());
    }

    // Restore the nested file: it reappears at its original path.
    let report_id = report["id"].as_i64().unwrap();
    let (status, resp) = http(
        server.addr,
        "POST",
        "/files/trash/restore",
        &json_h,
        &form_body(&[("id", &report_id.to_string())]),
    )
    .await;
    assert_eq!(status, 200, "restore");
    let ok: serde_json::Value = serde_json::from_slice(&resp).expect("restore json");
    assert!(ok["ok"].as_bool().unwrap());
    assert_eq!(
        std::fs::read_to_string(files_root.join("Docs/report.txt")).unwrap(),
        "quarterly report"
    );
    let (status, body) = http(server.addr, "GET", "/files/trash", &json_h, b"").await;
    assert_eq!(status, 200, "trash list reload");
    let trash: serde_json::Value = serde_json::from_slice(&body).expect("trash json");
    assert_eq!(
        trash["entries"].as_array().unwrap().len(),
        2,
        "restored entry gone"
    );

    // Restoring onto an occupied original path is a conflict. Re-trash
    // report.txt (creating a fresh entry), occupy its path with a new file,
    // then try to restore the trashed one.
    let keep_id = find("keep.txt").expect("keep entry")["id"]
        .as_i64()
        .unwrap();
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/delete",
        &json_h,
        &form_body(&[("dir", "Docs"), ("name", "report.txt")]),
    )
    .await;
    assert_eq!(status, 200, "re-delete report.txt");
    let (status, body) = http(server.addr, "GET", "/files/trash", &json_h, b"").await;
    assert_eq!(status, 200, "trash list reload");
    let trash: serde_json::Value = serde_json::from_slice(&body).expect("trash json");
    let report2_id = trash["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "report.txt")
        .expect("re-trashed report entry")["id"]
        .as_i64()
        .unwrap();
    let (ctype, body) = multipart(
        "Docs",
        &[("file", Some("report.txt"), b"fresh report".to_vec())],
    );
    let mut up2_h: Vec<(String, String)> = headers("trashmaster", "trashmaster@example.com");
    up2_h[2].1 = ctype;
    let (status, _) = http(server.addr, "POST", "/files/upload", &up2_h, &body).await;
    assert_eq!(status, 200, "overwrite upload");
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/trash/restore",
        &json_h,
        &form_body(&[("id", &report2_id.to_string())]),
    )
    .await;
    assert_eq!(status, 409, "restore onto occupied path conflicts");
    assert_eq!(
        std::fs::read_to_string(files_root.join("Docs/report.txt")).unwrap(),
        "fresh report",
        "the occupying file is untouched"
    );

    // Purge permanently frees the entry.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/trash/purge",
        &json_h,
        &form_body(&[("id", &keep_id.to_string())]),
    )
    .await;
    assert_eq!(status, 200, "purge");
    assert!(
        !trash_root.join(keep_id.to_string()).exists(),
        "storage freed"
    );
    let (status, body) = http(server.addr, "GET", "/files/trash", &json_h, b"").await;
    assert_eq!(status, 200, "trash list reload");
    let trash: serde_json::Value = serde_json::from_slice(&body).expect("trash json");
    let names: Vec<&str> = trash["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert!(!names.contains(&"keep.txt"), "purged entry gone: {names:?}");

    // Purging a missing id is a 404.
    let (status, _) = http(
        server.addr,
        "POST",
        "/files/trash/purge",
        &json_h,
        &form_body(&[("id", "99999")]),
    )
    .await;
    assert_eq!(status, 404, "purge missing entry");

    // Emptying clears everything remaining.
    let (status, _) = http(server.addr, "POST", "/files/trash/empty", &json_h, b"").await;
    assert_eq!(status, 200, "empty trash");
    let (status, body) = http(server.addr, "GET", "/files/trash", &json_h, b"").await;
    assert_eq!(status, 200, "trash list reload");
    let trash: serde_json::Value = serde_json::from_slice(&body).expect("trash json");
    assert_eq!(
        trash["entries"].as_array().unwrap().len(),
        0,
        "trashbin empty"
    );
    let leftover: Vec<String> = std::fs::read_dir(&trash_root)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        leftover.is_empty(),
        "trashbin storage emptied: {leftover:?}"
    );

    server._handle.abort();
}

/// SEC-ARCH: `?dir=` lands in the `x-init` JS string literal; a single
/// quote must arrive JS-escaped (backslash), not merely HTML-escaped — the
/// browser decodes HTML entities before Alpine evaluates the attribute, so
/// a raw quote would terminate the JS string and inject.
#[actix_web::test]
async fn files_page_escapes_dir_query_for_js_context() {
    let data_dir = temp_data_dir("xinit-escape");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let h = headers("xinit-user", "xinit@example.com");
    let (status, body) = http(server.addr, "GET", "/files?dir=q%27w", &h, b"").await;
    assert_eq!(status, 200, "GET /files?dir=<quote>");
    let html = String::from_utf8_lossy(&body);
    // After JS escaping the quote carries a backslash (`q\'w`), whatever
    // the HTML entity form askama picks (`&#39;` or raw). Before the fix
    // the attribute held the raw quote: `startTree('q'w')`.
    assert!(
        html.contains("startTree('q\\"),
        "x-init dir must be JS-escaped (backslash before the quote): {html:?}"
    );
    server._handle.abort();
}

/// SEC-ARCH bootstrap race: two brand-new identities claim the instance's
/// first password at the same instant. The claim is a single conditional
/// UPDATE, so exactly one claimant wins — even though both requests reach
/// the "no password configured yet" window (Argon2 hashing spans ~13 ms,
/// a wide window for the old check-then-set sequence).
#[actix_web::test]
async fn bootstrap_claim_race_exactly_one_admin() {
    let data_dir = temp_data_dir("bootstrap-race");
    let server = spawn_server(data_dir.path().to_path_buf()).await;

    let body1 = form_body(&[("username", "race1"), ("password", "racepass-one")]);
    let body2 = form_body(&[("username", "race2"), ("password", "racepass-two")]);
    let ct = &[("Content-Type", "application/x-www-form-urlencoded")] as &[(&str, &str)];
    let (r1, r2) = tokio::join!(
        http_raw(server.addr, "POST", "/login", ct, &body1),
        http_raw(server.addr, "POST", "/login", ct, &body2),
    );

    let status_of = |raw: &str| -> u16 {
        raw.split("\r\n")
            .next()
            .unwrap_or("")
            .split_whitespace()
            .nth(1)
            .unwrap_or("0")
            .parse::<u16>()
            .unwrap_or(0)
    };
    let codes = [status_of(&r1), status_of(&r2)];
    let successes = codes.iter().filter(|c| **c == 302).count();
    assert_eq!(
        successes, 1,
        "exactly one bootstrap claim may succeed: {codes:?}"
    );

    // The loser must not hold the first password; the winner is admin.
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let claimed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM users \
         WHERE username IN ('race1', 'race2') AND password_hash IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .expect("count claimed");
    assert_eq!(claimed, 1, "exactly one claimant holds the first password");
    let winner: String = sqlx::query_scalar(
        "SELECT username FROM users \
         WHERE username IN ('race1', 'race2') \
           AND password_hash IS NOT NULL AND role = 'admin'",
    )
    .fetch_one(&pool)
    .await
    .expect("winner");
    assert!(
        winner == "race1" || winner == "race2",
        "winner is a claimant: {winner}"
    );

    server._handle.abort();
}
