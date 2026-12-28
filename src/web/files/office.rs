//! Lightweight office preview (task A3): extract a readable text snippet
//! from OOXML/ODF documents in pure Rust (`zip` + `quick-xml`) — no
//! LibreOffice required. Collabora/WOPI (task A5) handles full editing.
//!
//! Guardrails per the plan: source file <= 25 MiB, any single XML entry read
//! with at most 2 MiB (`Read::take`), and the rendered snippet capped at
//! 32 KiB / 400 lines with a `truncated` flag.

use std::io::Read;

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use quick_xml::Reader;
use quick_xml::events::Event;

use crate::{
    config::AppConfig,
    error::AppError,
    web::{size_display, web_context},
    webdav::storage,
};

use super::FileQuery;

/// Largest source document accepted for preview.
const MAX_SOURCE_BYTES: u64 = 25 * 1024 * 1024;
/// Largest single XML entry read out of the archive.
const MAX_XML_ENTRY_BYTES: u64 = 2 * 1024 * 1024;
/// Snippet byte cap.
const MAX_SNIPPET_BYTES: usize = 32 * 1024;
/// Snippet line cap.
const MAX_SNIPPET_LINES: usize = 400;
/// xlsx grid limits (rows x columns).
const XLSX_MAX_ROWS: usize = 100;
const XLSX_MAX_COLS: usize = 20;

/// Extensions with a pure-Rust text extractor.
fn office_kind(ext: &str) -> Option<&'static str> {
    match ext {
        "docx" | "pptx" | "xlsx" | "odt" | "ods" | "odp" => Some("office"),
        _ => None,
    }
}

/// `GET /files/office-preview?file=<rel>` — JSON snippet + Collabora status.
pub async fn office_preview(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    file: web::Query<FileQuery>,
) -> HttpResponse {
    let rel = file.file.clone();
    let result: Result<serde_json::Value, AppError> = async {
        let (_user, root) = web_context(&req, pool.get_ref(), &config).await?;
        let abs = storage::resolve_within(&root, &rel).await?;
        let meta = std::fs::metadata(&abs).map_err(|e| storage::fs_error(e, &abs))?;
        if meta.len() > MAX_SOURCE_BYTES {
            return Err(AppError::BadRequest(format!(
                "'{rel}' is {} — previews are capped at 25 MiB",
                size_display(meta.len() as i64)
            )));
        }
        let ext = abs
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if office_kind(&ext).is_none() {
            return Err(AppError::BadRequest(format!(
                "no office preview for '.{ext}' files"
            )));
        }
        // Read the archive and extract off the runtime thread.
        let abs_for_task = abs.clone();
        let bytes = tokio::task::spawn_blocking(move || std::fs::read(&abs_for_task))
            .await
            .map_err(|e| AppError::Internal(format!("preview read join error: {e}")))?
            .map_err(|e| storage::fs_error(e, &abs))?;
        let (snippet, truncated) =
            tokio::task::spawn_blocking(move || extract_preview(&ext, &bytes))
                .await
                .map_err(|e| AppError::Internal(format!("preview extract join error: {e}")))?
                .map_err(|e| AppError::Internal(format!("preview extract error: {e}")))?;

        // Collabora status: `configured` comes from the effective config.
        // Live online status + the open URL land with task A5's WopiState
        // (discovery cache); until then they are reported as offline/none so
        // the UI can grey the "Edit File" action out consistently.
        let integ = &config.integrations;
        let collabora_configured = integ.collabora_wopi_enabled && !integ.collabora_url.is_empty();

        Ok(serde_json::json!({
            "name": abs.file_name().and_then(|n| n.to_str()).unwrap_or(&rel),
            "rel": rel,
            "kind": "office",
            "size_display": size_display(meta.len() as i64),
            "snippet": snippet,
            "truncated": truncated,
            "collabora_configured": collabora_configured,
            "collabora_online": false,
            "collabora_open_url": Option::<String>::None,
        }))
    }
    .await;
    match result {
        Ok(value) => HttpResponse::Ok().json(value),
        Err(err) => err.error_response(),
    }
}

