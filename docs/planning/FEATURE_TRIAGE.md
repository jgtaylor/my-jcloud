# Feature Triage: my-jcloud vs. Nextcloud Core

> **Status:** PLANNING · backlog; item = one ID (M/D/V).
> **Authoritative for:** what Nextcloud core features exist vs. are missing, with acceptance criteria.

Date: 2026-12-13 · Tree: `94da672` (phases 1–6 complete) · Status: audit only, no code changes yet.
Added 2026-12-24: D27–D29 + V5, cross-referenced from
`docs/planning/CLIENT_API_GAPS.md` (CS1–CS6).
Added 2026-12-25: D30–D31 + M8 flip, cross-referenced from
`docs/planning/CLIENT_API_GAPS.md` (CS7–CS9; iOS-parity batch `5004220`).
Re-synced 2026-12-26 (docs-vs-code audit at tree `388b3e1`): M1–M7 +
M10–M11 flipped DONE with delivery hashes; D3/D5/D15/D24/D25 flipped DONE;
D12/D20 marked partial; all open items re-verified against `388b3e1`.

This document triages the gap between **my-jcloud as implemented** and the
**real Nextcloud wire protocol** as exercised by the official clients. It
synthesizes three parallel read-only audits:

1. **Discovery & Auth** — `status.php`, OCS envelope/capabilities/user,
   Login Flow v2.
2. **WebDAV & Chunked Uploads** — PROPFIND property set, upload paths (V1
   and NG/"chunked v2"), Sabre error semantics.
3. **Cloud Storage Features** — shares, file drop, trashbin, versioning,
   quota, lifecycle management vs. `docs/` promises and the DB schema.

Primary triage criteria, in order:

- **Does the official Nextcloud desktop/mobile client need it to sync?**
- Does AGENTS.md / `docs/` promise it?
- Is it cheap and low-risk?

Client sources consulted (master unless tagged): `nextcloud/desktop`
(35.1.0-alpha; min supported server 20.0.0), `nextcloud/server`,
`nextcloud/android` (+ `android-library`, `NextcloudKit` for iOS),
`sabre-io/dav`. Items not confirmed from primary sources are marked
**UNVERIFIED**.

---

## Executive summary

The plumbing is fundamentally sound: routes, auth (Login Flow v2 → app
password → Basic auth verified end-to-end), PUT/MKCOL/MOVE/DELETE status
codes, ETags, quota storage, OCS user endpoint, WAL+FK pragmas, rsync
re-indexing, and the deploy stack all work.

However, **out of the box the official desktop client fails at three
independent discovery gates** and large-file uploads are broken:

| Gate | Our behavior | Required behavior |
| --- | --- | --- |
| PROPFIND status | `200 OK` | **`207 Multi-Status`** (client parses only 207) |
| `oc:id` property | never emitted (we emit `oc:fileid`, which the client does *not* map to `fileId`) | non-empty `oc:id` on every entry (hard gate: missing → "not accessible on the server") |
| `oc:permissions` letters | files `RDWVN`, dirs `RDNVWM` | files `RGDNVW`, dirs `RGDNVCK` (no `G` → deletes/ignores remote files; no `C`/`K` → every new upload IGNORED) |

Plus the OCS layer: desktop requests `format=json` (we return XML only),
gates capabilities on `<statuscode>100</statuscode>` for v1 (we send 200),
and calls `/ocs/v1.php/cloud/user` (route missing). And uploads: we never
advertise `dav.chunking`, and the NG staging implementation is ~4 steps off
the wire protocol the client actually speaks.

Everything below is small, well-scoped work localized to
`src/webdav/handlers.rs`, `src/api/ocs.rs`, `src/api/status.rs`,
`src/auth/login_flow.rs`, and uploads-path resolution.

---

## MVP-now (blocking, or a broken promise)

Ordered by impact. "Blocks" = official desktop client fails or silently
degrades a core feature; the rest fix documented-but-unwired behavior.

### M1. PROPFIND must return `207 Multi-Status`
- `src/webdav/handlers.rs:301` returns `200 OK`.
- Client parses a PROPFIND response **only if HTTP 207** (`LsColJob`,
  `RequestEtagJob`, `PropfindJob` — `networkjobs.cpp:99,548,808,1061`).
  Any other status → discovery retry/fail. **Sync cannot start.**
- Fix: return `207` (keep `application/xml; charset=utf-8`, which is
  already correct).
- **DONE** (`2aa942f`, 2026-12-14): PROPFIND answers `207 Multi-Status`;
  verified live in the V1 session (2026-12-23, `docs/history/IRL_TESTS.md`).

