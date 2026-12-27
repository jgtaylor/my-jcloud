# Hardening Batch 2 — Execution Plan (2026-12-27)

**Status:** IN PROGRESS · authorised by the user: *"finish all of 1 … fire off your
subagents as before and keep going until all of Hardening Batch 2 is finished, tested,
documented. Don't wait for me (this time only) to push and test."*
Push + package (`0.1.0-25`) + deploy + wire-verify + push-to-origin are PRE-AUTHORISED
for this batch only; the standing no-push-without-decision rule resumes afterwards.

**Scope** (FOLLOWUPS items 3, 8, 9, 10 + the security overlaps proposed with them):

- Item 3 — O-1/P-14: re-index batching (one transaction per re-index, single stat per
  entry, batched `restore_*` INSERT loops; 111.8 s / 100k files today).
- Item 9 — O-2: single-pass `xml_escape`, consolidate the five drifted copies.
- Item 10 — the sixteen low-severity items (S-2/C-6, S-3, S-4, C-3, C-7, C-8, C-10,
  O-3, O-5, O-6, O-8, P-8, P-10, P-11, P-12, P-13).
- Item 8 — readability highs: unify `etag_list_matches`, stale photos docs, N1–N5
  transcription into `OPTIMIZATION_CANDIDATES.md` + actioning them.
- Security overlaps: chunked-assembly quota bypass, CSRF on `GET /logout`, login rate
  limiting, symlink-loop guard, plaintext share-unlock cookie, payload bounds
  (= P-11/P-12/P-13).
- **Deferred with reason** (not in this batch): error-message leakage sweep and
  `gather()` whole-file RAM reads — both are cross-cutting refactors that deserve
  their own batch; record them as open in the follow-ups pass.

**Baseline:** main @ `9685d55`. Last full gate: 186 passed / 0 failed / 1 ignored,
clippy 0 warnings, fmt clean (measured at `344cd81`; docs-only changes since).
Re-measure your own baseline as your first gate run.

**Gate (after EVERY item, in YOUR worktree):**

```
cargo test --workspace            # baseline 186 passed / 0 failed / 1 ignored — must not regress
cargo clippy --workspace --all-targets   # 0 warnings
cargo fmt --check                # clean
```

`cargo test` without `--workspace` skips `crates/jcloud-media` (~39 tests) — never use it.

## Ownership map (exclusive — do not edit outside your set)

**Agent A "dav-core"** — worktree `../jcloud-dav-core`, branch `work/dav-core`:

- `src/webdav/**` (handlers.rs, storage.rs, reports.rs, trashbin.rs, proppatch.rs, albums.rs, mod.rs)
- `src/db/**`, `migrations/**` (A owns ALL new migrations: next numbers 0009, 0010)
- `src/web/admin.rs` (re-index handler only)
- `src/api/ocs.rs` — ONLY the local `xml_escape` fn body (item 9 consolidation)
- NOT yours: everything else under `src/`, `crates/`, `templates/`, `docs/`

**Agent B "web-api"** — worktree `../jcloud-web-api`, branch `work/web-api`:

- `src/web/**` EXCEPT `admin.rs`
- `src/api/**` EXCEPT the `xml_escape` fn in `ocs.rs` (you own everything else there)
- `src/auth/**`, `src/main.rs`, `src/config/**`, `src/error.rs`, `src/lib.rs` (if needed)
- `crates/jcloud-media/**`, `templates/**`
- `docs/planning/OPTIMIZATION_CANDIDATES.md`, `docs/reference/API_SPEC.md`,
  `docs/reference/CLIENT_REFERENCE.md` (only the edits named in your queue)
- NOT yours: `src/webdav/**`, `src/db/**`, `migrations/**`, `src/web/admin.rs`,
  `AGENTS.md` (the user's own uncommitted edit already carries the 7-export media
  contract — neither agent touches it), the plan file, `docs/STATUS.md`,
  `docs/planning/AUDIT-2026-12-27-FOLLOWUPS.md` (parent owns those)

