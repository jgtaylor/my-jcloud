//! Dashboard app stub (CS4).
//!
//! Protocol-valid empty responses: the dashboard tab renders (with no
//! widgets) instead of logging a 404 as a failure. Real widgets (recent
//! files, storage) are a later option.
use actix_web::{HttpRequest, HttpResponse, web};
use serde_json::json;

use crate::api::ocs::ocs_response;
use crate::auth::extractor::authenticate_dav;
use crate::config::AppConfig;
use crate::error::AppError;

/// `GET /ocs/v2.php/apps/dashboard/api/v1/widgets` → `{}`.
#[actix_web::get("/ocs/v2.php/apps/dashboard/api/v1/widgets")]
pub async fn widgets(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> Result<HttpResponse, AppError> {
    let _ = authenticate_dav(req.headers(), pool.get_ref(), &config).await?;
    Ok(ocs_response(&req, "", &json!({}), false))
}

/// `GET /ocs/v2.php/apps/dashboard/api/v1/widget-items` → `[]`.
#[actix_web::get("/ocs/v2.php/apps/dashboard/api/v1/widget-items")]
pub async fn widget_items(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> Result<HttpResponse, AppError> {
    let _ = authenticate_dav(req.headers(), pool.get_ref(), &config).await?;
    Ok(ocs_response(&req, "", &json!([]), false))
}
