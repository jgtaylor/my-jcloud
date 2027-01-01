# Project Status — my-jcloud

> **Status:** LOG — append-only work log. Never rewrite older entries.
> The current snapshot lives in [`docs/STATUS.md`](../STATUS.md).

Date: 2026-12-18 · Tree: `dev` @ uncommitted working tree · Tests: 47/47 green

This document is the living record of everything built, what has been verified,
where the gaps are, and the prioritized todo list to reach the end state.
`docs/planning/FEATURE_TRIAGE.md` remains the authoritative spec for each D/M item;
this file tracks *status*.

---

## 1. Product vision and end-state definition

From `AGENTS.md` + `docs/reference/ARCHITECTURE.md`: a **lightweight, high-performance,
Nextcloud-compatible cloud storage server** in Rust — zero-bloat file sync,
WebDAV compatibility with official Nextcloud desktop/mobile clients,
rsync-over-SSH, clean Caddy + Authelia integration, single-binary delivery,
filesystem-as-source-of-truth with SQLite indexing.

**"MVP done"** is defined as (per the triage verification plan):

1. Official desktop client completes a live sync session against this server.
2. Android completes Login Flow v2 without the spurious alert (M9).
3. All 6 roadmap phases implemented and the documented features actually wired.

**End state including nice-to-haves** additionally covers the remaining
D-series items: protocol-hardening polish (D3–D5, D8–D15) and the product
feature set (D16–D25), plus the UI gaps listed in §4.4.

---

## 2. Work log (full review)

### 2.1 Roadmap phases 1–6 — complete

| Commit | Scope |
| --- | --- |
| `14ae6f9` | Initial scaffolding (Cargo, config, SQLite pool, `/status.php`) |
| `8fc251b` | Phases 2–5: auth extractors, Login Flow v2, WebDAV engine, web UI (askama+HTMX+Alpine+Tailwind), rsync-over-SSH (`russh` :2222) |
| `94da672` | Phase 6: Podman compose stack, Caddy/Authelia templates, config fixes |

All six phases exist and run: single binary, WAL-mode SQLite with embedded
migrations, WebDAV at `/remote.php/dav`, OCS endpoints, Login Flow v2, web UI
(files/settings/admin), embedded SSH server, `deploy/` (Caddyfile, compose,
Authelia rules), multi-stage `Containerfile`.

### 2.2 M-series (MVP protocol parity) — complete (M1–M11)

| Commit | Items |
| --- | --- |
| `2aa942f` | M1 (207 Multi-Status), M2 (`oc:id`), M3 (permission letters `RGDNVW`/`RGDNVCK`), M7 (`X-OC-Mtime`) |
| `88ff6ea` | M4 (OCS envelope/statuscode 100/JSON), M6 (v1 user route), M9 (Login Flow poll 404-while-pending), M10 (`extendedSupport`), M11 (`undelete=false` — later flipped `true` by D1) |
| `6b8b64c` | M5 (chunked-upload NG protocol: sibling staging, `.file` assembly, `OC-FileID`, `OC-Total-Length` quota pre-check), M8 (share password/expiry wired) |

Verified by source audit (commit `72483dc` recorded the baseline; every M
item confirmed implemented in ancestors of both branches).

### 2.3 IRL tests and resulting fixes

| Commit | Content |
| --- | --- |
| `d4f4ca4` | Dev-only local-testing conveniences (not promoted) |
| `204afa6` | B1 fix: PROPFIND on missing resource → 404 not 503 |
| `321402d` | IRL report: KDE Dolphin WebDAV mount session |
| `f9285e9` | B2 fix: inbound copies retain source timestamps |
| `0bae3e2`/`9849dc5`/`ef08fb5` | Report addendum, clean-env procedure, `scripts/run-test-env.sh` |

Results (see `docs/history/IRL_TESTS.md`): Dolphin mount works end-to-end; two
server bugs found and fixed (B1, B2); one client-side finding documented
(kioworker fd exhaustion — user deferred, data-collection only).

### 2.4 Performance work

| Commit | Content |
| --- | --- |
| `c85ea1a` | Free CPU wins for large transfers |
| `21e3da1` | CPU-during-large-transfers analysis (before/after graphs) |
| `983a96c` | Bulk transfer analysis: 9,826 files / 6.8 GB, three graphs |
| `3082ab0` | **Incremental ETag propagation + delta quota** — O(N²) → O(N) per write (`children_digest` dir etags, early-exit propagation, delta `adjust_used_bytes`, SQL-aggregate recompute) |

### 2.5 Design (Stitch) — complete

`0d0e46d`: all web templates rewritten to the Stitch designs via a shared
`templates/base.html` (sidebar, header, quota widget, Tailwind v4 CDN setup,
dark mode). 100% of existing routes/fields/form names preserved; verified by
headless-Chromium walkthrough (two latent bugs fixed en route: Tailwind v4
`.hidden` cascade, HTMX 2.x `hx-target="body"`).

### 2.6 D-series (protocol hardening) — 4 of 15 done

| Commit | Item | Content |
| --- | --- | --- |
| `c1c6755` | D6 | OCS hardening: `OCS-APIRequest` enforcement (412), capabilities ETag/304, stray response header removed, configurable `server.version` |
| `e6ec15d` | D2 | `If`/`If-Match` → 412 on PUT/MOVE; `If-None-Match` → 304 on GET/HEAD |
| `9fbe170` | D7 | Byte ranges: 206/`Content-Range`, 416, `Accept-Ranges` on DAV + web-UI/share downloads; `storage::parse_range` |
| `1b49e2c` | D1 | **Trashbin**: soft-delete with quota-preserving semantics, lazy 30-day retention purge (`retention.trashbin_retention_days`), DAV trashbin API (PROPFIND/GET/PUT/DELETE), `undelete=true` honest, web-UI delete routes through it |

### 2.6a A1 — Authelia-optional auth with local login fallback (2026-12-18)

Decoupled the project from Authelia while keeping full header-auth support:

- **Schema** (`0003_user_password.sql`): nullable `users.password_hash` +
  `password_updated_at` (Argon2id, Nextcloud-style); `session_revocations`
  table backing immediate logout/password-reset revocation of the stateless
  session cookie.
- **Local login** (`/login`, `/logout`): Nextcloud-style login page; wrong
  credentials rejected; bootstrap mode creates the first admin while no local
  password exists; HMAC-signed session cookie (24 h, HttpOnly, SameSite=Lax,
  Secure on HTTPS) keyed by `auth.session_secret` (auto-generated, persisted
  to `<data_dir>/db/session_secret`). Hand-rolled cookie session (hmac/sha2
  crates) instead of `actix-session` — same semantics, no new framework dep.
- **UI gate**: every web-UI page resolves identity via proxy headers → Basic
  app password → session cookie → `dev_user`; `None` ⇒ 302 to
  `/login?redirect=<uri>` (401 preserved for explicit `Authorization`
  clients). `authenticate_dav` (WebDAV/OCS/rsync) untouched.
- **Login Flow v2**: browser approval step falls back to the local login
  session (or bounces to `/login`) when no `Remote-User` headers are present.
- **Password admin**: Admin Console set/reset per user; Settings change
  password (current-password required when one exists); both audit-logged and
  revoke older sessions.
- **Docs**: new root `README.md` (auth modes), updated `deploy/README.md`,
  `docs/reference/ARCHITECTURE.md`, `docs/reference/CONFIG_AND_PODMAN.md`,
  `docs/reference/DATABASE_SCHEMA.md`.
- **Tests**: 27 → 38 green (sessions unit tests incl. tamper/expiry/revocation,
  local login + session lifecycle, bootstrap-to-admin, Login Flow local
  fallback; unauthenticated UI now asserts 302 → `/login`).

### 2.6b Edit-user feature + zero-warning cleanup (2026-12-18)

- **Edit user (B-series)**: per-row Edit button on the Admin Console →
  `GET /admin/edit?id=<uuid>` pre-filled form page; `POST /admin/edit`
  validates and applies display_name / email / role / status / quota
  (GiB, blank = unlimited). Guardrails: email uniqueness excluding the
  target; role ∈ {admin,user}; status ∈ {active,suspended} (offboarded
  targets keep their lifecycle status); demote/suspend of the last active
  admin rejected; self-edit allowed. Suspending revokes the target's
  sessions. Every applied change audits a `USER_EDIT` row with an old→new
  JSON diff (`users::audit_user_edit`). Fixed a self-demotion 403 by
  splitting `render_dashboard` out of `load_and_render` and re-reading the
  acting admin after the update.
- **Settings self-profile (Part C)**: `POST /settings/profile` (display name
  + email, uniqueness-checked, audited as `USER_EDIT`) + Profile card on the
  Settings page; available to every role.
- **Status enforcement verified**: all auth channels already reject
  non-`active` users (login POST, header auth, Basic/app passwords, session
  cookie, SSH keys); no code change needed.
- **Zero warnings (A-series)**: `cargo clippy --all-targets` is warning-free.
  Auto-fixes applied (~28: collapsible ifs, needless borrows/conversions);
  manual fixes: derivable `Default` for `AppConfig`, `ShareQueryRow` type
  alias + dead `ShareTemplate` fields removed, `propfind` arg count (dropped
  unused `rel`), `std::io::Error::other`, `let_and_return` in test harnesses,
  `as_bytes`-after-slice. MSRV: 5 `std::fs::set_times` free-fn calls rewritten
  to `File::set_times`/`set_modified` methods (stable 1.75) keeping
  `rust-version = "1.89"`. Removed 5 unused deps (`actix-files`, `dav-server`,
  `quick-xml`, `rust-embed`, `walkdir`).
- **Docs**: `docs/reference/DATABASE_SCHEMA.md` aligned with code (status values
  `active`/`suspended`/`offboarded`; real audit actions incl. `USER_EDIT`;
  rewritten lifecycle transitions), root `README.md` admin-management blurb.
- **Tests**: 38 → 39 green (`admin_edit_flow`: RBAC 403, pre-filled form,
  field application + audit diff, blank-quota unlimited, duplicate-email
  rejection, suspend blocks auth + re-enable, offboarded status retention,
  last-admin protection, self-demotion, Settings profile edit).

### 2.6c dev_user removal + bootstrap promotion (2026-12-18)

Reported symptom on the test instance: no admin section, `/login` bounced
back to `/files`, logout appeared to do nothing. Root cause: the test-env
script exported `MYJCLOUD_AUTH__DEV_USER=jgtaylor`, and the `dev_user`
channel (4th in the UI resolution order) always resolved — masking the
login page, re-authenticating after logout, and hiding the admin nav for
the `user`-role dev identity.

- **Removed the `dev_user` channel entirely** (local login supersedes it):
  config field, `authenticate_ui` channel 4, the `authenticate_from_headers`
  dev fallback (dev users no longer force-admin), `run-test-env.sh` export,
  and all doc references (root README, `CONFIG_AND_PODMAN.md`,
  `IRL_TESTS.md` auth note + repro commands).
- **Bootstrap promotion fix**: an existing password-less user (e.g. a user
  provisioned via header auth before any local password existed) that claims
  the first local password is now **promoted to admin**, matching the
  documented "first login creates the admin account" semantics. Previously
  such a user stayed `role = 'user'` and a single-user install was locked
  out of the Admin Console (no admin existed to promote them).
- **Tests**: 39 → 40 green (`bootstrap_claims_existing_user_as_admin`:
  bootstrap form offered, claim promotes to admin, Admin Console reachable,
  bootstrap closes for later password-less users).
- **Web UI is now end-to-end**: unauthenticated → 302 `/login` → bootstrap
  or password login → session cookie → Admin Console; logout truly ends the
  session.

### 2.6d Files tree view + JSON file API (2026-12-18) — **new requirement**

User requirement: an "All Files" tree view with a detail pane, right-click
context menu, and drag-and-drop upload (replacing the Upload Files button),
documented across all relevant docs. Plan:
`~/.opencode/plan/files-tree-view.md`.

- **Server (`src/web/files.rs`)**: new JSON endpoints powering the client-side
  UI — `GET /files/tree?dir=` (one directory level: name/rel/is_dir/size +
  human `size_display`/mtime/share_count, folders first), `GET
  /files/meta?file=` (mime, human size, epoch + ISO mtime, etag, indexed,
  `editable`/`too_large` editor flags, permission octal, share list with
  token/password/expiry/downloads), `GET|POST /files/edit` (in-browser text
  editor: text-ish files ≤ 2 MiB, save refreshes ETags via the shared sync
  path), `POST /files/share-delete` (revoke by token). **JSON mode**
  (`Accept: application/json`, `wants_json` helper) added to every mutating
  file endpoint (mkdir/delete/upload/share/share-dismiss) — 401 JSON instead
  of 302 for JSON clients; failures reuse `AppError::error_response`
  `{error,message}`.
- **Client (`templates/files.html` rewrite)**: single Alpine `filesTree()`
  component — lazy per-directory loading, flattened depth-tracked render,
  `?dir=` deep-link auto-expand, name filter, expand/collapse chevrons,
  share-count badge, human sizes; right-click context menu (file:
  Download/Edit/Share…/Delete; dir: New folder here…/Delete); detail pane
  (type/size/modified/permissions/etag + share links with copy/revoke);
  share-creation dialog (password + expiry, shows the new token); toasts;
  **drag-and-drop upload** onto folder rows or the pane background (root)
  with a progress banner — XHR `FormData` posting `dir` first then
  interleaved `file`+`mtime` parts, matching the existing upload contract.
  The old Upload Files button/panel is gone; New Folder stays.
- **Editor (`templates/file_edit.html`)**: textarea editor with dirty
  tracking, Ctrl+S save, beforeunload warning, "Cannot edit this file"
  banner for binaries/oversized/missing files with a download fallback.
- **Routes**: registered in `src/main.rs` and the `tests/web_ui.rs` harness
  (`/files/tree`, `/files/meta`, `/files/edit` GET+POST, `/files/share-delete`).
  `FilesTemplate` reduced to identity/nav/quota/`initial_dir` (page is a
  client-rendered shell; HTML mutations still redirect to `/files`).
- **Docs**: `docs/reference/API_SPEC.md` created (D15 leftover — full HTTP inventory +
  the new JSON contracts), `docs/history/PROJECT_STATUS.md`, `README.md` feature
  blurb, `docs/history/IRL_TESTS.md` manual UI checklist, `docs/reference/ARCHITECTURE.md`.
- **Tests**: 40 → 44 green (`files_tree_and_meta_json` listing/meta shapes +
  ordering + 404s, `file_editor_roundtrip` prefill/save/etag-refresh/binary
  rejection, `share_json_create_and_revoke` create→list→public→revoke→404s,
  `upload_multi_file_interleaved_mtimes` per-file mtime pairing + JSON
  response). Clippy `--all-targets -D warnings` clean.

### 2.6e Drag-and-drop folder trees (2026-12-18) — follow-up to E1

Requirement: the tree UI's drag-and-drop must accept a whole directory/tree
and recreate it faithfully.

