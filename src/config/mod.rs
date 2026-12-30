//! Application configuration: figment-based `config.toml` loading with
//! `MYJCLOUD_*` environment overrides, plus data-directory bootstrapping.
use std::path::PathBuf;

use anyhow::Result;
use figment::{
    Figment,
    providers::{Env, Format, Serialized, Toml},
};
use serde::{Deserialize, Serialize};

use crate::error::AppError;

/// Top-level application configuration.
///
/// Loaded in precedence order (later overrides earlier):
/// 1. Built-in defaults (see [`Default`] impls below)
/// 2. TOML file (`--config <path>`, else `/config/config.toml` if present)
/// 3. Environment variables prefixed `MYJCLOUD_` with `__` for nesting
///
/// See `docs/reference/CONFIG_AND_PODMAN.md`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct AppConfig {
    /// `[server]` — bind address, port, external URL and data directory.
    pub server: ServerConfig,
    /// `[auth]` — proxy trust, auto-provisioning and the session secret.
    pub auth: AuthConfig,
    /// `[ssh_rsync]` — the embedded rsync-over-SSH server.
    pub ssh_rsync: SshRsyncConfig,
    /// `[retention]` — archive, trashbin and version retention windows.
    pub retention: RetentionConfig,
    /// `[tracing]` — log verbosity, output format and log file.
    pub tracing: TracingConfig,
    /// `[branding]` — Web UI identity and links.
    pub branding: BrandingConfig,
    /// `[admin_logs]` — in-app traffic/auth telemetry and retention.
    pub admin_logs: AdminLogsConfig,
    /// `[integrations]` — Collabora Online (WOPI) & notification hooks.
    pub integrations: IntegrationsConfig,
}

/// `[server]` section.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    /// Address the HTTP server binds to (default `0.0.0.0`).
    pub bind_address: String,
    /// TCP port the HTTP server binds to (default 8080).
    pub port: u16,
    /// Public base URL of this server, used to build absolute share links.
    pub external_url: String,
    /// Root of all persistent state: the SQLite database, per-user file
    /// trees and offboarding archives live underneath it.
    pub data_dir: PathBuf,
    /// Version string reported by `/status.php` and the OCS capabilities
    /// `core.server` block. The version feeds client feature gates (the
    /// desktop client compares it against its minimum-supported version;
    /// the mobile clients banner "server end of life" at or below the
    /// major they consider outdated — Nextcloud Android 35.x banners at
    /// <= 30), so it is configurable rather than hardcoded. Keep it inside
    /// the currently-supported Nextcloud window (33/34/35 as of 2026-12).
    pub version: String,
    /// Instance identifier appended to every WebDAV `<oc:id>` and
    /// `OC-FileID` value (`00000007oc9l3j5ur4db`). Nextcloud namespaces
    /// file ids with the instance id so ids stay globally unique across
    /// servers; the iOS client's `NCUtility.splitOcId` splits a stored
    /// `<oc:id>` on `"oc"` and requires exactly two parts, so a value
    /// without the suffix silently breaks the album photo tap. When empty,
    /// an id is generated on first startup and persisted to
    /// `<data_dir>/db/instance_id` (see `ensure_instance_id`).
    pub instance_id: String,
    /// Maximum request body size (MiB) that the DAV XML handlers buffer in
    /// memory (SEARCH/REPORT/PROPPATCH bodies). Uploads stream to disk and
    /// never hit this cap. Default 16 MiB — real DAV query bodies are
    /// property lists measured in KiB.
    pub max_dav_body_size_mb: u64,
    /// Default lifetime (minutes) for WebDAV `LOCK` requests that carry no
    /// timeout of their own (no `Lock-Timeout` header on the classic path;
    /// the files_lock app protocol has no per-request timeout). `-1` (the
    /// default, files_lock parity) means locks never expire; a positive
    /// value makes new locks expire `now + N` minutes.
    pub lock_timeout_minutes: i64,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_address: "0.0.0.0".to_string(),
            port: 8080,
            external_url: "http://localhost:8080".to_string(),
            data_dir: PathBuf::from("/data"),
            version: "33.0.0.1".to_string(),
            instance_id: String::new(),
            max_dav_body_size_mb: 16,
            lock_timeout_minutes: -1,
        }
    }
}

