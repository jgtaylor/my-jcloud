# API Specification — my-jcloud

> **Status:** REFERENCE · edit in place, keep in sync with code.
> **Authoritative for:** every HTTP endpoint and its JSON/XML contract.
> **Last verified:** 2026-12-29 · commit `82ee831` (main; D23 — admin
> lifecycle endpoints `/admin/archive` + `/admin/purge` documented in §5).
> Previous: 2026-12-29 · `8e74707` (main; D21 — file
> locking: DAV `LOCK`/`UNLOCK` over both protocols, migration 0017, OCS
> `files.locking` capability).
> Previous: 2026-12-29 · `e2b8f6f` (D20 — activity feed: OCS v2
> `apps/activity/api/v2/activity` endpoints over `lifecycle_audit_log`
> file-event rows, migration 0016); 2026-12-29 · `188fc23` (D17 — file
> drop: upload-only public links, `POST /s/{token}/upload`, OCS
> `publicUpload`); `8f35384` (D16 —
> file versioning: DAV PUT
> overwrites snapshot to `files_versions/`, quota-charged, per-file +
> %-of-free-space retention, OCS v2 versions list/download/restore);
> `cd0775c` (D14 — MOVE/COPY honour `Overwrite: F` → 412 onto existing
> destinations); `136f8ae` (D13 — propstat emits `<oc:checksums>` +
> `d:quota-*`; `OC-Checksum` PUT header stored); `a15a03b` (D12);
> `1adb061` (D4 error-code alignment).

This document is the authoritative inventory of every HTTP surface `my-jcloud`
exposes, with request/response details for the endpoints that carry structured
(JSON) contracts. Protocol-level specs live in dedicated documents:

| Surface | Authoritative spec |
| --- | --- |
| WebDAV (files, uploads, trashbin) | §3 below + `docs/reference/ARCHITECTURE.md` §3 |
| OCS (capabilities, user) | §4 below |
| rsync-over-SSH | `docs/reference/SSH_RSYNC_SPEC.md` |
| SQLite schema | `docs/reference/DATABASE_SCHEMA.md` |

---

## 1. Conventions

### 1.1 Authentication

All authenticated endpoints accept **any** of the following channels
(resolved in this order):

1. **Proxy headers** — `Remote-User` + optional `Remote-Email` /
   `Remote-Groups`, trusted when `auth.proxy_mode = true` (Caddy + Authelia).
2. **Basic auth** — username + app password (Nextcloud clients). A successful
   verification refreshes the device row's `last_used_at` (throttled to at
   most one write per hour), which feeds the settings page's "Last Used"
   column. App passwords can be revoked or rotated in place from
   `GET /settings` (§5); a revoked/rotated token stops working immediately.
3. **Session cookie** — the HMAC-signed `jcloud_session` cookie issued by
   `POST /login` (web UI).

Unauthenticated **HTML** requests are redirected `302 → /login?redirect=<uri>`.
Unauthenticated **JSON** requests (see content negotiation) receive
`401 {"error": "...", "message": "..."}`.

### 1.2 Content negotiation (web UI)

The web UI forms post `application/x-www-form-urlencoded` and expect HTML
responses (redirects back to `/files`, error pages). The client-side file
browser instead sends `Accept: application/json`; **every mutating file
endpoint** then answers in JSON instead:

- Success: `200` with an endpoint-specific JSON body (documented per endpoint).
- Failure: `4xx`/`5xx` with `{"error": "<lowercase kind>", "message": "<human text>"}`
  (kinds and status codes in §6).

### 1.3 Paths

All file endpoints address entries by **relative path** inside the calling
user's jail (`<data_dir>/users/<username>/files/`). Query/form parameters are
percent-encoded; paths must not escape the jail (`../` → `404`/`400`).

---

## 2. Web UI file API (`/files/*`)

All endpoints below are part of the server-rendered UI *and* the JSON API.
The "JSON mode" column indicates whether an `Accept: application/json`
request changes the response (HTML forms are unaffected).

### 2.1 `GET /files` — HTML shell

