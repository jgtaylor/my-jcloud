# Optimization candidates

> **Status:** PLANNING · tiered backlog.
> **Authoritative for:** performance/correctness work items and their status.

Consolidated from a four-agent review (data plane, UI plane, control plane,
docs/build hygiene) on 2026-12-19, cross-checked against the code by the
maintainer.

Tier 0, 1 and 2 are being executed on `dev`; Tier 3/4 are deferred.
Status legend: `[ ]` pending · `[x]` done · `[~]` partial/decided differently.

## 0. Correctness bugs (fix first)

- [x] **C1 — Thumb cache key has no user id.** Shared `data_dir/thumbs/`, key =
  `FNV1a(rel)-mtime-size-w`; two rsync'd accounts with identical paths (same
  mtime+size) serve each other's thumbnails. (`src/web/files.rs` thumb_key)
  Delivered (`f03b76e`): each user now owns a `users/<username>/thumbs/`
  cache tree (gather sidecars under `<user>/thumbs/gather/`); the legacy
  shared partition migrates lazily by rename on first request, and the
  30-day sweep walks the per-user trees.
- [x] **C2 — Trashbin insert→rename→update is un-transactional.** Rename failure
  leaves an orphan row with empty `storage_path`, counted against quota forever.
  (`src/webdav/trashbin.rs`)
- [x] **C3 — Trashbin page shows stale quota** after restore/purge/empty (HTML
  fallback renders the pre-mutation `user`; the files.rs handlers re-authenticate,
  trashbin.rs does not). (`src/web/trashbin.rs`)
- [x] **C4 — Trashbin GET advertises `Accept-Ranges: bytes` but ignores `Range`**
  — resume-after-interrupt doesn't work. (`src/webdav/trashbin.rs`)

## 1. Quick wins (S effort, low risk)

1. [x] **`[profile.release]` doesn't exist** — add `lto`, `codegen-units = 1`,
   `strip = true`. 20-40% binary-size win, zero code changes. (`Cargo.toml`)
2. [x] **russh ships `aws-lc-rs` by default** — switch to `default-features =
   false, features = ["ring", "rsa"]`; replaces the largest C dep (BoringSSL
   fork) with ring. (`Cargo.toml`)
3. [x] **No `.containerignore`** — build context is ~41 GB (`target/` 39 G +
   `data-test-*/` 2.4 G) for a Containerfile that copies ~6 paths.
4. [x] **`verify_basic_auth` returns `user.id` after loading the full `UserRow`**
   — return the row; deletes the redundant re-fetch at both extractor call sites.
5. [x] **PROPFIND is N+1** — one `SELECT file_id, etag` per child; batch-fetch the
   level once via `idx_files_user_parent`. Hottest op in every sync walk.
6. [x] **`/files/thumb` checks the cache *after* reading the source** — a cached
   thumb for a 50 MB JPEG still costs a 50 MB read (audio re-parses ID3). Move the
   lookup above the read; the key needs only (rel, mtime, size, width).
7. [x] **`/files/tree` loads the entire library per request** — full
   `files_metadata` scan + all share counts to decorate one directory level. Scope
   both queries to `parent_path = ?`.
8. [x] **Login-flow prune scans unindexed `expires_at`** on every
   `POST /index.php/login/v2` — add an index.
9. [x] **SSH host key written world-readable** — reuse the 0600 secret-file
   pattern; `docs/reference/SSH_RSYNC_SPEC.md` §2 documents 0600.
10. [x] **SSH `Drop` re-indexes on *every* connection end** — even a port-scan
   connection pays prune-all + full walk + quota recompute. Gate on a dirty flag.
11. [x] **`purge_expired` runs on every DELETE**, and purge/empty issue 2N
   statements — throttle to ~1 h and batch deletes + one quota delta.
12. [x] **Staging-tree PROPFINDs issue guaranteed-miss DB queries** — skip
   `files_metadata` lookups when `tree == DavTree::Staging`.
