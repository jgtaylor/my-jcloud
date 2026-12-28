//! POST /files/image-edit — the deterministic image-editing pipeline
//! (task A4): rotate, flip, crop, brightness, contrast and grayscale applied
//! server-side, with the same reserve-then-publish discipline as the upload
//! and compress handlers.
//!
//! Decoding goes through `jcloud_media::decode_image` (JPEG/PNG/GIF/WebP/BMP/
//! TIFF/ICO + HEIC via heic-rs). HEIC sources cannot be re-encoded in place
//! (the encoders here are image-crate formats), so they require "Save as
//! copy" and come out as JPEG.

use std::io::Write;

use actix_web::{HttpRequest, HttpResponse, ResponseError, web};

use crate::{
    config::AppConfig,
    error::AppError,
    web::{size_display, wants_json, web_context},
    webdav::storage,
};

use super::resolve_dir;

/// Largest source image the editor will touch (task A4: 32 MiB).
const MAX_SOURCE_BYTES: u64 = 32 * 1024 * 1024;

/// Pixel-count ceiling before decoding (task A4: 48M pixels).
const MAX_PIXELS: u64 = 48_000_000;

/// Extensions the editor accepts.
const IMAGE_EXTS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff", "heic", "heif",
];

/// A crop rectangle, in source-image pixel coordinates.
#[derive(serde::Deserialize)]
pub struct CropSpec {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Body of `POST /files/image-edit` (task A4).
#[derive(serde::Deserialize)]
pub struct ImageEditForm {
    /// Relative path of the image to edit.
    pub file: String,
    /// Quarter turns clockwise: 0, 90, 180 or 270.
    #[serde(default)]
    pub rotate: u16,
    #[serde(default)]
    pub flip_h: bool,
    #[serde(default)]
    pub flip_v: bool,
    #[serde(default)]
    pub crop: Option<CropSpec>,
    /// -100..=100, additive on every RGB channel.
    #[serde(default)]
    pub brightness: i32,
    /// -100..=100, classic contrast curve around mid-grey.
    #[serde(default)]
    pub contrast: f64,
    #[serde(default)]
    pub grayscale: bool,
    /// "overwrite" (default) or "copy" (write a sibling `<stem>-edited.*`).
    #[serde(default)]
    pub save_mode: String,
}

/// `POST /files/image-edit` — apply the deterministic pipeline and save.
pub async fn image_edit(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    config: web::Data<AppConfig>,
    body: web::Bytes,
) -> HttpResponse {
    let mut form: ImageEditForm = match serde_json::from_slice(&body) {
        Ok(form) => form,
        Err(err) => {
            return AppError::BadRequest(format!("invalid JSON body: {err}")).error_response();
        }
    };
    // Validate the parameter domain up front so a bad request never touches
    // the filesystem.
    if !matches!(form.rotate, 0 | 90 | 180 | 270) {
        return AppError::BadRequest(format!(
            "'rotate' must be 0, 90, 180 or 270 (got {})",
            form.rotate
        ))
        .error_response();
    }
    if !(-100..=100).contains(&form.brightness) {
        return AppError::BadRequest(format!(
            "'brightness' must be within -100..=100 (got {})",
            form.brightness
        ))
        .error_response();
    }
    if !(form.contrast >= -100.0 && form.contrast <= 100.0) {
        return AppError::BadRequest(format!(
            "'contrast' must be within -100..=100 (got {})",
            form.contrast
        ))
        .error_response();
    }
    let save_copy = match form.save_mode.as_str() {
        "" | "overwrite" => false,
        "copy" => true,
        other => {
            return AppError::BadRequest(format!(
                "'save_mode' must be 'overwrite' or 'copy' (got '{other}')"
            ))
            .error_response();
        }
    };
    if let Some(crop) = &form.crop
        && (crop.width == 0 || crop.height == 0)
    {
        return AppError::BadRequest("'crop width and height must be positive'".to_string())
            .error_response();
    }
    match web_context(&req, pool.get_ref(), &config).await {
        Ok((user, root)) => {
            let result: Result<(String, i64, bool), AppError> = async {
                let rel = form.file.trim().trim_matches('/').to_string();
                if rel.is_empty() {
                    return Err(AppError::BadRequest("'file' is required".to_string()));
                }
                if rel.split('/').any(|seg| seg == "..") {
                    return Err(AppError::BadRequest(format!(
                        "'{rel}' must not contain '..' segments"
                    )));
                }
                let abs = resolve_dir(&root, &rel).await?;
                let meta = std::fs::metadata(&abs).map_err(|e| storage::fs_error(e, &abs))?;
                if !meta.is_file() {
                    return Err(AppError::BadRequest(format!("'{rel}' is not a file")));
                }
                let ext = abs
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_ascii_lowercase())
                    .unwrap_or_default();
                if !IMAGE_EXTS.contains(&ext.as_str()) {
                    return Err(AppError::BadRequest(format!(
                        "no image editor for '.{ext}' files"
                    )));
                }
                if meta.len() > MAX_SOURCE_BYTES {
                    return Err(AppError::BadRequest(format!(
                        "'.{ext}' is {} — the image editor caps sources at {}",
                        size_display(meta.len() as i64),
                        size_display(MAX_SOURCE_BYTES as i64)
                    )));
                }
                let old_size = meta.len() as i64;
                let is_heic = matches!(ext.as_str(), "heic" | "heif");
                if is_heic && !save_copy {
                    return Err(AppError::BadRequest(
                        "HEIC sources need 'Save as copy' (the result is saved as JPEG)"
                            .to_string(),
                    ));
                }
                // Decode + edit off the runtime thread.
                let source = abs.clone();
                let tmp =
                    source.with_file_name(format!(".jcloud-edit-{}.tmp", uuid::Uuid::now_v7()));
                let form_for_task = ImageEditForm {
                    file: String::new(),
                    rotate: form.rotate,
                    flip_h: form.flip_h,
                    flip_v: form.flip_v,
                    crop: form.crop.take(),
                    brightness: form.brightness,
                    contrast: form.contrast,
                    grayscale: form.grayscale,
                    save_mode: String::new(),
                };
                let tmp_for_task = tmp.clone();
                let (out_size, out_ext) = match tokio::task::spawn_blocking(move || {
                    let bytes =
                        std::fs::read(&source).map_err(|e| storage::fs_error(e, &source))?;
                    let mut img = jcloud_media::decode_image(&bytes).ok_or_else(|| {
                        AppError::BadRequest("could not decode the image".to_string())
                    })?;
                    if u64::from(img.width()) * u64::from(img.height()) > MAX_PIXELS {
                        return Err(AppError::BadRequest(format!(
                            "{}x{} exceeds the {}-pixel ceiling",
                            img.width(),
                            img.height(),
                            MAX_PIXELS
                        )));
                    }
                    // Deterministic order: rotate -> flip -> crop ->
                    // brightness -> contrast -> grayscale (task A4).
                    match form_for_task.rotate {
                        90 => img = img.rotate90(),
                        180 => img = img.rotate180(),
                        270 => img = img.rotate270(),
                        _ => {}
                    }
                    if form_for_task.flip_h {
                        img = img.fliph();
                    }
                    if form_for_task.flip_v {
                        img = img.flipv();
                    }
                    if let Some(crop) = &form_for_task.crop {
                        let (w, h) = (img.width(), img.height());
                        if u64::from(crop.x) + u64::from(crop.width) > u64::from(w)
                            || u64::from(crop.y) + u64::from(crop.height) > u64::from(h)
                        {
                            return Err(AppError::BadRequest(format!(
                                "crop {}x{}+{}+{} is out of bounds for a {}x{} image",
                                crop.width, crop.height, crop.x, crop.y, w, h
                            )));
                        }
                        img = img.crop_imm(crop.x, crop.y, crop.width, crop.height);
                    }
                    if form_for_task.brightness != 0
                        || (form_for_task.contrast != 0.0 && form_for_task.contrast.is_finite())
                        || form_for_task.grayscale
                    {
                        img = apply_pixel_ops(
                            img,
                            form_for_task.brightness,
                            form_for_task.contrast,
                            form_for_task.grayscale,
                        );
                    }
                    // Output format: preserve the source format; HEIC copies
                    // come out as JPEG (no HEIC encoder in the image crate).
                    let out_format = if is_heic_source(&source) {
                        (image::ImageFormat::Jpeg, "jpg".to_string())
                    } else {
                        let format = image::ImageFormat::from_extension(ext_of(&source))
                            .ok_or_else(|| {
                                AppError::BadRequest("unsupported image format".to_string())
                            })?;
                        let out_ext = ext_of(&source);
                        (format, out_ext)
                    };
                    let mut file = std::fs::File::create(&tmp_for_task)
                        .map_err(|e| storage::fs_error(e, &tmp_for_task))?;
                    img.write_to(&mut file, out_format.0)
                        .map_err(|e| AppError::Internal(format!("image encode error: {e}")))?;
                    file.flush()
                        .map_err(|e| storage::fs_error(e, &tmp_for_task))?;
                    let size = std::fs::metadata(&tmp_for_task)
                        .map_err(|e| storage::fs_error(e, &tmp_for_task))?
                        .len() as i64;
                    Ok((size, out_format.1))
                })
                .await
                {
                    Ok(inner) => inner?,
                    Err(e) => {
                        return Err(AppError::Internal(format!(
                            "image-edit task join error: {e}"
                        )));
                    }
                };
                // Destination: overwrite in place, or a collision-safe
                // `<stem>-edited.<ext>` sibling.
                let dest = if save_copy {
                    let stem = abs.file_stem().and_then(|s| s.to_str()).unwrap_or("image");
                    let mut candidate = abs.with_file_name(format!("{stem}-edited.{out_ext}"));
                    let mut suffix = 2;
                    while candidate.exists() {
                        candidate = abs.with_file_name(format!("{stem}-edited-{suffix}.{out_ext}"));
                        suffix += 1;
                        if suffix > 99 {
                            return Err(AppError::Conflict(
                                "too many '-edited' copies already".to_string(),
                            ));
                        }
                    }
                    candidate
                } else {
                    abs.clone()
                };
                let dest_rel = dest
                    .strip_prefix(&root)
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|_| {
                        dest.file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default()
                    });
                // Quota: the delta is the new size alone for a copy, or the
                // growth for an overwrite (negative deltas free space and are
                // never gated).
                let delta = if save_copy {
                    out_size
                } else {
                    out_size - old_size
                };
                let reserved =
                    storage::try_adjust_used_bytes(pool.get_ref(), &user.id, delta).await?;
                if !reserved {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(AppError::InsufficientStorage(format!(
                        "edited image of {out_size} bytes does not fit the remaining quota"
                    )));
                }
                if let Err(e) = std::fs::rename(&tmp, &dest) {
                    // Release the reservation before bailing out (C-4
                    // discipline: an interrupted edit never leaks quota).
                    let _ = storage::try_adjust_used_bytes(pool.get_ref(), &user.id, -delta).await;
                    return Err(storage::fs_error(e, &dest));
                }
                storage::sync_entry(pool.get_ref(), &user.id, &root, &dest).await?;
                Ok((dest_rel, out_size, save_copy))
            }
            .await;
            match result {
                Ok((dest_rel, size, saved_as_copy)) => {
                    if wants_json(&req) {
                        return HttpResponse::Ok().json(serde_json::json!({
                            "ok": true,
                            "dest_rel": dest_rel,
                            "size": size,
                            "size_display": size_display(size),
                            "saved_as_copy": saved_as_copy,
                        }));
                    }
                    HttpResponse::Ok().json(serde_json::json!({
                        "ok": true,
                        "dest_rel": dest_rel,
                        "size": size,
                        "saved_as_copy": saved_as_copy,
                    }))
                }
                Err(err) => err.error_response(),
            }
        }
        Err(err) => crate::web::auth_error(err, &req),
    }
}

