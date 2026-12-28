//! Admin integrations page (plan task B6): Collabora Online / WOPI
//! configuration with a live discovery probe, plus the app & web-UI config
//! card.
//!
//! Settings persist in `admin_kv` (`collabora_wopi`, `app_configs`) rather
//! than rewriting `config.toml`, so the admin UI can change them at runtime
//! without a restart; the `config.toml` `[integrations]` values act as the
//! fallback until the first save.

use std::time::Duration;

use actix_web::{HttpRequest, HttpResponse, web};
use askama::Template;
use sqlx::Row;

use crate::{
    auth::users::UserRow,
    config::AppConfig,
    error::AppError,
    web::{PageContext, render, ui_auth_error},
    wopi,
};

use super::require_admin;

/// `admin_kv` key holding the Collabora/WOPI settings JSON.
const COLLABORA_KEY: &str = "collabora_wopi";
/// `admin_kv` key holding the app & web-UI config JSON.
const APP_CONFIGS_KEY: &str = "app_configs";
/// Timeout for the discovery probe, in seconds.
const PROBE_TIMEOUT_SECS: u64 = 2;

/// Collabora/WOPI settings as persisted in `admin_kv`.
#[derive(serde::Serialize, serde::Deserialize, Clone)]
struct CollaboraSettings {
    collabora_url: String,
    collabora_public_url: String,
    #[serde(default)]
    collabora_wopi_enabled: bool,
    #[serde(default)]
    collabora_allow_insecure_tls: bool,
}

/// App & web-UI config as persisted in `admin_kv`.
#[derive(serde::Serialize, serde::Deserialize, Clone)]
struct AppConfigs {
    image_editor_max_mp: u32,
    #[serde(default)]
    archive_compression: bool,
    share_expiry_days: u32,
}

impl Default for AppConfigs {
    fn default() -> Self {
        Self {
            image_editor_max_mp: 25,
            archive_compression: true,
            share_expiry_days: 7,
        }
    }
}

#[derive(Template)]
#[template(path = "admin_integrations.html")]
struct IntegrationsTemplate {
    page: PageContext,
    admin_tab: &'static str,
    message: String,
    /// Switches the `#integrations-message` banner to its error variant.
    message_error: bool,
    settings: CollaboraSettings,
    status_label: String,
    status_detail: String,
    app_cfg: AppConfigs,
    branding_app_name: String,
    branding_github_url: String,
    branding_tagline: String,
    external_url: String,
}

/// Load one `admin_kv` value by key, if present.
async fn load_admin_kv(pool: &sqlx::SqlitePool, key: &str) -> Result<Option<String>, AppError> {
    let row = sqlx::query("SELECT value_json FROM admin_kv WHERE key = ?")
        .bind(key)
        .fetch_optional(pool)
        .await
        .map_err(AppError::Database)?;
    Ok(row.map(|row| row.get::<String, _>("value_json")))
}

/// Upsert one `admin_kv` value.
async fn save_admin_kv(
    pool: &sqlx::SqlitePool,
    key: &str,
    json: &str,
    by: &str,
) -> Result<(), AppError> {
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    sqlx::query(
        "INSERT INTO admin_kv (key, value_json, updated_at, updated_by) \
         VALUES (?, ?, ?, ?) \
         ON CONFLICT(key) DO UPDATE SET \
         value_json = excluded.value_json, \
         updated_at = excluded.updated_at, \
         updated_by = excluded.updated_by",
    )
    .bind(key)
    .bind(json)
    .bind(now)
    .bind(by)
    .execute(pool)
    .await
    .map_err(AppError::Database)?;
    Ok(())
}

/// Saved Collabora settings, falling back to `config.toml` until the first
/// admin save.
async fn load_collabora(
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
) -> Result<CollaboraSettings, AppError> {
    if let Some(json) = load_admin_kv(pool, COLLABORA_KEY).await?
        && let Ok(settings) = serde_json::from_str::<CollaboraSettings>(&json)
    {
        return Ok(settings);
    }
    Ok(CollaboraSettings {
        collabora_url: config.integrations.collabora_url.clone(),
        collabora_public_url: config.integrations.collabora_public_url.clone(),
        collabora_wopi_enabled: config.integrations.collabora_wopi_enabled,
        collabora_allow_insecure_tls: config.integrations.collabora_allow_insecure_tls,
    })
}

/// Saved app & web-UI config, falling back to built-in defaults.
async fn load_app_configs(pool: &sqlx::SqlitePool) -> Result<AppConfigs, AppError> {
    if let Some(json) = load_admin_kv(pool, APP_CONFIGS_KEY).await?
        && let Ok(cfg) = serde_json::from_str::<AppConfigs>(&json)
    {
        return Ok(cfg);
    }
    Ok(AppConfigs::default())
}

