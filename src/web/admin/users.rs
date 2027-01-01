//! Admin pages: user management, offboarding with archives, and the admin
//! view of public share links.
use std::path::PathBuf;

use actix_web::{HttpRequest, HttpResponse, web};
use askama::Template;
use sha2::Digest;

use super::{load_and_render, render_dashboard, require_admin};
use crate::{
    auth::{sessions, users, users::UserRow},
    config::AppConfig,
    error::AppError,
    web::{PageContext, render, size_display, ui_auth_error},
};

/// `GET /admin`
pub async fn dashboard(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    load_and_render(&req, pool.get_ref(), &config, String::new(), false).await
}

/// Body of `POST /admin/users` — creates a new local user account.
#[derive(serde::Deserialize)]
pub struct CreateUserForm {
    username: String,
    email: String,
    #[serde(default)]
    quota_gb: Option<u64>,
}

/// `POST /admin/user`
pub async fn create_user(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<CreateUserForm>,
) -> HttpResponse {
    if let Err(err) = require_admin(&req, pool.get_ref(), &config).await {
        return ui_auth_error(err, &req);
    }
    let username = form.username.trim().to_string();
    let email = form.email.trim().to_string();
    if username.is_empty() || email.is_empty() {
        return load_and_render(
            &req,
            pool.get_ref(),
            &config,
            "username and email are required".to_string(),
            true,
        )
        .await;
    }
    match crate::auth::users::create_user(pool.get_ref(), &config, &username, &email, "user").await
    {
        Ok(user) => {
            if let Some(quota_gb) = form.quota_gb {
                // triage #12: the admin asked for an explicit quota; a
                // failed write must not report success while the user
                // silently keeps the default.
                if let Err(err) = sqlx::query("UPDATE users SET quota_bytes = ? WHERE id = ?")
                    .bind(quota_gb as i64 * 1024 * 1024 * 1024)
                    .bind(&user.id)
                    .execute(pool.get_ref())
                    .await
                {
                    let detail = AppError::from(err).user_message();
                    return load_and_render(
                        &req,
                        pool.get_ref(),
                        &config,
                        format!(
                            "user '{username}' created, but the quota update failed — {detail}"
                        ),
                        true,
                    )
                    .await;
                }
            }
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                format!("user '{username}' created"),
                false,
            )
            .await
        }
        Err(err) => {
            let message = match &err {
                AppError::Database(db) if is_unique_violation(db) => {
                    format!("a user named '{username}' already exists")
                }
                _ => err.user_message(),
            };
            load_and_render(&req, pool.get_ref(), &config, message, true).await
        }
    }
}

/// Body of `POST /admin/offboard` and `POST /admin/onboard` — the target
/// `users.id`.
#[derive(serde::Deserialize)]
pub struct UserActionForm {
    id: String,
}

/// `POST /admin/offboard` — suspend step of the offboarding lifecycle
/// (D23): `active` → `offboarding`, and every app password is revoked so
/// connected desktop/mobile clients drop at their next request.
/// Archiving is a separate admin action (`POST /admin/archive`).
pub async fn offboard(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<UserActionForm>,
) -> HttpResponse {
    let actor = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(actor) => actor,
        Err(err) => return ui_auth_error(err, &req),
    };
    let user: Option<(String, String, String)> =
        sqlx::query_as("SELECT id, username, status FROM users WHERE id = ?")
            .bind(&form.id)
            .fetch_optional(pool.get_ref())
            .await
            .ok()
            .flatten();
    let Some((user_id, username, status)) = user else {
        return load_and_render(
            &req,
            pool.get_ref(),
            &config,
            "user not found".to_string(),
            true,
        )
        .await;
    };
    if status != "active" {
        return load_and_render(
            &req,
            pool.get_ref(),
            &config,
            format!("'{username}' is not active (status: {status}) — nothing to offboard"),
            true,
        )
        .await;
    }
    let result: Result<(), AppError> = async {
        sqlx::query(
            "UPDATE users SET status = 'offboarding', offboarded_at = ?, updated_at = ? \
             WHERE id = ?",
        )
        .bind(users::now_utc())
        .bind(users::now_utc())
        .bind(&user_id)
        .execute(pool.get_ref())
        .await?;
        // Spec step 1: revoke all app passwords — connected Nextcloud
        // desktop/mobile clients drop at their next request.
        sqlx::query("DELETE FROM app_passwords WHERE user_id = ?")
            .bind(&user_id)
            .execute(pool.get_ref())
            .await?;
        Ok(())
    }
    .await;
    match result {
        Ok(()) => {
            if let Err(audit_err) =
                users::audit_lifecycle(pool.get_ref(), &actor.username, &username, "OFFBOARD", "{}")
                    .await
            {
                tracing::warn!(target: "audit", err = %audit_err, "offboard audit row failed");
            }
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                format!("user '{username}' offboarded (suspended; app passwords revoked)"),
                true,
            )
            .await
        }
        Err(err) => load_and_render(&req, pool.get_ref(), &config, err.user_message(), true).await,
    }
}

