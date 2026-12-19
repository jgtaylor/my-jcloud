//! Embedded SSH server exposing `rsync --server` inside each user's
//! files root (Phase 5 of the roadmap).
//!
//! The server authenticates clients against the `ssh_keys` table (keyed on
//! the user's account) and restricts remote execution to commands that
//! start with `rsync --server`. The command runs with its working directory
//! set to `<data_dir>/users/<username>/files`, which jails rsync transfers
//! to the user's own storage. When an rsync transfer actually ran during the
//! connection, the user's file tree is re-indexed into SQLite on disconnect
//! so WebDAV/UI views stay consistent; idle/probe connections pay nothing.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::config::AppConfig;
use russh::keys::HashAlg;
use russh::server::{Auth, ChannelOpenHandle, Server as _, Session, VerifiedPublicKey};
use russh::server::Msg;
use russh::{Channel, ChannelId};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

/// Shared state handed to every per-connection handler.
#[derive(Clone)]
struct Shared {
    pool: sqlx::SqlitePool,
    config: Arc<AppConfig>,
}

/// The accept loop: creates one [`RsyncHandler`] per client.
struct SshRsyncServer {
    shared: Shared,
}

/// Per-connection state.
struct RsyncHandler {
    shared: Shared,
    user_id: Option<String>,
    username: Option<String>,
    channels: Arc<Mutex<HashMap<ChannelId, Channel<Msg>>>>,
    /// Set when an `rsync --server` channel is actually bridged, so the
    /// disconnect re-index only runs when something could have changed on
    /// disk (idle/probe connections are free).
    dirty: bool,
}

impl russh::server::Server for SshRsyncServer {
    type Handler = RsyncHandler;

    fn new_client(&mut self, _peer_addr: Option<std::net::SocketAddr>) -> Self::Handler {
        RsyncHandler {
            shared: self.shared.clone(),
            user_id: None,
            username: None,
            channels: Arc::new(Mutex::new(HashMap::new())),
            dirty: false,
        }
    }

    fn handle_session_error(&mut self, error: <Self::Handler as russh::server::Handler>::Error) {
        tracing::debug!(%error, "ssh session error");
    }
}

impl russh::server::Handler for RsyncHandler {
    type Error = anyhow::Error;

    async fn auth_password(&mut self, _user: &str, _password: &str) -> Result<Auth, Self::Error> {
        // Password auth is disabled: users authenticate with the SSH
        // keys they manage from /settings.
        Ok(Auth::reject())
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        let presented = key.public_key.fingerprint(HashAlg::Sha256).to_string();
        match authenticate(&self.shared, user, &presented).await? {
            Some((user_id, username)) => {
                self.user_id = Some(user_id);
                self.username = Some(username);
                Ok(Auth::Accept)
            }
            None => Ok(Auth::reject()),
        }
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        {
            let mut channels = self.channels.lock().await;
            channels.insert(channel.id(), channel);
        }
        reply.accept().await;
        Ok(())
    }

    async fn channel_close(
        &mut self,
        channel: ChannelId,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        let mut channels = self.channels.lock().await;
        channels.remove(&channel);
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data).trim().to_string();
        if !command.starts_with("rsync --server") {
            session.channel_failure(channel)?;
            return Ok(());
        }
        let Some(username) = self.username.clone() else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        let root = crate::webdav::storage::user_root(&self.shared.config, &username);
        if !root.exists() {
            std::fs::create_dir_all(&root)?;
        }
        let channel = {
            let mut channels = self.channels.lock().await;
            channels.remove(&channel)
        };
        let Some(channel) = channel else {
            return Ok(());
        };
        self.dirty = true;
        tokio::spawn(bridge_exec(root, command, channel));
        Ok(())
    }
}

