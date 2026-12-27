//! WebDAV `SEARCH` (RFC 5323 `d:searchrequest`) and `REPORT`
//! (`oc:search-files`, `oc:filter-files`) handlers (CS1).
//!
//! Queries run against the `files_metadata` index only — no filesystem
//! walk — and responses are rendered from the index row (ETag, size, MIME,
//! updated timestamp), so a search costs one SQL query per request.
//! `oc:filter-files` favorite rules are parsed here but return an empty
//! result set until CS2 adds the `favorite` column; `oc:systemtag` rules
//! correctly match nothing (no tags exist).
use actix_web::HttpResponse;
use quick_xml::{events::Event, reader::Reader};
use serde::Deserialize;

use crate::{
    auth::users::UserRow,
    error::AppError,
    webdav::{dav_oc_id, handlers::xml_escape, storage},
};

/// Default result cap when the request names no `d:limit` / `oc:limit`.
pub(crate) const DEFAULT_LIMIT: i64 = 500;
/// Hard cap: a client asking for more never gets more. Raised from 500
/// in round 2 (B2): the iOS client asks nresults=1000 and the paginate
/// fetch is count+1, so 500 clamped the client's page back down. 2000
/// leaves headroom over 1000 + the probe. Side effect: non-paginate
/// requests with nresults>500 now get up to 2000 rows instead of 500.
pub(crate) const MAX_LIMIT: i64 = 2000;

/// One `files_metadata` row, as a search result needs it.
#[derive(Debug, Clone, Deserialize, sqlx::FromRow)]
pub(crate) struct SearchHit {
    /// `files_metadata.file_id` — the `oc:fileid` clients see.
    pub file_id: i64,
    /// Path relative to the user's files root.
    pub rel_path: String,
    /// Current ETag.
    pub etag: String,
    /// MIME type.
    pub mime_type: String,
    /// Size in bytes.
    pub size_bytes: i64,
    /// Whether this is a directory.
    pub is_dir: bool,
    /// Whether the owner marked this favorite (`oc:favorite`).
    pub favorite: i64,
    /// Filesystem modification time in epoch seconds — `mtime` when set,
    /// otherwise the `updated_at` stamp. The file's real date: emitted
    /// as `d:getlastmodified` and used for result ordering.
    pub mtime_epoch: i64,
    /// `files_metadata.updated_at` — the index-write stamp — in epoch
    /// seconds: when this entry was last written/indexed on this server.
    /// Emitted as `nc:upload_time` (Nextcloud semantics: the server-side
    /// upload time, not the file's own date).
    pub indexed_epoch: i64,
}

/// A structured file query against `files_metadata`.
#[derive(Debug, Default, Clone)]
pub(crate) struct FileQuery {
    /// Subtree base (relative path, no leading/trailing slash); `None`
    /// searches the whole tree.
    pub base: Option<String>,
    /// `d:depth 0` — only the base resource itself, not its subtree.
    pub depth_zero: bool,
    /// Maximum depth for recursion (0 = base only, 1 = children, etc.).
    /// `None` means infinity.
    pub max_depth: Option<i32>,
    /// Case-sensitive substring match on `rel_path` (already un-`%`-ed).
    pub term: Option<String>,
    /// Exact `oc:fileid` match.
    pub file_id: Option<i64>,
    /// `oc:filter-files` favorite rule: only `favorite = 1` rows.
    pub favorite_only: bool,
    /// `d:like` on `d:getcontenttype` (media search): MIME prefixes
    /// such as `"image/"`; OR-ed.
    pub mime_prefixes: Vec<String>,
    /// `d:gt`/`d:gte` date bound on `d:getlastmodified`: epoch seconds
    /// plus the inclusiveness of the comparison.
    pub updated_after: Option<(i64, bool)>,
    /// `d:lt`/`d:lte` date bound on `d:getlastmodified`: epoch seconds
    /// plus the inclusiveness of the comparison.
    pub updated_before: Option<(i64, bool)>,
    /// Maximum rows to return.
    pub limit: i64,
    /// Rows to skip (for `oc:offset` paging).
    pub offset: i64,
}

