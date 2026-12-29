# SQLite Database Schema (`docs/reference/DATABASE_SCHEMA.md`)

> **Status:** REFERENCE · edit in place, keep in sync with code.
> **Authoritative for:** the SQLite schema — tables, indexes, migration order.
> **Last verified:** 2026-12-29 · commit `82ee831` (main; D23 — offboarding
> lifecycle state machine: `users.status` domain, `user_archives` checksum +
> retention columns, §5 transitions).
> Previous: 2026-12-29 · `8e74707` (main; D21 — migration
> 0017 adds `dav_locks` + `idx_dav_locks_owner`, documented in §4).
> Previous: 2026-12-29 · `e2b8f6f` (D20 — migration 0016 adds the
> activity-feed columns/indexes on `lifecycle_audit_log`, documented in
> §4); 2026-12-29 · `136f8ae` (D13 — migration 0013 adds
> `files_metadata.checksum`, documented in §2); 2026-12-28 · `54fee9f`
> (web-UI overhaul — migration 0011
> tables documented in §4; new cascade targets added to §5); `944415a` +
> `6d39844` (hardening batch 2 — migration 0009 drops two shadowed indexes;
> migration 0010 adds `idx_files_search_sort` backing the SEARCH ORDER BY).
> Earlier: `adee3a5` (main; F-2 photos albums — `photos_albums` /
> `photos_album_members`, FK cascades, reindex snapshot/restore).

## 1. Connection & Engine Configuration
`my-jcloud` uses **SQLite** via **`sqlx` `0.9.1`** with embedded migrations (`sqlx::migrate!("./migrations")`).

At startup, the connection pool (`SqlitePoolOptions`) executes the following pragmas on every connection:
- `PRAGMA journal_mode = WAL;` (Concurrent reads during WebDAV/Rsync writes)
- `PRAGMA synchronous = NORMAL;` (Safe durability with high write throughput)
- `PRAGMA foreign_keys = ON;` (Enforce cascading deletes on user purge)
- `PRAGMA busy_timeout = 5000;` (Prevent `SQLITE_BUSY` errors during heavy rsync reconciliation)

### SQLx `0.9.x` Implementation Note
- Raw schema/pragma execution uses `sqlx::raw_sql("<SQL>").execute(&pool).await?`.
- All timestamps are stored as **ISO-8601 UTC strings** (`TEXT`, e.g., `2026-12-13T18:30:00Z`).
- Primary keys use **UUIDv7** (`TEXT`) for sortable, collision-free IDs, except `files_metadata.file_id` which uses `INTEGER PRIMARY KEY AUTOINCREMENT` to satisfy Nextcloud's numeric `oc:fileid` XML requirement.

---

## 2. Core Tables

### `users`
Tracks user accounts, Reverse-Proxy/Authelia identity mapping, local login
passwords (Authelia-less fallback auth), lifecycle states, and storage quotas.

```sql
CREATE TABLE users (
    id TEXT PRIMARY KEY,                     -- UUIDv7
    username TEXT NOT NULL UNIQUE,           -- Maps to Authelia 'Remote-User' and /data/users/<username>
    email TEXT NOT NULL UNIQUE,              -- Maps to Authelia 'Remote-Email'
    display_name TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'user',       -- 'admin' | 'user'
    status TEXT NOT NULL DEFAULT 'active',   -- 'active' | 'suspended' | 'offboarding' | 'archived' | 'purged' (D23 lifecycle)
    quota_bytes INTEGER NOT NULL,            -- Storage limit in bytes (-1 for unlimited)
    used_bytes INTEGER NOT NULL DEFAULT 0,   -- Cached usage updated on WebDAV writes & Rsync reconciliation
    password_hash TEXT,                      -- Argon2id hash for local login; NULL = no local password (migration 0003)
    password_updated_at TEXT,                -- ISO-8601 UTC of the last local password change (migration 0003)
    created_at TEXT NOT NULL,                -- ISO-8601 UTC
    updated_at TEXT NOT NULL,                -- ISO-8601 UTC
    offboarded_at TEXT                       -- Timestamp when off-boarding was initiated
);

CREATE INDEX idx_users_status ON users(status);
```