/// Probe `{collabora_url}/hosting/discovery` and classify the server as
/// Online / Offline / Unconfigured. The probe is capped at
/// [`PROBE_TIMEOUT_SECS`] so a hung Collabora cannot stall the admin page.
async fn probe_status(settings: &CollaboraSettings) -> (String, String) {
    let url = settings.collabora_url.trim();
    if url.is_empty() {
        return (
            "Unconfigured".to_string(),
            "Set the Collabora URL below to enable WOPI editing.".to_string(),
        );
    }
    let discovery = format!("{}/hosting/discovery", url.trim_end_matches('/'));
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(PROBE_TIMEOUT_SECS))
        .danger_accept_invalid_certs(settings.collabora_allow_insecure_tls)
        .build()
    {
        Ok(client) => client,
        Err(err) => return ("Offline".to_string(), format!("client error: {err}")),
    };
    match client.get(&discovery).send().await {
        Ok(resp) if resp.status().is_success() => {
            let apps = match resp.text().await {
                Ok(body) => body.matches("<app ").count(),
                Err(_) => 0,
            };
            if apps > 0 {
                ("Online".to_string(), format!("{apps} apps advertised"))
            } else {
                (
                    "Online".to_string(),
                    "discovery endpoint reachable".to_string(),
                )
            }
        }
        Ok(resp) => ("Offline".to_string(), format!("HTTP {}", resp.status())),
        Err(err) => ("Offline".to_string(), format!("{err}")),
    }
}

/// Render the integrations page; shared by the page handler and the two
/// save handlers so every response carries the live status badge.
async fn render_integrations(
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    admin: &UserRow,
    message: String,
    message_error: bool,
) -> HttpResponse {
    // A failed settings load must not JSON-escape the page (F-4 class):
    // fall back to the config.toml/defaults and surface the error in the
    // banner instead.
    let mut message = message;
    let mut message_error = message_error;
    let settings = match load_collabora(pool, config).await {
        Ok(settings) => settings,
        Err(err) => {
            message = err.user_message();
            message_error = true;
            CollaboraSettings {
                collabora_url: config.integrations.collabora_url.clone(),
                collabora_public_url: config.integrations.collabora_public_url.clone(),
                collabora_wopi_enabled: config.integrations.collabora_wopi_enabled,
                collabora_allow_insecure_tls: config.integrations.collabora_allow_insecure_tls,
            }
        }
    };
    let app_cfg = match load_app_configs(pool).await {
        Ok(cfg) => cfg,
        Err(err) => {
            message = err.user_message();
            message_error = true;
            AppConfigs::default()
        }
    };
    let (status_label, status_detail) = probe_status(&settings).await;
    render(IntegrationsTemplate {
        page: PageContext::from_user_with_config(admin, "admin", config),
        admin_tab: "integrations",
        message,
        message_error,
        settings,
        status_label,
        status_detail,
        app_cfg,
        branding_app_name: config.branding.app_name.clone(),
        branding_github_url: config.branding.github_url.clone(),
        branding_tagline: config.branding.tagline.clone(),
        external_url: config.server.external_url.clone(),
    })
}

/// Body of `POST /admin/integrations/collabora`.
#[derive(serde::Deserialize)]
pub struct CollaboraForm {
    #[serde(default)]
    collabora_url: String,
    #[serde(default)]
    collabora_public_url: String,
    #[serde(default)]
    collabora_wopi_enabled: bool,
    #[serde(default)]
    collabora_allow_insecure_tls: bool,
}

/// Body of `POST /admin/integrations/apps`.
#[derive(serde::Deserialize)]
pub struct AppConfigsForm {
    image_editor_max_mp: u32,
    #[serde(default)]
    archive_compression: bool,
    share_expiry_days: u32,
}

/// `GET /admin/integrations` — the integrations admin page.
pub async fn integrations_page(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    let admin = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(admin) => admin,
        Err(err) => return ui_auth_error(err, &req),
    };
    render_integrations(pool.get_ref(), &config, &admin, String::new(), false).await
}

