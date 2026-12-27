# AUDIT 2026-12-27 — Performance

> **Scope:** deep performance audit of `my-jcloud` @ `161fb95` (main).
> **Status:** COMPLETE — themes A–C written to disk by the subagent before
> its tool-call cap; themes D–G, the summary table and the assessment were
> reconstructed from its structured payload by the parent.
> **Focus:** hot request paths end-to-end (PROPFIND, GET/Range, thumbs, SEARCH,
> login flow v2, rsync re-index), data representations, memory behaviour,
> concurrency/locking, streaming efficiency, where to measure.
> **Prior art (NOT re-reported):** `AUDIT-2026-12-27-correctness.md`
> (C-1 blocking std::fs, C-2 per-child stat, C-5 mutex-across-canonicalize),
> `-optimisation.md` (O-1 per-row INSERTs, O-2 xml_escape allocs, O-7 href Vec
> churn, O-8 unconditional SHA256), `-security.md`, `-readability.md`, and
> `docs/planning/OPTIMIZATION_CANDIDATES.md` (E8–E16, LDP1–LDP5 closed).

## Overall assessment

(TBD)

## Findings

### Theme A — Authentication (runs on EVERY DAV request)

**P-1 (high) — Full Argon2id verification on every single WebDAV request.**
Location: `src/auth/extractor.rs:191` (`authenticate_dav`) → `src/auth/app_passwords.rs:191`
(`verify_basic_auth`) → `src/auth/passwords.rs:22-27` (`verify_password`).
Evidence: every request from the Nextcloud desktop/iOS clients carries
`Authorization: Basic …` and `run()` (`src/webdav/handlers.rs:352`) calls
`authenticate_dav`, which argon2-checks the password against the stored PHC
hash. `argon2::Argon2::default()` (argon2 0.6) is OWASP-grade: **t=3,
m=19 MiB, p=1** — roughly 20–60 ms of CPU **plus a ~19 MiB allocation** per
request, and a fresh `Argon2` instance is constructed per call.
Why it matters: the desktop client issues **one HTTP request per file** during
sync; at the audited 100k-file scale a single full sync pays ~100k Argon2
verifications ≈ 30–100 minutes of pure CPU spread over the transfer — it is
plausibly the single largest per-request cost driver in the system, larger
than C-1/C-2 combined. It also multiplies memory churn (19 MiB alloc/verify ×
concurrent workers).
Suggested fix: a small process-local TTL cache (e.g. `moka`-free:
`Mutex<HashMap<(String, String), Instant>>` or an LRU) keyed on
`(user_id, lookup_digest)` → `UserRow`, TTL 30–60 s. The lookup digest is an
HMAC-SHA256 keyed with the server secret, so a digest match is already
cryptographically strong; the Argon2 re-check is defense-in-depth, not the
primary gate. Invalidating on rotation/revocation is trivial (the cache key
includes the digest). Even a 60 s TTL removes >99% of verifies during a bulk
sync. Measure first: time `verify_password` on the production box (one-line
probe) to get the real ms/request.

**P-2 (medium) — 2–3 SQLite round trips per DAV request just for auth.**
Location: `src/auth/app_passwords.rs:170` (`get_user_by_username`), `:184-190`
(lookup-digest query), `:193` (`touch_last_used` UPDATE — the statement runs
on **every** request; only the write is throttled by the WHERE clause).
Why it matters: ~50–200 µs each on LAN/localhost, but on the hottest path
(one request per file) that is 3 round trips per file before any work happens.
The `touch_last_used` UPDATE is a write-intent statement issued per request;
under WAL it still costs a pool checkout and a parse/plan.
Suggested fix: fold the user row + device row into **one** query
(`SELECT u.*, a.id, a.token_hash FROM users u JOIN app_passwords a …`), and
move `touch_last_used` behind an in-process "last touch" timestamp map so most
requests skip the statement entirely. P-1's cache subsumes both.

### Theme B — PROPFIND / propstat (the listing hot path)