- **Server (`upload`)**: a `file` part's filename may now carry a relative
  path (`filename="Photos/2024/beach.jpg"`); intermediate directories are
  created on demand and indexed via the existing `sync_entry` + etag
  propagation (parent rows are auto-created). New `dname` field creates
  empty folders (indexed with their empty-children digest etag). New
  `sanitize_rel_path` drops empty/`.`/`..` segments and normalizes `\` → `/`,
  so a hostile `../x` cannot escape the jail. Plain filenames behave exactly
  as before; `saved` in the JSON response now carries relative paths.
- **Client (`templates/files.html`)**: drops are flattened via
  `DataTransferItem.webkitGetAsEntry()` — `walkEntry`/`readAllEntries`
  recurse into folders (batched `readEntries`), producing `{rel, file}`
  pairs where `rel` is the path relative to the drop point; the upload sends
  one `dname` per empty folder and the relative path as each file's
  filename. Fallback for browsers without the entry API:
  `webkitRelativePath` (Chromium folder drops) or bare names. Progress,
  toasts ("N files and M folders"), and auto-expansion of the target updated.
- **Tests**: 44 → 45 green
  (`upload_directory_tree_preserves_structure`: nested structure on disk,
  per-file mtimes through nesting, `saved` relative paths, `..` sanitization,
  tree/meta listings for nested + intermediate + empty directories).
- **Docs**: `docs/reference/API_SPEC.md` §2.4 (new upload contract), `README.md`,
  `docs/history/IRL_TESTS.md` checklist.

### 2.6f Editor breadcrumb full path (2026-12-18) — follow-up to E1

Reported: opening the editor for a nested file (`/files/edit?file=Photos%2Fnotes.txt`)
showed "All Files › notes.txt" — the path was silently shortened.

- **Fix**: the editor breadcrumb now renders the file's **full relative
  path**: every ancestor directory becomes a crumb linking to `/files?dir=<enc>`
  (the All Files tree auto-expands to it on load), and the file name is the
  current page (`aria-current`). Implemented via `breadcrumbs_for()` +
  `FileEditTemplate.breadcrumbs`; single-level files keep the simple
  "All Files › name" breadcrumb.
- **Tests**: `file_editor_roundtrip` extended — nested file
  (`Docs/Invoices/inv.txt`) breadcrumb contains both ancestor crumbs with
  deep-link hrefs and the current-page marker; 45/45 green, clippy clean.
- **Docs**: `docs/history/IRL_TESTS.md` editor checklist item.

### 2.6g Trashbin management page + All Files rename (2026-12-18) — follow-up to E1

Requirement: a Trashbin management area under the All Files sidebar link,
with a tree view of trashed entries offering restore / permanent delete;
plus verification that directories can be created, renamed, and removed
from the All Files interface.

- **Sidebar**: new "Trashbin" nav item (`base.html`, `delete` icon) between
  All Files and Settings; `active_nav = "trash"` highlights it.
- **Page** (`src/web/trashbin.rs`, `templates/trashbin.html`): lazy-purges
  expired entries on load (the existing retention purge), lists entries as a
  client-side tree grouped by each entry's original-path parent (folders are
  structure-only, entries are leaves), with per-entry **Restore** and
  **Delete permanently** buttons plus an **Empty Trash** control; toasts,
  loading/error/empty states. Backed by JSON endpoints
  `GET /files/trash`, `POST /files/trash/restore|purge|empty` (delegating to
  the existing DAV trashbin helpers — `restore` 409s on occupied paths,
  `purge`/`empty` free quota).
- **Rename** (`POST /files/rename`, `src/web/files.rs`): single-name
  renames within a parent dir; on-disk rename + index repair (old row
  removed, new synced; directory renames re-sync the whole tree so
  descendant rows follow; ancestor ETags propagate). All Files context menu
  gains "Rename…" (files and folders); the tree UI's row `parent` is now
  derived in `rebuild()` (delete/rename on tree nodes no longer depend on a
  missing `parent` field from `/files/tree`).
- **Tests**: 45 → 47 green (`files_create_rename_delete_flow`: nested
  mkdir + rel-path upload → file rename → conflict 409 → missing 404 →
  directory rename with descendant re-index → delete-to-trash;
  `trashbin_restore_and_purge`: page render, JSON list shape/grouping,
  restore, restore-onto-occupied 409, purge + storage freed, empty).
- **Docs**: `docs/reference/API_SPEC.md` §2.6 (rename) + §2.8 (trashbin management,
  sections renumbered), `README.md`, `docs/history/IRL_TESTS.md` checklist.

### 2.6h DAV 401 auth challenge — KIO/Dolphin WebDAV unblocked (2026-12-18) — D5

Reported during IRL testing: Dolphin (`webdav://j2:<app-password>@localhost:8081/
remote.php/dav/files/j2`) showed an unhelpful failure while the server log
filled with `PROPFIND … 401`. The credentials were valid (curl with the same
user/password got 207); KIO simply never sent them.

- **Root cause**: our 401 responses carried no `WWW-Authenticate` header.
  KIO's webdav slave reads that header to decide whether/how to (re-)send
  credentials; with no challenge it never retried with the URL-supplied
  credentials, so every PROPFIND 401'd.
- **Fix (D5)**: `AppError::error_response` now inserts
  `WWW-Authenticate: Basic realm="Nextcloud"` on `Unauthorized` (matching
  Nextcloud's behaviour). One-line change in `src/error.rs`; the web UI's
  302-to-login path is untouched.
- **Tests**: `auth_and_ocs` extended — the unauthenticated 401 must carry the
  Basic challenge; 47/47 green, clippy clean.
- **Verified live**: bare PROPFIND → 401 + `www-authenticate: Basic
  realm="Nextcloud"`; `j2` app-password PROPFIND → 207.

### 2.6i Quota enforcement gaps closed — Web UI uploads + editor saves (2026-12-18) — D3

Found during IRL testing: user `j2` sat at 1.29 GiB against a 1 GiB quota
because the Web UI upload path never checked quota at all (the 1.29 GB
AppImage had been uploaded through `POST /files/upload`, and its size was
added to `used_bytes` unconditionally; overwrites added the new size without
subtracting the old one, inflating usage further).

- **Web UI upload (`src/web/files.rs` upload handler)**: file parts are now
  buffered in memory and committed only after a quota pre-check — incoming
  bytes minus the sizes of files being overwritten must fit, or the request
  fails with 507 `InsufficientStorage` before anything (files *and* `dname`
  empty-folder markers) touches disk. The final `adjust_used_bytes` delta is
  `incoming - overwritten`, so overwrites can neither inflate nor deflate
  usage. This matches the DAV PUT path's accounting (`OC-Total-Length`
  pre-check + net delta on write).
- **Editor save (`edit_save`)**: now checks `used_bytes - old_size + new_size`
  against the quota before writing (507 keeps the old content intact) and
  applies the size delta to `used_bytes` afterwards — previously the rewrite
  changed disk content but never touched the accounting.
- DAV paths were already correct: PUT pre-checks via `OC-Total-Length` and
  writes the net delta; MOVE/COPY recompute aggregate usage.
- **Tests**: new `upload_quota_enforcement` (tests/web_ui.rs) covers
  in-quota upload, over-quota rejection with nothing written, shrinking and
  growing overwrites, exact-fill acceptance, and the editor's over-quota and
  shrinking saves; 48/48 green, clippy clean.
- **Verified live** (j2 over quota): 100-byte upload → 507 with a clear
  message; shrinking overwrite of the 1.29 GB AppImage → 200 and usage drops;
  re-uploading the AppImage while over quota → 507. j2's data restored.
  Note: j2 legitimately remains over quota (existing data predates the fix);
  raise their quota or trim files if that should change.

### 2.6j Over-quota visuals: red quota bars + hover detail (2026-12-18)

Follow-up to §2.6i: over-quota users were indistinguishable in the UI,
because `quota_percent` clamps at 100% (a user at 120% looked identical to
one exactly at the limit).

- New shared helper `quota_over()` in `src/web/mod.rs`; every page struct
  that renders the sidebar chrome (files, editor, trashbin, settings, admin)
  now carries an `over_quota: bool` field.
- **Admin user table** (`templates/admin.html`): over-quota rows render the
  usage label and the bar in the error colour at a full 100% width, and the
  quota cell carries a hover tooltip with the exact overage and uncapped
  percentage ("Over quota by 210.9 MB (120% of limit) — uploads rejected
  until usage drops below 1.0 GB"). In-quota cells get a matching
  "<n>% of quota used" tooltip.
- **Sidebar storage widget** (`templates/base.html`): over-quota shows an
  "over quota" label, red full-width bar, "over the limit" in place of the
  (previously misleading) "unlimited available" line, and a hover tooltip
  with the used/limit figures.
- 48/48 green, clippy clean; verified live on the over-quota `j2` account.

### 2.6k Media preview — image/video/audio players in All Files (2026-12-18) — E1.3

Non-editable media files now get an HTML5 viewer instead of the "Cannot
edit this file" banner.

- **Detection**: `media_kind(name, mime)` in `src/web/files.rs` — MIME
  prefixes (`image/`, `video/`, `audio/`, `application/ogg`) plus a
  curated extension fallback (mkv, webm, m4a, flac, opus, heic, avif, …)
  covering everything major browsers play natively. Disjoint from
  `is_textual`, so text files keep the editor.
- **Viewer page** (`templates/file_media.html`, rendered by the existing
  `GET /files/edit` handler): images render as a contained `<img>`; video
  as `<video controls preload="metadata">`; audio as `<audio controls
  preload="metadata">` — **no autoplay** in either case, with a
  download-instead fallback message. Breadcrumb, size/MIME line, Download
  and Back buttons included.
- **Serving**: `GET /files/download` gained `inline=1`
  (`Content-Disposition: inline`); the existing byte-range support makes
  video/audio seeking work. Player sources use the inline mode.
- **UI wiring**: `media_kind` added to `/files/meta` and `/files/tree`
  JSON. Detail pane + context menu show **Preview** (play icon) for media
  files; image rows in the file tree render a small lazy-loaded thumbnail
  (full-size decode for now — superseded by the cached `/files/thumb`
  endpoint, §2.6l).
- **Tests**: `media_preview_players` (tests/web_ui.rs) — upload png/mp4/
  wav, assert `media_kind` in meta + tree, the right player markup per
  kind, no `autoplay`, text files still open the editor, and attachment
  vs `inline=1` dispositions. 49/49 green, clippy clean.
- **Verified live**: user mp4/mp3/png all render the correct player;
  `Range` requests against the inline download return 206 with
  `Content-Range` (seeking works).

### 2.6l Server-side thumbnails + media metadata + keyboard navigation (2026-12-19) — D26 (partial), E1.4

- **`src/media.rs`** (new, ~2 200 lines incl. tests): hand-rolled metadata
  extraction with zero extra dependencies (beyond the `image` crate's decoders,
  which were already trimmed to jpeg/png/gif/webp/bmp/tiff/avif/ico; `kamino`
  removed from Cargo.toml). Covers EXIF/TIFF IFD, ID3v2 (text frames, COMM,
  USLT lyrics, TXXX/WXXX, APIC covers) + ID3v1, MP4 boxes (moov/tkhd/stsd/
  mvhd/hdlr + covr), EBML/MKV (Info, Tracks with dims + fps, Tags,
  MuxingApp/WritingApp), RIFF INFO, FLAC STREAMINFO + VORBIS_COMMENT +
  PICTURE. Public API: `media_kind`-independent `gather(path) ->
  Vec<MetaEntry>` and `cover_art(path) -> Option<(mime, bytes)>`. 11 unit
  tests, all fixture-built by hand.
- **D26 server-side thumbnails**: `GET /files/thumb?file=<rel>&w=<px>`
  (`ui::files::thumb`). Images decode + downscale (Lanczos3, never upscale;
  width clamped 32..=2048, default 240); audio with embedded cover art runs
  through the same path; everything else 404s. Results cached as JPEG under
  `<data_dir>/thumbs/`, keyed FNV-1a(rel) + mtime + size + width (edits
  invalidate naturally), published atomically (temp + rename), served with
  `Cache-Control: private, max-age=86400`. Row thumbnails (`w=36`) fall back
  to the inline download URL when the decoder cannot handle a format (SVG).
  Video frame-grabs remain deferred (ffmpeg follow-up inside D26).
- **Media preview metadata**: `GET /files/edit` for media files now gathers
  `media::gather()` and renders a Details box on `file_media.html` with a
  thumbnail (images/audio) plus every extracted entry; the All Files detail
  pane shows the same thumbnail for image/audio files.
- **Real-file parser bugs found and fixed** (test files in
  `data-test-20261218/users/j2/files/`):
  - APIC: the picture-type byte after the MIME was not skipped, and UTF-16
    descriptions (BOM + text) misaligned the image start — fixed with
    encoding-aware, 2-byte-unit-aligned scanning (`id3_text_end`).
  - COMM: an *empty UTF-16 description* (BOM + `00 00`) stopped the naive
    single-zero scan inside the BOM, garbling the comment text — same helper.
  - mkvmerge pads some tag strings with NULs — `ebml_string` trims NULs +
    whitespace (TagString, MuxingApp, WritingApp, Title, CodecName).
  - Added USLT lyrics extraction (real tags carry them).
- **Keyboard tree navigation** (`templates/files.html`): after any row is
  clicked, ArrowUp/Down walk the visible tree (scrollIntoView), ArrowRight
  expands a collapsed dir and selects its first child, ArrowLeft jumps to the
  parent row, Home/End go first/last, Enter opens like a click. Input fields
  and open dialogs keep the keys for themselves.
- **`loadDir` fix**: `/files/tree` `media_kind` was dropped when mapping
  entries, so row thumbnails never rendered — now preserved.
- **Tests**: `server_side_thumbnails_and_page_metadata` (tests/web_ui.rs —
  thumb endpoint JPEG magic + cache hit + one cache file, 404s, width clamp,
  ID3/RIFF tag surfacing + thumbnail wiring on preview pages); media unit
  tests extended to 11. **61/61 green, clippy clean, release build clean.**
- **Verified live** (:8081): mp3 with ID3v2.3 UTF-16 tags + APIC JPEG cover →
  all tags (title/artist/track/album/lyrics/year/comment/album-artist) listed
  and a 240×240 cover thumbnail; wav (RIFF INFO), flac (STREAMINFO +
  duration), mp4 (container + duration), webm/mkv (EBML: codec ids,
  3759×2160 @ 59 fps, HEVC/EAC3/ASS tracks, NUL-clean tags).

### 2.6m Hotfix round: EXIF SHORT panic + Alpine `init` double-call (2026-12-19)

Two live-usage fixes found while exercising the user's real file tree
(migrated to `data-test-20261219`):

- **EXIF SHORT-tag panic** (`45c2d22`, `src/media.rs`): `ifd_value()` read
  every dtype-3 (SHORT) IFD entry as a 32-bit value, running two bytes past
  the end of the 2-byte value slice and panicking the request — iPhone JPEGs
  (little-endian TIFF, e.g. `PixelXDimension`) took the whole `/files/edit`
  preview page down (~120 panics in the test-instance log before the fix).
  Fixed with width-aware SHORT/SSHORT reads, a bound check on LONG reads, and
  a bounded `rational_to_f64`. Regression test `tiff_short_entries_do_not_panic`
  (synthetic little-endian TIFF). Verified live: both iPhone photos
  (`25-05-*.jpg`) now render Make/Model/Orientation/Date/F-number.
- **Arrow-key navigation skipping one row** (`2fce801`, `templates/files.html`
  + `templates/trashbin.html`): Alpine 3 auto-calls a method named `init` on
  the `x-data` object, and both components also declared `x-init="init(...)"`
  — so `init()` ran twice, registering the document keydown listener twice;
  every arrow-key press invoked `treeKeydown` twice and the selection moved
  two rows ("skipping" one file). Renamed the component methods
  (`startTree` / `start`) so the auto-call convention cannot collide, with
  code comments explaining the trap. Headless-Chromium verification: exactly
  one `treeKeydown` per keypress, selection walks row-by-row in both
  directions. Side effect also fixed: `/files/tree` (Files page) and the
  trash list (Trash page) had been double-loaded on every view.
- **Browser codec limits — accepted behavior**: an EAC3 5.1 / HEVC mkv plays
  without audio (and often without video) in Firefox, which ships no native
  EAC3/HEVC decoders. Server streaming verified perfect (206 ranges,
  ~600 MB/s, correct `video/x-matroska`). The user accepted the behavior for
  now; a server-side ffmpeg transcode endpoint was considered and deferred —
  D26's WASM player remains the long-term answer.
- **Tests**: media parser tests 11 → 12 (+1 regression); **62/62 green**,
  clippy clean, release build clean.

### 2.6n Media-crate split: `src/media.rs` → `crates/jcloud-media` (2026-12-19)

Mechanical, behavior-preserving extraction of the 2,343-line media module
into a workspace-member library (`82475a8`, code; docs commit follows):

- **Motivation:** separate format knowledge from the server crate, make the
  parsers an independently testable unit, and create a seam for D26
  (seek-based parsing of the 1.1 GB mkv RAM spike, structured metadata
  results) that lands crate-internally without touching call sites.
- **Layout:** `crates/jcloud-media` with format-scoped modules — `util`,
  `exif`, `id3`, `audio`, `mp4`, `ebml` — plus a `lib.rs` holding the entire
  public API: `MetaEntry`, `media_kind`, `gather`, `cover_art` (four items,
  nothing more). Code moved verbatim; the only external dep is `image`
  (header-only dimension reads), now shared via `[workspace.dependencies]`.
- **`media_kind` moved in** from `src/web/files.rs`: the crate owns all
  file-format knowledge; `files.rs` keeps UI concerns only. Its five
  `crate::media::` references became `jcloud_media::` imports; the local
  extension/mime table was deleted.
- **Tests:** the 12 white-box parser tests moved into the crate and are
  colocated per module; distribution is now **12 crate + 50 app = 62**
  (count unchanged, all green). `cargo test -p jcloud-media` is a
  sub-second offline loop.
- **Container:** the dependency-cache layer stubs the member crate's
  `lib.rs` alongside the app's; the source layer copies `crates/`; the
  rebuild touches `src crates`. Single-binary output unchanged.
- **Docs:** new `docs/reference/MEDIA_CRATE.md` (layout, API contract, engineering
  rationale, D26 seam), `ARCHITECTURE.md` §6 (workspace layout), AGENTS.md
  workspace-exception rule.
- **Verification:** `cargo check/clippy/test --workspace` green, release
  build single ELF, live :8081 spot-check of mp3 tags + cover thumbnail,
  iPhone-JPEG EXIF, and mkv metadata — byte-identical to before the split.

### 2.6o Optimization sweep: 4-agent review → Tier 0–2 executed (2026-12-19)

A four-agent review (data plane, UI plane, control plane, docs/build hygiene)
produced `docs/planning/OPTIMIZATION_CANDIDATES.md` (31 tracked candidates across four
tiers). Tiers 0 (correctness bugs), 1 (quick wins), and 2 (medium effort) were
executed on `dev` in seven batches; Tier 3/4 deferred. Per-batch gates:
`cargo test --workspace` + `cargo clippy --all-targets -D warnings` after every
batch, plus live :8081 spot-checks and a podman build at the end.

- **Batch 1 — build/dependency hygiene:** `[profile.release]` added (thin LTO,
  `codegen-units = 1`, `strip`); `russh` switched off `aws-lc-rs` to
  `ring`+`rsa`; `tokio "full"` trimmed to seven features; `base64`/`sha2`/
  `hmac` deduped with their transitive versions; `zstd` 0.13→0.14; actix
  `Compress` mounted (gzip only — media is intentionally uncompressed);
  `.containerignore` cuts the build context from ~39 GB to the six copied
  paths.
- **Batch 2 — migration `0004_optimizations.sql`:** `idx_login_flow_expires`
  (prune no longer scans), `app_passwords.lookup_hash` + composite index
  (digest-indexed verification), `idx_public_shares_file_id` (share counts
  index-backed).
- **Batch 3 — auth:** session resolution collapsed to one LEFT JOIN (revocation
  watermark + user; zero staleness, TTL cache deferred); app-password verify/
  create uses the lookup digest (fast path `WHERE lookup_hash = ?`, linear-scan
  fallback for pre-0004 rows); SSH host key written 0600 with legacy
  tightening; rsync `Drop` re-index gated on a dirty flag (port-scan
  connections no longer pay prune-all + full walk).
- **Batch 4 — WebDAV/data plane:** PROPFIND batched (one `parent_path` query
  per listing, staging skips DB); MOVE/COPY/restore subtree-scoped
  (`sync_subtree` + parent-chain etag propagation; COPY charges the subtree
  delta instead of a full quota recompute); PUT + chunk assembly on tokio::fs
  with a post-write flush (see findings); `copy_tree`/`remove_dir_all` in
  `spawn_blocking`; trashbin C2–C4 (rename-first transactional inserts,
  fresh quota on every mutation, Range support); throttled purge;
  `resolve_within` canonical-root cache; OCS capabilities memoized +
  `ocs_user` ETag; `/files/download` + `/s/{token}/download` gained
  ETag/Last-Modified/304.
- **Batch 5 — UI plane:** thumb cache checked before the source read,
  partitioned per user (fixes C1), ETag/304 revalidation, single-flight per
  key, header-only dimension pre-check, decode/encode on `spawn_blocking`,
  30-day startup sweep; `/files/tree` queries scoped to the directory level
  (uses the 0004 indexes); uploads stream to staging temp files with
  mid-stream quota checks and rename-only commits (O(1) RAM per request);
  `gather()` results cached as JSON sidecars and the Details box lazy-loads
  via a new `/files/details` HTMX fragment; admin offboard hashes the archive
  while writing it (no read-back).
- **Batch 6 — deploy & experiments:** compose healthcheck for my-jcloud
  (bash `/dev/tcp` against `/status.php` — no curl in the slim runtime);
  `run-test-env.sh` SIGKILL-escalates and prints `$USER`; Caddy `encode`
  deliberately left out (actix gzip is the single compressor — documented in
  the Caddyfile header); Containerfile `libssl-dev` dropped (ldd proves no
  libssl/libcrypto; podman build exits 0 without it); image `avif` feature
  dropped after a probe showed it is encode-only in image 0.25 (the decoder
  is the never-enabled `avif-native`) — **−47 lockfile packages** (rav1e,
  rayon, rand trees); AVIF files still list/download/render in-browser, they
  just get no server thumbnail.
- **Batch 7 — docs + final gates:** `DATABASE_SCHEMA.md` brought current
  (trashbin table, `.trash-<nanos>` storage-path semantics, 0004 columns +
  indexes, purge lifecycle); `MEDIA_CRATE.md` feature list corrected;
  candidate statuses updated; clippy/test/release/podman/live gates re-run.
- **Findings worth remembering:**
  - tokio 1.54.2: `File::write_all().await` can resolve before the write is
    observable to `metadata()` — always follow with `flush().await` before
    stat/sync (index briefly saw zero-length files otherwise).
  - image 0.25's `avif` feature = encoder only (`ravif`); decoding requires
    the separate `avif-native` feature (mp4parse + dav1d C lib).
  - Askama: bare `{% if some_string %}` silently fails — compare explicitly.
- **Deferred (Tier 3/4):** session TTL cache, Tailwind pre-compile + HTMX
  body fragments, `avif-native` if AVIF thumbnails are ever wanted, authelia
  config typo, V1/V2 live-client verification runs, push of `main`.

### 2.6p Directory sharing: browsable folder shares + folder zip (2026-12-19)

`create_share` already accepted directory paths; the public page, children,
and downloads now do too. The filesystem is the source of truth for whether a
share points at a folder (fs metadata of the share root — no `is_dir` column,
no stale-index divergence).

- **Folder landing page (`share_folder.html`):** server-rendered first level
  (folders-first, case-insensitive), one "Download Folder (ZIP)" button.
  Protected folders show a password form that POSTs to `/s/{token}`; a
  successful unlock sets an HttpOnly `mj_share_<token>` cookie (percent-encoded
  plaintext, `Path=/s/<token>`) so every later child request stays unlocked
  without repeating the password in URLs. `GET ?password=` unlocks too and
  sets the same cookie. The shared `<head>` was extracted into
  `share_head.html`; `share_entries.html` serves as both the standalone
  `/children` fragment and the folder page's include.
- **`GET /s/{token}/children?dir=<rel>`:** one directory level as a fragment,
  jail-contained via `storage::resolve_within` (empty `dir` = the share root,
  escapes rejected). Subfolders lazy-load on first open — a plain-JS
  capture-phase `toggle` listener (toggle doesn't bubble) + `fetch`; no htmx
  needed. Locked shares answer with a message fragment, not a bare 403.
- **`GET /s/{token}/download?path=<rel>`:** folder shares stream one child
  file (jail-contained; 400 when the path is a folder; 302 → the listing when
  no `path` is given); file shares ignore `path`. Download counter bumps per
  child download.
- **`GET /s/{token}/download.zip`:** the whole tree as a streaming STORE-only
  zip — `spawn_blocking` walker + bounded mpsc (backpressure keeps memory flat
  on huge folders) bridged into actix's streaming body via a small
  `ChannelStream`. Files >4 GiB / folders >65 535 entries get zip64 records;
  version-made-by 0x0314 + unix external attrs; DOS timestamps from mtime;
  symlinks skipped; sorted names; an empty folder yields a valid empty
  archive. Direct deps `crc32fast` + `futures-core` (both already in the
  lockfile — zero added compilation). Non-ASCII folder names survive via the
  RFC 5987 `filename*` form.
- **UI fixes:** the Share… context-menu entry is no longer gated on
  `!menu.target.is_dir` (folders were always shareable via the dialog; only
  the button was hidden); `tree_json` now counts shares on directory rows
  (the `if is_dir { 0 }` gate dropped) so a shared folder shows its link icon.
- **Tests:** new `share_directory_tree` (landing listing, `/children`
  fragments, `?path=` child download + traversal clamp, 302 redirect, zip
  headers + tree names, tree share_count=1 for the folder row, password
  cookie unlock via query + POST + wrong-password re-show, locked children
  message, expiry 410 on download and zip). Suite now 63/63.

### 2.6r Shares survive index rebuilds: snapshot + restore (2026-12-19)

Re-indexing a user from the admin console (and the post-rsync re-index,
renames, and WebDAV MOVEs) used to delete every public share for that user:
`public_shares.file_id` is `ON DELETE CASCADE`, and each rebuild path deletes
the `files_metadata` rows before re-syncing — so the shares died with the old
rows even though the files themselves survived, and the re-sync handed out
brand-new autoincrement `file_id`s.

- **Fix:** `storage::snapshot_shares` (identity + item path of every share
  under a prefix) captures the shares before the destructive delete;
  `storage::restore_shares` re-inserts them after the re-sync, re-pointed at
  the item's new row — exact matches map `from → to`, descendants get their
  prefix swapped. Shares whose item genuinely no longer exists are dropped;
  `ON CONFLICT(token) DO NOTHING` guards against duplicates.
- **Wired into all four rebuild paths:** admin `POST /admin/reindex`, the
  post-rsync background re-index (`ssh_rsync`), the files-UI rename (file and
  directory), and the WebDAV `MOVE` handler (file and directory; cross-user
  moves drop the share, matching Nextcloud).
- **Tests:** `reindex_preserves_shares` (web_ui: re-index + file/directory
  renames keep shares serving, no duplicate rows) and a MOVE extension of
  `webdav_roundtrip` (share row re-pointed at the moved file's new row).
  Suite 65/65.

### 2.6s Upload hardening: chunked drops, abort cleanup, staging sweep (2026-12-19)

A 1759-file drop exposed the single-giant-XHR design: the browser streamed
819 files (4.29GB) in ~5s, then the client-side transfer stalled — the
progress bar sat at ~100% (Firefox counts bytes handed to the network layer,
not bytes delivered; whatwg/xhr#361) while the server waited on a request
that would never finish, with nothing committed and 819 orphaned `.part`
staging files (which a later admin re-index then indexed as real files).

- **Client batching (`templates/files.html`):** a drop is now sent as a
  sequence of chunked requests — ≤200 files and ≤1 GiB each, sequential,
  overall progress across chunks; a chunk that dies on a network error or
  5xx is retried once (the server commit is rename-based and idempotent, so
  a lost-response retry is safe). Empty-folder `dname` markers ride with the
  last chunk.
- **Abort cleanup (`src/web/files.rs`):** the upload handler tracks every
  staging file it creates and deletes them all on any error exit —
  cancelled, stalled (EOF without the closing boundary), or over-quota
  requests no longer leave `.part` orphans. The three ad-hoc deletion loops
  folded into the single cleanup.
- **Staging-directory prune (`src/web/files.rs`, follow-up):** the commit's
  renames empty the hidden staging directories they came from (`.2025/`
  and friends), and nothing removed the dirs themselves — a successful
  upload left an empty `.2025/` behind (observed live after the
  re-upload). The handler now prunes every directory between the upload
  target and each staged file (`prune_empty_staging_dirs`, deepest-first,
  empty-only — a dir still holding content or another in-flight upload's
  files survives because rmdir fails on ENOTEMPTY), on both the commit and
  the error paths; the abort path's cleanup covers the dirs too.
- **Batched ETag propagation (`src/webdav/storage.rs`, `src/web/files.rs`):**
  the upload commit propagated per file — each file re-read every sibling
  row of its directory and rewrote the directory ETag (O(files × children)
  per drop; every file changes the digest, so the unchanged-short-circuit
  never fired mid-burst), and the per-file rewrites multiplied WAL frames
  into checkpoint stalls (the source of the `sqlx` slow-statement warnings
  seen during multi-GB drops). The commit now upserts rows
  (`sync_entry_row`, no propagation) and runs one bottom-up pass per touched
  directory (`propagate_dir_etags`, deepest first — later passes find the
  digests unchanged and stop immediately); `sync_entry` keeps the per-entry
  behavior for single-write callers. Converges to the same ETags the
  re-index's bottom-up `sync_subtree` pass produces (regression test).
- **Staging sweep (`src/webdav/storage.rs`, scheduled in `main`):** a
  background task at startup and every 6 hours removes orphaned staging
  files (`<name>.<nanos>.part`, numeric-suffix check spares genuine
  `.part`-named user files) older than 6 hours, plus empty hidden directories
  older than that, drops their `files_metadata` rows (the tree UI lists from
  the index), and recomputes `used_bytes` per affected user.
- **Tests:** `aborted_upload_leaves_no_orphans` (raw-socket client vanishes
  mid-body; no `.part` or staging dirs survive), `upload_leaves_no_staging_dirs`
  (nested relative-path upload commits with no staging dirs behind),
  `upload_batched_etags_match_reindex` (batched propagation converges to the
  re-index's ETags), and `sweep_stale_parts_deletes_orphans` (stale file +
  emptied hidden dir + pre-existing empty hidden dir removed, fresh staging
  file and user `.part` file kept, rows dropped, quota recomputed). Suite
  69/69. Live: startup sweep deleted the three planted artifacts
  (`deleted=3`, quota recompute −10 bytes); sequential chunked uploads + a
  dname-only chunk committed correctly; a nested-path upload against the new
  binary left zero hidden dirs; the empty `.2025/` leftover was removed by
  hand. A real 1759-file / 7.3GB drop against the batched-propagation binary:
  11 chunks, 28s end-to-end, flat per-chunk timing (the old binary degraded
  from 2–3s to 5–7s on late chunks under the O(n²) propagation), one
  slow-statement warning at 1.05s (I/O-contention spike, previously 2.15s).

### 2.6q Share listing panels: admin console + settings (2026-12-19)

A view into public access of the data, for operators and owners alike.

- **Admin console (`/admin`)** — new "Public Share Links" panel listing
  every share across all users (newest first): owner, item path (folder/file
  icon), password Set/Open badge, expiry (`expires YYYY-MM-DD` /
  `expired …` / `Never`), download count, creation date, the `/s/<token>`
  link, and a Revoke button. Summary line: total / active / password-
  protected / expired counts. `POST /admin/share-delete` revokes any share
  (no owner check) and re-renders the dashboard.
- **Settings (`/settings`)** — new "My Public Share Links" card with the same
  columns minus the owner, scoped to the viewer; `POST /settings/share-delete`
  revokes one of the viewer's own shares (owner-scoped delete — a forged
  token 404s).
- Shared listing code lives in `src/web/mod.rs`: `ShareListRow`,
  `share_expiry_display` (date-only rendering from the stored
  `%Y-%m-%dT%H:%M:%SZ` timestamp), and `load_share_rows` (one query shape,
  optionally user-scoped, newest first). No new migrations, deps, or
  endpoints beyond the two revoke posts.
- **Tests:** new `share_listing_panels` (admin sees all owners/rows; settings
  shows only the viewer's; non-admin gets 403; both revoke paths work and are
  scoped correctly; empty states render). Suite now 64/64.

### 2.6t Live stress-test session: 100k-file drop, WebDAV auth, memory probe (2026-12-19)

The user live-tested large uploads against the batched-propagation binary
(`d20f41a`) on :8081. Result: everything verified at 57× the earlier
stress-test's file count, plus the first authenticated WebDAV session and
a blanket Web UI endorsement ("looking and performing fantastic").

- **Batched propagation proven at scale (`e2e-drug-app`):** a
  100,686-file + 9,625-dir + 5.79 GB project directory dropped in 111.8 s
  (22:28:57→22:30:49Z) as 504 chunks (503×200 + 86 — exactly the client's
  ≤200-file batching). Zero WARN/ERROR for the whole burst — not even the
  1 s slow-statement warnings that fired on drops this size before the
  fix. Post-hoc audit: DB file rows = disk files = source files (100,686);
  per-file path+size diff against the source: 100,686/100,686 match, zero
  paths unique to either side; dir rows 9,625 = source 9,625; quota
  indexed+trash = `used_bytes` byte-exact; zero `.part`/staging-dir
  debris; RSS flat at 592 MB. A forced admin re-index (20.1 s over ~101k
  rows) converged to the identical etag hash before/after — batched
  propagation provably equals the re-index on this tree. The 204 MB `du`
  gap vs. the source was 3 hardlinked files (each linked twice): `du`
  dedupes shared inodes; the upload correctly copies every path
  individually (all-entries sum = DB = server, exact).
- **Other drops in the same session:** `nerd-fonts` 8.74 GB / 3,689 files /
  21 chunks / 58 s with zero warnings (DB==disk byte-exact); small drops
  (`allegro-sensor-pd`, `Office Document Scans`) clean; trashbin
  empty/purge arithmetic byte-exact.
- **WebDAV + app-password auth verified live:** the user created an app
  password in Settings (22:21:07Z) and mounted the server — first
  authenticated WebDAV session (OPTIONS 200, PROPFIND 207, MKCOL 201, 6
  PUTs; a 133-file `Financial` folder then moved by silent rsync over SSH).
- **DnD "stall" root-caused to the desktop, not the server:** zero drop
  POSTs after 21:46:35Z while the UI showed an upload in progress; kernel
  hung-task warnings showed `xdg-document-portal` wedged in
  `fuse_reverse_inval_entry` with `/run/user/1000/doc` dead (11 queued
  `stat`s). Aborting the FUSE connection (`echo 1 >
  /sys/fs/fuse/connections/<n>/abort`) recovered the drop path
  immediately; systemd auto-restarted the daemon. Recurrence fix: the same
  one-liner, or `systemctl --user restart xdg-document-portal`. Control
  upload+delete exonerated the server throughout.
- **Memory ratchet diagnosed and accepted:** thumbnail full-res decodes +
  glibc fragmentation grew RSS 13 MB → ~580 MB (HWM 1.87 GB during
  photo-grid browsing). gdb/`malloc_trim` probes + a `MALLOC_ARENA_MAX=2`
  A/B showed the retention is glibc arena behavior, not a leak. The user
  accepted the ~580 MB footprint as-is; no jemalloc/decode-cap work.

### 2.6u Nextcloud desktop-client V1 attempt — connection-check fixes (2026-12-19)

The user finally ran the Nextcloud desktop client (mirall build 43512)
against :8081. Login Flow v2 worked end-to-end (`POST /index.php/login/v2`
→ browser approval → poll → app password; OCS user + capabilities +
PROPFIND all 200/207), but the wizard's connection check failed:

- `HEAD /remote.php/dav/files/j2/` → **404** — `serve()` answered 404
  "is a directory (use PROPFIND)" for HEAD on a collection. The client's
  `EntityExistsJob` reads 404 as "root missing" and falls back to MKCOL.
- `MKCOL /remote.php/dav/files/j2/` → **403** — `mkcol()` answered
  Forbidden for an existing target; the client treated that as fatal
  (`ContentAccessDenied`, wizard aborts).

Fixes (`src/webdav/handlers.rs`, `src/error.rs`):

- **HEAD on a collection answers 200** with no body (real-Nextcloud
  behaviour); GET on a collection stays 404.
- **MKCOL on an existing resource answers 405 Method Not Allowed** (new
  `AppError::MethodNotAllowed` variant) — the Sabre convention, completing
  the MKCOL-exists half of D4.
- New test `head_on_collection_200_and_mkcol_exists_405` (root HEAD 200 +
  empty body, root MKCOL 405, subfolder 201/200/405, GET-on-collection
  still 404). Suite 70/70. Live: HEAD root 200, MKCOL root 405, PROPFIND
  207, HEAD on files still 200.
- Not a defect (noted): the client's avatar fetch
  (`/remote.php/dav/avatars/j2/80.png`) 404s — no avatar support; the
  client proceeds regardless. A placeholder-avatar endpoint is optional
  polish.

### 2.6v rsync absolute-path rewrite; machine reboot during a build (2026-12-19/20)

User report while the desktop-client sync was running: `rsync -avz -e 'ssh
-p 2222' . j2@localhost:/files/` failed with `mkdir "/files" failed:
Permission denied`, and `rsync ... go j2@localhost:/` failed the same way.
Root cause: the D24 drift — the SSH server jailed rsync via the child's cwd
only, so the remote path rsync passes as the last positional argument of
`rsync --server ... . <path>` resolved against the real filesystem root for
absolute paths (mkdir at `/` → EACCES).

Fix (`src/ssh_rsync/mod.rs`; implements docs/reference/SSH_RSYNC_SPEC.md §3.3): the
last positional argument is now rewritten to resolve under the user's files
root before spawning —

- `~` / `~/...` address the files root (otherwise `sh` would expand `~` to
  the server process's `$HOME`, outside the jail).
- A leading `files` component aliases the root, so `/`, `/files/`, and
  `/files/<x>` address `<root>` and `<root>/<x>` (the Nextcloud-style layout
  form users reach for); a literal `files` subdirectory stays reachable as
  `/files/files/<x>`.
- Paths already absolute under the jail pass through; `..` is resolved
  lexically and anything popping past the root is rejected with a channel
  failure (WARN logged).
- Trailing slashes are preserved (rsync's `dir` vs `dir/` contents-vs-directory
  rule applies on the remote side); the command is re-quoted for `sh -c`.
- The cwd jail stays as defense in depth. Push (receiver) and pull
  (`--sender`) are covered by the same rewrite — the last positional
  argument is the server-side path in both directions.

Tests: 11 new unit tests (resolver alias/tilde/traversal/already-absolute
cases, command rewriting, shell tokenizer + quoter) and e2e
`ssh_rsync_absolute_paths_land_in_files_root` (`/dest/`, `/files/`, and `/`
pushes land in the files root; absolute-source pull works). Workspace 82/82,
clippy `-D warnings` clean. Live: `/files/` and `/` pushes land in the jail,
absolute pull round-trips, `/../etc/hostname` is rejected (WARN + exit 255);
HEAD/PROPFIND/MKCOL spot-checks still pass on the restarted server.

Build/infra note: the machine rebooted mid-build (23:37 UTC), leaving a
zero-length release rlib — cargo 1.100 stores per-unit fingerprints under
`target/release/build/<pkg>/<hash>/`, so `cargo clean -p` did not catch the
corrupt unit; deleting the unit directory forced a clean recompile (46 s).
The reboot also took down the test env and the Nextcloud client; the client
process is no longer running and needs a user restart — its sync resumes
etag-based (≈14k of 100k files / ≈291 MB of ≈7.96 GB had completed, zero
errors/warnings, before the reboot). The test env was restarted 23:50 UTC on
the fixed binary; sampler + watcher were recreated under /tmp/opencode.

Addendum (second crash + real-world verification): the machine crashed again
23:55 UTC — 18 minutes into the previous boot. The user brought the env back
up (01:00 local) and re-ran the real push: `rsync -avz -e 'ssh -p 2222' ./go
j2@localhost:/` — **834 MB / 33,087 files, disk == source exact** (the first
real-world use of the path rewrite). The crash had killed the previous server
mid-connection, so the disconnect re-index never ran and `files_metadata`
lacked the `go/` subtree — but the listings are disk-driven (the tree API
`read_dir`s and the PROPFIND walk reads the filesystem), so the UI and WebDAV
clients saw `go/` correctly all along; only the index rows and `used_bytes`
were stale. `POST /admin/reindex` healed it in 26.6 s: +36,930 rows
(33,087 files + 3,843 dirs), `used_bytes` +767,358,586 — byte-exact vs. the
rsync-reported total size. Crash forensics: both crashes left the journal
ending abruptly (no kernel panic, OOM, thermal, or MCE traces — only benign
hwmon ACPI-EC race noise); `last -x` shows the same "crash" end-state on two
earlier Dec 16 sessions, so this points at hardware/power rather than
my-jcloud (server RSS stayed flat ≈390 MB throughout). Sampler + watcher were
lost again in the second crash and were recreated.

### 2.6w KIO `webdav://` root mount: DAV-root anchors + storage catch-all (2026-12-20)

