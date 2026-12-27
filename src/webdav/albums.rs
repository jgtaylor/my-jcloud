//! Photos albums (F-2): DB-backed collections under
//! `/remote.php/dav/photos/<user>/albums/`. Albums are pure metadata;
//! membership references `files_metadata.file_id` with FK cascades
//! (migration 0008). Member add/remove wire formats are a post-deploy
//! discovery (see docs/reference/CLIENT_REFERENCE.md) — member ops answer
//! 501 and log, so client attempts land in the server journal.

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use sqlx::SqlitePool;

use crate::{
    auth::{extractor::authenticate_dav, users::UserRow, users::now_utc},
    config::AppConfig,
    error::AppError,
    webdav::{
        dav_oc_id,
        handlers::xml_escape,
        reports::http_date_from_epoch,
        storage::{INDEX_BATCH_CHUNK, percent_decode, percent_encode_segment},
    },
};

const XML_PROLOG: &str = "<?xml version=\"1.0\" encoding=\"utf-8\" ?>\n<d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\" xmlns:nc=\"http://nextcloud.org/ns\">\n";

// ---- storage helpers -------------------------------------------------

/// One row of `photos_albums`.
#[derive(Debug, Clone)]
pub struct AlbumRow {
    /// `photos_albums.id`.
    pub id: i64,
    /// Album name (unique per user, case-sensitive).
    pub name: String,
}

/// One album membership joined with its file's metadata row.
#[derive(Debug, Clone)]
pub struct MemberRow {
    /// `files_metadata.rel_path` of the member file.
    pub rel_path: String,
    /// `files_metadata.file_id` of the member file.
    pub file_id: i64,
    /// Base name of the member file (for `d:displayname`).
    pub display_name: String,
    /// Filesystem mtime in epoch seconds (`files_metadata.mtime`).
    pub mtime: i64,
    /// File size in bytes (`files_metadata.size_bytes`).
    pub size_bytes: i64,
    /// MIME type (`files_metadata.mime_type`).
    pub mime_type: String,
    /// Quoted entity tag (`files_metadata.etag`) — the same value the
    /// main-tree PROPFIND emits for this file (V5: NextcloudKit parses
    /// `d:getetag` and strips the quotes; the member listing used to
    /// omit it entirely).
    pub etag: String,
    /// `files_metadata.favorite` flag (0/1).
    pub favorite: i64,
}

/// Create an album for `user_id`. A duplicate `(user_id, name)` pair is a
/// unique violation, surfaced as [`AppError::Conflict`]; the MKCOL handler
/// translates it to 405 (DAV: MKCOL on an existing collection).
pub async fn create_album(pool: &SqlitePool, user_id: &str, name: &str) -> Result<(), AppError> {
    sqlx::query("INSERT INTO photos_albums (user_id, name, created_at) VALUES (?, ?, ?)")
        .bind(user_id)
        .bind(name)
        .bind(crate::auth::users::now_utc())
        .execute(pool)
        .await
        .map_err(|e| match e {
            sqlx::error::Error::Database(db) if db.is_unique_violation() => {
                AppError::Conflict("album already exists".into())
            }
            other => AppError::from(other),
        })?;
    Ok(())
}

/// All albums of one user, ordered by name.
pub async fn list_albums(pool: &SqlitePool, user_id: &str) -> Result<Vec<AlbumRow>, AppError> {
    let rows: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, name FROM photos_albums WHERE user_id = ? ORDER BY name")
            .bind(user_id)
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name)| AlbumRow { id, name })
        .collect())
}

/// Look up one album by `(user_id, name)`; album names are case-sensitive
/// (SQLite BINARY collation on `UNIQUE(user_id, name)`).
pub async fn find_album(
    pool: &SqlitePool,
    user_id: &str,
    name: &str,
) -> Result<Option<AlbumRow>, AppError> {
    let row: Option<(i64, String)> =
        sqlx::query_as("SELECT id, name FROM photos_albums WHERE user_id = ? AND name = ?")
            .bind(user_id)
            .bind(name)
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|(id, name)| AlbumRow { id, name }))
}