### M2. Emit `oc:id` in every PROPFIND propstat
- We emit `oc:fileid` (numeric cache id, `handlers.rs:230-242`); the
  client maps the **`{owncloud.org/ns}id`** property to `RemoteInfo.fileId`
  and *hard-fails* any entry whose `fileId` is empty (`discovery.cpp`
  missing-data gate: `size == -1 || remotePerm.isNull() || etag.isEmpty() ||
  fileId.isEmpty()` → `CSYNC_INSTRUCTION_ERROR`).
- Fix: emit `<oc:id>` with a stable non-empty string per entry (reuse
  `files_metadata.file_id`; synthesize for the root). Keep `oc:fileid`
  (harmless; real NC emits it too).
- **DONE** (`2aa942f`): every entry carries `oc:id` (zero-padded row id)
  and `<oc:id>root-<user></oc:id>` is synthesized for the share root
  (`src/webdav/handlers.rs`); `oc:fileid` kept.

### M3. Fix permission letters
- `handlers.rs:228`: files `"RDWVN"`, dirs `"RDNVWM"`.
- Real NC (`DavUtil::getDavPermissions`): files `RGDNVW`, dirs `RGDNVCK`
  (+ optional `S`/`R`/`M` for shares/mounts).
- Without `G`: existing remote files are removed/ignored. Without `C`/`K`:
  every new local upload into an existing remote dir is **IGNORED**
  ("not allowed to add files/subfolders"). Spurious `M` on dirs triggers
  the external-storage confirmation prompt.
- Fix: `RGDNVW` / `RGDNVCK`; drop `M` unless a real mount exists.
- **DONE** (`2aa942f`): files `RGDNVW`, dirs `RGDNVCK`
  (`src/webdav/handlers.rs`); `nc:privileged` stays off.

### M4. OCS envelope + capabilities (desktop receives *nothing* today)
- `src/api/ocs.rs:8-24`: every response passes `statuscode 200`; v1 should
  carry **`100`** (desktop's account wizard applies capabilities only when
  `statusCode == 100`, `accountwizardcontroller.cpp:1242-1246`).
- `?format=json` is ignored; desktop's `JsonApiJob` always appends
  `format=json` and parses the body as JSON (`networkjobs.cpp:1107-1162`)
  → XML body fails to parse even after the statuscode fix. Android does
  the same (`GetCapabilitiesRemoteOperation.java:42-48`).
- Fix: v1 `<statuscode>100</statuscode>`, v2 keeps HTTP-status semantics;
  honor `format=json` (emit `{"ocs":{"meta":{...},"data":{...}}}`).
- Content gaps (non-blocking, do with this change): add
  `<dav><chunking>1.0</chunking></dav>` (see M5) and fix the misleading
  `files.undelete=true` while no trashbin exists (M8).
- **DONE** (`88ff6ea`, 2026-12-14): v1 carries `statuscode` `100`, v2 keeps
  HTTP-status semantics; `format=json` negotiation works; `<dav><chunking>`
  is advertised (`src/api/ocs.rs`, `src/api/status.rs`). The
  `files.undelete` gap resolved with D1 (see M11).

### M5. Chunked uploads: advertise `dav.chunking` and fix NG staging
- We advertise no `dav` section → `chunkingNg()` false → client uses V1
  for files > 100 MiB (`owncloudpropagator.cpp:410-422`). Our server
  returns an `ETag` on every part (client marks the upload "finished"
  after part 1, `propagateuploadv1.cpp:253-254`) and never assembles
  parts → part files litter the tree and sync back → re-upload loop.
- The NG path our server implements is 4 steps off-spec:
  1. Staging resolves **inside the files root** (`storage.rs:11-13` +
     `handlers.rs:35-85`); real NC keeps staging at `<data>/<uid>/uploads`,
     a *sibling* of the files tree, invisible to discovery
     (`UploadHome.php:107-124`). `src/auth/users.rs:38-41` already
     provisions the correct sibling dir — resolve `uploads/*` against
     `<data>/users/<user>/` instead.
  2. Client `MKCOL`s `<uploads>/<transid>` with a `Destination` header;
     our MKCOL 404s when the parent doesn't exist (`handlers.rs:381-386`)
     and ignores `Destination`.
  3. Client's final MOVE targets **`<staging>/.file`**; we only assemble
     when the MOVE source is the staging *directory* (`handlers.rs:489`)
     → 404. (Synthesize/accept `.file` as the assembly trigger; the
     numeric-sort concat at `:494-510` is reusable.)
  4. Client requires an **`OC-FileID` response header** on the assembly
     MOVE ("Missing File ID from server", `propagateuploadng.cpp:497-530`);
     we send none. Accept 201/204.
- Chunk names are zero-padded `00001`…`10000` with `OC-Chunk-Offset`;
  client resumes by PROPFIND on the staging dir (needs M1 anyway).
