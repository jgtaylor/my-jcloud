-- 0001_init.sql: Core schema for my-jcloud
-- See docs/DATABASE_SCHEMA.md

-- users: accounts, identity mapping, lifecycle state, quotas
CREATE TABLE users (
    id TEXT PRIMARY KEY,
    username TEXT NOT NULL UNIQUE,
    email TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'user',
    status TEXT NOT NULL DEFAULT 'active',
    quota_bytes INTEGER NOT NULL,
    used_bytes INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    offboarded_at TEXT
);

CREATE INDEX idx_users_status ON users(status);

-- app_passwords: per-device tokens from Nextcloud Login Flow v2
CREATE TABLE app_passwords (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    device_name TEXT NOT NULL,
    token_hash TEXT NOT NULL,
    last_used_at TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX idx_app_passwords_user_id ON app_passwords(user_id);

-- login_flow_sessions: ephemeral Login Flow v2 handshake state
CREATE TABLE login_flow_sessions (
    poll_token TEXT PRIMARY KEY,
    login_token TEXT NOT NULL UNIQUE,
    user_id TEXT REFERENCES users(id) ON DELETE CASCADE,
    device_name TEXT NOT NULL,
    generated_app_password TEXT,
    expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL
);

-- ssh_keys: user public keys for embedded russh server (rsync-over-SSH)
CREATE TABLE ssh_keys (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    public_key TEXT NOT NULL,
    fingerprint TEXT NOT NULL UNIQUE,
    last_used_at TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX idx_ssh_keys_user_id ON ssh_keys(user_id);

-- files_metadata: filesystem index for Nextcloud-compatible file IDs, etags
CREATE TABLE files_metadata (
    file_id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    rel_path TEXT NOT NULL,
    parent_path TEXT NOT NULL,
    etag TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    is_dir BOOLEAN NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL,
    UNIQUE(user_id, rel_path)
);

CREATE INDEX idx_files_user_parent ON files_metadata(user_id, parent_path);

-- public_shares: read-only public link shares (/s/<token>)
CREATE TABLE public_shares (
    id TEXT PRIMARY KEY,
    token TEXT NOT NULL UNIQUE,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    file_id INTEGER NOT NULL REFERENCES files_metadata(file_id) ON DELETE CASCADE,
    password_hash TEXT,
    expires_at TEXT,
    download_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

CREATE INDEX idx_public_shares_user_id ON public_shares(user_id);

-- user_archives: off-boarded .tar.zst archives with integrity checksums
CREATE TABLE user_archives (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    username TEXT NOT NULL,
    archive_path TEXT NOT NULL,
    sha256_checksum TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    retain_until TEXT,
    created_at TEXT NOT NULL
);

-- lifecycle_audit_log: immutable admin audit trail
CREATE TABLE lifecycle_audit_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    actor_username TEXT NOT NULL,
    target_username TEXT NOT NULL,
    action TEXT NOT NULL,
    details_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX idx_audit_target ON lifecycle_audit_log(target_username);