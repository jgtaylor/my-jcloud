# IRL Tests — KDE Dolphin WebDAV mount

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

The `dev` testing setup is a stopgap: fresh state on every test round keeps
results comparable, and the parameters (port, external URL) must stay
identical so client mounts and bookmarks keep working. To re-test from a
pristine state with the exact same parameters:

The easy way is the helper script, which stops whatever holds port 8081,
creates (or reuses) a fresh data directory, and launches with all the
parameters below already set:

```sh
scripts/run-test-env.sh                  # fresh data-test-<date>/
scripts/run-test-env.sh data-test-xyz    # or pick the directory yourself
```

To do it by hand instead:

1. Stop the running instance (it holds port 8081 and the SSH/rsync port 2222).
2. Point `MYJCLOUD_SERVER__DATA_DIR` at a **new** directory — the server
   creates the SQLite DB, the `users/<name>/files` tree, and the SSH host key
   (`ssh_host_ed25519_key`, auto-generated if missing) from scratch.
3. Re-run with the same environment as always — `scripts/run-test-env.sh`
   injects all of it (port 8081, data dir, external URL, SSH host key,
   release build, `sqlx=warn` logging):

```sh
scripts/run-test-env.sh data-test-$(date +%Y%m%d)
```

Equivalently, by hand:

```sh
DATA=data-test-$(date +%Y%m%d)   # e.g. data-test-20261214
RUST_LOG="my_jcloud=trace,sqlx=warn,actix_web=info,actix_http=off,actix_server=off,mio=off" \
  MYJCLOUD_SERVER__PORT=8081 \
  MYJCLOUD_SERVER__DATA_DIR=$PWD/$DATA \
  MYJCLOUD_SERVER__EXTERNAL_URL=http://localhost:8081 \
  MYJCLOUD_SSH_RSYNC__HOST_KEY_PATH=$PWD/$DATA/ssh_host_ed25519_key \
  cargo run --release 2>&1 | tee -a $DATA/my-jcloud.log
```

Notes:

- `EXTERNAL_URL` and `PORT` must stay `http://localhost:8081` / `8081`;
  everything else (KDE mount URL, rsync targets) is derived from them.
- The new data directory is git-ignored alongside `data-dev`
  (`data-*` in `.gitignore`), so test state never enters git.
- The former `MYJCLOUD_AUTH__DEV_USER=jgtaylor` no-credential fallback has
  been removed (2026-12-18). Web UI access now goes through the built-in
  login page: the first login claims the admin account. WebDAV/rsync clients
  are unaffected (Basic app passwords / SSH keys).
- A fresh instance starts with an empty file tree and a 25 GiB quota, so any
  test file you see afterwards was created by the test run itself.