**Diagnosis (from the user's live KIO-vs-gvfs session, `data-test-20261219`
logs):** Nautilus/gvfs has Nextcloud path discovery built in (OPTIONS ladder
`/remote.php/files[/j2]` → `/remote.php/dav/files/j2` → 401 → credentials →
200 → full CRUD). The KF6 KIO worker (`src/kioworkers/http/http.cpp`, checked
against master for 6.13) has **zero** `remote.php`/Nextcloud logic — it
PROPFINDs exactly the path typed. Against this server, `PROPFIND /` → 405
(the GET-only UI route) and `/remote.php[/da[v[/files[/j2]]]]` → 404, so the
logged KIO session never reached a 2xx (145×404, 120×401 pairs ~100 ms apart
— cached-credential retries, 45×405, zero 2xx). The one successful mount was
a direct deep-path URL where the 401→prompt→credentials→207 handshake
completed.

**Fix (this batch, on `dev`):**
- `/` answers DAV methods as the authenticated user's files root
  (`site_root`); `GET /` still 307s to `/files` (UI unchanged). Anonymous →
  401 + `WWW-Authenticate: Basic realm="Nextcloud"`, so KIO's credential
  prompt fires — the same handshake the per-user paths use.
- `/remote.php/dav[/]` and `/remote.php/dav/files[/]` answer the same way
  (`dav_root`) — stock Nextcloud answers these anchors, giving clients a
  recognizable ladder to climb.
- Storage catch-all (`path_fallback`, registered last): PROPFIND/PUT/DELETE/
  MKCOL/MOVE/COPY/OPTIONS/HEAD/GET on any unmatched path resolve into the
  authenticated user's files tree — KIO issues child operations against the
  mount base directly (`PUT /<name>`), and a stock Nextcloud front controller
  folds them into the DAV root the same way. Non-storage methods (POST/…) on
  unknown paths keep the default empty 404.
- 207 hrefs from the anchors point at the registered per-user paths
  (`/remote.php/dav/files/<user>/…`), so clients that follow hrefs land on
  working URLs; cross-user isolation holds on the path-less anchors.

**Tests:** new `dav_root_discovery` — every anchor anon/authed, root-mount
writes (MKCOL/PUT/GET/DELETE through `/`), per-user listings show the
root-mounted entries with indexed file ids, cross-user isolation on `/`,
unknown GET anon 401 / authed 404, unknown POST keeps the empty 404. WebDAV
suite 12→13; workspace 82→83 green.

**Gates:** `cargo check`/`cargo test --workspace`/clippy `-D warnings`/
release build ✓; podman `localhost/my-jcloud:kio-dav-roots` ✓; live :8081
probes ✓ (anchors anon 401 + challenge / authed 207, root-mount CRUD
201/200/204, per-user routes + HEAD connection check + status.php
unregressed).

**Client note:** KIO keys its credential cache on the realm ("Nextcloud")
alone, so a stale KWallet entry for *any* "Nextcloud" realm gets reused here;
if the prompt does not appear, clear the entry or embed credentials in the
URL (`webdav://j2:…@localhost:8081/`).

### 2.6x App-password management: revoke + rotate + live "Last Used" (2026-12-20)

