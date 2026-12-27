# AGENTS.md — my-jcloud Development Guidelines

## Project Overview
`my-jcloud` is a lightweight, Nextcloud-compatible cloud storage server in Rust: zero-bloat WebDAV sync, official desktop/mobile client compatibility, rsync-over-SSH, optional Caddy + Authelia SSO, and single-binary delivery.

## Architectural Rules
1. **Single Binary Delivery:** All static assets, Askama templates (`templates/`), and SQLite migrations (`migrations/`) must embed into `target/release/my-jcloud`. No `rust-embed` dependency.
2. **Filesystem as Source of Truth (with DB Indexing):** User files live under `<DATA_DIR>/users/<username>/files/`. SQLite tracks metadata, ETags, `oc:fileid`, shares, albums, trashbin, and quotas.
3. **Authentication Modes:**
   - **Web UI / Admin:** Trust `Remote-User`, `Remote-Groups`, `Remote-Email` only when `auth.proxy_mode = true`; otherwise use local Argon2id login (`/login`) + HMAC session cookies.
   - **WebDAV / OCS Clients:** Nextcloud Login Flow v2 (`/index.php/login/v2`) mints per-device App Passwords (Argon2id hashes in SQLite).
4. **Error & Lint Discipline:** Use `thiserror` (`AppError`) for domain errors and `anyhow` for startup only. Never `.unwrap()` in request handlers. `#![warn(missing_docs)]` is active on `src/lib.rs` — every new `pub` item needs `///` docs.
5. **Database Discipline:** Pool init enables `PRAGMA journal_mode = WAL;`, `PRAGMA synchronous = NORMAL;`, `PRAGMA foreign_keys = ON;`, and `PRAGMA busy_timeout = 5000;`.
   - Uses `sqlx` `0.9` runtime queries (`sqlx::query` / `sqlx::query_as`, `sqlx::raw_sql`, `SqlSafeStr`) — **no** `query!` macros and **no** `.sqlx` offline cache (adding migrations does not require `cargo sqlx prepare`).

## Site Local Instructions
- When `/plan` is invoked, always delegate the read-only planning task to the `plan` delegation route (`gemini-4-neon`) and save the resulting plan to `.hermes/plans/`.


## Repository Layout & Boundaries
- `src/` modules: `api/` (incl. `api/apps/`), `auth/`, `config/`, `db/`, `ssh_rsync/`, `web/` (`admin.rs`, `files/{upload,thumbs,editor,api,actions,media,shares}.rs`, `login.rs`, `settings.rs`, `share.rs`, `trashbin.rs`, `zip.rs`), `webdav/` (`handlers.rs`, `storage.rs`, `albums.rs`, `reports.rs`, `proppatch.rs`, `trashbin.rs`).
- **Workspace exception (`crates/jcloud-media/`):** Owns all media format parsing (EXIF/ID3/MP4/EBML/RIFF/FLAC/HEIC) and media classification. Format logic belongs here — never in `src/` — and is consumed solely via the public exports in `crates/jcloud-media/src/lib.rs` (`MetaEntry`, `media_kind`, `gather`, `cover_art`, `parse_duration_secs`, `duration_secs`, `decode_image`). See `docs/reference/MEDIA_CRATE.md`.
- **Frontend (No Bundler):** Askama SSR + HTMX + Alpine.js + Tailwind CSS v4 via unpinned `@tailwindcss/browser@4` configured in `<style type="text/tailwindcss">` inside `templates/base.html` (no `tailwind.config.js`). Note: never name an Alpine `x-data` helper `init` alongside `x-init` (Alpine 3 auto-runs `init()`, causing double execution).
- **Editions & Dependencies:** Rust Edition 2024; exact crate versions live in `Cargo.toml` / `Cargo.lock` (do not duplicate versions in docs). Custom Actix WebDAV handlers (no `dav-server`); `figment` for `config.toml` + `MYJCLOUD_*` env overrides.

## Verification Gate (Run Before Every Commit)
Plain `cargo test` skips `crates/jcloud-media/`. Always run the workspace gate:

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
```

## Documentation & Git Workflow
- **Doc loading budget:** For normal tasks, read `AGENTS.md` → `docs/STATUS.md` → the relevant `docs/reference/*.md` (e.g., `docs/reference/API_SPEC.md` before changing endpoints). **Do not read `docs/history/*` or `docs/reviews/*`** unless tracing a historical regression or explicitly auditing. Use `scritps/check-docs.sh` for verifying your modifications are compliant with the rules.
- **Immutability:** Never edit `docs/reviews/*` or rewrite older entries in `docs/history/*`.
- **Commit-hash convention:** Every status or completion claim in `docs/STATUS.md` and `docs/planning/*` must cite its delivery commit hash (e.g., `fixed — c255f5a`), and open claims must cite the hash last verified. Reference doc changes must bump `Last verified:` in the same commit.
- **Safety & Git guardrails:**
  - Stage explicitly by pathspec (`git commit -m "..." -- <paths>`). Never `git add -A`, and never push unless explicitly instructed.
  - Do not modify `debian/changelog` or deploy unless asked. Debian packaging uses the `debian-packaging` skill (`~/.agents/skills/debian-packaging`).
  - Production (`ssh jgtaylor@cloud1.lan`, DB `/var/lib/my-jcloud/db/jcloud.db`) is **read-only** unless explicitly authorized to deploy/restart.

