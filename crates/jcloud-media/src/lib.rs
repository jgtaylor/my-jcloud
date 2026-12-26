//! Media metadata extraction — pure Rust, no ffmpeg.
//!
//! Covers what HTML5-era files commonly carry:
//! - **Images**: EXIF (JPEG APP1 / PNG eXIf / WebP RIFF EXIF / raw TIFF /
//!   HEIF fallback), including camera, lens, exposure, GPS and orientation;
//!   dimensions come from the `image` crate's header-only reader.
//! - **Decoding**: [`decode_image`] rasterises image bytes for the
//!   thumbnail/preview endpoints — `image`-crate formats first, then
//!   HEIF/HEIC via `heic-rs` (the `image` tree carries no HEVC decoder).
//! - **Audio**: ID3v2 + ID3v1 (MP3), FLAC STREAMINFO/VORBIS_COMMENT/PICTURE,
//!   Ogg Vorbis + OpusTags comments, RIFF/WAVE INFO + BEXT chunks.
//! - **Video/containers**: ISO BMFF (MP4/M4A/MOV) box walk (brands,
//!   duration, codec entries with dimensions, iTunes tags), Matroska/WebM
//!   EBML walk (codec names, duration, title tags, video dimensions).
//!
//! Everything is best-effort: unparseable files simply yield no entries, and
//! the viewer always renders what it got.

mod audio;
mod ebml;
mod exif;
mod id3;
mod mp4;
mod util;

pub use util::parse_duration_secs;

use std::path::Path;

/// One metadata item: display label + value, order preserved as returned.
#[derive(Clone, Debug)]
pub struct MetaEntry {
    pub label: String,
    pub value: String,
}

/// `(extension, media kind)` — the single source of truth for what this
/// crate recognises. `media_kind` classifies from this table; `PARSERS`
/// below covers the formats that also carry parseable metadata, and the
/// drift test enforces `PARSERS ⊆ RECOGNIZED_EXTS` so the classifier and
/// the metadata layer cannot drift apart again (E16).
const RECOGNIZED_EXTS: &[(&str, &str)] = &[
    // Images
    ("png", "image"),
    ("jpg", "image"),
    ("jpeg", "image"),
    ("gif", "image"),
    ("webp", "image"),
    ("bmp", "image"),
    ("svg", "image"),
    ("avif", "image"),
    ("avifs", "image"),
    ("tiff", "image"),
    ("tif", "image"),
    ("ico", "image"),
    ("heic", "image"),
    ("heif", "image"),
    // Video
    ("mkv", "video"),
    ("webm", "video"),
    ("ogv", "video"),
    ("mp4", "video"),
    ("mp4v", "video"),
    ("m4v", "video"),
    ("mov", "video"),
    ("3gp", "video"),
    ("3g2", "video"),
    ("mts", "video"),
    ("m2ts", "video"),
    // Audio
    ("mp3", "audio"),
    ("mka", "audio"),
    ("oga", "audio"),
    ("oggva", "audio"),
    ("ogg", "audio"),
    ("opus", "audio"),
    ("m4a", "audio"),
    ("aac", "audio"),
    ("wav", "audio"),
    ("wave", "audio"),
    ("wma", "audio"),
    ("flac", "audio"),
    ("alac", "audio"),
];

/// Parser function for one metadata format (see [`PARSERS`]).
type MetaParser = fn(&[u8]) -> Vec<MetaEntry>;

/// `(extension, parser)` — every format `gather` can read. Each entry must
/// also appear in `RECOGNIZED_EXTS` (the drift test enforces it); the parser
/// set used to contain extensions the classifier did not know (`avifs`,
/// `wave`, `3g2`).
const PARSERS: &[(&str, MetaParser)] = &[
    ("jpg", exif::jpeg_meta),
    ("jpeg", exif::jpeg_meta),
    ("png", exif::png_meta),
    ("webp", exif::webp_meta),
    ("tif", exif::tiff_meta),
    ("tiff", exif::tiff_meta),
    ("heic", exif::heif_meta),
    ("heif", exif::heif_meta),
    ("avif", exif::heif_meta),
    ("avifs", exif::heif_meta),
    ("mp3", id3::mp3_meta),
    ("flac", audio::flac_meta),
    ("ogg", audio::ogg_meta),
    ("oga", audio::ogg_meta),
    ("opus", audio::ogg_meta),
    ("wav", audio::riff_meta),
    ("wave", audio::riff_meta),
    ("mp4", mp4::mp4_meta),
    ("m4a", mp4::mp4_meta),
    ("m4v", mp4::mp4_meta),
    ("mov", mp4::mp4_meta),
    ("mp4v", mp4::mp4_meta),
    ("3gp", mp4::mp4_meta),
    ("3g2", mp4::mp4_meta),
    ("mkv", ebml::ebml_meta),
    ("webm", ebml::ebml_meta),
    ("mka", ebml::ebml_meta),
    ("ogv", ebml::ebml_meta),
];

