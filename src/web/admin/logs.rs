//! Traffic / attack / login analytics (plan task B4).
//!
//! Queries `http_access_log` and `auth_events` (migration 0011) and renders
//! `/admin/logs`: KPI cards, a traffic-class breakdown, attack-tag and
//! offending-IP breakdowns, a login-analysis panel, an HTMX filter bar over
//! the request table, and CSV/JSON export. Every route is admin-only via
//! [`super::require_admin`]; `src/main.rs` binds them through
//! `crate::web::admin::logs::*`.
use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use askama::Template;

use crate::{
    config::AppConfig,
    error::AppError,
    telemetry::external_logs,
    web::{PageContext, render, ui_auth_error},
};

use super::require_admin;

/// Rows fetched for the table fragment / breakdowns / export.
///
/// All dashboard numbers are computed over the newest ≤ this many matching
/// rows in the window (recorded decision); the window filter (default 24 h)
/// bounds the set in practice, and the pruner caps the table at 250k rows.
const EXPORT_CAP: i64 = 10_000;

/// Rows per page in the HTMX table fragment.
const PAGE_SIZE: i64 = 50;

/// Query parameters for the logs dashboard, table fragment and export.
///
/// Every field is optional; defaults match the unfiltered dashboard.
#[derive(serde::Deserialize)]
pub struct LogsFilter {
    /// `in_app` (default), `external`, or `combined`.
    #[serde(default)]
    pub source: Option<String>,
    /// `1h`, `24h` (default), `7d`, `30d`.
    #[serde(default)]
    pub window: Option<String>,
    /// Exact traffic-class match.
    #[serde(default)]
    pub class: Option<String>,
    /// Exact attack-tag match.
    #[serde(default)]
    pub tag: Option<String>,
    /// `2xx`/`3xx`/`4xx`/`5xx` family or an exact status code.
    #[serde(default)]
    pub status: Option<String>,
    /// Substring match against IP or path.
    #[serde(default)]
    pub q: Option<String>,
    /// 1-based page for the table fragment.
    #[serde(default)]
    pub page: Option<u32>,
    /// Export format: `csv` (default) or `json`.
    #[serde(default)]
    pub format: Option<String>,
}

/// One rendered request row (in-app telemetry or external proxy log).
#[derive(Clone, serde::Serialize)]
struct LogRow {
    ts: String,
    ip: String,
    method: String,
    path: String,
    status: i64,
    latency_ms: i64,
    bytes_sent: i64,
    user_agent: String,
    username: String,
    traffic_class: String,
    attack_tag: String,
    /// `in-app` or `proxy`.
    source: &'static str,
}

/// Normalised filter values shared by every query path.
struct Filter {
    source: String,
    window: String,
    class: String,
    tag: String,
    status: String,
    q: String,
    page: u32,
}

impl Filter {
    fn new(f: &LogsFilter) -> Filter {
        Filter {
            source: f.source.as_deref().unwrap_or("in_app").to_string(),
            window: f.window.as_deref().unwrap_or("24h").to_string(),
            class: f.class.clone().unwrap_or_default(),
            tag: f.tag.clone().unwrap_or_default(),
            status: f.status.clone().unwrap_or_default(),
            q: f.q.clone().unwrap_or_default(),
            page: f.page.unwrap_or(1).max(1),
        }
    }

    /// Timestamp lower bound for the selected window (ISO-8601 sorts
    /// lexicographically, so string comparison against `ts` is exact).
    fn cutoff(&self) -> String {
        let dur = match self.window.as_str() {
            "1h" => chrono::Duration::hours(1),
            "7d" => chrono::Duration::days(7),
            "30d" => chrono::Duration::days(30),
            _ => chrono::Duration::hours(24),
        };
        (chrono::Utc::now() - dur)
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string()
    }

