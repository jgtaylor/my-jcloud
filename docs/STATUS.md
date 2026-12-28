# STATUS — my-jcloud snapshot

> Living snapshot (≤ 100 lines). Last verified: 2026-12-28 · commit `2822677`
> (web-UI overhaul + admin analytics delivered and deployed as 0.1.0-26 on
> cloud1; gate 264/0/1 + IRL smoke 33/33). History:
> `history/PROJECT_STATUS.md`, `history/plans/`, `history/reviews/`.

## Release & production

- **Production (cloud1.lan): 0.1.0-26** — deployed 2026-12-28 (packaging
  `2822677`); service active, NRestarts 0, zero panic/error log lines;
  migration 0011 applied (all eight new tables present); `status.php` 200;
  login page 200 `text/html` (branded shell); 8080 + 2222 listeners up;
  pre-upgrade DB backup at `/var/backups/my-jcloud-pre-0.1.0-26/jcloud.db`
  (integrity ok). Prod `proxy_mode = false`: browser/admin UI uses session
  login; the direct-header 302-to-`/login` and Basic-only WebDAV are the
  expected posture. 0.1.0-25 wire verification (2026-12-27): PROPFIND 207
  38/38 canonical `oc:id`; chunked upload 201 + `OC-FileID` byte-match;
  login lockout 20/5min.
- Desktop client (mirall 35.0.7daily) syncing against production
  (0.1.0-26); iOS compatibility preserved (WebDAV + Photos/albums + OCS v2).

## Hardening batch 2 (2026-12-27) — DONE

- Plan + per-item tracker: `history/planning/HARDENING-2026-12-27-BATCH2-PLAN.md`
  (all rows DONE with hashes). Gate at merge: **207 workspace tests / 0
  failed**, clippy 0 warnings, fmt clean.
- dav-core queue (15 items, `19f55f8..53163bf`, merged `0e9526b`): re-index
  batching + single stat + C-3 (`19f55f8`), O-2 single-pass `xml_escape`
  (`3a5d45f`), chunked quota bypass closed (`3614ee7`), N2 ServeMode
  (`aeb4a31`), N3 DavTarget/`dispatch_dav` (`8244e8f`), S-2/C-6 mtime 400 +
  `unsigned_abs` (`a608770`), C-7 `Depth: infinity` bounded 64 (`448493d`),
  S-3 saturating pagination (`73ed101`), C-10 first-wins + warn (`4893c2c`),
  P-8 index-served ETag (`71bbb16`), O-6 trashbin cap + `X-OC-Total-Files`
  (`2716b5c`), symlink seen-set (`7534af5`), O-3 index drops (migration
  0009, `944415a`), P-10 SEARCH expression index (migration 0010,
  `6d39844`), photos comment (`6bd48d4`), docs (`53163bf`).
- web-api queue (14 commits, `d996ca8..f3e266f`, merged `f6ad3ef`): N1
  StagingOutcome (`d996ca8`), N4 token dedupe (`4ee5ea7`),
  etag_list_matches (`fe5cc61`), S-4 escaping (`9151ae1`), O-8 conditional
  OCS ETag (`4b09ba8`), O-5 index-resolved shares (`85a68c9`, `4f1d1af`),
  P-12 flight cap (`4729c9c`), P-13 source cap (`cf754ef`), P-11 body cap +
  413 (`325658a`), CSRF POST-only logout (`ecc1593`), login rate limiting
  (`8c12a03`), share-unlock cookie hash (`de92143`), N5 parser cursors
  (`f3e266f`).
- Docs slice (`0b97a4c`): API_SPEC Photos/albums rewrite + C-8 `nc-token`
  note; CLIENT_REFERENCE §10.1; MEDIA_CRATE §3 five→seven items;
  OPTIMIZATION_CANDIDATES §8 N1–N5 handoff; FOLLOWUPS items 3/8/9/10 closed.
- The 2026-12-27 audit backlog is delivered except O-7 (parked; deferral
  recorded in `planning/OPTIMIZATION_CANDIDATES.md`).

## Security / client posture

- Auth: reverse-proxy headers (browser/admin UI); Nextcloud Login Flow v2
  app passwords (Argon2id) for sync clients; `POST /login` throttled 20/5
  min per (client IP, username), 15-min lockout.
- Public-share unlock cookies carry the stored hash, never the password.
- iOS client: canonical `<oc:id>` on every DAV identity surface; DB-backed
  Photos/albums (migration 0008); `nc-token` direct URLs require the file
  to be indexed (C-8, documented in API_SPEC + CLIENT_REFERENCE §10.1).

## Web-UI overhaul + admin analytics (2026-12-28) — DONE

- Plan + tracker: `history/plans/WEBUI-OVERHAUL-2026-12-27-PLAN.md`
  (archived `ffae0cb`; every row DONE with hashes).
- A1–A10 files-UI queue: `874e460`…`2598bac` (A6 `ca83d96`, A7 `d3c7acd`,
  A8 `1c6eed4`, A9 `7c271b2`, A10 `2598bac`), merged `5ccce22`.
- B1–B6 admin-analytics queue: `ae5265a`…`980c096`, merged `13a513d`.
- Phase 2.1: `&HttpRequest` handler refactor `8a25e1b`.
- Phase 2.2: telemetry wiring — auth-event capture (web login, Basic auth,
  share unlock), access-log middleware with `[admin_logs]` kill switch,
  batched writer (`54fee9f`; gate **264/0/1**, clippy 0, fmt clean).
- Phase 2.3 / B7: reference-docs sync (`ecfc89b`): DATABASE_SCHEMA §4
  (migration 0011 DDL), CONFIG_AND_PODMAN `[branding]`/`[admin_logs]`/
  `[integrations]` + §2b Collabora guide, ARCHITECTURE §6–7.
- IRL smoke (real debug binary + real config, read-only DB assertions,
  2026-12-28): **33/33** — admin/user UI surfaces, WebDAV round-trip,
  upload + `/files/meta`, login bootstrap/wrong-password branches,
  telemetry rows + middleware kill switch.
- Packaged + deployed: 0.1.0-26 (`2822677`) on cloud1 2026-12-28 with a
  verified pre-upgrade DB backup.
- IRL click-through (0.1.0-26): F-1 `5a99925`, F-2 `e4897d4`, F-3 `8ef6798`,
  F-4 `76c82d6`+`14f79d8` delivered (gate 269/0/1); F-5 open; see IRL_TESTS.

## Backlog (after the web-UI overhaul)

- FEATURE_TRIAGE (ON HOLD per user 2026-12-27): D10, D12-remainder, D13,
  D14, D16 versioning, D17 file drop, D19, D20 feed, D21, D22, D23;
  remaining V5 on-device observations (avatar/search/dashboard).
- SECURITY_TRIAGE remainder; dogfood V4 re-sync (member-removal confirmed
  by user sign-off 2026-12-27 on 0.1.0-25, `7cfdc05`).
- Image-format support backlog: `planning/IMAGE_FORMAT_SUPPORT.md` (IF-*).

## Conventions (carry forward)

- Gate: `cargo test --workspace` (plain `cargo test` skips `jcloud-media`),
  `cargo clippy --workspace --all-targets` 0 warnings, `cargo fmt --check`.
- New `migrations/*.sql` needs `touch src/lib.rs` for `sqlx::migrate!`.
- Commit messages with embedded quotes: `git commit -F <file>`; never `git add -A`.
- Docs: reference docs carry `Last verified:`; finished plans move to
  `history/plans/`; history is append-only.