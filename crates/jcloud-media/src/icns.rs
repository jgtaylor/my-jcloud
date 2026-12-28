//! Apple icon family (`.icns`) decoding for the thumbnail/preview endpoint
//! (IF-1, 2026-12-28).
//!
//! An ICNS file is a magic-prefixed container of `ostype`-tagged icon
//! elements. The `icns` crate decodes both encodings found in the wild: the
//! legacy uncompressed RGB24 elements paired with an 8-bit alpha mask
//! (`is32`+`s8mk` … `it32`+`t8mk`, the 16×16…128×128 set macOS app bundles
//! still ship — every one of the 97 `.icns` files in this tree is of that
//! shape) and the PNG-encoded `ic07`..`ic14` elements. JPEG2000 elements
//! need the crate's `jp2io` feature, which this build leaves off: no file in
//! the tree uses one, and the feature drags hayro-jpeg2000/moxcms into the
//! single-binary budget. A family whose only large entries are JP2 falls
//! through to the next decodable entry (or `None` → 404).
//!
//! Selection: the largest entry the family actually carries, by pixel area,
//! decoded together with its mask by the crate. The crate's
//! `available_icons()` already skips mask elements and entries with no
//! matching element, so a family missing a mask still yields its maskless
//! entries.
//!
//! No pixel-count bound is needed: the format caps entries at 1024×1024,
//! so the largest possible output is ~1 MP — far under the 400 MP guard the
//! other decoders carry. Non-ICNS or empty-family bytes answer `None`
//! → 404, never a panic.

use image::DynamicImage;

/// Decode an ICNS icon family to its largest raster entry, or `None` when
/// the bytes are not an ICNS file or carry no decodable entry.
pub fn decode(data: &[u8]) -> Option<DynamicImage> {
    if !data.starts_with(b"icns") || data.len() < 8 {
        return None;
    }
    let family = icns::IconFamily::read(std::io::Cursor::new(data)).ok()?;
    // Largest entry first; an entry this build cannot decode (e.g. a JP2
    // icon with `jp2io` off) simply fails and we try the next.
    let mut types = family.available_icons();
    types.sort_by_key(|t| std::cmp::Reverse(t.pixel_width() * t.pixel_height()));
    for icon_type in types {
        let Ok(image) = family.get_icon_with_type(icon_type) else {
            continue;
        };
        let rgba = image.convert_to(icns::PixelFormat::RGBA);
        let Some(img) =
            image::RgbaImage::from_raw(rgba.width(), rgba.height(), rgba.data().to_vec())
        else {
            continue;
        };
        return Some(DynamicImage::ImageRgba8(img));
    }
    None
}
