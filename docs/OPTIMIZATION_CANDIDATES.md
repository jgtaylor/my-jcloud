# Optimization candidates

Consolidated from a four-agent review (data plane, UI plane, control plane,
docs/build hygiene) on 2026-12-19, cross-checked against the code by the
maintainer. Execution plan: `~/.opencode/plan/optimization-sweep.md`.

Tier 0, 1 and 2 are being executed on `dev`; Tier 3/4 are deferred.
Status legend: `[ ]` pending · `[x]` done · `[~]` partial/decided differently.

## 0. Correctness bugs (fix first)

- [x] **C1 — Thumb cache key has no user id.** Shared `data_dir/thumbs/`, key =
  `FNV1a(rel)-mtime-size-w`; two rsync'd accounts with identical paths (same
  mtime+size) serve each other's thumbnails. (`src/web/files.rs` thumb_key)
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
   pattern; `docs/SSH_RSYNC_SPEC.md` §2 documents 0600.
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

## 4. Doc drift (deferred; only DATABASE_SCHEMA.md is touched by migration 0004)

1. `AGENTS.md:25-26` pins `rust-embed 8.14.0`; it's not a dependency (askama
   embeds templates at compile time, `sqlx::migrate!` embeds migrations).
2. `AGENTS.md:30-31` pins `dav-server 0.12.0`; not a dependency (custom actix
   handlers).
3. `DATABASE_SCHEMA.md` — `trashbin` table + index entirely missing.
4. ~~Test counts stale/inconsistent (README "47 tests" vs docs "62")~~ —
   fixed 2026-12-19: README + docs uniformly say 70.
5. `API_SPEC.md` — `/files/thumb` undocumented.
6. `compose.yml:28` — `authelia/config/config.yml` → `configuration.yml`.
7. `IRL_TESTS.md` header — `data-dev/` framing stale.
8. `PROJECT_STATUS.md` §5 "21 unpushed" → 22.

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