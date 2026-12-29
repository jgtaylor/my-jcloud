//! Local login page and handlers — the Authelia-less fallback auth channel.
//!
//! Whenever a browser-UI request carries neither reverse-proxy headers nor a
//! valid session cookie, the UI gate (`web::ui_auth_error`) redirects here.
//! On success a signed session cookie is issued (`auth::sessions`); the user
//! then has access to every page exactly as with Authelia headers.
//!
//! While no user has a local password yet, the login page runs in bootstrap
//! mode: the first successful submission claims/creates an admin account
//! (see `auth::users::any_password_configured`).

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use askama::Template;
use serde::Deserialize;

use crate::{
    auth::{extractor::authenticate_ui, passwords, rate_limit, sessions, users},
    config::AppConfig,
    error::AppError,
    telemetry,
};

#[derive(Template)]
#[template(path = "login.html")]
struct LoginTemplate {
    error: String,
    redirect: String,
    bootstrap: bool,
    username: String,
}

fn render_login(
    error: String,
    redirect: String,
    bootstrap: bool,
    username: String,
) -> HttpResponse {
    // The browser must be told this is HTML explicitly: with the global
    // `X-Content-Type-Options: nosniff` middleware in place, a response
    // without a Content-Type is no longer sniffed as HTML and renders as
    // plain-text source instead.
    HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(
            LoginTemplate {
                error,
                redirect,
                bootstrap,
                username,
            }
            .render()
            .unwrap_or_else(|err| format!("<p>template error: {err}</p>")),
        )
}