/// Number of memberships of one album.
pub async fn album_item_count(pool: &SqlitePool, album_id: i64) -> Result<i64, AppError> {
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM photos_album_members WHERE album_id = ?")
        .bind(album_id)
        .fetch_one(pool)
        .await?;
    Ok(n)
}

/// Delete one album; its memberships cascade (`ON DELETE CASCADE`).
/// Returns whether a row was deleted.
pub async fn delete_album(pool: &SqlitePool, user_id: &str, name: &str) -> Result<bool, AppError> {
    let res = sqlx::query("DELETE FROM photos_albums WHERE user_id = ? AND name = ?")
        .bind(user_id)
        .bind(name)
        .execute(pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

/// Rename one album (`MOVE` on the album collection — the iOS client's
/// rename; dogfood 2026-12-26 answered 405 and the rename never
/// persisted). Memberships reference `album_id`, so they survive a rename
/// untouched. A duplicate `(user_id, name)` is [`AppError::Conflict`]
/// (409). Returns whether the row was renamed.
pub async fn rename_album(
    pool: &SqlitePool,
    user_id: &str,
    old_name: &str,
    new_name: &str,
) -> Result<bool, AppError> {
    let res = sqlx::query("UPDATE photos_albums SET name = ? WHERE user_id = ? AND name = ?")
        .bind(new_name)
        .bind(user_id)
        .bind(old_name)
        .execute(pool)
        .await
        .map_err(|e| match e {
            sqlx::error::Error::Database(db) if db.is_unique_violation() => {
                AppError::Conflict("album already exists".into())
            }
            other => AppError::from(other),
        })?;
    Ok(res.rows_affected() > 0)
}

/// Overwrite rename (DAV `Overwrite: T` onto an existing album): the source
/// album's memberships merge into the target album and the source row is
/// removed. The target keeps its name, id and memberships; nothing is lost.
/// Membership rows are keyed on `album_id`, so this is the only place a
/// rename touches `photos_album_members`.
pub async fn merge_album(
    pool: &SqlitePool,
    src_album_id: i64,
    target_album_id: i64,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT OR IGNORE INTO photos_album_members (album_id, file_id, added_at) \
         SELECT ?, file_id, added_at FROM photos_album_members WHERE album_id = ?",
    )
    .bind(target_album_id)
    .bind(src_album_id)
    .execute(pool)
    .await?;
    sqlx::query("DELETE FROM photos_album_members WHERE album_id = ?")
        .bind(src_album_id)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM photos_albums WHERE id = ?")
        .bind(src_album_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Membership insert behind the iOS client's add-to-album wire format:
/// `COPY`/`MOVE` a files-tree file onto
/// `photos/<user>/albums/<album>/<name>` (dogfood 2026-12-26: every such
/// COPY answered 404 because the photos destination resolved against the
/// files root). `dest_rel` is the photos-destination remainder after
/// `parse_destination` stripped `/remote.php/dav/photos/<user>/` — i.e.
/// `albums/<album>/<name>...`. The source must be an indexed file of the
/// requesting user; the album must exist. Idempotent via
/// `UNIQUE(album_id, file_id)` — the client re-copies the same file
/// freely. The bytes stay in the files tree: albums are views, not copies.
///
/// Returns whether the membership was newly created — callers answer
/// `201 Created` for a new member and `204 No Content` when the file was
/// already in the album (the skill-documented Nextcloud semantics).
pub async fn add_album_member(
    pool: &SqlitePool,
    user: &UserRow,
    src_rel: &str,
    dest_rel: &str,
) -> Result<bool, AppError> {
    // `dest_rel` is percent-decoded already (parse_destination).
    let parts: Vec<&str> = dest_rel.split('/').collect();
    let album_name = if parts.len() >= 2 && parts[0] == "albums" {
        parts[1]
    } else {
        return Err(AppError::BadRequest(
            "malformed photos destination".to_string(),
        ));
    };
    let album = find_album(pool, &user.id, album_name)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("no such album '{album_name}'")))?;
    let row: Option<(i64, i64)> = sqlx::query_as(
        "SELECT file_id, is_dir FROM files_metadata WHERE user_id = ? AND rel_path = ?",
    )
    .bind(&user.id)
    .bind(src_rel)
    .fetch_optional(pool)
    .await?;
    let (file_id, is_dir) =
        row.ok_or_else(|| AppError::NotFound(format!("source '{src_rel}' is not indexed")))?;
    if is_dir != 0 {
        return Err(AppError::Conflict(
            "albums hold files, not directories".to_string(),
        ));
    }
    let result = sqlx::query(
        "INSERT OR IGNORE INTO photos_album_members (album_id, file_id, added_at) \
         VALUES (?, ?, ?)",
    )
    .bind(album.id)
    .bind(file_id)
    .bind(crate::auth::users::now_utc())
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Parse an album rename's Destination header: must be
/// `/remote.php/dav/photos/<user>/albums/<name>` (exactly one segment
/// after `albums/`); the new name is percent-decoded and validated like
/// [`album_name_from_path`].
fn album_rename_destination(dest: &str) -> Result<String, AppError> {
    let path = if let Some(idx) = dest.find("://") {
        dest[idx + 3..]
            .find('/')
            .map(|slash| dest[idx + 3 + slash..].to_string())
            .unwrap_or_default()
    } else {
        dest.to_string()
    };
    let rest = path
        .strip_prefix("/remote.php/dav/photos/")
        .ok_or_else(|| {
            AppError::BadRequest("MOVE destination outside the photos tree".to_string())
        })?;
    let mut parts = rest.splitn(4, '/');
    let _owner = parts.next().unwrap_or("");
    let albums = parts.next().unwrap_or("");
    let raw_name = parts.next().unwrap_or("");
    let tail = parts.next().unwrap_or("");
    if albums != "albums" || raw_name.is_empty() || !tail.is_empty() {
        return Err(AppError::BadRequest(
            "MOVE destination must be an album collection".to_string(),
        ));
    }
    let decoded = percent_decode(raw_name);
    let new_name = decoded.trim().trim_end_matches('/');
    if new_name.is_empty()
        || new_name.chars().count() > 255
        || new_name.contains(['/', '\\'])
        || new_name.chars().any(|c| c.is_control())
    {
        return Err(AppError::BadRequest("invalid album name".to_string()));
    }
    Ok(new_name.to_string())
}

/// All memberships of one album joined with live `files_metadata` rows
/// (members whose file was deleted/trashed are gone by FK cascade).
pub async fn list_members(
    pool: &SqlitePool,
    user_id: &str,
    album_id: i64,
) -> Result<Vec<MemberRow>, AppError> {
    let rows: Vec<(String, i64, i64, i64, String, String, i64)> = sqlx::query_as(
        "SELECT f.rel_path, f.file_id, f.mtime, f.size_bytes, f.mime_type, f.etag, f.favorite \
         FROM photos_album_members m \
         JOIN files_metadata f ON f.file_id = m.file_id \
         WHERE m.album_id = ? AND f.user_id = ? AND f.is_dir = 0 \
         ORDER BY f.rel_path",
    )
    .bind(album_id)
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(rel_path, file_id, mtime, size_bytes, mime_type, etag, favorite)| MemberRow {
                display_name: rel_path.rsplit('/').next().unwrap_or(&rel_path).to_string(),
                rel_path,
                file_id,
                mtime,
                size_bytes,
                mime_type,
                etag,
                favorite,
            },
        )
        .collect())
}

