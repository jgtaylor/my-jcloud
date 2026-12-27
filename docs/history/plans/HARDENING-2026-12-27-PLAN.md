# Hardening plan 2026-12-27 — audit follow-ups batch 1

> Scope: six ranked items from `AUDIT-2026-12-27-FOLLOWUPS.md`
> (P-1, P-3/C-2, S-1/C-9, C-1, C-4, P-7), executed autonomously by two
> subagents in separate git worktrees. The main checkout
> (`/home/jgtaylor/workspace/my-jcloud`, branch `main`) is NOT edited by
> the agents; the parent merges both branches afterwards and re-runs the
> full gate. This file is read-only for the agents.
>
> **ARCHIVED 2026-12-27:** all six items executed, merged (`344cd81`),
> gated 186/186, packaged `00186be` and deployed to production as
> `0.1.0-24` (14:19 CET, wire-verified). Tracker below is final.

## Ground rules (both agents)

- **Worktree/branch:** work ONLY inside your own worktree (paths below).
  Never touch the main checkout or the other agent's worktree.
- **Gate, after every item:** `cargo test --workspace` (baseline **181**
  passing — plain `cargo test` skips the `crates/jcloud-media` member),
  `cargo clippy --workspace --all-targets` (0 warnings), `cargo fmt --check`.
- **TDD for anything wire-observable:** RED test first in `tests/webdav.rs`
  (or the nearest suite), then the fix. Perf-only changes without an
  observable contract may skip the RED step but must pass the full gate.
- **Commits:** own identity (`Hermes Agent <hermes-agent@nousresearch.com>`,
  already configured). Pathspec-staged (`git commit -m … -- <paths>`),
  never `git add -A`, never bare `git commit`, never push. One commit per
  item (split further only if a item genuinely needs it). Message:
  `<area>: <what> (<item-id>)` — e.g. `auth: TTL-cache verified DAV auth (P-1)`
  — and cite the audit item id in the body.
- **Production:** `ssh jgtaylor@cloud1.lan` is READ-ONLY (no restarts, no
  deploys, no writes; sudo allowed). DB: `/var/lib/my-jcloud/db/jcloud.db`
  via `sudo sqlite3`. Cred for wire replays: `/tmp/jc_cred` on cloud1.
- **Never stage `AGENTS.md`/`AGENTS.override.md`.** Never modify
  `docs/STATUS.md` (parent owns it).
- **Blocked decisions:** pick the defensible default, record it in the
  commit body, and list it in your final summary. If genuinely stuck,
  finish with the question — the parent relays it (terminal bell).
- Do not deploy. Do not bump `debian/changelog`. The parent handles
  merge + release.

## Agent A — `work/auth-serve` (worktree `../jcloud-auth-serve`)

Owns: `src/auth/**`, the GET/serve stream sites, the quota check path.
Queue (in order):

### 1. P-1 — TTL-cache verified DAV auth (perf, high)

Every DAV request runs a full Argon2id verify (t=3/m=19 MiB) via
`src/webdav/extractor.rs` → `src/auth/app_passwords.rs` →
`src/auth/passwords.rs:22`. Desktop sync = one request per file, so bulk
sync is Argon2-bound.

- **Measure first:** time one `verify_password` locally (quick timing
  test/bench) and note the number in the commit body.
- **Fix:** cache `(user_id, lookup_digest) → UserRow` (or the verified
  password row) for **30–60 s**; skip the Argon2 verify on cache hit.
  Thread-safe container (std `Mutex<HashMap>` is fine; only add `dashmap`
  if measurement justifies it). Look up where the extractor resolves the
  credential and place the cache at that seam.
- **Documented trade-off:** a revoked/deleted app password keeps working
  for ≤ TTL. Best-effort eviction on app-password delete if the delete
  path is trivially reachable; otherwise document.
- **TDD:** an observable "second auth within TTL performs one verify"
  assertion (counter or injectable clock — design is yours; the test must
  not be timing-flaky beyond a generous margin).

### 2. P-7 — `ReaderStream::with_capacity(file, 256 KiB)` (perf, medium)

Mechanical, six sites: `src/webdav/handlers.rs:579,586`,
`src/web/files.rs:191,197`, `src/web/share.rs:591,600`. Confirm the
`tokio-util` version in `Cargo.toml` supports `with_capacity` (0.7.x
does). One commit; gate is the verification (wire behaviour unchanged).

### 3. C-4 — atomic quota check (correctness, medium)

`src/webdav/handlers.rs:996` decides with a stale in-memory snapshot
(`user.used_bytes + total > user.quota_bytes`); the delta is applied
separately at `src/webdav/storage.rs:816-827` (`UPDATE … MAX(0,
used_bytes + ?)`). Two concurrent uploads can jointly overshoot.