/// Only allow same-site relative redirects (open-redirect guard).
fn sanitize_redirect(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('/') && !trimmed.starts_with("//") {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn target_from(redirect: &str) -> String {
    sanitize_redirect(redirect).unwrap_or_else(|| "/files".to_string())
}

/// `GET /login`
///
/// Shows the Nextcloud-style login form; already-authenticated visitors
/// (valid Authelia headers or session cookie) are sent straight to the
/// original target instead.
pub async fn show(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    query: web::Query<RedirectQuery>,
) -> HttpResponse {
    let redirect = sanitize_redirect(&query.redirect).unwrap_or_default();
    match authenticate_ui(&req, pool.get_ref(), &config).await {
        Ok(Some(_)) => HttpResponse::Found()
            .insert_header((
                "Location",
                if redirect.is_empty() {
                    "/files".to_string()
                } else {
                    redirect
                },
            ))
            .finish(),
        Ok(None) => {
            let bootstrap = match users::any_password_configured(pool.get_ref()).await {
                Ok(v) => !v,
                Err(err) => return err.error_response(),
            };
            render_login(String::new(), redirect, bootstrap, String::new())
        }
        Err(err) => err.error_response(),
    }
}

/// Query params for `GET /login` — where to send the user back after a
/// successful sign-in.
#[derive(Deserialize)]
pub struct RedirectQuery {
    /// Where to send the user after a successful sign-in (open-redirect
    /// filtered to same-origin paths).
    #[serde(default)]
    pub redirect: String,
}

/// Body of `POST /login` — username (or email), password and the optional
/// post-login redirect target.
#[derive(Deserialize)]
pub struct LoginForm {
    username: String,
    #[serde(default)]
    email: String,
    password: String,
    #[serde(default)]
    redirect: String,
}

fn issued_session_response(
    user: &users::UserRow,
    config: &AppConfig,
    target: &str,
) -> HttpResponse {
    let mut response = HttpResponse::Found();
    response.insert_header(("Location", target.to_string()));
    response.insert_header((
        "Set-Cookie",
        sessions::set_cookie_value(
            &user.id,
            config.auth.session_secret.trim(),
            sessions::cookies_should_be_secure(config),
        ),
    ));
    response.finish()
}

/// Best-effort client address for throttling: the leftmost
/// `X-Forwarded-For` entry when the reverse proxy set one (the deployment
/// sits behind a single proxy that populates it), else the socket peer.
/// The sentinel only applies when neither is available, which actix does
/// not do for a served request.
fn client_ip(req: &HttpRequest) -> std::net::IpAddr {
    use std::net::IpAddr;
    if let Some(value) = req
        .headers()
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        && let Some(first) = value.split(',').next()
        && let Ok(ip) = first.trim().parse::<IpAddr>()
    {
        return ip;
    }
    req.peer_addr()
        .map(|addr| addr.ip())
        .unwrap_or(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
}

/// `POST /login`
///
/// Verifies `username`/`password` against `users.password_hash` (Argon2id).
///
/// - Existing user with a hash: standard verification.
/// - Existing user without a hash: allowed only while *no* user has a local
///   password yet (bootstrap); the password is stored and the account is
///   claimed as admin.
/// - Unknown user: allowed only in bootstrap mode, creating an admin account.
///
/// Failed attempts count against a per-(client IP, username) budget
/// ([`rate_limit`]); a locked key re-renders the login page with the
/// lockout message before any credential check runs.
pub async fn submit(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    throttle: web::Data<rate_limit::LoginThrottle>,
    form: web::Form<LoginForm>,
) -> HttpResponse {
    let pool = pool.get_ref();
    let username = form.username.trim().to_string();
    let password = form.password.trim();
    let redirect = sanitize_redirect(&form.redirect).unwrap_or_default();
    let target = target_from(&form.redirect);

    if username.is_empty() || password.is_empty() {
        // triage E8: a DB failure degrades the hint — fail open (show it)
        // but log, so the degrade is visible instead of silent.
        let bootstrap = match users::any_password_configured(pool).await {
            Ok(b) => b,
            Err(err) => {
                tracing::warn!(%err, "login bootstrap hint: DB check failed; failing open");
                false
            }
        };
        return render_login(
            "Username and password are required.".to_string(),
            redirect,
            !bootstrap,
            username,
        );
    }

    // Batch-2 security item: lockout check runs before credential
    // verification, so a locked key cannot be probed with good passwords
    // either (see the module docs in `auth::rate_limit`).
    let client_ip = client_ip(&req);

    // Telemetry (Phase 2.2): web-login outcomes are recorded at the three
    // choke points below (rate_limited / success / failure). The handle is
    // optional app_data, so harnesses that register no telemetry record
    // nothing; a full channel drops the row rather than blocking the
    // request. `detail` never carries the password.
    let telemetry_handle = req
        .app_data::<web::Data<telemetry::TelemetryHandle>>()
        .map(|data| data.get_ref().clone());
    let telemetry_ip = telemetry::client_ip(&req, config.auth.proxy_mode);
    let telemetry_ua = telemetry::user_agent(&req);

    if let Some(retry_after) = throttle.retry_after(client_ip, &username) {
        let minutes = retry_after.as_secs().div_ceil(60).max(1);
        if let Some(handle) = &telemetry_handle {
            handle.record_auth_now(
                &telemetry_ip,
                &username,
                "web_login",
                "rate_limited",
                "login throttled",
                &telemetry_ua,
            );
        }
        return render_login(
            format!("Too many failed attempts. Try again in {minutes} minute(s)."),
            redirect,
            false,
            username,
        );
    }

    let result: Result<users::UserRow, AppError> = async {
        match users::get_user_by_username(pool, &username).await? {
            Some(user) => {
                if !user.is_active() {
                    return Err(AppError::Forbidden(format!(
                        "account '{username}' is not active (status: {})",
                        user.status
                    )));
                }
                match users::get_password_hash(pool, &user.id).await? {
                    Some(hash) => {
                        if !passwords::verify_password(password, &hash) {
                            return Err(AppError::Unauthorized("invalid credentials".to_string()));
                        }
                        Ok(user)
                    }
                    None => {
                        // Bootstrap: claim the first local password.
                        // SEC-ARCH: password policy — a claim sets a local
                        // password like any other set-site.
                        passwords::check_policy(password)?;
                        let hash = passwords::hash_password(password)?;
                        // The claim is a single conditional UPDATE: concurrent
                        // first logins cannot both pass the NOT EXISTS gate
                        // (SEC-ARCH bootstrap race — the previous
                        // check-then-set let two concurrent first logins both
                        // become admin).
                        if !users::claim_first_password(pool, &user.id, &hash).await? {
                            return Err(AppError::Unauthorized("invalid credentials".to_string()));
                        }
                        // The first local login claims the admin account: a
                        // header-provisioned user that predates the first
                        // password becomes admin too, so an existing install
                        // is not locked out of the Admin Console.
                        let mut user = user;
                        if user.role != "admin" {
                            sqlx::query(
                                "UPDATE users SET role = 'admin', updated_at = ? WHERE id = ?",
                            )
                            .bind(users::now_utc())
                            .bind(&user.id)
                            .execute(pool)
                            .await?;
                            user.role = "admin".to_string();
                        }
                        users::audit_password_set(pool, &username, &username).await?;
                        Ok(user)
                    }
                }
            }
            None => {
                // Bootstrap: first account ever becomes the admin.
                let email = if form.email.trim().is_empty() {
                    format!("{username}@users.local")
                } else {
                    form.email.trim().to_string()
                };
                // SEC-ARCH: password policy — validate before the account
                // row is created so a short password leaves no orphan.
                passwords::check_policy(password)?;
                let user = users::create_user(pool, &config, &username, &email, "admin").await?;
                let hash = passwords::hash_password(password)?;
                // The claim is a single conditional UPDATE (SEC-ARCH
                // bootstrap race): a concurrent claimant may have taken the
                // first password between account creation and here; the
                // conditional statement decides, not a stale read.
                if !users::claim_first_password(pool, &user.id, &hash).await? {
                    return Err(AppError::Unauthorized("invalid credentials".to_string()));
                }
                users::audit_password_set(pool, &username, &username).await?;
                Ok(user)
            }
        }
    }
    .await;

    match result {
        Ok(user) => {
            throttle.record_success(client_ip, &username);
            if let Some(handle) = &telemetry_handle {
                handle.record_auth_now(
                    &telemetry_ip,
                    &username,
                    "web_login",
                    "success",
                    "",
                    &telemetry_ua,
                );
            }
            issued_session_response(&user, &config, &target)
        }
        Err(AppError::Unauthorized(_)) => {
            throttle.record_failure(client_ip, &username);
            if let Some(handle) = &telemetry_handle {
                handle.record_auth_now(
                    &telemetry_ip,
                    &username,
                    "web_login",
                    "failure",
                    "invalid credentials",
                    &telemetry_ua,
                );
            }
            // triage E8: a DB failure degrades the hint — fail open (show it)
            // but log, so the degrade is visible instead of silent.
            let bootstrap = match users::any_password_configured(pool).await {
                Ok(b) => b,
                Err(err) => {
                    tracing::warn!(%err, "login bootstrap hint: DB check failed; failing open");
                    false
                }
            };
            render_login(
                "Invalid username or password.".to_string(),
                redirect,
                !bootstrap,
                username,
            )
        }
        Err(err) => err.error_response(),
    }
}

/// `POST /logout` — drop the session cookie and show the login page.
///
/// All of the user's previously issued session tokens are revoked as well,
/// so a copied/stolen cookie stops working immediately.
///
/// POST-only (batch-2 CSRF item): as a GET this was a state-changing
/// request any embedded resource could trigger.
pub async fn logout(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    if let Some(user_id) = current_session_user(&req, &config) {
        let _ = sessions::revoke_sessions_before(
            pool.get_ref(),
            &user_id,
            chrono::Utc::now().timestamp(),
        )
        .await;
    }
    let mut response = HttpResponse::Found();
    response.insert_header(("Location", "/login"));
    response.insert_header(("Set-Cookie", sessions::clear_cookie_value()));
    response.finish()
}

/// The user id carried by the request's session cookie, if valid.
fn current_session_user(req: &HttpRequest, config: &AppConfig) -> Option<String> {
    let cookie_value = req.headers().get("Cookie").and_then(|v| v.to_str().ok())?;
    let secret = config.auth.session_secret.trim();
    if secret.is_empty() {
        return None;
    }
    sessions::cookie_claims(cookie_value, secret).map(|(user_id, _)| user_id)
}