Local-login semantics (migration `0003_user_password.sql`): a user with
`password_hash IS NULL` cannot log in with a password locally and relies on
reverse-proxy headers or app-password Basic auth. While *no* user has a hash,
the first successful `/login` creates/claims an admin account (bootstrap).
Password sets/resets are recorded in `lifecycle_audit_log` as `SET_PASSWORD`.

### `session_revocations`
Per-user "log out everywhere" watermark backing the stateless session cookie
(migration 0003). Any session token issued at or before `revoked_epoch` is
rejected, so logout and admin password resets take effect immediately.

```sql
CREATE TABLE session_revocations (
    user_id TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    revoked_epoch INTEGER NOT NULL           -- Unix epoch seconds; MAX() is kept on re-revoke
);
```

### `app_passwords`
Stores per-device authentication tokens generated via Nextcloud **Login Flow v2** (`/index.php/login/v2`) so desktop and mobile Nextcloud clients can authenticate to WebDAV (`/remote.php/dav/*`) behind Authelia.

```sql
CREATE TABLE app_passwords (
    id TEXT PRIMARY KEY,                     -- UUIDv7
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    device_name TEXT NOT NULL,               -- e.g., "Nextcloud Desktop (Work Laptop)"
    token_hash TEXT NOT NULL,                -- Argon2id hash of the generated app password
    lookup_hash TEXT,                        -- HMAC-SHA256(session secret, plaintext), hex (migration 0004)
    last_used_at TEXT,                       -- Refreshed (throttled, ~1 h) on successful Basic-auth verification
    created_at TEXT NOT NULL
);

-- Migration 0004: user_id-only queries (device list, token listing) use
-- this composite's leftmost prefix, so 0009 drops the standalone
-- idx_app_passwords_user_id it shadowed.
CREATE INDEX idx_app_passwords_lookup ON app_passwords(user_id, lookup_hash);
```

The `lookup_hash` column (migration `0004_optimizations.sql`) makes Basic-auth
verification a single-row Argon2 check (`WHERE lookup_hash = ?`) instead of a
linear scan of every device hash for the user. It is derived from the session
secret (`<data>/db/session_secret`), so it is never the plaintext and never the
Argon2 hash itself. Rows created before migration 0004 keep `NULL` and fall
back to the linear scan (see `src/auth/app_passwords.rs::verify_basic_auth`).

### `login_flow_sessions`
Ephemeral state table supporting Nextcloud's two-step **Login Flow v2** polling handshake (`/index.php/login/v2` -> browser Authelia auth -> `/index.php/login/v2/poll`). Expired rows are pruned automatically.

```sql
CREATE TABLE login_flow_sessions (
    poll_token TEXT PRIMARY KEY,             -- Secret token held by the Nextcloud client
    login_token TEXT NOT NULL UNIQUE,        -- Token embedded in the browser login URL
    user_id TEXT REFERENCES users(id) ON DELETE CASCADE, -- Populated once the user is authenticated (Authelia headers or local login session)
    device_name TEXT NOT NULL,
    generated_app_password TEXT,             -- Temporarily stored plaintext until polled once, then row is deleted
    expires_at TEXT NOT NULL,                -- Short TTL (e.g., 15 minutes from creation)
    created_at TEXT NOT NULL
);

-- Migration 0004: pruning scans expires_at on every POST /index.php/login/v2.
CREATE INDEX idx_login_flow_expires ON login_flow_sessions(expires_at);
```

### `ssh_keys`
Stores user SSH public keys used by the embedded `russh` server (port `2222`) for `rsync`-over-SSH authentication.

```sql
CREATE TABLE ssh_keys (
    id TEXT PRIMARY KEY,                     -- UUIDv7
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    title TEXT NOT NULL,                     -- User-friendly label (e.g., "Home Server Backup Key")
    public_key TEXT NOT NULL,                -- OpenSSH format public key (ed25519, rsa, ecdsa)
    fingerprint TEXT NOT NULL UNIQUE,        -- SHA256 fingerprint for fast lookup during SSH handshake
    last_used_at TEXT,                       -- Refreshed at SSH public-key authentication
    created_at TEXT NOT NULL
);

CREATE INDEX idx_ssh_keys_user_id ON ssh_keys(user_id);
```

