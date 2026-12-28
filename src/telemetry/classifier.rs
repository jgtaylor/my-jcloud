//! Deterministic traffic classification for telemetry events: manual
//! substring matching (no regex dependency) that assigns every request a
//! traffic class and, when it looks like a probe or attack, an attack tag.
//!
//! Tag priority: specific payloads first (`path_traversal`, `sqli_probe`,
//! `xss_probe`), then the known-scanner User-Agent (`bad_bot` — a stronger
//! statement about *who* is probing than the generic path), then generic
//! scanner paths (`scanner_probe`), then auth brute force. Probe-type tags
//! collapse to the `scanner_attack` traffic class; `auth_bruteforce` keeps
//! its natural path class so login analysis stays coherent.

/// The outcome of classifying one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Classification {
    /// Traffic class: `scanner_attack`, `webdav_sync`, `ocs_api`,
    /// `public_share`, `wopi`, `auth`, `health`, `web_ui` or `other`.
    pub traffic_class: &'static str,
    /// Attack tag when the request looks like a probe or attack:
    /// `path_traversal`, `sqli_probe`, `xss_probe`, `scanner_probe`,
    /// `bad_bot` or `auth_bruteforce`; `None` otherwise.
    pub attack_tag: Option<&'static str>,
}

/// Classify one request. `raw_uri` is the full URI including the query
/// string (probe payloads often live in the query); `user_agent` is the raw
/// header value. Matching is case-insensitive via lowercasing.
#[must_use]
pub fn classify(method: &str, raw_uri: &str, status: u16, user_agent: &str) -> Classification {
    let uri = raw_uri.to_ascii_lowercase();
    let ua = user_agent.to_ascii_lowercase();
    let path = uri.split(['?', '#']).next().unwrap_or("");

    let attack_tag = attack_tag(&uri, path, status, &ua);
    let traffic_class = match attack_tag {
        // Probe-type attacks are "bad traffic"; auth brute force keeps its
        // natural class so the login-analysis KPIs stay coherent.
        Some(tag) if tag != "auth_bruteforce" => "scanner_attack",
        _ => natural_class(method, path),
    };
    Classification {
        traffic_class,
        attack_tag,
    }
}

fn attack_tag(uri: &str, path: &str, status: u16, ua: &str) -> Option<&'static str> {
    if uri.contains("../") || uri.contains("%2e%2e") || uri.contains("/etc/passwd") {
        return Some("path_traversal");
    }
    if uri.contains("union select")
        || uri.contains("' or '1'='1")
        || uri.contains("sleep(")
        || uri.contains("information_schema")
    {
        return Some("sqli_probe");
    }
    if uri.contains("<script") || uri.contains("javascript:") || uri.contains("onerror=") {
        return Some("xss_probe");
    }
    if ["sqlmap", "nikto", "masscan", "zgrab", "nuclei", "wpscan"]
        .iter()
        .any(|bot| ua.contains(bot))
    {
        return Some("bad_bot");
    }
    if [
        "/.env",
        "/.git",
        "/wp-login",
        "/wp-admin",
        "/phpmyadmin",
        "/xmlrpc.php",
        "/actuator",
        "/cgi-bin",
    ]
    .iter()
    .any(|probe| uri.contains(probe))
    {
        return Some("scanner_probe");
    }
    if (status == 401 || status == 429)
        && (path.starts_with("/login") || path.starts_with("/remote.php/dav"))
    {
        return Some("auth_bruteforce");
    }
    None
}

fn natural_class(method: &str, path: &str) -> &'static str {
    let m = method.to_ascii_uppercase();
    if matches!(
        m.as_str(),
        "PROPFIND"
            | "PROPPATCH"
            | "MKCOL"
            | "COPY"
            | "MOVE"
            | "LOCK"
            | "UNLOCK"
            | "REPORT"
            | "MKCALENDAR"
    ) || path.starts_with("/remote.php/dav")
    {
        return "webdav_sync";
    }
    if path.starts_with("/ocs/") {
        return "ocs_api";
    }
    if path.starts_with("/s/") {
        return "public_share";
    }
    if path.starts_with("/wopi/") {
        return "wopi";
    }
    if path.starts_with("/login")
        || path.starts_with("/logout")
        || path.starts_with("/index.php/login")
    {
        return "auth";
    }
    if path.starts_with("/healthz") || path.starts_with("/status.php") {
        return "health";
    }
    if path == "/"
        || path.starts_with("/files")
        || path.starts_with("/admin")
        || path.starts_with("/settings")
        || path.starts_with("/trashbin")
        || path.starts_with("/share")
        || path.starts_with("/help")
        || path.starts_with("/index.php/core")
    {
        return "web_ui";
    }
    "other"
}
