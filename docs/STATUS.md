# STATUS — my-jcloud snapshot

> Living snapshot (≤ 100 lines). Last verified: 2026-12-30 · commit `3451015`
> — **0.1.0-32 deployed + verified on cloud1** (file-tree UX batch
> `dcfa346..195b288`). History: `history/PROJECT_STATUS.md`,
> `history/plans/`, `history/reviews/`.

## Release & production

- **Production (cloud1.lan): 0.1.0-32** — deployed 2026-12-30 (packaging
  `3451015`): the file-tree UX batch on top of 0.1.0-31. Battery green:
  `dpkg -i` 0.1.0-31 → 0.1.0-32 (`--force-confold`; site config preserved,
  md5 `9ac8cb5a…` verified); service active; `status.php` reports 33.0.0.1;
  8080 + 2222 up; installed binary strings-probed for the new UI
  (`editor-host`, `Upload File`); journal clean; external HTTPS 200.
  Prior batteries in `history/PROJECT_STATUS.md`. Prod `proxy_mode =
  false`: browser/admin UI uses session login; direct-header 302-to-
  `/login` and Basic-only WebDAV are the expected posture.
- Desktop client (mirall 35.0.7daily) syncing against production; iOS
  compatibility preserved (WebDAV + Photos/albums + OCS v2).
- D21 file locking + D23 offboarding lifecycle live in production
  (0.1.0-28 carries both).

## File-tree UX batch (2026-12-30) — DONE, deployed

- Five requested enhancements, one commit each: multi-select (ctrl/cmd+click
  toggle, shift+click range, selection-wide Delete — `dcfa346`); tree sort
  name/date/size/type + direction, localStorage-persisted (`9c36b6e`);
  POSIX-style date column `YYYY-MM-DD HH:MM` in both themes (`f5dae64`);
  Upload File button under New Folder feeding the chunked pipeline
  (`526dcae`); ACE + CodeMirror 5 editors in `/files/edit` with textarea
  fallback and dark-following themes, `pl`/`pm` added server-side
  (`195b288`). Plan + per-task hashes: `history/plans/FILETREE_UX_PLAN.md`.
- Gate at `195b288`: **306/0/1** (`cargo test --workspace`), clippy 0, fmt
  clean. All five verified live in a browser against a scratch server
  (upload, selection, sort orders, editor save round-trip, theme switch)
  before packaging; lintian 0 warnings on the artefact.

## Android client compat — round-1 fixes delivered (2026-12-30)

- First on-device round (nextcloud/android 35.1.1 vs 0.1.0-30,
  2026-12-29) root-caused seven server defects; all fixed in `f95196e`
  and shipped in 0.1.0-31 (`cf5ad48`), still live in 0.1.0-32: walled-
  garden `GET /index.php/204` → 204; capabilities `expire_date.enabled`;
  sharees OCS envelope; shares `<element>` XML + `GET shares/{id}`;
  notifications/recommendations/push 2xx stubs; version 33.0.0.1 (EOL
  banner cleared); WCF + PUT parent auto-indexing for ≥32 clients.
- Regression test `android_irl_2026_12_29_server_side_fixes`
  (`tests/webdav.rs`) locks every contract. Fix record:
  `planning/ANDROID_CLIENT_TEST_PLAN.md`. Pending: on-device re-run
  (T2 upload flow, T3/T4/T6, T5 share wire shape, ≥32 MKCOL-skip).
  Open gaps R-8..R-15 (proxy register + albums double-segment UNVERIFIED).

## Cyber Dead theme + structural redesign (2026-12-30) — DONE

- Opt-in "Cyber Dead" skin (`d3fe615`) beside the untouched Default —
  `_skin_cyber_dead.html`/`_theme_boot.html` + footer "Visual theme"
  dropdown (localStorage `my-jcloud-skin`). Zoom fix shipped 0.1.0-30;
  upstream **webcompat#243490** in moderation.

## Delivered batches (2026-12-27..29) — DONE

- D23 offboarding lifecycle (`82ee831`, migration 0018); hardening batch 2
  (`19f55f8..53163bf` + `d996ca8..f3e266f`, merged `0e9526b`/`f6ad3ef`);
  web-UI overhaul + admin analytics (merged `5ccce22`, `13a513d`);
  SECURITY_TRIAGE Medium/Low fully delivered (gate `45f3760`: 305/0/1,
  shipped in 0.1.0-29 `885054b`). Audit backlog fully closed (O-7 `9cd89e3`).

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