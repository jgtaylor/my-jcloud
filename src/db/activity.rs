//! D20 activity feed: file-lifecycle events recorded into
//! `lifecycle_audit_log` — the table migration 0001 created for the user
//! lifecycle audit — and read back by the OCS activity endpoints
//! (`crate::api::apps::activity`). One table, two tenants: the user
//! lifecycle rows carry no object identity (the migration-0016 columns
//! stay NULL) and the feed filters them out with `object_type = 'files'`.

use sqlx::SqlitePool;

use crate::auth::users::now_utc;

/// Feed event actions. Constants so the write sites and the feed renderer
/// cannot drift apart on the wire vocabulary.
pub mod action {
    /// A new file appeared at a path that was not indexed before.
    pub const FILE_CREATED: &str = "file_created";
    /// An existing file's bytes were replaced.
    pub const FILE_CHANGED: &str = "file_changed";
    /// A file left the user's tree (DAV delete to the trashbin).
    pub const FILE_DELETED: &str = "file_deleted";
    /// A file changed path (DAV MOVE, including upload assembly).
    pub const FILE_RENAMED: &str = "file_renamed";
    /// A stored version replaced the live file bytes.
    pub const FILE_RESTORED: &str = "file_restored";
    /// A share link was created on the file.
    pub const FILE_SHARED: &str = "file_shared";
}

/// The indexed file id for `(user_id, rel_path)` — the object identity a
/// feed event carries. `None` when the path is not indexed (e.g. a delete
/// has already removed the row); the caller may pass an explicitly
/// resolved id instead.
pub(crate) async fn file_id_for(pool: &SqlitePool, user_id: &str, rel_path: &str) -> Option<i64> {
    sqlx::query_scalar("SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?")
        .bind(user_id)
        .bind(rel_path)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
}

/// Record one file-lifecycle event for the activity feed.
///
/// Best-effort by contract: a logging failure is warned and swallowed — a
/// feed row must never fail the file operation it describes. `file_id` may
/// be passed explicitly (the delete path resolves it before the index row
/// goes away); when `None` it is looked up, and a missing index row simply
/// records the event without an object id.
pub(crate) async fn record_file_event(
    pool: &SqlitePool,
    user_id: &str,
    actor: &str,
    action: &str,
    rel_path: &str,
    file_id: Option<i64>,
) {
    let file_id = match file_id {
        Some(id) => Some(id),
        None => file_id_for(pool, user_id, rel_path).await,
    };
    if let Err(e) = sqlx::query(
        "INSERT INTO lifecycle_audit_log (actor_username, target_username, action, \
         details_json, created_at, object_type, object_id, object_name) \
         VALUES (?, ?, ?, '{}', ?, 'files', ?, ?)",
    )
    .bind(actor)
    .bind(actor)
    .bind(action)
    .bind(now_utc())
    .bind(file_id)
    .bind(rel_path)
    .execute(pool)
    .await
    {
        tracing::warn!(action, rel_path, error = %e, "activity: failed to record event");
    }
}