/// Run a [`FileQuery`] against the index. SQL is assembled with
/// `QueryBuilder` only from fixed fragments; all values are binds.
pub(crate) async fn query_files(
    pool: &sqlx::SqlitePool,
    user_id: &str,
    q: &FileQuery,
) -> Result<Vec<SearchHit>, AppError> {
    let limit = q.limit.clamp(1, MAX_LIMIT);
    let mut qb = sqlx::QueryBuilder::new(
        "SELECT file_id, rel_path, etag, mime_type, size_bytes,          is_dir, favorite, CAST(strftime('%s', updated_at) AS INTEGER) AS indexed_epoch,          CAST(COALESCE(NULLIF(mtime, 0), CAST(strftime('%s', updated_at) AS INTEGER))               AS INTEGER) AS mtime_epoch          FROM files_metadata WHERE user_id = ",
    );
    qb.push_bind(user_id);
    if q.favorite_only {
        qb.push(" AND favorite = 1");
    }
    if let Some(file_id) = q.file_id {
        qb.push(" AND file_id = ").push_bind(file_id);
    } else {
        if let Some(base) = &q.base
            && !base.is_empty()
        {
            if q.depth_zero || q.max_depth == Some(0) {
                qb.push(" AND rel_path = ").push_bind(base.as_str());
            } else {
                qb.push(" AND (rel_path = ").push_bind(base.as_str());
                qb.push(" OR rel_path LIKE ")
                    .push_bind(format!("{}/%", escape_like(base)));
                qb.push(" ESCAPE '\\')");

                if let Some(max_depth) = q.max_depth {
                    // To implement depth in SQLite without recursive CTEs:
                    // The depth of a path is the number of '/' characters.
                    // Relative depth = (slashes in rel_path) - (slashes in base).
                    qb.push(" AND (")
                        .push("(length(rel_path) - length(replace(rel_path, '/', ''))) - ")
                        .push("(length(")
                        .push_bind(base.as_str())
                        .push(") - length(replace(")
                        .push_bind(base.as_str())
                        .push(",'/', ''))) <= ")
                        .push_bind(max_depth);
                    qb.push(")");
                }
            }
        }
        if let Some(term) = &q.term {
            qb.push(" AND rel_path LIKE ")
                .push_bind(format!("%{}%", escape_like(term)));
            qb.push(" ESCAPE '\\'");
        }
        if !q.mime_prefixes.is_empty() {
            qb.push(" AND (");
            for (i, prefix) in q.mime_prefixes.iter().enumerate() {
                if i > 0 {
                    qb.push(" OR ");
                }
                qb.push("mime_type LIKE ")
                    .push_bind(format!("{}%", escape_like(prefix)))
                    .push(" ESCAPE '\\'");
            }
            qb.push(")");
        }
        if let Some((after, inclusive)) = &q.updated_after {
            // `mtime` is epoch seconds; rows indexed before it existed
            // (mtime = 0) fall back to the `updated_at` stamp.
            let cmp = if *inclusive { ">=" } else { ">" };
            qb.push(
                " AND COALESCE(NULLIF(mtime, 0), CAST(strftime('%s', updated_at) AS INTEGER)) ",
            )
            .push(cmp)
            .push(" ")
            .push_bind(after);
        }
        if let Some((before, inclusive)) = &q.updated_before {
            let cmp = if *inclusive { "<=" } else { "<" };
            qb.push(
                " AND COALESCE(NULLIF(mtime, 0), CAST(strftime('%s', updated_at) AS INTEGER)) ",
            )
            .push(cmp)
            .push(" ")
            .push_bind(before);
        }
    }
    // Newest-first by filesystem mtime (the file's real date — the same
    // expression the date bounds above filter on) with a stable
    // tie-breaker so X-NC-Paginate offset paging cannot repeat or skip
    // rows. Ordering by the index stamp instead would reshuffle the
    // timeline on every re-index (RC-1).
    qb.push(
        " ORDER BY COALESCE(NULLIF(mtime, 0), CAST(strftime('%s', updated_at) AS INTEGER)) DESC, file_id DESC LIMIT ",
    )
    .push_bind(limit);
    qb.push(" OFFSET ").push_bind(q.offset.max(0));
    Ok(qb.build_query_as::<SearchHit>().fetch_all(pool).await?)
}

