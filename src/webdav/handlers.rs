//! WebDAV handlers: PROPFIND/GET/PUT/DELETE/MOVE/COPY over the DAV tree,
//! plus the chunked-upload flow.
use std::{
    fs::FileTimes,
    path::{Path, PathBuf},
    time::SystemTime,
};

use actix_web::{HttpRequest, HttpResponse, ResponseError, http::header::HeaderMap, web};
use futures_util::StreamExt;

use crate::{
    api::ocs,
    auth::{
        direct_token,
        extractor::authenticate_dav,
        users::{self, UserRow},
    },
    config::AppConfig,
    error::AppError,
    webdav::{
        UNINDEXED_SENTINEL_FILE_ID, dav_oc_id, locking, reports, storage, storage::fs_error,
        versions,
    },
};

/// The path arguments of a DAV dispatch, grouped so the adjacent
/// `username: Option<&str>` / `rel_path_raw: &str` pair can never swap
/// silently (N3, readability report §1.4).
pub(crate) struct DavTarget<'a> {
    /// `None` for the path-less DAV roots: the user comes from the
    /// credentials instead of a `{username}` path segment.
    pub(crate) username: Option<&'a str>,
    /// Raw (still percent-encoded) path relative to the selected tree.
    pub(crate) rel_path_raw: &'a str,
    pub(crate) tree: DavTree,
}

/// Which user tree a WebDAV path resolves against.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DavTree {
    /// `<data>/users/<user>/files` — the synced file tree.
    Files,
    /// `<data>/users/<user>/uploads` — chunked-upload staging, a sibling of
    /// the files tree (matches Nextcloud's UploadHome). Staging entries are
    /// never indexed into `files_metadata` and never listed by file-tree
    /// PROPFIND.
    Staging,
}

/// `GET/PUT/... /remote.php/dav/files/{username}`
pub async fn files_root(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    username: web::Path<String>,
) -> HttpResponse {
    dispatch(
        req,
        payload,
        pool,
        config,
        username.into_inner(),
        String::new(),
        DavTree::Files,
    )
    .await
}

/// `/remote.php/dav/files/{username}/{path:.*}`
pub async fn files_path(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    path: web::Path<(String, String)>,
) -> HttpResponse {
    let (username, rel) = path.into_inner();
    dispatch(req, payload, pool, config, username, rel, DavTree::Files).await
}

/// `/` — the web UI's front door and the DAV root alias.
///
/// GET keeps redirecting to `/files` as before. DAV methods resolve to the
/// authenticated user's files root: KIO mounts `webdav://host/` by
/// PROPFINDing exactly this path, and a stock Nextcloud answers its DAV
/// root here. Anonymous → 401 + Basic challenge, so the client's credential
/// prompt fires — the same handshake the per-user paths use.
pub async fn site_root(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    if req.method() == actix_web::http::Method::GET {
        let mut response = HttpResponse::TemporaryRedirect();
        response.insert_header(("Location", "/files"));
        return response.finish();
    }
    dispatch_authed(req, payload, pool, config, String::new(), DavTree::Files).await
}

/// `/remote.php/dav`, `/remote.php/dav/`, `/remote.php/dav/files`,
/// `/remote.php/dav/files/` — the DAV-root discovery anchors clients probe
/// (a stock Nextcloud answers them). Same handshake as [`site_root`]'s DAV
/// branch: anonymous → 401 + challenge, authenticated → the user's files
/// root as a collection.
pub async fn dav_root(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    dispatch_authed(req, payload, pool, config, String::new(), DavTree::Files).await
}

/// Catch-all for storage methods on paths outside the web UI and the
/// registered API routes. KIO mounts `webdav://host/` and issues child
/// operations against that base directly (`PUT /<name>`), so arbitrary
/// storage paths must resolve into the authenticated user's files tree — the
/// way a stock Nextcloud's front controller folds them into the DAV root.
/// GET joins the set so downloads work from constructed URLs, not only from
/// the PROPFIND hrefs. On this surface anonymous requests get the same 401 +
/// challenge as everywhere else on the DAV tree; an authenticated request
/// for a path that matches no file gets its 404. Other non-storage methods
/// (POST/…) keep the plain empty 404 the default router gives, so the web
/// UI's unknown-URL behavior is unchanged.
///
/// Registered last, so every literal and parameterized route wins first.
pub async fn path_fallback(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    // API prefixes are never storage paths: `ocs/` gets the OCS 404
    // envelope and `index.php/` / `apps/` / `core/` a plain 404, instead of
    // a misleading files-tree dispatch + 404 (CS5). Registered routes win
    // first, so only unknown URLs under these prefixes reach this guard.
    // `req.path()` is raw (actix only decodes the `web::Path` extractor),
    // so this is the one dispatch entry that must decode itself.
    let rel = storage::percent_decode(req.path())
        .trim_start_matches('/')
        .to_string();
    match rel.split('/').next().unwrap_or_default() {
        "ocs" => return ocs::ocs_not_found_response(&req),
        "index.php" | "apps" | "core" => return HttpResponse::NotFound().finish(),
        _ => {}
    }
    // Match on the string form: `http` 1.x's `Method` enum only carries the
    // standard methods, so DAV extensions (PROPFIND, MKCOL, …) are only
    // reachable via `as_str()` — the same trick `dispatch_dav()` uses. GET joins the
    // set so downloads work from constructed URLs, not just from the
    // PROPFIND hrefs; an unknown GET that matches no file keeps its 404.
    let is_dav = matches!(
        req.method().as_str(),
        "PROPFIND"
            | "PUT"
            | "DELETE"
            | "MKCOL"
            | "MOVE"
            | "COPY"
            | "LOCK"
            | "UNLOCK"
            | "OPTIONS"
            | "HEAD"
            | "GET"
            | "PROPPATCH"
    );
    if !is_dav {
        return HttpResponse::NotFound().finish();
    }
    dispatch_authed(req, payload, pool, config, rel, DavTree::Files).await
}

/// `/remote.php/dav/uploads/{username}` (staging root)
pub async fn uploads_root(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    username: web::Path<String>,
) -> HttpResponse {
    dispatch(
        req,
        payload,
        pool,
        config,
        username.into_inner(),
        String::new(),
        DavTree::Staging,
    )
    .await
}

/// `/remote.php/dav/uploads/{username}/{upload_id}` (staging dir itself)
pub async fn uploads_id(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    path: web::Path<(String, String)>,
) -> HttpResponse {
    let (username, upload_id) = path.into_inner();
    dispatch(
        req,
        payload,
        pool,
        config,
        username,
        upload_id,
        DavTree::Staging,
    )
    .await
}

/// `/remote.php/dav/photos/{username}` and
/// `/remote.php/dav/photos/{username}/{collection}` — the Photos DAV
/// tree for NON-album collections (`sharedalbums`, `places`).
///
/// Album storage lives in `webdav::albums` (DB-backed, migration 0008)
/// and is routed separately under `.../albums/`; these collections have
/// no storage of their own, so PROPFIND answers an empty multistatus
/// listing only the collection itself, and the iOS app degrades to
/// "no albums" instead of failing on a 404.
pub async fn photos_collection(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    let result: Result<HttpResponse, AppError> = async {
        // /remote.php/dav/photos/<user>[/<collection>]
        let username = req
            .path()
            .strip_prefix("/remote.php/dav/photos/")
            .and_then(|rest| rest.split('/').next())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::NotFound("no such photos collection".to_string()))?;
        let user = authenticate_dav(&req, pool.get_ref(), &config).await?;
        if user.username != username {
            return Err(AppError::Forbidden(format!(
                "path belongs to '{username}' but authenticated as '{}'",
                user.username
            )));
        }
        if req.method().as_str() != "PROPFIND" {
            return Err(AppError::MethodNotAllowed(format!(
                "{} not supported on the photos tree",
                req.method()
            )));
        }
        let base = req
            .path()
            .trim_end_matches('/')
            .to_string();
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\" ?>\n\
             <d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\" xmlns:nc=\"http://nextcloud.org/ns\">\n\
             <d:response><d:href>{base}/</d:href><d:propstat><d:prop>\
             <d:resourcetype><d:collection/></d:resourcetype>\
             </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>\n\
             </d:multistatus>",
            base = xml_escape(&base),
        );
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

/// Any deeper path under a non-album Photos collection
/// (`.../sharedalbums/<name>/...`): unknown, so 404. Album paths are
/// routed to `webdav::albums` before this handler.
pub async fn photos_not_found() -> HttpResponse {
    AppError::NotFound("no such album".to_string()).error_response()
}

/// Resumable-upload endpoint under
/// `/remote.php/dav/uploads/<user>/<upload-id>/…` — dispatches like a
/// normal DAV request against the staging tree rooted at `<upload-id>`.
pub async fn uploads_path(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    path: web::Path<(String, String, String)>,
) -> HttpResponse {
    let (username, upload_id, rest) = path.into_inner();
    let rel = format!("{upload_id}/{}", rest.trim_matches('/'));
    dispatch(req, payload, pool, config, username, rel, DavTree::Staging).await
}

/// Shared entry point: authenticate, authorize path ownership, and route
/// by HTTP method. `rel_path` is relative to the tree selected by `tree`;
/// `username` must match the authenticated user (the path carries it).
pub async fn dispatch(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    username: String,
    rel_path_raw: String,
    tree: DavTree,
) -> HttpResponse {
    let result = dispatch_dav(
        req,
        payload,
        pool.get_ref(),
        &config,
        DavTarget {
            username: Some(username.as_str()),
            rel_path_raw: &rel_path_raw,
            tree,
        },
    )
    .await;
    match result {
        Ok(response) => response,
        Err(err) => err.error_response(),
    }
}

