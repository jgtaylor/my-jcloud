//! Storage layer: user-root resolution and path jail, etag computation,
//! quota accounting, the `files_metadata` index and share snapshots.
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::{auth::users::now_utc, config::AppConfig, error::AppError};

/// Map a filesystem error onto `AppError`, translating ENOENT into a proper
/// 404 instead of 503. Clients (KIO, Nextcloud Desktop) PROPFIND resources
/// to test existence before acting on them; a 503 there makes them retry or
/// surface a misleading "service unavailable" error. Shared by the WebDAV
/// handlers and the web UI so a given io error classifies identically on
/// every path (errors-audit triage #13).
pub fn fs_error(e: std::io::Error, path: &Path) -> AppError {
    match e.kind() {
        std::io::ErrorKind::NotFound => AppError::NotFound(path.display().to_string()),
        _ => AppError::Io(e),
    }
}

/// Absolute path of a user's WebDAV/Rsync files root.
pub fn user_root(config: &AppConfig, username: &str) -> PathBuf {
    config
        .server
        .data_dir
        .join("users")
        .join(username)
        .join("files")
}

/// Absolute path of a user's chunked-upload staging root
/// (`<data>/users/<user>/uploads`) — a sibling of the files tree, matching
/// Nextcloud's UploadHome layout. Staging lives outside the files tree so
/// file-tree PROPFIND never lists it and clients never sync it back down.
pub fn user_uploads_root(config: &AppConfig, username: &str) -> PathBuf {
    config
        .server
        .data_dir
        .join("users")
        .join(username)
        .join("uploads")
}

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

/// RFC 3986 percent-encode one path segment (unreserved bytes pass through),
/// appending into `out` so a caller can encode many segments into one buffer
/// (O-7: no per-segment intermediate `String` allocation).
pub fn percent_encode_segment_into(s: &str, out: &mut String) {
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => {
                out.push('%');
                out.push(HEX_UPPER[(b >> 4) as usize] as char);
                out.push(HEX_UPPER[(b & 0x0F) as usize] as char);
            }
        }
    }
}

/// RFC 3986 percent-encode one path segment (unreserved bytes pass through).
pub fn percent_encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    percent_encode_segment_into(s, &mut out);
    out
}

/// Percent-encode every segment of a `/`-joined relative path, keeping the
/// separators (O-7: encodes straight into one buffer — replaces the old
/// `split('/').map(percent_encode_segment).collect::<Vec<_>>().join("/")`
/// Vec churn in the PROPFIND/SEARCH/album href builders).
pub fn encode_path_segments(rel: &str) -> String {
    let mut out = String::with_capacity(rel.len());
    for (i, segment) in rel.split('/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        percent_encode_segment_into(segment, &mut out);
    }
    out
}

/// Percent-decode a captured URL path segment (spaces, unicode, etc.).
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(h) = hex
                && let Ok(v) = u8::from_str_radix(h, 16)
            {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// Process-wide cache of canonicalized tree roots. `resolve_within` used to
/// canonicalize the (constant) user root on every request in addition to the
/// candidate path; the canonical form of a root never changes for a running
/// process, so one canonicalization per root is enough.
fn canonical_root(root: &Path) -> PathBuf {
    use std::{
        collections::HashMap,
        sync::{Mutex, OnceLock},
    };
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(cached) = guard.get(root)
    {
        return cached.clone();
    }
    let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    if let Ok(mut guard) = cache.lock() {
        guard.insert(root.to_path_buf(), canonical.clone());
    }
    canonical
}

/// Resolve a user-relative path to an absolute path inside the given tree
/// root, rejecting traversal outside the jail.
///
/// Normalise-first (SEC-ARCH review #2). The previous implementation
/// canonicalised the candidate and fell back to the *lexical* path whenever
/// `canonicalize()` failed (target not yet created). Because `Path::starts_with`
/// is component-wise, `root.join("../../victim/x")` passed the prefix test in
/// exactly that case — a create-new-entries-outside-the-jail primitive via DAV
/// PUT/MKCOL/MOVE and web mkdir. Instead:
///
/// 1. `ParentDir`/`RootDir`/`Prefix` components are rejected lexically, before
///    joining. (`..` that would stay inside the tree is rejected too: clients
///    send canonical paths and the rsync rewriter resolves `..` itself.)
/// 2. The candidate is canonicalised when it exists; otherwise the nearest
///    existing ancestor is canonicalised and re-checked. This catches
///    symlinked intermediates that leave the tree even when the final target
///    does not exist yet.
/// 3. A dangling final symlink (which `canonicalize()` cannot resolve) is
///    checked by reading its target and requiring the target's nearest
///    existing ancestor to stay inside the jail.
///
/// # Errors
///
/// `AppError::NotFound` when the path escapes the user jail — a lexical
/// `..`/absolute component, a canonicalised ancestor outside the root, or no
/// existing ancestor to anchor a not-yet-created target.
pub async fn resolve_within(root: &Path, rel_path: &str) -> Result<PathBuf, AppError> {
    let rel = rel_path.trim_matches('/');
    if rel.is_empty() {
        return Ok(root.to_path_buf());
    }
    let escape = || AppError::NotFound(format!("path '{rel_path}' escapes the user jail"));

    // 1. Lexical component filter.
    let mut candidate = root.to_path_buf();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(seg) => candidate.push(seg),
            Component::CurDir => {}
            _ => return Err(escape()),
        }
    }

    let root_canonical = canonical_root(root);

    // 2. Canonicalise what exists; fall back to the nearest existing ancestor.
    let anchor = match candidate.canonicalize() {
        Ok(c) => c,
        Err(_) => nearest_existing_ancestor(&candidate).ok_or_else(escape)?,
    };
    if !anchor.starts_with(&root_canonical) {
        return Err(escape());
    }

    // 3. Dangling-symlink guard: components between the anchor and the
    //    candidate may be symlinks that `canonicalize()` skipped (a dangling
    //    link canonicalises to nothing). A write through such a link must not
    //    land outside the jail.
    if let Ok(rest) = candidate.strip_prefix(&anchor) {
        let mut walk = anchor.clone();
        for comp in rest.components() {
            if let Component::Normal(seg) = comp {
                walk.push(seg);
            }
            if let Ok(meta) = tokio::fs::symlink_metadata(&walk).await
                && meta.file_type().is_symlink()
            {
                let target = tokio::fs::read_link(&walk).await.map_err(|_| escape())?;
                let resolved = if target.is_absolute() {
                    target
                } else {
                    walk.parent().unwrap_or(root).join(target)
                };
                let resolved_parent = nearest_existing_ancestor(&resolved).ok_or_else(escape)?;
                if !resolved_parent.starts_with(&root_canonical) {
                    return Err(escape());
                }
            }
        }
    }

    Ok(candidate)
}

/// Canonicalise the nearest existing ancestor of a (possibly non-existent)
/// path. Returns `None` when nothing in the chain can be canonicalised.
fn nearest_existing_ancestor(path: &Path) -> Option<PathBuf> {
    let mut current: PathBuf = path.parent()?.to_path_buf();
    loop {
        if let Ok(c) = current.canonicalize() {
            return Some(c);
        }
        let next = current.parent()?;
        if next == current.as_path() {
            return None;
        }
        current = next.to_path_buf();
    }
}

fn short_hash(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    hex::encode(&digest[..8])
}

/// File ETag from an already-fetched `stat`: hash of (mtime, size). The
/// formula is identical to [`etag_of`]'s file branch, so a re-index that
/// reuses the metadata it already paid for produces byte-identical rows
/// (hardening batch 2, item 1: one stat per entry).
fn file_etag(meta: &std::fs::Metadata) -> String {
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("\"{}\"", short_hash(&format!("{}|{}", mtime, meta.len())))
}