### `files_metadata`
Indexes the physical filesystem (`/data/users/<username>/files/`) to provide Nextcloud-compatible numeric file IDs (`oc:fileid`), ETags, and fast `PROPFIND` responses. Reconciled on WebDAV mutations, Admin re-index triggers, and post-rsync hooks.

```sql
CREATE TABLE files_metadata (
    file_id INTEGER PRIMARY KEY AUTOINCREMENT, -- Maps directly to Nextcloud {http://owncloud.org/ns}id
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    rel_path TEXT NOT NULL,                    -- Path relative to user's files/ root (e.g., "Documents/notes.md")
    parent_path TEXT NOT NULL,                 -- Parent directory relative path ("" for root) for fast PROPFIND Depth:1
    etag TEXT NOT NULL,                        -- Hash of (mtime + size + inode); propagates upward on change
    mime_type TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    is_dir BOOLEAN NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL,
    mtime INTEGER NOT NULL DEFAULT 0,          -- Filesystem mtime, epoch seconds; 0 = unknown (migration 0006)
    favorite INTEGER NOT NULL DEFAULT 0,       -- 1 = user favorite; PROPPATCH <oc:favorite> toggles (migration 0005)
    checksum TEXT,                             -- `ALGO:hex` content checksum; NULL = not computed (migration 0013)
    UNIQUE(user_id, rel_path)
);

CREATE INDEX idx_files_user_parent ON files_metadata(user_id, parent_path);
-- Migration 0005: the favorites filter only ever scans favorites, so index
-- just those rows (partial index).
CREATE INDEX idx_files_user_favorite ON files_metadata(user_id, favorite)
    WHERE favorite = 1;
-- Migration 0010 (P-10): backs the SEARCH ORDER BY
-- (COALESCE(NULLIF(mtime,0), strftime('%s',updated_at)) DESC, file_id DESC)
-- so timeline queries read in index order instead of filesorting; the
-- DESC order is satisfied by a backwards index scan. Keep the expression
-- semantically identical to the ORDER BY in src/webdav/reports.rs.
CREATE INDEX idx_files_search_sort ON files_metadata(
    user_id,
    COALESCE(NULLIF(mtime, 0), CAST(strftime('%s', updated_at) AS INTEGER)),
    file_id
);
```

`mtime` (migration `0006_mtime.sql`) is the filesystem modification time in
epoch seconds — the file's real date, source of truth for clients. It backs
the WebDAV SEARCH date bounds (`d:lt`/`d:gt` on `d:getlastmodified`), the
emitted `d:getlastmodified` value, and result ordering (the
`COALESCE(NULLIF(mtime,0), updated_at)` expression) — unlike `updated_at`,
which is the index-write time (when the entry appeared / was re-indexed on
this server), moves on every re-index, is emitted as `nc:upload_time`, and
serves only as the fallback for `mtime = 0` rows. Both are written from
`stat()` on every index path (`sync_entry_row`, `sync_subtree`). **Upgrade note:** the migration only adds
the column (`DEFAULT 0`); rows indexed before it keep `mtime = 0` until their
file is next indexed. A pre-0006 index therefore answers `lt`-only bounds with
everything (0 passes any upper bound) but `gt`-bounded searches with nothing.
Heal an upgraded install with `POST /admin/reindex` (full rebuild, ~5 s per
33k files on cloud1) or by letting an rsync transfer re-index the tree.

`favorite` (migration `0005_favorites.sql`, CS2 `028fdf2`) is a per-user flag
on the index row: PROPPATCH `<oc:favorite>` toggles it and REPORT
`oc:filter-files` with `<oc:favorite>1</oc:favorite>` filters on it. The
partial index `idx_files_user_favorite` keeps that filter cheap — only
favorite rows are ever scanned.