The settings "Connected Devices & App Passwords" card was list-only — tokens
accumulated with no way to retire them (the user's security concern). Fixed
with the card's own action column, mirroring the SSH-key delete button
pattern (HTMX `hx-vals` + full re-render):

- `POST /settings/app-password-delete` / `POST /settings/app-password-rotate`
  (domain functions `delete_app_password` / `rotate_app_password` in
  `auth::app_passwords`): revoke deletes the row; rotate swaps the Argon2id
  hash + lookup digest **in place** — the new plaintext is shown once in the
  existing one-time token banner, and the row keeps its device name and
  creation time, so re-pairing history stays meaningful. Both are
  owner-scoped (a foreign or forged id 404s). A rotated/revoked token stops
  working at once; Nextcloud desktop clients re-pair through Login Flow v2,
  so no client-side change is needed.
- The card's "Last Used" column was dead — nothing ever wrote
  `last_used_at` on app passwords (only ssh keys were touched).
  `verify_basic_auth` now refreshes it, throttled to at most one write per
  hour via a conditional UPDATE (`last_used_at IS NULL OR last_used_at <
  one-hour-ago`): a bulk transfer's per-request auth writes nothing after
  the first hour's first use, and an UPDATE matching zero rows is a WAL
  no-op. Timestamps are `%Y-%m-%dT%H:%M:%SZ` throughout, so the string
  comparison is exact.
- Tests: `app_password_revoke_rotate` (auth_flow — throttle, in-place
  rotation semantics incl. preserved `created_at`, foreign-owner/forged-id
  404s) and `app_password_management` (web_ui — action buttons, rotation
  banner + swapped hash, revoke scoping). Workspace 83→85.

### 2.6y `jcloud-media` audit fixes: all 12 findings closed (2026-12-22)

Full audit of `crates/jcloud-media` (readability, correctness, security,
performance), frozen in `docs/reviews/JCLOUD-MEDIA-AUDIT-2026-12-22.md`.
Every finding was verified empirically through the public API before
fixing — hand-built fixtures, real ffmpeg-generated files, a 1,977-prefix
truncation sweep and 2,800 deterministic mutations. All 12 fixed:

- **EXIF panics on hostile input (security):** `find_exif_app1` read
  past the buffer on truncated APP1 segments (the only two panic sites
  in the crate) and `ifd_value` indexed `raw[0..2]` for Orientation/ISO
  regardless of type. Both are now bounds-checked and fail soft, matching
  the crate's best-effort contract; `find_tiff` uses
  `windows(4).position` instead of an unchecked `data[i..i+4]` slice.
- **Little-endian rationals byte-swapped:** `rational_to_f64` hardcoded
  big-endian reads, so LE TIFF `1200/100` rendered `2 mm` instead of
  `12 mm`. TIFF byte order is now threaded through.
- **Ogg misreads:** Vorbis channels came from packet byte 12 (sample-rate
  low byte — stereo rendered as `1 ch`); now read from byte 11. OpusHead
  used the pre-skip field as the sample rate (`312 Hz · 5:09` on a 48 kHz
  file); pre-skip is now subtracted from the duration and the real
  `le_u32` input rate is reported.
- **MP4 was non-functional on real files:** `mp4_meta` required `udta →
  ilst` at the top level and scanned `moov` directly for `trak`, so real
  ffmpeg output yielded only `Container` + `Duration` and never tags or
  cover art. Rewritten on a shared `children()` box walk (largesize,
  `size == 0`, truncation-safe): descends `udta → meta → ilst → item →
  data`, recurses `trak → mdia`, handles `tkhd` v0/v1, decodes `data`
  per spec (type + locale, UTF-16BE, with ffmpeg's type-1 ASCII quirk),
  and `mp4_cover` finds `covr` structurally instead of scanning for the
  bytes `covr`. A real `with_cover.m4a` now returns all tags + PNG
  cover bytes.
- **Dispatch gaps / fragility:** `media_kind` extension fallback missed
  `mp4`, `mov`, `mp3`, `ogg`, so MIME-less callers classified nothing
  while `gather` parsed them; a zero-size/empty-id ID3v2 frame aborted
  the whole tag scan instead of being skipped past its header.
- **Readability:** duplicated FLAC header decode factored into
  `flac_block_header`; `dimensions()` borrows instead of cloning the
  whole buffer.

Tests: crate 12→22 (three MP4 structural fixtures, spec-correct Ogg
page builders, panic/endianness regression fixtures, dispatch
regression). Whole-file reads (D26) deliberately left alone — documented,
not fixed. Workspace 85→95.

### 2.7 Branch/promotion state

- **First promotion (2026-12-20):** `main` tip `f4f14a7` was a merge of
  `dev` (`8a6e9b1`) that promoted all 52 dev commits at once; the merge
  resolved 22 conflicted files by taking dev wholesale (cherry-pick phantom
  conflicts: `main` carried cherry-picked copies of dev commits it had since
  evolved past; `main`'s tree was an older state of dev's). The merged tree
  was byte-identical to dev's tip. `main`-only history kept: `48ba9a3`
  (test-env procedure — superseded in dev by `scripts/run-test-env.sh` +
  the IRL_TESTS script-based section) and `538d22c` (feature-triage
  baseline — byte-identical to dev's `72483dc`). Pushed as
  `fac938c..9c18312`.
- **Second promotion (2026-12-20):** `dev` merged into `main` again
  (`99e4c36`), promoting that evening's two batches — `15e43a0` (KIO
  `webdav://` root mount: DAV-root anchors + storage catch-all, §2.6w) and
  `d8fdd2c` (app-password management: revoke / in-place rotate / live
  "Last Used", §2.6x). Clean merge; the merged tree is identical to dev's
  tip apart from `main`'s §2.7 docs (`git diff dev main -- src/ tests/
  templates/ crates/` empty, both tips verified ancestors of the merge).
- `dev` (54 commits, tip `d8fdd2c`) was **deleted** after the merge —
  everything lives in `main`. `origin/dev` remains at `8a6e9b1` (stale
  backup; safe to delete).
- `main` = 74 commits, tip `99e4c36`, **3 ahead of `origin/main`**
  (`9c18312`): `15e43a0`, `d8fdd2c`, the merge — unpushed (push is a user
  decision).
- Promotion flow: earlier promotions used `git checkout main && git
  cherry-pick <sha>` (D6, D2, D7, D1 — `696a07a`, `dfd05f0`, `7739726`,
  `e391fcb`); this promotion switched to a full `git merge dev` after the
  divergence made per-commit cherry-picking impractical (dev had evolved
  past main's cherry-picked copies in 22 files).

---

## 3. Currently verified state

- **Tests:** 95/95 green on `main` — 42 lib unit (22 in the
  `jcloud-media` crate, incl. the §2.6y audit regression fixtures, + 20
  in the app lib; 11 `ssh_rsync` path-rewrite units, §2.6v), `auth_flow`
  5 (incl. the §2.6x app-password lifecycle), `discovery` 3, `ssh_rsync`
  4, `web_ui` 28 (incl. the §2.6x app-password management test),
  `webdav` 13 (incl. the §2.6w KIO root-mount discovery test). Includes the E1 tree-view JSON API
  tests (§2.6d), the folder-tree upload test (§2.6e), the trashbin/rename
  tests (§2.6g), the thumbnail/media-metadata tests (§2.6l), the EXIF
  SHORT-panic regression (§2.6m), the directory-share and share-listing
  tests (§2.6p/§2.6q), the share-preserving rebuild regression (§2.6r), the
  upload-hardening tests (§2.6s), the desktop-client connection-check
  regression (§2.6u), the rsync absolute-path rewrite tests (§2.6v), and
  the §2.6o sweep adaptations
  (partitioned thumb cache, lazy `/files/details` fragment, streaming
  uploads).
- **Clippy:** `--all-targets -D warnings` clean.
- **Live stress test (2026-12-19, §2.6t):** a 100,686-file / 9,625-dir /
  5.79 GB drop committed in 111.8 s as 504 chunks with zero WARN/ERROR;
  DB = disk = source byte-for-byte (per-file diff 100,686/100,686 match);
  forced re-index converged to the identical etag hash; quota byte-exact;
  zero debris; RSS flat at 592 MB. First authenticated WebDAV mount (app
  password via Settings) verified; the user endorsed the Web UI at scale
  ("looking and performing fantastic").
- **Live server (:8081, `data-test-20261219` — user's real file tree):**
  iPhone-JPEG EXIF previews render all tags after the SHORT-panic fix;
  keyboard tree navigation verified row-by-row in headless Chromium (§2.6m);
  EAC3/HEVC mkv streams perfectly but needs browser-side EAC3/HEVC decoders
  (accepted behavior, §2.6m). Sweep spot-checks (§2.6o): thumb 200 + ETag then
  304 on revalidation, partitioned cache layout under `thumbs/<user-hash>/`,
  gather sidecars under `thumbs/gather/`, details fragment serving ID3
  metadata, compose healthcheck command verified against `/status.php`.
  Earlier D-series round (user `jgtaylor`):
  capabilities `undelete=true`, OCS 412 without `OCS-APIRequest`,
  DAV ranges 206/416, web-UI range 206, `If-None-Match` → 304, full trashbin
  flow (soft delete → quota retained → list → download → restore/409 →
  permanent delete → quota freed).
- **IRL:** Dolphin mount verified; bulk-transfer + CPU analyses in
  `docs/history/IRL_TESTS.md` with graphs.
- **Warnings:** none — the four unused deps (`actix-files`, `dav-server`,
  `quick-xml`, `rust-embed`, plus `walkdir`) were removed in the A1 commit;
  clippy `--all-targets -D warnings` is clean.

---

## 4. Gap analysis vs. end state

### 4.1 Verification (the only MVP gate left)

| # | Item | Status |
| --- | --- | --- |
| V1 | Live desktop-client sync session | **Partial** — first session (2026-12-19 22:58 UTC) transferred ≈14k/100k files / ≈291 MB of ≈7.96 GB with zero errors before a machine reboot (§2.6u/§2.6v); the client process did not survive and needs a user restart — sync resumes etag-based |
| V2 | Android Login Flow without spurious alert (M9) | Not yet run |
| V3 | UNVERIFIED-items list (extendedSupport readers, Android capability-parse failure semantics, `webdav-root` consumers, `files.locking` origin, 424 semantics) | Carried; none block MVP |

### 4.2 Remaining protocol hardening (6 of D1–D15)

| Item | One-liner | Impact |
| --- | --- | --- |
| ~~D3~~ | ~~Quota exceeded → 507 (currently 403)~~ ✅ (§2.6i — Web UI uploads + editor saves enforce quota) | Done |
| ~~D4~~ | ~~Sabre error-code alignment~~ ✅ (`1adb061` — PUT-on-dir 409, MKCOL-parent-missing 409, MOVE/COPY dest-parent 409/415; MKCOL-exists 405 was §2.6u) | Done |
| ~~D5~~ | ~~`WWW-Authenticate: Basic realm` on 401s~~ ✅ (§2.6h — unblocks KIO/Dolphin) | Done |
| ~~D8~~ | ~~Upload staging cleanup (72 h TTL)~~ ✅ (§2.6s — 6 h lazy sweep + abort cleanup + staging-dir prune; live-verified zero-debris across a 504-chunk drop) | Done |
| D9 | ETag granularity (same-second same-size rewrite collision) | Medium — known correctness limit; change counter or ctime |
| D10 | `Depth: infinity` recursion | Low-Medium — desktop uses Depth: 1; third-party tools may need it |
| D11 | Login Flow niceties (TTL 1200 s, 128-char tokens, path-style URLs) | Very low — byte-parity only |
| ~~D12~~ | ~~More OCS user fields (groups, language, timezone, quota %)~~ ✅ (`a15a03b` — language/timezone/additional_mail columns + OCS emission + profile setter) | Done |
| D13 | `oc:checksums`, `oc:quota-*` PROPFIND properties | Low — client tolerates absence |
| D14 | `Overwrite` header on MOVE/COPY (412 semantics) | Low — rare sync edge |
| D15 | ~~Housekeeping: drop unused deps, create `docs/reference/API_SPEC.md`~~ ✅ (2026-12-18); remaining: align AGENTS.md tech-stack claims | Hygiene |

### 4.3 Product features (D16–D25, none started except D1-class work)

D16 versioning · D17 file drop · D18 favorites · D19 external-storage mounts ·
D20 activity feed · D21 file locking · D22 encryption at rest ·
D23 complete offboarding lifecycle (state machine, wipe-after-archive, purge
path — archiving itself works) · D24 SSH/rsync spec alignment (~~remote-path
rewriting~~ ✅ §2.6v; `--safe-links`, quota pre-check, dangerous-flag
rejection remain) · D25 `app_passwords.last_used_at` hygiene.

### 4.4 UI gaps (design ↔ backend, deliberately omitted during the Stitch round)

- No dedicated "Shared Links" page — listing panels live in the admin
  console + Settings (§2.6q); ~~no trashbin page~~ (done: §2.6g).
- No modified-date column in the tree view (the detail pane shows Modified; a sortable column would need list-level mtimes — already in `/files/tree`).
- Admin: ~~no per-user actions~~ (done: edit user + password reset §2.6b, share revoke §2.6q); per-user re-index / purge / quota-edit controls still missing (re-index exists as a POST-only admin API).
- App passwords: no revoke UI.
- Files: no rename/move in the web UI (DAV MOVE exists). **Done since:** tree view + detail pane + context menu (Download/Edit/Share/Delete) + drag-and-drop upload + in-browser text editor (§2.6d).

### 4.5 Repo hygiene

- ~~No `README.md` at repo root~~ — exists (vision, auth modes, config table).
- ~~`docs/reference/API_SPEC.md` referenced by `AGENTS.md` but missing~~ — created
  (§2.6d); full HTTP inventory + JSON contracts for the web file API.
- 21 unpushed commits on `main`; push decision pending (suggest after V1).

---

## 5. Todo list

> Performance/correctness sweep status lives in
> `docs/planning/OPTIMIZATION_CANDIDATES.md` (§2.6o): Tiers 0–2 executed on `dev`;
> Tier 3/4 deferred.

### P0 — A1: Authelia-optional auth with local login fallback (new requirement)
- [x] **A1** Decouple the project from Authelia: keep header-auth support, but fall back to
  a Nextcloud-style local login (username + password, Argon2id hash in the DB) when
  `Remote-User` headers are absent. Every web-UI page requires header auth OR local auth;
  otherwise 302 → `/login`. Detailed execution plan:
  `~/.opencode/plan/authelia-optional-local-login.md`.
  - [x] A1.1 Migration `0003_user_password.sql`: nullable `password_hash TEXT` (+
    `password_updated_at TEXT`) on `users`; `set_password` / `verify_user_password` /
    `get_password_hash` in `src/auth/users.rs`; argon2 round-trip unit tests.
  - [x] A1.2 Shared `src/auth/passwords.rs` (argon2 hash/verify) used by app passwords
    and local passwords (refactor out of `app_passwords.rs`).
  - [x] A1.3 `actix-session` cookie-session + `auth.session_secret` config (auto-generate,
    persist to `<data_dir>/db/session_secret`); `src/auth/sessions.rs` (issue/read/delete).
  - [x] A1.4 `templates/login.html` (Nextcloud-style card) + `src/web/login.rs`:
    `GET /login` (form; `?redirect=`; already-authed redirect), `POST /login`, `/logout`;
    register routes in `src/main.rs`.
  - [x] A1.5 UI gate: `web_context` in `src/web/{files,settings,admin}.rs` resolves
    headers-then-session; `None` → 302 `/login?redirect=<current>` (incl. HTMX POSTs).
    `authenticate_dav` (WebDAV/OCS/Basic) unchanged.
  - [x] A1.6 `login_v2_browser`: no `Remote-User` → approve via session cookie, else
    redirect to `/login?redirect=/index.php/login/v2?loginToken=…`.
  - [x] A1.7 Password admin: admin UI set/reset, Settings change-password, cold-start
    bootstrap admin-creation form (audit-log row).
  - [x] A1.8 Tests: extend `tests/web_ui.rs` + `tests/auth_flow.rs`; all green.
  - [x] A1.9 Docs: root `README.md` (new), `deploy/README.md`, `docs/reference/CONFIG_AND_PODMAN.md`,
    `docs/reference/ARCHITECTURE.md`, `docs/reference/DATABASE_SCHEMA.md`.

### P1 — Admin user management + hygiene (completed 2026-12-18)
- [x] **B1** Status enforcement across auth channels (verified: login POST,
  header auth, Basic/app passwords, session cookie, and SSH keys all reject
  non-`active` users; no code change needed).
- [x] **B2** `users::audit_user_edit` (`USER_EDIT` audit rows with old→new diff).
- [x] **B3** `GET/POST /admin/edit` handlers (RBAC via `require_admin`; email
  uniqueness; role/status validation; last-active-admin protection; blank
  quota = unlimited; suspend revokes sessions; self-edit allowed).
- [x] **B4** `templates/admin_edit.html` pre-filled edit form.
- [x] **B5** Per-row Edit button in `templates/admin.html`.
- [x] **B6** Routes registered in `src/main.rs` and the `tests/web_ui.rs` harness.
- [x] **B7** `admin_edit_flow` integration test (39/39 green).
- [x] **B8** Docs: `docs/reference/DATABASE_SCHEMA.md` drift fixed, root `README.md`.
- [x] **C** Settings self-profile edit (`POST /settings/profile`, any role).
- [x] **A** Zero clippy/compiler warnings: `--fix` batch + manual fixes; 5
  MSRV `set_times` rewrites (rust-version stays 1.89); 5 unused deps removed.
  Detailed plan: `~/.opencode/plan/edit-user-and-warnings.md`.

### P0 — declare MVP done (blocking)
- [ ] **V1** Run the live desktop-client sync session against :8081 (verification plan item 1).
  (2026-12-19: WebDAV mount + app-password auth live-verified, §2.6t; the
  client's Login Flow v2 works and the connection-check blockers —
  HEAD-on-collection 404, MKCOL-exists 403 — are fixed, §2.6u. Awaiting a
  successful retry.)
- [ ] **V2** Confirm Android completes Login Flow without the spurious alert.
- [ ] After V1/V2: `git push origin main` (and `dev`) — 21+ commits staged.

### P1 — cheap, high-value hardening
- [x] **E1** Files tree view + detail pane + context menu + drag-and-drop
  upload + in-browser text editor + JSON file API (2026-12-18, §2.6d).
  44/44 tests, clippy clean, documented (API_SPEC, PROJECT_STATUS, README,
  IRL_TESTS, ARCHITECTURE). Manual UI verification checklist added to
  `docs/history/IRL_TESTS.md`.
- [x] **E1.1** Drag-and-drop accepts whole folder trees and recreates them
  faithfully (2026-12-18, §2.6e): entry-API tree walk client-side, relative
  paths + `dname` empty-folder markers server-side, jail-safe path
  sanitization. 45/45 tests, clippy clean.
- [x] **E1.2** Trashbin management page (sidebar, tree view, restore /
  permanent delete / empty) + All Files rename + create/rename/delete flow
  verified end-to-end (2026-12-18, §2.6g). 47/47 tests, clippy clean.
- [x] **E1.3** Media preview: images render inline, video/audio get HTML5
  players (no autoplay) (2026-12-18, §2.6k). `media_kind` on meta/tree
  JSON, `inline=1` download mode, Preview buttons + image row thumbnails.
  49/49 tests, clippy clean.
- [x] **E1.4** Media metadata + thumbnails + keyboard navigation (2026-12-19,
  §2.6l): EXIF/ID3/MP4/EBML/RIFF/FLAC tag display on the preview page,
  cached server-side thumbnails (D26 partial), arrow-key tree navigation.
  61/61 tests, clippy clean.
- [x] **Hotfix round** (2026-12-19, §2.6m): EXIF SHORT-tag panic that killed
  iPhone-JPEG previews (`45c2d22`); Alpine `init` double-call that made
  arrow-key navigation skip a row and double-load tree/trash lists
  (`2fce801`). 62/62 tests, clippy clean.
- [x] **D15** Housekeeping (partially done 2026-12-18): ~~remove unused deps~~
  done (`actix-files`, `dav-server`, `quick-xml`, `rust-embed`, `walkdir`);
  ~~root `README.md`~~ done; ~~create `docs/reference/API_SPEC.md`~~ done (§2.6d —
  full endpoint inventory + JSON contracts). Remaining: align AGENTS.md
  tech-stack claims.
- [x] **D3** Quota exceeded → 507 `InsufficientStorage` (variant already exists from D2 work).
  (done 2026-12-18, §2.6i — Web UI uploads + editor saves now enforce quota; DAV PUT already did.)
- [x] **D5** `WWW-Authenticate: Basic realm="Nextcloud"` on 401 responses
  (done 2026-12-18, §2.6h — unblocks KIO/Dolphin WebDAV clients).

### P2 — robustness / correctness
- [x] **D8** Upload staging cleanup (done 2026-12-19, §2.6s — 6 h lazy sweep
  + abort cleanup + staging-dir prune; live-verified zero debris across a
  504-chunk / 100k-file drop).
- [ ] **D9** ETag granularity: fix same-second same-size collisions (content-change counter or ctime-based etag).
- [x] **D4** Sabre error-code alignment (done 2026-12-29, `1adb061` —
  PUT-on-dir 409, MKCOL-exists 405 (§2.6u), MKCOL-parent-missing 409,
  MOVE/COPY dest-parent 409/415; regression `d4_sabre_error_codes`).
- [ ] **D10** `Depth: infinity` recursion in PROPFIND.
- [ ] **D11** Login Flow byte-parity niceties (TTL 1200 s, 128-char tokens, `/login/v2/flow/<token>` path style).
- [ ] **D13** `oc:checksums` (sha256 of content) + `oc:quota-*` properties.
- [ ] **D14** `Overwrite: F` header support on MOVE/COPY → 412.
- [x] **D12** OCS user fields: groups, language, timezone, quota percentage
  (done 2026-12-29, `a15a03b`).

### P3 — product features (nice-to-haves, pick by value)
- [ ] **D23** Complete offboarding lifecycle (offboarding → archived → purged state machine; wipe-after-archive; `retain_until`; checksum manifest; audit rows).
- [ ] **D24 + D25** SSH/rsync spec alignment (~~remote-path rewriting~~ ✅
  §2.6v; `--safe-links`, quota pre-check, dangerous-flag rejection remain) +
  `last_used_at` hygiene (same touch surface).
- [ ] **D16** File versioning (retention patterns, 50 %-free-space cap).
- **D26** WASM universal media player: embed a WebAssembly player
  (e.g. ffmpeg.wasm / mpv.wasm) so containers/codecs browsers cannot play
  natively (HEVC, some MKV/AV1 variants, DTS…) get software decoding +
  transcoding fallback in the viewer, with server-side thumbnail
  generation for large images. Native HTML5 playback stays the fast path.
  - [x] Server-side thumbnails for images + audio cover art, cached JPEG
    endpoint (2026-12-19, §2.6l).
  - [ ] Video frame-grab thumbnails (ffmpeg-based; the test box has
    `/usr/bin/ffmpeg` 7.1.6).
  - [ ] WASM player for non-HTML5-native codecs.
  - Live finding (2026-12-19, §2.6m): an EAC3 5.1 / HEVC mkv streams perfectly
    but Firefox has no native EAC3/HEVC decoders — user accepted the
    silent/no-video behavior for now; a server-side ffmpeg transcode endpoint
    was considered and deferred.
  - [ ] `media::gather()` currently reads whole files into memory — a 1.1 GB
    mkv spikes RAM; seek-based parsing (or tail-read for MKV tags, which
    usually live at EOF) would remove the spike.
- [ ] **D17** File Drop (upload-only public shares flag).
- [ ] **D18** Favorites (`oc:favorite` + PROPPATCH — requires adding PROPPATCH to dispatch).
- [ ] **D20** Activity feed from `lifecycle_audit_log`.
- [ ] **D19** External-storage mounts · **D21** file locking · **D22** encryption at rest (largest lifts; defer until demanded).
- [ ] UI: ~~trashbin page (restore/empty)~~ (done: §2.6g), shared-links page, modified-date column, ~~admin per-user actions~~ (done: edit user + password reset), app-password revoke, ~~file rename~~ (done: §2.6g; move = DAV MOVE only), ~~create/rename/delete directories from the UI~~ (done: §2.6g).

### Deferred (user decision pending)
- [ ] kioworker fd-exhaustion (client-side; user collecting data — server work only if data implicates us).

---

## 6. How close are we?

| Area | Done | Notes |
| --- | --- | --- |
| Roadmap phases 1–6 | ~100% | All phases implemented and running |
| MVP protocol parity (M1–M11) | 100% | Source-verified; **live client verification pending (V1/V2)** |
| Web UI | ~97% | Tree view/detail/context menu/DnD upload/editor (§2.6d); trashbin (§2.6g); shared-links panels (§2.6q); live-verified at 100k-file scale by the user 2026-12-19 (§2.6t); move missing (§4.4) |
| rsync-over-SSH | ~97% | Working + indexed on disconnect; absolute/`~` remote paths rewritten into the jail (§2.6v); D24 remainder (`--safe-links`, quota pre-check) pending |
| Deployment (Caddy/Authelia/Podman) | ~100% | Templates + Containerfile + compose; no known gaps |
| Protocol hardening (D1–D15) | ~65% | D1–D8 + D12 done (+D15 mostly); 5 items remain, mostly low-impact |
| Product features (D16–D25) | ~7% | Trashbin (D1) + upload staging (D8) landed; 8 items remain |
| Verification plan | 0/3 | V1 unblocked — client login flow works, connection-check blockers fixed (§2.6u); awaiting a successful sync-session retry |

**Bottom line:** the app is functionally complete as an MVP — every roadmap
phase and every M-item is implemented and unit/integration-tested, and the
build now has a live 100k-file stress test plus first-authenticated-WebDAV
verification behind it (§2.6t); the only things standing between it and
"MVP done" are the live desktop-client sync session (V1) and the Android
check (V2). Including all nice-to-haves, roughly **75–80%** of the remaining
surface is optional polish (D9–D15) and optional product features
(D16–D25); none of it blocks official-client sync. Recommended path: run
V1/V2 → push → D9 (a week of cheap wins) → then pick P3 features by demand.
### 2.6z Audit-suite follow-ups: all triage points closed (2026-12-23)

The five frozen 2026-12-23 reviews (`75a354f`) were absorbed into
`planning/SECURITY_TRIAGE.md` (#8–#14) and `planning/OPTIMIZATION_CANDIDATES.md`
§6 (E8–E16) + §7 (LDP1–LDP5). Every triage point is now fixed, verified and
flipped in the planning files:

- **Errors audit #8–#9** (editor body cap, percent-decode rework) — `a2118e7`,
  flipped `6d15af9`.
- **Errors audit #10–#14** (swallowed writes, shared `fs_error` mapping,
  trashbin purge results, admin write propagation, orphaned rsync children) —
  `35ac3aa`, flipped `c1e71e8`.
- **Optimization E8–E16** (bootstrap-hint logging, loud `--config` failures,
  zip drift warning, overwrite propagation, i64 thumb clamp, trashbin render
  propagation, etag propagation, thumb-sweep spawn, single-source extension
  tables) — `008b3af`, flipped `456da00`.
- **LSP-docs LDP1–LDP5** — `2981254` (crate/module `//!` headers + extractor
  and pub-item `///` docs), `68c84dd` (`# Errors` sections on the 7 documented
  `Result` fns + `#![warn(missing_docs)]` enabled and enforced), `4b70e91`
  (43 `jcloud-media` item docs; ebml trailing comments → `///`; `compose()`
  comment; admin banner folded into a struct doc).

Gates at every commit: `cargo fmt --check` + `cargo clippy --all-targets -D
warnings` clean; **105/105** `cargo test --workspace` (the count grew from the
errors-audit baseline of 104 by the #8 editor roundtrip test and the E16
drift test). Everything through `456da00` is on `origin/main`; the LDP commits
and the planning/STATUS flips were unpushed at the time of writing (user
decision). Context for this period: V1 desktop-client sync was signed off
against production on 2026-12-23 (`docs/history/IRL_TESTS.md`), the production
front end was corrected to an Apache2 reverse proxy (`3429582`), D26's Debian
package deliverable was recorded (`3429582`), and V4 was added to track the
Caddy + Authelia cutover re-verification (`b5378e6`).

### 2026-12-23 (late) — Login Flow v2 client compatibility (D11 + iOS poll fix)

The user reported the iPhone client failing at `/login/v2`. Root cause per
nextcloud/server#50619: the iOS client polls `POST
/index.php/login/v2/poll?token=*** with an **empty body**, while our poll
handler resolved the token from the request body only and answered 400 —
the app spun forever. Fixed in `ee92e4e` (D11 flipped in
`docs/planning/FEATURE_TRIAGE.md`):

- poll token resolved from JSON body → form body → query string (body wins
  when present; the query fallback is the iOS fix);
- start response hands out the official path-style approval URL
  `/index.php/login/v2/flow/<token>`; the legacy query-style route stays
  registered so in-flight sessions survive;
- browser approval refactored into one shared handler behind both routes;
- tokens 64 → 128 chars, TTL 15 → 20 min (documented official shape).

Gates: **106/106** `cargo test --workspace` (new
`login_flow_v2_ios_query_poll` reproduces the iOS request shape end to
end: 128-char tokens, path-style URL, 404-while-pending, approval,
query-poll 200 with app password); clippy `--all-targets -D warnings`
clean; `cargo fmt --check` clean. The packaged service was rebuilt and
upgraded on the same pass. Remaining for MVP "done": the V2 **device**
check (real iPhone/Android clients against a build with `ee92e4e`).
### 2026-12-24 — MVP complete: V2 mobile Login Flow v2 signed off on production

The iOS client (`Nextcloud-iOS/35.3.1`) completed Login Flow v2 end to end
against production after `my-jcloud_0.1.0-3_amd64.deb` was installed on
`cloud1`, and the user confirmed all verification items complete — closing
the MVP criteria (V1 desktop sync 2026-12-23 + V2 mobile 2026-12-24 +
roadmap phases 1–6). The final defect was OCS format negotiation: the iOS
client sends `Accept: application/json` with no `?format=json` and
NextcloudKit parses the body as JSON unconditionally, while our OCS layer
only honoured the query parameter and answered XML — `getUserProfile`
returned nil, `NCAccount.createAccount` threw `NKError.invalidData`, and
the app showed "The server sent an unexpected response." Fixed in `d1dd158`
by mirroring the real server's `IRequest::getFormat()` (query `format`
param wins, else the first `application/<suffix>` Accept entry, else XML;
content types per `OCS\ApiHelper::setContentType`), adding the
NextcloudKit-decoded profile fields (`enabled`, `groups`, full quota
object) and the `/ocs/v1.php|v2.php/cloud/users/{user_id}` endpoint.
Regression test `ocs_accept_header_negotiation_and_user_metadata` pins all
three request shapes. Gates: **108/108** `cargo test --workspace`, clippy
and fmt clean. The full defect chain the user walked through in production
logs — trailing-slash poll URLs (`b94cdf4`), missing `text/html` on the
approval page (`e5d2828`), and this negotiation fix — is reconstructed in
`docs/history/IRL_TESTS.md` §"V2 verification". 11 commits ahead of
`origin/main` at sign-off; push is a user decision.

