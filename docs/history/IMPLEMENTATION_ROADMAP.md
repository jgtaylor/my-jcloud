# Implementation Roadmap (frozen)

> **Status:** FROZEN — executed; see `docs/history/PROJECT_STATUS.md` §2.1.
> Kept as a record of the original phase sequence.

---

Follow this phased sequence when prompting OpenCode in your terminal:

* **Phase 1: Project Scaffolding & Config**
  * *Goal:* Initialize `Cargo.toml` dependencies (`actix-web`, `sqlx`, `tokio`, `figment`, `serde`, `argon2`, `askama`, `rust-embed`, `dav-server`), set up `config.toml` + env var loading, SQLite connection pool with embedded migrations, and `/status.php`.
* **Phase 2: Auth & Caddy/Authelia Middleware**
  * *Goal:* Build the Actix extractor for `Remote-User` headers (Web UI) and Basic Auth against `app_passwords` (WebDAV), plus Nextcloud Login Flow v2 (`/index.php/login/v2` and `/poll`).
* **Phase 3: Core WebDAV & Nextcloud Client Sync**
  * *Goal:* Implement `/remote.php/dav/files/{user}` (`PROPFIND`, `GET`, `PUT`, `DELETE`, `MKCOL`, `MOVE`, `COPY`), Nextcloud XML properties (`oc:id`, `oc:permissions`, `getetag`), chunked uploads, and `/ocs/v2.php/cloud/capabilities`. Test with the official Nextcloud Desktop client.
* **Phase 4: Web Frontend & Management Suite**
  * *Goal:* Build the Tailwind + HTMX + Askama web UI: File browser (upload, download, folder creation, share links), User settings (generate App Passwords, manage SSH keys), and Admin Dashboard (user onboarding, quota upgrades, disk re-indexing, off-boarding/archiving).
* **Phase 5: Rsync-over-SSH Module**
  * *Goal:* Implement the embedded SSH server (`russh`) on port 2222 authenticating against `ssh_keys`, restricting execution to `rsync --server` inside `/data/users/<user>/files`, and triggering metadata re-indexing on disconnect.
* **Phase 6: Podman Container & Reverse Proxy Templates**
  * *Goal:* Generate the multi-stage `Containerfile`, `podman-compose.yml` / Quadlet `.container` unit, and copy-pasteable `Caddyfile` + Authelia access control rules.

