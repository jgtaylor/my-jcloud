# F-2: Photos albums on the DAV photos tree (DB-backed)

> **ARCHIVED 2026-12-27:** DONE — executed, shipped (0.1.0-16..19 + Round 2
> in 0.1.0-15-era fixes) and dogfood-verified; moved out of `planning/`.
>
> **Status:** DONE · implemented 2026-12-26 — Tasks 1–8 complete; code at
> `503e0a3`, `800a007`, `f7343c7`, `974cb24`, `adee3a5` (145/145 green);
> plan fix `b5afe0e`. Member add/remove wire format + deploy verification
> ride the post-deploy checklist below.
>
> **Round 2 (post-deploy dogfood, 2026-12-26): PLANNED** — album rendering
> (malformed XML prolog + 4 of 5 client-requested properties missing),
> SEARCH page-size override, HEIC previews (400 → decode). Executed by
> 2 subagents; see the `Round 2` section at the end of this file.
>
> **Authoritative for:** the F-2 implementation sequence (DB-backed photos
> albums). Created 2026-12-26 from the RC-3 investigation
> (`docs/reference/CLIENT_REFERENCE.md` @ `51c2c5a`).

**Date:** 2026-12-26 · **Repo:** `/home/jgtaylor/workspace/my-jcloud` · **Branch:** `main` (HEAD `51c2c5a`)
**Predecessor context:** `docs/reference/CLIENT_REFERENCE.md` §6 RC-3, §7 F-2. RC-1 timestamp fix: `3eb82f1`.

## Goal

