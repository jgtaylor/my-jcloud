# SQLite Database Schema (`docs/DATABASE_SCHEMA.md`)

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
    last_used_at TEXT,                       -- Updated periodically on WebDAV activity
    created_at TEXT NOT NULL
);

CREATE INDEX idx_app_passwords_user_id ON app_passwords(user_id);
```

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
    last_used_at TEXT,                       -- Updated when an rsync session completes
    created_at TEXT NOT NULL
);

CREATE INDEX idx_ssh_keys_user_id ON ssh_keys(user_id);
```

### `files_metadata`
Indexes the physical filesystem (`/data/users/<username>/files/`) to provide Nextcloud-compatible numeric file IDs (`oc:fileid`), ETags, and fast `PROPFIND` responses. Reconciled on WebDAV mutations, Admin re-index triggers, and post-rsync hooks.

```sql
CREATE TABLE files_metadata (
    file_id INTEGER PRIMARY KEY AUTOINCREMENT, -- Maps directly to Nextcloud {http://owncloud.org}id
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    rel_path TEXT NOT NULL,                    -- Path relative to user's files/ root (e.g., "Documents/notes.md")
    parent_path TEXT NOT NULL,                 -- Parent directory relative path ("" for root) for fast PROPFIND Depth:1
    etag TEXT NOT NULL,                        -- Hash of (mtime + size + inode); propagates upward on change
    mime_type TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    is_dir BOOLEAN NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL,
    UNIQUE(user_id, rel_path)
);

CREATE INDEX idx_files_user_parent ON files_metadata(user_id, parent_path);
```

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
```

---

## 3. Lifecycle, Archiving & Audit Tables

### `user_archives`
Tracks compressed `.tar.zst` archives created during the off-boarding workflow so admins can verify integrity, download archives, or enforce retention purge schedules.

```sql
CREATE TABLE user_archives (
    id TEXT PRIMARY KEY,                     -- UUIDv7
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    username TEXT NOT NULL,                  -- Preserved for audit clarity
    archive_path TEXT NOT NULL,              -- Relative to /data/archives/ (e.g., "alice_20261213.tar.zst")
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
1. **Active -> Offboarded:** `POST /admin/offboard` tar+zstd-archives the user's files tree into `/data/archives/<username>-<ts>.tar.zstd`, records it in `user_archives`, and sets `users.status = 'offboarded'` with `offboarded_at`. Non-`active` users are rejected by every auth channel (UI, WebDAV/OCS, rsync) immediately.
2. **Offboarded -> Active:** `POST /admin/onboard` re-enables the account (`status = 'active'`, `offboarded_at = NULL`). The edit page (`/admin/edit`) lets admins adjust profile/role/quota for offboarded accounts but keeps their lifecycle status; the suspend toggle (`active <-> suspended`) applies to non-offboarded accounts and revokes the user's sessions on suspend.
3. **Final Purge:** Deleting the `users` row cascades automatically (`ON DELETE CASCADE`) to `app_passwords`, `ssh_keys`, `files_metadata`, `public_shares`, `user_archives`, and `session_revocations`, while leaving `lifecycle_audit_log` intact for compliance history.