Neither agent: pushes, deploys, touches production (`cloud1.lan`), runs
`scripts/check-docs.sh` (untracked, lives only in the main checkout), edits
`AGENTS.md`, `docs/STATUS.md`, or the plan file. The plan file is READ-ONLY for both.

## Agent A queue (do in order; each item = commit + gate)

1. **Item 3 — re-index batching (O-1/P-14).** `src/webdav/storage.rs::sync_tree` is the
   hot loop behind `POST /admin/reindex` (`src/web/admin.rs:408`): per-row autocommit
   plus a double `stat` per entry; 111.8 s per 100k files. Wrap the walk in ONE
   transaction, stat each entry once (reuse the metadata for the index row), and batch
   the `restore_shares`/`restore_memberships`/`snapshot_*` INSERT loops
   (multi-row INSERT … VALUES or a pipelined transaction — sqlx 0.9 runtime queries;
   remember `INSERT…SELECT` yields no row). Preserve the C-1 snapshot/restore ordering
   (shares + album memberships survive `remove_metadata` cascades — migration 0008 FKs).
   **Fold C-3 in here:** dropped `read_dir` entries (skipped/unreadable) must be
   `tracing::warn`-logged with path + reason instead of silently vanishing.
   TDD: extend the existing re-index/sync tests (shares + memberships survive, row
   counts correct); add a timing assertion only if stable (mark `#[ignore]` candidate
   if flaky under load — do NOT gate on wall-clock).
2. **Item 9 — single-pass `xml_escape` (O-2).** Five drifted copies:
   `webdav/handlers.rs:599` (pub(crate), canonical), `api/ocs.rs:450`,
   `webdav/trashbin.rs:366`, `webdav/proppatch.rs:164`, `webdav/reports.rs:762`.
   Make the handlers.rs copy single-pass (one reserved-capacity String, escape
   `& < > " '` in one scan — match Nextcloud's escape set exactly; diff all five
   bodies FIRST and note any behavioural drift in the commit body), then replace the
   other four with calls to it (ocs.rs: only that fn — delete the local copy, import
   the canonical one). Behaviour must be identical for every existing call site.
3. **Chunked-assembly quota bypass (security, SEC-ARCH-REVIEW.md:79).** The NG chunked
   v2 `.file` assembly MOVE (`src/webdav/handlers.rs` ~1376+, bypass noted at :1099)
   credits `dest_size` to quota unconditionally. RE-VERIFY first whether C-4's
   reserve-then-settle (`6378426`) already covers this path; if still open, route the
   assembly through the same reserve/settle helpers with abort rollback
   (`adjust_used_bytes(user.id, -(reserved - actual))` on error/disconnect).
   TDD: chunked upload whose assembly exceeds quota → 507 and no quota leak.
4. **N2 — `serve` mode enum.** `handlers.rs:499-502` `serve(..., head_only: bool)`
   branched at :510/:550 → `enum ServeMode { Get, Head }` (readability report §1.3).
   Pure refactor; gate proves equivalence.
5. **N3 — `DavTarget` struct.** The DAV dispatcher `run` takes a pile of positional
   args (readability §1.4) → bundle into a `DavTarget`-shaped struct at the call
   boundary. Pure refactor.
6. **S-2/C-6 — `parse_oc_mtime` overflow edge** (`handlers.rs:715`): reject/clamp
   out-of-range X-OC-Mtime values deterministically instead of wrapping. TDD if the
   wire surface (PROPFIND `d:getlastmodified`) changes.
7. **C-7 — `Depth: infinity` walks one level** (`handlers.rs:274-277`): make infinity
   recurse (bounded depth guard, e.g. 64, with a warn on truncation) or document the
   deliberate cap if recursion proves unsafe for the response path — record the
   decision. TDD: nested PROPFIND Depth:infinity returns the nested child.
8. **S-3 — paginate `count+1` saturation** (`reports.rs:493-497,570`): the
   count+1 probe saturates/overflows on large pages — use checked arithmetic and a
   sane page cap. TDD at the SEARCH/REPORT level if wire-observable.
