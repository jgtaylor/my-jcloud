//! Collabora Online / WOPI integration (task A5).
//!
//! This module owns everything that speaks the WOPI protocol on my-jcloud's
//! side:
//!
//! * [`WopiState`] — discovery cache + status snapshot against a configured
//!   Collabora server (`/hosting/discovery`), with an `admin_kv` override
//!   layer on top of `config.toml` (the admin integrations form persists to
//!   `admin_kv` key `collabora_wopi`; fields absent there fall back to the
//!   compiled-in config).
//! * [`tokens`] — HMAC-SHA256-signed, expiring access tokens minted by
//!   `/files/wopi/open` and verified by every WOPI callback.
//! * [`handlers`] — the WOPI callback endpoints (CheckFileInfo, GetFile,
//!   PutFile, lock operations) plus the session-authenticated
//!   `/files/wopi/open` launch page and `/files/wopi/status` probe.

pub mod handlers;
pub mod tokens;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sqlx::{Row, SqlitePool};
use tokio::sync::RwLock;

use crate::config::AppConfig;

/// One `<action>` row parsed from Collabora's discovery XML.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WopiAction {
    /// `urlsrc` template for editing (WOPI `name="edit"`), placeholders
    /// stripped.
    pub edit_url: Option<String>,
    /// `urlsrc` template for viewing (WOPI `name="view"`), placeholders
    /// stripped.
    pub view_url: Option<String>,
}

/// Public snapshot of the Collabora integration state (task A5 spec).
#[derive(Debug, Clone, Default)]
pub struct WopiSnapshot {
    /// Whether a Collabora URL is configured (config.toml or admin_kv).
    pub configured: bool,
    /// Whether the most recent discovery probe succeeded.
    pub online: bool,
    /// File extensions with a known Collabora action.
    pub extensions: Vec<String>,
    /// Error message from the last failed probe (`None` when healthy).
    pub last_error: Option<String>,
}

impl WopiSnapshot {
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "configured": self.configured,
            "online": self.online,
            "extensions": self.extensions,
            "last_error": self.last_error,
        })
    }
}

/// The effective Collabora configuration: `admin_kv` fields override
/// `config.integrations` field-by-field; the secret comes from config.toml
/// or an ephemeral per-process secret when unset.
#[derive(Debug, Clone)]
pub struct EffectiveWopiConfig {
    /// Collabora base URL (private; the server fetches discovery here).
    pub url: String,
    /// Public URL browsers are told to load (may rewrite hosts).
    pub public_url: String,
    /// Integration kill-switch (config or admin_kv).
    pub enabled: bool,
    /// HMAC secret for access tokens.
    pub secret: String,
    /// Accept self-signed Certs for the discovery probe.
    pub allow_insecure_tls: bool,
    /// Cache TTL for discovery results.
    pub ttl: Duration,
}

/// `admin_kv` key written by the admin integrations form.
pub const ADMIN_KV_KEY: &str = "collabora_wopi";

struct DiscoveryCache {
    checked_at: Option<Instant>,
    configured: bool,
    online: bool,
    last_error: Option<String>,
    actions: HashMap<String, WopiAction>,
}

/// Shared WOPI integration state, installed as `web::Data`.
///
/// The discovery cache is refreshed lazily: any call that needs live state
/// (`status_snapshot`, `action`) probes Collabora when the cache is older
/// than the configured TTL.
#[derive(Clone)]
pub struct WopiState {
    cache: Arc<RwLock<DiscoveryCache>>,
    /// Used when `config.integrations.collabora_wopi_secret` is empty:
    /// tokens signed with it die with the process (defensible default —
    /// recording that an operator can set a durable secret in config.toml).
    ephemeral_secret: String,
}

impl WopiState {
    /// Build an empty state with a fresh ephemeral signing secret.
    #[must_use]
    pub fn new() -> Self {
        Self::with_secret(uuid::Uuid::now_v7().to_string())
    }

    /// Build a state that signs with a caller-chosen secret (used by tests
    /// and, if ever needed, by an operator supplying a secret through code).
    #[must_use]
    pub fn with_secret(secret: impl Into<String>) -> Self {
        Self {
            cache: Arc::new(RwLock::new(DiscoveryCache {
                checked_at: None,
                configured: false,
                online: false,
                last_error: None,
                actions: HashMap::new(),
            })),
            ephemeral_secret: secret.into(),
        }
    }

