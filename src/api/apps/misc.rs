//! OCS stubs for apps my-jcloud does not run: push-notification
//! registration and the activity feed. Both answer protocol-valid
//! empty data so official clients stop logging failures instead of
//! getting a bare 404/405 from the unknown-app catch-all.

use actix_web::{HttpRequest, HttpResponse, web};
use serde_json::{Value, json};

use crate::api::ocs::ocs_response;

/// `POST|PUT /ocs/v2.php/apps/notifications/api/v2/push` — push
/// registration. No push backend exists, so the subscription is
/// accepted and dropped (the app keeps polling instead).
pub async fn push_register(req: HttpRequest) -> HttpResponse {
    ocs_response(&req, "", &json!({}), false)
}

/// `GET /ocs/v2.php/apps/activity/api/v2/activity/<filter>` — the
/// activity feed. No activity log exists, so the feed is empty.
pub async fn activity_list(req: HttpRequest) -> HttpResponse {
    ocs_response(&req, "", &Value::Array(vec![]), false)
}