Make the iOS Nextcloud client's album feature work: `MKCOL /remote.php/dav/photos/<user>/albums/<name>/`
must return 201 (today: 404 — the client's only hard ERROR), albums must be listable and
deletable, and album membership must live in the database with FK cascades (delete the
file → member disappears; remove the member → file untouched).

## Current context / assumptions (all verified 2026-12-26, do not re-derive)

1. **No album storage exists today.** The photos DAV tree is a virtual stub:
   - `photos_collection` (`src/webdav/handlers.rs:205`) answers PROPFIND with a
     hand-formatted empty multistatus; everything else → 405.
   - Deeper paths hit `photos_not_found` (`src/webdav/handlers.rs:259`) → 404.
   - Routes: `src/main.rs:178–192` — `photos/{username}`, `photos/{username}/{collection}`,
     `photos/{username}/{collection}/` → `photos_collection`;
     `photos/{username}/{collection}/{tail:.*}` → `photos_not_found`.
   - Zero `album` hits in `migrations/`.
2. **What `~/Nextcloud/Client-log.txt` already shows** (the 2026-12-26 dogfood session):
   - L13930: `PROPFIND /remote.php/dav/photos/jgtaylor/albums/` with body requesting
     `nc:last-photo`, `nc:nbItems`, `nc:location`, `nc:dateRange`, `nc:collaborators`
     → our empty stub answered 200/364 bytes ("no albums" renders, no crash).
   - L13946: `MKCOL /remote.php/dav/photos/jgtaylor/albums/Doggies/` (no body) →
     **404** → client ERROR "The requested resource could not be found". The flow dies
     here: **the log contains no member add/remove operations**, so the exact wire
     format for adding/removing members is UNKNOWN. It must be captured after the next
     deployment (see Post-deploy checklist). Do not guess it now.
3. **Trashbin semantics** (`src/webdav/trashbin.rs:198` `move_to_trash`): trashing a file
   renames the bytes under `<data>/users/<user>/trashbin/.trash-<nanos>`, inserts a
   `trashbin` row, then calls `storage::remove_metadata` — **the `files_metadata` row is
   deleted** (file_id lost; quota keeps counting via the trashbin row). `restore`
   (`trashbin.rs:318`) renames back and re-indexes → **a NEW file_id** (AUTOINCREMENT).
   Permanent delete (`purge_entry`/`empty_trash`) only touches `trashbin` rows.
4. **Full re-index semantics**: `POST /admin/reindex` (`src/web/admin.rs:433`) runs
   `remove_metadata(user_id, "")` = `DELETE FROM files_metadata WHERE user_id = ?`
   (ALL rows), then `sync_tree` (fresh rows, fresh file_ids). Same pattern in the rsync
   path (`src/ssh_rsync/mod.rs:259`). **Consequence:** a plain FK cascade on
   `photos_album_members.file_id` would wipe every membership on every re-index —
   memberships must be snapshotted/restored around it, exactly like `public_shares`
   already is (`admin.rs:430–450` + `storage::snapshot_shares`/`restore_shares`,
   `storage.rs:695/760` — the from/to remap pattern to copy).
   Rename (`src/web/files/actions.rs:149`) also deletes + re-inserts the row
   (new file_id) → memberships must be remapped there too.
5. **Schema facts** (`migrations/0001_init.sql:58`, `0006_mtime.sql`):
   `files_metadata(file_id INTEGER PRIMARY KEY AUTOINCREMENT, user_id TEXT REFERENCES
   users(id) ON DELETE CASCADE, rel_path TEXT, …, UNIQUE(user_id, rel_path), mtime INTEGER)`.
   Pool sets `PRAGMA foreign_keys = ON` (cascades fire). Migrations are embedded via
   `sqlx::migrate!`; queries are runtime `sqlx::query()` (NO `.sqlx` offline cache,
   NO `query!` macros) → adding a migration file needs no `cargo sqlx prepare`.
   Next migration number: **0008**.
6. **Test harness** (`tests/webdav.rs`): `temp_data_dir(name)`, `spawn_server(path)`,
   `seed_user(&server, username) -> (username, password, user_id)`, `basic(u, p)`,
   `http(addr, method, path, &auth_slice, body)`, `http_with_headers(...)`.
   Tests get a pool via `db::init_pool(&server.data_dir).await`. Baseline: **141/141**
   (`cargo test --workspace`).
7. **Conventions** (AGENTS.md): `thiserror` domain errors, no `.unwrap()` in handlers;
   `cargo check` + `cargo test` after each module; docs cite commit hashes; one commit
   per logical change; do NOT touch the uncommitted `AGENTS.md` edits.

## Architecture / proposed approach

**DB option (decided).** Albums are pure metadata: `photos_albums` (one row per album,
`UNIQUE(user_id, name)`) and `photos_album_members` (row per membership, FK
`album_id → photos_albums ON DELETE CASCADE`, FK `file_id → files_metadata ON DELETE
CASCADE`, `UNIQUE(album_id, file_id)`). The media bytes stay in the files tree (source
of truth); the photos tree stays virtual (no filesystem directory for albums, so nothing
leaks into desktop sync and quota is unaffected). Cascades give the required semantics
for free: file deleted/trashed → membership row dies; album deleted → members die;
removing a member → one row, file untouched. The only wrinkle is that full re-index and
rename delete-and-recreate the `files_metadata` row: membership is snapshotted by
`rel_path` and restored by path lookup around those operations (the existing
`public_shares` pattern). Member **add** is deferred to post-deploy wire-format
discovery (member ops answer 501 + log, so the client's attempts land in the server
journal); member **removal** and album CRUD are implemented now.

## Step-by-step tasks

### Task 1 — RED: album CRUD test skeleton

Write the failing test first. Append to `tests/webdav.rs` (place it after the RC-1 test
`search_getlastmodified_is_filesystem_mtime_not_index_time`):

```rust
/// F-2: album CRUD on the photos DAV tree. MKCOL creates (201), PROPFIND
/// lists with `nc:nbItems`, DELETE removes (204). Membership is DB-side:
/// inserted directly (the add-member wire format is a post-deploy discovery).
#[actix_web::test]
async fn photos_albums_crud_and_membership() {
    let data_dir = temp_data_dir("photos-albums");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    // A photo in the library.
    let (status, _) = http(
        server.addr, "PUT", "/remote.php/dav/files/walter/pic.jpg", &auth_slice, b"jpeg",
    )
    .await;
    assert_eq!(status, 201);

    // MKCOL creates the album.
    let (status, _) = http(
        server.addr, "MKCOL", "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice, &[],
    )
    .await;
    assert_eq!(status, 201, "MKCOL album -> 201");

    // Duplicate MKCOL -> 405 (DAV: collection already exists).
    let (status, _) = http(
        server.addr, "MKCOL", "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice, &[],
    )
    .await;
    assert_eq!(status, 405, "duplicate MKCOL -> 405");

    // PROPFIND the albums collection: the album is listed with nc:nbItems.
    // NOTE: the real http_with_headers takes ONE header slice and returns a
    // 3-tuple (u16, String, Vec<u8>) — combine Depth + Basic auth into a
    // single slice and take the body from element [2] (copy the existing
    // Depth-test call shape at tests/webdav.rs:338).
    let propfind = |path: &'static str, depth: &'static str| async {
        let mut headers: Vec<(String, String)> =
            vec![("Depth".to_string(), depth.to_string())];
        headers.extend(auth_slice.iter().cloned());
        let (status, _text, resp) = http_with_headers(
            server.addr, "PROPFIND", path, &headers, &[],
        )
        .await;
        assert_eq!(status, 207, "PROPFIND {path} -> 207");
        String::from_utf8_lossy(&resp).into_owned()
    };
    let list = propfind("/remote.php/dav/photos/walter/albums/", "1").await;
    assert!(list.contains("Doggies"), "album listed: {list}");
    assert!(list.contains("<nc:nbItems>0</nc:nbItems>"), "nbItems: {list}");

    // Add a membership directly (DB side; wire format discovered post-deploy).
    // NOTE: sqlx 0.9.1 — an INSERT...SELECT yields no row, so query_scalar
    // + fetch_one() returns Err(RowNotFound); use execute + rows_affected.
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let res = sqlx::query(
        "INSERT INTO photos_album_members (album_id, file_id, added_at) \
         SELECT a.id, f.file_id, strftime('%Y-%m-%dT%H:%M:%SZ','now') \
         FROM photos_albums a, files_metadata f \
         WHERE a.user_id = ? AND a.name = 'Doggies' \
           AND f.user_id = ? AND f.rel_path = 'pic.jpg'",
    )
    .bind(&user_id).bind(&user_id)
    .execute(&pool).await.expect("insert membership");
    assert_eq!(res.rows_affected(), 1);

    // Album PROPFIND now lists the member with its file id.
    let album = propfind("/remote.php/dav/photos/walter/albums/Doggies/", "1").await;
    assert!(album.contains("pic.jpg"), "member listed: {album}");
    assert!(album.contains("<oc:fileid>"), "member carries fileid: {album}");
    assert!(album.contains("<nc:nbItems>1</nc:nbItems>"), "nbItems=1: {album}");

    // DELETE removes the album; members cascade.
    let (status, _) = http(
        server.addr, "DELETE", "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice, &[],
    )
    .await;
    assert_eq!(status, 204, "DELETE album -> 204");
    let orphaned: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM photos_album_members")
        .fetch_one(&pool).await.expect("count");
    assert_eq!(orphaned, 0, "members cascaded with the album");

    // DELETE a missing album -> 404.
    let (status, _) = http(
        server.addr, "DELETE", "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice, &[],
    )
    .await;
    assert_eq!(status, 404);

    server._handle.abort();
}
```

Note (verified 2026-12-26 against tests/webdav.rs:28 and the sqlx-sqlite 0.9.1 source):
`http_with_headers(addr, method, path, headers, body) -> (u16, String, Vec<u8>)` — one
combined header slice, body is element [2]; and an `INSERT ... SELECT` yields no row, so
use `.execute(&pool)` + `rows_affected()`, never `query_scalar(...).fetch_one()`.
`AppError` has no `Created` variant — the MKCOL handler builds `HttpResponse::Created()`
directly. Also: the existing test `photos_albums_collection_is_empty_207`
(tests/webdav.rs:3553) asserts the old empty-stub behavior for the `albums` collection —
when the real handlers land (Task 5), update or retire that test in the same commit.

Run:

```bash
cargo test --test webdav photos_albums_crud 2>&1 | tail -5
```

Expected: **FAIL** — `assertion `left == right` ... 404 != 201` at the MKCOL step
(the catch-all `photos_not_found` answers 404 today).

### Task 2 — Migration `migrations/0008_photos_albums.sql`

```sql
-- 0008_photos_albums.sql: albums on the photos DAV tree (F-2).
-- Albums are pure metadata: the media bytes stay in the files tree (source
-- of truth) and membership references files_metadata.file_id, so deleting
-- the file cascades the member away and deleting the album cascades its
-- members. Trashing a file deletes its files_metadata row (trashbin.rs
-- move_to_trash), so members exist only while the file is indexed; restore
-- assigns a NEW file_id and does NOT re-add the member (documented).
-- Full re-index (admin reindex / rsync full sync) deletes and recreates all
-- files_metadata rows: callers must snapshot/restore memberships by
-- rel_path around it (the public_shares pattern) or the cascade wipes them.
CREATE TABLE photos_albums (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(user_id, name)
);

CREATE INDEX idx_photos_albums_user ON photos_albums(user_id);

CREATE TABLE photos_album_members (
    album_id INTEGER NOT NULL REFERENCES photos_albums(id) ON DELETE CASCADE,
    file_id INTEGER NOT NULL REFERENCES files_metadata(file_id) ON DELETE CASCADE,
    added_at TEXT NOT NULL,
    UNIQUE(album_id, file_id)
);

CREATE INDEX idx_photos_album_members_file ON photos_album_members(file_id);
```

Verify (the Task-1 test still fails — no handler yet — but every test that spawns a
server must still pass, proving the migration applies cleanly):

```bash
cargo test --workspace 2>&1 | grep -E 'test result' | awk '{s+=$4; f+=$6} END {print "passed:", s, "failed:", f}'
```

Expected: `passed: 141 failed: 1` (the 1 failure is the new Task-1 test).

Commit: `git add migrations/0008_photos_albums.sql tests/webdav.rs && git commit -m "db: photos_albums + photos_album_members (F-2 step 1: schema)"`

### Task 3 — Routes in `src/main.rs`

Insert this block **immediately above** the existing `// Photos DAV tree:` comment
(`src/main.rs:174`), i.e. BEFORE the `photos/{username}/{collection}` resource —
actix-web matches in registration order, and `/photos/<user>/albums` would otherwise
be swallowed by the generic `{collection}` / `{collection}/{tail}` routes:

```rust
            // Photos albums (F-2): DB-backed collections under the photos
            // tree. Registered ahead of the generic {collection} routes so
            // `albums` paths resolve here instead of the stub/404.
            .service(
                web::resource("/remote.php/dav/photos/{username}/albums")
                    .route(web::route().to(webdav::albums::albums_collection)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/albums/")
                    .route(web::route().to(webdav::albums::albums_collection)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/albums/{album}")
                    .route(web::route().to(webdav::albums::album_entry)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/albums/{album}/")
                    .route(web::route().to(webdav::albums::album_entry)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/albums/{album}/{tail:.*}")
                    .route(web::route().to(webdav::albums::member_entry)),
            )
```

Add `pub mod albums;` to `src/webdav/mod.rs` (alongside `handlers`, `storage`, …).

Verify: `cargo check` compiles (albums module may be a stub at this point — create it
in Task 4 before committing; this task is only correct together with Task 4's module).

### Task 4 — `src/webdav/albums.rs`: storage helpers + album handlers

New module. Auth reuses `crate::webdav::handlers`'s `authenticate_dav` (import exactly
as `photos_collection` does) and the same username-must-match-authenticated-user check.
Error type: `AppError` (thiserror) — map sqlx unique violations to 405.

Complete file (adapt helper visibility to what `handlers.rs` exports — check
`crate::webdav::handlers::authenticate_dav` is `pub(crate)` or pub; if the photos
collection's auth helper is private, replicate its 15-line shape rather than widening
visibility):

```rust
//! Photos albums (F-2): DB-backed collections under
//! `/remote.php/dav/photos/<user>/albums/`. Albums are pure metadata;
//! membership references `files_metadata.file_id` with FK cascades
//! (migration 0008). Member add/remove wire formats are a post-deploy
//! discovery (see docs/reference/CLIENT_REFERENCE.md) — member ops answer
//! 501 and log, so client attempts land in the server journal.

use actix_web::{web, HttpRequest, HttpResponse};
use sqlx::SqlitePool;

use crate::config::AppConfig;
use crate::error::AppError; // adjust to the actual AppError import path used in handlers.rs

// ---- storage helpers -------------------------------------------------

pub struct AlbumRow {
    pub id: i64,
    pub name: String,
}

pub struct MemberRow {
    pub rel_path: String,
    pub file_id: i64,
    pub display_name: String,
    pub mtime: i64,
}

pub async fn create_album(
    pool: &SqlitePool,
    user_id: &str,
    name: &str,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO photos_albums (user_id, name, created_at) VALUES (?, ?, ?)",
    )
    .bind(user_id)
    .bind(name)
    .bind(crate::webdav::storage::now_utc()) // use whatever now-stamp helper storage.rs exposes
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
// ^ map the unique violation to 405 at the handler level (Conflict -> 409 is fine,
//   but DAV says MKCOL-on-existing -> 405; translate in the handler, see below).

pub async fn list_albums(pool: &SqlitePool, user_id: &str) -> Result<Vec<AlbumRow>, AppError> {
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT id, name FROM photos_albums WHERE user_id = ? ORDER BY name",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id, name)| AlbumRow { id, name }).collect())
}

pub async fn find_album(
    pool: &SqlitePool,
    user_id: &str,
    name: &str,
) -> Result<Option<AlbumRow>, AppError> {
    let row: Option<(i64, String)> = sqlx::query_as(
        "SELECT id, name FROM photos_albums WHERE user_id = ? AND name = ?",
    )
    .bind(user_id)
    .bind(name)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(id, name)| AlbumRow { id, name }))
}

pub async fn album_item_count(pool: &SqlitePool, album_id: i64) -> Result<i64, AppError> {
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM photos_album_members WHERE album_id = ?")
        .bind(album_id)
        .fetch_one(pool)
        .await?;
    Ok(n)
}

pub async fn delete_album(pool: &SqlitePool, user_id: &str, name: &str) -> Result<bool, AppError> {
    let res = sqlx::query("DELETE FROM photos_albums WHERE user_id = ? AND name = ?")
        .bind(user_id)
        .bind(name)
        .execute(pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn list_members(
    pool: &SqlitePool,
    user_id: &str,
    album_id: i64,
) -> Result<Vec<MemberRow>, AppError> {
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT f.rel_path, f.file_id FROM photos_album_members m \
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
        .map(|(rel_path, file_id)| MemberRow {
            display_name: rel_path.rsplit('/').next().unwrap_or(&rel_path).to_string(),
            rel_path,
            file_id,
            mtime: 0, // filled by the handler from files_metadata if needed; see note below
        })
        .collect())
}
```

NOTE on `mtime`: extend the `list_members` SELECT with `f.mtime` (and `f.etag`)
instead of the `0` placeholder — the handler emits `d:getlastmodified` from
`mtime` via the same `http_date_from_epoch` shape used in `reports.rs` after
`3eb82f1` (replicate that 4-line function here or make it `pub(crate)` in
`reports.rs` and import — prefer making it `pub(crate)` and importing, DRY).

Membership snapshot/restore (for Task 7):

```rust
/// (album id, rel_path) pairs for every membership of one user — used to
/// survive full re-index cycles that delete and recreate all
/// `files_metadata` rows (the public_shares pattern).
pub struct MembershipSnapshot {
    pub album_id: i64,
    pub rel_path: String,
}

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
```

### Task 5 — Handlers (GREEN for Task 1)

Same file `src/webdav/albums.rs`. Model the XML on `photos_collection`'s multistatus
formatting and reuse `xml_escape` (make it `pub(crate)` in `handlers.rs` if private —
DRY). Handler skeleton:

```rust
/// Shared auth + ownership check for the albums subtree (mirrors
/// `photos_collection`: authenticate, then the path user must equal the
/// authenticated user).
async fn authed_albums_user(
    req: &HttpRequest,
    pool: &SqlitePool,
    config: &AppConfig,
) -> Result<(crate::auth::UserRow /* match the real type */, String), AppError> {
    let username = req
        .path()
        .trim_start_matches("/remote.php/dav/photos/")
        .split('/')
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::NotFound("no such photos collection".into()))?
        .to_string();
    let user = /* same authenticate_dav call photos_collection uses */;
    if user.username != username {
        return Err(AppError::Forbidden(format!(
            "path belongs to '{username}' but authenticated as '{}'", user.username
        )));
    }
    Ok((user, username))
}

/// PROPFIND `/photos/<user>/albums[/]` — the albums collection.
pub async fn albums_collection(
    req: HttpRequest,
    pool: web::Data<SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    let result: Result<HttpResponse, AppError> = async {
        let (user, _) = authed_albums_user(&req, pool.get_ref(), &config).await?;
        if req.method().as_str() != "PROPFIND" {
            return Err(AppError::MethodNotAllowed(
                "PROPFIND only on the albums collection".into(),
            ));
        }
        let albums = list_albums(pool.get_ref(), &user.id).await?;
        let base = "/remote.php/dav/photos".to_string(); // build hrefs from the request path like photos_collection does
        let mut xml = String::from(
            "<?xml version=\"1.0\" encoding=\"utf-8\" ?>\n\
             <d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\" xmlns:nc=\"http://nextcloud.org/ns\">\n",
        );
        // collection itself (Depth 0 or 1):
        xml.push_str(&format!(
            "<d:response><d:href>{base}/</d:href><d:propstat><d:prop>\
             <d:resourcetype><d:collection/></d:resourcetype>\
             </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>\n",
            base = xml_escape(&collection_href(&req)),
        ));
        for album in &albums {
            let n = album_item_count(pool.get_ref(), album.id).await?;
            xml.push_str(&format!(
                "<d:response><d:href>{href}/</d:href><d:propstat><d:prop>\
                 <d:displayname>{name}</d:displayname>\
                 <d:resourcetype><d:collection/></d:resourcetype>\
                 <nc:nbItems>{n}</nc:nbItems>\
                 </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>\n",
                href = xml_escape(&format!("{}/albums/{}", collection_href(&req), xml_escape(&album.name))),
                name = xml_escape(&album.name),
                n = n,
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
        Ok(r) => r,
        Err(e) => e.error_response(),
    }
}

/// PROPFIND / MKCOL / DELETE on `/photos/<user>/albums/<name>[/]`.
pub async fn album_entry(
    req: HttpRequest,
    pool: web::Data<SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    // 1. authed_albums_user; 2. album name = the {album} path segment
    //    (parse from req.path(), same split style as photos_collection);
    //    3. sanitize: trim; reject empty, >255 chars, or containing
    //       '/' | '\\' | control chars -> AppError::BadRequest.
    // 4. dispatch on method:
    //    - PROPFIND: find_album -> 404 if missing. Depth 0: album collection
    //      response (resourcetype collection, displayname, nc:nbItems).
    //      Depth 1: ALSO one <d:response> per member from list_members:
    //        href = "/remote.php/dav/files/<user>/<rel_path>"  (the files
    //        tree — existing GET/preview paths resolve it unchanged),
    //        props: d:displayname, d:getlastmodified (http date from the
    //        file's mtime), oc:fileid, d:getcontentlength (size_bytes —
    //        extend the members SELECT), nc:has-preview>1</...> for
    //        image/video mimes.
    //    - MKCOL: create_album; unique violation -> 405 MethodNotAllowed;
    //      success -> 201 Created (empty body).
    //    - DELETE: delete_album -> 204 No Content; missing -> 404.
    //    - anything else -> 405.
}

/// Member-level ops under `/photos/<user>/albums/<name>/<tail>`.
/// The client's add/remove-member wire format is NOT yet observed
/// (Client-log.txt has none — the flow died at MKCOL 404). Answer 501 and
/// log, so the next dogfood session captures the real ops in the journal:
pub async fn member_entry(
    req: HttpRequest,
    pool: web::Data<SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    let method = req.method().as_str().to_string();
    let path = req.path().to_string();
    tracing::warn!("photos album member op (wire format TBD): {method} {path}");
    // auth check first (401/403 before 501), then:
    AppError::NotImplemented("album member operations not implemented yet".into())
        .error_response() // 501
}
```

Add `NotImplemented` to `AppError` (thiserror) with `error_response() -> 501` if it
does not exist (check `src/error.rs` / wherever `AppError` lives — `grep -rn "enum AppError" src/`).
Also add `pub(crate)` to `xml_escape` and the http-date helper as described in Task 4.

Run the Task-1 test:

```bash
cargo test --test webdav photos_albums_crud 2>&1 | tail -5
```

Expected: **PASS** (1 test). Then `cargo test --workspace` → 142 passed, 0 failed.
Commit: `git add -A src/ tests/webdav.rs && git commit -m "webdav: DB-backed photos albums — MKCOL/PROPFIND/DELETE (F-2, fixes RC-3 album 404)"`

### Task 6 — Trashbin interaction test (cascade through the real trash path)

Append to `tests/webdav.rs`:

```rust
/// F-2 + trashbin: trashing a member file deletes its files_metadata row
/// (trashbin.rs move_to_trash), so the FK cascade removes the membership.
/// Permanent delete keeps it gone. Restore re-indexes with a NEW file_id and
/// does NOT re-add the member (documented decision, migration 0008).
/// Directory trash cascades all descendant memberships.
#[actix_web::test]
async fn photos_album_membership_trashbin_cascade() {
    let data_dir = temp_data_dir("albums-trashbin");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    for name in ["a.jpg", "sub/b.jpg"] {
        let (status, _) = http(
            server.addr, "PUT", &format!("/remote.php/dav/files/walter/{name}"),
            &auth_slice, b"jpeg",
        )
        .await;
        assert_eq!(status, 201, "PUT {name}");
    }
    let (status, _) = http(
        server.addr, "MKCOL", "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice, &[],
    )
    .await;
    assert_eq!(status, 201);

    // Both files into the album (direct SQL — see Task 1 note).
    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    for rel in ["a.jpg", "sub/b.jpg"] {
        sqlx::query(
            "INSERT INTO photos_album_members (album_id, file_id, added_at) \
             SELECT a.id, f.file_id, strftime('%Y-%m-%dT%H:%M:%SZ','now') \
             FROM photos_albums a, files_metadata f \
             WHERE a.user_id = ? AND a.name = 'Doggies' AND f.user_id = ? AND f.rel_path = ?",
        )
        .bind(&user_id).bind(&user_id).bind(rel)
        .execute(&pool).await.expect("insert membership");
    }
    let count = || async {
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM photos_album_members")
            .fetch_one(&pool).await.expect("count");
        n
    };
    assert_eq!(count().await, 2);

    // Trash one file via DAV -> move_to_trash deletes its files_metadata
    // row -> cascade removes exactly that membership.
    let (status, _) = http(
        server.addr, "DELETE", "/remote.php/dav/files/walter/a.jpg", &auth_slice, &[],
    )
    .await;
    assert_eq!(status, 204, "DELETE file -> 204 (trashed)");
    assert_eq!(count().await, 1, "trashed file's membership cascaded");

    // Restore FIRST, then empty: empty_trash deletes ALL of the user's
    // trashbin rows, so the original ordering (empty -> restore) destroyed
    // the entry restore needs. EXECUTION FIX 2026-12-26. Restore is
    // DAV-reachable: PUT /remote.php/dav/trashbin/<user>/<entry_id> -> 204
    // (409 when the original path is occupied).
    let entry_id: i64 = sqlx::query_scalar(
        "SELECT id FROM trashbin WHERE user_id = ? AND original_path = 'a.jpg'",
    )
    .bind(&user_id)
    .fetch_one(&pool)
    .await
    .expect("trashbin row for a.jpg");
    let (status, _) = http(
        server.addr, "PUT", &format!("/remote.php/dav/trashbin/walter/{entry_id}"),
        &auth_slice, &[],
    )
    .await;
    assert_eq!(status, 204, "restore -> 204");
    let (status, _) = http(
        server.addr, "GET", "/remote.php/dav/files/walter/a.jpg", &auth_slice, &[],
    )
    .await;
    assert_eq!(status, 200, "restored file is back in the files tree");
    assert_eq!(count().await, 1, "restore does not re-add the member");

    // Re-trash the restored file (now a NON-member) so the empty-trash step
    // actually purges something, then empty: permanent delete keeps the
    // membership count unchanged (the row died at trash time, not purge
    // time).
    let (status, _) = http(
        server.addr, "DELETE", "/remote.php/dav/files/walter/a.jpg", &auth_slice, &[],
    )
    .await;
    assert_eq!(status, 204, "re-trash non-member -> 204");
    assert_eq!(count().await, 1, "trashing a non-member changes nothing");

    // Empty trash (permanent delete) -> count unchanged (row was already gone).
    let (status, _) = http(
        server.addr, "DELETE", "/remote.php/dav/trashbin/walter/trash/", &auth_slice, &[],
    )
    .await;
    assert!(status == 204 || status == 200, "empty trash -> {status}");
    assert_eq!(count().await, 1, "permanent delete keeps the member gone");

    // Directory trash cascades every descendant membership. b.jpg's
    // membership was never removed (only a.jpg was trashed), so the re-add
    // must be INSERT OR IGNORE — a plain INSERT would violate
    // UNIQUE(album_id, file_id). EXECUTION FIX 2026-12-26.
    sqlx::query(
        "INSERT OR IGNORE INTO photos_album_members (album_id, file_id, added_at) \
         SELECT a.id, f.file_id, strftime('%Y-%m-%dT%H:%M:%SZ','now') \
         FROM photos_albums a, files_metadata f \
         WHERE a.user_id = ? AND a.name = 'Doggies' AND f.user_id = ? AND f.rel_path = 'sub/b.jpg'",
    )
    .bind(&user_id).bind(&user_id)
    .execute(&pool).await.expect("re-add membership");
    let (status, _) = http(
        server.addr, "DELETE", "/remote.php/dav/files/walter/sub/", &auth_slice, &[],
    )
    .await;
    assert_eq!(status, 204, "DELETE dir -> 204");
    assert_eq!(count().await, 0, "dir trash cascaded all members");

    server._handle.abort();
}
```

Fill the two `// ...` sections from the existing trashbin tests in `tests/webdav.rs`
(`grep -n "trashbin" tests/webdav.rs` — copy their request shapes exactly; if restore
is only reachable via the web UI, call `webdav::trashbin::restore(&pool, &user, &config, id)`
directly — `UserRow`/config construction: copy from an existing web_ui test).

Run:

```bash
cargo test --test webdav photos_album_membership_trashbin 2>&1 | tail -5
```

Expected: **PASS**. Commit: `git add tests/webdav.rs && git commit -m "test: album membership trashes with its file (F-2, trashbin cascade)"`

### Task 7 — Membership survival across full re-index + rename

Wire `snapshot_memberships`/`restore_memberships` into the three delete-and-recreate
sites, mirroring the `public_shares` blocks:

1. **`src/web/admin.rs` (~line 430):** inside the per-user loop, next to the existing
   `snapshot_shares` call, add `let members = albums::snapshot_memberships(pool.get_ref(), &user_id).await.unwrap_or_default();`
   before `remove_metadata`, and after the successful `sync_tree` + `restore_shares`,
   call `albums::restore_memberships(pool.get_ref(), &user_id, &members)` and log the
   count on failure (same triage-#10 fire-and-forget style as the shares block).
2. **`src/ssh_rsync/mod.rs` (~line 259):** identical snapshot/restore around the
   `remove_metadata(&pool, &user_id, "")` + re-sync sequence.
3. **Rename — `src/web/files/actions.rs` (~line 149):** the row is deleted and
   re-inserted under a new path (new file_id), and the membership cascade dies
   with the old row — so the original `UPDATE ... SET file_id = (SELECT ...)`
   remap matches ZERO rows (the membership rows are already gone by the time
   the re-index would run).
   **[EXECUTION FIX 2026-12-26 — supersedes the `remap_member_file` design.]**
   Mirror the shares pattern instead:
   - BEFORE `remove_metadata(&old_rel)` (next to the `snapshot_shares` call at
     actions.rs:148): `let members = albums::snapshot_memberships(pool.get_ref(), &user.id).await?;`
     (whole-user snapshot; unaffected memberships re-insert as INSERT-OR-IGNORE
     no-ops, so a whole-user snapshot is safe at this site).
   - AFTER the re-index + `restore_shares` block: call a new helper
     `albums::restore_memberships_renamed(pool, user_id, &members, &old_rel, &new_rel)`
     that prefix-rewrites each snapshot rel_path (`old_rel` → `new_rel`, and
     `old_rel/...` → `new_rel/...` for directory renames), then re-inserts using
     the same INSERT OR IGNORE / rel_path-lookup body as `restore_memberships`.
     Files that vanished stay gone (their members died with them — correct).
   This is exactly `restore_shares`' old/new prefix semantics applied to
   memberships; it handles single-file and directory renames uniformly.

TDD — append the test FIRST:

```rust
/// F-2: a full re-index deletes and recreates every files_metadata row;
/// album memberships survive via snapshot/restore keyed on rel_path
/// (the public_shares pattern). Files that vanished stay gone.
#[actix_web::test]
async fn photos_album_memberships_survive_reindex() {
    let data_dir = temp_data_dir("albums-reindex");
    let server = spawn_server(data_dir.path().to_path_buf()).await;
    let (username, password, user_id) = seed_user(&server, "walter").await;
    let auth = basic(&username, &password);
    let auth_slice: [(String, String); 1] = [(auth.0.clone(), auth.1.clone())];

    let (status, _) = http(
        server.addr, "PUT", "/remote.php/dav/files/walter/pic.jpg", &auth_slice, b"jpeg",
    )
    .await;
    assert_eq!(status, 201);
    let (status, _) = http(
        server.addr, "MKCOL", "/remote.php/dav/photos/walter/albums/Doggies/",
        &auth_slice, &[],
    )
    .await;
    assert_eq!(status, 201);

    let pool = db::init_pool(&server.data_dir).await.expect("pool");
    let file_id: i64 = sqlx::query_scalar(
        "SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = 'pic.jpg'",
    )
    .bind(&user_id).fetch_one(&pool).await.expect("file id");
    sqlx::query(
        "INSERT INTO photos_album_members (album_id, file_id, added_at) \
         VALUES ((SELECT id FROM photos_albums WHERE user_id = ? AND name = 'Doggies'), \
                 ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(&user_id).bind(file_id)
    .execute(&pool).await.expect("insert membership");

    // Simulate the admin/rsync full re-index cycle at the storage layer:
    // snapshot -> remove all -> sync_tree -> restore.
    let snaps = webdav::albums::snapshot_memberships(&pool, &user_id).await.expect("snapshot");
    assert_eq!(snaps.len(), 1);
    webdav::storage::remove_metadata(&pool, &user_id, "").await.expect("remove all");
    let after_wipe: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM photos_album_members")
        .fetch_one(&pool).await.expect("count");
    assert_eq!(after_wipe, 0, "cascade wiped memberships (expected)");
    let root = data_dir.path().join("users").join("walter").join("files");
    webdav::storage::sync_tree(&pool, &user_id, &root).await.expect("sync_tree");
    let restored = webdav::albums::restore_memberships(&pool, &user_id, &snaps).await.expect("restore");
    assert_eq!(restored, 1);

    // And through the real admin endpoint if it is test-reachable
    // (check how admin reindex is authenticated — session cookie vs header;
    // if cheap, hit it here and assert the count is still 1; otherwise the
    // post-deploy checklist covers it with curl).

    server._handle.abort();
}
```

Run: `cargo test --test webdav photos_album_memberships_survive 2>&1 | tail -5` → **PASS**
(the helper-level assertions pass with Task 4's helpers; the admin.rs/rsync/actions.rs
wiring is verified by `cargo check` + the existing web_ui suite staying green, plus the
post-deploy curl check). Full suite: `cargo test --workspace` → expect 144 passed,
0 failed. Commit: `git add src/ tests/webdav.rs && git commit -m "webdav: album memberships survive re-index and rename (F-2, snapshot/restore)"`

### Task 8 — Docs (commit-hash convention)

1. `docs/reference/DATABASE_SCHEMA.md`: add §"photos_albums / photos_album_members"
   after the `files_metadata` section: table definitions, the cascade semantics, the
   trash/restore note (member lost on restore — new file_id), the re-index
   snapshot/restore requirement, and bump **Last verified** to the Task-7 commit hash.
2. `docs/reference/CLIENT_REFERENCE.md`: F-2 → mark **fixed/done — `<hash>`** for the
   album-CRUD scope; state explicitly that member add/remove wire formats are still
   open (member ops 501+log) and point at the post-deploy checklist below. Bump
   **Last verified** in the same commit.
3. `docs/history/PROJECT_STATUS.md`: append a dated work-log entry (what landed,
   commit hashes) per `docs/README.md` reading path #2.
4. `docs/STATUS.md`: refresh the Photos/client-compat line (full rewrite of the
   affected section, citing the commit hashes).
5. `git add docs/ && git commit -m "docs: record F-2 album support (<hashes>)"` citing
   the code commits per the AGENTS.md convention.

### Post-deploy checklist (NOT code — do after the next release reaches cloud1)

1. Deploy the release containing these commits to cloud1 (service restart — ask the
   user first per AGENTS.md safety rule).
2. `curl -s -X MKCOL -u <cred> https://papertigerautomatons.ch/remote.php/dav/photos/jgtaylor/albums/Doggies/`
   → expect **201** (was 404).
3. In the iOS app: open Photos → Albums → create "Doggies" → expect no ERROR; the
   album appears in the list (PROPFIND albums/ now returns `nc:nbItems`).
4. **Capture the member wire format:** add 2–3 photos to the album in the app, then
   pull `Client-log.txt` from `~/Nextcloud/` (ask the user to upload per the iPhone
   log workflow) and `grep -n -i 'albums/Doggies' Client-log.txt`. Record the exact
   methods/bodies in CLIENT_REFERENCE.md §6 RC-3, then implement member-add (and
   member-remove) against the observed shapes — replacing the 501 `member_entry`.
   The server journal also logged every 501'd op (`tracing::warn!` in `member_entry`)
   as a fallback source.
5. Verify album member rendering: `d:getlastmodified` on members must show the file's
   real date (RC-1 contract), previews/thumbnails inside the album must work
   (`oc:fileid` + `nc:has-preview` emitted), and decide whether `nc:last-photo`
   (album tile thumbnail) is needed — the client PROPFINDs it; if album tiles render
   empty, add it (max-mtime member file id) as a follow-up.
6. Confirm the files-tree href shape for members works for download/open from the
   album view (the plan emits `/remote.php/dav/files/<user>/<rel_path>`; if the
   client expects album-scoped hrefs, add alias routes resolving to the files
   handlers).

## Tests / validation summary

| Step | Command | Expected |
| --- | --- | --- |
| After Task 1 | `cargo test --test webdav photos_albums_crud` | FAIL (404 ≠ 201) |
| After Task 2 | `cargo test --workspace` | 141 passed, 1 failed (new test) |
| After Task 5 | `cargo test --test webdav photos_albums_crud` | PASS |
| After Task 5 | `cargo test --workspace` | 142 passed, 0 failed |
| After Task 6 | `cargo test --test webdav photos_album_membership_trashbin` | PASS |
| After Task 7 | `cargo test --test webdav photos_album_memberships_survive` | PASS |
| After Task 7 | `cargo test --workspace` | 144 passed, 0 failed |
| Final | `cargo check --tests && cargo clippy 2>&1 \| tail -3` (if clippy is in use) | clean |

Per AGENTS.md: `cargo check` + `cargo test` after every task; commit after each task
(hashes cited in Task 8 docs). Do not commit the pre-existing uncommitted `AGENTS.md`
edits — stage files explicitly (`git add <paths>`, never `git add -A` blindly; the
only `-A` above is safe because AGENTS.md stays dirty-but-unstaged... use explicit
paths to be sure).

## Risks, tradeoffs, and open questions

1. **Member add/remove wire format is unobserved** (the client log has zero member
   ops — the flow died at the MKCOL 404). Mitigation: 501 + `tracing::warn!` in
   `member_entry` turns the next dogfood session into a capture; the storage layer
   (`add member` = one INSERT) is ready either way. **Do not guess the format now.**
2. **Member href shape**: files-tree hrefs are guaranteed to resolve with existing
   GET/preview handlers, but real Nextcloud may address members album-scoped. If the
   client misbehaves in checklist step 6, add alias routes — cheap, contained.
3. **Restore does not re-add members** (new file_id; membership died with the trashed
   row's cascade). This is a deliberate, documented decision pinned by Task 6's test
   and matches the "deleting the original deletes the member" rule; trash is a delete.
   If the user later wants members to survive trash, the fix is a
   `trashbin → membership` remap on restore (snapshot at trash time) — not in scope.
4. **`nc:last-photo` / `nc:dateRange` / `nc:location` / `nc:collaborators`** are
   PROPFINDed by the client but not emitted (DAV-legal: absent props are simply not
   in the response). Risk: album tiles may render without thumbnails. Decide after
   checklist step 5; `nc:last-photo` is a one-query addition if needed (YAGNI now).
5. **Album name uniqueness** is case-sensitive (SQLite BINARY collation): "Doggies"
   and "doggies" are two albums. Matches typical Nextcloud behaviour; noted so the
   implementer does not "fix" it.
6. **Re-index window**: between `remove_metadata` and `restore_memberships` a
   concurrent PROPFIND could see empty albums (same window already exists for
   shares). Acceptable; no locking added.
7. **`sharedalbums`/`places`** collections stay on the old empty-stub handler
   (`photos_collection`) — out of scope (YAGNI).
8. **Quota**: albums consume zero bytes by design (metadata only); no quota code needed.

---

# Round 2 — post-deploy dogfood fixes (2026-12-26)

> **Status:** PLANNED — ready for 2-subagent execution.
> **Baseline:** HEAD `bcbb390` (0.1.0-14), tree clean, **145/145 tests green**,
> cloud1 runs 0.1.0-14 with migration 8 applied.
> **Split:** Subagent **A** = album rendering (`src/webdav/albums.rs` +
> `tests/webdav.rs` album section). Subagent **B** = SEARCH page size + HEIC
> previews (`src/webdav/reports.rs`, `src/web/files/thumbs.rs`,
> `crates/jcloud-media/`, `Cargo.toml`, new `tests/media_backfill.rs`).
> **Disjoint code files** — run in parallel. Docs commits serialize A → B.

## Evidence base (all verified 2026-12-26 against the 17:15–17:28 on-device
## session — do NOT re-derive from the 28 MB log; the extraction recipe below
## is enough)

Client log: `~/Nextcloud/Client-log.txt` (28 MB, DEBUG, full bodies, UA
`Mozilla/5.0 (iOS) Nextcloud-iOS/35.3.1`). Server journal:
`~/tmp/jcloud-0.1.0-14.log`. Working extract:

```bash
awk '/2026-12-26 17:15:00/,0' ~/Nextcloud/Client-log.txt \
  > ~/.hermes/cache/scratch/cl-session.txt   # already exists
```

Request census for the window: 4142 PROPFIND, 3071 GET, 40 SEARCH, 4 REPORT,
4 MKCOL (all 201), 1 POST.

### F-2a — album XML prolog is malformed (root cause of "albums didn't show up")

`src/webdav/albums.rs:18` builds the prolog with a `\\\` line-continuation
typo: `"...?>\n\\\` + newline = literal backslash **plus** continuation, so a
stray `\` character lands between the `?>` prolog and `<d:multistatus>`. Live
proof (production PROPFIND on `/remote.php/dav/photos/jgtaylor/albums/`):
line 2 of the 207 body is `\<d:multistatus ...>`. Character data before the
root element is a well-formedness error → strict parsers reject the whole
document → the client's album list parses to empty, 8× re-PROPFIND, never
renders. An audit of every multistatus prolog construction in `src/`
(`grep -rn "multistatus" src/`) confirms **albums.rs:18 is the only site**
with the trailing-`\\\` bug; `reports.rs:536`, `handlers.rs:237`, and the
other builders are single-line or correctly continued.

### F-2b — album entries carry 1 of the 5 properties the client requests

The client's album-collection PROPFIND body asks for exactly:
`nc:last-photo`, `nc:nbItems`, `nc:location`, `nc:dateRange`,
`nc:collaborators`. Our responses return only `d:displayname`,
`d:resourcetype`, `nc:nbItems`.

Client-side semantics (verified in open-source clients, 2026-12-26):

- `nc:last-photo` is a **file_id string**, not a date: iOS
  `AlbumsManager.lastPhoto(of:)` guards `lastPhotoId` nil/empty/`"-1"` and
  fetches the cover via `cachedMetadata(fileId:)`; `-1`/absent = no cover.
  (nextcloud/ios `iOSClient/Albums/Data/AlbumsManager.swift` @ `ebd4476`.)
- Missing properties are answered with a **404 propstat** and parsed as null
  (nextcloud/photos-android STATUS.md: "Missing properties (404 propstat)
  are null"; "Nextcloud 33 responds to the album's nc:filters, nc:cover,
  nc:description, getlastmodified with 404").
- Album tiles render from title + `nc:nbItems` + `nc:dateRange` + cover
  (nextcloud/photos-desktop SPEC.md AL-1).

### F-2c — MKCOL stores the percent-encoded album name; hrefs double-encode

The client created `Test 4ish` via MKCOL; the prod DB row is literally
`Test%204ish` (`req.path()` returns the raw encoded path; the handler never
decodes), and the PROPFIND href then re-encodes it to `Test%25204ish`
(`percent_encode_segment` on an already-encoded name). Live proof:
`<d:href>/remote.php/dav/photos/jgtaylor/albums/Test%25204ish/</d:href>`.
`storage::percent_decode` (`src/webdav/storage.rs:62`) already exists for the
fix; once the stored name is decoded, the existing href builder emits the
correct single encoding.

### F-2d — member wire format still uncaptured (observation, not a bug)

`photos_album_members` is empty in prod: the user created four **empty**
albums, so no member op ever arrived and the `member_entry` 501 logger
(`src/webdav/albums.rs:393-411`) was never exercised. Round 3 dogfood (add
photos to a rendered album) captures the format; keep the logger.

### B-1 — SEARCH page size: the server overrides the client's larger nresults

Every one of the 40 SEARCH requests carries `X-NC-Paginate: true`,
`X-NC-Paginate-Count: 200`, `X-NC-Paginate-Offset: 0` — and **no
`X-NC-Paginate-Token` is ever sent back**. The client advances the timeline
with a **date cursor in the request body** (`d:lte` = oldest loaded date,
`d:gte` = `0001-01-01T00:00:00Z` or a date; observed cursor literals
2022-04-12, 2022-01-29, 2023-07-13, …), while asking for `nresults` 1000
(24×) or 300 (16×). `src/webdav/reports.rs:450-458` overrides nresults with
`paginate_count` (200) and `:517-525` truncates/tokenizes on 200 — so the
9,318-file library needs ~47 round trips instead of ~10, and the app's date
index (required for the date-jump feature) only completes after the full
walk. That is the "scrolled all the way down" tax. The date-cursor walk
itself is correct (RC-1, verified in prod); the page size is the lever.

### B-2 — HEIC previews 400 ("could not decode")

183 of the session's 400s are all `GET /index.php/core/preview`, and every
sampled failing file_id (209596, 209618, 209620, 209692, 209706, 209872,
209888, 210007) is a `.heic` — prod DB: **106 `image/heic` files** of 10,613
media. `file(1)`: "ISO Media, HEIF Image HEVC Main or Main Still Picture
Profile". Repro on cloud1:

```bash
curl -s -u "$(cat /tmp/jc_cred)" \
  'http://localhost:8080/index.php/core/preview?fileId=210007&x=1024&y=1024&mode=cover'
# → 400 {"error":"bad request","message":"bad request: could not decode: The image format could not be determined"}
```

`image` 0.25 (default-features=false) cannot decode HEIF/HEVC;
`src/web/files/thumbs.rs:198,324,329` surface the failure as 400. HEIC files
*are* indexed and *do* appear in the timeline (SEARCH matches `image/%`), so
this is purely a decode gap — but it also matters for Round 3: album covers
come from `nc:last-photo` → preview, so an HEIC cover would 400.

### Deferred (observed, not blocking — do not fix in Round 2)

- `POST /ocs/v2.php/apps/dav/api/v1/direct` → 404 (body
  `fileId=213689&format=json`; 213689 is an MP4 — an info/metadata fetch for
  the video panel). One occurrence; the app degraded gracefully. Revisit only
  if Round 3 shows visible breakage.
- `oc:totalMatched` in SEARCH responses (real Nextcloud sends it). The
  client's picture totals already render without it; add only if Round 3
  shows the client wants it.
- The date-jump UX itself is client-side (needs a fully loaded index);
  "automatically inform the client of files" (push) does not apply to a
  SEARCH-pulled photos index.
- ~~F-4's three `jpg~` files~~ (deleted 2026-12-27, CLIENT_REFERENCE
  RC-4); ~~member wire format (F-2d)~~ (round 5, `4c43e67`/`cb9aca4`/
  `a4db4ae`).

## Ground rules (both subagents)

1. **TDD**: each fix task starts with a failing test (run it, see it fail),
   then the minimal fix, then green. `cargo check` after every edit;
   `cargo test --workspace` before every commit.
2. **Commits**: one commit per task, explicit paths only (`git add
   src/... tests/...` — never `git add -A`, never stage `AGENTS.md` /
   `AGENTS.override.md`). Commit author is already configured
   (`Hermes Agent <hermes-agent@nousresearch.com>`); do not change it.
3. **Commit-hash convention**: every doc status claim cites the commit that
   delivered it (AGENTS.md "Commit-hash convention"). Docs tasks A6/B4 do
   this; they run **after** the code tasks and cite real hashes.
4. Baseline is 145 passing tests; report the final count.
5. Parallel `cargo` invocations contend on the `target/` lock — that is
   normal, just let them serialize.
6. Production access for **reading** is fine (`ssh cloud1.lan`, passwordless
   sudo); **no** prod restarts, no prod data writes from subagents (the
   deploy + the one-row SQL fix below are the parent's job).

## Subagent A — album rendering

**Owns:** `src/webdav/albums.rs`, the album tests in `tests/webdav.rs`
(`photos_albums_crud_and_membership` at ~line 3409 — the file is 4,333
lines; find the album section by that test name), and the docs tasks A6.
Do not touch `reports.rs`, `thumbs.rs`, or `Cargo.toml`.

### A1 — RED: extend the album tests to pin the Round 2 contract

In `tests/webdav.rs`, extend `photos_albums_crud_and_membership` (keep all
existing assertions — `<nc:nbItems>0</nc:nbItems>` etc. must keep passing)
and add:

1. **Prolog adjacency** — on any album response body:
   `assert!(body.contains("?>\n<d:multistatus"));`
   (fails today: the body contains `?>\n\<d:multistatus`).
2. **Named album with a space** — MKCOL
   `/remote.php/dav/photos/<user>/albums/Test%204ish` (raw encoded name,
   exactly what the iOS client sends) then PROPFIND the collection:
   - response contains `Test%204ish` in an href and **not** `Test%25204ish`;
   - DB-side effect: the stored album name is `Test 4ish` (query via the
     existing DAV surface — a PROPFIND of `Test%204ish` returning 207 is the
     observable proof; no direct DB access needed in tests).
3. **Client property set** — create album `Kitties`, add one member through
   whatever path the existing tests already use for members (if the current
   tests have no member-insert helper, insert the row through the DAV member
   endpoint only if it exists; otherwise seed via the same mechanism the F-2
   tests used — check `tests/webdav.rs` for an existing member test first),
   then PROPFIND the collection and assert the entry contains
   `<nc:last-photo>` with the member's file_id, a non-empty `<nc:dateRange>`,
   and `<nc:nbItems>1</nc:nbItems>`.
4. **Empty album** — PROPFIND shows `<nc:nbItems>0</nc:nbItems>` in a 200
   propstat **and** a 404 propstat listing `<nc:last-photo/>`,
   `<nc:location/>`, `<nc:dateRange/>`, `<nc:collaborators/>`.

Run `cargo test --test webdav` — expect the new assertions to fail.

### A2 — GREEN: fix the prolog

Replace `src/webdav/albums.rs:18-19` with a single-line constant:

```rust
const XML_PROLOG: &str = "<?xml version=\"1.0\" encoding=\"utf-8\" ?>\n<d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\" xmlns:nc=\"http://nextcloud.org/ns\">\n";
```

Re-run the prolog assertion; also `grep -rn '\\\\$' src/ --include='*.rs'`
must return nothing (the audit above already confirmed albums.rs:18 is the
only site — this is a cheap regression guard).

### A3 — GREEN: percent-decode the album name on MKCOL

In `album_name_from_path` (`src/webdav/albums.rs:278-292`), decode the raw
segment **before** the existing trim/validation checks:

```rust
let raw = /* existing: path segments nth(2) */;
let name = crate::webdav::storage::percent_decode(raw); // storage.rs:62
// then keep: trim, non-empty, <=255 bytes, no '/' or '\\', no control chars
// (validation now applies to the DECODED name — a %2F in the wire name is
//  correctly rejected by the existing '/' check)
```

No href changes needed: `percent_encode_segment(&album.name)` then encodes
`Test 4ish` → `Test%204ish` exactly once, and `find_album` matches on the
decoded name. The user/owner segment (`authed_albums_user`) is left as-is
(usernames with encoded specials are out of scope).

### A4 — GREEN: emit the five client-requested album properties

Add one DRY helper in `albums.rs` used by **both** `albums_collection`
(~:307-330) and `album_entry` (~:354-411); delete the per-site
`album_item_count` calls in those handlers and derive count + last-photo
from a single `list_members` call (same query count as today, one fewer):

```rust
// Pseudocode — adapt to the actual MemberRow shape:
let members = list_members(pool, user_id, album.id).await?;   // (file_id, mtime) rows
let count = members.len();
let last = members.iter().max_by_key(|m| (m.mtime, m.file_id)); // newest member
```

Response shape per album entry (both handlers):

- 200 propstat: `d:displayname`, `d:resourcetype><d:collection/>`,
  `nc:nbItems` = count, and when `count > 0`:
  - `nc:last-photo` = `last.file_id` (decimal string; this is a file_id,
    **not** a date — see evidence F-2b);
  -  `nc:dateRange` = JSON `{"start":<epoch>,"end":<epoch>}` over member mtimes
    (epoch ints; earliest start, latest end). **Resolved 2026-12-26 against
    the real Nextcloud source** (subagent A): `photos/lib/Sabre/
    PropFindPlugin.php` does `json_encode($node->getDateRange())` and
    `AlbumRootBase::getDateRange()` returns `['start'=>earliest,'end'=>latest]`
    over member mtimes — emit the JSON string, NOT RFC 3339. Note this in the
    A4 commit message.
- 404 propstat (grouped, one element): every one of `<nc:last-photo/>`,
  `<nc:location/>`, `<nc:dateRange/>`, `<nc:collaborators/>` that has no
  value — i.e. for empty albums all four; for non-empty albums `nc:location`
  and `nc:collaborators` always (we have no geocoding and albums are private
  — YAGNI, no data sources today).

```xml
<d:propstat>
  <d:prop><nc:last-photo/><nc:location/><nc:dateRange/><nc:collaborators/></d:prop>
  <d:status>HTTP/1.1 404 Not Found</d:status>
</d:propstat>
```

Do **not** implement property-list filtering (always return the full set —
clients ignore extras; YAGNI). Keep the `member_entry` 501 logger exactly as
is (F-2d). Update the stale module doc note claiming the album flow "died at
MKCOL 404" (MKCOL returns 201 in production since 0.1.0-14).

### A5 — verification

`cargo test --workspace` fully green (baseline 145 + A1's new tests).
`cargo check` clean. Commit each task separately (A2, A3, A4 — A1's tests
land with the first green commit or as their own red-then-green pair; either
is fine, just keep commits logical).

### A6 — docs (after A5)

- `docs/reference/CLIENT_REFERENCE.md`: RC-3 addendum — the rendering root
  cause (prolog backslash; missing client properties; encoded-name storage),
  the fix commit hash(es), and "Last verified" bump. Keep stable item IDs.
- `docs/STATUS.md` + `docs/history/PROJECT_STATUS.md`: update the F-2 line —
  deployed 0.1.0-14 but rendering broken; fixed at `<hash>`; cite hashes per
  the commit-hash convention.
- B4 (subagent B's docs task) runs **after** A6 and rebases on it — both
  touch CLIENT_REFERENCE.md/STATUS.md.

## Subagent B — SEARCH page size + HEIC previews

**Owns:** `src/webdav/reports.rs`, `src/web/files/thumbs.rs`,
`crates/jcloud-media/` (Cargo.toml + src), root `Cargo.toml`, new
`tests/media_backfill.rs`, and docs task B4. Do not touch `albums.rs` or
`tests/webdav.rs`.

### B1 — RED: new integration test file `tests/media_backfill.rs`

Copy the raw-TCP client + app-build harness pattern from `tests/webdav.rs`
(the `http` helper at its head and one existing test's server build) into
the new file — the harness is intentionally self-contained per file. Seed
~250 tiny distinct `.jpg` files (1×1 px is fine; write real JPEG bytes so
media classification matches — reuse whatever fixture the existing tests use
for jpg files) under the test user's `Photos/` scope, reindex if the harness
requires it (check how `tests/webdav.rs` seeds files), then assert against
`SEARCH /remote.php/dav/files/<user>` with the client's exact header set:

| request | expected (after fix) | current behavior |
|---|---|---|
| `X-NC-Paginate: true`, `X-NC-Paginate-Count: 200`, `X-NC-Paginate-Offset: 0`, body `nresults=1000` | 250 multistatus responses, **no** `X-NC-Paginate-Token` (250 ≤ 1000) | 200 + token 200 |
| same headers, body `nresults=300` | 250 responses, no token | 200 + token 200 |
| same headers, **no** `nresults` in body | 200 responses + `X-NC-Paginate-Token` = 200 (regression guard) | same ✓ |

Also keep one RC-1 date-cursor assertion in the new file (a `d:lte` filter
returns only ≤ the cursor) so the cursor path stays covered next to the
pagination path. Run — expect the first two rows to fail.

### B2 — GREEN: effective page size = max(paginate_count, nresults)

`src/webdav/reports.rs` has **two** coupled sites — fix both:

1. `:450-458` (limit selection): when `paginate && paginate_count > 0`,
   `count = paginate_count.max(parsed.limit.unwrap_or(paginate_count))`,
   fetch `count + 1` at `paginate_offset` (the +1 next-page probe stays).
2. `:517-525` (truncate + token): truncate to the **same effective count**
   and set `next_offset = paginate_offset + effective_count`.

`parsed.limit` is the parsed `d:nresults` (Option). When no paginate headers
are present, behavior is unchanged (`parsed.limit`/`DEFAULT_LIMIT` = 500,
`reports.rs:17`). The paginate-token protocol is unchanged for clients that
do send tokens — only the page size grows. Note in the commit message: the
iOS client never sends the token back (offset always 0) and advances via the
body date cursor, so larger pages are strictly fewer round trips for it
(9,318-file library: ~47 → ~10).

**Resolution (2026-12-26, subagent B blocker analysis, verified by parent):**
(1) `MAX_LIMIT` (reports.rs:19, applied at the :88 clamp) must be raised
500 → 2000 — otherwise the client's nresults=1000 clamps to 500 and the
count+1 next-page probe is silently lost; this also lifts the cap for
non-paginate nresults>500 requests (note in the commit). (2) The existing
test `search_paginate_headers_page_through` (tests/webdav.rs:4290, body
`nresults=10` + `X-NC-Paginate-Count: 2`) must drop its `<d:limit>` element
— under max() semantics count becomes 10 and the token=2 assertion fails;
the count=2 page-through intent is preserved (3 rows → page 1: 2 rows +
token 2, page 2: 1 row).

### B3 — HEIC previews via `rage` in `jcloud-media`

Format knowledge belongs in `crates/jcloud-media` (AGENTS.md workspace
rule). Steps:

1. `cargo add heic-rs` at the workspace level (root `Cargo.toml`
   `[workspace.dependencies]`) and add `heic-rs = { workspace = true }` to
   `crates/jcloud-media/Cargo.toml`. `image` is already a shared workspace
   dependency consumed by jcloud-media. **Correction 2026-12-26 (subagent B
   research): the crates.io `rage` crate is the age encryptor, not a HEIF
   decoder. `heic-rs` 0.1.5 is the pure-Rust candidate: `decode(bytes,
   &DecodeOptions) -> Result<Image { data, width, height, layout }>`;
   verify the exact API against the crate before committing.**
2. New public item in `crates/jcloud-media/src/lib.rs` (extends the crate's
   public surface from five items to six — update the module doc's list):

```rust
/// Decode image bytes to a DynamicImage, covering the `image` crate's
/// formats plus HEIF/HEIC (via `heic-rs`). None when undecodable.
pub fn decode_image(data: &[u8]) -> Option<image::DynamicImage> {
    // 1. try image::ImageReader::with_guessed_format / load_from_memory
    // 2. on miss (or mime sniff says heic/heif), try heic_rs::decode(...)
    //    per the crate's current API; convert the decoded RGBA buffer with
    //    DynamicImage::ImageRgba8(ImageBuffer::from_raw(w, h, rgba)).
}
```

3. `src/web/files/thumbs.rs`: replace the `image`-crate decode at the three
   error sites (:198, :324, :329) with `jcloud_media::decode_image(...)`;
   on `None`, return **404** (`AppError::NotFound`) instead of 400
   `BadRequest` — "no preview available" is the correct DAV semantic, and
   the client renders a placeholder tile for 404 while 400 surfaces as a
   failed request. Check whether any existing thumbs test asserts 400 and
   update it to 404 in the same commit.
4. **Fixture**: grab a real HEIC from production (read-only):

```bash
# locate it first:
ssh cloud1.lan 'sudo python3 -c "import sqlite3; c=sqlite3.connect(\"file:/var/lib/my-jcloud/db/jcloud.db?mode=ro\", uri=True); print([r[0] for r in c.execute(\"SELECT rel_path FROM files_metadata WHERE file_id=209692\")])"'
ssh cloud1.lan 'sudo cat "/var/lib/my-jcloud/users/jgtaylor/files/<rel_path>"' \
  > tests/fixtures/heic_sample.heic    # ~42 KB; create tests/fixtures/
```

5. Tests in `tests/media_backfill.rs` (or a second new file if cleaner):
   PUT/index the fixture, request its preview → **200** `image/jpeg`
   (currently 400); request a preview of a garbage-bytes file → **404**.
6. **Decision gate**: if `rage` fails to build or cannot decode the fixture,
   fall back to `libheif-rs` (+ `libheif-dev` in the Containerfile build
   stage, `libheif1` in `debian/control` Depends — note the single-binary
   trade-off in the commit message). Do not spend more than one attempt on
   `rage` before switching.

### B4 — docs (after A6 lands; `git pull --rebase` first)

- `docs/reference/CLIENT_REFERENCE.md`: new finding entry — HEIC previews
  (106 files, 183× 400 in the 17:15–17:28 window) → fixed at `<hash>`;
  pagination override note (nresults vs X-NC-Paginate-Count) → fixed at
  `<hash>`; bump "Last verified".
- `docs/STATUS.md` + `docs/history/PROJECT_STATUS.md`: same claims with
  hashes; if A6 already landed, reference its hashes where relevant.

## Verification & handoff (parent, after both subagents)

1. `cargo test --workspace` green; final test count > 145 (report it).
2. Package **0.1.0-15** (debian-packaging skill), deploy to cloud1
   (**ask before restarting the service**), apply the one-row prod data fix:
   `UPDATE photos_albums SET name='Test 4ish' WHERE name='Test%204ish';`
   (or have the user delete the `Test 4ish` album in the client instead).
3. **Dogfood round 3 checklist** (user, on device):
   - [ ] existing albums render as tiles (names visible; `Test 4ish` too);
   - [ ] add photos to an album → capture the member-add wire format from
     the server log (`member_entry` 501 logger) — F-2d closes;
   - [ ] HEIC photos show thumbnails (no gray tiles);
   - [ ] date jump works after a shorter scroll (~10 page loads, not ~47);
   - [ ] album covers appear when the newest member is a non-HEIC photo
     (HEIC cover = decoded via rage after B3).

## Risks & open questions

- ~~**`nc:dateRange` format is a guess**~~ **RESOLVED 2026-12-26**: JSON
  `{"start":<epoch>,"end":<epoch>}` (epoch ints over member mtimes) per the
  real Nextcloud source (`PropFindPlugin.php` / `AlbumRootBase::
  getDateRange()`). Verify rendering in round 3.
- **`heic-rs` maturity/API drift**: gated by the fixture test; documented
  `libheif-rs` fallback — note libheif-dev is NOT installed on the dev host
  (`sudo apt install libheif-dev` first; Containerfile build stage needs
  libheif-dev, debian/control needs libheif1). Multi-image HEIC (burst)
  decodes primary image only — acceptable.
- **Page-size max()**: token arithmetic must stay consistent (B2 fixes both
  sites); clients that *do* use tokens are unaffected in protocol, only in
  page size.
- **B3 dimensions guard** (subagent B design note, resolved): the header-only
  400M-px probe + "image too large" 400 at thumbs.rs:326-335 stays for
  image-crate formats; HEIC allocation is bounded via heic-rs
  `DecodeOptions.max_pixels` — decode failure (incl. oversized) → None → 404
  placeholder. Oversized HEIC becoming 404 instead of 400 is acceptable.
- **400 → 404 preview change**: client shows placeholder instead of a failed
  request — improvement, but it is a behavior change; called out in the
  changelog for 0.1.0-15.
- **Album-scope hrefs** (F-2 open checklist item #4, still open): whether
  the client ever needs `/remote.php/dav/photos/<user>/albums/<name>/<file>`
  hrefs for members. Round 3 will show; do not pre-build.
- Parallel cargo target-lock contention: benign serialization.