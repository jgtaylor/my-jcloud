# AUDIT 2026-12-27 — Correctness

> **Scope:** deep correctness audit of `my-jcloud` @ `f663f7f` (main).
> **Method:** delegated subagent (50 tool calls; hit iteration cap before
> writing this file — findings reconstructed from its structured payload by
> the parent). Line numbers are approximate (±10) per the agent's note.
> **Verification gate (re-run by the agent, exit 0):**
> `cargo test --workspace` **179 passed / 0 failed**;
> `cargo clippy --workspace --all-targets` **0 warnings**;
> `cargo fmt --check` **clean**.

## Overall assessment

The WebDAV core is solid: the recently fixed wire contracts (`dav_oc_id`
canonical `oc:id`, `oc:fileid` SEARCH special-casing, 207 multistatus,
RFC 9110 Range/416 semantics, trashbin 204 + quota accounting,
WAL/foreign_keys pragmas) are implemented consistently and backed by a green
179-test gate with zero clippy/fmt noise. The real weaknesses are
throughput-oriented rather than correctness-breaking: blocking `std::fs` on
worker threads in the PROPFIND/GET/PUT paths (inconsistent with the
`tokio::fs`/`spawn_blocking` discipline already present in the same files),
unescaped SQL LIKE metacharacters that mis-delete/mis-count for the `%`-and-
`_` filenames the codebase itself tests for, and stale-snapshot quota checks
under concurrent uploads. **No critical findings.** Recommended follow-up:
address the high-severity async item first.

## Findings

### C-1 (high) — Blocking `std::fs` I/O inside async handlers on the hot paths

- **Location:** `src/webdav/handlers.rs:~505` (serve: `std::fs::metadata`),
  `~763` (propstat: `std::fs::metadata` per child), `~870-885` (propfind:
  `std::fs::metadata` + `std::fs::read_dir`), `~1010-1030` (put:
  `create_dir_all`, `File::open`+`set_times`), `~1075` (mkcol: `create_dir`),
  `~1120` (delete: metadata); `src/webdav/storage.rs:~340-420, ~470-540`
  (`sync_entry_row`/`sync_subtree` std::fs calls).
- **Evidence:** propfind: `let meta = std::fs::metadata(abs).map_err(|e|
  fs_error(e, abs))?; ... std::fs::read_dir(abs)`; put:
  `std::fs::create_dir_all(parent)?;` and `std::fs::File::open(abs)?.set_times(...)`.
- **Why it's wrong:** blocking calls in async context run on actix worker
  threads; a slow disk or deep directory stalls the worker for the whole
  walk. The same files already use `tokio::fs` for the PUT body stream and
  `spawn_blocking` for `remove_dir_all`, so the discipline is inconsistent,
  not absent.
- **Fix:** route propfind/serve/mkcol/put-tail filesystem access through
  `tokio::fs` or `spawn_blocking` (the established pattern); priority order:
  propfind children walk, serve metadata, sync_subtree.

### C-2 (medium) — Per-child stat and subtree-walk ETag fallback inside the PROPFIND listing loop

- **Location:** `src/webdav/handlers.rs:~763-790` (propstat), `~885-905`
  (batched child_rows query exists but stat remains).
- **Evidence:** the batch query `SELECT rel_path, file_id, etag, favorite ...
  WHERE parent_path = ?` was added to avoid per-child lookups, yet propstat
  still calls `std::fs::metadata(abs)` for every child and, when no row
  exists, falls back to `children_digest` (subtree DB walk) or `etag_of`
  (disk walk).
- **Why it's wrong:** the stated goal of the batch query ("the UI polls these
  constantly") is undercut: N stats per listing plus unbounded fallback walks
  on the worker thread for never-indexed entries.
- **Fix:** derive is_dir/size/content-type/last-modified from the indexed row
  (`size_bytes`, `is_dir`, `mime_type`, mtime exist in `files_metadata`);
  stat only when the row is missing, and make that fallback async.

### C-3 (medium) — `read_dir` entry errors silently dropped — index can diverge from filesystem with no signal

- **Location:** `src/webdav/handlers.rs:~880` (propfind `.filter_map(|e|
  e.ok())`); `src/webdav/storage.rs:~480` (sync_subtree `.filter_map(|e|
  e.ok())`); `handlers.rs:~735` (preserve_times `let _ = file.set_times(times)`).
- **Evidence:** both propfind and sync_subtree drop entries whose readdir/
  metadata fails; sync_subtree then computes directory ETag digests from the
  incomplete set.
- **Why it's wrong:** AGENTS.md: no silently-ignored results. In sync_subtree
  this is substantive, not cosmetic: filesystem is the source of truth, and a
  skipped entry bakes index/FS divergence into the propagated directory ETags
  invisibly.