/// D13: SHA-256 of a regular file's content, in the `ALGO:hex` wire shape
/// the `oc:checksums` PROPFIND property carries (the desktop client's
/// transfer verification reads exactly this shape). `None` when the file
/// cannot be read — the row is still indexed and the property is simply
/// absent, which clients tolerate.
///
/// Computed at index time (inside `sync_entry_row` and the `sync_subtree`
/// walk) rather than carried across MOVE/COPY: the checksum is then always
/// a function of the content on disk, so no edit path can leave a stale
/// value and out-of-band re-indexes (the post-rsync re-index, admin
/// `sync_tree`) heal it for free. The cost is one content read per indexed
/// file; a PUT pays a second read of the bytes it just wrote, which is
/// I/O-cheap next to the upload itself.
pub async fn content_checksum(abs: &Path) -> Option<String> {
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(abs).await.ok()?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match file.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(_) => return None,
        }
    }
    Some(format!("SHA256:{}", hex::encode(hasher.finalize())))
}

/// Compute the (weak) ETag of a filesystem entry.
///
/// Files: hash of (mtime, size) — one `stat`, O(1). Directories: hash of the
/// sorted list of child names + their etags, computed by walking the subtree
/// from disk. Writes never pay for this walk anymore: directory rows are kept
/// current by `propagate_etags` (children read from `files_metadata` instead
/// of the filesystem), and `etag_of` on a directory now only serves
/// never-indexed entries and on-demand GET/MOVE/COPY responses.
pub async fn etag_of(path: &Path) -> Result<String, AppError> {
    etag_of_inner(path, 0).await
}

/// Item 12: recursion depth cap for on-demand directory ETags. A symlink
/// cycle (`dir/loop -> dir`) makes every level resolve to the same content;
/// past the cap the subtree collapses to a per-child `stat` instead of
/// recursing (effectively) forever. Matches the WebDAV `Depth: infinity`
/// bound.
const ETAG_MAX_DEPTH: u32 = 64;

fn etag_of_inner(
    path: &Path,
    depth: u32,
) -> futures_util::future::BoxFuture<'_, Result<String, AppError>> {
    Box::pin(async move {
        let meta = tokio::fs::metadata(path).await?;
        if meta.is_dir() {
            let mut children: Vec<String> = Vec::new();
            let mut dir = tokio::fs::read_dir(path).await?;
            let mut names: Vec<PathBuf> = Vec::new();
            while let Some(entry) = dir.next_entry().await? {
                names.push(entry.path());
            }
            names.sort();
            for child in names {
                let name = child
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                // triage E14: propagate instead of `unwrap_or_default` — a
                // failed child stat used to silently change the digest. A
                // raced delete surfaces as an error here; the next PROPFIND
                // recomputes against the settled state.
                // Item 12: past the depth cap, collapse the subtree instead
                // of recursing through a possible symlink cycle.
                let child_etag = if depth >= ETAG_MAX_DEPTH {
                    tracing::warn!(
                        path = %child.display(),
                        "etag_of: depth cap reached — collapsing deeper subtree (symlink cycle?)"
                    );
                    file_etag(&tokio::fs::metadata(&child).await?)
                } else {
                    etag_of_inner(&child, depth + 1).await?
                };
                children.push(format!("{name}:{child_etag}"));
            }
            Ok(format!("\"{}\"", short_hash(&children.join("|"))))
        } else {
            Ok(file_etag(&meta))
        }
    })
}

/// P-8: the indexed `(etag, size_bytes, mtime)` for `rel_path`, or `None`
/// when unindexed. The caller compares size/mtime against a fresh stat and
/// may then serve the stored etag directly: when they match, it is
/// byte-identical to the one [`etag_of`] would recompute, so the SHA256 of
/// `"mtime|size"` (and the second `stat` inside `etag_of`) is skipped on
/// every conditional GET. Stale or missing rows fall back transparently.
pub async fn index_etag(
    pool: &sqlx::SqlitePool,
    user_id: &str,
    rel_path: &str,
) -> Option<(String, i64, i64)> {
    sqlx::query_as::<_, (String, i64, i64)>(
        "SELECT etag, size_bytes, mtime FROM files_metadata WHERE user_id = ? AND rel_path = ?",
    )
    .bind(user_id)
    .bind(rel_path)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

/// MIME type for a path (defaults to octet-stream).
pub fn mime_for(path: &Path) -> String {
    mime_guess::from_path(path)
        .first_or_octet_stream()
        .essence_str()
        .to_string()
}

/// Content types that execute script in the app origin when served inline
/// (SEC-ARCH review #7: an uploaded `evil.html` or `.svg` would otherwise run
/// with the server's origin privileges). Anything served inline with one of
/// these MIME types gets [`INLINE_XSS_CSP`].
pub fn inline_xss_risk(content_type: &str) -> bool {
    matches!(
        content_type,
        "text/html" | "image/svg+xml" | "application/xhtml+xml"
    )
}

/// CSP for user content served inline: no scripts at all (kills `<script>`,
/// inline handlers, and SVG scripts), inline styles allowed, nothing loaded
/// from anywhere else, no framing. Applied per-response — the app UI itself
/// needs its own scripts.
pub const INLINE_XSS_CSP: &str = "default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; img-src 'self' data:; frame-ancestors 'none'";

/// Directory ETag derived from its *indexed* children: hash of the sorted
/// `name:etag` list, exactly the shape `etag_of` produces for a directory —
/// but reading `files_metadata` (one indexed query) instead of walking the
/// subtree from disk. `dir_rel` is the directory's user-relative path; the
/// files root uses `""`.
pub async fn children_digest(
    pool: &SqlitePool,
    user_id: &str,
    dir_rel: &str,
) -> Result<String, AppError> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT rel_path, etag FROM files_metadata WHERE user_id = ? AND parent_path = ?",
    )
    .bind(user_id)
    .bind(dir_rel)
    .fetch_all(pool)
    .await?;
    Ok(digest_children(&rows))
}

/// Digest a directory's children from already-fetched `(rel_path, etag)`
/// rows: sort by name, join `name:etag` with `|`, hash. Exactly the shape
/// [`etag_of`] produces for directories, so DB-computed and on-demand
/// ETags agree — shared by [`children_digest`] and the batched re-index's
/// bottom-up pass (hardening batch 2, item 1).
fn digest_children(rows: &[(String, String)]) -> String {
    let mut children: Vec<(String, String)> = Vec::with_capacity(rows.len());
    for (rel, etag) in rows {
        let name = rel.rsplit('/').next().unwrap_or(rel).to_string();
        children.push((name, etag.clone()));
    }
    children.sort();
    let joined: String = children
        .iter()
        .map(|(name, etag)| format!("{name}:{etag}"))
        .collect::<Vec<_>>()
        .join("|");
    format!("\"{}\"", short_hash(&joined))
}

