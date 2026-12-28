//! XBM (`.xbm`) decoding for the thumbnail/preview endpoint (IF-7,
//! 2026-12-28).
//!
//! XBM is a plain-ASCII monochrome bitmap: `#define <name>_width` /
//! `_height` declarations plus a `static … <name>_bits[]` array of hex
//! bytes — one byte per 8 horizontal pixels, most-significant bit first,
//! rows padded to byte boundaries. No crate in the tree decodes it (the
//! `image` crate has no XBM format), so this module parses the declaration
//! directly; the type keyword on the array (`char` vs `unsigned char`) is
//! irrelevant and ignored.
//!
//! Rendering: a set bit is black, a clear bit is white — the opaque
//! black-on-white a viewer shows for a mask bitmap, legible on the grid's
//! dark background. Limits: no colour (the format carries none); missing or
//! malformed declarations, a bits array too small for the declared
//! geometry, or more than the 400 MP pixel bound answer `None` → 404.

use image::{DynamicImage, GrayImage};

const MAX_PIXELS: u64 = 400_000_000;

/// Decode an XBM source to a grayscale bitmap, or `None` when the bytes are
/// not a parseable XBM.
pub fn decode(data: &[u8]) -> Option<DynamicImage> {
    // XBM is ASCII; a binary blob cannot be one. Cheap pre-checks before
    // the full scan.
    if !data.starts_with(b"#") && !data.starts_with(b"/*") {
        return None;
    }
    let text = std::str::from_utf8(data).ok()?;
    if !text.contains("_width") || !text.contains("_bits") {
        return None;
    }

    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("#define") else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let (Some(name), Some(value)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Some(value) = parse_u32(value) else {
            continue;
        };
        if name.ends_with("_width") {
            width = Some(value);
        } else if name.ends_with("_height") {
            height = Some(value);
        }
    }
    let (Some(width), Some(height)) = (width, height) else {
        return None;
    };
    if width == 0 || height == 0 || (width as u64) * (height as u64) > MAX_PIXELS {
        return None;
    }

    // Bits array: everything between the first `{` after `_bits` and the
    // matching `}`. Tokens are `0x..,` hex or decimal; values above 255
    // truncate as C `char` semantics would.
    let bits_at = text.find("_bits")?;
    let open = text[bits_at..].find('{')? + bits_at;
    let close = text[open..].find('}')? + open;
    let mut bytes: Vec<u8> = Vec::new();
    for token in text[open + 1..close].split_whitespace() {
        if let Some(value) = parse_u32(token) {
            bytes.push(value as u8);
        }
    }

    let stride = (width as u64).div_ceil(8);
    if (bytes.len() as u64) < stride * height as u64 {
        return None;
    }

    let mut img = GrayImage::new(width, height);
    for (i, px) in img.pixels_mut().enumerate() {
        let y = (i as u64) / width as u64;
        let x = (i as u64) % width as u64;
        let byte = bytes[(y * stride + x / 8) as usize];
        // MSB-first: bit 7 is the leftmost pixel of the byte.
        let set = (byte >> (7 - (x % 8) as u32)) & 1 == 1;
        *px = image::Luma([if set { 0 } else { 255 }]);
    }
    Some(DynamicImage::ImageLuma8(img))
}

/// Parse an XBM numeric token: `0x`-prefixed hex or decimal, optional
/// trailing comma (array elements are comma-separated).
fn parse_u32(token: &str) -> Option<u32> {
    let token = token.trim_end_matches(',');
    if let Some(hex) = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))
    {
        u32::from_str_radix(hex, 16).ok()
    } else {
        token.parse().ok()
    }
}
