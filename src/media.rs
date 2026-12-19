//! Media metadata extraction for the web viewer — pure Rust, no ffmpeg.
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

use std::path::Path;

/// One metadata item: display label + value, order preserved as returned.
#[derive(Clone, Debug)]
pub struct MetaEntry {
    pub label: String,
    pub value: String,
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
        "jpg" | "jpeg" => jpeg_meta(&data),
        "png" => png_meta(&data),
        "webp" => webp_meta(&data),
        "tif" | "tiff" => tiff_meta(&data),
        "heic" | "heif" | "avif" | "avifs" => heif_meta(&data),
        "mp3" => mp3_meta(&data),
        "flac" => flac_meta(&data),
        "ogg" | "oga" | "opus" => ogg_meta(&data),
        "wav" | "wave" => riff_meta(&data),
        "mp4" | "m4a" | "m4v" | "mov" | "mp4v" | "3gp" | "3g2" => mp4_meta(&data),
        "mkv" | "webm" | "mka" | "ogv" => ebml_meta(&data),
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
        "mp3" => id3v2_parse(&data).1,
        "flac" => flac_picture(&data),
        "mp4" | "m4a" | "m4v" | "mov" => mp4_cover(&data),
        _ => None,
    }
}

fn entry(label: &str, value: String) -> MetaEntry {
    MetaEntry {
        label: label.to_string(),
        value,
    }
}

// ----- small binary helpers -------------------------------------------------

fn be_u16(b: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([b[off], b[off + 1]])
}

fn be_u32(b: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn be_u64(b: &[u8], off: usize) -> u64 {
    u64::from_be_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

fn le_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn le_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn le_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

fn ascii(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).trim().to_string()
}

/// Format seconds as `H:MM:SS` (or `M:SS` under an hour).
fn fmt_duration(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return String::new();
    }
    let total = seconds.round() as i64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

// ----- EXIF (TIFF structure) ------------------------------------------------

fn exif_type_size(t: u16) -> usize {
    match t {
        1 | 6 => 1,       // BYTE / UNSIGNED64
        2 => 1,           // ASCII
        3 | 8 => 2,       // SHORT / SSHORT
        4 | 9 | 11 => 4,  // LONG / SLONG / FLOAT
        5 | 10 => 8,      // RATIONAL / SRATIONAL
        12 => 8,          // DOUBLE
        _ => 0,
    }
}

fn rational_to_f64(b: &[u8], off: usize) -> f64 {
    if b.len() < off + 8 {
        return f64::NAN;
    }
    let num = be_u32(b, off) as f64;
    let den = be_u32(b, off + 4) as f64;
    if den == 0.0 {
        f64::NAN
    } else {
        num / den
    }
}

/// Render one IFD entry value as a display string, or `None` when the tag is
/// not one we surface.
fn ifd_value(le: bool, tag: u16, dtype: u16, raw: &[u8]) -> Option<String> {
    if dtype == 2 {
        return Some(ascii(raw));
    }
    match tag {
        0x0112 => {
            // Orientation (SHORT)
            let o = if le { le_u16(raw, 0) } else { be_u16(raw, 0) };
            Some(match o {
                1 => "Normal".into(),
                2 => "Mirror horizontal".into(),
                3 => "Mirror vertical".into(),
                4 => "Mirror horizontal and vertical".into(),
                5 | 6 => "Rotate 90° CW".into(),
                7 | 8 => "Rotate 270° CW".into(),
                _ => return None,
            })
        }
        0x0132 | 0x9003 | 0x9004 => {
            // Date/time tags — EXIF writes "YYYY:MM:DD HH:MM:SS"
            Some(ascii(raw).replace(':', "").trim().to_string())
        }
        0x829A | 0x829D | 0x8822 | 0x8826 | 0x9205 | 0x920A | 0xA40C => {
            // FNumber / ExposureTime / Aperture / ExposureBias /
            // FocalLength / FocalLength35 / MaxAperture — RATIONAL
            let f = rational_to_f64(raw, 0);
            if !f.is_finite() || f == 0.0 {
                return None;
            }
            Some(match tag {
                0x829A => format!("f/{:.1}", f),
                0x829D if f < 1.0 => format!("1/{:.0} s", (1.0 / f).round()),
                0x829D => format!("{:.3} s", f),
                0x8822 => format!("{:.2} stops", f),
                0x8826 => format!("{:+.2} EV", f),
                0x9205 | 0x920A | 0xA40C => format!("{:.0} mm", f),
                _ => format!("{f:.2}"),
            })
        }
        0x8827 => {
            // ISO (SHORT)
            let v = if le { le_u16(raw, 0) } else { be_u16(raw, 0) };
            Some(v.to_string())
        }
        0x8769 | 0x8825 => None, // sub-IFD pointers
        _ if dtype == 3 || dtype == 4 => {
            // LONG/SLONG/FLOAT vs SHORT/SSHORT: read at the type's own
            // width — a SHORT entry only carries 2 bytes, and indexing it
            // as u32 ran off the end of the slice.
            let wide = dtype == 4;
            let needed = if wide { 4 } else { 2 };
            if raw.len() < needed {
                return None;
            }
            let v = if wide {
                if le { le_u32(raw, 0) } else { be_u32(raw, 0) }
            } else {
                (if le { le_u16(raw, 0) } else { be_u16(raw, 0) }) as u32
            };
            Some(v.to_string())
        }
        _ => None,
    }
}

/// Walk one IFD; returns labelled `(tag, value)` pairs for curated tags.
fn read_ifd(tiff: &[u8], ifd_off: usize, out: &mut Vec<(u16, String)>) {
    if ifd_off + 2 > tiff.len() {
        return;
    }
    let le = &tiff[0..2] == b"II";
    let count = if le { le_u16(tiff, ifd_off) } else { be_u16(tiff, ifd_off) } as usize;
    let mut pos = ifd_off + 2;
    for _ in 0..count.min(512) {
        if pos + 12 > tiff.len() {
            break;
        }
        let tag = if le { le_u16(tiff, pos) } else { be_u16(tiff, pos) };
        let dtype = if le { le_u16(tiff, pos + 2) } else { be_u16(tiff, pos + 2) };
        let n = if le { le_u32(tiff, pos + 4) } else { be_u32(tiff, pos + 4) } as usize;
        let tsize = exif_type_size(dtype);
        pos += 12;
        if tsize == 0 || n == 0 || n > 1024 {
            continue;
        }
        let total = tsize.saturating_mul(n);
        let ptr = if total <= 4 {
            pos - 4 // value stored inline in the entry
        } else {
            (if le { le_u32(tiff, pos - 4) } else { be_u32(tiff, pos - 4) }) as usize
        };
        if ptr + total > tiff.len() {
            continue;
        }
        if let Some(value) = ifd_value(le, tag, dtype, &tiff[ptr..ptr + total])
            && !value.trim().is_empty()
        {
            out.push((tag, value));
        }
    }
}

fn subifd_pointers(tiff: &[u8], ifd_off: usize) -> Vec<usize> {
    let mut out = Vec::new();
    if ifd_off + 2 > tiff.len() {
        return out;
    }
    let le = &tiff[0..2] == b"II";
    let count = if le { le_u16(tiff, ifd_off) } else { be_u16(tiff, ifd_off) } as usize;
    let mut pos = ifd_off + 2;
    for _ in 0..count.min(512) {
        if pos + 12 > tiff.len() {
            break;
        }
        let tag = if le { le_u16(tiff, pos) } else { be_u16(tiff, pos) };
        if tag == 0x8769 || tag == 0x8825 {
            let rel = if le { le_u32(tiff, pos + 8) } else { be_u32(tiff, pos + 8) } as usize;
            out.push(rel);
        }
        pos += 12;
    }
    out
}

fn exif_label(tag: u16) -> Option<&'static str> {
    Some(match tag {
        0x010E => "Description",
        0x010F => "Make",
        0x0110 => "Model",
        0x0112 => "Orientation",
        0x0131 => "Software",
        0x0132 => "Date/time",
        0x013B => "Artist",
        0x8298 => "Copyright",
        0x829A => "F-number",
        0x829D => "Exposure time",
        0x8822 => "Aperture value",
        0x8826 => "Exposure bias",
        0x8827 => "ISO",
        0x9003 => "Date/time original",
        0x9004 => "Date/time digitized",
        0x9205 | 0x920A => "Focal length",
        0xA40C => "Max aperture",
        _ => return None,
    })
}

/// Walk a TIFF block (bytes after an "Exif\0\0" header or a raw TIFF image).
fn tiff_walk(tiff: &[u8]) -> Vec<(u16, String)> {
    let mut out = Vec::new();
    if tiff.len() < 8 {
        return out;
    }
    let le = &tiff[0..2] == b"II";
    let magic = if le { le_u16(tiff, 2) } else { be_u16(tiff, 2) };
    if magic != 42 {
        return out;
    }
    let ifd_off = if le { le_u32(tiff, 4) } else { be_u32(tiff, 4) } as usize;
    read_ifd(tiff, ifd_off, &mut out);
    for ptr in subifd_pointers(tiff, ifd_off) {
        read_ifd(tiff, ptr, &mut out);
    }
    out
}

fn tiff_meta(data: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    for (tag, value) in tiff_walk(data) {
        if let Some(label) = exif_label(tag) {
            out.push(entry(label, value));
        }
    }
    out
}

fn jpeg_meta(data: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    if let Some(tiff) = find_exif_app1(data) {
        out.extend(tiff_meta(&tiff));
    }
    if let Some((w, h)) = dimensions(data) {
        out.push(entry("Dimensions", format!("{w} × {h}")));
    }
    out
}

fn find_exif_app1(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 4 || data[..2] != [0xFF, 0xD8] {
        return None;
    }
    let mut i = 2;
    while i + 4 <= data.len() {
        if data[i] != 0xFF {
            return None;
        }
        let marker = data[i + 1];
        let len = be_u16(data, i + 2) as usize;
        if len < 2 {
            return None;
        }
        if marker == 0xE1 && len >= 8 && data[i + 4..i + 10] == *b"Exif\0\0" {
            return Some(data[i + 10..i + 2 + len].to_vec());
        }
        i += 2 + len;
    }
    None
}