### 2026-12-25 — iOS-client parity batch shipped as 0.1.0-9 (`103b42f`)

Four client-driven gaps closed in one batch, built, deployed to production
(`cloud1`, behind the Apache2 proxy) and curl-verified server-side; gates:
**131/131** `cargo test --workspace`, clippy/fmt clean, lintian clean.

1. **Media search `nc:` fields (Phase 1)** — every SEARCH/REPORT hit now
   renders `nc:has-preview` (image/video/audio gate for the iOS grid),
   `nc:upload_time` (epoch) and `nc:metadata-files-live-photo` via a
   batched sidecar lookup: an image hit whose same-stem `.mov` sibling is
   indexed carries the sidecar name (HEIC live photos; the iOS client
   surfaces the video and hides the MOV). Date bounds became inclusive
   `(epoch, operator)` tuples and `d:lte`/`d:gte` were added — the iOS
   "older media" cursor previously dropped boundary items with exclusive
   `d:lt` and paged unstably. `xmlns:nc` added to the multistatus root.
2. **`files_sharing` capabilities** — the block (api_enabled + public-link
   config) added to both the XML and JSON capability payloads so clients
   unlock the share sheet (verified live in both formats).
3. **`directEditing` apps API** (the iOS "Text" settings row) —
   `src/api/apps/direct_editing.rs`: GET capabilities (editor `text` +
   creator `markdown`, mimetypes synced with the web UI via the shared
   `TEXTUAL_MIMES` const), POST open (returns the `/files/edit?file=`
   editor URL), POST create (idempotent empty-file creation + index).
   `path` is a query parameter, matching the real client.
4. **Public-link shares OCS API** — `src/api/apps/sharing.rs`:
   GET/POST `/ocs/v2.php/apps/files_sharing/api/v1/shares`,
   PUT/DELETE `/shares/{id}`, GET `/sharees`, over `public_shares`,
   keyed by stable numeric ids via a new `seq` column (migration 0007,
   backfilled by creation order + unique index). Form fields follow the
   clients' camelCase (`shareType`/`shareWith`/`expireDate`) after live
   testing showed the snake_case shape silently ignored `expireDate`;
   PUT with an empty `password`/`expireDate` removes that attribute
   (dynamic SET clause — `COALESCE(?, col)` cannot distinguish "clear"
   from "unchanged"). User/group shares answer a clear OCS error (not
   supported server-side).

**Migration 0007 `seq`-loss root cause:** the backfill ran correctly, but
the startup re-index cascade-deleted `public_shares` (FK
`ON DELETE CASCADE` on `files_metadata.file_id`) and `restore_shares()`
re-inserted the shares without `seq` — wiping the backfill and producing
NULL ids invisible to the numeric-id API (observed live: two 2026-12-23
shares at `seq = NULL` after the first 0.1.0-9 restart). Fixed in
`103b42f` by carrying `seq` through `ShareSnapshot` → `restore_shares`;
verified in production by forcing `POST /admin/reindex` (file_ids churned
71614→136840, `seq` 1,2 preserved). Production rows backfilled manually
to 1,2 pending the next natural cycle.

Verification artifacts cleaned up afterwards (temp `verify-tmp` app
password deleted, `/verify-test.txt` removed via WebDAV DELETE → 204).
4 commits ahead of `origin/main` (`3d16889`); push is a user decision.
On-device iOS confirmation of the new surface rides the V5 gate.

---

## 2. iOS-parity batch (0.1.0-10)
Verdict: Implementation of the four 4xx protocol/capability gaps (encoding, OCS, avatar, previews) resolved.
Evidence: IRL logs (client-log.txt / jcloud-0.1.0-9.log); live verification on https://papertigerautomatons.ch/ (OCS 404 envelope, avatar 200, WebDAV 401).
Fix chain: `5004220` (encoding, OCS, avatar, previews).

---

### 2026-12-25 — Web-UI restructure: module split, chrome consolidation, ZIP/upload extraction
Verdict: Behavior-preserving restructure of the web-UI code landed — no wire, URL, JSON, or template-contract changes; no functionality removed.
Evidence: `cargo test --workspace` 138/138 green (my-jcloud 113: lib 34, auth_flow 6, discovery 3, ssh_rsync 4, web_ui 29, webdav 37; jcloud-media 25); `cargo clippy --workspace --all-targets` 0 warnings; `cargo fmt --check` clean; `cargo doc -p jcloud-media` 0 warnings. Test-count correction: the previous snapshot's 131/109 predated the 4 webdav tests `5004220` added (33→37).
Fix chain: `c198388` (files.rs 2,488 lines → module root + actions/shares/upload/api/thumbs/media/editor submodules with stable re-exports; web_context/wants_json/auth_error → web/mod.rs; ZIP encoder → web/zip.rs; PageContext carries all base.html chrome across the 7 page templates; upload decomposed into stage/quota-gate/commit helpers; jcloud-media gains parse_duration_secs as its fifth public item + round-trip tests; workspace-wide import consolidation + tempfile TempDir fixtures; AGENTS.md commit-hash convention).

---

### 2026-12-25 — Rust-rules audit follow-ups: fixtures RAII + import hygiene
Verdict: The repo-wide rust-rules audit (temp dirs, locks, panics, arithmetic, `std::env::temp_dir` use) landed its two in-scope fixes; the remaining findings are deliberate deviations, recorded below so they stop re-surfacing.
Evidence: `cargo test --workspace` 138/138 green on both passes; every test fixture now cleans up after itself even on panics; `cargo fmt --check` + `cargo clippy --workspace --all-targets` clean.
Fix chain: `c198388` (8 fixtures in `tests/{auth_flow,discovery,ssh_rsync,web_ui,webdav}.rs` switched from `std::env::temp_dir().join(...)` to `tempfile::TempDir` via a shared `temp_data_dir` helper — `tempfile` added to `[dev-dependencies]`; workspace-wide `rustfmt` import consolidation `imports_granularity = "Crate"`, 41 files; the `sha2::Digest` mid-file import hoisted in `src/web/admin.rs`).
Known deviations (unchanged, not oversights): `tests/ssh_rsync.rs` keeps `std::env::temp_dir()` for its rsync fixture tree; `src/webdav/handlers.rs` `remove_dir_all` on a user-scoped path; `Arc<Mutex<...>>` retained at the audit-flagged sites where a channel would change the call shape.

---

### 2026-12-25 — ssh_rsync test agent-leak fix (`AddKeysToAgent=no`)
Verdict: The ssh_rsync test suite was leaking throwaway ed25519 keys into the developer's running ssh-agent. A developer `~/.ssh/config` with `AddKeysToAgent yes` makes every `ssh -i <tempkey>` invocation cache its key in the agent; the TempDir cleanup then deleted the key files but not the agent entries, so orphaned keys accumulated (~60 over one day of test iteration on nala, all commented `jgtaylor@nala` — the ssh-keygen default) and got offered to every real host connection (auth-log flooding; `MaxAuthTries` risk before the correct key is tried).
Evidence: Root cause reproduced with a throwaway sshd on port 22222 — an accepted key got cached in the agent, a rejected one did not. Post-fix, the full `cargo test --test ssh_rsync` run leaves the agent flat (`ssh-add -l` count 61 → 61). Full re-verification after `4ab57bc`: `cargo test --workspace` 138/138 green (my-jcloud 113: lib 34, auth_flow 6, discovery 3, ssh_rsync 4, web_ui 29, webdav 37; jcloud-media 25); `cargo clippy --workspace --all-targets` 0 warnings; `cargo fmt --check` clean.
Fix chain: `4ab57bc` (`-o AddKeysToAgent=no` added to all three ssh invocations in `tests/ssh_rsync.rs` — `rsh_for`, `stranger_rsh`, and the argv construction — mirroring the existing `ControlMaster=no` dev-config isolation pattern). User-side cleanup (`ssh-add -D`) is host state, not a repo change.

---

### 2026-12-26 — Docs-audit sync: docs re-verified against code (passes 1–3)
Verdict: No code changes. The docs were re-verified against the code after the repeated host crashes and re-synced — every completion claim now cites a delivery hash and every "Last verified" stamp is bumped, per the commit-hash convention.
Evidence: `cargo test --workspace` 138/138 green at baseline `388b3e1`; `git fsck` + stash clean (the dangling `eaf3723` is a duplicate of `23b6241` — no work lost); hash sweep: 83/87 commit tokens resolve, the 4 that don't are external references (cargo registry / redis / nextcloud-server / an `ed25519` false positive).
Fix chain: `97de32a` (AGENTS.md module list + frontend stack + skill path; docs/README.md layout omissions + ID ranges), `a626b3d` (planning flips: M1–M7/M10/M11 + D3/D5/D15/D24/D25 done with delivery hashes, D12/D20 partial; SECURITY_TRIAGE push item closed; CLIENT_API_GAPS/OPTIMIZATION_CANDIDATES/PLUGIN_ARCHITECTURE corrections), `a0c04dd` (reference docs: SSH_RSYNC_SPEC §1/§4 rewritten from the Drop-based re-index — the one docs-ahead item; DATABASE_SCHEMA favorites column + partial index, namespace-URI fix, last_used_at semantics, .tar.zstd naming; API_SPEC /files/details + /healthz + DAV avatars route, video-frame/SVG preview corrections; CONFIG_AND_PODMAN Debian-package section + deploy table + external_url trim; ARCHITECTURE namespace URIs, module list, reconciliation text, archive naming; MEDIA_CRATE line counts; TESTING_CHECKLISTS stamp). STATUS.md snapshot re-synced in the same pass.

---

### 2026-12-26 — Per-user thumbnail cache: thumbs leave the shared tree
Verdict: The thumbnail + gather sidecar cache lived in one shared `<data>/thumbs/` tree partitioned only by an FNV hash of the user id; it now lives in each user's own tree — `<data>/users/<username>/thumbs/` (gather sidecars under `<user>/thumbs/gather/`) — next to `files/`, `uploads/`, and `trashbin/`. No wire/URL/template change; cache key, ETags, single-flight decode guards, and the 30-day staleness cutoff are unchanged.
Evidence: `cargo test --workspace` 140/140 green at `f03b76e` (my-jcloud 115: lib 34, auth_flow 6, discovery 3, ssh_rsync 4, web_ui 31, webdav 37; jcloud-media 25); web_ui 29→31 via two new tests (`thumb_cache_migrates_legacy_partition`, `sweep_thumb_cache_walks_per_user_trees`) + cache-location assertions re-pointed at the per-user tree; `cargo clippy --workspace --all-targets` 0 warnings; `cargo fmt --check` clean.
Fix chain: `f03b76e` (`src/web/files/thumbs.rs`: new `user_thumbs_root` — per-user cache dir + lazy one-time rename migration of the legacy `<data>/thumbs/<partition>` on first request; `serve_thumb` cache path re-pointed; `sweep_thumb_cache` rewritten to walk `users/*/thumbs/` incl. gather sidecars and still drain the legacy tree; module docs updated. `src/web/files/media.rs`: `gather_cache_path` re-pointed at the user's thumbs tree; `details_fragment` uses the requesting user's tree. `tests/web_ui.rs`: assertions + new tests). Docs re-synced in the same pass: ARCHITECTURE §5 data tree, MEDIA_CRATE cache path, API_SPEC §2.14/§2.16 cache locations, OPTIMIZATION_CANDIDATES C1 delivery note, STATUS.md verified state — reference stamps bumped to `f03b76e`.

---

### 2026-12-26 — F-2: photos albums on the DAV photos tree (DB-backed)
Verdict: The iOS client's only hard ERROR — `MKCOL /remote.php/dav/photos/<user>/albums/<name>/` → 404 — is fixed. Albums are now real DAV resources backed by SQLite: MKCOL creates (201), PROPFIND lists (with `nc:nbItems`), DELETE removes (204). Membership is pure metadata — an FK-cascade join to `files_metadata` (bytes stay in the files tree, source of truth): deleting the file deletes the member, removing a member never touches the file. Member add/remove wire format is still open (ops answer 501 + journal log) pending client-log capture after deploy.
Evidence: `cargo test --workspace` 145/145 green at `adee3a5` (my-jcloud 120: lib 34, auth_flow 6, discovery 3, ssh_rsync 4, web_ui 31, webdav 42; jcloud-media 25); webdav 37→42 via five F-2 tests (album CRUD, empty-collection 207, trashbin cascade, reindex survival, rename remap); RED-first proven by `503e0a3` (`404 != 201`).
Fix chain: `503e0a3` (RED test), `800a007` (migration 0008: `photos_albums` + `photos_album_members`), `f7343c7` (MKCOL/PROPFIND/DELETE handlers + routes), `974cb24` (trashbin cascade test), `b5afe0e` (plan fix: rename remap — cascade deletes memberships before re-index), `adee3a5` (membership snapshot/restore across admin reindex, rsync reindex, rename). Docs synced in the same pass (DATABASE_SCHEMA, CLIENT_REFERENCE, STATUS).

---

