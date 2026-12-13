use actix_web::web;
use actix_web::{HttpResponse, Responder};
use serde_json::{Value, json};
use sqlx::SqlitePool;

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

/// `GET /status.php` — Nextcloud-compatible discovery endpoint.
///
/// Official Nextcloud desktop/mobile clients probe this path to detect
/// server presence before initiating Login Flow v2.
#[actix_web::get("/status.php")]
pub async fn status_php() -> impl Responder {
    let payload: Value = json!({
        "installed": true,
        "maintenance": false,
        "needsDbUpgrade": false,
        "version": "30.0.0.1",
        "versionstring": "30.0.0",
        "edition": "",
        "productname": "my-jcloud",
        "extendedSupport": false,
    });
    HttpResponse::Ok()
        .content_type("application/json")
        .json(payload)
}