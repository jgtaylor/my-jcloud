//! Server-side thumbnails (D26) and the Nextcloud core preview endpoint.
//!
//! Images are decoded and downscaled; audio files with embedded cover art
//! run through the same path. Results are cached as JPEG under
//! `<data_dir>/users/<username>/thumbs/` — one tree per user, next to their
//! `files/`, `uploads/`, and `trashbin/` — keyed by (rel-path hash, mtime,
//! size, width), so edits invalidate the entry naturally. The legacy shared
//! `<data_dir>/thumbs/<partition>` layout migrates lazily on first access
//! (see [`user_thumbs_root`]). Videos get one representative frame via the
//! system `ffmpeg` (see [`video_frame_jpeg`]).
use std::path::Path;

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};
use jcloud_media::{cover_art, decode_image, duration_secs, exif_orientation, media_kind};

use crate::{config::AppConfig, error::AppError, web::web_context, webdav::storage};

use super::{mtime_epoch, resolve_dir};

const THUMB_MIN: u32 = 32;
const THUMB_MAX: u32 = 2048;
const THUMB_DEFAULT: i64 = 240;
/// P-13: cap on the SOURCE file size read for decoding. Real photos are
/// tens of MB; a pathological source (a 1 GB scan, a sparse file) would
/// otherwise allocate its whole size per decode on the blocking thread.
/// The post-decode pixel guard still bounds the RGBA buffer for anything
/// under this cap.
const THUMB_SOURCE_MAX: i64 = 512 * 1024 * 1024;

/// Query params for `GET /files/thumb` — the target file and requested
/// thumbnail width.
#[derive(serde::Deserialize)]
pub struct ThumbQuery {
    #[serde(default)]
    file: String,
    /// Requested width in pixels; clamped to 32..=2048 (default 240).
    #[serde(default)]
    w: Option<i64>,
}

/// Deterministic FNV-1a hash of the relative path — a cache-key fragment that
/// stays stable across restarts (unlike a per-process-seeded hash).
fn thumb_key(rel: &str, mtime: i64, size: i64, w: u32) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in rel.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    // The trailing generation invalidates every cached thumbnail when
    // it changes: v2 (2026-12-28) applies EXIF orientation, so every
    // orientation-tagged thumbnail already on disk was sideways. The
    // sweeper is mtime-based and never parses keys, so old generations
    // age out on their own.
    format!("{hash:016x}-{mtime}-{size}-{w}-v2")
}

/// Apply an EXIF orientation tag (2..=8) to a decoded image, following
/// the Exif 2.32 correction table. `image`'s rotate90/rotate270 turn
/// clockwise; the transposed forms (5/7) are the flip-then-rotate
/// compositions the table prescribes.
fn apply_exif_orientation(img: image::DynamicImage, orientation: u8) -> image::DynamicImage {
    use image::imageops;
    let rgba = img.into_rgba8();
    let wrap = |buf: image::RgbaImage| image::DynamicImage::ImageRgba8(buf);
    match orientation {
        2 => wrap(imageops::flip_horizontal(&rgba)),
        3 => wrap(imageops::rotate180(&rgba)),
        4 => wrap(imageops::flip_vertical(&rgba)),
        5 => wrap(imageops::rotate90(&imageops::flip_vertical(&rgba))),
        6 => wrap(imageops::rotate90(&rgba)),
        7 => wrap(imageops::flip_vertical(&imageops::rotate90(&rgba))),
        8 => wrap(imageops::rotate270(&rgba)),
        _ => wrap(rgba),
    }
}