- Also handle `OC-Total-Length` for quota (reject > quota with 507 before
  accepting chunks — real NC `ChunkingV2Plugin`).
- **DONE** (`6b8b64c`, 2026-12-14): NG staging implemented — sibling
  uploads dir, `MKCOL` with `Destination`, `.file` assembly trigger,
  `OC-FileID` response header; `OC-Total-Length` quota pre-check (507)
  landed too (see D3). `dav.chunking` advertised (M4).

### M6. `/ocs/v1.php/cloud/user` route + payload fixes
- Desktop calls **v1 only** (`userinfo.cpp:92`, `account.cpp:726`); we
  register v2 only (`src/main.rs:90-93`) → every call 404s → missing
  display name in the client UI (account still syncs).
- `ocs.rs:59-90` also: double `<data>` nesting (strict `ocs.data.*`
  parsers miss it) and emits `<displayName>` (camelCase) while desktop
  reads `display-name` (`userinfo.cpp:117`).
- Fix: register the v1 route (same handler), unwrap the double `<data>`,
  emit `<displayname>` and `<display-name>` (plus existing `id`, `email`,
  quota keys; `-1` free = unlimited already matches NC).
- **DONE** (`88ff6ea`, 2026-12-14): the v1 route is registered against the
  same handler; a single `<data>` carries both `displayname` and
  `display-name` (`src/api/ocs.rs`).

### M7. Honor `X-OC-Mtime` (+ echo `X-OC-MTime: accepted`)
- Client sends `X-OC-Mtime` on every upload (`propagateupload.cpp:812`);
  we ignore it → every synced file's mtime becomes upload time → client
  may see the server copy as "newer" on the next reconcile (download-back
  churn). V1 also warns without the response header
  (`propagateuploadv1.cpp:342-345`).
- Fix: parse the header on PUT/MOVE, set file mtime, echo acceptance.
- **DONE** (`2aa942f`, 2026-12-14): `X-OC-Mtime` honored on PUT/MOVE; the
  server echoes `X-OC-MTime: accepted`.

### M8. Public link shares: wire up the dead columns
- `public_shares.password_hash` / `expires_at` exist
  (`migrations/0001_init.sql:79-80`) but `create_share`
  (`src/web/files.rs:370`) writes neither and `download()`
  (`src/web/share.rs:84-139`) checks neither; expiry only decorates the
  landing page. The UI/templates promise password-protected links.
- Fix: write both columns on create; enforce password + expiry in
  `download()` (403/410 semantics), not just the landing page.
- **DONE** (`6b8b64c`): `create_share` writes both columns; `download()`
  enforces password (gate + unlock cookie) and expiry (410) — verified in
  the current `src/web/share.rs` (`needs_password`, `share_expired`).
  Flipped 2026-12-25 during the iOS-parity docs pass; the client-facing
  OCS shares API half is CS9 in `CLIENT_API_GAPS.md` (`103b42f`).

### M9. Login Flow v2 poll: `404` + empty body while pending
- We return `200` + a pending JSON payload; real NC returns **404 empty**
  until approval, one-shot 200 `{server, loginName, appPassword}` after.
- Desktop and iOS tolerate our shape (they retry), but **Android NPEs on
  the null `server` field of our pending payload** → spurious error alert
  on every poll before approval (`LoginFlowV2.kt` ~120-137).
- Fix: 404 empty while pending; keep one-shot 200 on approval.
- **DONE** (`88ff6ea`): poll answers 404 + empty body while pending,
  one-shot 200 after approval — the Android null-`server` NPE path is
  gone; exercised in the V2 production sign-off (2026-12-24, see
  `docs/history/IRL_TESTS.md` §"V2 verification").

### M10. `status.php`: add `extendedSupport`
- One field missing vs. real NC (`status.php` master emits `installed`,
  `maintenance`, `needsDbUpgrade`, `version`, `versionstring`, `edition`,
  `productname`, `extendedSupport`). No client found to read it
  (**UNVERIFIED** none do) — trivial parity fix; do it while here.
- **DONE** (`88ff6ea`): `status.php` emits `extendedSupport` (`false`)
  (`src/api/status.rs`).

### M11. Fix misleading `files.undelete=true` advertisement
- `ocs.rs:46` advertises undelete with no trashbin implemented. Advertise
  `false` now (or implement trashbin — see D1 — and keep `true`).
- Superseded by D1 (trashbin implemented): `true` is now honest and kept.
- **DONE** (resolved by D1 `9fbe170`): trashbin implemented, so the
  `files.undelete` `true` advertisement is honest and kept
  (`src/api/ocs.rs`).

---

