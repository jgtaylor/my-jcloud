//! Media metadata extraction — pure Rust, no ffmpeg.
//!
//! Covers what HTML5-era files commonly carry:
//! - **Images**: EXIF (JPEG APP1 / PNG eXIf / WebP RIFF EXIF / raw TIFF /
//!   HEIF fallback), including camera, lens, exposure, GPS and orientation;
//!   dimensions come from the `image` crate's header-only reader.
//! - **Decoding**: [`decode_image`] rasterises image bytes for the
//!   thumbnail/preview endpoints — `image`-crate formats first (incl.
//!   PNM), then GIMP XCF (visible layers flattened via the `xcf` crate),
//!   Apple icon families via the `icns` crate, Krita documents (the merged
//!   image out of the `.kra` zip), Adobe Photoshop documents (visible layers
//!   composited via the `ag-psd` crate), XBM (hand-rolled ASCII parser), and
//!   HEIF/HEIC via `heic-rs` (the `image` tree carries no HEVC decoder).
//!   [`exif_orientation`] reports the stored EXIF Orientation tag
//!   (TIFF-family files and JPEG APP1); the thumbnail endpoint applies
//!   it so phone photos are no longer served sideways.
//! - **Audio**: ID3v2 + ID3v1 (MP3), FLAC STREAMINFO/VORBIS_COMMENT/PICTURE,
//!   Ogg Vorbis + OpusTags comments, RIFF/WAVE INFO + BEXT chunks.
//! - **Video/containers**: ISO BMFF (MP4/M4A/MOV) box walk (brands,
//!   duration, codec entries with dimensions, iTunes tags), Matroska/WebM
//!   EBML walk (codec names, duration, title tags, video dimensions).
//! - **Bounded duration**: [`duration_secs`] reads head/tail windows
//!   instead of the whole file, so previewing a multi-GB phone video does
//!   not OOM the host (RC-7); [`gather`] degrades oversized files to a
//!   duration-only entry for the same reason.
//!
//! Everything is best-effort: unparseable files simply yield no entries, and
//! the viewer always renders what it got.

mod audio;
mod ebml;
mod exif;
mod icns;
mod id3;
mod kra;
mod mp4;
mod psd;
mod util;
mod xbm;
mod xcf;

pub use exif::exif_orientation;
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
    ("dng", "image"),
    ("xcf", "image"),
    ("icns", "image"),
    ("kra", "image"),
    ("ppm", "image"),
    ("pbm", "image"),
    ("pgm", "image"),
    ("xbm", "image"),
    ("svgz", "image"),
    ("psd", "image"),
    ("psb", "image"),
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
    ("dng", exif::tiff_meta),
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

/// Files up to this size are metadata-scanned with a single whole-file
/// read; larger ones take the bounded window path instead (RC-7: a 12 GB
/// phone video preview used to slurp the whole file and OOM the 15 GB
/// host). Containers the bounded lookup covers degrade to duration-only
/// entries; other oversized formats yield no entries.
const GATHER_INLINE_LIMIT: u64 = 64 << 20;

/// Head/tail window sizes for the bounded duration lookup (RC-7).
const HEAD_WINDOW: usize = 1 << 20; // 1 MiB — covers fast-start `moov`
const TAIL_WINDOW: usize = 32 << 20; // 32 MiB — camera-recorded `moov`-at-end
const MOOV_BODY_READ: usize = 1 << 20; // `mvhd` is the first `moov` child

/// Container duration in seconds with BOUNDED reads (RC-7 OOM fix):
/// ISO BMFF via a head window (fast-start `moov`) or a backwards tail
/// scan (camera recordings write `mdat` first, `moov` last — iPhone
/// videos); Matroska/WebM via a head-window element scan. `None` for
/// unknown or unparseable containers — callers fall back (the preview
/// path seeks to 1 s). Never slurps the whole file.
pub fn duration_secs(path: &Path) -> Option<f64> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().map(|m| m.len()).ok()?;
    match ext.as_str() {
        "mp4" | "m4a" | "m4v" | "mov" | "mp4v" | "3gp" | "3g2" => {
            mp4_duration_bounded(&mut file, len)
        }
        "mkv" | "webm" | "mka" | "ogv" => {
            use std::io::{Read, Seek};
            let mut head = vec![0u8; HEAD_WINDOW.min(len as usize)];
            file.seek(std::io::SeekFrom::Start(0)).ok()?;
            file.read_exact(&mut head).ok()?;
            ebml::ebml_duration(&head)
        }
        _ => None,
    }
}