/// Per-user cache partition: the cache key is built from the file path, but
/// two accounts with identical rsync'd paths (same mtime + size) must not
/// serve each other's thumbnails. Partition the cache directory by a hash of
/// the user id instead.
fn thumb_partition(user_id: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in user_id.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The per-user thumbnail cache directory: `<data_dir>/users/<username>/
/// thumbs/`, mirroring `trashbin/` and `uploads/` — thumbnails carry user
/// info and no longer live in one shared tree.
///
/// Migrates the legacy shared layout lazily on first access: when the user's
/// directory does not exist yet but the old `<data_dir>/thumbs/<partition>`
/// does, the whole partition is renamed into place — one O(1) rename on the
/// same filesystem, so an upgrade never re-decodes a library.
pub(super) fn user_thumbs_root(
    config: &AppConfig,
    username: &str,
    user_id: &str,
) -> std::path::PathBuf {
    let root = config
        .server
        .data_dir
        .join("users")
        .join(username)
        .join("thumbs");
    if !root.exists() {
        let legacy = config
            .server
            .data_dir
            .join("thumbs")
            .join(thumb_partition(user_id));
        if legacy.is_dir() {
            if let Some(parent) = root.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::rename(&legacy, &root);
        }
    }
    root
}

/// Single-flight guards: at most one in-flight decode per cache key, so a
/// burst of parallel thumb requests (the grid view fires one per visible
/// row) decodes each image once instead of N times.
///
/// P-12: the map is bounded — at most `THUMB_FLIGHT_CAP` keys, oldest
/// unlocked entry evicted first. Unbounded, a long-running server retains
/// one entry per distinct (path, mtime, size, width) thumbnail ever
/// requested. An evicted entry whose flight is still held by a latecomer
/// lets that one decode run twice for the same key — the post-acquire
/// cache re-check absorbs it; the cap is worth the rare duplicate.
const THUMB_FLIGHT_CAP: usize = 1024;

struct ThumbFlight {
    mutex: std::sync::Arc<tokio::sync::Mutex<()>>,
    last_used: std::time::Instant,
}

static THUMB_FLIGHTS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, ThumbFlight>>,
> = std::sync::OnceLock::new();

fn thumb_flight(key: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let map = THUMB_FLIGHTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(flight) = guard.get_mut(key) {
        flight.last_used = std::time::Instant::now();
        return flight.mutex.clone();
    }
    // Bounded (P-12): evict oldest unlocked entries when at cap. An entry
    // whose mutex is still locked backs an in-flight decode and must
    // survive; if everything is locked, the cap is exceeded by one insert
    // rather than dropping a live flight.
    while guard.len() >= THUMB_FLIGHT_CAP {
        let victim = guard
            .iter()
            .filter(|(_, f)| f.mutex.try_lock().is_ok())
            .min_by_key(|(_, f)| f.last_used)
            .map(|(k, _)| k.clone());
        match victim {
            Some(k) => {
                guard.remove(&k);
            }
            None => break,
        }
    }
    let mutex = std::sync::Arc::new(tokio::sync::Mutex::new(()));
    guard.insert(
        key.to_string(),
        ThumbFlight {
            mutex: mutex.clone(),
            last_used: std::time::Instant::now(),
        },
    );
    mutex
}

/// What the thumb endpoint serves: the JPEG bytes plus their cache key as
/// the ETag (the key changes whenever rel/mtime/size/width change, so it is
/// a valid content validator).
struct ThumbServed {
    etag: String,
    bytes: Vec<u8>,
}

/// `GET /files/thumb?file=<rel>&w=<px>` — cached JPEG thumbnail for the
/// details box and the media page. 404s for missing files, directories,
/// non-media types, and audio without cover art; the caller hides the image.
///
/// The cached copy is checked BEFORE the source file is read (the old order
/// read the whole source on every request even when the thumbnail was
/// cached — a 1 GB image re-read per grid poll). Repeat requests validate
/// through `If-None-Match` and get 304s.
pub async fn thumb(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    file: web::Query<ThumbQuery>,
) -> HttpResponse {
    // triage E12: clamp in the wide (i64) domain — casting first would wrap
    // negative or huge widths into the valid range instead of clamping.
    let width = file
        .w
        .unwrap_or(THUMB_DEFAULT)
        .clamp(THUMB_MIN as i64, THUMB_MAX as i64) as u32;
    serve_thumb(
        req,
        pool,
        config,
        file.file.trim_matches('/').to_string(),
        width,
    )
    .await
}

/// One representative video frame as JPEG via the system `ffmpeg`
/// (debian/control Recommends; absent ffmpeg → the caller's error
/// mapping degrades the grid to a placeholder, as before). Seeks to ~10%
/// of the container duration via the bounded `duration_secs` lookup (RC-7:
/// the old whole-file `gather` slurp OOMed the host on multi-GB phone
/// videos) so the frame skips the fade-in; 1s when the duration is
/// unknown or unparseable. Clips shorter than the seek point (or
/// containers whose duration overstates the video track) yield no frame
/// on the first pass, so retry once from frame 0 before giving up —
/// dogfood 2026-12-26: 0.3s and 1s phone clips answered 404 otherwise.
fn video_frame_jpeg(abs: &Path, width: u32) -> Result<Vec<u8>, AppError> {
    let seek = duration_secs(abs)
        .map(|d| (d * 0.1).clamp(0.5, 30.0))
        .unwrap_or(1.0);
    let frame = extract_frame(abs, width, Some(seek))?;
    if frame.is_empty() {
        let frame = extract_frame(abs, width, None)?;
        if frame.is_empty() {
            return Err(AppError::NotFound("no video frame extracted".to_string()));
        }
        return Ok(frame);
    }
    Ok(frame)
}

/// Run one ffmpeg frame extraction; `seek` None decodes from frame 0.
fn extract_frame(abs: &Path, width: u32, seek: Option<f64>) -> Result<Vec<u8>, AppError> {
    let mut cmd = std::process::Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-loglevel", "error"]);
    if let Some(seek) = seek {
        cmd.args(["-ss", &format!("{seek:.2}")]);
    }
    cmd.arg("-i");
    let out = cmd
        .arg(abs)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &format!("scale={width}:-2"),
            "-q:v",
            "5",
            "-f",
            "image2pipe",
            "-vcodec",
            "mjpeg",
            "-",
        ])
        .output()
        .map_err(|e| AppError::Internal(format!("ffmpeg spawn failed: {e}")))?;
    Ok(out.stdout)
}