13. [x] **OCS `capabilities` re-renders + re-hashes per call** (constant until
   restart); `ocs_user` polled every 60 s has no ETag. Memoize; enable `with_etag`.
14. [x] **`/files/download` + `/s/{token}/download` emit no ETag/Last-Modified/304**
   — the DAV GET already does all three; media previews re-transfer full files on
   every re-open.
15. [x] **Admin offboard reads the whole just-written tar.zst back to SHA-256 it**
   — hash while writing.
16. [x] **`resolve_within` canonicalizes twice per request** — cache the per-user
   canonical root.
17. [x] **Dependency hygiene**: `tokio` `"full"` → used features only; dedupe
   `base64`/`sha2`/`hmac` with their transitive versions; `.gitignore` `target/*`
   → `target/`.
18. [x] **Deploy**: Caddyfile has no `encode` (add zstd/gzip for text types);
   compose.yml has no healthcheck (use `/status.php`); `run-test-env.sh` should
   SIGKILL-escalate and use `$USER`. *(DONE: decision was actix-gzip-only, so
   Caddy `encode` stays out — documented in the Caddyfile header; compose
   healthcheck added (bash /dev/tcp, no curl in slim); run-test-env.sh now
   SIGKILL-escalates and prints `$USER`. Authelia config typo deferred to
   Tier 4.)*

## 2. Medium effort, high value