/// `[auth]` section.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthConfig {
    /// Trust `Remote-User` / `Remote-Email` / `Remote-Groups` headers
    /// injected by Caddy + Authelia.
    ///
    /// Off by default (SEC-ARCH review #4): the headers are trivially
    /// spoofed (`curl -H 'Remote-User: x'`), so trusting them is only safe
    /// behind the reverse proxy — deployments that run Caddy + Authelia set
    /// `proxy_mode = true` explicitly. With it off, the built-in login page
    /// and app-password Basic auth remain available.
    pub proxy_mode: bool,
    /// Automatically provision a `users` row on first header-authenticated login.
    pub auto_create_users: bool,
    /// Default storage quota in GiB applied to newly created users.
    pub default_quota_gb: u64,
    /// Group (from `Remote-Groups`) whose members receive `role = 'admin'`.
    pub admin_group: String,
    /// HMAC key for browser session cookies (local-login fallback auth).
    /// When empty, a secret is generated on first startup and persisted to
    /// `<data_dir>/db/session_secret` (see `auth::sessions::ensure_secret`).
    pub session_secret: String,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            proxy_mode: false,
            auto_create_users: true,
            default_quota_gb: 25,
            admin_group: "jcloud-admins".to_string(),
            session_secret: String::new(),
        }
    }
}

/// `[ssh_rsync]` section.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SshRsyncConfig {
    /// Start the embedded SSH/rsync server at all (default false).
    pub enabled: bool,
    /// Address the SSH server binds to.
    pub bind_address: String,
    /// TCP port the SSH server binds to (Nextcloud convention: 2222).
    pub port: u16,
    /// Path to the persistent Ed25519 host key (auto-generated if missing).
    pub host_key_path: PathBuf,
}

impl Default for SshRsyncConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            bind_address: "0.0.0.0".to_string(),
            port: 2222,
            host_key_path: PathBuf::from("/data/ssh_host_ed25519_key"),
        }
    }
}

/// `[retention]` section.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RetentionConfig {
    /// Days after which a `user_archives` row may be purged.
    pub default_archive_days: u32,
    /// Days a soft-deleted entry stays in the trashbin before it is purged
    /// (lazy purge on trashbin access; matches Nextcloud's 30-day default).
    pub trashbin_retention_days: u32,
    /// D16: number of versions kept per file. Every WebDAV PUT overwrite
    /// snapshots the old content; the oldest snapshots beyond this count
    /// are evicted (bytes + quota). `0` disables versioning entirely.
    pub versions_per_file: u32,
    /// D16: total version storage is capped at this percentage of the free
    /// space on the data volume; the oldest versions overall are evicted
    /// first when it is exceeded. `0` disables the cap.
    pub versions_space_percent: u64,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            default_archive_days: 90,
            trashbin_retention_days: 30,
            versions_per_file: 30,
            versions_space_percent: 50,
        }
    }
}

/// Built-in log filter when neither `RUST_LOG` nor `[tracing].level` is
/// set: the application itself at `info`, noisy libraries at `warn`.
pub const DEFAULT_LOG_FILTER: &str = "my_jcloud=info,actix_web=warn,sqlx=warn";

/// `[tracing]` section.
///
/// Shapes the process-wide `tracing` subscriber (see `init_tracing` in
/// `src/main.rs`). The `RUST_LOG` environment variable, when set, overrides
/// [`TracingConfig::level`] — the quick operational lever (`systemctl edit`
/// or a compose `environment:` entry) without touching the config file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TracingConfig {
    /// Log verbosity as an EnvFilter directive string (RUST_LOG syntax):
    /// a bare level (`"info"`, `"debug"`, `"trace"`) or per-crate rules
    /// (`"my_jcloud=debug,actix_web=warn,sqlx=warn"`). Use `trace` for the
    /// most detail (request bodies, SQL bind values, WebDAV method traces).
    /// An invalid directive is reported at startup and falls back to
    /// [`DEFAULT_LOG_FILTER`] rather than failing the whole start.
    pub level: String,
    /// Log output format: `"pretty"` (human-readable, the default) or
    /// `"json"` (one JSON object per line — feed a log shipper). Unknown
    /// values fall back to `"pretty"` with a startup warning.
    pub format: String,
    /// Also append every log line to this file, in addition to stdout.
    /// Empty string (default) keeps logs on stdout only; the parent
    /// directory is created if missing. Useful when the process is not
    /// behind a log-collecting supervisor.
    pub log_file: String,
}