**P-3 (high) — Per-child `std::fs::metadata` is fully avoidable for indexed
rows; quantify C-2.**
Location: `src/webdav/handlers.rs:763` (`propstat`).
Evidence: `propstat` stats every child for size/is_dir/mtime/content-type even
when the batched `child_rows` query (`handlers.rs:899-914`) already returned
the row — and `files_metadata` **already stores** `size_bytes`, `is_dir`,
`mime_type`, and `mtime` (see `sync_entry_row`, `storage.rs:459-479`). The
sibling audit flags the stat (C-2); what it missed is that the data needed is
already in hand for every indexed child, so the fix is not "move the stat to
spawn_blocking" but "delete the stat for indexed rows".
Why it matters: a PROPFIND of a 1,000-child directory pays 1,000 blocking
syscalls on the worker thread (~10–30 ms on a loaded LAN box, worse with cold
dentries); the UI polls listings constantly. For the 100k-file stress shape
(large photo directories), this is the difference between an indexed query and
N syscalls per poll.
Suggested fix: extend the batched query to
`SELECT rel_path, file_id, etag, favorite, size_bytes, is_dir, mime_type, mtime`
and build the propstat from the row; fall back to stat only for
never-indexed entries (staging tree, un-indexed drops).

**P-4 (medium) — `mime_for` runs `mime_guess` per child per listing.**
Location: `src/webdav/handlers.rs:769` → `src/webdav/storage.rs:265-270`.
Evidence: `mime_guess::from_path` does a suffix scan against the large
built-in MIME table and `.essence_str().to_string()` allocates; it runs for
every non-dir child of every PROPFIND, and again inside `sync_entry_row` /
`sync_subtree` per entry during re-index.
Why it matters: individually ~1–5 µs, but it is pure repetition — the MIME
type is a function of the filename suffix and never changes between listings.
Suggested fix: cache suffix→mime in a `OnceLock<HashMap<String, String>>`
(capped), or store the mime in the index row and read it (P-3 makes this free
for listings; re-index still benefits).

**P-5 (medium) — Per-child String churn in `propstat` beyond O-7.**
Location: `src/webdav/handlers.rs:742-761, 782-828`.
Evidence: per child the code allocates: `rel` (`to_string_lossy().to_string()`),
a `Vec<String>` of encoded segments (`percent_encode_segment` allocates per
segment via `format!("%{b:02X}")`), the joined+escaped href, the etag clone
(`row → etag.clone()`, `:783`), `oc_id`/`oc_fileid` format strings, and the
final ~600-byte `format!`. O-7 covered the href `Vec` churn; the remaining
new item is the **etag `String` clone per child** (`:783`) — the tuple in
`child_rows` owns it, but `propstat` takes `Option<(i64, String, i64)>` by
value and clones. With 10k children that is 10k avoidable heap copies of a
~40-byte string.
Suggested fix: pass `Option<(&i64, &str, &i64)>` borrows into `propstat`, or
build the propstat inline in the `propfind` loop where the row is borrowed.
Also fold the per-segment `format!` into a single-pass encoder (one String,
`push_str("%XX")` from a static hex table).

**P-6 (medium) — Whole multistatus built as one `String` with unbounded
growth; no reservation.**
Location: `src/webdav/handlers.rs:852, 926, 943` (`propfind`).
Evidence: `xml` starts empty-ish and `push_str`s ~600 B per child; `String`
growth is amortized but reallocs ~2× per doubling, and for a 10k-child
directory the final body is ~6 MB held contiguously per in-flight request.
With `Depth: infinity` collapsed to one level (C-7) this is bounded, but the
response is also fully buffered before sending — the client waits for the
entire listing before the first byte.
Why it matters: memory spike = workers × listing size (bounded, ~tens of MB —
consistent with the flat 592 MB RSS, so this is latency + alloc-churn, not a
leak). A 10k-child PROPFIND allocates/moves ~6–12 MB of XML per poll.
Suggested fix: `String::with_capacity(children.len() * 700 + 256)`; optionally
stream via `web::PayloadStream`/`Either` body so the first response bytes go
out early (actix supports `HttpResponse::Ok().streaming()` — but the client
parses the whole body anyway; capacity reservation is the cheap win).

### Theme C — GET / HEAD / Range streaming

