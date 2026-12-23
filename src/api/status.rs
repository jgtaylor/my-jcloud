//! Status and liveness probes: `/status.php` discovery (versionstring for
//! client feature gates) and `/healthz` readiness.
use actix_web::web;
use actix_web::{HttpResponse, Responder};
use serde_json::{Value, json};
use sqlx::SqlitePool;

use crate::config::AppConfig;
use crate::db;

/// `GET /healthz` — liveness/readiness probe.
///
/// Verifies database connectivity and returns `{"status": "ok"}`.
#[actix_web::get("/healthz")]
pub async fn healthz(pool: web::Data<SqlitePool>) -> impl Responder {
    match db::check_connectivity(&pool).await {
        Ok(()) => HttpResponse::Ok().json(json!({ "status": "ok" })),
        Err(err) => {
            tracing::warn!(%err, "healthz: database connectivity check failed");
            HttpResponse::ServiceUnavailable().json(json!({ "status": "degraded" }))
        }
    }
}

/// Truncates a dotted version to its first three components — the
/// `versionstring` shape real Nextcloud reports (e.g. `30.0.0.1` -> `30.0.0`).
pub fn version_string(version: &str) -> String {
    version
        .split('.')
        .take(3)
        .collect::<Vec<_>>()
        .join(".")
        .to_string()
}

/// `GET /status.php` — Nextcloud-compatible discovery endpoint.
///
/// Official Nextcloud desktop/mobile clients probe this path to detect
/// server presence before initiating Login Flow v2. The reported version
/// comes from `server.version` (configurable) because client feature gates
/// compare it against their minimum-supported version.
#[actix_web::get("/status.php")]
pub async fn status_php(config: web::Data<AppConfig>) -> impl Responder {
    let payload: Value = json!({
        "installed": true,
        "maintenance": false,
        "needsDbUpgrade": false,
        "version": config.server.version,
        "versionstring": version_string(&config.server.version),
        "edition": "",
        "productname": "my-jcloud",
        "extendedSupport": false,
    });
    HttpResponse::Ok()
        .content_type("application/json")
        .json(payload)
}