- **Fix:** log (debug/warn) each dropped entry; in sync_subtree count
  failures and surface them so re-index drift is detectable.

### C-4 (medium) — PUT quota checks use the stale in-memory UserRow snapshot under concurrency

- **Location:** `src/webdav/handlers.rs:~985-1000` (OC-Total-Length pre-check
  `user.used_bytes + total > user.quota_bytes`) and `~1035-1045` (mid-write
  `user.used_bytes - old_size + written > user.quota_bytes`).
- **Evidence:** `user` is loaded at authentication; concurrent uploads mutate
  `users.used_bytes` via `adjust_used_bytes` between snapshot and write;
  `MAX(0, used_bytes+delta)` keeps the DB sane but quota is over-committed
  between checks.
- **Why it's wrong:** Nextcloud's QuotaPlugin re-reads available space at
  write time; with `max_connections(10)` and multiple workers the snapshot is
  stale by construction, so N concurrent uploads can each pass on the same
  base.
- **Fix:** make the check atomic: `UPDATE users SET used_bytes = used_bytes +
  ? WHERE id = ? AND (quota_bytes < 0 OR used_bytes + ? <= quota_bytes)` and
  inspect `rows_affected`, or document the soft-limit behavior explicitly.

### C-5 (low) — `canonical_root` cache: mutex held across blocking canonicalize

- **Location:** `src/webdav/storage.rs` (`canonical_root
  OnceLock<Mutex<HashMap<PathBuf, PathBuf>>>` per prior reads).
- **Evidence:** cache miss locks the mutex and performs
  `std::fs::canonicalize` while holding it.
- **Why it's wrong:** lock-held-across-blocking-FS: on a slow/network
  filesystem one canonicalize serializes every concurrent resolve for all
  users, not just the missing path.
- **Fix:** canonicalize outside the lock, insert under it (double-checked),
  or switch to a per-user `OnceLock<PathBuf>`.

### C-6 (low) — `parse_oc_mtime`: negation of `i64::MIN` overflows (debug panic in a handler)

- **Location:** `src/webdav/handlers.rs:~700-715` (`parse_oc_mtime`).
- **Evidence:** `let secs = secs.trunc() as i64;` then for negatives
  `(-secs) as u64` — a float beyond i64 range saturates to `i64::MIN` via
  `as`, and `-i64::MIN` panics in debug builds.
- **Why it's wrong:** client-supplied header reaches a panic path in
  handlers, violating the no-unwrap/no-panic-in-handlers rule (AGENTS.md
  rule 4). (Also reported by the security audit as S-2.)
- **Fix:** use `i64::try_from(secs.trunc())` mapping overflow to BadRequest,
  or clamp before negation.

### C-7 (low) — Depth: infinity conflated with 1 — one-level walk only

- **Location:** `src/webdav/handlers.rs:~845-850` (`match depth { "0" => 0,
  _ => 1 }`).
- **Evidence:** `"infinity"` walks exactly one level; grandchildren are never
  listed.
- **Why it's wrong:** RFC 4918 §9.4.3: infinity = entire bounded subtree.
  Real Nextcloud walks fully; the desktop client relies on it for deep
  first-sync discovery. Under-reports on deep trees.
