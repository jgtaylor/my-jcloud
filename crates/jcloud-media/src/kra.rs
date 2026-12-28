//! Krita document (`.kra`) decoding for the thumbnail/preview endpoint
//! (IF-4, 2026-12-28).
//!
//! A `.kra` is a plain zip container. Krita writes the flattened composite
//! as `mergedimage.png` at the archive root, plus a lower-resolution
//! `preview.png`; per-layer tiles live under the document directory. For a
//! thumbnail the composite is all we need: extract `mergedimage.png`
//! (falling back to `preview.png`) and decode it with the `image` crate —
//! no Krita-specific parsing.
//!
//! Limits: animation frames and layer structure are ignored (the composite
//! is what the thumbnail shows); a `.kra` carrying neither PNG answers
//! `None` → 404. The 400 MP pixel bound the other decoders carry is applied
//! to the extracted PNG's recorded dimensions before full decode, so a
//! giant canvas cannot allocate first.

use image::DynamicImage;
use std::io::Read;

const MAX_PIXELS: u64 = 400_000_000;

/// Decode a Krita document's flattened composite, or `None` when the bytes
/// are not a zip/KRA or carry no decodable PNG.
pub fn decode(data: &[u8]) -> Option<DynamicImage> {
    if !data.starts_with(b"PK\x03\x04") {
        return None;
    }
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(data)).ok()?;
    for name in ["mergedimage.png", "preview.png"] {
        let Ok(entry) = archive.by_name(name) else {
            continue;
        };
        let mut bytes = Vec::new();
        if entry.take(u64::MAX).read_to_end(&mut bytes).is_err() {
            continue;
        }
        // Same pre-decode pixel bound the thumb endpoint applies to
        // image-crate formats: read the recorded dimensions first so a
        // giant canvas cannot allocate before we reject it.
        if let Ok(reader) =
            image::ImageReader::new(std::io::Cursor::new(&bytes)).with_guessed_format()
            && let Ok((w, h)) = reader.into_dimensions()
            && u64::from(w).saturating_mul(u64::from(h)) > MAX_PIXELS
        {
            return None;
        }
        if let Ok(img) = image::load_from_memory(&bytes) {
            return Some(img);
        }
    }
    None
}