/// (album id, rel_path) pairs for every membership of one user — used to
/// survive full re-index cycles that delete and recreate all
/// `files_metadata` rows (the public_shares pattern).
#[derive(Debug, Clone)]
pub struct MembershipSnapshot {
    /// `photos_albums.id` of the album.
    pub album_id: i64,
    /// `files_metadata.rel_path` of the member file.
    pub rel_path: String,
}

/// Snapshot every membership of one user before a full re-index.
pub async fn snapshot_memberships(
    pool: &SqlitePool,
    user_id: &str,
) -> Result<Vec<MembershipSnapshot>, AppError> {
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT m.album_id, f.rel_path FROM photos_album_members m \
         JOIN files_metadata f ON f.file_id = m.file_id \
         JOIN photos_albums a ON a.id = m.album_id \
         WHERE a.user_id = ?",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(album_id, rel_path)| MembershipSnapshot { album_id, rel_path })
        .collect())
}

/// Re-insert memberships after a full delete+re-sync: look each file up by
/// its (unchanged) rel_path; files that vanished stay gone (their members
/// died with them — correct). Mirrors `restore_shares` semantics.
///
/// Hardening batch 2, item 1: chunked `rel_path -> file_id` lookups and
/// multi-row `INSERT OR IGNORE` chunks inside one transaction, instead of
/// one statement per membership. `added_at` is stamped once per call with
/// [`now_utc`] — the same `%Y-%m-%dT%H:%M:%SZ` format the per-row
/// `strftime('now')` produced.
pub async fn restore_memberships(
    pool: &SqlitePool,
    user_id: &str,
    snapshots: &[MembershipSnapshot],
) -> Result<usize, AppError> {
    restore_memberships_mapped(pool, user_id, snapshots, |snap| snap.rel_path.clone()).await
}

