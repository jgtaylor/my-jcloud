# IRL Tests — KDE Dolphin WebDAV mount

> **Status:** LOG — append new sessions at the bottom, dated.
> Standing procedures moved to [`docs/reference/TESTING_CHECKLISTS.md`](../reference/TESTING_CHECKLISTS.md).

**Date:** 2026-12-14 · **Session window:** 00:01:21 – 00:15:19 UTC (~14 min)
**Server:** `my-jcloud` dev instance, `http://localhost:8081` (data dir `data-dev/`, SQLite WAL)
**Client:** KDE Dolphin / KIO 6.13 (`Mozilla/5.0 (X11; Linux x86_64) KIO/6.13 kioworker/6.13.0`), mounted from the same Linux host
**Source data:** `data-dev/my-jcloud.log` (access-log lines + WebDAV dispatch traces), cross-checked against `data-dev/db/jcloud.db` and the on-disk file tree.

## Verdict

**WebDAV interop is effectively 100 % for the operations exercised.** Mounting, root discovery, directory listing, HTML preview, recursive delete, folder creation, rename-with-live-collision-check, move, and drag-and-drop upload all behaved correctly from the client's point of view. The session surfaced **one real bug** (B1, below), fixed and verified during the same session; a follow-up check (B2) found that inbound copies dropped the source timestamps, also fixed.

## Reconstructed session

| Time (UTC) | Client action | Server response |
|---|---|---|
| 00:01:21 | KIO mount: probes `/`, `/remote.php`, `/remote.php/dav`, `/remote.php/dav/files` | 405 / 404 / 404 / 404 (expected discovery probes), then root `PROPFIND` → **207** |
| 00:01:22 | Opens `doggies/movie-radar/index.html` (preview panel) | 3 × `GET` → **200**, 4,829 B each |
| 00:01:47 | Deletes `doggies/movie-radar/` | **204** (recursive, DB rows + quota updated) |
| 00:03:40 | Deletes `doggies/` | **204** |
| 00:04:06–00:04:19 | New-folder dialog: types "New Folder", then renames it character-by-character to *I love Rock and & Roll*; KIO runs a live existence `PROPFIND` per keystroke | 26 × **503** — bug **B1** (should be 404) |
| 00:04:24 | Confirms folder name | `MKCOL` → **201** |
| 00:04:36 | Moves `Whore Magazine 3-final-compressed.pdf` into the new folder | `MOVE` → **201** |
| 00:11:07 | Moves/renames the folder to *dog shit* | `MOVE` → **201**; follow-up listing shows the PDF inside |
| 00:15:18 | Drag-and-drops a 240 KiB JPEG into *dog shit*; KIO checks the destination first | `PROPFIND` → **503** (B1 again), then `PUT` → **201**, then correct re-listings (207) |

Final state verified on disk and in SQLite: `dog shit/` containing the moved PDF (1,933,902 B) and the uploaded JPEG (245,965 B); `used_bytes` = 2,179,867 of a 25 GiB quota.

## Performance metrics

- **Requests:** 168 total (166 from KIO, 2 `curl` health probes). Mean rate ≈ 0.2 req/s; peak burst 57 req/min during the rename dialog.
- **Latency (server-side handler time, KIO requests):** p50 **0.74 ms**, p95 **1.30 ms**, max **1.76 ms**. No request exceeded 2 ms.
- **Per-method latency (ms):** PROPFIND (n=157) p50 0.73 / p95 1.02 / max 1.76 · GET (3) 1.14/1.53/1.53 · PUT (1) 1.35 · MOVE (2) 1.56 · DELETE (2) 1.46 · MKCOL (1) 1.38.
- **I/O:** 240 KiB upload completed in 1.4 ms (loopback); 14.3 KiB of HTML previewed; 107 KiB total XML response body across 123 PROPFINDs.
- **Database:** every SQLite query in the trace ran in 11–270 µs; WAL + `busy_timeout` pragmas confirmed on pool init. DB time is a negligible fraction of handler latency.
- **Errors:** 27 × 503 (all one bug, B1) and 7 × 4xx discovery probes (405/404 during mount/root discovery — normal KIO behaviour). Zero 401s: see "Auth note".

![request timeline](assets/irl-tests/timeline.png)

![latency distribution](assets/irl-tests/latency.png)

![activity per minute](assets/irl-tests/activity.png)

## Client-behaviour notes (all good)

- KIO's root-discovery probe sequence (`/` → `/remote.php` → … → `/remote.php/dav/files/<user>`) works; the 405/404 probes are client-driven, not server errors.
- Percent-encoding handled correctly: spaces (`%20`), ampersands (KIO sends a raw `&`), and double-slash paths (`files/jgtaylor//name`) all decoded and resolved properly.
- Permission letters (`RGDNVW` on files, `+CK` on dirs) were accepted: Dolphin offered create/rename/move/delete and all worked.
- ETag/`oc:fileid`/`oc:id` properties satisfy KIO: after delete/move/upload the client re-listed correctly without stale-cache symptoms.

## Findings

### B1 — PROPFIND on a missing resource returned 503 instead of 404 (fixed)

`propstat()`/`propfind()` propagated `std::io::Error(NotFound)` as `AppError::Io`, which maps to **503 Service Unavailable**. KIO uses existence `PROPFIND`s (rename dialog, upload destination checks), so every miss looked like "server down": 26 retries during the rename dialog and one before the JPEG upload.

Fix (in `src/webdav/handlers.rs`): a small `fs_error()` helper translates `ENOENT` to `AppError::NotFound` (404); other I/O errors keep their 503 mapping. `serve()`, `delete()`, and `copy()` already mapped ENOENT correctly. Verified post-fix: `PROPFIND /remote.php/dav/files/jgtaylor/no-such-file` → **404**, existing paths → 207. `cargo test`: 18/18.

### B2 — inbound copies dropped the source timestamps (fixed)

After the session, `ls -l` showed copied-in files carrying the *upload clock*
instead of their original modify time. Root causes and fixes:

- **Server-side `COPY`** used `std::fs::copy`, which does not carry
  atime/mtime. Fixed with a `preserve_times()` helper in
  `src/webdav/handlers.rs`: both the flat file copy and the recursive
  directory copy now set access + modify times from the source.
- **Web UI upload** (`POST /files/upload`) had no way to carry metadata in a
  multipart body. The form now sends an extra `mtime` field (the file input's
  `lastModified`, epoch seconds) and the server restores it before indexing,
  so stored etags and listings reflect the source file.
- **WebDAV `PUT`** already honoured the `X-OC-Mtime` header (and echoes
  `X-OC-MTime: accepted`), so Nextcloud desktop, rclone, and the ownCloud web
  UI keep timestamps on upload. KIO 6.13 sends no mtime header at all —
  verified against the `kio_http.so` binary — so KIO copies inherently get
  upload-time mtimes; that matches its behaviour against a real Nextcloud.

Verified by two new tests (`copy_preserves_mtime`, `upload_preserves_mtime`)
plus live probes: 20/20 tests pass.

### Auth note (dev-only, expected)

> **Update (2026-12-18):** the `auth.dev_user` fallback has been **removed**
> from the server. The dev instance now runs with the built-in login page:
> the first `/login` claims the admin account, and header-less requests are
> no longer auto-authenticated. The note below describes the configuration at
> the time of this test round.

The dev instance at the time ran with `auth.dev_user = jgtaylor` and the default `proxy_mode = true`, so header-less requests were auto-authenticated — that is why KIO mounted with **no credential prompt and zero 401s**. In production (Caddy + Authelia, or Nextcloud Login Flow v2 app passwords) this fallback was inert; WebDAV clients must present a Basic credential that verifies against `app_passwords`.

## Reproducing this analysis

```sh
# run the server (dev instance)
RUST_LOG="my_jcloud=trace,sqlx=debug,actix_web=info,actix_http=off,actix_server=off,mio=off" \
  MYJCLOUD_SERVER__PORT=8081 MYJCLOUD_SERVER__DATA_DIR=$PWD/data-dev \
  cargo run 2>&1 | tee -a data-dev/my-jcloud.log

# graphs were generated from the access-log lines in data-dev/my-jcloud.log
# (actix_web middleware logger: method, URI, status, bytes, UA, duration)
```

## Clean test environment

> **Moved (2026-12-21 docs reorg):** the clean-test-environment procedure now lives in
> [`docs/reference/TESTING_CHECKLISTS.md`](../reference/TESTING_CHECKLISTS.md). This log entry
> is otherwise unchanged.
## Client-side finding: kioworker fd exhaustion (not a server bug)

During the 4,041-file Dolphin transfer on 2026-12-14, `kioworker` crashed
four times (SIGTRAP). All four cores have identical stack traces ending in
`g_main_context_new_with_flags` → `QEventDispatcherGlib`, with the GLib
message:

```
GLib: "Creating pipes for GWakeup: Too many open files"
```

The workers run with a soft limit of 1024 file descriptors; `kio_http`
accumulates roughly one fd per file during a bulk upload, so each worker
dies at ~1,000 files, Dolphin restarts it, and the transfer resumes. The
"weird" repeated 404s seen in the transfer dialog (e.g. the same file
pre-checked five times) are the worker dying between the existence
pre-check and the PUT; the retry then succeeds.

Server-side evidence that this is purely client-side: 4,585 successful
requests (4,112 PUTs + 473 MKCOLs), **every one a 201**, zero failed
uploads, and all 4,160 404s matching the normal `PROPFIND → 404 → PUT`
pre-check pattern. Workarounds if the crashes ever matter: launch Dolphin
from a shell with `ulimit -n 65536`, or set `LimitNOFILE=65536` as a
`systemctl --user` override for the dolphin service.

