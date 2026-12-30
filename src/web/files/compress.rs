//! Compression: turn a file into a `.gz` or a directory into a `.tar.gz`
//! archive as a sibling entry (task A2).
//!
//! The archive is streamed into a sibling temp file off the runtime thread,
//! quota-checked against the *compressed* size, then atomically renamed into
//! place and indexed — so sync clients and the DB stay consistent (the same
//! reserve-then-publish discipline the upload and move handlers use).

use std::collections::HashSet;
use std::path::Path;

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use flate2::Compression;
use flate2::write::GzEncoder;
use tar::{Builder, EntryType, Header};

use crate::{
    config::AppConfig,
    error::AppError,
    web::{auth_error, size_display, wants_json, web_context},
    webdav::storage,
};

use super::{reauthenticate, render_files, resolve_dir};

/// Body of `POST /files/compress` — the relative path of the file or
/// directory to compress.
#[derive(serde::Deserialize)]
pub struct CompressForm {
    pub path: String,
}

/// `POST /files/compress` — compress a file or directory into a sibling
/// archive. A file becomes `<name>.gz`; a directory becomes `<name>.tar.gz`.
pub async fn compress(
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
    let form: CompressForm = if is_json {
        match serde_json::from_slice::<CompressForm>(&body) {
            Ok(form) => form,
            Err(err) => {
                return AppError::BadRequest(format!("invalid JSON body: {err}")).error_response();
            }
        }
    } else {
        match serde_urlencoded::from_bytes::<CompressForm>(&body) {
            Ok(form) => form,
            Err(err) => {
                return AppError::BadRequest(format!("invalid form body: {err}")).error_response();
            }
        }
    };
    let path = form.path.trim().trim_matches('/').to_string();
    if path.is_empty() {
        return AppError::BadRequest("'path' must not be empty".to_string()).error_response();
    }
    // `..` would make the relative path ambiguous, and `resolve_within`
    // answers an escaping path with a 404 — reject it as a 400 up front so
    // the caller can tell a bad path from a missing one.
    if path.split('/').any(|seg| seg == "..") {
        return AppError::BadRequest(format!("'{path}' must not contain '..' segments"))
            .error_response();
    }
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, root)) => {
            let result: Result<(String, i64, String), AppError> = async {
                let source = resolve_dir(&root, &path).await?;
                if !source.exists() {
                    return Err(AppError::NotFound(format!("'{path}' not found")));
                }
                let is_dir = source.is_dir();
                let name = source.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
                    AppError::BadRequest("cannot determine the entry name".to_string())
                })?;
                let archive_name = if is_dir {
                    format!("{name}.tar.gz")
                } else {
                    format!("{name}.gz")
                };
                let dest = source.with_file_name(&archive_name);
                let dest_rel = dest
                    .strip_prefix(&root)
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|_| archive_name.clone());
                if dest.exists() {
                    return Err(AppError::Conflict(format!("'{dest_rel}' already exists")));
                }
                // Stream the archive into a sibling temp file off the runtime,
                // then quota-check the compressed size before publishing.
                let tmp =
                    dest.with_file_name(format!(".jcloud-compress-{}.tmp", uuid::Uuid::now_v7()));
                let source_for_task = source.clone();
                let tmp_for_task = tmp.clone();
                let size = tokio::task::spawn_blocking(move || {
                    let out = std::fs::File::create(&tmp_for_task)?;
                    let gz = GzEncoder::new(out, Compression::default());
                    if is_dir {
                        let mut builder = Builder::new(gz);
                        builder.follow_symlinks(false);
                        let dir_name = source_for_task
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("archive");
                        let mut visited: HashSet<(u64, u64)> = HashSet::new();
                        add_tree(
                            &mut builder,
                            &source_for_task,
                            Path::new(dir_name),
                            &mut visited,
                        )?;
                        let gz = builder.into_inner()?;
                        gz.finish()?;
                    } else {
                        let mut gz = gz;
                        let mut input = std::fs::File::open(&source_for_task)?;
                        std::io::copy(&mut input, &mut gz)?;
                        gz.finish()?;
                    }
                    std::fs::metadata(&tmp_for_task).map(|m| m.len() as i64)
                })
                .await
                .map_err(|e| AppError::Internal(format!("compress task join error: {e}")))?
                .map_err(|e| storage::fs_error(e, &tmp))?;
                // Reserve the compressed size against the quota.
                let reserved =
                    storage::try_adjust_used_bytes(pool.get_ref(), &user.id, size).await?;
                if !reserved {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(AppError::InsufficientStorage(format!(
                        "archive of {size} bytes does not fit the remaining quota"
                    )));
                }
                std::fs::rename(&tmp, &dest).map_err(|e| storage::fs_error(e, &dest))?;
                storage::sync_entry(pool.get_ref(), &user.id, &root, &dest).await?;
                let parent_rel = source
                    .parent()
                    .and_then(|p| p.strip_prefix(&root).ok())
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();
                Ok((dest_rel, size, parent_rel))
            }
            .await;
            match result {
                Ok((archive_rel, size, parent_rel)) => {
                    if wants_json(&req) {
                        return HttpResponse::Ok().json(serde_json::json!({
                            "ok": true,
                            "archive_rel": archive_rel,
                            "size": size,
                            "size_display": size_display(size),
                        }));
                    }
                    match reauthenticate(req, pool.get_ref(), &config).await {
                        Ok(user) => render_files(&user, &parent_rel, &config),
                        Err(err) => err.error_response(),
                    }
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => auth_error(err, &req),
    }
}

/// Recursively add a directory tree to the archive. Symlinks are archived as
/// symlinks (never followed) and a visited `(dev, ino)` set breaks cycles.
fn add_tree(
    builder: &mut Builder<GzEncoder<std::fs::File>>,
    dir: &Path,
    prefix: &Path,
    visited: &mut HashSet<(u64, u64)>,
) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(dir)?;
    let key = (meta.dev(), meta.ino());
    if !visited.insert(key) {
        return Ok(()); // cycle: already archived
    }
    // The directory entry itself.
    let mut header = Header::new_gnu();
    header.set_entry_type(EntryType::Directory);
    header.set_size(0);
    header.set_mode(meta.mode());
    header.set_mtime(u64::try_from(meta.mtime()).unwrap_or(0));
    builder.append_data(&mut header, prefix, std::io::empty())?;
    // Recurse into children.
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = prefix.join(entry.file_name());
        let child_meta = std::fs::symlink_metadata(&path)?;
        if child_meta.file_type().is_symlink() {
            // Archive the symlink without following it.
            let target = std::fs::read_link(&path)?;
            let mut header = Header::new_gnu();
            header.set_entry_type(EntryType::Symlink);
            header.set_size(0);
            header.set_mode(child_meta.mode());
            header.set_mtime(u64::try_from(child_meta.mtime()).unwrap_or(0));
            builder.append_link(&mut header, &name, &target)?;
        } else if child_meta.is_dir() {
            add_tree(builder, &path, &name, visited)?;
        } else {
            // Regular file (or other non-dir, non-symlink).
            builder.append_path_with_name(&path, &name)?;
        }
    }
    Ok(())
}