/// Re-insert memberships after a rename: prefix-rewrite each snapshot
/// rel_path (`old_rel` → `new_rel`, and `old_rel/...` → `new_rel/...` for
/// directory renames), then re-insert using the same batched body as
/// [`restore_memberships`]. Files that vanished stay gone (their members
/// died with them — correct). Unaffected memberships re-insert as no-ops.
/// Mirrors `restore_shares`' old/new prefix semantics.
pub async fn restore_memberships_renamed(
    pool: &SqlitePool,
    user_id: &str,
    snapshots: &[MembershipSnapshot],
    old_rel: &str,
    new_rel: &str,
) -> Result<usize, AppError> {
    let old_prefix = format!("{old_rel}/");
    restore_memberships_mapped(pool, user_id, snapshots, |snap| {
        if snap.rel_path == old_rel {
            new_rel.to_string()
        } else if let Some(rest) = snap.rel_path.strip_prefix(&old_prefix) {
            format!("{new_rel}/{rest}")
        } else {
            snap.rel_path.clone()
        }
    })
    .await
}

/// Shared batched body behind [`restore_memberships`] /
/// [`restore_memberships_renamed`]: map each snapshot to its target
/// rel_path, resolve file ids in chunked lookups, then multi-row
/// `INSERT OR IGNORE` chunks inside one transaction. Returns the number of
/// memberships actually inserted.
async fn restore_memberships_mapped(
    pool: &SqlitePool,
    user_id: &str,
    snapshots: &[MembershipSnapshot],
    map_rel: impl Fn(&MembershipSnapshot) -> String,
) -> Result<usize, AppError> {
    if snapshots.is_empty() {
        return Ok(0);
    }
    let targets: Vec<(usize, String)> = snapshots
        .iter()
        .enumerate()
        .map(|(idx, snap)| (idx, map_rel(snap)))
        .collect();

    let mut tx = pool.begin().await?;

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

    let now = now_utc();
    let mut restored = 0usize;
    for chunk in targets.chunks(INDEX_BATCH_CHUNK) {
        let insertable: Vec<(usize, i64)> = chunk
            .iter()
            .filter_map(|(idx, rel)| file_ids.get(rel).map(|&file_id| (*idx, file_id)))
            .collect();
        if insertable.is_empty() {
            continue;
        }
        let mut sql = String::from(
            "INSERT OR IGNORE INTO photos_album_members (album_id, file_id, added_at) VALUES ",
        );
        for (i, _) in insertable.iter().enumerate() {
            if i > 0 {
                sql.push(',');
            }
            sql.push_str("(?, ?, ?)");
        }
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
        for (idx, file_id) in &insertable {
            query = query
                .bind(snapshots[*idx].album_id)
                .bind(file_id)
                .bind(&now);
        }
        restored += query.execute(&mut *tx).await?.rows_affected() as usize;
    }
    tx.commit().await?;
    Ok(restored)
}