## CPU during large transfers

**Observation (2026-12-14):** during the 4,000-file WebDAV transfer, the
`my-jcloud` process sat at 99–100% CPU (≈ one core, spread over the 8
actix-rt worker threads) for the duration of the transfer.

**Measurements** (stock debug build, `sqlx=debug` logging, tree growing
from ~1,000 to ~4,000 files mid-transfer):

| metric | value |
| --- | --- |
| process CPU, 4 s window mid-transfer | 95.5% (8 workers × ~12%) |
| PUT server time, early phase (small tree) | 3–9 ms |
| PUT server time, mid-transfer (~1,000 files) | 30–36 ms |
| slowest PUTs, largest tree (~4,100 files) | up to 160 ms |
| microbenchmark, 1 KiB PUT at top level | 10.5 ms |
| microbenchmark, 1 KiB PUT at depth 10 | 37 ms |
| SQL statements logged per PUT | ~9–10 |

**Root cause — every write costs O(entire tree):**

1. `sync_entry` (`src/webdav/storage.rs`) propagates ETags upward, and each
   ancestor directory's ETag is recomputed by a *full recursive subtree
   walk* (`etag_of_inner`). Uploading into a deep path (e.g. `.git/objects/…`)
   re-walks every ancestor subtree per file.
2. `recompute_used_bytes` walks the entire tree on every PUT/DELETE.
3. The debug build (opt-level 0) plus per-query `sqlx=debug` logging amplify
   both of the above.

Cost is linear in tree size per operation, so an N-file transfer is
quadratic overall — which is exactly why CPU climbed as the transfer
progressed. The server never dropped a request; latency stayed low in
absolute terms. It is simply burning cycles on redundant tree walks.

**Free wins applied** (commits `c85ea1a` on dev / `8b5fc1d` on main):

- `scripts/run-test-env.sh`: `cargo run --release` and `sqlx=warn` instead
  of `sqlx=debug` (`RUST_LOG` remains overridable for query-detail rounds).
- `Cargo.toml`: `[profile.dev] opt-level = 2` so ordinary `cargo run`
  builds are competitive with release too.

**After numbers** (release build + `sqlx=warn`, re-measured under the same
Dolphin transfer; tree 4,256 files vs ~1,000–2,000 during the before
measurements):

| metric | before (debug, `sqlx=debug`) | after (release, `sqlx=warn`) |
| --- | --- | --- |
| mean PUT wall time under load | 62.6 ms (n=4,051) | 30.0 ms (n=2,066) |
| CPU per PUT | ~56 ms (0.955 core @ ~17 PUT/s) | ~48 ms (0.94 core @ ~19.5 PUT/s) |
| microbench shallow PUT, 1 KiB | 10.5 ms @ 1,015-file tree | 19.7 ms @ 4,256-file tree (≈4.7 ms normalized, **2.2×**) |
| microbench deep PUT (depth 10), 1 KiB | 37 ms @ 1,015-file tree | 40 ms @ 4,256-file tree (≈9.5 ms normalized, **3.9×**) |
| CPU under load | 95.5% | ~90% |
| client throughput | ~1,022 PUTs/min | ~1,170 PUTs/min |

Reading: the free wins buy roughly 2× per request, and the release build
absorbs a 2–4× larger tree at the same CPU-per-PUT. But **CPU under heavy
transfer still pins at ~1 core** — the per-operation O(N) tree walks
(ancestor ETag subtree recomputation + full `used_bytes` recomputation) now
dominate, and the client simply uses the freed headroom for ~15% more
throughput. One 2.0 s PUT outlier (`Studio One Loops Vol 1.soundset`) was
bulk-file body transfer, not algorithmic cost.

Conclusion: only the deferred algorithmic fix below turns the O(N²)
transfer into O(N); expect the ~1-core pin to drop by an order of magnitude
once ETag propagation and quota accounting become incremental.

**Deferred real fix (algorithmic, O(N²) → O(N)):** incremental ETag
propagation — store directory ETags in the database and recompute only the
changed path plus its ancestors from child *rows* instead of disk walks —
and delta-based `used_bytes` (± size per operation) instead of full-tree
recomputation. **Implemented and measured — see "Incremental ETag +
delta-quota fix" below.**

## Bulk transfer session — 9,826 files / 6.8 GB (2026-12-14)

A second, much larger Dolphin sync was run against the **release build**
(`sqlx=warn`) immediately after the free-wins swap. This session is the
complete log of the release instance (01:19:26 → 01:30:43 UTC):

| metric | value |
| --- | --- |
| total WebDAV requests | 21,035 (9,826 PUT · 9,961 PROPFIND · 1,215 MKCOL · 18 GET · 15 DELETE) |
| successful writes | 11,041 × 201 (9,826 PUT + 1,215 MKCOL), zero 5xx |
| PUT pre-checks | 9,828 × 404 on not-yet-uploaded paths (KIO existence checks) |
| distinct uploaded files | 9,826 (no overwrites; 12 later deleted by the client) |
| bytes uploaded | 6.81 GB (median file 3 KiB, mean 0.7 MB) |
| end state | 13,857 files · 1,683 directories · 6.5 GiB in the tree |
| session span | 10.8 minutes → **15.2 files/s average** |
| server CPU under load | ~90% of one core (client-side observations: 95–97%) |

![transfer rate and progress](assets/irl-tests/transfer-rate.png)

![uploaded file-size distribution](assets/irl-tests/transfer-sizes.png)

![PUT latency vs size and tree growth](assets/irl-tests/transfer-latency.png)

**Two distinct phases.** KIO synced the library in two very different
patterns:

- **Phase 1 (01:19:55–01:20:58, 63 s):** the large Studio One sound
  library — 1,572 files, 6.6 GB, 106 MB/s (peak ~40 PUTs/s). Big files are
  dominated by body transfer, so per-file server cost barely registers;
  this phase ran at the tree's *earliest* size, so latency was at its best
  (first-minute median PUT: 21.6 ms).
- **Phase 2 (01:21:57–01:30:43, 526 s):** the small-file grind — 8,254
  files, 178 MB, 15.7 PUTs/s (0.34 MB/s). Here the per-request overhead
  dominates, and it grows with the tree: median PUT climbed from ~22 ms to
  ~120 ms across the phase (tree 4k → 13.8k files), the visible signature
  of the O(tree)-per-write cost from the CPU section.

Overall PUT latency: p50 77.4 ms, p95 118.8 ms, max 2,018 ms (that max is
the 1.5 GB `Studio One Loops Vol 1.soundset` bundle — body transfer, not
algorithmic cost). p50 by size bucket barely varies from 1 KiB to 100 MiB
(24–100 ms), confirming that request *count* × tree walk, not payload size,
drives the cost profile.

**Interpretation.** The release build moved 6.8 GB / 9,826 files without a
single 5xx and with KIO auto-resume surviving the mid-transfer restart —
the protocol side is solid. The bottleneck is exactly the one predicted by
the CPU analysis: during the small-file phase the server sits at ~90–97% of
one core while each PUT walks an ever-larger tree. At the observed growth
rate the cost is quadratic in transfer size; the deferred incremental-ETag
+ delta-quota fix is what makes the small-file phase stop degrading as the
tree grows.

## Incremental ETag + delta-quota fix — O(N²) → O(N) (2026-12-14)

The deferred fix above is implemented: directory ETags are now propagated
through `files_metadata` rows instead of disk walks, and `used_bytes` is
maintained with O(1) deltas on the hot paths.

**What changed (`src/webdav/storage.rs`, `src/webdav/handlers.rs`):**

- **Directory ETags from the index:** `children_digest` hashes the sorted
  `name:child_etag` list from `files_metadata` rows — one indexed query per
  directory, exactly the value `etag_of` used to produce by walking the
  subtree. `propagate_etags` walks ancestors upward and stops at the first
  unchanged level; it auto-creates missing parent rows (PUT/MKCOL create
  parents on disk, so propagation must index them, as the old recursive
  `sync_entry` did).
- **`sync_tree` restructured:** raw upserts with placeholder directory ETags,
  then one bottom-up digest pass deepest-first — a full re-index is O(entries)
  instead of O(entries × depth × subtree).
- **Delta quota:** PUT applies `written − old_size`, DELETE subtracts an
  indexed subtree sum, chunked-assembly MOVE adds the assembled file size.
  `recompute_used_bytes` is now a single SQL aggregate, kept for the
  one-shot paths (rsync completion, admin re-index, web-UI bulk upload),
  which now prune stale rows before re-indexing.
- **PROPFIND** reads each entry's ETag from its row (one indexed lookup that
  also returns the file id); directory listings no longer re-walk subtrees.
  Never-indexed entries fall back to a disk hash.

**A/B measurement** — identical synthetic tree (4,256 × 1 KiB files across
437 directories), release builds, old binary vs new binary, same machine:

| metric | before | after | speedup |
| --- | --- | --- | --- |
| shallow overwrite (mean) | 27.1 ms | 0.5 ms | **54×** |
| deep new-path PUT, auto-created dirs (mean) | 13.2 ms | 0.7 ms | **19×** |
| bulk 2,000 small files (throughput) | 30.4 files/s (65.7 s) | 1,475.6 files/s (1.4 s) | **49×** |
| 1 MiB PUT (mean) | 38.8 ms | 1.5 ms | **26×** |
| server CPU per bulk PUT | 37.2 ms | 0.64 ms | **58×** |
| admin re-index, 4,256 files | 71.3 s | 0.4 s | **~180×** |