impl Default for TracingConfig {
    fn default() -> Self {
        Self {
            level: DEFAULT_LOG_FILTER.to_string(),
            format: "pretty".to_string(),
            log_file: String::new(),
        }
    }
}

/// `[branding]` section — Web UI identity and links.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BrandingConfig {
    /// Display name shown in the sidebar, page titles, and login screen.
    pub app_name: String,
    /// Optional project/source repository URL shown in the Web UI footer.
    pub github_url: String,
    /// Short subtitle shown under the app name in the login/shell chrome.
    pub tagline: String,
}

impl Default for BrandingConfig {
    fn default() -> Self {
        Self {
            app_name: "my-jcloud".to_string(),
            github_url: "https://github.com/jgtaylor/my-jcloud".to_string(),
            tagline: "Lightweight Cloud Storage".to_string(),
        }
    }
}

/// `[admin_logs]` section — in-app traffic/auth ring buffer & optional
/// external proxy log reader.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AdminLogsConfig {
    /// Enable the in-app SQLite request & auth telemetry middleware.
    pub enabled: bool,
    /// Days of telemetry rows to retain before background pruning.
    pub retention_days: u32,
    /// Hard upper bound on rows kept in `http_access_log` (oldest pruned first).
    pub max_rows: u64,
    /// Optional path to an external reverse-proxy or JSON log file (empty = disabled).
    pub external_log_path: String,
    /// Format of `external_log_path`: `"auto"`, `"caddy_json"`,
    /// `"apache_combined"`, or `"jcloud_json"`.
    pub external_log_format: String,
}

impl Default for AdminLogsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            retention_days: 30,
            max_rows: 250_000,
            external_log_path: String::new(),
            external_log_format: "auto".to_string(),
        }
    }
}

/// `[integrations]` section — Collabora Online (WOPI) & notification hooks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct IntegrationsConfig {
    /// Internal/reachable base URL of Collabora Online / CODE (e.g.
    /// `https://office.example.com` or `http://127.0.0.1:9980`). Empty =
    /// unconfigured.
    pub collabora_url: String,
    /// Optional browser-facing Collabora URL if different from
    /// `collabora_url` (defaults to `collabora_url` when empty).
    pub collabora_public_url: String,
    /// Master toggle for Collabora/WOPI editing.
    pub collabora_wopi_enabled: bool,
    /// HMAC-SHA256 signing secret for WOPI access tokens (auto-generated
    /// ephemeral key per boot if empty).
    pub collabora_wopi_secret: String,
    /// Allow self-signed TLS certs when fetching `/hosting/discovery` on a
    /// LAN Collabora instance.
    pub collabora_allow_insecure_tls: bool,
    /// Discovery XML cache TTL in seconds (default 300s).
    pub collabora_discovery_ttl_secs: u64,
    /// Optional webhook URL for admin user-notification fan-out (stub).
    pub notifications_webhook_url: String,
}

impl Default for IntegrationsConfig {
    fn default() -> Self {
        Self {
            collabora_url: String::new(),
            collabora_public_url: String::new(),
            collabora_wopi_enabled: false,
            collabora_wopi_secret: String::new(),
            collabora_allow_insecure_tls: false,
            collabora_discovery_ttl_secs: 300,
            notifications_webhook_url: String::new(),
        }
    }
}