    /// WHERE fragment + ordered binds for `http_access_log` queries.
    fn where_sql(&self, cutoff: &str) -> (String, Vec<String>) {
        let mut sql = String::from("ts >= ?");
        let mut binds = vec![cutoff.to_string()];
        if !self.class.is_empty() {
            sql.push_str(" AND traffic_class = ?");
            binds.push(self.class.clone());
        }
        if !self.tag.is_empty() {
            sql.push_str(" AND attack_tag = ?");
            binds.push(self.tag.clone());
        }
        match self.status.as_str() {
            "2xx" => sql.push_str(" AND status >= 200 AND status < 300"),
            "3xx" => sql.push_str(" AND status >= 300 AND status < 400"),
            "4xx" => sql.push_str(" AND status >= 400 AND status < 500"),
            "5xx" => sql.push_str(" AND status >= 500"),
            other if !other.is_empty() => {
                if let Ok(code) = other.parse::<i64>() {
                    sql.push_str(" AND status = ?");
                    binds.push(code.to_string());
                }
            }
            _ => {}
        }
        if !self.q.is_empty() {
            let escaped = self
                .q
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            sql.push_str(" AND (ip LIKE ? ESCAPE '\\' OR path LIKE ? ESCAPE '\\')");
            binds.push(format!("%{escaped}%"));
            binds.push(format!("%{escaped}%"));
        }
        (sql, binds)
    }

    /// In-memory predicate for external records, mirroring [`where_sql`].
    fn matches(&self, row: &LogRow) -> bool {
        if !self.class.is_empty() && row.traffic_class != self.class {
            return false;
        }
        if !self.tag.is_empty() && row.attack_tag != self.tag {
            return false;
        }
        if !self.status.is_empty() {
            let ok = match self.status.as_str() {
                "2xx" => (200..300).contains(&row.status),
                "3xx" => (300..400).contains(&row.status),
                "4xx" => (400..500).contains(&row.status),
                "5xx" => row.status >= 500,
                other => match other.parse::<i64>() {
                    Ok(code) => code == row.status,
                    Err(_) => true,
                },
            };
            if !ok {
                return false;
            }
        }
        if !self.q.is_empty() {
            let needle = self.q.to_lowercase();
            if !row.ip.to_lowercase().contains(&needle)
                && !row.path.to_lowercase().contains(&needle)
            {
                return false;
            }
        }
        true
    }
}

/// Aggregate counters for the KPI cards.
struct Kpis {
    total: i64,
    bad: i64,
    good_pct: i64,
    attacks: i64,
    c4: i64,
    c5: i64,
    auth_failures: i64,
}

/// Traffic-class → count pair.
struct ClassCount {
    traffic_class: String,
    count: i64,
}

/// Attack-tag → count pair.
struct TagCount {
    attack_tag: String,
    count: i64,
}

/// Offending IP → (hits, attacks) row.
struct IpCount {
    ip: String,
    hits: i64,
    attacks: i64,
}

/// Login-analysis panel data.
struct LoginAnalysis {
    /// (channel, outcome, count) triples.
    outcomes: Vec<(String, String, i64)>,
    /// Top failed usernames: (username, count).
    top_users: Vec<(String, i64)>,
    /// Top failing IPs: (ip, count).
    top_ips: Vec<(String, i64)>,
    /// Recent auth events: (ts, ip, username, channel, outcome).
    recent: Vec<(String, String, String, String, String)>,
}

#[derive(Template)]
#[template(path = "admin_logs.html")]
struct AdminLogsTemplate {
    /// Shared chrome (identity + nav + quota widget) rendered by `base.html`.
    page: PageContext,
    /// Active admin tab for `partials/_admin_nav.html`.
    admin_tab: &'static str,
    /// KPI card values.
    kpis: Kpis,
    /// Traffic-class breakdown (count desc).
    classes: Vec<ClassCount>,
    /// Attack-tag breakdown (count desc).
    tags: Vec<TagCount>,
    /// Top offending IPs by attack count.
    top_ips: Vec<IpCount>,
    /// Login-analysis panel data.
    login: LoginAnalysis,
    /// Echoed filter state (keeps form, table and export links consistent).
    source: String,
    window: String,
    class: String,
    tag: String,
    status: String,
    q: String,
    /// Degradation note from the external log reader (empty when fine).
    external_warning: String,
    /// Flash message carrying the degraded-load error text (empty when fine).
    message: String,
    /// Switches the `#logs-message` banner to its error variant.
    message_error: bool,
}

#[derive(Template)]
#[template(path = "partials/_admin_logs_table.html")]
struct LogsTableTemplate {
    /// One page of request rows (newest first).
    rows: Vec<LogRow>,
    /// Current 1-based page.
    page: i64,
    /// Total pages (≥ 1).
    page_count: i64,
    /// Matched-row count for the caption.
    matched: i64,
    /// Echoed filter state for the pagination links.
    source: String,
    window: String,
    class: String,
    tag: String,
    status: String,
    q: String,
    /// Error text when the row query degraded (empty when fine).
    message: String,
    /// Marks `message` as an error for the in-fragment banner.
    message_error: bool,
}