![PUT latency before/after](assets/irl-tests/etag-fix-latency.png)

![CPU per PUT and re-index](assets/irl-tests/etag-fix-cpu.png)

![Throughput vs tree growth](assets/irl-tests/etag-fix-throughput.png)

The old binary also *degrades as the tree grows* — a mid-run re-measurement
at 6,379 files showed shallow PUTs climb 27.1 → 37.9 ms and bulk throughput
drop 30.4 → 26.6 files/s, while the new binary's per-write cost is flat in
tree size. The 21-test suite passes, including a new test covering ETag
propagation, parent-row auto-creation, sibling early-exit, and exact quota
deltas across overwrites and subtree deletes.

Projected effect on the earlier sessions: the 9,826-file / 10.8-minute
transfer's small-file phase (8,254 files at 15.7 PUTs/s while the median PUT
climbed 22 → 120 ms) no longer degrades with tree size — server-side write
cost becomes flat and the ~1-core pin drops to near zero. The ceiling then
shifts to the client (KIO's serial request pipeline and PROPFIND chatter)
and to SQLite WAL commits, so expect client-side throughput to bound the
session rather than server CPU.
---


> **Moved (2026-12-21 docs reorg):** the full manual verification checklist now lives in
> [`docs/reference/TESTING_CHECKLISTS.md`](../reference/TESTING_CHECKLISTS.md). Section refs
> like "§2.6t" below point to `docs/history/PROJECT_STATUS.md`.
## Live stress-test session — 2026-12-19 (100k-file drop + WebDAV auth)

Full analysis: `docs/history/PROJECT_STATUS.md` §2.6t. The user live-tested large
uploads against the batched-propagation build (`d20f41a`) on :8081
(`data-test-20261219`):

- `e2e-drug-app` (project dir): 100,686 files + 9,625 dirs + 5.79 GB in
  111.8 s as 504 chunks — zero WARN/ERROR for the whole burst. DB = disk =
  source: per-file path+size diff 100,686/100,686 match, zero paths unique
  to either side; forced re-index (20.1 s, ~101k rows) converged to the
  identical etag hash before/after; quota byte-exact; zero `.part`/staging
  debris; RSS flat at 592 MB. The 204 MB `du` gap vs. the source = 3
  hardlinked files (`du` dedupes shared inodes; the upload copies every
  path individually — exact).
- `nerd-fonts`: 8.74 GB / 3,689 files / 21 chunks / 58 s, zero warnings,
  DB==disk byte-exact. Smaller drops clean; trashbin purge arithmetic
  byte-exact.
- WebDAV auth: app password created in Settings → first authenticated mount
  (OPTIONS 200 / PROPFIND 207 / MKCOL 201 / PUTs); a 133-file folder then
  moved by silent rsync over SSH.
- An apparent UI "stall" was desktop-side, not server-side: a hung
  `xdg-document-portal` FUSE mount froze the drag-and-drop source
  (`/run/user/1000/doc` dead). Fix: `echo 1 > /sys/fs/fuse/connections/<n>/abort`
  or `systemctl --user restart xdg-document-portal`.

## Desktop-client first session + rsync path fix — 2026-12-19/20

Full analysis: `docs/history/PROJECT_STATUS.md` §2.6u (connection-check fixes) and
§2.6v (rsync path rewrite). The Nextcloud 3.10.6 AppImage client was live-
tested against `data-test-20261219` on :8081/:2222:

- Login Flow v2 end-to-end: POST `/index.php/login/v2` → browser approval →
  poll → app password; OCS user + capabilities + PROPFIND all 200/207.
- Connection check: the client's HEAD probe now answers 200 on a collection
  (the fix that unblocked the session), MKCOL-on-existing 405.
- First full sync began 22:58 UTC: 9,704 PROPFINDs (one per directory —
  normal level-by-level walk) + downloads; ≈14k files / ≈291 MB of the
  ≈7.96 GB tree transferred with zero WARN/ERROR and flat 390 MB RSS before
  the machine rebooted (23:37 UTC) mid-session. The client process did not
  survive the reboot and needs a user restart; its sync resumes etag-based.
- rsync-over-SSH absolute-path gap found and fixed in the same window:
  `j2@localhost:/files/` and `j2@localhost:/` previously failed with
  `mkdir ... Permission denied` (paths resolved against the real filesystem
  root). After the fix: `/files/` and `/` pushes land in the user's files
  root, `/files/<x>` and `/` + relative paths behave like Nextcloud's
  layout, absolute-source pulls work, and `/../etc/hostname` is rejected
  (channel failure + WARN). Verified live 23:5x UTC; e2e regression test
  `ssh_rsync_absolute_paths_land_in_files_root` added.
- Second crash (23:55 UTC) killed the env mid-session; the user restarted it
  and re-ran the real push — `./go` (834 MB / 33,087 files) landed
  disk == source exact. The crash also swallowed the disconnect re-index, so
  the `go/` subtree was missing from `files_metadata` (listings are
  disk-driven, so UI/DAV saw it anyway); `POST /admin/reindex` healed the
  index in 26.6 s — +36,930 rows, `used_bytes` +767,358,586 byte-exact vs.
  the rsync total.

## V1 verification — live desktop-client sync on production — 2026-12-23

**Verdict: V1 COMPLETE (user sign-off).** The Nextcloud desktop sync client
completed a full whole-client sync session against the production deployment
at `https://papertigerautomatons.ch/` — my-jcloud behind an **Apache2
reverse proxy** (corrected same day: Caddy + Authelia are configured in the
repo but not yet deployed; the server page's "no SSO identity" fallback copy
mentions them aspirationally).

- **Client:** Nextcloud desktop client, account `jgtaylor`, all 16 local
  folders selected for sync (`.ssh`, `Documents`, `Geissbergweg-25`,
  `hardplatz9-letters`, `homeplay`, `HomoSadicus`, `Josh_setup`,
  `nerd-fonts`, `Notebooks`, `Notes`, `Office Document Scans`, `Photos`,
  `Talk`, `Templates`, `Tilix-Themes`, `workspace`).
- **Evidence:** screenshot of the client settings window mid-sync —
  "Connected to https://papertigerautomatons.ch/ as jgtaylor", progress
  bar active, downloading at ~44 MB/s
  (`docs/assets/irl-tests/Screenshot_20261223_195614-Nextcloud-client-sync-running.png`).
- **Sign-off:** the user confirms the whole-client sync completed
  successfully (2026-12-23) and marks verification item **V1** done.
- **Context:** this supersedes the 2026-12-19/20 session (≈14k/100k files
  before a reboot, §"Desktop-client first session"): the production
  deployment — not the :8081 dev instance — carried a complete session.
- **Remaining:** V2 (Android Login Flow v2 without the spurious alert) is
  the last blocker for "MVP done".

## V2 verification — mobile Login Flow v2 on production — 2026-12-24

**Verdict: V2 COMPLETE (user sign-off) — MVP done.** The user installed
`my-jcloud_0.1.0-3_amd64.deb` on the production host (`cloud1`,
`https://papertigerautomatons.ch/` behind the Apache2 reverse proxy) and
the iOS client (`Nextcloud-iOS/35.3.1`, account `jgtaylor`) completed
Login Flow v2 end to end: `/index.php/login/v2` handshake → browser
approval page (renders correctly as `text/html`) → poll delivered the
one-shot app password → the post-login OCS profile step
(`GET /ocs/v2.php/cloud/user` with `Accept: application/json`) returned a
JSON profile the client decoded → account sign-in. The user confirmed all
verification items complete and marked the MVP done.

- **What it took (each step verified against production logs before the
  next fix landed):**
  - `88ff6ea` (earlier) — M9: poll answers 404 + empty body while the
    approval is pending, one-shot 200 after (the Android null-`server`
    spurious-alert path).
  - `b94cdf4` — `external_url` trailing-slash trim at config load (the
    untrimmed URL made poll responses 114 B instead of 113 B; the 113 B
    in the 2026-12-24 logs confirmed the trim live).
  - `e5d2828` — login-flow pages served as `text/html; charset=utf-8`
    (actix `.body(String)` sent no `Content-Type` at all; the user's
    observation that the approval page "rendered correctly" once the type
    was set confirmed it on-device).
  - `d1dd158` — OCS format negotiation mirroring the real server's
    `IRequest::getFormat()`: the iOS client sends `Accept: application/json`
    with no `?format=json` and NextcloudKit parses the body as JSON
    unconditionally; our query-param-only check returned XML →
    `NKError.invalidData` → "The server sent an unexpected response."
    Also added the NextcloudKit-decoded profile fields (`enabled`,
    `groups`, full quota object) and
    `/ocs/v1.php|v2.php/cloud/users/{user_id}`.
- **Protocol notes:** the 404-poll bursts during approval are correct
  behaviour (real Nextcloud is polled the same way); the desktop client's
  PROPFIND (`mirall/35.0.7daily`, 207) was already green — the iOS failure
  was one step earlier, at the post-login profile fetch, which is why the
  server logs showed no iOS WebDAV traffic at all.
- **Sign-off:** the user installed `0.1.0-3`, reported the iOS login
  passing, and marked verification item **V2** done (2026-12-24), closing
  the MVP criteria (V1 desktop-client sync 2026-12-23 + V2 mobile Login
  Flow v2 2026-12-24 + roadmap phases 1–6).

### 2026-12-28 — 0.1.0-26 interactive review (user click-through, in progress)

Build under test: **0.1.0-26** (Debian package; packaging bump `2822677`;
deployed to cloud1.lan 2026-12-28 11:31 CET). The user is clicking through
the new web UI against the production dataset (storage widget 181.7/250 GB;
account card shows origin `http://localhost:80…` — direct/tunnelled access
path). This section records the user's findings as they arrive; **no code
changes made yet** (per instruction). Findings:

**IRL finding status — as of HEAD `4df29ec` (2026-12-28)**

| Item | Issue | Source | Status |
|------|-------|--------|--------|
| F-1 | "All Files" control left of the main pane must go away | user | OPEN |
| F-2 | `.xcf` (GIMP native) files not decoded | user | OPEN — decode feasibility confirmed (IF-3, Batch 1) |
| F-3 | Admin "Traffic & Attack Logs": filters/pagination never update the display | user | recorded; fix pending user go-ahead |
| F-4 | Admin Groups: raw-JSON form errors + unnecessary lowercase gate | user | FIXED — `76c82d6` + remainder `14f79d8` (gate 265/0/1); not yet packaged/deployed |
| F-5 | Collabora "Open in Collabora" → silently blank editor | user report + agent diagnosis | recorded; fix direction recorded (GET launch + cert plan) |

**F-1 — "All Files" control left of the main pane must go away (OPEN)**

- User: "there's a link on the left of the main pane (All Files) — it needs
  to go away."
- Evidence: annotated screenshot
  `docs/assets/irl-tests/2026-12-28-all-files-link-annotation.png` (user's
  red circle; source `~/Nextcloud/Screenshot 2026-12-28 at 11-39-27 Files
  — my-jcloud.png`). The circle encloses plain-text "All Files" (no icon)
  in the left gutter of the file-tree pane, beside the folder-icon column.
- Candidates in the tree — confirm the exact element against the live page
  at implementation time:
  - `templates/partials/_files_tree.html:27` — the tree-root "All Files"
    button (plain text, no icon; `chdirTo('')`); best match for the
    circled appearance.
  - `templates/partials/_files_toolbar.html:7` — the main-pane H1 heading
    "All Files" (text-only, top of pane).
  - `templates/files.html:16` — the top-bar breadcrumb "All Files" (plain
    text on /files; the folder-icon variant lives on the file-detail
    templates, e.g. `templates/file_media.html:10`).
- Design note: A8 replaced the synthetic "All Files" tree row with the
  breadcrumb + ".." row (`templates/files.html:333,532-533`) — removing the
  root control must not lose the way back to root; the breadcrumb segments
  and ".." row carry that.

**F-2 — .xcf (GIMP native) files are not decoded (OPEN)**

- User: "it seems we don't decode `*.xcf` files, which are made by Gimp
  (we need to do that)."
- User's test file: `Screenshot 2026-12-28 at 11-39-27 Files —
  my-jcloud.xcf` (720 KB, GIMP native format) inside the synced tree.
- Current behaviour: `decode_image` (`crates/jcloud-media/src/lib.rs:302`)
  handles the image-crate raster formats (jpeg/png/gif/webp/bmp/tiff/ico),
  the DNG IFD1 fallback, and HEIC via `heic-rs`. XCF is unrecognised → no
  thumbnail → the UI shows "no preview available" / a placeholder.
- Fix direction (needs investigation): no established pure-Rust XCF decoder
  in the dependency tree — investigate a minimal in-tree XCF parser
  (flattened composite) or a new pure-Rust dep; single-binary delivery
  applies. At minimum, classify `.xcf` correctly in `media_kind` so the UI
  treats it as an image (icon/kind) even before decode support lands.

Status: review in progress — more findings will be appended below as the
user reports them.

**F-1 clarification — element identified (user, 2026-12-28)**

Build under test: 0.1.0-26 (unchanged; see above).

The user identified the circled element: the `{% block breadcrumb %}`
section at `templates/files.html` L11-20 (the `<nav
aria-label="Breadcrumb">` with the folder icon + "All Files" crumb).
Verbatim: "it should be kept, but it should be on top and not to the
left of the main pane."

- Fix direction: KEEP the breadcrumb element; relocate it to the top of
  the page. This is a move, not a removal.
- Out of scope per the clarification: the tree root button
  (`templates/partials/_files_tree.html:27`) and the toolbar H1
  (`templates/partials/_files_toolbar.html:7`) — the earlier F-1
  candidates stay recorded but are not the target.
- Constraint that must survive the move (A8): the breadcrumb and the ".."
  row are the only way back to root after the synthetic "All Files" tree
  row was removed (`files.html:333,532-533`).
- Implementation note: `templates/base.html` already renders
  `{% block breadcrumb %}` inside the top bar (block at L233, under the
  "Top bar: breadcrumb + identity + theme toggle" comment at L227) — why
  the files-page breadcrumb currently renders left of the main pane is
  unexplained; confirm against the live page before moving it. Ten
  templates override `{% block breadcrumb %}`; a files-page-only fix must
  not disturb the other overrides.

### F-3 — Admin "Traffic & Attack Logs": request-log filters never update the display; "Next" pagination issues no request at all (user, 2026-12-28)

- Build under test: **0.1.0-26** (packaging `2822677`, deployed to
  cloud1 2026-12-28).
- Verbatim report: "The Admin section, 'Traffic & Attack Logs' needs a
  lot of help: The 'Request Log' section has all the right
  sorting/selection, but it doesn't update the display in any way. The
  display will only update when I click in 'IP / Path search', then press
  'Return' on the keyboard - it should either update with each selection
  change, or have an 'Apply' button. Additionally, the 'Next' pagination
  there doesn't work - it's not even showing up in the server logs as a
  request (only thing in there has 'page=1'."
- Root cause (confirmed against the htmx 2.0.4 source and the
  templates): the table partial's root element
  (`templates/partials/_admin_logs_table.html:3`) carries **no
  `id="logs-table"`**. On page load the container
  `templates/admin_logs.html:330-334`
  (`<div id="logs-table" hx-get="/admin/logs/table?…"
  hx-trigger="load" hx-swap="outerHTML">`) fetches the partial and the
  id-less fragment root **replaces** the id-bearing container, so after
  the first load `#logs-table` no longer exists in the DOM. Every later
  swap targets `#logs-table` — the filter form
  (`admin_logs.html:264`, `hx-trigger="change"`) and the Previous/Next
  anchors (`_admin_logs_table.html:61-63,73-75`) — htmx fails to resolve
  the target and aborts **before issuing the fetch** (`htmx.js:4186-4191`:
  unresolvable `hx-target` → `htmx:targetError` → return without
  `issueAjaxRequest`). No HTTP request reaches the server and the display
  never changes. The anchors' native navigation is suppressed too
  (`shouldCancel` returns true for anchors with an href, `htmx.js:2395-2413`),
  which is why "Next" leaves no trace in the server log — the only
  `/admin/logs/table` request ever logged is the initial `page=1` load.
- Why Return in the search box "works": the form's explicit
  `hx-trigger="change"` **replaces** the default `submit` trigger
  (`getTriggerSpecs`, `htmx.js:2286-2306`), so htmx never intercepts the
  submit. Return performs a native form submission; the form has no
  `action`, so the browser GETs the current URL (`/admin/logs` with the
  filter query string) → full page reload → the server renders the
  filtered page and the table loads fresh. The display updates only
  because the whole page reloads, not because of any HTMX swap.
- The correct pattern already exists in the repo: the Collabora discovery
  result keeps the target id on the response root —
  `src/web/admin/integrations.rs:359` emits
  `<div id="discovery-result" …>` into the stable empty container
  (`admin_integrations.html:92`). The logs-table partial deviates from
  it; this is a one-attribute class of bug, not a redesign.
- Fix direction (recorded, NOT implemented — record-only per user
  instruction): add `id="logs-table"` to the fragment root
  (`_admin_logs_table.html:3`), matching the integrations pattern. The
  existing `hx-trigger="change"` form then delivers the user's preferred
  behaviour — the table updates with each selection change — and
  Previous/Next start working. An explicit "Apply" button (the user's
  stated alternative) becomes redundant; note the hidden `page` input
  resets to 1 on filter changes, which is sane behaviour. The smoke test
  would not catch this class: it asserts HTTP 200 + shell render only,
  never the interactive swap.
- Status: recorded, fix pending user go-ahead.

### F-4 — Admin Groups: creating group "Family" answers raw JSON; the lowercase rule is an unnecessary gate (user, 2026-12-28)

- Build under test: **0.1.0-26** (packaging `2822677`, deployed to
  cloud1 2026-12-28).
- Verbatim report: "The groups create generated only this JSON:
  `{"error":"bad request","message":"bad request: group name must be
  1-64 characters of lowercase letters, digits, hyphens, or
 underscores"}`; A) the group was 'Family' - lower case shouldn't be a
  gate, B) it shouldn't return plain JSON, but a page explaining the
  error, or a pop up, preferably"
