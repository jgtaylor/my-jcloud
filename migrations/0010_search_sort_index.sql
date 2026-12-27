-- 0010_search_sort_index.sql: P-10 — index-backed SEARCH sort.
--
-- reports::query_files orders the timeline by
--   COALESCE(NULLIF(mtime, 0), CAST(strftime('%s', updated_at) AS INTEGER)) DESC,
--   file_id DESC
-- filtered by user_id. Without a matching index, SQLite scanned
-- idx_files_user_parent (user_id=?) and filesorted the whole result set
-- ("USE TEMP B-TREE FOR ORDER BY") — on a large library the iOS media
-- timeline paginates that sort on every page.
--
-- The composite expression index covers the filter prefix plus both sort
-- keys in ascending order; SQLite satisfies the DESC ORDER BY with a
-- backwards index scan. EXPLAIN QUERY PLAN before/after (50-row probe):
--   before: SEARCH ... idx_files_user_parent (user_id=?) + USE TEMP B-TREE FOR ORDER BY
--   after:  SEARCH ... idx_files_search_sort (user_id=?)
--
-- The expression must stay semantically identical to the ORDER BY in
-- src/webdav/reports.rs — changing one without the other silently
-- re-introduces the filesort.

CREATE INDEX IF NOT EXISTS idx_files_search_sort
    ON files_metadata(
        user_id,
        COALESCE(NULLIF(mtime, 0), CAST(strftime('%s', updated_at) AS INTEGER)),
        file_id
    );