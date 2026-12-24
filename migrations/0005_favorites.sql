-- 0005_favorites.sql: user favorites (CS2).
-- `oc:favorite` is a per-user flag on the index row; PROPPATCH toggles it,
-- REPORT oc:filter-files reads it. Partial index: only favorites are
-- ever scanned by the filter, so index just those rows.
ALTER TABLE files_metadata ADD COLUMN favorite INTEGER NOT NULL DEFAULT 0;

CREATE INDEX idx_files_user_favorite
    ON files_metadata(user_id, favorite) WHERE favorite = 1;