/// Recompute one directory row's ETag from its indexed children. Returns
/// whether the stored value changed. A missing row is re-created from
/// on-disk metadata when the directory exists (PUT/MKCOL auto-create parents;
/// the old recursive `sync_entry` indexed them, so propagation must too);
/// a directory that exists neither in the index nor on disk reports `true`
/// and propagation harmlessly walks past it.
async fn refresh_dir_etag(
    pool: &SqlitePool,
    user_id: &str,
    root: &Path,
    dir_rel: &str,
) -> Result<bool, AppError> {
    let digest = children_digest(pool, user_id, dir_rel).await?;
    let stored: Option<String> =
        sqlx::query_scalar("SELECT etag FROM files_metadata WHERE user_id = ? AND rel_path = ?")
            .bind(user_id)
            .bind(dir_rel)
            .fetch_optional(pool)
            .await?;
    match stored {
        Some(old) if old == digest => Ok(false),
        Some(_) => {
            sqlx::query("UPDATE files_metadata SET etag = ? WHERE user_id = ? AND rel_path = ?")
                .bind(&digest)
                .bind(user_id)
                .bind(dir_rel)
                .execute(pool)
                .await?;
            Ok(true)
        }
        None => {
            let abs = root.join(dir_rel);
            if !abs.is_dir() {
                return Ok(true);
            }
            let now = now_utc();
            sqlx::query(
                "INSERT INTO files_metadata (user_id, rel_path, parent_path, etag, mime_type, \
                 size_bytes, is_dir, updated_at, mtime) \
                 VALUES (?, ?, ?, ?, 'httpd/unix-directory', 0, 1, ?, 0) \
                 ON CONFLICT(user_id, rel_path) DO UPDATE SET \
                 etag = excluded.etag, updated_at = excluded.updated_at, \
                 mtime = excluded.mtime",
            )
            .bind(user_id)
            .bind(dir_rel)
            .bind(
                Path::new(dir_rel)
                    .parent()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default(),
            )
            .bind(&digest)
            .bind(&now)
            .execute(pool)
            .await?;
            Ok(true)
        }
    }
}

/// Refresh `dir_rel`'s ETag from its indexed children and, while it keeps
/// changing, propagate upward until an ancestor settles. Exposed for callers
/// that sync many entries in a batch and propagate once per touched
/// directory instead of once per entry.
pub async fn propagate_dir_etags(
    pool: &SqlitePool,
    user_id: &str,
    root: &Path,
    dir_rel: &str,
) -> Result<(), AppError> {
    let mut current = dir_rel.to_string();
    while !current.is_empty() {
        let changed = refresh_dir_etag(pool, user_id, root, &current).await?;
        if !changed {
            break;
        }
        current = Path::new(&current)
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
    }
    Ok(())
}

/// Propagate an ETag change upward from `rel` (a user-relative path whose
/// children just changed): recompute each ancestor directory's ETag from its
/// indexed children rows and stop at the first level that did not change.
/// Replaces the old recursive `sync_entry` on every parent, which re-walked
/// each ancestor's whole subtree from disk.
pub async fn propagate_etags(
    pool: &SqlitePool,
    user_id: &str,
    root: &Path,
    rel: &str,
) -> Result<(), AppError> {
    let start = Path::new(rel)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    propagate_dir_etags(pool, user_id, root, &start).await
}

/// Upsert one `files_metadata` row — no ETag propagation. Callers syncing
/// many entries in a batch propagate once per touched directory afterwards
/// (`propagate_dir_etags`), which converges to the same ETags as the
/// per-entry walk at a fraction of the cost.
pub async fn sync_entry_row(
    pool: &SqlitePool,
    user_id: &str,
    root: &Path,
    abs_path: &Path,
) -> Result<(), AppError> {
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

    let meta = tokio::fs::metadata(abs_path).await?;
    let is_dir = meta.is_dir() as i8;
    let size = if meta.is_dir() { 0 } else { meta.len() as i64 };
    // Single stat: a file's ETag comes from the metadata already in hand
    // (same formula `etag_of` computes from a fresh stat); only
    // directories still pay for the subtree walk.
    let etag = if meta.is_dir() {
        etag_of(abs_path).await?
    } else {
        file_etag(&meta)
    };
    let mime = if is_dir == 1 {
        "httpd/unix-directory".to_string()
    } else {
        mime_for(abs_path)
    };
    // D13: content-derived checksum for the `oc:checksums` PROPFIND
    // property. Directories carry none. Recomputed on every re-index so no
    // write or edit path can leave a stale value (see `content_checksum`).
    let checksum = if is_dir == 1 {
        None
    } else {
        content_checksum(abs_path).await
    };
    let now = now_utc();
    let mtime = mtime_epoch(&meta);

    sqlx::query(
        "INSERT INTO files_metadata (user_id, rel_path, parent_path, etag, mime_type, \
         size_bytes, is_dir, updated_at, mtime, checksum) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(user_id, rel_path) DO UPDATE SET \
         parent_path = excluded.parent_path, etag = excluded.etag, \
         mime_type = excluded.mime_type, size_bytes = excluded.size_bytes, \
         is_dir = excluded.is_dir, updated_at = excluded.updated_at, \
         mtime = excluded.mtime, checksum = excluded.checksum",
    )
    .bind(user_id)
    .bind(&rel_path)
    .bind(&parent_path)
    .bind(&etag)
    .bind(&mime)
    .bind(size)
    .bind(is_dir)
    .bind(&now)
    .bind(mtime)
    .bind(&checksum)
    .execute(pool)
    .await?;

    Ok(())
}

/// Upsert one `files_metadata` row and propagate its ETag change upward.
pub async fn sync_entry(
    pool: &SqlitePool,
    user_id: &str,
    root: &Path,
    abs_path: &Path,
) -> Result<(), AppError> {
    sync_entry_row(pool, user_id, root, abs_path).await?;
    let rel_path = abs_path
        .strip_prefix(root)
        .unwrap_or(abs_path)
        .to_string_lossy()
        .to_string();
    propagate_etags(pool, user_id, root, &rel_path).await?;
    Ok(())
}

/// Rows per multi-row INSERT statement in the batched index paths. 500 rows
/// × 10 columns = 5000 bind variables — far under SQLite's 250000-variable
/// limit — and large enough to amortise parse/plan cost per chunk. Shared
/// by [`sync_subtree`], [`restore_shares`] and the album membership
/// restores (hardening batch 2, item 1).
pub(crate) const INDEX_BATCH_CHUNK: usize = 500;

/// One gathered `files_metadata` row, awaiting the batched multi-row INSERT.
struct IndexRow {
    rel_path: String,
    parent_path: String,
    etag: String,
    mime: String,
    size: i64,
    is_dir: bool,
    mtime: i64,
    /// D13: `ALGO:hex` content checksum for files; `None` for directories
    /// and for entries the walk could not read (healed by the next re-index).
    checksum: Option<String>,
}

/// Flush gathered rows into `files_metadata` as multi-row INSERTs of at
/// most [`INDEX_BATCH_CHUNK`] rows each, inside the caller's transaction.
/// The `ON CONFLICT` upsert shape is identical to the old per-row upsert;
/// `updated_at` is stamped once per call (the old code called `now_utc()`
/// per row, so a slow walk spread one re-index across seconds of stamps).
async fn flush_index_rows(
    conn: &mut sqlx::SqliteConnection,
    user_id: &str,
    now: &str,
    rows: &[IndexRow],
) -> Result<(), AppError> {
    for chunk in rows.chunks(INDEX_BATCH_CHUNK) {
        let mut sql = String::from(
            "INSERT INTO files_metadata (user_id, rel_path, parent_path, etag, mime_type, \
             size_bytes, is_dir, updated_at, mtime, checksum) VALUES ",
        );
        for (i, _) in chunk.iter().enumerate() {
            if i > 0 {
                sql.push(',');
            }
            sql.push_str("(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)");
        }
        sql.push_str(
            " ON CONFLICT(user_id, rel_path) DO UPDATE SET \
             parent_path = excluded.parent_path, etag = excluded.etag, \
             mime_type = excluded.mime_type, size_bytes = excluded.size_bytes, \
             is_dir = excluded.is_dir, updated_at = excluded.updated_at, \
             mtime = excluded.mtime, checksum = excluded.checksum",
        );
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
        for row in chunk {
            query = query
                .bind(user_id)
                .bind(&row.rel_path)
                .bind(&row.parent_path)
                .bind(&row.etag)
                .bind(&row.mime)
                .bind(row.size)
                .bind(row.is_dir as i8)
                .bind(now)
                .bind(row.mtime)
                .bind(&row.checksum);
        }
        query.execute(&mut *conn).await?;
    }
    Ok(())
}