/// Rasterize an SVG source at `width` px (aspect preserved) and
/// JPEG-encode it, so SVG entries get grid thumbnails like real
/// Nextcloud. resvg is pure Rust; render failures map through the
/// caller's error mapping (400/404) exactly like undecodable images.
fn svg_to_jpeg(source: &[u8], width: u32) -> Result<Vec<u8>, AppError> {
    let opt = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(source, &opt, &resvg::usvg::Resolvers::default())
        .map_err(|e| AppError::NotFound(format!("could not decode: {e}")))?;
    let size = tree.size();
    let tree_w = size.width().max(1.0);
    let tree_h = size.height().max(1.0);
    let scale = width as f32 / tree_w;
    let out_h = (tree_h * scale).round().clamp(1.0, 8192.0) as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, out_h)
        .ok_or_else(|| AppError::BadRequest("svg render surface too large".to_string()))?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let rgba = image::RgbaImage::from_raw(width, out_h, pixmap.data().to_vec())
        .ok_or_else(|| AppError::Internal("svg raster buffer mismatch".to_string()))?;
    // The JPEG encoder takes RGB8, not RGBA8.
    let img = image::DynamicImage::from(rgba).to_rgb8();
    let mut jpeg: Vec<u8> = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut jpeg),
        image::ImageFormat::Jpeg,
    )
    .map_err(|e| AppError::Internal(format!("jpeg encode failed: {e}")))?;
    Ok(jpeg)
}