1. [x] **App-password lookup digest** — add `lookup_hash` (HMAC-of-plaintext at
   creation, indexed); verification becomes a single-row argon2 check instead of N
   device rows, and is immediately correct on deletion (a TTL cache isn't).
2. [x] **Auth query collapse + caching** — session path runs 2 queries
   (revocation watermark + user); collapse to one LEFT JOIN. Optional 30-60 s TTL
   cache for (cookie→UserRow) and (Remote-User→UserRow), evicted on admin
   edits/logout. *(DONE: LEFT JOIN shipped; TTL cache deferred — the JOIN
   already removes staleness.)*
3. [x] **Subtree-scoped re-indexing** — dir MOVE/COPY/restore/rename walk the
   entire user tree. Add a start-path variant; COPY uses a subtree delta instead
   of full `recompute_used_bytes`; drop the redundant `propagate_etags` before
   `sync_tree`. O(library) → O(subtree).
4. [x] **Upload streaming** — each file buffers fully in RAM; a 2 GB drag = 2 GB
   per request. Stream parts to staging temp files with mid-stream quota check,
   temp→rename commit.
5. [x] **Media preview: cache `gather()` output** keyed like thumbs (mtime+size
   fully determine it) and lazy-load the Details box via an HTMX fragment.
6. [x] **Thumb pipeline** — full-resolution decode for a 36 px box; use scaled
   decode (`ImageReader::bounds`) + single-flight per cache key (two concurrent
   requests currently both decode and both write the same temp path).
7. [x] **Blocking I/O on async workers** — zero `spawn_blocking` in the codebase:
   PUT's `std::fs` writes, `copy_tree`/`remove_dir_all`, thumb decode/encode,
   tree `read_dir` all stall actix worker threads.
8. [x] **Missing index**: `public_shares(file_id)` — share-count lookups aren't
   index-backed.
9. [x] **Thumb cache hygiene** — partition by user (fixes C1), send ETag for cheap
   revalidation inside the 24 h browser cache, prune/LRU-cap orphaned entries.
10. [x] **Containerfile**: `libssl-dev` appears unnecessary (TLS-free build per
   its own comment) — test dropping it; runtime `sqlite3`+`zstd` CLIs cost tens
   of MB. *(DONE: `libssl-dev` dropped from the builder — `ldd` shows no
   libssl/libcrypto and a full podman build exits 0 without it.)*
11. [x] **Drop image `"avif"`** if dimension reads still resolve — thumbnails
   encode JPEG-only, so `rav1e` (AV1 encoder, one of the largest dep trees) may be
   dead weight. Test with a generated AVIF first. *(DONE: probe with a
   ffmpeg-generated 64×64 AVIF showed image 0.25's `avif` feature is
   encode-ONLY (ravif/rav1e); the decoder is a separate `avif-native` feature
   that was never enabled, so AVIF thumbnails/dimension reads never worked.
   Dropped `avif`: −47 lockfile packages (rav1e, rayon, rand trees). AVIF files
   still list/download/render in-browser; they get no server thumbnail.
   Re-add `avif-native` + libdav1d if that changes.)*
12. [x] **Compression strategy** — actix-web's compress features are compiled but
   `Compress` is never mounted; either mount it or rely on Caddy (then drop the
   unused features). Dedupe `zstd` 0.13→0.14 either way.

## 3. Larger / strategic (deferred)

1. Tailwind CLI pre-compile (embed static CSS, drop the ~350 KB browser-JIT per
   page load) + HTMX morph-swap or body fragments instead of full-document body
   swaps.
2. Tree virtualization (windowing at 10 k+ rows; search keystrokes re-materialize
   all nodes; sort comparator lowercases twice per comparison).
3. mtime-based incremental `sync_tree` (replace prune-all-then-readd on rsync
   disconnect with a delta walk).
4. SSH server resilience — bind failure is silent; no connection cap.

## 4. Doc drift — resolved 2026-12-21

All eight drift items were fixed during the docs reorg (see
`docs/README.md`): AGENTS.md dependency pins corrected, `DATABASE_SCHEMA.md`
`trashbin` section present, test counts synced to 85, `/files/thumb`
documented in `API_SPEC.md` §2.14, `compose.yml` comment points at
`configuration.yml`, and the stale log framings were superseded by the
`STATUS.md` / reorg banners rather than rewritten in place (history is
append-only).

*(Correction 2026-12-23, flagged by the errors-audit hand-off: "test counts
synced to 85" was already stale when written — the suite reached 103 with
the security-fix and media-audit regression tests. Current count: 103
(81 `my-jcloud` + 22 `jcloud-media`), verified by execution.)*

## 5. Verified already well-optimized (do not re-touch)

Range serving (seek+take, no whole-file reads), PUT streaming with mid-write
quota, ETag machinery (O(1) file etags, `children_digest` from index,
`propagate_etags` stops at unchanged ancestors), O(1) quota deltas, all four
mandated SQLite pragmas + sane pool size, every hot-path index present, session
cookie design (HMAC + watermark revocation + 0600 secret), Login Flow v2 (330-bit
tokens, indexed, single-use consume), argon2 params OWASP-current, config loaded
once, admin dashboard zero per-row queries, RFC-correct range parsing
(unit-tested), extension-based mime/media_kind (no sniffing in listings), lazy
per-directory tree loading client-side, `preload="metadata"`, and
MEDIA_CRATE.md's line counts/public-item claims (exact).

## 6. Error-handling audit follow-ups (2026-12-23)

Source: `docs/reviews/MY-JCLOUD-ERRORS-AUDIT-2026-12-23.md` (frozen;
committed `75a354f`), Low findings 8–16. The High + 7 Medium findings went
to `planning/SECURITY_TRIAGE.md` as #8–#14 — all fixed (`a2118e7`,
`35ac3aa`). Status legend: `[ ]` pending · `[x]` done. Baseline at audit
time: check/clippy clean, 103/103 tests. All nine fixed in `008b3af`
(gates: fmt/clippy clean, 105/105 workspace tests).

