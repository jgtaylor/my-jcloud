//! D16: file versioning.
//!
//! Every WebDAV `PUT` that overwrites a non-empty file in the files tree
//! snapshots the old content first: the bytes are RENAMED into
//! `<data>/users/<user>/files_versions/<rel>.v<version_ts>` (Nextcloud's
//! layout — a sibling of the files tree, so PROPFIND never lists it and
//! sync clients never pull it back down) and a `files_versions` row
//! records the snapshot. Version bytes count toward the user quota, as on
//! Nextcloud.
//!
//! Retention is lazy — it runs on the snapshot path that grows the store,
//! so no background task is needed and the caps are enforced before a write
//! can overshoot them:
//!
//! - per file: the newest `retention.versions_per_file` snapshots are kept
//!   (`0` disables versioning entirely);
//! - globally: total version storage may not exceed
//!   `retention.versions_space_percent` percent of the free space on the
//!   data volume (`0` disables the cap); the oldest versions overall are
//!   evicted first, across users.
//!
//! Deliberate scope limits (documented in `docs/planning/FEATURE_TRIAGE.md`):
//! only the DAV `PUT` overwrite path versions; web-UI uploads, rsync
//! re-indexing and MOVE/COPY clobbers do not snapshot (their write paths
//! predate the hook and would need their own old-content capture).
//!
//! Eviction frees quota: deleted version rows release their `size_bytes`
//! from `users.used_bytes` through the same ungated `adjust_used_bytes`
//! path the trashbin purge uses.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use sqlx::SqlitePool;

use crate::config::AppConfig;
use crate::error::AppError;
use crate::webdav::storage;

/// Absolute path of a user's version store: `<data>/users/<user>/files_versions`.
pub fn user_versions_root(config: &AppConfig, username: &str) -> PathBuf {
    config
        .server
        .data_dir
        .join("users")
        .join(username)
        .join("files_versions")
}

fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The versions space cap for `free` bytes of free space: `percent` percent
/// of it. Pure so the arithmetic is testable without a filesystem.
pub fn space_cap_bytes(free: u64, percent: u64) -> u64 {
    free.saturating_mul(percent) / 100
}

/// Free bytes on the filesystem that holds `path`, for the space cap.
/// `None` when statvfs fails — the cap is then skipped; versioning must
/// never block a write on a filesystem it cannot stat.
fn free_space_bytes(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c.as_ptr(), &mut st) };
    if rc != 0 {
        return None;
    }
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

/// One stored version.
#[derive(sqlx::FromRow)]
pub struct VersionRow {
    /// `files_versions.id`.
    pub id: i64,
    /// File-system-relative path of the versioned file.
    pub rel_path: String,
    /// Snapshot timestamp (Unix epoch seconds); doubles as the path key.
    pub version_ts: i64,
    /// Size of the stored version, in bytes.
    pub size_bytes: i64,
    /// Absolute path of the stored version bytes.
    pub storage_path: String,
}

/// Move `abs`'s current content into the version store and record it;
/// returns the `version_ts` the snapshot was stored under. Quota-neutral:
/// the old bytes were already counted (as the live file) and stay counted
/// (now as a version). The caller owns retention enforcement.
async fn rename_into_versions(
    pool: &SqlitePool,
    config: &AppConfig,
    user_id: &str,
    username: &str,
    rel: &str,
    abs: &Path,
    old_size: i64,
) -> Result<i64, AppError> {
    let versions_root = user_versions_root(config, username);
    // `.v<ts>` mirrors Nextcloud's files_versions layout. A same-second
    // collision bumps the timestamp until the name is free; the
    // UNIQUE(user_id, rel_path, version_ts) index makes a genuine
    // duplicate a retry, not corruption.
    let mut ts = now_ts();
    let mut vpath = versions_root.join(format!("{rel}.v{ts}"));
    while vpath.exists() {
        ts += 1;
        vpath = versions_root.join(format!("{rel}.v{ts}"));
    }
    if let Some(parent) = vpath.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::rename(abs, &vpath).await?;
    sqlx::query(
        "INSERT INTO files_versions (user_id, rel_path, version_ts, size_bytes, storage_path) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(user_id)
    .bind(rel)
    .bind(ts)
    .bind(old_size)
    .bind(vpath.to_string_lossy().to_string())
    .execute(pool)
    .await?;
    Ok(ts)
}

/// Snapshot an about-to-be-overwritten file (the DAV `PUT` hook): move the
/// old content into the version store, then enforce both retention rules.
pub async fn snapshot(
    pool: &SqlitePool,
    config: &AppConfig,
    user_id: &str,
    username: &str,
    rel: &str,
    abs: &Path,
    old_size: i64,
) -> Result<(), AppError> {
    rename_into_versions(pool, config, user_id, username, rel, abs, old_size).await?;
    evict_per_file(pool, config, user_id, rel).await?;
    enforce_space_cap(pool, config).await?;
    Ok(())
}

/// Retention rule 1: keep the newest `versions_per_file` snapshots of one
/// path; delete the older ones (row + bytes + quota). Runs on every
/// snapshot, so the count never exceeds the limit between writes.
async fn evict_per_file(
    pool: &SqlitePool,
    config: &AppConfig,
    user_id: &str,
    rel: &str,
) -> Result<(), AppError> {
    let keep = i64::from(config.retention.versions_per_file);
    if keep <= 0 {
        return Ok(());
    }
    let victims: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT id, size_bytes, storage_path FROM files_versions \
         WHERE user_id = ? AND rel_path = ? \
         ORDER BY version_ts DESC LIMIT -1 OFFSET ?",
    )
    .bind(user_id)
    .bind(rel)
    .bind(keep)
    .fetch_all(pool)
    .await?;
    for (id, size, path) in victims {
        delete_version(pool, user_id, id, size, Path::new(&path)).await?;
    }
    Ok(())
}