/// Serve a JPEG thumbnail for `rel` at `width`, from the shared cache.
/// Images render directly; audio renders embedded cover art; video
/// renders one frame via the system ffmpeg; SVG rasterizes via resvg.
async fn serve_thumb(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    rel: String,
    width: u32,
) -> HttpResponse {
    let result: Result<ThumbServed, AppError> = async {
        let (user, root) = web_context(&req, pool.get_ref(), &config).await?;
        if rel.is_empty() {
            return Err(AppError::BadRequest("'file' is required".to_string()));
        }
        let abs = resolve_dir(&root, &rel).await?;
        let meta = std::fs::metadata(&abs).map_err(|e| storage::fs_error(e, &abs))?;
        if meta.is_dir() {
            return Err(AppError::NotFound("thumb expects a file".to_string()));
        }
        let name = abs
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let mime = storage::mime_for(&abs);
        // SVGZ (IF-8): gzip-compressed SVG. mime_guess may or may not
        // carry an svgz entry (IANA labels it image/svg+xml-compressed);
        // the extension check is authoritative. Both feed the resvg path
        // below after gunzip.
        let is_svg = mime.starts_with("image/svg") || name.to_lowercase().ends_with(".svgz");

        let mtime = mtime_epoch(&meta);
        let size = meta.len() as i64;
        let key = thumb_key(&rel, mtime, size, width);
        let etag = format!("\"{key}\"");
        // Per-user cache directory (C1): the cache key alone is not unique
        // across users — the same rel path, mtime, size, and width hash
        // identically — so each user gets their own `thumbs/` tree instead
        // of one shared directory. The legacy shared partition migrates
        // lazily inside the helper.
        let cache_dir = user_thumbs_root(&config, &user.username, &user.id);
        let cache_path = cache_dir.join(format!("{key}.jpg"));

        // Cache hit — before the source is touched at all.
        if let Ok(cached) = std::fs::read(&cache_path) {
            return Ok(ThumbServed {
                etag,
                bytes: cached,
            });
        }

        // Single-flight: one decode per key at a time; latecomers re-check
        // the cache after acquiring the flight and usually find the fresh
        // copy instead of decoding again.
        let flight = thumb_flight(&key);
        let _guard = flight.lock().await;
        if let Ok(cached) = std::fs::read(&cache_path) {
            return Ok(ThumbServed {
                etag,
                bytes: cached,
            });
        }

        // Source bytes: the file itself for images, the first embedded
        // picture for audio that carries cover art. Validated here so a
        // non-media type costs no I/O; the read itself moves into the
        // blocking task below (a large image is heavy I/O on the worker).
        let kind = media_kind(&name, &mime);
        match kind {
            Some("image") | Some("audio") | Some("video") => {}
            _ => {
                return Err(AppError::NotFound(
                    "no thumbnail for this file type".to_string(),
                ));
            }
        }
        let want_cover = kind == Some("audio");
        let is_video = kind == Some("video");

        // P-13: reject a pathological source before reading it — the read
        // below allocates the whole file, so a 1 GB source costs a 1 GB
        // Vec per decode. `size` comes from the stat already taken above,
        // so the check costs nothing.
        if size > THUMB_SOURCE_MAX {
            return Err(AppError::BadRequest(format!(
                "image too large to thumbnail ({size} bytes)"
            )));
        }

        // Read source, check dimensions, decode, downscale (never upscale),
        // JPEG-encode — all on a blocking thread: decoding a multi-megapixel
        // photo is milliseconds of CPU and a large image read is heavy I/O.
        let jpeg: Vec<u8> = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, AppError> {
            // Video: one representative frame via the system ffmpeg
            // (Recommends in debian/control). Absent ffmpeg or an
            // undecodable frame maps to the caller's 404/400 — the grid
            // degrades to a placeholder exactly as before.
            if is_video {
                return video_frame_jpeg(&abs, width);
            }
            let source: Vec<u8> = if want_cover {
                cover_art(&abs)
                    .map(|(_, bytes)| bytes)
                    .ok_or_else(|| AppError::NotFound("no cover art".to_string()))?
            } else {
                std::fs::read(&abs).map_err(AppError::Io)?
            };
            // SVG / SVGZ (IF-8): the `image` crate has no SVG decoder;
            // rasterize with resvg so SVG entries get grid thumbnails
            // too. SVGZ is gzip-compressed SVG: gunzip with flate2 (in
            // the dep tree for the compress-download paths) and take the
            // same resvg path. A gzip failure maps to 404 like any
            // undecodable input.
            if is_svg {
                if source.starts_with(&[0x1f, 0x8b]) {
                    use std::io::Read;
                    let mut svg = Vec::new();
                    flate2::read::GzDecoder::new(std::io::Cursor::new(&source))
                        .read_to_end(&mut svg)
                        .map_err(|e| AppError::NotFound(format!("could not gunzip svgz: {e}")))?;
                    return svg_to_jpeg(&svg, width);
                }
                return svg_to_jpeg(&source, width);
            }
            // Header-only dimensions for image-crate formats: reject absurd
            // sizes up front instead of allocating a multi-gigabyte RGBA
            // buffer inside decode(). Formats the image crate cannot probe
            // (HEIC/HEIF — image 0.25 carries no HEVC decoder) fall through
            // to decode_image below, which bounds HEIC allocation via
            // heic-rs max_pixels instead (oversized HEIC -> 404).
            if let Ok(reader) =
                image::ImageReader::new(std::io::Cursor::new(&source)).with_guessed_format()
                && let Ok((src_w, src_h)) = reader.into_dimensions()
                && src_w as u64 * src_h as u64 > 400_000_000
            {
                return Err(AppError::BadRequest(format!(
                    "image too large to thumbnail ({src_w}x{src_h})"
                )));
            }
            // Decode: image-crate formats first, HEIF/HEIC via heic-rs
            // inside jcloud_media::decode_image. Nothing recognises the
            // bytes -> 404 "no preview available" (the client renders a
            // placeholder); a 400 would surface as a failed request.
            let Some(img) = decode_image(&source) else {
                return Err(AppError::NotFound("no preview available".to_string()));
            };
            // EXIF orientation: phone photos and DNGs carry a rotation
            // tag that neither the `image` crate nor decode_image
            // applies, so orientation-6 shots thumbnail sideways (~22%
            // of the tree's sampled JPEGs; both V5 album DNGs). Correct
            // it before the resize below, which only downscales by
            // width. The edit endpoint keeps its explicit rotate/flip
            // controls and decodes unoriented bytes by design.
            let img = match exif_orientation(&source) {
                Some(o @ 2..=8) => apply_exif_orientation(img, o),
                _ => img,
            };
            let img = if img.width() > width {
                let height =
                    ((img.height() as f64) * (width as f64) / (img.width() as f64)).max(1.0) as u32;
                img.resize(width, height, image::imageops::FilterType::Lanczos3)
            } else {
                img
            };
            let mut jpeg: Vec<u8> = Vec::new();
            img.write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .map_err(|err| AppError::Internal(format!("jpeg encode failed: {err}")))?;
            Ok(jpeg)
        })
        .await
        .map_err(|e| AppError::Internal(format!("thumb task join error: {e}")))??;

        // Best-effort atomic cache publish: unique temp name + rename over
        // the final path (the key alone can collide across concurrent
        // single-flight misses in different processes).
        if std::fs::create_dir_all(&cache_dir).is_ok() {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let tmp = cache_dir.join(format!(".{key}.{nanos}.jpg.tmp"));
            if std::fs::write(&tmp, &jpeg).is_ok() {
                let _ = std::fs::rename(&tmp, &cache_path);
            }
        }
        Ok(ThumbServed { etag, bytes: jpeg })
    }
    .await;

    match result {
        Ok(served) => {
            // Conditional revalidation: the grid polls these URLs on every
            // folder switch; a matching ETag answers 304 with no body.
            if let Some(inm) = req
                .headers()
                .get("If-None-Match")
                .and_then(|v| v.to_str().ok())
                && crate::webdav::handlers::etag_list_matches(inm, &served.etag)
            {
                let mut response = HttpResponse::NotModified();
                response
                    .insert_header(("ETag", served.etag.clone()))
                    .insert_header(("Cache-Control", "private, max-age=86400"));
                return response.finish();
            }
            HttpResponse::Ok()
                .content_type("image/jpeg")
                .insert_header(("ETag", served.etag))
                .insert_header(("Cache-Control", "private, max-age=86400"))
                .body(served.bytes)
        }
        Err(err) => err.error_response(),
    }
}