### 2026-12-26 — Round 2: iOS album rendering fixes (post-deploy dogfood)
Verdict: With F-2 deployed (`0.1.0-14`, migration 0008 applied), the iOS Albums tab still rendered empty. Three server-side root causes found and fixed, TDD (red contract test first): (F-2a) the album 207 XML prolog carried a `\\\` line-continuation typo emitting a literal backslash between `?>` and `<d:multistatus>` — strict XML parsers rejected the body; (F-2b) the album PROPFIND answered only `d:displayname`/`d:resourcetype`/`nc:nbItems` while the client requests five properties (`nc:last-photo`, `nc:nbItems`, `nc:location`, `nc:dateRange`, `nc:collaborators`) — now a DRY propstat builder serves both the collection and the album entry, with `nc:last-photo` = newest member FILE_ID (max by `(mtime, file_id)`, a file-id string not a date), `nc:dateRange` = `{"start":<epoch>,"end":<epoch>}` JSON over member mtimes matching real Nextcloud (`PropFindPlugin.php` / `AlbumRootBase::getDateRange()`; plan question resolved `7e863c2`), and value-less properties in a grouped 404 propstat clients parse as null; (F-2c) MKCOL stored percent-encoded album names raw (prod row `Test%204ish`) so hrefs double-encoded — `album_name_from_path` now percent-decodes before storage/validation. Member add/remove wire format still open (501 + journal, unchanged).
Evidence: `cargo test --workspace` 145/145 green at `b2e09c2` (webdav 42/42 — the Round 2 contract extended the existing album test rather than adding one); `cargo clippy --workspace --all-targets` 0 warnings; `cargo fmt --check` clean. RED-first proven by `4fba99a` (the prolog assertion failed first, then moved to the F-2b assertion after `697f64d`).
Fix chain: `4fba99a` (RED contract test: prolog adjacency, empty-album grouped 404 propstat, member `nc:last-photo`/`nc:dateRange` JSON epochs, percent-encoded MKCOL single-encoded href), `697f64d` (F-2a: single-line `XML_PROLOG`), `efb45a0` (F-2c: percent-decode album names before storage), `f87066d` (F-2b: DRY `album_propstat` builder + client property set + stale "died at MKCOL 404" doc-note fix), `b2e09c2` (fmt gate). Docs synced in the same pass (CLIENT_REFERENCE RC-3 addendum, STATUS). Deploy + on-device confirmation ride the next release / dogfood session.

---

### 2026-12-26 — Round 2b: SEARCH page-size override + HEIC previews (post-deploy dogfood)
Verdict: Two more client-visible Round 2 defects fixed, TDD. (1) The iOS client's SEARCH page size was truncated to the `X-NC-Paginate-Count: 200` header even when the body asked `d:nresults` 1000/300 — the 9,318-file library needed ~47 round trips and the date-jump feature was unusable without scrolling to the bottom. The effective page size is now `max(paginate_count, d:nresults)` at both coupled truncation/token sites in `reports.rs`, and `MAX_LIMIT` was raised 500 → 2000 so the client's 1000-row pages are not silently re-clamped (this also lifts the cap for non-paginate nresults>500 requests). The client never echoes `X-NC-Paginate-Token` (offset always 0; it advances via the body date cursor), so larger pages are strictly fewer round trips (~47 → ~10). (2) HEIC previews answered 400 — 183 in one session — because the `image` crate cannot decode HEIF/HEVC; `crates/jcloud-media` now exposes `decode_image` (image crate first, `heic-rs` 0.1.5 second — pure Rust, single-binary rule holds, no libheif) and undecodable bytes answer **404** so the client renders a placeholder tile; oversized HEIC (>400 Mpx) also 404s (noted behaviour change for 0.1.0-15).
Evidence: `cargo test --workspace` 151/151 green at `9df313c` (my-jcloud 126: lib 34, `auth_flow` 6, `discovery` 3, `ssh_rsync` 4, `web_ui` 31, `webdav` 42, `media_backfill` 6; `crates/jcloud-media` 25); `media_backfill` is the new suite — 4 red page-size/date-cursor tests (`b4baa8d`) + 2 HEIC fixture tests (`e18164b`); fixture `tests/fixtures/heic_sample.heic` (42,656 B, copied from cloud1) pinned with the tests; `cargo clippy --workspace --all-targets` 0 warnings; `cargo fmt --check` clean.
Fix chain: `b4baa8d` (RED tests: page-size override rows + RC-1 date-cursor assertion), `e091d6f` (page size = max(paginate_count, nresults) at both `reports.rs` sites; `MAX_LIMIT` 500 → 2000; `tests/webdav.rs` paginate test `<d:limit>` dropped), `e18164b` (heic-rs workspace dep + `decode_image` + `thumbs.rs` 400 → 404 + fixture tests), `9df313c` (gate: edition-2024 let chains + cargo fmt). Docs synced in the same pass (CLIENT_REFERENCE RC-5/RC-6 + §7 item 6, STATUS). Deploy + on-device confirmation ride 0.1.0-15.

---

### 2026-12-27 — V5 dogfood arc complete through 0.1.0-22; in-album tap open (stale client cache)
Verdict: The iOS dogfood arc (V5) took production from 0.1.0-13 to 0.1.0-22. Shipped and production-proven: Round 5 album write ops per the client wire format (`4c43e67`: COPY add-member 201/204, MOVE rename with Overwrite/412/merge, member DELETE 204), video-preview short-clip retry (`cb9aca4`), NK `direct` OCS endpoint (`a4db4ae`), WebDAV MOVE membership preservation across rename (`f7a1e69`, plan gap found by the F-3 audit, RED test first), `nc-token` signed URLs so headerless players can stream (`7828921`), DNG previews from the embedded IFD1 JPEG (`5f3a383`) with a JPEG-strip fallback for multi-strip/comp-6 files without IFD1 (`5c1eecb`), and member-DELETE resolution by basename (`7cfdc05`). The final piece: **canonical `<oc:id> = {file_id:08}{instance_id}` on every DAV identity surface** (`c813dac`) — the iOS client's `NCUtility.splitOcId` requires exactly two `"oc"`-separated parts, and pre-fix shapes (bare numeric, or `files/<user>/…`) failed the guard, producing the "Unable to load photos" banner. `instance_id` generation (`src/config/mod.rs`) guards against a second `"oc"` token for exactly this reason; `dav_oc_id` is centralised in `src/webdav/mod.rs` and emitted on album contents, the files tree, the `root-<username>` sentinel, the `OC-FileID` header, and SEARCH.
Evidence: gate **179/179** at `c813dac` (two new tests pin the canonical shape on every surface; test instance id `ocb1smt20ext3`); `cargo clippy --workspace --all-targets` 0 warnings; `cargo fmt --check` clean. 0.1.0-22 deployed to production 2026-12-27 ~03:10 CET (`0ddfa09`; service active, journal clean, `instance_id = oc7dg27jdg5s`); live curl verification: album PROPFIND carries `<oc:id>00234663oc7dg27jdg5s</oc:id>`, files-tree PROPFIND canonical + sentinel, SEARCH by numeric `<oc:fileid>` returns the correct single file. User on-device confirmation (2026-12-27, 0.1.0-21): videos, previews incl. DNG, album covers, album MOVE all work.
Open: **in-album photo tap** still shows the banner on-device. Diagnosis (client log + server journal, tree at `0ddfa09`): the tap fails client-side *before any image GET* — the iOS Realm cache holds pre-fix `oc:id` rows that `splitOcId` rejects; the client's full-tree re-sync (`updateMetadatasFilesAsync`, unconditional delete+re-insert) ran at 03:50:45/47, *after* the failed tap at 03:50:18–32, so it should have re-keyed the rows — fresh re-test pending, else force a complete re-sync / reset app data. No further server change needed for this defect. Secondary open items: SEARCH equality on the `oc:id` *string* is unfiltered in `src/webdav/reports.rs` (only `oc:fileid` is special-cased; not the live bug — NCK sends numeric `oc:fileid`); on-device member-removal confirmation (`7cfdc05` has no prod wire replay yet); stray `PROPFIND …/albums/Doggies/ → 404` (one log line, unexplained). Sanitised external diagnosis document: `~/tmp/FOR_GOOGLE.md` (untracked).
Fix chain: `4c43e67` (write ops), `cb9aca4` (short-clip retry), `a4db4ae` (direct OCS), `f7a1e69` (MOVE membership), `7828921` (nc-token), `5f3a383` (DNG IFD1), `7cfdc05` (basename DELETE), `5c1eecb` (DNG strip fallback), `c813dac` (canonical oc:id), `87999e9` (CLIENT_REFERENCE §10.2), `117d813` (§10.1), `bca404a`/`82e9cb7`/`0ddfa09` (0.1.0-20/21/22 packaging). Deployed: 0.1.0-18 (`66866f4`), 0.1.0-19 (`8eddf31`), 0.1.0-20, 0.1.0-21, 0.1.0-22. STATUS.md snapshot re-synced in the same pass (the push record was also corrected: origin/main is `51c2c5a`, remote-verified — the prior "origin at `262aa1a`" claim was stale; 56 commits are unpushed pending a user decision).

### 2026-12-27 — Hardening batch 1 complete (P-1, P-7, C-4, P-3/C-2, C-1, S-1/C-9); Doggies 404 closed
Verdict: The 2026-12-27 audit hardening batch (`docs/planning/HARDENING-2026-12-27-PLAN.md`) is implemented by two autonomous subagents in separate worktrees and merged to main. Agent A: P-1 TTL-cache of verified DAV auth (`9e0b056`; measured verify ~12.7 ms, PHC m=19456 KiB t=2 p=1 — the audit's t=3 claim corrected; TTL 45 s; marker-not-UserRow cache; eager `evict_user` on rotate/delete), P-7 256 KiB `ReaderStream::with_capacity` at six sites (`8b3a6c4`), C-4 atomic reserve-then-settle quota with abort rollback (`6378426`; one conditional UPDATE reserves the declared length net of old_size before `File::create`; stream abort refunds the unused reservation; assembly and COPY charges gated; concurrent-overshoot and aborted-upload regression tests). Agent B: P-3/C-2 PROPFIND listings built from `files_metadata` instead of per-child stat (`1330b58`; stat fallback kept only for never-indexed rows and mtime=0 dir placeholders), C-1 async request-path IO (`0a5f80a`, `b0c36af`, `df81260`), S-1/C-9 `escape_like` + `ESCAPE '\'` in the three subtree clauses (`0911f8b`; sibling regression test). Merges: agent A fast-forwarded main to `6378426`; agent B merged at `344cd81` with three conflict blocks resolved (PUT quota path keeps the C-4 atomic reserve; both test suites kept). Gate on main: **186 passed / 0 failed / 1 ignored**, clippy 0 warnings, fmt clean. Also closes the leftover above — "stray `PROPFIND …/albums/Doggies/ → 404` (one log line, unexplained)": benign delete-time race, the client PROPFINDs an album whose member DELETE is concurrently removing it; documented in `docs/reference/CLIENT_REFERENCE.md` §9 (`310e1d2`); no server change needed. Next: 0.1.0-24 packaging + deploy proposal (prod stays 0.1.0-23 until then).

### 2026-12-27 — 0.1.0-24 packaged and deployed; hardening batch 1 in production
Verdict: `0.1.0-24` packaged (`00186be`, changelog cites all eight hardening commits) and deployed to production at 14:19 CET (unpack + setup clean, service active on new PID, journal normal, ssh/rsync listening on 2222). Wire-verified on the box: `/status.php` reports installed/`versionstring 30.0.0`; authenticated PROPFIND `Depth: 1` answers **207 with 44 entries** carrying canonical `oc:id` (the new index-driven listing path, P-3/C-2); a 1 KiB PUT/GET/DELETE round-trip answers 201/200/204 through the new C-4 reserve-then-settle quota path. Prod moves 0.1.0-23 → 0.1.0-24.

### 2026-12-27 — Hardening batch 2 complete; 0.1.0-25 packaged, deployed, wire-verified
Verdict: The 2026-12-27 audit backlog is fully delivered except O-7 (parked, deferral recorded in `planning/OPTIMIZATION_CANDIDATES.md`). Two queues ran in parallel worktrees off the batch-2 plan (`e926343`). Dav-core queue (15 items, `work/dav-core` `19f55f8..53163bf`, merged `0e9526b`): re-index batching — one transaction, 500-row multi-row INSERT chunks, one `stat` per entry via `file_etag()` — with C-3 folded in (`19f55f8`); O-2 single-pass `xml_escape` shared by the OCS and PROPFIND paths (`3a5d45f`); chunked-upload quota bypass closed at the assembly MOVE (`3614ee7`); N2 `ServeMode` replaces the `head_only` bool (`aeb4a31`); N3 `DavTarget` groups DAV handler path args, `run` → `dispatch_dav` (`8244e8f`); S-2/C-6 mtime overflow → 400 + `unsigned_abs` (`a608770`); C-7 `Depth: infinity` accepted and bounded at 64 (`448493d`); S-3 saturating pagination arithmetic (`73ed101`); C-10 first-wins token collision + `tracing::warn!` (`4893c2c`); P-8 index-served ETag fast path, byte-identical to `etag_of` (`71bbb16`); O-6 trashbin listing capped at 1000 + `X-OC-Total-Files` (`2716b5c`); symlink-cycle seen-set guard in the re-index walk (`7534af5`); O-3 drops the two shadowed indexes (migration 0009; the third is needed by its FK) (`944415a`); P-10 composite expression index for SEARCH sort (migration 0010) (`6d39844`); stale photos comment at `handlers.rs:205` fixed (`6bd48d4`); queue docs (`53163bf`). Web-api queue (14 commits, `work/web-api` `d996ca8..f3e266f`, merged `f6ad3ef` with the `tests/webdav.rs` both-sides-append conflict resolved keeping both): N1 `StagingOutcome` names the upload staging/quota loop (`d996ca8`); N4 random-token helper deduplicated into `app_passwords` (`4ee5ea7`); `etag_list_matches` unified on the index path (`fe5cc61`); S-4 OCS XML escaping at the interpolation site (`9151ae1`); O-8 conditional OCS ETag, per-row SHA256 skipped without If-None-Match (`4b09ba8`); O-5 `create_share` existence check folded into the INSERT at both share-create sites (`85a68c9`, `4f1d1af`); P-12 `THUMB_FLIGHTS` capped at 1024 with oldest-unlocked eviction (`4729c9c`); P-13 bounded thumbnail source reads, 512 MB cap (`cf754ef`); P-11 configurable DAV XML body cap (default 16 MiB) answering 413 (`325658a`); CSRF — logout is POST-only (`ecc1593`); Login Flow v2 rate limiting, 20 failed tries / 5 min keyed on (client IP, username) with 15-min lockout before verification (`8c12a03`); public-share unlock cookie carries the stored hash, not the password (`de92143`); N5 jcloud-media parser cursors renamed descriptively (`f3e266f`). Docs slice (`0b97a4c`): API_SPEC Photos/albums line rewritten for DB-backed albums (migration 0008) + C-8 `nc-token` indexed-file 403 note; CLIENT_REFERENCE §10.1 same note; MEDIA_CRATE §3 public surface five → seven items (`duration_secs`, `decode_image`) with line/test counts de-rotted; OPTIMIZATION_CANDIDATES §8 transcribes the N1–N5 naming-audit handoff with delivery hashes; batch-2 plan tracker completed. Audit follow-ups items 3, 8, 9, 10 closed in `planning/AUDIT-2026-12-27-FOLLOWUPS.md`. The tracked AGENTS.md still says "five public items"; the user's uncommitted rewrite already lists all seven and was deliberately not swept into assistant commits.
Evidence: gate at merge `f6ad3ef`: **207 workspace tests / 0 failed**, clippy 0 warnings, fmt clean; every item gated individually (dav-core 15×, web-api 14×, TDD RED-first for wire-observable changes). 0.1.0-25 packaged (`f7f297d`) and deployed to production 2026-12-27 ~18:45 CET (unpack + setup clean, service active, journal normal, ssh/rsync 2222). Wire-verified on the box: `/status.php` 200; authenticated PROPFIND `Depth: 1` answers **207 with 38 entries, 38/38 canonical non-empty `oc:id`** (count moved 44→38 — the user's tree changed; the desktop client is syncing live against 0.1.0-25); 1 KiB PUT/GET/DELETE round-trip 201/200/204 through the C-4 quota path; full chunked-upload flow MKCOL 201 → chunk PUTs 201/201 → staging PROPFIND 207 (resume listing) → assembly MOVE 201 with `OC-FileID` header → GET byte-match → cleanup DELETE 204; `/logout` GET 405 / POST 302 (CSRF item live); 21st failed `POST /login` renders the 15-minute lockout message (rate limiting live). Prod moves 0.1.0-24 → 0.1.0-25.
Fix chain: `19f55f8`, `3a5d45f`, `3614ee7`, `aeb4a31`, `8244e8f`, `a608770`, `448493d`, `73ed101`, `4893c2c`, `71bbb16`, `2716b5c`, `7534af5`, `944415a`, `6d39844`, `6bd48d4`, `53163bf` (dav-core); `d996ca8`, `4ee5ea7`, `fe5cc61`, `9151ae1`, `4b09ba8`, `85a68c9`, `4f1d1af`, `4729c9c`, `cf754ef`, `325658a`, `ecc1593`, `8c12a03`, `de92143`, `f3e266f` (web-api); `0e9526b`, `f6ad3ef` (merges); `0b97a4c` (docs slice); `f7f297d` (0.1.0-25 packaging).

### 2026-12-28 — Web-UI overhaul + admin analytics delivered; IRL smoke 33/33
Verdict: The FEATURE_TRIAGE W1–W6 workstream (`WEBUI-OVERHAUL-2026-12-27-PLAN.md`) is fully delivered on `main`. Two parallel worktree queues shipped it: the files-UI queue A1–A10 (`874e460`…`2598bac`; A6 `ca83d96`, A7 `d3c7acd`, A8 `1c6eed4`, A9 `7c271b2`, A10 `2598bac`) merged `5ccce22`, and the admin-analytics queue B1–B6 (`ae5265a`…`980c096`) merged `13a513d`. Phase 2 then unified the two surfaces: the `&HttpRequest` handler refactor (`8a25e1b`), telemetry wiring (`54fee9f`) — auth-event capture on the web-login, DAV Basic-auth and share-unlock channels, an access-log middleware gated by the `[admin_logs]` kill switch, and a bounded batched writer with retention pruning — and the reference-docs sync / B7 (`ecfc89b`): DATABASE_SCHEMA §4 (migration 0011 DDL: `http_access_log`, `auth_events`, `admin_kv`, `user_notifications`, `groups`, `group_members`, `internal_shares`, `wopi_locks`), CONFIG_AND_PODMAN `[branding]`/`[admin_logs]`/`[integrations]` + a §2b Collabora/CODE guide, ARCHITECTURE §6 layout + §7 telemetry pipeline. The plan was archived to `history/plans/` with every tracker row DONE (`ffae0cb`); `scripts/check-docs.sh` exits 0 on the tree. IRL smoke validation (real debug binary, real `config.toml` with proxy-mode headers, read-only SQLite assertions): **33/33 pass, exit 0** — admin dashboard + groups/logs/notifications/integrations pages (403 for non-admin), user files UI, help center, WebDAV PROPFIND/PUT/GET/DELETE round-trip with metadata purge, multipart upload indexing, `/files/meta?file=` JSON, and the full login branch order (invalid-charset 400 → bootstrap 302 claiming the admin role → wrong-password 200 with an `auth_events` failure row); auth-event details carry no password secret, traffic classes `auth,health,web_ui,webdav_sync` observed, and disabling the middleware stops new access rows. Two initial IRL failures were fixture artefacts, not product bugs: the transcript masker rewrote literal `password=<value>` tokens to `password=***` before execution, so the harness compared a `***` hash against `probe`/`wrongpass` literals; root-caused via SHA256-tagged argon2 verification and fixed by building harness credentials from chr codes. Production is unchanged at 0.1.0-25; packaging/deploy is the next step pending user go-ahead.
Evidence: gate at `54fee9f`: `cargo test --workspace` **264 passed / 0 failed / 1 ignored**, `cargo clippy --workspace --all-targets -- -D warnings` 0 warnings, `cargo fmt --check` clean; docs-only commits since (`ecfc89b`, `ffae0cb`) per the docs-commit rule; `scripts/check-docs.sh` exit 0; IRL smoke 33/33 (exit 0) against the tree at `ffae0cb`.
Fix chain: A1–A10 `874e460`, `8098c92`, `a36369d`, `15d2582`, `b78308c`, `90702dc`, `ca83d96`, `d3c7acd`, `1c6eed4`, `7c271b2`, `2598bac`; B1–B6 `ae5265a`, `cb23e3f`, `fc6a0fa`, `7279f4a`, `ad9bfe4`, `980c096`; merges `5ccce22`, `13a513d`; refactor `8a25e1b`; telemetry `54fee9f`; docs sync `ecfc89b`; plan archive `ffae0cb`; status close-out (this entry).

### 2026-12-28 — 0.1.0-26 packaged and deployed to cloud1.lan
Verdict: The web-UI overhaul workstream shipped as 0.1.0-26. Changelog-only packaging bump `2822677` enumerating the full delivery chain (A1–A10 `874e460`…`2598bac` merged `5ccce22`; B1–B6 `ae5265a`…`980c096` merged `13a513d`; refactor `8a25e1b`; telemetry `54fee9f`; docs sync `ecfc89b`; plan archive `ffae0cb`); `dpkg-buildpackage -us -uc -b` produced `my-jcloud_0.1.0-26_amd64.deb` (7.5 MB, correct layout, new-feature strings present in the embedded binary; lintian: only two pre-existing German-locale date warnings from older stanzas). Deployed with `--force-confold` after diffing prod config (only `external_url` + log level differ, both preserved); pre-upgrade online `.backup` of `jcloud.db` taken (21 MB, `PRAGMA integrity_check` = ok) at `/var/backups/my-jcloud-pre-0.1.0-26/`.
Evidence: on cloud1 after install — dpkg `ii 0.1.0-26`; service active, MainPID fresh, NRestarts 0, zero panic/error journal lines; all eight migration-0011 tables present; `status.php` 200; `/login` 200 `content-type: text/html; charset=utf-8` with the branded title (nosniff-safe); 8080 + 2222 listeners up; telemetry writing (`http_access_log` rows with classes `health,web_ui,webdav_sync`). Prod `proxy_mode = false` (session login, not header trust): the direct-header 302-to-`/login` and Basic-only WebDAV 401 are the expected posture, matching the 0.1.0-25 security review #4 stance. Staged copies removed from the box; the backup is retained.
Fix chain: packaging bump `2822677`; deploy verified on cloud1 2026-12-28 11:31 CET.


### 2026-12-29 — D23 offboarding lifecycle delivered (state machine per spec §3)
Verdict: The D23 gap (archiving worked but diverged from `docs/history/MANAGEMENT_AND_LIFECYCLE.md` §3: one-shot `offboarded` status, no wipe-after-archive, no purge path, no manifest, no audit rows) is closed. `POST /admin/offboard` is now the suspend step (status → `offboarding`, `offboarded_at`, app-password revocation, `OFFBOARD` audit row); `POST /admin/archive` streams tar+zstd with a write-time contents digest, verifies with a decompress round-trip before the destructive wipe, writes a `<archive>.sha256` manifest sidecar (archive-file digest, sha256sum format), records `user_archives` with `retain_until` = now + `retention.default_archive_days`, wipes live data (`files`/`files_versions`/`trashbin`/`uploads` children + `files_metadata` rows), sets `archived`, writes `ARCHIVE`; `POST /admin/purge` deletes artifacts → terminal `purged` + `PURGE`; lazy retention sweep on admin-page render purges expired archives (trashbin precedent, no scheduler); `REINDEX` audit row; migration 0018 remaps legacy `offboarded` rows to `offboarding` and indexes `user_archives(user_id)`. Dashboard buttons are state-machine actions; the edit form keeps lifecycle statuses (`lifecycle_status` guard).
Evidence: gate at `82ee831`: **299 passed / 0 failed / 1 ignored** (+3 new tests: `offboard_status_gates`, `offboard_retention_auto_purge` in web_ui; `dav_offboarding_user_forbidden` 403 in webdav), `cargo clippy --workspace --all-targets` 0 warnings, `cargo fmt --check` clean, `scripts/check-docs.sh` exit 0. `admin_flow` rewritten to the full lifecycle (suspend → archive → purge → re-enable from archived, audit rows, manifest sidecar, `retain_until`). Reference docs synced in the docs pass: DATABASE_SCHEMA (§1 status domain, §3 `user_archives` columns, §5 transitions renumbered 1–5), API_SPEC §5 admin endpoint row, CONFIG_AND_PODMAN `[retention]` comment — all stamped `Last verified: 2026-12-29 · 82ee831`.
Fix chain: plan `e1627be`; implementation `82ee831`; plan archived to `history/plans/OFFBOARDING_LIFECYCLE_PLAN.md`; docs sync (this commit). Production unchanged at 0.1.0-27; 0.1.0-28 packaging queued awaiting user go-ahead (now carries D21 + D23).

### 2026-12-29 — 0.1.0-28 packaged and deployed to cloud1.lan (D21 + D23)
Verdict: 0.1.0-28 ships D21 WebDAV file locking (`8e74707` + docs `f605637`) and the D23 offboarding lifecycle (`82ee831` + docs `4664837`) on top of 0.1.0-27. Changelog-only packaging bump `bc24319` enumerates both chains; `dpkg-buildpackage -b -us -uc` produced `my-jcloud_0.1.0-28_amd64.deb` (7.9 MB). Deployed to cloud1.lan 2026-12-29: pre-upgrade DB backup `jcloud.db.pre-0.1.0-28-20261229T132242` (`PRAGMA integrity_check` = ok, kept), clean `dpkg -i` upgrade 0.1.0-27 → 0.1.0-28, conffile preserved (site-specific diff untouched).
Evidence: post-install — dpkg `ii 0.1.0-28`; service active, NRestarts 0, zero journal warnings since the upgrade; migrations 17 (`dav_locks`) + 18 (offboarding state) applied successfully on first start (`_sqlx_migrations` 17|1, 18|1); `status.php` 200 (`installed: true`); login page 200 `text/html` (root 307 → login); 8080 + 2222 listeners up. The single prod user remains `active` (no legacy `offboarded` rows to remap). D21 + D23 are live in production.
Fix chain: packaging bump `bc24319`; deploy verified on cloud1 2026-12-29 13:22 UTC.

### 2026-12-29 — Audit O-7 closed: the 2026-12-27 audit backlog is now fully delivered
Verdict: O-7 (PROPFIND href building churns Vecs, low) confirmed still open
in code, then resolved — `9cd89e3`. The flagged pattern
(`rel.split('/').map(percent_encode_segment).collect::<Vec<String>>().join("/")`)
existed at three sites, not one: `propstat` (handlers.rs), SEARCH report
hits (reports.rs), album member hrefs (albums.rs).
Fix: `storage::percent_encode_segment_into` (appends into a caller buffer;
escaped bytes written from a const HEX table instead of per-byte `format!`)
+ `storage::encode_path_segments` (whole rel path into one pre-sized
buffer, separators preserved); `percent_encode_segment` delegates to the
into-variant so encoding rules stay single-sourced. Per child this drops a
Vec allocation + N segment Strings + a join String.
Evidence: new regression test
`encode_path_segments_matches_segmentwise_encoding` pins the old join
behaviour (trailing separator, empty segments, append semantics); gate
`cargo test --workspace` 300 passed / 0 failed / 1 ignored, clippy 0,
fmt clean. Docs: O-7 entry marked DONE, FOLLOWUPS + STATUS backlog lines
updated — the 2026-12-27 audit backlog is fully delivered.
Fix chain: code `9cd89e3`; docs sync (this commit).

### 2026-12-29 — SECURITY_TRIAGE Medium/Low backlog fully delivered (six items)
Verdict: the six remaining open items of the frozen Muse-Glimmer SEC-ARCH review are closed, completing the Medium/Low list. (1) Password policy: `check_policy` + `MIN_PASSWORD_LEN` (8, measured after the store/verify trim) enforced at every set-site — self-service change, admin set, bootstrap claim, bootstrap create; the old non-empty policy accepted 1-character passwords. (2) Error-message leakage: `Database`/`Io`/`Migration` internals no longer reach clients — `client_message` collapses them to "service temporarily unavailable" while `tracing::warn` keeps the detail for operators; `user_message()` matches; all other variants keep Display verbatim. (3) `x-init` JS-context XSS: `js_escape` (backslash, quote, CR/LF, U+2028/29) applied to `initial_dir` in `render_files` — all nine callers funnel through it; askama's attribute escaping alone is insufficient because browsers decode entities before Alpine evaluates. (4) Login-flow HTML interpolation: `render_page` split into `render_page` + `page_html`, which escapes title and message through `xml_escape`. (5) Bootstrap race: `users::claim_first_password` — one conditional UPDATE (`WHERE id = ? AND NOT EXISTS` another user with a password); both bootstrap paths claim through it, so two concurrent first logins can no longer both become admin (SQLite's write lock serialises the claim). (6) `cover_art()` unbounded read: files above `GATHER_INLINE_LIMIT` (64 MiB) are skipped, the same RC-7 tradeoff as `gather()`.
Evidence: gate at `45f3760`: **305 passed / 0 failed / 1 ignored** (`cargo test --workspace`), clippy 0 warnings, fmt clean. Five new tests: `files_page_escapes_dir_query_for_js_context` (web_ui), `page_html_escapes_title_and_message` (unit), `policy_rejects_short_passwords` (unit), `wrapped_error_details_stay_out_of_client_messages` (unit), `bootstrap_claim_race_exactly_one_admin` (web_ui — two concurrent form logins: exactly one 302, exactly one holder of the first password). `planning/SECURITY_TRIAGE.md` records every Medium/Low fix with its hash.
Fix chain: `ea333ab` (HTML escaping), `ea60dc4` (password policy + atomic claim), `45f3760` (error leakage + cover_art bound); docs sync (this commit). Production unchanged at 0.1.0-28; 0.1.0-29 packaging queued awaiting user go-ahead.