/// Media kind of a file for the browser viewer: `"image"`, `"video"`, or
/// `"audio"`; `None` for everything else. Trusts the mime type first, then
/// falls back to `RECOGNIZED_EXTS` for containers/codecs the mime lookup
/// may miss. HTML5 playback coverage is intentionally broad: every format a
/// major browser can play natively.
pub fn media_kind(name: &str, mime: &str) -> Option<&'static str> {
    let kind = match mime {
        m if m.starts_with("image/") => Some("image"),
        m if m.starts_with("video/") => Some("video"),
        m if m.starts_with("audio/") => Some("audio"),
        "application/ogg" => Some("audio"),
        _ => None,
    };
    if kind.is_some() {
        return kind;
    }
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_lowercase())
        .as_deref()
        .and_then(|ext| {
            RECOGNIZED_EXTS
                .iter()
                .find(|(re, _)| *re == ext)
                .map(|(_, k)| *k)
        })
}

/// Collect text-based metadata for a media file (see module docs). Empty
/// when the format is unknown or carries no parseable metadata.
pub fn gather(path: &Path) -> Vec<MetaEntry> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let Some(parser) = PARSERS.iter().find(|(e, _)| *e == ext).map(|(_, p)| p) else {
        return Vec::new();
    };
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(_) => return Vec::new(),
    };
    parser(&data)
}

/// Embedded cover art for audio files (ID3v2 APIC, FLAC PICTURE, MP4 covr).
/// Returns `(mime, bytes)` for the first picture found.
pub fn cover_art(path: &Path) -> Option<(String, Vec<u8>)> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let data = std::fs::read(path).ok()?;
    match ext.as_str() {
        "mp3" => id3::id3v2_parse(&data).1,
        "flac" => audio::flac_picture(&data),
        "mp4" | "m4a" | "m4v" | "mov" => mp4::mp4_cover(&data),
        _ => None,
    }
}

/// Decode `data` into a raster image for the thumbnail/preview endpoints.
///
/// Tries the `image` crate's formats first (jpeg/png/gif/webp/bmp/tiff/ico),
/// then falls back to `heic-rs` for HEIF/HEIC still pictures — the
/// `image` 0.25 tree this repo links carries no HEVC decoder, so iPhone
/// HEIC photos were undecodable (preview 400s). `None` when no decoder
/// recognises the bytes: callers map that to a 404 "no preview available"
/// — the client renders a placeholder — never a 500.
///
/// The HEIC path bounds its output allocation with
/// [`heic_rs::DecodeOptions::max_pixels`] (400 MP, above the pre-decode
/// dimension guard the image-crate formats use), so an oversized or
/// malformed HEIC answers `None` like any other undecodable input.
pub fn decode_image(data: &[u8]) -> Option<image::DynamicImage> {
    // Preferred path: everything the `image` crate decodes.
    if let Ok(reader) = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format()
    {
        if let Ok(img) = reader.decode() {
            return Some(img);
        }
    }
    // HEIF/HEIC fallback. Requesting Rgba8 directly avoids a second
    // conversion; `max_pixels` refuses oversized images inside the decoder
    // instead of allocating first (a 1 Gpx HEIC would be a 4 GB RGBA
    // buffer). Any failure — including oversized — maps to None.
    let options = heic_rs::DecodeOptions {
        layout: heic_rs::PixelLayout::Rgba8,
        max_pixels: Some(400_000_000),
        ..Default::default()
    };
    let decoded = heic_rs::decode(data, &options).ok()?;
    match decoded.layout {
        heic_rs::PixelLayout::Rgba8 => {
            image::RgbaImage::from_raw(decoded.width, decoded.height, decoded.data)
                .map(image::DynamicImage::ImageRgba8)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_kind_extension_fallback_matches_gather() {
        // Every extension dispatched by gather()/cover_art() must classify
        // without a mime type; extension lists used to diverge.
        for (name, kind) in [
            ("song.mp3", "audio"),
            ("song.ogg", "audio"),
            ("movie.mp4", "video"),
            ("movie.mov", "video"),
            ("song.m4a", "audio"),
            ("clip.mp4v", "video"),
        ] {
            assert_eq!(media_kind(name, ""), Some(kind), "{name}");
        }
        assert_eq!(media_kind("notes.txt", ""), None);
        // Mime still wins over extension.
        assert_eq!(media_kind("notes.txt", "audio/mpeg"), Some("audio"));
    }

    #[test]
    fn parser_extensions_are_all_classified() {
        // E16 drift guard: every extension `gather` can parse must also be
        // classified by `media_kind`. The two tables serve different
        // purposes (parser-backed formats vs. browser-viewable formats), so
        // this test — not a shared table — is the guarantee that they stay
        // aligned; it failed on the pre-fix divergence (`avifs`, `wave`,
        // `3g2` were parsed but not classified).
        for (ext, _) in PARSERS {
            assert!(
                RECOGNIZED_EXTS.iter().any(|(re, _)| re == ext),
                "gather parses {ext:?} but RECOGNIZED_EXTS does not classify it"
            );
        }
    }
}
