# SQLite Database Schema (`docs/reference/DATABASE_SCHEMA.md`)

> **Status:** REFERENCE · edit in place, keep in sync with code.
> **Authoritative for:** the SQLite schema — tables, indexes, migration order.
> **Last verified:** 2026-12-27 · commits `944415a` + `6d39844` (hardening
> batch 2 — migration 0009 drops two shadowed indexes; migration 0010 adds
> `idx_files_search_sort` backing the SEARCH ORDER BY). Previous: `adee3a5`
> (main; F-2 photos albums — `photos_albums` / `photos_album_members`, FK
> cascades, reindex snapshot/restore).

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
    status TEXT NOT NULL DEFAULT 'active',   -- 'active' | 'suspended' | 'offboarded' ('onboarding'/'archived' reserved)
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
Supports Nextcloud-compatible read-only public link sharing (`/s/<token>`) for files and folders.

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
    archive_path TEXT NOT NULL,              -- Relative to /data/archives/ (e.g., "alice-20261226T120000Z.tar.zstd")
    sha256_checksum TEXT NOT NULL,           -- Verified before wiping live /data/users/<username>/files
    size_bytes INTEGER NOT NULL,
    retain_until TEXT,                       -- Scheduled purge date based on retention config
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

Actions written by the running server today:

- `ONBOARD` — user provisioned (actor `system`).
- `SET_PASSWORD` — local-login password set or reset (admin console or the
  user's own Settings page).
- `USER_EDIT` — profile/role/status/quota edit from the Admin Console's edit
  page (`/admin/edit`) or the Settings self-profile form; `details_json`
  contains e.g. `{"role": {"from": "admin", "to": "user"}}` per changed field.

---

## 4. State Transitions & Cascading Rules
1. **Active -> Offboarded:** `POST /admin/offboard` tar+zstd-archives the user's files tree into `/data/archives/<username>-<ts>.tar.zstd`, records it in `user_archives` (the SHA-256 is computed while the archive is written — no read-back of the finished file), and sets `users.status = 'offboarded'` with `offboarded_at`. Non-`active` users are rejected by every auth channel (UI, WebDAV/OCS, rsync) immediately.
2. **Offboarded -> Active:** `POST /admin/onboard` re-enables the account (`status = 'active'`, `offboarded_at = NULL`). The edit page (`/admin/edit`) lets admins adjust profile/role/quota for offboarded accounts but keeps their lifecycle status; the suspend toggle (`active <-> suspended`) applies to non-offboarded accounts and revokes the user's sessions on suspend.
3. **Delete -> Trashbin -> Purge:** deleting a file or directory moves it into the user's `trashbin` table (bytes stay under `<data>/users/<username>/trashbin/.trash-<nanos>` and still count against quota) until retention purges it or the user empties the trash from the Web UI. Expired entries are purged lazily — throttled to roughly hourly inside the delete path, unconditionally whenever the trashbin itself is viewed, emptied, or purged.
4. **Final Purge:** Deleting the `users` row cascades automatically (`ON DELETE CASCADE`) to `app_passwords`, `ssh_keys`, `files_metadata`, `public_shares`, `trashbin`, `user_archives`, and `session_revocations`, while leaving `lifecycle_audit_log` intact for compliance history.

