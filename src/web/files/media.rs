//! Media preview page and the lazy details-box fragment.
use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use askama::Template;
use jcloud_media::{gather, media_kind};

use crate::{
    auth::users::UserRow,
    config::AppConfig,
    error::AppError,
    web::{PageContext, render, size_display, web_context},
    webdav::storage,
};

use super::{Crumb, FileQuery, breadcrumbs_for, mtime_epoch, resolve_dir};

#[derive(Template)]
#[template(path = "file_media.html")]
struct MediaTemplate {
    /// Shared chrome (identity + nav + quota widget) rendered by `base.html`.
    page: PageContext,
    rel: String,
    name: String,
    /// Path breadcrumb: one segment per ancestor directory + the file itself.
    breadcrumbs: Vec<Crumb>,
    /// `"image"`, `"video"`, or `"audio"` — selects the player markup.
    media_kind: String,
    /// Inline-streaming URL (`/files/download?file=…&inline=1`).
    src: String,
    download_href: String,
    size_display: String,
    mime: String,
    /// Lazy details-box fragment URL (`/files/details?file=…`): the media
    /// page renders a placeholder that HTMX swaps for the real box when it
    /// scrolls into view, so container parsing never blocks the page load.
    details_href: String,
    /// Server-side thumbnail URL (`/files/thumb?…`) when one can be generated
    /// — images always, audio when it carries cover art. Videos wait for the
    /// ffmpeg frame-grab follow-up.
    thumbnail_href: Option<String>,
}

/// The lazy details-box fragment (`GET /files/details`): the complete
/// replacement for the media page's details container.
#[derive(Template)]
#[template(path = "file_media_details.html")]
struct DetailsTemplate {
    name: String,
    /// Server-side thumbnail URL when one can be generated.
    thumbnail_href: Option<String>,
    /// `(label, value)` metadata pairs; empty when the format carries
    /// nothing parseable or the file is not media.
    meta_entries: Vec<(String, String)>,
}

/// Sidecar cache for `gather()` results: `<user thumbs>/gather/`, keyed by
/// (path hash, mtime, size) — the same invalidation as thumbnails. The
/// 30-day startup sweep treats it like any other cache directory inside the
/// user's tree.
fn gather_cache_path(
    thumbs_root: &std::path::Path,
    abs: &std::path::Path,
    mtime: i64,
    size: i64,
) -> std::path::PathBuf {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in abs.to_string_lossy().as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    thumbs_root
        .join("gather")
        .join(format!("{hash:016x}-{mtime}-{size}.json"))
}

fn gather_cache_read(path: &std::path::Path) -> Option<Vec<(String, String)>> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn gather_cache_write(path: &std::path::Path, entries: &[(String, String)]) {
    if let Some(parent) = path.parent()
        && std::fs::create_dir_all(parent).is_ok()
    {
        let json = serde_json::to_vec(entries).unwrap_or_default();
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, &json).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

/// `GET /files/details?file=<rel>` — HTMX fragment: the media page's details
/// box (thumbnail + EXIF/tags/codec info), loaded lazily when the box
/// scrolls into view. `gather()` runs behind the JSON sidecar cache and, on
/// a miss, on a blocking thread — parsing a large video's container takes
/// seconds and must not run on the page's critical path.
pub async fn details_fragment(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    file: web::Query<FileQuery>,
) -> HttpResponse {
    let result: Result<DetailsTemplate, AppError> = async {
        let (user, root) = web_context(&req, pool.get_ref(), &config).await?;
        let rel = file.file.trim_matches('/').to_string();
        if rel.is_empty() {
            return Err(AppError::BadRequest("'file' is required".to_string()));
        }
        let abs = resolve_dir(&root, &rel).await?;
        let meta = std::fs::metadata(&abs).map_err(|e| storage::fs_error(e, &abs))?;
        if meta.is_dir() {
            return Err(AppError::NotFound("details expect a file".to_string()));
        }
        let name = abs
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let mime = storage::mime_for(&abs);
        let thumbnail_href = match media_kind(&name, &mime) {
            Some("image") | Some("audio") => Some(format!(
                "/files/thumb?file={}&w=240",
                crate::web::url_encode_path(&rel)
            )),
            _ => None,
        };

        let mut meta_entries: Vec<(String, String)> = Vec::new();
        if media_kind(&name, &mime).is_some() {
            let mtime = mtime_epoch(&meta);
            let size = meta.len() as i64;
            let cache_path = gather_cache_path(
                &super::thumbs::user_thumbs_root(&config, &user.username, &user.id),
                &abs,
                mtime,
                size,
            );
            if let Some(entries) = gather_cache_read(&cache_path) {
                meta_entries = entries;
            } else {
                let abs2 = abs.clone();
                let gathered = tokio::task::spawn_blocking(move || gather(&abs2))
                    .await
                    .map_err(|e| AppError::Internal(format!("gather task join error: {e}")))?;
                meta_entries = gathered.into_iter().map(|e| (e.label, e.value)).collect();
                gather_cache_write(&cache_path, &meta_entries);
            }
        }
        Ok(DetailsTemplate {
            name,
            thumbnail_href,
            meta_entries,
        })
    }
    .await;

    match result {
        Ok(fragment) => {
            // Nothing to show (no thumbnail, no parseable metadata): answer
            // with an empty body so HTMX removes the placeholder box — the
            // same hide-when-empty behavior the inline box had before the
            // details became lazy.
            if fragment.thumbnail_href.is_none() && fragment.meta_entries.is_empty() {
                return HttpResponse::Ok().body("");
            }
            render(fragment)
        }
        Err(err) => err.error_response(),
    }
}

pub(crate) fn media_page(
    user: &UserRow,
    rel: String,
    media_kind: &str,
    size: i64,
    mime: String,
    download_href: String,
    config: &AppConfig,
) -> HttpResponse {
    let name = rel.rsplit('/').next().unwrap_or("file").to_string();
    let breadcrumbs = breadcrumbs_for(&rel);
    let src = format!(
        "/files/download?file={}&inline=1",
        crate::web::url_encode_path(&rel)
    );
    let thumbnail_href = if media_kind == "image" || media_kind == "audio" {
        Some(format!(
            "/files/thumb?file={}&w=240",
            crate::web::url_encode_path(&rel)
        ))
    } else {
        None
    };
    let details_href = format!("/files/details?file={}", crate::web::url_encode_path(&rel));
    render(MediaTemplate {
        page: PageContext::from_user_with_config(user, "files", config),
        rel,
        name,
        breadcrumbs,
        media_kind: media_kind.to_string(),
        src,
        download_href,
        size_display: size_display(size),
        mime,
        details_href,
        thumbnail_href,
    })
}