## Deferred (valuable, not required for basic sync)

### Protocol / compatibility hardening
- **D1. Trashbin + restore** — **DONE** (dev `9fbe170`+). NC DELETE moves to
  a retention trashbin; ours is now a soft delete: `DELETE` relocates the
  entry to `<trashbin>/<id>`, indexes it out, and its bytes keep counting
  toward quota. Lazy purge after `retention.trashbin_retention_days`
  (default 30). DAV API: `PROPFIND`/`DELETE` on
  `/remote.php/dav/trashbin/<user>` (list/empty), `GET`/`PUT`/`DELETE` on
  `.../<entry-id>` (download / restore-to-original-path, 409 if occupied /
  permanent delete). `files.undelete=true` is now honest. Restore via the
  Web UI is a deferred follow-up (DAV-only for now).
- **D2. `If-Match`/`If` → 412** — **DONE** (dev `e6ec15d`). Non-NEW PUTs and
  MOVEs honor `If`/`If-Match` (stateless entity-tag-list forms) → 412;
  GET/HEAD `If-None-Match` → 304. Concurrent-edit correctness.
- **D3. Quota → 507 InsufficientStorage** — we return 403
  (`handlers.rs:341-348`). Client treats 507 and 403 alike (NormalError),
  so functionally minor, but 507 is the documented code; add an
  `InsufficientStorage` error variant when touching this path. (The
  chunked-upload `OC-Total-Length` pre-check is in M5.) — **DONE**
  (`6b8b64c`): `AppError::InsufficientStorage` → 507, returned on
  both the `OC-Total-Length` pre-check and the mid-write quota check
  (`src/error.rs`, `src/webdav/handlers.rs`).
- **D4. Sabre error-code alignment** — **DONE** (`1adb061`): PUT-on-dir
  403→409, MKCOL-parent-missing 404→409, MKCOL non-collection parent
  →409, MOVE/COPY dest-parent missing →409 / non-collection →415 (new
  `AppError::UnsupportedMediaType`); MOVE no longer auto-creates the dest
  parent (sabre parity). MKCOL-exists 405 shipped earlier (§2.6u).
  Regression `d4_sabre_error_codes` pins all of it.
- **D5. `WWW-Authenticate: Basic realm="…"` on 401s** — currently masked
  because desktop picks Login Flow v2 via the `serverVersion >= 16` gate
  (our hardcoded "30" keeps it there). Proxies/scripts/future clients key
  off the challenge; cheap to add on the `Unauthorized` path. — **DONE**
  (`af871a1`): every 401 carries
  `WWW-Authenticate: Basic realm="Nextcloud"` (`src/error.rs`).
- **D6. OCS hardening** — **DONE** (dev `c1c6755`). `OCS-APIRequest: true`
  enforced at the OCS choke point (412 otherwise); capabilities ETag/304;
  stray `OCS-ApiRequest` response header removed; `server.version`
  config field (default `30.0.0.1`) feeds `status.php`/capabilities.
- **D7. Range/Content-Range + `Accept-Ranges` on GET/OPTIONS** —
  **DONE** (dev `9fbe170`). Single byte ranges: 206 + `Content-Range`
  (closed/open-ended/suffix forms), 416 + `bytes */<total>` for
  unsatisfiable ranges, `Accept-Ranges: bytes` on DAV GET/HEAD/OPTIONS and
  web-UI/share downloads. Resumable downloads (rclone etc.).
- **D8. Upload staging cleanup** (DONE — `5004220`) — NC has a 72 h TTL + background
  cleanup job; orphaned partial uploads accumulate forever once NG (M5)
  lands.
- **D9. ETag granularity** (DONE — `5004220`) — sha256(mtime|size) at 1 s granularity misses
  same-second same-size rewrites; consider a change counter or ctime.
- **D10. `Depth: infinity` recursion** — we collapse to one level
  (`handlers.rs:274-277`); fine for the desktop client (lists per-dir with
  `Depth: 1`), needed for recursive-walking third-party tools. **UNVERIFIED**
  against specific tool versions. — **DONE** (`448493d`, C-7; entry was
  stale at flip 2026-12-28 — the 2026-12-27 audit followups already
  delivered this). `walk_subtree` now recurses the full subtree; the gate
  is a per-level budget — `PROPFIND_INFINITY_MAX_DEPTH = 64`
  (`handlers.rs:572`) — with a `tracing::warn!` on truncation
  (`handlers.rs:1108-1114`), so pathological deep trees and symlink cycles
  terminate with a bounded response (the seen-set loop guard `7534af5`
  covers the re-index walk; the PROPFIND walk rides on the budget).
  Regression test `propfind_infinity_returns_nested_children`
  (`tests/webdav.rs`). Residual: the "UNVERIFIED against specific tool
  versions" clause — no known consumer hit this since the fix.
