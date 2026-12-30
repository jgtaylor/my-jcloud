# STATUS — my-jcloud snapshot

> Living snapshot (≤ 100 lines). Last verified: 2026-12-30 · commit `d3fe615`
> — **0.1.0-30 deployed + verified on cloud1** (Cyber Dead theme + structural
> redesign pass; gate 305/0/1 at `d3fe615`). History:
> `history/PROJECT_STATUS.md`, `history/plans/`, `history/reviews/`.

## Release & production

- **Production (cloud1.lan): 0.1.0-30** — deployed 2026-12-30 (packaging
  `f1c6196`): the Cyber Dead theme + structural redesign pass on top of
  0.1.0-29. Battery green: clean `dpkg -i` 0.1.0-29 → 0.1.0-30; service
  active; `status.php` 200; root → login 200; 8080 + 2222 up; conffile md5
  unchanged (`9ac8cb5a…`); no new migrations. Prior batteries (0.1.0-29,
  0.1.0-28, 0.1.0-27) remain in `history/PROJECT_STATUS.md`. Prod
  `proxy_mode = false`: browser/admin UI uses session login; the
  direct-header 302-to-`/login` and Basic-only WebDAV are the expected
  posture.
- Desktop client (mirall 35.0.7daily) syncing against production; iOS
  compatibility preserved (WebDAV + Photos/albums + OCS v2).
- D21 file locking + D23 offboarding lifecycle now live in production
  (0.1.0-28 carries both).

## Cyber Dead theme + structural redesign (2026-12-30) — DONE

- Opt-in "Cyber Dead" skin (`d3fe615`) beside the untouched Default —
  `_skin_cyber_dead.html`/`_theme_boot.html` + footer "Visual theme"
  dropdown (localStorage `my-jcloud-skin`); gated by `.cd-only`/`.cd-hide`,
  inert without `.theme-cyber-dead`. Structural pass across all pages
  (stamped headers, terminal path/code blocks, details pane, tree
  mode/inode). Zoom fix: `shrink-0` on 19 cards + shell `min-height:fit-
  content` (Firefox/Zen miscalculated `fit-content`; Chromium fine) —
  upstream **webcompat#243490**. Packaged 0.1.0-30 (`f1c6196`) + deployed.
  Gate at `d3fe615`: 305/0/1, clippy 0, fmt clean.

## D23 offboarding lifecycle (2026-12-29) — DONE

- Plan `e1627be` → implementation `82ee831` (archived
  `history/plans/OFFBOARDING_LIFECYCLE_PLAN.md`): state machine `active →
  offboarding → archived → purged` + migration 0018. Gate 299/0/1, clippy 0.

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

- FEATURE_TRIAGE / CLIENT_API_GAPS / PLUGIN_ARCHITECTURE /
  IMAGE_FORMAT_SUPPORT: delivered backlog docs archived to
  `history/plans/` 2026-12-29; all open items consolidated into
  `planning/OPEN_ITEMS.md` (V5 on hold; D19/D22 Nice-to-Have; IF-9–16;
  PA-1–PA-4; D21 residual; UNVERIFIED investigation questions).
- SECURITY_TRIAGE: fully delivered; shipped in 0.1.0-29 (`885054b`).
- Dogfood V4 member-removal confirmed (`7cfdc05`).
- Android first-device verification: `planning/ANDROID_CLIENT_TEST_PLAN.md`
  — plan reviewed; first on-device round run 2026-12-29 (client 35.1.1);
  findings write-up pending (tracker: `planning/OPEN_ITEMS.md`).

## Conventions (carry forward)

- Gate: `cargo test --workspace` (plain `cargo test` skips `jcloud-media`),
  `cargo clippy --workspace --all-targets` 0 warnings, `cargo fmt --check`.
- New `migrations/*.sql` needs `touch src/lib.rs` for `sqlx::migrate!`.
- Commit messages with embedded quotes: `git commit -F <file>`; never `git add -A`.
- Docs: reference docs carry `Last verified:`; finished plans move to
  `history/plans/`; history is append-only.