//! Reader for external reverse-proxy access logs (Caddy JSON lines, Apache
//! Combined log format, or jcloud's own JSON-lines export), classified with
//! [`super::classifier`]. Only the newest tail of the file is read (2 MiB,
//! capped at [`MAX_LINES`] parsed records) so a large proxy log cannot
//! balloon request memory; unreadable/unconfigured/unparseable logs degrade
//! gracefully into an inline warning instead of failing the page.

use std::io::{Read, Seek, SeekFrom};

use super::classifier::{self, Classification};

/// Only the newest 2 MiB of the log file is read.
pub const TAIL_BYTES: u64 = 2 * 1024 * 1024;

/// At most this many parsed records are returned (the newest ones).
pub const MAX_LINES: usize = 5_000;

/// One parsed external log record, already classified.
#[derive(Debug, Clone)]
pub struct ExternalRecord {
    /// Timestamp as recorded by the proxy (best effort; empty when absent).
    pub ts: String,
    /// Client IP.
    pub ip: String,
    /// HTTP method.
    pub method: String,
    /// Request URI (query string included, as logged).
    pub uri: String,
    /// Response status.
    pub status: u16,
    /// Response size in bytes (0 when absent or `-`).
    pub bytes_sent: i64,
    /// User-Agent string (empty when absent).
    pub user_agent: String,
    /// Traffic classification of this record.
    pub classification: Classification,
}

/// Outcome of one external log read.
#[derive(Debug)]
pub struct ExternalLogPage {
    /// Parsed + classified records, oldest first, newest last, capped at
    /// [`MAX_LINES`].
    pub records: Vec<ExternalRecord>,
    /// True when the tail bound or the line cap dropped part of the file.
    pub truncated: bool,
    /// Inline warning when the log could not be read or contained no
    /// parseable lines (the page still renders).
    pub warning: Option<String>,
}

/// Read and classify an external proxy access log.
///
/// `format` is one of `caddy_json`, `apache_combined`, `jcloud_json` or
/// `auto` (detect from the first non-empty line: JSON objects are parsed as
/// JSON lines — both Caddy's flat `request>method` style and nested
/// `request` objects are supported — anything else as Apache Combined).
/// Unknown formats fall back to auto-detection.
pub async fn read_external_logs(path: &str, format: &str) -> ExternalLogPage {
    if path.trim().is_empty() {
        return degraded(
            "No external log path configured. Set admin_logs.external_log_path to read a \
             reverse-proxy access log.",
        );
    }

    let owned = path.to_string();
    let tail = tokio::task::spawn_blocking({
        let p = owned.clone();
        move || read_tail(&p)
    })
    .await;
    let (text, over_tail) = match tail {
        Ok(Ok(value)) => value,
        Ok(Err(err)) => {
            return degraded(&format!("External log could not be read ({owned}): {err}"));
        }
        Err(err) => {
            return degraded(&format!("External log read task failed ({owned}): {err}"));
        }
    };

    let json_mode = match format {
        "caddy_json" | "jcloud_json" => true,
        "apache_combined" => false,
        // auto / unknown: sniff the first non-empty line.
        _ => text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .is_some_and(|line| line.starts_with('{')),
    };

    let mut records: Vec<ExternalRecord> = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let parsed = if json_mode {
            parse_json_line(line)
        } else {
            parse_apache_line(line)
        };
        let Some((ts, ip, method, uri, status, bytes_sent, user_agent)) = parsed else {
            continue; // unparseable line: skip, never fail the whole read
        };
        let classification = classifier::classify(&method, &uri, status, &user_agent);
        records.push(ExternalRecord {
            ts,
            ip,
            method,
            uri,
            status,
            bytes_sent,
            user_agent,
            classification,
        });
    }

    let mut truncated = over_tail;
    if records.len() > MAX_LINES {
        // Logs are chronological: keep the newest records.
        records = records.split_off(records.len() - MAX_LINES);
        truncated = true;
    }

    if records.is_empty() {
        return ExternalLogPage {
            records,
            truncated,
            warning: Some(format!(
                "No parseable lines found in {owned} (format: {format})."
            )),
        };
    }

    ExternalLogPage {
        records,
        truncated,
        warning: None,
    }
}