- [x] **E8 — Login bootstrap hint fails open on DB errors** (`src/web/login.rs:158, 233`). A DB failure degrades the hint silently; decide fail-open vs fail-closed and log at warn. — fixed `008b3af`: fail-open kept, DB failure now logs a warn at both sites.
- [x] **E9 — `--config` with no value silently falls back to defaults** (`src/config/mod.rs:193-203`). Distinguish "flag present, value missing" → error/exit; add a test. — fixed `008b3af`: `parse_config_arg` returns `anyhow::Result`; bare `--config` and empty `--config=` both error; `tests/discovery.rs` covers both.
- [x] **E10 — Upload mtime/file pairing silently truncates on count mismatch** (`src/web/files.rs:918`). Reject or warn instead of zip-truncating the pair list. — fixed `008b3af`: warns with both counts and applies the overlapping prefix.
- [x] **E11 — Overwrite accounting discards non-ENOENT io errors** (`src/web/files.rs:810-812`). Propagate non-ENOENT errors from the overwrite path instead of counting them as success. — fixed `008b3af`: only NotFound counts as zero; other stat errors propagate via `storage::fs_error`.
- [x] **E12 — Thumbnail width wraps through `as u32` before clamping** (`src/web/files.rs:1332`). Clamp in the wider integer domain before the cast (negative/huge widths wrap). — fixed `008b3af`: clamp in the i64 domain, then cast.
- [x] **E13 — Trashbin page silently falls back to a stale user row** (`src/web/trashbin.rs:63-68`). Re-fetch or propagate; the fallback renders pre-mutation quota. — fixed `008b3af`: the re-read failure propagates; the stale row is kept only if the user row itself is gone.
- [x] **E14 — Directory ETag digest swallows child errors** (`src/webdav/storage.rs:198-210`). A failed child stat silently changes the digest; propagate or record the error. — fixed `008b3af`: child etag errors propagate (a raced delete surfaces as an error; the next PROPFIND recomputes).
- [x] **E15 — Detached background tasks unsupervised; startup sweep blocks the async main thread** (`src/main.rs:47, 54-65, 72-76`). The 30-day thumb sweep runs synchronously at startup; move it onto the existing supervised-task pattern (or spawn it) so a slow filesystem cannot delay bind. — fixed `008b3af`: the sweep is spawned, matching the staging-sweep pattern.
- [x] **E16 — `media_kind` and `gather` extension tables have drifted; the sync test misses it** (`crates/jcloud-media/src/lib.rs:37-66, 70-93`). Derive both tables from one source, align the matching strategy, and extend the drift test to fail on divergence. — fixed `008b3af`: `RECOGNIZED_EXTS` single-sources `media_kind`; `gather` dispatches through a `PARSERS` table; `parser_extensions_are_all_classified` enforces `PARSERS ⊆ RECOGNIZED_EXTS` (105/105).

## 7. LSP doc-comment coverage (2026-12-23)

Source: `docs/reviews/MY-JCLOUD-LSP-DOCS-AUDIT-2026-12-23.md` (frozen;
committed `75a354f`), hand-off LDP1–LDP5. No correctness defects found —
documentation-coverage work only. Context: `jcloud-media`'s public API is
100% documented and matches its five-item contract (`MetaEntry`,
`media_kind`, `gather`, `cover_art`, `parse_duration_secs`);
`cargo doc` is
warning-clean today (`missing_docs` lint enabled + enforced since the
2026-12-23 audit suite), so these are
rust-analyzer hover/completion gaps, not build errors.

**Status: LDP1–LDP5 all fixed** (`2981254`, `68c84dd`, `4b70e91`; gates
fmt/clippy clean, 105/105 workspace tests at each commit). `#![warn(missing_docs)]`
is now enabled on `src/lib.rs` and enforced — all 56 remaining `pub` items
are documented, so the lint is a regression gate, not a backlog.