impl AppConfig {
    /// Load configuration with the documented precedence chain.
    ///
    /// `--config <path>` (when provided) selects the TOML file explicitly;
    /// otherwise `/config/config.toml` is used if it exists (missing file is
    /// not an error). `MYJCLOUD_*` environment variables (e.g.
    /// `MYJCLOUD_SERVER__PORT=9000`) always take final precedence.
    ///
    /// # Errors
    ///
    /// `Err` when an explicitly requested config file does not exist, or when
    /// the merged TOML + environment values fail to deserialize into
    /// `AppConfig` (bad types or unknown keys).
    pub fn load(config_path: Option<&PathBuf>) -> Result<AppConfig> {
        let mut figment = Figment::from(Serialized::defaults(AppConfig::default()));

        let candidate = match config_path {
            Some(p) => Some(p.clone()),
            None => {
                let default = PathBuf::from("/config/config.toml");
                default.is_file().then_some(default)
            }
        };

        if let Some(path) = candidate {
            if path.is_file() {
                figment = figment.merge(Toml::file(&path));
            } else if config_path.is_some() {
                // An explicitly requested config file that does not exist is
                // a user error worth reporting; the implicit /config fallback
                // above is allowed to be missing.
                return Err(anyhow::Error::msg(format!(
                    "config file not found: {}",
                    path.display()
                )));
            }
        }

        // Environment overrides with `__` as the nesting separator:
        // MYJCLOUD_SERVER__PORT, MYJCLOUD_AUTH__PROXY_MODE, etc.
        figment = figment.merge(Env::prefixed("MYJCLOUD_").split("__"));

        let mut config: AppConfig = figment.extract()?;
        // A trailing slash in `external_url` leaks double slashes into every
        // generated URL: share links, OCS payloads and the Login Flow v2
        // poll response all format `{external_url}/...`, and the iOS client
        // stored the untrimmed value as its server URL after login. Trim it
        // once here — after the env overrides — so no call site has to
        // remember to.
        config.server.external_url = config.server.external_url.trim_end_matches('/').to_string();
        Ok(config)
    }

    /// Create required data directories if they do not exist:
    /// `<data_dir>`, `<data_dir>/db`, `<data_dir>/users`, `<data_dir>/archives`.
    ///
    /// # Errors
    ///
    /// `AppError::Io` when any directory (or a parent of one) cannot be
    /// created — typically permissions or a regular file blocking the path.
    pub fn ensure_data_dirs(&self) -> Result<()> {
        for dir in [
            self.server.data_dir.clone(),
            self.server.data_dir.join("db"),
            self.server.data_dir.join("users"),
            self.server.data_dir.join("archives"),
        ] {
            std::fs::create_dir_all(&dir)?;
        }
        Ok(())
    }
}

/// Ensure the server has an instance id for `<oc:id>` namespacing,
/// generating and persisting one when it is not configured.
///
/// Mirrors `auth::sessions::ensure_secret`: a configured
/// `[server] instance_id` wins; otherwise the value is loaded from
/// `<data_dir>/db/instance_id` (mode 0600), or generated as
/// `oc` + 10 lowercase alphanumerics on first startup.
///
/// The random tail must not itself contain `oc`: the iOS client's
/// `splitOcId` splits a stored `<oc:id>` on every `oc` and requires
/// exactly two parts — a second `oc` inside the tail would silently
/// break the album photo tap (`PhotosGridView`'s instanceId guard).
///
/// # Errors
///
/// `AppError::Io` when the id file's parent directory cannot be created
/// or the id file cannot be written. Reading an existing id file is
/// best-effort and never fails the call.
pub fn ensure_instance_id(config: &mut AppConfig) -> Result<(), AppError> {
    if !config.server.instance_id.trim().is_empty() {
        return Ok(());
    }

    let path = config.server.data_dir.join("db").join("instance_id");
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let trimmed = existing.trim().to_string();
        if !trimmed.is_empty() {
            config.server.instance_id = trimmed;
            return Ok(());
        }
    }

    let instance_id = loop {
        use rand::distr::{Alphanumeric, SampleString};
        let tail = Alphanumeric
            .sample_string(&mut rand::rng(), 10)
            .to_ascii_lowercase();
        if !tail.contains("oc") {
            break format!("oc{tail}");
        }
    };

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_instance_id_file(&path, &instance_id)?;
    tracing::info!("generated instance id {instance_id} at {}", path.display());
    config.server.instance_id = instance_id;
    Ok(())
}