/// `POST /admin/archive` — archive step of the offboarding lifecycle
/// (D23): for an `offboarding` user, stream the files tree into a
/// verified `.tar.zstd` archive, record it with a retention deadline,
/// wipe the live data, and flip the status to `archived`.
pub async fn archive(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<UserActionForm>,
) -> HttpResponse {
    let actor = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(actor) => actor,
        Err(err) => return ui_auth_error(err, &req),
    };
    let user: Option<(String, String, String)> =
        sqlx::query_as("SELECT id, username, status FROM users WHERE id = ?")
            .bind(&form.id)
            .fetch_optional(pool.get_ref())
            .await
            .ok()
            .flatten();
    let Some((user_id, username, status)) = user else {
        return load_and_render(
            &req,
            pool.get_ref(),
            &config,
            "user not found".to_string(),
            true,
        )
        .await;
    };
    if status != "offboarding" {
        return load_and_render(
            &req,
            pool.get_ref(),
            &config,
            format!(
                "'{username}' is not offboarding (status: {status}) — run the offboard step first"
            ),
            true,
        )
        .await;
    }
    let result: Result<(String, String), AppError> = async {
        let (archive_path, checksum) = archive_user(&config, &user_id, &username).await?;
        // Integrity gate: re-hash the finished archive before anything
        // destructive happens — the wipe only runs after verification
        // (spec: "only after the archive has been verified").
        verify_archive_checksum(&archive_path, &checksum)?;
        // Checksum manifest sidecar (sha256sum format) — records the
        // archive file's own digest so `sha256sum -c` verifies the artifact.
        let manifest = manifest_path_for(&archive_path);
        let file_digest = sha256_of_file(&archive_path)?;
        let file_name = archive_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        std::fs::write(&manifest, format!("{file_digest}  {file_name}\n"))?;
        let size_bytes = std::fs::metadata(&archive_path)?.len() as i64;
        // Record the archive with its retention deadline — this is what
        // makes `retention.default_archive_days` live.
        let retain_until = (chrono::Utc::now()
            + chrono::Duration::days(config.retention.default_archive_days as i64))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
        sqlx::query(
            "INSERT INTO user_archives (id, user_id, username, archive_path, \
             sha256_checksum, size_bytes, retain_until, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(uuid::Uuid::now_v7().to_string())
        .bind(&user_id)
        .bind(&username)
        .bind(archive_path.to_string_lossy().to_string())
        .bind(&checksum)
        .bind(size_bytes)
        .bind(&retain_until)
        .bind(users::now_utc())
        .execute(pool.get_ref())
        .await?;
        // Wipe the user's live-data footprint (spec step 2).
        wipe_user_data(&config, &username)?;
        sqlx::query("DELETE FROM files_metadata WHERE user_id = ?")
            .bind(&user_id)
            .execute(pool.get_ref())
            .await?;
        sqlx::query("DELETE FROM files_versions WHERE user_id = ?")
            .bind(&user_id)
            .execute(pool.get_ref())
            .await?;
        sqlx::query("DELETE FROM trashbin WHERE user_id = ?")
            .bind(&user_id)
            .execute(pool.get_ref())
            .await?;
        sqlx::query(
            "UPDATE users SET status = 'archived', used_bytes = 0, updated_at = ? WHERE id = ?",
        )
        .bind(users::now_utc())
        .bind(&user_id)
        .execute(pool.get_ref())
        .await?;
        Ok((checksum, archive_path.to_string_lossy().to_string()))
    }
    .await;
    match result {
        Ok((checksum, archive_path)) => {
            if let Err(audit_err) = users::audit_lifecycle(
                pool.get_ref(),
                &actor.username,
                &username,
                "ARCHIVE",
                &serde_json::json!({ "archive_path": archive_path, "sha256": checksum })
                    .to_string(),
            )
            .await
            {
                tracing::warn!(target: "audit", err = %audit_err, "archive audit row failed");
            }
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                format!("user '{username}' archived (live data wiped)"),
                true,
            )
            .await
        }
        Err(err) => load_and_render(&req, pool.get_ref(), &config, err.user_message(), true).await,
    }
}

/// `POST /admin/purge` — purge step of the offboarding lifecycle (D23):
/// for an `archived` user, delete the archive artifacts (file + manifest +
/// rows) and flip the status to `purged` — terminal, no re-enable.
pub async fn purge(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<UserActionForm>,
) -> HttpResponse {
    let actor = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(actor) => actor,
        Err(err) => return ui_auth_error(err, &req),
    };
    let user: Option<(String, String, String)> =
        sqlx::query_as("SELECT id, username, status FROM users WHERE id = ?")
            .bind(&form.id)
            .fetch_optional(pool.get_ref())
            .await
            .ok()
            .flatten();
    let Some((user_id, username, status)) = user else {
        return load_and_render(
            &req,
            pool.get_ref(),
            &config,
            "user not found".to_string(),
            true,
        )
        .await;
    };
    if status != "archived" {
        return load_and_render(
            &req,
            pool.get_ref(),
            &config,
            format!("'{username}' is not archived (status: {status}) — nothing to purge"),
            true,
        )
        .await;
    }
    match purge_archives(pool.get_ref(), &user_id, &username, &actor).await {
        Ok(()) => {
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                format!("user '{username}' purged (archives deleted)"),
                true,
            )
            .await
        }
        Err(err) => load_and_render(&req, pool.get_ref(), &config, err.user_message(), true).await,
    }
}