- Root cause A (the gate): `valid_group_name`
  (`src/web/admin/groups.rs:368-374`) accepts only
  `is_ascii_lowercase() || is_ascii_digit() || '-' || '_'`; "Family"
  fails on the capital F. The handler doc-comment
  (`groups.rs:93-95`) states the lowercase rule as intended, so this is
  a product decision to revisit, not a coding slip.
- Root cause B (the raw JSON): every admin mutation error path returns
  `AppError::…error_response()`, and `AppError::error_response`
  (`src/error.rs:99-130`) **always** serializes
  `{"error":…,"message":…}` JSON — no HTML negotiation. The groups forms
  are native POSTs (`templates/admin_groups.html:48,85,108,121`), so the
  JSON body replaces the whole page. The success path already demonstrates
  the right pattern: `render_groups` re-renders the full page with a
  flash banner (`groups.rs:298-320` → `#groups-message`,
  `admin_groups.html:38-41`, currently success-styled).
- Defect class (fix the class, not the site): 58 `error_response()` call
  sites across `src/web/admin/` (groups 17, users 17, integrations 10,
  notifications 9, logs 4, mod 1); the native-form mutation paths that
  definitely hit users with JSON are `groups.rs` create/delete/members
  (incl. the duplicate-name 409 at `groups.rs:135-137`) and `users.rs`
  create/password/token (`users.rs:48-49,340,399`). `valid_group_name`
  is the only admin name validator; user creation has no equivalent gate.