// ---- handlers ----------------------------------------------------------

/// Shared auth + ownership check for the albums subtree (mirrors
/// `photos_collection`: authenticate, then the path user must equal the
/// authenticated user).
async fn authed_albums_user(
    req: &HttpRequest,
    pool: &SqlitePool,
    config: &AppConfig,
) -> Result<(UserRow, String), AppError> {
    let username = req
        .path()
        .strip_prefix("/remote.php/dav/photos/")
        .and_then(|rest| rest.split('/').next())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::NotFound("no such photos collection".to_string()))?
        .to_string();
    let user = authenticate_dav(req.headers(), pool, config).await?;
    if user.username != username {
        return Err(AppError::Forbidden(format!(
            "path belongs to '{username}' but authenticated as '{}'",
            user.username
        )));
    }
    Ok((user, username))
}

/// Extract, percent-decode and sanitise the `{album}` segment from an
/// album-entry path (`/remote.php/dav/photos/<user>/albums/<name>[/]`).
/// The iOS client sends percent-encoded names (`Test%204ish`); decoding
/// BEFORE validation means the stored name is the human name (hrefs then
/// stay single-encoded via `percent_encode_segment`) and validation
/// applies to the decoded name — a wire `%2F` decodes to `/` and is
/// correctly rejected by the check below.
fn album_name_from_path(path: &str) -> Result<String, AppError> {
    let raw = path
        .strip_prefix("/remote.php/dav/photos/")
        .and_then(|rest| rest.split('/').nth(2))
        .unwrap_or("");
    let decoded = percent_decode(raw);
    let name = decoded.trim();
    if name.is_empty()
        || name.chars().count() > 255
        || name.contains(['/', '\\'])
        || name.chars().any(|c| c.is_control())
    {
        return Err(AppError::BadRequest("invalid album name".to_string()));
    }
    Ok(name.to_string())
}

/// Build the SINGLE `<d:propstat>` block for one album — the
/// client-requested property set (F-2b/F-2c). Round 4: exactly ONE
/// 200 propstat per response; value-less properties (location,
/// collaborators — no data source yet: no geocoding, albums are private,
/// YAGNI — and last-photo/dateRange for an empty album) go in as EMPTY
/// elements inside it, never in a separate 404 propstat. Reason:
/// NextcloudKit 7.8.2's `parseAlbumsXML` (shipped with iOS 35.3.1) reads
/// `element["d:propstat"]["d:prop"]` once — with two `<d:propstat>`
/// children SwiftyXMLParser yields an `.sequence` accessor, every further
/// subscript fails, `.element?.text` is nil, the status check sees "" and
/// EVERY album is silently skipped (the Albums tab renders its empty
/// state). A 404 propstat is therefore parse-poison for the shipped
/// client, even though it is the more spec-explicit shape.
///
/// `nc:last-photo` is the newest member's FILE_ID (max by (mtime,
/// file_id)) — a file-id string, NOT a date; the client fetches the
/// cover via its file-id metadata cache. `nc:dateRange` matches the
/// real Nextcloud serialisation: photos/lib/Sabre/PropFindPlugin.php
/// `json_encode`s `AlbumRootBase::getDateRange()`, which returns
/// `['start' => earliest, 'end' => latest]` over member mtimes, i.e.
/// `{"start":<epoch>,"end":<epoch>}` — NOT RFC 3339.
fn album_propstat(name: &str, members: &[MemberRow]) -> String {
    let count = members.len() as i64;
    let mut props = format!(
        "<d:displayname>{name}</d:displayname>\
         <d:resourcetype><d:collection/></d:resourcetype>\
         <nc:nbItems>{count}</nc:nbItems>",
        name = xml_escape(name),
    );
    if members.is_empty() {
        // Value-less in client-request order (nc:last-photo,
        // nc:location, nc:dateRange, nc:collaborators).
        props.push_str("<nc:last-photo/><nc:location/><nc:dateRange/><nc:collaborators/>");
    } else {
        let last = members
            .iter()
            .max_by_key(|m| (m.mtime, m.file_id))
            .expect("members non-empty");
        let start = members.iter().map(|m| m.mtime).min().expect("non-empty");
        let end = members.iter().map(|m| m.mtime).max().expect("non-empty");
        props.push_str(&format!(
            "<nc:last-photo>{file_id}</nc:last-photo>\
             <nc:location/>\
             <nc:dateRange>{{\"start\":{start},\"end\":{end}}}</nc:dateRange>\
             <nc:collaborators/>",
            file_id = last.file_id,
        ));
    }
    format!("<d:propstat><d:prop>{props}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>")
}