- **D11. Login Flow parity niceties** — **DONE** (`ee92e4e`). TTL
  900 s→1200 s, tokens 64→128 chars, path-style `/login/v2/flow/<token>`
  URL — plus the iOS-shaped poll fix beyond D11's scope: the poll token is
  now also resolved from the query string (nextcloud/server#50619), the
  shape the iOS client actually sends, which previously answered 400 and
  left the app spinning at `/login/v2`. The legacy query-style approval
  route stays registered so in-flight sessions survive the change.
- **D12. More OCS user fields** — **DONE** (`a15a03b`): `groups` + the
  quota percentage keys (`free`/`used`/`total`/`relative`/`quota`) were
  already emitted (`src/api/ocs.rs`, `d1dd158`); `language`, `timezone`
  and `additional_mail` (JSON-array storage, `<element>` XML / JSON array
  output, self-service `POST /settings/profile` setter with validation and
  audit diff, migration 0012) landed in `a15a03b`.
- **D13. `oc:checksums`, `oc:quota-*` PROPFIND properties** — **DONE**
  (`136f8ae`): `files_metadata.checksum` (migration 0013), SHA-256
  computed from content at index time in both index writers,
  `<oc:checksums>` + `d:quota-used-bytes`/`d:quota-available-bytes`
  emitted on every propstat (unlimited = `-3`), client `OC-Checksum`
  PUT header stored verbatim.
- **D14. `Overwrite` header on MOVE/COPY** — **DONE** (`cd0775c`):
  `Overwrite: F` + existing destination → 412 on MOVE and COPY (sabre
  `Server.php:744-753` parity); absent or any other value overwrites —
  a lenient parse, a deliberate deviation from sabre's 400 so a
  malformed header cannot wedge a sync client. The replaced destination's
  bytes leave `used_bytes` before the new subtree is charged.
- **D15. Housekeeping** — **DONE** (`f10f4d9` + `a93ee6f`):
  `dav-server`, `actix-files`, `rust-embed` removed from `Cargo.toml`
  (`quick-xml` re-added deliberately by CS1 `05cbd7f` for REPORT parsing);
  `docs/reference/API_SPEC.md` created; AGENTS.md tech stack aligned in
  `97de32a` (docs-audit pass).

### Product features (server-side, no client dependency)
- **D16. File versioning** — retention patterns (e.g. 30 daily), 50 %-of-
  free-space cap; no `versions` table today. — **DONE** (`8f35384`):
  overwrites through the DAV PUT path snapshot the displaced bytes to
  `files_versions/` (migration 0014) and charge them to quota; retention =
  per-file cap (`retention.versions_per_file`, 30) plus a cap at
  `retention.versions_space_percent` (50) of free space, evicted lazily,
  oldest-first; OCS v2 `apps/files` versions list/download/restore.
- **D17. File Drop (upload-only public links)** — **DONE** (`188fc23`):
  `upload_only` flag (migration 0015); the landing page renders an upload
  form; anonymous `POST /s/{token}/upload` (write target pinned by
  `locked_target`, owner quota); listing/downloads refuse with 403;
  share modal toggle; OCS `publicUpload`/`public_upload` parity.
- **D18. Favorites (`oc:favorite` + PROPPATCH)** — **DONE** (`028fdf2`):
  PROPPATCH toggles `oc:favorite`; `propstat` emits it; REPORT
  `oc:filter-files` filters on it (migration 0005). See CS2 in
  `docs/planning/CLIENT_API_GAPS.md`.
- **D20. Activity feed** — extend the underused `lifecycle_audit_log`
  (`migrations:100`; only ONBOARD rows are written today). — **DONE**
  (`e2b8f6f`): OCS v2 feed over file-event rows (migration 0016 adds
  indexed `object_type`/`object_id`/`object_name`); global/self/by/files/
  files_favorites/files_sharing filters, per-file `filter` history,
  `filters` menu, `X-Activity-Last-Given` + `?since=` pagination;
  capabilities advertise `activity.apiv2`; write sites at DAV
  PUT/DELETE/MOVE/COPY, web-upload commit, version restore and share
  creation. (Earlier partial state, re-verified at `388b3e1`: the log
  received `ONBOARD`/`SET_PASSWORD`/`USER_EDIT` rows, `f10f4d9`.)
- **D21. File locking (LOCK/UNLOCK + `d:lockdiscovery`)** — **DONE**
  (`8e74707`): advisory locking, one active lock per file (`dav_locks`,
  migration 0017); `X-User-Lock` app protocol (files_lock parity,
  `nc:lock*` properties) + classic RFC 4918 `LOCK`/`UNLOCK`
  (`Lock-Timeout`; `If` token conditionals refresh on match, 412 stale;
  `d:lockdiscovery`); held locks make writes 423; capabilities advertise
  `files.locking` 1.0 + `api-feature-lock-type`. (**UNVERIFIED:** desktop
  still reads the capability; origin in current server master not found.)
- **D23. Complete the offboarding lifecycle** — **DONE** (`82ee831`):
  `active → offboarding → archived → purged` state machine per
  `docs/history/MANAGEMENT_AND_LIFECYCLE.md` §3: `POST /admin/offboard`
  = suspend step (status flip, app-password revocation, `OFFBOARD`
  audit row); `POST /admin/archive` = verified archive (decompress
  round-trip before the destructive wipe) + `.sha256` manifest sidecar +
  `retain_until` from `retention.default_archive_days`, `ARCHIVE` audit
  row; `POST /admin/purge` = delete artifacts → terminal `purged`,
  `PURGE` audit row; lazy retention sweep on admin-page render;
  `REINDEX` audit row; migration 0018 remaps legacy `offboarded` rows.
  Plan archived: `history/plans/OFFBOARDING_LIFECYCLE_PLAN.md`.
- **D24. SSH/rsync spec alignment** — argv parsing / `--safe-links` /
  quota pre-check per `docs/reference/SSH_RSYNC_SPEC.md:40-47` (were
  prefix-match + `sh -c`); `app_passwords.last_used_at` was never
  updated. — **DONE** (`c255f5a` + `d8fdd2c`): shell-style tokenization +
  `rsync --server` argv gate + denied-flag list + direct-argv spawn (no
  `sh -c`); forced `--safe-links`; quota pre-check on pushes;
  `app_passwords.last_used_at` refreshed on Basic-auth verification
  (throttled). `SSH_RSYNC_SPEC.md` re-synced to match in the same
  docs-audit pass.
- **D25. `app_passwords.last_used_at`** hygiene (key-rotation UX). —
  **DONE** (`d8fdd2c`): throttled `touch_last_used` on every successful
  Basic-auth verification; surfaced as the Settings "Last Used" column.
- **D26. Debian package deliverable** — **DONE** (`c4f8271`, 2026-12-23).
  A native Debian package (3.0 source format) is produced as part of every
  build via `dpkg-buildpackage -us -uc -b` (explicit cargo override in
  `debian/rules` — dh-cargo's buildsystem is not auto-detected for
  application packages): release binary at `/usr/bin/my-jcloud`, default
  config shipped as a dpkg conffile at `/etc/my-jcloud/config.toml`
  (Debian layout: `data_dir /var/lib/my-jcloud`, port 8080,
  `proxy_mode = false` per the SEC-ARCH review), hardened systemd unit
  (dedicated `my-jcloud` system account created by postinst,
  `StateDirectory`, `ProtectSystem=full`, `ProtectHome`, `PrivateTmp`,
  `NoNewPrivileges`; dh_installsystemd wires enable/start),
  `Depends: rsync, adduser`, `Recommends: sqlite3, zstd` (mirrors the
  container image), postrm purge removes state + the system account.
  Verified on a trixie host: build, install, service enabled and active,
  lintian clean except `initial-upload-closes-no-bugs` and
  `no-manual-page` (initial-upload artefacts). Containerfile
  (`ca46b12`-era) remains the second delivery artefact.

### Web UI overhaul + admin analytics (added 2026-12-27)

Execution vehicle: `docs/history/plans/WEBUI-OVERHAUL-2026-12-27-PLAN.md` (archived, DONE)
(two parallel agents in worktrees off a Phase 0 foundation commit; per-task
tracker in that file). These triage entries track the *features*; the plan
tracks the *execution*.

- **W1. Drag-and-drop file explorer** — move/copy/delete/rename/restore
  actions on the files page, multi-select, keyboard navigation, breadcrumbs,
  compress-download (tar/zip), trash restore. — **DONE** (plan A1 `8098c92`,
  A2 `a36369d`; `work/web-files-overhaul`).
- **W2. Office preview via Collabora CODE** — WOPI host (`CheckFileInfo`,
  `GetFile`, `PutFile`, `Lock`/`Unlock`/`RefreshLock`, HMAC access tokens),
  discovery XML with live health check, iframe host page. New external
  service dependency; `wopi` config section. — **DONE** (plan A3 `15d2582`,
  A5 `90702dc`; `work/web-files-overhaul`).
- **W3. Image editing** — crop/rotate/flip/resize/filter with original
  preserved + non-destructive derived copies. — **DONE** (plan A4 `b78308c`,
  inline editor A9 `7c271b2`; `work/web-files-overhaul`).
- **W4. Internal sharing** — user-to-user shares (incl. groups),
  shared-with-me inbox, public-link management with passwords/expiration,
  notifications for shares. New `groups`/`group_members` tables (migration
  0011). — **DONE** (plan A6 `ca83d96`; B5 `ad9bfe4`, B6 `980c096`;
  `work/web-files-overhaul` + `work/admin-analytics-and-stubs`).
- **W5. Admin analytics + operational logs** — traffic/attack/login
  analytics from a new `telemetry` table (classifier + retention), admin
  module refactor, user notifications (bell + email digests). — **DONE**
  (plan B1 `ae5265a`, B2 `cb23e3f`, B3 `fc6a0fa`, B4 `7279f4a`, B6
  `980c096`; `work/admin-analytics-and-stubs`).
- **W6. Help center + branding** — in-app help with admin-editable content,
  `[branding]` config section (`app_name`, `github_url`, `tagline`),
  full-viewport shell, lightbox preview. — **DONE** (plan Phase 0 `874e460`,
  A8 `1c6eed4`, A9 `7c271b2`, A10 `2598bac`; `work/web-files-overhaul`).
  Note: the A10 help center is template-static by plan design; admin-
  editable help content was never a plan task (candidate for a future
  triage item if wanted).

### Client API gaps (iOS/mobile surface, added 2026-12-24)

Source for all three: `docs/planning/CLIENT_API_GAPS.md` (CS items, with
acceptance criteria). Trigger: production log `jcloud-3-2.log` (2026-12-24)
— iOS client (Nextcloud-iOS 35.3.1 / NextcloudKit) 404ing on endpoints
the desktop client never probes.

- **D27. WebDAV `SEARCH` + `REPORT` file search** (CS1) — **DONE**
  (`05cbd7f`): RFC 5323 `d:searchrequest/d:basicsearch` plus
  `oc:search-files` REPORT served from the `files_metadata` index; new
  `quick-xml` dep (reverses D15's removal). `oc:filter-files` parses and
  answers empty until CS2. **Blocked by:** —
- **D28. User avatars** (CS3) — **DONE** (`2b9f9e5`): generated
  initials-on-color PNGs at `GET /index.php/avatar/{user}/{size}` (+ legacy
  shape), public + ETag-cached, zero new deps. **Blocked by:** —
- **D29. OCS "apps" surface** (CS4) — **DONE** (`782cce9`): compile-time
  app modules under `/ocs/v2.php/apps/<app>/...` (dashboard widget stub +
  unified-search providers); unknown apps answer a proper OCS 404
  envelope. Builds on the done OCS envelope work (M4, D6). **Blocked
  by:** — (was: D27/CS1, CS5 — both done).
- **D30. `files_sharing` capabilities block** (CS7, added 2026-12-25) —
  **DONE** (`103b42f`): the block (api_enabled + public-link config) is
  emitted in both XML and JSON capabilities payloads; the iOS share sheet
  gates on it. **Source:** `CLIENT_API_GAPS.md` CS7. **Blocked by:** —.
- **D31. `directEditing` apps API** (CS8, added 2026-12-25) —
  **DONE** (`103b42f`): GET capabilities + POST open/create under
  `/ocs/v2.php/apps/files/api/v1/directEditing` for the iOS "Text"
  settings row; mimetypes shared with the web UI. Extends D29's app
  modules. **Source:** `CLIENT_API_GAPS.md` CS8. **Blocked by:** —.

### Nice to have (deprioritized 2026-12-28 — behind the D4 / D12–D17 / D20–D21 queue)

- **D19. External storage mounts** (SMB/SFTP/WebDAV) — no mounts table;
  client syncs whatever the server exposes, so purely additive.
- **D22. Server-side encryption at rest** — plaintext on disk today.

---

## Out of Scope

- **Federated cloud shares** — single-server product; no federation
  endpoints in scope.
- **End-to-end encryption** — optional client feature; needs a keys API;
  deferred indefinitely (plaintext files).
- **Direct links `/f/{id}`** — token-based `/s/<token>` shares already
  cover the use case.
- **Desktop VFS / block-access (Windows Cloud Files)** — purely
  client-side; no server work beyond M5/D3 fixes.
- **`/login/v2/end`** — does not exist in Nextcloud core (verified by grep
  of `ClientFlowLoginV2Controller` + dev manual: init, poll, browser
  login page only). Do not invent it.
- **Browser approval landing URL shape** — query-param token vs.
  NC's cookie-bound session path is invisible to clients (which only open
  the returned `login` string). Minor security note: query tokens land in
  browser history/referer; acceptable for a self-hosted MVP.
- **contacts / calendar** — excluded per brief.
- **Directory-zip GET, `oc:downloadURL`/`dDC`, share attributes,
  `nc:is-encrypted` E2EE properties, PROPFIND REPORT/search** — not
  exercised by sync. (REPORT/search superseded for iOS only by D27/CS1 —
  sync still doesn't need it.)
- **App-password format parity** (ours: 5×5 dash-joined uppercase vs.
  NC's 72-char mixed case) — clients treat it as opaque; the dash-joined
  form is legacy-OC style and fine.

---

## Verification plan before declaring MVP done

1. **Live desktop-client sync session** against a staging instance
   (items M1–M7 are source-verified; client behavior on our *fixed*
   server has not been observed end-to-end). *(DONE 2026-12-23 — V1:
   whole-client sync against production
   `https://papertigerautomatons.ch/` behind Apache2, user sign-off;
   see `docs/history/IRL_TESTS.md` + STATUS.md.)*
2. Confirm Android completes Login Flow without the spurious alert after
   M9. *(DONE 2026-12-24 — user sign-off: after installing `0.1.0-3` the
   iOS client completed Login Flow v2 end to end on production and the
   user confirmed all verification items complete; M9 semantics from
   `88ff6ea`. See `docs/history/IRL_TESTS.md` §"V2 verification".)*
3. **UNVERIFIED items** carried from the audits: whether any client reads
   `status.php extendedSupport`; Android's hard-failure semantics when
   capabilities parsing fails; real consumers of `webdav-root`
   (`remote.php/dav` vs NC default `remote.php/webdav` — desktop hardcodes
   paths, so our divergence is inert); origin of `files.locking` in
   current server master; 424 FailedDependency (historical ownCloud
   semantics; no client branch found); live captures were against
   NC 35.0.4.3 — master-source claims may differ per deployment.
4. **V4 — Re-verify desktop-client sync after the Caddy + Authelia
   cutover.** V1 (2026-12-23) was verified behind an **Apache2 reverse
   proxy**; the Caddy + Authelia path is configured in-repo
   (`deploy/Caddyfile`, `deploy/authelia*`) but not yet deployed, and the
   official client has never exercised it (header trust via `Remote-*`
   stripping + `forward_auth`, proxy_mode interaction). Once Caddy +
   Authelia are live, run one short whole-client sync session and record
   it as an IRL session; until then the login page's "Behind Caddy +
   Authelia" copy describes the target state, not the running stack
   (decision 2026-12-23: template stays as-is — working as designed).
   — **CLOSED (decision, 2026-12-28):** management decided Caddy +
   Authelia will NOT be packaged with my-jcloud — clients front their own
   reverse proxy. Production stays behind Apache2 (the V1-verified path,
   `3429582`); there is no cutover left to re-verify. The 2026-12-23
   template decision stands (login-page copy describes the target state).
   If a client later stands up Caddy/Authelia on their own, the
   header-trust compatibility work (`Remote-*` stripping + `forward_auth`,
   `proxy_mode` interaction) reopens as a new triage item.
5. **V5 — Re-run the iOS client against production after CS1–CS4.**
   Confirm the avatar, search, and dashboard endpoints no longer 404 and
   the features work (see CS6 in `docs/planning/CLIENT_API_GAPS.md`).
   **Partially confirmed:** on-device album **member removal works** on the
   latest build (user sign-off 2026-12-27, production 0.1.0-25; the
   basename-resolution fix `7cfdc05` is production-proven). The remaining
   V5 observations (avatar/search/dashboard on-device) are **ON HOLD** per
   the user 2026-12-27 — the web-UI overhaul plan takes precedence; resume
   them afterwards. **Blocked by:** — (nothing on the server side for the
   confirmed portion).

## Source references

- Login Flow v2: https://docs.nextcloud.com/server/stable/developer_manual/client_apis/LoginFlow/index.html
- WebDAV basic ops & properties: https://docs.nextcloud.com/server/stable/developer_manual/client_apis/WebDAV/basic.html
- Chunked uploads: https://docs.nextcloud.com/server/stable/developer_manual/client_apis/WebDAV/chunking.html
- Trashbin: https://docs.nextcloud.com/server/stable/developer_manual/client_apis/WebDAV/trashbin.html · user manual "Deleted file management"
- Versioning: https://docs.nextcloud.com/server/stable/admin_manual/configuration_files/file_versioning.html
- Sharing: https://docs.nextcloud.com/server/stable/user_manual/en/files/sharing.html · File Drop: https://nextcloud.com/file-drop/
- Client/server sources: `nextcloud/desktop`, `nextcloud/server`, `nextcloud/android`, `sabre-io/dav` (GitHub master; specific file:line citations in the audit reports).