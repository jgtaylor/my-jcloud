# STATUS — my-jcloud snapshot

> Living snapshot (≤ 100 lines). Last verified: 2026-12-28 · commit `2598bac`
> (web-UI overhaul A1–A10 delivered on `work/web-files-overhaul`, gate
> 245/0/1; production unchanged at 0.1.0-25). History:
> `history/PROJECT_STATUS.md`, `history/plans/`, `history/reviews/`.

## Release & production

- **Production (cloud1.lan): 0.1.0-25** — deployed 2026-12-27; service
  active; wire-verified on the box: `status.php` 200; PROPFIND 207 with
  38/38 canonical `oc:id`; PUT/GET/DELETE round-trip (quota path);
  chunked upload MKCOL→PUT→staging PROPFIND→assembly MOVE 201 +
  `OC-FileID`→GET byte-match; `/logout` POST-only (GET 405); login
  lockout after 20 failed attempts (15 min).
- Desktop client (mirall 35.0.7daily) syncing against 0.1.0-25; iOS client
  compatibility preserved (WebDAV + Photos/albums + OCS v2).
- Batch 1 shipped as 0.1.0-24; batch 2 is the audit-backlog follow-through.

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

## Backlog (after batch 2)

- **ACTIVE: web-UI overhaul + admin analytics** —
  `history/plans/WEBUI-OVERHAUL-2026-12-27-PLAN.md` (FEATURE_TRIAGE W1–W6).
  Phase 0 + A1–A10 DONE on `work/web-files-overhaul` (`874e460`…`2598bac`;
  A6 `ca83d96`, A7 `d3c7acd`, A8 `1c6eed4`, A9 `7c271b2`, A10 `2598bac`);
  B1–B6 DONE on `work/admin-analytics-and-stubs` (`ae5265a`…`980c096`).
  Remaining: B7 (folded into Phase 2.3), Phase 2 merge of both branches
  into `main` + reference-docs sync. Gate green at `2598bac`: 245 passed /
  0 failed / 1 ignored, clippy + fmt clean.
- FEATURE_TRIAGE (ON HOLD per user 2026-12-27): D10, D12-remainder, D13,
  D14, D16 versioning, D17 file drop, D19, D20 feed, D21, D22, D23;
  remaining V5 on-device observations (avatar/search/dashboard).
- SECURITY_TRIAGE remainder.
- Dogfood: V4 desktop re-sync. Album member-removal CONFIRMED working
  (user sign-off 2026-12-27, production 0.1.0-25; `7cfdc05` proven).

## Conventions (carry forward)

- Gate: `cargo test --workspace` (plain `cargo test` skips `jcloud-media`),
  `cargo clippy --workspace --all-targets` 0 warnings, `cargo fmt --check`.
- New `migrations/*.sql` needs `touch src/lib.rs` for `sqlx::migrate!`.
- Commit messages with embedded quotes: `git commit -F <file>`; never
  `git add -A`.
- Docs: reference docs carry `Last verified:`; finished plans move to
  `history/plans/`; history is append-only.