/// Read + classify the external proxy log, applying the in-memory filters.
async fn load_external_rows(f: &Filter, config: &AppConfig) -> Result<Vec<LogRow>, AppError> {
    let path = config.admin_logs.external_log_path.trim();
    if path.is_empty() {
        return Ok(Vec::new());
    }
    let page =
        external_logs::read_external_logs(path, &config.admin_logs.external_log_format).await;
    let cutoff = f.cutoff();
    Ok(page
        .records
        .into_iter()
        .filter(|r| r.ts.as_str() >= cutoff.as_str())
        .map(|r| LogRow {
            ts: r.ts,
            ip: r.ip,
            method: r.method,
            path: r.uri,
            status: r.status as i64,
            latency_ms: 0,
            bytes_sent: r.bytes_sent,
            user_agent: r.user_agent,
            username: String::new(),
            traffic_class: r.classification.traffic_class.to_string(),
            attack_tag: r.classification.attack_tag.unwrap_or("").to_string(),
            source: "proxy",
        })
        .filter(|row| f.matches(row))
        .collect())
}

/// Collect request rows for the selected source, newest first, ≤ [`EXPORT_CAP`].
///
/// - `in_app`: one SQL query against `http_access_log` (indexed by `ts`).
/// - `external`: the external reader's records (already capped), filtered
///   in memory.
/// - `combined`: both, merged and sorted in memory.
async fn load_rows(
    f: &Filter,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
) -> Result<Vec<LogRow>, AppError> {
    let mut rows: Vec<LogRow> = Vec::new();
    if f.source != "external" {
        let cutoff = f.cutoff();
        let (where_sql, binds) = f.where_sql(&cutoff);
        let sql = format!(
            "SELECT ts, ip, method, path, status, latency_ms, bytes_sent, user_agent, \
             COALESCE(username, '') AS username, traffic_class, \
             COALESCE(attack_tag, '') AS attack_tag \
             FROM http_access_log WHERE {where_sql} \
             ORDER BY ts DESC, id DESC LIMIT {EXPORT_CAP}"
        );
        let mut query = sqlx::query_as::<
            _,
            (
                String,
                String,
                String,
                String,
                i64,
                i64,
                i64,
                String,
                String,
                String,
                String,
            ),
        >(sqlx::AssertSqlSafe(sql));
        for b in &binds {
            query = query.bind(b.as_str());
        }
        let fetched = query.fetch_all(pool).await?;
        rows.extend(fetched.into_iter().map(|t| LogRow {
            ts: t.0,
            ip: t.1,
            method: t.2,
            path: t.3,
            status: t.4,
            latency_ms: t.5,
            bytes_sent: t.6,
            user_agent: t.7,
            username: t.8,
            traffic_class: t.9,
            attack_tag: t.10,
            source: "in-app",
        }));
    }
    if f.source != "in_app" {
        rows.extend(load_external_rows(f, config).await?);
    }
    rows.sort_by(|a, b| b.ts.cmp(&a.ts));
    rows.truncate(EXPORT_CAP as usize);
    Ok(rows)
}

