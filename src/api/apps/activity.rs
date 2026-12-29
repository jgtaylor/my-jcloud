//! D20 activity feed: the OCS v2 activity API NextcloudKit uses for its
//! activity tab and the per-file timeline. The events come from
//! `lifecycle_audit_log` — file-lifecycle rows written by
//! `crate::db::activity`; the user-lifecycle rows (ONBOARD/…) carry no
//! object identity and are filtered out with `object_type = 'files'`.
//!
//! Wire contract (from the real server + NextcloudKit):
//! - `GET .../api/v2/activity` — the global feed.
//! - `GET .../api/v2/activity/<filter>` — `all`, `self`, `by` (with a
//!   `user` query parameter), `files`, `files_favorites`, `files_sharing`.
//! - `GET .../api/v2/activity/filter` — per-file history via
//!   `object_type` + `object_id` query parameters.
//! - `GET .../api/v2/activity/filters` — the filter menu.
//! - `?since=<activity_id>` returns only OLDER items (id < since): the
//!   client scrolls back with the `X-Activity-Last-Given` header the
//!   server sets to the lowest id on the page.
//! - Empty feed is `200` with `"data": []` — never a 404.

use actix_web::{HttpRequest, HttpResponse, web};
use serde_json::{Value, json};

use crate::{
    api::ocs::ocs_response, auth::extractor::authenticate_dav, auth::users::UserRow,
    config::AppConfig, error::AppError,
};

/// The filter menu (served by `/filters`, honoured by the feed route).
const FILTERS: [(&str, &str); 6] = [
    ("all", "All activities"),
    ("self", "Activities by you"),
    ("by", "Activities by a specific user"),
    ("files", "File activities"),
    ("files_favorites", "Favorite file activities"),
    ("files_sharing", "File sharing activities"),
];

/// One `lifecycle_audit_log` row, as the feed query reads it.
#[derive(sqlx::FromRow)]
struct ActivityRow {
    id: i64,
    actor_username: String,
    action: String,
    created_at: String,
    object_id: Option<i64>,
    object_name: Option<String>,
}

/// One query parameter by name (case-insensitive key, empty value = absent).
fn query_param(req: &HttpRequest, name: &str) -> Option<String> {
    let query = req.uri().query()?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k.eq_ignore_ascii_case(name)
            && !v.is_empty()
        {
            return Some(v.to_string());
        }
    }
    None
}

/// `created_at` is `%Y-%m-%dT%H:%M:%SZ` (the `now_utc` format every
/// `*_at` column uses); the feed reports Unix seconds.
fn unix_ts(s: &str) -> i64 {
    chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%SZ")
        .map(|d| d.and_utc().timestamp())
        .unwrap_or(0)
}

/// Render one audit row as an activity item (the NextcloudKit schema:
/// `activity_id`, `timestamp`, `app`, `type`, `user`, `affecteduser`,
/// `subject`, `subject_rich`, `message`, `message_rich`, `icon`, `link`,
/// `object_type`, `object_id`, `metadata`, `previews`).
fn render_item(row: &ActivityRow, viewer: &UserRow, base_url: &str) -> Value {
    let own = row.actor_username == viewer.username;
    let name = row.object_name.as_deref().unwrap_or("");
    let basename = name.rsplit_once('/').map(|(_, b)| b).unwrap_or(name);
    let verb = match row.action.as_str() {
        "file_created" => "created",
        "file_changed" => "updated",
        "file_deleted" => "deleted",
        "file_renamed" => "renamed",
        "file_restored" => "restored",
        "file_shared" => "shared",
        other => other,
    };
    let subject = if own {
        format!("You {verb} {basename}")
    } else {
        format!("{} {verb} {basename}", row.actor_username)
    };
    let file_rich = json!({
        "type": "file",
        "id": row.object_id.unwrap_or(0),
        "name": basename,
        "path": format!("/{name}"),
    });
    json!({
        "activity_id": row.id,
        "timestamp": unix_ts(&row.created_at),
        "app": "files",
        "type": row.action,
        "user": row.actor_username,
        "affecteduser": row.actor_username,
        "subject": subject,
        "subject_rich": json!([subject, { "file1": file_rich }]),
        "message": "",
        "message_rich": json!(["", {}]),
        "icon": base_url,
        "link": format!("{base_url}/files"),
        "object_type": "files",
        "object_id": row.object_id,
        "metadata": json!({ "file": basename, "path": format!("/{name}") }),
        "previews": [],
    })
}

/// `GET /ocs/v2.php/apps/activity/api/v2/activity/filters` — the filter
/// menu NextcloudKit renders above the feed.
pub async fn filters(req: HttpRequest, config: web::Data<AppConfig>) -> HttpResponse {
    let data: Vec<Value> = FILTERS
        .iter()
        .map(|(id, name)| json!({ "id": id, "icon": config.server.external_url, "name": name }))
        .collect();
    ocs_response(&req, "", &Value::Array(data), false)
}

