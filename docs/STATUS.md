# STATUS — my-jcloud snapshot

> Living snapshot (≤ 100 lines). Last verified: 2026-12-30 · commit `7f1ce4f`
> — **0.1.0-35 deployed + verified on cloud1** (re-index optimisation: per-user
> scoping, checksum reuse, per-batch commits; carries the 0.1.0-34 LINK-badge
> move). History: `history/PROJECT_STATUS.md`, `history/plans/`, `history/reviews/`.

## Release & production

- **Production (cloud1.lan): 0.1.0-35** — deployed 2026-12-30 (code `7f1ce4f`,
  packaging `623f7ec`): the re-index optimisation on top of 0.1.0-34. Battery
  green: `dpkg -i` 0.1.0-34 → 0.1.0-35 (`--force-confold`; site config preserved,
  md5 `9ac8cb5a…` verified); service active; `status.php` 33.0.0.1; 8080 + 2222
  up; deployed binary md5 `540848c3…` == the local 0.1.0-35 build; journal clean;
  external HTTPS 200. Prior batteries in `history/PROJECT_STATUS.md`. Prod
  `proxy_mode = false`: browser/admin UI uses session login; direct-header
  302-to-`/login` and Basic-only WebDAV are the expected posture.
- Desktop client (mirall 35.0.7daily) syncing against production; iOS
  compatibility preserved (WebDAV + Photos/albums + OCS v2).
- D21 file locking + D23 offboarding lifecycle live in production.

## Re-index optimisation + LINK badge (2026-12-30) — DONE, deployed in 0.1.0-35

- User-reported: a password/expiry/upload-only public "drop box" share failed
  with "service temporarily unavailable" (503) and once 404 "not indexed yet".
  Root cause: the admin re-index held ONE SQLite transaction for the whole tree
  walk — incl. a full SHA-256 of every file — so concurrent writers (telemetry,
  POST /files/share) blocked on the 5s busy_timeout; a whole-user re-index ran
  401s and the share timed out behind it (`7f1ce4f`).
- Fix: `sync_subtree` commits per batch + reopens a short transaction (write lock
  held only during the fast upsert); unchanged files (size+mtime) reuse the stored
  checksum instead of re-reading; the bottom-up ETag pass runs in its own short
  transaction. `POST /admin/reindex` takes an optional `user` field (per-user
  re-index; the Users table gains a per-user Re-index button). `create_share`
  auto-indexes the shared path on demand — "index only the path being shared".
- 0.1.0-34 (`6d57205`): the share badge (Cyber Dead LINK stamp / Default link
  icon) moves left of the date column; date/size/mode keep fixed widths, so
  alignment is unchanged; verified live in both themes. Gate at `7f1ce4f`: 306/0/1
  (cargo test --workspace), clippy 0, fmt clean; lintian 0.

## File-tree UX batch (2026-12-30) — DONE, deployed

- Multi-select, tree sort, date column, Upload File button and ACE/CodeMirror
  editors — one commit each (`dcfa346`, `9c36b6e`, `f5dae64`, `526dcae`,
  `195b288`); plan + per-task hashes: `history/plans/FILETREE_UX_PLAN.md`.

## File-tree feedback round 2 (2026-12-30) — DONE, deployed in 0.1.0-33

- The "missing date column" was a latent global bug: base.html's `.hidden`
  !important pin beat every responsive display utility; scoped with
  `:not([class*=…])` (`a399527`). Sorting moved onto clickable tree column
  headers; Upload Folder button + >1 GiB orange highlight (`7ed3961`). Detail:
  `history/PROJECT_STATUS.md`.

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