/// Parse a `d:lt`/`d:gt` date literal (RFC 3339, e.g.
/// `2021-01-01T00:00:00+01:00`) to epoch seconds.
fn date_literal_to_epoch(lit: &str) -> Option<i64> {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(lit.trim()) {
        return Some(dt.timestamp());
    }
    chrono::NaiveDateTime::parse_from_str(lit.trim(), "%Y-%m-%dT%H:%M:%SZ")
        .ok()
        .map(|dt| dt.and_utc().timestamp())
}

/// Escape `%`, `_` and `\` so a literal term matches literally in `LIKE`.
/// Shared with the WebDAV storage subtree clauses (S-1/C-9): folder names
/// containing `%`/`_` must not match sibling folders through the wildcards.
pub(crate) fn escape_like(term: &str) -> String {
    term.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// Extract the subtree base from a `d:scope/d:href` value such as
/// `/remote.php/dav/files/<user>/Photos` or `/files/<user>`.
/// Returns `""` for the user root or when the user segment isn't found.
fn scope_base(href: &str, username: &str) -> String {
    let decoded = storage::percent_decode(href);
    let segments: Vec<&str> = decoded
        .trim_start_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    for i in 0..segments.len() {
        if segments[i] == username {
            return segments[i + 1..].join("/");
        }
    }
    String::new()
}

struct ParsedRequest {
    kind: &'static str,
    scope_href: Option<String>,
    depth: Option<String>,
    /// All `d:where` comparisons: `(operator, property, literal)` with
    /// operator one of `like`/`eq`/`lt`/`lte`/`gt`/`gte`. Nested
    /// `d:and`/`d:or` are flattened; `handle` ORs same-kind conditions.
    conditions: Vec<(String, String, String)>,
    pattern: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
    favorite: Option<String>,
    systemtag: bool,
}

/// Parse one request body. Unknown root elements and unparseable integers
/// answer 400; a parse failure is never a 500.
fn parse_request(body: &[u8]) -> Result<ParsedRequest, AppError> {
    if body.trim_ascii().is_empty() {
        return Err(AppError::BadRequest("empty search body".to_string()));
    }
    let mut reader = Reader::from_reader(std::io::Cursor::new(body));
    reader.config_mut().trim_text(true);
    // NextcloudKit's media-search template leaves the inner property
    // element unclosed (`<d:prop><d:getlastmodified></d:prop>`), which
    // quick-xml's end-name check would reject outright. Accept
    // mismatched end tags; the End handler below pops until it finds
    // the matching element.
    reader.config_mut().check_end_names = false;
    let mut buf: Vec<u8> = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut kind: Option<&'static str> = None;
    // Enclosing comparison operator
    // (`like`/`eq`/`lt`/`lte`/`gt`/`gte`), if any.
    let mut current_op: Option<String> = None;
    // Property named by the most recent `<d:prop>` inside the
    // enclosing comparison.
    let mut current_prop: Option<String> = None;
    let mut parsed = ParsedRequest {
        kind: "",
        scope_href: None,
        depth: None,
        conditions: Vec::new(),
        pattern: None,
        limit: None,
        offset: None,
        favorite: None,
        systemtag: false,
    };
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = local_name(e.name());
                if stack.is_empty() {
                    kind = Some(classify_root(&local)?);
                }
                if matches!(local.as_str(), "like" | "eq" | "lt" | "lte" | "gt" | "gte") {
                    current_op = Some(local.clone());
                    current_prop = None;
                }
                if stack.last().is_some_and(|s| s == "prop") {
                    current_prop = Some(local.clone());
                }
                stack.push(local);
            }
            Ok(Event::Empty(e)) => {
                let local = local_name(e.name());
                if stack.is_empty() {
                    kind = Some(classify_root(&local)?);
                } else if stack.last().is_some_and(|s| s == "prop") {
                    current_prop = Some(local);
                }
            }
            Ok(Event::End(e)) => {
                let local = local_name(e.name());
                // NextcloudKit's media-search template emits
                // `<d:prop><d:getlastmodified></d:prop>` — the inner
                // element is never closed. Pop until the matching
                // element is popped so the following `<d:literal>` is
                // still attributed to its comparison instead of being
                // silently dropped (which made date-bounded paging
                // return the same first page forever).
                while let Some(top) = stack.pop() {
                    if top == local {
                        break;
                    }
                }
                if current_op.as_deref() == Some(local.as_str()) {
                    current_op = None;
                    current_prop = None;
                }
            }
            Ok(Event::Text(e)) => {
                let text = e.xml10_content().trim().to_string();
                if text.is_empty() {
                    continue;
                }
                let top = stack.last().map(String::as_str).unwrap_or_default();
                let in_scope = stack.iter().any(|s| s == "scope");
                let in_where = stack.iter().any(|s| s == "where");
                match top {
                    "href" if in_scope => parsed.scope_href = Some(text),
                    "depth" if in_scope => parsed.depth = Some(text),
                    "literal" if in_where => {
                        if let (Some(op), Some(prop)) = (&current_op, &current_prop) {
                            parsed.conditions.push((op.clone(), prop.clone(), text));
                        }
                    }
                    "pattern" => parsed.pattern = Some(text),
                    "limit" | "nresults" => parsed.limit = text.parse().ok(),
                    "offset" => parsed.offset = text.parse().ok(),
                    "favorite" => parsed.favorite = Some(text),
                    "systemtag" => parsed.systemtag = true,
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => return Err(AppError::BadRequest(format!("malformed XML: {err}"))),
            _ => {}
        }
    }
    parsed.kind = kind.unwrap_or("search");
    Ok(parsed)
}