/// Apply brightness/contrast/grayscale to an RGBA buffer, in that order,
/// leaving the alpha channel untouched (task A4).
fn apply_pixel_ops(
    img: image::DynamicImage,
    brightness: i32,
    contrast: f64,
    grayscale: bool,
) -> image::DynamicImage {
    let mut rgba = img.to_rgba8();
    let offset = brightness as f32 * 2.55;
    let factor: f32 = if contrast != 0.0 && contrast.is_finite() {
        ((259.0 * (contrast + 255.0)) / (255.0 * (259.0 - contrast))) as f32
    } else {
        1.0
    };
    for px in rgba.chunks_mut(4) {
        let (mut r, mut g, mut b) = (f32::from(px[0]), f32::from(px[1]), f32::from(px[2]));
        if brightness != 0 {
            r += offset;
            g += offset;
            b += offset;
        }
        if factor != 1.0 {
            r = factor * (r - 128.0) + 128.0;
            g = factor * (g - 128.0) + 128.0;
            b = factor * (b - 128.0) + 128.0;
        }
        if grayscale {
            let luma = 0.299 * r + 0.587 * g + 0.114 * b;
            r = luma;
            g = luma;
            b = luma;
        }
        px[0] = r.clamp(0.0, 255.0) as u8;
        px[1] = g.clamp(0.0, 255.0) as u8;
        px[2] = b.clamp(0.0, 255.0) as u8;
    }
    image::DynamicImage::ImageRgba8(rgba)
}

fn is_heic_source(path: &std::path::Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase()),
        Some(ext) if matches!(ext.as_str(), "heic" | "heif")
    )
}

fn ext_of(path: &std::path::Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default()
}
