-- ============================================================================
-- 0011_webui_overhaul.sql
-- Telemetry/audit logs, Admin KV, User Notifications, Groups, Internal Shares,
-- and Collabora/WOPI file locks.
-- ============================================================================

-- 1. In-app HTTP traffic ring buffer for Admin Log Analysis.
CREATE TABLE IF NOT EXISTS http_access_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts TEXT NOT NULL,                  -- ISO-8601 UTC
    ip TEXT NOT NULL,
    method TEXT NOT NULL,
    path TEXT NOT NULL,                -- Normalized path, query string stripped
    status INTEGER NOT NULL,
    latency_ms INTEGER NOT NULL,
    bytes_sent INTEGER NOT NULL DEFAULT 0,
    user_agent TEXT NOT NULL DEFAULT '',
    username TEXT,                     -- Authenticated user if known
    traffic_class TEXT NOT NULL,       -- webdav_sync | web_ui | ocs_api | public_share | wopi | auth | health | scanner_attack | other
    attack_tag TEXT                    -- NULL or path_traversal | sqli_probe | xss_probe | scanner_probe | auth_bruteforce | bad_bot
);
CREATE INDEX IF NOT EXISTS idx_http_access_ts ON http_access_log(ts);
CREATE INDEX IF NOT EXISTS idx_http_access_class_ts ON http_access_log(traffic_class, ts);
CREATE INDEX IF NOT EXISTS idx_http_access_attack_ts ON http_access_log(attack_tag, ts);
CREATE INDEX IF NOT EXISTS idx_http_access_ip_ts ON http_access_log(ip, ts);

-- 2. Authentication events for Login Analysis & Reporting.
CREATE TABLE IF NOT EXISTS auth_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts TEXT NOT NULL,                  -- ISO-8601 UTC
    ip TEXT NOT NULL,
    username TEXT NOT NULL DEFAULT '',
    channel TEXT NOT NULL,             -- web_login | webdav_basic | login_flow_v2 | proxy_header | share_unlock
    outcome TEXT NOT NULL,             -- success | failure | rate_limited
    detail TEXT NOT NULL DEFAULT '',
    user_agent TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_auth_events_ts ON auth_events(ts);
CREATE INDEX IF NOT EXISTS idx_auth_events_outcome_ts ON auth_events(outcome, ts);
CREATE INDEX IF NOT EXISTS idx_auth_events_ip_ts ON auth_events(ip, ts);
CREATE INDEX IF NOT EXISTS idx_auth_events_user_ts ON auth_events(username, ts);

-- 3. Persisted key-value store for Admin integration & app configs
-- (Collabora/WOPI overrides, UI prefs).
CREATE TABLE IF NOT EXISTS admin_kv (
    key TEXT PRIMARY KEY,
    value_json TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    updated_by TEXT NOT NULL
);

-- 4. Admin -> User notification queue (Web UI banners + future OCS
-- notifications).
CREATE TABLE IF NOT EXISTS user_notifications (
    id TEXT PRIMARY KEY,                                  -- UUIDv7
    user_id TEXT REFERENCES users(id) ON DELETE CASCADE,  -- NULL = broadcast to all active users
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    level TEXT NOT NULL DEFAULT 'info',                   -- info | warning | alert
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    read_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_user_notifications_user ON user_notifications(user_id, created_at);

-- 5. User Groups (managed in Admin UI; usable as internal share targets).
CREATE TABLE IF NOT EXISTS groups (
    id TEXT PRIMARY KEY,               -- UUIDv7
    name TEXT NOT NULL UNIQUE,         -- Lowercase slug/display name (e.g. 'family', 'engineering')
    description TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS group_members (
    group_id TEXT NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role TEXT NOT NULL DEFAULT 'member', -- member | manager
    added_at TEXT NOT NULL,
    PRIMARY KEY (group_id, user_id)
);
CREATE INDEX IF NOT EXISTS idx_group_members_user ON group_members(user_id);

-- 6. Internal Shares (owner shares a file or directory with a specific user
-- OR group).
CREATE TABLE IF NOT EXISTS internal_shares (
    id TEXT PRIMARY KEY,                                       -- UUIDv7
    owner_user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    file_id INTEGER NOT NULL REFERENCES files_metadata(file_id) ON DELETE CASCADE,
    target_type TEXT NOT NULL CHECK (target_type IN ('user', 'group')),
    target_id TEXT NOT NULL,                                   -- users.id or groups.id
    permission TEXT NOT NULL DEFAULT 'read' CHECK (permission IN ('read', 'write')),
    expires_at TEXT,                                           -- Optional ISO-8601 UTC
    created_at TEXT NOT NULL,
    UNIQUE (file_id, target_type, target_id)
);
CREATE INDEX IF NOT EXISTS idx_internal_shares_owner ON internal_shares(owner_user_id);
CREATE INDEX IF NOT EXISTS idx_internal_shares_target ON internal_shares(target_type, target_id);

-- 7. Collabora / WOPI active document locks (per file_id).
CREATE TABLE IF NOT EXISTS wopi_locks (
    file_id INTEGER PRIMARY KEY REFERENCES files_metadata(file_id) ON DELETE CASCADE,
    lock_id TEXT NOT NULL,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at TEXT NOT NULL,          -- ISO-8601 UTC (default 30 min TTL, refreshed by REFRESH_LOCK)
    updated_at TEXT NOT NULL
);