/// Classify the root element of a search request body.
fn classify_root(local: &str) -> Result<&'static str, AppError> {
    match local {
        "searchrequest" => Ok("search"),
        "search-files" => Ok("search-files"),
        "filter-files" => Ok("filter-files"),
        other => Err(AppError::BadRequest(format!(
            "unsupported search request: <{other}>"
        ))),
    }
}

/// Local name of a qualified element (`d:href` → `href`).
fn local_name(name: quick_xml::name::QName) -> String {
    name.local_name().into_inner().to_string()
}

/// Handle a `SEARCH` or `REPORT` request.
pub(crate) async fn handle(
    pool: &sqlx::SqlitePool,
    user: &UserRow,
    username: &str,
    headers: &actix_web::http::header::HeaderMap,
    body: &[u8],
    instance_id: &str,
) -> Result<HttpResponse, AppError> {
    let parsed = parse_request(body)?;
    tracing::debug!(
        kind = parsed.kind,
        conditions = ?parsed.conditions,
        pattern = ?parsed.pattern,
        scope = ?parsed.scope_href,
        depth = ?parsed.depth,
        favorite = ?parsed.favorite,
        body_len = body.len(),
        "search request parsed"
    );
    // `X-NC-Paginate` paging (NextcloudKit media backfill): the client
    // sends `X-NC-Paginate: true` + `X-NC-Paginate-Count` /
    // `X-NC-Paginate-Offset` and continues while the response carries
    // `X-NC-Paginate: true` + `X-NC-Paginate-Token`. The token is
    // opaque to the client; the next offset is used as the token.
    let paginate = headers
        .get("x-nc-paginate")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let header_int = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<i64>().ok())
    };
    let paginate_offset = header_int("x-nc-paginate-offset").unwrap_or(0).max(0);
    let paginate_count = header_int("x-nc-paginate-count").unwrap_or(0);
    let mut hits = match parsed.kind {
        "search" => {
            // `d:eq` on `oc:fileid` — a single file by id.
            let file_id = parsed.conditions.iter().find_map(|(op, prop, lit)| {
                (op == "eq" && prop == "fileid")
                    .then(|| lit.parse::<i64>().ok())
                    .flatten()
            });
            // `d:eq` on `oc:id` — the canonical `{file_id:08}{instance_id}`
            // (or the legacy bare-number shape from pre-canonical client
            // caches). Without this branch the condition was ignored and
            // the whole tree came back instead of the single file — the
            // reverse-sync loop behind the iOS "try again later" banner.
            // Parse the numeric prefix; require the suffix to be empty or
            // this instance's id (FROM_GOOGLE.md 2026-12-27).
            let oc_id_eq = parsed
                .conditions
                .iter()
                .find(|(op, prop, _)| op == "eq" && prop == "id");
            let file_id = file_id.or_else(|| {
                oc_id_eq.and_then(|(_, _, lit)| {
                    let digits: String = lit.chars().take_while(char::is_ascii_digit).collect();
                    let suffix = &lit[digits.len()..];
                    let resolvable =
                        !digits.is_empty() && (suffix.is_empty() || suffix == instance_id);
                    resolvable.then(|| digits.parse::<i64>().ok()).flatten()
                })
            });
            if let Some(file_id) = file_id {
                query_files(
                    pool,
                    &user.id,
                    &FileQuery {
                        file_id: Some(file_id),
                        limit: 1,
                        ..Default::default()
                    },
                )
                .await?
            } else if oc_id_eq.is_some() {
                // An `oc:id` this instance cannot resolve (foreign
                // instance, sentinel, garbage): match nothing rather than
                // ignoring the filter and returning the whole tree.
                Vec::new()
            } else {
                let base = parsed
                    .scope_href
                    .as_deref()
                    .map(|h| scope_base(h, username))
                    .unwrap_or_default();
                // `d:like` on `d:displayname` — filename substring search.
                let term = parsed
                    .conditions
                    .iter()
                    .find(|(op, prop, _)| op == "like" && prop == "displayname")
                    .map(|(_, _, lit)| lit.trim_matches('%').to_string());
                // `d:like` on `d:getcontenttype` (media search) plus
                // `d:gt`/`d:gte`/`d:lt`/`d:lte` date bounds, flattened
                // from `d:and`/`d:or`.
                let mime_prefixes: Vec<String> = parsed
                    .conditions
                    .iter()
                    .filter(|(op, prop, _)| op == "like" && prop == "getcontenttype")
                    .map(|(_, _, lit)| lit.replace('*', "%").trim_end_matches('%').to_string())
                    .collect();
                // Convert the client's RFC 3339 literal to epoch
                // seconds: `updated_at` stamps are UTC, so a naive
                // string comparison against `+01:00`-style literals
                // would bound on the wrong instant. `d:gte`/`d:lte`
                // (the iOS media search's universal bounds and its
                // "older media" cursor) are inclusive comparisons.
                let date_bound = |ops: [&str; 2]| -> Option<(i64, bool)> {
                    for op in ops {
                        if let Some((_, _, lit)) =
                            parsed.conditions.iter().find(|(o, _, _)| o.as_str() == op)
                        {
                            let inclusive = op == "gte" || op == "lte";
                            return Some((date_literal_to_epoch(lit)?, inclusive));
                        }
                    }
                    None
                };
                let updated_after = date_bound(["gte", "gt"]);
                let updated_before = date_bound(["lte", "lt"]);
                // Paginate: the page size is the LARGER of the
                // X-NC-Paginate-Count header and the body's d:nresults.
                // The iOS client sends both (Count: 200, nresults: 1000
                // or 300) but never returns X-NC-Paginate-Token — it
                // pages the timeline with a date cursor in the request
                // body — so honouring only the header's 200 forced ~47
                // round trips for a 9,318-file library where ~10
                // suffice. Fetch count+1 to detect a next page; the
                // token protocol is unchanged for clients that use it.
                let (limit, offset) = if paginate && paginate_count > 0 {
                    let count = paginate_count.max(parsed.limit.unwrap_or(paginate_count));
                    // Saturating: an X-NC-Paginate-Count at (or near)
                    // i64::MAX would otherwise overflow `count + 1` and
                    // panic the handler (S-3).
                    (count.saturating_add(1), paginate_offset)
                } else {
                    (
                        parsed.limit.unwrap_or(DEFAULT_LIMIT),
                        parsed.offset.unwrap_or(0),
                    )
                };
                query_files(
                    pool,
                    &user.id,
                    &FileQuery {
                        base: if base.is_empty() { None } else { Some(base) },
                        depth_zero: parsed.depth.as_deref() == Some("0"),
                        max_depth: parsed.depth.and_then(|d| d.parse::<i32>().ok()),
                        term,
                        mime_prefixes,
                        updated_after,
                        updated_before,
                        limit,
                        offset,
                        ..Default::default()
                    },
                )
                .await?
            }
        }
        "search-files" => {
            query_files(
                pool,
                &user.id,
                &FileQuery {
                    term: parsed.pattern,
                    limit: parsed.limit.unwrap_or(DEFAULT_LIMIT),
                    offset: parsed.offset.unwrap_or(0),
                    ..Default::default()
                },
            )
            .await?
        }
        // `oc:filter-files`: favorite rules read the CS2 `favorite`
        // column; system tags do not exist and match nothing.
        "filter-files" => {
            if parsed.favorite.as_deref() == Some("1") {
                query_files(
                    pool,
                    &user.id,
                    &FileQuery {
                        favorite_only: true,
                        limit: parsed.limit.unwrap_or(DEFAULT_LIMIT),
                        ..Default::default()
                    },
                )
                .await?
            } else {
                let _ = parsed.systemtag;
                Vec::new()
            }
        }
        _ => Vec::new(),
    };
    tracing::debug!(hits = hits.len(), "search query complete");
    // Live-photo sidecars (`nc:metadata-files-live-photo`): image hits
    // with a same-stem sibling video (iPhone live photos).
    let live_photos = live_photo_sidecars(pool, &user.id, &hits).await;
    let (mut builder, mut xml) =
        render_multistatus(&user.username, &hits, &live_photos, instance_id);
    if paginate && paginate_count > 0 {
        // Truncate to the SAME effective page size the query fetched
        // (max of the X-NC-Paginate-Count header and d:nresults) so the
        // token offset arithmetic stays consistent with the limit
        // selection above.
        let count = paginate_count.max(parsed.limit.unwrap_or(paginate_count));
        if hits.len() > count as usize {
            // A (count + 1)th row proves another page exists.
            hits.truncate(count as usize);
            let (_, x) = render_multistatus(&user.username, &hits, &live_photos, instance_id);
            xml = x;
            let next_offset = paginate_offset.saturating_add(count);
            builder.insert_header(("X-NC-Paginate", "true"));
            builder.insert_header(("X-NC-Paginate-Token", next_offset.to_string()));
        }
    }
    Ok(builder.body(xml))
}