impl Drop for RsyncHandler {
    fn drop(&mut self) {
        // Re-index the user's files tree when the connection goes away:
        // rsync wrote directly to disk, bypassing the WebDAV index. Only
        // connections that actually bridged an rsync --server channel are
        // dirty; a port scan or an auth-only connection costs nothing.
        // Tradeoff: out-of-band disk drift now heals after a real rsync (or
        // a manual re-index) instead of on every connection.
        if !self.dirty {
            return;
        }
        let (Some(user_id), Some(username)) = (self.user_id.clone(), self.username.clone())
        else {
            return;
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let pool = self.shared.pool.clone();
            let config = self.shared.config.clone();
            handle.spawn(async move {
                let root = crate::webdav::storage::user_root(&config, &username);
                // Snapshot the shares first: the prune below cascade-deletes
                // them with the old index rows even though rsync left the
                // files themselves in place.
                let shares = crate::webdav::storage::snapshot_shares(&pool, &user_id, "")
                    .await
                    .unwrap_or_default();
                // Drop stale rows first: rsync may have deleted files on disk,
                // and the re-index below only adds/updates what exists now.
                if let Err(err) =
                    crate::webdav::storage::remove_metadata(&pool, &user_id, "").await
                {
                    tracing::warn!(%err, %username, "re-index after rsync: pruning failed");
                    return;
                }
                match crate::webdav::storage::sync_tree(&pool, &user_id, &root).await {
                    Ok(()) => {
                        let _ = crate::webdav::storage::restore_shares(
                            &pool, &user_id, &shares, "", "",
                        )
                        .await;
                        if let Err(err) =
                            crate::webdav::storage::recompute_used_bytes(&pool, &user_id).await
                        {
                            tracing::warn!(%err, %username, "re-index after rsync: quota recompute failed");
                        }
                    }
                    Err(err) => tracing::warn!(%err, %username, "re-index after rsync failed"),
                }
            });
        }
    }
}

/// Compute the canonical SSH wire-format fingerprint (SHA256 of the
/// decoded key blob) for an openssh public key line such as
/// `ssh-ed25519 AAAAC3... comment`.
///
/// `russh::keys::parse_public_key_base64` only accepts the bare base64
/// payload, so the algorithm prefix (and any comment) is stripped first.
pub fn canonical_fingerprint(public_key: &str) -> Option<String> {
    let payload = if public_key.starts_with("ssh-") || public_key.starts_with("ecdsa-") {
        public_key.split_whitespace().nth(1)?
    } else {
        public_key.trim()
    };
    russh::keys::parse_public_key_base64(payload)
        .ok()
        .map(|key| key.fingerprint(russh::keys::HashAlg::Sha256).to_string())
}

/// Verify the presented key fingerprint against the user's stored keys.
///
/// Legacy rows stored a placeholder fingerprint (SHA-256 of the base64
/// payload text); those are matched by recomputing the canonical
/// wire-format fingerprint from the stored public key and healed in place.
async fn authenticate(
    shared: &Shared,
    username: &str,
    presented: &str,
) -> anyhow::Result<Option<(String, String)>> {
    let rows = sqlx::query_as::<_, (String, String, String, String, String, String)>(
        "SELECT u.id, u.username, u.status, k.id, k.fingerprint, k.public_key \
         FROM ssh_keys k JOIN users u ON u.id = k.user_id \
         WHERE u.username = ?",
    )
    .bind(username)
    .fetch_all(&shared.pool)
    .await?;

    for (user_id, uname, status, key_id, stored_fingerprint, public_key) in rows {
        let canonical = canonical_fingerprint(&public_key);
        let matches = canonical.as_deref() == Some(presented)
            || stored_fingerprint == presented;
        if !matches {
            continue;
        }
        if status != "active" {
            tracing::info!(%username, "ssh auth accepted for non-active user");
            return Ok(None);
        }
        // Heal legacy placeholder fingerprints.
        if let Some(canonical) = canonical.filter(|c| c != &stored_fingerprint) {
            let _ = sqlx::query("UPDATE ssh_keys SET fingerprint = ? WHERE id = ?")
                .bind(&canonical)
                .bind(&key_id)
                .execute(&shared.pool)
                .await;
        }
        let _ = sqlx::query("UPDATE ssh_keys SET last_used_at = ? WHERE id = ?")
            .bind(crate::auth::users::now_utc())
            .bind(&key_id)
            .execute(&shared.pool)
            .await;
        return Ok(Some((user_id, uname)));
    }
    Ok(None)
}