/// Like [`dispatch`], but the user comes from the credentials instead of a
/// `{username}` path segment — for the path-less DAV roots (`/` and the
/// `/remote.php/dav[/files]` aliases), which have no user segment.
pub async fn dispatch_authed(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    rel_path_raw: String,
    tree: DavTree,
) -> HttpResponse {
    let result = dispatch_dav(
        req,
        payload,
        pool.get_ref(),
        &config,
        DavTarget {
            username: None,
            rel_path_raw: &rel_path_raw,
            tree,
        },
    )
    .await;
    match result {
        Ok(response) => response,
        Err(err) => err.error_response(),
    }
}

async fn dispatch_dav(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    target: DavTarget<'_>,
) -> Result<HttpResponse, AppError> {
    let DavTarget {
        username,
        rel_path_raw,
        tree,
    } = target;
    let headers = req.headers().clone();
    // The iOS video player (VLC) fetches the `direct` endpoint's URL with
    // no Authorization header (V5 on-device 2026-12-27: five 401s per
    // clip). Fall back to the signed `nc-token` that endpoint issues for
    // one exact file; header/Basic auth keeps priority when present.
    let (user, token_file_id) = match authenticate_dav(&req, pool, config).await {
        Ok(user) => (user, None),
        Err(auth_err) => {
            let now = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
                .unwrap_or(0);
            let token = req
                .uri()
                .query()
                .into_iter()
                .flat_map(|q| q.split('&'))
                .filter_map(|pair| pair.split_once('='))
                .find(|(name, _)| *name == "nc-token")
                .map(|(_, value)| value);
            let (user_id, file_id) = match token
                .and_then(|t| direct_token::verify(config.auth.session_secret.trim(), t, now))
            {
                Some(pair) => pair,
                None => return Err(auth_err),
            };
            let user = match users::get_user_by_id(pool, &user_id).await? {
                Some(user) => user,
                None => return Err(auth_err),
            };
            (user, Some(file_id))
        }
    };
    if let Some(want) = username
        && user.username != want
    {
        return Err(AppError::Forbidden(format!(
            "path belongs to '{want}' but authenticated as '{}'",
            user.username
        )));
    }
    let username = username.unwrap_or(&user.username);

    // `rel_path_raw` arrives already percent-decoded: every route-matched
    // caller extracts it through actix's `web::Path`, which fully decodes
    // dynamic segments. Decoding again here double-decoded names carrying a
    // literal `%` (`e%2512.dat` → `e\x12.dat` instead of `e%12.dat`); the
    // one raw caller (`path_fallback`, which reads `req.path()` directly)
    // decodes explicitly before dispatching.
    let rel = rel_path_raw.trim_matches('/').to_string();
    // A tokenized `direct` URL is bound to the exact file it was issued
    // for: replaying it on another path must not serve that other file.
    if let Some(want_file_id) = token_file_id {
        let got: Option<(i64,)> =
            sqlx::query_as("SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?")
                .bind(&user.id)
                .bind(&rel)
                .fetch_optional(pool)
                .await?;
        if got.map(|(file_id,)| file_id) != Some(want_file_id) {
            return Err(AppError::Forbidden(
                "nc-token does not match the requested file".to_string(),
            ));
        }
    }
    let root = match tree {
        DavTree::Files => storage::user_root(config, username),
        DavTree::Staging => storage::user_uploads_root(config, username),
    };
    if !root.exists() {
        tokio::fs::create_dir_all(&root).await?;
    }
    let abs = storage::resolve_within(&root, &rel).await?;

    let method = req.method().as_str();
    tracing::debug!(
        method,
        user = %user.username,
        tree = match tree { DavTree::Files => "files", DavTree::Staging => "staging" },
        rel = %rel,
        abs = %abs.display(),
        "webdav dispatch"
    );
    match method {
        "PROPFIND" => {
            let depth = headers
                .get("Depth")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("infinity")
                .to_string();
            propfind(
                pool,
                &user,
                username,
                &root,
                &abs,
                &depth,
                tree,
                &config.server.instance_id,
            )
            .await
        }
        "GET" => {
            let index = if tree == DavTree::Files {
                storage::index_etag(pool, &user.id, &rel).await
            } else {
                None
            };
            serve(&headers, &abs, ServeMode::Get, index.as_ref()).await
        }
        "HEAD" => {
            let index = if tree == DavTree::Files {
                storage::index_etag(pool, &user.id, &rel).await
            } else {
                None
            };
            serve(&headers, &abs, ServeMode::Head, index.as_ref()).await
        }
        "PUT" => put(payload, &headers, pool, config, &user, &root, &abs, tree).await,
        "LOCK" => {
            locking::handle_lock(
                &headers,
                pool,
                config,
                &user,
                &root,
                &abs,
                tree == DavTree::Files,
            )
            .await
        }
        "UNLOCK" => {
            locking::handle_unlock(
                &headers,
                pool,
                config,
                &user,
                &root,
                &abs,
                tree == DavTree::Files,
            )
            .await
        }
        "MKCOL" => mkcol(pool, &user, &root, &abs, tree).await,
        "DELETE" => delete(pool, config, &user, tree, &root, &abs, &rel).await,
        "MOVE" => move_resource(req, pool, config, &user, &abs, &rel, tree).await,
        "COPY" => copy_resource(req, pool, config, &user, &abs, &rel).await,
        "OPTIONS" => Ok(options()),
        "SEARCH" | "REPORT" => {
            let body = read_body(
                payload,
                config
                    .server
                    .max_dav_body_size_mb
                    .saturating_mul(1024 * 1024),
            )
            .await?;
            crate::webdav::reports::handle(
                pool,
                &user,
                username,
                req.headers(),
                &body,
                &config.server.instance_id,
            )
            .await
        }
        "PROPPATCH" => {
            let body = read_body(
                payload,
                config
                    .server
                    .max_dav_body_size_mb
                    .saturating_mul(1024 * 1024),
            )
            .await?;
            crate::webdav::proppatch::handle(pool, &user, username, &rel, &body).await
        }
        _ => Err(AppError::NotFound(format!(
            "method {method} not supported on this server"
        ))),
    }
}

/// Consume a request payload into a byte buffer (SEARCH/REPORT bodies),
/// up to the configured DAV cap (P-11). The DAV query bodies are property
/// lists measured in KiB; the cap bounds a hostile or buggy client that
/// streams gigabytes into memory — uploads stream to disk elsewhere and
/// never get here.
async fn read_body(
    mut payload: actix_web::web::Payload,
    max_bytes: u64,
) -> Result<Vec<u8>, AppError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = payload.next().await {
        bytes.extend_from_slice(&chunk.map_err(|e| AppError::Internal(e.to_string()))?);
        if bytes.len() as u64 > max_bytes {
            return Err(AppError::RequestEntityTooLarge(format!(
                "DAV request body exceeds the {max_bytes} byte limit"
            )));
        }
    }
    Ok(bytes)
}

fn options() -> HttpResponse {
    HttpResponse::Ok()
        .insert_header(("DAV", "1, 2"))
        .insert_header((
            "Allow",
            "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, MOVE, COPY, PROPFIND, SEARCH, REPORT, PROPPATCH, LOCK, UNLOCK",
        ))
        .insert_header(("Accept-Ranges", "bytes"))
        .finish()
}

/// Whether `serve` sends a response body (N2, readability report §1.3):
/// `Head` stops after the headers — no body, no range handling — while
/// `Get` streams the body (single range or whole file). A two-variant enum
/// replaces the `head_only: bool` flag so call sites say what they mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ServeMode {
    Get,
    Head,
}

/// Upper bound on the levels `Depth: infinity` recurses (C-7). Beyond
/// this the response is truncated and a warning is logged — the bound
/// keeps a pathological deep tree (or a symlink cycle, until the
/// dedicated loop guard lands) from growing the response without limit.
const PROPFIND_INFINITY_MAX_DEPTH: u32 = 64;

pub(crate) async fn serve(
    headers: &HeaderMap,
    abs: &Path,
    mode: ServeMode,
    index: Option<&(String, i64, i64)>,
) -> Result<HttpResponse, AppError> {
    let meta = tokio::fs::metadata(abs)
        .await
        .map_err(|e| fs_error(e, abs))?;
    if meta.is_dir() {
        // HEAD on a collection answers 200 with no body — the Nextcloud
        // desktop client's connection check HEADs the user root and reads
        // 404 as "root missing", then fails on the follow-up MKCOL. Real
        // Nextcloud returns 200 here; GET on a collection stays 404.
        match mode {
            ServeMode::Head => {
                let mut response = HttpResponse::Ok();
                response
                    .insert_header(("Content-Length", 0))
                    .insert_header(("Accept-Ranges", "bytes"));
                return Ok(response.finish());
            }
            ServeMode::Get => {}
        }
        return Err(AppError::NotFound(format!(
            "{} is a directory (use PROPFIND)",
            abs.display()
        )));
    }

    // P-8: serve the indexed etag when the row is fresh — its (size, mtime)
    // still match the stat above, so it is byte-identical to the recomputed
    // one. Unindexed/stale paths fall back to `etag_of`.
    let etag = match index {
        Some((etag, size, mtime))
            if *size == meta.len() as i64
                && *mtime
                    == meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0) =>
        {
            etag.clone()
        }
        _ => storage::etag_of(abs).await?,
    };

    // Conditional GET/HEAD: an `If-None-Match` that matches the current ETag
    // answers 304 Not Modified with no body.
    if let Some(inm) = headers.get("If-None-Match").and_then(|v| v.to_str().ok())
        && etag_list_matches(inm, &etag)
    {
        let mut response = HttpResponse::NotModified();
        response.insert_header(("ETag", etag));
        return Ok(response.finish());
    }

    let content_type = storage::mime_for(abs);
    let last_modified = storage::http_date(&meta);
    let total = meta.len();
    let mut response = HttpResponse::Ok();
    response
        .content_type(content_type.clone())
        .insert_header(("ETag", etag))
        .insert_header(("Last-Modified", last_modified))
        .insert_header(("Accept-Ranges", "bytes"))
        .insert_header(("Content-Length", total));
    if storage::inline_xss_risk(&content_type) {
        // Direct GET of an uploaded HTML/SVG executes it in the app origin;
        // a script-less CSP neutralises the stored XSS (SEC-ARCH review #7).
        response.insert_header(("Content-Security-Policy", storage::INLINE_XSS_CSP));
    }
    if matches!(mode, ServeMode::Head) {
        return Ok(response.finish());
    }

    // Byte-range support (D7): interrupted downloads can resume instead of
    // restarting from scratch (rclone and similar tools rely on this).
    // Only single ranges are served; unsatisfiable ranges answer 416.
    if let Some(range_value) = headers.get("Range").and_then(|v| v.to_str().ok())
        && let Some(plan) = storage::parse_range(range_value, total)
    {
        match plan {
            storage::RangePlan::Unsatisfiable => {
                let mut resp = response;
                resp.insert_header(("Content-Range", format!("bytes */{total}")));
                resp.insert_header(("Content-Length", 0));
                return Ok(resp
                    .status(actix_web::http::StatusCode::RANGE_NOT_SATISFIABLE)
                    .finish());
            }
            storage::RangePlan::Single { start, end } => {
                let len = end - start + 1;
                let mut resp = response;
                resp.insert_header(("Content-Range", format!("bytes {start}-{end}/{total}")));
                resp.insert_header(("Content-Length", len));
                let mut file = tokio::fs::File::open(abs).await?;
                use tokio::io::{AsyncReadExt, AsyncSeekExt};
                file.seek(std::io::SeekFrom::Start(start)).await?;
                return Ok(resp
                    .status(actix_web::http::StatusCode::PARTIAL_CONTENT)
                    .streaming(tokio_util::io::ReaderStream::with_capacity(
                        file.take(len),
                        256 * 1024,
                    )));
            }
        }
    }

    // Stream the file from disk; ReaderStream yields `Result<Bytes, io::Error>`.
    let file = tokio::fs::File::open(abs).await?;
    Ok(
        response.streaming(tokio_util::io::ReaderStream::with_capacity(
            file,
            256 * 1024,
        )),
    )
}

