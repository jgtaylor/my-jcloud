use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::auth::users::now_utc;
use crate::config::AppConfig;
use crate::error::AppError;

/// Absolute path of a user's WebDAV/Rsync files root.
pub fn user_root(config: &AppConfig, username: &str) -> PathBuf {
    config.server.data_dir.join("users").join(username).join("files")
}

/// Absolute path of a user's chunked-upload staging root
/// (`<data>/users/<user>/uploads`) — a sibling of the files tree, matching
/// Nextcloud's UploadHome layout. Staging lives outside the files tree so
/// file-tree PROPFIND never lists it and clients never sync it back down.
pub fn user_uploads_root(config: &AppConfig, username: &str) -> PathBuf {
    config.server.data_dir.join("users").join(username).join("uploads")
}

/// Percent-decode a captured URL path segment (spaces, unicode, etc.).
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(h) = hex {
                if let Ok(v) = u8::from_str_radix(h, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// Resolve a user-relative path to an absolute path inside the given tree
/// root, rejecting traversal outside the jail.
pub fn resolve_within(root: &Path, rel_path: &str) -> Result<PathBuf, AppError> {
    let rel = rel_path.trim_matches('/');
    let candidate = if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    let canonical = candidate
        .canonicalize()
        .unwrap_or_else(|_| candidate.clone());
    let root_canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    if !canonical.starts_with(&root_canonical) {
        return Err(AppError::NotFound(format!(
            "path '{}' escapes the user jail",
            rel_path
        )));
    }
    Ok(candidate)
}

fn short_hash(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    hex::encode(&digest[..8])
}

/// Compute the (weak) ETag of a filesystem entry.
///
/// Files: hash of (mtime, size). Directories: hash of the sorted list of
/// child names + their etags, so a change anywhere below propagates upward.
pub async fn etag_of(path: &Path) -> Result<String, AppError> {
    etag_of_inner(path).await
}

fn etag_of_inner(path: &Path) -> futures_util::future::BoxFuture<'_, Result<String, AppError>> {
    Box::pin(async move {
        let meta = std::fs::metadata(path)?;
        if meta.is_dir() {
            let mut children: Vec<String> = Vec::new();
            let mut entries = std::fs::read_dir(path)?;
            let mut names: Vec<PathBuf> =
                entries.by_ref().filter_map(|e| e.ok()).map(|e| e.path()).collect();
            names.sort();
            for child in names {
                let name = child.file_name().unwrap_or_default().to_string_lossy().to_string();
                let child_etag = etag_of(&child).await.unwrap_or_default();
                children.push(format!("{name}:{child_etag}"));
            }
            Ok(format!("\"{}\"", short_hash(&children.join("|"))))
        } else {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            Ok(format!("\"{}\"", short_hash(&format!("{}|{}", mtime, meta.len()))))
        }
    })
}

/// MIME type for a path (defaults to octet-stream).
pub fn mime_for(path: &Path) -> String {
    mime_guess::from_path(path)
        .first_or_octet_stream()
        .essence_str()
        .to_string()
}

/// Upsert one `files_metadata` row and refresh the parent directory's etag.
pub async fn sync_entry(
    pool: &SqlitePool,
    user_id: &str,
    root: &Path,
    abs_path: &Path,
) -> Result<(), AppError> {
    sync_entry_inner(pool, user_id, root, abs_path).await
}

fn sync_entry_inner<'a>(
    pool: &'a SqlitePool,
    user_id: &'a str,
    root: &'a Path,
    abs_path: &'a Path,
) -> futures_util::future::BoxFuture<'a, Result<(), AppError>> {
    Box::pin(async move {
    let rel_path = abs_path
        .strip_prefix(root)
        .unwrap_or(abs_path)
        .to_string_lossy()
        .to_string();
    if rel_path.is_empty() {
        // The files root itself: nothing to index.
        return Ok(());
    }
    let parent_path = Path::new(&rel_path)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();

    let meta = std::fs::metadata(abs_path)?;
    let is_dir = meta.is_dir() as i8;
    let size = if meta.is_dir() { 0 } else { meta.len() as i64 };
    let etag = etag_of(abs_path).await?;
    let mime = if is_dir == 1 {
        "httpd/unix-directory".to_string()
    } else {
        mime_for(abs_path)
    };
    let now = now_utc();

    sqlx::query(
        "INSERT INTO files_metadata (user_id, rel_path, parent_path, etag, mime_type, \
         size_bytes, is_dir, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(user_id, rel_path) DO UPDATE SET \
         parent_path = excluded.parent_path, etag = excluded.etag, \
         mime_type = excluded.mime_type, size_bytes = excluded.size_bytes, \
         is_dir = excluded.is_dir, updated_at = excluded.updated_at",
    )
    .bind(user_id)
    .bind(&rel_path)
    .bind(&parent_path)
    .bind(&etag)
    .bind(&mime)
    .bind(size)
    .bind(is_dir)
    .bind(&now)
    .execute(pool)
    .await?;

    // Propagate etag changes upward to the parent directory row.
    if let Some(parent) = Path::new(&rel_path).parent() {
        if !parent.as_os_str().is_empty() {
            sync_entry(pool, user_id, root, &root.join(parent)).await?;
        }
    }

    Ok(())
    })
}

/// Recursively index an entire directory tree beneath `root`.
///
/// Every entry under `root` is upserted into `files_metadata`; the root
/// itself has no row (`sync_entry` skips the empty relative path).
pub async fn sync_tree(pool: &SqlitePool, user_id: &str, root: &Path) -> Result<(), AppError> {
    if !root.exists() {
        return Ok(());
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .collect();
        entries.sort();
        for entry in entries {
            let meta = std::fs::metadata(&entry)?;
            sync_entry(pool, user_id, root, &entry).await?;
            if meta.is_dir() {
                stack.push(entry);
            }
        }
    }
    Ok(())
}

/// Remove the `files_metadata` rows for one entry (recursive for dirs).
pub async fn remove_metadata(
    pool: &SqlitePool,
    user_id: &str,
    rel_path: &str,
) -> Result<(), AppError> {
    if rel_path.is_empty() {
        sqlx::query("DELETE FROM files_metadata WHERE user_id = ?")
            .bind(user_id)
            .execute(pool)
            .await?;
    } else {
        sqlx::query(
            "DELETE FROM files_metadata WHERE user_id = ? AND \
             (rel_path = ? OR rel_path LIKE ?)",
        )
        .bind(user_id)
        .bind(rel_path)
        .bind(format!("{rel_path}/%"))
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// Recalculate and persist `users.used_bytes` for a user.
pub async fn recompute_used_bytes(
    pool: &SqlitePool,
    user_id: &str,
    root: &Path,
) -> Result<(), AppError> {
    let mut total: i64 = 0;
    if root.exists() {
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let entries: Vec<PathBuf> = std::fs::read_dir(&dir)?
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .collect();
            for entry in entries {
                let meta = std::fs::metadata(&entry)?;
                if meta.is_dir() {
                    stack.push(entry);
                } else {
                    total += meta.len() as i64;
                }
            }
        }
    }
    sqlx::query("UPDATE users SET used_bytes = ?, updated_at = ? WHERE id = ?")
        .bind(total)
        .bind(&now_utc())
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// RFC-7231 formatted last-modified timestamp for HTTP headers.
pub fn http_date(meta: &std::fs::Metadata) -> String {
    meta.modified()
        .ok()
        .map(|t| {
            let dt = chrono::DateTime::<chrono::Utc>::from(t);
            dt.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
        })
        .unwrap_or_else(|| "Thu, 01 Jan 1970 00:00:00 GMT".to_string())
}