9. **P-8 — ETag from index before SHA256**: serve/generate ETags from
   `files_metadata` when the row is fresh instead of re-hashing file content on every
   request; fall back to content hash only when the index row is missing/stale.
   Verify ETag stability across GET/PROPFIND (clients compare them).
10. **C-10 — `restore_shares` token-collision warn** (`storage.rs:760`): a public-share
    token colliding on restore must `tracing::warn` (and keep the deterministic
    resolution), not silently overwrite.
11. **O-6 — trashbin fetch LIMIT** (`webdav/trashbin.rs`): the trashbin listing fetch
    is unbounded — apply a LIMIT + total-count header semantics consistent with the
    existing pagination style.
12. **Symlink-loop guard (security).** `sync_subtree`/`etag_of`/`copy_tree` walks must
    not loop on symlink cycles: use `symlink_metadata` where the walk descends and/or
    a depth cap with a warn. TDD: a self-referential symlink tree re-indexes without
    hanging.
13. **O-3 — drop 3 redundant indexes** (new migration): identify indexes fully
    shadowed by others (e.g. prefix/duplicate coverage — read `migrations/0004*` and
    all later CREATE INDEX statements), drop them in migration 0009. Note which and
    why in the commit body.
14. **P-10 — indexable SEARCH sort column** (migration 0010 + `reports.rs` SEARCH):
    make the SEARCH ORDER BY column index-backed (composite index on the sort key +
    user scope) so 100k-row sorts don't filesort. Verify with EXPLAIN in a unit test
    or record the plan output in the commit body.
15. **Stale photos comment** (`handlers.rs:205`): "No album storage exists yet" is
    false since the albums work — reword to describe the current behaviour.

## Agent B queue (do in order; each item = commit + gate)

1. **N1 — `StagingOutcome` (readability P0).** `src/web/files/upload.rs:251/262`:
   `break true` / `None => break false` → a named `enum StagingOutcome` (or whatever
   the readability report §1.1 prescribes — read it). Pure refactor; gate proves it.
2. **N4 — `random_token` dedup.** `src/auth/app_passwords.rs:23` (pub) vs
   `src/auth/login_flow.rs:330` (private copy) → one canonical helper, both call it.
   Same alphabet/length contract — verify both call sites' expectations first.
3. **Unify `etag_list_matches` (readability §2.1).** `src/api/ocs.rs:67` is a drifted
   copy of `webdav/handlers.rs:609` — the handlers version handles the `*` wildcard,
   the ocs copy does not. Delete the ocs copy and call
   `crate::webdav::handlers::etag_list_matches` (already `pub(crate)` at launch — no
   dependency on agent A). This CHANGES OCS behaviour for `If-None-Match: *` (now
   matches, RFC-correct); TDD: OCS GET with `If-None-Match: *` on an existing file →
   304, on a missing file → 404/412 per the handlers version's semantics. Check
   existing ocs tests for assumptions.
4. **S-4 — OCS config-value XML escaping.** Config values interpolated into OCS XML
   responses must go through `crate::webdav::handlers::xml_escape` (pub(crate),
   exists at launch). Audit every OCS response builder for raw interpolation; escape
   what needs it. TDD: a config value containing `<>&"'` round-trips as valid XML.
5. **O-8 — skip SHA256 without `If-None-Match`** (`src/api/ocs.rs` reply path): when
   the request carries no precondition headers, don't compute the content hash just
   for the ETag slot — use the index ETag (coordinate with P-8 semantics: index-first,
   hash-on-demand). Measure: the reply path must not read+hash the whole file.
6. **O-5 — `create_share` double query** (`src/web/files/shares.rs:16`): the handler
   fetches state it already has (or queries twice) — collapse to one round-trip
   without changing behaviour or error codes.
7. **P-12 — bound `THUMB_FLIGHTS`** (`src/web/files/thumbs.rs:97` OnceLock map grows
   unbounded): cap entries (evict oldest / LRU-ish) so a long-running server can't
   leak per-thumb state. Keep the in-flight dedup behaviour.