/// KPI + breakdown aggregation over one row set (single consistent path).
fn aggregate(rows: &[LogRow]) -> (Kpis, Vec<ClassCount>, Vec<TagCount>, Vec<IpCount>) {
    let total = rows.len() as i64;
    let good = rows
        .iter()
        .filter(|r| r.status < 400 && r.attack_tag.is_empty())
        .count() as i64;
    let attacks = rows.iter().filter(|r| !r.attack_tag.is_empty()).count() as i64;
    let c4 = rows
        .iter()
        .filter(|r| (400..500).contains(&r.status))
        .count() as i64;
    let c5 = rows.iter().filter(|r| r.status >= 500).count() as i64;

    let mut classes: std::collections::BTreeMap<&str, i64> = std::collections::BTreeMap::new();
    let mut tags: std::collections::BTreeMap<&str, i64> = std::collections::BTreeMap::new();
    let mut ips: std::collections::BTreeMap<&str, (i64, i64)> = std::collections::BTreeMap::new();
    for r in rows {
        *classes.entry(r.traffic_class.as_str()).or_default() += 1;
        let e = ips.entry(r.ip.as_str()).or_default();
        e.0 += 1;
        if !r.attack_tag.is_empty() {
            *tags.entry(r.attack_tag.as_str()).or_default() += 1;
            e.1 += 1;
        }
    }

    let mut class_list: Vec<ClassCount> = classes
        .into_iter()
        .map(|(k, v)| ClassCount {
            traffic_class: k.to_string(),
            count: v,
        })
        .collect();
    class_list.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then(a.traffic_class.cmp(&b.traffic_class))
    });

    let mut tag_list: Vec<TagCount> = tags
        .into_iter()
        .map(|(k, v)| TagCount {
            attack_tag: k.to_string(),
            count: v,
        })
        .collect();
    tag_list.sort_by(|a, b| b.count.cmp(&a.count).then(a.attack_tag.cmp(&b.attack_tag)));

    let mut ip_list: Vec<IpCount> = ips
        .into_iter()
        .map(|(ip, (hits, atk))| IpCount {
            ip: ip.to_string(),
            hits,
            attacks: atk,
        })
        .collect();
    ip_list.sort_by(|a, b| b.attacks.cmp(&a.attacks).then(b.hits.cmp(&a.hits)));
    ip_list.truncate(10);

    (
        Kpis {
            total,
            bad: total - good,
            good_pct: if total > 0 {
                (good * 100).div_euclid(total)
            } else {
                0
            },
            attacks,
            c4,
            c5,
            auth_failures: 0, // filled by the caller from auth_events
        },
        class_list,
        tag_list,
        ip_list,
    )
}

/// Login-analysis panel: outcome counts by channel, top failed usernames and
/// IPs, and the recent auth-event feed.
async fn load_login_analysis(
    f: &Filter,
    pool: &sqlx::SqlitePool,
) -> Result<(LoginAnalysis, i64), AppError> {
    let cutoff = f.cutoff();
    let outcomes = sqlx::query_as::<_, (String, String, i64)>(
        "SELECT channel, outcome, COUNT(*) FROM auth_events WHERE ts >= ? \
         GROUP BY channel, outcome ORDER BY channel, outcome",
    )
    .bind(&cutoff)
    .fetch_all(pool)
    .await?;
    let top_users = sqlx::query_as::<_, (String, i64)>(
        "SELECT username, COUNT(*) AS c FROM auth_events WHERE ts >= ? AND outcome = 'failure' \
         AND username <> '' GROUP BY username ORDER BY c DESC LIMIT 5",
    )
    .bind(&cutoff)
    .fetch_all(pool)
    .await?;
    let top_ips = sqlx::query_as::<_, (String, i64)>(
        "SELECT ip, COUNT(*) AS c FROM auth_events WHERE ts >= ? AND outcome = 'failure' \
         GROUP BY ip ORDER BY c DESC LIMIT 5",
    )
    .bind(&cutoff)
    .fetch_all(pool)
    .await?;
    let recent = sqlx::query_as::<_, (String, String, String, String, String)>(
        "SELECT ts, ip, username, channel, outcome FROM auth_events WHERE ts >= ? \
         ORDER BY ts DESC, id DESC LIMIT 20",
    )
    .bind(&cutoff)
    .fetch_all(pool)
    .await?;
    let auth_failures: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM auth_events WHERE ts >= ? AND outcome = 'failure'",
    )
    .bind(&cutoff)
    .fetch_one(pool)
    .await?;
    Ok((
        LoginAnalysis {
            outcomes,
            top_users,
            top_ips,
            recent,
        },
        auth_failures,
    ))
}

/// `GET /admin/logs` — traffic & attack analytics dashboard.
pub async fn logs_page(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    filter: web::Query<LogsFilter>,
) -> HttpResponse {
    let admin = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(admin) => admin,
        Err(err) => return ui_auth_error(err, &req),
    };
    let f = Filter::new(&filter);
    // A failed query must not JSON-escape the dashboard (F-4 class): degrade
    // to zeroed panels and surface the error in the banner instead.
    let mut message = String::new();
    let mut message_error = false;
    let rows = match load_rows(&f, pool.get_ref(), &config).await {
        Ok(rows) => rows,
        Err(err) => {
            message = err.user_message();
            message_error = true;
            Vec::new()
        }
    };
    let (mut kpis, classes, tags, top_ips) = aggregate(&rows);
    let login = match load_login_analysis(&f, pool.get_ref()).await {
        Ok((login, auth_failures)) => {
            kpis.auth_failures = auth_failures;
            login
        }
        Err(err) => {
            if message.is_empty() {
                message = err.user_message();
                message_error = true;
            }
            LoginAnalysis {
                outcomes: Vec::new(),
                top_users: Vec::new(),
                top_ips: Vec::new(),
                recent: Vec::new(),
            }
        }
    };
    let external_warning = if f.source != "in_app" {
        let path = config.admin_logs.external_log_path.trim();
        if path.is_empty() {
            "External proxy log path is not configured (admin_logs.external_log_path).".to_string()
        } else {
            external_logs::read_external_logs(path, &config.admin_logs.external_log_format)
                .await
                .warning
                .unwrap_or_default()
        }
    } else {
        String::new()
    };
    render(AdminLogsTemplate {
        page: PageContext::from_user_with_config(&admin, "admin", &config),
        admin_tab: "logs",
        kpis,
        classes,
        tags,
        top_ips,
        login,
        source: f.source.clone(),
        window: f.window.clone(),
        class: f.class.clone(),
        tag: f.tag.clone(),
        status: f.status.clone(),
        q: f.q.clone(),
        external_warning,
        message,
        message_error,
    })
}

