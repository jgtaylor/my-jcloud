//! Status and liveness probes: `/status.php` discovery (versionstring for
//! client feature gates) and `/healthz` readiness.
use actix_web::{HttpResponse, Responder, web};
use serde_json::{Value, json};
use sqlx::SqlitePool;

use crate::{config::AppConfig, db};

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

/// `GET /index.php/204` — the walled-garden probe.
///
/// The official mobile clients probe this path to decide whether the
/// server sits behind a walled garden: anything other than `204 + empty
/// body` is treated as "walled", and the Android client then gates every
/// upload with `NO_NETWORK_CONNECTION` before a single byte is sent
/// (`ConnectivityServiceImpl.isInternetWalled`; IRL Android test
/// 2026-12-29 — the 404 from the unknown-path fallback blocked all PUTs,
/// T2 FAIL). Real Nextcloud answers 204 with no body when no walled
/// garden is configured; my-jcloud never is, so the answer is always 204.
#[actix_web::get("/index.php/204")]
pub async fn walled_garden_probe() -> HttpResponse {
    HttpResponse::NoContent().finish()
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
