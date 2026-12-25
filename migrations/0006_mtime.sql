-- Filesystem modification time (epoch seconds, 0 = unknown). The
-- WebDAV SEARCH date bounds (`d:lt`/`d:gt` on `d:getlastmodified`)
-- compare against this, not `updated_at` (which is the index-write
-- time and moves on every re-index).
ALTER TABLE files_metadata ADD COLUMN mtime INTEGER NOT NULL DEFAULT 0;