8. **P-13 — bounded thumb reads**: thumbnail generation/read paths must bound memory
   (chunked reads / size caps) instead of slurping whole images.
9. **P-11 — configured max body size**: add a config key (e.g.
   `[server] max_body_size`, sensible default matching today's implicit limit —
   CHECK what actix's default PayloadConfig currently allows and default to a
   documented bound, not a behaviour cliff) and enforce it on upload/chunked paths →
   413 over the limit. TDD: oversized PUT → 413; normal upload unaffected.
10. **CSRF on logout.** `src/main.rs:325-327` registers `GET /logout` (state-changing
    on a GET). Make logout POST-only (update the template link → form/button) or add
    a token check; keep the redirect-to-login behaviour. TDD: GET /logout → 405,
    POST /logout → redirect + session cleared.
11. **Login rate limiting (security).** No throttle on the login form / login-flow-v2
    password attempts: in-memory per-IP (and per-username) failure counter with
    window + lockout, generous defaults (e.g. 20 failures / 5 min), reset on success.
    Must not lock out the proxy-mode admin bootstrap path unexpectedly — read
    `src/web/login.rs` bootstrap semantics first and record the interaction.
12. **Share-unlock cookie (security).** The public-share unlock token is stored
    plaintext in a cookie — hash it at rest (same pattern as app passwords: keep a
    lookup hash for indexed resolution if the cookie is ever queried server-side,
    else plain hash). Preserve unlock UX.
13. **N5 — jcloud-media cursors.** `crates/jcloud-media`: single-letter parser cursors
    → descriptive names (readability §1.6). Pure refactor inside the crate; its unit
    tests are the safety net. Do NOT change the five public items' signatures
    (`MetaEntry`, `media_kind`, `gather`, `cover_art`, `parse_duration_secs`) — the
    user's pending AGENTS.md edit also lists `duration_secs` + `decode_image`; if the
    crate's actual pub-export set differs from that list of seven, DO NOT change the
    crate to match — record the discrepancy in your final summary instead.
14. **Docs (batch-2 slice).**
    - `docs/reference/API_SPEC.md:361` "(no album storage yet)" — stale since the
      albums work; reword. Also C-8: document that `nc-token` public shares require
      the file to be indexed (the behaviour behind the requirement).
    - `docs/planning/OPTIMIZATION_CANDIDATES.md`: add the "N1–N5 (naming audit
      2026-12-23)" section (readability §1.1) transcribing each item verbatim-with-
      pointer + status. Mark N1/N4/N5 DONE with your commit hashes as you land them;
      mark N2/N3 "in progress — agent A" (the parent re-syncs hashes at merge).
    - Bump `Last verified:` on any reference doc you change to the date + the hash of
      YOUR doc commit's parent code state (use `git rev-parse --short HEAD` before
      committing; the parent fixes citations in the final docs pass if needed).

## Conventions (both agents)

- Commit per item: repo convention `feat:`/`fix:`/`refactor:`/`test:`/`docs:` +
  area prefix; body = what/why + verification (test counts) + any decision taken.
  Stage explicitly by pathspec (`git commit -m … -- <paths>`; `git add -- <file>`
  first for untracked files). NEVER `git add -A`. Identity is already repo-local
  (Hermes Agent) — do not change git config.