- Fix direction (recorded, NOT implemented):
  - A: relax the validator to accept `[A-Za-z0-9_-]`, and decide the
    normalization policy — either store as typed (then "Family" and
    "family" are two distinct groups, confusing for ACL/shares) or
    case-fold to lowercase for storage + uniqueness and say so in the
    success flash ("Group 'family' created."). Nextcloud treats group
    names case-insensitively in practice; the second option is the
    recommended one, but it is the user's call.
  - B: route form-POST error paths through a re-render with an
    error-styled flash (extend the existing `#groups-message` mechanism
    with an error variant / flag on the template struct) instead of
    `error_response()` JSON — consistent with the page's existing
    success UX and the least invasive option. A literal pop-up/modal
    would additionally require HTMX-ifying the native forms; the user
    ranked "a page explaining the error" acceptable, so the banner is
    the recommended route. Apply the same treatment across the class
    (users.rs and the other group mutation handlers), not just create.
- Status: recorded, fix pending user go-ahead (including the A policy
  decision).

**F-4 policy decision — A resolved (user, 2026-12-28).** Verbatim: "for
A) do Accept mixed case, case-fold to lowercase for storage/uniqueness,
- your recommendation". Implementation notes for when the go-ahead comes:

- Validator (`groups.rs:368-374`): accept `[A-Za-z0-9_-]`, 1-64 chars
  (length checked on the trimmed input, as today).
- Storage/uniqueness: case-fold the trimmed name to lowercase before
  INSERT; the existing `UNIQUE` on `groups.name`
  (`migrations/0011_webui_overhaul.sql:69`, whose comment already
  assumes "lowercase slug/display name") then enforces folded uniqueness
  for free — no schema change. A create of "Family"
  when "family" exists hits the `is_unique_violation` branch
  (`groups.rs:135-137`).
- User-visible name: success flash reports the stored lowercase name
  ("Group 'family' created."); the duplicate error names the existing
  group. Both go through the error/success banner path from fix
  direction B — the duplicate 409 must stop answering raw JSON too.
- Scope guard: this decision covers group names only; user creation has
  no equivalent gate (recorded above) and stays as-is unless the user
  says otherwise.

**F-4 implemented — fix-A + fix-B (2026-12-28, code `76c82d6`).** Go-ahead
verbatim: "ok - let's normalize it then. you sold me." What shipped:

- Fix A: `valid_group_name` accepts `[A-Za-z0-9_-]` (1-64 chars, trimmed);
  `create_group` case-folds the name to lowercase before INSERT. The fold
  is load-bearing: SQLite TEXT comparison is BINARY, so the existing
  `UNIQUE` on `groups.name` only enforces case-insensitive uniqueness
  because every stored name is canonical-lowercase. No schema change.
  The success flash reports the stored lowercase name
  ("Group 'family' created.").
- Fix B: all four groups mutation handlers (create/delete/members/remove)
  re-render the page with an error-styled `#groups-message` banner
  (`role="alert"`, `border-light-error`/`bg-light-error-container` tokens
  per the `admin_edit.html:35-40` precedent) on every error path —
  duplicate name, invalid name, missing ids, not-found, DB failure. The
  template model gained `message_error` to select the banner variant;
  the DB-failure fallback is a friendly fixed message, not the raw
  `AppError::Display`.
- Not fixed (class remainder): the other 41 form-mutation `error_response()`
  sites (users 17, integrations 10, notifications 9, logs 4, mod 1) still
  answer JSON on native-form errors; `users.rs` create/password/token is
  the next reported-instance candidate. The 4 sites left in `groups.rs`
  (`groups.rs:72,76,418,422`) are GET page-load data fetches, a separate
  minor class.
- Tests: lifecycle test duplicate/invalid/duplicate-membership assertions
  moved from 409/400 to 200 + error-flash body checks; new
  `admin_groups_names_are_case_folded_and_unique_case_insensitively`
  covers the fold, the folded-name flash, and case-variant dedup.
  Gate: fmt clean, `cargo test --workspace` 265/0/1, clippy `-D warnings`
  clean.
- Status: implemented in `76c82d6`; not yet packaged/deployed (next
  build bump carries it).

**F-4 remainder closed — residual `error_response()` class (2026-12-28, code `14f79d8`).** Go-ahead verbatim: "may as well fix the rest of them too". What shipped:

- All 41 residual form-mutation `error_response()` sites (users 17,
  integrations 10, notifications 9, logs 3, mod 1) re-render their page
  with the error variant of the page's message banner, and the 4
  `groups.rs` GET/load sites degrade to empty data + banner. New
  `AppError::user_message()` accessor (`src/error.rs`) supplies the
  banner text (detail without the status prefix).
- Deliberate exception: `logs_export` keeps its JSON error body — a
  file download has no page to re-render; the reason is documented in
  code next to the call site.
- Templates: `admin.html` / `admin_integrations.html` /
  `admin_notifications.html` banners become two-branch
  (`message_error` selects `role="alert"` error variant; the dashboard
  keeps its dismiss button); `admin_logs.html` gains a `#logs-message`
  banner; the logs-table partial renders an in-fragment error banner so
  a degraded HTMX swap is never silent.
- Tests: the three failure-status assertions in
  `tests/admin_analytics.rs` (integrations range, notification severity,
  missing-notification delete) move from 400/404 to 200 + banner body
  checks. Behavior change: admin form errors return 200 with a banner
  instead of JSON 400/404/409; success paths unchanged.
- Gate: fmt clean, `cargo test --workspace` 265/0/1 (matches the
  `76c82d6` baseline), clippy `-D warnings` clean.
- Status: implemented in `14f79d8`; not yet packaged/deployed (next
  build bump carries it). F-1/F-2/F-3 remain open.

### XCF decode feasibility confirmed — F-2 unblocked (2026-12-28)

- F-2's open question — whether a pure-Rust XCF decode is feasible — is
  answered YES: `xcf` 0.4 (shivshank/xcf-rs) decodes GIMP XCF RGB/RGBA
  in pure Rust; `craft-xcf` (storytold/craft-libs) covers spec v0–26
  incl. GIMP 3.2, RLE/zlib tiles, 16/32-bit int+float.
- Full format-coverage backlog + the `~/Nextcloud` inventory scan
  (2026-12-28, nala, read-only) recorded in
  `docs/planning/IMAGE_FORMAT_SUPPORT.md` (IF-1–IF-16): 9,408 images,
  9,144 already supported; easy pure-Rust adds = ICNS/PSD/XCF/KRA/DNG/
  PPM/XBM (+svgz); AI via pure-Rust PDF rasterizer (hayro /
  pdfboss-render); EPS via Ghostscript (user-approved); PXM (Pixelmator,
  `PXMT_DOC` magic) marked worth-trying; SJPG excluded per user.
- F-2 stays open pending implementation (IF-3, Batch 1).

### F-5 — Collabora/WOPI: "Open in Collabora" shows a silently blank editor — the launch POST form is incompatible with coolwsd (user report + agent diagnosis, 2026-12-28)

- Build under test: **0.1.0-26** (packaging `2822677`, deployed to cloud1
  2026-12-28). Production: `https://papertigerautomatons.ch` (VPS Apache →
  cloud1:8080). Collabora = `collabra` container on `podman2.lan:9980`
  (coolwsd 26.04.7.1). Admin → Integrations: `collabora_url =
  https://podman2.lan:9980`, `collabora_public_url` **empty**,
  `collabora_allow_insecure_tls = true`. Server-side discovery probe
  succeeds ("Online — 101 apps advertised") — the failure is entirely
  browser-side.
- Verbatim report: "nothing there" — opening `Documents/agorophobia.odt`
  (file id 218812) renders the launch shell, but the editor iframe area
  stays blank. No error anywhere.
- **Root cause 1 (measured): the POST launch's response CSP excludes the
  launch origin.** `templates/file_wopi.html` POSTs `WOPISrc`,
  `access_token`, `access_token_ttl` as *body fields* to the discovery
  urlsrc (which ends in `?`). coolwsd builds the response's
  `frame-ancestors` from the WOPISrc host **only when it can read WOPISrc
  from the URL query**. Measured directly against coolwsd: POST rendering →
  `frame-ancestors podman2.lan:*` (launch origin
  `papertigerautomatons.ch` absent); GET rendering with the same params in
  the query → `frame-ancestors podman2.lan:* papertigerautomatons.ch:*`.
  The iframe ancestor is `https://papertigerautomatons.ch` → refused →
  blank frame. Adding `Origin`/`Referer` headers to the POST does not
  change the result (both measured). The POST-rendered page also carries
  the params nowhere else (grep of the rendered HTML: no `WOPISrc`, no
  file id).