`checksum` (migration `0013_files_checksum.sql`, D13 `136f8ae`) stores the
content checksum as `ALGO:hex` (server-computed `SHA256:<hex>` or a client
`OC-Checksum` PUT value stored verbatim, as Nextcloud does). It is computed
from file content at index time by both index writers (`sync_entry_row`,
`sync_subtree`/`flush_index_rows`) and recomputed on every re-index, so it
can never go stale against content; directories carry none. PROPFIND emits
it as `<oc:checksums><oc:checksum>ALGO:hex</oc:checksum></oc:checksums>`;
`NULL` simply omits the property.

### `photos_albums` / `photos_album_members`

Albums on the photos DAV tree (F-2, migration `0008_photos_albums.sql`;
`f7343c7`, `adee3a5`). Albums are pure metadata: the media bytes stay in
the files tree (source of truth); membership references
`files_metadata.file_id`. The photos DAV tree
(`/remote.php/dav/photos/<user>/albums/<name>/`) is backed entirely by
these tables — MKCOL creates an album row, PROPFIND lists albums (with
`nc:nbItems`), DELETE removes it.

```sql
CREATE TABLE photos_albums (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(user_id, name)
);

-- Migration 0009 drops idx_photos_albums_user: the UNIQUE(user_id, name)
-- autoindex already covers `WHERE user_id = ?` album listings.
CREATE TABLE photos_album_members (
    album_id INTEGER NOT NULL REFERENCES photos_albums(id) ON DELETE CASCADE,
    file_id INTEGER NOT NULL REFERENCES files_metadata(file_id) ON DELETE CASCADE,
    added_at TEXT NOT NULL,
    UNIQUE(album_id, file_id)
);

CREATE INDEX idx_photos_album_members_file ON photos_album_members(file_id);
```

**Cascade semantics:** deleting the file's `files_metadata` row cascades
the membership away (filesystem is source of truth); deleting the album
cascades its members. Removing a member never touches the file. Album
names are case-sensitive (SQLite BINARY collation on
`UNIQUE(user_id, name)`).

**Trash/restore:** trashing a file deletes its `files_metadata` row
(`trashbin.rs` `move_to_trash`), so the member cascades away with it;
restore assigns a NEW `file_id` and does NOT re-add the member
(documented decision, pinned by a test).

**Re-index survival:** a full re-index (admin `POST /admin/reindex`,
rsync `Drop` re-index) deletes and recreates every `files_metadata` row,
so the cascade wipes all memberships. Callers snapshot/restore
memberships keyed on `rel_path` around it (`albums::snapshot_memberships`
/ `restore_memberships` — the `public_shares` pattern); rename uses
`restore_memberships_renamed`, which prefix-rewrites `old_rel` → `new_rel`
before re-inserting.

### `public_shares`
Supports Nextcloud-compatible public link sharing (`/s/<token>`) for files
and folders — read-only links, or upload-only "file drop" links
(`upload_only`, migration 0015, D17 `188fc23`) that accept anonymous
uploads and hide the existing contents.

```sql
CREATE TABLE public_shares (
    id TEXT PRIMARY KEY,                     -- UUIDv7
    token TEXT NOT NULL UNIQUE,              -- Random URL-safe token used in /s/<token>
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    file_id INTEGER NOT NULL REFERENCES files_metadata(file_id) ON DELETE CASCADE,
    password_hash TEXT,                      -- Optional Argon2id password protection
    expires_at TEXT,                         -- Optional expiration timestamp
    download_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

CREATE INDEX idx_public_shares_user_id ON public_shares(user_id);
-- Migration 0004: share counts are looked up by file_id.
CREATE INDEX idx_public_shares_file_id ON public_shares(file_id);
```

Migration `0007_public_shares_seq.sql` adds the client-facing share id:

```sql
ALTER TABLE public_shares ADD COLUMN seq INTEGER;
-- Backfill in creation order (rows keep their relative order):
UPDATE public_shares SET seq = (
    SELECT COUNT(*) FROM public_shares p2 WHERE p2.id <= public_shares.id
);
CREATE UNIQUE INDEX idx_public_shares_seq ON public_shares(seq);
```

