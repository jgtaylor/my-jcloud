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

The dev instance runs with `auth.dev_user = jgtaylor` and the default `proxy_mode = true`, so header-less requests are auto-authenticated — that is why KIO mounted with **no credential prompt and zero 401s**. In production (Caddy + Authelia, or Nextcloud Login Flow v2 app passwords) this fallback is inert; WebDAV clients must present a Basic credential that verifies against `app_passwords`.

## Reproducing this analysis

```sh
# run the server (dev instance)
RUST_LOG="my_jcloud=trace,sqlx=debug,actix_web=info,actix_http=off,actix_server=off,mio=off" \
  MYJCLOUD_SERVER__PORT=8081 MYJCLOUD_SERVER__DATA_DIR=$PWD/data-dev \
  MYJCLOUD_AUTH__DEV_USER=jgtaylor cargo run 2>&1 | tee -a data-dev/my-jcloud.log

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
3. Re-run with the same environment as always:

```sh
DATA=data-test-$(date +%Y%m%d)   # e.g. data-test-20261214
RUST_LOG="my_jcloud=trace,sqlx=debug,actix_web=info,actix_http=off,actix_server=off,mio=off" \
  MYJCLOUD_SERVER__PORT=8081 \
  MYJCLOUD_SERVER__DATA_DIR=$PWD/$DATA \
  MYJCLOUD_SERVER__EXTERNAL_URL=http://localhost:8081 \
  MYJCLOUD_SSH_RSYNC__HOST_KEY_PATH=$PWD/$DATA/ssh_host_ed25519_key \
  MYJCLOUD_AUTH__DEV_USER=jgtaylor \
  cargo run 2>&1 | tee -a $DATA/my-jcloud.log
```

Notes:

- `EXTERNAL_URL` and `PORT` must stay `http://localhost:8081` / `8081`;
  everything else (KDE mount URL, rsync targets) is derived from them.
- The new data directory is git-ignored alongside `data-dev`
  (`data-*` in `.gitignore`), so test state never enters git.
- `MYJCLOUD_AUTH__DEV_USER=jgtaylor` keeps the no-credential fallback that
  makes Dolphin mounting friction-free in dev; drop it only when testing the
  production auth path (Authelia headers or Login Flow v2 app passwords).
- A fresh instance starts with an empty file tree and a 25 GiB quota, so any
  test file you see afterwards was created by the test run itself.