/// Resource path prefix the route(s) register under.
const ACTIVITY_PREFIX: &str = "/ocs/v2.php/apps/activity/api/v2/activity";

/// `GET /ocs/v2.php/apps/activity/api/v2/activity/<tail>` — the feed.
/// `tail` is one of the filter names, `filter` (per-file history via query
/// parameters), or empty (the global feed, served by the bare-path route).
///
/// The tail is derived from the request URI rather than a path capture:
/// actix keeps the literal `/` before `{tail:.*}`, so a capture cannot
/// match the bare `/activity` path — deriving it serves both routes from
/// one handler.
pub async fn list(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> Result<HttpResponse, AppError> {
    let user = authenticate_dav(&req, pool.get_ref(), &config).await?;
    let tail = req
        .uri()
        .path()
        .strip_prefix(ACTIVITY_PREFIX)
        .unwrap_or("")
        .trim_start_matches('/')
        .to_string();
    if tail == "filters" {
        return Ok(filters(req, config).await);
    }

    // `?since=<id>`: only items older than the given activity id — the
    // client scrolls back with the X-Activity-Last-Given value.
    let since: Option<i64> = query_param(&req, "since").and_then(|v| v.parse().ok());
    // Default page size 50, clamped to [1, 200] (the real server pages at
    // 50 and NextcloudKit never asks for more).
    let limit: i64 = query_param(&req, "limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(50)
        .clamp(1, 200);
    let sort = match query_param(&req, "sort").as_deref() {
        Some("asc") => "ASC",
        _ => "DESC",
    };

    let mut qb = sqlx::QueryBuilder::new(
        "SELECT id, actor_username, action, created_at, object_id, object_name \
         FROM lifecycle_audit_log WHERE object_type = 'files'",
    );
    match tail.as_str() {
        "" | "all" | "files" => {}
        "self" => {
            qb.push(" AND actor_username = ");
            qb.push_bind(user.username.clone());
        }
        "files_favorites" => {
            qb.push(" AND object_id IN (SELECT file_id FROM files_metadata WHERE user_id = ");
            qb.push_bind(user.id.clone());
            qb.push(" AND favorite = 1)");
        }
        "files_sharing" => {
            qb.push(" AND action = 'file_shared'");
        }
        "by" => {
            // Nextcloud's `by` filter scopes to one user; without the
            // parameter it degrades to the viewer's own activities.
            match query_param(&req, "user") {
                Some(u) => {
                    qb.push(" AND actor_username = ");
                    qb.push_bind(u);
                }
                None => {
                    qb.push(" AND actor_username = ");
                    qb.push_bind(user.username.clone());
                }
            }
        }
        "filter" => {
            // Per-file history (`object_type` + `object_id`). Only
            // `files` objects exist here; any other type matches nothing.
            let object_id: Option<i64> =
                query_param(&req, "object_id").and_then(|v| v.parse().ok());
            let Some(object_id) = object_id else {
                return Err(AppError::BadRequest(
                    "'object_id' is required for the per-file activity filter".into(),
                ));
            };
            qb.push(" AND object_id = ");
            qb.push_bind(object_id);
            match query_param(&req, "object_type").as_deref() {
                None | Some("files") => {}
                Some(other) => {
                    qb.push(" AND object_type = ");
                    qb.push_bind(other.to_string());
                }
            }
        }
        other => {
            return Err(AppError::NotFound(format!(
                "unknown activity filter '{other}'"
            )));
        }
    }
    if let Some(since) = since {
        qb.push(" AND id < ");
        qb.push_bind(since);
    }
    qb.push(" ORDER BY id ");
    qb.push(sort);
    qb.push(" LIMIT ");
    qb.push_bind(limit);

    let rows: Vec<ActivityRow> = qb
        .build_query_as::<ActivityRow>()
        .fetch_all(pool.get_ref())
        .await?;
    let base_url = config.server.external_url.clone();
    let items: Vec<Value> = rows
        .iter()
        .map(|row| render_item(row, &user, &base_url))
        .collect();

    let mut response = ocs_response(&req, "", &Value::Array(items), false);
    // The client passes this back as `?since=` when scrolling older
    // history; it is the LOWEST activity id on the returned page.
    if let Some(last) = rows.iter().map(|row| row.id).min()
        && let Ok(value) = actix_web::http::header::HeaderValue::from_str(&last.to_string())
    {
        response.headers_mut().insert(
            actix_web::http::header::HeaderName::from_static("x-activity-last-given"),
            value,
        );
    }
    Ok(response)
}
