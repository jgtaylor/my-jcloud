-- 0014_files_versions.sql: file versioning (D16)
--
-- Every WebDAV PUT that overwrites a non-empty file in the files tree
-- snapshots the old content first: the bytes are renamed into
-- <data>/users/<user>/files_versions/<rel>.v<version_ts> (Nextcloud's
-- layout) and a row here records the snapshot. Version bytes count toward
-- the user quota (Nextcloud semantics) and are evicted lazily on each
-- snapshot by two retention rules (see src/webdav/versions.rs):
-- per-file count (`retention.versions_per_file`) and a global cap at
-- `retention.versions_space_percent` percent of the data volume's free
-- space. `version_ts` (Unix epoch seconds) doubles as the storage-path
-- discriminator; the UNIQUE index makes a same-second collision a retry,
-- not corruption.
CREATE TABLE files_versions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    rel_path TEXT NOT NULL,
    version_ts INTEGER NOT NULL,
    size_bytes INTEGER NOT NULL,
    storage_path TEXT NOT NULL,
    UNIQUE(user_id, rel_path, version_ts)
);

-- Per-path listing and the newest-first retention eviction.
CREATE INDEX idx_files_versions_user_path
    ON files_versions(user_id, rel_path, version_ts DESC);

-- Oldest-first global eviction for the space cap.
CREATE INDEX idx_files_versions_oldest
    ON files_versions(version_ts);