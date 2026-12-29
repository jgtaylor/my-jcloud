# AUDIT 2026-12-27 — Optimisation

> **Scope:** deep optimisation audit of `my-jcloud` @ `6f11bf4` (main).
> **Focus:** schema/index alignment, iterator-vs-loop patterns, allocation & query
> patterns (N+1, clones), config handling, build/release profile, binary size.
> **Prior art (NOT re-reported):** `docs/planning/OPTIMIZATION_CANDIDATES.md`
> (E8–E16, LDP1–LDP5 closed; Tier 3/4 deferred),
> `docs/reviews/AUDIT-2026-12-27-security.md`,
> `docs/reviews/AUDIT-2026-12-27-correctness.md`.
> **Method:** file-by-file review of migrations/, src/db/, src/webdav/, src/web/,
> src/api/, src/auth/, src/config/, src/ssh_rsync/, Cargo.toml, Containerfile.
> Status: COMPLETE — reconstructed from the subagent's structured payload by
> the parent after it hit the tool-call cap with only this skeleton on disk;
> findings verified against the agent's citations.

## Overall assessment

Schema is acceptably normalised and index coverage matches real query
shapes; the material optimisation headroom is in **write-path batching**
(re-index/restore loops), not in reads. Nothing here overlaps the wave-1
C-1..C-11 or security findings.

## Findings

### O-1 (medium) — Per-row INSERT loops on re-index/restore paths

- **Location:** `restore_shares`, `restore_memberships`,
  `restore_memberships_renamed` (`src/webdav/albums.rs:341-401`); `sync_tree`
  per-file `INSERT OR REPLACE` loop.
- **Evidence:** each restore function executes one `INSERT OR IGNORE ...
  SELECT` per snapshot row — N round-trips after every re-index/rename.
  `sync_tree`'s per-file loop runs as N autocommit transactions.
- **Why it matters:** these paths run on every re-index (ssh_rsync Drop,
  admin reindex, UI rename) and on the 100k-file scale this project is
  stress-tested at; N autocommit transactions dominate there.
- **Fix:** batch into one multi-row statement or wrap in a transaction —
  biggest win on re-index-heavy paths.

### O-2 (low-medium) — `xml_escape` allocates 4 intermediate Strings per call in the hottest loop

- **Location:** `handlers.rs:589` (duplicated in `ocs.rs:450` and
  `reports.rs`).
- **Evidence:** 4 sequential `.replace()` = 4 intermediate String allocs per
  call, invoked per PROPFIND child propstat and per search hit — thousands
  of allocs on a 1000-child PROPFIND.
- **Why it matters:** this is the "chaining hurts clarity/perf" flag: a
  single-pass escaper writing into the output buffer beats four replace
  chains. (Conversely `list_members`/`snapshot_memberships` show good
  `into_iter().map().collect()` chaining that should stay.)
- **Fix:** single-pass escaper into a pre-sized String.

### O-3 (low) — Redundant / low-value indexes

- **Location:** `migrations/0001_init.sql` (`idx_app_passwords_user_id`,
  `idx_users_status`), `0008_photos_albums.sql` (`idx_photos_albums_user`).
- **Evidence:** `idx_app_passwords_user_id` is a prefix of
  `idx_app_passwords_lookup(user_id, lookup_hash)`; `idx_photos_albums_user`
  is a prefix of `UNIQUE(user_id, name)`. `idx_users_status` is near-useless
  (status is ~always 'active'; low cardinality). All add write cost for no
  query benefit.
- **Fix:** drop the three (migration 0009), or document them as deliberate.

### O-4 (low) — OR-blocked index use in subtree queries

- **Location:** `subtree_used_bytes`/`remove_metadata`
  (`WHERE user_id = ? AND (rel_path = ? OR rel_path LIKE ?)`).
- **Evidence:** the OR can defeat the `(user_id, rel_path)` unique index;
  two queries or a UNION would plan better. (Builds on C-9's LIKE-escape
  issue, not a re-report.)

### O-5 (low) — `create_share` double-query

- **Location:** `src/api/apps/sharing.rs`.
- **Evidence:** runs a JOIN existence check then a second `SELECT file_id`
  for the same row — the first query could carry `file_id`.

### O-6 (low) — Unbounded trashbin fetch

- **Location:** `trashbin::fetch_rows`.
- **Evidence:** unbounded `fetch_all` of a user's whole trashbin; retention
  bounds it but a LIMIT/pagination would harden it.

### O-7 (low) — PROPFIND href building churns Vecs

- **Location:** `src/webdav/handlers.rs` (href assembly).
- **Evidence:** `rel.split('/').map(percent_encode_segment)
  .collect::<Vec<String>>().join("/")` per child — Vec churn avoidable by
  encoding straight into the response String.
- **DONE `9cd89e3` (2026-12-29):** resolved at all three sites carrying the
  pattern — `propstat` (handlers.rs), SEARCH report hits (reports.rs),
  album member hrefs (albums.rs). New `storage::percent_encode_segment_into`
  (appends into a caller buffer; escaped bytes written from a const HEX
  table instead of per-byte `format!`) + `storage::encode_path_segments`
  (whole rel path into one pre-sized buffer, separators preserved);
  `percent_encode_segment` now delegates to the into-variant so the
  encoding rules stay single-sourced. Regression test
  `encode_path_segments_matches_segmentwise_encoding` pins the old
  join behaviour (trailing separator, empty segments, append semantics).
  Gate: 300/0/1, clippy 0, fmt clean.

### O-8 (low) — `ocs_reply` hashes the body even without If-None-Match

- **Location:** `src/api/ocs.rs` (`ocs_reply`).
- **Evidence:** SHA256-hashes the body on every capabilities/user request
  even when no `If-None-Match` is present.
- **Fix:** skip the hash when the client sent no INM.

### I-1 (info) — Index/denorm alignment verified good

- `public_shares` (token/file_id/user_id/seq), `trashbin(user_id,
  expires_at)` vs purge query, `ssh_keys`, `login_flow_sessions`,
  `session_revocations` all match their WHERE/JOIN shapes.
  `files_metadata` UNIQUE(user_id, rel_path) + idx_files_user_parent cover
  the PROPFIND batch and per-path lookups.
- `users.used_bytes` delta-maintained via `adjust_used_bytes`, full
  `recompute_used_bytes` after rsync re-index — correct pattern; C-4 (stale
  in-memory value on PUT) is the known correctness gap, not new.
- `user_archives` is write-only in `src/` (single INSERT at admin.rs:282) —
  dead-weight table candidate, not an index problem.
- Config handling clean (figment defaults → TOML → `MYJCLOUD_*` env; secrets
  under `<data_dir>/db/`). Release profile already tuned (`lto="thin"`,
  `codegen-units=1`, `strip=true`); binary 19 MB stripped — healthy.
  `main.rs` never calls `.workers()` — actix defaults to CPU count,
  appropriate for the LAN box.

## Ranked summary (impact/effort)

1. **medium/low-effort:** batch `restore_*` + `sync_tree` INSERT loops
   (transaction or multi-row) — biggest win on re-index-heavy paths.
2. **low/low-effort:** single-pass `xml_escape`; skip ETag hash without INM;
   `create_share` double-query.
3. **low/low-effort:** drop 3 redundant/low-value indexes.
4. **info:** `image` feature trim (the `image` crate pulls 7 decoders;
   trimming unused codec features is the only meaningful binary-size lever
   left), `panic="abort"` evaluation (would remove actix's per-worker panic
   isolation — judgment call, flag only), `user_archives` dead-table note.