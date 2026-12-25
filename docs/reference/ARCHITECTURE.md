# System Architecture: my-jcloud

> **Status:** REFERENCE · edit in place, keep in sync with code.
> **Authoritative for:** how the system is wired together (topology, protocols, data flow).
> **Last verified:** 2026-12-25 · commit `c198388` (main).

## 1. High-Level Topology
`my-jcloud` runs as a single rootless Podman container behind Caddy and Authelia.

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
Rather than compiling external plugins into Caddy or Authelia, `my-jcloud` integrates cleanly via standard reverse-proxy patterns and ships ready-to-use configuration modules (`deploy/caddy/` and `deploy/authelia/`):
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
   - Standard methods: `PROPFIND`, `GET`, `PUT`, `DELETE`, `MKCOL`, `COPY`, `MOVE`, `HEAD`.
   - Nextcloud custom XML properties: `{http://owncloud.org}id`, `{http://owncloud.org}permissions`, `{http://owncloud.org}size`, `{http://nextcloud.org}has-preview`, `{DAV:}getetag`, `{DAV:}getlastmodified`.
   - Chunked Uploads (`/remote.php/dav/uploads/{user}/{upload_id}/*`): Required by Nextcloud desktop/mobile clients for large files.

## 4. Rsync-over-SSH Capability
- Runs an embedded, lightweight SSH server (`russh`) on port `2222` (configurable) inside the Actix/Tokio runtime, spawning the container's native `rsync --server` binary over stdio.
- **Security & Isolation:** Users authenticate via SSH public keys managed in the `my-jcloud` web UI.
- **Command Restriction:** Only `rsync --server` commands are permitted. All paths are chrooted/jailed strictly to `/data/users/<username>/files/`.
- **Sync Reconciliation:** Upon rsync completion, a post-transfer hook triggers a lightweight directory scan for that user to update SQLite ETags and file IDs so Nextcloud WebDAV clients immediately detect changes made via rsync.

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
│       └── trashbin/           # Soft-deleted files (optional retention)
└── archives/
    └── <username>_<ts>.tar.zst # Off-boarded user archives
```

## 6. Repository Layout (Workspace)

The repo is a Cargo workspace rooted at the `my-jcloud` package (the binary),
plus one library member:

```text
my-jcloud/
├── Cargo.toml                  # workspace manifest + [workspace.dependencies]
├── src/                        # the my-jcloud binary crate (api/, webdav/,
│                               #   admin/, auth/, db/, ssh_rsync/, config/, web/)
├── crates/
│   └── jcloud-media/           # media metadata extraction (EXIF/ID3/MP4/
│                               #   EBML/RIFF/FLAC), no ffmpeg — see
│                               #   docs/reference/MEDIA_CRATE.md
├── templates/ migrations/      # askama templates + SQLite migrations (embedded)
└── deploy/ Containerfile       # Caddy/Authelia config + multi-stage build
```

`jcloud-media` is the sole module that owns file-format knowledge: metadata
extraction (`gather`), cover-art lookup (`cover_art`), media-kind
classification (`media_kind`), and duration-string parsing
(`parse_duration_secs`). The app crate consumes it through those four
functions plus `MetaEntry`; it holds no HTTP, database, or auth concerns.
Everything still links into the single `target/release/my-jcloud` binary —
the workspace split is a source-organization boundary, not a deployment one.

