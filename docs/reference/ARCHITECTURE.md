# System Architecture: my-jcloud

> **Status:** REFERENCE · edit in place, keep in sync with code.
> **Authoritative for:** how the system is wired together (topology, protocols, data flow).
> **Last verified:** 2026-12-28 · commit `54fee9f` (main; web-UI overhaul —
> telemetry/admin-analytics pipeline documented as §7, workspace layout §6
> updated for `telemetry/`, `wopi/`, and `templates/partials/`). Previous:
> commit `f03b76e` (main; per-user thumbnail cache — §5 data tree updated).

## 1. High-Level Topology
`my-jcloud` runs as a single rootless Podman container behind Caddy and Authelia.
It can equally run as a native Debian package (`/usr/bin/my-jcloud`, hardened
systemd unit, state in `/var/lib/my-jcloud` — see
`docs/reference/CONFIG_AND_PODMAN.md` §6); the topology below is unchanged.

```text
[Nextcloud Desktop/Mobile] ──(HTTPS + Basic Auth/App Token)──┐
[Web Browser]              ──(HTTPS + Authelia Session)──────┼──► [Caddy Reverse Proxy]
                                                             │         │ (ForwardAuth)
                                                             │         ▼
                                                             │    [Authelia SSO]
                                                             │         │
                                                             ▼         ▼
                                                      [my-jcloud Container]
                                                       ├── Actix-Web (Port 8080)
                                                       ├── Embedded SSH/Rsync (Port 2222)
                                                       ├── SQLite (WAL) (/data/db/jcloud.db)
                                                       └── Storage (/data/users/<user>/files)
```

## 2. Caddy & Authelia Integration Strategy
Rather than compiling external plugins into Caddy or Authelia, `my-jcloud` integrates cleanly via standard reverse-proxy patterns and ships ready-to-use configuration modules (`deploy/Caddyfile` and `deploy/authelia/`):
- **Web UI (`/` and `/admin/*`):** Protected by Caddy's `forward_auth` pointing to Authelia. Authelia injects `Remote-User`, `Remote-Email`, and `Remote-Groups`. `my-jcloud` auto-provisions or maps the user on login.
- **Authelia-optional fallback:** Authelia is supported but not required. When no `Remote-User` headers arrive (Authelia down, or a direct connection), the web UI serves its own Nextcloud-style login page at `/login`: passwords are Argon2id-hashed on the `users` row (`password_hash`), and successful logins issue an HMAC-signed session cookie (`auth.session_secret`, persisted under `<data_dir>/db/session_secret`). All pages require SSO headers *or* a local session; otherwise they redirect to `/login`. While no local password exists, the first login bootstraps the admin account.
- **Files browser JSON API:** the All Files page is a client-rendered shell; its tree view, detail pane, context menu, drag-and-drop upload, and in-browser editor talk to a small JSON API under `/files/*` (`/files/tree`, `/files/meta`, `/files/edit`, `/files/share`, `/files/share-delete`, plus JSON-mode responses from the existing mkdir/delete/upload/share forms via `Accept: application/json`) — full contracts in `docs/reference/API_SPEC.md`.
- **Nextcloud Client Endpoints (`/remote.php/*`, `/ocs/*`, `/index.php/login/v2`):** Bypass Authelia's interactive browser login in Caddy. Authentication is handled natively by `my-jcloud` using Nextcloud's **Login Flow v2**, where the user authenticates once in their browser (via Authelia *or* the built-in login page) and grants an **App Password** to their client.

## 3. Nextcloud Protocol Compatibility ("Cloud Storage Role")
To support official Nextcloud desktop/mobile clients without full Nextcloud bloat, `my-jcloud` implements:
1. **Discovery & Capabilities:**
   - `GET /status.php` (returns version, installed status, maintenance mode)
   - `GET /ocs/v1.php/cloud/capabilities` & `ocs/v2.php/cloud/capabilities`
   - `GET /ocs/v2.php/cloud/user`
2. **Authentication (Login Flow v2):**
   - `POST /index.php/login/v2` (generates poll token + login URL)
   - `POST /index.php/login/v2/poll` (returns server URL, loginName, appPassword)
3. **WebDAV Storage Engine (`/remote.php/dav/files/{user}/*`):**
   - Standard methods: `PROPFIND`, `GET`, `PUT`, `DELETE`, `MKCOL`, `COPY`, `MOVE`, `HEAD`, `PROPPATCH` (toggles `oc:favorite`); `SEARCH`/`REPORT` (`d:basicsearch`, `oc:search-files`, `oc:filter-files`) answered from the index (`src/webdav/reports.rs`). Full inventory: `docs/reference/API_SPEC.md` §4.
   - Nextcloud custom XML properties: `{http://owncloud.org/ns}id`, `{http://owncloud.org/ns}permissions`, `{http://owncloud.org/ns}size`, `{http://nextcloud.org/ns}has-preview`, `{DAV:}getetag`, `{DAV:}getlastmodified`.
   - Chunked Uploads (`/remote.php/dav/uploads/{user}/{upload_id}/*`): Required by Nextcloud desktop/mobile clients for large files.