/// Dispatch on extension; returns `(snippet, truncated)`.
fn extract_preview(ext: &str, bytes: &[u8]) -> std::io::Result<(String, bool)> {
    let lines = match ext {
        "docx" => {
            let xml = read_entry(bytes, "word/document.xml")?;
            ooxml_lines(&xml, &["t"], &["p"])
        }
        "pptx" => {
            let slides: Vec<(String, Vec<u8>)> = {
                let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
                let mut found = Vec::new();
                for i in 0..archive.len() {
                    let mut entry = archive.by_index(i)?;
                    let name = entry.name().to_string();
                    if is_slide_name(&name) {
                        let mut limited = entry.by_ref().take(MAX_XML_ENTRY_BYTES);
                        let mut buf = Vec::new();
                        limited.read_to_end(&mut buf)?;
                        found.push((name, buf));
                    }
                }
                found.sort_by(|a, b| a.0.cmp(&b.0));
                found
            };
            let mut lines = Vec::new();
            for (_, xml) in slides.iter() {
                lines.push("--- slide ---".to_string());
                lines.extend(ooxml_lines(xml, &["t"], &["p"]));
            }
            lines
        }
        "xlsx" => {
            let shared = read_entry(bytes, "xl/sharedStrings.xml").ok();
            let sheet = read_entry(bytes, "xl/worksheets/sheet1.xml")?;
            xlsx_lines(shared.as_deref(), &sheet)
        }
        "odt" | "odp" | "ods" => {
            let xml = read_entry(bytes, "content.xml")?;
            ooxml_lines(&xml, &["p", "h"], &["p", "h"])
        }
        _ => Vec::new(),
    };
    Ok(cap_snippet(lines))
}

/// `ppt/slides/slideN.xml` (not `slideLayoutN.xml` / `slideMasterN.xml`).
fn is_slide_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("ppt/slides/slide") else {
        return false;
    };
    let stem = rest.strip_suffix(".xml").unwrap_or(rest);
    !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_digit())
}

/// Read one archive entry, capped at [`MAX_XML_ENTRY_BYTES`].
fn read_entry(bytes: &[u8], name: &str) -> std::io::Result<Vec<u8>> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
    let mut entry = archive
        .by_name(name)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::NotFound, name))?;
    let mut limited = entry.by_ref().take(MAX_XML_ENTRY_BYTES);
    let mut buf = Vec::new();
    limited.read_to_end(&mut buf)?;
    Ok(buf)
}

/// Collect the text of `text_tags` runs, accumulating runs within a paragraph
/// and breaking lines at `para_tags` element boundaries (OOXML `<w:t>`/`<w:p>`,
/// DrawingML `<a:t>`/`<a:p>`, ODF `<text:p>`/`<text:h>`).
fn ooxml_lines(xml: &[u8], text_tags: &[&str], para_tags: &[&str]) -> Vec<String> {
    let mut reader = Reader::from_reader(xml);
    // Do NOT trim text events: run-splitting `<w:t xml:space="preserve">`
    // spaces matter for joining words. Each completed line is trimmed on
    // flush instead.
    reader.config_mut().trim_text(false);
    let mut buf: Vec<u8> = Vec::new();
    let mut in_text = false;
    let mut current = String::new();
    let mut lines: Vec<String> = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = local_name(e.name());
                if text_tags.contains(&local.as_str()) {
                    // Accumulate: consecutive runs belong to one line.
                    in_text = true;
                } else if para_tags.contains(&local.as_str()) {
                    flush_line(&mut lines, &mut current);
                }
            }
            Ok(Event::Empty(e)) => {
                let local = local_name(e.name());
                if para_tags.contains(&local.as_str()) {
                    flush_line(&mut lines, &mut current);
                }
            }
            Ok(Event::Text(e)) => {
                if in_text {
                    current.push_str(&e.xml10_content());
                }
            }
            Ok(Event::End(e)) => {
                let local = local_name(e.name());
                if text_tags.contains(&local.as_str()) {
                    in_text = false;
                }
                // ODF uses the same tags for text and paragraphs: flush on
                // the close in both cases.
                if para_tags.contains(&local.as_str()) {
                    flush_line(&mut lines, &mut current);
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break, // malformed XML: keep what we have
            _ => {}
        }
    }
    flush_line(&mut lines, &mut current);
    lines.retain(|l| !l.trim().is_empty());
    lines
}

fn local_name(name: quick_xml::name::QName) -> String {
    name.local_name().into_inner().to_string()
}

fn flush_line(lines: &mut Vec<String>, current: &mut String) {
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        lines.push(trimmed.to_string());
    }
    current.clear();
}

