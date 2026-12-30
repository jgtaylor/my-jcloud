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

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use crate::config::AppConfig;
use russh::{
    Channel, ChannelId,
    keys::HashAlg,
    server::{Auth, ChannelOpenHandle, Msg, Server as _, Session, VerifiedPublicKey},
};
use tokio::{net::TcpListener, sync::Mutex};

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

    // Spec §3.1: only `exec_request` is allowed. The russh defaults for the
    // requests below accept the channel without spawning anything (and, for
    // shell/pty, without ever answering), so reject them explicitly.
    // `tcpip_forward` and `channel_open_direct_tcpip` already reject by
    // default (`false` / an unaccepted open handle) and need no override.

    /// Reject interactive shell requests (spec §3.1).
    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(channel)?;
        Ok(())
    }

    /// Reject PTY allocation (spec §3.1).
    #[allow(clippy::too_many_arguments)]
    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _col_width: u32,
        _row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(channel)?;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data).trim().to_string();
        // Strict command parsing (docs/reference/SSH_RSYNC_SPEC.md §3):
        // tokenize the way a shell would, require `rsync --server`, and
        // reject the dangerous flags. Everything that passes validation is
        // later spawned as a direct argv — no shell in between
        // (SEC-ARCH review #6).
        let argv: Vec<String> = shell_tokenize(&command);
        if argv.first().map(String::as_str) != Some("rsync")
            || argv.get(1).map(String::as_str) != Some("--server")
        {
            session.channel_failure(channel)?;
            return Ok(());
        }
        if !validate_rsync_flags(&argv) {
            tracing::warn!(%command, "rejected rsync command: disallowed flag");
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
        // Resolve the server-side path argument against the files root
        // (docs/reference/SSH_RSYNC_SPEC.md §1, step 4) before spawning: rsync passes
        // the remote path as the last positional argument of
        // `rsync --server ... . <path>`, and absolute paths (`/files/`, `/`,
        // `~/x`) used to resolve against the real filesystem root instead of
        // the user's jail (EACCES on mkdir).
        let Some(mut argv) = rewrite_remote_paths(argv, &root) else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        // Force --safe-links (spec §3) so symlinks planted by a user cannot
        // point outside the jail.
        if !argv
            .iter()
            .any(|t| t == "--safe-links" || t == "--munge-links")
        {
            argv.splice(2..2, [String::from("--safe-links")]);
        }
        // Quota pre-check (spec §4): refuse a push into an exhausted quota
        // before rsync spawns; pulls (`--sender`) are unaffected.
        if !argv.iter().any(|t| t == "--sender")
            && let Some(user_id) = self.user_id.as_deref()
            && let Ok((quota_bytes, used_bytes)) = sqlx::query_as::<_, (i64, i64)>(
                "SELECT quota_bytes, used_bytes FROM users WHERE id = ?",
            )
            .bind(user_id)
            .fetch_one(&self.shared.pool)
            .await
            && quota_bytes >= 0
            && used_bytes >= quota_bytes
        {
            tracing::info!(%username, "rsync push rejected: quota exhausted");
            session.channel_failure(channel)?;
            return Ok(());
        }
        let channel = {
            let mut channels = self.channels.lock().await;
            channels.remove(&channel)
        };
        let Some(channel) = channel else {
            return Ok(());
        };
        self.dirty = true;
        tokio::spawn(bridge_exec(root, argv, channel));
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
        let (Some(user_id), Some(username)) = (self.user_id.clone(), self.username.clone()) else {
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
                // Album memberships die with the same cascade — snapshot them
                // alongside the shares and re-insert after the re-index.
                let members = crate::webdav::albums::snapshot_memberships(&pool, &user_id)
                    .await
                    .unwrap_or_default();
                // 0.1.0-35: snapshot prior rows so the re-index reuses
                // unchanged files' checksums instead of re-reading them all.
                let prior = crate::webdav::storage::load_prior_rows(&pool, &user_id).await;
                // Drop stale rows first: rsync may have deleted files on disk,
                // and the re-index below only adds/updates what exists now.
                if let Err(err) =
                    crate::webdav::storage::remove_metadata(&pool, &user_id, "").await
                {
                    tracing::warn!(%err, %username, "re-index after rsync: pruning failed");
                    return;
                }
                match crate::webdav::storage::sync_tree(&pool, &user_id, &root, Some(&prior)).await {
                    Ok(()) => {
                        // triage #10: fire-and-forget context — log the
                        // failure instead of swallowing it silently.
                        if let Err(err) = crate::webdav::storage::restore_shares(
                            &pool, &user_id, &shares, "", "",
                        )
                        .await
                        {
                            tracing::warn!(%err, %user_id, "share restore after rsync re-index failed");
                        }
                        // triage #10: fire-and-forget context — log the
                        // failure instead of swallowing it silently.
                        if let Err(err) =
                            crate::webdav::albums::restore_memberships(&pool, &user_id, &members)
                                .await
                        {
                            tracing::warn!(%err, %user_id, "album membership restore after rsync re-index failed");
                        }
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
        let matches = canonical.as_deref() == Some(presented) || stored_fingerprint == presented;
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
///
/// Direct argv execution (SEC-ARCH review #6): the validated token list is
/// handed to `rsync` itself — no `sh -c`, so shell metacharacters in the
/// command are inert by construction.
async fn bridge_exec(root: std::path::PathBuf, argv: Vec<String>, channel: Channel<Msg>) {
    let (mut read_half, write_half) = channel.split();
    let write = Arc::new(write_half);

    // `argv[0]` is the program name itself (kept in the list for the
    // validation/rewrite stages); it must not be passed as an argument, or
    // rsync would treat the leading "rsync" as a source path.
    let mut child = match tokio::process::Command::new("rsync")
        .args(&argv[1..])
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

    // `Stdio::piped()` above guarantees these are `Some`; a `None` means the
    // spawn contract broke — log and fail with 255 instead of panicking a
    // long-running per-connection task (triage #14).
    let (Some(mut stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        tracing::error!("rsync: piped stdio missing despite Stdio::piped()");
        let _ = write.eof().await;
        let _ = write.exit_status(255).await;
        let _ = write.close().await;
        return;
    };

    // Client stdin -> process stdin. `copy` ends when the channel
    // signals EOF or closes; dropping `stdin` then EOFs the process.
    let _stdin_task = tokio::spawn(async move {
        let mut reader = read_half.make_reader();
        let _ = tokio::io::copy(&mut reader, &mut stdin).await;
    });

    // triage #14: a channel-write failure means the client is gone (or the
    // channel died). Signal the main task so it can kill the transfer
    // child: with a full stdout/stderr pipe and no reader left, rsync
    // blocks forever and `child.wait()` would never return — and
    // `kill_on_drop` cannot fire while this task holds the child.
    let (kill_tx, mut kill_rx) = tokio::sync::mpsc::unbounded_channel::<()>();

    // Process stdout -> channel stdout.
    let stdout_write = write.clone();
    let stdout_kill = kill_tx.clone();
    let stdout_task = tokio::spawn(async move {
        if let Err(err) = stdout_write.data(stdout).await {
            tracing::warn!(%err, "rsync stdout pump: channel write failed");
            let _ = stdout_kill.send(());
        }
    });

    // Process stderr -> channel stderr (extended data stream 1).
    let stderr_write = write.clone();
    let stderr_kill = kill_tx;
    let stderr_task = tokio::spawn(async move {
        if let Err(err) = stderr_write.extended_data(1, stderr).await {
            tracing::warn!(%err, "rsync stderr pump: channel write failed");
            let _ = stderr_kill.send(());
        }
    });

    let exited = tokio::select! {
        w = child.wait() => w,
        _ = kill_rx.recv() => {
            tracing::warn!("rsync: client vanished mid-transfer; killing the transfer child");
            child.kill().await.ok();
            child.wait().await
        }
    };
    let status = match exited {
        Ok(status) => status
            .code()
            .unwrap_or(if status.success() { 0 } else { 1 }) as u32,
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

/// Rewrite the server-side path argument of an `rsync --server` command so
/// it resolves inside the user's files root.
///
/// rsync invokes the remote side as `rsync --server [opts] . <path>` (push:
/// `<path>` is the destination) or `rsync --server --sender [opts] . <path>`
/// (pull: `<path>` is the source); the last positional argument is always a
/// path on this side of the connection, whatever the transfer direction.
///
/// Operates on the tokenised argv (the validated `sh -c` replacement): the
/// path token is replaced in place, no re-quoting needed.
///
/// Returns `None` when the path escapes the jail — the caller then fails the
/// channel, mirroring how non-rsync commands are refused.
fn rewrite_remote_paths(tokens: Vec<String>, root: &Path) -> Option<Vec<String>> {
    // The program name and `--server` are the first two tokens; the path
    // argument is the last positional argument after them. No positional
    // argument (bare `rsync --server <opts>`) means nothing to rewrite.
    let Some(pos) = tokens
        .iter()
        .rposition(|t| !t.starts_with('-'))
        .filter(|&i| i > 1)
    else {
        return Some(tokens);
    };
    let resolved = resolve_jail_path(root, &tokens[pos])?;
    let mut out = tokens;
    out[pos] = resolved;
    Some(out)
}

/// Reject the flags `docs/reference/SSH_RSYNC_SPEC.md` §3 forbids: each one
/// either changes the server's mode (`--daemon`), reads files outside the
/// jail (`--config`, `--temp-dir`, `--files-from`), or runs another program
/// (`--rsh`, `-e`, `--rsync-path`). Long options are checked by name, with
/// or without a `=value`; both the bare and value-attached forms of `-e` are
/// refused. Short clusters from real clients (`-vlogDtprze.iLsfxCIvu`) pass
/// through: they are rsync's own option letters and the `--server` side
/// ignores transport options.
fn validate_rsync_flags(argv: &[String]) -> bool {
    const DENIED_LONG: &[&str] = &[
        "--daemon",
        "--config",
        "--rsh",
        "--rsync-path",
        "--temp-dir",
        "--files-from",
    ];
    for token in &argv[2..] {
        if token == "-e" || (token.starts_with("-e") && token.len() > 2) {
            return false;
        }
        if let Some(name) = token.strip_prefix("--") {
            let full = format!("--{}", name.split('=').next().unwrap_or(name));
            if DENIED_LONG.contains(&full.as_str()) {
                return false;
            }
        }
    }
    true
}

/// Resolve one server-side rsync path against the user's files root.
///
/// Returns the absolute path to use — with the original trailing slash
/// preserved, because rsync distinguishes `dir` (the directory itself) from
/// `dir/` (its contents) and that rule applies on the remote side — or
/// `None` when the path escapes the jail.
///
/// Resolution rules (docs/reference/SSH_RSYNC_SPEC.md §1, step 4):
/// - `~` and `~/...` address the files root (there is no separate notion of
///   home inside the jail; left unrewritten, `sh` would expand `~` to the
///   server process's `$HOME`, outside the jail).
/// - A path already inside the jail is accepted as-is.
/// - Absolute paths and the `files`-component form (`/files`, `/files/...`)
///   are relative to the files root, so `/`, `/files/`, and `~/` all land in
///   the user's files directory. A literal `files` subdirectory stays
///   reachable one level deeper (`/files/files/<x>`).
/// - `..` is resolved lexically; anything that pops past the root is
///   rejected.
fn resolve_jail_path(root: &Path, raw: &str) -> Option<String> {
    let root_abs = match std::path::absolute(root) {
        Ok(p) => p,
        Err(err) => {
            // triage #14: a silent `None` hides why the jail root could not
            // be resolved; log it so a misconfigured data dir is diagnosable.
            tracing::warn!(
                %err,
                path = %root.display(),
                "jail path: failed to resolve the files root"
            );
            return None;
        }
    };
    let root_str: String = root_abs.to_string_lossy().into_owned();

    let mut rest = raw;
    if rest == "~" {
        rest = "";
    } else if let Some(stripped) = rest.strip_prefix("~/") {
        rest = stripped;
    } else if rest.starts_with('~') {
        // `~otheruser`: no such concept inside the jail.
        tracing::warn!(path = raw, "rsync remote path uses ~otheruser; rejecting");
        return None;
    }

    if rest == root_str.as_str() {
        rest = "";
    } else if rest.starts_with(root_str.as_str()) && rest[root_str.len()..].starts_with('/') {
        rest = &rest[root_str.len()..];
    }

    // Absolute paths are rooted at the files directory.
    let rest = rest.trim_start_matches('/');

    // A leading `files` component aliases the files root itself.
    let rest = if rest == "files" {
        ""
    } else {
        rest.strip_prefix("files/").unwrap_or(rest)
    };

    // Join lexically and reject `..` that pops past the root.
    let base: Vec<std::path::Component> = root_abs.components().collect();
    let mut components = base.clone();
    for comp in Path::new(rest).components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if components.len() <= base.len() {
                    tracing::warn!(path = raw, "rsync remote path escapes the user files root");
                    return None;
                }
                components.pop();
            }
            other => components.push(other),
        }
    }
    let mut resolved = PathBuf::new();
    for comp in &components {
        resolved.push(comp.as_os_str());
    }

    let mut out = resolved.to_string_lossy().into_owned();
    if raw.ends_with("/.") {
        out.push_str("/.");
    } else if raw.ends_with('/') {
        out.push('/');
    }
    Some(out)
}

/// Tokenize a shell command the way `sh -c` would, dropping the quoting
/// characters. Single quotes and backslash escapes are honoured; an
/// unbalanced quote simply ends the command at EOF.
fn shell_tokenize(command: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut active = false;
    let mut in_single = false;
    let mut escaped = false;
    for c in command.chars() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                current.push(c);
            }
            continue;
        }
        if escaped {
            current.push(c);
            escaped = false;
            active = true;
            continue;
        }
        match c {
            '\'' => {
                in_single = true;
                active = true;
            }
            '\\' => {
                escaped = true;
                active = true;
            }
            c if c.is_whitespace() => {
                if active {
                    tokens.push(std::mem::take(&mut current));
                    active = false;
                }
            }
            c => {
                current.push(c);
                active = true;
            }
        }
    }
    if active {
        tokens.push(current);
    }
    tokens
}

/// Load the persistent host key, generating an Ed25519 key if missing.
fn load_or_create_host_key(path: &Path) -> anyhow::Result<russh::keys::PrivateKey> {
    if path.exists() {
        // Keys generated before the 0600 fix were world-readable; tighten
        // them in place (docs/reference/SSH_RSYNC_SPEC.md §2).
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
        // Mode 0600 per docs/reference/SSH_RSYNC_SPEC.md §2, via the same helper the
        // session secret file uses.
        crate::auth::sessions::write_secret_file(path, &String::from_utf8(pem)?)?;
        tracing::info!(path = %path.display(), "generated ssh host key");
        Ok(key)
    }
}

/// Tighten an existing host key to mode 0600 (docs/reference/SSH_RSYNC_SPEC.md §2).
#[cfg(unix)]
fn tighten_to_0600(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::metadata(path)
        && meta.permissions().mode() & 0o777 != 0o600
    {
        // triage #14: log the failure instead of silently leaving a looser
        // mode on the host key.
        if let Err(err) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            tracing::warn!(%err, path = %path.display(), "host key: failed to tighten to 0600");
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        PathBuf::from("/data/users/alice/files")
    }

    #[test]
    fn root_forms_address_the_files_root() {
        let r = root();
        assert_eq!(
            resolve_jail_path(&r, ""),
            Some(r.to_string_lossy().into_owned())
        );
        assert_eq!(
            resolve_jail_path(&r, "."),
            Some(r.to_string_lossy().into_owned())
        );
        assert_eq!(
            resolve_jail_path(&r, "./"),
            Some(format!("{}/", r.to_string_lossy()))
        );
        assert_eq!(
            resolve_jail_path(&r, "/"),
            Some(format!("{}/", r.to_string_lossy()))
        );
        assert_eq!(
            resolve_jail_path(&r, "~"),
            Some(r.to_string_lossy().into_owned())
        );
        assert_eq!(
            resolve_jail_path(&r, "~/"),
            Some(format!("{}/", r.to_string_lossy()))
        );
    }

    #[test]
    fn files_component_aliases_the_root() {
        let r = root();
        let rs = r.to_string_lossy().into_owned();
        assert_eq!(resolve_jail_path(&r, "/files/"), Some(format!("{rs}/")));
        assert_eq!(resolve_jail_path(&r, "files"), Some(rs.clone()));
        assert_eq!(resolve_jail_path(&r, "/files"), Some(rs.clone()));
        assert_eq!(
            resolve_jail_path(&r, "/files/sub/x"),
            Some(format!("{rs}/sub/x"))
        );
        // A literal files directory stays reachable one level deeper.
        assert_eq!(
            resolve_jail_path(&r, "/files/files/x"),
            Some(format!("{rs}/files/x"))
        );
    }

    #[test]
    fn absolute_paths_are_resolved_under_the_root() {
        let r = root();
        let rs = r.to_string_lossy().into_owned();
        assert_eq!(resolve_jail_path(&r, "/go"), Some(format!("{rs}/go")));
        assert_eq!(resolve_jail_path(&r, "/go/"), Some(format!("{rs}/go/")));
        assert_eq!(resolve_jail_path(&r, "/a/b/c"), Some(format!("{rs}/a/b/c")));
        // Trailing `/._` semantics are preserved for rsync.
        assert_eq!(resolve_jail_path(&r, "/go/."), Some(format!("{rs}/go/.")));
    }

    #[test]
    fn already_absolute_jail_paths_pass_through() {
        let r = root();
        let rs = r.to_string_lossy().into_owned();
        assert_eq!(
            resolve_jail_path(&r, &format!("{rs}/x")),
            Some(format!("{rs}/x"))
        );
        assert_eq!(resolve_jail_path(&r, &rs), Some(rs.clone()));
        // A sibling of the jail is NOT a prefix match.
        assert_eq!(
            resolve_jail_path(&r, "/data/users/alice/files_backup/x"),
            Some(format!("{rs}/data/users/alice/files_backup/x"))
        );
    }

    #[test]
    fn dotdot_is_contained_or_rejected() {
        let r = root();
        let rs = r.to_string_lossy().into_owned();
        assert_eq!(resolve_jail_path(&r, "/a/../b"), Some(format!("{rs}/b")));
        assert_eq!(resolve_jail_path(&r, "/a/.."), Some(rs.clone()));
        assert_eq!(resolve_jail_path(&r, "/../escape"), None);
        assert_eq!(resolve_jail_path(&r, "/a/../.."), None);
        assert_eq!(resolve_jail_path(&r, "a/../../x"), None);
        assert_eq!(resolve_jail_path(&r, "~otheruser/x"), None);
    }

    #[test]
    fn command_rewrite_replaces_only_the_path_argument() {
        // Real rsync single-quotes remote paths containing spaces; the
        // tokenizer strips the quotes, the rewrite replaces the token.
        let out = rewrite_remote_paths(
            shell_tokenize("rsync --server -vlogDtprze.iLsfxCIvu . '/files/my dir'"),
            &root(),
        )
        .expect("rewrite succeeds");
        assert_eq!(
            out,
            vec![
                "rsync".to_string(),
                "--server".to_string(),
                "-vlogDtprze.iLsfxCIvu".to_string(),
                ".".to_string(),
                "/data/users/alice/files/my dir".to_string(),
            ]
        );
    }

    #[test]
    fn sender_mode_paths_are_rewritten_too() {
        let out = rewrite_remote_paths(
            shell_tokenize("rsync --server --sender -vlogDtprze.iLsfxCIvu . /files/Financial/"),
            &root(),
        )
        .expect("rewrite succeeds");
        assert_eq!(
            out.last().map(String::as_str),
            Some("/data/users/alice/files/Financial/")
        );
        // Paths with shell-unsafe characters survive tokenisation intact.
        let out = rewrite_remote_paths(
            shell_tokenize("rsync --server --sender -vlogDtp . '/files/my dir/'"),
            &root(),
        )
        .expect("rewrite succeeds");
        assert_eq!(
            out.last().map(String::as_str),
            Some("/data/users/alice/files/my dir/")
        );
    }

    #[test]
    fn no_path_argument_means_no_rewrite() {
        let cmd = "rsync --server --sender -vlogDtprze.iLsfxCIvu";
        let tokens = shell_tokenize(cmd);
        assert_eq!(rewrite_remote_paths(tokens.clone(), &root()), Some(tokens));
    }

    #[test]
    fn escaping_paths_reject_the_whole_command() {
        assert!(
            rewrite_remote_paths(shell_tokenize("rsync --server -vlogDtp . /../etc"), &root())
                .is_none()
        );
    }

    #[test]
    fn rsync_flag_validation() {
        let ok = |argv: &[&str]| {
            let v: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
            validate_rsync_flags(&v)
        };
        // Real client command lines pass.
        assert!(ok(&[
            "rsync",
            "--server",
            "-vlogDtprze.iLsfxCIvu",
            ".",
            "/files/x"
        ]));
        assert!(ok(&[
            "rsync", "--server", "--sender", "-vlogDtp", ".", "/files/x"
        ]));
        assert!(ok(&["rsync", "--server", "--safe-links", ".", "/files/x"]));
        // Spec §3 deny list, plain and `=value` forms.
        assert!(!ok(&["rsync", "--server", "--daemon"]));
        assert!(!ok(&["rsync", "--server", "--config=/etc/rsyncd.conf"]));
        assert!(!ok(&["rsync", "--server", "--rsh=ssh"]));
        assert!(!ok(&["rsync", "--server", "-e", "ssh"]));
        assert!(!ok(&["rsync", "--server", "-essh"]));
        assert!(!ok(&["rsync", "--server", "--rsync-path=/bin/sh"]));
        assert!(!ok(&["rsync", "--server", "--temp-dir=/tmp"]));
        assert!(!ok(&["rsync", "--server", "--files-from=/etc/passwd"]));
        // A deny-listed flag anywhere in an otherwise legitimate command
        // rejects the whole thing.
        assert!(!ok(&[
            "rsync", "--server", "-vlogDtp", "--daemon", ".", "/files/x"
        ]));
        // An unrelated `=`-bearing option is fine.
        assert!(ok(&[
            "rsync",
            "--server",
            "--block-size=8192",
            ".",
            "/files/x"
        ]));
    }

    #[test]
    fn tokenizer_honours_quotes_and_escapes() {
        // Unquoted spaces split the path into two words (real rsync quotes
        // such paths, so this never reaches the resolver intact).
        assert_eq!(
            shell_tokenize("rsync --server . /a b"),
            vec!["rsync", "--server", ".", "/a", "b"]
        );
        assert_eq!(
            shell_tokenize("rsync --server . 'a b'"),
            vec!["rsync", "--server", ".", "a b"]
        );
        // rsync's quote-escape idiom: 'foo'\''bar' is one word foo'bar.
        assert_eq!(
            shell_tokenize("rsync --server . 'foo'\\''bar'"),
            vec!["rsync", "--server", ".", "foo'bar"]
        );
    }
}