## 4. Rsync-over-SSH Capability
- Runs an embedded, lightweight SSH server (`russh`) on port `2222` (configurable) inside the Actix/Tokio runtime, spawning the container's native `rsync --server` binary over stdio.
- **Security & Isolation:** Users authenticate via SSH public keys managed in the `my-jcloud` web UI.
- **Command Restriction:** Only `rsync --server` commands are permitted. All paths are chrooted/jailed strictly to `/data/users/<username>/files/`.
- **Sync Reconciliation:** When the SSH connection that bridged the transfer goes away (independent of the transfer's exit status), a background task re-indexes the user's tree — prune stale rows, rebuild ETags/sizes, restore the share snapshot, recompute quota — so Nextcloud WebDAV clients immediately detect changes made via rsync (`impl Drop for RsyncHandler`, `src/ssh_rsync/mod.rs`).

## 5. Directory Structure on Disk

```text
/data/
├── db/
│   └── jcloud.db               # SQLite database
├── ssh_host_ed25519_key        # Auto-generated persistent SSH host key
├── users/
│   └── <username>/
│       ├── files/              # Active user files (WebDAV & Rsync root)
│       ├── uploads/            # Temporary chunks for WebDAV chunked uploads
│       ├── trashbin/           # Soft-deleted files (optional retention)
│       └── thumbs/             # Per-user thumbnail + gather sidecar cache
└── archives/
    └── <username>-<ts>.tar.zstd # Admin-archive user trees (zstd tarballs)
```

## 6. Repository Layout (Workspace)

The repo is a Cargo workspace rooted at the `my-jcloud` package (the binary),
plus one library member:

```text
my-jcloud/
├── Cargo.toml                  # workspace manifest + [workspace.dependencies]
├── src/                        # the my-jcloud binary crate (api/, auth/,
│                               #   config/, db/, ssh_rsync/, telemetry/,
│                               #   web/, webdav/, wopi/)
├── crates/
│   └── jcloud-media/           # media metadata extraction (EXIF/ID3/MP4/
│                               #   EBML/RIFF/FLAC), no ffmpeg — see
│                               #   docs/reference/MEDIA_CRATE.md
├── templates/ migrations/      # askama templates (web UI shell composed
│                               #   from templates/partials/ includes) +
│                               #   SQLite migrations (embedded)
└── deploy/ Containerfile       # Caddy/Authelia config + multi-stage build
```

`jcloud-media` is the sole module that owns file-format knowledge: metadata
extraction (`gather`), cover-art lookup (`cover_art`), media-kind
classification (`media_kind`), and duration-string parsing
(`parse_duration_secs`). The app crate consumes it through those four
functions plus `MetaEntry`; it holds no HTTP, database, or auth concerns.
Everything still links into the single `target/release/my-jcloud` binary —
the workspace split is a source-organization boundary, not a deployment one.

## 7. In-App Telemetry & Admin Analytics

The Admin Console (`src/web/admin/`: users, groups, logs, notifications,
integrations) is backed by an in-app telemetry pipeline (`src/telemetry/`):

- **The write path never blocks a request.** `TrafficTelemetry`
  (`src/telemetry/middleware.rs`) classifies each request (traffic class +
  attack tag, `classifier.rs`) and enqueues it on a bounded
  `mpsc::channel(4096)` via `try_send` — under a scanner flood the queue
  drops rather than slowing the request path. A background writer batches
  inserts (≤ 200 rows / 500 ms) into `http_access_log` and `auth_events`
  (migration 0011 — `docs/reference/DATABASE_SCHEMA.md` §4); a retention
  pruner enforces `[admin_logs]` `retention_days` / `max_rows`.
- **Master switch & graceful degradation.** `[admin_logs] enabled = false`
  disables the middleware entirely (checked per request, because
  `App::wrap` consumes the app builder). Auth-event recording is a silent
  no-op when no telemetry handle is registered, so test harnesses and
  minimal deployments never fail on telemetry.
- **Auth events.** The auth extractors (`src/auth/extractor.rs`), login
  submit (`src/web/login.rs`), and plaintext share unlock
  (`src/web/share.rs`) record `success` / `failure` / `rate_limited` rows
  per channel (`web_login`, `webdav_basic`, `share_unlock`, …); `detail`
  never contains secrets. Cookie-bearer share continuations are not
  recorded — only explicit unlocks.
- **External logs.** `admin_logs.external_log_path` optionally folds a
  Caddy JSON / Apache combined / jcloud JSON access log into `/admin/logs`
  (`external_logs.rs`); an unreadable path degrades to an inline notice
  rather than a 500.
- **WOPI / Collabora.** `src/wopi/` implements the WOPI endpoints
  (`/wopi/files/*`) with HMAC-signed access tokens, a TTL-cached
  `/hosting/discovery` snapshot, and `wopi_locks` document locks; the
  Admin integrations page (`/admin/integrations`) edits the settings live
  (persisted to `admin_kv`, applied via `WopiState::refresh_now`).
- **Help center & shell.** `GET /help` (`src/web/help.rs`,
  `templates/help.html`) renders the in-app documentation; the Web UI shell
  is composed from `templates/partials/` includes (topbar, sidebar, files
  panes, lightbox, image editor).