Renders the All Files page (tree-view shell: navigation, quota widget, and the
Alpine.js `filesTree()` component). Query: `dir=<rel>` (optional) — the
client auto-expands the tree to this directory (deep links).

### 2.2 `GET /files/tree?dir=<rel>` — JSON directory listing (tree view)

One directory level. JSON mode: **always JSON**. `404` when `dir` does not
resolve to a directory.

```jsonc
{
  "entries": [
    {
      "name": "Docs",          // file name only
      "rel": "Docs",           // path relative to the user root
      "is_dir": true,
      "size": 0,               // bytes (0 for directories)
      "size_display": "1.2 MiB", // human-readable ("", dirs)
      "mtime": 1765990000,     // Unix seconds (filesystem mtime)
      "share_count": 2,        // public link shares on this file (0 for dirs)
      "media_kind": ""         // "image" | "video" | "audio" | "" (non-media)
    }
  ]
}
```

Ordering: directories first, then case-insensitive name order.

### 2.3 `GET /files/meta?file=<rel>` — JSON metadata (detail pane)

One entry (file or directory). JSON mode: **always JSON**. `404` when missing.

```jsonc
{
  "name": "note.md",
  "rel": "Docs/note.md",
  "parent_dir": "Docs",
  "is_dir": false,
  "mime": "text/markdown; charset=utf-8",
  "size": 42,
  "size_display": "42 B",
  "mtime": 1765990000,            // Unix seconds
  "mtime_iso": "2026-12-18T00:06:40Z",
  "etag": "\"1a2b3c...\"",        // null when not indexed
  "indexed": true,                // present in files_metadata
  "editable": true,               // text-ish MIME/extension
  "too_large": false,             // > EDIT_MAX_BYTES (2 MiB)
  "media_kind": "",               // "image" | "video" | "audio" | "" — drives the Preview button
  "mode": "0644",                 // permission octal
  "shares": [
    {
      "token": "AbC123",
      "url": "https://cloud.example.org/s/AbC123",
      "password_protected": true,
      "expires_at": "2026-12-31T23:59:59Z",  // null = no expiry
      "created_at": "2026-12-18T00:00:00Z",
      "download_count": 3
    }
  ]
}
```

### 2.4 `POST /files/upload` — multipart upload

`multipart/form-data` with fields in this wire order (the tree UI's
drag-and-drop uses exactly this):

1. `dir` — target directory (may be empty = user root).
2. Per **empty folder**: `dname` — a relative path of a folder to create
   (the client sends these first, for folders in a dropped tree that
   contain no files).
3. Per file: `file` (part with `filename=`) then `mtime` (Unix seconds;
   optional). `mtime` values are paired with files by wire order; inbound
   copies keep the source timestamp when provided.

