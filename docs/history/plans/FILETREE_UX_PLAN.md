# File-tree UX plan — multi-select, sort, dates, upload button, code editors

> Delivered 2026-12-30 (moved to `history/plans/` per repo convention).
> Requested by the user; one commit per task; packaged 0.1.0-32 (`3451015`)
> and deployed after the last task. All five tasks verified live in a browser
> against a scratch server before packaging.

## Tasks

### T1 — Multi-select in the file tree — DONE (`dcfa346`)

- Ctrl/Cmd+click adds/removes one row from the selection; Shift+click selects
  the contiguous range from the anchor row.
- Plain click collapses to a single selection (existing behaviour: details
  pane, context menu, New Folder targeting keep working off the primary row).
- Selection is highlighted on every member row (`aria-selected` included);
  Escape clears it; Delete/Backspace deletes the whole selection (one confirm,
  then per-entry delete); right-clicking outside the selection collapses to
  that row first.
- Known limitation (not requested): dragging a row moves only that row.

### T2 — Sort by name / date / size / type — DONE (`9c36b6e`)

- Sort control beside the filter field: key select (Name, Date, Size, Type)
  + direction toggle. Folders stay first at every level (existing contract);
  direction reverses the file order within a level.
- Client-side sort applied per directory level in `rebuild()` — no wire
  changes; the server order stays the default until the user picks otherwise.
- Choice + direction persist in localStorage (`my-jcloud-sort`,
  `my-jcloud-sort-dir`).

### T3 — Date column in the tree — DONE (`f5dae64`)

- Every row shows its mtime between name and size, POSIX-style
  (`YYYY-MM-DD HH:MM`, local time, tabular-nums, full datetime in `title`);
  directories show none. Visible in both themes (hidden on narrow screens).
- Cyber Dead pane header gains the matching `DATE` column label.

### T4 — "Upload File" button — DONE (`526dcae`)

- Directly under the New Folder button (the two stack vertically in the
  toolbar's action column).
- Opens a native multi-select file picker; chosen files upload into the
  folder currently being browsed through the existing chunked `/files/upload`
  pipeline (progress bar, one retry, quota errors, mtime preservation all
  unchanged).

### T5 — ACE editor for code, CodeMirror for markdown — DONE (`195b288`)

- `/files/edit` keeps the textarea as the no-JS/CDN-failure fallback.
- Code files (html, txt, rs, c, py, pl, sh, js/ts, json/yaml/toml/ini, sql,
  …) open in ACE with a per-extension mode; unknown extensions fall back to
  ACE text mode. Markdown (md/markdown) opens in CodeMirror 5 with the
  markdown mode.
- Both load lazily from cdnjs (same no-bundler pattern as the existing
  Tailwind/HTMX/Alpine CDN tags); light/dark editor themes follow the
  document's `dark` class live.
- Save flow unchanged: `POST /files/edit` with the editor's current value;
  dirty tracking, Ctrl+S and the unsaved-changes guard keep working.

## Verification

- `cargo test --workspace`, `cargo clippy --workspace --all-targets`,
  `cargo fmt --check` after every task; live browser walk of `/files`
  (multi-select, sort, dates, upload) and `/files/edit` (ACE + CodeMirror,
  save round-trip) against a local scratch server before the final deploy.
- `scripts/check-docs.sh` with the docs sync.

## Delivery

- One commit per task (T1–T5), then docs sync, `chore(release): 0.1.0-32`,
  deploy to cloud1.lan (conffile md5-verified, `--force-confold`).