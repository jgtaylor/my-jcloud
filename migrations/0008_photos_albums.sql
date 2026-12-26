-- 0008_photos_albums.sql: albums on the photos DAV tree (F-2).
-- Albums are pure metadata: the media bytes stay in the files tree (source
-- of truth) and membership references files_metadata.file_id, so deleting
-- the file cascades the member away and deleting the album cascades its
-- members. Trashing a file deletes its files_metadata row (trashbin.rs
-- move_to_trash), so members exist only while the file is indexed; restore
-- assigns a NEW file_id and does NOT re-add the member (documented).
-- Full re-index (admin reindex / rsync full sync) deletes and recreates all
-- files_metadata rows: callers must snapshot/restore memberships by
-- rel_path around it (the public_shares pattern) or the cascade wipes them.
CREATE TABLE photos_albums (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(user_id, name)
);

CREATE INDEX idx_photos_albums_user ON photos_albums(user_id);

CREATE TABLE photos_album_members (
    album_id INTEGER NOT NULL REFERENCES photos_albums(id) ON DELETE CASCADE,
    file_id INTEGER NOT NULL REFERENCES files_metadata(file_id) ON DELETE CASCADE,
    added_at TEXT NOT NULL,
    UNIQUE(album_id, file_id)
);

CREATE INDEX idx_photos_album_members_file ON photos_album_members(file_id);