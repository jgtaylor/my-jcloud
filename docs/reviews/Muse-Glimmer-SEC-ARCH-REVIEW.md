# Security & Architecture Review — my-jcloud

> **Status:** REVIEW — frozen snapshot (2026-12-20). Do not edit;
> fixes are tracked in `docs/STATUS.md` and `docs/planning/`.

**Date:** 2026-12-20 · **Scope:** `src/`, `crates/jcloud-media/`, `migrations/`, `deploy/`, `templates/` (13.8k LOC Rust)
**Method:** Static code review only. No Rust toolchain was installed in the review environment, so no build, test run, or `cargo audit` was performed. The `@rust-review` skill's subagent/plugin harness was not installed, so its checklist (unsafe boundaries, panic-DoS, concurrency, async, FFI, input handling) was applied manually.

## Verdict

The architecture is sound in outline — domain-split modules, filesystem-as-truth with an SQLite index, zero `unsafe`, parameterized SQL throughout. But there are **two critical, independently exploitable path-handling flaws** that break the user jail (cross-user read and write), plus a default-on proxy-header trust model that becomes total compromise if port 8080 is ever reachable directly. The layout is clean at the top level but degrades inside a few very large files (see [Layout assessment](#layout-assessment)).

---

## What's genuinely good

- **Zero `unsafe`** in `src/`/`crates/` (only in tests). Production `unwrap()`s are essentially absent — only infallible `hmac` expects.
- **SQL is parameterized everywhere** (bound parameters; the one dynamic `IN (...)` builder in `tree_json` inserts only `?` placeholders).
- Argon2id for all passwords; HMAC-signed session cookies with revocation watermarks; owner-scoped app-password/share deletes and rotations; DAV username-vs-credential ownership checks.
- `sanitize_rel_path` on upload filenames; zip export skips symlinks; Caddy strips `Remote-*` headers on Nextcloud-client paths.
- Media parsers are carefully bounds-checked in the spots inspected (FLAC/RIFF/EBML/MP4 walkers guard every slice); `parse_range` is well-tested.

---

## Critical / High

### 1. 🔴 `/files/download` has no jail check — cross-user read + server-secret theft

`src/web/files.rs:164`: `root.join(&rel)` then streams the file. `rel` is percent-decoded **twice** (actix already decodes the query, then `percent_decode` runs again), with no `resolve_dir`/`..` check.

Any authenticated low-privilege user can read:

- `../../../db/session_secret` — the HMAC key for session cookies. Possession of it allows forging a session cookie for **any** user, including an admin.
- `../../../db/jcloud.db` (all users, hashes, shares), the SSH host key, or `../../<victim>/files/...` (any other user's files).

**Fix:** route through a corrected jail resolver (see #2) and apply it here first.

### 2. 🔴 `resolve_within` / `resolve_dir` are bypassable for non-existent paths

`src/webdav/storage.rs:67`, `src/web/files.rs:105`:

```rust
let canonical = candidate.canonicalize().unwrap_or_else(|_| candidate.clone());
if !canonical.starts_with(&root_canonical) { /* reject */ }
```

When `canonicalize()` fails (target doesn't exist yet), the **lexical** path is checked — and `Path::starts_with` is component-wise, so `root.join("../../victim/files/newfile")` passes: the first components match and `ParentDir` is just the next component. Existing targets *are* blocked, so this is a **create-new-entries-outside-the-jail** primitive, not an overwrite. It is exploitable via DAV `PUT`/`MKCOL` (followed by `create_dir_all(parent)` + `File::create`), `MOVE`/`COPY` destinations, web `upload`'s `dir`, and `mkdir`. A dangling symlink inside the jail also passes (canonicalize fails), then writes follow it outside.

**Fix:** reject `ParentDir`/`RootDir` components lexically *before* joining; canonicalize the **parent** (which must exist) and re-check the prefix; prefer `O_NOFOLLOW` / `symlink_metadata` checks at open time.

### 3. 🔴 `/files/delete` doesn't validate `name` — cross-user delete/theft

`src/web/files.rs:466`: `parent.join(&form.name)` with no `/` or `..` check, then `move_to_trash` **renames** the target. `name=../../<victim>/files/secret` (or `../../../db/jcloud.db`) moves the victim's file into the attacker's trashbin. DAV `DELETE` is protected by the existing-path case of finding #2; the web handler is not.

### 4. 🔴 Proxy-header trust is on by default, with no trusted-proxy check

`src/config/mod.rs:78` (`proxy_mode: true`), bind `0.0.0.0`, `auto_create_users: true`. `authenticate_from_headers` auto-provisions any `Remote-User`, and `Remote-Groups: jcloud-admins` ⇒ admin. If port 8080 is ever reachable directly (a `cargo run`, a published port, a Caddy misconfig), `curl -H 'Remote-User: x' -H 'Remote-Groups: jcloud-admins'` is instant admin. The shipped compose mitigates this only by not publishing 8080. An existing user's role is also never demoted when they're removed from the admin group.

**Fix:** default `proxy_mode = false`, or verify the peer is the proxy; strip `Remote-*` in the Caddy UI handler as defence-in-depth (it currently relies on `forward_auth` overwriting them).

### 5. 🔴 No username validation anywhere

Bootstrap login, header auto-create, and admin `create_user` accept any non-empty string. `users::provision_directories` and `user_root` join it straight onto the filesystem, so `../evil` as a username breaks the jail for that account and pollutes every path computation. One charset check at creation (`[A-Za-z0-9._-]`, rejecting `.`/`..`) fixes all three paths.

### 6. 🔴 rsync-over-SSH: `sh -c` + no flag allowlist

`src/ssh_rsync/mod.rs:123,282` — the only gate is `starts_with("rsync --server")`, then the re-quoted command runs under `sh -c`. The project's own `docs/reference/SSH_RSYNC_SPEC.md` §3 requires rejecting `--daemon/--config/--rsh/-e/--rsync-path/--temp-dir`, forcing `--safe-links`, and a quota pre-check — **none of these are implemented**. The jail rewrite is lexical-only (last non-dash token), so option-carried paths pass through, and all users share one UID with the DB and secrets in the same tree.

**Fix:** exec `rsync` directly with an argv allowlist, no shell.

### 7. 🔴 Stored XSS via inline file serving

`/files/download?inline=1` and DAV `GET` serve files with an extension-guessed MIME, no `Content-Disposition` guard, and **no CSP / `X-Content-Type-Options` anywhere**. An uploaded `evil.html` or `.svg` (both in the media-kind list) executes as the victim in the app origin when opened. Serve HTML/SVG as attachments, or add `Content-Security-Policy: sandbox`.

---

## Medium

- **Chunked-upload quota bypass** (`src/webdav/handlers.rs:1099`): staging PUTs check quota per-chunk with a fresh `written` counter; the assembly `MOVE` has no quota check at all and unconditionally credits `dest_size`.
- **Symlink loops**: `sync_subtree` (iterative, `metadata`-follows), `etag_of` (recursive), and `copy_tree` (recursive) all follow symlinked dirs. An rsync push with `--links` can plant a cycle → infinite loop / stack-overflow abort. `sync_subtree` also indexes files outside the root.
- **No rate limiting, lockout, or password policy** on `/login`, Basic auth, or share passwords (1-char passwords accepted; passwords are `.trim()`ed). Argon2 per attempt is a CPU-DoS amplifier. `login_flow_sessions` rows accumulate until the next unauthenticated start prunes them.
- **No CSRF tokens** — POSTs rely solely on `SameSite=Lax`; `GET /logout` is a state-changing GET.
- **Share unlock cookie stores the plaintext share password** (`src/web/share.rs:unlock_cookie_value`), and passwords are accepted via `?password=` (URL logs). Login Flow also stores the plaintext app password in the DB until polled.
- **Error leakage**: `AppError::error_response` returns `self.to_string()` as the JSON `message` for Database/Io/Internal variants — sqlx errors and absolute filesystem paths go to clients.
- **Resource exhaustion**: no payload size limits on Form/Payload/Multipart; `jcloud-media::gather()` reads whole files into RAM (the 1.1 GB MKV RAM spike is already documented in `PROJECT_STATUS.md`); the `THUMB_FLIGHTS` map grows unboundedly; heavy `std::fs` work runs on async workers.

---

## Low / expert notes

- `ocs::ocs_user` XML-escapes display name/email but not `id` (username) — XML injection if usernames were ever validated to exclude `<`.
- `login_flow::render_page` interpolates `display_name` into HTML unescaped.
- `templates/files.html:16` puts `{{ initial_dir }}` inside a JS string in `x-init`; HTML-entity decoding happens before Alpine evaluates it — a crafted `?dir=` link is a reflected-XSS vector. Needs a JS-context encoder.
- Bootstrap is check-then-create, non-transactional: two concurrent first logins with different names both become admins. Most multi-step mutations (PUT→index, MOVE→snapshot→reindex) similarly have crash/race windows, and quota checks read a stale `UserRow` snapshot.
- `capabilities_payload` uses a process-global `OnceLock` — first config wins (fine for one process, surprising in tests).

## Recommended fix order

1. Replace both jail helpers with a normalize-first resolver (reject `ParentDir`/`RootDir` lexically, canonicalize the parent, re-check prefix) and route **every** handler through it — `download`, `delete`, `mkdir` first.
2. Username charset validation at all creation paths.
3. `proxy_mode = false` by default + trusted-proxy peer check.
4. SSH: direct `rsync` argv, allowlisted flags, forced `--safe-links`.
5. CSP `sandbox` + attachment disposition for HTML/SVG; then quota check on chunked assembly, symlink-aware walks (`symlink_metadata` + depth cap), and login rate limiting.

---

## Layout assessment

**Verdict: yes — the layout makes sense and is clean at the top level.** The problems are inside a few oversized files and in docs drift, not in the overall structure.

### Shape of the project

```
my-jcloud/
├── Cargo.toml                  # workspace: root app + crates/jcloud-media (resolver 3, edition 2024)
├── src/
│   ├── main.rs / lib.rs        # wiring only; routing registered centrally
│   ├── config/  db/  error.rs  # cross-cutting plumbing
│   ├── auth/                   # users, passwords, sessions, app passwords, login flow, extractors
│   ├── web/                    # browser UI handlers (files, admin, share, settings, login, trashbin)
│   ├── webdav/                 # DAV handlers, storage/index, trashbin
│   ├── api/                    # OCS + status endpoints
│   └── ssh_rsync/              # rsync-over-SSH server
├── crates/jcloud-media/        # isolated media-format parsers (one documented exception to the single-binary rule)
├── templates/                  # flat, one file per page, `_`-prefixed partials
├── migrations/                 # 0001–0004, sequential, no gaps
├── deploy/                     # compose.yml, Caddyfile, Authelia, sample config, own README
├── docs/                       # specs + PROJECT_STATUS living log
├── scripts/ examples/ tests/   # test-env runner, hash_password example, integration tests by surface
└── Containerfile               # multi-stage build
```

### What is good

- **Domain-split `src/`** matches the `AGENTS.md` rules and the architecture doc; `main.rs`/`lib.rs` stay thin and routing is centralised, so the attack surface is enumerable in one place.
- **One isolated crate** (`jcloud-media`) with its own `Cargo.toml` and format-by-format modules (`id3.rs`, `mp4.rs`, `ebml.rs`, `exif.rs`) — the media parsing risk is contained away from the server.
- **Consistent naming** throughout (`my-jcloud` / `my_jcloud` / `jcloud-media` / `jcloud_media`), sequential migrations, flat templates with a `_partial` convention, and a self-contained `deploy/` with its own README.
- **`.gitignore` covers the junk** (`target/`, `data-*/`, `design/`, `.env`), and `Containerfile` is a proper multi-stage build.

### What is not clean

- **God-files.** `src/web/files.rs` is 2,162 lines (upload, tree, thumbnails, edit, metadata, share-adjacent logic all in one module) and `src/webdav/handlers.rs` is 1,249. `src/web/share.rs` (1,007), `src/web/admin.rs` (934) and `src/webdav/storage.rs` (897) are next; `storage.rs` in particular mixes five concerns — path jail, etags, index sync, quota accounting, and range parsing. `src/webdav/handlers.rs` + `storage.rs` + `trashbin.rs` read as one subsystem split by convenience, not by boundary. `tests/web_ui.rs` is likewise a single multi-thousand-line file.
- **Duplication / fuzzy boundaries.** There are **two** trashbin modules (`src/web/trashbin.rs` and `src/webdav/trashbin.rs`) for one feature; `src/web/mod.rs` mixes render helpers, the auth gate, and share listing; `src/auth/extractor.rs` is not just extractors (it also holds `authenticate_ui` / `authenticate_dav`). `src/ssh_rsync/mod.rs` (735 lines) is a single file holding server, bridge, jail rewrite, and host-key handling — acceptable today, split when next touched.
- **Root clutter (local only).** `data-test-20261219/`, `design/` (Stitch mockups) and `target/` sit in the working tree. All are gitignored, so the repo is clean — but `data-test-*` should be pruned periodically since it can hold a full copy of test data.
- **Missing project scaffolding.** No `.github/` CI (no automated `cargo test`/`clippy`/`fmt` on push), no `LICENSE`, no `CHANGELOG`, no `rustfmt.toml`/`clippy.toml`. For a single-binary project this is survivable, but CI is the cheapest quality gate available and its absence explains some of the drift below.
- **Docs overgrowth / drift.** Thirteen docs plus a large living log (`PROJECT_STATUS.md`). `README`, `ARCHITECTURE`, `FEATURE_TRIAGE`, `IMPLEMENTATION_ROADMAP`, and `PROJECT_STATUS` overlap substantially; `PROJECT_STATUS` itself says `FEATURE_TRIAGE` remains the authoritative spec for D/M items, yet its own header was stale (47/47 tests) against its body (85/85) at review time. Recommendation: freeze `IMPLEMENTATION_ROADMAP` as historical, keep `PROJECT_STATUS` as the status log only, and give `docs/` a one-page index so the authoritative doc for each question is unambiguous.

### Bottom line on layout

The skeleton is exactly what a small, single-binary Rust service should look like, and it is easy to navigate. The maintenance risk is concentration: if `files.rs` and `webdav/handlers.rs` keep growing, the path-jail and quota logic they contain will be harder to audit — which matters, given findings #1–#3 above all live in those two files. Splitting `files.rs` into `upload` / `tree` / `thumb` / `edit` modules and `storage.rs` into `jail` / `index` / `quota` is the highest-value refactor on the table.