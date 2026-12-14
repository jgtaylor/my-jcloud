-- 0002_trashbin.sql: trashbin entries for soft-deleted files (D1)
--
-- A DELETE on the files tree moves the entry here instead of erasing it.
-- `original_path` is the user-relative path to restore to; `storage_path`
-- is where the bytes currently live under <data>/users/<user>/trashbin/<id>.
-- Trashbin bytes count toward the user quota until purged (Nextcloud
-- semantics); `expires_at` drives lazy retention purging.

CREATE TABLE trashbin (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    original_path TEXT NOT NULL,
    storage_path TEXT NOT NULL,
    is_dir INTEGER NOT NULL DEFAULT 0,
    size_bytes INTEGER NOT NULL,
    deleted_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);

CREATE INDEX idx_trashbin_user_expires ON trashbin(user_id, expires_at);