    /// Resolve the effective configuration (admin_kv overrides config.toml).
    pub async fn effective(&self, pool: &SqlitePool, config: &AppConfig) -> EffectiveWopiConfig {
        let integrations = &config.integrations;
        let mut url = integrations.collabora_url.clone();
        let mut public_url = integrations.collabora_public_url.clone();
        let mut enabled = integrations.collabora_wopi_enabled;
        let mut allow_insecure_tls = integrations.collabora_allow_insecure_tls;

        if let Ok(Some(row)) = sqlx::query("SELECT value_json FROM admin_kv WHERE key = ?")
            .bind(ADMIN_KV_KEY)
            .fetch_optional(pool)
            .await
        {
            let raw: String = row.get("value_json");
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) {
                let str_field = |key: &str, fallback: &str| {
                    value
                        .get(key)
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or(fallback)
                        .to_string()
                };
                let bool_field = |key: &str, fallback: bool| {
                    value
                        .get(key)
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(fallback)
                };
                url = str_field("collabora_url", &url);
                public_url = str_field("collabora_public_url", &public_url);
                enabled = bool_field("collabora_wopi_enabled", enabled);
                allow_insecure_tls = bool_field("collabora_allow_insecure_tls", allow_insecure_tls);
            }
        }

        let secret = if integrations.collabora_wopi_secret.is_empty() {
            self.ephemeral_secret.clone()
        } else {
            integrations.collabora_wopi_secret.clone()
        };

        EffectiveWopiConfig {
            url,
            public_url,
            enabled,
            secret,
            allow_insecure_tls,
            ttl: Duration::from_secs(integrations.collabora_discovery_ttl_secs.max(5)),
        }
    }

    /// Cached status snapshot; probes Collabora when the cache is stale or
    /// never populated.
    pub async fn status_snapshot(&self, pool: &SqlitePool, config: &AppConfig) -> WopiSnapshot {
        let eff = self.effective(pool, config).await;
        {
            let cache = self.cache.read().await;
            if let Some(checked_at) = cache.checked_at
                && checked_at.elapsed() < eff.ttl
            {
                return self.snapshot_of(&cache);
            }
        }
        self.refresh(pool, config).await
    }

    /// Force a fresh discovery probe regardless of the TTL.
    pub async fn refresh_now(&self, pool: &SqlitePool, config: &AppConfig) -> WopiSnapshot {
        self.refresh(pool, config).await
    }

    /// The [`WopiAction`] known for `ext`, probing when the cache is stale.
    pub async fn action(
        &self,
        pool: &SqlitePool,
        config: &AppConfig,
        ext: &str,
    ) -> Option<WopiAction> {
        let eff = self.effective(pool, config).await;
        let stale = {
            let cache = self.cache.read().await;
            match cache.checked_at {
                Some(checked_at) => checked_at.elapsed() >= eff.ttl,
                None => true,
            }
        };
        if stale {
            self.refresh(pool, config).await;
        }
        let cache = self.cache.read().await;
        cache.actions.get(&ext.to_lowercase()).cloned()
    }

    async fn refresh(&self, pool: &SqlitePool, config: &AppConfig) -> WopiSnapshot {
        let eff = self.effective(pool, config).await;
        let mut cache = self.cache.write().await;
        cache.checked_at = Some(Instant::now());
        cache.configured = eff.enabled && !eff.url.is_empty();
        if !cache.configured {
            cache.online = false;
            cache.last_error = None;
            cache.actions.clear();
            return self.snapshot_of(&cache);
        }
        match probe(&eff).await {
            Ok(actions) => {
                cache.online = true;
                cache.last_error = None;
                cache.actions = actions;
            }
            Err(message) => {
                cache.online = false;
                cache.last_error = Some(message);
            }
        }
        self.snapshot_of(&cache)
    }

    fn snapshot_of(&self, cache: &DiscoveryCache) -> WopiSnapshot {
        let mut extensions: Vec<String> = cache.actions.keys().cloned().collect();
        extensions.sort();
        WopiSnapshot {
            configured: cache.configured,
            online: cache.online,
            extensions,
            last_error: cache.last_error.clone(),
        }
    }
}

impl Default for WopiState {
    fn default() -> Self {
        Self::new()
    }
}