/// `PROPFIND` `/photos/<user>/albums[/]` — the albums collection.
pub async fn albums_collection(
    req: HttpRequest,
    pool: web::Data<SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    let result: Result<HttpResponse, AppError> = async {
        let (user, _) = authed_albums_user(&req, pool.get_ref(), &config).await?;
        if req.method().as_str() != "PROPFIND" {
            return Err(AppError::MethodNotAllowed(
                "PROPFIND only on the albums collection".to_string(),
            ));
        }
        let albums = list_albums(pool.get_ref(), &user.id).await?;
        let base = req.path().trim_end_matches('/').to_string();
        let mut xml = String::from(XML_PROLOG);
        // The collection itself:
        xml.push_str(&format!(
            "<d:response><d:href>{href}/</d:href><d:propstat><d:prop>\
             <d:resourcetype><d:collection/></d:resourcetype>\
             </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>\n",
            href = xml_escape(&base),
        ));
        for album in &albums {
            let members = list_members(pool.get_ref(), &user.id, album.id).await?;
            let href = format!("{}/{}", base, percent_encode_segment(&album.name));
            xml.push_str(&format!(
                "<d:response><d:href>{href}/</d:href>{props}</d:response>\n",
                href = xml_escape(&href),
                props = album_propstat(&album.name, &members),
            ));
        }
        xml.push_str("</d:multistatus>");
        Ok(HttpResponse::Ok()
            .status(actix_web::http::StatusCode::MULTI_STATUS)
            .content_type("application/xml; charset=utf-8")
            .body(xml))
    }
    .await;
    match result {
        Ok(response) => response,
        Err(err) => err.error_response(),
    }
}

