# STATUS — my-jcloud snapshot

> Living snapshot (≤ 100 lines). Last verified: 2026-12-29 · commit `45f3760`
> — SECURITY_TRIAGE Medium/Low backlog fully fixed (gate 305/0/1);
> production remains 0.1.0-28 (`bc24319`, deployed + verified). History:
> `history/PROJECT_STATUS.md`, `history/plans/`, `history/reviews/`.

## Release & production

- **Production (cloud1.lan): 0.1.0-28** — deployed 2026-12-29 (packaging
  `bc24319`); service active, NRestarts 0, zero journal warnings since the
  upgrade; `status.php` 200; login page 200 `text/html`; 8080 + 2222
  listeners up; conffile preserved (site-specific diff only); pre-upgrade
  DB backup at `/var/lib/my-jcloud/db/jcloud.db.pre-0.1.0-28-20261229T132242`
  (integrity ok, kept); migrations 17+18 applied on first start. Prior
  0.1.0-27 battery (2026-12-28) and the 0.1.0-25 wire verification remain
  in `history/PROJECT_STATUS.md`. Prod `proxy_mode = false`: browser/admin
  UI uses session login; the direct-header 302-to-`/login` and Basic-only
  WebDAV are the expected posture.
- Desktop client (mirall 35.0.7daily) syncing against production; iOS
  compatibility preserved (WebDAV + Photos/albums + OCS v2).
- D21 file locking + D23 offboarding lifecycle now live in production
  (0.1.0-28 carries both).

## D23 offboarding lifecycle (2026-12-29) — DONE

- Plan `e1627be` → implementation `82ee831` (archived to
  `history/plans/OFFBOARDING_LIFECYCLE_PLAN.md`). State machine
  `active → offboarding → archived → purged` per MANAGEMENT_AND_LIFECYCLE
  §3: offboard = suspend (app-password revocation, `OFFBOARD` audit);
  archive = verified (decompress round-trip) + `.sha256` manifest +
  `retain_until` + wipe (`ARCHIVE` audit); purge = artifacts deleted →
  terminal `purged` (`PURGE` audit); lazy retention sweep on admin-page
  render; `REINDEX` audit row; migration 0018 remaps legacy `offboarded`.
- Gate at `82ee831`: **299 passed / 0 failed / 1 ignored**, clippy 0
  warnings, fmt clean, check-docs clean. Reference docs synced in the
  docs pass (DATABASE_SCHEMA §1/§3/§5, API_SPEC §5, CONFIG_AND_PODMAN
  `[retention]`).

## Hardening batch 2 (2026-12-27) — DONE

- Plan + tracker: `history/planning/HARDENING-2026-12-27-BATCH2-PLAN.md`
  (all rows DONE with hashes). dav-core 15 items (`19f55f8..53163bf`,
  merged `0e9526b`); web-api 14 commits (`d996ca8..f3e266f`, merged
  `f6ad3ef`); docs slice `0b97a4c`. Gate at merge: **207/0**, clippy 0,
  fmt clean. Audit backlog fully delivered (O-7 closed `9cd89e3`,
  2026-12-29).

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
- A1–A10 files-UI queue merged `5ccce22`; B1–B6 admin-analytics queue
  merged `13a513d`; `&HttpRequest` refactor `8a25e1b`; telemetry `54fee9f`;
  docs sync `ecfc89b`. IRL smoke 33/33. Packaged + deployed 0.1.0-26
  (`2822677`). IRL click-through F-1…F-4 delivered (`5a99925`, `e4897d4`,
  `8ef6798`, `76c82d6`+`14f79d8`); image-format Batch 1 `8c39ef8` + Batch 2
  `621ca83`; Batch 3 (IF-9/10/11) open.

## SECURITY_TRIAGE Medium/Low (2026-12-29) — DONE

- All six remaining review items fixed: HTML escaping (`ea333ab`), password
  policy + atomic bootstrap claim (`ea60dc4`), generic client error messages
  + bounded `cover_art()` read (`45f3760`). Gate at `45f3760`: **305 passed
  / 0 failed / 1 ignored**, clippy 0, fmt clean. Every Medium/Low fix is
  recorded with its hash in `history/plans/SECURITY_TRIAGE.md`.

## Backlog

- FEATURE_TRIAGE: DONE D4 (`1adb061`), D10 (`448493d`), D12–D14, D16,
  D17, D20 (`e2b8f6f`), D21 (`8e74707`+`f605637`), D23 (`82ee831`);
  0.1.0-28 deployed (`bc24319`); D19/D22 Nice-to-Have; D15 user-closed
  (`b259bab`); V4 CLOSED 2026-12-28; V5 on hold.
- SECURITY_TRIAGE: fully delivered (see above); 0.1.0-29 packaging queued.
- Dogfood V4 member-removal confirmed (`7cfdc05`).
- Image-format support backlog: `planning/IMAGE_FORMAT_SUPPORT.md` (IF-*).

## Conventions (carry forward)

- Gate: `cargo test --workspace` (plain `cargo test` skips `jcloud-media`),
  `cargo clippy --workspace --all-targets` 0 warnings, `cargo fmt --check`.
- New `migrations/*.sql` needs `touch src/lib.rs` for `sqlx::migrate!`.
- Commit messages with embedded quotes: `git commit -F <file>`; never `git add -A`.
- Docs: reference docs carry `Last verified:`; finished plans move to
  `history/plans/`; history is append-only.