# my-jcloud

A lightweight, high-performance, Nextcloud-compatible cloud storage server in
Rust. Zero-bloat file sync, WebDAV compatibility with the official Nextcloud
desktop/mobile clients, rsync-over-SSH, optional Caddy + Authelia SSO, and
clean single-binary delivery (all templates and migrations embedded).

- **Web UI:** server-rendered (askama) + HTMX + Alpine.js + Tailwind CSS
- **Files browser:** lazy-loaded **tree view** with a detail pane (metadata,
  sizes/timestamps, public share links), right-click context menu
  (download/edit/share/rename/delete), drag-and-drop upload of files **or
  whole folder trees** (structure recreated faithfully, timestamps preserved)
  with progress, an in-browser text editor, **inline media previews**
  (images, HTML5 video/audio players — no autoplay), and a **Trashbin**
  management page (tree view with restore / permanent delete / empty) — all
  driven by a small JSON API (`/files/tree`, `/files/meta`, `/files/trash`,
  see [`docs/reference/API_SPEC.md`](docs/reference/API_SPEC.md))
- **Storage:** filesystem as source of truth under `<data_dir>/users/<username>/files/`,
  SQLite (WAL) for metadata, ETags, file IDs, shares, and quotas
- **Sync:** WebDAV (`/remote.php/dav`) with Nextcloud Login Flow v2 app
  passwords, plus rsync-over-SSH on port 2222

## Authentication

my-jcloud supports **three independent auth channels**; it does not depend on
any single one of them:

1. **Reverse-proxy SSO (Caddy + Authelia, optional).** When
   `auth.proxy_mode = true` and the proxy injects `Remote-User` /
   `Remote-Email` / `Remote-Groups` headers, those identities are trusted and
   users are auto-provisioned (configurable). The `auth.admin_group` members
   receive the admin role.
2. **Local login (built-in fallback).** When no SSO headers are present, every
   web page redirects to a Nextcloud-style **login page** (`/login`). Passwords
   are stored as Argon2id hashes on the `users` row (`password_hash`) and a
   successful login issues an HMAC-signed session cookie (24 h, HttpOnly,
   revocable via logout / password change). While no user has a local password
   yet, the first login creates the administrator account (bootstrap mode).
   Passwords can be set/reset by admins in the Admin Console and changed by
   users under Settings.

**Admin Console user management** (admin role only): create users, set/reset
passwords, and **edit users** — display name, email (uniqueness-checked),
role (`admin`/`user`), status (`active`/`suspended`; suspend revokes sessions
immediately), and quota in GiB (blank = unlimited) — via the per-row Edit
button (`/admin/edit`). Demoting or suspending the last active admin is
blocked. Every change is audit-logged (`USER_EDIT` with an old→new diff).
Non-admin users can edit their own display name/email under Settings.
3. **App passwords (Nextcloud clients).** WebDAV/OCS clients authenticate with
   HTTP Basic using per-device app passwords generated through Nextcloud Login
   Flow v2 (`/index.php/login/v2`). The Login Flow browser step works with
   *either* SSO headers *or* the local login session.

Web-UI request resolution order: proxy headers → app-password Basic auth →
session cookie. Without any of these, all pages (`/files`, `/settings`,
`/admin`, …) redirect to `/login`.

> **Note:** running without Authelia is fully supported — the server simply
> shows its own login page. Running *with* Authelia keeps the existing SSO
> behavior; nothing changes for header-authenticated requests.

## Quick start

```sh
cargo run                      # serves http://localhost:8080
# open http://localhost:8080/ -> redirected to /files -> /login
# first login creates the admin account (bootstrap mode)
```

For a production-style stack (Caddy + Authelia + Podman Compose), see
[`deploy/README.md`](deploy/README.md).

## Configuration

`config.toml` (`--config <path>`, else `/config/config.toml`) plus
`MYJCLOUD_*` environment overrides. Key `[auth]` settings:

| Key | Default | Purpose |
| --- | --- | --- |
| `proxy_mode` | `false` | Trust `Remote-User` headers from Caddy + Authelia (set `true` explicitly when running behind the proxy; the shipped deploy configs do) |
| `auto_create_users` | `true` | Provision a `users` row on first header login |
| `default_quota_gb` | `25` | Quota applied to new users |
| `admin_group` | `jcloud-admins` | `Remote-Groups` members who become admins |
| `session_secret` | auto | HMAC key for session cookies (persisted to `<data_dir>/db/session_secret` when unset) |

See [`docs/reference/CONFIG_AND_PODMAN.md`](docs/reference/CONFIG_AND_PODMAN.md) for the full
reference and [`docs/reference/ARCHITECTURE.md`](docs/reference/ARCHITECTURE.md) for the system
design.

## Documentation

All project docs live under [`docs/`](docs/README.md) — see
[`docs/README.md`](docs/README.md) for the index, layout, and reading paths.
Current state: [`docs/STATUS.md`](docs/STATUS.md).

## Development

```sh
cargo check && cargo test      # 103 tests: unit + integration (web, dav, ssh, auth)
cargo run -- --config config.toml
```

### Debian package

The `debian/` directory builds a native Debian package:

```sh
dpkg-buildpackage -us -uc -b   # → ../my-jcloud_0.1.0-1_amd64.deb
```

Binary at `/usr/bin/my-jcloud`, configuration at `/etc/my-jcloud/config.toml`
(a dpkg conffile), all persistent state under `/var/lib/my-jcloud`, and a
systemd unit running as the `my-jcloud` system user. See
`debian/README.Debian` for the layout and usage notes.