/// Delete every archive artifact for a user — files, manifest sidecars and
/// `user_archives` rows — and flip the status to `purged`. Shared by
/// `POST /admin/purge` and the lazy retention sweep.
async fn purge_archives(
    pool: &sqlx::SqlitePool,
    user_id: &str,
    username: &str,
    actor: &UserRow,
) -> Result<(), AppError> {
    let archives: Vec<(String,)> =
        sqlx::query_as("SELECT archive_path FROM user_archives WHERE user_id = ?")
            .bind(user_id)
            .fetch_all(pool)
            .await?;
    for (archive_path,) in archives {
        let path = PathBuf::from(&archive_path);
        // Missing files are fine — the row is the record of truth.
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(manifest_path_for(&path));
    }
    sqlx::query("DELETE FROM user_archives WHERE user_id = ?")
        .bind(user_id)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE users SET status = 'purged', updated_at = ? WHERE id = ?")
        .bind(users::now_utc())
        .bind(user_id)
        .execute(pool)
        .await?;
    users::audit_lifecycle(pool, &actor.username, username, "PURGE", "{}").await?;
    Ok(())
}

/// D23 retention sweep: purge `archived` users whose retention deadline has
/// passed. Rides the admin-page render (the trashbin lazy-purge precedent) —
/// failures are logged, never fatal to the render.
pub(crate) async fn sweep_expired_archives(pool: &sqlx::SqlitePool, actor: &UserRow) {
    let expired: Vec<(String, String)> = sqlx::query_as(
        "SELECT u.id, u.username FROM users u \
         JOIN user_archives a ON a.user_id = u.id \
         WHERE u.status = 'archived' \
         GROUP BY u.id, u.username \
         HAVING MAX(a.retain_until) < ?",
    )
    .bind(users::now_utc())
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    for (user_id, username) in expired {
        if let Err(err) = purge_archives(pool, &user_id, &username, actor).await {
            tracing::warn!(target: "audit", err = %err, %username, "expired-archive purge failed");
        }
    }
}

/// Writer that hashes every byte on its way to the wrapped writer — the
/// archive's contents digest is computed while the tar stream is written,
/// so the offboard flow never has to decompress the artifact to record it.
/// Only the bytes the inner writer actually consumes are hashed: the zstd
/// encoder can perform short writes on incompressible input, and the
/// remainder is re-passed by `write_all` (hashing it again would double
/// the overlapping tails).
struct Sha256Writer<W: std::io::Write> {
    inner: W,
    hasher: sha2::Sha256,
}

impl<W: std::io::Write> Sha256Writer<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            hasher: sha2::Sha256::new(),
        }
    }

    fn into_inner(self) -> (W, [u8; 32]) {
        (self.inner, self.hasher.finalize().into())
    }
}