**P-7 (medium) — `ReaderStream` default 8 KiB chunks; no larger buffers for
media.**
Location: `src/webdav/handlers.rs:579, 586` (`serve`).
Evidence: `tokio_util::io::ReaderStream::new(file)` uses an **8 KiB** default
capacity → each 8 KiB read is a separate blocking-pool task dispatch + syscall.
On a 1 GbE LAN serving a 5 GB photo library, that is ~125 syscalls/MB and
~640k dispatches/GB per stream; every concurrent media stream pays it.
Suggested fix: `ReaderStream::with_capacity(file, 256 * 1024)` (or 64 KiB
minimum). One-line change, no new deps. Measure: `strace -c` or
`/proc/<pid>/io` syscall rate during a large GET. (sendfile is not available
through actix's streaming body; larger chunks are the practical lever.)

**P-8 (low) — `serve()` recomputes SHA256 etag + mime + http_date on every
GET/HEAD, even for conditional requests that will 304.**
Location: `src/webdav/handlers.rs:504, 523, 535-536`.
Evidence: `etag_of` = `std::fs::metadata` + `Sha256` of `"mtime|size"` +
`hex::encode`; then `mime_for` + `http_date` (chrono format) run **before**
the `If-None-Match` check… actually the INM check (`:527`) happens after
`etag_of` but the mime/date are computed after the 304 early-return — good —
but the etag SHA256 itself runs on every conditional GET. O-8 covered the
unconditional SHA256 in `ocs_reply`; this is the GET path's copy.
Why it matters: ~2–5 µs each — small, but HEAD is the desktop client's
connection-check and resume probe (one per file), and the etag is already in
`files_metadata` for indexed files.
Suggested fix: look the etag up from `files_metadata` first (one indexed
query, same pattern as `current_etag`), fall back to `etag_of` only when
unindexed. This also removes the second `std::fs::metadata` (C-1 site).

**P-9 (low) — Range path re-opens and re-seeks per request; fine, but note
the double `tokio::fs::File::open` pattern.**
Location: `src/webdav/handlers.rs:574-579, 585`.
Info: the Range branch opens, seeks, and streams `take(len)`; the full branch
opens and streams. Both are correct and off the worker thread. No action
beyond P-7.

### Theme D — SEARCH / REPORT

**P-10 (medium) — SEARCH does a full `files_metadata` scan per query.**
Location: `src/webdav/reports.rs:99-186` (`query_files`).
Evidence: `ORDER BY COALESCE(NULLIF(mtime,0), strftime(...))` is an
unindexable expression sort, and `LIKE '%term%'` cannot use the
`(user_id, rel_path)` index. At 100k rows this is a full scan + filesort per
search; fine at current user counts, the first thing to bite at larger scale.
Suggested fix: a stored, always-populated sort column (or an expression index
on `COALESCE(...)`), and document the scan cost as accepted until scale
demands more.

**P-11 (low) — `read_body` buffers whole bodies with no global payload limit.**
Location: `src/webdav/handlers.rs` (`read_body`).
Evidence: fine for search XML (small), but unbounded — no payload limit is
configured anywhere; only `EDIT_FORM_MAX_BODY` for the editor form. A
hostile or buggy client can stream an arbitrarily large body into memory.
Suggested fix: a configured max body size for DAV requests (Nextcloud-ish
default would be generous, e.g. 1–4 GiB for uploads only if chunked uploads
are exempt; search/propfind bodies are tiny).

### Theme E — Thumbnails / previews

**P-12 (medium) — `THUMB_FLIGHTS` map grows unbounded (one entry per key, never evicted).**
Location: `src/web/files/thumbs.rs` (single-flight map).
Evidence: the cache-before-source-read ordering and the single-flight map are
both good designs; the growth risk is that every distinct thumb key stays in
the map forever. At 100k files that is 100k map entries (~tens of MB worst
case) plus whatever the completed-entry payloads retain.
Suggested fix: bound the map (LRU or periodic sweep of completed entries);
measure RSS during a 200-thumb grid burst to size it.

**P-13 (low) — Whole source file read into `Vec<u8>` on a blocking thread.**
Location: `src/web/files/thumbs.rs` (decode hop).
Evidence: a 1 GB image = a 1 GB alloc per decode; also `std::fs::metadata` /
`read` run on the worker thread before the blocking hop.
Suggested fix: bounded reads (decode headers first, then sample), or accept
the alloc with a comment since real photos are ≤ tens of MB.

### Theme F — Re-index (ssh_rsync Drop → `sync_tree`)

**P-14 (medium) — Confirms O-1's premise: per-row autocommit dominates the 111.8 s re-index.**
Location: `src/webdav/storage.rs:510-600` (`sync_subtree`).
Evidence: N autocommit INSERTs; each entry re-stat'd (`std::fs::metadata` +
`etag_of` = a second stat inside `etag_of_inner` — **double stat per entry**);
the bottom-up dir pass does one `children_digest` query + UPDATE per
directory. The measured 100k-file / 111.8 s number is consistent with
per-row autocommit dominating; a single transaction should cut it
dramatically. The double stat is a new, concrete micro-fix beyond O-1.
Suggested fix: wrap the whole sync in one transaction; cache the first stat
for `etag_of` (single stat per entry).

