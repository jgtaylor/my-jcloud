# Audit — error handling & failure paths — my-jcloud

> **Status:** REVIEW — frozen snapshot (2026-12-23). Do not edit;
> fixes are tracked in `docs/planning/` and `docs/STATUS.md`.

**Date:** 2026-12-23 · **Scope:** `src/` (11,826 lines, 27 files: `api/`,
`webdav/`, `web/`, `auth/`, `db/`, `ssh_rsync/`, `config/`, `main.rs`,
`lib.rs`, `error.rs`) + `crates/jcloud-media/` (2,833 lines, 7 files);
`migrations/` and `templates/` consulted only where a failure path reaches
them.
**Method:** Only checks actually executed, all run 2026-12-23 from the repo
root: `cargo check --workspace --all-targets` (clean), `cargo clippy
--workspace --all-targets -- -D warnings` (clean), `cargo test --workspace`
(10 targets, **103 passed / 0 failed / 0 ignored**) — run before the review.
Manual line-level reads of every module listed above; `grep`/`awk` inventories
of `let _ =` (45 sites), `.ok()` (5), `.unwrap()` (23), `.expect(` (27),
`panic!(` (0) classified production vs `#[cfg(test)]`; a 3-digit-literal
histogram over `tests/*.rs`; dependency sources read from
`~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/` (actix-web 4.23.0,
actix-multipart 0.8.11, serde_urlencoded 0.7.1, form_urlencoded 1.2.2) to
establish extractor payload defaults and query/form decoding semantics.
Audited against the `AGENTS.md` conventions (`thiserror` domain errors,
`anyhow` startup, no `unwrap()` in request handlers). No fuzzing, no
live-server runs, no `cargo audit`.

## Verdict

The error-handling architecture is sound: a single `thiserror` `AppError`
with a complete status mapping (`src/error.rs:53-70`), `anyhow` confined to
startup, **zero `unwrap()`/`expect()`/`panic!` in production request-handler
code** (verified by scan across all handler modules and the media crate), and
staged atomic uploads with a documented partial-commit contract
(`src/web/files.rs:968-971`). The defects cluster at the edges. One **High**:
the in-browser editor advertises a 2 MiB limit (`EDIT_MAX_BYTES`,
`src/web/files.rs:1005`) but `edit_save` takes a `web::Form<EditForm>` under
actix's never-raised **32 KiB** default (`src/web/files.rs:2102`), so any text
file above ~32 KiB fails to save with a bare 413 the UI renders without a size
hint — and no test covers it (the round-trip test saves ~49 bytes). Seven
**Medium** findings are systematic swallow-and-report-success patterns:
percent-decode layering that mis-resolves any path containing `%` (and
mis-indexes uploads of such directories), `restore_shares` swallowed at all
four call sites *after* the share row has already been cascade-deleted,
trashbin purge freeing quota for entries it failed to delete, admin writes
that report success without confirming persistence, filesystem errors
collapsed to 404 at eight sites while the delete handler inverts it, and
ssh_rsync pump tasks that can orphan a blocked child process on client
disconnect. Nine **Low** findings are polish. Nothing allows a jail escape or
an auth bypass; the worst flaw is a user-visible feature break with a
one-line configuration fix.

## What's genuinely good

- One `thiserror` domain taxonomy (`AppError`, 14 variants) with a complete
  HTTP mapping; `anyhow` appears only at the startup boundary
  (`src/config/mod.rs`, `src/main.rs`) — matches the `AGENTS.md` convention.
- Zero `unwrap()`/`expect()`/`panic!` in production request-handler code:
  `awk` scans stop at `#[cfg(test)]` and find none across the 9 handler
  modules and `crates/jcloud-media/src/*.rs`. The remaining production
  `expect`s (`src/auth/sessions.rs:100,111`, `src/ssh_rsync/mod.rs:377-379`)
  are sound by construction (HMAC key length; `Stdio::piped()` always set).
- Staged upload protocol: per-part temp files (`.{name}.{nanos}.part`),
  atomic renames, per-file temp cleanup, empty-staging-dir pruning, and an
  explicit comment acknowledging the partial-commit contract
  (`src/web/files.rs:968-971`).
- Quota is enforced before the editor write (`src/web/files.rs:2119-2127`)
  and mid-write on DAV PUT (`src/webdav/handlers.rs:805-835`), with a
  chunked-upload precheck returning 507 (`handlers.rs:788-800`).