/// Shared-strings table: one entry per `<si>`, concatenating its `<t>` runs.
fn shared_strings(xml: &[u8]) -> Vec<String> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);
    let mut buf: Vec<u8> = Vec::new();
    let mut strings = Vec::new();
    let mut current = String::new();
    let mut in_si = false;
    let mut in_t = false;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match local_name(e.name()).as_str() {
                "si" => {
                    in_si = true;
                    current.clear();
                }
                "t" if in_si => in_t = true,
                _ => {}
            },
            Ok(Event::Text(e)) => {
                if in_t {
                    current.push_str(&e.xml10_content());
                }
            }
            Ok(Event::End(e)) => match local_name(e.name()).as_str() {
                "t" => in_t = false,
                "si" => {
                    in_si = false;
                    strings.push(current.trim().to_string());
                    current.clear();
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
    }
    strings
}

/// Worksheet grid: resolve `<c>` cells (shared-string or inline) into a
/// rows x cols grid of at most `XLSX_MAX_ROWS` x `XLSX_MAX_COLS`, rendered
/// tab-separated.
fn xlsx_lines(shared: Option<&[u8]>, sheet: &[u8]) -> Vec<String> {
    let shared = shared.map(shared_strings).unwrap_or_default();
    let mut reader = Reader::from_reader(sheet);
    reader.config_mut().trim_text(true);
    let mut buf: Vec<u8> = Vec::new();
    let mut rows: Vec<Vec<Option<String>>> = Vec::new();
    let mut row: Vec<Option<String>> = Vec::new();
    let mut in_row = false;
    // Per-cell state.
    let mut cell_type = String::new();
    let mut cell_col = 0usize;
    let mut in_v = false;
    let mut in_t = false;
    let mut value = String::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match local_name(e.name()).as_str() {
                "row" => {
                    in_row = true;
                    row = Vec::new();
                }
                "c" if in_row => {
                    cell_type = String::new();
                    cell_col = 0;
                    value.clear();
                    for attr in e.attributes().flatten() {
                        let key = local_name(attr.key);
                        match key.as_str() {
                            "t" => cell_type = attr.value.into_owned(),
                            "r" => cell_col = col_index(&attr.value),
                            _ => {}
                        }
                    }
                }
                "v" => in_v = true,
                "t" => in_t = true,
                _ => {}
            },
            Ok(Event::Text(e)) => {
                if in_v || in_t {
                    value.push_str(&e.xml10_content());
                }
            }
            Ok(Event::End(e)) => match local_name(e.name()).as_str() {
                "v" => in_v = false,
                "t" => in_t = false,
                "c" => {
                    let resolved = if cell_type == "s" {
                        value
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|idx| shared.get(idx).cloned())
                    } else {
                        Some(value.clone())
                    };
                    if resolved.is_some() {
                        while row.len() <= cell_col {
                            row.push(None);
                        }
                        row[cell_col] = resolved;
                    }
                    value.clear();
                }
                "row" => {
                    in_row = false;
                    if rows.len() < XLSX_MAX_ROWS {
                        rows.push(std::mem::take(&mut row));
                    }
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
    }
    rows.into_iter()
        .map(|row| {
            row.iter()
                .take(XLSX_MAX_COLS)
                .map(|cell| cell.as_deref().unwrap_or("").to_string())
                .collect::<Vec<_>>()
                .join("\t")
                .trim_end()
                .to_string()
        })
        .filter(|line| !line.is_empty())
        .collect()
}

/// Column index from a cell reference (`B12` -> 1); 0 when unparseable.
fn col_index(reference: &str) -> usize {
    let mut col = 0usize;
    for b in reference.bytes() {
        if b.is_ascii_alphabetic() {
            col = col
                .saturating_mul(26)
                .wrapping_add((b.to_ascii_lowercase() - b'a') as usize + 1);
        } else {
            break;
        }
    }
    col.saturating_sub(1)
}

/// Enforce the 32 KiB / 400-line caps, reporting whether content was cut.
fn cap_snippet(lines: Vec<String>) -> (String, bool) {
    let mut out = String::new();
    let mut truncated = false;
    for line in lines {
        if out.lines().count() >= MAX_SNIPPET_LINES
            || out.len() + line.len() + 1 > MAX_SNIPPET_BYTES
        {
            truncated = true;
            break;
        }
        out.push_str(&line);
        out.push('\n');
    }
    (out, truncated)
}