/// Escape a string for inclusion in DAV/OCS XML. Single pass with one
/// reserved-capacity buffer (O-2): the historical implementation chained
/// four `str::replace` calls, each allocating an intermediate String. The
/// escape set (`& < > "`) is unchanged from every prior copy — it matches
/// Nextcloud's DAV XML escaping, which leaves apostrophes alone.
pub(crate) fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

/// Compare a client-supplied entity-tag list against the current ETag,
/// handling `*`, comma-separated lists, `W/` weak prefixes, and quotes.
/// Our ETags are weak by construction, so the weak prefix is ignored.
pub(crate) fn etag_list_matches(requested: &str, current: &str) -> bool {
    let current = current.trim_matches('"');
    requested.split(',').any(|token| {
        let token = token.trim();
        token == "*" || {
            token
                .trim_start_matches("W/")
                .trim_matches('"')
                .trim()
                .eq_ignore_ascii_case(current)
        }
    })
}

/// Evaluate an `If-Match` / `If` precondition against the current ETag.
///
/// Returns `Ok(true)` when the precondition passes (or no supported
/// condition is present), `Ok(false)` when it definitively fails (412),
/// and `Err` for a malformed value. The `If` header is parsed in its
/// stateless entity-tag-list form only (`(etag, etag)`); state-carrying
/// forms (`[ID, tag]`) are ignored — the desktop client uses plain
/// `If-Match` on non-NEW PUTs, and full state tracking is out of scope.
pub(crate) fn check_precondition(
    headers: &HeaderMap,
    current_etag: &str,
) -> Result<bool, AppError> {
    // An `If` header takes precedence over `If-Match` (RFC 9110 §9.4).
    if let Some(if_header) = headers.get("If").and_then(|v| v.to_str().ok()) {
        let trimmed = if_header.trim();
        // State-carrying condition lists start with '['; ignore those.
        if trimmed.starts_with('[') {
            return Ok(true);
        }
        let inner = trimmed
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .ok_or_else(|| AppError::BadRequest(format!("malformed If header: {if_header}")))?;
        return Ok(etag_list_matches(inner, current_etag));
    }
    if let Some(if_match) = headers.get("If-Match").and_then(|v| v.to_str().ok()) {
        return Ok(etag_list_matches(if_match, current_etag));
    }
    Ok(true)
}

/// Current ETag of an existing entry: the indexed `files_metadata` row when
/// present, otherwise a fresh on-disk hash (never-indexed entries). Returns
/// `None` when the entry does not exist.
pub(crate) async fn current_etag(
    pool: &sqlx::SqlitePool,
    user: &UserRow,
    root: &Path,
    abs: &Path,
) -> Result<Option<String>, AppError> {
    if !abs.exists() {
        return Ok(None);
    }
    let rel = abs
        .strip_prefix(root)
        .unwrap_or(abs)
        .to_string_lossy()
        .to_string();
    if rel.is_empty() {
        return Ok(Some(storage::etag_of(abs).await?));
    }
    let row: Option<String> =
        sqlx::query_scalar("SELECT etag FROM files_metadata WHERE user_id = ? AND rel_path = ?")
            .bind(&user.id)
            .bind(&rel)
            .fetch_optional(pool)
            .await?;
    Ok(Some(match row {
        Some(etag) => etag,
        None => storage::etag_of(abs).await?,
    }))
}

/// Copy a source entry's access/modify times onto a freshly created
/// destination so a server-side COPY keeps the timestamps `ls -l` reports
/// (real Nextcloud preserves them; `std::fs::copy` alone does not).
///
/// Deliberately synchronous: its only caller is `copy_tree`, which runs
/// inside `spawn_blocking`, so the blocking syscalls are already off the
/// async workers. The `let _ =` on `set_times` stays intentional — COPY
/// timestamps are best-effort (a failed mtime restore must not fail an
/// otherwise successful copy; Nextcloud behaves the same).
fn preserve_times(src: &Path, dst: &Path) {
    let Ok(meta) = std::fs::metadata(src) else {
        return;
    };
    let mut times = FileTimes::new();
    let mut changed = false;
    if let Ok(t) = meta.modified() {
        times = times.set_modified(t);
        changed = true;
    }
    if let Ok(t) = meta.accessed() {
        times = times.set_accessed(t);
        changed = true;
    }
    if changed && let Ok(file) = std::fs::File::open(dst) {
        let _ = file.set_times(times);
    }
}

/// Parse the `X-OC-Mtime` epoch-seconds header the desktop client sends on
/// uploads and assembly MOVEs, so server mtimes match the client's local
/// copy (otherwise every synced file looks "newer" on the server and gets
/// downloaded back). Returns `None` when the header is absent.
fn parse_oc_mtime(headers: &HeaderMap) -> Result<Option<SystemTime>, AppError> {
    let Some(raw) = headers.get("X-OC-Mtime").and_then(|v| v.to_str().ok()) else {
        return Ok(None);
    };
    // Clients send epoch seconds as a float (`\(date.timeIntervalSince1970)`
    // in NextcloudKit), so parse f64 and truncate to whole seconds.
    // Out-of-range values (incl. NaN/inf, which `as` would silently
    // saturate) are rejected deterministically — C-6/S-2: a float beyond
    // i64 range saturates to i64::MIN, and `-i64::MIN` panics in debug
    // builds inside the handler.
    let secs: f64 = raw
        .trim()
        .parse()
        .map_err(|_| AppError::BadRequest(format!("invalid X-OC-Mtime value: {raw}")))?;
    let t = secs.trunc();
    if t.is_nan() || t < i64::MIN as f64 || t > i64::MAX as f64 {
        return Err(AppError::BadRequest(format!(
            "X-OC-Mtime out of range: {raw}"
        )));
    }
    let secs = t as i64;
    // `unsigned_abs` instead of `-secs`: negating i64::MIN overflows.
    let st = if secs >= 0 {
        SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(secs as u64))
    } else {
        SystemTime::UNIX_EPOCH.checked_sub(std::time::Duration::from_secs(secs.unsigned_abs()))
    };
    Ok(Some(st.ok_or_else(|| {
        AppError::BadRequest("X-OC-Mtime out of range".into())
    })?))
}

/// One `files_metadata` row as the PROPFIND listing needs it. The index is
/// the listing's source of truth (P-3/C-2): every listed property comes
/// from the row, and a stale row (entry changed on disk since the last
/// re-index) is repaired by the next re-index — there is deliberately no
/// per-entry stat-reconciliation layer here.
#[derive(sqlx::FromRow, Clone)]
struct ListingRow {
    rel_path: String,
    file_id: i64,
    etag: String,
    favorite: i64,
    size_bytes: i64,
    is_dir: bool,
    mime_type: String,
    mtime: i64,
    /// D13: `ALGO:hex` content checksum (`oc:checksums`), NULL when unset.
    checksum: Option<String>,
}