/// Render search hits as a `207 Multi-Status` from index rows only.
/// `live_photos` maps `file_id` to a live-photo sidecar filename.
fn render_multistatus(
    username: &str,
    hits: &[SearchHit],
    live_photos: &std::collections::HashMap<i64, String>,
    instance_id: &str,
) -> (actix_web::HttpResponseBuilder, String) {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\" ?>\n<d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\" xmlns:nc=\"http://nextcloud.org/ns\">\n",
    );
    for hit in hits {
        let href = format!(
            "/remote.php/dav/files/{username}/{}",
            hit.rel_path
                .split('/')
                .map(storage::percent_encode_segment)
                .collect::<Vec<_>>()
                .join("/")
        );
        let name = hit.rel_path.rsplit('/').next().unwrap_or(&hit.rel_path);
        let resourcetype = if hit.is_dir {
            "<d:resourcetype><d:collection/></d:resourcetype>"
        } else {
            "<d:resourcetype/>"
        };
        let perms = if hit.is_dir { "RGDNVCK" } else { "RGDNVW" };
        // The file's real date (filesystem mtime), not the index-write
        // stamp: a library re-indexed today must not make every photo
        // look like it was taken today (RC-1).
        let last_modified = http_date_from_epoch(hit.mtime_epoch);
        // Media properties the iOS Photos section needs: the grid only
        // lists rows with `nc:has-preview` = 1 (images, videos and audio
        // with cover art — the thumbnail endpoint renders the first two),
        // `nc:upload_time` carries the server-side index-write stamp
        // (Nextcloud semantics: when it appeared on this server), and
        // `nc:metadata-files-live-photo` marks HEIC/JPG live photos.
        let media_props = if hit.is_dir {
            String::new()
        } else {
            let has_preview = if hit.mime_type.starts_with("image/")
                || hit.mime_type.starts_with("video/")
                || hit.mime_type.starts_with("audio/")
            {
                1
            } else {
                0
            };
            let mut props = format!(
                "
             <nc:has-preview>{has_preview}</nc:has-preview>
                              <nc:upload_time>{}</nc:upload_time>",
                hit.indexed_epoch
            );
            if let Some(sidecar) = live_photos.get(&hit.file_id) {
                props.push_str(&format!(
                    "
             <nc:metadata-files-live-photo>{}</nc:metadata-files-live-photo>",
                    xml_escape(sidecar)
                ));
            }
            props
        };
        xml.push_str(&format!(
            "<d:response><d:href>{href}</d:href><d:propstat><d:prop>
                          {resourcetype}
                      <d:displayname>{name}</d:displayname>
                      <d:getlastmodified>{last_modified}</d:getlastmodified>
                      <d:getcontentlength>{size}</d:getcontentlength>
                      <d:getcontenttype>{mime}</d:getcontenttype>
                      <d:getetag>{etag}</d:getetag>
                      <oc:permissions>{perms}</oc:permissions>
                      <oc:size>{size}</oc:size>
                      <oc:id>{oc_id}</oc:id>
                      <oc:fileid>{file_id}</oc:fileid>
                      <oc:favorite>{favorite}</oc:favorite>
                      <oc:owner-id>{owner}</oc:owner-id>
             {media_props}
                      </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
",
            name = xml_escape(name),
            size = hit.size_bytes,
            mime = xml_escape(&hit.mime_type),
            etag = xml_escape(&hit.etag),
            file_id = hit.file_id,
            oc_id = dav_oc_id(hit.file_id, instance_id),
            favorite = hit.favorite,
            owner = xml_escape(username),
            media_props = media_props,
        ));
    }
    xml.push_str("</d:multistatus>");
    let mut builder = HttpResponse::Ok();
    builder.status(actix_web::http::StatusCode::MULTI_STATUS);
    builder.content_type("application/xml; charset=utf-8");
    (builder, xml)
}