/// 0.1.0-35: per-entry prior state used to skip the expensive content
/// checksum on re-index. Keyed by `rel_path`, value is `(size_bytes, mtime,
/// checksum)`. A file whose size AND mtime are unchanged since the last
/// index keeps its stored SHA-256 instead of being re-read in full — that
/// full re-read (`content_checksum`) was the dominant cost of a whole-tree
/// re-index (minutes on a media-heavy tree).
pub type PriorRows = std::collections::HashMap<String, (i64, i64, Option<String>)>;

/// Snapshot the user's `files_metadata` rows (rel_path -> size, mtime,
/// checksum) so a following [`sync_tree`] can reuse unchanged files'
/// checksums. Call this BEFORE any `remove_metadata` that deletes the rows —
/// the snapshot is what makes an unchanged tree cheap to re-index.
pub async fn load_prior_rows(pool: &SqlitePool, user_id: &str) -> PriorRows {
    sqlx::query_as::<_, (String, i64, i64, Option<String>)>(
        "SELECT rel_path, size_bytes, mtime, checksum FROM files_metadata WHERE user_id = ?",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await
    .unwrap_or_default()
    .into_iter()
    .map(|(rel, size, mtime, checksum)| (rel, (size, mtime, checksum)))
    .collect()
}

/// Recursively index the subtree beneath `sub`, computing user-relative
/// paths against `root` (`sub` is normally `root` itself or a descendant).
///
/// Every entry under `sub` is upserted into `files_metadata`; directory ETags
/// are recomputed bottom-up afterwards — one indexed query per directory — so
/// a re-index costs O(subtree entries) rather than the old
/// O(entries × depth × subtree) of per-entry propagation. Ancestors of `sub`
/// are *not* touched; callers propagate them separately when the subtree's
/// membership changed (MOVE/COPY/restore).
///
/// Hardening batch 2, item 1: the whole walk runs in ONE transaction and
/// the gathered rows flush as multi-row INSERT chunks of
/// [`INDEX_BATCH_CHUNK`] rows (instead of one autocommit per entry); each
/// entry is stat'ed exactly once (file ETags come from the metadata in
/// hand — the same formula [`etag_of`] computes from a fresh stat); and
/// entries the walk cannot read are warned about and skipped instead of
/// aborting the whole sync (C-3: a file that raced away between `read_dir`
/// and `stat` no longer fails the re-index).
pub async fn sync_subtree(
    pool: &SqlitePool,
    user_id: &str,
    root: &Path,
    sub: &Path,
    prior: Option<&PriorRows>,
) -> Result<(), AppError> {
    if !sub.exists() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    let now = now_utc();
    let mut stack = vec![sub.to_path_buf()];
    let mut dir_rels: Vec<String> = Vec::new();
    let mut batch: Vec<IndexRow> = Vec::new();
    let mut dropped = 0usize;
    // Item 12 (symlink-loop guard): canonicalised paths of every directory
    // the walk has entered. A symlink cycle (`loop -> .` or deeper rings)
    // otherwise sends the walk back through the same content once per path
    // length — PATH_MAX stops it only after ~800 phantom levels. A revisit
    // of an already-entered canonical path stops the descent with a warn;
    // the entry itself is still indexed as a row.
    let mut seen_dirs: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    if let Ok(canon) = sub.canonicalize() {
        seen_dirs.insert(canon);
    }

    while let Some(dir) = stack.pop() {
        let mut dir_entries = match tokio::fs::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(err) => {
                // C-3: an unreadable directory is skipped visibly, not
                // silently, and does not abort the whole sync.
                tracing::warn!(
                    path = %dir.display(),
                    %err,
                    "re-index: unreadable directory, skipping its subtree"
                );
                dropped += 1;
                continue;
            }
        };
        let mut entries: Vec<PathBuf> = Vec::new();
        loop {
            match dir_entries.next_entry().await {
                Ok(Some(entry)) => entries.push(entry.path()),
                Ok(None) => break,
                Err(err) => {
                    // Entries gathered so far are still indexed; the rest
                    // of this directory is skipped visibly (C-3).
                    tracing::warn!(
                        path = %dir.display(),
                        %err,
                        "re-index: directory iteration failed, indexing the entries gathered so far"
                    );
                    dropped += 1;
                    break;
                }
            }
        }
        entries.sort();
        for entry in entries {
            let rel = entry
                .strip_prefix(root)
                .unwrap_or(&entry)
                .to_string_lossy()
                .to_string();
            let parent_path = Path::new(&rel)
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            let meta = match tokio::fs::metadata(&entry).await {
                Ok(meta) => meta,
                Err(err) => {
                    // C-3: a file raced away between read_dir and stat
                    // (or is otherwise unreadable) — skip it visibly.
                    tracing::warn!(
                        path = %entry.display(),
                        %err,
                        "re-index: unreadable entry, skipping"
                    );
                    dropped += 1;
                    continue;
                }
            };
            let is_dir = meta.is_dir();
            // Directory ETags are placeholders here; the bottom-up pass
            // below overwrites them with digests of fully-indexed children.
            // File ETags come from the metadata in hand — one stat per
            // entry (item 1).
            let etag = if is_dir {
                String::new()
            } else {
                file_etag(&meta)
            };
            let mime = if is_dir {
                "httpd/unix-directory".to_string()
            } else {
                mime_for(&entry)
            };
            // D13: content checksum for files (directories carry none). A
            // file that races away mid-walk yields None and indexes without
            // the property — the next re-index heals it (C-3).
            // 0.1.0-35: reuse the prior checksum when size AND mtime are
            // unchanged — re-reading every file in full was the re-index's
            // dominant cost. Changed/new files still pay for one hash.
            let checksum = if is_dir {
                None
            } else if let Some((p_size, p_mtime, p_cs)) = prior.and_then(|m| m.get(&rel)) {
                if *p_size == meta.len() as i64 && *p_mtime == mtime_epoch(&meta) {
                    p_cs.clone()
                } else {
                    content_checksum(&entry).await
                }
            } else {
                content_checksum(&entry).await
            };
            batch.push(IndexRow {
                rel_path: rel.clone(),
                parent_path,
                etag,
                mime,
                size: if is_dir { 0 } else { meta.len() as i64 },
                is_dir,
                mtime: mtime_epoch(&meta),
                checksum,
            });
            if batch.len() >= INDEX_BATCH_CHUNK {
                flush_index_rows(&mut tx, user_id, &now, &batch).await?;
                batch.clear();
                // 0.1.0-35: commit and reopen per chunk so the write lock is
                // held only during the (fast) multi-row INSERT — never across
                // the walk's read_dir/stat/content_checksum I/O. A full
                // re-index of a large tree used to keep ONE transaction open
                // for minutes (the checksum pass reads whole files), and every
                // other writer — share creation, telemetry, uploads — then
                // died with "database is locked" once the 5 s busy_timeout
                // expired. A crash mid-walk now leaves a partial index, which
                // is self-healing: rows are idempotent upserts and the next
                // re-index/PUT completes the picture.
                tx.commit().await?;
                tx = pool.begin().await?;
            }
            if is_dir {
                // Item 12: descend only into not-yet-entered canonical
                // paths. A symlink whose target is an ancestor (or a ring)
                // canonicalises to a path already in `seen_dirs` — skip the
                // descent visibly; the row above still indexes the link.
                let revisit = match entry.canonicalize() {
                    Ok(canon) => !seen_dirs.insert(canon),
                    // Unresolvable link (e.g. a self-loop): no subtree to walk.
                    Err(_) => true,
                };
                if revisit {
                    tracing::warn!(
                        path = %entry.display(),
                        "re-index: symlink cycle — not descending"
                    );
                    // The row above still exists; put it through the
                    // bottom-up digest pass so it carries a real etag
                    // instead of the empty placeholder.
                    dir_rels.push(rel);
                } else {
                    stack.push(entry);
                    dir_rels.push(rel);
                }
            }
        }
    }
    flush_index_rows(&mut tx, user_id, &now, &batch).await?;
    // 0.1.0-35: release the walk's write lock before the bottom-up ETag
    // pass — it only reads committed rows, so it runs in its own short
    // transaction instead of extending the last chunk's lock hold.
    tx.commit().await?;
    let mut tx = pool.begin().await?;
    // Deepest directories first: each level sees its children's final ETags.
    dir_rels.sort_by_key(|rel| std::cmp::Reverse(rel.matches('/').count()));
    for rel in dir_rels {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT rel_path, etag FROM files_metadata WHERE user_id = ? AND parent_path = ?",
        )
        .bind(user_id)
        .bind(&rel)
        .fetch_all(&mut *tx)
        .await?;
        let digest = digest_children(&rows);
        sqlx::query("UPDATE files_metadata SET etag = ? WHERE user_id = ? AND rel_path = ?")
            .bind(&digest)
            .bind(user_id)
            .bind(&rel)
            .execute(&mut *tx)
            .await?;
    }
    if dropped > 0 {
        tracing::warn!(
            dropped,
            user_id,
            "re-index completed with dropped entries (see per-entry warnings)"
        );
    }
    tx.commit().await?;
    Ok(())
}

