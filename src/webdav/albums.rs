//! Photos albums (F-2): DB-backed collections under
//! `/remote.php/dav/photos/<user>/albums/`. Albums are pure metadata;
//! membership references `files_metadata.file_id` with FK cascades
//! (migration 0008). Member add/remove wire formats are a post-deploy
//! discovery (see docs/reference/CLIENT_REFERENCE.md) — member ops answer
//! 501 and log, so client attempts land in the server journal.

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use sqlx::SqlitePool;

use crate::{
    auth::{extractor::authenticate_dav, users::UserRow},
    config::AppConfig,
    error::AppError,
    webdav::{
        handlers::xml_escape,
        reports::http_date_from_epoch,
        storage::{percent_decode, percent_encode_segment},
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

/// All memberships of one album joined with live `files_metadata` rows
/// (members whose file was deleted/trashed are gone by FK cascade).
pub async fn list_members(
    pool: &SqlitePool,
    user_id: &str,
    album_id: i64,
) -> Result<Vec<MemberRow>, AppError> {
    let rows: Vec<(String, i64, i64, i64, String)> = sqlx::query_as(
        "SELECT f.rel_path, f.file_id, f.mtime, f.size_bytes, f.mime_type \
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
            |(rel_path, file_id, mtime, size_bytes, mime_type)| MemberRow {
                display_name: rel_path.rsplit('/').next().unwrap_or(&rel_path).to_string(),
                rel_path,
                file_id,
                mtime,
                size_bytes,
                mime_type,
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
pub async fn restore_memberships(
    pool: &SqlitePool,
    user_id: &str,
    snapshots: &[MembershipSnapshot],
) -> Result<usize, AppError> {
    let mut restored = 0usize;
    for snap in snapshots {
        let res = sqlx::query(
            "INSERT OR IGNORE INTO photos_album_members (album_id, file_id, added_at) \
             SELECT ?, f.file_id, strftime('%Y-%m-%dT%H:%M:%SZ','now') \
             FROM files_metadata f \
             WHERE f.user_id = ? AND f.rel_path = ?",
        )
        .bind(snap.album_id)
        .bind(user_id)
        .bind(&snap.rel_path)
        .execute(pool)
        .await?;
        restored += res.rows_affected() as usize;
    }
    Ok(restored)
}

/// Re-insert memberships after a rename: prefix-rewrite each snapshot
/// rel_path (`old_rel` → `new_rel`, and `old_rel/...` → `new_rel/...` for
/// directory renames), then re-insert using the same INSERT OR IGNORE /
/// rel_path-lookup body as [`restore_memberships`]. Files that vanished stay
/// gone (their members died with them — correct). Unaffected memberships
/// re-insert as no-ops. Mirrors `restore_shares`' old/new prefix semantics.
pub async fn restore_memberships_renamed(
    pool: &SqlitePool,
    user_id: &str,
    snapshots: &[MembershipSnapshot],
    old_rel: &str,
    new_rel: &str,
) -> Result<usize, AppError> {
    let old_prefix = format!("{old_rel}/");
    let mut restored = 0usize;
    for snap in snapshots {
        let rel_path = if snap.rel_path == old_rel {
            new_rel.to_string()
        } else if let Some(rest) = snap.rel_path.strip_prefix(&old_prefix) {
            format!("{new_rel}/{rest}")
        } else {
            snap.rel_path.clone()
        };
        let res = sqlx::query(
            "INSERT OR IGNORE INTO photos_album_members (album_id, file_id, added_at) \
             SELECT ?, f.file_id, strftime('%Y-%m-%dT%H:%M:%SZ','now') \
             FROM files_metadata f \
             WHERE f.user_id = ? AND f.rel_path = ?",
        )
        .bind(snap.album_id)
        .bind(user_id)
        .bind(&rel_path)
        .execute(pool)
        .await?;
        restored += res.rows_affected() as usize;
    }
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

/// `PROPFIND` / `MKCOL` / `DELETE` on `/photos/<user>/albums/<name>[/]`.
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
                             <d:getlastmodified>{mtime}</d:getlastmodified>\
                             <d:getcontentlength>{size}</d:getcontentlength>\
                             <oc:fileid>{file_id}</oc:fileid>\
                             <nc:has-preview>{preview}</nc:has-preview>\
                             </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>\n",
                            href = xml_escape(&href),
                            display = xml_escape(&member.display_name),
                            mtime = http_date_from_epoch(member.mtime),
                            size = member.size_bytes,
                            file_id = member.file_id,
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

/// Member-level ops under `/photos/<user>/albums/<name>/<tail>`.
/// The client's add/remove-member wire format is NOT yet observed
/// (Client-log.txt has none — MKCOL itself returns 201 since 0.1.0-14,
/// so the album step succeeds; the member ops simply never appeared in
/// the log). Answer 501 and log, so the next dogfood session captures
/// the real ops in the journal.
pub async fn member_entry(
    req: HttpRequest,
    pool: web::Data<SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    let method = req.method().as_str().to_string();
    let path = req.path().to_string();
    tracing::warn!("photos album member op (wire format TBD): {method} {path}");
    // Auth first, so unauthenticated/foreign requests get 401/403, not 501:
    if let Err(err) = authed_albums_user(&req, pool.get_ref(), &config).await {
        return err.error_response();
    }
    AppError::NotImplemented("album member operations not implemented yet".to_string())
        .error_response()
}