fn png_meta(data: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    let mut i = 8; // past signature
    while i + 12 <= data.len() {
        let len = be_u32(data, i) as usize;
        let ctype = &data[i + 4..i + 8];
        if i + 8 + 4 + len > data.len() {
            break;
        }
        let payload = &data[i + 8..i + 8 + len];
        match ctype {
            b"eXIf" => out.extend(tiff_meta(payload)),
            b"pHYs" if len >= 9 => {
                let px = be_u32(payload, 0);
                let py = be_u32(payload, 4);
                let unit = payload[8];
                if unit == 1 && px > 0 && py > 0 {
                    out.push(entry("Density", format!("{px} × {py} px/m")));
                }
            }
            _ => {}
        }
        i += 12 + len;
    }
    if let Some((w, h)) = dimensions(data) {
        out.push(entry("Dimensions", format!("{w} × {h}")));
    }
    out
}

fn webp_meta(data: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    if data.len() > 12 && &data[0..4] == b"RIFF" {
        let mut i = 12;
        while i + 8 <= data.len() {
            let id = &data[i..i + 4];
            let len = le_u32(data, i + 4) as usize;
            if i + 8 + len > data.len() {
                break;
            }
            if id == b"EXIF" {
                out.extend(tiff_meta(&data[i + 8..i + 8 + len]));
            }
            i += 8 + len + (len % 2);
        }
    }
    if let Some((w, h)) = dimensions(data) {
        out.push(entry("Dimensions", format!("{w} × {h}")));
    }
    out
}

fn heif_meta(data: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    // HEIF/AVIF store EXIF in a `meta`/Exif item; the TIFF block keeps its
    // "II*\0"/"MM\0*" magic intact, so a raw scan finds it.
    if let Some(pos) = find_tiff(data) {
        out.extend(tiff_meta(&data[pos..]));
    }
    if let Some((w, h)) = dimensions(data) {
        out.push(entry("Dimensions", format!("{w} × {h}")));
    }
    out
}