/// Recursively index an entire directory tree beneath `root`.
///
/// Every entry under `root` is upserted into `files_metadata`; the root
/// itself has no row (`sync_entry` skips the empty relative path). Directory
/// ETags are recomputed bottom-up afterwards — one indexed query per
/// directory — so a full re-index costs O(entries) rather than the old
/// O(entries × depth × subtree) of per-entry propagation.
pub async fn sync_tree(
    pool: &SqlitePool,
    user_id: &str,
    root: &Path,
    prior: Option<&PriorRows>,
) -> Result<(), AppError> {
    sync_subtree(pool, user_id, root, root, prior).await
}

/// Remove the `files_metadata` rows for one entry (recursive for dirs).
/// Epoch seconds of a filesystem entry's modification time (0 if
/// unavailable). Stored in `files_metadata.mtime` so SEARCH date
/// bounds compare against the file's real mtime.
fn mtime_epoch(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Delete index rows for `rel_path` (or the whole user's index when
/// `rel_path` is empty). Returns `Ok(())` when nothing matched.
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
             (rel_path = ? OR rel_path LIKE ? ESCAPE '\\')",
        )
        .bind(user_id)
        .bind(rel_path)
        .bind(format!("{}/%", super::reports::escape_like(rel_path)))
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// Sum the `used_bytes` contribution of one entry's indexed subtree
/// (files only — directory rows store size 0). Call before `remove_metadata`
/// to compute a DELETE's quota delta in one indexed query.
pub async fn subtree_used_bytes(
    pool: &SqlitePool,
    user_id: &str,
    rel_path: &str,
) -> Result<i64, AppError> {
    let total: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(size_bytes), 0) FROM files_metadata WHERE user_id = ? AND \
         (rel_path = ? OR rel_path LIKE ? ESCAPE '\\')",
    )
    .bind(user_id)
    .bind(rel_path)
    .bind(format!("{}/%", super::reports::escape_like(rel_path)))
    .fetch_one(pool)
    .await?;
    Ok(total)
}

/// A public share captured before an index rebuild that removes its
/// `files_metadata` row (re-index, rename, move): the share's identity
/// (token, password hash, expiry, counters) plus the item path it points
/// at, so it can be re-inserted against the item's new row afterwards.
///
/// `public_shares.file_id` is `ON DELETE CASCADE`, and every rebuild path
/// deletes rows before re-syncing — without a snapshot the shares die with
/// the old rows even though the files themselves survive.
pub struct ShareSnapshot {
    /// `public_shares.id` — restored as-is so counts survive the cycle.
    pub id: String,
    /// The link token (URL path segment).
    pub token: String,
    /// Stable OCS share id (`public_shares.seq`); carried through the
    /// rebuild so clients keep addressing the same share.
    pub seq: Option<i64>,
    /// Path of the shared item relative to the owner's root at snapshot time.
    pub rel_path: String,
    /// Argon2id hash of the share password, when one was set.
    pub password_hash: Option<String>,
    /// Expiry timestamp (end of that day, UTC), when one was set.
    pub expires_at: Option<String>,
    /// Downloads counted so far; preserved across the rebuild.
    pub download_count: i64,
    /// Creation timestamp (ISO-8601 UTC).
    pub created_at: String,
}

/// Snapshot the public shares pointing at one entry or inside `prefix`
/// (empty prefix = every share the user owns), before a
/// `remove_metadata` + re-sync cycle would cascade-delete them.
pub async fn snapshot_shares(
    pool: &SqlitePool,
    user_id: &str,
    prefix: &str,
) -> Result<Vec<ShareSnapshot>, AppError> {
    type Row = (
        String,
        String,
        Option<i64>,
        String,
        Option<String>,
        Option<String>,
        i64,
        String,
    );
    let rows: Vec<Row> = if prefix.is_empty() {
        sqlx::query_as::<_, Row>(
            "SELECT ps.id, ps.token, ps.seq, fm.rel_path, ps.password_hash, ps.expires_at, \
             ps.download_count, ps.created_at \
             FROM public_shares ps \
             JOIN files_metadata fm ON fm.file_id = ps.file_id \
             WHERE ps.user_id = ?",
        )
        .bind(user_id)
        .fetch_all(pool)
        .await?
    } else {
        sqlx::query_as::<_, Row>(
            "SELECT ps.id, ps.token, ps.seq, fm.rel_path, ps.password_hash, ps.expires_at, \
             ps.download_count, ps.created_at \
             FROM public_shares ps \
             JOIN files_metadata fm ON fm.file_id = ps.file_id \
             WHERE ps.user_id = ? AND (fm.rel_path = ? OR fm.rel_path LIKE ? ESCAPE '\\')",
        )
        .bind(user_id)
        .bind(prefix)
        .bind(format!("{}/%", super::reports::escape_like(prefix)))
        .fetch_all(pool)
        .await?
    };
    Ok(rows
        .into_iter()
        .map(
            |(id, token, seq, rel_path, password_hash, expires_at, download_count, created_at)| {
                ShareSnapshot {
                    id,
                    token,
                    seq,
                    rel_path,
                    password_hash,
                    expires_at,
                    download_count,
                    created_at,
                }
            },
        )
        .collect())
}

