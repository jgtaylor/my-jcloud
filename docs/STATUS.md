# STATUS — my-jcloud snapshot

> Living snapshot (≤ 100 lines). Last verified: 2026-12-30 · commit `2b43d97`
> — **0.1.0-33 deployed + verified on cloud1** (file-tree feedback round 2:
> clickable header sorting, Upload Folder, >1 GiB highlight, `.hidden`
> responsive fix `a399527`/`7ed3961`). History: `history/PROJECT_STATUS.md`,
> `history/plans/`, `history/reviews/`.

## Release & production

- **Production (cloud1.lan): 0.1.0-33** — deployed 2026-12-30 (packaging
  `2b43d97`): the file-tree feedback round on top of 0.1.0-32. Battery
  green: `dpkg -i` 0.1.0-32 → 0.1.0-33 (`--force-confold`; site config
  preserved, md5 `9ac8cb5a…` verified); service active; `status.php`
  reports 33.0.0.1; 8080 + 2222 up; installed binary strings-probed for
  the new UI (`upload-folder-btn`, `hidden:not`); journal clean; external
  HTTPS 200. Prior batteries in `history/PROJECT_STATUS.md`. Prod
  `proxy_mode = false`: browser/admin UI uses session login; direct-header
  302-to-`/login` and Basic-only WebDAV are the expected posture.
- Desktop client (mirall 35.0.7daily) syncing against production; iOS
  compatibility preserved (WebDAV + Photos/albums + OCS v2).
- D21 file locking + D23 offboarding lifecycle live in production
  (0.1.0-28 carries both).

## File-tree UX batch (2026-12-30) — DONE, deployed

- Multi-select, tree sort, date column, Upload File button and
  ACE/CodeMirror editors — one commit each (`dcfa346`, `9c36b6e`,
  `f5dae64`, `526dcae`, `195b288`); plan + per-task hashes:
  `history/plans/FILETREE_UX_PLAN.md`. Gate at `195b288`: 306/0/1, clippy
  0, fmt clean; all five verified live in a browser before packaging;
  lintian 0.

## File-tree feedback round 2 (2026-12-30) — DONE, deployed in 0.1.0-33

- "Missing date column" root cause: the base.html `.hidden` !important pin
  beat every responsive display utility (`hidden sm:block` & co. never
  un-hid — date column, topbar chip, lightbox pill, settings columns all
  stuck hidden). Pin scoped with `:not([class*=…])` (`a399527`).
- Sorting moved onto clickable tree column headers (toolbar dropdown +
  direction button removed; arrow + aria-sort on the active column; Cyber
  Dead static MODE/SIZE labels replaced — they read backwards vs the rows;
  size/mode cells fixed-width, pixel-aligned under headers) (`7ed3961`).
- Upload Folder button (webkitdirectory) recreates the picked tree under
  the browsed folder; >1 GiB files get an orange bold size cell (skin-
  aware warning token) (`7ed3961`). Gate at `7ed3961`: 306/0/1, clippy 0,
  fmt clean; verified live in both themes.

## Android client compat — round-1 fixes delivered (2026-12-30)

- First on-device round (nextcloud/android 35.1.1 vs 0.1.0-30) root-caused
  seven server defects; all fixed in `f95196e`, shipped in 0.1.0-31
  (`cf5ad48`), still live in 0.1.0-33: 204 probe → 204, `expire_date.enabled`,
  sharees OCS envelope, shares `<element>` XML + `GET shares/{id}`,
  notifications/push stubs, version 33.0.0.1, WCF + PUT parent indexing.
  Regression test locks every contract (`tests/webdav.rs`). Pending:
  on-device re-run (T2–T6, ≥32 MKCOL-skip); open gaps R-8..R-15. Record:
  `planning/ANDROID_CLIENT_TEST_PLAN.md`.

## Cyber Dead theme + structural redesign (2026-12-30) — DONE

- Opt-in "Cyber Dead" skin (`d3fe615`) beside the untouched Default —
  `_skin_cyber_dead.html`/`_theme_boot.html` + footer "Visual theme"
  dropdown (localStorage `my-jcloud-skin`). Zoom fix shipped 0.1.0-30;
  upstream **webcompat#243490** in moderation.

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