impl<W: std::io::Write> std::io::Write for Sha256Writer<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.hasher.update(&buf[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Tar + zstd the user's files tree into `<data>/archives/`. Returns the
/// archive path and the SHA-256 (hex) of the uncompressed contents,
/// computed while writing.
async fn archive_user(
    config: &AppConfig,
    _user_id: &str,
    username: &str,
) -> Result<(PathBuf, String), AppError> {
    let root = crate::webdav::storage::user_root(config, username);
    let archives_dir = config.server.data_dir.join("archives");
    std::fs::create_dir_all(&archives_dir)?;
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let archive_path = archives_dir.join(format!("{username}-{stamp}.tar.zstd"));

    let file = std::fs::File::create(&archive_path)?;
    let encoder = zstd::Encoder::new(file, 3)?;
    let mut hasher = Sha256Writer::new(encoder);
    {
        let mut archive = tar::Builder::new(&mut hasher);
        if root.exists() {
            archive.append_dir_all(username, &root)?;
        }
        archive.finish()?;
    }
    let (encoder, digest) = hasher.into_inner();
    let _file = encoder.finish()?;
    Ok((archive_path, hex::encode(digest)))
}

/// Path of the checksum manifest sidecar for an archive
/// (`<archive>.sha256`, sha256sum format).
fn manifest_path_for(archive_path: &std::path::Path) -> PathBuf {
    let mut s = std::ffi::OsString::from(archive_path.as_os_str());
    s.push(".sha256");
    PathBuf::from(s)
}

/// SHA-256 (hex) of every byte read from `reader` — used both for the
/// write-time contents digest and the decompress-verify pass.
fn sha256_of_reader<R: std::io::Read>(mut reader: R) -> Result<String, AppError> {
    let mut hasher = sha2::Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// SHA-256 (hex) of the archive file itself — the manifest sidecar records
/// this so `sha256sum -c` can verify the artifact (the DB column holds the
/// decompressed-contents digest computed while writing).
fn sha256_of_file(path: &std::path::Path) -> Result<String, AppError> {
    sha256_of_reader(std::fs::File::open(path)?)
}

/// Integrity gate (D23: wipe only after verification): decompress the
/// archive and re-hash its contents against the digest computed while
/// writing. A corrupted artifact (bit flip, partial write) fails here
/// instead of silently losing data in the wipe.
fn verify_archive_checksum(path: &std::path::Path, expected_hex: &str) -> Result<(), AppError> {
    let decoder = zstd::Decoder::new(std::fs::File::open(path)?)?;
    let actual = sha256_of_reader(decoder)?;
    if actual != expected_hex {
        return Err(AppError::Internal(format!(
            "archive verification failed for {}: wrote {expected_hex}, read back {actual}",
            path.display()
        )));
    }
    Ok(())
}

/// D23 wipe: remove the children of the user's live-data directories
/// (`files`, `files_versions`, `trashbin`, `uploads`), keeping the
/// directories themselves. Runs only after the archive is verified.
fn wipe_user_data(config: &AppConfig, username: &str) -> Result<(), AppError> {
    let user_dir = config.server.data_dir.join("users").join(username);
    for sub in ["files", "files_versions", "trashbin", "uploads"] {
        let dir = user_dir.join(sub);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries {
                let path = entry?.path();
                if path.is_dir() {
                    std::fs::remove_dir_all(&path)?;
                } else {
                    std::fs::remove_file(&path)?;
                }
            }
        }
    }
    Ok(())
}

/// `POST /admin/onboard` — re-enable a suspended (`offboarding`) or
/// archived user. `purged` accounts are terminal (their archives are gone);
/// app passwords stay revoked across the lifecycle — clients
/// re-authenticate when the user is re-enabled.
pub async fn onboard(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<UserActionForm>,
) -> HttpResponse {
    if let Err(err) = require_admin(&req, pool.get_ref(), &config).await {
        return ui_auth_error(err, &req);
    }
    let user: Option<(String, String, String)> =
        sqlx::query_as("SELECT id, username, status FROM users WHERE id = ?")
            .bind(&form.id)
            .fetch_optional(pool.get_ref())
            .await
            .ok()
            .flatten();
    let Some((user_id, username, status)) = user else {
        return load_and_render(
            &req,
            pool.get_ref(),
            &config,
            "user not found".to_string(),
            true,
        )
        .await;
    };
    match status.as_str() {
        "offboarding" | "archived" => {
            let result: Result<(), AppError> = async {
                sqlx::query(
                    "UPDATE users SET status = 'active', offboarded_at = NULL, updated_at = ? \
                     WHERE id = ?",
                )
                .bind(users::now_utc())
                .bind(&user_id)
                .execute(pool.get_ref())
                .await?;
                Ok(())
            }
            .await;
            match result {
                Ok(()) => {
                    load_and_render(
                        &req,
                        pool.get_ref(),
                        &config,
                        format!("user '{username}' re-enabled"),
                        true,
                    )
                    .await
                }
                Err(err) => {
                    let message = err.user_message();
                    load_and_render(&req, pool.get_ref(), &config, message, true).await
                }
            }
        }
        "purged" => load_and_render(
            &req,
            pool.get_ref(),
            &config,
            format!(
                "'{username}' is purged — archives are gone; re-provision to bring the account back"
            ),
            true,
        )
        .await,
        "active" => {
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                format!("'{username}' is already active"),
                true,
            )
            .await
        }
        other => {
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                format!("unexpected status '{other}' for user '{username}'"),
                true,
            )
            .await
        }
    }
}

/// `POST /admin/reindex` — rebuild the metadata index. An optional `user`
/// form field re-indexes just that one user; with no field, every active
/// user is rebuilt. 0.1.0-35: prior rows are snapshotted first so unchanged
/// files keep their checksums instead of being re-read in full.
#[derive(serde::Deserialize)]
pub struct ReindexForm {
    /// Empty = all active users; otherwise the single username to rebuild.
    #[serde(default)]
    user: String,
}