- The SQLite connection setup exceeds spec: WAL + `foreign_keys=ON` +
  `synchronous=NORMAL` + `busy_timeout=5000` (`src/db/mod.rs:13-36`).
- `resolve_within` (the path jail) rejects lexical `..` and canonicalizes the
  nearest existing ancestor, with dedicated tests including symlink escapes
  (`src/webdav/storage.rs:1038-1138`).
- Negative-path coverage that does hold up: quota (507), range/206/416, ETag
  deltas, OCS 412, trashbin restore/purge happy paths, media preview players,
  server-side thumbnails.

## Critical / High

### 1. 🔴 Editor saves are silently capped at 32 KiB while the editor advertises 2 MiB — `src/web/files.rs:2102` (P0)

`edit_save` (declared `src/web/files.rs:2098`) takes `form:
web::Form<EditForm>` (`:2102`; `EditForm` at `:2089-2092`). No `FormConfig`,
`PayloadConfig`, or `.limit(` override exists anywhere in `src/` or `tests/`
(grep-verified), so actix-web 4.23.0's `FormConfig::DEFAULT_LIMIT = 32_768`
(`actix-web-4.23.0/src/types/form.rs:236`) applies: an urlencoded body over
32 KiB fails extraction with `UrlencodedError::Overflow` → **413** carrying
actix's own error body, not the app's `{error,message}` JSON
(`src/error.rs:95-102`).