- [x] **LDP1 (P0)** — `//!` crate docs for `src/lib.rs` + one-line `//!` headers for the 21 undocumented module files (review H1: 22 of 27 `src/` files lack inner docs; 25 bare `pub mod` re-exports). Fixed `2981254` — crate doc names the module map; every module header states the module's responsibility in one line. The `pub mod` re-export docs ride on the target modules' new headers.
- [x] **LDP2 (P0)** — One-line `///` for the 56 undocumented `pub` items in `src/` — 28 extractor form/query structs, `is_admin`/`is_active`/`from_user`, both `write_secret_file` variants (review H2). Fixed `2981254` — extractor docs name the route they feed ("Body of `POST /files/rename` — …"); method docs state the gate each check enforces.
- [x] **LDP3 (P1)** — `# Errors` sections on the 7 documented `Result`-returning `pub` fns; then consider `#![warn(missing_docs)]` once LDP1/LDP2 land (review M1: zero of 69 documented items use any `# Errors`/`# Panics`/`# Examples` section). Fixed `68c84dd` — each `# Errors` lists the `AppError` variants the function can return and when; no `# Panics` added (none of the seven has a panic path, per the review's proposed fix). `#![warn(missing_docs)]` enabled and all 56 remaining items documented (AppError variants with HTTP codes, config/row/context struct fields, `ocs capabilities` + `files rename` fns).
- [x] **LDP4 (P1)** — One-line `///` for the 43 undocumented `pub(crate)`/`pub(super)` items in `jcloud-media` — 21 functions incl. every format entry point, 22 element-ID consts (review M2). Fixed `4b70e91` — each entry point names the formats it parses and the best-effort contract; each const names the Matroska element and its semantics.
- [x] **LDP5 (P2)** — Convert the 5 trailing `//` comments on `ebml.rs` consts to `///` (L1); comment above `compose()` in `deploy/dev/pod.sh` (L2); fold the `admin.rs:528` banner into a struct doc when LDP2 lands (L3). Fixed `4b70e91` — L1 done as part of LDP4 (the consts' trailing comments became their `///` docs); L2 comment block added above `compose()`; L3 banner folded into the `ShareActionForm` struct doc.

## 8. Naming-audit handoff (N1–N5, 2026-12-23)

Source: `docs/reviews/AUDIT-2026-12-27-readability.md` §1.1 (frozen),
hand-off N1–N5 — the readability audit's naming items, delivered through
the hardening batch-2 queues (dav-core + web-api worktrees).

- [x] **N1 (P0)** — Extract the `upload` staging/quota loop into a named
  outcome type (`StagingOutcome`); the loop body becomes a match
  (readability §1.1). Fixed `d996ca8` — `src/web/files/upload.rs` returns
  `StagingOutcome::Committed`/`RolledBack`; the quota loop reads as a match.
- [x] **N2 (P1)** — Replace `serve`'s `head_only: bool` with a named mode
  (`ServeMode`); the bool parameter invited call-site confusion
  (readability §1.1). Fixed `aeb4a31` (work/dav-core) — DAV handlers take
  `ServeMode::Full | Head`.
- [x] **N3 (P1)** — Group the DAV handler path arguments into a `DavTarget`
  struct; rename `run` to `dispatch_dav` (readability §1.1). Fixed
  `8244e8f` (work/dav-core) — `dispatch_dav(target: &DavTarget)` in
  `src/webdav/handlers.rs`.
- [x] **N4 (P1)** — Deduplicate `random_token` into one `pub(crate)`
  definition (readability §1.1). Fixed `4ee5ea7` — single definition in
  `src/auth/app_passwords.rs`; remaining call sites import it.
- [x] **N5 (P2)** — Rename the single-letter parser cursors in
  `jcloud-media` (readability §1.6). Fixed `f3e266f` — the §1.6-named
  cursors plus the remaining single-letter cursors in exif/id3/audio are
  descriptive names; the crate's 39 unit tests pass unmodified.

Related batch-2 readability items (tracker rows in
`docs/planning/HARDENING-2026-12-27-BATCH2-PLAN.md`): `etag_list_matches`
unified (`fe5cc61`); the stale Photos DAV doc line rewritten and the
`nc-token` indexed-file requirement documented (C-8) in the batch-2 docs
slice.