/// Windowed ISO BMFF duration: head window first (fast-start `moov`),
/// then a backwards scan of the tail window for a plausible `moov` box
/// header (camera recordings put `moov` last). The located box's first
/// [`MOOV_BODY_READ`] bytes are read — `mvhd` is `moov`'s first child,
/// so the whole (potentially hundreds-of-MB) `moov` never has to be.
fn mp4_duration_bounded(file: &mut std::fs::File, len: u64) -> Option<f64> {
    use std::io::{Read, Seek, SeekFrom};
    let mut head = vec![0u8; HEAD_WINDOW.min(len as usize)];
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_exact(&mut head).ok()?;
    if len <= HEAD_WINDOW as u64 {
        return mp4::mp4_duration(&head);
    }
    if let Some(d) = mp4::mp4_duration(&head) {
        return Some(d);
    }
    // `moov`-at-end: scan the tail window for a plausible box header.
    let tail_len = TAIL_WINDOW.min(len as usize);
    let mut tail = vec![0u8; tail_len];
    file.seek(SeekFrom::End(-(tail_len as i64))).ok()?;
    file.read_exact(&mut tail).ok()?;
    let tail_start = len - tail_len as u64;
    // A candidate `moov` fourcc at offset `f` implies the box header
    // (size field) at `f - 4` and the box body at `f + 4`.
    let mut i = tail.len();
    while i >= 12 {
        if tail[i - 8..i - 4] == *b"moov" {
            let box_start = tail_start + (i - 12) as u64;
            let size = util::be_u32(&tail, i - 12) as u64;
            if size >= 8 && size <= len - box_start {
                let body_len = (size - 8).min(MOOV_BODY_READ as u64) as usize;
                let mut body = vec![0u8; body_len];
                if file.seek(SeekFrom::Start(box_start + 8)).is_ok()
                    && file.read_exact(&mut body).is_ok()
                    && let Some(d) = mp4::mp4_duration_from_moov_body(&body)
                {
                    return Some(d);
                }
            }
        }
        i -= 1;
    }
    None
}

/// Collect text-based metadata for a media file (see module docs). Empty
/// when the format is unknown or carries no parseable metadata.
///
/// Files above [`GATHER_INLINE_LIMIT`] are NOT slurped (RC-7): containers
/// the bounded [`duration_secs`] lookup covers answer with a single
/// duration entry; everything else yields no entries. In practice the
/// oversized files are phone videos, and the viewer only needs the
/// duration there.
pub fn gather(path: &Path) -> Vec<MetaEntry> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let Some(parser) = PARSERS.iter().find(|(e, _)| *e == ext).map(|(_, p)| p) else {
        return Vec::new();
    };
    let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if len > GATHER_INLINE_LIMIT {
        return duration_secs(path)
            .map(|s| vec![util::entry("Duration", util::fmt_duration(s))])
            .unwrap_or_default();
    }
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(_) => return Vec::new(),
    };
    parser(&data)
}