/// Re-insert snapshotted shares after an index rebuild has recreated the
/// `files_metadata` rows, mapping each item's old path to its new path:
/// an exact match (`rel_path == from`) becomes `to`, and descendants of
/// `from` get their prefix swapped to `to`. Shares whose item no longer
/// exists are dropped (the file is genuinely gone), and token collisions
/// (a row already back under another file) are skipped.
///
/// Hardening batch 2, item 1: the per-snapshot SELECT+INSERT pair is
/// replaced by chunked `rel_path -> file_id` lookups and multi-row
/// `INSERT ... ON CONFLICT DO NOTHING` chunks, all inside one transaction.
/// The return value keeps its meaning: shares actually inserted.
pub async fn restore_shares(
    pool: &SqlitePool,
    user_id: &str,
    snapshots: &[ShareSnapshot],
    from: &str,
    to: &str,
) -> Result<usize, AppError> {
    // (snapshot index, rewritten rel_path) for every share whose item may
    // survive the rebuild.
    let mut targets: Vec<(usize, String)> = Vec::with_capacity(snapshots.len());
    for (idx, snap) in snapshots.iter().enumerate() {
        let new_rel = if from.is_empty() {
            // Full re-index: paths are unchanged.
            snap.rel_path.clone()
        } else if snap.rel_path == from {
            to.to_string()
        } else if let Some(rest) = snap.rel_path.strip_prefix(&format!("{from}/")) {
            if to.is_empty() {
                rest.to_string()
            } else {
                format!("{to}/{rest}")
            }
        } else {
            continue;
        };
        targets.push((idx, new_rel));
    }
    if targets.is_empty() {
        return Ok(0);
    }

    let mut tx = pool.begin().await?;

    // Resolve rel_path -> file_id in chunked IN-list lookups.
    let mut file_ids: std::collections::HashMap<String, i64> =
        std::collections::HashMap::with_capacity(targets.len());
    for chunk in targets.chunks(INDEX_BATCH_CHUNK) {
        let mut sql = String::from(
            "SELECT rel_path, file_id FROM files_metadata WHERE user_id = ? AND rel_path IN (",
        );
        for (i, _) in chunk.iter().enumerate() {
            if i > 0 {
                sql.push(',');
            }
            sql.push('?');
        }
        sql.push(')');
        let mut query = sqlx::query_as::<_, (String, i64)>(sqlx::AssertSqlSafe(sql)).bind(user_id);
        for (_, rel) in chunk {
            query = query.bind(rel);
        }
        for (rel, file_id) in query.fetch_all(&mut *tx).await? {
            file_ids.insert(rel, file_id);
        }
    }

    // Multi-row inserts; shares whose file did not survive the rebuild stay
    // dropped. Token collisions still skip (ON CONFLICT DO NOTHING),
    // matching the old per-row semantics.
    let insertable_all: Vec<(usize, i64)> = targets
        .iter()
        .filter_map(|(idx, rel)| file_ids.get(rel).map(|&file_id| (*idx, file_id)))
        .collect();

    // C-10: make token collisions visible instead of silently skipping
    // them. The insert below keeps its deterministic first-wins resolution;
    // every losing token gets a warn so the loss is diagnosable. An
    // existing row whose id matches the snapshot's is the same share coming
    // home — nothing lost, not warned.
    {
        let mut seen = std::collections::HashSet::with_capacity(insertable_all.len());
        for (idx, _) in &insertable_all {
            if !seen.insert(snapshots[*idx].token.as_str()) {
                tracing::warn!(
                    token = %snapshots[*idx].token,
                    user_id,
                    "public-share token duplicated inside a restore snapshot — \
                     keeping the first share"
                );
            }
        }
        let snap_id_of: std::collections::HashMap<&str, &str> = insertable_all
            .iter()
            .map(|(idx, _)| (snapshots[*idx].token.as_str(), snapshots[*idx].id.as_str()))
            .collect();
        for chunk in insertable_all.chunks(INDEX_BATCH_CHUNK) {
            let mut sql = String::from("SELECT token, id FROM public_shares WHERE token IN (");
            for (i, _) in chunk.iter().enumerate() {
                if i > 0 {
                    sql.push(',');
                }
                sql.push('?');
            }
            sql.push(')');
            let mut query = sqlx::query_as::<_, (String, String)>(sqlx::AssertSqlSafe(sql));
            for (idx, _) in chunk {
                query = query.bind(snapshots[*idx].token.as_str());
            }
            for (token, existing_id) in query.fetch_all(&mut *tx).await? {
                if snap_id_of.get(token.as_str()).copied() == Some(existing_id.as_str()) {
                    continue; // the same share coming home
                }
                tracing::warn!(
                    token = %token,
                    user_id,
                    "public-share token collision on restore — keeping the \
                     existing share, dropping the snapshot row"
                );
            }
        }
    }

    let mut restored = 0usize;
    for chunk in insertable_all.chunks(INDEX_BATCH_CHUNK) {
        let insertable = chunk;
        if insertable.is_empty() {
            continue;
        }
        let mut sql = String::from(
            "INSERT INTO public_shares (id, token, user_id, file_id, password_hash, \
             expires_at, download_count, seq, created_at) VALUES ",
        );
        for (i, _) in insertable.iter().enumerate() {
            if i > 0 {
                sql.push(',');
            }
            sql.push_str("(?, ?, ?, ?, ?, ?, ?, ?, ?)");
        }
        sql.push_str(" ON CONFLICT(token) DO NOTHING");
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
        for (idx, file_id) in insertable {
            let snap = &snapshots[*idx];
            query = query
                .bind(&snap.id)
                .bind(&snap.token)
                .bind(user_id)
                .bind(file_id)
                .bind(&snap.password_hash)
                .bind(&snap.expires_at)
                .bind(snap.download_count)
                .bind(snap.seq)
                .bind(&snap.created_at);
        }
        restored += query.execute(&mut *tx).await?.rows_affected() as usize;
    }
    tx.commit().await?;
    Ok(restored)
}

/// Apply a signed quota delta to `users.used_bytes` in place (O(1); clamped
/// at 0). Hot write paths use this instead of a full recompute.
pub async fn adjust_used_bytes(
    pool: &SqlitePool,
    user_id: &str,
    delta: i64,
) -> Result<(), AppError> {
    if delta == 0 {
        return Ok(());
    }
    sqlx::query(
        "UPDATE users SET used_bytes = MAX(0, used_bytes + ?), updated_at = ? WHERE id = ?",
    )
    .bind(delta)
    .bind(now_utc())
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Apply a signed quota delta gated by the quota clause — the atomic
/// reserve-then-settle primitive behind the DAV PUT quota path (hardening
/// item C-4). Unlike [`adjust_used_bytes`], a **positive** delta is only
/// applied when it fits: the check and the increment live in one UPDATE
/// (`WHERE id = ? AND (quota_bytes < 0 OR used_bytes + ? <= quota_bytes)`),
/// so two concurrent uploads cannot jointly overshoot a stale in-memory
/// snapshot. `Ok(false)` means the quota clause rejected the delta (or the
/// user row is absent — on the write paths the user row always exists
/// because the request authenticated). **Negative** deltas (deletes,
/// shrinking overwrites, abort rollbacks) are never blocked by the quota
/// clause and stay clamped at 0, mirroring [`adjust_used_bytes`]; a zero
/// delta is a no-op that reports `Ok(true)`.
pub async fn try_adjust_used_bytes(
    pool: &SqlitePool,
    user_id: &str,
    delta: i64,
) -> Result<bool, AppError> {
    if delta == 0 {
        return Ok(true);
    }
    if delta < 0 {
        // Frees space: never gated by the quota clause.
        sqlx::query(
            "UPDATE users SET used_bytes = MAX(0, used_bytes + ?), updated_at = ? WHERE id = ?",
        )
        .bind(delta)
        .bind(now_utc())
        .bind(user_id)
        .execute(pool)
        .await?;
        return Ok(true);
    }
    let updated = sqlx::query(
        "UPDATE users SET used_bytes = used_bytes + ?, updated_at = ? \
         WHERE id = ? AND (quota_bytes < 0 OR used_bytes + ? <= quota_bytes)",
    )
    .bind(delta)
    .bind(now_utc())
    .bind(user_id)
    .bind(delta)
    .execute(pool)
    .await?;
    Ok(updated.rows_affected() > 0)
}

/// Recalculate and persist `users.used_bytes` for a user from the index
/// (single aggregate query over `files_metadata` plus the trashbin and the
/// version store, whose bytes also count toward quota). One-shot reindex
/// paths (rsync completion, admin re-index, web-UI bulk upload) use this;
/// per-write paths use `adjust_used_bytes` deltas instead.
pub async fn recompute_used_bytes(pool: &SqlitePool, user_id: &str) -> Result<(), AppError> {
    let total: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(size_bytes), 0) FROM files_metadata \
         WHERE user_id = ? AND is_dir = 0",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await?;
    let trash: i64 =
        sqlx::query_scalar("SELECT COALESCE(SUM(size_bytes), 0) FROM trashbin WHERE user_id = ?")
            .bind(user_id)
            .fetch_one(pool)
            .await?;
    // D16: version snapshots count toward quota too (see `webdav::versions`).
    let versions: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(size_bytes), 0) FROM files_versions WHERE user_id = ?",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await?;
    sqlx::query("UPDATE users SET used_bytes = ?, updated_at = ? WHERE id = ?")
        .bind(total + trash + versions)
        .bind(now_utc())
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Staging files older than this are orphans and get removed.
const STALE_PART_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(6 * 3600);