fn degraded(message: &str) -> ExternalLogPage {
    ExternalLogPage {
        records: Vec::new(),
        truncated: false,
        warning: Some(message.to_string()),
    }
}

/// Read the newest [`TAIL_BYTES`] of the file, dropping a possibly partial
/// first line. Returns `(text, file_exceeded_tail_bound)`.
fn read_tail(path: &str) -> std::io::Result<(String, bool)> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let over_tail = len > TAIL_BYTES;
    if over_tail {
        file.seek(SeekFrom::End(-(TAIL_BYTES as i64)))?;
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if over_tail && let Some(pos) = text.find('\n') {
        text = text.split_off(pos + 1);
    }
    Ok((text, over_tail))
}

/// Parse one JSON log line in either Caddy (`request>method`,
/// `request>uri`, `remote_ip`, nested `request` object) or jcloud export
/// (`ip`, `method`, `path`) shape. `None` for malformed lines.
fn parse_json_line(line: &str) -> Option<(String, String, String, String, u16, i64, String)> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    let obj = value.as_object()?;

    let mut method = json_str(obj, &["request>method", "request.method", "method"]);
    let mut uri = json_str(obj, &["request>uri", "request.uri", "uri", "path"]);
    if (method.is_empty() || uri.is_empty())
        && let Some(request) = obj.get("request").and_then(serde_json::Value::as_object)
    {
        if method.is_empty() {
            method = json_str(request, &["method"]);
        }
        if uri.is_empty() {
            uri = json_str(request, &["uri"]);
        }
    }
    if method.is_empty() && uri.is_empty() {
        return None; // not an access-log record
    }

    let ip = json_str(obj, &["remote_ip", "client_ip", "ip", "request>remote_ip"]);
    let ts = json_str(obj, &["ts", "time"]);
    let user_agent = json_str(
        obj,
        &[
            "user_agent",
            "request>user_agent",
            "request>headers>user-agent",
        ],
    );
    let status = obj
        .get("status")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0)
        .try_into()
        .unwrap_or(0);
    let bytes_sent = obj
        .get("size")
        .and_then(serde_json::Value::as_i64)
        .or_else(|| obj.get("bytes_sent").and_then(serde_json::Value::as_i64))
        .unwrap_or(0);

    Some((ts, ip, method, uri, status, bytes_sent, user_agent))
}

fn json_str(obj: &serde_json::Map<String, serde_json::Value>, keys: &[&str]) -> String {
    for key in keys {
        if let Some(found) = obj.get(*key).and_then(serde_json::Value::as_str) {
            return found.to_string();
        }
    }
    String::new()
}

/// Parse one Apache Combined log line:
/// `IP ident authuser [date] "METHOD URI PROTO" status bytes "referer" "ua"`.
/// The IP is the first token before the request quote; the User-Agent is the
/// last quoted segment (only when three quoted segments are present).
fn parse_apache_line(line: &str) -> Option<(String, String, String, String, u16, i64, String)> {
    let q1 = line.find('"')?;
    let q2 = line[q1 + 1..].find('"')? + q1 + 1;

    let ip = line[..q1]
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    let request = &line[q1 + 1..q2];

    let tail = line[q2 + 1..].trim_start();
    let mut parts = tail.splitn(2, char::is_whitespace);
    let status: u16 = parts.next()?.trim().parse().ok()?;
    let bytes_sent: i64 = parts
        .next()
        .and_then(|rest| rest.split_whitespace().next())
        .map(|token| {
            if token == "-" {
                0
            } else {
                token.parse().unwrap_or(0)
            }
        })
        .unwrap_or(0);

    let ts = line
        .find('[')
        .and_then(|start| {
            line[start + 1..]
                .find(']')
                .map(|end| line[start + 1..start + 1 + end].to_string())
        })
        .unwrap_or_default();

    let user_agent = if line.matches('"').count() >= 6 {
        let q3 = line.rfind('"')?;
        let q4 = line[..q3].rfind('"')?;
        line[q4 + 1..q3].to_string()
    } else {
        String::new()
    };

    let mut request_parts = request.split_whitespace();
    let method = request_parts.next()?.to_string();
    let uri = request_parts.next()?.to_string();

    Some((ts, ip, method, uri, status, bytes_sent, user_agent))
}
