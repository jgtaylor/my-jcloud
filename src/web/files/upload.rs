//! Multipart file uploads into a directory.
//!
//! The request runs in three phases: [`stage_multipart`] drains the body
//! into staging temp files (with a mid-stream quota gate), the final quota
//! check runs, then [`commit_upload`] renames the temps onto their targets
//! and indexes everything. A staging failure part-way through the stream
//! leaves the `.part` orphans in [`StagingScratch`], which the handler's
//! error path cleans up.
//!
//! D17: `stage_multipart` takes a `locked_target` — an upload-only public
//! share pins every part to its drop folder, and a client-supplied `dir`
//! field cannot redirect the write (the anonymous file-drop handler in
//! [`crate::web::share`] is the only caller that passes `Some`).
use std::path::{Path, PathBuf};

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use futures_util::StreamExt;

use crate::{
    auth::users::UserRow,
    config::AppConfig,
    error::AppError,
    web::{auth_error, wants_json, web_context},
    webdav::storage,
};

use super::{decode_rel, reauthenticate, render_files, resolve_dir, sanitize_rel_path};

/// Request-scoped staging bookkeeping: the temp files created and the
/// target directory. Kept outside the staging result so the handler's
/// error path can clean up every `.part` orphan even when staging fails
/// mid-stream (client cancel, stalled transfer, EOF without the closing
/// boundary would otherwise orphan them — and a re-index in between would
/// then index them as real files).
///
/// `pub(crate)` fields so the D17 file-drop handler in
/// [`crate::web::share`] can read the staged orphans for its own cleanup.
#[derive(Default)]
pub(crate) struct StagingScratch {
    /// Every staging temp file created during this request.
    pub(crate) staged: Vec<PathBuf>,
    /// The upload target directory — the walk boundary for pruning the
    /// staging directories created between it and the staged files.
    pub(crate) target_dir: Option<PathBuf>,
}

/// One staged file part awaiting commit.
struct StagedFile {
    /// Sanitized relative name, as echoed in the JSON response.
    name: String,
    /// Final destination path.
    path: PathBuf,
    /// Staging temp file beside the destination.
    tmp: PathBuf,
    /// Bytes written to the temp file.
    written: i64,
}

/// Everything the commit phase needs from a successfully staged upload.
/// `pub(crate)`: the D17 file-drop handler consumes it after staging.
pub(crate) struct StagedUpload {
    /// The target directory as the client sent it (decoded); echoed back in
    /// the JSON response.
    dir: String,
    /// Client-supplied mtimes (epoch seconds), positionally paired with
    /// [`StagedUpload::files`].
    mtimes: Vec<String>,
    /// Staged file parts awaiting commit.
    files: Vec<StagedFile>,
    /// Empty-folder markers (`dname` fields), created + indexed after the
    /// file writes so directory etags reflect any files inside them.
    dnames: Vec<PathBuf>,
    /// Bytes overwritten at the targets (they come off the quota books).
    pub(crate) overwritten: i64,
    /// Bytes received this request (the final quota check).
    pub(crate) incoming: i64,
}

/// Outcome of draining one multipart `file` field into its staging temp
/// file (N1, naming audit 2026-12-23): the streaming loop exits via this
/// named enum instead of `break true` / `break false`, so the exit
/// convention is name-carried.
enum StagingOutcome {
    /// The field drained to EOF and every chunk was written.
    Stored,
    /// The running-quota check tripped mid-stream; the caller rejects the
    /// upload with 507 before any commit.
    QuotaExceeded,
}