**Folder trees:** a `file` part's *filename* may carry a relative path
(`filename="Photos/2024/beach.jpg"` — what the tree UI sends when a whole
folder is dropped). The server creates intermediate directories on demand,
indexes them (including `dname` empty folders), and reports the relative
paths in `saved`. Paths are sanitized: empty segments, `.` and `..` are
dropped (a `../x` cannot escape the user jail), `\` is normalized to `/`.
A plain filename (`filename="note.md"`) behaves exactly as a flat upload.

Side effects: quota delta accounting, `files_metadata` index rows,
parent-ETag propagation. JSON mode: `200 {"ok": true, "dir": "<dir>", "saved": ["<rel path>", ...]}`;
HTML mode: redirect to `/files?dir=<dir>`.

**Staging & failure semantics:** each incoming file is streamed to a
`<name>.<nanos>.part` staging file beside its destination (the first path
segment becomes a hidden directory, e.g. `.2025/`) and renamed into place
only after the whole request passes the final quota check — an over-quota or
failed upload leaves no partial state. The tree UI sends a drop as a
**sequence of chunked requests** (≤200 files and ≤1 GiB each, sequentially,
retrying a chunk once on network error/5xx — the commit is rename-based and
idempotent), so one stalled file cannot freeze a multi-gigabyte drop. If a
request dies mid-stream, its staging files and directories are deleted; the
commit likewise removes the staging directories its renames emptied, so a
successful upload leaves nothing behind. A server that dies mid-upload leaves
orphans behind, which a background sweep removes (at startup and every 6
hours): staging files older than 6 hours, plus empty hidden directories older
than that, with their index rows and quota.

### 2.5 `POST /files/mkdir` — create directory

Form: `dir` (parent, may be empty), `name` (new folder name).
JSON: `200 {"ok": true, "name": "<name>", "dir": "<dir>"}`.

### 2.6 `POST /files/rename` — rename an entry

Form: `dir` (the entry's parent), `from`, `to` — `from`/`to` must be single
names (no `/` or `.` segments; 400 otherwise). Renames on disk, removes the
old index row, re-indexes (a directory rename re-syncs the whole tree so
descendant rows follow), and propagates ancestor ETags. Quota untouched.
JSON: `200 {"ok": true, "from": "…", "to": "…", "rel": "<new rel path>"}`;
`404` when the source is missing, `409` when the target name exists.

### 2.7 `POST /files/delete` — delete (trashbin)

Form: `dir` (parent), `name`. Soft-deletes into the trashbin (quota
preserved; 30-day lazy purge per `retention.trashbin_retention_days`).
JSON: `200 {"ok": true, "name": "<name>", "trashed": true}`.

### 2.8 Trashbin management (`/files/trash*`)

The sidebar's Trashbin page (`GET /files/trash`, HTML) manages the user's
soft-deleted entries; the page itself loads data over the JSON variant:

- `GET /files/trash` with `Accept: application/json` — purges expired
  entries, then lists the rest, ordered by original path:
  `200 {"ok": true, "entries": [{"id": <int>, "name": "<basename>",
  "parent": "<dir of original path>", "original_path": "<rel>",
  "is_dir": <bool>, "size_bytes": <int>, "size_display": "<human>",
  "deleted_at": "<ISO>", "expires_at": "<ISO>"}],
  "retention_days": <int>}`. The page groups entries into a tree by
  `parent`; entries keep per-entry restore/purge actions.
- `POST /files/trash/restore` — form: `id`. Moves the entry back to its
  original path (parents created); `409` when that path is occupied again;
  `404` when the id is unknown. JSON: `200 {"ok": true, "id": <int>}`.
- `POST /files/trash/purge` — form: `id`. Permanently deletes one entry
  (frees its quota bytes). JSON: `200 {"ok": true, "id": <int>}`.
- `POST /files/trash/empty` — permanently deletes every entry (frees all
  remaining trash quota). JSON: `200 {"ok": true}`.

### 2.9 `GET|POST /files/edit` — in-browser preview (editor + media player)

- `GET /files/edit?file=<rel>` — preview page. Text files (text-ish
  MIME/extension, ≤ 2 MiB) open the editor; **media files** open an HTML5
  viewer: images render inline, video/audio render `<video controls>` /
  `<audio controls preload="metadata">` (never autoplay). Media kinds come
  from MIME prefixes (`image/`, `video/`, `audio/`) plus a curated extension
  fallback (mkv, webm, m4a, flac, opus, …) covering everything major
  browsers play natively. Oversized binaries and missing files render the
  `Cannot edit this file` banner as before.
- `POST /files/edit` — form: `file`, `content`. Rewrites the file and
  refreshes its ETag (and parents) via the same sync path as uploads.
  JSON: `200 {"ok": true, "size": <bytes>}`; HTML: editor page with a
  "saved" banner. `404` when the file is missing.

### 2.10 `POST /files/share` — create public link

Form: `file` (must be indexed), optional `password` (Argon2id-hashed),
optional `expires` (`YYYY-MM-DD`, end-of-day UTC).
JSON: `200 {"ok": true, "token": "<token>", "url": "<external_url>/s/<token>"}`.

### 2.11 `POST /files/share-delete` — revoke one share

Form: `token`. `404` when the token is unknown. JSON: `200 {"ok": true}`.

### 2.12 `POST /files/share-dismiss` — drop the "shared with me" notice

Form: `dir`. HTML/JSON both `200`.

### 2.13 `GET /files/download?file=<rel>` — download

Streams the file with `Content-Disposition: attachment`, ETag, and
byte-range support (`Range`, 206/216/416). Pass `inline=1` to serve it
in place (`Content-Disposition: inline`) — used by the media viewer's
`<img>`/`<video>`/`<audio>` sources; range requests keep video/audio
seeking working.

### 2.14 `GET /files/thumb?file=<rel>&w=<px>` — cached thumbnail

Returns a cached JPEG thumbnail (`image/jpeg`, with `ETag`; `If-None-Match`
revalidation gets 304). `w` is the target width in pixels. Media handling:
images are decoded/resized directly; **video files** get one representative
frame via the system `ffmpeg` (seek point from the parsed `Duration`
metadata; absent ffmpeg degrades to a placeholder); **SVGs** are rasterized
with `resvg`. `404` for missing files, directories, non-media types, and
audio without cover art — the UI hides the image and falls back to the
download URL. The cached copy is
validated before the source file is read, so a repeat request never re-reads
the original. Caches are per user: `<data_dir>/users/<username>/thumbs/`
(the legacy shared `<data_dir>/thumbs/` tree migrates lazily on first
request — one rename per user; the 30-day startup sweep prunes both trees).

### 2.15 `GET /index.php/core/preview?fileId=<id>&x=<px>&y=<px>` — Nextcloud core preview

The same cached JPEG pipeline as `/files/thumb` (including video frames via
ffmpeg and SVG rasterization), addressed by `oc:fileid` instead of a path
(the iOS Photos grid). `x`/`y` default to 1024; the larger dimension is used
as the target width (clamped 16–1024). `400` without `fileId`, `404` for
unknown ids or non-previewable types.

### 2.16 `GET /files/details?file=<rel>` — details-pane fragment

HTML fragment backing the file browser's details pane
(`src/web/files/media.rs::details_fragment`): name, MIME, size, mtime,
permission octal, a `/files/thumb` link for image/audio kinds, and the
gathered media-metadata rows (EXIF/ID3/BMFF/EBML via `jcloud-media`, cached
under the user's own `<data_dir>/users/<username>/thumbs/gather/` keyed by
mtime+size). `400` without `file`; `404` for a
missing path or a directory ("details expect a file").

---

## 3. Public shares (`/s/*`)

Shares created via `POST /files/share` may point at a file or a folder. The
filesystem is the source of truth: a share that resolves to a directory
renders the folder listing; otherwise the single-file card is shown.

| Endpoint | Purpose |
| --- | --- |
| `GET /s/{token}` | Share landing page. File shares: password form when protected, download button otherwise (expiry/download-count shown). Folder shares: unlocked — server-rendered top-level listing, one "Download Folder (ZIP)" button; protected — password form. Upload-only (file-drop) shares render an upload form instead of any listing. |
| `POST /s/{token}` | Folder-share unlock: urlencoded `password=` form field. On success the listing renders and an HttpOnly `mj_share_<token>` cookie is set (scoped to `Path=/s/<token>`) so later child requests stay unlocked. Wrong password re-shows the form. |
| `GET /s/{token}?password=<pw>` | File/folder unlock via query; sets the same unlock cookie when the share is protected. |
| `GET /s/{token}/children?dir=<rel>` | One directory level of a folder share as an HTML fragment (folder page lazy-loads each subfolder into it). Empty `dir` = the share root. Jail-contained; 400 when `dir` is not a directory. |
| `GET/POST /s/{token}/download` | File shares stream their single file (ranges supported; 403 password required). Folder shares stream the file at `?path=<rel-within-the-share>` (jail-contained, 400 when the path is a folder); without `path` the browser is redirected (302) to the listing. Password: `?password=`, POST body, or the unlock cookie. |
| `GET /s/{token}/download.zip` | Folder shares only: the whole tree as a STORE-only zip, streamed (zip64 when needed, symlinks skipped). 400 for file shares; 403/410 as above. |
| `POST /s/{token}/upload` | Upload-only (file-drop) shares: anonymous multipart upload (`file` field; a client `dir` field is ignored — the write target is pinned to the drop folder). Bytes stage through the owner's scratch dir, are quota-checked and committed against the owner's tree/quota (folder share → into the shared folder; file share → next to it). 403 unless the share is upload-only; 410 when expired; 403 while a password share is still locked (unlock via the landing-page cookie or `?password=`, not the multipart body). |

A download (root file, child file, or folder zip) increments the share's
`download_count`. Expired shares are `410 Gone` everywhere. Upload-only
shares (`public_shares.upload_only`, migration 0015, D17 `188fc23`) refuse
`/children` (message fragment), `/download` and `/download.zip` with 403 —
the existing contents stay hidden; only uploads are accepted.

## 4. WebDAV, OCS, discovery, Login Flow

- `GET /healthz` — health probe (database connectivity): `200
  {"status":"ok"}` or `503 {"status":"degraded"}`; backs the container
  `HEALTHCHECK` (`src/api/status.rs`).
- `GET /status.php` — installation status (`installed=true`).
- `/remote.php/dav/files/{username}/**` — files tree (PROPFIND/GET/PUT/HEAD/
  DELETE/MKCOL/MOVE/COPY/LOCK/UNLOCK/POST file-moves, ranges,
  `If`/`If-Match`/`If-None-Match`, ETag + `oc:fileid` properties). Propstat
  also emits
  `<oc:checksums>` (content `SHA256:<hex>`, omitted when not indexed) and
  `d:quota-used-bytes`/`d:quota-available-bytes` (unlimited = `-3`); a
  client `OC-Checksum` PUT header is stored verbatim (D13, `136f8ae`).
  MOVE/COPY honour the sabre `Overwrite` header: `Overwrite: F` onto an
  existing destination answers 412; absence or any other value overwrites
  (lenient parse — a deliberate deviation from sabre's 400 so a malformed
  header cannot wedge a sync client), and the replaced destination's bytes
  leave `used_bytes` before the new subtree is charged (D14, `cd0775c`).
  GET additionally accepts
  a stateless `nc-token` query token for headerless players (see
  `docs/reference/CLIENT_REFERENCE.md` §10.1): the token is verified
  against the `files_metadata` index, so a tokenized direct URL requires
  the file to be indexed — an existing-but-unindexed file answers 403
  (C-8; normal flows always index before issuing a token).
  Advisory file locking (D21, `8e74707`): `LOCK`/`UNLOCK` on the files tree —
  one active lock per file (`dav_locks`, migration 0017), enforced on
  PUT/DELETE/MOVE/COPY as 423 (`Locked`). Two protocols share the
  endpoints: the `X-User-Lock` app protocol (desktop/iOS files_lock parity —
  responses carry `nc:lock*` properties, 423 + the existing lock's
  properties when a user lock blocks another client) and classic RFC 4918
  (`Lock-Timeout` parsing; `If` lock-token conditionals — bare `<token>` or
  `(<token>)` — refresh on a match, 412 on a stale token; `d:lockdiscovery`
  responses). A user lock blocks non-owners, an app lock blocks everyone,
  token locks never block. `[server].lock_timeout_minutes` (default -1 =
  never expire) sets the default lifetime; capabilities advertise
  `files.locking` = `1.0`.
- `/` and `/remote.php/dav[/files[/]]` — DAV-root discovery anchors: DAV
  methods answer as the authenticated user's files root (anonymous → 401 +
  Basic challenge, so clients prompt); `GET /` keeps 307-redirecting to
  `/files` for the web UI. KIO mounts `webdav://host/` by PROPFINDing `/`
  exactly, with no Nextcloud path discovery of its own.
- **SEARCH** (`d:searchrequest/d:basicsearch`, RFC 5323) and **REPORT**
  (`oc:search-files`, `oc:filter-files`) are answered from the
  `files_metadata` index by `src/webdav/reports.rs` (CS1): `d:like` on
  displayname, `d:eq` on `oc:fileid`, scope `d:href` + `d:depth`,
  `d:limit`/`d:nresults` (cap 500); media search (`d:like` on
  `d:getcontenttype` such as `image/%`/`video/%`, OR-ed, with date bounds
  — `d:lt`/`d:lte`/`d:gt`/`d:gte` — compared inclusively against the
  `files_metadata.mtime` epoch) — `oc:search-files` takes
  `oc:pattern`/`oc:limit`/`oc:offset`. Responses are 207 `d:multistatus`
  rendered from index rows; every hit carries `nc:has-preview`,
  `nc:upload_time` (epoch) and `nc:metadata-files-live-photo` (same-stem
  `.mov` sidecar of an image hit — HEIC live photos; the iOS client hides
  the MOV and surfaces the video) (CS1 follow-up, `103b42f`).
  Malformed/empty bodies answer 400.
- **PROPPATCH** (`src/webdav/proppatch.rs`, CS2) toggles `oc:favorite`
  (`<d:set>`/`<d:remove>`) on indexed files; other properties answer
  403 in their own propstat, unknown paths 404. `propstat` emits
  `<oc:favorite>`, and REPORT `oc:filter-files` with
  `<oc:favorite>1</oc:favorite>` lists only favorites (migration 0005).
- **Storage catch-all:** PROPFIND/PUT/DELETE/MKCOL/MOVE/COPY/OPTIONS/HEAD/GET on
  any unmatched path resolve into the authenticated user's files tree, so a
  client mounted at `webdav://host/` can act on children against that base
  (a stock Nextcloud folds them into the DAV root the same way). Other
  methods on unknown paths keep the default empty 404. API prefixes are
  never storage paths: unknown `ocs/` URLs answer the OCS 404 envelope
  (`<status>failed</status>`, `<statuscode>404</statuscode>`) for any
  method, and unknown `index.php/` / `apps/` / `core/` URLs a plain empty
  404 (CS5).
- `/index.php/avatar/{user}/{size}`, legacy `/avatar/{user}/{size}`, and
  `/remote.php/dav/avatars/{user}/{size}` (the iOS share-sheet shape) —
  generated initials-on-color PNG avatars (CS3), public, size clamped
  16–1024 (smaller clamps up, larger clamps down so a crafted URL cannot
  allocate an unbounded image), strong ETag + 304, unknown user 404.
- `/ocs/v2.php/apps/dashboard/api/v1/widgets` and `.../widget-items` —
  protocol-valid empty data (CS4); unknown `/ocs/{v1,v2}.php/apps/...`
  routes answer the OCS 404 envelope.
- `/ocs/v2.php/search/providers` and
  `/ocs/v2.php/search/providers/files/search?term=&limit=&cursor=` —
  unified search over `files_metadata` (CS4), `NKSearchResult`-shaped
  JSON entries.
- `/remote.php/dav/uploads/{username}/{upload_id}/**` — chunked-upload
  protocol (OCA `X-OC-File-Id`, `OC-Total-Length` quota pre-check).
- `/remote.php/dav/trashbin/{username}/**` — trashbin listing/restore/delete,
  including the `trash/` collection and `trash/<id>` entry forms.
- `/remote.php/dav/photos/{username}[/sharedalbums|places]` — Photos DAV
  collections answer an empty 207 multistatus (the iOS app degrades
  gracefully instead of a 404).
- `/remote.php/dav/photos/{username}/albums/**` — DB-backed albums
  (migration 0008; albums are views — the bytes stay in the files tree):
  PROPFIND lists the albums collection and each album's members;
  MKCOL/MOVE/DELETE create, rename/merge, and delete albums; COPY into
  an album adds a member (201 new, 204 already a member); DELETE on a
  member URL removes the membership (204; the member resolves by exact
  rel_path or basename, so the client's flat album view works).
- `/ocs/v1.php|v2.php/cloud/capabilities` — OCS envelope, `OCS-APIRequest`
  enforcement (412), capabilities ETag/304. `data` carries a `version`
  object (`string`/`major`/`minor`/`micro`) alongside `capabilities` —
  NextcloudKit's decoder requires both. `capabilities` carries a
  `files_sharing` block (`api_enabled`, public-link config) in both the
  XML and JSON payloads so clients unlock the share sheet (CS7,
  `103b42f`). The `files` block also carries `locking` = `"1.0"` and
  `api-feature-lock-type` = true (D21, `8e74707`): the desktop client
  gates its lock/unlock menu on `files.locking` >= "1.0", and
  NextcloudKit decodes it into `filesLockVersion` (the iOS lock menu
  needs it non-empty).
- `/ocs/v2.php/apps/files/api/v1/versions` (`GET`) + `.../versions/download`
  + `.../versions/restore` (`GET`/`POST`, `path` + `version` query params) —
  file versioning (D16, `8f35384`): every DAV PUT overwrite of a non-empty
  file snapshots the displaced bytes to `<data>/users/<user>/files_versions/`
  (migration 0014) and charges them to quota; retention keeps the newest
  `retention.versions_per_file` (30) per file and caps total version bytes
  at `retention.versions_space_percent` (50) of free space, evicting
  oldest-first. `list` answers the OCS envelope with `{filename, version,
  mtime, filesize}` entries (newest first; `version`/`mtime` are the
  snapshot-time epoch); `download` streams one version's bytes; `restore`
  copies a version back over the live path — the live file's current bytes
  become a new snapshot first, and the operation is quota-neutral (the
  version's bytes were already charged). `?format=json` negotiates the
  JSON envelope like the other OCS surfaces.
- `/ocs/v2.php/apps/files/api/v1/directEditing` (`GET`) +
  `.../directEditing/open` + `.../directEditing/create` (`POST`, `path`
  query param) — the iOS "Text" settings row surface (CS8/D31,
  `103b42f`): GET returns the editor/creator capabilities (editor
  `text`, creator `markdown`, mimetypes shared with the web UI); POST
  open returns the `/files/edit?file=` editor URL for an existing path;
  POST create makes an empty file (idempotent) and indexes it. Unknown
  editor/creator ids answer 404.
- `/ocs/v2.php/apps/files_sharing/api/v1/shares` (`GET`/`POST`),
  `/shares/{id}` (`PUT`/`DELETE`), `/sharees` (`GET`) — public-link share
  management for the iOS share sheet (CS9, `103b42f`), over
  `public_shares` keyed by the numeric `seq` id (migration 0007). POST
  form fields are camelCase (`path`, `shareType`, `password`,
  `expireDate`, `publicUpload`); the share JSON reports `public_upload`
  (D17, `188fc23`); PUT sets or removes attributes (an empty `password`
  or `expireDate` clears that column; `publicUpload` sets/clears the
  file-drop flag; absent fields are left untouched);
  DELETE revokes the share (second DELETE → 404). User/group share types
  answer an OCS error (not supported server-side).
- `/ocs/v2.php/apps/notifications/api/v2/push` (`POST`/`PUT`) — stub
  answering protocol-valid empty OCS data (no push backend).
- `/ocs/v2.php/apps/activity/api/v2/activity` (bare) and
  `/ocs/v2.php/apps/activity/api/v2/activity/{tail}` (`GET`) — the
  activity feed (D20, `e2b8f6f`), served from file-event rows in
  `lifecycle_audit_log` (migration 0016 adds indexed `object_type`/
  `object_id`/`object_name`). Tails: `filters` (the filter menu),
  `filter` (per-file history via `object_type`/`object_id` query
  params), or a filter name (`all`, `self`, `by` + `user`, `files`,
  `files_favorites`, `files_sharing`); the bare path is the global
  feed. OCS JSON envelope; items carry `activity_id`, integer
  unix-second `timestamp`, `type` (`file_created`/`file_changed`/
  `file_deleted`/`file_renamed`/`file_restored`/`file_shared`),
  `subject`/`subject_rich`/`message`/`message_rich`, `object_type`,
  `object_id` and `metadata`; `previews` is always an empty array
  (icon fallback client-side) although capabilities advertise
  `activity.apiv2 = ["filters", "previews", "rich-strings"]`. The page's
  lowest `activity_id` is returned in the `X-Activity-Last-Given`
  response header and fed back as `?since=` for older history; an empty
  feed answers 200 with empty data. Authenticated like other OCS calls
  (Basic/app-password or proxy headers).
- `/ocs/v1.php|v2.php/cloud/user` — the authenticated user's profile (OCS
  envelope). Wire format negotiated exactly like the real server
  (`IRequest::getFormat`): `?format=json|xml` wins, else the first
  `application/<suffix>` entry of the `Accept` header, else XML. The JSON
  payload carries what NextcloudKit's `getUserProfile(json:)` decodes
  (`display-name`, `id`, `email`, `enabled`, `groups`, `language`,
  `timezone`, `additional_mail` — an array — and the quota keys
  `free`/`used`/`total`/`relative`/`quota`) — the official mobile clients
  send `Accept: application/json` and parse the body as JSON unconditionally.
  `language`/`timezone` are always present (empty string when unset);
  `additional_mail` is omitted when empty (XML mirrors the `groups`
  `<element>` pattern). Settable by the user via
  `POST /settings/profile`.
- `/ocs/v1.php|v2.php/cloud/users/{user_id}` — per-user metadata (same
  profile shape); the official clients call it right after login to refresh
  the stored profile. Visibility mirrors the real server: admins read any
  row, everyone else only their own (404 otherwise).
- `POST /index.php/login/v2` + `/poll` — Nextcloud Login Flow v2 (app
  password minting); the browser approval step works with SSO headers *or*
  the local session cookie.

## 5. Login, settings, admin (HTML forms)

| Endpoint | Purpose |
| --- | --- |
| `GET/POST /login`, `GET /logout` | Local login page (bootstrap admin creation while no password exists) / sign-out. |
| `GET /settings` | Profile, app passwords, SSH keys, password + display-name/email forms, and "My Public Share Links" (the viewer's own shares: item, password state, expiry, downloads, link, revoke). |
| `POST /settings/password` | Change own password (current required when one exists). |
| `POST /settings/profile` | Edit own display name / email (uniqueness-checked, audited `USER_EDIT`). |
| `POST /settings/app-password`, `/settings/ssh-key`, `/settings/ssh-key-delete` | Credential management. |
| `POST /settings/app-password-delete`, `/settings/app-password-rotate` | Revoke one device's app password, or rotate it in place (fresh token shown once in the token banner; the old token stops working at once; the row keeps its name/creation time). Both scoped to the authenticated user — a foreign id 404s. |
| `POST /settings/share-delete` | Revoke one of the viewer's own shares by `token` (owner-scoped; re-renders settings with a confirmation). |
| `GET /admin`, `GET/POST /admin/edit?id=<uuid>` | Admin console (user lifecycle + "Public Share Links" panel: every share across all users with owner, item, password state, expiry, downloads, link, revoke); per-user edit form. |
| `POST /admin/user`, `/admin/offboard`, `/admin/onboard`, `/admin/archive`, `/admin/purge`, `/admin/reindex`, `/admin/password` | User lifecycle state machine (offboard = suspend → `offboarding`; archive = verified archive + wipe → `archived`; purge = delete archive artifacts → `purged`; onboard re-enables `offboarding`/`archived`), re-index (public shares survive — re-pointed at the rebuilt index rows), password set/reset. Every transition writes an `OFFBOARD`/`ARCHIVE`/`PURGE`/`REINDEX` audit row. |
| `POST /admin/share-delete` | Revoke any user's share by `token` (admin-only; re-renders the dashboard with a confirmation). |

## 6. Error shapes

JSON failures (any JSON-mode endpoint):

```jsonc
{ "error": "not found", "message": "not found: 'Nope' is not a directory" }
```

`error` is a short lowercase kind, `message` is the full human-readable text
(safe to display). Kind → HTTP status mapping:

| Kind | Status |
| --- | --- |
| `not found` | 404 |
| `gone` | 410 |
| `bad request` | 400 |
| `unauthorized` | 401 |
| `forbidden` | 403 |
| `method not allowed` | 405 |
| `conflict` | 409 |
| `precondition failed` | 412 |
| `payload too large` | 413 |
| `unsupported media type` | 415 |
| `not implemented` | 501 |
| `insufficient storage` | 507 |
| `internal server error` / `configuration error` | 500 |
| `service temporarily unavailable` (db/i-o) | 503 |

## 7. Testing hooks

`scripts/run-test-env.sh` launches an isolated instance (own data dir, port
8081). The integration harness in `tests/web_ui.rs` builds the same `App`
against a temp data dir and drives endpoints over raw TCP with the same
headers/JSON contracts documented above.