/// Rebuild the metadata index for one user (when `user` is set) or every
/// active user. See [`ReindexForm`] for the 0.1.0-35 checksum-reuse notes.
pub async fn reindex(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<ReindexForm>,
) -> HttpResponse {
    let actor = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(actor) => actor,
        Err(err) => return ui_auth_error(err, &req),
    };
    let want = form.user.trim();
    let users = if want.is_empty() {
        sqlx::query_as::<_, (String, String)>(
            "SELECT id, username FROM users WHERE status = 'active'",
        )
        .fetch_all(pool.get_ref())
        .await
    } else {
        sqlx::query_as::<_, (String, String)>("SELECT id, username FROM users WHERE username = ?")
            .bind(want)
            .fetch_all(pool.get_ref())
            .await
    };
    let mut count = 0usize;
    if let Ok(users) = users {
        for (user_id, username) in users {
            let root = crate::webdav::storage::user_root(&config, &username);
            // Full re-index: drop stale rows (files deleted outside the DAV
            // API) before rebuilding from what is on disk now. Snapshot the
            // user's shares first — `public_shares.file_id` cascades on
            // delete, so without this every share would die with the old
            // rows even though the files survive.
            let shares = crate::webdav::storage::snapshot_shares(pool.get_ref(), &user_id, "")
                .await
                .unwrap_or_default();
            // Album memberships die with the same cascade — snapshot them
            // alongside the shares and re-insert after the re-index.
            let members = crate::webdav::albums::snapshot_memberships(pool.get_ref(), &user_id)
                .await
                .unwrap_or_default();
            // 0.1.0-35: snapshot prior rows BEFORE dropping them so the
            // rebuild reuses unchanged files' checksums (a full re-hash of a
            // media tree used to dominate the re-index wall time).
            let prior = crate::webdav::storage::load_prior_rows(pool.get_ref(), &user_id).await;
            if crate::webdav::storage::remove_metadata(pool.get_ref(), &user_id, "")
                .await
                .is_ok()
                && crate::webdav::storage::sync_tree(pool.get_ref(), &user_id, &root, Some(&prior))
                    .await
                    .is_ok()
            {
                // triage #10: fire-and-forget context — log the failure
                // instead of swallowing it silently.
                if let Err(err) = crate::webdav::storage::restore_shares(
                    pool.get_ref(),
                    &user_id,
                    &shares,
                    "",
                    "",
                )
                .await
                {
                    tracing::warn!(%err, %user_id, "share restore after offboard re-index failed");
                }
                // triage #10: fire-and-forget context — log the failure
                // instead of swallowing it silently.
                if let Err(err) =
                    crate::webdav::albums::restore_memberships(pool.get_ref(), &user_id, &members)
                        .await
                {
                    tracing::warn!(%err, %user_id, "album membership restore after offboard re-index failed");
                }
                let _ =
                    crate::webdav::storage::recompute_used_bytes(pool.get_ref(), &user_id).await;
                count += 1;
            }
        }
    }
    // D23: the re-index is an admin lifecycle event — record it.
    if let Err(audit_err) = users::audit_lifecycle(
        pool.get_ref(),
        &actor.username,
        "*",
        "REINDEX",
        &serde_json::json!({ "users": count }).to_string(),
    )
    .await
    {
        tracing::warn!(target: "audit", err = %audit_err, "reindex audit row failed");
    }
    load_and_render(
        &req,
        pool.get_ref(),
        &config,
        format!("re-indexed {count} users"),
        false,
    )
    .await
}

/// Body of `POST /admin/password` — the target user and their new local
/// login password.
#[derive(serde::Deserialize)]
pub struct SetPasswordForm {
    id: String,
    password: String,
}

/// `POST /admin/password` — set or reset a user's local login password.
///
/// This is the admin-side escape hatch for accounts provisioned through
/// reverse-proxy auth (or with no password yet): the new Argon2id hash is
/// stored on the `users` row and enables the local-login fallback channel.
pub async fn set_password(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<SetPasswordForm>,
) -> HttpResponse {
    if let Err(err) = require_admin(&req, pool.get_ref(), &config).await {
        return ui_auth_error(err, &req);
    }
    let password = form.password.trim();
    if password.is_empty() {
        return load_and_render(
            &req,
            pool.get_ref(),
            &config,
            "password must not be empty".to_string(),
            true,
        )
        .await;
    }
    // SEC-ARCH: password policy (minimum length) — this is a set-site.
    if let Err(err) = crate::auth::passwords::check_policy(password) {
        return load_and_render(&req, pool.get_ref(), &config, err.user_message(), true).await;
    }
    let target: Option<(String, String)> =
        sqlx::query_as("SELECT id, username FROM users WHERE id = ?")
            .bind(&form.id)
            .fetch_optional(pool.get_ref())
            .await
            .ok()
            .flatten();
    let Some((user_id, username)) = target else {
        return load_and_render(
            &req,
            pool.get_ref(),
            &config,
            "user not found".to_string(),
            true,
        )
        .await;
    };

    let result: Result<(), AppError> = async {
        let hash = crate::auth::passwords::hash_password(password)?;
        users::set_password(pool.get_ref(), &user_id, &hash).await?;
        users::audit_password_set(pool.get_ref(), &username, &username).await?;
        // A password change ends all existing sessions for that user.
        sessions::revoke_sessions_before(pool.get_ref(), &user_id, chrono::Utc::now().timestamp())
            .await
    }
    .await;

    match result {
        Ok(()) => {
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                format!("local password set for '{username}'"),
                false,
            )
            .await
        }
        Err(err) => {
            let message = err.user_message();
            load_and_render(&req, pool.get_ref(), &config, message, true).await
        }
    }
}