fn find_tiff(data: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i + 4 <= data.len() {
        let magic = &data[i..i + 4];
        if magic == b"II\x2a\x00" || magic == b"MM\x00\x2a" {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Header-only dimensions via the `image` crate (no full decode).
fn dimensions(data: &[u8]) -> Option<(u32, u32)> {
    image::ImageReader::new(std::io::Cursor::new(data.to_vec()))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

// ----- ID3v2 / MP3 ----------------------------------------------------------

const ID3_LABELS: &[(&str, &str)] = &[
    ("TIT2", "Title"),
    ("TPE1", "Artist"),
    ("TPE2", "Album artist"),
    ("TALB", "Album"),
    ("TRCK", "Track"),
    ("TCON", "Genre"),
    ("TDRC", "Date"),
    ("TYER", "Year"),
    ("TCOM", "Composer"),
    ("TCOP", "Copyright"),
    ("TPUB", "Publisher"),
    ("TENC", "Encoder"),
    ("TBPM", "BPM"),
    ("TLAN", "Language"),
    ("TLEN", "Length"),
];

/// Map ID3v2.2 three-byte frame ids to their v2.3+ equivalents.
fn v22_id(raw: &[u8]) -> String {
    let raw = String::from_utf8_lossy(raw);
    match raw.as_ref() {
        "TT2" => "TIT2",
        "TP1" => "TPE1",
        "TP2" => "TPE2",
        "TAL" => "TALB",
        "TRC" => "TRCK",
        "TCO" => "TCON",
        "TDR" => "TDRC",
        "TYE" => "TYER",
        "TCM" => "TCOM",
        "TPB" => "TPUB",
        "TEN" => "TENC",
        "TBP" => "TBPM",
        "TLA" => "TLAN",
        "TLE" => "TLEN",
        "WXX" => "WXXX",
        _ => raw.as_ref(),
    }
    .to_string()
}

fn decode_id3_text(raw: &[u8], enc: u8) -> String {
    match enc {
        0 => raw
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as char)
            .collect::<String>()
            .trim()
            .to_string(),
        1 | 2 => {
            let body = if enc == 1 && raw.len() >= 2 { &raw[2..] } else { raw };
            let mut chars = Vec::with_capacity(body.len() / 2);
            let mut i = 0;
            while i + 1 < body.len() {
                let w = if enc == 1 {
                    u16::from_le_bytes([body[i], body[i + 1]])
                } else {
                    be_u16(body, i)
                };
                if w == 0 {
                    break;
                }
                chars.push(char::from_u32(w as u32).unwrap_or('\u{fffd}'));
                i += 2;
            }
            chars.into_iter().collect::<String>().trim().to_string()
        }
        3 => ascii(raw),
        _ => String::new(),
    }
}

/// Index of the first byte after the null terminator of the string starting
/// at `start`, honouring the ID3 text encoding: 8-bit encodings terminate on
/// a single 0 byte, UTF-16 variants on a 0x0000 code unit (scanned in
/// 2-byte-aligned steps from `start`, so the BOM of enc==1 is skipped as an
/// ordinary non-zero pair). Returns `payload.len()` when unterminated.
fn id3_text_end(payload: &[u8], start: usize, enc: u8) -> usize {
    let mut i = start;
    if enc == 1 || enc == 2 {
        while i + 1 < payload.len() {
            if payload[i] == 0 && payload[i + 1] == 0 {
                return i + 2;
            }
            i += 2;
        }
    } else {
        while i < payload.len() {
            if payload[i] == 0 {
                return i + 1;
            }
            i += 1;
        }
    }
    payload.len()
}

/// Strip an ID3v2 unsynchronisation stream (`FF 00` → `FF`).
fn desync(b: Vec<u8>) -> Vec<u8> {
    let mut clean = Vec::with_capacity(b.len());
    let mut j = 0;
    while j < b.len() {
        if j + 1 < b.len() && b[j] == 0xFF && b[j + 1] == 0x00 {
            clean.push(0xFF);
            j += 2;
        } else {
            clean.push(b[j]);
            j += 1;
        }
    }
    clean
}

/// Parse ID3v2 text/comment/URL/picture frames. Returns `(entries, cover)`.
fn id3v2_parse(data: &[u8]) -> (Vec<MetaEntry>, Option<(String, Vec<u8>)>) {
    let mut out = Vec::new();
    let mut cover = None;
    if data.len() < 10 || &data[0..3] != b"ID3" {
        return (out, cover);
    }
    let version = data[3];
    let flags = data[5];
    let size = ((data[6] as usize & 0x7f) << 21)
        | ((data[7] as usize & 0x7f) << 14)
        | ((data[8] as usize & 0x7f) << 7)
        | (data[9] as usize & 0x7f);
    let mut pos = 10;
    let tag_end = 10 + size;
    let unsynchronised = version >= 3 && flags & 0x80 != 0;
    let extended = flags & 0x40 != 0;
    if extended {
        pos += if version >= 4 { 4 } else { 6 };
    }
    let mut txxx_count = 0;
    while pos + 6 <= data.len() && pos < tag_end {
        // Frame header
        let (id, header_len) = if version <= 2 {
            (v22_id(&data[pos..pos + 3]), 6usize)
        } else {
            (
                String::from_utf8_lossy(&data[pos..pos + 4]).trim_matches('\0').to_string(),
                10usize,
            )
        };
        let frame_size = if version <= 2 {
            if pos + 6 > data.len() {
                break;
            }
            ((data[pos + 3] as usize) << 16)
                | ((data[pos + 4] as usize) << 8)
                | data[pos + 5] as usize
        } else if version >= 4 {
            if pos + 10 > data.len() {
                break;
            }
            ((data[pos + 4] as usize & 0x7f) << 21)
                | ((data[pos + 5] as usize & 0x7f) << 14)
                | ((data[pos + 6] as usize & 0x7f) << 7)
                | (data[pos + 7] as usize & 0x7f)
        } else {
            if pos + 10 > data.len() {
                break;
            }
            be_u32(data, pos + 4) as usize
        };
        if id.is_empty() || frame_size == 0 || pos + header_len + frame_size > data.len() {
            break;
        }
        let mut payload = data[pos + header_len..pos + header_len + frame_size].to_vec();
        if unsynchronised {
            payload = desync(payload);
        }
        let id = id.clone();
        match id.as_str() {
            "COMM" if payload.len() > 4 => {
                let enc = payload[0];
                let lang = if version <= 2 || payload.len() < 4 {
                    String::new()
                } else {
                    ascii(&payload[1..4])
                };
                // v3/v4 layout: encoding, 3-byte language, null-terminated
                // description, null-terminated text — both strings in the
                // frame's encoding (an empty UTF-16 description is a BOM
                // plus 0x0000, so scan it encoding-aware).
                let desc_end = if version <= 2 {
                    id3_text_end(&payload, 1, enc)
                } else {
                    id3_text_end(&payload, 4, enc)
                };
                let text = decode_id3_text(&payload[desc_end.min(payload.len())..], enc);
                let value = if lang.is_empty() || lang == "eng" {
                    text
                } else {
                    format!("{text} ({lang})")
                };
                if !value.is_empty() {
                    out.push(entry("Comment", value));
                }
            }
            "USLT" if payload.len() > 8 && version >= 3 => {
                // Lyrics: encoding, 3-byte language, null-terminated
                // description, null-terminated lyrics text.
                let enc = payload[0];
                let lyrics_start = id3_text_end(&payload, 4, enc);
                let lyrics =
                    decode_id3_text(&payload[lyrics_start.min(payload.len())..], enc);
                if !lyrics.is_empty() {
                    out.push(entry("Lyrics", lyrics));
                }
            }
            "TXXX" if payload.len() > 4 => {
                let enc = payload[0];
                let value_start = id3_text_end(&payload, 1, enc);
                let desc = decode_id3_text(&payload[1..value_start.min(payload.len())], enc);
                let value = decode_id3_text(&payload[value_start.min(payload.len())..], enc);
                txxx_count += 1;
                let label = if desc.is_empty() {
                    format!("User comment {txxx_count}")
                } else {
                    desc
                };
                if !value.is_empty() {
                    out.push(entry(&label, value));
                }
            }
            "WXXX" if payload.len() > 4 => {
                let enc = payload[0];
                let url_start = id3_text_end(&payload, 1, enc);
                let desc = decode_id3_text(&payload[1..url_start.min(payload.len())], enc);
                let url = decode_id3_text(&payload[url_start.min(payload.len())..], 3);
                let label = if desc.is_empty() { "Link".to_string() } else { desc };
                if url.starts_with("http") {
                    out.push(entry(&label, url));
                }
            }
            "APIC" if cover.is_none() && payload.len() > 8 => {
                // encoding byte, null-terminated MIME, picture-type byte,
                // null-terminated description (in the encoding's charset),
                // then the image bytes. Real-world tags carry UTF-16
                // descriptions, so the description scan honours the encoding.
                let enc = payload[0];
                let mut k = 1;
                while k < payload.len() && payload[k] != 0 {
                    k += 1;
                }
                let mime = String::from_utf8_lossy(&payload[1..k]).to_string();
                let utf16 = enc == 1 || enc == 2;
                let mut img_start = payload.len() + 1;
                if utf16 {
                    // Scan the description in 2-byte units (its own
                    // alignment): a 00 00 unit terminates it.
                    let mut d = k + 2; // past the MIME terminator + picture type
                    while d + 1 < payload.len() {
                        if payload[d] == 0 && payload[d + 1] == 0 {
                            img_start = d + 2;
                            break;
                        }
                        d += 2;
                    }
                } else {
                    let mut d = k + 2;
                    while d < payload.len() {
                        if payload[d] == 0 {
                            img_start = d + 1;
                            break;
                        }
                        d += 1;
                    }
                }
                if img_start <= payload.len() {
                    let img = payload[img_start..].to_vec();
                    if !img.is_empty() {
                        cover = Some((
                            if mime.is_empty() { "image/jpeg".to_string() } else { mime },
                            img,
                        ));
                    }
                }
            }
            _ => {
                if id.starts_with('T') && payload.len() > 1 {
                    let enc = payload[0];
                    let text = decode_id3_text(&payload[1..], enc);
                    if !text.is_empty() {
                        let label = ID3_LABELS
                            .iter()
                            .find(|(fid, _)| *fid == id)
                            .map(|(_, l)| l.to_string())
                            .unwrap_or(id.clone());
                        out.push(entry(&label, text));
                    }
                } else if id.starts_with('W') && payload.len() > 1 {
                    let url = ascii(&payload);
                    if url.starts_with("http") {
                        out.push(entry("Link", url));
                    }
                }
            }
        }
        pos += header_len + frame_size;
    }
    (out, cover)
}

const ID3V1_GENRES: [&str; 126] = [
    "Blues", "Classic Rock", "Country", "Dance", "Disco", "Funk", "Grunge", "Hip-Hop", "Jazz",
    "Metal", "New Age", "Oldies", "Other", "Pop", "R&B", "Rap", "Reggae", "Rock", "Techno",
    "Industrial", "Alternative", "Ska", "Death Metal", "Pranks", "Soundtrack", "Euro-Techno",
    "Ambient", "Trip-Hop", "Vocal", "Jazz+Funk", "Fusion", "Trance", "Classical", "Instrumental",
    "Acid", "House", "Game", "Sound Clip", "Gospel", "Noise", "AlternRock", "Bass", "Soul",
    "Punk", "Space", "Meditative", "Instrumental Pop", "Instrumental Rock", "Ethnic", "Gothic",
    "Darkwave", "Techno-Industrial", "Electronic", "Pop-Folk", "Eurodance", "Dream",
    "Southern Rock", "Comedy", "Cult", "Gangsta", "Top 40", "Christian Rap", "Pop/Funk",
    "Jungle", "Native American", "Cabaret", "New Wave", "Psychadelic", "Rave", "Showtunes",
    "Trailer", "Lo-Fi", "Tribal", "Acid Punk", "Acid Jazz", "Polka", "Retro", "Musical",
    "Rock & Roll", "Hard Rock", "Folk", "Folk-Rock", "National Folk", "Swing", "Fast Fusion",
    "Bebop", "Latin", "Revival", "Celtic", "Bluegrass", "Avantgarde", "Gothic Rock",
    "Progressive Rock", "Psychedelic Rock", "Symphonic Rock", "Slow Rock", "Big Band", "Chorus",
    "Easy Listening", "Acoustic", "Humour", "Speech", "Chanson", "Opera", "Chamber Music",
    "Sonata", "Symphony", "Booty Bass", "Primus", "Porn Groove", "Satire", "Slow Jam", "Club",
    "Tango", "Samba", "Folklore", "Ballad", "Power Ballad", "Rhythmic Soul", "Freestyle",
    "Duet", "Punk Rock", "Drum Solo", "A cappella", "Euro-House", "Dance Hall",
];

fn id3v1_parse(data: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    if data.len() < 128 {
        return out;
    }
    let tail = &data[data.len() - 128..];
    if &tail[0..3] != b"TAG" {
        return out;
    }
    for (label, value) in [
        ("Title", ascii(&tail[3..33])),
        ("Artist", ascii(&tail[33..63])),
        ("Album", ascii(&tail[63..93])),
        ("Year", ascii(&tail[93..97])),
        ("Comment", ascii(&tail[97..126])),
    ] {
        if !value.is_empty() {
            out.push(entry(label, value));
        }
    }
    let genre = tail[127];
    if (genre as usize) < ID3V1_GENRES.len() {
        out.push(entry("Genre", ID3V1_GENRES[genre as usize].to_string()));
    }
    out
}

fn mp3_meta(data: &[u8]) -> Vec<MetaEntry> {
    let (mut out, _cover) = id3v2_parse(data);
    if out.is_empty() {
        out = id3v1_parse(data);
    }
    out
}

// ----- FLAC / Ogg / RIFF comment helpers ------------------------------------

/// Parse a VORBIS_COMMENT payload: vendor + user comments.
fn vorbis_comment(payload: &[u8]) -> (String, Vec<(String, String)>) {
    let mut out = Vec::new();
    let mut vendor = String::new();
    if payload.len() < 8 {
        return (vendor, out);
    }
    let vendor_len = le_u32(payload, 0) as usize;
    if 4 + vendor_len + 4 > payload.len() {
        return (vendor, out);
    }
    vendor = String::from_utf8_lossy(&payload[4..4 + vendor_len]).trim().to_string();
    let count = le_u32(payload, 4 + vendor_len) as usize;
    let mut pos = 8 + vendor_len;
    for _ in 0..count.min(1024) {
        if pos + 4 > payload.len() {
            break;
        }
        let len = le_u32(payload, pos) as usize;
        pos += 4;
        if pos + len > payload.len() {
            break;
        }
        let kv = String::from_utf8_lossy(&payload[pos..pos + len]);
        pos += len;
        if let Some((k, v)) = kv.split_once('=') {
            out.push((k.trim().to_uppercase(), v.trim().to_string()));
        }
    }
    (vendor, out)
}

const VORBIS_LABELS: &[(&str, &str)] = &[
    ("TITLE", "Title"),
    ("ARTIST", "Artist"),
    ("ALBUM", "Album"),
    ("DATE", "Date"),
    ("YEAR", "Year"),
    ("GENRE", "Genre"),
    ("TRACKNUMBER", "Track"),
    ("TRACKTOTAL", "Track total"),
    ("COMMENT", "Comment"),
    ("DESCRIPTION", "Description"),
    ("COPYRIGHT", "Copyright"),
    ("LICENSE", "License"),
    ("ORGANIZATION", "Organization"),
    ("ENCODER", "Encoder"),
    ("COMPOSER", "Composer"),
    ("ARRANGER", "Arranger"),
    ("PUBLISHER", "Publisher"),
];

fn label_for_comment(key: &str) -> String {
    if let Some((_, label)) = VORBIS_LABELS.iter().find(|(k, _)| *k == key) {
        (*label).to_string()
    } else {
        let mut chars = key.chars();
        match chars.next() {
            Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
            None => String::new(),
        }
    }
}

fn push_comments(out: &mut Vec<MetaEntry>, comments: Vec<(String, String)>) {
    for (k, v) in comments {
        let label = label_for_comment(&k);
        if !v.is_empty() {
            out.push(entry(&label, v));
        }
    }
}

fn flac_meta(data: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    if data.len() < 4 || &data[0..4] != b"fLaC" {
        return out;
    }
    let mut pos = 4;
    while pos + 4 <= data.len() {
        let header = be_u32(data, pos);
        let last = header >> 31 & 1;
        let btype = (header >> 24) & 0x7f;
        let len = (((header >> 16) & 0xff) as usize) << 16
            | (((header >> 8) & 0xff) as usize) << 8
            | (header & 0xff) as usize;
        pos += 4;
        if pos + len > data.len() {
            break;
        }
        let payload = &data[pos..pos + len];
        if btype == 0 && len >= 18 {
            // STREAMINFO: bytes 10-12 hold 20-bit sample rate | 3-bit
            // channels | 5-bit bits-per-sample (bps straddles byte 13);
            // bytes 13-17 hold the 36-bit total sample count. The stored
            // bps is one less than the real value per the FLAC spec.
            let sr = ((payload[10] as u32) << 12)
                | ((payload[11] as u32) << 4)
                | ((payload[12] as u32) >> 4);
            let ch = ((payload[12] >> 1) & 0x07) + 1;
            let bits = (((payload[12] & 0x01) << 4) | (payload[13] >> 4)) + 1;
            let total = ((payload[13] as u64 & 0x0f) << 32)
                | ((payload[14] as u64) << 24)
                | ((payload[15] as u64) << 16)
                | ((payload[16] as u64) << 8)
                | (payload[17] as u64);
            out.push(entry(
                "Format",
                format!("FLAC {sr} Hz · {ch} ch · {bits} bit"),
            ));
            if sr > 0 && total > 0 {
                out.push(entry("Duration", fmt_duration(total as f64 / sr as f64)));
            }
        } else if btype == 1 {
            let (vendor, comments) = vorbis_comment(payload);
            if !vendor.is_empty() {
                out.push(entry("Vendor", vendor));
            }
            push_comments(&mut out, comments);
        }
        pos += len;
        if last == 1 {
            break;
        }
    }
    out
}

fn flac_picture(data: &[u8]) -> Option<(String, Vec<u8>)> {
    if data.len() < 4 || &data[0..4] != b"fLaC" {
        return None;
    }
    let mut pos = 4;
    while pos + 4 <= data.len() {
        let header = be_u32(data, pos);
        let last = header >> 31 & 1;
        let btype = (header >> 24) & 0x7f;
        let len = (((header >> 16) & 0xff) as usize) << 16
            | (((header >> 8) & 0xff) as usize) << 8
            | (header & 0xff) as usize;
        pos += 4;
        if pos + len > data.len() {
            break;
        }
        let payload = &data[pos..pos + len];
        if btype == 6 && len > 8 {
            // PICTURE: type u32, mime len u32 + mime, desc len u32 + desc,
            // width/height/depth 3×u32, data len u32 + data.
            let mut p = 4; // picture type
            if p + 4 > len {
                break;
            }
            let mime_len = be_u32(payload, p) as usize;
            p += 4;
            if p + mime_len + 4 > len {
                break;
            }
            let mime = String::from_utf8_lossy(&payload[p..p + mime_len]).to_string();
            p += mime_len;
            let desc_len = be_u32(payload, p) as usize;
            p += 4 + desc_len + 12; // width/height/depth
            if p + 4 > len {
                break;
            }
            let img_len = be_u32(payload, p) as usize;
            p += 4;
            if img_len > 0 && p + img_len <= len {
                return Some((
                    if mime.is_empty() { "image/jpeg".into() } else { mime },
                    payload[p..p + img_len].to_vec(),
                ));
            }
        }
        pos += len;
        if last == 1 {
            break;
        }
    }
    None
}

fn ogg_meta(data: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    let mut samples: Option<(u32, u8)> = None;
    let mut duration_granule: u64 = 0;
    let mut pos = 0;
    let mut serial = 0u32;
    while pos + 27 <= data.len() {
        if &data[pos..pos + 4] != b"OggS" {
            break;
        }
        let header_type = data[pos + 5];
        let granule = le_u64(data, pos + 6);
        if serial == 0 {
            serial = le_u32(data, pos + 14);
        }
        let nseg = data[pos + 26] as usize;
        if pos + 27 + nseg > data.len() {
            break;
        }
        let mut body_len = 0;
        for i in 0..nseg {
            body_len += data[pos + 27 + i] as usize;
        }
        if pos + 27 + nseg + body_len > data.len() {
            break;
        }
        let body_start = pos + 27 + nseg;
        let body_end = body_start + body_len;
        if le_u32(data, pos + 14) == serial {
            // Assemble stream-0 packets (packet ends at a segment < 255).
            let mut packets: Vec<Vec<u8>> = Vec::new();
            let mut cur: Vec<u8> = Vec::new();
            let mut seg_off = 0;
            for i in 0..nseg {
                let s = data[pos + 27 + i] as usize;
                cur.extend_from_slice(&data[body_start + seg_off..body_start + seg_off + s]);
                seg_off += s;
                if s < 255 {
                    packets.push(std::mem::take(&mut cur));
                }
            }
            if !cur.is_empty() {
                packets.push(cur);
            }
            for packet in &packets {
                if packet.starts_with(b"\x01vorbis") && packet.len() >= 30 {
                    let ch = packet[22];
                    let sr = le_u32(packet, 12);
                    samples = Some((sr, ch));
                } else if packet.starts_with(b"\x03vorbis") && packet.len() > 7 {
                    let (vendor, comments) = vorbis_comment(&packet[7..]);
                    if !vendor.is_empty() {
                        out.push(entry("Vendor", vendor));
                    }
                    push_comments(&mut out, comments);
                } else if packet.starts_with(b"OpusHead") && packet.len() >= 11 {
                    let ch = packet[9];
                    let sr = le_u16(packet, 10);
                    samples = Some((sr as u32, ch));
                } else if packet.starts_with(b"OpusTags") && packet.len() > 8 {
                    let (vendor, comments) = vorbis_comment(&packet[8..]);
                    if !vendor.is_empty() {
                        out.push(entry("Vendor", vendor));
                    }
                    push_comments(&mut out, comments);
                }
            }
        }
        if granule > duration_granule {
            duration_granule = granule;
        }
        pos = body_end;
        if header_type & 0x04 != 0 {
            break; // last page
        }
    }
    if let Some((sr, ch)) = samples {
        let mut fmt = format!("Ogg · {sr} Hz · {ch} ch");
        if duration_granule > 0 && sr > 0 {
            fmt.push_str(&format!(" · {}", fmt_duration(duration_granule as f64 / sr as f64)));
        }
        out.insert(0, entry("Format", fmt));
    }
    out
}

const RIFF_INFO_LABELS: &[(&str, &str)] = &[
    ("INAM", "Title"),
    ("IART", "Artist"),
    ("ICMT", "Comment"),
    ("ICOP", "Copyright"),
    ("ICRD", "Date"),
    ("ISFT", "Encoder"),
    ("IPRD", "Album"),
    ("IGNR", "Genre"),
    ("ITRK", "Track"),
    ("ISRC", "ISRC"),
];

fn riff_meta(data: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    if data.len() < 12 || &data[0..4] != b"RIFF" {
        return out;
    }
    let mut pos = 12;
    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let len = le_u32(data, pos + 4) as usize;
        pos += 8;
        if pos + len > data.len() {
            break;
        }
        let payload = &data[pos..pos + len];
        match id {
            b"fmt " if len >= 16 => {
                let fmt_tag = le_u16(payload, 0);
                let ch = le_u16(payload, 2);
                let sr = le_u32(payload, 4);
                let bits = le_u16(payload, 14);
                let codec = match fmt_tag {
                    1 => "PCM".to_string(),
                    3 => "IEEE float".to_string(),
                    6 => "A-law".to_string(),
                    7 => "µ-law".to_string(),
                    0xFFFE => "Extensible".to_string(),
                    other => format!("0x{other:04x}"),
                };
                out.push(entry(
                    "Format",
                    format!("{codec} · {sr} Hz · {ch} ch · {bits} bit"),
                ));
            }
            b"LIST" if len >= 4 => {
                let list_type = &payload[..4];
                if list_type == b"INFO" || list_type == b"DMOD" {
                    let mut q = 4;
                    while q + 8 <= len {
                        let sub_id = ascii(&payload[q..q + 4]);
                        let sub_len = le_u32(payload, q + 4) as usize;
                        q += 8;
                        if q + sub_len > len {
                            break;
                        }
                        let value = ascii(&payload[q..q + sub_len]);
                        q += sub_len + (sub_len % 2);
                        if let Some((_, label)) =
                            RIFF_INFO_LABELS.iter().find(|(k, _)| *k == sub_id)
                            && !value.is_empty()
                        {
                            out.push(entry(label, value));
                        }
                    }
                }
            }
            b"bext" if len >= 522 => {
                let desc = ascii(&payload[0..256]);
                let date = ascii(&payload[512..522]);
                if !desc.is_empty() {
                    out.push(entry("Description", desc));
                }
                if date.len() == 10 {
                    out.push(entry("Recorded", date));
                }
            }
            _ => {}
        }
        pos += len + (len % 2);
    }
    out
}

// ----- ISO BMFF (MP4 / M4A / MOV) -------------------------------------------

fn itunes_label(key: &[u8]) -> Option<&'static str> {
    Some(match key {
        b"\xa9nam" => "Title",
        b"\xa9ART" => "Artist",
        b"\xa9alb" => "Album",
        b"\xa9day" => "Date",
        b"\xa9too" => "Encoder",
        b"\xa9cmt" => "Comment",
        b"\xa9gen" => "Genre",
        b"\xa9wrt" => "Composer",
        b"aART" => "Album artist",
        b"cpil" => "Compilation",
        b"tmpo" => "BPM",
        b"disk" => "Disc",
        _ => return None,
    })
}

fn mp4_meta(data: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    let mut pos = 0;
    let mut ftyp_brand = String::new();
    let mut moov: Option<Vec<u8>> = None;
    while pos + 8 <= data.len() {
        let size = be_u32(data, pos);
        let box_type = &data[pos + 4..pos + 8];
        let header = if size == 1 && pos + 16 <= data.len() {
            16
        } else if size < 8 {
            break;
        } else {
            8
        };
        let payload_start = pos + header;
        let payload_len = if header == 16 {
            (be_u64(data, pos + 8) as usize).saturating_sub(16)
        } else {
            size as usize - 8
        };
        if payload_start + payload_len > data.len() {
            break;
        }
        match box_type {
            b"ftyp" if payload_len >= 4 => {
                ftyp_brand =
                    String::from_utf8_lossy(&data[payload_start..payload_start + 4])
                        .trim()
                        .to_string();
            }
            b"moov" => {
                moov = Some(data[payload_start..payload_start + payload_len].to_vec());
            }
            _ => {}
        }
        pos = payload_start + payload_len;
    }
    if !ftyp_brand.is_empty() {
        out.push(entry("Container", format!("ISO BMFF ({} brand)", ftyp_brand)));
    }
    let moov = match moov {
        Some(m) => m,
        None => return out,
    };
    let mut pos = 0;
    while pos + 8 <= moov.len() {
        let size = be_u32(&moov, pos);
        let box_type = &moov[pos + 4..pos + 8];
        if size < 8 {
            break;
        }
        let start = pos + 8;
        let end = (start + (size as usize - 8)).min(moov.len());
        match box_type {
            b"mvhd" => {
                if let Some((ts, dur)) = mvhd_timescale_duration(&moov[start..end]) {
                    out.push(entry("Duration", fmt_duration(dur as f64 / ts as f64)));
                }
            }
            b"trak" => out.extend(trak_info(&moov[start.min(moov.len())..end])),
            b"udta" => out.extend(meta_ilst(&moov[start..end])),
            _ => {}
        }
        pos = end;
    }
    out
}

fn mvhd_timescale_duration(box_body: &[u8]) -> Option<(u32, u64)> {
    if box_body.len() < 20 {
        return None;
    }
    let ver = box_body[0];
    if ver == 1 && box_body.len() >= 32 {
        Some((be_u32(box_body, 20), be_u64(box_body, 24)))
    } else if box_body.len() >= 20 {
        Some((be_u32(box_body, 12), be_u32(box_body, 16) as u64))
    } else {
        None
    }
}

fn trak_info(trak: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    let mut handler = String::new();
    let mut codec = String::new();
    let mut dims = String::new();
    let mut tkhd_w = 0u16;
    let mut tkhd_h = 0u16;
    let mut audio = String::new();
    let mut pos = 0;
    while pos + 8 <= trak.len() {
        let size = be_u32(trak, pos);
        let box_type = &trak[pos + 4..pos + 8];
        if size < 8 {
            break;
        }
        let start = pos + 8;
        let end = (start + (size as usize - 8)).min(trak.len());
        match box_type {
            b"hdlr" if end - start >= 12 => {
                // hdlr body: version/flags(4) + pre_defined(4) + handler_type(4)
                handler = String::from_utf8_lossy(&trak[start + 8..start + 12])
                    .trim()
                    .to_string();
            }
            b"tkhd" if end - start >= 82 && trak[start] == 0 => {
                // ver-0 tkhd: width/height u16 at body+76/+80 (integer part of
                // a 16.16 fixed-point value); a fallback source for dims when
                // the sample-entry header is missing them.
                let w = be_u16(trak, start + 76);
                let h = be_u16(trak, start + 80);
                if w > 0 && h > 0 {
                    tkhd_w = w;
                    tkhd_h = h;
                }
            }
            b"stsd" if end - start >= 8 => {
                let mut q = start + 8; // past version/flags + entry count
                while q + 8 <= end {
                    let esize = be_u32(trak, q);
                    let eformat = &trak[q + 4..q + 8];
                    if esize < 8 {
                        break;
                    }
                    let estart = q + 8;
                    let eend = (estart + (esize as usize - 8)).min(end);
                    if codec.is_empty() {
                        codec = String::from_utf8_lossy(eformat).trim().to_string();
                        match handler.as_str() {
                            "vide" if eend - estart >= 28 => {
                                let w = be_u16(trak, estart + 24);
                                let h = be_u16(trak, estart + 26);
                                if w > 0 && h > 0 {
                                    dims = format!("{w}×{h}");
                                }
                            }
                            "soun" if eend - estart >= 28 => {
                                let ch = be_u16(trak, estart + 16);
                                let sr = be_u32(trak, estart + 24) >> 16;
                                if ch > 0 && sr > 0 {
                                    audio = format!("{ch} ch · {sr} Hz");
                                }
                            }
                            _ => {}
                        }
                    }
                    q = eend;
                }
            }
            _ => {}
        }
        pos = end;
    }
    let kind = match handler.as_str() {
        "vide" => "Video",
        "soun" => "Audio",
        other if !other.is_empty() => other,
        _ => return out,
    };
    if dims.is_empty() && tkhd_w > 0 && tkhd_h > 0 {
        dims = format!("{tkhd_w}×{tkhd_h}");
    }
    let mut desc = codec;
    if !dims.is_empty() {
        if desc.is_empty() {
            desc = dims;
        } else {
            desc.push_str(&format!(" ({dims})"));
        }
    }
    if !audio.is_empty() {
        desc.push_str(&format!(" — {audio}"));
    }
    if !desc.is_empty() {
        out.push(entry(kind, desc));
    }
    out
}

fn meta_ilst(meta: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos + 8 <= meta.len() {
        let size = be_u32(meta, pos);
        let box_type = &meta[pos + 4..pos + 8];
        if size < 8 {
            break;
        }
        let start = pos + 8;
        let end = (start + (size as usize - 8)).min(meta.len());
        if box_type == b"meta" || box_type == b"ilst" {
            let inner_start = if box_type == b"meta" {
                // Skip version/flags (4), then the hdlr box if present.
                let mut q = start + 4;
                while q + 8 <= end {
                    let s = be_u32(meta, q);
                    let t = &meta[q + 4..q + 8];
                    if t == b"hdlr" {
                        q += s.max(8) as usize;
                        break;
                    }
                    if s < 8 {
                        q = end;
                        break;
                    }
                    q += s as usize;
                }
                q.min(end)
            } else {
                start
            };
            inner_items(&meta[inner_start.min(end)..end], &mut out);
        }
        pos = end;
    }
    out
}

fn inner_items(items: &[u8], out: &mut Vec<MetaEntry>) {
    let mut pos = 0;
    while pos + 8 <= items.len() {
        let size = be_u32(items, pos);
        let box_type = &items[pos + 4..pos + 8];
        if size < 8 {
            break;
        }
        let start = pos + 8;
        let end = (start + (size as usize - 8)).min(items.len());
        if box_type != b"data"
            && let Some(label) = itunes_label(box_type)
        {
            // Each item holds one or more `data` boxes.
            let mut q = start;
            while q + 8 <= end {
                let ds = be_u32(items, q);
                let dt = &items[q + 4..q + 8];
                if ds < 8 {
                    break;
                }
                let dstart = q + 8;
                let dend = (dstart + (ds as usize - 8)).min(end);
                if dt == b"data" && dend - dstart >= 4 {
                    let value = match items[dstart] {
                        0 => String::from_utf8_lossy(&items[dstart + 4..dend])
                            .trim()
                            .to_string(),
                        _ => ascii(&items[dstart + 4..dend]),
                    };
                    if !value.is_empty() {
                        out.push(entry(label, value));
                    }
                }
                q = dend;
            }
        }
        pos = end;
    }
}

fn mp4_cover(data: &[u8]) -> Option<(String, Vec<u8>)> {
    // Find a `covr` item anywhere and pull its first `data` payload.
    let idx = data.windows(4).position(|w| w == b"covr")?;
    let start = idx + 4 + 4; // past the box type
    if start + 4 > data.len() {
        return None;
    }
    let item_size = be_u32(data, idx) as usize;
    let item_end = (idx + item_size).min(data.len());
    let mut q = start;
    while q + 8 <= item_end {
        let ds = be_u32(data, q) as usize;
        let dt = &data[q + 4..q + 8];
        if ds < 8 {
            break;
        }
        let dstart = q + 8;
        let dend = (dstart + ds - 8).min(item_end);
        if dt == b"data" && dend - dstart >= 5 {
            let mime = match data[dstart] {
                0 => "image/png",
                _ => "image/jpeg",
            };
            let bytes = data[dstart + 4..dend].to_vec();
            if !bytes.is_empty() {
                return Some((mime.to_string(), bytes));
            }
        }
        q = dend;
    }
    None
}

// ----- Matroska / WebM (EBML) ------------------------------------------------

/// Read an EBML variable-size integer starting at `pos`, returning the raw
/// big-endian value including any marker bits (element-ID semantics; see
/// RFC 8794). The number of leading zeros in the first octet plus one is the
/// total encoded length.
fn read_vint(b: &[u8], pos: usize) -> Option<(u64, usize)> {
    if pos >= b.len() {
        return None;
    }
    let first = b[pos];
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || pos + len > b.len() {
        return None;
    }
    let mut value: u64 = first as u64;
    for i in 1..len {
        value = (value << 8) | b[pos + i] as u64;
    }
    Some((value, pos + len))
}

/// Like [`read_vint`] but for element sizes: the marker bits are stripped and
/// the "unknown size" encoding (all value bits set) is flagged as `u64::MAX`.
/// A size VINT of length L carries 7·L value bits: the first octet is a prefix
/// of (L−1) zero bits followed by a 1, contributing only its low 8−L bits.
fn read_vint_size(b: &[u8], pos: usize) -> Option<(u64, usize)> {
    let (value, next) = read_vint(b, pos)?;
    let first = b[pos];
    let len = first.leading_zeros() as usize + 1;
    let value_bits = 7 * len as u32;
    let max = (1u64 << value_bits) - 1;
    let value = value & max;
    if value == max {
        Some((u64::MAX, next))
    } else {
        Some((value, next))
    }
}

fn ebml_float(b: &[u8]) -> f64 {
    match b.len() {
        4 => f32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f64,
        8 => f64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
        _ => f64::NAN,
    }
}

/// Iterate the children of one EBML element body.
fn ebml_children(b: &[u8], mut f: impl FnMut(u64, &[u8])) {
    let mut pos = 0;
    while pos < b.len() {
        let (id, next) = match read_vint(b, pos) {
            Some(v) => v,
            None => break,
        };
        let (size, next) = match read_vint_size(b, next) {
            Some(v) => v,
            None => break,
        };
        let end = if size == u64::MAX {
            b.len()
        } else {
            (next + size as usize).min(b.len())
        };
        f(id, &b[next..end]);
        pos = end;
    }
}

/// Matroska element IDs, verified against the matroska.org element registry.
mod mkv {
    pub(super) const SEGMENT: u64 = 0x18538067;
    pub(super) const INFO: u64 = 0x1549A966;
    pub(super) const TIMESTAMP_SCALE: u64 = 0x2AD7B1; // ns per tick, default 1e6
    pub(super) const DURATION: u64 = 0x4489; // float, in TimestampScale ticks
    pub(super) const TITLE: u64 = 0x7BA9;
    pub(super) const MUXING_APP: u64 = 0x4D80;
    pub(super) const WRITING_APP: u64 = 0x5741;
    pub(super) const TRACKS: u64 = 0x1654AE6B;
    pub(super) const TRACKENTRY: u64 = 0xAE;
    pub(super) const TRACK_TYPE: u64 = 0x83; // 1 video, 2 audio, 3 complex, 17 subtitle…
    pub(super) const CODEC_ID: u64 = 0x86;
    pub(super) const CODEC_NAME: u64 = 0x258688;
    pub(super) const DEFAULT_DURATION: u64 = 0x23E383; // ns per frame
    pub(super) const VIDEO: u64 = 0xE0;
    pub(super) const PIXEL_WIDTH: u64 = 0xB0;
    pub(super) const PIXEL_HEIGHT: u64 = 0xBA;
    pub(super) const TAGS: u64 = 0x1254C367; // mkvmerge writes this; some tools 0x1254C66B
    pub(super) const TAGS_ALT: u64 = 0x1254C66B;
    pub(super) const TAG: u64 = 0x7373;
    pub(super) const SIMPLETAG: u64 = 0x67C8;
    pub(super) const TAG_NAME: u64 = 0x45A3;
    pub(super) const TAG_STRING: u64 = 0x4487;
}

fn ebml_uint(body: &[u8]) -> u64 {
    body.iter().fold(0u64, |a, &b| (a << 8) | b as u64)
}

/// Describe one `TrackEntry` body; empty string when the track carries nothing
/// worth showing.
fn track_entry(body: &[u8]) -> String {
    let mut track_type = 0u8;
    let mut codec_id = String::new();
    let mut codec_name = String::new();
    let mut frame_ns = 0u64;
    let mut w = 0u64;
    let mut h = 0u64;
    ebml_children(body, |eid, ebody| match eid {
        mkv::TRACK_TYPE => track_type = ebody.first().copied().unwrap_or(0),
        mkv::CODEC_ID => codec_id = ascii(ebody),
        mkv::CODEC_NAME => codec_name = ebml_string(ebody),
        mkv::DEFAULT_DURATION => frame_ns = ebml_uint(ebody),
        mkv::VIDEO => {
            ebml_children(ebody, |vid, vbody| match vid {
                mkv::PIXEL_WIDTH => w = ebml_uint(vbody),
                mkv::PIXEL_HEIGHT => h = ebml_uint(vbody),
                _ => {}
            });
        }
        _ => {}
    });
    let kind = match track_type {
        1 => "Video",
        2 => "Audio",
        3 => "Complex",
        16 => "Logo",
        17 => "Subtitle",
        18 => "Buttons",
        32 => "Control",
        33 => "Metadata",
        _ => return String::new(),
    };
    let codec = if !codec_name.is_empty() && !codec_id.is_empty() && codec_name != codec_id {
        format!("{codec_name} ({codec_id})")
    } else if !codec_name.is_empty() {
        codec_name
    } else {
        codec_id
    };
    if codec.is_empty() {
        return format!("{kind} track");
    }
    let mut extra: Vec<String> = Vec::new();
    if track_type == 1 && w > 0 && h > 0 {
        extra.push(format!("{w}×{h}"));
    }
    if track_type == 1 && frame_ns > 0 {
        extra.push(format!("{:.2} fps", 1e9 / frame_ns as f64));
    }
    if extra.is_empty() {
        format!("{kind}: {codec}")
    } else {
        format!("{kind}: {} ({})", codec, extra.join(", "))
    }
}

/// Collect `<SimpleTag>` name/value pairs from a `Tags` element body.
fn collect_tags(body: &[u8], tags: &mut Vec<(String, String)>) {
    ebml_children(body, |tid, tbody| {
        if tid != mkv::TAG {
            return;
        }
        ebml_children(tbody, |sid, sbody| {
            if sid != mkv::SIMPLETAG {
                return;
            }
            let mut name = String::new();
            let mut value = String::new();
            ebml_children(sbody, |nid, nbody| match nid {
                mkv::TAG_NAME => name = ebml_string(nbody),
                mkv::TAG_STRING => value = ebml_string(nbody),
                _ => {}
            });
            if !name.is_empty() && !value.is_empty() {
                tags.push((name, value));
            }
        });
    });
}

/// Decode an EBML text element, trimming surrounding whitespace and the NUL
/// padding some muxers (mkvmerge) append to tag strings.
fn ebml_string(body: &[u8]) -> String {
    String::from_utf8_lossy(body)
        .trim_matches(|c: char| c == '\0' || c.is_whitespace())
        .to_string()
}

fn ebml_meta(data: &[u8]) -> Vec<MetaEntry> {
    let mut duration_ticks = f64::NAN;
    let mut ts_scale: Option<u64> = None;
    let mut info_title = String::new();
    let mut mux = String::new();
    let mut writer = String::new();
    let mut tracks: Vec<String> = Vec::new();
    let mut tags: Vec<(String, String)> = Vec::new();

    let mut scan_info = |body: &[u8]| {
        ebml_children(body, |iid, ibody| match iid {
            mkv::TIMESTAMP_SCALE => ts_scale = Some(ebml_uint(ibody)),
            mkv::DURATION => duration_ticks = ebml_float(ibody),
            mkv::TITLE => info_title = ebml_string(ibody),
            mkv::MUXING_APP => mux = ebml_string(ibody),
            mkv::WRITING_APP => writer = ebml_string(ibody),
            _ => {}
        });
    };

    let mut scan_segment = |body: &[u8]| {
        ebml_children(body, |id, elem| match id {
            mkv::INFO => scan_info(elem),
            mkv::TRACKS => {
                ebml_children(elem, |tid, tbody| {
                    if tid == mkv::TRACKENTRY {
                        let t = track_entry(tbody);
                        if !t.is_empty() {
                            tracks.push(t);
                        }
                    }
                });
            }
            mkv::TAGS | mkv::TAGS_ALT => collect_tags(elem, &mut tags),
            _ => {}
        });
    };

    // Real Matroska files start with the EBML header then the Segment; handle
    // both a Segment-rooted document and (defensively) a bare Info/Tracks root.
    ebml_children(data, |id, body| {
        match id {
            mkv::SEGMENT => scan_segment(body),
            mkv::INFO | mkv::TRACKS | mkv::TAGS | mkv::TAGS_ALT => scan_segment(body),
            _ => {}
        }
    });

    let mut out = Vec::new();
    // Duration is expressed in TimestampScale ticks (nanoseconds per tick,
    // default 1_000_000); convert to seconds.
    let scale = ts_scale.unwrap_or(1_000_000) as f64;
    let seconds = duration_ticks * scale / 1e9;
    if seconds.is_finite() && seconds > 0.0 {
        out.push(entry("Duration", fmt_duration(seconds)));
    }
    // Prefer a Tags/Title over the Info title when both exist.
    let has_title_tag = tags
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("TITLE"));
    if !info_title.is_empty() && !has_title_tag {
        out.push(entry("Title", info_title));
    }
    out.extend(tracks.into_iter().map(|t| entry("Track", t)));
    for (name, value) in tags {
        out.push(entry(&label_for_comment(&name.to_uppercase()), value));
    }
    if !mux.is_empty() {
        out.push(entry("Muxer", mux));
    }
    if !writer.is_empty() {
        out.push(entry("Writer", writer));
    }
    out
}