/// Build one `<d:response>` propstat block for an entry. `prefix` is the
/// user's DAV base path (files or uploads tree) that hrefs are relative to.
///
/// `row` is the entry's pre-fetched `files_metadata` listing row, when the
/// caller already has it (PROPFIND batches one `parent_path` query per
/// listing and passes each child's row here). The row is the source of
/// truth for every listed property (P-3/C-2). `None` means no
/// `files_metadata` row was found (or the caller chose not to look: the
/// staging tree skips DB lookups entirely); never-indexed entries fall back
/// to one non-blocking stat. `skip_index` suppresses the on-demand index
/// fallbacks in that case; directory ETags then come from a disk subtree
/// walk instead of `children_digest`.
#[allow(clippy::too_many_arguments)]
async fn propstat(
    pool: &sqlx::SqlitePool,
    user: &UserRow,
    root: &Path,
    prefix: &str,
    abs: &Path,
    row: Option<ListingRow>,
    skip_index: bool,
    instance_id: &str,
    locks: &std::collections::HashMap<i64, locking::LockInfo>,
) -> Result<String, AppError> {
    let rel = abs
        .strip_prefix(root)
        .unwrap_or(abs)
        .to_string_lossy()
        .to_string();
    // Percent-encode each path segment (RFC 3986 unreserved set) so a
    // literal `%` in a name survives the client's decode → re-encode →
    // request round trip (`e%12.dat` must emit as `e%2512.dat`; the IRL
    // test of 2026-12-25 showed a bare `%` href 404ing on the follow-up
    // GET). xml_escape afterwards is a no-op on the encoded output but
    // keeps the multistatus template safe regardless.
    let href = if rel.is_empty() {
        format!("{prefix}/")
    } else {
        // O-7: encode straight into one buffer — no per-child Vec of
        // segment Strings.
        format!(
            "{prefix}/{}",
            xml_escape(&storage::encode_path_segments(&rel))
        )
    };

    // P-3/C-2: the index is the listing's source of truth. An indexed row
    // supplies every listed property — the per-child stat is gone. Two
    // cases still touch the disk, both non-blocking: never-indexed entries
    // (`row == None`: staging tree, or created on disk since the last
    // re-index) and directory rows carrying the `mtime = 0` placeholder
    // that `refresh_dir_etag` writes for propagated-ETag-only dirs. A
    // stale row is repaired by the next re-index; there is deliberately no
    // stat-reconciliation layer here.
    let (is_dir, size, content_type, last_modified, etag, file_id, favorite, checksum) = match row {
        Some(r) => {
            let is_dir = r.is_dir;
            let size = if is_dir { 0 } else { r.size_bytes };
            let content_type = if is_dir {
                "httpd/unix-directory".to_string()
            } else if r.mime_type.is_empty() {
                // `mime_for` is a pure path lookup (mime_guess), no IO.
                storage::mime_for(abs)
            } else {
                r.mime_type
            };
            let last_modified = if is_dir && r.mtime == 0 {
                // Placeholder date: recover the real one from the directory.
                match tokio::fs::metadata(abs).await {
                    Ok(m) => storage::http_date(&m),
                    Err(_) => reports::http_date_from_epoch(r.mtime),
                }
            } else {
                reports::http_date_from_epoch(r.mtime)
            };
            (
                is_dir,
                size,
                content_type,
                last_modified,
                r.etag,
                Some(r.file_id),
                r.favorite,
                r.checksum,
            )
        }
        None => {
            let meta = tokio::fs::metadata(abs)
                .await
                .map_err(|e| fs_error(e, abs))?;
            let is_dir = meta.is_dir();
            let size = if is_dir { 0 } else { meta.len() as i64 };
            let content_type = if is_dir {
                "httpd/unix-directory".to_string()
            } else {
                storage::mime_for(abs)
            };
            let last_modified = storage::http_date(&meta);
            // Never-indexed entries fall back to a disk hash (files: one
            // stat; directories: subtree walk, rare) — unless the caller
            // opted out of index lookups (staging tree).
            let etag = if is_dir && !skip_index {
                storage::children_digest(pool, &user.id, &rel).await?
            } else {
                storage::etag_of(abs).await?
            };
            (
                is_dir,
                size,
                content_type,
                last_modified,
                etag,
                None,
                0,
                None,
            )
        }
    };
    // Nextcloud permission letters (real server: DavUtil::getDavPermissions):
    // G read, D delete, N rename, V move, then W (files) or C+K (directories).
    // `M` is omitted — nothing here is an external-storage mount. Without
    // G the client drops remote files; without C/K every new upload into an
    // existing directory is silently ignored.
    let perms = if is_dir { "RGDNVCK" } else { "RGDNVW" };
    let oc_fileid = match file_id {
        Some(id) => format!("<oc:fileid>{id}</oc:fileid>"),
        None => String::new(),
    };
    // `oc:id` is the property the desktop client maps to RemoteInfo.fileId;
    // every discovered entry must carry a non-empty value or it is flagged
    // "not accessible on the server". The canonical shape is
    // `{file_id:08}{instance_id}` (`dav_oc_id`) — the iOS client's
    // `splitOcId` splits it on `"oc"` into exactly two parts, and the
    // album photo tap fails silently otherwise. Android 35.x additionally
    // parses `remoteId.substring(0, 8)` as a `Long` whenever the value
    // exceeds 8 characters (`OCFile.getLocalId()`), so every emitted
    // `oc:id` — sentinels included — must keep that numeric prefix.
    // files_metadata.file_id is globally unique; entries without a row
    // (files root, staging, on-disk stragglers) get the `-1` sentinel —
    // the same fallback the real server's file cache produces for
    // id-less nodes.
    let oc_id = match file_id {
        Some(id) => format!("<oc:id>{}</oc:id>", dav_oc_id(id, instance_id)),
        None => format!(
            "<oc:id>{}</oc:id>",
            dav_oc_id(UNINDEXED_SENTINEL_FILE_ID, instance_id)
        ),
    };
    let resourcetype = if is_dir {
        "<d:resourcetype><d:collection/></d:resourcetype>"
    } else {
        "<d:resourcetype/>"
    };
    // D13: `oc:checksums` — the ownCloud-namespace container holding one
    // `<oc:checksum>` element per algorithm (`ALGO:hex`). Omitted entirely
    // when the row carries no checksum (directories, never-indexed entries);
    // the desktop client tolerates absence (FEATURE_TRIAGE D13).
    let checksums = match checksum {
        Some(c) => format!(
            "<oc:checksums><oc:checksum>{}</oc:checksum></oc:checksums>",
            xml_escape(&c)
        ),
        None => String::new(),
    };
    // D13: quota properties, emitted on every propstat response (the simplest
    // superset; clients read them from the Files root). Unlimited quota uses
    // the same negative sentinel the server's own quota checks use
    // (`quota_bytes < 0` in `src/web/mod.rs` / `src/web/files/actions.rs`),
    // reported as Nextcloud's `-3`.
    let quota_used = user.used_bytes;
    let quota_available = if user.quota_bytes < 0 {
        -3
    } else {
        user.quota_bytes.saturating_sub(user.used_bytes)
    };

    // D21: `nc:lock*` + `d:lockdiscovery` on locked entries (files_lock
    // `getLockProperties` parity). Emitted only for entries that carry an
    // active lock — the always-superset policy above covers properties every
    // entry has; lock state is per-entry.
    let lock_props = file_id
        .and_then(|id| locks.get(&id))
        .map(locking::lock_props_xml)
        .unwrap_or_default();

    Ok(format!(
        "<d:response><d:href>{href}</d:href><d:propstat><d:prop>\
         {resourcetype}\
         <d:getlastmodified>{last_modified}</d:getlastmodified>\
         <d:getcontentlength>{size}</d:getcontentlength>\
         <d:getcontenttype>{content_type}</d:getcontenttype>\
         <d:getetag>{etag}</d:getetag>\
         <oc:permissions>{perms}</oc:permissions>\
         <oc:size>{size}</oc:size>\
         {oc_id}\
         {oc_fileid}\
         {checksums}\
         <oc:favorite>{favorite}</oc:favorite>\
         <oc:owner-id>{owner}</oc:owner-id>\
         {lock_props}\
         <d:quota-used-bytes>{quota_used}</d:quota-used-bytes>\
         <d:quota-available-bytes>{quota_available}</d:quota-available-bytes>\
         </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>\n",
        owner = xml_escape(&user.username)
    ))
}

#[allow(clippy::too_many_arguments)]
async fn propfind(
    pool: &sqlx::SqlitePool,
    user: &UserRow,
    username: &str,
    root: &Path,
    abs: &Path,
    depth: &str,
    tree: DavTree,
    instance_id: &str,
) -> Result<HttpResponse, AppError> {
    // C-7: `Depth: infinity` used to walk exactly one level like `Depth: 1`,
    // so nested children never appeared. It now recurses, bounded by
    // PROPFIND_INFINITY_MAX_DEPTH with a warn when truncation cuts levels.
    let infinity = depth.eq_ignore_ascii_case("infinity");
    let depth_level: u32 = if infinity {
        PROPFIND_INFINITY_MAX_DEPTH
    } else {
        match depth {
            "0" => 0,
            _ => 1,
        }
    };

    let dav_base = match tree {
        DavTree::Files => format!("/remote.php/dav/files/{username}"),
        DavTree::Staging => format!("/remote.php/dav/uploads/{username}"),
    };

    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\" ?>\n<d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\" xmlns:nc=\"http://nextcloud.org/ns\">\n",
    );
    // D21: prefetch the user's active locks once per PROPFIND (files tree
    // only — staging entries are never indexed, so they never carry locks).
    let locks: std::collections::HashMap<i64, locking::LockInfo> = if tree == DavTree::Files {
        locking::user_lock_map(pool, &user.id).await?
    } else {
        std::collections::HashMap::new()
    };
    // The PROPFIND target itself: one indexed lookup (files tree only).
    let target_rel = abs
        .strip_prefix(root)
        .unwrap_or(abs)
        .to_string_lossy()
        .to_string();
    let target_row = if tree == DavTree::Files && !target_rel.is_empty() {
        sqlx::query_as::<_, ListingRow>(
            "SELECT rel_path, file_id, etag, favorite, size_bytes, is_dir, mime_type, mtime, checksum \
             FROM files_metadata WHERE user_id = ? AND rel_path = ?",
        )
        .bind(&user.id)
        .bind(&target_rel)
        .fetch_optional(pool)
        .await?
    } else {
        None
    };
    xml.push_str(
        &propstat(
            pool,
            user,
            root,
            &dav_base,
            abs,
            target_row,
            tree == DavTree::Staging,
            instance_id,
            &locks,
        )
        .await?,
    );

    if depth_level >= 1 {
        let mut truncated = false;
        walk_subtree(
            pool,
            user,
            root,
            &dav_base,
            abs,
            &target_rel,
            tree,
            instance_id,
            &locks,
            depth_level,
            infinity,
            &mut xml,
            &mut truncated,
        )
        .await?;
        if truncated {
            tracing::warn!(
                path = %abs.display(),
                max_depth = PROPFIND_INFINITY_MAX_DEPTH,
                "PROPFIND Depth:infinity truncated — deeper levels omitted"
            );
        }
    }
    xml.push_str("</d:multistatus>");

    // The desktop client parses PROPFIND responses only on HTTP 207
    // (LsColJob/RequestEtagJob); any other status fails discovery outright.
    let mut response = HttpResponse::Ok();
    response.status(actix_web::http::StatusCode::MULTI_STATUS);
    Ok(response
        .content_type("application/xml; charset=utf-8")
        .body(xml))
}