/// Share links (admin view of public access).
///
/// Body of `POST /admin/share-delete` — the public-link token to revoke.
#[derive(serde::Deserialize)]
pub struct ShareActionForm {
    token: String,
}

/// `POST /admin/share-delete` — revoke any user's public share link from the
/// admin console (the token scopes the delete; no owner check — admins see
/// everything). Re-renders the dashboard with a confirmation message.
pub async fn share_delete(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<ShareActionForm>,
) -> HttpResponse {
    if let Err(err) = require_admin(&req, pool.get_ref(), &config).await {
        return ui_auth_error(err, &req);
    }
    let token = form.token.trim().to_string();
    if token.is_empty() {
        return load_and_render(
            &req,
            pool.get_ref(),
            &config,
            "share token is required".to_string(),
            true,
        )
        .await;
    }
    let result = sqlx::query("DELETE FROM public_shares WHERE token = ?")
        .bind(&token)
        .execute(pool.get_ref())
        .await;
    match result {
        Ok(rows) if rows.rows_affected() > 0 => {
            load_and_render(
                &req,
                pool.get_ref(),
                &config,
                format!("share '{token}' revoked"),
                false,
            )
            .await
        }
        Ok(_) => {
            let message = format!("share '{token}' not found");
            load_and_render(&req, pool.get_ref(), &config, message, true).await
        }
        Err(err) => {
            let message = AppError::Database(err).user_message();
            load_and_render(&req, pool.get_ref(), &config, message, true).await
        }
    }
}

// ---------------------------------------------------------------------------
// Edit user (profile / role / status / quota)
// ---------------------------------------------------------------------------

const GIB: i64 = 1024 * 1024 * 1024;

/// Row shape of the target-user lookup used by the edit handlers:
/// `(id, username, email, display_name, role, status, quota_bytes, used_bytes)`.
type EditTargetRow = (String, String, String, String, String, String, i64, i64);

/// Field values for rendering the edit form — either the stored values (GET)
/// or the submitted values (POST validation-error re-render).
struct EditFormView {
    id: String,
    username: String,
    email: String,
    display_name: String,
    role: String,
    status: String,
    quota_gib_input: String,
    used_display: String,
}

#[derive(Template)]
#[template(path = "admin_edit.html")]
struct AdminEditTemplate {
    /// Shared chrome (the acting admin's own identity/quota), rendered by
    /// `base.html`.
    page: PageContext,
    // the edited user
    target: EditFormView,
    target_offboarded: bool,
    message: String,
}