- **Fix:** iterate levels until no children for `"infinity"` (or reuse
  sync_subtree's stack walk); if the limit is a deliberate cost choice,
  record it as an accepted limitation beside the oc:id one.

### C-8 (low) — nc-token on a valid file that lacks an index row answers 403

- **Location:** `src/webdav/handlers.rs:~400-415` (run: token_file_id check).
- **Evidence:** `SELECT file_id FROM files_metadata WHERE user_id = ? AND
  rel_path = ?` → `got.map(...) != Some(want_file_id)` → Forbidden; None
  (unindexed but existing file) fails the same way.
- **Why it's wrong:** the no-token path would serve the file after on-disk
  resolution; the tokenized path 403s on it. Binding to file_id is correct by
  design, but the unindexed-file failure mode is inconsistent and confusing.
- **Fix:** document that direct URLs require an indexed file (true in the
  normal flow, since tokens are issued from indexed media), or fall back to
  an on-disk check when the row is absent.

### C-9 (low) — Path-prefix LIKE without ESCAPE — `%` and `_` in filenames over-match

- **Location:** `src/webdav/storage.rs:~935-965` (`remove_metadata`,
  `subtree_used_bytes`: `rel_path LIKE ?` bound to
  `format!("{rel_path}/%")`).
- **Evidence:** LIKE patterns are built from raw user-chosen paths; rel_path
  `100XYZoff/x` matches the pattern `100%_off/%` built from `100%_off`.
- **Why it's wrong:** SQL LIKE metacharacters are unescaped; the codebase's
  own tests show `%` in filenames is a real shape (IRL test 2026-12-25).
  DELETE quota deltas and subtree sums can over/under-count for such names.
  (Same finding as security S-1 — corroborated by two independent audits.)
- **Fix:** add `ESCAPE '\'` and escape `%`, `_`, `\` in the bound prefix —
  or use a metacharacter-free range predicate (`rel_path >= rel || '/' AND
  rel_path < rel || '/' || <max-char>`), which is also index-friendly.

### C-10 (low) — `restore_shares` drops token-collision shares silently

- **Location:** `src/webdav/storage.rs:~760-810` (`restore_shares`:
  `ON CONFLICT(token) DO NOTHING`; `restored += inserted.rows_affected()`).
- **Evidence:** a snapshot whose token already exists is skipped with no log;
  the returned count conflates "file genuinely gone" with "token collision".
- **Why it's wrong:** a collision means the share's old URL becomes
  unreachable after the rebuild — worth a `tracing::warn`. The upsert also
  silently depends on token being UNIQUE; a future migration dropping it
  turns DO NOTHING into plain inserts.
- **Fix:** warn when `rows_affected == 0` but the new file_id exists; keep
  counts, add observability.

### C-11 (info) — jcloud-media boundary is clean, but AGENTS.md documents five public items while the crate exposes seven

- **Location:** `crates/jcloud-media/src/lib.rs:30` (pub use
  `util::parse_duration_secs`), `:36` (`MetaEntry`), `:135` (`media_kind`),
  `:175` (`duration_secs`), `:250` (`gather`), `:273` (`cover_art`), `:302`
  (`decode_image`); consumers: `src/web/files/{api,editor,thumbs,media}.rs`.
- **Evidence:** root crate imports only `media_kind`, `gather`, `cover_art`,
  `duration_secs`, `decode_image` (+ the re-exported `parse_duration_secs`);
  no format knowledge leaked into `src/` (`thumbs.rs:348` confirms decoding
  lives inside `jcloud_media::decode_image`).
- **Why it's wrong:** not a code defect — AGENTS.md/AGENTS.override.md say
  "five public items (MetaEntry, media_kind, gather, cover_art,
  parse_duration_secs)" but `duration_secs` and `decode_image` are also
  consumed and are legitimately public. The docs are stale relative to the
  crate.
- **Fix:** update the AGENTS.md contract to seven items (or document
  decode_image/duration_secs as part of the boundary) so future agents don't
  "fix" correct code.

## Verified correct (no action)

Contracts checked and found correct: `src/db/mod.rs:30-42` (WAL +
`synchronous=NORMAL` + `foreign_keys=ON` + `busy_timeout=5000` on every
pooled connection via after_connect/raw_sql); `handlers.rs:~505-525,
~560-585, ~795-812, ~1110-1135` (oc:fileid bare integer, oc:id via dav_oc_id
`{file_id:08}{instance_id}` with root sentinel `root-<username>` — safe: root
never album-listed, so splitOcId never sees it; PROPFIND always 207; Range:
`bytes=0-` on empty → 416 `bytes */0` (RFC 9110-correct), suffix ranges
saturate correctly, first-range-only documented; HEAD on collection →
200/Content-Length:0 per desktop-client rationale, GET on collection → 404;
DELETE → trashbin (files tree) or hard delete (staging) → 204; trashbin bytes
counted in recompute_used_bytes; join errors mapped with `??` correctly).
`storage.rs:~1014-1065` Range parsing verified panic-free. sqlite:// URL
construction noted as a minor edge (paths with `?` or `#` untested) —
optional `SqliteConnectOptions::new().filename()` hardening.

## Summary table

| # | theme | severity | finding |
|---|---|---|---|
| C-1 | async | high | Blocking std::fs in propfind/serve/put/mkcol/delete hot paths |
| C-2 | async | medium | Per-child stat + subtree-walk ETag fallback in PROPFIND loop despite batched query |
| C-3 | rust | medium | Silently-ignored read_dir errors → index/FS drift without signal |
| C-4 | wire | medium | PUT quota checks on stale in-memory used_bytes snapshot |
| C-5 | async | low | canonical_root mutex held across blocking canonicalize |
| C-6 | rust | low | parse_oc_mtime i64::MIN negation panics in debug |
| C-7 | wire | low | Depth infinity conflated with 1 |
| C-8 | wire | low | nc-token 403 on valid-but-unindexed file |
| C-9 | sql | low | LIKE '{rel}/%' unescaped — %/_ filenames over-match |
| C-10 | sql | low | restore_shares silent token-collision drop |
| C-11 | docs | info | AGENTS.md says 5 jcloud-media public items; crate has 7 — docs stale, code clean |