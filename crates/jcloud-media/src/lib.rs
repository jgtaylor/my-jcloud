//! Media metadata extraction — pure Rust, no ffmpeg.
//!
//! Covers what HTML5-era files commonly carry:
//! - **Images**: EXIF (JPEG APP1 / PNG eXIf / WebP RIFF EXIF / raw TIFF /
//!   HEIF fallback), including camera, lens, exposure, GPS and orientation;
//!   dimensions come from the `image` crate's header-only reader.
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

use std::path::Path;

/// One metadata item: display label + value, order preserved as returned.
#[derive(Clone, Debug)]
pub struct MetaEntry {
    pub label: String,
    pub value: String,
}

/// Media kind of a file for the browser viewer: `"image"`, `"video"`, or
/// `"audio"`; `None` for everything else. Trusts the mime type first, then
/// falls back to a curated extension list for containers/codecs the mime
/// lookup may miss. HTML5 playback coverage is intentionally broad: every
/// format a major browser can play natively.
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
    match name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_lowercase())
        .as_deref()
    {
        Some(
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "avif" | "tiff" | "tif"
            | "ico" | "heic" | "heif",
        ) => Some("image"),
        Some("mkv" | "webm" | "ogv" | "mp4" | "mp4v" | "m4v" | "mov" | "3gp" | "mts" | "m2ts") => {
            Some("video")
        }
        Some(
            "mp3" | "mka" | "oga" | "oggva" | "ogg" | "opus" | "m4a" | "aac" | "wav" | "wma"
            | "flac" | "alac",
        ) => Some("audio"),
        _ => None,
    }
}

/// Collect text-based metadata for a media file (see module docs). Empty
/// when the format is unknown or carries no parseable metadata.
pub fn gather(path: &Path) -> Vec<MetaEntry> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(_) => return Vec::new(),
    };
    match ext.as_str() {
        "jpg" | "jpeg" => exif::jpeg_meta(&data),
        "png" => exif::png_meta(&data),
        "webp" => exif::webp_meta(&data),
        "tif" | "tiff" => exif::tiff_meta(&data),
        "heic" | "heif" | "avif" | "avifs" => exif::heif_meta(&data),
        "mp3" => id3::mp3_meta(&data),
        "flac" => audio::flac_meta(&data),
        "ogg" | "oga" | "opus" => audio::ogg_meta(&data),
        "wav" | "wave" => audio::riff_meta(&data),
        "mp4" | "m4a" | "m4v" | "mov" | "mp4v" | "3gp" | "3g2" => mp4::mp4_meta(&data),
        "mkv" | "webm" | "mka" | "ogv" => ebml::ebml_meta(&data),
        _ => Vec::new(),
    }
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
}
