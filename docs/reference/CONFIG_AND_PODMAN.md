# Configuration & Podman Deployment

> **Status:** REFERENCE · edit in place, keep in sync with code.
> **Authoritative for:** configuration keys, env overrides, and the container deployment.
> **Last verified:** 2026-12-29 · commit `82ee831` (main; D23 —
> `[retention].default_archive_days` documented in the sample config).
> Previous: 2026-12-29 · `8e74707` (main; D21 —
> `[server].lock_timeout_minutes` documented in the sample config).
> Previous: 2026-12-28 · `54fee9f` (main; web-UI overhaul —
> `[branding]`, `[admin_logs]`, `[integrations]` documented, Collabora/CODE
> guide added as §2b); commit `388b3e1` (main; docs-audit sync —
> Debian package section, Containerfile healthcheck, deploy-file table,
> `external_url` trailing-slash trim).

## 1. Container & Reverse Proxy Versions
- **Builder Image:** `docker.io/library/rust:1.99-slim-trixie`
- **Runtime Image:** `docker.io/library/debian:trixie-slim` (includes `rsync`, `ca-certificates`, `sqlite3`, `zstd`, `bash` — bash backs the image's `healthcheck.sh`)
- **Caddy:** `docker.io/library/caddy:2-alpine` (uses native `forward_auth` directive)
- **Authelia:** `ghcr.io/authelia/authelia:4.39.28`

## 2. Configuration Precedence
Settings are loaded via `figment` in the following order (later overrides earlier):
1. Built-in defaults
2. Configuration file (`/config/config.toml` or path via `--config`)
3. Environment variables prefixed with `MYJCLOUD_` (double underscore `__` for nested keys)

### Example `config.toml`

```toml
[server]
bind_address = "0.0.0.0"
port = 8080
# Trailing slashes are trimmed at load time (trim_end_matches('/'),
# src/config/mod.rs), so share/download URLs never double-slash.
external_url = "https://example.com"
data_dir = "/data"
# Version reported by /status.php and OCS capabilities (client feature gates
# compare it against their minimum-supported version).
version = "30.0.0.1"
# Default lifetime (minutes) applied to WebDAV LOCK requests that carry no
# Lock-Timeout of their own; -1 (default) = locks never expire (files_lock
# parity). A positive value makes new locks expire N minutes after creation.
# lock_timeout_minutes = -1

[auth]
# Trust Remote-User / Remote-Email / Remote-Groups from Caddy + Authelia.
# Optional: when headers are absent (no Authelia), my-jcloud falls back to
# its built-in login page (/login) with locally stored Argon2id passwords.
# The built-in default is false (the headers are trivially spoofable, so
# trusting them is only safe behind the reverse proxy) — a Caddy + Authelia
# deployment must set this to true explicitly, as this file does.
proxy_mode = true
auto_create_users = true
default_quota_gb = 25
admin_group = "jcloud-admins"
# HMAC key for local-login session cookies. When empty, a secret is generated
# on first start and persisted to <data_dir>/db/session_secret (mode 0600).
# session_secret = "..."

[ssh_rsync]
enabled = true
bind_address = "0.0.0.0"
port = 2222
host_key_path = "/data/ssh_host_ed25519_key"

[retention]
# Retention window for archived offboarded users (user_archives.retain_until);
# expired archives are purged by a lazy sweep on admin-page render (D23).
default_archive_days = 90
# Days a soft-deleted entry stays in the trashbin before it is purged
# (lazy purge on trashbin access; trashbin bytes count toward quota).
trashbin_retention_days = 30

[tracing]
# Log verbosity as an RUST_LOG-style filter string: a bare level
# ("info", "debug", "trace") or per-crate rules such as
# "my_jcloud=debug,actix_web=warn,sqlx=warn". The RUST_LOG environment
# variable overrides this when set. Invalid values fall back to the
# built-in default with a startup warning.
level = "my_jcloud=info,actix_web=warn,sqlx=warn"
# Log output format: "pretty" (human-readable, default) or "json"
# (one JSON object per line — feed a log shipper).
format = "pretty"
# Also append every log line to this file, in addition to stdout.
# Empty (default) keeps logs on stdout only; the parent directory is
# created if missing.
#log_file = "/data/log/my-jcloud.log"

[branding]
# Web UI identity: display name (sidebar, page titles, login screen),
# optional repository link shown in the footer, and the login/shell tagline.
app_name = "my-jcloud"
github_url = "https://github.com/jgtaylor/my-jcloud"
tagline = "Lightweight Cloud Storage"

[admin_logs]
# In-app telemetry behind Admin -> Log Analysis (/admin/logs).
# enabled = false disables the whole traffic/auth middleware — no
# http_access_log / auth_events rows are recorded at all.
enabled = true
# Days of telemetry rows kept before the background retention task prunes.
retention_days = 30
# Hard upper bound on http_access_log rows (oldest pruned first).
max_rows = 250000
# Optional external reverse-proxy/app log file folded into /admin/logs
# ("" = disabled). Formats: auto | caddy_json | apache_combined | jcloud_json.
#external_log_path = "/data/log/caddy.log"
#external_log_format = "auto"

[integrations]
# Collabora Online (WOPI) office editing ("Edit File" in the files UI).
# collabora_url = internal/reachable base URL of the Collabora/CODE server;
# empty = unconfigured (the UI greys "Edit File" out with a reason).
# collabora_public_url = browser-facing URL when it differs from collabora_url.
collabora_url = ""
collabora_public_url = ""
collabora_wopi_enabled = false
# HMAC-SHA256 secret signing WOPI access tokens; empty = ephemeral per-boot
# key (tokens then die on restart).
collabora_wopi_secret = ""
# Allow self-signed TLS when fetching /hosting/discovery (LAN CODE instances).
collabora_allow_insecure_tls = false
# Discovery XML cache TTL in seconds (an offline Collabora never slows /files).
collabora_discovery_ttl_secs = 300
# Optional webhook URL for admin notification fan-out (stub).
notifications_webhook_url = ""
```

### Equivalent Environment Variables
- `MYJCLOUD_SERVER__EXTERNAL_URL=https://example.com`
- `MYJCLOUD_AUTH__PROXY_MODE=true`
- `MYJCLOUD_AUTH__DEFAULT_QUOTA_GB=50`
- `MYJCLOUD_AUTH__SESSION_SECRET=<hex>` (auto-generated when unset)
- `MYJCLOUD_SSH_RSYNC__ENABLED=true`
- `MYJCLOUD_TRACING__LEVEL=my_jcloud=debug` (verbosity from the config file)
- `MYJCLOUD_ADMIN_LOGS__ENABLED=false` (disables the telemetry middleware)
- `MYJCLOUD_INTEGRATIONS__COLLABORA_URL=https://office.example.com`

The plain `RUST_LOG` environment variable (not a `MYJCLOUD_` variable)
overrides `[tracing].level` when set — the quick operational lever for a
one-off verbosity bump via `systemctl edit` or a compose `environment:`
entry. The subscriber is initialised after the config file is loaded, so
the `[tracing]` section shapes logging from the first line.

## 2a. Authentication channels

my-jcloud does not require Authelia; it supports it. Web-UI requests are
resolved in this order:

1. `Remote-User` headers (Caddy + Authelia) when `proxy_mode = true`.
2. HTTP Basic with a Nextcloud app password (scripted/curl access).
3. Local-login session cookie issued by `POST /login` (Argon2id password on
   `users.password_hash`; signed HMAC cookie, 24 h lifetime, revoked on
   logout and password changes).

When none resolves, every page redirects to `/login`. While no user has a
local password yet, the first successful login creates (or claims, for an
existing password-less account) the admin account (bootstrap mode). Admins
can set/reset user passwords and edit accounts in the Admin Console; users
can change their own password and profile under Settings.

## 2b. Branding, telemetry & Collabora Online

Three optional configuration sections ship with the web-UI overhaul; the
built-in defaults keep the UI branded "my-jcloud", telemetry enabled, and
Collabora unconfigured.

- **`[branding]`** — `app_name`, `tagline`, and `github_url` shape the Web
  UI chrome: sidebar/page titles, the login-card subtitle, and the footer
  repository link. Config-file only (not editable in the Admin UI).
- **`[admin_logs]`** — controls the in-app telemetry ring buffer behind
  Admin → Log Analysis (`/admin/logs`): `enabled` is a master switch
  (`false` disables the middleware entirely — no `http_access_log` /
  `auth_events` rows), `retention_days` / `max_rows` bound the background
  pruner, and `external_log_path` / `external_log_format` optionally fold a
  Caddy JSON / Apache combined / jcloud JSON access log into the same page.
  The write path never blocks a request — see
  `docs/reference/ARCHITECTURE.md` §7.
- **`[integrations]`** — Collabora Online (WOPI) editing for Office files
  ("Edit File" in the files UI and lightbox). Set `collabora_wopi_enabled =
  true` and `collabora_url` to the server's internal/reachable base URL.
  Run CODE alongside the stack, e.g.:

  ```sh
  podman run -d --name collabora -p 9980:9980 collabora/code
  ```

  then `collabora_url = "http://127.0.0.1:9980"` (or the LAN URL; set
  `collabora_allow_insecure_tls = true` for self-signed certs). The server
  fetches `/hosting/discovery` on a TTL cache (`collabora_discovery_ttl_secs`,
  default 300 s), so an offline Collabora never slows the files UI — while
  unconfigured or offline, "Edit File" stays greyed out with a
  server-computed reason. `collabora_wopi_secret` signs WOPI access tokens
  (HMAC-SHA256); when empty an ephemeral per-boot key is generated and
  tokens die on restart. Admins can also edit these settings at runtime
  under `/admin/integrations` (persisted to `admin_kv`); saving re-applies
  the live WOPI state immediately.

## 3. Podman Deployment (`Containerfile` & Quadlet)
- **Containerfile:** Multi-stage build compiling a release binary (`cargo build --release`) and copying it into `debian:trixie-slim` (with `rsync`, `ca-certificates`, `sqlite3`, `zstd`, and `bash` installed). A dependency-cache layer stubs the crate sources so code-only changes skip the compile. The runtime image carries `bash` + an embedded `healthcheck.sh` (podman `HEALTHCHECK`, `/dev/tcp` probe — no curl in slim). Runs as non-root UID `1000`.
- **Volume Mounts:**
  - `/data:/data:Z` (Persistent SQLite DB, user files, SSH host key, archives)
  - `/config/config.toml:/config/config.toml:ro,Z` (Optional config file)
- **Ports:**
  - `8080/tcp` (HTTP/WebDAV for Caddy reverse proxy)
  - `2222/tcp` (Rsync-over-SSH)

The image starts with built-in defaults when no config file is mounted;
`MYJCLOUD_*` environment variables override everything (the `Containerfile`
sets the sensible defaults for the container layout).

## 4. Local Development Pod (`deploy/dev/`)

Dev/testing only. Unlike the production stack, all three services run
in **one Podman pod** (shared network namespace; Caddy reaches
`127.0.0.1:8080` / `127.0.0.1:9091`, no internal DNS), driven by
[`deploy/dev/pod.sh`](../../deploy/dev/pod.sh) wrapping `podman-compose`
(`podman compose` / Docker Compose cannot create pods). Hostnames are
`jcloud.localhost` / `auth.jcloud.localhost` with Caddy `tls internal`
(install the local root CA once, else the browser rejects the certs;
bare `localhost` redirects to the app hostname), host ports `8443` and
`2222`, and distinct `*_dev_*` volumes. Start with
`sh deploy/dev/pod.sh up`; see
[`deploy/dev/README.md`](../../deploy/dev/README.md). The pod must keep
its infra container and publish host ports on the pod itself —
`podman-compose`'s default `--infra=false --share=` and its
always-on `--network=bridge` would isolate each container.

## 5. Full Stack: Caddy + Authelia (`deploy/`)

A complete reverse-proxy deployment lives in `deploy/`:

| File | Purpose |
| --- | --- |
| `deploy/compose.yml` | `my-jcloud` + `authelia` + `caddy` podman compose stack. |
| `deploy/Caddyfile` | App domain: SSO-protected web UI (`forward_auth`), Nextcloud client endpoints bypass it; separate vhost for the Authelia portal. |
| `deploy/authelia/config/configuration.yml` | Authelia server config (sessions, storage, ACL rules incl. the `jcloud-admins` gate on `/admin`). |
| `deploy/authelia_rules.yml` | Standalone reference copy of the Authelia ACL rules (the compose stack loads the copy embedded in `configuration.yml`; keep the two in sync). |
| `deploy/authelia/config/notification.txt` | Authelia notification template (empty placeholder shipped for the config to reference). |
| `deploy/authelia/config/users_database.yml` | Authelia users with Argon2id password hashes. |
| `deploy/my-jcloud/config.toml` | Optional app config (enables `proxy_mode`, which the built-in defaults leave off). |
| `deploy/README.md` | Quickstart + traffic-flow explanation. |

Quickstart:

```sh
# set your domains in deploy/compose.yml (JCLOUD_DOMAIN / JCLOUD_AUTH_DOMAIN)
# generate secrets: openssl rand -hex 32  (paste into configuration.yml)
# hash the admin password: cargo run --example hash_password -- 'password'
cd deploy && podman compose up -d --build
```

### Rootless Podman & bind mounts

Rootless podman maps the invoking host user to uid `0` inside the container
and the remaining container uids to the subuid range (see `/etc/subuid`).
The image runs as uid `1000` (`jcloud`), so a host directory owned by your
user, bind-mounted at `/data`, appears as `root:root` inside the container
and the `jcloud` process cannot write to it. Use:

- **named volumes** (what `compose.yml` uses) — podman manages ownership; or
- chown the host directory to the mapped uid (with the default
  `100000:65536` subuid range, container uid `1000` ↔ host uid `100999`):
  `sudo chown 100999:100999 /path/to/data`

### Publishing ports 80/443 rootlessly

Binding privileged ports requires
`sudo sysctl net.ipv4.ip_unprivileged_port_start=0` (or run the stack
rootful). Alternatively republish Caddy on `8080:80`/`8443:443` behind an
existing proxy.

### rsync-over-SSH

Port `2222` is published straight from the `my-jcloud` container (Caddy is
HTTP-only). Clients connect with `ssh -p 2222 <user>@host` using keys
registered in the web UI; see `docs/reference/SSH_RSYNC_SPEC.md`.

## 6. Debian Package (`debian/`)

The repo also ships a native Debian package (built via the debian-packaging
workflow; changelog head `my-jcloud (0.1.0-11)`):

- **Binary:** `/usr/bin/my-jcloud`; hardened systemd unit
  (`debian/my-jcloud.service`) running as the dedicated `my-jcloud` system
  user.
- **Config:** `debian/config.toml` installed as the conffile
  `/etc/my-jcloud/config.toml` — port `8080`, `[ssh_rsync]` port `2222`
  (host key `/var/lib/my-jcloud/ssh_host_ed25519_key`), `proxy_mode = false`
  (direct exposure; set `true` behind Caddy + Authelia),
  `default_quota_gb = 25`, `admin_group = "jcloud-admins"`, retention
  defaults (90-day archives, 30-day trashbin).
- **State:** `/var/lib/my-jcloud` (SQLite DB under `db/`, user files, SSH
  host key, archives).
- **Dependencies:** `Depends: rsync, adduser` (+ shlibs); `Recommends:
  sqlite3, zstd, ffmpeg` (ffmpeg backs video-frame thumbnails).