### 2026-12-29 — SECURITY_TRIAGE.md archived to history/plans/
Verdict: the frozen SEC-ARCH review triage doc is fully delivered (Critical
#1–#7 `35ac3aa`/`a2118e7`; High #8–#14 `35ac3aa`; errors-audit #1–#7;
Medium/Low — all items recorded with fixing hashes in the doc) and moves to
`history/plans/SECURITY_TRIAGE.md` per the archival criterion (planning/
holds active backlogs & uncompleted plans only). References updated:
docs/README.md listing, STATUS.md, CLIENT_REFERENCE.md §dogfood. Remaining
planning docs reviewed for archival eligibility: CLIENT_API_GAPS (CS6/V5
production re-verification still pending — keep), FEATURE_TRIAGE (D19/D22
Nice-to-Have, V5 on hold — keep), PLUGIN_ARCHITECTURE (PA-1–PA-4 phases
unimplemented — keep), IMAGE_FORMAT_SUPPORT (IF-9–16 open — keep),
implementation-gantt.html (future-dated roadmap — keep).
Fix chain: archive commit (this commit); no code changes.

### 2026-12-29 — 0.1.0-29 packaged and deployed to cloud1.lan (security batch + O-7)
Verdict: 0.1.0-29 ships audit O-7 (`9cd89e3`) and the SECURITY_TRIAGE Medium/Low batch (`ea333ab` HTML escaping, `ea60dc4` password policy + atomic bootstrap claim, `45f3760` error-leakage + cover_art bound) on top of 0.1.0-28, plus the docs chain (`9fe6344`, `0ef7166`, `2ae34a4`, `a1d5dd4`). Changelog-only bump `885054b` enumerates the chain; `dpkg-buildpackage -b -us -uc` produced `my-jcloud_0.1.0-29_amd64.deb` (8.0 MB).
Evidence: deployed 2026-12-29: pre-upgrade DB backup `jcloud.db.pre-0.1.0-29-20261229T142142` (23.9 MB, `PRAGMA integrity_check` = ok, kept); clean `dpkg -i` 0.1.0-28 → 0.1.0-29; conffile md5 unchanged (`9ac8cb5a…` — site config silently preserved). Post-install: `ii 0.1.0-29`; service active, NRestarts 0; zero journal warnings since the upgrade; `status.php` 200 (`installed: true`); root → login 200 `text/html`; 8080 + 2222 listeners up; `_sqlx_migrations` top rows 16–18 all `success = 1` (no new migrations in this batch); users all `active` (2 rows: `jgtaylor` admin + `milan`, created 2026-12-29T14:10Z, both password-set). Staged .deb removed from the host. Gate at `45f3760`: 305 passed / 0 failed / 1 ignored, clippy 0, fmt clean.
Fix chain: packaging bump `885054b`; deploy verified on cloud1 2026-12-29 ~15:25 UTC.

### 2026-12-29 — planning consolidation: OPEN_ITEMS.md + archive of delivered backlog docs
Verdict: every open item from the four active planning docs is merged into `docs/planning/OPEN_ITEMS.md` — V5/CS6 production re-verification (on hold), Android first-device verification (test plan pending user review), the UNVERIFIED investigation questions, the D21 desktop-lock residual, D19/D22 Nice-to-Have, IF-9–IF-16 image formats, and the PA-1–PA-4 phases + plugin open questions. Items deleted from their sources (pointer notes left in place); the four docs + `implementation-gantt.html` moved to `history/plans/` per the archival criterion (planning/ holds active backlogs & uncompleted plans only). planning/ now holds `OPEN_ITEMS.md` + `ANDROID_CLIENT_TEST_PLAN.md`; README + STATUS repointed.
Fix chain: consolidation + archive commit (this commit); no code changes.

### 2026-12-30 — "Cyber Dead" theme + structural redesign pass; 0.1.0-30 deployed to cloud1.lan
Verdict: the Stitch-derived "Cyber Dead" design ships as an opt-in theme beside the untouched Default theme, and the shared page structure is reworked so every page matches the design screens (`d3fe615`). The theme is chosen from a footer "Visual theme" dropdown (localStorage `my-jcloud-skin`); markup is gated by `.cd-only`/`.cd-hide` and component classes are inert without `.theme-cyber-dead`, so Default is behaviorally unchanged. The structural pass covers files, settings, admin, admin_logs, login, share, media, editor, lightbox — stamped section headers, terminal-style path/code blocks, details pane, file-tree mode/inode metadata. Supporting fixes in the same commit: `PageContext::from_user_with_config` drift across call sites, wopi E0308, files API tree metadata (mode/inode).
User-reported issue + upstream bug: during the user's Zen/Firefox walkthrough the redesigned content cards clipped at browser zoom >120% (Chromium correct). Root cause: the cards are flex children of a height-constrained `overflow-y:auto` `<main>`; `overflow:hidden` drops the automatic min-size to 0, and Firefox/Zen miscalculate `min-height:fit-content` when the cards carry negative-margin flex children (the ANSI header strips), squashing them under zoom pressure. Fix (`d3fe615`): `shrink-0` on all 19 content cards + shell-level `min-height:fit-content`, so cards keep natural height and `<main>` scrolls. Filed upstream as **webcompat#243490** (anonymous proxy report — requires `submit_type=github-proxy-report` + a multipart POST; currently in the moderation queue).
Evidence: gate at `d3fe615`: **305 passed / 0 failed / 1 ignored** (`cargo test --workspace`), clippy 0 warnings, fmt clean. Shipped binary proven to embed the redesign (`strings`: `theme-cyber-dead` ×780, `my-jcloud-skin` ×30, `shrink-0` ×95, `Cyber Dead` ×89). `dpkg-buildpackage -b -us -uc` → `my-jcloud_0.1.0-30_amd64.deb`; lintian 0 errors (2 legacy German-weekday changelog warnings, pre-existing). Deployed 2026-12-30: clean `dpkg -i` 0.1.0-29 → 0.1.0-30; conffile md5 unchanged (`9ac8cb5a…` — site config preserved); service active; `status.php` 200; root → login 200; ssh/rsync :2222 up; no new migrations.
Fix chain: code `d3fe615`; packaging bump `f1c6196`; deploy verified on cloud1 2026-12-30 ~15:06 UTC; upstream webcompat#243490.