/// Delete one version: row, bytes, and its quota charge.
async fn delete_version(
    pool: &SqlitePool,
    user_id: &str,
    id: i64,
    size: i64,
    path: &Path,
) -> Result<(), AppError> {
    sqlx::query("DELETE FROM files_versions WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    match tokio::fs::remove_file(path).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    if size > 0 {
        storage::adjust_used_bytes(pool, user_id, -size).await?;
    }
    Ok(())
}

/// Retention rule 2: total version storage may not exceed
/// `versions_space_percent` percent of the free space on the data volume;
/// when it does, the oldest versions overall are evicted (across users)
/// until the total is back under the cap. `0` disables the cap; a statvfs
/// failure skips the check.
pub async fn enforce_space_cap(pool: &SqlitePool, config: &AppConfig) -> Result<(), AppError> {
    let percent = config.retention.versions_space_percent;
    if percent == 0 {
        return Ok(());
    }
    let Some(free) = free_space_bytes(&config.server.data_dir) else {
        return Ok(());
    };
    let cap = i64::try_from(space_cap_bytes(free, percent)).unwrap_or(i64::MAX);
    let total: i64 = sqlx::query_scalar("SELECT COALESCE(SUM(size_bytes), 0) FROM files_versions")
        .fetch_one(pool)
        .await?;
    if total <= cap {
        return Ok(());
    }
    let mut over = total - cap;
    let victims: Vec<(String, i64, i64, String)> = sqlx::query_as(
        "SELECT user_id, id, size_bytes, storage_path FROM files_versions \
         ORDER BY version_ts ASC",
    )
    .fetch_all(pool)
    .await?;
    for (user_id, id, size, path) in victims {
        if over <= 0 {
            break;
        }
        delete_version(pool, &user_id, id, size, Path::new(&path)).await?;
        over -= size;
    }
    Ok(())
}

/// Versions of one path, newest first.
pub async fn list(
    pool: &SqlitePool,
    user_id: &str,
    rel: &str,
) -> Result<Vec<VersionRow>, AppError> {
    let rows = sqlx::query_as(
        "SELECT id, rel_path, version_ts, size_bytes, storage_path FROM files_versions \
         WHERE user_id = ? AND rel_path = ? ORDER BY version_ts DESC",
    )
    .bind(user_id)
    .bind(rel)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// The single version `version_ts` of `rel`, if any.
pub async fn find(
    pool: &SqlitePool,
    user_id: &str,
    rel: &str,
    version_ts: i64,
) -> Result<Option<VersionRow>, AppError> {
    let row = sqlx::query_as(
        "SELECT id, rel_path, version_ts, size_bytes, storage_path FROM files_versions \
         WHERE user_id = ? AND rel_path = ? AND version_ts = ?",
    )
    .bind(user_id)
    .bind(rel)
    .bind(version_ts)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Restore `version_ts` of `rel` to the live path. The live content (if
/// any) is snapshotted first — a restore is an overwrite, and Nextcloud
/// versions the pre-restore content the same way. The whole operation is
/// quota-NEUTRAL: the restored version's bytes were already counted (as a
/// version) and the live content stays counted (as a version or as the new
/// live file), so no gate can reject a restore and no adjustment is needed.
pub async fn restore(
    pool: &SqlitePool,
    config: &AppConfig,
    user_id: &str,
    username: &str,
    rel: &str,
    version_ts: i64,
) -> Result<(), AppError> {
    let row = find(pool, user_id, rel, version_ts)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("no version {version_ts} of {rel}")))?;
    let vpath = PathBuf::from(&row.storage_path);
    if !vpath.exists() {
        return Err(AppError::NotFound(format!(
            "version {version_ts} of {rel} has no stored bytes"
        )));
    }
    let root = storage::user_root(config, username);
    let abs = root.join(rel);
    if abs.exists() {
        // Snapshot the live content first. `rename_into_versions` skips the
        // per-file eviction that `snapshot` runs: the version being restored
        // is by definition one of the older ones and must survive the
        // eviction; retention is enforced once, after the rename below.
        let live = tokio::fs::metadata(abs.as_path())
            .await
            .map(|m| m.len() as i64)
            .unwrap_or(0);
        if live > 0 {
            rename_into_versions(pool, config, user_id, username, rel, &abs, live).await?;
        }
        tokio::fs::rename(&vpath, &abs).await?;
        sqlx::query("DELETE FROM files_versions WHERE id = ?")
            .bind(row.id)
            .execute(pool)
            .await?;
        evict_per_file(pool, config, user_id, rel).await?;
        enforce_space_cap(pool, config).await?;
    } else {
        // Absent path: the parent may have been deleted with it.
        if let Some(parent) = abs.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::rename(&vpath, &abs).await?;
        sqlx::query("DELETE FROM files_versions WHERE id = ?")
            .bind(row.id)
            .execute(pool)
            .await?;
    }
    storage::sync_entry(pool, user_id, &root, &abs).await?;
    // D20: restoring a version replaces the live bytes — a change event.
    crate::db::activity::record_file_event(
        pool,
        user_id,
        username,
        crate::db::activity::action::FILE_RESTORED,
        rel,
        None,
    )
    .await;
    Ok(())
}