/// `POST /admin/integrations/collabora` — persist the Collabora/WOPI card.
pub async fn save_collabora(
    req: HttpRequest,
    form: web::Form<CollaboraForm>,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    wopi: web::Data<wopi::WopiState>,
) -> HttpResponse {
    let admin = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(admin) => admin,
        Err(err) => return ui_auth_error(err, &req),
    };
    let url = form.collabora_url.trim().to_string();
    if !url.is_empty() && !(url.starts_with("http://") || url.starts_with("https://")) {
        return render_integrations(
            pool.get_ref(),
            &config,
            &admin,
            "collabora_url must be an http(s) URL".to_string(),
            true,
        )
        .await;
    }
    let settings = CollaboraSettings {
        collabora_url: url,
        collabora_public_url: form.collabora_public_url.trim().to_string(),
        collabora_wopi_enabled: form.collabora_wopi_enabled,
        collabora_allow_insecure_tls: form.collabora_allow_insecure_tls,
    };
    let json = match serde_json::to_string(&settings) {
        Ok(json) => json,
        Err(err) => {
            let message = format!("serialize collabora settings: {err}");
            return render_integrations(pool.get_ref(), &config, &admin, message, true).await;
        }
    };
    if let Err(err) = save_admin_kv(pool.get_ref(), COLLABORA_KEY, &json, &admin.username).await {
        let message = err.user_message();
        return render_integrations(pool.get_ref(), &config, &admin, message, true).await;
    }
    // Phase 2.2: a saved Collabora configuration must take effect without
    // waiting for the discovery-cache TTL to expire — force a fresh probe
    // now. Its return value is intentionally discarded: the next status or
    // open call reads the refreshed cache.
    wopi.refresh_now(pool.get_ref(), &config).await;
    render_integrations(
        pool.get_ref(),
        &config,
        &admin,
        "Collabora settings saved".to_string(),
        false,
    )
    .await
}

/// `POST /admin/integrations/apps` — persist the app & web-UI config card.
pub async fn save_app_configs(
    req: HttpRequest,
    form: web::Form<AppConfigsForm>,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    let admin = match require_admin(&req, pool.get_ref(), &config).await {
        Ok(admin) => admin,
        Err(err) => return ui_auth_error(err, &req),
    };
    if form.image_editor_max_mp == 0 || form.image_editor_max_mp > 100 {
        return render_integrations(
            pool.get_ref(),
            &config,
            &admin,
            "image_editor_max_mp must be between 1 and 100".to_string(),
            true,
        )
        .await;
    }
    if form.share_expiry_days > 3650 {
        return render_integrations(
            pool.get_ref(),
            &config,
            &admin,
            "share_expiry_days must be between 0 and 3650".to_string(),
            true,
        )
        .await;
    }
    let cfg = AppConfigs {
        image_editor_max_mp: form.image_editor_max_mp,
        archive_compression: form.archive_compression,
        share_expiry_days: form.share_expiry_days,
    };
    let json = match serde_json::to_string(&cfg) {
        Ok(json) => json,
        Err(err) => {
            let message = format!("serialize app configs: {err}");
            return render_integrations(pool.get_ref(), &config, &admin, message, true).await;
        }
    };
    if let Err(err) = save_admin_kv(pool.get_ref(), APP_CONFIGS_KEY, &json, &admin.username).await {
        let message = err.user_message();
        return render_integrations(pool.get_ref(), &config, &admin, message, true).await;
    }
    render_integrations(
        pool.get_ref(),
        &config,
        &admin,
        "App configs saved".to_string(),
        false,
    )
    .await
}

/// `POST /admin/integrations/collabora/test` — run the discovery probe and
/// return an HTML fragment for inline HTMX swap (the plan's "Test Discovery
/// Now" button).
pub async fn test_discovery(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
) -> HttpResponse {
    if let Err(err) = require_admin(&req, pool.get_ref(), &config).await {
        return ui_auth_error(err, &req);
    }
    let settings = match load_collabora(pool.get_ref(), &config).await {
        Ok(settings) => settings,
        Err(err) => {
            // The probe endpoint swaps an HTML fragment, so degrade into
            // the same fragment rather than a JSON error body (F-4 class).
            return discovery_fragment("Error", &err.user_message());
        }
    };
    let (label, detail) = probe_status(&settings).await;
    discovery_fragment(&label, &detail)
}

/// The inline HTMX fragment for the discovery probe result. Shared by the
/// success and degraded-error paths so the swap target stays identical.
fn discovery_fragment(label: &str, detail: &str) -> HttpResponse {
    HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(format!(
            "<div id=\"discovery-result\" role=\"status\" class=\"rounded border border-light-outline-variant dark:border-dark-outline-variant bg-light-surface-container-lowest dark:bg-dark-surface-container-lowest px-gutter-md py-gutter-sm font-body text-body-sm text-light-on-surface dark:text-dark-on-surface\">{label} — {detail}</div>"
        ))
}
