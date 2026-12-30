//! Compression: turn a file into a `.gz` or a directory into a `.tar.gz`
//! archive as a sibling entry (task A2), plus the on-the-fly tar.gz stream
//! behind `GET /files/download?file=<dir>` (0.1.0-37).
//!
//! The persisted archive is streamed into a sibling temp file off the
//! runtime thread, quota-checked against the *compressed* size, then
//! atomically renamed into place and indexed — so sync clients and the DB
//! stay consistent (the same reserve-then-publish discipline the upload and
//! move handlers use). The download stream skips all of that: the walk runs
//! on a blocking thread and its bytes ride a bounded channel straight into
//! the response body — nothing lands on disk, nothing charges quota.

use std::collections::HashSet;
use std::path::Path;

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use flate2::Compression;
use flate2::write::GzEncoder;
use tar::{Builder, EntryType, Header};

use crate::web::zip::ChannelStream;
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
/// Generic over the archive's byte sink: the sibling-file writer (task A2)
/// and the channel-backed streaming writer ([`stream_dir_tar_gz`]) share
/// this walk.
fn add_tree<W: std::io::Write>(
    builder: &mut Builder<GzEncoder<W>>,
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

/// Bridges the tar+gzip writer into the bounded streaming channel: every
/// `write` becomes one `blocking_send`, so the producer blocks when the
/// response stream falls behind and memory stays flat regardless of tree
/// size (the same discipline as the folder-share zip). A dropped receiver —
/// the client disconnected mid-download — surfaces as `BrokenPipe`, which
/// unwinds the walk.
struct ChannelWriter(tokio::sync::mpsc::Sender<Vec<u8>>);

impl std::io::Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.blocking_send(buf.to_vec()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "response stream closed")
        })?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `GET /files/download?file=<dir>` — stream the directory as a tar.gz on
/// the fly (0.1.0-37). The archive is never written to disk: the walk runs
/// on a blocking thread and its bytes ride a bounded channel into actix's
/// streaming body, so there is no quota charge and no sibling entry to
/// clean up. Symlinks are archived as symlinks (never followed) and a
/// visited `(dev, ino)` set breaks cycles — the same discipline as the
/// persisted [`compress`] handler.
pub(super) fn stream_dir_tar_gz(abs: &Path) -> HttpResponse {
    let dir_name = abs
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "archive".to_string());
    let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(8);
    let source = abs.to_path_buf();
    let prefix = dir_name.clone();
    tokio::task::spawn_blocking(move || {
        let result = (|| -> std::io::Result<()> {
            let gz = GzEncoder::new(ChannelWriter(tx), Compression::default());
            let mut builder = Builder::new(gz);
            builder.follow_symlinks(false);
            let mut visited = HashSet::new();
            add_tree(&mut builder, &source, Path::new(&prefix), &mut visited)?;
            // Finish the tar container, then flush the gzip footer; dropping
            // the writer closes the channel and ends the response body.
            builder.into_inner()?.finish()?;
            Ok(())
        })();
        if let Err(err) = result {
            tracing::debug!("directory tar.gz stream failed for '{prefix}': {err}");
        }
    });
    HttpResponse::Ok()
        .content_type("application/gzip")
        .insert_header(("Content-Disposition", tar_gz_disposition(&dir_name)))
        .streaming(ChannelStream(rx))
}

/// `Content-Disposition` for the tar.gz: an ASCII fallback plus the
/// RFC 5987 UTF-8 form so non-ASCII folder names survive every browser
/// (the same shape the folder-share zip uses).
fn tar_gz_disposition(dir_name: &str) -> String {
    let ascii: String = dir_name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!(
        "attachment; filename=\"{ascii}.tar.gz\"; filename*=UTF-8''{}.tar.gz",
        crate::web::share::pct_encode(dir_name)
    )
}