#[cfg(unix)]
/// Write the instance id to `path` with mode 0600, matching the session
/// secret: the id identifies this server's file-id namespace and should
/// not be world-readable on multi-user hosts.
fn write_instance_id_file(path: &std::path::Path, value: &str) -> Result<(), AppError> {
    use std::{io::Write, os::unix::fs::PermissionsExt};
    let mut file = std::fs::File::create(path)?;
    file.write_all(value.as_bytes())?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
/// Write the instance id to `path`; Windows has no per-file permission
/// model here, so the value is written with default permissions.
fn write_instance_id_file(path: &std::path::Path, value: &str) -> Result<(), AppError> {
    std::fs::write(path, value)?;
    Ok(())
}

/// Extract an optional `--config <path>` argument from the process arguments.
///
/// Unknown arguments are ignored; the first `--config` (or `--config=<path>`)
/// wins. Returns `Ok(None)` when no config file was requested, and `Err` when
/// the flag is present but its value is missing or empty — a bare `--config`
/// used to fall back to the defaults silently, hiding a typo.
pub fn parse_config_arg(args: impl IntoIterator<Item = String>) -> Result<Option<PathBuf>> {
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--config" {
            return match args.next() {
                Some(value) => Ok(Some(PathBuf::from(value))),
                None => Err(anyhow::anyhow!("--config requires a path argument")),
            };
        }
        if let Some(rest) = arg.strip_prefix("--config=") {
            if rest.is_empty() {
                return Err(anyhow::anyhow!("--config requires a path argument"));
            }
            return Ok(Some(PathBuf::from(rest)));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The production `external_url` carried a trailing slash; consumers
    /// format `{external_url}/...`, so the loader must normalise it (the
    /// iOS Login Flow v2 poll response stored the untrimmed value as the
    /// client's server URL).
    #[test]
    fn external_url_trailing_slash_is_trimmed_on_load() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("my-jcloud-external-url-test.toml");
        std::fs::write(
            &path,
            "[server]\nexternal_url = \"https://cloud.example.com/\"\n",
        )
        .unwrap();

        let cfg = AppConfig::load(Some(&path)).expect("config loads");

        assert_eq!(cfg.server.external_url, "https://cloud.example.com");
    }

    /// `ensure_instance_id` generates a Nextcloud-shaped id (`oc` + 10
    /// lowercase alphanumerics), persists it to `<data_dir>/db/instance_id`
    /// (0600) and is idempotent across restarts. The tail must not contain
    /// `oc`: the iOS client's `splitOcId` requires a stored `<oc:id>` to
    /// split on `"oc"` into exactly two parts.
    #[test]
    fn ensure_instance_id_generates_persists_and_is_idempotent() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut cfg = AppConfig::default();
        cfg.server.data_dir = dir.path().to_path_buf();

        ensure_instance_id(&mut cfg).expect("ensure generates");
        let id = cfg.server.instance_id.clone();
        assert!(id.starts_with("oc"), "oc prefix: {id}");
        assert_eq!(id.len(), 12, "oc + 10 chars: {id}");
        assert_eq!(id.matches("oc").count(), 1, "single oc in id: {id}");
        assert!(
            id[2..]
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()),
            "lowercase alnum tail: {id}"
        );

        // Persisted 0600 next to the session secret.
        let path = dir.path().join("db").join("instance_id");
        assert_eq!(std::fs::read_to_string(&path).expect("id file").trim(), id);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)
                .expect("id stat")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "mode 0600: {mode:o}");
        }

        // Idempotent: a fresh config over the same data_dir reads the same
        // id back instead of generating another one.
        let mut cfg2 = AppConfig::default();
        cfg2.server.data_dir = dir.path().to_path_buf();
        ensure_instance_id(&mut cfg2).expect("ensure reloads");
        assert_eq!(cfg2.server.instance_id, id, "reads the persisted id");

        // A configured id wins and is never overwritten.
        let mut cfg3 = AppConfig::default();
        cfg3.server.data_dir = dir.path().to_path_buf();
        cfg3.server.instance_id = "ocpreset0000".to_string();
        ensure_instance_id(&mut cfg3).expect("ensure respects config");
        assert_eq!(cfg3.server.instance_id, "ocpreset0000");
    }
}