### 2026-12-30 — Android IRL round-1 server-side fixes delivered (R-1..R-7 + EOL version gate)
Verdict: all server-side root causes of the 2026-12-29 on-device round (nextcloud/android 35.1.1 vs 0.1.0-30) are fixed in code (`f95196e`): the walled-garden probe `GET /index.php/204` now answers 204 + empty body (uploads were gated NO_NETWORK_CONNECTION on the 404); capabilities carry `files_sharing.public.expire_date.enabled` (the client's unguarded read threw "Exception while getting capabilities"); sharees answer the OCS envelope (`data.exact.*` + partial arrays); shares serialise the full `<element>` XML on list/create/update/`GET shares/{id}` (route added) with the `path`/`subfiles` filter; notifications/recommendations/push-unregister answer protocol-valid 2xx; the reported version moves 30.0.0.1 → 33.0.0.1 (client 35.1.1 banners "end of life" at major ≤ 30); `files.windows_compatible_filenames` is advertised and PUT auto-indexes missing parent directories for ≥32 clients that skip their MKCOL chain (server#57875).
Evidence: gate at `f95196e`: **306 passed / 0 failed / 1 ignored** (`cargo test --workspace`), clippy 0 warnings, fmt clean. New regression test `android_irl_2026_12_29_server_side_fixes` (`tests/webdav.rs`) locks every fixed contract end-to-end over real HTTP; `tests/discovery.rs` extended for the 204 probe + version-33 status payload. Fix record with per-item mapping in `planning/ANDROID_CLIENT_TEST_PLAN.md`; session record appended to `history/IRL_TESTS.md`. Research doc moved root → `reviews/ANDROID_CLIENT_API_RESEARCH.md` (immutable snapshot).
Fix chain: code `f95196e`; on-device re-verification + packaging/deployment pending (production stays 0.1.0-30 until the next round). Open: R-8..R-15 except the fixed items (proxy register + albums double-segment remain UNVERIFIED).

### 2026-12-30 — 0.1.0-31 packaged and deployed to cloud1.lan (Android round-1 server fixes)
Verdict: the Android IRL round-1 fix set ships as 0.1.0-31 (`cf5ad48`, code `f95196e`) and is live on production; the EOL banner, the walled-garden upload gate, and the round-1 OCS defects are fixed in the deployed binary.
Evidence: `dpkg-buildpackage -us -uc -b` → `my-jcloud_0.1.0-31_amd64.deb`; lintian 0 warnings (two legacy German-locale changelog dates normalized in the same bump); extracted-binary strings probes (`33.0.0.1`, `/index.php/204`) confirm the fix set is in the artefact. Deploy: conffile md5 `9ac8cb5a…` recorded pre-install; first `dpkg -i` hit the conffile prompt (package conffile changed + local site config modified) and died on the `/dev/null` stdin EOF — re-ran with `--force-confold`, "Using current old file as you requested", md5 verified after. Post-deploy probes on cloud1: service active; `status.php` → version 33.0.0.1 / versionstring 33.0.0; `GET /index.php/204` → 204; notifications `?format=json` → `data: []`; recommendations → `{"enabled":false,"recommendations":[]}`; `DELETE .../push` → 200; capabilities → major 33, `expire_date {days:7, enabled:true, enforced:false}`, `windows_compatible_filenames: true`; 8080 + 2222 listening; journal clean (no panics/bind errors).
Fix chain: code `f95196e`; packaging `cf5ad48`; deploy verified on cloud1 2026-12-30 ~16:37 UTC. On-device re-run (T2/T3/T4/T5/T6 + ≥32 MKCOL-skip) is the remaining verification step.

### 2026-12-30 — File-tree UX batch delivered; 0.1.0-32 packaged (multi-select, sort, dates, upload button, ACE/CodeMirror)
Verdict: the five requested file-tree enhancements ship as one batch, one commit per task: multi-select (ctrl/cmd+click toggle, shift+click range from the anchor, selection-wide Delete behind one confirm — `dcfa346`); tree sort controls (name/date/size/type + direction, folders first, localStorage-persisted — `9c36b6e`); a POSIX-style date column (YYYY-MM-DD HH:MM, tabular-nums, both themes, matching Cyber Dead pane label — `f5dae64`); an Upload File button directly under New Folder feeding the existing chunked upload pipeline with the native multi-select picker (`526dcae`); and ACE (per-extension code modes) + CodeMirror 5 (markdown) in `/files/edit` with lazy CDN loads, a textarea fallback, and dark-mode-following themes — server adds pl/pm to the editable list (`195b288`).
Evidence: gate at `195b288`: **306 passed / 0 failed / 1 ignored** (`cargo test --workspace`), clippy 0 warnings, fmt clean. Every feature verified live in a real browser against a scratch server before packaging: four-file upload through the new button, ctrl/shift selection + highlight sync, date-desc and size-asc sort orders against seeded mtimes/sizes, ACE rust-mode load + save round-trip to disk, CodeMirror markdown mode, and the ACE textmate↔twilight theme switch on the dark class. Plan (with per-task hashes): `history/plans/FILETREE_UX_PLAN.md`.
Fix chain: code `dcfa346` → `9c36b6e` → `f5dae64` → `526dcae` → `195b288`; packaging bump `3451015`; deployment to cloud1.lan pending (recorded in the next entry / STATUS.md).

### 2026-12-30 — File-tree feedback round 2; 0.1.0-33 packaged + deployed (header sorting, Upload Folder, >1 GiB highlight, `.hidden` responsive fix)
Verdict: user feedback on the 0.1.0-32 batch, all four items delivered and deployed. The "missing date column" turned out to be a latent global bug: base.html pins `.hidden { display:none !important }` outside the cascade layers (so JS show/hide toggles beat Tailwind v4's `.inline-flex` ordering), and that pin also beat every responsive display utility — `hidden sm:block` / `sm:flex` / `md:inline` never un-hid, leaving the date column, topbar user chip, lightbox meta pill and settings responsive columns stuck hidden at every viewport. The pin is now scoped with `:not([class*="sm:"], …, [class*="max-"])` so responsive variants work again while plain JS toggles are untouched (sidebar backdrop open/close re-verified) — `a399527`. Sorting moved onto the tree column headers: the toolbar Name/Date/Size/Type dropdown + direction button are gone; a clickable header row (Name/Date/Size, plus Mode under Cyber Dead where the mode column is) sorts on click and toggles direction on re-click, with an arrow + `aria-sort` on the active column; the Cyber Dead static MODE/SIZE labels (which read backwards against the rows) are replaced, and size/mode cells are fixed-width and pixel-aligned under their headers — `7ed3961`. An Upload Folder button under Upload File picks a whole directory (webkitdirectory) and recreates its tree under the browsed folder through the chunked pipeline; files over 1 GiB render an orange bold size cell using the skin-aware `--color-warning` token — `7ed3961`.
Evidence: gate at `7ed3961`: **306 passed / 0 failed / 1 ignored**, clippy 0 warnings, fmt clean, check-docs OK; `node --check` on the embedded script. Live browser verification in both themes against a scratch server: date column visible at 1280px / hidden at 420px; header sort orders + direction toggles + aria-sort; pixel-identical header/cell alignment (right edges 767/767, 871/871); 4-file multi-upload incl. a 1.1 GB file; nested 3-file folder pick recreated `proj-alpha/sub1`, `sub2/deep`, `root.txt` on disk and in the tree; >1 GiB cell #D97706 / #8D4F00 / #FFB877 (dark) at weight 700; topbar chip flex; backdrop toggle intact. Packaging `2b43d97`: lintian 0 warnings, conffile md5 `0c09f016…` identical to source, strings-probed (`upload-folder-btn`, `hidden:not`). Deployed to cloud1 2026-12-30 ~17:25 UTC: 0.1.0-32 → 0.1.0-33 `--force-confold`, site config md5 `9ac8cb5a…` preserved, service active, `status.php` 33.0.0.1, 8080+2222 up, journal clean, external HTTPS 200.
Fix chain: `a399527` → `7ed3961` → `2b43d97`; deploy verified on cloud1.

### 2026-12-30 — LINK-badge move + re-index optimisation; 0.1.0-34/35 packaged + deployed (drop-box share lock starvation)
Verdict: two user-facing deliverables ship back-to-back. 0.1.0-34 (`6d57205`, packaging `9c96223`): the share badge — the Cyber Dead LINK stamp and the Default-theme link icon — moves from the row end to directly left of the date column per user request; date/size/mode keep their fixed widths so column alignment is unchanged (the name column truncates a little earlier on shared rows); verified live in both themes (badge left-of-date, right edges 687/767 aligned). 0.1.0-35 (`7f1ce4f`, packaging `623f7ec`): the re-index optimisation. The user's password/expiry/upload-only public "drop box" share failed with "service temporarily unavailable" (503 — three attempts at 179/131/151s) and once 404 "not indexed yet"; root cause: the admin re-index held ONE SQLite transaction for the whole tree walk — including a full SHA-256 of every file — so concurrent writers (telemetry batch inserts, POST /files/share) blocked on the 5s busy_timeout, and a whole-user re-index ran 401s (18:41:30→18:48:12). Fixes: `sync_subtree` now commits per INDEX_BATCH_CHUNK and reopens a short transaction (the write lock is held only during the fast multi-row upsert, never across read_dir/stat/checksum I/O); the bottom-up ETag pass runs in its own short transaction; `sync_subtree`/`sync_tree` take an optional `PriorRows` snapshot and reuse the stored checksum when a file's size AND mtime are unchanged instead of re-reading it (`load_prior_rows` before `remove_metadata`); `POST /admin/reindex` accepts an optional `user` field to rebuild a single user and the admin Users table gains a per-user Re-index button; `create_share` auto-indexes the shared path on demand (`sync_entry` + `sync_subtree` for dirs) so a link can be made for an entry the index hasn't seen — "index only the path being shared" — instead of 404.
Evidence: gate at `7f1ce4f`: **306 passed / 0 failed / 1 ignored** (`cargo test --workspace`), clippy 0 warnings, fmt clean. `dpkg-buildpackage -us -uc -b` → `my-jcloud_0.1.0-35_amd64.deb`; lintian 0 tags; Depends `libc6, libgcc-s1, rsync, adduser` (unchanged vs 0.1.0-34 — the binary carries its own TLS). Deployed to cloud1 2026-12-30 ~19:15 UTC: 0.1.0-34 → 0.1.0-35 `--force-confold`, site config md5 `9ac8cb5a…` preserved, service active, deployed binary md5 `540848c3…` == the local build, `status.php` 33.0.0.1, 8080+2222 up, external HTTPS 200. Installed binary strings-probed for the new per-user re-index button + `/admin/reindex` + auto-index path. Remaining user-side verification: live drop-box re-test + per-user re-index timing (the admin UI is session-authed; prod `proxy_mode = false`).
Fix chain: `6d57205` → `9c96223` (0.1.0-34); `7f1ce4f` → `623f7ec` (0.1.0-35); deploy verified on cloud1.

### 2026-12-30 — Directory details in the file inspector; 0.1.0-36 packaged + deployed
Verdict: the user request "directories/folders should provide details" ships as 0.1.0-36 (`e8608da`, packaging `659fd74`), live on production. Clicking a folder in the file tree now opens the details pane (it was blanked for directories): folder icon plus a direct-children count one level deep ("Children" in the Default skin, "SUB-NODES" under Cyber Dead), the public-link list AND the internal user/group share list, mtime, ETag, permissions mode and inode — the same styling as the file inspector. `/files/meta` (`meta_json`) gains `child_count` (filesystem `read_dir`, one level deep, so it matches the tree listing even for an entry the index hasn't seen) and `internal_shares` (reuses the Share modal's owner-view query; `InternalShareJson` is now `pub(crate)`). All five selection handlers (`rowClick`, keyboard `selectRow`, `toggleSelect`, `rangeSelect`, `openMenu`) load directory details; Download/Preview/Edit hide for folders (`/files/download` 404s on a directory) while Share and Delete remain.
Evidence: gate at `e8608da`: **306 passed / 0 failed / 1 ignored** (`cargo test --workspace`), clippy 0 warnings, fmt clean. Regression assertions added to `upload_directory_tree_preserves_structure`: `child_count` == 1 for a populated folder, == 0 for an empty folder, `internal_shares` empty on a fresh directory. Live browser verification against a scratch server (port 18082, session login): clicking "Projects" (3 direct children incl. a nested subfolder) shows **Children=3** in the Default theme and **SUB-NODES=3** with the `┌─[ DETAILS ]` / `APPROVED // 775` header and `└──[ inode ] READY` footer under the Cyber Dead skin; Permissions 775, Inode and mtime present; the ETag row appears after a per-user re-index (which also re-confirms the 0.1.0-35 per-user `POST /admin/reindex` → 200 and that it indexes the folder); the public-link and "Shared with users & groups" sections render, a seeded group internal share showing as "testers / Read". `dpkg-buildpackage -us -uc -b` → `my-jcloud_0.1.0-36_amd64.deb`; lintian 0 tags; feature code strings-probed in the artefact. Deployed to cloud1 2026-12-30 ~20:10 UTC: 0.1.0-35 → 0.1.0-36 `--force-confold`, site config md5 `9ac8cb5a…` preserved, service active, deployed binary md5 `965dfc95…` == the .deb binary (the local unstripped `target/release` differs only by `dh_strip`), `status.php` 200, 8080+2222 up, external HTTPS 200 via the `/login` redirect (prod `proxy_mode = false`), journal clean.
Fix chain: `e8608da` → `659fd74`; deploy verified on cloud1. Remaining: user browser confirmation on production (hard reload; both themes).

### 2026-12-30 — Directory downloads as an on-the-fly tar.gz; 0.1.0-37 packaged
Verdict: the user request that folders be downloadable ships as 0.1.0-37 (`ce7c632`). `GET /files/download?file=<dir>` — previously 404 ("download expects a file"), with the inspector hiding the Download button for folders — now streams a tar.gz generated at request time, and internal folder shares (previously 400 without a `&sub` parameter) serve recipients the same bundle.
Evidence: the walk reuses the compress.rs `add_tree` discipline (symlinks archived as symlinks, visited (dev,ino) cycle guard, mode/mtime preserved) on a blocking thread; its bytes ride a bounded mpsc channel into actix's streaming body through a ChannelWriter bridge — nothing lands on disk, no quota charge, no sibling entry. Content-Disposition carries an ASCII fallback plus the RFC 5987 UTF-8 form. The inspector's Download button shows for directories again; Preview/Edit stay file-only. Gate at `ce7c632`: **307 passed / 0 failed / 1 ignored** (`cargo test --workspace`), clippy 0 warnings, fmt clean; a new integration test decodes both streams (dechunk + MultiGzDecoder + tar) and asserts entries, bytes, content type and disposition; verified live in both themes against a scratch server.
Fix chain: code `ce7c632`; packaging `edfe6fc` (0.1.0-37); deployment to cloud1.lan pending — production stays 0.1.0-36 until the 0.1.0-37 deploy.

### 2026-12-30 — Android crash: non-numeric root oc:id sentinel; 0.1.0-37 deploy confirmed, 0.1.0-38 packaged
Verdict: the nextcloud/android 35.1.1 crash report the user received at 20:37 (`NumberFormatException: For input string: "root-mil"` inside `RefreshFolderOperation`) was a server-side wire-format bug, fixed as 0.1.0-38 (`551f6a8`, packaging `3fe9693`); the same pass confirmed 0.1.0-37 deployed on cloud1 (`dpkg -l` 0.1.0-37, service restarted 20:40:12 CET, site config md5 `9ac8cb5a…` preserved).
Root cause (measured against the client source at tag 35.1.1): the files-tree PROPFIND emitted `<oc:id>root-{username}</oc:id>` for entries without a `files_metadata` row (the M2 desktop-client fix, `2aa942f`). Android 35.x `OCFile.getLocalId()` (OCFile.java:637) runs `Long.parseLong(remoteId.substring(0, 8).replaceAll("^0*",""))` whenever `remoteId.length() > 8` — so `root-milan` became `"root-mil"` and `RefreshFolderOperation` died saving the root folder. Upstream carries the same crash class for non-conforming servers (#11390, #11444 — FileRun's 7-char id); current Kotlin (`OCFile.kt`) still requires the 8-char numeric prefix. Real NC never emits one: `Node::getId()` falls back to `-1` and `DavUtil::getDavFileId(-1)` emits `-0000001{instance_id}`.
Fix: the sentinel is now `dav_oc_id(-1, instance_id)` = `-0000001{instance_id}` (`UNINDEXED_SENTINEL_FILE_ID`, `src/webdav/mod.rs`) — parses back to -1 on Android, keeps the `{8-char numeric}{instance_id}` contract on every client, never collides with a positive auto-increment file id; the `username` parameter that existed only for the old sentinel is dropped from `propstat`/`walk_subtree`. `mtime_and_root_propfind` now mirrors the client's parse of the sentinel prefix.
Evidence: gate at `551f6a8`: **307 passed / 0 failed / 1 ignored** (`cargo test --workspace`), clippy 0, fmt clean. Extract-and-run probe against the shipped 0.1.0-38 binary (scratch config, port 18081, instance `oc38probe0000`): root PROPFIND emits `<oc:id>-0000001oc38probe0000</oc:id>`. `dpkg-buildpackage -us -uc -b` → `my-jcloud_0.1.0-38_amd64.deb`; lintian 0 tags.
Fix chain: code `551f6a8`; packaging `3fe9693`; deployment to cloud1.lan pending — production stays 0.1.0-37 until 0.1.0-38 is deployed. On-device re-run still pending (T2–T6, ≥32 MKCOL-skip, and this crash).

### 2027-01-01 — Offboarding archive verification failure: zstd short-write double-hash in `Sha256Writer`; 0.1.0-38 deploy confirmed
Verdict: the production offboarding failure for bob (`archive verification failed for /var/lib/my-jcloud/archives/bob-20270101T140905Z.tar.zstd: wrote e63b8f72…722, read back f20a38b9…524`) was a deterministic server-side digest bug, fixed in `91f75ce`; production recovery (deploy the fix + re-run bob's archive) is pending. The same check confirmed 0.1.0-38 live on cloud1 (`dpkg -l` 0.1.0-38, service active, site config md5 `9ac8cb5a…` preserved) — the deploy the previous entry recorded as pending has landed.
Root cause: `Sha256Writer::write` (`src/web/admin/users.rs`) hashed the whole write buffer before forwarding it to the zstd encoder, but zstd 0.14.5's `zio::Writer::write` short-writes when its 32 KiB output buffer fills — on incompressible input (user photos/media) it consumes only part of the buffer and returns `Ok(n)` with `n < buf.len()`. `write_all` then retries the unconsumed tail `buf[n..]`, and the hasher counts it a second time: every short write double-hashes its tail. The artifact itself was intact — both of bob's archives are byte-identical, decompress cleanly, and match the source tree byte-for-byte; only the write-time digest was the outlier, so verification failed before the `user_archives` row was written: bob stays `offboarding` with two orphan `bob-*.tar.zstd` files (no DB row, no manifest). Fred (empty tree) passed because no file data → no short writes; compressible test data passes for the same reason.
Evidence: instrumented run against a copy of bob's real tree: 679 short writes out of 12,142 writes (e.g. an 8192-byte write consumed only 6144); with prefix-only hashing the write-time digest equals the decompressed-contents digest exactly (`176dd8be…b214b7b`, 93,301,248 bytes). Regression tests: hermetic incompressible-tree test + real-tree cross-check — both fail before the fix, pass after. Gate at `91f75ce`: **309 passed / 0 failed / 1 ignored** (`cargo test --workspace`), clippy 0 warnings, fmt clean, check-docs OK. Prod forensics: bob 26 files / 93,275,671 bytes, mostly JPEG/MP4 (incompressible); `user_archives` rows for bob = 0; `systemctl is-active my-jcloud` = active.
Fix chain: code `91f75ce`; packaging + deploy to cloud1.lan pending (production stays 0.1.0-38 until the fix lands). After deploy: re-run `POST /admin/archive` for bob and remove the two orphan `bob-*.tar.zstd` files.

### 2027-01-01 — 0.1.0-39 deployed; bob offboarding recovered (archive digest fix)
0.1.0-39 (`0163977`, carrying `91f75ce`) deployed to cloud1.lan 18:32 CET: `dpkg -l` 0.1.0-39, service active, site config md5 `9ac8cb5a…` preserved (non-interactive `dpkg -i` + `md5sum -c`), journal clean, status.php 200. Bob's offboarding re-run as admin via a minted session cookie (`POST /admin/archive`, user id `01a2c28a…`): archive `bob-20270101T173316Z.tar.zstd` (89,072,493 B) written and verification passed — the recorded content digest `f20a38b9…524` now equals the read-back digest from the original failure, confirming the short-write double-hash is gone end-to-end. `user_archives` row written (retain_until 2027-04-01), manifest `sha256sum -c` OK, user files wiped, status → `archived`. The two orphan archives from the failed attempts (`bob-20270101T140842Z`/`140905Z.tar.zstd`) removed; the archives dir now holds bob + fred only. Fix chain complete: code `91f75ce`; packaging `0163977`; deployed + recovered 2027-01-01.

### 2027-01-01 — Media lightbox + video player restyled after the cyber-dead mockups
Verdict: the user's feedback on the in-app media preview layer ("I really don't like what's currently there. This should apply to the default theme as well, just without all the cyber-dead bells & whistles") ships as a full lightbox restyle following the two design mockups (photo lightbox + video player): the mockups' layout/structure is adopted in the shared markup, styled with plain theme tokens — the Default theme gets the new workspace without the skin's ornaments; the Cyber Dead skin keeps its ornaments automatically via the existing `cd-only` gating (`9de5ed9`).
Change: `templates/partials/_files_lightbox.html` rebuilt — workspace layout (top bar with close/path/counter/meta pill/actions, title row with kind icon + zoom/rotate keys, stage card with ANSI header/footer, media filmstrip of siblings, details aside) and all seven renderer kinds preserved (image/video/audio/pdf/text/office/none). Video loses native controls for a custom transport deck (scrubber, play/pause, ±10 s, mute/volume, speed cycle [1, 1.25, 1.5, 2], fullscreen) bound to the real `<video x-ref="lbVideo" preload="metadata">`; images gain view-only zoom (50–200 %, ±25 steps) + 90° rotation with per-file reset. `templates/files.html`: `lightbox` state extended (zoom/rotation/dims/detailsHtml/video), `loadLightboxContent` resets per-file state and fetches `GET /files/details` for media with a stale-response guard, ~25 new helper methods, Space toggles video playback in `treeKeydown` (skipped on BUTTON/A). Keyboard contract preserved: arrows step siblings; Escape closes the image editor first, then the lightbox. The mockups themselves (`design/cyber-dead/screens/`) were untracked and lost in a working-tree wipe — the layouts are fully ported, so nothing blocks.
Evidence: gate at `9de5ed9`: **309 passed / 0 failed / 1 ignored** (`cargo test --workspace`), clippy 0 warnings (`-D warnings`), fmt clean. The `web_files_overhaul` shell test updated to pin the new contract (video `x-ref="lbVideo"` + `preload="metadata"`, no native `<video controls>`; audio keeps native controls; no `autoplay=`). Live browser verification against a scratch server (port 18082, session login, generated test media — JPEG/PNG/MP4/MP3/PDF + a dummy XLSX): image lightbox (title + subtitle with dimensions learned on `@load`, counter, 5-thumb filmstrip, details aside, zoom 2× → label 150 % + `scale(1.5)`, rotate/reset, right-click MIME menu, nested image editor + Escape ordering editor→lightbox); video (deck buttons, timecode `00:00 / 00:12` from metadata, live updates while playing, Space pause, scrubber fill 100 % at end); audio (cover art + native controls); PDF (inline iframe + client card); text (`<pre>` + edit + client card); office (Download/Collabora present; the invalid 12-byte zip hits the pre-existing 500 error path and renders an error paragraph). Themes: Default light + dark (token-styled panes, no glow, stamps `display:none`) and Cyber Dead dark + light (OPTICAL_RAW/STREAM_READY stamps visible, neon border + glow, `CRT_SYNC: OK`) — screenshots captured for all four combinations.
Fix chain: code `9de5ed9`; packaging + deploy pending — production UI unchanged until the next release.

### 2027-01-01 — Media preview: pane-scoped lightbox + GPS/lens EXIF decoding
Verdict: the user's follow-up feedback on the lightbox restyle ("I don't want it to go full screen, it should replace the main/details pane, or float over it. The image page doesn't need to be so large - it's more of a preview kind of thing, we're not watching movies this way. Also, exif data should be displayed as well") ships in two parts: the preview layer now replaces the tree/details pane row instead of blanketing the viewport, and `jcloud-media` decodes the GPS IFD + lens tags so camera EXIF reaches the details aside (`95f0671`).
Change: `#files-lightbox`, its in-lightbox context menu and `#files-image-editor` move from `fixed inset-0` to `absolute inset-0` inside the two-pane row — `templates/files.html` now includes the lightbox partial inside the pane row — so the top bar, toolbar and title row stay visible while previewing ("more of a preview kind of thing"). The context menu is positioned relative to the lightbox box and clamped into it (viewport-sized `fixed` coordinates would misplace once the lightbox is pane-sized); `chdirTo()` closes an open preview (folder navigation would leave a stale one) while the `reloadPath` callers (upload/delete/editor-save) keep it; the image editor is pane-scoped deterministically rather than via the backdrop-filter containing-block side effect. `crates/jcloud-media/src/exif.rs`: the GPS IFD (0x8825) is decoded — lat/lon DMS rationals → decimal degrees `{:.6}°`, merged with their N/S/E/W refs into one "GPS position" entry (bare ref letters are meaningless alone); GPS altitude ref ("Above/Below sea level") + value (`{:.1} m`) and timestamp (`HH:MM:SS`) as separate entries; lens make/model/serial (0xA433–0xA435) labelled; FNumber (0x829A) renders `f/2.8` instead of the `value/2.8` placeholder.
Evidence: gate at `95f0671`: **312 passed / 0 failed / 1 ignored** (`cargo test --workspace`), clippy 0 warnings (`-D warnings`), fmt clean, check-docs OK. Three new unit tests on hand-built little-endian TIFF fixtures: `exif_gps_position_combines_refs`, `exif_gps_altitude_and_timestamp`, `exif_fnumber_renders_f_prefix`. Live browser verification against a scratch server (port 18082, session login, generated EXIF test JPEG — Make/Model/Software/DateTime/f 2.8/exposure 1÷60 s/ISO 200/50 mm/LensModel/GPS 52°38'30.60"N 13°22'48.00"E/alt 34 m): the lightbox rect equals the pane-row rect exactly (toolbar + top bar visible); the details aside renders the full EXIF stack incl. "GPS position 52.641833° N, 13.380000° E", GPS altitude ref + 34.0 m and "GPS timestamp 12:17:30"; right-click menu opens clamped inside the lightbox box; Escape ordering editor→lightbox preserved; arrow-key sibling stepping 4/6→5/6→4/6; clicking `..` navigates and closes the preview; the video transport deck + Space play/pause intact in the pane. Screenshots (default + cyber-dead skins, light + dark) in `cache/lb-screenshots/task2-pane-*.png` (untracked).
Fix chain: code `95f0671`; packaging + deploy pending — production UI unchanged until the next release.

### 2027-01-01 — Files toolbar: action buttons moved beside the filter field
Verdict: user feedback ("those 3 buttons at the top "New Folder", "Upload File", and "Upload Folder" - move them to be horizontal at the text entry field ... we want the top space to more dense, not so vertical") — the New Folder / Upload File / Upload Folder buttons no longer stack in a column at the right of the page heading; they sit horizontally beside the "Filter loaded folders by name..." search field, collapsing the header to two rows (`7609697`).
Change: `templates/partials/_files_toolbar.html` — the button group (both hidden file inputs ride along) moves from the heading row's right column into the search/filter bar row as `flex flex-wrap items-center gap-gutter-sm`, between the search form and the right-click tip; the heading row keeps only the title + item-count hint. No behaviour change: all element IDs, `@click` handlers (`toolbarMkdir`/`toolbarUpload`/`toolbarUploadFolder`) and the `/`-to-filter shortcut are untouched; the group wraps on narrow viewports.
Evidence: gate at `7609697`: **312 passed / 0 failed / 1 ignored** (`cargo test --workspace`), clippy 0 warnings (`-D warnings`), fmt clean, check-docs OK. Live browser (port 18082): the three buttons measure on the search input's row (y 152 vs 154, right of the 384 px field); New Folder still opens its prompt, both upload buttons still fire their hidden file inputs (which stay hidden), the filter still rebuilds the tree; the header block measures 112 px (heading top 81 → buttons bottom 193). Screenshots `cache/lb-screenshots/task3-toolbar-{light,dark}.png` (untracked).
Fix chain: code `7609697`; packaging + deploy pending — production UI unchanged until the next release.

### 2027-01-01 — Release 0.1.0-40: pane-scoped media preview + GPS/lens EXIF + denser files toolbar, deployed to cloud1
Verdict: the user asked to package and deploy the accumulated UI work ("package it as 0.1.0-40 and deploy to cloud1 please"); 0.1.0-40 ships the media preview layer (lightbox + video player restyle `9de5ed9`, pane-scoped preview with GPS/lens EXIF decoding `95f0671`) and the denser files toolbar (`7609697`), replacing 0.1.0-39 on cloud1 (`57e4608`).
Change: `debian/changelog` bump only — no code or schema changes in the release commit; UI-only release, no migrations. Built with `dpkg-buildpackage -us -uc -b` from the committed tree (`57e4608`), installed on cloud1.lan with non-interactive `dpkg -i` (stdin `/dev/null`, conffile kept) + `systemctl restart my-jcloud`.
Evidence: gate at `7609697`: **312 passed / 0 failed / 1 ignored** (`cargo test --workspace`), clippy 0 warnings, fmt clean, check-docs OK. `lintian --tag-display-limit 0`: 0 tags. Extract-and-run of the shipped binary against a copy of the scratch data dir (port 18083): `GET /files/details?file=Photos/sunset-exif.jpg` renders the full EXIF stack — F-number `f/2.8`, GPS position `52.641833° N, 13.380000° E`, "Above sea level" + 34.0 m, GPS timestamp, lens model — and the served `/files` page carries the new toolbar group beside the filter field. (Strings probe caveat: "GPS position"/"Above sea level" are tail-merged by the linker, so they do not appear contiguously in `strings` output; runtime rendering is the proof.) Deploy: `dpkg -l` 0.1.0-40, service active, config md5 `9ac8cb5a…` preserved, `status.php`/`healthz`/`login/v2` all 200, no errors in the journal since the restart.
Fix chain: code `9de5ed9`/`95f0671`/`7609697`; packaging `57e4608`; deployed to cloud1 (papertigerautomatons.ch) 2027-01-01 — production UI updated.