Migration `0015_public_shares_upload_only.sql` adds the D17 file-drop
flag:

```sql
ALTER TABLE public_shares ADD COLUMN upload_only INTEGER NOT NULL DEFAULT 0;
```

`upload_only = 1` turns the link into a file drop: the landing page
renders an upload form, `POST /s/{token}/upload` accepts anonymous
multipart uploads (target pinned server-side, charged to the owner's
quota), and the listing/download endpoints refuse with 403. The OCS
shares API reads/writes it as `public_upload`/`publicUpload` (D17,
`188fc23`).

`seq` is the numeric id the OCS shares API (`files_sharing/api/v1/shares`)
keys shares by (CS9, `103b42f`). All client-facing insert paths assign it
(`COALESCE(MAX(seq),0)+1`); the rsync share snapshot/restore cycle carries
it through index rebuilds (`ShareSnapshot.seq`), which also survives the
`files_metadata` FK cascade. SQLite treats NULLs as distinct in unique
indexes, so pre-0007 rows could sit at NULL without violating it — but the
numeric-id API cannot address them, and every insert path now assigns a
value.

### `trashbin`
Soft-deleted files and directories (migration `0002_trashbin.sql`). A DELETE on
the files tree moves the entry here instead of erasing it; Nextcloud semantics
apply — trashbin bytes count toward the user quota until purged, and
`expires_at` drives lazy retention purging (throttled to ~1 h inside the
opportunistic purge on delete; explicit trashbin views always purge).

```sql
CREATE TABLE trashbin (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    original_path TEXT NOT NULL,             -- User-relative path to restore to
    storage_path TEXT NOT NULL,              -- Where the bytes live now (see below)
    is_dir INTEGER NOT NULL DEFAULT 0,
    size_bytes INTEGER NOT NULL,
    deleted_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);

CREATE INDEX idx_trashbin_user_expires ON trashbin(user_id, expires_at);
```

`storage_path` is `<data>/users/<username>/trashbin/.trash-<nanos>` — a unique
staging name that becomes the permanent storage path. The move is rename-first,
insert-second: the entry lands under a fresh unique name *before* the row is
written, so a crash between the two steps can only orphan a file (swept by
later purges), never an orphan row pointing at missing bytes. Restore renames
back to `original_path`; purge deletes the stored bytes and the row together.

---

## 3. Lifecycle, Archiving & Audit Tables

### `user_archives`
Tracks compressed `.tar.zstd` archives created during the admin-archive
(off-boarding) workflow so admins can verify integrity, download archives, or
enforce retention purge schedules.

```sql
CREATE TABLE user_archives (
    id TEXT PRIMARY KEY,                     -- UUIDv7
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    username TEXT NOT NULL,                  -- Preserved for audit clarity
    archive_path TEXT NOT NULL,              -- Absolute path of the .tar.zstd under /data/archives/ (e.g., "/data/archives/alice-20261226T120000Z.tar.zstd")
    sha256_checksum TEXT NOT NULL,           -- SHA-256 of the uncompressed contents computed while writing; verified by a decompress round-trip before wiping live /data/users/<username>/files; the `<archive>.sha256` manifest sidecar holds the archive file's own digest (sha256sum format)
    size_bytes INTEGER NOT NULL,
    retain_until TEXT,                       -- Retention deadline (archive time + retention.default_archive_days); expired archives are purged by the lazy sweep on admin-page render
    created_at TEXT NOT NULL
);
```

### `lifecycle_audit_log`
Immutable administrative log recording onboarding, quota changes, bulk disk imports, off-boarding transitions, and final purges.

```sql
CREATE TABLE lifecycle_audit_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    actor_username TEXT NOT NULL,            -- Admin username (or 'system' for auto-onboarding)
    target_username TEXT NOT NULL,
    action TEXT NOT NULL,                    -- 'ONBOARD' | 'SET_PASSWORD' | 'USER_EDIT'
    details_json TEXT NOT NULL,              -- Structured JSON payload; 'USER_EDIT' carries an
                                             -- old→new diff of the changed fields only
    created_at TEXT NOT NULL
);

CREATE INDEX idx_audit_target ON lifecycle_audit_log(target_username);
```

