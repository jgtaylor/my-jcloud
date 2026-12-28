//! Actix-Web middleware that records one classified [`AccessEvent`] per HTTP
//! request into the telemetry queue.
//!
//! The middleware never blocks the request path: every capture step is a
//! cheap header/URI read and the event is enqueued with
//! [`TelemetryHandle::try_send`], so a full queue drops the event instead of
//! stalling the response. Client IP resolution follows the deployment trust
//! model — the leftmost `X-Forwarded-For` entry is used only when
//! `auth.proxy_mode` is on (Caddy + Authelia inject it); otherwise the TCP
//! peer address wins. Requests are classified on the full URI (query string
//! included, so probe payloads in query parameters are caught) but only the
//! query-stripped path is stored, keeping secrets/tokens out of the database.

use std::future::{Ready, ready};
use std::task::{Context, Poll};
use std::time::Instant;

use actix_web::Error;
use actix_web::dev::{Service, ServiceRequest, ServiceResponse, Transform};
use futures_util::future::LocalBoxFuture;

use super::{AccessEvent, TelemetryHandle, classifier};
use crate::auth::users::now_utc;
use crate::config::AppConfig;

/// Maximum stored User-Agent length (longer values are cut).
pub(crate) const MAX_USER_AGENT: usize = 256;

/// Middleware factory: configure once with the telemetry handle and the app
/// config, then `.wrap()` it onto the actix `App`.
#[derive(Debug, Clone)]
pub struct TrafficTelemetry {
    handle: TelemetryHandle,
    proxy_mode: bool,
    enabled: bool,
}

impl TrafficTelemetry {
    /// Build the middleware from a telemetry handle and the loaded app
    /// config (`auth.proxy_mode` and `admin_logs.enabled`, both read at
    /// construction time). With `admin_logs.enabled = false` the middleware
    /// is registered but passes every request through untouched — the flag's
    /// own doc comment promises the whole middleware is off, not just its
    /// database writes.
    #[must_use]
    pub fn new(handle: TelemetryHandle, config: &AppConfig) -> Self {
        Self {
            handle,
            proxy_mode: config.auth.proxy_mode,
            enabled: config.admin_logs.enabled,
        }
    }
}

impl<S, B> Transform<S, ServiceRequest> for TrafficTelemetry
where
    S: Service<ServiceRequest, Response = ServiceResponse<B>, Error = Error> + 'static,
    B: 'static,
{
    type Response = ServiceResponse<B>;
    type Error = Error;
    type Transform = TrafficTelemetryMiddleware<S>;
    type InitError = ();
    type Future = Ready<Result<Self::Transform, Self::InitError>>;

    fn new_transform(&self, service: S) -> Self::Future {
        ready(Ok(TrafficTelemetryMiddleware {
            service,
            handle: self.handle.clone(),
            proxy_mode: self.proxy_mode,
            enabled: self.enabled,
        }))
    }
}

/// The per-service wrapper produced by [`TrafficTelemetry`].
pub struct TrafficTelemetryMiddleware<S> {
    service: S,
    handle: TelemetryHandle,
    proxy_mode: bool,
    enabled: bool,
}

impl<S, B> Service<ServiceRequest> for TrafficTelemetryMiddleware<S>
where
    S: Service<ServiceRequest, Response = ServiceResponse<B>, Error = Error> + 'static,
    B: 'static,
{
    type Response = ServiceResponse<B>;
    type Error = Error;
    type Future = LocalBoxFuture<'static, Result<ServiceResponse<B>, Error>>;

    fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.service.poll_ready(cx)
    }

    fn call(&self, req: ServiceRequest) -> Self::Future {
        // Disabled by `[admin_logs] enabled = false`: no captures, no
        // classification, no queueing — the request simply flows through.
        if !self.enabled {
            let fut = self.service.call(req);
            return Box::pin(fut);
        }

        let start = Instant::now();
        let handle = self.handle.clone();

        // --- cheap pre-call captures (no allocation beyond the strings) ---
        let method = req.method().to_string();
        let uri = req.uri();
        let query = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
        let full_uri = format!("{}{query}", uri.path());
        let path = uri.path().to_string();
        let user_agent = req
            .headers()
            .get("user-agent")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .chars()
            .take(MAX_USER_AGENT)
            .collect::<String>();
        // The `Remote-User` header is only trusted when a reverse proxy
        // injects it; with proxy mode off the client could spoof it.
        let username = if self.proxy_mode {
            req.headers()
                .get("remote-user")
                .and_then(|value| value.to_str().ok())
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        } else {
            None
        };
        let ip = if self.proxy_mode {
            req.headers()
                .get("x-forwarded-for")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split(',').next())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| peer_ip(&req))
        } else {
            peer_ip(&req)
        };

        let fut = self.service.call(req);

        Box::pin(async move {
            let result = fut.await;
            let (status, bytes_sent) = match &result {
                Ok(response) => {
                    let bytes = response
                        .headers()
                        .get("content-length")
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.parse::<i64>().ok())
                        .unwrap_or(0);
                    (response.status().as_u16(), bytes)
                }
                // Service-level error: the client saw a 500-class failure.
                Err(_) => (500, 0),
            };

            let classification = classifier::classify(&method, &full_uri, status, &user_agent);
            handle.record_access(AccessEvent {
                ts: now_utc(),
                ip,
                method,
                path,
                status,
                latency_ms: i64::try_from(start.elapsed().as_millis()).unwrap_or(i64::MAX),
                bytes_sent,
                user_agent,
                username,
                traffic_class: classification.traffic_class.to_string(),
                attack_tag: classification.attack_tag.map(str::to_string),
            });

            result
        })
    }
}

/// TCP peer IP of the request, or `unknown` when the peer is not recorded.
fn peer_ip(req: &ServiceRequest) -> String {
    req.peer_addr()
        .map(|addr| addr.ip().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}
