# STATUS — my-jcloud snapshot

> Living snapshot (≤ 100 lines). Last verified: 2027-01-01 · commit `57e4608`
> — **0.1.0-40 packaged + deployed to cloud1 (pane-scoped media preview,
> GPS/lens EXIF, denser files toolbar); pushed to origin; gate 312/0/1**.
> History: `history/PROJECT_STATUS.md`, `history/plans/`, `history/reviews/`.

## Release & production

- **Production (cloud1.lan): 0.1.0-39** — deployed 2027-01-01 18:32 CET
  (offboarding archive digest fix, `91f75ce`): `dpkg -l` 0.1.0-39, site
  config md5 `9ac8cb5a…` preserved, service active, status.php 200. Prod
  `proxy_mode = false`: browser/admin UI uses session login; direct-header
  302-to-`/login` and Basic-only WebDAV are the expected posture.
- Desktop client (mirall 35.0.7daily) syncing against production; iOS
  compatibility preserved (WebDAV + Photos/albums + OCS v2). D21 file locking
  + D23 offboarding lifecycle live in production.

## Media lightbox: restyle → pane-scoped preview + EXIF (2027-01-01) — DONE

- Rebuilt after the cyber-dead mockups: workspace layout (top bar, title row,
  stage card, details aside, filmstrip), custom video transport deck, image
  zoom/rotate, `/files/details` in the aside (`9de5ed9`); skin ornaments ride
  behind `cd-only`. Follow-up: the preview replaces the tree/details pane row
  instead of blanketing the viewport (top bar + toolbar stay visible; folder
  navigation closes a stale preview), and GPS/lens EXIF decodes — merged
  decimal-degree "GPS position", altitude + timestamp, `f/2.8` format
  (`95f0671`). Verified live in all 4 theme/mode combos.
- Follow-up: the three action buttons moved beside the filter field — denser header (`7609697`). Shipped in **0.1.0-40**, deployed to cloud1 (`57e4608`).

## Offboarding archive digest fix (2027-01-01) — DONE, deployed in 0.1.0-39

- zstd short-writes on incompressible input made `Sha256Writer` double-hash
  retried tails, failing archive verification (`91f75ce`). Prod recovery: bob
  re-archived + verified (`f20a38b9…524`, to 2027-04-01); 2 orphans removed.

## Directory downloads as tar.gz (2026-12-30) — DONE, deployed in 0.1.0-37

- Folders 404'd on `/files/download`; they now stream an on-the-fly tar.gz —
  nothing on disk, no quota charge (`ce7c632`). Detail: `history/PROJECT_STATUS.md`.

## Directory details in the inspector (2026-12-30) — DONE, deployed in 0.1.0-36

- Folder clicks load a child count, share lists, mtime/ETag/perms/inode
  (`e8608da`; `/files/meta` gains child_count + internal_shares).

## Re-index optimisation + LINK badge (2026-12-30) — DONE, deployed in 0.1.0-35

- Drop-box shares failed 503/404: the re-index held ONE SQLite transaction;
  `sync_subtree` now commits per batch (`7f1ce4f`; badge `6d57205`).

## File-tree UX batches (2026-12-30) — DONE, deployed in 0.1.0-32/33

- Multi-select, tree sort, date column, Upload File, ACE/CodeMirror editors
  (`dcfa346`…`195b288`; 0.1.0-32); round-2: `.hidden` pin scoped, header
  sorting, Upload Folder, >1 GiB highlight (`a399527`, `7ed3961`; 0.1.0-33).

## Android client compat — round-1 fixes + oc:id crash fix (2026-12-30)

- Seven round-1 defects (nextcloud/android 35.1.1 vs 0.1.0-30) fixed in
  `f95196e` (0.1.0-31), regression-locked; the `root-mil` crash was the
  non-numeric root `oc:id` sentinel, now `dav_oc_id(-1, …)` (`551f6a8`,
  0.1.0-38; contract: `reviews/ANDROID_CLIENT_API_RESEARCH.md` CS-13, W-8).

## Cyber Dead theme + structural redesign (2026-12-30) — DONE

- Opt-in "Cyber Dead" skin (`d3fe615`) beside the untouched Default — footer
  theme dropdown; zoom fix 0.1.0-30; upstream **webcompat#243490** in moderation.

## Delivered batches (2026-12-27..29) — DONE

- D23 offboarding (`82ee831`); hardening batch 2 + web-UI overhaul + admin
  analytics; SECURITY_TRIAGE Medium/Low (`885054b`); audit closed (O-7 `9cd89e3`).

## Security / client posture

- Auth: reverse-proxy headers (browser/admin UI); Nextcloud Login Flow v2
  app passwords (Argon2id) for sync clients; `POST /login` throttled 20/5
  min per (client IP, username), 15-min lockout.
- Public-share unlock cookies carry the stored hash, never the password.
- iOS client: canonical `<oc:id>` on every DAV identity surface; DB-backed
  Photos/albums (migration 0008); `nc-token` direct URLs require the file
  to be indexed (C-8, documented in API_SPEC + CLIENT_REFERENCE §10.1).

## Backlog

- FEATURE_TRIAGE / CLIENT_API_GAPS / PLUGIN_ARCHITECTURE / IMAGE_FORMAT_SUPPORT
  delivered; open items in `planning/OPEN_ITEMS.md` (V5 on hold; D19/D22
  Nice-to-Have; IF-9–16; PA-1–PA-4; D21 residual; UNVERIFIED questions).
- Android: on-device re-run pending after the 0.1.0-31/32 deploys
  (tracker: `planning/ANDROID_CLIENT_TEST_PLAN.md`).

## Conventions (carry forward)

- Gate: `cargo test --workspace` (plain `cargo test` skips `jcloud-media`),
  `cargo clippy --workspace --all-targets` 0 warnings, `cargo fmt --check`.
- New `migrations/*.sql` needs `touch src/lib.rs` for `sqlx::migrate!`.
- Commit messages with embedded quotes: `git commit -F <file>`; never `git add -A`.
- Docs: reference docs carry `Last verified:`; finished plans move to
  `history/plans/`; history is append-only; `reviews/` is immutable.