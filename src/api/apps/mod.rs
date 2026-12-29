//! Compile-time OCS "app" modules (CS4): small controllers under
//! `/ocs/v2.php/apps/<app>/...` and the unified-search provider routes,
//! registered through the shared `ocs_response` envelope in
//! `crate::api::ocs`. No plugin system, no dynamic loading — the single
//! binary simply answers the same URL conventions as Nextcloud for the
//! apps it ships, and a proper OCS 404 envelope for the rest.
pub mod activity;
pub mod dashboard;
pub mod direct_editing;
pub mod misc;
pub mod search_providers;
pub mod sharing;
pub mod versions;

use actix_web::{HttpRequest, HttpResponse};

use crate::api::ocs;

/// Catch-all for `/ocs/{v1,v2}.php/apps/<anything>` we do not implement:
/// the OCS 404 envelope (status failed / statuscode 404), so clients
/// degrade quietly instead of logging a files-tree 404. Registered after
/// the concrete app routes.
pub async fn unknown_app(req: HttpRequest) -> HttpResponse {
    ocs::ocs_not_found_response(&req)
}