/// Fetch `{url}/hosting/discovery` and parse the action map.
async fn probe(eff: &EffectiveWopiConfig) -> Result<HashMap<String, WopiAction>, String> {
    let builder = reqwest::Client::builder().timeout(Duration::from_secs(5));
    let client = if eff.allow_insecure_tls {
        builder
            .danger_accept_invalid_certs(true)
            .danger_accept_invalid_hostnames(true)
            .build()
    } else {
        builder.build()
    }
    .map_err(|e| format!("discovery client: {e}"))?;

    let endpoint = format!("{}/hosting/discovery", eff.url.trim_end_matches('/'));
    let response = client
        .get(&endpoint)
        .send()
        .await
        .map_err(|e| format!("discovery request failed: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("discovery returned HTTP {status}"));
    }
    let body = response
        .text()
        .await
        .map_err(|e| format!("discovery body: {e}"))?;

    let mut actions = parse_discovery_xml(&body);
    if actions.is_empty() {
        return Err("discovery XML contained no actions".to_string());
    }
    if !eff.public_url.is_empty() {
        for action in actions.values_mut() {
            if let Some(url) = action.edit_url.take() {
                action.edit_url = Some(rewrite_host(&url, &eff.public_url));
            }
            if let Some(url) = action.view_url.take() {
                action.view_url = Some(rewrite_host(&url, &eff.public_url));
            }
        }
    }
    Ok(actions)
}

/// Parse a Collabora `/hosting/discovery` XML document into an extension →
/// action map. Pure function so the parser is unit-testable without a live
/// Collabora (task A5 spec).
pub fn parse_discovery_xml(xml: &str) -> HashMap<String, WopiAction> {
    let mut actions: HashMap<String, WopiAction> = HashMap::new();
    let mut reader = quick_xml::Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(quick_xml::events::Event::Start(e)) | Ok(quick_xml::events::Event::Empty(e)) => {
                if local_name(e.name()).as_str() != "action" {
                    continue;
                }
                let mut ext: Option<String> = None;
                let mut name: Option<String> = None;
                let mut urlsrc: Option<String> = None;
                for attr in e.attributes().flatten() {
                    match local_name(attr.key).as_str() {
                        "ext" => ext = Some(attr.value.into_owned()),
                        "name" => name = Some(attr.value.into_owned()),
                        "urlsrc" => urlsrc = Some(attr.value.into_owned()),
                        _ => {}
                    }
                }
                if let (Some(ext), Some(name), Some(url)) = (ext, name, urlsrc) {
                    let url = strip_placeholders(&decode_entities(&url));
                    let entry = actions.entry(ext.to_lowercase()).or_default();
                    match name.as_str() {
                        "edit" => entry.edit_url = Some(url),
                        "view" => entry.view_url = Some(url),
                        _ => {}
                    }
                }
            }
            Ok(quick_xml::events::Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
    }
    actions
}

fn local_name(name: quick_xml::name::QName) -> String {
    name.local_name().into_inner().to_string()
}

/// Decode the XML entities that can appear in attribute values (`&lt;`,
/// `&gt;`, `&quot;`, `&apos;`, `&amp;` — `&amp;` last so `&amp;lt;` does not
/// collapse into `<`).
fn decode_entities(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Strip WOPI placeholder query templates (`<rs=DC_LANG&>` style) from a
/// urlsrc: drop every `key=<...>` pair whose value contains an angle-bracket
/// placeholder. The surviving query (e.g. `?WOPISrc=`) is kept.
fn strip_placeholders(url: &str) -> String {
    let Some((base, query)) = url.split_once('?') else {
        return url.to_string();
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.contains('<'))
        .collect();
    if kept.is_empty() {
        base.to_string()
    } else {
        format!("{base}?{}", kept.join("&"))
    }
}

/// Replace the scheme://authority of `url` with that of `public_url`
/// (paths and query survive), so browser-facing URLs point at the
/// operator's public Collabora hostname.
fn rewrite_host(url: &str, public_url: &str) -> String {
    let Some((_, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let Some((_, tail)) = rest.split_once('/') else {
        return url.to_string();
    };
    let Some((pub_scheme, pub_rest)) = public_url.split_once("://") else {
        return url.to_string();
    };
    let pub_authority = pub_rest.trim_end_matches('/');
    let pub_authority = pub_authority.split('/').next().unwrap_or(pub_authority);
    format!("{pub_scheme}://{pub_authority}/{tail}")
}

/// JSON body for `/files/wopi/status` and the offline open page.
pub(crate) fn snapshot_json(snapshot: &WopiSnapshot) -> serde_json::Value {
    snapshot.to_json()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_xml_extracts_actions_and_strips_placeholders() {
        let xml = r#"
            <wopi-discovery>
              <net-zone name="external-https">
                <app name="WOPI" urlsrc="https://collab.internal/browser/dist/all?WOPISrc=&lt;dc&gt;">
                  <action name="edit" ext="docx" urlsrc="https://collab.internal/browser/dist/all?WOPISrc=&lt;dc&gt;&amp;close=1"/>
                  <action name="view" ext="docx" urlsrc="https://collab.internal/browser/dist/all?WOPISrc=&lt;dc&gt;"/>
                  <action name="edit" ext="doc" urlsrc="https://collab.internal/browser/dist/all?WOPISrc=&lt;dc&gt;"/>
                </app>
              </net-zone>
            </wopi-discovery>"#;
        let actions = parse_discovery_xml(xml);
        assert_eq!(actions.len(), 2, "docx + doc");
        let docx = actions.get("docx").expect("docx");
        assert_eq!(
            docx.edit_url.as_deref(),
            Some("https://collab.internal/browser/dist/all?close=1")
        );
        assert_eq!(
            docx.view_url.as_deref(),
            Some("https://collab.internal/browser/dist/all")
        );
        assert!(actions.contains_key("doc"));
    }

    #[test]
    fn host_rewrite_swaps_scheme_and_authority() {
        assert_eq!(
            rewrite_host(
                "https://collab.internal:9980/browser/dist/all?WOPISrc=x",
                "https://collab.example.com/online"
            ),
            "https://collab.example.com/browser/dist/all?WOPISrc=x"
        );
    }
}
