//! Mutating actions on the files tree: create, rename, move and trash.
use actix_web::{HttpRequest, HttpResponse, ResponseError, web};

use crate::{
    config::AppConfig,
    error::AppError,
    web::{auth_error, wants_json, web_context},
    webdav::{albums, reports, storage},
};

use super::{reauthenticate, render_files, resolve_dir};

/// Body of `POST /files/mkdir` — the parent directory and new folder name.
#[derive(serde::Deserialize)]
pub struct MkdirForm {
    #[serde(default)]
    dir: String,
    name: String,
}

/// Body of `POST /files/delete` — the directory and the file/folder to
/// move to the trashbin.
#[derive(serde::Deserialize)]
pub struct DeleteForm {
    #[serde(default)]
    dir: String,
    name: String,
}

/// `POST /files/mkdir`
pub async fn mkdir(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<MkdirForm>,
) -> HttpResponse {
    let name = form.name.trim();
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return AppError::BadRequest(
            "folder name must not be empty, contain '/', or be '.' / '..'".to_string(),
        )
        .error_response();
    }
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, root)) => {
            let dir = form.dir.trim_matches('/').to_string();
            let parent = resolve_dir(&root, &dir).await;
            let result: Result<(), AppError> = async {
                let parent = parent?;
                let target = parent.join(name);
                if target.exists() {
                    return Err(AppError::Conflict(format!("'{name}' already exists")));
                }
                std::fs::create_dir(&target)?;
                crate::webdav::storage::sync_entry(pool.get_ref(), &user.id, &root, &target)
                    .await?;
                Ok(())
            }
            .await;
            match result {
                Ok(()) => {
                    if wants_json(&req) {
                        return HttpResponse::Ok()
                            .json(serde_json::json!({"ok": true, "name": name, "dir": dir}));
                    }
                    render_files(&user, &dir, &config)
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

/// `POST /files/rename` — rename an entry within its parent directory.
///
/// Renames on disk, then re-points the index: the old `files_metadata` row
/// is removed, the new path is synced, and both sides' ancestor ETags
/// propagate. Quota is untouched (same bytes). JSON mode:
/// `{"ok":true,"from":…,"to":…,"rel":…}`; HTML mode: the files page.
/// Body of `POST /files/rename` — the directory, old name and new name.
#[derive(serde::Deserialize)]
pub struct RenameForm {
    #[serde(default)]
    dir: String,
    from: String,
    to: String,
}

/// `POST /files/rename` — rename an entry within its parent directory.
///
/// See [`RenameForm`] for the request shape. Renames on disk, re-points the
/// metadata index, propagates ETags on both sides and re-points any public
/// shares that referenced the old path. JSON clients get
/// `{"ok":true,…}`; the browser gets the files page back.
pub async fn rename(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<RenameForm>,
) -> HttpResponse {
    let from = form.from.trim();
    let to = form.to.trim();
    if from.is_empty() || to.is_empty() {
        return AppError::BadRequest("'from' and 'to' must not be empty".to_string())
            .error_response();
    }
    // Single-level renames only (the UI prompts for a name); a path or a
    // dot-segment would make the old/new relative paths ambiguous.
    for value in [from, to] {
        if value.contains('/') || value == "." || value == ".." {
            return AppError::BadRequest(format!(
                "'{value}' must be a single name (no '/' or '.' segments)"
            ))
            .error_response();
        }
    }
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, root)) => {
            let result: Result<String, AppError> = async {
                let dir = form.dir.trim_matches('/');
                let base = if dir.is_empty() {
                    root.to_path_buf()
                } else {
                    resolve_dir(&root, dir).await?
                };
                let source = base.join(from);
                if !source.exists() {
                    return Err(AppError::NotFound(format!("'{from}' not found")));
                }
                let dest = base.join(to);
                if dest.exists() {
                    return Err(AppError::Conflict(format!("'{to}' already exists")));
                }
                std::fs::rename(&source, &dest)?;
                let join = |name: &str| {
                    if dir.is_empty() {
                        name.to_string()
                    } else {
                        format!("{dir}/{name}")
                    }
                };
                let old_rel = join(from);
                let new_rel = join(to);
                // Shares on the renamed item (and inside it, for a directory
                // rename) would cascade-delete with the old index rows;
                // re-insert them against the new paths after the re-sync.
                let shares = storage::snapshot_shares(pool.get_ref(), &user.id, &old_rel).await?;
                // Album memberships die with the same cascade — snapshot them
                // before the old index rows go, and re-point them at the new
                // paths after the re-index (whole-user snapshot; unaffected
                // memberships re-insert as no-ops).
                let members =
                    crate::webdav::albums::snapshot_memberships(pool.get_ref(), &user.id).await?;
                // 0.1.0-35: snapshot prior rows before dropping them so the
                // whole-tree re-index reuses unchanged files' checksums.
                let prior = storage::load_prior_rows(pool.get_ref(), &user.id).await;
                storage::remove_metadata(pool.get_ref(), &user.id, &old_rel).await?;
                if dest.is_dir() {
                    // A directory rename moves every descendant's path;
                    // re-index the whole tree so their rows follow (the old
                    // rows were just removed, so nothing stale survives).
                    storage::sync_tree(pool.get_ref(), &user.id, &root, Some(&prior)).await?;
                } else {
                    storage::sync_entry(pool.get_ref(), &user.id, &root, &dest).await?;
                }
                // triage #10: the share rows were already cascade-deleted by
                // `remove_metadata` above; a failed re-insertion used to
                // vanish silently. Surface it — the rename has landed, but
                // the caller must learn the public link is gone.
                storage::restore_shares(pool.get_ref(), &user.id, &shares, &old_rel, &new_rel)
                    .await?;
                // The membership rows died with the old index rows; re-point
                // the snapshot at the renamed paths (files that vanished stay
                // gone — their members died with them).
                crate::webdav::albums::restore_memberships_renamed(
                    pool.get_ref(),
                    &user.id,
                    &members,
                    &old_rel,
                    &new_rel,
                )
                .await?;
                storage::propagate_etags(pool.get_ref(), &user.id, &root, &old_rel).await?;
                Ok(new_rel)
            }
            .await;
            match result {
                Ok(new_rel) => {
                    if wants_json(&req) {
                        return HttpResponse::Ok().json(serde_json::json!({
                            "ok": true,
                            "from": from,
                            "to": to,
                            "rel": new_rel,
                        }));
                    }
                    match reauthenticate(req, pool.get_ref(), &config).await {
                        Ok(user) => render_files(&user, &form.dir, &config),
                        Err(err) => err.error_response(),
                    }
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

/// `POST /files/delete`
pub async fn delete(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<DeleteForm>,
) -> HttpResponse {
    // `name` is joined straight onto the (jailed) parent directory, and
    // `move_to_trash` *renames* the target — so without validation a crafted
    // `name=../../<victim>/files/secret` relocated another user's file into
    // the attacker's trashbin (SEC-ARCH review #3).
    let name = form.name.trim().to_string();
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return AppError::BadRequest(
            "entry name must be a single name (no '/' or '.' segments)".to_string(),
        )
        .error_response();
    }
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, root)) => {
            let dir = form.dir.trim_matches('/').to_string();
            let result: Result<(), AppError> = async {
                let parent = resolve_dir(&root, &dir).await?;
                let target = parent.join(&name);
                // triage #13: existence gate via the shared translator —
                // ENOENT → 404 (the entry is gone), other io errors surface
                // instead of collapsing into a misleading "not found".
                std::fs::metadata(&target).map_err(|e| storage::fs_error(e, &target))?;
                let rel = if dir.is_empty() {
                    name.clone()
                } else {
                    format!("{dir}/{name}")
                };
                // Soft delete (D1): move to the trashbin instead of erasing;
                // bytes keep counting toward quota until restore/purge.
                crate::webdav::trashbin::move_to_trash(
                    pool.get_ref(),
                    &user,
                    &config,
                    &root,
                    &rel,
                    &target,
                )
                .await?;
                Ok(())
            }
            .await;
            match result {
                Ok(()) => {
                    if wants_json(&req) {
                        return HttpResponse::Ok().json(serde_json::json!({
                            "ok": true,
                            "name": name,
                            "trashed": true,
                        }));
                    }
                    match reauthenticate(req, pool.get_ref(), &config).await {
                        Ok(user) => render_files(&user, &dir, &config),
                        Err(err) => err.error_response(),
                    }
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

/// Body of `POST /files/move` — the entry to move (a user-relative path) and
/// the destination directory (empty or omitted = the files root).
#[derive(serde::Deserialize)]
pub struct MoveForm {
    src: String,
    #[serde(default)]
    dest_dir: String,
}

/// One internal-share row captured before a destructive re-index, so the
/// `ON DELETE CASCADE` on `files_metadata.file_id` does not lose it.
struct InternalShareSnapshot {
    id: String,
    owner_user_id: String,
    target_type: String,
    target_id: String,
    permission: String,
    expires_at: Option<String>,
    created_at: String,
    rel_path: String,
}

/// Snapshot the internal shares on `prefix` (the moved entry and its whole
/// subtree) before `remove_metadata` cascade-deletes their `files_metadata`
/// anchors. There is no storage helper for these yet; the A6 share endpoints
/// will promote this once they land.
type InternalShareRow = (
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    String,
);

async fn snapshot_internal_shares(
    pool: &sqlx::SqlitePool,
    user_id: &str,
    prefix: &str,
) -> Result<Vec<InternalShareSnapshot>, AppError> {
    let rows: Vec<InternalShareRow> = sqlx::query_as(
        "SELECT s.id, s.owner_user_id, s.target_type, s.target_id, s.permission, \
             s.expires_at, s.created_at, f.rel_path \
             FROM internal_shares s \
             JOIN files_metadata f ON f.file_id = s.file_id \
             WHERE f.user_id = ? AND (f.rel_path = ? OR f.rel_path LIKE ? ESCAPE '\\')",
    )
    .bind(user_id)
    .bind(prefix)
    .bind(format!("{}/%", reports::escape_like(prefix)))
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(
                id,
                owner_user_id,
                target_type,
                target_id,
                permission,
                expires_at,
                created_at,
                rel_path,
            )| {
                InternalShareSnapshot {
                    id,
                    owner_user_id,
                    target_type,
                    target_id,
                    permission,
                    expires_at,
                    created_at,
                    rel_path,
                }
            },
        )
        .collect())
}

/// Re-point the internal-share snapshot at the moved paths: rewrite each
/// `rel_path` prefix, look up the fresh `file_id`, and re-insert under the
/// original `id`. Rows whose files vanished stay gone (the same contract as
/// the album-membership restore). Returns the number of re-inserted rows.
async fn restore_internal_shares(
    pool: &sqlx::SqlitePool,
    user_id: &str,
    snapshots: &[InternalShareSnapshot],
    old_rel: &str,
    new_rel: &str,
) -> Result<usize, AppError> {
    let old_prefix = format!("{old_rel}/");
    let mut restored = 0usize;
    for snap in snapshots {
        let new_path = if snap.rel_path == old_rel {
            new_rel.to_string()
        } else if let Some(rest) = snap.rel_path.strip_prefix(&old_prefix) {
            format!("{new_rel}/{rest}")
        } else {
            continue;
        };
        let new_file_id: Option<i64> = sqlx::query_scalar(
            "SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?",
        )
        .bind(user_id)
        .bind(&new_path)
        .fetch_optional(pool)
        .await?;
        let Some(new_file_id) = new_file_id else {
            continue;
        };
        sqlx::query(
            "INSERT OR REPLACE INTO internal_shares \
             (id, owner_user_id, file_id, target_type, target_id, permission, expires_at, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&snap.id)
        .bind(&snap.owner_user_id)
        .bind(new_file_id)
        .bind(&snap.target_type)
        .bind(&snap.target_id)
        .bind(&snap.permission)
        .bind(snap.expires_at.as_deref())
        .bind(&snap.created_at)
        .execute(pool)
        .await?;
        restored += 1;
    }
    Ok(restored)
}

/// `POST /files/move` — move an entry to another directory.
///
/// Same recipe as [`rename`], with two differences: the destination is a
/// directory (not a sibling name), and internal shares join the public-share
/// and album-membership snapshots because their `file_id` foreign keys
/// cascade-delete with the old index rows. Accepts both `application/json`
/// and form-encoded bodies. JSON clients get `{"ok":true,"from":…,"to":…,
/// "rel":…,"unchanged":…}`; the browser gets the files page back.
pub async fn move_entry(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    body: web::Bytes,
) -> HttpResponse {
    // The UI posts JSON; HTMX-style forms post urlencoded. Sniff the content
    // type and parse accordingly — an unparseable body is a 400.
    let is_json = req
        .headers()
        .get(actix_web::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("application/json"));
    let form: MoveForm = if is_json {
        match serde_json::from_slice::<MoveForm>(&body) {
            Ok(form) => form,
            Err(err) => {
                return AppError::BadRequest(format!("invalid JSON body: {err}")).error_response();
            }
        }
    } else {
        match serde_urlencoded::from_bytes::<MoveForm>(&body) {
            Ok(form) => form,
            Err(err) => {
                return AppError::BadRequest(format!("invalid form body: {err}")).error_response();
            }
        }
    };
    let src = form.src.trim().trim_matches('/').to_string();
    let dest_dir = form.dest_dir.trim().trim_matches('/').to_string();
    if src.is_empty() {
        return AppError::BadRequest("'src' must not be empty".to_string()).error_response();
    }
    // `..` would make the relative paths ambiguous, and `resolve_within`
    // answers an escaping path with a 404 — reject it as a 400 up front so
    // the caller can tell a bad path from a missing one.
    for value in [&src, &dest_dir] {
        if value.split('/').any(|seg| seg == "..") {
            return AppError::BadRequest(format!("'{value}' must not contain '..' segments"))
                .error_response();
        }
    }
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, root)) => {
            let result: Result<(String, String, bool), AppError> = async {
                let source = resolve_dir(&root, &src).await?;
                if !source.exists() {
                    return Err(AppError::NotFound(format!("'{src}' not found")));
                }
                let dest_base = if dest_dir.is_empty() {
                    root.to_path_buf()
                } else {
                    resolve_dir(&root, &dest_dir).await?
                };
                let name = source.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
                    AppError::BadRequest("cannot determine the entry name".to_string())
                })?;
                let dest = dest_base.join(name);
                let dest_rel = if dest_dir.is_empty() {
                    name.to_string()
                } else {
                    format!("{dest_dir}/{name}")
                };
                // Already in the destination directory: a successful no-op.
                if dest == source {
                    return Ok((src, dest_rel, true));
                }
                let is_dir = source.is_dir();
                // A directory cannot move into itself or one of its own
                // descendants — that would nest the tree inside itself.
                if is_dir && dest.starts_with(&source) {
                    return Err(AppError::BadRequest(format!(
                        "cannot move '{src}' into itself or its own subtree"
                    )));
                }
                if dest.exists() {
                    return Err(AppError::Conflict(format!("'{dest_rel}' already exists")));
                }
                // Snapshot everything that would cascade-delete with the old
                // index rows, then re-point the index (the rename recipe).
                let shares = storage::snapshot_shares(pool.get_ref(), &user.id, &src).await?;
                let internals = snapshot_internal_shares(pool.get_ref(), &user.id, &src).await?;
                let members = albums::snapshot_memberships(pool.get_ref(), &user.id).await?;
                // 0.1.0-35: snapshot prior rows before dropping them so the
                // whole-tree re-index reuses unchanged files' checksums.
                let prior = storage::load_prior_rows(pool.get_ref(), &user.id).await;
                storage::remove_metadata(pool.get_ref(), &user.id, &src).await?;
                std::fs::rename(&source, &dest)?;
                if is_dir {
                    // A directory move changes every descendant's path;
                    // re-index the whole tree so their rows follow.
                    storage::sync_tree(pool.get_ref(), &user.id, &root, Some(&prior)).await?;
                } else {
                    storage::sync_entry(pool.get_ref(), &user.id, &root, &dest).await?;
                }
                storage::restore_shares(pool.get_ref(), &user.id, &shares, &src, &dest_rel).await?;
                restore_internal_shares(pool.get_ref(), &user.id, &internals, &src, &dest_rel)
                    .await?;
                albums::restore_memberships_renamed(
                    pool.get_ref(),
                    &user.id,
                    &members,
                    &src,
                    &dest_rel,
                )
                .await?;
                storage::propagate_etags(pool.get_ref(), &user.id, &root, &src).await?;
                Ok((src, dest_rel, false))
            }
            .await;
            match result {
                Ok((from, to, unchanged)) => {
                    if wants_json(&req) {
                        return HttpResponse::Ok().json(serde_json::json!({
                            "ok": true,
                            "from": from,
                            "to": to,
                            "rel": to,
                            "unchanged": unchanged,
                        }));
                    }
                    match reauthenticate(req, pool.get_ref(), &config).await {
                        Ok(user) => render_files(&user, &dest_dir, &config),
                        Err(err) => err.error_response(),
                    }
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}