- **Root cause 2 (measured in `initialization.js`): the editor page reads
  WOPI params exclusively from `location.search`.**
  `initiateCoolParams()` builds `window.coolParams` from
  `window.location.search` only, and the session payload uses
  `new URLSearchParams(location.search).get("WOPISrc")`. In the POST flow
  the iframe URL is `cool.html?` with an empty query (fields are in the
  body), so even if the frame rendered, the editor gets no WOPISrc →
  malformed WS/session URL. collabra logs corroborate this failure mode in
  the user's browser during the click-through window (15:25–15:27 UTC):
  `Client WS Request: Invalid URI`, paired with
  `WRN … Expected: 0e6f187ae4; Actual URI path with version hash:
  /browser/`.
- **The GET flow is proven end-to-end.** In a clean Chromium (cert errors
  ignored): `GET /browser/<hash>/cool.html?WOPISrc=…&access_token=***&access_token_ttl=…`
  → page loads ("🐴 Online Editor"), the WS connects (no Invalid URI), and
  coolwsd issues `GET /wopi/files/218812` CheckFileInfo → VPS Apache →
  my-jcloud (cloud1 journal: `"COOLWSD HTTP Agent 26.04.7.1"` from
  192.168.1.2) → 401 **only** because the test token was a dummy (prod
  signing secret is a per-process ephemeral UUIDv7, `src/wopi/mod.rs`;
  tokens are stateless HMAC-SHA256, `src/wopi/tokens.rs` — not forgeable
  offline). The collabra → VPS → cloud1 callback leg is therefore proven
  working; routing is not the problem.
- **Fix direction (recorded, NOT implemented — the other agent owns the
  code):** replace the POST form with a direct GET: append
  `WOPISrc=<enc>&access_token=***&access_token_ttl=<ttl>`
  (URL-encoded) to the urlsrc — it already ends in `?` (edit) /
  `?permission=readonly&` (view), so plain concatenation works for both
  actions — and set the result as the iframe `src`. This fixes root causes
  1 and 2 in one stroke (CSP includes the launch origin;
  `location.search` carries the params). The auto-submit IIFE and hidden
  inputs in `file_wopi.html` become unnecessary; the iframe
  `name="wopi_frame"` can stay. Verify with a real user click (the dummy
  token cannot pass CheckFileInfo).
- **Second blocker (browser side, NOT fixed by the code change): the
  Collabora certificate.** The container serves a self-signed cert
  generated at container startup (`Dummy Authority`, `CN=localhost`, **no
  SAN extension**; notBefore == container start 15:14 UTC — regenerated on
  every restart). Chromium/Electron rejects `podman2.lan` even with the CA
  trusted (CN mismatch, no SAN to fall back on), and any trust expires on
  container restart. Per-browser exceptions (thisisunsafe / Firefox
  add-exception) work but are session/profile-scoped; the desktop preview
  pane's interstitial did not accept the bypass in our attempt. Durable
  fix: serve Collabora under a hostname with a valid cert (e.g.
  `collabra.papertigerautomatons.ch` on the VPS, proxying to
  podman2:9980 **including the WebSocket upgrade**), then set *Public URL*
  in Admin → Integrations — `rewrite_host` (`src/wopi/mod.rs`) rewrites
  the urlsrc host for the browser; or mount a stable cert with
  `SAN=podman2.lan` into the container. Note `collabora_public_url` is
  currently empty, so browsers hit `podman2.lan:9980` directly.
- UX note (optional, not required for F-5): the Integrations page reports
  Collabora "Online" from the server-side discovery probe alone; a
  browser-side failure (cert/CSP) presents as a silently blank editor with
  no diagnostic. Surfacing a browser-test hint or a cert warning on the
  integrations card would make this class self-explanatory.
- Status: recorded; fix direction recorded; implementation pending (other
  agent owns the code). Diagnosis measured against production 0.1.0-26 on
  cloud1/podman2, repo state `4df29ec`, 2026-12-28.

**F-5 (cont.) — durable transport fix: same-origin reverse proxy through
my-jcloud (design recorded 2026-12-28, post-SSL-off; user proposal,
verified against the Collabora Online docs).** This supersedes the
"Second blocker" bullet's durable-fix recommendation (subdomain hostname or
stable mounted cert): with the proxy below, neither a new certificate nor a
new hostname is needed.

- **Transport state change since the bullet above (measured 2026-12-28
  ~18:15 CET).** The collabra container was recreated with
  `extra_params=--o:ssl.enable=false`, persisted in podman2's
  `~/.config/systemd/user/container-collabra.service` (survives restarts);
  production `collabora_url` updated to `http://podman2.lan:9980`
  (`admin_kv`, 2026-12-28T17:07:52Z; `collabora_public_url` still empty).
  Plain HTTP on 9980 now answers 200; the TLS handshake fails. The cert
  blocker is gone — but it is replaced by **mixed content**: an `http://`
  iframe inside the `https://papertigerautomatons.ch` launch page is
  blocked by Firefox (Network panel flags the POST to `podman2.lan:9980`
  "Mixed Block", user screenshot) and by Chromium (injected iframe
  produces no resource entry; no request reaches collabra or my-jcloud).
  The old cert was unusable regardless (`CN=localhost`, no `subjectAltName`
  — verifying with `openssl x509 -noout -ext subjectAltName` on the
  extracted cert).
- **Proposal (user):** an actix route (e.g. `/office/{*}`) in my-jcloud
  that forwards everything the browser sends to podman2 and back. The
  editor becomes same-origin with the site: everything the browser sees
  comes from `papertigerautomatons.ch`, never from `podman2.lan` directly.
