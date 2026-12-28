//! GIMP XCF decode (F-2 / IF-3): flatten an XCF's visible layers so the
//! thumbnail/preview endpoints can serve GIMP working files.
//!
//! The `image` crate carries no XCF decoder, so without this every .xcf
//! 404'd on the preview path. The `xcf` crate (0.4, pure Rust) parses
//! GIMP's container: it walks each layer's RLE tile hierarchy into RGBA
//! pixels. GIMP itself writes RLE tiles (the XCF spec records contemporary
//! GIMP writing `comp=1`), which is all this decoder handles; a zlib-tile
//! file fails to parse and degrades to no preview like any other
//! undecodable input.
//!
//! Compositing is a bottom-up alpha-over of every visible layer at its
//! recorded offset with its recorded opacity. Limitations — all degrading
//! to `None` or an approximation rather than an error:
//! - Blend modes other than Normal (GIMP modes 0/28) composite as Normal;
//!   layer masks and groups are not applied. Close enough for a thumbnail.
//! - The `xcf` crate supports only RGB canvases (its header parser
//!   `unimplemented!()`s on anything else) and only XCF versions up to 11
//!   (GIMP 3.x writes v014+), so grayscale and very new files answer
//!   `None`; the header pre-checks below keep them off the crate's panic
//!   path.

use image::DynamicImage;
use xcf::{Layer, PropertyIdentifier, PropertyPayload, Xcf};

/// Largest canvas this decoder allocates; matches the 400 MP bound the
/// HEIC path uses in `decode_image`.
const MAX_CANVAS_PIXELS: u64 = 400_000_000;

/// Decode XCF bytes into a flattened RGBA image, or `None` when the bytes
/// are not an XCF this decoder can parse (see the module docs).
pub fn decode(data: &[u8]) -> Option<DynamicImage> {
    // Header layout (XCF spec): 9-byte magic "gimp xcf " (trailing space),
    // 4-byte version identifier ("file" = v0, "v0NN" = vNN), 1 pad byte,
    // width u32, height u32, colour type u32 (0 = RGB, 1 = grayscale).
    if !data.starts_with(b"gimp xcf ") || data.len() < 26 {
        return None;
    }
    let header_u32 = |off: usize| -> Option<u32> {
        Some(u32::from_be_bytes(data[off..off + 4].try_into().ok()?))
    };
    // The crate's header parser `unimplemented!()`s on non-RGB canvases and
    // only knows versions up to 11; pre-check so those answer None instead
    // of panicking or erroring deep inside.
    if header_u32(22)? != 0 {
        return None;
    }
    let width = header_u32(14)?;
    let height = header_u32(18)?;
    if width == 0 || height == 0 || (width as u64) * (height as u64) > MAX_CANVAS_PIXELS {
        return None;
    }
    let xcf = Xcf::load(std::io::Cursor::new(data)).ok()?;
    // Transparent canvas: visible layers composite over it bottom-up.
    let mut canvas = vec![0u8; width as usize * height as usize * 4];
    // `xcf.layers` is stored top-layer-first; GIMP composites bottom-up.
    for layer in xcf.layers.iter().rev() {
        composite_layer(&mut canvas, width, height, layer);
    }
    let img = image::RgbaImage::from_raw(width, height, canvas)?;
    Some(DynamicImage::ImageRgba8(img))
}

/// Alpha-over one visible layer onto the canvas at its recorded offset and
/// opacity. Invisible layers and off-canvas regions are skipped; the canvas
/// starts transparent, so a file whose layers are all hidden yields a
/// transparent image (correct XCF semantics).
fn composite_layer(canvas: &mut [u8], cw: u32, ch: u32, layer: &Layer) {
    let mut visible = true;
    let mut opacity = 1.0f32;
    let mut offset_x = 0i32;
    let mut offset_y = 0i32;
    for prop in &layer.properties {
        match prop.kind {
            PropertyIdentifier::PropVisible => visible = u32_prop(prop) != 0,
            PropertyIdentifier::PropOpacity => opacity = u32_prop(prop).min(255) as f32 / 255.0,
            // PROP_FLOAT_OPACITY (GIMP 2.10+) supersedes PROP_OPACITY.
            PropertyIdentifier::PropFloatOpacity => opacity = f32_prop(prop).clamp(0.0, 1.0),
            PropertyIdentifier::PropOffsets => {
                offset_x = i32_prop(prop, 0);
                offset_y = i32_prop(prop, 4);
            }
            _ => {}
        }
    }
    if !visible {
        return;
    }
    let pixels = layer.raw_rgba_buffer();
    let (lw, lh) = layer.dimensions();
    for ly in 0..lh {
        let cy = offset_y + ly as i32;
        if cy < 0 || cy >= ch as i32 {
            continue;
        }
        for lx in 0..lw {
            let cx = offset_x + lx as i32;
            if cx < 0 || cx >= cw as i32 {
                continue;
            }
            let sp = &pixels[(ly * lw + lx) as usize].0;
            let sa = sp[3] as f32 / 255.0 * opacity;
            if sa <= 0.0 {
                continue;
            }
            let di = (cy as usize * cw as usize + cx as usize) * 4;
            if sa >= 1.0 {
                canvas[di..di + 4].copy_from_slice(sp);
                continue;
            }
            // Source-over against the current canvas pixel.
            let da = canvas[di + 3] as f32 / 255.0;
            let oa = sa + da * (1.0 - sa);
            for k in 0..3 {
                let blended = (sp[k] as f32 * sa + canvas[di + k] as f32 * da * (1.0 - sa)) / oa;
                canvas[di + k] = blended.round() as u8;
            }
            canvas[di + 3] = (oa * 255.0).round() as u8;
        }
    }
}

fn payload(prop: &xcf::Property) -> &[u8] {
    match &prop.payload {
        PropertyPayload::Unknown(b) => b,
        _ => &[],
    }
}

fn u32_prop(prop: &xcf::Property) -> u32 {
    let b = payload(prop);
    u32::from_be_bytes(b[..4.min(b.len())].try_into().unwrap_or([0u8; 4]))
}

fn i32_prop(prop: &xcf::Property, off: usize) -> i32 {
    let b = payload(prop);
    if b.len() < off + 4 {
        return 0;
    }
    i32::from_be_bytes(b[off..off + 4].try_into().unwrap_or([0u8; 4]))
}

fn f32_prop(prop: &xcf::Property) -> f32 {
    let b = payload(prop);
    f32::from_be_bytes(b[..4.min(b.len())].try_into().unwrap_or([0u8; 4]))
}