/// Run `rsync --server` with the SSH channel piped to the process,
/// jailed to `root`, then report the exit status.
async fn bridge_exec(root: std::path::PathBuf, command: String, channel: Channel<Msg>) {
    let (mut read_half, write_half) = channel.split();
    let write = Arc::new(write_half);

    let mut child = match tokio::process::Command::new("sh")
        .arg("-c")
        .arg(&command)
        .current_dir(root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            tracing::warn!(%err, "failed to spawn rsync --server");
            let _ = write.eof().await;
            let _ = write.exit_status(255).await;
            let _ = write.close().await;
            return;
        }
    };

    let mut stdin = child.stdin.take().expect("stdin piped");
    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");

    // Client stdin -> process stdin. `copy` ends when the channel
    // signals EOF or closes; dropping `stdin` then EOFs the process.
    let _stdin_task = tokio::spawn(async move {
        let mut reader = read_half.make_reader();
        let _ = tokio::io::copy(&mut reader, &mut stdin).await;
    });

    // Process stdout -> channel stdout.
    let stdout_write = write.clone();
    let stdout_task = tokio::spawn(async move {
        let _ = stdout_write.data(stdout).await;
    });

    // Process stderr -> channel stderr (extended data stream 1).
    let stderr_write = write.clone();
    let stderr_task = tokio::spawn(async move {
        let _ = stderr_write.extended_data(1, stderr).await;
    });

    let status = match child.wait().await {
        Ok(status) => status.code().unwrap_or(if status.success() { 0 } else { 1 }) as u32,
        Err(_) => 255,
    };
    let _ = stdout_task.await;
    let _ = stderr_task.await;
    let _ = write.eof().await;
    let _ = write.exit_status(status).await;
    let _ = write.close().await;
    // stdin_task is intentionally left detached: it ends when the
    // channel closes.
}

/// Load the persistent host key, generating an Ed25519 key if missing.
fn load_or_create_host_key(path: &Path) -> anyhow::Result<russh::keys::PrivateKey> {
    if path.exists() {
        // Keys generated before the 0600 fix were world-readable; tighten
        // them in place (docs/SSH_RSYNC_SPEC.md §2).
        #[cfg(unix)]
        tighten_to_0600(path);
        let pem = std::fs::read_to_string(path)?;
        Ok(russh::keys::decode_secret_key(&pem, None)?)
    } else {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let key =
            russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519)?;
        let mut pem = Vec::new();
        russh::keys::encode_pkcs8_pem(&key, &mut pem)?;
        // Mode 0600 per docs/SSH_RSYNC_SPEC.md §2, via the same helper the
        // session secret file uses.
        crate::auth::sessions::write_secret_file(path, &String::from_utf8(pem)?)?;
        tracing::info!(path = %path.display(), "generated ssh host key");
        Ok(key)
    }
}

/// Tighten an existing host key to mode 0600 (docs/SSH_RSYNC_SPEC.md §2).
#[cfg(unix)]
fn tighten_to_0600(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::metadata(path)
        && meta.permissions().mode() & 0o777 != 0o600
    {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}

/// Start the SSH server on the configured socket. Returns once the server
/// loop has finished (usually only on shutdown).
pub async fn run(config: &AppConfig, pool: sqlx::SqlitePool) -> anyhow::Result<()> {
    if !config.ssh_rsync.enabled {
        return Ok(());
    }
    let socket = TcpListener::bind((
        config.ssh_rsync.bind_address.as_str(),
        config.ssh_rsync.port,
    ))
    .await?;
    tracing::info!(addr = %socket.local_addr()?, "ssh/rsync server listening");
    serve(socket, config, pool).await
}

/// Serve SSH sessions on an already-bound listener. Split out so tests
/// can bind port 0 and learn the real address.
pub async fn serve(
    socket: TcpListener,
    config: &AppConfig,
    pool: sqlx::SqlitePool,
) -> anyhow::Result<()> {
    let host_key = load_or_create_host_key(&config.ssh_rsync.host_key_path)?;
    let ssh_config = Arc::new(russh::server::Config {
        inactivity_timeout: Some(Duration::from_secs(3600)),
        auth_rejection_time: Duration::from_secs(3),
        auth_rejection_time_initial: Some(Duration::from_secs(0)),
        keys: vec![host_key],
        ..Default::default()
    });
    let shared = Shared {
        pool,
        config: Arc::new(config.clone()),
    };
    let mut server = SshRsyncServer { shared };
    server.run_on_socket(ssh_config, &socket).await?;
    Ok(())
}