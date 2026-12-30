# STATUS — my-jcloud snapshot

> Living snapshot (≤ 100 lines). Last verified: 2026-12-30 · commit `ce7c632`
> — **0.1.0-37 (tar.gz directory downloads) gated 307/0/1 + packaged;
> production is 0.1.0-36, 0.1.0-37 deploy pending**. History:
> `history/PROJECT_STATUS.md`, `history/plans/`, `history/reviews/`.

## Release & production

- **Production (cloud1.lan): 0.1.0-36** — deployed 2026-12-30 (code `e8608da`,
  packaging `659fd74`): directory details in the file inspector, on top of the
  0.1.0-35 re-index optimisation. Battery green: `dpkg -i` 0.1.0-35 → 0.1.0-36
  (`--force-confold`; site config preserved, md5 `9ac8cb5a…` verified); service
  active; `status.php` 200; 8080 + 2222 up; deployed binary md5 `965dfc95…` ==
  the 0.1.0-36 binary in the .deb; journal clean; external HTTPS 200. Prior
  batteries in `history/PROJECT_STATUS.md`. Prod `proxy_mode = false`:
  browser/admin UI uses session login; direct-header 302-to-`/login` and
  Basic-only WebDAV are the expected posture.
- Desktop client (mirall 35.0.7daily) syncing against production; iOS
  compatibility preserved (WebDAV + Photos/albums + OCS v2).
- D21 file locking + D23 offboarding lifecycle live in production.

## Directory downloads as tar.gz (2026-12-30) — DONE, packaged 0.1.0-37

- Folders 404'd on `/files/download` and the inspector hid Download; internal
  folder shares 400'd. Directories now stream an on-the-fly tar.gz (the
  compress.rs `add_tree` walk: symlinks as symlinks, (dev,ino) cycle guard,
  mode/mtime preserved) over a bounded channel into actix's streaming body —
  nothing on disk, no quota charge; the same bundle serves folder shares.
  `ce7c632`; gate 307/0/1, clippy 0, fmt clean; deploy to cloud1 pending.

## Directory details in the inspector (2026-12-30) — DONE, deployed in 0.1.0-36

- Folders opened no details pane; clicking one now loads a child count, public
  + internal share lists, mtime/ETag/perms/inode (`e8608da`). `/files/meta`
  gains child_count + internal_shares. Gate 306/0/1; verified both themes.

## Re-index optimisation + LINK badge (2026-12-30) — DONE, deployed in 0.1.0-35

- Password/expiry/upload-only public "drop box" shares failed 503/404: the admin
  re-index held ONE SQLite transaction for the whole tree walk, blocking
  concurrent writers. `sync_subtree` now commits per batch and reuses unchanged
  checksums; `POST /admin/reindex` takes a `user` field (per-user re-index);
  `create_share` auto-indexes the shared path (`7f1ce4f`; 0.1.0-34 `6d57205`
  moved the share badge left of the date). Detail: `history/PROJECT_STATUS.md`.

## File-tree UX batches (2026-12-30) — DONE, deployed in 0.1.0-32/33

- Multi-select, tree sort, date column, Upload File, ACE/CodeMirror editors
  (`dcfa346`…`195b288`; 0.1.0-32); round-2 feedback: the `.hidden` !important
  pin scoped so responsive utilities work, header sorting, Upload Folder,
  >1 GiB highlight (`a399527`, `7ed3961`; 0.1.0-33). Plan: `FILETREE_UX_PLAN.md`.

## Android client compat — round-1 fixes delivered (2026-12-30)

- Seven server defects from the first on-device round (nextcloud/android 35.1.1
  vs 0.1.0-30) fixed in `f95196e`, shipped 0.1.0-31, still live; a regression
  test locks every contract. Pending: on-device re-run (T2–T6, ≥32 MKCOL-skip);
  open gaps R-8..R-15. Record: `planning/ANDROID_CLIENT_TEST_PLAN.md`.

## Cyber Dead theme + structural redesign (2026-12-30) — DONE

- Opt-in "Cyber Dead" skin (`d3fe615`) beside the untouched Default —
  `_skin_cyber_dead.html`/`_theme_boot.html` + footer "Visual theme" dropdown
  (localStorage `my-jcloud-skin`). Zoom fix shipped 0.1.0-30; upstream
  **webcompat#243490** in moderation.

## Delivered batches (2026-12-27..29) — DONE

- D23 offboarding (`82ee831`); hardening batch 2 + web-UI overhaul + admin
  analytics; SECURITY_TRIAGE Medium/Low (0.1.0-29 `885054b`); audit backlog
  closed (O-7 `9cd89e3`). Detail: `history/PROJECT_STATUS.md`.

## Security / client posture

- Auth: reverse-proxy headers (browser/admin UI); Nextcloud Login Flow v2
  app passwords (Argon2id) for sync clients; `POST /login` throttled 20/5
  min per (client IP, username), 15-min lockout.
- Public-share unlock cookies carry the stored hash, never the password.
- iOS client: canonical `<oc:id>` on every DAV identity surface; DB-backed
  Photos/albums (migration 0008); `nc-token` direct URLs require the file
  to be indexed (C-8, documented in API_SPEC + CLIENT_REFERENCE §10.1).

## Backlog

- FEATURE_TRIAGE / CLIENT_API_GAPS / PLUGIN_ARCHITECTURE /
  IMAGE_FORMAT_SUPPORT delivered; open items in `planning/OPEN_ITEMS.md`
  (V5 on hold; D19/D22 Nice-to-Have; IF-9–16; PA-1–PA-4; D21 residual;
  UNVERIFIED investigation questions).
- Android: on-device re-run pending after the 0.1.0-31/32 deploys
  (tracker: `planning/ANDROID_CLIENT_TEST_PLAN.md`).

## Conventions (carry forward)

- Gate: `cargo test --workspace` (plain `cargo test` skips `jcloud-media`),
  `cargo clippy --workspace --all-targets` 0 warnings, `cargo fmt --check`.
- New `migrations/*.sql` needs `touch src/lib.rs` for `sqlx::migrate!`.
- Commit messages with embedded quotes: `git commit -F <file>`; never `git add -A`.
- Docs: reference docs carry `Last verified:`; finished plans move to
  `history/plans/`; history is append-only; `reviews/` is immutable.