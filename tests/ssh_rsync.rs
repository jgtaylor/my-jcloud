use std::path::PathBuf;

use my_jcloud::config::AppConfig;
use tempfile::{Builder, TempDir};

fn temp_data_dir(name: &str) -> TempDir {
    Builder::new()
        .prefix(&format!("my-jcloud-ssh-{name}-"))
        .tempdir()
        .expect("create temp data dir")
}

/// Generate an ed25519 keypair with `ssh-keygen` (the OPENSSH identity
/// format real clients use — russh's PKCS8 encoder emits a DER variant
/// OpenSSH rejects), persist it to `key_path`, and return the public
/// openssh key string.
fn generate_client_key(key_path: &std::path::Path) -> String {
    let out = std::process::Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", ""])
        .arg("-f")
        .arg(key_path)
        .output()
        .expect("run ssh-keygen");
    assert!(
        out.status.success(),
        "ssh-keygen failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let pub_path = PathBuf::from(format!("{}.pub", key_path.display()));

    std::fs::read_to_string(&pub_path)
        .expect("read generated public key")
        .trim()
        .to_string()
}

fn canonical_fingerprint(public_key: &str) -> String {
    my_jcloud::ssh_rsync::canonical_fingerprint(public_key).expect("parse public key")
}

struct TestSsh {
    addr: std::net::SocketAddr,
    data_dir: TempDir,
    key_path: PathBuf,
}

/// Boot the embedded SSH server on an ephemeral port with one user and one
/// registered key. `legacy_fingerprint`, when true, stores a placeholder
/// fingerprint instead of the canonical one to exercise self-healing.
async fn spawn_ssh(name: &str, legacy_fingerprint: bool) -> TestSsh {
    let data_dir = temp_data_dir(name);
    let mut config = AppConfig::default();
    config.server.data_dir = data_dir.path().to_path_buf();
    config.ssh_rsync.host_key_path = data_dir.path().join("ssh_host_ed25519_key");
    let pool = my_jcloud::db::init_pool(data_dir.path())
        .await
        .expect("pool");

    let user =
        my_jcloud::auth::users::create_user(&pool, &config, "alice", "alice@example.com", "user")
            .await
            .expect("create user");

    let key_path = data_dir.path().join("client_key");
    let public = generate_client_key(&key_path);
    let fingerprint = if legacy_fingerprint {
        "SHA256:legacyplaceholderplaceholderplaceholder00".to_string()
    } else {
        canonical_fingerprint(&public)
    };
    sqlx::query(
        "INSERT INTO ssh_keys (id, user_id, title, public_key, fingerprint, created_at) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(uuid::Uuid::now_v7().to_string())
    .bind(&user.id)
    .bind("test client")
    .bind(&public)
    .bind(&fingerprint)
    .bind(my_jcloud::auth::users::now_utc())
    .execute(&pool)
    .await
    .expect("insert ssh key");

    let socket = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ssh port");
    let addr = socket.local_addr().expect("ssh addr");
    let serve_config = config.clone();
    let serve_pool = pool.clone();
    tokio::spawn(async move {
        my_jcloud::ssh_rsync::serve(socket, &serve_config, serve_pool)
            .await
            .expect("serve");
    });
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    TestSsh {
        addr,
        data_dir,
        key_path,
    }
}

fn rsh_for(test: &TestSsh) -> String {
    // `ControlMaster=no` is essential: the developer's ~/.ssh/config may
    // enable connection multiplexing with a ControlPath that omits the
    // port, which would silently reuse a master connection to some other
    // server instead of connecting to the test listener.
    //
    // `AddKeysToAgent=no` for the same reason: a developer config with
    // `AddKeysToAgent yes` caches every throwaway test key in the user's
    // ssh-agent, and the TempDir cleanup then leaves orphaned keys behind
    // that get offered to every real host forever.
    format!(
        "ssh -i {} -p {} -o ControlMaster=no -o ControlPath=none -o AddKeysToAgent=no -o IdentitiesOnly=yes -o PreferredAuthentications=publickey -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR",
        test.key_path.display(),
        test.addr.port()
    )
}

/// Run an external rsync/ssh client without blocking the current-thread
/// test runtime (the in-process SSH server needs it to make progress).
async fn run_client(args: Vec<String>, cwd: PathBuf) -> std::process::Output {
    tokio::task::spawn_blocking(move || {
        std::process::Command::new(args[0].as_str())
            .args(&args[1..])
            .current_dir(cwd)
            .output()
            .expect("run client")
    })
    .await
    .expect("join blocking task")
}

async fn ssh_rsync(args: Vec<String>, test: &TestSsh) -> std::process::Output {
    let mut full = vec![
        "rsync".to_string(),
        "-a".to_string(),
        "-e".to_string(),
        rsh_for(test),
    ];
    full.extend(args);
    run_client(full, test.data_dir.path().join("work")).await
}

/// Full push + pull round trip over the embedded SSH server, then verify
/// that disconnect triggers a metadata re-index.
#[actix_web::test]
async fn ssh_rsync_push_pull_and_reindex() {
    let test = spawn_ssh("push", false).await;
    let host = format!("alice@{}", test.addr.ip());
    let work = test.data_dir.path().join("work");
    let src = work.join("payload");
    std::fs::create_dir_all(&src).expect("mkdir src");
    std::fs::write(src.join("hello.txt"), b"rsync over ssh works").expect("write src");
    std::fs::write(src.join("nested.bin"), vec![0u8; 4096]).expect("write nested");
    std::fs::create_dir_all(src.join("sub")).expect("mkdir sub");
    std::fs::write(src.join("sub/deep.txt"), b"deep").expect("write deep");

    // Push the tree into the user's files root.
    let out = ssh_rsync(vec!["payload".to_string(), format!("{host}:")], &test).await;
    assert!(
        out.status.success(),
        "rsync push failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let root = test.data_dir.path().join("users/alice/files");
    assert!(
        root.join("payload/hello.txt").is_file(),
        "pushed file on disk"
    );
    assert!(root.join("payload/sub/deep.txt").is_file(), "nested pushed");

    // The disconnect re-index must land in SQLite. Poll up to 5 seconds.
    let pool = my_jcloud::db::init_pool(test.data_dir.path())
        .await
        .expect("pool");
    // The disconnect re-index commits index rows and the quota recompute in
    // sequence (sync_tree -> restore_shares -> restore_memberships ->
    // recompute_used_bytes), so poll BOTH: the rows can be visible while
    // used_bytes is still 0 (observed once under full-suite parallel load).
    let mut rows = Vec::new();
    let mut used = 0;
    for _ in 0..50 {
        rows = sqlx::query_as::<_, (String, i64)>(
            "SELECT rel_path, size_bytes FROM files_metadata WHERE rel_path LIKE 'payload%'",
        )
        .fetch_all(&pool)
        .await
        .expect("query metadata");
        used = sqlx::query_scalar("SELECT used_bytes FROM users WHERE username = 'alice'")
            .fetch_one(&pool)
            .await
            .expect("used bytes");
        if rows.len() >= 3 && used >= 4096 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(rows.len() >= 3, "re-indexed after disconnect: {rows:?}");
    assert!(used >= 4096, "used_bytes recomputed: {used}");

    // Pull the tree back down to a fresh directory.
    let pulled = work.join("pulled");
    std::fs::create_dir_all(&pulled).expect("mkdir pulled");
    let out = ssh_rsync(
        vec![format!("{host}:payload/"), "pulled/".to_string()],
        &test,
    )
    .await;
    assert!(
        out.status.success(),
        "rsync pull failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read(pulled.join("hello.txt")).expect("pulled file"),
        b"rsync over ssh works"
    );
}

/// A legacy placeholder fingerprint is healed on first authentication, and
/// an unregistered key is rejected.
#[actix_web::test]
async fn ssh_rsync_legacy_fingerprint_self_heals() {
    let test = spawn_ssh("legacy", true).await;
    let work = test.data_dir.path().join("work");
    std::fs::create_dir_all(&work).expect("mkdir work");
    std::fs::write(work.join("legacy.txt"), b"old fingerprint").expect("write src");

    let out = ssh_rsync(
        vec![
            "legacy.txt".to_string(),
            format!("alice@{}:", test.addr.ip()),
        ],
        &test,
    )
    .await;
    assert!(
        out.status.success(),
        "rsync with legacy fingerprint failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        test.data_dir
            .path()
            .join("users/alice/files/legacy.txt")
            .is_file(),
        "file synced"
    );

    // The stored fingerprint must have been repaired to the canonical value.
    let pool = my_jcloud::db::init_pool(test.data_dir.path())
        .await
        .expect("pool");
    let stored: String = sqlx::query_scalar("SELECT fingerprint FROM ssh_keys LIMIT 1")
        .fetch_one(&pool)
        .await
        .expect("fingerprint");
    assert!(
        stored.starts_with("SHA256:"),
        "fingerprint healed: {stored}"
    );
    assert!(!stored.contains("legacyplaceholder"), "healed: {stored}");
}

/// Absolute destination paths must be rewritten into the user's files root
/// (docs/reference/SSH_RSYNC_SPEC.md §1, step 4): `/` and `/files/` both address the
/// files directory, `/dest/` creates a subdirectory inside it, and absolute
/// sources work in sender mode (pull) too.
#[actix_web::test]
async fn ssh_rsync_absolute_paths_land_in_files_root() {
    let test = spawn_ssh("absolute", false).await;
    let host = format!("alice@{}", test.addr.ip());
    let work = test.data_dir.path().join("work");
    let src = work.join("payload-abs");
    std::fs::create_dir_all(src.join("inner")).expect("mkdir src");
    std::fs::write(src.join("file.txt"), b"absolute dest").expect("write src");

    // `/dest/` creates the directory inside the files root; the source
    // directory name is preserved within it (standard rsync semantics).
    let out = ssh_rsync(
        vec!["payload-abs".to_string(), format!("{host}:/dest-abs/")],
        &test,
    )
    .await;
    assert!(
        out.status.success(),
        "rsync to /dest-abs/ failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let root = test.data_dir.path().join("users/alice/files");
    assert!(
        root.join("dest-abs/payload-abs/file.txt").is_file(),
        "/dest-abs landed in files root"
    );
    assert!(
        root.join("dest-abs/payload-abs/inner").is_dir(),
        "nested empty directory synced"
    );

    // `/files/` is an alias for the files root itself.
    let out = ssh_rsync(
        vec!["payload-abs".to_string(), format!("{host}:/files/")],
        &test,
    )
    .await;
    assert!(
        out.status.success(),
        "rsync to /files/ failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        root.join("payload-abs/file.txt").is_file(),
        "/files/ alias landed in files root"
    );

    // `/` addresses the files root directly.
    let out = ssh_rsync(vec!["payload-abs".to_string(), format!("{host}:/")], &test).await;
    assert!(
        out.status.success(),
        "rsync to / failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        root.join("payload-abs/file.txt").is_file(),
        "/ landed in files root"
    );

    // Absolute sources work in sender mode too (pull). The source has a
    // trailing slash, so the contents of `<root>/dest-abs/` come down —
    // which is the `payload-abs/` directory itself.
    let pulled = work.join("pulled-abs");
    std::fs::create_dir_all(&pulled).expect("mkdir pulled");
    let out = ssh_rsync(
        vec![format!("{host}:/dest-abs/"), "pulled-abs/".to_string()],
        &test,
    )
    .await;
    assert!(
        out.status.success(),
        "rsync pull from /dest-abs/ failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read(pulled.join("payload-abs/file.txt")).expect("pulled file"),
        b"absolute dest"
    );
}

/// Unknown keys are rejected, and non-rsync commands are refused.
#[actix_web::test]
async fn ssh_rsync_rejects_unknown_key_and_shell() {
    let test = spawn_ssh("rejects", false).await;

    // Unknown key: authentication must fail.
    let stranger = temp_data_dir("stranger");
    let stranger_key = stranger.path().join("id_ed25519");
    generate_client_key(&stranger_key);

    let stranger_rsh = format!(
        "ssh -i {} -p {} -o ControlMaster=no -o ControlPath=none -o AddKeysToAgent=no -o IdentitiesOnly=yes -o PreferredAuthentications=publickey -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR",
        stranger_key.display(),
        test.addr.port()
    );
    let out = run_client(
        vec![
            "rsync".to_string(),
            "-a".to_string(),
            "-e".to_string(),
            stranger_rsh,
            format!("alice@{}:payload", test.addr.ip()),
        ],
        stranger.path().to_path_buf(),
    )
    .await;
    assert!(!out.status.success(), "stranger key must be rejected");

    // Registered key, but a non-rsync command must be refused: the server
    // fails the channel because the command is not `rsync --server`.
    let out = run_client(
        vec![
            "ssh".to_string(),
            "-i".to_string(),
            test.key_path.to_string_lossy().to_string(),
            "-p".to_string(),
            test.addr.port().to_string(),
            "-o".to_string(),
            "ControlMaster=no".to_string(),
            "-o".to_string(),
            "ControlPath=none".to_string(),
            "-o".to_string(),
            "AddKeysToAgent=no".to_string(),
            "-o".to_string(),
            "IdentitiesOnly=yes".to_string(),
            "-o".to_string(),
            "PreferredAuthentications=publickey".to_string(),
            "-o".to_string(),
            "StrictHostKeyChecking=no".to_string(),
            "-o".to_string(),
            "UserKnownHostsFile=/dev/null".to_string(),
            "-o".to_string(),
            "LogLevel=ERROR".to_string(),
            format!("alice@{}", test.addr.ip()),
            "echo not-rsync".to_string(),
        ],
        std::env::temp_dir(),
    )
    .await;
    assert!(!out.status.success(), "non-rsync command must be refused");

    std::fs::remove_dir_all(&stranger).ok();
}