/// Embedded cover art for audio files (ID3v2 APIC, FLAC PICTURE, MP4 covr).
/// Returns `(mime, bytes)` for the first picture found.
///
/// Files above [`GATHER_INLINE_LIMIT`] are skipped (no cover art) — the
/// same RC-7 tradeoff as [`gather`]: the whole-file read bounds thumbnail
/// latency and RAM for multi-gigabyte phone videos.
pub fn cover_art(path: &Path) -> Option<(String, Vec<u8>)> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if len > GATHER_INLINE_LIMIT {
        return None;
    }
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
/// Tries the `image` crate's formats first (jpeg/png/gif/webp/bmp/tiff/ico/
/// pnm), then the DNG/TIFF-family IFD1 JPEG preview (RAW members — the
/// `image` tree carries no RAW decoder, so without this every DNG preview
/// 404'd), then GIMP XCF (F-2/IF-3: the visible layers flattened onto the
/// canvas — the `image` tree carries no XCF decoder, so without this every
/// .xcf preview 404'd), then Apple icon families (IF-1), Krita documents
/// (IF-4) and XBM (IF-7) — none of which the `image` tree decodes — and
/// finally falls back to `heic-rs` for HEIF/HEIC still pictures: the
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
        && let Ok(img) = reader.decode()
    {
        return Some(img);
    }
    // TIFF-family RAW fallback (DNG & friends): neither the `image` tree
    // nor heic-rs reads a DNG's raw strip, but a DNG carries a JPEG
    // either as an IFD1 thumbnail or — on phone DNGs — as the whole
    // image in the IFD0 strip (Compression 6/7); extract and decode it
    // (V5 on-device, 2026-12-27: the iOS album's RAW members 404'd
    // without it).
    if let Some(jpeg) = exif::tiff_embedded_jpeg(data)
        && let Ok(img) = image::load_from_memory(&jpeg)
    {
        return Some(img);
    }
    // GIMP XCF (F-2/IF-3): the `image` tree carries no XCF decoder, so
    // GIMP working files 404'd here. Flatten the visible layers onto the
    // canvas ourselves; the magic check inside keeps non-XCF bytes off the
    // parse path.
    if let Some(img) = xcf::decode(data) {
        return Some(img);
    }
    // Apple icon families (IF-1): the `image` tree has no ICNS decoder,
    // so macOS .icns files 404'd here. Decode the largest entry with its
    // alpha mask; the magic check inside keeps other bytes off the path.
    if let Some(img) = icns::decode(data) {
        return Some(img);
    }
    // Krita documents (IF-4): a .kra is a zip with a merged-image PNG;
    // the `image` tree cannot probe a zip, so without this every .kra
    // preview 404'd.
    if let Some(img) = kra::decode(data) {
        return Some(img);
    }
    // XBM (IF-7): plain-ASCII monochrome bitmap; no crate decodes it, so
    // parse the declaration here. The structural pre-checks keep non-XBM
    // text off the pixel path.
    if let Some(img) = xbm::decode(data) {
        return Some(img);
    }
    // Adobe Photoshop documents (IF-2): the `image` tree carries no PSD/PSB
    // decoder, so Photoshop working files 404'd here. Composite the visible
    // layers with ag-psd; the magic/version/dimension pre-checks inside keep
    // foreign bytes and oversized headers off the parse path.
    if let Some(img) = psd::decode(data) {
        return Some(img);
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
    fn decode_image_reads_psd_composite() {
        // IF-2: a real 300x300 RGB Photoshop document must composite to
        // pixels, not 404.
        let bytes = std::fs::read(fixture("net_boots_vector.psd")).unwrap();
        let img = decode_image(&bytes).expect("PSD composite decodes");
        assert_eq!(img.width(), 300);
        assert_eq!(img.height(), 300);
    }

    #[test]
    fn psd_classification_and_header_guards() {
        assert_eq!(media_kind("art.psd", ""), Some("image"));
        assert_eq!(media_kind("art.psb", ""), Some("image"));
        // Truncated header: None without ever reaching the parser.
        let mut truncated = b"8BPS\x00\x01garbage".to_vec();
        truncated.resize(12, 0);
        assert!(decode_image(&truncated).is_none());
        // Oversized header (30000x20000 = 600 MP): declined on the header
        // alone, before any allocation.
        let mut huge = Vec::new();
        huge.extend_from_slice(b"8BPS");
        huge.extend_from_slice(&1u16.to_be_bytes()); // version: PSD
        huge.extend_from_slice(&[0u8; 6]); // reserved
        huge.extend_from_slice(&3u16.to_be_bytes()); // channels
        huge.extend_from_slice(&30000u32.to_be_bytes()); // height
        huge.extend_from_slice(&20000u32.to_be_bytes()); // width
        huge.extend_from_slice(&8u16.to_be_bytes()); // depth
        huge.extend_from_slice(&3u16.to_be_bytes()); // RGB
        assert!(decode_image(&huge).is_none());
    }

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

    // ---- RC-7: bounded duration lookup + large-file gather ----

    fn fixture(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures")
            .join(name)
    }

    fn tmp_file(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("jcloud-media-tests-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn duration_secs_faststart_mov() {
        // moov at offset 24 of the fixture: the head window finds it
        // directly (fast-start muxing).
        let d = duration_secs(&fixture("video_faststart.mov")).expect("faststart duration");
        assert!((d - 3.0).abs() < 0.5, "got {d}");
    }

    #[test]
    fn duration_secs_moov_at_end_mov() {
        // moov at 99.8% of the fixture (camera-style muxing): the head
        // window misses it and the tail scan must locate the box.
        let d = duration_secs(&fixture("video_moov_end.mov")).expect("moov-end duration");
        assert!((d - 60.0).abs() < 1.0, "got {d}");
    }

    #[test]
    fn duration_secs_none_for_garbage_and_unknown_ext() {
        let junk = tmp_file("junk.mov", b"not an mp4 at all, just bytes");
        assert_eq!(duration_secs(&junk), None);
        std::fs::remove_file(&junk).ok();
        let txt = tmp_file("notes.txt", b"hello");
        assert_eq!(duration_secs(&txt), None);
        std::fs::remove_file(&txt).ok();
    }

    #[test]
    fn duration_secs_tail_scan_on_synthetic_file() {
        // ftyp + 2 MiB mdat + moov[mvhd]: the 1 MiB head window misses the
        // moov; the tail scan must find it. ts=1000, dur=42000 -> 42 s.
        fn box_(fourcc: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut v = Vec::with_capacity(8 + body.len());
            v.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
            v.extend_from_slice(fourcc);
            v.extend_from_slice(body);
            v
        }
        let mut mvhd_body = vec![0u8; 12];
        mvhd_body.extend_from_slice(&1000u32.to_be_bytes());
        mvhd_body.extend_from_slice(&42_000u32.to_be_bytes());
        let mvhd = box_(b"mvhd", &mvhd_body);
        let moov = box_(b"moov", &mvhd);
        let mdat_len = 2 * 1024 * 1024;
        let mut buf = box_(b"ftyp", b"isom\0\0\0\0isom");
        buf.extend_from_slice(&box_(b"mdat", &vec![0u8; mdat_len]));
        buf.extend_from_slice(&moov);
        let path = tmp_file("synthetic_tailscan.mov", &buf);
        let d = duration_secs(&path).expect("tail-scan duration");
        assert!((d - 42.0).abs() < 0.01, "got {d}");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn gather_large_file_is_bounded_to_duration() {
        // RC-7: above GATHER_INLINE_LIMIT the viewer metadata path must not
        // slurp the file — it answers with the duration-only entry instead.
        fn box_(fourcc: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut v = Vec::with_capacity(8 + body.len());
            v.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
            v.extend_from_slice(fourcc);
            v.extend_from_slice(body);
            v
        }
        let mut mvhd_body = vec![0u8; 12];
        mvhd_body.extend_from_slice(&1000u32.to_be_bytes());
        mvhd_body.extend_from_slice(&42_000u32.to_be_bytes());
        let moov = box_(b"moov", &box_(b"mvhd", &mvhd_body));
        let mut buf = box_(b"ftyp", b"isom\0\0\0\0isom");
        buf.extend_from_slice(&moov);
        // Pad past the 64 MiB inline limit with a trailing mdat.
        let pad = (65 * 1024 * 1024) - buf.len();
        buf.extend_from_slice(&box_(b"mdat", &vec![0u8; pad]));
        let path = tmp_file("synthetic_large.mp4", &buf);
        let entries = gather(&path);
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0].label, "Duration");
        assert_eq!(entries[0].value, "0:42");
        std::fs::remove_file(&path).ok();
    }

    // ---- V5 on-device (2026-12-27): DNG previews ----
    //
    // The iOS album's RAW members (`image/x-adobe-dng`) 404'd on every
    // preview request: neither the `image` tree (no RAW decoder) nor
    // heic-rs reads a DNG, so `decode_image` answered None and the album
    // tile had no cover and the in-album viewer stayed blank.

    #[test]
    fn decode_image_falls_back_to_dng_ifd1_preview() {
        // A minimal JPEG preview (4x3) embedded in a synthetic DNG's IFD1:
        // the TIFF raw strip is undecodable here (as in a real DNG's
        // lossless-JPEG strips), so decode_image must extract the IFD1
        // JPEG (tags 0x0201/0x0202) instead of answering None.
        let mut jpeg = Vec::new();
        image::DynamicImage::new_rgb8(4, 3)
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();

        // Little-endian TIFF: header -> IFD0 (one ExifIFD pointer entry,
        // next-IFD -> 26) -> IFD1 (0x0201 offset + 0x0202 length) -> JPEG.
        let jpeg_off = 8 + (2 + 12 + 4) + (2 + 24 + 4);
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II\x2a\x00");
        tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 offset
        // IFD0: 1 entry — tag 0x8769 (ExifIFD), LONG, count 1, value 0.
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x8769u16.to_le_bytes());
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
        tiff.extend_from_slice(&26u32.to_le_bytes()); // next IFD (IFD1)
        // IFD1: 2 entries — JPEGInterchangeFormat + its length.
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&0x0201u16.to_le_bytes());
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&(jpeg_off as u32).to_le_bytes());
        tiff.extend_from_slice(&0x0202u16.to_le_bytes());
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&(jpeg.len() as u32).to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes()); // no further IFD
        tiff.extend_from_slice(&jpeg);

        let img = decode_image(&tiff).expect("DNG IFD1 preview decodes");
        assert_eq!(img.width(), 4);
        assert_eq!(img.height(), 3);
    }

    #[test]
    fn decode_image_falls_back_to_dng_jpeg_strip() {
        // Phone DNGs (the V5 album members) have NO IFD1: the whole
        // image is a baseline JPEG in the IFD0 strip (Compression
        // 0x0103 = 7). decode_image must serve that strip, not 404.
        let mut jpeg = Vec::new();
        image::DynamicImage::new_rgb8(5, 2)
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();

        // Little-endian TIFF: header -> IFD0 (Compression=7,
        // StripOffsets, StripByteCounts; next-IFD 0) -> JPEG.
        let jpeg_off = 8 + (2 + 3 * 12 + 4);
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II\x2a\x00");
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes()); // 3 entries
        // 0x0103 Compression = 7 (new-style JPEG), SHORT.
        tiff.extend_from_slice(&0x0103u16.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&7u16.to_le_bytes());
        tiff.extend_from_slice(&[0u8; 2]);
        // 0x0111 StripOffsets = jpeg_off, LONG.
        tiff.extend_from_slice(&0x0111u16.to_le_bytes());
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&(jpeg_off as u32).to_le_bytes());
        // 0x0117 StripByteCounts = jpeg.len(), LONG.
        tiff.extend_from_slice(&0x0117u16.to_le_bytes());
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&(jpeg.len() as u32).to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes()); // no IFD1
        tiff.extend_from_slice(&jpeg);

        let img = decode_image(&tiff).expect("DNG JPEG strip decodes");
        assert_eq!(img.width(), 5);
        assert_eq!(img.height(), 2);
    }

    #[test]
    fn dng_classifies_as_image_without_a_mime() {
        // The extension fallback must know DNG (mime-less RAW files still
        // classify; `image/x-adobe-dng` already did via the mime prefix).
        assert_eq!(media_kind("IMG_5686.dng", ""), Some("image"));
    }

    // ---- F-2 / IF-3 (2026-12-28): GIMP XCF previews ----
    //
    // GIMP working files (.xcf) 404'd on the preview endpoint: neither the
    // `image` tree nor heic-rs reads XCF. Fixtures are real files from the
    // user's tree: a two-layer file written by pre-2.7 GIMP (version
    // identifier "file") and a single-layer GIMP 2.10-era file (v011).

    #[test]
    fn decode_image_flattens_two_layer_xcf() {
        let bytes = std::fs::read(fixture("xcf_two_layers.xcf")).unwrap();
        let img = decode_image(&bytes).expect("two-layer XCF decodes");
        assert_eq!((img.width(), img.height()), (330, 476));
        // The bottom layer is opaque, so the flattened canvas carries
        // opaque pixels — an all-transparent result would mean nothing
        // composited.
        let rgba = img.to_rgba8();
        assert!(rgba.pixels().any(|p| p[3] == 255));
    }

    #[test]
    fn decode_image_decodes_v11_xcf() {
        let bytes = std::fs::read(fixture("xcf_single_layer.xcf")).unwrap();
        let img = decode_image(&bytes).expect("v011 XCF decodes");
        assert_eq!((img.width(), img.height()), (3478, 2082));
    }

    #[test]
    fn xcf_classifies_as_image_without_a_mime() {
        assert_eq!(media_kind("drawing.xcf", ""), Some("image"));
    }

    #[test]
    fn decode_image_ignores_non_xcf_bytes() {
        // The magic check must not misfire on other files, and a truncated
        // header must answer None rather than panic.
        assert_eq!(decode_image(b"gimp xcf "), None);
        assert_eq!(
            decode_image(b"gimp xcf file\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0"),
            None
        );
    }

    // ---- Batch 1 (2026-12-28): ICNS / KRA / PPM / XBM previews ----
    //
    // Fixtures are real files from the user's tree: a macOS app-bundle
    // icon (legacy RGB24+mask element set, the shape all 97 .icns files
    // in the tree carry), a Krita document (merged composite + preview
    // PNGs inside a zip), a Netpbm P6 sample, and an X11 XBM bitmap.

    #[test]
    fn decode_image_decodes_icns_largest_entry() {
        let bytes = std::fs::read(fixture("app_icon.icns")).unwrap();
        let img = decode_image(&bytes).expect("icns decodes");
        // The fixture carries the legacy set; the largest entry is it32
        // (128x128) with its t8mk alpha mask.
        assert_eq!((img.width(), img.height()), (128, 128));
        let rgba = img.to_rgba8();
        assert!(rgba.pixels().any(|p| p[3] == 255), "mask composited");
    }

    #[test]
    fn decode_image_decodes_kra_merged_image() {
        let bytes = std::fs::read(fixture("krita_signature.kra")).unwrap();
        let img = decode_image(&bytes).expect("kra decodes");
        // The merged composite, not the preview.png fallback.
        assert_eq!((img.width(), img.height()), (2400, 758));
    }

    #[test]
    fn decode_image_decodes_ppm() {
        let bytes = std::fs::read(fixture("teapot.ppm")).unwrap();
        let img = decode_image(&bytes).expect("ppm decodes");
        assert_eq!((img.width(), img.height()), (256, 256));
    }

    #[test]
    fn decode_image_decodes_xbm() {
        let bytes = std::fs::read(fixture("updir.xbm")).unwrap();
        let img = decode_image(&bytes).expect("xbm decodes");
        assert_eq!((img.width(), img.height()), (28, 16));
        let rgba = img.to_rgba8();
        // Row 1 of the fixture starts 0x80 0x1f …: MSB-first packing
        // puts the leftmost pixel of row 1 set (black) and the next
        // clear (white).
        assert_eq!(rgba.get_pixel(0, 1)[0], 0);
        assert_eq!(rgba.get_pixel(1, 1)[0], 255);
    }

    #[test]
    fn batch1_extensions_classify_as_image() {
        // The E16 drift guard requires every RECOGNIZED_EXTS entry to
        // classify; pin the Batch 1 set explicitly.
        for name in [
            "icon.icns",
            "doc.kra",
            "img.ppm",
            "img.pbm",
            "img.pgm",
            "icon.xbm",
            "art.svgz",
        ] {
            assert_eq!(media_kind(name, ""), Some("image"), "{name}");
        }
    }

    #[test]
    fn decode_image_ignores_non_batch1_bytes() {
        // Magic/structure pre-checks must not misfire on other inputs:
        // a truncated ICNS header, a zip that is not a KRA, an XBM with
        // declarations but no bits array, and a bare comment.
        assert_eq!(decode_image(b"icns"), None);
        assert_eq!(decode_image(b"PK\x03\x04not-a-zip"), None);
        assert_eq!(
            decode_image(b"#define x_width 4\n#define x_height 4\n"),
            None
        );
        assert_eq!(decode_image(b"/* just a comment */"), None);
    }
}