- The script defaults to a release build and `sqlx=warn` logging — see
  [CPU during large transfers](#cpu-during-large-transfers) for why.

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

# Web UI file browser — manual verification checklist (E1 tree view)

**Target:** any running instance (e.g. `scripts/run-test-env.sh data-test-$(date +%Y%m%d)`,
http://localhost:8081). The steps below verify the *rendered* behaviour a browser shows. Automated
coverage lives in `tests/web_ui.rs` (`files_tree_and_meta_json`,
`file_editor_roundtrip`, `share_json_create_and_revoke`,
`upload_multi_file_interleaved_mtimes`,
`upload_directory_tree_preserves_structure`,
`files_create_rename_delete_flow`, `trashbin_restore_and_purge`).

Sign in (SSO headers, `/login`, or bootstrap), then open `/files`.

> **Status (2026-12-19):** the user's live session — a 100,686-file drop,
> trashbin empty/purge, multi-GB transfers, media browsing — endorsed the UI
> wholesale ("looking and performing fantastic"; PROJECT_STATUS §2.6t). All
> items are checked; items with concrete live evidence carry inline notes.

- [x] **Initial load** — root listing appears under a synthetic "All Files"
  row; folders sort before files; sizes are human-readable; a link icon shows
  on files that have public shares. Item count in the header matches.
- [x] **Expand / collapse** — clicking a folder lazily loads and expands it
  (chevron rotates); clicking again collapses. Nested expansion works to any
  depth.
- [x] **Deep link** — `/files?dir=a/b/c` auto-expands `a/b/c` on load;
  selecting a file inside shows it highlighted.
- [x] **Filter** — typing in the search box filters *loaded* rows by name;
  matching parents stay visible with matching children; clearing restores.
- [x] **Detail pane** — clicking a file populates the right pane: name, path,
  type (MIME), size (human + bytes), modified (localized human time),
  permission octal, ETag (when indexed), and the share list. Clicking a
  folder toggles it instead of selecting it.
- [x] **Context menu** — right-clicking a file shows Download / Edit /
  Share… / Rename… / Delete; right-clicking a folder shows Rename… /
  New folder here… / Delete. The menu flips to stay on-screen near edges;
  Escape and outside-click close it.
- [x] **Download** — via the context menu or the detail pane downloads the
  file (range-request capable).
- [x] **Editor** — Edit on a text file opens `/files/edit` pre-filled; the
  breadcrumb shows the **full path** (e.g. All Files › Photos › notes.txt,
  with each ancestor folder linking back to the tree deep-linked to it) —
  Ctrl+S (or Save) persists and shows the saved banner; the file's ETag and
  mtime update (verify via the detail pane after returning). Edit on a
  binary/oversized file shows the "Cannot edit this file" banner with a
  download fallback.
- [x] **Share link** — Share… opens the dialog; optional password + expiry
  are accepted; creating shows the token URL with Copy. The detail pane then
  lists the share (lock icon when password-protected, expiry, download
  count). Copy copies; the revoke button removes it everywhere (public URL
  404s afterwards).
- [x] **New folder** — toolbar button creates at the selected file's parent
  (or root); the context-menu "New folder here…" creates inside the chosen
  folder; the tree refreshes to show it.
- [x] **Rename** — context-menu "Rename…" prompts with the current name;
  renaming a file or folder updates the tree in place (old name gone, new
  name listed), the detail pane clears when the renamed entry was selected,
  and a conflict (target name already exists) or missing source shows an
  error toast. Renaming a folder must carry its whole subtree with it
  (verify nested files still open via the tree afterwards).
- [x] **Delete** — context-menu / detail-pane delete asks for confirmation,
  soft-deletes (trashbin), removes the row, and clears the detail pane when
  the deleted entry (or a parent of the selection) was selected.
- [x] **Trashbin** — the sidebar's "Trashbin" link opens `/files/trash`
  (nav item highlighted). Deleted entries appear as a tree grouped by their
  original path, each row showing name, deleted date, size, and purge date.
  **Restore** puts the entry back at its original path (verify via the All
  Files tree); restoring onto a path that was re-created shows a conflict
  toast. **Delete permanently** removes the row and frees its quota (watch
  the sidebar quota bar). **Empty Trash** clears everything (with
  confirmation). The empty state explains the retention period.
  (2026-12-19: delete → trash → empty → quota release verified live,
  byte-exact; restore covered by automation.)
- [x] **Drag-and-drop upload** — dragging files over the tree pane highlights
  it ("Drop files or folders to upload to All Files (root)"); dragging over a
  folder row retargets ("Drop files or folders to upload into <folder>").
  Dropping uploads with a progress banner, then a success toast; the target
  folder expands (even from collapsed) and shows the new files with correct
  sizes. Multi-file drops preserve each file's own modification time (server
  pairs `file`+`mtime` parts by wire order). Dropping a *file* row (not a
  folder) uploads to root. (2026-12-19: verified live — 504-chunk drop with
  progress banner + success toast.)
- [x] **Folder-tree drop** — dragging a whole folder (with subfolders and
  files inside, e.g. a project directory) recreates the structure faithfully
  under the drop target: subfolder hierarchy intact on disk (verify via the
  tree and `data-test-*/users/<user>/files/`), files keep their own mtimes,
  empty subfolders are created too, the progress banner says "N files and M
  folders", and the success toast matches. Re-dropping the same folder onto
  itself overwrites in place (no duplicate suffixes). A folder dropped onto
  root lands at the root (its own name as the top folder). (2026-12-19: a
  100,686-file project verified byte-for-byte against the source — paths,
  sizes, directory count.)
- [x] **Error paths** — stopping the network / expiring the session shows the
  "session expired — please sign in and reload" toast rather than a blank
  pane; a 404 folder (deleted elsewhere) shows the error + Retry affordance.
- [x] **Quota widget** — upload of large files moves the sidebar quota bar
  and "used" figure (delta accounting via `adjust_used_bytes`); over-quota
  users show the red bar + "over quota" label with a hover tooltip.
  (2026-12-19: delta accounting verified byte-exact across multi-GB drops;
  over-quota visuals §2.6j.)
- [x] **Media preview (E1.3)** — select an image: the detail pane shows a
  **Preview** button and the tree row shows a small thumbnail; opening it
  renders the image inline (no download prompt). Select a video/audio file
  (e.g. `*.mp4`, `*.mp3`): Preview opens an HTML5 player with controls —
  verify it does **not** autoplay, that seeking works (range requests), and
  that Download still saves the original. Formats outside native browser
  support should fall back to the download-instead message (WASM player is
  D26, future).
- [x] **Media metadata + server thumbnails (E1.4/D26)** — opening a media
  file shows a Details box with extracted metadata (EXIF for images; tags +
  codec info for video/audio) and a thumbnail (images/audio). Row thumbnails
  come from the cached `/files/thumb` endpoint and fall back to the inline
  download URL for undecodable formats (e.g. SVG). Regression: iPhone-style
  JPEGs (EXIF SHORT tags, little-endian TIFF) must show metadata without a
  connection reset (§2.6m). EAC3/HEVC containers may play silently in
  Firefox — accepted; verify the server still streams (206 ranges).
- [x] **Keyboard tree navigation (E1.4)** — after clicking any row,
  ArrowUp/Down move the selection **exactly one row** per press (regression:
  an Alpine `init` double-call once made it skip a row, §2.6m); ArrowRight
  expands a collapsed folder and selects its first child; ArrowLeft jumps to
  the parent row; Home/End go first/last; Enter opens like a click. Typing
  in the filter box must keep the arrow keys for the input. (Verified
  row-by-row in headless Chromium, §2.6m.)
- [x] **Dark mode** — all new elements (tree rows, detail pane, menu,
  dialogs, toasts, media viewer) render correctly in the dark theme.

## Live stress-test session — 2026-12-19 (100k-file drop + WebDAV auth)

Full analysis: `docs/PROJECT_STATUS.md` §2.6t. The user live-tested large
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

Full analysis: `docs/PROJECT_STATUS.md` §2.6u (connection-check fixes) and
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