/// `GET /admin/logs/table` — HTMX fragment: one page of the request table.
pub async fn logs_table(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    filter: web::Query<LogsFilter>,
) -> HttpResponse {
    if let Err(err) = require_admin(&req, pool.get_ref(), &config).await {
        return ui_auth_error(err, &req);
    }
    let f = Filter::new(&filter);
    // The fragment swaps into the page, so degrade into an empty table plus
    // an in-fragment error banner rather than a JSON body (F-4 class).
    let (rows, message, message_error) = match load_rows(&f, pool.get_ref(), &config).await {
        Ok(rows) => (rows, String::new(), false),
        Err(err) => (Vec::new(), err.user_message(), true),
    };
    let matched = rows.len() as i64;
    let page_count = ((matched + PAGE_SIZE - 1) / PAGE_SIZE).max(1);
    let page = f.page.min(page_count as u32) as i64;
    let start = ((page - 1) * PAGE_SIZE).max(0) as usize;
    let end = (start + PAGE_SIZE as usize).min(rows.len());
    let page_rows = if start < end {
        rows[start..end].to_vec()
    } else {
        Vec::new()
    };
    render(LogsTableTemplate {
        rows: page_rows,
        page,
        page_count,
        matched,
        source: f.source.clone(),
        window: f.window.clone(),
        class: f.class.clone(),
        tag: f.tag.clone(),
        status: f.status.clone(),
        q: f.q.clone(),
        message,
        message_error,
    })
}

/// `GET /admin/logs/export?format=csv|json` — download the filtered rows.
pub async fn logs_export(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    filter: web::Query<LogsFilter>,
) -> HttpResponse {
    if let Err(err) = require_admin(&req, pool.get_ref(), &config).await {
        return ui_auth_error(err, &req);
    }
    let f = Filter::new(&filter);
    let rows = match load_rows(&f, pool.get_ref(), &config).await {
        Ok(rows) => rows,
        // Export is a file download, not a page re-render: the JSON error
        // body IS the failure signal here, so this site stays outside the
        // F-4 banner class.
        Err(err) => return err.error_response(),
    };
    let json = filter.format.as_deref() == Some("json");
    let body = if json {
        serde_json::to_string_pretty(&rows).unwrap_or_else(|_| "[]".to_string())
    } else {
        csv_body(&rows)
    };
    let (content_type, filename) = if json {
        ("application/json", "admin-logs.json")
    } else {
        ("text/csv; charset=utf-8", "admin-logs.csv")
    };
    HttpResponse::Ok()
        .content_type(content_type)
        .insert_header((
            actix_web::http::header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        ))
        .body(body)
}

/// RFC-4180-style CSV (hand-rolled: no CSV crate in the dependency tree).
fn csv_body(rows: &[LogRow]) -> String {
    let mut out = String::from(
        "ts,ip,method,path,status,latency_ms,bytes_sent,user_agent,username,traffic_class,attack_tag,source\n",
    );
    for r in rows {
        for field in [
            &r.ts,
            &r.ip,
            &r.method,
            &r.path,
            &r.status.to_string(),
            &r.latency_ms.to_string(),
            &r.bytes_sent.to_string(),
            &r.user_agent,
            &r.username,
            &r.traffic_class,
            &r.attack_tag,
            r.source,
        ] {
            out.push_str(&csv_field(field));
            out.push(',');
        }
        out.push('\n');
    }
    out
}

/// Quote one CSV field when it contains a separator, quote or newline.
fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}
