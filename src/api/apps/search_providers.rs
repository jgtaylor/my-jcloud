//! Unified-search providers (CS4): `ocs/v2.php/search/providers` and
//! `ocs/v2.php/search/providers/files/search`, built on the CS1
//! `files_metadata` query engine. Entries use the `NKSearchEntry` shape
//! NextcloudKit decodes.
use actix_web::{HttpRequest, HttpResponse, web};
use serde::Deserialize;
use serde_json::json;

use crate::api::ocs::{ocs_not_found_response, ocs_response};
use crate::auth::extractor::authenticate_dav;
use crate::config::AppConfig;
use crate::error::AppError;
use crate::webdav::reports::{self, FileQuery};

/// Query params for `.../providers/files/search`.
#[derive(Debug, Deserialize)]
pub struct SearchParams {
    #[serde(default)]
    term: String,
    #[serde(default)]
    limit: Option<i64>,
    /// Opaque pagination cursor: the next offset, as a decimal string.
    #[serde(default)]
    cursor: Option<String>,
}

/// `GET /ocs/v2.php/search/providers` → the single `files` provider.
#[actix_web::get("/ocs/v2.php/search/providers")]
pub async fn providers(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> Result<HttpResponse, AppError> {
    let _ = authenticate_dav(req.headers(), pool.get_ref(), &config).await?;
    let data_xml = "<provider><id>files</id><name>Files</name><order>1</order></provider>";
    let data_json = json!([{ "id": "files", "name": "Files", "order": 1 }]);
    Ok(ocs_response(&req, data_xml, &data_json, false))
}

/// `GET /ocs/v2.php/search/providers/{provider}/search?term=&limit=&cursor=`
#[actix_web::get("/ocs/v2.php/search/providers/{provider}/search")]
pub async fn provider_search(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    path: web::Path<String>,
    query: web::Query<SearchParams>,
) -> Result<HttpResponse, AppError> {
    if path.into_inner() != "files" {
        return Ok(ocs_not_found_response(&req));
    }
    let user = authenticate_dav(req.headers(), pool.get_ref(), &config).await?;
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let offset = query
        .cursor
        .as_deref()
        .and_then(|c| c.parse::<i64>().ok())
        .unwrap_or(0)
        .max(0);
    let hits = if query.term.trim().is_empty() {
        Vec::new()
    } else {
        reports::query_files(
            pool.get_ref(),
            &user.id,
            &FileQuery {
                term: Some(query.term.trim().to_string()),
                limit,
                offset,
                ..Default::default()
            },
        )
        .await
        .unwrap_or_default()
    };
    let entries: Vec<_> = hits
        .iter()
        .map(|hit| {
            let name = hit
                .rel_path
                .rsplit('/')
                .next()
                .unwrap_or(&hit.rel_path)
                .to_string();
            let parent = hit
                .rel_path
                .rsplit_once('/')
                .map(|(parent, _)| parent.to_string())
                .unwrap_or_default();
            json!({
                "title": name,
                "subline": if parent.is_empty() { "/".to_string() } else { format!("/{parent}") },
                "resourceUrl": format!(
                    "/remote.php/dav/files/{}/{}",
                    user.username,
                    percent_encode(&hit.rel_path)
                ),
                "thumbnailUrl": format!("/files/thumb?file={}", percent_encode(&hit.rel_path)),
                "icon": if hit.is_dir {
                    "/index.php/apps/files/img/folder.svg".to_string()
                } else {
                    format!(
                        "/index.php/apps/files/img/filetypes/{}.svg",
                        file_extension(&hit.rel_path)
                    )
                },
                "rounded": false,
                "attributes": {
                    "fileId": hit.file_id.to_string(),
                    "path": hit.rel_path,
                },
            })
        })
        .collect();
    let is_paginated = hits.len() as i64 == limit;
    let data_json = json!({
        "id": "files",
        "name": "Files",
        "isPaginated": is_paginated,
        "entries": entries,
        "cursor": if is_paginated {
            (offset + limit).to_string()
        } else {
            String::new()
        },
    });
    Ok(ocs_response(&req, "", &data_json, false))
}

/// Percent-encode a path for a URL path/query value (unreserved set kept,
/// `/` kept so paths stay readable).
fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Lowercased file extension, `"txt"` fallback for extensionless files.
fn file_extension(rel_path: &str) -> String {
    rel_path
        .rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .and_then(|(_, ext)| (!ext.is_empty()).then(|| ext.to_ascii_lowercase()))
        .unwrap_or_else(|| "txt".to_string())
}