(Important consideration) on partial/aborted PUTs: When reserving OC-Total-Length upfront via the
atomic UPDATE, make sure any error or early client disconnect during the
body stream rolls back the unused delta
(adjust_used_bytes(user.id, -(reserved - actual_written))), so an
interrupted upload never permanently leaks quota.

- **Fix:** conditional UPDATE — `UPDATE users SET used_bytes = used_bytes
  + ? … WHERE id = ? AND (quota_bytes < 0 OR used_bytes + ? <= quota_bytes)`
  — and treat `rows_affected == 0` as quota-exceeded (map to the existing
  error/status for the path). Mind the sign: uploads positive, deletes
  negative (negative deltas must not be blocked by the quota clause).
- **TDD:** small quota, two concurrent PUTs that jointly exceed it →
  exactly one succeeds; `used_bytes` ends clamped at quota.

## Agent B — `work/listing-storage` (worktree `../jcloud-listing-storage`)

Owns: the PROPFIND listing path, `src/webdav/storage.rs` search clauses,
the async-IO sweep. Queue (in order — **C-1 only after P-3 lands**):

### 1. P-3/C-2 — delete the per-child stat in PROPFIND (perf high + correctness medium)

The PROPFIND listing in `src/webdav/handlers.rs` stats each child per
entry even though `files_metadata` already stores size/is_dir/mime/mtime
and the batched index query already runs. The fix is **deletion**, not
`spawn_blocking`.

- Use the DB row values for the listing; drop the per-child stat.
- **Behaviour decision (documented in the commit):** the index is the
  listing source of truth; a stale row (e.g. file deleted on disk since
  the last re-index) is repaired by the next re-index — do NOT invent a
  stat-reconciliation layer. Check what existing tests assert (mtime=0
  rows, deleted-on-disk cases) and keep them green or update them
  deliberately.

### 2. C-1 — finish the async-IO migration (correctness, high)

Remaining blocking `std::fs` in the serve/mkcol/put-tail/delete paths →
`tokio::fs` or `spawn_blocking`. Sweep: `grep -n "std::fs" src/webdav/`
(handlers.rs, storage.rs, trashbin.rs). Known sites include
`handlers.rs:690` (post-change open), `:1049`/`:1325` (`set_times`), and
the delete path. Do NOT convert: the auth path (agent A), the PROPFIND
listing you just fixed (P-3), or the search clauses (S-1/C-9, step 3).
Keep the diff minimal per call site; one commit per path group is fine.

### 3. S-1/C-9 — escape LIKE wildcards in `storage.rs` (security, medium)

Three LIKE clauses in `src/webdav/storage.rs` over-match siblings on
`%`/`_` folder names (quota drift, over-delete, silent loss of sibling
public shares on move/re-index). `escape_like` exists but is private in
`src/webdav/reports.rs:197` — share it (move to a `pub(crate)` seam both
modules use) and apply `ESCAPE '\'` in the three clauses.

- **TDD:** sibling folders `100%_test` and `100X0_test`; a search for
  `100%_test` must return only the first; likewise for the share/quota
  paths the clauses guard (verify which queries the audit's three
  symptoms come from before editing).

## Merge plan (parent)

1. Merge `work/auth-serve` → `main`, then `work/listing-storage` →
   `main`; expected conflict surface: appended tests at the end of
   `tests/webdav.rs` (keep both).
2. Full gate on `main`: `cargo test --workspace` (181 + new tests),
   clippy 0, fmt clean.
3. Update `docs/STATUS.md` + `AUDIT-2026-12-27-FOLLOWUPS.md` (checked
   boxes), then propose 0.1.0-24 for deploy (user confirms).

## Progress tracker (parent-maintained)

- [x] P-1 (A) — `9e0b056`, gate 182/182; measured verify ~12.7 ms (t=2, not t=3 — audit claim corrected)
- [x] P-7 (A) — `8b3a6c4`, gate 182/182, six sites converted
- [x] C-4 (A) — `6378426`, gate 184/184; reserve-then-settle + abort rollback; merged to main (fast-forward)
- [x] P-3/C-2 (B) — `1330b58`, gate 182/182; index as source of truth, stat fallback only for never-indexed rows + mtime=0 dir placeholders
- [x] C-1 (B) — `0a5f80a` (handlers.rs) + `b0c36af` (trashbin.rs) + `df81260` (storage.rs + web/files/*); request-path IO async, clippy clean
- [x] S-1/C-9 (B) — `0911f8b`, gate 183/183; escape_like + `ESCAPE '\'` in the three subtree clauses; sibling regression test
- [x] Merge + gate on main — A merged ff at `6378426`; B merged `344cd81` (3 conflicts resolved: PUT quota path keeps the C-4 atomic reserve; tests keep both suites); main gate **186 passed / 0 failed / 1 ignored**, clippy 0, fmt clean
- [x] 0.1.0-24 proposal — `00186be` packaged; deployed to cloud1 2026-12-27 14:19 CET; wire-verified (status.php, PROPFIND 207×44, PUT/GET/DELETE round-trip)