// ----- unit tests -------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn map_of(entries: Vec<MetaEntry>) -> HashMap<String, String> {
        entries.into_iter().map(|e| (e.label, e.value)).collect()
    }

    #[test]
    fn id3v2_text_frames() {
        // Hand-built ID3v2.3: TIT2 + TPE1 + TCON + COMM.
        let mut frames = Vec::new();
        for (id, text) in [
            ("TIT2", "Test Title"),
            ("TPE1", "Test Artist"),
            ("TCON", "Electronic"),
        ] {
            frames.extend_from_slice(id.as_bytes());
            frames.extend_from_slice(&(text.len() as u32 + 2).to_be_bytes());
            frames.extend_from_slice(&[0, 0]); // flags
            frames.push(0); // latin1
            frames.extend_from_slice(text.as_bytes());
            frames.push(0);
        }
        // COMM frame: encoding + 3-byte language + null + text + null
        let mut comm = Vec::new();
        comm.push(0); // encoding: latin1
        comm.extend_from_slice(b"eng");
        comm.push(0);
        comm.extend_from_slice(b"A comment\0");
        frames.extend_from_slice(b"COMM");
        frames.extend_from_slice(&(comm.len() as u32).to_be_bytes());
        frames.extend_from_slice(&[0, 0]); // flags
        frames.extend_from_slice(&comm);

        let s = frames.len() as u32;
        let mut v = Vec::new();
        v.extend_from_slice(b"ID3");
        v.extend_from_slice(&[3, 0, 0]);
        v.extend_from_slice(&[
            (s >> 21) as u8 & 0x7f,
            (s >> 14) as u8 & 0x7f,
            (s >> 7) as u8 & 0x7f,
            s as u8 & 0x7f,
        ]);
        v.extend_from_slice(&frames);

        let (entries, _cover) = id3v2_parse(&v);
        let map = map_of(entries);
        assert_eq!(map["Title"], "Test Title");
        assert_eq!(map["Artist"], "Test Artist");
        assert_eq!(map["Genre"], "Electronic");
        assert_eq!(map["Comment"], "A comment");
    }

    #[test]
    fn id3v1_fallback() {
        let mut v = vec![0u8; 200];
        let end = v.len();
        let tail = &mut v[end - 128..];
        tail[0..3].copy_from_slice(b"TAG");
        tail[3..13].copy_from_slice(b"Song Title");
        tail[33..44].copy_from_slice(b"Some Artist");
        tail[63..73].copy_from_slice(b"Some Album");
        tail[93..97].copy_from_slice(b"2024");
        tail[127] = 8; // Jazz
        let map = map_of(id3v1_parse(&v));
        assert_eq!(map["Title"], "Song Title");
        assert_eq!(map["Artist"], "Some Artist");
        assert_eq!(map["Album"], "Some Album");
        assert_eq!(map["Year"], "2024");
        assert_eq!(map["Genre"], "Jazz");
    }

    #[test]
    fn id3v2_utf16_frames() {
        // Real-world shape (Windows/ffmpeg tags): UTF-16 text with a BOM,
        // and a COMM whose description is an *empty* UTF-16 string (BOM +
        // 0x0000) — a naive single-zero scan lands inside the BOM and
        // misaligns the text. Plus a USLT lyrics frame.
        let mut frames = Vec::new();
        // TIT2: enc 1, BOM, "Hollywood, TX"
        let mut tit = vec![1u8, 0xFF, 0xFE];
        for ch in "Hollywood, TX".encode_utf16() {
            tit.extend_from_slice(&ch.to_le_bytes());
        }
        tit.push(0);
        tit.push(0);
        frames.extend_from_slice(b"TIT2");
        frames.extend_from_slice(&(tit.len() as u32).to_be_bytes());
        frames.extend_from_slice(&[0, 0]);
        frames.extend_from_slice(&tit);
        // COMM: enc 1, "eng", empty UTF-16 description, UTF-16 text (with
        // its own BOM, as taggers emit)
        let mut comm = vec![1u8];
        comm.extend_from_slice(b"eng");
        comm.extend_from_slice(&[0xFF, 0xFE, 0x00, 0x00]); // BOM + empty desc
        comm.extend_from_slice(&[0xFF, 0xFE]); // text BOM
        for ch in "A UTF-16 comment".encode_utf16() {
            comm.extend_from_slice(&ch.to_le_bytes());
        }
        comm.push(0);
        comm.push(0);
        frames.extend_from_slice(b"COMM");
        frames.extend_from_slice(&(comm.len() as u32).to_be_bytes());
        frames.extend_from_slice(&[0, 0]);
        frames.extend_from_slice(&comm);
        // USLT: enc 1, "eng", UTF-16 description "None", UTF-16 lyrics
        let mut uslt = vec![1u8];
        uslt.extend_from_slice(b"eng");
        for ch in "None".encode_utf16() {
            uslt.extend_from_slice(&ch.to_le_bytes());
        }
        uslt.push(0);
        uslt.push(0);
        uslt.extend_from_slice(&[0xFF, 0xFE]);
        for ch in "la la la".encode_utf16() {
            uslt.extend_from_slice(&ch.to_le_bytes());
        }
        uslt.push(0);
        uslt.push(0);
        frames.extend_from_slice(b"USLT");
        frames.extend_from_slice(&(uslt.len() as u32).to_be_bytes());
        frames.extend_from_slice(&[0, 0]);
        frames.extend_from_slice(&uslt);

        let s = frames.len() as u32;
        let mut v = Vec::new();
        v.extend_from_slice(b"ID3");
        v.extend_from_slice(&[3, 0, 0]);
        v.extend_from_slice(&[
            (s >> 21) as u8 & 0x7f,
            (s >> 14) as u8 & 0x7f,
            (s >> 7) as u8 & 0x7f,
            s as u8 & 0x7f,
        ]);
        v.extend_from_slice(&frames);

        let (entries, _cover) = id3v2_parse(&v);
        let map = map_of(entries);
        assert_eq!(map["Title"], "Hollywood, TX");
        assert_eq!(map["Comment"], "A UTF-16 comment");
        assert_eq!(map["Lyrics"], "la la la");
    }

    #[test]
    fn tiff_short_entries_do_not_panic() {
        // Regression: a SHORT (dtype 3) IFD entry for an uncurated tag used
        // to be read as u32, running off the 2-byte value and panicking the
        // whole request (real-world: EXIF PixelXDimension on some JPEGs).
        // Little-endian TIFF: II, 42, IFD at offset 8, two entries:
        //   0xA002 PixelXDimension, SHORT, count 1, inline value 1920
        //   0x9003 DateTime, ASCII "2026:01:02 03:04:05" (out-of-line)
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD offset
        tiff.extend_from_slice(&2u16.to_le_bytes()); // entry count
        // entry 1: SHORT inline
        tiff.extend_from_slice(&0xA002u16.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes()); // dtype SHORT
        tiff.extend_from_slice(&1u32.to_le_bytes()); // count
        tiff.extend_from_slice(&1920u16.to_le_bytes()); // inline value
        tiff.extend_from_slice(&[0u8; 2]); // padding to 12 bytes
        // entry 2: ASCII out-of-line (ptr points past the IFD)
        tiff.extend_from_slice(&0x9003u16.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes()); // dtype ASCII
        tiff.extend_from_slice(&20u32.to_le_bytes()); // count (20 bytes)
        let ptr = 8 + 2 + 24; // after IFD header + 2 entries
        tiff.extend_from_slice(&(ptr as u32).to_le_bytes());
        // value area at ptr: "2026:01:02 03:04:05\0\0\0\0"
        while tiff.len() < ptr {
            tiff.push(0);
        }
        tiff.extend_from_slice(b"2026:01:02 03:04:05");
        tiff.extend_from_slice(&[0u8; 4]);

        let out = tiff_walk(&tiff);
        let map: std::collections::HashMap<u16, String> = out.into_iter().collect();
        assert_eq!(map[&0xA002], "1920", "SHORT value rendered, no panic");
        assert_eq!(map[&0x9003], "2026:01:02 03:04:05", "date tags render as written");
    }

    #[test]
    fn id3v2_cover_art() {
        // APIC frame: enc + "image/png\0" + picture type + "\0" + tiny png
        let png: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut payload = vec![0u8];
        payload.extend_from_slice(b"image/png");
        payload.push(0);
        payload.push(3); // picture type: front cover
        payload.push(0); // empty description
        payload.extend_from_slice(&png);
        let mut frame = Vec::new();
        frame.extend_from_slice(b"APIC");
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(&[0, 0]); // flags
        frame.extend_from_slice(&payload);

        let s = frame.len() as u32;
        let mut v = Vec::new();
        v.extend_from_slice(b"ID3");
        v.extend_from_slice(&[4, 0, 0]);
        v.extend_from_slice(&[
            (s >> 21) as u8 & 0x7f,
            (s >> 14) as u8 & 0x7f,
            (s >> 7) as u8 & 0x7f,
            s as u8 & 0x7f,
        ]);
        v.extend_from_slice(&frame);

        let (_entries, cover) = id3v2_parse(&v);
        let (mime, bytes) = cover.expect("cover art");
        assert_eq!(mime, "image/png");
        assert_eq!(bytes, png.to_vec());
    }

    #[test]
    fn id3v2_cover_art_utf16_description() {
        // Real-world APIC (e.g. tagged with Windows tools): UTF-16LE
        // description "cover" followed by a JPEG. The description scan must
        // consume the whole UTF-16 string, not just its first null byte.
        let jpeg: [u8; 8] = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46];
        let mut payload = vec![1u8]; // encoding: UTF-16 with BOM
        payload.extend_from_slice(b"image/jpeg");
        payload.push(0);
        payload.push(3); // picture type: front cover
        payload.extend_from_slice(&[0xFF, 0xFE]); // BOM
        for ch in "cover".bytes() {
            payload.push(ch);
            payload.push(0); // UTF-16LE null-terminated code unit
        }
        payload.push(0);
        payload.push(0); // 00 00 terminator
        payload.extend_from_slice(&jpeg);
        let mut frame = Vec::new();
        frame.extend_from_slice(b"APIC");
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(&[0, 0]); // flags
        frame.extend_from_slice(&payload);

        let s = frame.len() as u32;
        let mut v = Vec::new();
        v.extend_from_slice(b"ID3");
        v.extend_from_slice(&[3, 0, 0]);
        v.extend_from_slice(&[
            (s >> 21) as u8 & 0x7f,
            (s >> 14) as u8 & 0x7f,
            (s >> 7) as u8 & 0x7f,
            s as u8 & 0x7f,
        ]);
        v.extend_from_slice(&frame);

        let (_entries, cover) = id3v2_parse(&v);
        let (mime, bytes) = cover.expect("cover art");
        assert_eq!(mime, "image/jpeg");
        assert_eq!(bytes, jpeg.to_vec(), "extracted image starts at the JPEG magic");
    }

    #[test]
    fn flac_streaminfo_and_comments() {
        let mut v = b"fLaC".to_vec();
        // STREAMINFO: 48000 Hz, 2 ch, 16 bit, 480000 samples (10 s).
        let mut si = [0u8; 34];
        si[0] = 0x10; // min blocksize 4096
        si[2] = 0x10; // max blocksize
        let sr: u32 = 48000;
        let ch: u8 = 2;
        let bits: u8 = 16; // stored as bits - 1 per the FLAC spec
        let total: u64 = 480_000;
        // bytes 10-12: 20-bit sr | 3-bit ch-1 | 5-bit (bits - 1)
        si[10] = ((sr >> 12) & 0xff) as u8;
        si[11] = ((sr >> 4) & 0xff) as u8;
        si[12] = (((sr & 0xf) as u8) << 4) | ((ch - 1) << 1) | ((bits - 1) >> 4);
        // bytes 13-17: 36-bit total samples (top 4 bits share byte 13)
        si[13] = (((bits - 1) & 0xf) << 4) | ((total >> 32) & 0xf) as u8;
        si[14] = ((total >> 24) & 0xff) as u8;
        si[15] = ((total >> 16) & 0xff) as u8;
        si[16] = ((total >> 8) & 0xff) as u8;
        si[17] = (total & 0xff) as u8;

        // STREAMINFO is not the last block; the VORBIS_COMMENT that follows
        // carries the last-block flag. Header: last(1) | type(7) | length(24).
        v.extend_from_slice(&34u32.to_be_bytes());
        v.extend_from_slice(&si);
        // VORBIS_COMMENT block
        let mut vc = Vec::new();
        let vendor = b"my-jcloud-test";
        vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        vc.extend_from_slice(vendor);
        vc.extend_from_slice(&2u32.to_le_bytes());
        for kv in ["TITLE=Test Flac Title", "ARTIST=Test Flac Artist"] {
            vc.extend_from_slice(&(kv.len() as u32).to_le_bytes());
            vc.extend_from_slice(kv.as_bytes());
        }
        // Block header: last-block flag + block type (1 = VORBIS_COMMENT),
        // then a 24-bit big-endian length.
        v.extend_from_slice(&((0x81u32 << 24) | (vc.len() as u32)).to_be_bytes());
        v.extend_from_slice(&vc);

        let map = map_of(flac_meta(&v));
        assert_eq!(map["Title"], "Test Flac Title");
        assert_eq!(map["Artist"], "Test Flac Artist");
        assert_eq!(map["Duration"], "0:10");
        assert!(map["Format"].contains("48000 Hz"));
        assert!(map["Format"].contains("2 ch"));
    }

    #[test]
    fn mp4_duration_and_tags() {
        // ftyp(isom) + moov[mvhd(ts=1000, dur=42000) + udta[meta[hdlr + ©nam]]]
        let payload = b"Tagged Title";
        // data box: size(4) + "data"(4) + reserved(4) + payload
        let mut data_box = Vec::new();
        data_box.extend_from_slice(&((8 + 4 + payload.len()) as u32).to_be_bytes());
        data_box.extend_from_slice(b"data");
        data_box.extend_from_slice(&[0, 0, 0, 0]); // reserved + locale
        data_box.extend_from_slice(payload);

        // ©nam item: size(4) + key(4) + data box
        let mut nam = Vec::new();
        nam.extend_from_slice(&((8 + data_box.len()) as u32).to_be_bytes());
        nam.extend_from_slice(&[0xa9, 0x6e, 0x61, 0x6d]);
        nam.extend_from_slice(&data_box);

        // hdlr: size(4) + "hdlr"(4) + version/flags(4) + handler type(4)
        let mut hdlr = Vec::new();
        hdlr.extend_from_slice(&16u32.to_be_bytes());
        hdlr.extend_from_slice(b"hdlr");
        hdlr.extend_from_slice(&[0, 0, 0, 0]);
        hdlr.extend_from_slice(b"mdir");

        // meta box: size(4) + "meta"(4) + version/flags(4) + hdlr + ©nam
        let mut meta = Vec::new();
        meta.extend_from_slice(b"meta");
        meta.extend_from_slice(&[0, 0, 0, 0]);
        meta.extend_from_slice(&hdlr);
        meta.extend_from_slice(&nam);
        let mut meta_box = Vec::new();
        meta_box.extend_from_slice(&((4 + meta.len()) as u32).to_be_bytes());
        meta_box.extend_from_slice(&meta);

        // udta box: size(4) + "udta"(4) + meta box
        let mut udta = Vec::new();
        udta.extend_from_slice(b"udta");
        udta.extend_from_slice(&meta_box);
        let mut udta_box = Vec::new();
        udta_box.extend_from_slice(&((4 + udta.len()) as u32).to_be_bytes());
        udta_box.extend_from_slice(&udta);

        // mvhd: size(4) + "mvhd"(4) + ver/flags(4) + creation(4) + mod(4)
        //       + timescale(4) + duration(4)
        let mut mvhd = Vec::new();
        mvhd.extend_from_slice(b"mvhd");
        mvhd.extend_from_slice(&[0, 0, 0, 0]);
        mvhd.extend_from_slice(&[0, 0, 0, 0]);
        mvhd.extend_from_slice(&[0, 0, 0, 0]);
        mvhd.extend_from_slice(&1000u32.to_be_bytes()); // timescale
        mvhd.extend_from_slice(&42_000u32.to_be_bytes()); // duration => 42 s
        let mut mvhd_box = Vec::new();
        mvhd_box.extend_from_slice(&((4 + mvhd.len()) as u32).to_be_bytes());
        mvhd_box.extend_from_slice(&mvhd);

        // moov box
        let mut moov = Vec::new();
        moov.extend_from_slice(b"moov");
        moov.extend_from_slice(&mvhd_box);
        moov.extend_from_slice(&udta_box);
        let mut moov_box = Vec::new();
        moov_box.extend_from_slice(&((4 + moov.len()) as u32).to_be_bytes());
        moov_box.extend_from_slice(&moov);

        // ftyp box: major brand "isom"
        let mut ftyp = Vec::new();
        ftyp.extend_from_slice(b"ftyp");
        ftyp.extend_from_slice(b"isom");
        ftyp.extend_from_slice(&0u32.to_be_bytes());
        ftyp.extend_from_slice(b"isomiso2");
        let mut ftyp_box = Vec::new();
        ftyp_box.extend_from_slice(&((4 + ftyp.len()) as u32).to_be_bytes());
        ftyp_box.extend_from_slice(&ftyp);

        let mut v = Vec::new();
        v.extend_from_slice(&ftyp_box);
        v.extend_from_slice(&moov_box);

        let entries = mp4_meta(&v);
        let map = map_of(entries);
        assert_eq!(map["Duration"], "0:42");
        assert_eq!(map["Title"], "Tagged Title");
        assert!(map["Container"].contains("isom"));
    }

    #[test]
    fn wav_info_chunks() {
        let mut body = Vec::new();
        // fmt chunk: PCM 44100 Hz stereo 16 bit
        let mut fmt = [0u8; 16];
        fmt[0..2].copy_from_slice(&1u16.to_le_bytes());
        fmt[2..4].copy_from_slice(&2u16.to_le_bytes());
        fmt[4..8].copy_from_slice(&44100u32.to_le_bytes());
        fmt[14..16].copy_from_slice(&16u16.to_le_bytes());
        body.extend_from_slice(b"fmt ");
        body.extend_from_slice(&16u32.to_le_bytes());
        body.extend_from_slice(&fmt);
        // LIST/INFO with INAM
        let mut info = Vec::new();
        info.extend_from_slice(b"INFO");
        info.extend_from_slice(b"INAM");
        info.extend_from_slice(&8u32.to_le_bytes()); // includes the null
        info.extend_from_slice(b"Song X\0\0"); // 8 bytes, word-aligned
        body.extend_from_slice(b"LIST");
        body.extend_from_slice(&(info.len() as u32).to_le_bytes());
        body.extend_from_slice(&info);

        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
        v.extend_from_slice(b"WAVE");
        v.extend_from_slice(&body);

        let entries = riff_meta(&v);
        let map = map_of(entries);
        assert_eq!(map["Title"], "Song X");
        assert!(map["Format"].contains("44100 Hz"));
        assert!(map["Format"].contains("PCM"));
    }

    #[test]
    fn exif_jpeg_make_model() {
        // JPEG SOI + APP1 with a minimal TIFF: one IFD entry (Make="ACME").
        // TIFF: "II" 42, ifd offset 8; IFD: 1 entry + next-ifd 0.
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes());
        // IFD at offset 8: count=1
        tiff.extend_from_slice(&1u16.to_le_bytes());
        // entry: Make (0x010F), ASCII, count 5, value offset 8+2+12+4=26
        tiff.extend_from_slice(&0x010Fu16.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&5u32.to_le_bytes());
        tiff.extend_from_slice(&26u32.to_le_bytes());
        // next IFD = 0
        tiff.extend_from_slice(&0u32.to_le_bytes());
        // padding to offset 26 (currently at 8+2+12+4+4=30?) — compute:
        // header 8 bytes, IFD 2 + 12 + 4 = 18 → value offset should be 26.
        while tiff.len() < 26 {
            tiff.push(0);
        }
        tiff.extend_from_slice(b"ACME\0");

        // Wrap in APP1: marker E1, length, "Exif\0\0", tiff.
        let mut app1 = Vec::new();
        app1.extend_from_slice(b"Exif\0\0");
        app1.extend_from_slice(&tiff);
        let mut jpeg = Vec::new();
        jpeg.extend_from_slice(&[0xFF, 0xD8]);
        jpeg.extend_from_slice(&[0xFF, 0xE1]);
        jpeg.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
        jpeg.extend_from_slice(&app1);

        let map = map_of(jpeg_meta(&jpeg));
        assert_eq!(map["Make"], "ACME");
    }

    #[test]
    fn ebml_vint_encoding() {
        // Element ID: raw big-endian including marker bits (RFC 8794).
        let (id, next) = read_vint(&[0x18, 0x53, 0x80, 0x67], 0).unwrap();
        assert_eq!(id, 0x18538067);
        assert_eq!(next, 4);
        let (id, _) = read_vint(&[0x2A, 0xD7, 0xB1], 0).unwrap();
        assert_eq!(id, 0x2AD7B1);

        // Size VINTs: 1-byte (0..126), 2-byte, unknown-size marker.
        let (size, next) = read_vint_size(&[0x84], 0).unwrap();
        assert_eq!(size, 4);
        assert_eq!(next, 1);
        let (size, next) = read_vint_size(&[0x40, 0x64], 0).unwrap();
        assert_eq!(size, 100);
        assert_eq!(next, 2);
        // 1-byte size vint with all 7 value bits set (0xFF) ⇒ unknown.
        let (size, _) = read_vint_size(&[0xFF], 0).unwrap();
        assert_eq!(size, u64::MAX);
        // 2-byte form needs its trailing octet too: 0x7F 0xFF is also unknown.
        let (size, _) = read_vint_size(&[0x7F, 0xFF], 0).unwrap();
        assert_eq!(size, u64::MAX);
    }

    #[test]
    fn ebml_metadata() {
        // Build a minimal Segment: Info (TimestampScale + Duration), Tracks
        // (video + audio TrackEntry), and a Tags element with one SimpleTag.
        fn el(out: &mut Vec<u8>, id: &[u8], body: &[u8]) {
            out.extend_from_slice(id);
            out.extend_from_slice(&ebml_size_for_test(body.len()));
            out.extend_from_slice(body);
        }
        fn id_be(v: u64, w: usize) -> Vec<u8> {
            let mut b = vec![0u8; w];
            for i in 0..w {
                b[w - 1 - i] = (v >> (8 * i)) as u8;
            }
            b
        }

        // Info: TimestampScale = 1_000_000 ns/tick; Duration = 9_000 ticks
        // ⇒ 9.0 seconds.
        let mut info = Vec::new();
        el(&mut info, &id_be(mkv::TIMESTAMP_SCALE, 3), &1_000_000u64.to_be_bytes());
        el(&mut info, &id_be(mkv::DURATION, 2), &9_000.0f64.to_be_bytes());

        // Tracks: one video (VP9, 848×480, 25 fps) and one audio (E-AC-3).
        let mut tracks = Vec::new();
        let mut te = Vec::new();
        el(&mut te, &id_be(mkv::TRACK_TYPE, 1), &[1]);
        el(&mut te, &id_be(mkv::CODEC_ID, 1), b"V_VP9");
        el(&mut te, &id_be(mkv::CODEC_NAME, 3), b"VP9");
        el(&mut te, &id_be(mkv::DEFAULT_DURATION, 3), &40_000_000u64.to_be_bytes());
        let mut vid = Vec::new();
        el(&mut vid, &id_be(mkv::PIXEL_WIDTH, 1), &848u64.to_be_bytes());
        el(&mut vid, &id_be(mkv::PIXEL_HEIGHT, 1), &480u64.to_be_bytes());
        el(&mut te, &id_be(mkv::VIDEO, 1), &vid);
        el(&mut tracks, &id_be(mkv::TRACKENTRY, 1), &te);
        let mut te2 = Vec::new();
        el(&mut te2, &id_be(mkv::TRACK_TYPE, 1), &[2]);
        el(&mut te2, &id_be(mkv::CODEC_ID, 1), b"A_EAC3");
        el(&mut te2, &id_be(mkv::CODEC_NAME, 3), b"E-AC-3");
        el(&mut tracks, &id_be(mkv::TRACKENTRY, 1), &te2);

        // Tags using the alternate (mkvtoolnix) element ID, written last to
        // mirror mkvmerge placing Tags near the end of the file.
        let mut st = Vec::new();
        el(&mut st, &id_be(mkv::TAG_NAME, 2), b"TITLE");
        el(&mut st, &id_be(mkv::TAG_STRING, 2), b"Test Movie");
        let mut tag = Vec::new();
        el(&mut tag, &id_be(mkv::SIMPLETAG, 2), &st);
        let mut tags_body = Vec::new();
        el(&mut tags_body, &id_be(mkv::TAG, 2), &tag);

        let mut segment = Vec::new();
        el(&mut segment, &id_be(mkv::INFO, 4), &info);
        el(&mut segment, &id_be(mkv::TRACKS, 4), &tracks);
        el(&mut segment, &id_be(mkv::TAGS_ALT, 4), &tags_body);

        let mut data = Vec::new();
        el(&mut data, &id_be(mkv::SEGMENT, 4), &segment);

        let entries = ebml_meta(&data);
        let map = map_of(entries.clone());
        assert_eq!(map["Duration"], "0:09");
        assert_eq!(map["Title"], "Test Movie");
        let track_values: Vec<&str> = entries
            .iter()
            .filter(|e| e.label == "Track")
            .map(|e| e.value.as_str())
            .collect();
        assert!(
            track_values
                .iter()
                .any(|v| v.contains("Video: VP9 (V_VP9) (848×480, 25.00 fps)")),
            "{track_values:?}"
        );
        assert!(
            track_values.contains(&"Audio: E-AC-3 (A_EAC3)"),
            "{track_values:?}"
        );
    }

    fn ebml_size_for_test(n: usize) -> Vec<u8> {
        if n < 0x7F {
            vec![0x80 | n as u8]
        } else if n < 0x3FFF {
            vec![0x40 | (n >> 8) as u8, (n & 0xFF) as u8]
        } else {
            vec![0x20 | (n >> 16) as u8, ((n >> 8) & 0xFF) as u8, (n & 0xFF) as u8]
        }
    }
}