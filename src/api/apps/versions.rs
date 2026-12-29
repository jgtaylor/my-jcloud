//! D16: the versions API surface.
//!
//! `GET  /ocs/v2.php/apps/files/api/v1/versions?path=<rel>`
//! `GET  /ocs/v2.php/apps/files/api/v1/versions/download?path=<rel>&version=<ts>`
//! `POST /ocs/v2.php/apps/files/api/v1/versions/restore?path=<rel>&version=<ts>`
//!
//! The list endpoint answers through the shared `ocs_response` envelope
//! (OCS-APIRequest gate, v1/v2 statuscode, `?format=json` negotiation);
//! download and restore are plain authenticated endpoints (raw bytes /
//! OCS envelope) because they mutate or stream a single version. Version
//! semantics live in `crate::webdav::versions`; this module is the HTTP
//! skin only.
use actix_web::{HttpRequest, HttpResponse, web};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    api::ocs::ocs_response, auth::extractor::authenticate_dav, config::AppConfig, error::AppError,
    webdav::versions,
};

/// Query for listing a file's versions (`?path=<rel>`).
#[derive(Deserialize)]
pub struct VersionsQuery {
    /// Relative path of the file whose versions to list.
    pub path: String,
}

/// Query for acting on one version (`?path=<rel>&version=<ts>`).
#[derive(Deserialize)]
pub struct VersionActionQuery {
    /// Relative path of the versioned file.
    pub path: String,
    /// `version_ts` of the version to act on.
    pub version: i64,
}

/// `GET /ocs/v2.php/apps/files/api/v1/versions?path=<rel>`
///
/// Lists the stored versions of one path, newest first. JSON entries carry
/// `filename`, `version` (the Unix-epoch version id), `mtime` (same clock
/// as `version` — versions are stamped at snapshot time) and `filesize`;
/// the XML envelope mirrors it as `<element>` blocks.
pub async fn list(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    query: web::Query<VersionsQuery>,
) -> Result<HttpResponse, AppError> {
    let user = authenticate_dav(&req, pool.get_ref(), &config).await?;
    let rows = versions::list(pool.get_ref(), &user.id, &query.path).await?;
    let entries: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "filename": r.rel_path,
                "version": r.version_ts,
                "mtime": r.version_ts,
                "filesize": r.size_bytes,
            })
        })
        .collect();
    let mut data_xml = String::new();
    for r in &rows {
        data_xml.push_str(&format!(
            "<element><filename>{}</filename><version>{}</version><mtime>{}</mtime><filesize>{}</filesize></element>",
            r.rel_path, r.version_ts, r.version_ts, r.size_bytes
        ));
    }
    Ok(ocs_response(&req, &data_xml, &Value::Array(entries), false))
}

/// `GET /ocs/v2.php/apps/files/api/v1/versions/download?path=<rel>&version=<ts>`
///
/// Streams the stored bytes of one version (raw body, not the OCS
/// envelope — a version download is a file download).
pub async fn download(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    query: web::Query<VersionActionQuery>,
) -> Result<HttpResponse, AppError> {
    let user = authenticate_dav(&req, pool.get_ref(), &config).await?;
    let row = versions::find(pool.get_ref(), &user.id, &query.path, query.version)
        .await?
        .ok_or_else(|| {
            AppError::NotFound(format!("no version {} of {}", query.version, query.path))
        })?;
    let bytes = tokio::fs::read(&row.storage_path).await?;
    Ok(HttpResponse::Ok()
        .content_type("application/octet-stream")
        .insert_header((
            "Content-Disposition",
            format!("attachment; filename=\"{}\"", row.rel_path),
        ))
        .body(bytes))
}

/// `POST /ocs/v2.php/apps/files/api/v1/versions/restore?path=<rel>&version=<ts>`
///
/// Restores one version to the live path; the pre-restore content becomes
/// a version (see `crate::webdav::versions::restore`). Answers the OCS
/// envelope with an empty data payload on success.
pub async fn restore(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    query: web::Query<VersionActionQuery>,
) -> Result<HttpResponse, AppError> {
    let user = authenticate_dav(&req, pool.get_ref(), &config).await?;
    versions::restore(
        pool.get_ref(),
        &config,
        &user.id,
        &user.username,
        &query.path,
        query.version,
    )
    .await?;
    Ok(ocs_response(&req, "", &json!({}), false))
}
