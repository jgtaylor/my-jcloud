# ANDROID_CLIENT_TEST_PLAN — first on-device Android client testing

> PLANNING · drafted 2026-12-29 for user review (STARTED: 16:53 29-12-2026).
> Server: production `https://papertigerautomatons.ch` (cloud1, my-jcloud
> **0.1.0-29**, Apache2 reverse proxy). Client: official Nextcloud Android
> app (`nextcloud/android`). Accounts available: `jgtaylor` (admin),
> `milan`. Context: V1 (desktop sync) and V2 (login flow, iOS 35.3.1) are
> signed off; Android has never been exercised on a real device — the
> login-flow NPE fix (M9, `88ff6ea`) was verified server-side only.

## Purpose

Confirm the Android client completes its core file flows against
my-jcloud, record every divergence from real Nextcloud, and turn the
findings into backlog items. This is discovery testing: a failure is a
result, not a blocker — we log it, correlate it with the server journal,
and decide whether it is a server defect, a client quirk, or out of scope.

## Prerequisites (before starting)

- [X] Note the Android app version (Settings → About) and the device
      Android version. Pin both here — wire-contract conclusions must
      target the shipped version, not `main`.
      - App version: `35.11` · Android: `12`
- [X] Account to connect will be `bob`.
- [X] Server journal recording window: note the start time so the journal -- 16:53 29-DEC-2026
      can be pulled with `--since` afterwards.
- [X] One small test file (< 1 MB) and one larger file (~100 MB, to touch
      chunked upload — `bigfilechunking=true` is advertised). -- All files in `~/tmp` are available for testing.

## Evidence collection

- Server side (run after the session, or live when something fails):
  `ssh cloud1 'sudo journalctl -u my-jcloud --since "<start>" -o short-iso'`
  — every login-flow approval/completion is logged with user + device.
- Client side: the Nextcloud Android app records requests when debug
  logging is enabled (Settings → About → tap version / developer options
  vary by version). If the app's log is unavailable, server journal +
  user observation only.
- Log-correlation rule: client log = local time, server syslog = local
  time (match directly); tracing timestamps embedded in log lines are UTC.

## Test phases

Each phase: perform → observe → record PASS/FAIL + evidence. Any FAIL is
logged with the exact request (method, path, status) from the journal.

### T0 — Connect via Login Flow v2 (highest risk; first Android contact)

1. Add account, enter `https://papertigerautomatons.ch`. - [**DONE:**
   Outcome: user `bob` now exists.]
2. Expect: browser opens the approval page (`/index.php/login/v2/flow/…`),
   renders as HTML, sign-in with the chosen account. [**DONE:** Outcome: browser opens to the expected page, user signed in successfully.]
3. Expect: app receives the one-shot app password via poll — **no spurious
   error alert** during polling (the M9 404-pending semantics) [**DONE:** Outcome: No abnormal errors were displayed to the client].
4. Expect: account added; server journal shows `login flow approved` then
   `login flow completed` with the device name.
- Watch item: unauthenticated OCS calls return 401 with a bare JSON body
  (no `ocs.meta` block; real NC wraps it). If the app misparses an early
  OCS probe, this is the suspect — record the exact call.
- Watch item: Android's hard-failure semantics when capabilities parsing
  fails are UNVERIFIED (FEATURE_TRIAGE open item). If T0 fails, capture
  whether the failure is silent, a generic error, or a crash.

### T1 — File listing (WebDAV PROPFIND)

1. Browse the account root and one subfolder (create one first via web UI
   or the desktop client).
2. Expect: folder + file entries with names, sizes, and dates; no missing
   entries; pull-to-refresh reflects a file added during the session
   (listing response size grows — the response-size-delta technique).
- Watch item: `webdav-root` divergence (`remote.php/dav` vs NC default
  `remote.php/webdav`) — desktop hardcodes paths, but confirm the Android
  app honors the advertised capability.

### T2 — Upload

1. Upload the small file; watch the progress indicator.
2. Expect: upload completes, file appears in the listing, refresh shows it.
3. Upload the ~100 MB file. Expect: chunked upload succeeds (server
   advertises `bigfilechunking=true`); record duration.
- Watch item: quota accounting on chunked uploads (the quota-bypass fix
  `3614ee7` touched this area).

### T3 — Download + integrity

1. Download the uploaded small file to the device; compare sha256 with the
   source (or size + a visual check).
2. Expect: byte-identical; download progress sane.

### T4 — Rename, move, delete

1. Rename a file; move it into a subfolder; delete it.
2. Expect: each operation reflects on refresh; deleted file lands in
   trashbin (check via web UI or `sudo sqlite3` on the server).
- Optional: restore from trash if the app exposes a trash view.

### T5 — Sharing (OCS shares API; CS9 surface, `103b42f`)

1. Share a file with the other account (`milan` ↔ `jgtaylor`); unshare.
2. Expect: share appears in the recipient's listing; unshare removes it.
- This exercises the client-facing OCS shares API for the first time from
  Android — any shape mismatch is a CLIENT_API_GAPS finding, not a guess.

### T6 — Persistence

1. Close and reopen the app; then log out and back in via Login Flow v2.
2. Expect: session persists; re-login mints a new per-device app password
   (old one remains valid until revoked — record behavior).

### T7 — Feature-surface sweep (record, don't fix)

Walk the app's menus and record what exists vs. fails: photos/albums view,
favorites, file versioning, direct links, notifications, search. For each
failure, capture the exact request from the journal. Output: a gap table
fed into FEATURE_TRIAGE / CLIENT_API_GAPS.

## Known risks (from the record — do not re-derive)

- OCS 401 bare-JSON body (no envelope) — T0 watch item.
- `files.locking` capability origin unverified (D21 follow-up): if the
  Android app reads it and behaves differently, record it.
- Cover art > 64 MiB files: intentional (RC-7 tradeoff) — not a defect.
- Password ≥8 policy applies to account passwords only; login-flow app
  passwords are exempt — not a defect.
- A 404 right after a client mutation may be a race window, not a defect —
  correlate timestamps before changing code (client-compat skill rule).

## Sign-off criteria

- T0–T4 pass (core flows) → Android parity confirmed for the MVP claim;
  gaps from T5/T7 become backlog items with commit-hash-style evidence.
- Any T0–T4 failure → log, correlate with the journal, classify (server
  defect / client quirk / out of scope), and only then propose a fix.

## Results

| Phase | Result | Evidence / divergence |
|-------|--------|-----------------------|
| T0    |        |                       |
| T1    |        |                       |
| T2    |        |                       |
| T3    |        |                       |
| T4    |        |                       |
| T5    |        |                       |
| T6    |        |                       |
| T7    |        |                       |