The advertised limit is 2 MiB: `EDIT_MAX_BYTES = 2 * 1024 * 1024`
(`src/web/files.rs:1005`), enforced only when *loading* the editor
(`:1941 if size > EDIT_MAX_BYTES`) and surfaced to the UI as `too_large`
(`:1615-1616`). The editor POSTs the whole file urlencoded
(`templates/file_edit.html:111-118`) and renders failures via
`res.json().catch(() => null)` (`:121-137`) — a bare actix 413 has no JSON
body, so the user sees "Save failed" with no size hint. (The doc comment at
`:2094-2097` also promises a JSON-client path the urlencoded-only extractor
cannot deliver: a `Content-Type: application/json` body gets actix's 415.)

No test exercises the gap: `file_editor_roundtrip` (`tests/web_ui.rs:591`)
saves ~49 bytes (`:647`); the 64 KiB probe at `:1417` uses *multipart* upload
— a different extractor. A grep histogram of 3-digit literals in `tests/*.rs`
shows **413 appears zero times**.

Aggravating: even with the cap raised, `edit_save` never re-checks
`EDIT_MAX_BYTES` (quota check only, `:2119-2127`), so the load/save asymmetry
would persist.

**Why it is risky:** any text file between ~32 KiB and 2 MiB opens in the
editor, renders fine, and fails on save with an opaque 413 — a silent feature
break invisible to users and to the test suite.

**Fix:** (a) set `FormConfig::default().limit(...)` ≥ `EDIT_MAX_BYTES` +
envelope overhead as app data for the `/files/edit` route (or globally);
(b) add an explicit `EDIT_MAX_BYTES` check in `edit_save` so load and save
agree; (c) add a round-trip test saving >32 KiB (e.g. 100 KiB) asserting 200
and content equality; (d) have the UI surface a friendly message for 413/415
instead of `res.json().catch(() => null)`.

## Medium

### 2. 🟡 Percent-decoding is layered inconsistently — query/form params are decoded two-to-three times, upload `dir` not at all — `src/web/files.rs:105-111` (P1)

Established from dependency source: actix decodes query/form values once —
`web::Query<T>` → `serde_urlencoded::from_str`
(`actix-web-4.23.0/src/types/query.rs:86,104`) → `form_urlencoded::parse`,
which does `replace_plus` + `percent_decode` + `decode_utf8_lossy`
(`form_urlencoded-1.2.2/src/lib.rs:39,70-86`). my-jcloud then decodes again:
`resolve_dir` (`src/web/files.rs:105-111`) calls `storage::percent_decode`
internally, and nine `files.rs` sites call it on the already-decoded value:
`:136` (list), `:152` (download), `:536`, `:1044` (`tree_json`), `:1333`
(thumb), `:1548` (`meta_json`), `:1781` (`details_fragment`), `:2041`
(`edit_form` GET), `:2106` (`edit_save`). `edit_save` therefore decodes its
`file` parameter three times (actix + `:2106` + `resolve_dir`).

The multipart upload path is the mirror image: the UI appends `dir` **raw**
(FormData does not encode; `templates/files.html:1127-1147`, `fd.append('dir',
dir)` at `:1128`), and `src/web/files.rs:772-773` passes it to `resolve_dir`
— a single decode of an undecoded value.

`storage::percent_decode` itself lacks the `+`→space handling actix applies,
and on invalid UTF-8 after decoding it silently returns the *original encoded*
string.

**Why it is risky:** any path component containing a literal `%XX`
mis-resolves. A directory named `notes%20final` → UI encodes `notes%2520final`
→ actix decodes `notes%20final` → handler/`resolve_dir` decode to `notes
final` → 404 or wrong file. Uploads are worse: such a directory commits to
the decoded path (`target_dir`, `:773`) while the index loop joins the raw
value (`:941 root.join(&dir).join(name)`), so `sync_entry_row`'s
`std::fs::metadata(...)?` (`src/webdav/storage.rs:406`) stats the encoded path
and returns 503 **after** the bytes are committed.

**Fix:** decode exactly once. Recommended: drop the handler-level
`percent_decode` calls (actix already decodes query/form), keep `resolve_dir`
as the single decode point for every transport, encode `dir`/`dname` on the
client (`templates/files.html:1128,1132`) so multipart and query paths share
one convention, and make the upload index loop use `target_dir` (the committed
path) instead of re-joining the raw `dir`.

### 3. 🟡 `restore_shares` is swallowed at all four call sites — and the share row is already cascade-deleted — `src/web/files.rs:429-431` (P1)

Sites: `src/web/files.rs:429-431` (rename), `src/webdav/handlers.rs:1169`
(DAV move), `src/ssh_rsync/mod.rs:264` (re-index after rsync),
`src/web/admin.rs:441` (re-index after offboard restore). All four are
`let _ = ...restore_shares(...)`.

Aggravating: the rename handler snapshots shares, then `remove_metadata`
deletes the `files_metadata` row, and `public_shares.file_id` is
`REFERENCES files_metadata(file_id) ON DELETE CASCADE`
(`migrations/0001_init.sql:78`) — the old share row is destroyed *before* the
swallowed restore runs. A DB hiccup during re-insertion loses the public link
permanently: no error, no log, and the snapshot (the only copy) is gone.

**Why it is risky:** users rename or move a shared file, the operation
reports success, and the public link silently disappears.

**Fix:** propagate the error (all four handlers already return `Result`), or
at minimum `tracing::warn!` with restored/expected counts; better, perform
snapshot → delete → restore inside one transaction so the cascade cannot
destroy the only copy mid-flight.

### 4. 🟡 Trashbin purge frees quota for entries whose filesystem deletion failed — `src/webdav/trashbin.rs:130-157` (P1)

The `spawn_blocking` purge runs `let _ = std::fs::remove_dir_all(&path);` /
`let _ = std::fs::remove_file(&path);` per expired entry (results discarded,
no per-path collection), then sums `freed` from the DB rows, deletes the rows,
and applies `adjust_used_bytes(-freed)`.

**Why it is risky:** an EBUSY/EACCES/permission failure leaves bytes on disk
while the row is gone and quota is credited — quota permanently under-counts
disk usage, and the orphan is never retried or listed (its row no longer
exists).

**Fix:** collect `(path, Result)` inside the blocking task; only delete rows
and free quota for successfully removed entries (or log failures and retry
next cycle); at minimum `tracing::warn!` per failure.

### 5. 🟡 Admin write paths report success for changes that may not have landed — `src/web/admin.rs:238, 284-306` (P1)

Quota override after user creation: `let _ = sqlx::query("UPDATE users SET
quota_bytes = ? WHERE id = ?")` (`admin.rs:238`). Offboard (`:280-306`):
archive size `std::fs::metadata(&archive_path).map(|m| m.len()).unwrap_or(0)`
(`:284-286`), `let _ = INSERT INTO user_archives ...` (`:288`), `let _ =
UPDATE users SET status = 'offboarded' ...` (`:301`). The schema is real
(`migrations/0001_init.sql:11` `status TEXT NOT NULL DEFAULT 'active'`, `:87-88`
`CREATE TABLE user_archives`), so these are genuine writes being swallowed.

**Why it is risky:** the admin sees success while the user keeps the default
quota, or the offboarded user stays `active` with the archive record missing —
or recorded at size 0 — while the `.tar.zst` exists on disk regardless.

**Fix:** propagate both offboard writes (the match arm already returns a
result), or check `.is_err()` and include the partial failure in the response;
use `?` on the metadata call or record an explicit sentinel size.

### 6. 🟡 Filesystem errors are collapsed to 404 at most sites while the delete handler inverts it — `src/webdav/handlers.rs:30-35` (P1)

`fs_error()` (`handlers.rs:30-35` — with its own comment about KIO/Nextcloud
Desktop PROPFIND) maps ENOENT→404 and other io errors→`Io`→503, and is used at
only three sites: `:576`, `:690`, `:693`. The same file collapses *every* io
error to `NotFound` at `:331` (serve), `:924` (delete), `:1022` (move source),
`:1060` (staging dir), `:1203` (copy source); `src/web/files.rs` does the same
at `:164` (download), `:1343` (thumb), `:1553` (`meta_json`), `:1788`
(`details_fragment`), and `load_editable` maps everything to `"file not
found"` (`:1936`). The delete handler inverts it: `std::fs::metadata(&target)?`
(`files.rs:483`) lets ENOENT surface as 503 `Io` instead of 404, plus a dead
binding `let _ = meta;` (`:499`) — the metadata call exists only as an
existence gate.

**Why it is risky:** EACCES/ELOOP/ENOTDIR on a parent directory reports "not
found" — sync clients treat 404 as "gone remotely" and may delete their local
copy or stop syncing; deleting a missing file returns a misleading 503 that
clients retry forever.

**Fix:** promote `fs_error` to a shared helper (pub in `webdav::storage` or an
error-ext module) and route every `std::fs::metadata`/`read_dir` call through
it; in delete, replace `?` + dead binding with the translator (or an explicit
`exists()` check → 404).

### 7. 🟡 ssh_rsync pump tasks swallow channel-write failures; a vanishing client can orphan a blocked child — `src/ssh_rsync/mod.rs:388-405` (P1)

`let _ = stdout_write.data(stdout).await;` (`:391`) and `let _ =
stderr_write.extended_data(1, stderr).await;` (`:397`) discard channel-write
errors. `expect("stdin piped"/"stdout piped"/"stderr piped")` (`:377-379`) are
sound by construction (`Stdio::piped()` at `:361-363`) but are production
expects in a long-running per-connection task. `resolve_jail_path`'s
`std::path::absolute(root).ok()?` (`:495`) turns any error into a silent
`None`; `tighten_to_0600` discards `set_permissions` (`:633-638`).

**Why it is risky:** on client disconnect the pump tasks end and their
`ReadHalf`s are dropped; the rsync child — held by the task across
`child.wait().await` (`:400`), so `kill_on_drop` cannot fire — can block
forever on a full stdout pipe. One leaked task + child process per
disconnected mid-transfer client, and the failure is invisible because the
write error was swallowed.

**Fix:** on write error, kill the child and break out; replace the `expect`s
with a logged 255 exit; log `tighten_to_0600` failures; propagate or log
`resolve_jail_path` errors.

## Low

### 8. ⚪ Login bootstrap hint fails open on DB errors — `src/web/login.rs:158, 233` (P2)

`any_password_configured(pool).await.unwrap_or(false)` treats a DB error as
"no password configured yet", so a transient DB failure can render the
first-run bootstrap UI on an established install. The authorization decisions
themselves use `?` (`:185`, `:212`), so there is no auth bypass — cosmetic but
misleading during outages. **Fix:** propagate (fail closed) or `tracing::warn!`
and render a neutral hint.

### 9. ⚪ `--config` with no value silently falls back to defaults — `src/config/mod.rs:193-203` (P2)

`parse_config_arg`: a trailing `--config` yields `args.next() == None` →
"no config file requested" → defaults or `/config/config.toml`; a typo
silently uses the wrong config. (An empty `--config=` and an explicit missing
path both error correctly at `:157-163`.) `tests/discovery.rs:150-170` covers
`--config <path>`, `--config=<path>`, and none — not the trailing case.
**Fix:** distinguish "flag present, value missing" → error/exit; add a test.

### 10. ⚪ Upload mtime/file pairing silently truncates on count mismatch — `src/web/files.rs:918` (P2)

`saved_paths.iter().zip(mtimes.iter())` is positional: extra mtimes are
ignored, missing ones skip mtime restoration. The bundled UI sends 1:1
(`templates/files.html:1142`) but API clients need not. **Fix:** explicit
length check or a `tracing::debug!` with the mismatch count.

### 11. ⚪ Overwrite accounting discards non-ENOENT io errors — `src/web/files.rs:810-812` (P2)

`overwritten += std::fs::metadata(&path).map(|m| m.len() as i64).unwrap_or(0);`
— an EACCES read of the existing file counts as 0, so the old size is not
subtracted and the quota delta silently over-charges. **Fix:** `match` on
`Err(e) if e.kind() == NotFound => 0, Err(e) => return Err(AppError::Io(e))`.

### 12. ⚪ Thumbnail width wraps through `as u32` before clamping — `src/web/files.rs:1332` (P2)

`ThumbQuery.w: Option<i64>` (`:1267`) → `(file.w.unwrap_or(THUMB_DEFAULT) as
u32).clamp(THUMB_MIN, THUMB_MAX)`: negative widths wrap to huge positives
(−1 → 4,294,967,295) and clamp to 2048 instead of being rejected; oversized
positives also saturate silently. Bounded, so no out-of-range risk — but the
coercion hides malformed input. **Fix:** clamp as `i64` first, reject `w < 0`
with `BadRequest` (or document the saturation).

### 13. ⚪ Trashbin page silently falls back to a stale user row — `src/web/trashbin.rs:63-68` (P2)

`get_user_by_id(pool, &user.id).await.ok().flatten()` then
`render_trashbin(fresh.as_ref().unwrap_or(user), config)` — a DB error renders
the trashbin with the pre-request `UserRow` (quota/role numbers may be stale)
and no log. **Fix:** propagate, or `tracing::warn!` + mark the page stale.

### 14. ⚪ Directory ETag digest swallows child errors — `src/webdav/storage.rs:198-210` (P2)

`etag_of`: `child_etag = etag_of(&child).await.unwrap_or_default()` (`:205`)
— a child whose etag computation fails contributes an empty string, so two
different directory states can hash equal and a stale directory ETag can
persist. **Fix:** propagate the child error, or `tracing::warn!` and treat the
digest as unstable.

### 15. ⚪ Detached background tasks are unsupervised; startup sweep blocks the async main thread — `src/main.rs:47, 54-65, 72-76` (P2)

`sweep_thumb_cache(&config.server.data_dir)` (`:47`) is a blocking `std::fs`
walk executed on the async main thread before the first request. Both
`tokio::spawn` JoinHandles (stale-part sweep `:54-65`, embedded SSH server
`:72-76`) are dropped — the SSH task logs `run()`'s `Err` but a panic inside
either task is unsupervised and the process keeps serving with the subsystem
dead. (`LogTracer::init().ok()` at `:20` is benign.) **Fix:** keep the handles
and log `JoinError` on shutdown, or re-spawn; move `sweep_thumb_cache` behind
`spawn_blocking`.

### 16. ⚪ `media_kind` and `gather` extension tables have drifted; the sync test misses it — `crates/jcloud-media/src/lib.rs:37-66, 70-93` (P2)

`gather` parses `wave`, `avifs`, `3g2` that `media_kind` never classifies (a
`.wave` file gets RIFF metadata but `media_kind → None` → no player in the
UI); `media_kind` lists `svg, ico, wma, alac, aac, oggva, mts, m2ts` that
`gather` never parses (classified but always empty metadata). `media_kind`
matches on `name.rsplit_once('.')` while `gather` uses `path.extension()` —
dotfile names diverge. The crate's only test,
`media_kind_extension_fallback_matches_gather`, asserts a subset (mp3/ogg/mp4/
mov/m4a) and does not catch the drift. `gather` also reads whole files into
RAM and swallows io errors into `Vec::new()` (`lib.rs:70-93`) — the RAM read
is already on the `SECURITY_TRIAGE.md` open list. The 2026-12-22 media audit's
two findings appear addressed at `ca46b12` (code read; not diff-verified).
**Fix:** derive both tables from one source, align the matching strategy,
extend the test to every extension `gather` dispatches, and log read failures.

## Test coverage gaps

- **No test asserts 413 anywhere.** A grep histogram of 3-digit literals in
  `tests/*.rs` gives 413 → **0**; 400 → **1** (the only one being
  `tests/web_ui.rs:2651` "duplicate email rejected"); the sole 500 literal is
  a `used_bytes` value at `tests/web_ui.rs:1665`, not a status assertion. The
  editor's 32 KiB extractor cap (finding 1) and the payload defaults are
  therefore entirely unexercised.
- `file_editor_roundtrip` (`tests/web_ui.rs:591`) saves ~49 bytes (`:647`);
  the 64 KiB probe at `:1417` uses multipart upload — a different extractor —
  so no test covers a >32 KiB urlencoded body.
- No test drives a path containing `%` or `+` through browse (query) or
  upload (multipart) — the double-decode and raw-`dir` defects (finding 2)
  are unexercised even though the mechanism is proven from dependency source.
- No failure-path tests for: folder-share ZIP mid-stream failure
  (`src/web/share.rs:640-662` — `tracing::debug!` then an unconditional 200 +
  `streaming`), trashbin purge fs failure (`trashbin.rs:130-157`),
  `restore_shares` failure (4 sites), admin offboard partial persistence
  (`admin.rs:280-306`), ssh_rsync stream truncation/disconnect
  (`ssh_rsync/mod.rs:388-405`), or an explicit-missing `--config`
  (`tests/discovery.rs:150-170` covers positives only).
- `tests/ssh_rsync.rs` has exactly 4 tests (push/pull/reindex `:141`, legacy
  fingerprint `:215`, absolute paths `:261`, unknown-key rejection `:344`) —
  none exercises exec failure, channel disconnect, or the `255` exit path.

## Known & already triaged (not re-reported)

- Error-message leakage (`src/error.rs:99` — `message: self.to_string()` puts
  sqlx text and absolute paths on every client) — already on the
  `SECURITY_TRIAGE.md` open list.
- Quota TOCTOU / chunked-upload bypass (auth-time `used_bytes` snapshot;
  `src/webdav/handlers.rs:788-800`) — already on the open list.
- Heavy `std::fs` on async workers (e.g. `edit_save`'s `std::fs::write`,
  `files.rs:2128`) — already on the open list.
- Unbounded payload sizes / `jcloud-media::gather()` whole-file RAM reads —
  already on the open list. (Related but distinct: the *extractor defaults* —
  32 KiB `Form` / 256 KiB `Bytes` (`payload.rs:335`) / uncapped multipart —
  are finding 1's territory.)

## Proposed triage items (hand-off)

- `docs/planning/SECURITY_TRIAGE.md` — propose new stable IDs (existing #1–#7
  unchanged): **#8** finding 1 (editor 32 KiB cap, High), **#9** finding 2
  (decode layering), **#10** finding 3 (`restore_shares` + cascade), **#11**
  finding 4 (purge quota drift), **#12** finding 5 (admin partial success),
  **#13** finding 6 (fs-error classification), **#14** finding 7 (ssh_rsync
  orphaned child).
- `docs/planning/OPTIMIZATION_CANDIDATES.md` — new section "6. Error-handling
  audit follow-ups (2026-12-23)" carrying findings 8–16 (do not renumber
  sections 0–5). Note the pre-existing drift: the file's resolved-notes still
  say "test counts synced to 85" while the suite is 103 — flag for the
  planning owner, do not edit here.
- `docs/STATUS.md` — no test-count change needed (103/103 already recorded);
  optionally add one line to the review index pointing at this snapshot.

## Artifacts

Verification commands (run 2026-12-23 from repo root): `cargo check
--workspace --all-targets`; `cargo clippy --workspace --all-targets -- -D
warnings`; `cargo test --workspace` (10 targets, 103 passed / 0 failed);
`grep`/`awk` inventories as cited per finding; dependency sources under
`~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/` (actix-web-4.23.0
`src/types/form.rs:236`, `src/types/payload.rs:335`, `src/error/mod.rs:103-108`,
`src/types/query.rs:86,104`; actix-multipart-0.8.11 `src/extractor.rs:33-39`;
serde_urlencoded-0.7.1 `src/de.rs:4`; form_urlencoded-1.2.2 `src/lib.rs:39,
70-86`).