/// Recursively append PROPFIND responses for `dir`'s subtree (C-7).
/// `budget` is how many more levels below `dir` may still be listed: each
/// recursion consumes one. At `budget == 1` a child directory cannot be
/// descended into; an `infinity` request then sets `truncated` so the
/// caller can warn. `parent_rel` is `dir`'s index path (the
/// `files_metadata.parent_path` key for the batched child-row lookup).
#[allow(clippy::too_many_arguments)]
async fn walk_subtree(
    pool: &sqlx::SqlitePool,
    user: &UserRow,
    root: &Path,
    dav_base: &str,
    dir: &Path,
    parent_rel: &str,
    tree: DavTree,
    instance_id: &str,
    locks: &std::collections::HashMap<i64, locking::LockInfo>,
    budget: u32,
    infinity: bool,
    xml: &mut String,
    truncated: &mut bool,
) -> Result<(), AppError> {
    let meta = std::fs::metadata(dir).map_err(|e| fs_error(e, dir))?;
    if !meta.is_dir() {
        return Ok(());
    }
    let mut children: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| fs_error(e, dir))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .collect();
    children.sort();
    // Batch one indexed query per directory for the whole listing: the old
    // per-child lookup made every directory PROPFIND cost one query per
    // entry (and the UI polls these constantly).
    let child_rows: std::collections::HashMap<String, ListingRow> = if tree == DavTree::Files {
        sqlx::query_as::<_, ListingRow>(
            "SELECT rel_path, file_id, etag, favorite, size_bytes, is_dir, mime_type, mtime, checksum \
                 FROM files_metadata \
                 WHERE user_id = ? AND parent_path = ?",
        )
        .bind(&user.id)
        .bind(parent_rel)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|r| {
            let key = r.rel_path.clone();
            (key, r)
        })
        .collect()
    } else {
        std::collections::HashMap::new()
    };
    for child in children {
        let child_rel = child
            .strip_prefix(root)
            .unwrap_or(&child)
            .to_string_lossy()
            .to_string();
        let row = if tree == DavTree::Files {
            child_rows.get(&child_rel).cloned()
        } else {
            None
        };
        xml.push_str(
            &propstat(
                pool,
                user,
                root,
                dav_base,
                &child,
                row,
                tree == DavTree::Staging,
                instance_id,
                locks,
            )
            .await?,
        );
        let child_is_dir = std::fs::metadata(&child)
            .map(|m| m.is_dir())
            .unwrap_or(false);
        if child_is_dir && budget > 1 {
            // Recursive async fn: Box::pin breaks the infinite future size.
            Box::pin(walk_subtree(
                pool,
                user,
                root,
                dav_base,
                &child,
                &child_rel,
                tree,
                instance_id,
                locks,
                budget - 1,
                infinity,
                xml,
                truncated,
            ))
            .await?;
        } else if child_is_dir && infinity {
            *truncated = true;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn put(
    mut payload: actix_web::web::Payload,
    headers: &HeaderMap,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    user: &UserRow,
    root: &Path,
    abs: &Path,
    tree: DavTree,
) -> Result<HttpResponse, AppError> {
    if abs.exists() && abs.is_dir() {
        // Sabre parity (D4): PUT onto a collection is 409 Conflict —
        // sabre's CorePlugin::putFile throws `Exception\Conflict` for a
        // non-file target (CorePlugin.php:486-487).
        return Err(AppError::Conflict(format!(
            "cannot PUT onto directory {}",
            abs.display()
        )));
    }

    // Precondition (D2): the desktop client sends `If-Match` on non-NEW PUTs
    // so a concurrent server-side change surfaces as 412 (client maps it to
    // a SoftError/conflict) instead of a silent last-write-win. An `If`
    // header with a stateless entity-tag list is honored too. Checked before
    // the body is streamed so a failed precondition costs no I/O.
    if let Some(current) = current_etag(pool, user, root, abs).await? {
        if !check_precondition(headers, &current)? {
            return Err(AppError::PreconditionFailed(format!(
                "If-Match/If precondition failed for {}",
                abs.display()
            )));
        }
    } else if headers.contains_key("If-Match") || headers.contains_key("If") {
        // Precondition names a resource that does not exist (sabre behavior).
        return Err(AppError::PreconditionFailed(format!(
            "precondition failed: {} does not exist",
            abs.display()
        )));
    }

    // D21: advisory lock enforcement (files_lock `LockWrapper` parity): an
    // overwrite of a file locked by another user answers 423. Checked after
    // preconditions (412 wins, matching files_lock's ordering) and before
    // the body streams (a rejected lock costs no I/O).
    locking::check_write_lock(pool, user, root, abs, tree == DavTree::Files).await?;

    // C-4: reserve the upload's declared length atomically. `OC-Total-Length`
    // (chunked uploads: the whole file) wins over `Content-Length`; the
    // reserve is net of any existing file it would replace, so a shrinking
    // overwrite is never rejected. Check and increment live in ONE UPDATE
    // (`try_adjust_used_bytes`), so two concurrent PUTs cannot jointly
    // overshoot the quota on stale in-memory snapshots. A rejected reserve
    // answers 507 before a single byte is written — real Nextcloud's
    // QuotaPlugin behaves the same.
    let declared: Option<i64> = headers
        .get("OC-Total-Length")
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .filter(|n| *n >= 0)
        .or_else(|| {
            headers
                .get(actix_web::http::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|raw| raw.trim().parse::<i64>().ok())
                .filter(|n| *n >= 0)
        });

    let existed = abs.exists();
    let old_size = if existed {
        tokio::fs::metadata(abs)
            .await
            .map(|m| m.len() as i64)
            .unwrap_or(0)
    } else {
        0
    };

    // D16: a PUT that replaces a non-empty file in the files tree versions
    // the old content (snapshot below). The old bytes are RETAINED — moved
    // to the version store, still charged — so the reservation covers the
    // full declared length, not just the net delta; otherwise the retained
    // version bytes would silently drop out of `used_bytes`.
    let versioned = tree == DavTree::Files && existed && old_size > 0;

    let mut reserved: i64 = 0;
    if user.quota_bytes >= 0
        && let Some(net) = declared
            .map(|total| if versioned { total } else { total - old_size })
            .filter(|n| *n > 0)
    {
        if !storage::try_adjust_used_bytes(pool, &user.id, net).await? {
            return Err(AppError::InsufficientStorage(format!(
                "upload of {net} bytes exceeds quota (limit {} bytes)",
                user.quota_bytes
            )));
        }
        reserved = net;
    }

    let parent = abs
        .parent()
        .ok_or_else(|| AppError::NotFound("missing parent directory".to_string()))?;
    // Auto-create parents (required for chunked-upload staging dirs).
    tokio::fs::create_dir_all(parent).await?;

    // NC 32+ clients (gated on the reported server version) skip the
    // MKCOL chain and PUT straight into paths whose parents were never
    // created; real Nextcloud 32 creates the missing parents on PUT
    // (server#57875). The filesystem above has them — give the index
    // the same view: upsert every not-yet-indexed ancestor directory
    // so PROPFIND and folder listings see the new hierarchy immediately.
    // Root-ward last: the PUT's own `sync_entry` below propagates ETags
    // upward through these rows once, so they are created without a
    // second propagation pass here.
    if tree == DavTree::Files {
        let mut dir = parent;
        let mut missing: Vec<&std::path::Path> = Vec::new();
        while dir != root && dir.starts_with(root) {
            let dir_rel = dir
                .strip_prefix(root)
                .unwrap_or(dir)
                .to_string_lossy()
                .to_string();
            let indexed: Option<String> = sqlx::query_scalar(
                "SELECT rel_path FROM files_metadata WHERE user_id = ? AND rel_path = ?",
            )
            .bind(&user.id)
            .bind(&dir_rel)
            .fetch_optional(pool)
            .await?;
            if indexed.is_none() {
                missing.push(dir);
            }
            match dir.parent() {
                Some(p) if p != dir => dir = p,
                _ => break,
            }
        }
        missing.reverse();
        for dir in missing {
            storage::sync_entry_row(pool, &user.id, root, dir).await?;
        }
    }

    // D16: snapshot the old content before the overwrite. The rename is
    // quota-neutral (the old bytes were already charged as the live file
    // and stay charged as a version), and retention eviction runs here —
    // before the new bytes land — so the caps are enforced before a write
    // can overshoot them.
    if versioned {
        let rel = abs
            .strip_prefix(root)
            .unwrap_or(abs)
            .to_string_lossy()
            .to_string();
        versions::snapshot(pool, config, &user.id, &user.username, &rel, abs, old_size).await?;
    }

    // Stream the request body to disk. The quota was reserved atomically
    // above (C-4); an error or early client disconnect mid-body rolls back
    // the unused reservation, so an interrupted upload never leaks quota.
    // tokio::fs keeps the writes off the worker thread (uploads are the
    // heaviest request path; blocking each `write_all` stalled a worker for
    // the duration of the disk I/O).
    let mut file = tokio::fs::File::create(abs).await?;
    let mut written: i64 = 0;
    let streamed: Result<(), AppError> = async {
        use tokio::io::AsyncWriteExt;
        while let Some(chunk) = payload.next().await {
            let chunk =
                chunk.map_err(|e| AppError::Internal(format!("request body error: {e}")))?;
            written += chunk.len() as i64;
            file.write_all(&chunk).await?;
            // `flush` is a no-op for a std file, but awaiting it orders the
            // write against anything that stats the file immediately after
            // (tokio 1.54 resolves `write_all` before the blocking-pool write
            // is observably committed; without this the index briefly saw a
            // zero-length file).
            file.flush().await?;
        }
        Ok(())
    }
    .await;
    drop(file);
    if let Err(e) = streamed {
        // C-4 abort rollback: release the reservation minus the bytes that
        // actually landed. Staging chunks are never counted toward quota,
        // so for them the whole reservation goes back.
        let kept = if versioned {
            // The old bytes live in the version store regardless of how far
            // the new body got; only the bytes that landed are kept.
            written.max(0).min(reserved)
        } else if tree == DavTree::Files {
            (written - old_size).max(0).min(reserved)
        } else {
            0
        };
        if reserved > kept {
            storage::adjust_used_bytes(pool, &user.id, -(reserved - kept)).await?;
        }
        return Err(e);
    }

    // Apply the client-supplied mtime before indexing so the stored etag
    // reflects it.
    let mtime = parse_oc_mtime(headers)?;
    if let Some(st) = mtime {
        tokio::fs::File::open(abs)
            .await?
            .set_times(tokio::fs::FileTimes::new().set_modified(st))
            .await?;
    }

    // C-4 settle: correct the reservation to the bytes actually written.
    // For a well-behaved client this delta is zero or negative (actix bounds
    // the body by Content-Length); a positive delta means the client sent
    // more than it declared — gate it atomically like any other increase
    // and, on rejection, clean up exactly like the old mid-write check did
    // (file removed, reservation released, 507). Staging chunks live outside
    // the files tree: never index them, never count them toward used_bytes —
    // the reservation made for them is released in full. sync_entry
    // propagates the directory ETags incrementally.
    if tree == DavTree::Files {
        // D16: a versioned overwrite retains the old bytes as a version, so
        // the whole written amount is new quota — not the net delta.
        let settle = if versioned {
            written - reserved
        } else {
            written - old_size - reserved
        };
        if !storage::try_adjust_used_bytes(pool, &user.id, settle).await? {
            let _ = tokio::fs::remove_file(abs).await;
            if reserved > 0 {
                storage::adjust_used_bytes(pool, &user.id, -reserved).await?;
            }
            return Err(AppError::InsufficientStorage(format!(
                "quota exceeded (limit {} bytes)",
                user.quota_bytes
            )));
        }
        storage::sync_entry(pool, &user.id, root, abs).await?;
        // D20: feed the activity log — a PUT that indexed a path which did
        // not exist before is a creation; an overwrite is a change.
        crate::db::activity::record_file_event(
            pool,
            &user.id,
            &user.username,
            if existed {
                crate::db::activity::action::FILE_CHANGED
            } else {
                crate::db::activity::action::FILE_CREATED
            },
            &abs.strip_prefix(root).unwrap_or(abs).display().to_string(),
            None,
        )
        .await;
        // D13: honor a client-supplied `OC-Checksum` header, stored verbatim
        // as Nextcloud does (validation is the bulk-upload path's job). The
        // next re-index recomputes from content and replaces it.
        if let Some(value) = headers
            .get("OC-Checksum")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            let rel = abs
                .strip_prefix(root)
                .unwrap_or(abs)
                .to_string_lossy()
                .to_string();
            sqlx::query(
                "UPDATE files_metadata SET checksum = ? WHERE user_id = ? AND rel_path = ?",
            )
            .bind(value)
            .bind(&user.id)
            .bind(&rel)
            .execute(pool)
            .await?;
        }
    } else if reserved > 0 {
        storage::adjust_used_bytes(pool, &user.id, -reserved).await?;
    }

    let etag = storage::etag_of(abs).await?;
    let mut response = if existed {
        HttpResponse::NoContent()
    } else {
        HttpResponse::Created()
    };
    response.insert_header(("ETag", etag));
    if mtime.is_some() {
        response.insert_header(("X-OC-MTime", "accepted"));
    }
    Ok(response.finish())
}

async fn mkcol(
    pool: &sqlx::SqlitePool,
    user: &UserRow,
    root: &Path,
    abs: &Path,
    tree: DavTree,
) -> Result<HttpResponse, AppError> {
    if abs.exists() {
        // Sabre convention (D4, partial): MKCOL on an existing resource is
        // 405 Method Not Allowed — not 403, which the Nextcloud desktop
        // client's connection fallback treated as fatal.
        return Err(AppError::MethodNotAllowed(format!(
            "{} already exists (MKCOL)",
            abs.display()
        )));
    }
    let parent = abs
        .parent()
        .ok_or_else(|| AppError::NotFound("missing parent directory".to_string()))?;
    // Sabre parity (D4): `Server::createCollection` answers 409 both when
    // the parent node is missing and when it exists but is not a
    // collection (previously only the missing case was checked, and it
    // answered 404).
    match tokio::fs::metadata(parent).await {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(AppError::Conflict(format!(
                "parent '{}' is not a collection",
                parent.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(AppError::Conflict(format!(
                "parent directory '{}' does not exist (MKCOL it first)",
                parent.display()
            )));
        }
        Err(e) => return Err(fs_error(e, parent)),
    }
    tokio::fs::create_dir(abs).await?;
    // Staging dirs (created by the client's MKCOL-with-Destination that
    // starts a chunked upload) are invisible to the files tree: never index.
    if tree == DavTree::Files {
        storage::sync_entry(pool, &user.id, root, abs).await?;
    }
    Ok(HttpResponse::Created().finish())
}

async fn delete(
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    user: &UserRow,
    tree: DavTree,
    root: &Path,
    abs: &Path,
    rel: &str,
) -> Result<HttpResponse, AppError> {
    if rel.is_empty() {
        return Err(AppError::Forbidden(
            "cannot delete the files root".to_string(),
        ));
    }
    // D21: advisory lock enforcement — a file locked by another user cannot
    // be deleted (files_lock delete parity; token locks never block).
    locking::check_write_lock(pool, user, root, abs, tree == DavTree::Files).await?;
    let meta = tokio::fs::metadata(abs)
        .await
        .map_err(|e| fs_error(e, abs))?;

    // Files-tree deletes go to the trashbin (D1, Nextcloud semantics): the
    // entry is relocated under <trashbin>/<id>, indexed out, and its bytes
    // keep counting toward quota until restored or purged after retention.
    // Staging-tree deletes are hard deletes (chunks are throwaway data and
    // were never indexed or counted).
    if tree == DavTree::Files {
        // D20: resolve the object id BEFORE the trashbin move indexes the
        // row out; record only once the move succeeded.
        let file_id = crate::db::activity::file_id_for(pool, &user.id, rel).await;
        crate::webdav::trashbin::move_to_trash(pool, user, config, root, rel, abs).await?;
        crate::db::activity::record_file_event(
            pool,
            &user.id,
            &user.username,
            crate::db::activity::action::FILE_DELETED,
            rel,
            file_id,
        )
        .await;
        return Ok(HttpResponse::NoContent().finish());
    }

    if meta.is_dir() {
        let dir = abs.to_path_buf();
        tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&dir))
            .await
            .map_err(|e| AppError::Internal(format!("delete task join error: {e}")))??;
    } else {
        tokio::fs::remove_file(abs).await?;
    }
    // Quota delta from one indexed subtree sum (staging deletes match no
    // rows, so files-tree quota is untouched — same guarantee as before,
    // now without walking the whole tree).
    let removed = storage::subtree_used_bytes(pool, &user.id, rel).await?;
    storage::remove_metadata(pool, &user.id, rel).await?;
    // Propagate the ETag change upward through ancestor directory rows.
    storage::propagate_etags(pool, &user.id, root, rel).await?;
    storage::adjust_used_bytes(pool, &user.id, -removed).await?;
    Ok(HttpResponse::NoContent().finish())
}

/// Parse the `Destination` header into (target_username, user-relative path).
fn parse_destination(req: &HttpRequest, username: &str) -> Result<(String, String), AppError> {
    let dest = req
        .headers()
        .get("Destination")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| {
            AppError::BadRequest("MOVE/COPY requires a Destination header".to_string())
        })?;

    // Accept absolute URIs or bare paths.
    let path = if let Some(idx) = dest.find("://") {
        dest[idx + 3..]
            .find('/')
            .map(|slash| dest[idx + 3 + slash..].to_string())
            .unwrap_or_default()
    } else {
        dest.to_string()
    };

    for prefix in [
        "/remote.php/dav/files/",
        "/remote.php/dav/uploads/",
        "/remote.php/dav/photos/",
    ] {
        if let Some(idx) = path.find(prefix) {
            let remainder = &path[idx + prefix.len()..];
            let mut parts = remainder.splitn(2, '/');
            let target_user = parts.next().unwrap_or(username).to_string();
            let rel = parts.next().unwrap_or("").to_string();
            return Ok((target_user, storage::percent_decode(&rel)));
        }
    }
    Ok((
        username.to_string(),
        storage::percent_decode(path.trim_matches('/')),
    ))
}