- TDD (RED first) for anything wire-observable; pure refactors are proven by the gate.
- Harness contracts: see the my-jcloud-testing pitfalls — `http` vs `http_raw_bytes`
  shapes, `--workspace` gate, harness-pinned `instance_id = ocb1smt20ext3`, runtime
  sqlx queries (no compile-time macros), register new routes in BOTH main.rs and the
  test `spawn_server` builder (B only — A's items add no routes).
- Per-file linter noise (edition-2015 false positives) is not real — the workspace
  clippy run is the arbiter.
- Single test failure under parallel load in `tests/ssh_rsync.rs` (SQLite lock on a
  reindex fetch) is a known flake — rerun before touching code.
- **Decision protocol:** you cannot ask the user. Blocked judgement call → take the
  defensible default, record it in the commit body AND your final summary. Genuinely
  stuck → finish the run and return the question; the parent rings the bell.
- Budget coaching: batch independent commands into ONE terminal call; read files in
  large chunks; recon-heavy runs burn the call budget before any code lands. A cap
  hit is a continuation, not a failure — your worktree survives; commit before it
  happens wherever possible.
- Final summary format: per-item DONE/SKIPPED/DEFERRED + commit hash + gate result +
  decisions taken + anything the parent must know for the merge.

## Merge plan (parent, after both agents finish)

1. Verify both worktrees clean + committed (`git status`, `git log`).
2. Merge `work/dav-core` → main first, then `work/web-api` (B's ocs.rs/etag work is
   independent of A's; conflicts expected only in `src/api/ocs.rs` if both touched it,
   and shared test-tail appends — keep BOTH sides, dedupe helpers).
3. Resolve semantically; stage ONLY resolved paths; finish with `git commit --no-edit`.
   The user's dirty `AGENTS.md` + untracked `scripts/check-docs.sh` stay out.
4. FULL gate on main: `cargo test --workspace` + clippy + fmt. The agents' per-item
   results do not validate the merge.
5. Docs pass: STATUS.md snapshot, FOLLOWUPS items 3/8/9/10 → DONE with hashes,
   archive this plan to `docs/history/plans/` + ARCHIVED stamp, fix any citations,
   run `scripts/check-docs.sh` (main checkout only).
6. Package `0.1.0-25` (debian-packaging skill), deploy to cloud1 (baseline dpkg -l +
   systemctl before/after; port 8080; creds on host), wire-verify the changed paths
   (chunked-upload quota, logout POST, rate-limit header behaviour, a PROPFIND +
   PUT/GET/DELETE round-trip), push to origin. Report.

## Progress tracker (parent-maintained — agents do not edit this file)

| Item | Owner | Status | Hash |
|---|---|---|---|
| 3 re-index batching (+C-3) | A | DONE | 19f55f8 |
| 9 xml_escape single-pass | A | DONE | 3a5d45f |
| chunked quota bypass | A | DONE | 3614ee7 |
| N2 ServeMode | A | DONE | aeb4a31 |
| N3 DavTarget | A | DONE | 8244e8f |
| S-2/C-6 mtime overflow | A | DONE | a608770 |
| C-7 Depth infinity | A | DONE | 448493d |
| S-3 paginate saturation | A | DONE | 73ed101 |
| P-8 index ETag | A | DONE | 71bbb16 |
| C-10 token collision | A | DONE | 4893c2c |
| O-6 trashbin LIMIT | A | DONE | 2716b5c |
| symlink-loop guard | A | DONE | 7534af5 |
| O-3 redundant indexes | A | DONE | 944415a |
| P-10 SEARCH sort index | A | DONE | 6d39844 |
| photos comment handlers.rs:205 | A | DONE | 6bd48d4 |
| N1 StagingOutcome | B | DONE | d996ca8 |
| N4 random_token dedup | B | DONE | 4ee5ea7 |
| etag_list_matches unify | B | DONE | fe5cc61 |
| S-4 OCS escaping | B | DONE | 9151ae1 |
| O-8 skip SHA256 | B | DONE | 4b09ba8 |
| O-5 create_share query | B | DONE | 85a68c9 + 4f1d1af |
| P-12 THUMB_FLIGHTS bound | B | DONE | 4729c9c |
| P-13 bounded thumb reads | B | DONE | cf754ef |
| P-11 max body size | B | DONE | 325658a |
| CSRF logout | B | DONE | ecc1593 |
| login rate limiting | B | DONE | 8c12a03 |
| share-unlock cookie | B | DONE | de92143 |
| N5 jcloud-media cursors | B | DONE | f3e266f |
| docs slice (C-8, API_SPEC, OPTIMIZATION_CANDIDATES) | B | DONE | 0b97a4c |
| merge + full gate | parent | DONE | f6ad3ef (207/0, clippy 0, fmt clean) |
| docs pass + archive | parent | pending | |
| 0.1.0-25 package + deploy + wire-verify + push | parent | pending | |