/// Query for `GET /index.php/core/preview` (Nextcloud core preview).
#[derive(serde::Deserialize, Debug, Default)]
pub struct PreviewQuery {
    /// `oc:fileid` of the file to preview.
    #[serde(rename = "fileId")]
    file_id: Option<i64>,
    /// Requested width (default 1024).
    #[serde(default)]
    x: Option<i64>,
    /// Requested height (default 1024).
    #[serde(default)]
    y: Option<i64>,
}

/// `GET /index.php/core/preview?fileId=…&x=…&y=…` — JPEG preview for
/// the iOS Photos grid. Resolves the file id against the index, then
/// serves through the shared thumbnail cache. Images, audio (cover art),
/// SVG (rasterized via resvg) and video (one frame via the system
/// ffmpeg) can be previewed; anything else answers 404, matching
/// Nextcloud when no preview provider exists for the type.
pub async fn preview(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    query: web::Query<PreviewQuery>,
) -> HttpResponse {
    let Some(file_id) = query.file_id else {
        return AppError::BadRequest("'fileId' is required".to_string()).error_response();
    };
    let width = query
        .x
        .unwrap_or(1024)
        .max(query.y.unwrap_or(1024))
        .clamp(THUMB_MIN as i64, THUMB_MAX as i64) as u32;
    let (user, _root) = match web_context(&req, pool.get_ref(), &config).await {
        Ok(ctx) => ctx,
        Err(err) => return err.error_response(),
    };
    let rel: Option<String> = sqlx::query_scalar(
        "SELECT rel_path FROM files_metadata WHERE file_id = ? AND user_id = ? AND is_dir = 0",
    )
    .bind(file_id)
    .bind(&user.id)
    .fetch_optional(pool.get_ref())
    .await
    .map_err(AppError::from)
    .unwrap_or(None);
    match rel {
        Some(rel) => serve_thumb(req, pool, config, rel, width).await,
        None => AppError::NotFound("no preview for this file".to_string()).error_response(),
    }
}