/// Sabre parity (D4): `Server::getCopyAndMoveInfo` answers 409 Conflict
/// when a MOVE/COPY destination parent does not exist and 415 Unsupported
/// Media Type when it exists but is not a collection. Previously MOVE
/// auto-created the parent and COPY answered 404; both now match sabre —
/// the official clients create parent folders before moving into them, as
/// they must against real Nextcloud.
async fn dest_parent_check(parent: &Path) -> Result<(), AppError> {
    match tokio::fs::metadata(parent).await {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(AppError::UnsupportedMediaType(format!(
            "destination parent '{}' is not a collection",
            parent.display()
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(AppError::Conflict(format!(
            "destination parent '{}' does not exist",
            parent.display()
        ))),
        Err(e) => Err(fs_error(e, parent)),
    }
}

async fn move_resource(
    req: HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    user: &UserRow,
    abs: &Path,
    rel: &str,
    tree: DavTree,
) -> Result<HttpResponse, AppError> {
    if rel.is_empty() {
        return Err(AppError::Forbidden(
            "cannot move the files root".to_string(),
        ));
    }
    let (target_user, dest_rel) = parse_destination(&req, &user.username)?;
    if target_user != user.username {
        return Err(AppError::Forbidden(format!(
            "cannot move across users (target: {target_user})"
        )));
    }
    // Photos destinations (the iOS client's drag-into-album MOVE): albums
    // are pure metadata under the photos tree, so the move becomes a
    // membership add and the bytes stay in the files tree (albums are
    // views, not copies). `parse_destination` strips the photos prefix, so
    // the destination arrives as `albums/<name>/<file>`.
    if dest_rel.starts_with("albums/") {
        let meta = tokio::fs::metadata(abs)
            .await
            .map_err(|e| fs_error(e, abs))?;
        if meta.is_dir() {
            return Err(AppError::Conflict(
                "albums hold files, not directories".to_string(),
            ));
        }
        // 201 for a new membership, 204 when the file was already in the
        // album (Nextcloud semantics — the client re-copies freely).
        let created = crate::webdav::albums::add_album_member(pool, user, rel, &dest_rel).await?;
        return Ok(if created {
            HttpResponse::Created().finish()
        } else {
            HttpResponse::NoContent().finish()
        });
    }
    let mtime = parse_oc_mtime(req.headers())?;

    // NG chunked-upload completion (chunked v2): the client's final MOVE
    // targets the synthesized `<staging>/<transid>/.file` node, which never
    // exists on disk (real Nextcloud synthesizes it too, see UploadFolder).
    // Treat it — and a MOVE of the staging directory itself — as the
    // assembly trigger.
    let virtual_file_node =
        tree == DavTree::Staging && abs.file_name().and_then(|n| n.to_str()) == Some(".file");
    let meta = if virtual_file_node {
        None
    } else {
        Some(
            tokio::fs::metadata(abs)
                .await
                .map_err(|e| fs_error(e, abs))?,
        )
    };
    let is_dir = meta.map(|m| m.is_dir()).unwrap_or(false);

    // The destination always lands in the files tree, so it resolves against
    // the files root even when the source is staging; indexing and quota
    // bookkeeping walk the files root too.
    let files_root = storage::user_root(config, &user.username);

    // Precondition (D2): honor `If-Match`/`If` on the source so a stale
    // client move does not clobber a concurrently-changed file (412).
    if let Some(current) = current_etag(pool, user, &files_root, abs).await?
        && !check_precondition(req.headers(), &current)?
    {
        return Err(AppError::PreconditionFailed(format!(
            "If-Match/If precondition failed for {}",
            abs.display()
        )));
    }

    let dest_abs = storage::resolve_within(&files_root, &dest_rel).await?;
    let dest_parent = dest_abs
        .parent()
        .ok_or_else(|| AppError::NotFound("missing destination parent".to_string()))?;
    dest_parent_check(dest_parent).await?;

    // D21: advisory lock enforcement (files_lock rename parity): the source
    // and an existing destination each need a lock the requester holds.
    // Staging sources are never indexed, so the source check is a no-op
    // there; the destination always resolves in the files tree.
    let src_root = match tree {
        DavTree::Files => files_root.clone(),
        DavTree::Staging => storage::user_uploads_root(config, &user.username),
    };
    locking::check_write_lock(pool, user, &src_root, abs, tree == DavTree::Files).await?;
    if dest_abs.exists() {
        locking::check_write_lock(pool, user, &files_root, &dest_abs, true).await?;
    }

    // D14: DAV `Overwrite` header parity with sabre (Server.php:744-753):
    // `Overwrite: F` onto an existing destination answers 412 instead of
    // silently clobbering it; a missing header or `T` overwrites, as
    // before. (Same lenient parse as the albums path — anything other
    // than `F` means overwrite.)
    let overwrite = req
        .headers()
        .get("Overwrite")
        .and_then(|v| v.to_str().ok())
        .map(|v| !v.eq_ignore_ascii_case("F"))
        .unwrap_or(true);
    if !overwrite && dest_abs.exists() {
        return Err(AppError::PreconditionFailed(format!(
            "destination '{dest_rel}' already exists"
        )));
    }
    // The replaced destination's bytes leave the tree on an overwrite;
    // remember their size so quota can be freed after the move (the
    // always-overwrite file path used to keep the clobbered file charged).
    let prev_dest_size = if dest_abs.exists() {
        tokio::fs::metadata(&dest_abs)
            .await
            .map(|m| m.len() as i64)
            .unwrap_or(0)
    } else {
        0
    };

    if tree == DavTree::Staging && (virtual_file_node || is_dir) {
        // Concatenate the numbered chunk siblings in order into the
        // destination. Chunk names are zero-padded `00001`...`10000`; the
        // client orders them alphabetically, numeric sort is equivalent.
        let staging_dir: PathBuf = if virtual_file_node {
            abs.parent()
                .ok_or_else(|| AppError::NotFound("upload staging dir missing".into()))?
                .to_path_buf()
        } else {
            abs.to_path_buf()
        };
        let mut entries = tokio::fs::read_dir(&staging_dir)
            .await
            .map_err(|e| fs_error(e, &staging_dir))?;
        let mut parts: Vec<PathBuf> = Vec::new();
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|e| fs_error(e, &staging_dir))?
        {
            let p = entry.path();
            if p.file_name().and_then(|n| n.to_str()) != Some(".file") {
                parts.push(p);
            }
        }
        parts.sort_by(|a, b| {
            let an = a
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let bn = b
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let (a_num, b_num) = (an.parse::<u64>().ok(), bn.parse::<u64>().ok());
            match (a_num, b_num) {
                (Some(x), Some(y)) => x.cmp(&y),
                _ => an.cmp(&bn),
            }
        });
        if parts.is_empty() {
            return Err(AppError::BadRequest(
                "upload staging directory contains no chunks".to_string(),
            ));
        }
        let mut dest_file = tokio::fs::File::create(&dest_abs).await?;
        for part in parts {
            let mut part_file = tokio::fs::File::open(&part).await?;
            // tokio::io::copy keeps multi-chunk assembly off the worker
            // thread (same rationale as PUT).
            tokio::io::copy(&mut part_file, &mut dest_file).await?;
        }
        drop(dest_file);
        let staging = staging_dir.clone();
        tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&staging))
            .await
            .map_err(|e| AppError::Internal(format!("cleanup task join error: {e}")))??;

        if let Some(st) = mtime {
            tokio::fs::File::open(&dest_abs)
                .await?
                .set_times(tokio::fs::FileTimes::new().set_modified(st))
                .await?;
        }
        // The assembled file counts toward quota for the first time
        // (staging chunks were never counted). Gated atomically (C-4): two
        // concurrent uploads assembling into a small quota cannot jointly
        // overshoot. On rejection the assembled file is removed before it
        // is indexed, so no phantom row is left behind.
        let dest_size = tokio::fs::metadata(&dest_abs)
            .await
            .map(|m| m.len() as i64)
            .unwrap_or(0);
        if !storage::try_adjust_used_bytes(pool, &user.id, dest_size).await? {
            let _ = tokio::fs::remove_file(&dest_abs).await;
            return Err(AppError::InsufficientStorage(format!(
                "assembled upload exceeds quota (limit {} bytes)",
                user.quota_bytes
            )));
        }
        // sync_entry indexes the assembled file and propagates its ETag
        // change upward through the ancestor directory rows.
        storage::sync_entry(pool, &user.id, &files_root, &dest_abs).await?;

        // The desktop client hard-requires an OC-FileID response header on
        // the assembly MOVE ("Missing File ID from server",
        // propagateuploadng.cpp slotMoveJobFinished); send it plus the new
        // etag, and acknowledge X-OC-Mtime when one was applied.
        let file_id: Option<i64> = sqlx::query_scalar(
            "SELECT file_id FROM files_metadata WHERE user_id = ? AND rel_path = ?",
        )
        .bind(&user.id)
        .bind(&dest_rel)
        .fetch_optional(pool)
        .await?;
        let etag = storage::etag_of(&dest_abs).await?;
        let mut response = HttpResponse::Created();
        if let Some(id) = file_id {
            // Canonical shape (`dav_oc_id`): same value the desktop client
            // sees in `<oc:id>`, so journal and server identity cannot
            // drift apart.
            response.insert_header(("OC-FileID", dav_oc_id(id, &config.server.instance_id)));
        }
        response.insert_header(("OC-ETag", etag));
        if mtime.is_some() {
            response.insert_header(("X-OC-MTime", "accepted"));
        }
        // D20: assembly MOVE — same feed event as any rename, with the
        // object id the OC-FileID header already resolved.
        crate::db::activity::record_file_event(
            pool,
            &user.id,
            &user.username,
            crate::db::activity::action::FILE_RENAMED,
            &dest_rel,
            file_id,
        )
        .await;
        return Ok(response.finish());
    }

    if dest_abs.exists() && is_dir && dest_abs.is_dir() {
        return Err(AppError::Conflict(
            "destination directory already exists".to_string(),
        ));
    }
    // File over file: allowed (overwrite).

    tokio::fs::rename(abs, &dest_abs).await?;

    if let Some(st) = mtime {
        tokio::fs::File::open(&dest_abs)
            .await?
            .set_times(tokio::fs::FileTimes::new().set_modified(st))
            .await?;
    }

    // Shares and album memberships on the moved item would cascade-delete
    // with the old index row; re-insert them against the destination path
    // after the re-sync. The membership half is the F-3 bug class: without
    // it a sync-client rename silently dropped album members (`adee3a5`
    // fixed the re-index and web-UI rename paths; this is the WebDAV MOVE
    // path the desktop client uses for renames).
    let shares = storage::snapshot_shares(pool, &user.id, rel).await?;
    let members = crate::webdav::albums::snapshot_memberships(pool, &user.id).await?;
    storage::remove_metadata(pool, &user.id, rel).await?;
    // Propagate the source-side parents (their child sets changed); a rename
    // changes no bytes, so quota stays put.
    storage::propagate_etags(pool, &user.id, &files_root, rel).await?;
    if is_dir {
        // Re-index only the moved subtree at its new location (its rows are
        // gone and every descendant path changed), then update the
        // destination-side parents. Re-indexing the whole root on every
        // directory move used to dominate sync-client folder operations.
        storage::sync_subtree(pool, &user.id, &files_root, &dest_abs, None).await?;
    } else {
        storage::sync_entry(pool, &user.id, &files_root, &dest_abs).await?;
    }
    // D14 overwrite: free the replaced destination's bytes from the quota
    // (negative deltas are never gated — C-4).
    if prev_dest_size > 0 {
        storage::try_adjust_used_bytes(pool, &user.id, -prev_dest_size).await?;
    }
    // Cross-user moves leave the item under the destination account, where
    // the source user's share lookup finds no row — the share is dropped,
    // matching Nextcloud's behavior for shares moved out of a user's tree.
    // triage #10: propagate — the source-side share rows are already
    // cascade-deleted, so a failed re-insertion silently dropped the share.
    storage::restore_shares(pool, &user.id, &shares, rel, &dest_rel).await?;
    // Same treatment for memberships: prefix-rewrite the snapshot rel_paths
    // (`old_rel` → `dest_rel`, descendants included), so a directory move
    // remaps every member inside it; unaffected memberships re-insert as
    // INSERT-OR-IGNORE no-ops and vanished files stay gone.
    crate::webdav::albums::restore_memberships_renamed(pool, &user.id, &members, rel, &dest_rel)
        .await?;
    storage::propagate_etags(pool, &user.id, &files_root, &dest_rel).await?;
    // D20: the rename is a feed event; the destination row exists after
    // the re-sync, so the object id resolves from it.
    crate::db::activity::record_file_event(
        pool,
        &user.id,
        &user.username,
        crate::db::activity::action::FILE_RENAMED,
        &dest_rel,
        None,
    )
    .await;
    Ok(moved_response(mtime))
}