- **Docs support** (Collabora Online configuration docs, `coolwsd.xml.in`,
  and CollaboraOnline/online#10388 — the same Docker-behind-proxy
  topology):
  - `--o:net.service_root=/office` — "prefix all the pages, websockets,
    etc. with this path. This includes the discovery URL." coolwsd natively
    emits the prefixed URLs; the proxy strips the prefix before forwarding
    (#10388 pattern: `rewrite ^/collabora/(.*)$ /$1 break`). coolwsd serves
    the bare paths; the prefix exists only in generated URLs.
  - `--o:ssl.termination=true` — required once TLS terminates upstream;
    without it (with `ssl.enable=false`) a deployment report notes "the
    editor loads and then hangs on an empty page". The container currently
    has `ssl.enable=false` but **not** `ssl.termination=true`.
  - `--o:aliasgroup1=https://papertigerautomatons\.ch` — the client-origin
    allowlist; also enables embedding my-jcloud images into documents and
    governs which origins coolwsd trusts for framing.
  - `server_name=papertigerautomatons.ch` — optional if the proxy forwards
    `Host: papertigerautomatons.ch` ("derived from the request" when empty);
    explicit is safer.
  - WebSocket endpoints per the docs: `/cool/ws` (compact, WOPISrc via
    query — matches the decoded `init.js`: `n + t.host + "/cool/ws?WOPISrc=…"`),
    `/cool/<hash>/ws` (legacy), `/cool/adminws`.
- **Design for my-jcloud (code — other agent owns):**
  - Route `/office/{*}` → strip `/office` → forward to
    `http://podman2.lan:9980/{*}` with `Host: papertigerautomatons.ch`,
    streaming responses, **and WebSocket upgrade passthrough** (the fiddly
    actix part: `actix-http-proxy` or a manual tokio bridge — a plain
    request handler will not carry the 101).
  - `collabora_public_url` stays **empty**: with `service_root` +
    `server_name`, discovery already emits
    `https://papertigerautomatons.ch/office/…` urlsrc. (`rewrite_host`,
    `src/wopi/mod.rs:391-404`, keeps only the *authority* of `public_url`,
    so it could not carry the `/office` path anyway.)
  - The callback leg is untouched: collabra →
    `https://papertigerautomatons.ch/wopi/files/<id>` → VPS → my-jcloud.
  - podman2 side (infra/user decision): extend the unit's `extra_params` →
    `--o:ssl.enable=false --o:net.service_root=/office
    --o:ssl.termination=true --o:aliasgroup1=https://papertigerautomatons\.ch`.
  - VPS: the existing vhost already proxies `papertigerautomatons.ch/*` →
    cloud1:8080 (proven — the `/wopi/files` callback reached my-jcloud), so
    `/office/*` should arrive with **zero VPS changes**; verify Apache
    passes the WebSocket `Upgrade` through to my-jcloud.
- **What this removes:** the cert class (one LE cert covers everything),
  mixed content (same origin), `podman2.lan` visibility to the browser,
  and any per-network/LAN dependency for the editor.
- **Verify empirically (flagged, not resolved):**
  1. The bundle builds the WS URL from `window.location.host + "/cool/ws"`
     and the rendered cool.html carries no `<base>` tag; whether
     `service_root` also prefixes that URL needs a real-browser check. If
     it does not, add a `/cool/{*}` proxy route as well (or drop
     `service_root` and proxy coolwsd's bare `/browser/*` + `/cool/*`
     paths at the root — same effect, minus the prefix nicety).
  2. Apache upgrade passthrough on the VPS for `/office/*`.
- The F-5 GET-launch fix (root causes 1 and 2 above) is **still required**
  — the POST-form bug is orthogonal to transport; the proxy only makes the
  transport clean.
- Status: design recorded; implementation pending (other agent owns the
  code). Transport state measured against production 0.1.0-26, repo state
  `4df29ec`, 2026-12-28.

### F-1 / F-2 / F-3 implementation + IRL verification (2026-12-28, gate 269/0/1)

Per the user's 2026-12-28 instruction ("first finish F1-F3, then we'll see
where we're at"), all three findings are implemented and verified:

- **F-1 — breadcrumb placement — `5a99925`.** Root cause:
  `_files_tree.html` emitted two root-level elements into the
  `lg:flex-row` two-pane container in `files.html`, making the breadcrumb
  a third flex item squeezed to content width to the left of the main
  pane. Fix: wrap breadcrumb + tree pane in a single `flex flex-col` root
  inside the partial; `files.html` untouched. IRL verification: the
  rendered `/files` HTML shows the wrapper immediately before the files
  breadcrumb, both before `#tree-pane` (byte positions 30937 < 31042 <
  32550). Trap noted for future checks: `base.html`'s top-bar `<nav>`
  also carries `aria-label="Breadcrumb"`, so structural assertions must
  anchor on the files breadcrumb's own classes. Real-browser visual
  confirmation is outstanding (user click-through).
- **F-3 — logs-table HTMX target — `8ef6798`.** Root cause: the
  `/admin/logs/table` fragment root was id-less, so the initial load swap
  replaced the id-bearing `#logs-table` container and every later
  `hx-target="#logs-table"` resolution failed with `htmx:targetError`
  before a fetch. Fix: `id="logs-table"` on the fragment root (mirrors
  the Collabora `discovery-result` precedent); the existing
  `hx-trigger="change"` filters now auto-update the table in place. IRL
  verification: `GET /admin/logs/table` fragment root now carries the id.
  Interactive confirmation (filter change swaps rows without a full page
  reload) is the user's click-through.
- **F-2 — XCF previews — `e4897d4`** (= IF-3, Batch 1). `jcloud-media`
  gains the `xcf` 0.4 crate (Unlicense; byteorder + derive-error only)
  and a new `xcf` module. Header pre-checks (magic, RGB colour type,
  width/height, 400 MP bound) keep non-XCF, grayscale, oversized and
  GIMP-3.x files (v014+, beyond the crate's known versions — and its
  `unimplemented!()` panic path) answering `None` → 404. Visible layers
  flatten bottom-up with alpha-over at their recorded offsets and
  opacities (`PROP_OFFSETS` / `PROP_OPACITY` / `PROP_FLOAT_OPACITY` /
  `PROP_VISIBLE`). Limits, documented in the module: RLE tiles only —
  GIMP writes `comp=1`, so this covers what GIMP produces, but zlib-tile
  files fail to parse; non-Normal blend modes composite as Normal;
  masks/groups not applied; RGB canvases only.
  - Tests: four new `jcloud-media` unit tests — two-layer pre-2.7 fixture
    (330×476) decodes with opaque pixels; v011 fixture (3478×2082)
    decodes; `xcf` classifies as image without a mime; non-XCF/truncated
    bytes answer `None`. Both fixtures are real files from the user's
    tree (committed under `tests/fixtures/`).
  - Gate: `cargo test --workspace` **269 passed / 0 failed / 1 ignored**
    (was 265/0/1); clippy `-D warnings` clean; `cargo fmt --check` clean.
  - IRL verification (local debug binary, harness scratch `irl-f123`):
    upload `xcf_two_layers.xcf` → 200; `GET
    /files/thumb?file=xcf_two_layers.xcf&w=256` → 200 with JPEG magic
    `ff d8 ff`, ETag `"05d39c8b964f3b15-1798482001-422926-256"`, and a
    15,004-byte cache file under `users/jgtaylor/thumbs/`.
- The status table above (F-1/F-2/F-3 OPEN) is the snapshot as of
  `4df29ec`; this record supersedes it. F-5 (Collabora blank editor)
  remains open — fix direction recorded in the user's F-5 entry.

### Image-format Batch 1 implementation + IRL verification (2026-12-28, gate 276/0/1)

Batch 1 of `planning/IMAGE_FORMAT_SUPPORT.md` (user go-ahead 2026-12-28:
"do Batch 1, then come back") delivered in one code commit `8c39ef8`
(gate: `cargo test --workspace` **276 passed / 0 failed / 1 ignored** —
was 269/0/1; clippy `-D warnings` clean; `cargo fmt --check` clean).
All decoders follow the guard-not-error policy (`None` → 404);
`RECOGNIZED_EXTS` +7 so `media_kind` classifies them with no further
change (E16 drift guard satisfied); `jcloud-media` public items stay at
five. Real-tree fixtures committed under `tests/fixtures/`.

- **IF-1 — ICNS (97 tree files).** New `crates/jcloud-media/src/icns.rs`
  decodes via `icns` 0.5 with `pngio` only: all 97 tree files carry
  legacy RGB24+mask elements (`it32`/`t8mk` etc.), so `jp2io`
  (hayro-jpeg2000) stays off for binary budget. Largest non-mask entry,
  alpha mask composited. Fixture `app_icon.icns` (vmware
  `document.icns`, 35,210 B).
- **IF-4 — KRA (3 tree files).** New `crates/jcloud-media/src/kra.rs`
  extracts `mergedimage.png` (fallback `preview.png`) from the zip
  container; `zip` promoted to a workspace dep shared with the
  folder-download path. 400 MP recorded-dimension guard before decode;
  layers/animation ignored by design. Fixture `krita_signature.kra`
  (828,302 B).
- **IF-6 — PPM/PBM/PGM (1 tree file).** `pnm` feature on the shared
  `image` dep — one feature-list entry, no new dependency. Fixture
  `teapot.ppm` (196,623 B).
- **IF-7 — XBM (1 tree file).** New `crates/jcloud-media/src/xbm.rs`,
  hand-rolled ASCII parser (no crate in the tree decodes XBM): MSB-first
  packing, set bit = black on white, 400 MP bound. Fixture `updir.xbm`
  (479 B).
- **IF-8 — SVGZ (6 tree files).** `src/web/files/thumbs.rs` gunzips
  (`flate2`, already in the dep tree) and feeds the existing resvg path;
  format identified by mime or `.svgz` extension with a gzip-magic
  re-check; gunzip failure → 404 like any undecodable input. No fixture
  needed — the tests gzip SVG in code.
- Tests: +6 `jcloud-media` unit tests (real-tree fixtures, dimensions
  asserted), +1 `thumbs.rs` unit test (gunzip → resvg → JPEG magic),
  and the SVGZ half of the existing `svg_and_video_previews` webdav test
  (PUT `logo.svgz` → preview 200 + JPEG magic).
- IRL verification (local debug binary, harness scratch `irl-batch1`,
  proxy_mode header auth): one real-tree file per format uploaded via
  `POST /files/upload` → 200 each; `GET /files/thumb?file=…&w=256` →
  200 with JPEG magic `ff d8 ff` for all five:
  - ICNS `document.icns` (35,210 B) → 2,550 B thumb, ETag
    `"72f430241fb6e365-1798484636-35210-256"`, cache file written.
  - KRA `Signature Copy.png.kra` (828,302 B) → 4,214 B thumb, ETag
    `"6338509bc638d52d-1798484636-828302-256"`, cache file written.
  - PPM `teapot.ppm` (196,623 B) → 12,838 B thumb, ETag
    `"2af0e6b39bbed04d-1798484636-196623-256"`.
  - XBM `updir.xbm` (479 B) → 538 B thumb, ETag
    `"21f6b5b61e54a964-1798484636-479-256"`.
  - SVGZ `sankey-glyphs-3.1.0.svgz` (372,717 B) → 14,706 B thumb, ETag
    `"d328f3686fa0019b-1798484636-372717-256"`.
  - Harness note: the first run 404'd ICNS/KRA because the harness
    queried the fixture name while the server stores the multipart
    filename (`document.icns`, `Signature Copy.png.kra`); re-querying
    under the stored names returned 200. Harness bug, not a server bug.
- Batch 1 complete (IF-3 XCF landed earlier at `e4897d4`). Batch 2
  (IF-2 PSD, IF-5 DNG) and Batch 3 (IF-9 AI MSRV decision, IF-11 PXM
  research, IF-10 EPS/Ghostscript) remain as planned; 0.1.0-27 packaging
  still awaits user go-ahead.

## 2026-12-28 — Image-format Batch 2 IRL (PSD, EXIF orientation, DNG)

- Code: `621ca83` — `feat(media): image Batch 2 — PSD composites, EXIF
  orientation, DNG strip test`. Gate: `cargo test --workspace` **281
  passed / 0 failed / 1 ignored**; `cargo clippy --workspace
  --all-targets -- -D warnings` 0; `cargo fmt --check` clean.
- IF-2 (PSD/PSB): `crates/jcloud-media/src/psd.rs` via `ag-psd` 0.3
  (MIT; sole dep flate2 already in the tree). Header guard (8BPS magic,
  ≥ 26 B, 400 MP cap before allocation), visible-layers composite with
  `use_raw_data`, guard-not-error (None → 404). `psd`/`psb` added to
  RECOGNIZED_EXTS.
- EXIF orientation: new `exif_orientation` public reader (raw TIFF-family
  IFD0 SHORT read + JPEG APP1) applied in the thumbnail path before the
  resize math; thumb cache keys gain a `-v2` generation marker (sweeper
  is mtime-based, old generations age out). The edit endpoint keeps its
  explicit rotate/flip controls and decodes unoriented bytes by design.
  Scope: ~22% of a sampled tree-JPEG set and both V5 album DNGs were
  affected (orientation 6/3) — phone photos were thumbnails sideways.
- IF-5 (DNG): verified existing support — `tiff_embedded_jpeg`
  (`5c1eecb`) already decodes the tree's Apple strips; rawloader 0.37
  (panics `ljpeg: sof.precision 10`; LGPL-2.1) and zenraw 0.3 (rust
  1.93 > MSRV 1.89) superseded. New synthetic big-endian IFD0 +
  single-strip test decodes end-to-end through `decode_image`.
- IRL verification (local debug binary, harness scratch `irl-batch2`,
  port 8124, proxy_mode header auth): uploads via `POST /files/upload`
  → 200 each; `GET /files/thumb?file=…&w=256` → 200 with JPEG magic
  `ff d8 ff`:
  - PSD `batch2_psd.psd` (repo fixture `net-boots - vector.psd`,
    300×300, 91,362 B) → 256×256 thumb, 10,633 B, cache key
    `af0013e11207ef32-…-256-v2`.
  - Orientation-6 JPEG (4032×3024 stored, tree file `…2760.jpg`,
    3,536,525 B) → **256×341 portrait** — pre-fix this was landscape
    256×192; this is the fix's proof. 32,903 B thumb.
  - DNG `IMG_5686.DNG` (26,213,951 B, iPhone 15 Pro Max) → 256×341
    portrait, 17,024 B — the DNG strip decodes and orientation 6 is
    applied.
  - All three cache keys carry the `-v2` generation marker.
- Batch 2 complete. Batch 3 (IF-9 AI MSRV decision, IF-11 PXM research,
  IF-10 EPS/Ghostscript) remains; 0.1.0-27 packaging carries F-1…F-4 +
  Batch 1 + Batch 2.

## 2026-12-29 — Android IRL round 1 (nextcloud/android 35.1.1) — research pass

- Build under test: my-jcloud 0.1.0-29 (cloud1, deployed+verified
  2026-12-29), tree `9e48ba4`. Client: nextcloud/android 35.1.1
  (android-library 2.27.1), identity bob@papertigerautomatons.ch,
  client 192.168.1.2.
- User report (verbatim): "go ahead and start your android client api
  research - you need to know all the endpoints, all the methods, all the
  return/error codes, etc.  Create a cheat sheet for yourself - improve it
  as you go - consider this deep-research - in the end, you should have
  enough TERSE, DENSE, short cheets that you can keep them in mind as you
  work. You were born a rust expert, now you need to become an expert on
  the latest Nextcloud server, and the Android Nextcloud Client."
- Evidence: server journal `/tmp/android-test-journal.log` (475 client-UA
  lines); client log `~/Nextcloud/android-client-logs.txt` (9313 lines).
- Findings (recorded, not implemented) — full contract research in
  `ANDROID_CLIENT_API_RESEARCH.md` (repo root):
  - W-1 walled-garden `GET /index.php/204` → 404 ×33 → uploads gated
    `NO_NETWORK_CONNECTION` (0 PUTs; client log 1322-1502). Root cause:
    route absent (`src/main.rs`). Fix direction: register
    `GET /index.php/204` → 204 + empty body.
  - W-2 capabilities `files_sharing.public.expire_date` lacks `enabled` →
    client unguarded `getBoolean` → JSONException → `E Exception while
    getting capabilities` ×~10 (client log 173,237,323,…). Root cause
    verified: `GetCapabilitiesRemoteOperation.java` parseResponse
    expire_date block; `src/api/ocs.rs` `capabilities_payload`. Fix
    direction: add `enabled:true` (JSON+XML arms).
  - W-3 sharees returns flat array (no OCS envelope) → `E Exception while
    getting users/groups` ×3 (client log 5227,5231,5235). Fix direction:
    `ocs.data.exact{users,groups,remotes,remote_groups,emails}`+`data{…}`.
  - W-4 `GET shares` XML data empty → `Got 0 shares` ×4 (client log 5157);
    `GET shares/{id}` missing → 405 (`UNHANDLED_HTTP_CODE: 405`, client log
    197). Fix direction: full `<element>` XML + GET route.
  - W-5 notifications list 404 ×26; recommendations 404 ×24; `DELETE push`
    405 ×1; user_status absent. Fix direction: add routes.
  - W-6 proxy register `E` ×many (`RegisterAccountDeviceForProxyOperation`,
    client log 199,310,533,1027,1107). Mechanism UNVERIFIED.
  - W-7 albums double-segment `PROPFIND /photos/bob/albums/albums` 404 ×4.
    UNVERIFIED cause.
- Test-plan results (T0–T7) recorded in
  `docs/planning/ANDROID_CLIENT_TEST_PLAN.md`: T0 PASS, T1 PASS, T2 FAIL
  (W-1), T3/T4/T6 NOT RUN (no evidence), T5 PARTIAL (W-3/W-4), T7 recorded.

## 2026-12-30 — Android IRL round 1 — server-side fixes delivered

Follow-up to the 2026-12-29 research pass (above): every W-item whose
mechanism was root-caused is fixed in `f95196e`; on-device verification
pending on the next round.

- **W-1 fixed** — `GET /index.php/204` answers `204` + empty body
  (`walled_garden_probe`); the 404 had gated every upload
  `NO_NETWORK_CONNECTION`.
- **W-2 fixed** — capabilities `files_sharing.public.expire_date` carries
  `enabled: true` (JSON+XML arms).
- **W-3 fixed** — sharees answer the OCS envelope
  (`data.exact.{users,groups,remotes,remote_groups,emails}` + partial
  arrays).
- **W-4 fixed** — `GET`/`POST .../shares` serialise the full `<element>`
  XML; `GET shares/{id}` registered; `shares?path=<p>[&subfiles]` filter.
- **W-5 partially fixed** — notifications list (200 + empty JSON array),
  recommendations (disabled + empty feed), `DELETE .../push` (2xx);
  `user_status` still open (not needed by 35.1.1).
- **W-6 open** — proxy register still 404s; mechanism UNVERIFIED.
- **W-7 open** — albums double-segment; cause UNVERIFIED.
- **EOL banner** — reported version `30.0.0.1` → `33.0.0.1`: client 35.1.1
  banners "This server is end of life" at major ≤ 30
  (`MainApp.OUTDATED_SERVER_VERSION`, `CapabilityUtils.checkOutdatedWarning`).
- **Version-gated compat** — `files.windows_compatible_filenames: true`
  advertised; PUT auto-indexes missing parent directories (≥32 clients skip
  their MKCOL chain, server#57875).
- Gate at `f95196e`: **306/0/1** (`cargo test --workspace`), clippy 0, fmt
  clean. Regression test `android_irl_2026_12_29_server_side_fixes`
  (`tests/webdav.rs`) locks every fixed contract; `tests/discovery.rs`
  extended (204 probe, version 33).
- Still to verify on-device: T2 upload flow end-to-end, T3/T4/T6, T5 share
  wire shape, and the ≥32 MKCOL-skip behaviour against production.

## 2026-12-30 — Android crash during folder sync: non-numeric root oc:id sentinel (W-8) — fixed `551f6a8`, packaged 0.1.0-38

- User report: two crash-report screenshots (nextcloud/android 35.1.1,
  build 350010190 gplay, Samsung SM-G556B / SDK 36) taken at 20:37:
  `java.lang.NumberFormatException: For input string: "root-mil"` at
  `Long.parseLong` → `OCFile.getLocalId` (OCFile.java:637) →
  `OCFileExtensionsKt.toFileEntity`/`toFolderMetadataUpdate` →
  `FileDataStorageManagerExtensionsKt.saveFolder` →
  `RefreshFolderOperation`. "Lade …" spinner behind the report screen.
- Server-side corroboration (cloud1 journal, 20:35:18–20:37:46 CET):
  four consecutive root PROPFINDs `GET/PROPFIND /remote.php/dav/files/milan/`
  from the client UA, each 207, then the client went silent — the retry
  loop after each crash. (The 20:40:12 service restart in the same window
  is the unrelated 0.1.0-37 package install.)
- Root cause (source-verified at tag 35.1.1 + android-library 2.27.1):
  `WebdavEntry.remoteId` ← `{owncloud.org/ns}id`; `OCFile.getLocalId()`
  parses `remoteId.substring(0, 8)` as a Long whenever the value exceeds
  8 characters. my-jcloud's files-root sentinel was `root-{username}`
  (`root-milan` → `"root-mil"`). Upstream crash class for
  non-conforming servers: #11390, #11444 (fixed there by the
  `length() > 8` guard; current `OCFile.kt` still requires the numeric
  prefix). Real NC parity: `Node::getId()` → `-1` fallback,
  `getDavFileId(-1)` → `-0000001{instance_id}`.
- Fix `551f6a8` (0.1.0-38, packaging `3fe9693`): sentinel is now
  `dav_oc_id(-1, instance_id)`; `mtime_and_root_propfind` asserts the
  exact value and mirrors the client's parse. Gate at `551f6a8`:
  307/0/1, clippy 0, fmt clean; extract-and-run probe of the shipped
  binary emits `<oc:id>-0000001oc38probe0000</oc:id>` on the root.
- Status: **fixed, packaged — deploy to cloud1 pending** (production
  stays 0.1.0-37). On-device re-verification of the crash and of
  T2–T6 / ≥32 MKCOL-skip remains open.
