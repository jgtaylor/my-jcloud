//! Adobe Photoshop documents (PSD / PSB) — IF-2.
//!
//! The `image` tree carries no PSD decoder, so every Photoshop working file
//! in the tree 404'd on the preview endpoint. `ag-psd` parses both document
//! versions (PSD v1, PSB v2) and composites the visible layers onto the
//! canvas; the limits live here, mirroring the other decoders:
//!
//! - structural pre-checks (magic, version, header dimensions) before any
//!   allocation, so foreign bytes never reach the parser and an absurd
//!   header never allocates a multi-gigabyte buffer;
//! - the 400-megapixel cap the `image`-crate formats and heic-rs enforce;
//! - ag-psd's own memory budget bounds the layer data it captures — an
//!   over-budget document maps to None, exactly like an undecodable one.
//!
//! Everything is guard-not-error: failures return None and the caller serves
//! its 404 "no preview available" placeholder.

use image::DynamicImage;

/// Photoshop file header (26 bytes): `8BPS` magic, u16 version (1 = PSD,
/// 2 = PSB), 6 reserved bytes, u16 channel count, then big-endian u32
/// height and width at offsets 14 and 18.
const MAGIC: &[u8; 4] = b"8BPS";
/// Pixels a decoded document may occupy — the same cap the other decoders
/// enforce in the thumbnail path (thumbs.rs / image_edit.rs).
const MAX_PIXELS: u64 = 400_000_000;

pub(crate) fn decode(data: &[u8]) -> Option<DynamicImage> {
    // Structural pre-check before any allocation: magic, version, and the
    // header dimensions. A mislabelled file or a 1 Gpx header on a small
    // file costs nothing here.
    if data.len() < 26 || &data[0..4] != MAGIC {
        return None;
    }
    let version = u16::from_be_bytes([data[4], data[5]]);
    if version != 1 && version != 2 {
        return None;
    }
    let height = u32::from_be_bytes([data[14], data[15], data[16], data[17]]) as u64;
    let width = u32::from_be_bytes([data[18], data[19], data[20], data[21]]) as u64;
    if width == 0 || height == 0 || width.saturating_mul(height) > MAX_PIXELS {
        return None;
    }

    // `use_raw_data` keeps the raw composite block so the composite can be
    // recomposed; without it `get_composite_image_data` returns Ok(None)
    // (upstream: get_composite_image_data_without_raw_data_is_none).
    let options = ag_psd::psd::ReadOptions {
        use_raw_data: Some(true),
        ..Default::default()
    };
    let psd = ag_psd::read_psd(data, &options).ok()?;
    let composite = ag_psd::get_composite_image_data(&psd).ok().flatten()?;

    // ag-psd hands back RGBA8 pixels row-major (PixelData is RGBA8 in this
    // port); validate the buffer length before wrapping it.
    let (w, h) = (composite.width, composite.height);
    if composite.data.len() != (w as usize).saturating_mul(h as usize).saturating_mul(4) {
        return None;
    }
    image::RgbaImage::from_raw(w, h, composite.data).map(DynamicImage::ImageRgba8)
}
