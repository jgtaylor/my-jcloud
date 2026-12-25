# AGENTS.md - my-jcloud Development Guidelines

## Project Overview
`my-jcloud` is a lightweight, high-performance Nextcloud-compatible cloud storage server written in Rust. It prioritizes zero-bloat file sync, WebDAV compatibility with official Nextcloud desktop/mobile clients, rsync-over-SSH support, and clean integration with Caddy and Authelia.

## Architectural Rules
1. **Single Binary Delivery:** All static assets, HTML templates, and SQLite migrations must be embedded into the final Rust binary.
2. **Filesystem as Source of Truth (with DB Indexing):** User files live on disk under `<DATA_DIR>/users/<username>/files/`. SQLite tracks metadata, ETags, file IDs (`oc:fileid`), shares, and user quotas.
3. **Authentication Modes:**
   - **Browser/Admin UI:** Trust reverse-proxy headers (`Remote-User`, `Remote-Groups`, `Remote-Email`) injected by Caddy + Authelia when `auth.proxy_mode = true`.
   - **Nextcloud Sync Clients (WebDAV):** Support Nextcloud Login Flow v2 (`/index.php/login/v2`) generating per-device App Passwords (stored as Argon2 hashes in SQLite) so desktop/mobile clients work seamlessly behind Authelia.
4. **Error Handling:** Use `thiserror` for domain errors and `anyhow` for application startup. Never `.unwrap()` in request handlers.
5. **Database Discipline:** Always enable `PRAGMA journal_mode = WAL;` and `PRAGMA foreign_keys = ON;` on SQLite connection pool initialization.

## Coding Workflow for OpenCode
- Before writing new endpoints, check `docs/reference/API_SPEC.md` for required Nextcloud XML/JSON schemas.
- Run `cargo check` and `cargo test` after implementing each module.
- Keep modules cleanly separated under `src/`: `api/`, `auth/`, `config/`, `db/`, `ssh_rsync/`, `web/` (web UI; the admin UI lives in `web/admin.rs`), `webdav/`.
- **Workspace exception:** `crates/jcloud-media/` is a workspace member library that owns all media file-format knowledge (EXIF/ID3/MP4/EBML/RIFF/FLAC parsing, media-kind classification). Format logic belongs there — not in `src/` — and is consumed only through its five public items (`MetaEntry`, `media_kind`, `gather`, `cover_art`, `parse_duration_secs`). See `docs/reference/MEDIA_CRATE.md`. The single-binary delivery rule still holds: workspace members link statically into `target/release/my-jcloud`.

## Commit-hash convention (new, 2026-12-23)

Every completion claim in `docs/STATUS.md` and `docs/planning/*` must cite the commit that delivered it (e.g. "fixed — `c255f5a`"); every open claim must cite the hash the tree was at when the claim was last verified. Two drift classes then become cheap to detect and repair:

- A **"done" claim with no hash** (or a hash whose tree lacks the work) is unverifiable — check `git show <hash> --stat` / `git log <hash>..HEAD`.  - An **"open" claim whose cited hash is behind HEAD** is stale by construction — `git log <hash>..HEAD --oneline -- <relevant paths>` gives exactly what changed since the claim, and the snapshot gets re-synced in the same pass.

This extends the existing "Last verified: date + commit" rule for reference docs to *every* status claim. The 2026-12-23 audit suite found the docs calling committed work "uncommitted" in five places precisely because bare prose drifts faster than hashes; from now on the hash is the claim.


## Current Stable Tech Stack
- **Language:** Rust (Edition 2024)
  - **Rust Toolchain:** Rust `1.99+` (MSRV `1.89.0`), **Edition 2024** [1.2.1, 2.4.1, 2.4.3]
  - **Web Framework:** `actix-web` `4.23.0` + `tokio` `1.54.2` [1.2.3, 3.2.3]
  - **Frontend:** Server-side rendered templates (`askama`) + `HTMX` + `Alpine.js` + `Tailwind CSS` (templates embedded into the binary by `askama`; `sqlx::migrate!` embeds migrations — no `rust-embed` dependency)
    - **Templating:** `askama` `0.16.1` [1.5.1]
    - **Frontend (No-Bundler):** `HTMX` `2.0.4`, `Alpine.js` `3.17.6` (CDN tags in `templates/base.html`), `Tailwind CSS` 4.x via the unpinned browser CDN `@tailwindcss/browser@4` [2.5.1, 2.5.2, 2.5.3, 3.5.2]
- **Database:** SQLite via `sqlx` `0.9.1` (compile-time checked queries, WAL mode enabled) [1.3.2]
- **WebDAV:** Custom Actix handlers (no `dav-server` dependency) adapted for Nextcloud XML namespaces (`oc:`, `nc:`) [1.4.1]
- **Configuration:** `figment` crate supporting `config.toml` + `MYJCLOUD_*` environment variable overrides
- **SSH / Rsync Server:** `russh` `0.65.4` (embedded SSH server on port 2222) [2.2.1]
- **Auth & Config:** `argon2` `0.6.0` (Argon2id hashing), `figment` `0.10.19` (`config.toml` + `MYJCLOUD_*` env overrides) [2.3.1, 3.4.1]
  - **Reverse Proxy & SSO:** Caddy `2.x` + Authelia `4.39.28` [3.6.1, 3.6.2]
- **Container Runtime:** Rootless Podman (Multi-stage `Containerfile` using `rust:1.99-slim-trixie` -> `debian:trixie-slim`)
- **Debian Versioned Package:** Debian package build using the skill debian-packaging (available in `~/.agents/skills/debian-packaging`)

## Important Crate Notes for OpenCode
- **SQLx `0.9.x` API:** Note that `sqlx 0.9` uses `sqlx::raw_sql("<SQL>").execute(...)` for raw execution and requires `SqlSafeStr` for `query*()` functions [1.3.4].
- **Actix-Web `4.23` MSRV:** Requires Rust `1.89.0` or newer [1.2.1, 1.2.3]. Use Edition 2024 syntax (`let` chains, async closures) freely [2.4.1, 2.4.3].
- **Tailwind CSS 4.x (browser CDN):** unpinned `@tailwindcss/browser@4`; CSS-first configuration via the `<style type="text/tailwindcss">` block in `templates/base.html` rather than legacy `tailwind.config.js`.
