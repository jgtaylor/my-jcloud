# Testing Checklists

> **Status:** REFERENCE · **Authoritative for:** how to stand up a pristine
> test instance and what to verify by hand ·
> **Last verified:** 2026-12-26 · commit `388b3e1` (main; docs-audit sync —
> cited automation test names re-verified against `tests/web_ui.rs`)

Extracted on 2026-12-21 from `docs/history/IRL_TESTS.md` during the docs
reorg so the session log stays log-shaped. Section refs like "§2.6t" point
to `docs/history/PROJECT_STATUS.md`.

---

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
  [CPU during large transfers](../history/IRL_TESTS.md#cpu-during-large-transfers) for why.

---

## Web UI file browser — manual verification checklist (E1 tree view)

**Target:** any running instance (e.g. `scripts/run-test-env.sh data-test-$(date +%Y%m%d)`,
http://localhost:8081). The steps below verify the *rendered* behaviour a browser shows. Automated
coverage lives in `tests/web_ui.rs` (`files_tree_and_meta_json`,
`file_editor_roundtrip`, `share_json_create_and_revoke`,
`upload_multi_file_interleaved_mtimes`,
`upload_directory_tree_preserves_structure`,
`files_create_rename_delete_flow`, `trashbin_restore_and_purge`); the suite
has since grown to 29 tests — the names above are the ones covering these
checklist items.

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
