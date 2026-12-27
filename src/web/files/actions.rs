//! Mutating actions on the files tree: create, rename and trash.
use actix_web::{HttpRequest, HttpResponse, ResponseError, web};

use crate::{
    config::AppConfig,
    error::AppError,
    web::{auth_error, wants_json, web_context},
    webdav::storage,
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
                    render_files(&user, &dir)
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
                storage::remove_metadata(pool.get_ref(), &user.id, &old_rel).await?;
                if dest.is_dir() {
                    // A directory rename moves every descendant's path;
                    // re-index the whole tree so their rows follow (the old
                    // rows were just removed, so nothing stale survives).
                    storage::sync_tree(pool.get_ref(), &user.id, &root).await?;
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
                        Ok(user) => render_files(&user, &form.dir),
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
                        Ok(user) => render_files(&user, &dir),
                        Err(err) => err.error_response(),
                    }
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}