/// Remove the staging directories the upload created under its target:
/// each staged file lives at `target/.{first-segment}/{rest}/<name>.<nanos>.part`,
/// so every directory between the target and the staged file is staging
/// (the first segment is hidden, deeper segments keep their user-chosen
/// names). Only directories that are now empty are removed, deepest first
/// so a parent becomes empty before its turn. A directory still holding
/// content — user content merged with staging, or another in-flight upload's
/// files — is left alone (its rmdir fails on ENOTEMPTY).
///
/// `pub(crate)`: the D17 file-drop handler's error path prunes with the
/// share's drop folder as the target.
pub(crate) fn prune_empty_staging_dirs(staged: &[PathBuf], target: &Path) {
    let mut dirs: Vec<&Path> = Vec::new();
    for p in staged {
        let mut dir = p.parent();
        while let Some(d) = dir {
            if d == target {
                break;
            }
            dirs.push(d);
            dir = d.parent();
        }
    }
    dirs.sort_unstable_by_key(|d| std::cmp::Reverse(d.components().count()));
    dirs.dedup();
    for dir in dirs {
        let empty = std::fs::read_dir(dir)
            .map(|mut it| it.next().is_none())
            .unwrap_or(false);
        if empty {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// Record the parent directory of a just-upserted entry (if any and not yet
/// tracked) so the upload commit can propagate ETags once per touched
/// directory instead of once per entry.
fn track_touched_parent(touched: &mut Vec<String>, root: &Path, abs: &Path) {
    if let Ok(rel) = abs.strip_prefix(root)
        && let Some(parent) = rel.parent()
        && !parent.as_os_str().is_empty()
    {
        let p = parent.to_string_lossy().to_string();
        if !touched.contains(&p) {
            touched.push(p);
        }
    }
}

/// Drain the multipart body into staging temp files.
///
/// The `dir` field travels inside the multipart body (the tree UI's XHR and
/// the classic upload form both encode it first), so it is consumed from the
/// stream before the file fields. Each `file` field is paired positionally
/// with an `mtime` field (epoch seconds, `File.lastModified`), which the
/// commit restores on disk before indexing.
///
/// **Directory trees:** a `file` field's *filename* may carry a relative path
/// (`filename="Photos/2024/beach.jpg"`, as the tree UI sends when a whole
/// folder is dropped). Intermediate directories are created on demand; the
/// response's `saved` entries then contain those relative paths. Empty
/// folders (which carry no file bytes) travel as `dname` fields with a
/// relative path. A plain filename (`filename="note.md"`) behaves exactly
/// as before.
///
/// **D17 locked target:** when `locked_target` is `Some`, every part lands
/// in that directory (created at commit) and a client-supplied `dir` field
/// is decoded for bookkeeping only — it cannot redirect the write. This is
/// how an upload-only public share (file drop) pins anonymous uploads to
/// its drop folder; the authenticated handler passes `None` and keeps the
/// `dir`-field behaviour unchanged.
pub(crate) async fn stage_multipart(
    multipart: &mut actix_multipart::Multipart,
    user: &UserRow,
    root: &Path,
    locked_target: Option<&Path>,
    scratch: &mut StagingScratch,
) -> Result<StagedUpload, AppError> {
    let mut upload = StagedUpload {
        dir: String::new(),
        mtimes: Vec::new(),
        files: Vec::new(),
        dnames: Vec::new(),
        overwritten: 0,
        incoming: 0,
    };
    // `incoming_so_far` accumulates the bytes streamed this request for the
    // mid-stream quota check.
    let mut incoming_so_far: i64 = 0;
    while let Some(field) = multipart.next().await {
        let mut field = field.map_err(|e| AppError::BadRequest(e.to_string()))?;
        let disposition_name = field
            .content_disposition()
            .and_then(|cd| cd.get_name().map(str::to_string));
        let disposition_filename = field
            .content_disposition()
            .and_then(|cd| cd.get_filename().map(str::to_string));
        match disposition_name.as_deref() {
            Some("dir") | Some("mtime") | Some("dname") => {
                // Non-file fields are tiny; buffer them.
                let mut buf = Vec::new();
                while let Some(chunk) = field.next().await {
                    let chunk = chunk.map_err(|e| AppError::Internal(e.to_string()))?;
                    buf.extend_from_slice(&chunk);
                }
                match disposition_name.as_deref() {
                    Some("dir") => {
                        // The UI sends `dir`/`dname` percent-encoded (the
                        // query/form paths already arrive actix-decoded);
                        // decode exactly once here — the single decode
                        // point for multipart fields (triage #9).
                        upload.dir = decode_rel(&String::from_utf8_lossy(&buf));
                        // D17: with a locked target the share's drop folder
                        // wins — a crafted `dir` cannot redirect the write.
                        if locked_target.is_none() {
                            scratch.target_dir = Some(resolve_dir(root, &upload.dir).await?);
                        }
                    }
                    Some("mtime") => {
                        // Browsers cannot put per-file metadata in a
                        // multipart body except as extra fields, so the
                        // template sends one `mtime` per file; pair them
                        // with written files by order.
                        upload
                            .mtimes
                            .push(String::from_utf8_lossy(&buf).trim().to_string());
                    }
                    _ => {
                        let target_dir = scratch
                            .target_dir
                            .as_deref()
                            .or(locked_target)
                            .ok_or_else(|| {
                                AppError::BadRequest("'dir' field missing".to_string())
                            })?;
                        let rel = sanitize_rel_path(&decode_rel(&String::from_utf8_lossy(&buf)));
                        if rel.is_empty() {
                            continue;
                        }
                        let path = target_dir.join(&rel);
                        if !upload.dnames.contains(&path) {
                            upload.dnames.push(path);
                        }
                    }
                }
            }
            Some("file") => {
                let target_dir = scratch
                    .target_dir
                    .as_deref()
                    .or(locked_target)
                    .ok_or_else(|| AppError::BadRequest("'dir' field missing".to_string()))?
                    .to_path_buf();
                let raw_name = disposition_filename.unwrap_or_else(|| "upload.bin".to_string());
                // Accept relative paths so a dropped folder tree lands
                // with its structure intact; plain names behave as before.
                let file_name = sanitize_rel_path(&raw_name);
                if file_name.is_empty() {
                    // Still drain the field so the multipart stream stays aligned.
                    while let Some(chunk) = field.next().await {
                        let _ = chunk;
                    }
                    continue;
                }
                let path = target_dir.join(&file_name);
                // triage E11: only a missing target counts as zero
                // overwritten bytes; a real stat failure must not
                // silently under-count the overwrite in the quota math.
                upload.overwritten += match std::fs::metadata(&path) {
                    Ok(m) => m.len() as i64,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
                    Err(e) => return Err(storage::fs_error(e, &path)),
                };
                // Stream to a staging temp file beside the destination:
                // one chunk in memory at a time instead of the whole file.
                // The staged name embeds the (possibly relative) file
                // name, so its first path segment may be a hidden
                // directory (e.g. `.Invoices/`) that does not exist yet.
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let tmp = target_dir.join(format!(".{file_name}.{nanos}.part"));
                if let Some(parent) = tmp.parent()
                    && !parent.exists()
                {
                    std::fs::create_dir_all(parent)?;
                }
                let mut tmp_file = tokio::fs::File::create(&tmp).await?;
                scratch.staged.push(tmp.clone());
                let mut written: i64 = 0;
                let outcome = loop {
                    match field.next().await {
                        Some(Ok(chunk)) => {
                            written += chunk.len() as i64;
                            incoming_so_far += chunk.len() as i64;
                            if user.quota_bytes >= 0
                                && user.used_bytes + incoming_so_far - upload.overwritten
                                    > user.quota_bytes
                            {
                                break StagingOutcome::QuotaExceeded;
                            }
                            use tokio::io::AsyncWriteExt;
                            tmp_file.write_all(&chunk).await?;
                            // Ordering fix, same as the DAV PUT path.
                            tmp_file.flush().await?;
                        }
                        Some(Err(e)) => {
                            drop(tmp_file);
                            return Err(AppError::Internal(e.to_string()));
                        }
                        None => break StagingOutcome::Stored,
                    }
                };
                drop(tmp_file);
                match outcome {
                    // 507: reject before any commit; the caller's error-path
                    // cleanup drops every staging file.
                    StagingOutcome::QuotaExceeded => {
                        return Err(AppError::InsufficientStorage(format!(
                            "upload exceeds quota (limit {} bytes, {} used)",
                            user.quota_bytes, user.used_bytes
                        )));
                    }
                    StagingOutcome::Stored => {}
                }
                upload.files.push(StagedFile {
                    name: file_name,
                    path,
                    tmp,
                    written,
                });
            }
            _ => {
                while let Some(chunk) = field.next().await {
                    let _ = chunk;
                }
            }
        }
    }
    if upload.files.is_empty() && upload.dnames.is_empty() {
        return Err(AppError::BadRequest("no file received".to_string()));
    }
    upload.incoming = upload.files.iter().map(|f| f.written).sum();
    Ok(upload)
}

/// Final quota check (D3): the incoming bytes must fit once the overwritten
/// bytes of every target are accounted for. Overwrites that shrink a file
/// may pass even when the user is already over quota. `pub(crate)`: the D17
/// file-drop handler runs the same gate against the share owner's books.
pub(crate) fn check_upload_quota(
    user: &UserRow,
    incoming: i64,
    overwritten: i64,
) -> Result<(), AppError> {
    if user.quota_bytes >= 0 && user.used_bytes + incoming - overwritten > user.quota_bytes {
        return Err(AppError::InsufficientStorage(format!(
            "upload of {incoming} bytes exceeds quota (limit {} bytes, {} used)",
            user.quota_bytes, user.used_bytes
        )));
    }
    Ok(())
}

/// Commit a staged upload: rename each temp over its final path (same
/// directory, so atomic), prune the staging directories, create the empty
/// folders, restore the client-supplied mtimes, index every entry and
/// propagate the directory ETags. Returns the saved file names.
///
/// `pub(crate)`: the D17 file-drop handler commits through this same path
/// (the staged bytes are charged to the share owner's quota by
/// [`crate::storage::adjust_used_bytes`] inside it).
pub(crate) async fn commit_upload(
    pool: &sqlx::SqlitePool,
    user: &UserRow,
    root: &Path,
    upload: &StagedUpload,
    scratch: &StagingScratch,
) -> Result<Vec<String>, AppError> {
    // Commit the staged files now that quota is guaranteed: rename each
    // temp over its final path (same directory, so atomic).
    let mut saved: Vec<String> = Vec::new();
    let mut saved_paths: Vec<PathBuf> = Vec::new();
    // D20: per-file existence must be read BEFORE the rename — it decides
    // whether the feed event is a creation or a change.
    let mut saved_existed: Vec<bool> = Vec::new();
    for file in &upload.files {
        if let Some(parent) = file.path.parent()
            && !parent.exists()
        {
            std::fs::create_dir_all(parent)?;
        }
        saved_existed.push(file.path.exists());
        std::fs::rename(&file.tmp, &file.path).map_err(|e| {
            let _ = std::fs::remove_file(&file.tmp);
            AppError::Io(e)
        })?;
        saved.push(file.name.clone());
        saved_paths.push(file.path.clone());
    }
    // The renames emptied the staging directories created for this
    // upload (the first path segment of each relative file name, e.g.
    // `.2025/`, plus any intermediate segments): remove them so a
    // successful upload leaves nothing behind. `target_dir` is `Some` for
    // a normal upload (a file can only be staged after `dir` was seen) and
    // `None` for a D17 locked-target upload, where the user root is again
    // the conservative boundary — the locked drop folder only holds the
    // committed files at this point, so the prune stops there.
    prune_empty_staging_dirs(
        &scratch.staged,
        scratch.target_dir.as_deref().unwrap_or(root),
    );
    for path in &upload.dnames {
        std::fs::create_dir_all(path)?;
    }
    // Restore the client-supplied modification times before indexing, so
    // stored etags and `ls -l`/PROPFIND reflect the source file, not the
    // upload clock.
    // triage E10: warn instead of silently zip-truncating the pair list
    // when the client sent a different number of mtimes than files.
    if saved_paths.len() != upload.mtimes.len() {
        tracing::warn!(
            files = saved_paths.len(),
            mtimes = upload.mtimes.len(),
            "upload mtime/file count mismatch; applying the overlapping prefix only"
        );
    }
    for (path, m) in saved_paths.iter().zip(upload.mtimes.iter()) {
        if let Ok(secs) = m.parse::<i64>() {
            let st = if secs >= 0 {
                std::time::SystemTime::UNIX_EPOCH
                    .checked_add(std::time::Duration::from_secs(secs as u64))
            } else {
                std::time::SystemTime::UNIX_EPOCH
                    .checked_sub(std::time::Duration::from_secs((-secs) as u64))
            };
            if let Some(st) = st
                && let Ok(file) = std::fs::File::open(path)
            {
                let _ = file.set_times(std::fs::FileTimes::new().set_modified(st));
            }
        }
    }
    // Upsert rows without per-entry propagation: each file's propagate
    // used to re-read every sibling of its directory and rewrite the
    // directory ETag — O(files × children) per drop, and every file
    // changes the digest, so nothing short-circuited. One bottom-up pass
    // per touched directory afterwards converges to the same ETags.
    let mut touched: Vec<String> = Vec::new();
    for path in &saved_paths {
        // Index the committed path, not a re-join of `dir` onto root: the
        // re-join used the raw multipart value, so a name containing `%`
        // indexed a path that was never committed (503 after the bytes
        // were written — triage #9).
        storage::sync_entry_row(pool, &user.id, root, path).await?;
        track_touched_parent(&mut touched, root, path);
    }
    // Index empty folders (their etag is the digest of no children).
    for dir_path in &upload.dnames {
        storage::sync_entry_row(pool, &user.id, root, dir_path).await?;
        track_touched_parent(&mut touched, root, dir_path);
    }
    // Deepest directories first: each pass refreshes the directory and
    // settles its ancestors; later passes find the digests unchanged and
    // stop immediately. Intermediate directories of this upload get their
    // rows from the refresh's create-if-missing branch, as before.
    touched.sort_by_key(|d| std::cmp::Reverse(d.matches('/').count()));
    for d in &touched {
        storage::propagate_dir_etags(pool, &user.id, root, d).await?;
    }
    // Net delta: replaced bytes of overwritten files come off the books,
    // so an overwrite can neither inflate nor deflate `used_bytes`.
    storage::adjust_used_bytes(pool, &user.id, upload.incoming - upload.overwritten).await?;
    // D20: feed the activity log — one event per committed file. This
    // covers the web upload, the D17 file-drop anonymous uploads (which
    // commit through this same function against the owner's tree) and any
    // other staging commit path.
    for (path, existed) in saved_paths.iter().zip(saved_existed.iter()) {
        crate::db::activity::record_file_event(
            pool,
            &user.id,
            &user.username,
            if *existed {
                crate::db::activity::action::FILE_CHANGED
            } else {
                crate::db::activity::action::FILE_CREATED
            },
            &path
                .strip_prefix(root)
                .unwrap_or(path)
                .display()
                .to_string(),
            None,
        )
        .await;
    }
    Ok(saved)
}

/// `POST /files/upload` — multipart upload into a directory.
///
/// JSON clients (`Accept: application/json`, used by the tree UI's
/// drag-and-drop) get `{"ok":true,"dir":…,"saved":[…]}`; HTML clients get
/// the rendered page. See [`stage_multipart`] for the wire format.
pub async fn upload(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    mut multipart: actix_multipart::Multipart,
) -> HttpResponse {
    let ctx = match web_context(&req, pool.get_ref(), &config).await {
        Ok(ctx) => ctx,
        Err(err) => return auth_error(err, &req),
    };
    let (user, root) = ctx;

    let mut scratch = StagingScratch::default();
    let result: Result<(Vec<String>, String), AppError> = async {
        let upload = stage_multipart(&mut multipart, &user, &root, None, &mut scratch).await?;
        let dir = upload.dir.clone();
        check_upload_quota(&user, upload.incoming, upload.overwritten)?;
        let saved = commit_upload(pool.get_ref(), &user, &root, &upload, &scratch).await?;
        Ok((saved, dir))
    }
    .await;

    // A failed request must not leave `.part` orphans behind (the client
    // re-sends the whole drop). On a partial commit the staging temps have
    // already been renamed onto their targets, so these removes are no-ops
    // and the committed files stay.
    if result.is_err() {
        for p in &scratch.staged {
            let _ = tokio::fs::remove_file(p).await;
        }
        // The deletions emptied the staging directories: same cleanup, so an
        // aborted upload leaves no staging dirs behind either.
        if let Some(target) = scratch.target_dir.as_deref() {
            prune_empty_staging_dirs(&scratch.staged, target);
        }
    }

    match result {
        Ok((saved, dir)) => {
            if wants_json(&req) {
                return HttpResponse::Ok().json(serde_json::json!({
                    "ok": true,
                    "dir": dir,
                    "saved": saved,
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