/// Map `file_id` → live-photo sidecar filename for image hits that have a
/// same-stem sibling video. An iPhone live photo is a still (HEIC/HEIF or
/// JPG/JPEG) plus a MOV video of the same name; the iOS client surfaces the
/// video via `nc:metadata-files-live-photo` and hides the MOV from the grid.
/// One batched query; lookup failures degrade to "no live photos".
async fn live_photo_sidecars(
    pool: &sqlx::SqlitePool,
    user_id: &str,
    hits: &[SearchHit],
) -> std::collections::HashMap<i64, String> {
    let mut out = std::collections::HashMap::new();
    let mut candidates: Vec<(i64, String)> = Vec::new();
    for hit in hits {
        if hit.is_dir {
            continue;
        }
        let lower = hit.rel_path.to_ascii_lowercase();
        let is_still = ["heic", "heif", "jpg", "jpeg"]
            .iter()
            .any(|ext| lower.ends_with(&format!(".{ext}")));
        if !is_still {
            continue;
        }
        let (dir, file) = match hit.rel_path.rsplit_once('/') {
            Some((d, f)) => (Some(d), f),
            None => (None, hit.rel_path.as_str()),
        };
        let Some((stem, _)) = file.rsplit_once('.') else {
            continue;
        };
        let cand = match dir {
            Some(d) => format!("{d}/{stem}.mov"),
            None => format!("{stem}.mov"),
        };
        candidates.push((hit.file_id, cand.to_ascii_lowercase()));
    }
    if candidates.is_empty() {
        return out;
    }
    let mut qb = sqlx::QueryBuilder::new("SELECT rel_path FROM files_metadata WHERE user_id = ");
    qb.push_bind(user_id);
    qb.push(" AND is_dir = 0 AND LOWER(rel_path) IN (");
    for (i, (_, cand)) in candidates.iter().enumerate() {
        if i > 0 {
            qb.push(", ");
        }
        qb.push_bind(cand);
    }
    qb.push(")");
    let siblings: Vec<(String,)> = match qb.build_query_as().fetch_all(pool).await {
        Ok(rows) => rows,
        Err(err) => {
            tracing::warn!(?err, "live-photo sidecar lookup failed");
            return out;
        }
    };
    // Lowercased rel_path → actual rel_path (first match wins), then map
    // each hit to the filename of its sidecar (clients want the bare name).
    let mut by_lower: std::collections::HashMap<String, String> =
        std::collections::HashMap::with_capacity(siblings.len());
    for (rel,) in &siblings {
        by_lower
            .entry(rel.to_ascii_lowercase())
            .or_insert_with(|| rel.clone());
    }
    for (file_id, cand) in candidates {
        if let Some(actual) = by_lower.get(&cand) {
            let name = actual.rsplit('/').next().unwrap_or(actual).to_string();
            out.insert(file_id, name);
        }
    }
    out
}

/// Epoch seconds → RFC 7231 HTTP date; out-of-range epochs fall back to
/// the Unix epoch (matches the `mtime = 0` "unknown" convention).
pub(crate) fn http_date_from_epoch(epoch: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(epoch, 0)
        .map(|dt| dt.format("%a, %d %b %Y %H:%M:%S GMT").to_string())
        .unwrap_or_else(|| "Thu, 01 Jan 1970 00:00:00 GMT".to_string())
}