/// `PROPFIND` / `MKCOL` / `MOVE` / `DELETE` on
/// `/photos/<user>/albums/<name>[/]`.
pub async fn album_entry(
    req: HttpRequest,
    pool: web::Data<SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    let result: Result<HttpResponse, AppError> = async {
        let (user, _) = authed_albums_user(&req, pool.get_ref(), &config).await?;
        let name = album_name_from_path(req.path())?;
        match req.method().as_str() {
            "PROPFIND" => {
                let album = find_album(pool.get_ref(), &user.id, &name)
                    .await?
                    .ok_or_else(|| AppError::NotFound(format!("no such album '{name}'")))?;
                // One membership fetch feeds both the album propstat
                // (count, last-photo, dateRange) and the member listing.
                let members = list_members(pool.get_ref(), &user.id, album.id).await?;
                let base = req.path().trim_end_matches('/').to_string();
                let depth = req
                    .headers()
                    .get("Depth")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("1");
                let mut xml = String::from(XML_PROLOG);
                xml.push_str(&format!(
                    "<d:response><d:href>{href}/</d:href>{props}</d:response>\n",
                    href = xml_escape(&base),
                    props = album_propstat(&name, &members),
                ));
                if depth != "0" {
                    for member in &members {
                        let href = format!(
                            "/remote.php/dav/files/{}/{}",
                            user.username,
                            member
                                .rel_path
                                .split('/')
                                .map(percent_encode_segment)
                                .collect::<Vec<_>>()
                                .join("/")
                        );
                        let has_preview = member.mime_type.starts_with("image/")
                            || member.mime_type.starts_with("video/");
                        xml.push_str(&format!(
                            "<d:response><d:href>{href}</d:href><d:propstat><d:prop>\
                             <d:displayname>{display}</d:displayname>\
                             <d:resourcetype/>\
                             <d:getlastmodified>{mtime}</d:getlastmodified>\
                             <d:getcontentlength>{size}</d:getcontentlength>\
                             <d:getcontenttype>{content_type}</d:getcontenttype>\
                             <d:getetag>{etag}</d:getetag>\
                             <oc:permissions>RGDNVW</oc:permissions>\
                             <oc:size>{size}</oc:size>\
                             <oc:fileid>{file_id}</oc:fileid>\
                             <oc:id>{oc_id}</oc:id>\
                             <oc:favorite>{favorite}</oc:favorite>\
                             <oc:owner-id>{owner}</oc:owner-id>\
                             <nc:has-preview>{preview}</nc:has-preview>\
                             </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>\n",
                            href = xml_escape(&href),
                            display = xml_escape(&member.display_name),
                            mtime = http_date_from_epoch(member.mtime),
                            size = member.size_bytes,
                            content_type = xml_escape(&member.mime_type),
                            // The index row's quoted etag — identical to
                            // what the main-tree PROPFIND emits for this
                            // file (V5: NextcloudKit strips the quotes).
                            etag = member.etag,
                            file_id = member.file_id,
                            // Canonical `dav_oc_id` shape: the iOS client
                            // stores this value and recovers the file id
                            // with `splitOcId` (exactly two parts when
                            // split on "oc"); without it the album photo
                            // tap guard fails silently.
                            oc_id = dav_oc_id(member.file_id, &config.server.instance_id),
                            favorite = member.favorite,
                            owner = xml_escape(&user.username),
                            preview = if has_preview { "1" } else { "0" },
                        ));
                    }
                }
                xml.push_str("</d:multistatus>");
                Ok(HttpResponse::Ok()
                    .status(actix_web::http::StatusCode::MULTI_STATUS)
                    .content_type("application/xml; charset=utf-8")
                    .body(xml))
            }
            "MKCOL" => {
                create_album(pool.get_ref(), &user.id, &name)
                    .await
                    .map_err(|e| match e {
                        AppError::Conflict(_) => {
                            AppError::MethodNotAllowed("album already exists".to_string())
                        }
                        other => other,
                    })?;
                Ok(HttpResponse::Created().finish())
            }
            "MOVE" => {
                // Album rename (the iOS client's wire format; dogfood
                // 2026-12-26 answered 405 and the rename never persisted).
                // Memberships reference album_id, so they survive a rename
                // untouched. Collision follows the DAV `Overwrite` header
                // (nextcloud-ios-albums skill): `Overwrite: F` → 412;
                // overwrite (the default) merges the source album's
                // memberships into the target and answers 204.
                let album = find_album(pool.get_ref(), &user.id, &name)
                    .await?
                    .ok_or_else(|| AppError::NotFound(format!("no such album '{name}'")))?;
                let dest = req
                    .headers()
                    .get("Destination")
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| {
                        AppError::BadRequest("MOVE requires a Destination header".to_string())
                    })?;
                let new_name = album_rename_destination(dest)?;
                let overwrite = req
                    .headers()
                    .get("Overwrite")
                    .and_then(|v| v.to_str().ok())
                    .map(|v| !v.eq_ignore_ascii_case("F"))
                    .unwrap_or(true);
                match find_album(pool.get_ref(), &user.id, &new_name).await? {
                    Some(target) if overwrite => {
                        merge_album(pool.get_ref(), album.id, target.id).await?;
                        Ok(HttpResponse::NoContent().finish())
                    }
                    Some(_) => Err(AppError::PreconditionFailed(format!(
                        "album '{new_name}' already exists"
                    ))),
                    None => {
                        rename_album(pool.get_ref(), &user.id, &album.name, &new_name).await?;
                        Ok(HttpResponse::Created().finish())
                    }
                }
            }
            "DELETE" => {
                let deleted = delete_album(pool.get_ref(), &user.id, &name).await?;
                if deleted {
                    Ok(HttpResponse::NoContent().finish())
                } else {
                    Err(AppError::NotFound(format!("no such album '{name}'")))
                }
            }
            other => Err(AppError::MethodNotAllowed(format!(
                "{other} not supported on an album"
            ))),
        }
    }
    .await;
    match result {
        Ok(response) => response,
        Err(err) => err.error_response(),
    }
}