/// Sweep the thumbnail caches at startup: drop entries (and stale temp
/// files) older than 30 days. The cache is unbounded otherwise — every
/// distinct (path, mtime, size, width) ever requested stays on disk forever.
///
/// Walks the per-user trees (`<data>/users/*/thumbs/`, including their
/// `gather/` sidecars) and the legacy shared `<data>/thumbs/` tree: stale
/// flat files plus partitions that have not migrated yet, which lose their
/// directory once emptied. The per-user directories themselves stay — they
/// are part of the user's home tree, like `trashbin/`.
pub fn sweep_thumb_cache(data_dir: &std::path::Path) {
    let cutoff = std::time::Duration::from_secs(30 * 86400);
    let is_stale = |e: &std::fs::DirEntry| {
        e.metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| {
                std::time::SystemTime::now()
                    .duration_since(t)
                    .ok()
                    .map(|d| d > cutoff)
            })
            .unwrap_or(false)
    };
    let sweep_dir = |dir: &std::path::Path| {
        let Ok(files) = std::fs::read_dir(dir) else {
            return;
        };
        for f in files.filter_map(|e| e.ok()) {
            if f.file_type().map(|t| t.is_file()).unwrap_or(false) && is_stale(&f) {
                let _ = std::fs::remove_file(f.path());
            }
        }
    };

    // Per-user caches: <data>/users/<username>/thumbs/ (incl. gather/).
    if let Ok(users) = std::fs::read_dir(data_dir.join("users")) {
        for user in users.filter_map(|e| e.ok()) {
            let thumbs = user.path().join("thumbs");
            if thumbs.is_dir() {
                sweep_dir(&thumbs);
                sweep_dir(&thumbs.join("gather"));
            }
        }
    }

    // Legacy shared tree: stale flat files + partitions (removed when empty).
    let root = data_dir.join("thumbs");
    let Ok(entries) = std::fs::read_dir(&root) else {
        return;
    };
    for entry in entries.filter_map(|e| e.ok()) {
        if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            // Legacy flat cache entry: drop it when it aged out.
            if is_stale(&entry) {
                let _ = std::fs::remove_file(entry.path());
            }
            continue;
        }
        sweep_dir(&entry.path());
        // Remove the partition when it emptied out.
        let _ = std::fs::remove_dir(entry.path());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The orientation correction follows the Exif 2.32 table: a 3x2
    /// image with corner markers maps each tag to the expected pixels.
    #[test]
    fn exif_orientation_maps_the_correction_table() {
        let mut buf = image::RgbaImage::new(3, 2);
        buf.put_pixel(0, 0, image::Rgba([255, 0, 0, 255])); // red: top-left
        buf.put_pixel(2, 0, image::Rgba([0, 255, 0, 255])); // green: top-right
        let img = image::DynamicImage::ImageRgba8(buf);

        // 6 (portrait phone shot): 90° CW — red top-left -> top-right.
        let out = apply_exif_orientation(img.clone(), 6).into_rgba8();
        assert_eq!((out.width(), out.height()), (2, 3));
        assert_eq!(out.get_pixel(1, 0).0, [255, 0, 0, 255]);

        // 8: 270° CW — red top-left -> bottom-left.
        let out = apply_exif_orientation(img.clone(), 8).into_rgba8();
        assert_eq!(out.get_pixel(0, 2).0, [255, 0, 0, 255]);

        // 3: 180° — red top-left -> bottom-right.
        let out = apply_exif_orientation(img.clone(), 3).into_rgba8();
        assert_eq!(out.get_pixel(2, 1).0, [255, 0, 0, 255]);

        // 2: flip horizontal — red -> top-right.
        let out = apply_exif_orientation(img.clone(), 2).into_rgba8();
        assert_eq!(out.get_pixel(2, 0).0, [255, 0, 0, 255]);

        // 4: flip vertical — red -> bottom-left.
        let out = apply_exif_orientation(img.clone(), 4).into_rgba8();
        assert_eq!(out.get_pixel(0, 1).0, [255, 0, 0, 255]);

        // 5 (transposed): red stays top-left; green top-right -> (0, 2).
        let out = apply_exif_orientation(img.clone(), 5).into_rgba8();
        assert_eq!((out.width(), out.height()), (2, 3));
        assert_eq!(out.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(out.get_pixel(0, 2).0, [0, 255, 0, 255]);

        // 7 (transverse): red -> (1, 2); green -> (1, 0).
        let out = apply_exif_orientation(img, 7).into_rgba8();
        assert_eq!((out.width(), out.height()), (2, 3));
        assert_eq!(out.get_pixel(1, 2).0, [255, 0, 0, 255]);
        assert_eq!(out.get_pixel(1, 0).0, [0, 255, 0, 255]);
    }

    /// P-12: the flight map stays bounded — far more keys than the cap
    /// evict the oldest unlocked entries instead of growing without
    /// limit, and a repeated key returns the same flight (dedup intact).
    #[test]
    fn thumb_flights_are_bounded() {
        let first = thumb_flight("unit-test-flight-0");
        let again = thumb_flight("unit-test-flight-0");
        assert!(
            std::sync::Arc::ptr_eq(&first, &again),
            "same key returns the same flight"
        );

        for i in 1..(THUMB_FLIGHT_CAP + 64) {
            thumb_flight(&format!("unit-test-flight-{i}"));
        }

        let map = THUMB_FLIGHTS.get().expect("initialised");
        let guard = map.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            guard.len() <= THUMB_FLIGHT_CAP,
            "flight map bounded: {} entries",
            guard.len()
        );
        assert!(
            guard.contains_key(&format!("unit-test-flight-{}", THUMB_FLIGHT_CAP + 63)),
            "newest keys survive"
        );
        assert!(
            !guard.contains_key("unit-test-flight-0"),
            "oldest key evicted"
        );
    }

    /// IF-8: gunzipping an SVGZ yields SVG the resvg path accepts — the
    /// same sequence the thumb endpoint runs for a .svgz source.
    #[test]
    fn svgz_gunzipped_feeds_svg_to_jpeg() {
        use std::io::{Cursor, Read, Write};
        let svg = br##"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
  <rect width="32" height="32" fill="#3366cc"/>
</svg>"##;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(svg).unwrap();
        let gz = encoder.finish().unwrap();
        assert!(gz.starts_with(&[0x1f, 0x8b]), "gzip magic");
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(Cursor::new(&gz))
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out, svg);
        let jpeg = svg_to_jpeg(&out, 64).expect("svg rasterizes");
        assert_eq!(&jpeg[0..3], &[0xff, 0xd8, 0xff], "jpeg magic");
    }
}