/// Delete orphaned upload staging files (and the hidden directories they
/// lived in) for every user, then drop their index rows and recompute
/// `used_bytes`.
///
/// `POST /files/upload` stages each incoming file as `<name>.<nanos>.part`
/// beside its destination — the first path segment becomes a hidden
/// directory (e.g. `.2025/`) — and renames the temps into place only after
/// the whole request commits. The handler deletes its staging files when the
/// request fails, but a server that dies mid-upload leaves them behind, and
/// an admin re-index in between would index them as real files. This sweep
/// (run at startup and every 6 hours, see `main`) removes every staging file
/// older than `STALE_PART_MAX_AGE`, plus hidden directories that are empty
/// and older than the cutoff (leftovers of aborted uploads). Their index
/// rows go with them — the tree UI lists from the index, so phantom rows
/// would otherwise linger — and `used_bytes` is recomputed per user.
///
/// Returns the number of removed paths (staging files and emptied
/// directories) across all users.
pub async fn sweep_stale_parts(pool: &SqlitePool, config: &AppConfig) -> Result<usize, AppError> {
    let cutoff = std::time::SystemTime::now()
        .checked_sub(STALE_PART_MAX_AGE)
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    let rows = sqlx::query_as::<_, (String, String)>("SELECT id, username FROM users")
        .fetch_all(pool)
        .await?;
    let mut removed_total = 0usize;
    for (user_id, username) in rows {
        let root = user_root(config, &username);
        if !root.is_dir() {
            continue;
        }
        // The sweep walk is a synchronous recursive traversal; run it off
        // the runtime worker so a slow filesystem cannot stall the executor
        // (C-1). sweep_dir stays sync; its only caller is this wrap.
        let sweep_root = root.clone();
        let removed_rels = tokio::task::spawn_blocking(move || {
            let mut removed_rels: Vec<String> = Vec::new();
            sweep_dir(&sweep_root, &sweep_root, &cutoff, &mut removed_rels);
            removed_rels
        })
        .await
        .map_err(std::io::Error::other)?;
        if !removed_rels.is_empty() {
            removed_total += removed_rels.len();
            // The index rows for the deleted staging files go with them, so
            // a re-index can no longer resurrect them and the quota follows.
            let mut tx = pool.begin().await?;
            for rel in &removed_rels {
                sqlx::query("DELETE FROM files_metadata WHERE user_id = ? AND rel_path = ?")
                    .bind(&user_id)
                    .bind(rel)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
            recompute_used_bytes(pool, &user_id).await?;
        }
    }
    Ok(removed_total)
}

/// One directory of the sweep walk. Returns `true` when the directory itself
/// was removed (so its parent may now be empty).
fn sweep_dir(
    dir: &Path,
    root: &Path,
    cutoff: &std::time::SystemTime,
    removed_rels: &mut Vec<String>,
) -> bool {
    // Read the directory's own mtime before its children are deleted:
    // deleting a child updates the parent's mtime.
    let dir_mtime = std::fs::metadata(dir).ok().and_then(|m| m.modified().ok());
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return false,
    };
    let mut touched = false;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(md) = entry.metadata() else {
            continue;
        };
        if md.is_dir() {
            if sweep_dir(&path, root, cutoff, removed_rels) {
                // A child went away: this directory may now be empty.
                touched = true;
            }
        } else if md.is_file()
            && name.ends_with(".part")
            && staged_nanos_suffix(&name)
            && md.modified().ok().is_some_and(|m| m < *cutoff)
            && std::fs::remove_file(&path).is_ok()
        {
            touched = true;
            if let Ok(rel) = path.strip_prefix(root) {
                removed_rels.push(rel.to_string_lossy().to_string());
            }
        }
    }
    // A directory is removed when it is hidden and was already older than
    // the cutoff (an aborted upload's leftover) or this sweep just removed
    // something from it — and it is now empty.
    let hidden = dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with('.'));
    if touched || (hidden && dir_mtime.is_some_and(|m| m < *cutoff)) {
        let empty = std::fs::read_dir(dir)
            .map(|mut it| it.next().is_none())
            .unwrap_or(false);
        if empty && std::fs::remove_dir(dir).is_ok() {
            // The directory's index row goes with it: the tree UI lists from
            // the index, so a phantom row would linger until the next re-index.
            if let Ok(rel) = dir.strip_prefix(root)
                && !rel.as_os_str().is_empty()
            {
                removed_rels.push(rel.to_string_lossy().to_string());
            }
            return true;
        }
    }
    false
}

/// True when `<name>` ends in `.<digits>.part` — the staging-file shape the
/// upload handler writes (`{file_name}.{nanos}.part`). Requiring the numeric
/// suffix spares genuine user files that merely end in `.part`.
fn staged_nanos_suffix(name: &str) -> bool {
    name.strip_suffix(".part")
        .and_then(|stem| stem.rsplit_once('.')?.1.parse::<u64>().ok())
        .is_some()
}

/// Outcome of parsing a `Range` header against a resource of `total` bytes.
pub enum RangePlan {
    /// The requested range cannot be satisfied — answer 416 with
    /// `Content-Range: bytes */<total>`.
    Unsatisfiable,
    /// A single satisfiable range (inclusive, 0-based).
    Single {
        /// First byte served (inclusive).
        start: u64,
        /// Last byte served (inclusive).
        end: u64,
    },
}