async fn load_edit_target(pool: &sqlx::SqlitePool, id: &str) -> Option<EditTargetRow> {
    sqlx::query_as::<_, EditTargetRow>(
        "SELECT id, username, email, display_name, role, status, quota_bytes, used_bytes \
         FROM users WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

fn render_edit_page(
    admin: &UserRow,
    config: &AppConfig,
    target: EditFormView,
    offboarded: bool,
    message: String,
) -> HttpResponse {
    render(AdminEditTemplate {
        page: PageContext::from_user_with_config(admin, "admin", config),
        target,
        target_offboarded: offboarded,
        message,
    })
}

/// `GET /admin/edit?id=<uuid>` — render the edit form pre-filled with the
/// target user's current values. Admin-only (`require_admin` → 403).
pub async fn edit_user_form(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    query: web::Query<EditUserQuery>,
) -> HttpResponse {
    let admin = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(admin) => admin,
        Err(err) => return ui_auth_error(err, &req),
    };
    let target = match load_edit_target(pool.get_ref(), &query.id).await {
        Some(target) => target,
        None => {
            return render_dashboard(
                &admin,
                pool.get_ref(),
                &config,
                "user not found".to_string(),
                true,
            )
            .await;
        }
    };
    let (id, username, email, display_name, role, status, quota_bytes, used_bytes) = target;
    let quota_gib_input = if quota_bytes < 0 {
        String::new()
    } else {
        (quota_bytes / GIB).to_string()
    };
    render_edit_page(
        &admin,
        &config,
        EditFormView {
            id,
            username,
            email,
            display_name,
            role,
            status: status.clone(),
            quota_gib_input,
            used_display: size_display(used_bytes),
        },
        lifecycle_status(&status),
        String::new(),
    )
}

/// True when a status belongs to the offboarding state machine
/// (`offboarding`/`archived`/`purged`, plus legacy `offboarded`) rather than
/// the edit form's `active`/`suspended` select. Lifecycle states are changed
/// only through the Offboard/Archive/Purge/Re-enable buttons.
fn lifecycle_status(status: &str) -> bool {
    !matches!(status, "active" | "suspended")
}

/// Query params for `GET /admin/users/edit` — which `users.id` to edit.
#[derive(serde::Deserialize)]
pub struct EditUserQuery {
    id: String,
}

/// Body of `POST /admin/users/edit` — the profile fields replacing the
/// user's row.
#[derive(serde::Deserialize)]
pub struct EditUserForm {
    id: String,
    display_name: String,
    email: String,
    role: String,
    /// Empty when the target is in a lifecycle state (the select is disabled
    /// client-side).
    #[serde(default)]
    status: String,
    /// GiB as text; empty means unlimited.
    #[serde(default)]
    quota_gb: String,
}

/// `POST /admin/edit` — validate and apply the edit, then return to the
/// dashboard with a confirmation message.
///
/// Guardrails: email must stay unique (excluding the target); role must be
/// `admin`/`user`; status must be `active`/`suspended` (lifecycle targets —
/// `offboarding`/`archived`/`purged` — keep their status; use the
/// Offboard/Archive/Purge/Re-enable buttons for the lifecycle); demoting or
/// suspending the last active admin is rejected. Every applied change is
/// audit-logged as `USER_EDIT` with an old→new diff; suspending also revokes
/// the target's existing sessions.
pub async fn edit_user_save(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    form: web::Form<EditUserForm>,
) -> HttpResponse {
    let admin = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(admin) => admin,
        Err(err) => return ui_auth_error(err, &req),
    };
    let target = match load_edit_target(pool.get_ref(), &form.id).await {
        Some(target) => target,
        None => {
            return render_dashboard(
                &admin,
                pool.get_ref(),
                &config,
                "user not found".to_string(),
                true,
            )
            .await;
        }
    };
    let (t_id, t_username, t_email, t_display, t_role, t_status, t_quota, t_used) = target;

    let display_name = form.display_name.trim().to_string();
    let email = form.email.trim().to_string();
    let role = form.role.trim().to_string();
    let status = form.status.trim().to_string();
    let quota_raw = form.quota_gb.trim().to_string();

    // Re-render helper: submitted values on validation failure, stored values
    // otherwise (only the stored path needs the used-bytes display).
    let render_with_error = |message: String| {
        render_edit_page(
            &admin,
            &config,
            EditFormView {
                id: t_id.clone(),
                username: t_username.clone(),
                email: if email.is_empty() {
                    t_email.clone()
                } else {
                    email.clone()
                },
                display_name: if display_name.is_empty() {
                    t_display.clone()
                } else {
                    display_name.clone()
                },
                role: if role.is_empty() {
                    t_role.clone()
                } else {
                    role.clone()
                },
                status: if status.is_empty() {
                    t_status.clone()
                } else {
                    status.clone()
                },
                quota_gib_input: quota_raw.clone(),
                used_display: size_display(t_used),
            },
            lifecycle_status(&t_status),
            message,
        )
    };

    if display_name.is_empty() {
        return render_with_error("display name is required".to_string());
    }
    if email.is_empty() {
        return render_with_error("email is required".to_string());
    }
    if role != "admin" && role != "user" {
        return render_with_error("role must be admin or user".to_string());
    }

    // Lifecycle targets (offboarding/archived/purged) keep their status here;
    // the dashboard's state-machine buttons remain the way to change it.
    let effective_status = if lifecycle_status(&t_status) || status.is_empty() {
        t_status.clone()
    } else {
        status.clone()
    };
    if effective_status != "active" && effective_status != "suspended" {
        return render_with_error("status must be active or suspended".to_string());
    }

    // Email uniqueness (excluding the target's own row).
    let email_taken: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE email = ? AND id != ?")
            .bind(&email)
            .bind(&t_id)
            .fetch_one(pool.get_ref())
            .await
            .unwrap_or(1);
    if email_taken > 0 {
        return render_with_error("email is already used by another account".to_string());
    }

    // Quota: blank = unlimited (-1 bytes); otherwise a whole number of GiB.
    let quota_bytes = if quota_raw.is_empty() {
        -1i64
    } else {
        match quota_raw.parse::<i64>() {
            Ok(gib) if gib > 0 => match gib.checked_mul(GIB) {
                Some(bytes) => bytes,
                None => return render_with_error("quota is too large".to_string()),
            },
            _ => {
                return render_with_error(
                    "quota must be a positive whole number of GiB (or blank for unlimited)"
                        .to_string(),
                );
            }
        }
    };

    // Last-active-admin protection: demoting or suspending the only active
    // admin would lock everyone out of the Admin Console.
    if t_role == "admin"
        && t_status == "active"
        && (role != "admin" || effective_status != "active")
    {
        let other_admins: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM users WHERE role = 'admin' AND status = 'active' AND id != ?",
        )
        .bind(&t_id)
        .fetch_one(pool.get_ref())
        .await
        .unwrap_or(0);
        if other_admins == 0 {
            return render_with_error("cannot demote or suspend the last active admin".to_string());
        }
    }

    // Apply the edit.
    let update = sqlx::query(
        "UPDATE users SET display_name = ?, email = ?, role = ?, status = ?, \
         quota_bytes = ?, updated_at = ? WHERE id = ?",
    )
    .bind(&display_name)
    .bind(&email)
    .bind(&role)
    .bind(&effective_status)
    .bind(quota_bytes)
    .bind(crate::auth::users::now_utc())
    .bind(&t_id)
    .execute(pool.get_ref())
    .await;
    if let Err(err) = update {
        let message = AppError::Database(err).user_message();
        return render_with_error(message);
    }

    // Audit only the fields that actually changed.
    let mut changes = serde_json::Map::new();
    if display_name != t_display {
        changes.insert(
            "display_name".to_string(),
            serde_json::json!({ "from": t_display, "to": display_name }),
        );
    }
    if email != t_email {
        changes.insert(
            "email".to_string(),
            serde_json::json!({ "from": t_email, "to": email }),
        );
    }
    if role != t_role {
        changes.insert(
            "role".to_string(),
            serde_json::json!({ "from": t_role, "to": role }),
        );
    }
    if effective_status != t_status {
        changes.insert(
            "status".to_string(),
            serde_json::json!({ "from": t_status, "to": effective_status }),
        );
    }
    if quota_bytes != t_quota {
        changes.insert(
            "quota_bytes".to_string(),
            serde_json::json!({ "from": t_quota, "to": quota_bytes }),
        );
    }

    let change_count = changes.len();
    let audit_result: Result<(), AppError> = async {
        if change_count > 0 {
            users::audit_user_edit(
                pool.get_ref(),
                &admin.username,
                &t_username,
                &serde_json::Value::Object(changes).to_string(),
            )
            .await?;
            // Suspending ends the user's existing sessions immediately.
            if effective_status == "suspended" && t_status != "suspended" {
                sessions::revoke_sessions_before(
                    pool.get_ref(),
                    &t_id,
                    chrono::Utc::now().timestamp(),
                )
                .await?;
            }
        }
        Ok(())
    }
    .await;
    if let Err(err) = audit_result {
        let message = format!(
            "user '{t_username}' updated, but the audit write failed — {}",
            err.user_message()
        );
        return render_with_error(message);
    }

    let message = if change_count == 0 {
        format!("user '{t_username}' unchanged")
    } else {
        format!("user '{t_username}' updated ({change_count} field(s) changed)")
    };

    // Re-read the acting admin before rendering: the edit may have changed
    // the admin's own role/quota (e.g. a self-demotion), and rendering via
    // `load_and_render` would re-run the admin check and 403 the demoted
    // self. On lookup failure the stale row is good enough to render.
    let fresh_admin = users::get_user_by_id(pool.get_ref(), &admin.id)
        .await
        .ok()
        .flatten();
    render_dashboard(
        fresh_admin.as_ref().unwrap_or(&admin),
        pool.get_ref(),
        &config,
        message,
        false,
    )
    .await
}