/// 201 Created for MOVE, echoing `X-OC-MTime: accepted` when the client
/// supplied an `X-OC-Mtime` that we applied (real-Nextcloud behavior).
fn moved_response(mtime: Option<SystemTime>) -> HttpResponse {
    let mut response = HttpResponse::Created();
    if mtime.is_some() {
        response.insert_header(("X-OC-MTime", "accepted"));
    }
    response.finish()
}

async fn copy_resource(
    req: HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    user: &UserRow,
    abs: &Path,
    rel: &str,
) -> Result<HttpResponse, AppError> {
    if rel.is_empty() {
        return Err(AppError::Forbidden(
            "cannot copy the files root".to_string(),
        ));
    }
    let (target_user, dest_rel) = parse_destination(&req, &user.username)?;
    if target_user != user.username {
        return Err(AppError::Forbidden(format!(
            "cannot copy across users (target: {target_user})"
        )));
    }
    // Photos destinations (the iOS client's add-to-album COPY): albums are
    // pure metadata under the photos tree, so the copy becomes a membership
    // insert and the bytes stay in the files tree (dogfood 2026-12-26:
    // resolving `photos/...` against the files root answered 404 for every
    // member-add). `parse_destination` strips the photos prefix, so the
    // destination arrives as `albums/<name>/<file>`.
    if dest_rel.starts_with("albums/") {
        let meta = tokio::fs::metadata(abs)
            .await
            .map_err(|e| fs_error(e, abs))?;
        if meta.is_dir() {
            return Err(AppError::Conflict(
                "albums hold files, not directories".to_string(),
            ));
        }
        // 201 for a new membership, 204 when the file was already in the
        // album (Nextcloud semantics — the client re-copies freely).
        let created = crate::webdav::albums::add_album_member(pool, user, rel, &dest_rel).await?;
        return Ok(if created {
            HttpResponse::Created().finish()
        } else {
            HttpResponse::NoContent().finish()
        });
    }
    let meta = tokio::fs::metadata(abs)
        .await
        .map_err(|e| fs_error(e, abs))?;
    let is_dir = meta.is_dir();

    let files_root = storage::user_root(config, &user.username);
    let dest_abs = storage::resolve_within(&files_root, &dest_rel).await?;
    let dest_parent = dest_abs
        .parent()
        .ok_or_else(|| AppError::NotFound("missing destination parent".to_string()))?;
    dest_parent_check(dest_parent).await?;
    // D21: advisory lock enforcement (files_lock copy parity): an existing
    // destination locked by another user answers 423. The source is only
    // read by a COPY, so its lock never blocks.
    if dest_abs.exists() {
        locking::check_write_lock(pool, user, &files_root, &dest_abs, true).await?;
    }
    // D14: DAV `Overwrite` header parity with sabre (Server.php:744-753):
    // `Overwrite: F` onto an existing destination answers 412; a missing
    // header or `T` overwrites. On overwrite, free the old destination's
    // quota and clear its index rows first so the post-copy aggregate
    // reflects the merged tree exactly — the replaced bytes would
    // otherwise stay charged. (Same lenient parse as the MOVE path and
    // the albums path — anything other than `F` means overwrite.)
    let overwrite = req
        .headers()
        .get("Overwrite")
        .and_then(|v| v.to_str().ok())
        .map(|v| !v.eq_ignore_ascii_case("F"))
        .unwrap_or(true);
    let prev_dest_used = if dest_abs.exists() {
        if !overwrite {
            return Err(AppError::PreconditionFailed(format!(
                "destination '{dest_rel}' already exists"
            )));
        }
        let prev = storage::subtree_used_bytes(pool, &user.id, &dest_rel).await?;
        storage::remove_metadata(pool, &user.id, &dest_rel).await?;
        prev
    } else {
        0
    };

    // Recursive copy on disk, timestamps included. Blocking recursion goes
    // to a worker thread so a large tree copy does not stall the actix
    // worker for its duration.
    //
    // Item 12 (symlink-loop guard): symlinks are copied AS symlinks, never
    // followed. Following them made a symlink cycle recurse forever, and a
    // followed link could only point inside the jail anyway (resolve_within
    // rejects escapes), so preserving the link loses nothing and a dangling
    // link no longer fails the whole COPY.
    fn copy_tree(src: &Path, dst: &Path) -> Result<(), AppError> {
        let lmeta = std::fs::symlink_metadata(src)?;
        if lmeta.file_type().is_symlink() {
            let target = std::fs::read_link(src)?;
            std::os::unix::fs::symlink(target, dst)?;
            return Ok(());
        }
        if lmeta.is_dir() {
            std::fs::create_dir_all(dst)?;
            for entry in std::fs::read_dir(src)?.filter_map(|e| e.ok()) {
                let child_src = entry.path();
                let child_dst = dst.join(entry.file_name());
                copy_tree(&child_src, &child_dst)?;
            }
            preserve_times(src, dst);
        } else {
            std::fs::copy(src, dst)?;
            preserve_times(src, dst);
        }
        Ok(())
    }
    let (copy_src, copy_dst) = (abs.to_path_buf(), dest_abs.to_path_buf());
    tokio::task::spawn_blocking(move || copy_tree(&copy_src, &copy_dst))
        .await
        .map_err(|e| AppError::Internal(format!("copy task join error: {e}")))??;

    if is_dir {
        // Index only the copied subtree; propagate the destination-side
        // parents afterwards (one indexed query per level) instead of
        // re-indexing the whole root.
        storage::sync_subtree(pool, &user.id, &files_root, &dest_abs, None).await?;
        storage::propagate_etags(pool, &user.id, &files_root, &dest_rel).await?;
    } else {
        storage::sync_entry(pool, &user.id, &files_root, &dest_abs).await?;
    }
    // D14 overwrite: free the replaced destination's bytes before charging
    // the copied subtree's size (negative deltas are never gated — C-4).
    if prev_dest_used > 0 {
        storage::try_adjust_used_bytes(pool, &user.id, -prev_dest_used).await?;
    }
    // Quota always reflects the files tree, even for staging-tree copies.
    // Charge the copied subtree's size (one indexed aggregate) instead of
    // recomputing the user's entire quota. Gated atomically (C-4): a copy
    // that does not fit is rolled back — the copied tree leaves disk and
    // index and the answer is 507 — instead of overshooting.
    let copied_size = storage::subtree_used_bytes(pool, &user.id, &dest_rel).await?;
    if !storage::try_adjust_used_bytes(pool, &user.id, copied_size).await? {
        if is_dir {
            let _ = tokio::fs::remove_dir_all(&dest_abs).await;
        } else {
            let _ = tokio::fs::remove_file(&dest_abs).await;
        }
        storage::remove_metadata(pool, &user.id, &dest_rel).await?;
        return Err(AppError::InsufficientStorage(format!(
            "copy exceeds quota (limit {} bytes)",
            user.quota_bytes
        )));
    }
    // D20: a copy lands a new path — a creation in the feed.
    crate::db::activity::record_file_event(
        pool,
        &user.id,
        &user.username,
        crate::db::activity::action::FILE_CREATED,
        &dest_rel,
        None,
    )
    .await;
    Ok(HttpResponse::Created().finish())
}

#[cfg(test)]
mod tests {
    use super::xml_escape;

    /// The consolidated single-pass escape (O-2) must produce exactly what
    /// the historical four-replace chain produced at every call site: the
    /// escape set is `& < > "` and apostrophes are left alone.
    #[test]
    fn xml_escape_matches_the_historical_replace_chain() {
        let samples = [
            "plain",
            "",
            "a & b",
            "<tag>",
            "\"quoted\"",
            "&amp; already",
            "mixed <a href=\"x\">&'</a>",
            "unicode ✓ ünïcödé 日本語",
            "&&&<<<>>>\"\"\"",
        ];
        for s in samples {
            let expected = s
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('"', "&quot;");
            assert_eq!(xml_escape(s), expected, "input: {s:?}");
        }
    }
}