/// Parse a `Range` header value (RFC 9110 §14.2) against a resource of
/// `total` bytes.
///
/// Returns `None` when the header is absent, malformed, or not a `bytes=`
/// unit specifier — callers then serve the whole entity. Only the *first*
/// range specifier is honored; multipart byterange responses are not
/// produced (clients that send multiple ranges get the first one).
pub fn parse_range(value: &str, total: u64) -> Option<RangePlan> {
    let value = value.trim();
    let spec = value
        .get(..6)
        .filter(|p| p.eq_ignore_ascii_case("bytes="))
        .map(|_| &value[6..])?;
    let spec = spec.split(',').next()?.trim();
    if spec.is_empty() {
        return None;
    }
    let (start_s, end_s) = spec.split_once('-')?;
    if total == 0 {
        return Some(RangePlan::Unsatisfiable);
    }
    match (start_s.is_empty(), end_s.is_empty()) {
        // Suffix range: the last N bytes.
        (true, false) => {
            let n: u64 = end_s.trim().parse().ok()?;
            if n == 0 {
                return Some(RangePlan::Unsatisfiable);
            }
            let start = total.saturating_sub(n);
            Some(RangePlan::Single {
                start,
                end: total - 1,
            })
        }
        // Open-ended range: from the start offset to EOF.
        (false, true) => {
            let start: u64 = start_s.trim().parse().ok()?;
            if start >= total {
                return Some(RangePlan::Unsatisfiable);
            }
            Some(RangePlan::Single {
                start,
                end: total - 1,
            })
        }
        // Closed range.
        (false, false) => {
            let start: u64 = start_s.trim().parse().ok()?;
            let end: u64 = end_s.trim().parse().ok()?;
            if start > end || start >= total {
                return Some(RangePlan::Unsatisfiable);
            }
            Some(RangePlan::Single {
                start,
                end: end.min(total - 1),
            })
        }
        (true, true) => Some(RangePlan::Unsatisfiable),
    }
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
#[cfg(test)]
mod range_tests {
    use super::*;
    #[test]
    fn parse_basics() {
        assert!(matches!(
            parse_range("bytes=0-3", 10),
            Some(RangePlan::Single { start: 0, end: 3 })
        ));
        assert!(matches!(
            parse_range("bytes=7-", 10),
            Some(RangePlan::Single { start: 7, end: 9 })
        ));
        assert!(matches!(
            parse_range("bytes=-2", 10),
            Some(RangePlan::Single { start: 8, end: 9 })
        ));
        assert!(matches!(
            parse_range("bytes=20-25", 10),
            Some(RangePlan::Unsatisfiable)
        ));
        assert!(parse_range("items=0-3", 10).is_none());
    }
}

/// Jail-resolution regression tests (SEC-ARCH review #2): every case the
/// old canonicalize-or-lexical fallback got wrong, plus the cases it got
/// right (kept as guard rails).
#[cfg(test)]
mod jail_tests {
    use super::*;
    use tempfile::{Builder, TempDir};

    /// Build a fresh jail tree: `<tmp>/users/alice/files` as the root and
    /// `<tmp>/users/victim/files` as the neighbour to escape into.
    fn jail(name: &str) -> (TempDir, PathBuf) {
        let tmp = Builder::new()
            .prefix(&format!("my-jcloud-jail-{name}-"))
            .tempdir()
            .expect("create jail tmp");
        let root = tmp.path().join("users/alice/files");
        let victim = tmp.path().join("users/victim/files");
        std::fs::create_dir_all(&root).expect("create root");
        std::fs::create_dir_all(&victim).expect("create victim");
        std::fs::write(victim.join("secret.txt"), b"victim secret").expect("victim file");
        (tmp, root)
    }

    #[actix_web::test]
    async fn inside_paths_resolve() {
        let (_tmp, root) = jail("inside");
        assert_eq!(resolve_within(&root, "").await.unwrap(), root);
        std::fs::create_dir(root.join("sub")).unwrap();
        assert_eq!(
            resolve_within(&root, "sub").await.unwrap(),
            root.join("sub")
        );
        assert_eq!(
            resolve_within(&root, "a/b/c").await.unwrap(),
            root.join("a/b/c")
        );
    }

    #[actix_web::test]
    async fn dotdot_is_rejected_lexically() {
        let (_tmp, root) = jail("dotdot");
        // The classic escape: exists or not, `..` components are refused.
        assert!(resolve_within(&root, "../victim/secret.txt").await.is_err());
        assert!(resolve_within(&root, "../../etc/passwd").await.is_err());
        // Even a `..` that would stay inside is rejected (clients send
        // canonical paths; strictness is the point).
        std::fs::create_dir(root.join("sub")).unwrap();
        assert!(resolve_within(&root, "sub/../x").await.is_err());
    }

    #[actix_web::test]
    async fn create_new_outside_jail_is_rejected() {
        // The old bypass: the target does not exist, canonicalize() fails,
        // and the lexical fallback let `root/../../victim/x` through.
        let (_tmp, root) = jail("create-new");
        assert!(resolve_within(&root, "newdir/deeper/newfile").await.is_ok());
        assert!(
            resolve_within(&root, "../../victim/secret.txt")
                .await
                .is_err()
        );
        assert!(resolve_within(&root, "x/../../../victim/y").await.is_err());
    }

    #[actix_web::test]
    async fn symlinked_intermediate_outside_is_rejected() {
        let (_tmp, root) = jail("symlink-mid");
        // root/escape -> ../victim/files (a real, existing outside dir)
        std::fs::create_dir(root.join("link")).unwrap();
        std::fs::remove_dir(root.join("link")).unwrap();
        std::os::unix::fs::symlink("../victim/files", root.join("escape")).expect("symlink");
        // The link itself resolves outside -> rejected...
        assert!(resolve_within(&root, "escape").await.is_err());
        // ...and so does anything created through it, even when the final
        // component does not exist yet (the canonicalize-failure case).
        assert!(resolve_within(&root, "escape/newfile").await.is_err());
    }

    #[actix_web::test]
    async fn existing_target_outside_is_rejected() {
        let (_tmp, root) = jail("symlink-exists");
        std::os::unix::fs::symlink("../victim/files/secret.txt", root.join("steal"))
            .expect("symlink");
        assert!(resolve_within(&root, "steal").await.is_err());
    }

    #[actix_web::test]
    async fn dangling_symlink_target_outside_is_rejected() {
        let (_tmp, root) = jail("symlink-dangle");
        // A dangling link whose target would live outside the jail.
        std::os::unix::fs::symlink("../../victim/files/nope.txt", root.join("dangle"))
            .expect("symlink");
        assert!(resolve_within(&root, "dangle").await.is_err());
        assert!(resolve_within(&root, "dangle/sub/x").await.is_err());
    }

    #[actix_web::test]
    async fn dangling_symlink_target_inside_is_accepted() {
        let (_tmp, root) = jail("symlink-dangle-in");
        std::os::unix::fs::symlink("real-later", root.join("dangle-in")).expect("symlink");
        // Target does not exist yet but resolves inside the jail: fine.
        assert!(resolve_within(&root, "dangle-in").await.is_ok());
        assert!(resolve_within(&root, "dangle-in/child").await.is_ok());
    }

    #[actix_web::test]
    async fn absolute_and_traversal_shapes_never_escape() {
        let (_tmp, root) = jail("shapes");
        // Leading slashes are trimmed, then `..` is rejected lexically.
        assert!(resolve_within(&root, "/../../etc/passwd").await.is_err());
        assert!(resolve_within(&root, "../..").await.is_err());
        assert!(resolve_within(&root, "sub/..").await.is_err());
        // Empty components between slashes collapse harmlessly inside.
        std::fs::create_dir(root.join("sub")).unwrap();
        assert!(resolve_within(&root, "sub//deep//x").await.is_ok());
    }

    #[test]
    fn percent_encode_segment_escapes_spaces_and_reserved() {
        assert_eq!(
            percent_encode_segment("26-12-25 00-50-33 5683.jpg"),
            "26-12-25%2000-50-33%205683.jpg"
        );
        assert_eq!(
            percent_encode_segment("plain_name-1.2~x"),
            "plain_name-1.2~x"
        );
        assert_eq!(percent_encode_segment("a/b"), "a%2Fb");
        assert_eq!(percent_encode_segment("100%"), "100%25");
    }

    #[test]
    fn encode_path_segments_matches_segmentwise_encoding() {
        // O-7 regression: the buffer-encoding path helper must produce
        // exactly what the old split/map/collect/join chain produced.
        assert_eq!(
            encode_path_segments("26-12-25 00-50-33 5683.jpg"),
            "26-12-25%2000-50-33%205683.jpg"
        );
        assert_eq!(
            encode_path_segments("Photos/2026/e%12.dat"),
            "Photos/2026/e%2512.dat"
        );
        // Trailing separator is preserved (old join("/") behaviour).
        assert_eq!(encode_path_segments("dir/sub/"), "dir/sub/");
        // Empty segments between slashes stay empty.
        assert_eq!(encode_path_segments("a//b"), "a//b");
        // The into-variant appends rather than replaces.
        let mut buf = String::from("prefix:");
        percent_encode_segment_into("a b", &mut buf);
        assert_eq!(buf, "prefix:a%20b");
    }
}