/// True when a sqlx error is a UNIQUE-constraint violation — mirrors the
/// helper in `groups.rs`; kept local so each admin module stays
/// self-contained. Used to turn the `users.username` UNIQUE hit into a
/// friendly flash instead of a raw database message.
fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db_err) if db_err.is_unique_violation())
}
#[cfg(test)]
mod tests {
    use super::*;

    /// Pseudo-random incompressible bytes (LCG). Real trees of photos and
    /// media rarely compress: zstd's 32 KiB output buffer fills before the
    /// input is consumed, so the encoder performs short writes. The digest
    /// hasher must only account for the bytes the inner writer consumed.
    fn incompressible(len: usize, seed: u32) -> Vec<u8> {
        let mut state = seed.wrapping_mul(2654435761) | 1;
        (0..len)
            .map(|_| {
                state = state.wrapping_mul(2654435761).wrapping_add(1013904223);
                (state >> 24) as u8
            })
            .collect()
    }

    fn write_file(path: &std::path::Path, data: Vec<u8>) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }

    #[test]
    fn archive_user_digest_matches_decompressed_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = AppConfig::default();
        config.server.data_dir = tmp.path().to_path_buf();
        let root = tmp.path().join("users").join("repro").join("files");
        // Mixed tree: incompressible media (forces zstd short writes) plus text.
        write_file(
            &root.join("photos/a.jpg"),
            incompressible(2 * 1024 * 1024, 1),
        );
        write_file(
            &root.join("photos/b.jpg"),
            incompressible(2 * 1024 * 1024, 2),
        );
        write_file(
            &root.join("video/c.mp4"),
            incompressible(3 * 1024 * 1024, 3),
        );
        write_file(&root.join("notes.txt"), b"offboarding notes\n".to_vec());

        let rt = tokio::runtime::Runtime::new().unwrap();
        let (path, digest) = rt.block_on(archive_user(&config, "uid", "repro")).unwrap();
        verify_archive_checksum(&path, &digest).unwrap();
    }

    /// Cross-check against the real offboarding tree that failed in prod
    /// (copied to /tmp/bobrepro/data; skipped when absent).
    #[test]
    fn archive_user_real_tree_regression() {
        let data_dir = std::path::Path::new("/tmp/bobrepro/data");
        if !data_dir.exists() {
            return;
        }
        let mut config = AppConfig::default();
        config.server.data_dir = data_dir.to_path_buf();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (path, digest) = rt.block_on(archive_user(&config, "uid", "bob")).unwrap();
        verify_archive_checksum(&path, &digest).unwrap();
    }
}
