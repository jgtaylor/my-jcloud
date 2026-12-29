-- 0017_dav_locks.sql: D21 WebDAV file locking (files_lock app parity).
-- One active lock per file. Advisory: expired rows are filtered on read and
-- overwritten by the next LOCK. file_id cascades when the indexed row is
-- hard-deleted (trashbin purge, reindex prune).
-- lock_type: 0 = user, 1 = app, 2 = token (NKLockType / files_lock ILock).
-- created_at/expires_at: epoch seconds (nc:lock-time; expires = time+timeout).
-- depth: 0 = resource only, -1 = infinity (echoed in d:lockdiscovery;
-- enforcement is exact-path, files_lock LockWrapper parity).
CREATE TABLE IF NOT EXISTS dav_locks (
    file_id    INTEGER PRIMARY KEY REFERENCES files_metadata(file_id) ON DELETE CASCADE,
    owner_id   TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    lock_type  INTEGER NOT NULL DEFAULT 0,
    token      TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER,
    depth      INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_dav_locks_owner ON dav_locks(owner_id);