/// Member-level ops under `/photos/<user>/albums/<album>/<member-rel>`.
/// Wire format captured 2026-12-26 and confirmed by the
/// nextcloud-ios-albums skill: removing a file from an album DELETEs the
/// member URL and answers 204 with the bytes untouched in the files tree
/// (albums are views — the file stays in the files tree, only the
/// membership row goes). DELETE only; anything else 405s.
pub async fn member_entry(
    req: HttpRequest,
    pool: web::Data<SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    let result: Result<HttpResponse, AppError> = async {
        let (user, _) = authed_albums_user(&req, pool.get_ref(), &config).await?;
        // `/remote.php/dav/photos/<user>/albums/<album>/<member-rel>`
        let rest = req
            .path()
            .strip_prefix("/remote.php/dav/photos/")
            .ok_or_else(|| AppError::NotFound("no such album member".to_string()))?;
        let mut parts = rest.splitn(3, '/');
        let _owner = parts.next().unwrap_or("");
        let _albums = parts.next().unwrap_or("");
        let raw_tail = parts.next().unwrap_or("");
        let (raw_album, raw_member) = raw_tail
            .split_once('/')
            .ok_or_else(|| AppError::NotFound("no such album member".to_string()))?;
        let album_name = percent_decode(raw_album);
        let member_rel = percent_decode(raw_member);
        let album = find_album(pool.get_ref(), &user.id, &album_name)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("no such album '{album_name}'")))?;
        // The client removes members through the flat album view, so it
        // DELETEs the member's FILE NAME while the indexed rel_path
        // carries directories (V5 on-device, 2026-12-27: `IMG_5686.DNG`
        // for `Photos/2026-12/IMG_5686.DNG` 404'd and the membership
        // survived — the photo reappeared on the next album sync).
        // Resolve through the album's own membership set: an exact
        // rel_path match wins, otherwise the basename match.
        let members: Vec<(i64, String)> = sqlx::query_as(
            "SELECT m.file_id, f.rel_path FROM photos_album_members m \
             JOIN files_metadata f ON f.file_id = m.file_id \
             WHERE m.album_id = ?",
        )
        .bind(album.id)
        .fetch_all(pool.get_ref())
        .await?;
        let (file_id, _) = members
            .iter()
            .find(|(_, rel)| rel == &member_rel)
            .or_else(|| {
                members
                    .iter()
                    .find(|(_, rel)| rel.rsplit('/').next() == Some(member_rel.as_str()))
            })
            .ok_or_else(|| {
                AppError::NotFound(format!("'{member_rel}' is not a member of this album"))
            })?;
        match req.method().as_str() {
            "DELETE" => {
                let res = sqlx::query(
                    "DELETE FROM photos_album_members WHERE album_id = ? AND file_id = ?",
                )
                .bind(album.id)
                .bind(file_id)
                .execute(pool.get_ref())
                .await?;
                if res.rows_affected() > 0 {
                    Ok(HttpResponse::NoContent().finish())
                } else {
                    Err(AppError::NotFound(format!(
                        "'{member_rel}' is not in album '{album_name}'"
                    )))
                }
            }
            other => Err(AppError::MethodNotAllowed(format!(
                "{other} not supported on an album member"
            ))),
        }
    }
    .await;
    match result {
        Ok(response) => response,
        Err(err) => err.error_response(),
    }
}