Migration 0016 (D20, `e2b8f6f`) adds three nullable columns for the
activity feed: `object_type TEXT`, `object_id INTEGER`,
`object_name TEXT` — file-event rows carry `object_type = 'files'` plus
the file's `file_id` and path; user-lifecycle rows keep NULLs and stay
out of the feed. Two further indexes back feed queries:
`idx_audit_actor (actor_username)` and `idx_audit_object (object_id)`.

Actions written by the running server today:

- `ONBOARD` — user provisioned (actor `system`).
- `SET_PASSWORD` — local-login password set or reset (admin console or the
  user's own Settings page).
- `USER_EDIT` — profile/role/status/quota edit from the Admin Console's edit
  page (`/admin/edit`) or the Settings self-profile form; `details_json`
  contains e.g. `{"role": {"from": "admin", "to": "user"}}` per changed field.
- `file_created` / `file_changed` / `file_deleted` / `file_renamed` /
  `file_restored` / `file_shared` — file-lifecycle events recorded at the
  DAV PUT/DELETE/MOVE/COPY, web-upload commit, version-restore and
  share-creation sites (`src/db/activity.rs`; the OCS v2 activity feed
  reads only these).

---

## 4. Web-UI Overhaul Tables (migration 0011)

Added by `migrations/0011_webui_overhaul.sql` (web-UI overhaul /
admin-analytics workstream; wired on `main` at `54fee9f`). The telemetry
tables are written exclusively by the background telemetry writer
(`src/telemetry/`) — the request path never runs an INSERT on the request
thread (bounded queue + batched transactions) — and rows are pruned by the
retention task per `[admin_logs]` config (`docs/reference/CONFIG_AND_PODMAN.md`
§2b).

### `http_access_log`
In-app HTTP traffic ring buffer backing Admin → Log Analysis
(`/admin/logs`). `path` is normalized (query string stripped); `username` is
NULL when the request is unauthenticated; `traffic_class` / `attack_tag` are
assigned by the request classifier (`src/telemetry/classifier.rs`).

```sql
CREATE TABLE http_access_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts TEXT NOT NULL,                  -- ISO-8601 UTC
    ip TEXT NOT NULL,
    method TEXT NOT NULL,
    path TEXT NOT NULL,                -- normalized, query string stripped
    status INTEGER NOT NULL,
    latency_ms INTEGER NOT NULL,
    bytes_sent INTEGER NOT NULL DEFAULT 0,
    user_agent TEXT NOT NULL DEFAULT '',
    username TEXT,                     -- authenticated user if known
    traffic_class TEXT NOT NULL,       -- webdav_sync | web_ui | ocs_api | public_share | wopi | auth | health | scanner_attack | other
    attack_tag TEXT                    -- NULL or path_traversal | sqli_probe | xss_probe | scanner_probe | auth_bruteforce | bad_bot
);

CREATE INDEX idx_http_access_ts ON http_access_log(ts);
CREATE INDEX idx_http_access_class_ts ON http_access_log(traffic_class, ts);
CREATE INDEX idx_http_access_attack_ts ON http_access_log(attack_tag, ts);
CREATE INDEX idx_http_access_ip_ts ON http_access_log(ip, ts);
```

### `auth_events`
Authentication outcomes for Login Analysis & Reporting. `channel` values:
`web_login`, `webdav_basic`, `login_flow_v2`, `proxy_header`, `share_unlock`;
`outcome`: `success`, `failure`, `rate_limited`. For `share_unlock` rows the
`username` column carries the share token. `detail` never contains secrets
(passwords, app passwords, and share passwords are never recorded).

```sql
CREATE TABLE auth_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts TEXT NOT NULL,                  -- ISO-8601 UTC
    ip TEXT NOT NULL,
    username TEXT NOT NULL DEFAULT '',
    channel TEXT NOT NULL,
    outcome TEXT NOT NULL,
    detail TEXT NOT NULL DEFAULT '',
    user_agent TEXT NOT NULL DEFAULT ''
);

CREATE INDEX idx_auth_events_ts ON auth_events(ts);
CREATE INDEX idx_auth_events_outcome_ts ON auth_events(outcome, ts);
CREATE INDEX idx_auth_events_ip_ts ON auth_events(ip, ts);
CREATE INDEX idx_auth_events_user_ts ON auth_events(username, ts);
```

### `admin_kv`
Persisted key-value store for Admin integration & app configs (the
Collabora/WOPI overrides edited at `/admin/integrations`, UI prefs).
`value_json` is an opaque JSON payload; `updated_by` records the admin who
saved it. Saving re-applies the live state immediately
(`WopiState::refresh_now`).

```sql
CREATE TABLE admin_kv (
    key TEXT PRIMARY KEY,
    value_json TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    updated_by TEXT NOT NULL
);
```

### `user_notifications`
Admin → user notification queue, rendered as dismissible banners in the Web
UI. `user_id IS NULL` = broadcast to all active users. `level`:
`info | warning | alert`. `read_at` is set once the user has read/dismissed
the notification.

```sql
CREATE TABLE user_notifications (
    id TEXT PRIMARY KEY,                                  -- UUIDv7
    user_id TEXT REFERENCES users(id) ON DELETE CASCADE,  -- NULL = broadcast
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    level TEXT NOT NULL DEFAULT 'info',
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    read_at TEXT
);

CREATE INDEX idx_user_notifications_user ON user_notifications(user_id, created_at);
```

### `groups` / `group_members`
User groups managed in the Admin UI (`/admin/groups`), usable as
internal-share targets. `group_members.role`: `member | manager`. Members
cascade from `groups` and from `users`.

```sql
CREATE TABLE groups (
    id TEXT PRIMARY KEY,               -- UUIDv7
    name TEXT NOT NULL UNIQUE,
    description TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);

CREATE TABLE group_members (
    group_id TEXT NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role TEXT NOT NULL DEFAULT 'member',
    added_at TEXT NOT NULL,
    PRIMARY KEY (group_id, user_id)
);

CREATE INDEX idx_group_members_user ON group_members(user_id);
```

### `internal_shares`
User-to-user / user-to-group sharing (the Web UI Share dialog and the
Shared-with-Me view). `permission`: `read | write`; `expires_at` optional
ISO-8601 UTC. `UNIQUE (file_id, target_type, target_id)` — re-sharing the
same file+target updates in place. Expired shares answer 410 Gone.

```sql
CREATE TABLE internal_shares (
    id TEXT PRIMARY KEY,                                       -- UUIDv7
    owner_user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    file_id INTEGER NOT NULL REFERENCES files_metadata(file_id) ON DELETE CASCADE,
    target_type TEXT NOT NULL CHECK (target_type IN ('user', 'group')),
    target_id TEXT NOT NULL,                                   -- users.id or groups.id
    permission TEXT NOT NULL DEFAULT 'read' CHECK (permission IN ('read', 'write')),
    expires_at TEXT,                                           -- optional ISO-8601 UTC
    created_at TEXT NOT NULL,
    UNIQUE (file_id, target_type, target_id)
);

CREATE INDEX idx_internal_shares_owner ON internal_shares(owner_user_id);
CREATE INDEX idx_internal_shares_target ON internal_shares(target_type, target_id);
```

### `wopi_locks`
Collabora/WOPI active document locks — one row per file (`file_id` PK).
`expires_at` carries a 30-minute default TTL, refreshed by REFRESH_LOCK.

```sql
CREATE TABLE wopi_locks (
    file_id INTEGER PRIMARY KEY REFERENCES files_metadata(file_id) ON DELETE CASCADE,
    lock_id TEXT NOT NULL,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at TEXT NOT NULL,          -- ISO-8601 UTC, 30-min TTL refreshed by REFRESH_LOCK
    updated_at TEXT NOT NULL
);
```

### `dav_locks`
WebDAV advisory file locks (D21, `8e74707`; migration
`0017_dav_locks.sql`) — one active lock per file (`file_id` PK). Both lock
protocols (the `X-User-Lock` app protocol and classic RFC 4918 `LOCK`)
write here; expired rows are filtered on read and overwritten by the next
`LOCK`. Enforcement is exact-path (files_lock `LockWrapper` parity).

```sql
CREATE TABLE IF NOT EXISTS dav_locks (
    file_id    INTEGER PRIMARY KEY REFERENCES files_metadata(file_id) ON DELETE CASCADE,
    owner_id   TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    lock_type  INTEGER NOT NULL DEFAULT 0,   -- 0 = user, 1 = app, 2 = token (NKLockType)
    token      TEXT NOT NULL,                -- opaque token, e.g. `files_lock/<uuid>`
    created_at INTEGER NOT NULL,             -- epoch seconds (`nc:lock-time`)
    expires_at INTEGER,                      -- epoch seconds; NULL = never expires
    depth      INTEGER NOT NULL DEFAULT 0    -- 0 = resource only, -1 = infinity
);

CREATE INDEX IF NOT EXISTS idx_dav_locks_owner ON dav_locks(owner_id);
```

---

## 5. State Transitions & Cascading Rules
1. **Active -> Offboarding (suspend step):** `POST /admin/offboard` flips an `active` account to `offboarding`, stamps `offboarded_at`, revokes all of its app passwords, and writes an `OFFBOARD` audit row. Migration 0018 remaps legacy `offboarded` rows to `offboarding` (same suspend semantics). Non-`active` users are rejected by every auth channel (UI, WebDAV/OCS, rsync) immediately.
2. **Offboarding -> Archived (archive step):** `POST /admin/archive` streams the files tree into `/data/archives/<username>-<ts>.tar.zstd` (tar+zstd; contents SHA-256 computed while writing), verifies integrity with a decompress round-trip before the destructive wipe, writes a `<archive>.sha256` manifest sidecar (the archive file's own digest, sha256sum format), records the archive in `user_archives` with `retain_until` = now + `retention.default_archive_days`, wipes the live data (`files`, `files_versions`, `trashbin`, `uploads` children plus `files_metadata` rows), sets `status = 'archived'`, and writes an `ARCHIVE` audit row.
3. **Archived -> Purged (purge step):** `POST /admin/purge` deletes the archive artifact and its `user_archives` row, sets the terminal `purged` status, and writes a `PURGE` audit row. Archives past `retain_until` are purged by a lazy sweep that runs on admin-page render (trashbin precedent — no scheduler). `POST /admin/onboard` re-enables `offboarding` or `archived` accounts (`status = 'active'`, `offboarded_at = NULL`); `purged` is terminal. `POST /admin/reindex` writes a `REINDEX` audit row (target `*`). The edit page (`/admin/edit`) adjusts profile/role/quota and keeps lifecycle accounts' status; the suspend toggle (`active <-> suspended`) applies to non-lifecycle accounts and revokes the user's sessions on suspend.
4. **Delete -> Trashbin -> Purge:** deleting a file or directory moves it into the user's `trashbin` table (bytes stay under `<data>/users/<username>/trashbin/.trash-<nanos>` and still count against quota) until retention purges it or the user empties the trash from the Web UI. Expired entries are purged lazily — throttled to roughly hourly inside the delete path, unconditionally whenever the trashbin itself is viewed, emptied, or purged.
5. **Final Purge:** Deleting a `users` row cascades automatically (`ON DELETE CASCADE`) to `app_passwords`, `ssh_keys`, `files_metadata`, `public_shares`, `trashbin`, `user_archives`, `session_revocations`, `user_notifications`, `group_members`, `internal_shares` (as owner), `wopi_locks`, and `dav_locks`, while leaving `lifecycle_audit_log`, `http_access_log`, and `auth_events` intact for compliance history. Deleting a `files_metadata` row additionally cascades its `internal_shares`, `wopi_locks`, and `dav_locks` rows via `file_id`.