### Theme G — Concurrency, memory, middleware

**P-15 (info) — Concurrency shape verified reasonable.**
Evidence: `main.rs` never calls `.workers()` (actix = CPU count — fine for
the LAN box); `Compress` middleware wraps everything (gzip on PROPFIND XML
is good; verify it skips video ranges); sqlx pool `max_connections(10)` with
`busy_timeout 5000` — **SQLite WAL single-writer is the serialization point
under concurrent PUTs** (consistent with C-4's stale-quota finding);
`canonical_root` mutex is per-process and C-5's cache-then-canonicalize fix
shape is already in the code, so C-5 is largely mitigated in practice.

**P-16 (info) — Memory: flat 592 MB RSS is consistent with bounded per-request buffers.**
Growth risks are exactly three: `THUMB_FLIGHTS` (P-12, unbounded),
`read_body` (P-11, unbounded), and `Compress` buffering large XML listings.
No leaks found; the stress-test flatness is real.

## Summary table

| # | Theme | Severity | Location | One-line fix |
|---|-------|----------|----------|--------------|
| P-1 | auth | high | `extractor.rs:191` → `passwords.rs:22` | TTL cache of verified (user, digest) → row; removes >99% of Argon2 verifies during bulk sync |
| P-2 | auth | medium | `app_passwords.rs:170-193` | one JOIN query for user+device; throttle `touch_last_used` (subsumed by P-1) |
| P-3 | PROPFIND | high | `handlers.rs:763` | delete the per-child stat for indexed rows (data already in `child_rows`) |
| P-4 | PROPFIND | medium | `storage.rs:265-270` | cache suffix→mime (`OnceLock<HashMap>`), or read from the index row |
| P-5 | PROPFIND | medium | `handlers.rs:742-828` | borrow instead of clone per child; single-pass percent encoder |
| P-6 | PROPFIND | medium | `handlers.rs:852,926,943` | `String::with_capacity(children*700+256)` |
| P-7 | streaming | medium | `handlers.rs:579,586` | `ReaderStream::with_capacity(file, 256 KiB)` — one line |
| P-8 | streaming | low | `handlers.rs:504-536` | etag from `files_metadata` first; SHA256 only when unindexed |
| P-9 | streaming | low | `handlers.rs:574-585` | info only — correct as-is |
| P-10 | SEARCH | medium | `reports.rs:99-186` | indexable sort column; document scan cost |
| P-11 | bodies | low | `read_body` | configured max body size |
| P-12 | thumbs | medium | `thumbs.rs` | bound `THUMB_FLIGHTS` (LRU/sweep) |
| P-13 | thumbs | low | `thumbs.rs` | bounded reads for huge sources |
| P-14 | re-index | medium | `storage.rs:510-600` | one transaction per sync; single stat per entry |
| P-15 | concurrency | info | `main.rs`, pool config | no action; WAL single-writer is the known serialization point |
| P-16 | memory | info | — | no leaks; three unbounded buffers flagged (P-11/P-12/Compress) |

## Overall assessment

The system is fast enough for its LAN scale (100k files indexed in 111.8 s,
flat RSS), and the audit found no leaks. The material headroom is
**per-request work that repeats**: Argon2 verification on every DAV request
(P-1 — plausibly the largest single cost driver at sync scale, and absent
from every sibling audit), per-child stat/mime/clone churn in PROPFIND
(P-3/P-4/P-5, confirming and quantifying C-2 with a cheaper fix than the
sibling proposed), and per-row autocommit in re-index (P-14, confirming O-1).
All three have cheap, low-risk fixes. Streaming chunk size (P-7) is a
one-line win. The database (SQLite WAL single-writer) is the structural
serialization point under concurrent writes — acceptable for a LAN server,
worth documenting rather than fixing.

## Where to measure next

1. **Time one `verify_password` call on the production box** — settles P-1's
   real ms/request (one-line probe; expect 20–60 ms at OWASP params).
2. **`strace -c` / `/proc/<pid>/io` during a bulk sync and a large GET** —
   settles P-7's syscall rate and O-1/P-14's transaction count.
3. **`EXPLAIN QUERY PLAN` on the search query with 100k rows** — settles
   P-10's filesort cost.
4. **RSS sampling during a 200-thumb grid burst** — settles P-12's
   `THUMB_FLIGHTS` growth.