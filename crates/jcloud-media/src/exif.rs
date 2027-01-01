//! EXIF/TIFF walking and the image-container entry points (JPEG APP1,
//! PNG eXIf, WebP RIFF-EXIF, raw TIFF, HEIF fallback). Dimensions come
//! from the `image` crate's header-only reader.

use crate::{MetaEntry, util::*};

fn exif_type_size(t: u16) -> usize {
    match t {
        1 | 6 => 1,      // BYTE / UNSIGNED64
        2 => 1,          // ASCII
        3 | 8 => 2,      // SHORT / SSHORT
        4 | 9 | 11 => 4, // LONG / SLONG / FLOAT
        5 | 10 => 8,     // RATIONAL / SRATIONAL
        12 => 8,         // DOUBLE
        _ => 0,
    }
}

fn rational_to_f64(le: bool, b: &[u8], off: usize) -> f64 {
    if b.len() < off + 8 {
        return f64::NAN;
    }
    let (num, den) = if le {
        (le_u32(b, off) as f64, le_u32(b, off + 4) as f64)
    } else {
        (be_u32(b, off) as f64, be_u32(b, off + 4) as f64)
    };
    if den == 0.0 { f64::NAN } else { num / den }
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
            if raw.len() < 2 {
                return None;
            }
            let orientation = if le { le_u16(raw, 0) } else { be_u16(raw, 0) };
            Some(match orientation {
                1 => "Normal".into(),
                2 => "Mirror horizontal".into(),
                3 => "Mirror vertical".into(),
                4 => "Mirror horizontal and vertical".into(),
                5 | 6 => "Rotate 90° CW".into(),
                7 | 8 => "Rotate 270° CW".into(),
                _ => return None,
            })
        }
        0x0132 | 0x9003 | 0x9004 => Some(ascii(raw)), // Date/time tags — "YYYY:MM:DD HH:MM:SS"
        0x829A | 0x829D | 0x8822 | 0x8826 | 0x9205 | 0x920A | 0xA40C => {
            // FNumber / ExposureTime / Aperture / ExposureBias /
            // FocalLength / FocalLength35 / MaxAperture — RATIONAL
            let value = rational_to_f64(le, raw, 0);
            if !value.is_finite() || value == 0.0 {
                return None;
            }
            Some(match tag {
                0x829A => format!("f/{:.1}", value),
                0x829D if value < 1.0 => format!("1/{:.0} s", (1.0 / value).round()),
                0x829D => format!("{:.3} s", value),
                0x8822 => format!("{:.2} stops", value),
                0x8826 => format!("{:+.2} EV", value),
                0x9205 | 0x920A | 0xA40C => format!("{:.0} mm", value),
                _ => format!("{value:.2}"),
            })
        }
        0x8827 => {
            // ISO (SHORT)
            if raw.len() < 2 {
                return None;
            }
            let iso = if le { le_u16(raw, 0) } else { be_u16(raw, 0) };
            Some(iso.to_string())
        }
        0x0002 | 0x0004 => {
            // GPSLatitude / GPSLongitude — three RATIONALs: degrees,
            // minutes, seconds. Rendered as decimal degrees; the N/S/E/W
            // ref letter is a separate entry merged in tiff_meta.
            if raw.len() < 24 {
                return None;
            }
            let deg = rational_to_f64(le, raw, 0);
            let min = rational_to_f64(le, raw, 8);
            let sec = rational_to_f64(le, raw, 16);
            if !deg.is_finite() || !min.is_finite() || !sec.is_finite() {
                return None;
            }
            Some(format!("{:.6}°", deg + min / 60.0 + sec / 3600.0))
        }
        0x0005 => {
            // GPSAltitudeRef — BYTE: 0 above sea level, 1 below.
            match raw.first() {
                Some(0) => Some("Above sea level".into()),
                Some(1) => Some("Below sea level".into()),
                _ => None,
            }
        }
        0x0006 => {
            // GPSAltitude — RATIONAL metres.
            let value = rational_to_f64(le, raw, 0);
            if !value.is_finite() {
                return None;
            }
            Some(format!("{:.1} m", value))
        }
        0x0007 => {
            // GPSTimeStamp — three RATIONALs: hours, minutes, seconds.
            if raw.len() < 24 {
                return None;
            }
            let hours = rational_to_f64(le, raw, 0);
            let minutes = rational_to_f64(le, raw, 8);
            let seconds = rational_to_f64(le, raw, 16);
            if !hours.is_finite() || !minutes.is_finite() || !seconds.is_finite() {
                return None;
            }
            Some(format!(
                "{:02}:{:02}:{:02}",
                hours as u32, minutes as u32, seconds as u32
            ))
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
            let value = if wide {
                if le { le_u32(raw, 0) } else { be_u32(raw, 0) }
            } else {
                (if le { le_u16(raw, 0) } else { be_u16(raw, 0) }) as u32
            };
            Some(value.to_string())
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
    let count = if le {
        le_u16(tiff, ifd_off)
    } else {
        be_u16(tiff, ifd_off)
    } as usize;
    let mut pos = ifd_off + 2;
    for _ in 0..count.min(512) {
        if pos + 12 > tiff.len() {
            break;
        }
        let tag = if le {
            le_u16(tiff, pos)
        } else {
            be_u16(tiff, pos)
        };
        let dtype = if le {
            le_u16(tiff, pos + 2)
        } else {
            be_u16(tiff, pos + 2)
        };
        let component_count = if le {
            le_u32(tiff, pos + 4)
        } else {
            be_u32(tiff, pos + 4)
        } as usize;
        let tsize = exif_type_size(dtype);
        pos += 12;
        if tsize == 0 || component_count == 0 || component_count > 1024 {
            continue;
        }
        let total = tsize.saturating_mul(component_count);
        let ptr = if total <= 4 {
            pos - 4 // value stored inline in the entry
        } else {
            (if le {
                le_u32(tiff, pos - 4)
            } else {
                be_u32(tiff, pos - 4)
            }) as usize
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
    let count = if le {
        le_u16(tiff, ifd_off)
    } else {
        be_u16(tiff, ifd_off)
    } as usize;
    let mut pos = ifd_off + 2;
    for _ in 0..count.min(512) {
        if pos + 12 > tiff.len() {
            break;
        }
        let tag = if le {
            le_u16(tiff, pos)
        } else {
            be_u16(tiff, pos)
        };
        if tag == 0x8769 || tag == 0x8825 {
            let rel = if le {
                le_u32(tiff, pos + 8)
            } else {
                be_u32(tiff, pos + 8)
            } as usize;
            out.push(rel);
        }
        pos += 12;
    }
    out
}

fn exif_label(tag: u16) -> Option<&'static str> {
    Some(match tag {
        // GPS IFD — the coordinate tags (0x0001-0x0004) are merged into one
        // "GPS position" entry by tiff_meta and never reach this map.
        0x0005 => "GPS altitude ref",
        0x0006 => "GPS altitude",
        0x0007 => "GPS timestamp",
        0x000D => "GPS date",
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
        0xA433 => "Lens make",
        0xA434 => "Lens model",
        0xA435 => "Lens serial",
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

/// Parse a raw TIFF block (the APP1 EXIF payload without the JPEG wrapper,
/// or the TIFF structure inside HEIF/AVIF `meta` items) into metadata
/// entries. Best-effort.
pub(crate) fn tiff_meta(data: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    let mut lat: Option<String> = None;
    let mut lat_ref: Option<String> = None;
    let mut lon: Option<String> = None;
    let mut lon_ref: Option<String> = None;
    for (tag, value) in tiff_walk(data) {
        match tag {
            // GPS coordinates are merged into a single "GPS position" entry
            // below — a bare N/S/E/W ref letter means nothing on its own.
            0x0001 => lat_ref = Some(value),
            0x0002 => lat = Some(value),
            0x0003 => lon_ref = Some(value),
            0x0004 => lon = Some(value),
            _ => {
                if let Some(label) = exif_label(tag) {
                    out.push(entry(label, value));
                }
            }
        }
    }
    let mut pos = String::new();
    for (value, reference) in [(&lat, &lat_ref), (&lon, &lon_ref)] {
        if let Some(value) = value {
            if !pos.is_empty() {
                pos.push_str(", ");
            }
            pos.push_str(value);
            if let Some(reference) = reference {
                pos.push(' ');
                pos.push_str(reference);
            }
        }
    }
    if !pos.is_empty() {
        out.push(entry("GPS position", pos));
    }
    out
}

/// EXIF orientation (tag `0x0112`) of a raw TIFF-family file: the
/// IFD0 value as stored. IFD0 only — orientation never lives in a
/// sub-IFD, and every read here is bounds-guarded the same way
/// `tiff_embedded_jpeg`'s is.
fn tiff_orientation(tiff: &[u8]) -> Option<u8> {
    if tiff.len() < 8 {
        return None;
    }
    let le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let rd16 = |off: usize| -> u16 {
        if off + 2 > tiff.len() {
            0
        } else if le {
            le_u16(tiff, off)
        } else {
            be_u16(tiff, off)
        }
    };
    let rd32 = |off: usize| -> u32 {
        if off + 4 > tiff.len() {
            0
        } else if le {
            le_u32(tiff, off)
        } else {
            be_u32(tiff, off)
        }
    };
    if rd16(2) != 42 {
        return None; // not plain TIFF (BigTIFF is out of scope)
    }
    let ifd_off = rd32(4) as usize;
    if ifd_off + 2 > tiff.len() {
        return None;
    }
    let count = rd16(ifd_off) as usize;
    let mut pos = ifd_off + 2;
    for _ in 0..count.min(512) {
        if pos + 12 > tiff.len() {
            break;
        }
        let tag = rd16(pos);
        let dtype = rd16(pos + 2);
        let component_count = rd32(pos + 4) as usize;
        if tag == 0x0112 && dtype == 3 && component_count == 1 {
            // Orientation is a single SHORT: two bytes always fit the
            // entry's four-byte value field, so the value is inline.
            let value = rd16(pos + 8);
            return (1..=8).contains(&value).then_some(value as u8);
        }
        pos += 12;
    }
    None
}

/// EXIF orientation (tag `0x0112`) as stored, for callers that must
/// present an image upright. Reads raw TIFF-family files (TIFF/DNG/
/// CR2 — `II`/`MM` magic at offset 0) and JPEGs (APP1 Exif block);
/// returns `None` when the tag is absent, implausible, or the
/// container is neither (PNG eXIf and WebP eXIf are not read here —
/// the thumbnail path treats those as upright).
pub fn exif_orientation(data: &[u8]) -> Option<u8> {
    if data.len() >= 4 && (data[0..2] == *b"II" || data[0..2] == *b"MM") {
        return tiff_orientation(data);
    }
    if let Some(tiff) = find_exif_app1(data) {
        return tiff_orientation(&tiff);
    }
    None
}

/// The embedded JPEG of a TIFF-family file (DNG, CR2, NEF,
/// JPEG-compressed TIFF), or `None` when there is none.
///
/// Two shapes occur in the wild. Most DNGs carry a small JPEG
/// thumbnail in IFD1 — the header points at IFD0, whose entries end in
/// a u32 "next IFD" pointer to IFD1, the thumbnail directory carrying
/// tag `0x0201` (JPEGInterchangeFormat, the byte offset of the
/// embedded JPEG) and `0x0202` (its length). The `image` crate cannot
/// decode a DNG's raw strip, so without this every DNG preview 404s
/// (V5 on-device, 2026-12-27).
///
/// Phone DNGs instead carry NO IFD1: the whole image is a baseline
/// JPEG in the IFD0 strip (Compression tag `0x0103` = 6/7), with
/// single-LONG StripOffsets/StripByteCounts — that strip is the
/// preview (the two V5 album members 404'd ~20x each for want of it).
pub(crate) fn tiff_embedded_jpeg(tiff: &[u8]) -> Option<Vec<u8>> {
    if tiff.len() < 8 {
        return None;
    }
    let le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let rd16 = |off: usize| -> u16 {
        if off + 2 > tiff.len() {
            0
        } else if le {
            le_u16(tiff, off)
        } else {
            be_u16(tiff, off)
        }
    };
    let rd32 = |off: usize| -> u32 {
        if off + 4 > tiff.len() {
            0
        } else if le {
            le_u32(tiff, off)
        } else {
            be_u32(tiff, off)
        }
    };
    if rd16(2) != 42 {
        return None; // not plain TIFF (BigTIFF is out of scope)
    }
    let mut ifd_off = rd32(4) as usize;
    let first_ifd = ifd_off;
    let mut comp: Option<u32> = None;
    let mut strip_off: Option<u32> = None;
    let mut strip_len: Option<u32> = None;

    // Follow the next-IFD chain until an IFD carrying the JPEG preview
    // tags (0x0201/0x0202) turns up — in practice always IFD1, but the
    // walk is the same for multi-IFD TIFFs. `next <= ifd_off` breaks
    // cycles; the iteration cap bounds pathological chains.
    for _ in 0..8 {
        let count = rd16(ifd_off) as usize;
        if count == 0 || ifd_off + 2 + count * 12 + 4 > tiff.len() {
            return None;
        }
        let mut jpeg_off = None;
        let mut jpeg_len = None;
        for i in 0..count.min(512) {
            let pos = ifd_off + 2 + i * 12;
            let tag = rd16(pos);
            let dtype = rd16(pos + 2);
            // The value field is 4 bytes; LONG entries carry the value
            // directly, SHORT entries left-justify it (TIFF spec).
            let value = match dtype {
                3 => rd16(pos + 8) as u32,
                4 => rd32(pos + 8),
                _ => continue,
            };
            match tag {
                0x0201 => jpeg_off = Some(value as usize),
                0x0202 => jpeg_len = Some(value as usize),
                // IFD0 strip tags of JPEG-compressed DNGs (no IFD1).
                0x0103 if ifd_off == first_ifd && dtype == 3 => comp = Some(value),
                0x0111 if ifd_off == first_ifd && dtype == 4 => strip_off = Some(value),
                0x0117 if ifd_off == first_ifd && dtype == 4 => strip_len = Some(value),
                _ => {}
            }
        }
        if let (Some(off), Some(len)) = (jpeg_off, jpeg_len)
            && len >= 2
            && off + len <= tiff.len()
            && tiff[off] == 0xFF
            && tiff[off + 1] == 0xD8
        {
            return Some(tiff[off..off + len].to_vec());
        }
        let next = rd32(ifd_off + 2 + count * 12) as usize;
        if next == 0 || next <= ifd_off {
            return jpeg_strip(tiff, comp, strip_off, strip_len);
        }
        ifd_off = next;
    }
    jpeg_strip(tiff, comp, strip_off, strip_len)
}

/// A DNG whose whole image is a baseline JPEG (Compression `0x0103` = 6
/// old-style / 7 new-style) keeps it in the IFD0 strip. Only single-LONG
/// offset/count entries are honoured — multi-strip arrays store an
/// offset instead of a value, and the FFD8 magic check declines those
/// (and any non-JPEG strip) as `None`.
fn jpeg_strip(
    tiff: &[u8],
    comp: Option<u32>,
    off: Option<u32>,
    len: Option<u32>,
) -> Option<Vec<u8>> {
    if !matches!(comp?, 6 | 7) {
        return None;
    }
    let (off, len) = (off? as usize, len? as usize);
    if len < 2 || off + len > tiff.len() || tiff[off] != 0xFF || tiff[off + 1] != 0xD8 {
        return None;
    }
    Some(tiff[off..off + len].to_vec())
}

/// Extract EXIF metadata from a JPEG file (APP1/Exif segment), falling back
/// to dimensions only when no EXIF is present. Best-effort.
pub(crate) fn jpeg_meta(data: &[u8]) -> Vec<MetaEntry> {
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
    let mut offset = 2;
    while offset + 4 <= data.len() {
        if data[offset] != 0xFF {
            return None;
        }
        let marker = data[offset + 1];
        // SOS: compressed scan data follows — stop, no APP segments live here.
        // 0xD9 (EOI) ends the file; other markers without a length (TEM,
        // RSTn, SOI) carry no payload — skip the 2-byte marker only.
        if marker == 0xDA || marker == 0xD9 {
            return None;
        }
        if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            offset += 2;
            continue;
        }
        let len = be_u16(data, offset + 2) as usize;
        if len < 2 {
            return None;
        }
        if marker == 0xE1
            && len >= 8
            && offset + 10 <= data.len()
            && data[offset + 4..offset + 10] == *b"Exif\0\0"
        {
            return Some(data[offset + 10..(offset + 2 + len).min(data.len())].to_vec());
        }
        offset += 2 + len;
    }
    None
}

/// Extract EXIF metadata from a PNG file's `eXIf` chunk, falling back to
/// dimensions only when absent. Best-effort.
pub(crate) fn png_meta(data: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    let mut offset = 8; // past signature
    while offset + 12 <= data.len() {
        let len = be_u32(data, offset) as usize;
        let ctype = &data[offset + 4..offset + 8];
        if offset + 8 + 4 + len > data.len() {
            break;
        }
        let payload = &data[offset + 8..offset + 8 + len];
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
        offset += 12 + len;
    }
    if let Some((w, h)) = dimensions(data) {
        out.push(entry("Dimensions", format!("{w} × {h}")));
    }
    out
}

/// Extract EXIF metadata from a WebP file's RIFF `EXIF` subchunk, falling
/// back to dimensions only when absent. Best-effort.
pub(crate) fn webp_meta(data: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    if data.len() > 12 && &data[0..4] == b"RIFF" {
        let mut offset = 12;
        while offset + 8 <= data.len() {
            let id = &data[offset..offset + 4];
            let len = le_u32(data, offset + 4) as usize;
            if offset + 8 + len > data.len() {
                break;
            }
            if id == b"EXIF" {
                out.extend(tiff_meta(&data[offset + 8..offset + 8 + len]));
            }
            offset += 8 + len + (len % 2);
        }
    }
    if let Some((w, h)) = dimensions(data) {
        out.push(entry("Dimensions", format!("{w} × {h}")));
    }
    out
}

/// Extract metadata from HEIF/AVIF by raw-scanning for the embedded TIFF
/// block (its `II*\0`/`MM\0*` magic survives the container) plus dimensions
/// via the header-only reader. Best-effort.
pub(crate) fn heif_meta(data: &[u8]) -> Vec<MetaEntry> {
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
    data.windows(4)
        .position(|w| w == b"II\x2a\x00" || w == b"MM\x00\x2a")
}

/// Header-only dimensions via the `image` crate (no full decode).
fn dimensions(data: &[u8]) -> Option<(u32, u32)> {
    image::ImageReader::new(std::io::Cursor::new(data))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn map_of(entries: Vec<MetaEntry>) -> HashMap<String, String> {
        entries.into_iter().map(|e| (e.label, e.value)).collect()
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
        assert_eq!(
            map[&0x9003], "2026:01:02 03:04:05",
            "date tags render as written"
        );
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
    fn exif_jpeg_truncated_app1_does_not_panic() {
        // Length claims >= 8 but the signature itself is truncated.
        assert!(jpeg_meta(&[0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x08, b'E', b'x']).is_empty());
        // Length claims 100 but the file ends right after the signature.
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x64];
        v.extend_from_slice(b"Exif\x00\x00");
        assert!(jpeg_meta(&v).is_empty());
    }

    #[test]
    fn tiff_orientation_byte_dtype_does_not_panic() {
        // Orientation declared as BYTE (dtype 1), count 1: the 1-byte value
        // must not be read as SHORT (previously panicked in util.rs).
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x0112u16.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes()); // dtype BYTE
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&[1, 0, 0, 0]); // inline value
        tiff.extend_from_slice(&0u32.to_le_bytes());
        assert!(tiff_walk(&tiff).is_empty());
    }

    #[test]
    fn tiff_little_endian_rational() {
        // FocalLength RATIONAL 1200/100 (multi-byte numerator/denominator)
        // in a little-endian TIFF must render 12 mm; big-endian reads swap
        // the bytes and give 2 mm.
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x9205u16.to_le_bytes());
        tiff.extend_from_slice(&5u16.to_le_bytes()); // RATIONAL
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&26u32.to_le_bytes()); // value offset
        tiff.extend_from_slice(&0u32.to_le_bytes());
        tiff.extend_from_slice(&1200u32.to_le_bytes());
        tiff.extend_from_slice(&100u32.to_le_bytes());
        let map = map_of(tiff_meta(&tiff));
        assert_eq!(map["Focal length"], "12 mm");
    }

    #[test]
    fn exif_fnumber_renders_f_prefix() {
        // FNumber RATIONAL 28/10 renders "f/2.8" (was "value/2.8").
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x829Au16.to_le_bytes());
        tiff.extend_from_slice(&5u16.to_le_bytes()); // RATIONAL
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&26u32.to_le_bytes()); // value offset
        tiff.extend_from_slice(&0u32.to_le_bytes());
        tiff.extend_from_slice(&28u32.to_le_bytes());
        tiff.extend_from_slice(&10u32.to_le_bytes());
        let map = map_of(tiff_meta(&tiff));
        assert_eq!(map["F-number"], "f/2.8");
    }

    #[test]
    fn exif_gps_position_combines_refs() {
        // Little-endian TIFF: IFD0 carries one GPSInfo (0x8825) pointer into
        // a GPS IFD with lat/lon values plus their N/S/E/W refs. The refs
        // and values must merge into one "GPS position" entry:
        //   lat 52°38'30.60" N = 52.641833°
        //   lon 13°22'48.00" E = 13.380000°
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 at 8
        // IFD0: one entry — 0x8825 GPSInfo, LONG, value = GPS IFD offset 26.
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x8825u16.to_le_bytes());
        tiff.extend_from_slice(&4u16.to_le_bytes()); // dtype LONG
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&26u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD = 0
        // GPS IFD at 26: four entries, then next-IFD 0 (ends at 80).
        tiff.extend_from_slice(&4u16.to_le_bytes());
        // 0x0001 GPSLatitudeRef "N" — ASCII count 2, inline.
        tiff.extend_from_slice(&0x0001u16.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&2u32.to_le_bytes());
        tiff.extend_from_slice(b"N\0\0\0");
        // 0x0002 GPSLatitude — RATIONAL ×3 out-of-line at 80.
        tiff.extend_from_slice(&0x0002u16.to_le_bytes());
        tiff.extend_from_slice(&5u16.to_le_bytes());
        tiff.extend_from_slice(&3u32.to_le_bytes());
        tiff.extend_from_slice(&80u32.to_le_bytes());
        // 0x0003 GPSLongitudeRef "E" — inline.
        tiff.extend_from_slice(&0x0003u16.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&2u32.to_le_bytes());
        tiff.extend_from_slice(b"E\0\0\0");
        // 0x0004 GPSLongitude — RATIONAL ×3 out-of-line at 104.
        tiff.extend_from_slice(&0x0004u16.to_le_bytes());
        tiff.extend_from_slice(&5u16.to_le_bytes());
        tiff.extend_from_slice(&3u32.to_le_bytes());
        tiff.extend_from_slice(&104u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD = 0
        // Latitude data at 80: (52,1) (38,1) (3060,100) = 52°38'30.60".
        tiff.extend_from_slice(&52u32.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&38u32.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&3060u32.to_le_bytes());
        tiff.extend_from_slice(&100u32.to_le_bytes());
        // Longitude data at 104: (13,1) (22,1) (4800,100).
        tiff.extend_from_slice(&13u32.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&22u32.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&4800u32.to_le_bytes());
        tiff.extend_from_slice(&100u32.to_le_bytes());

        let map = map_of(tiff_meta(&tiff));
        assert_eq!(map["GPS position"], "52.641833° N, 13.380000° E");
    }

    #[test]
    fn exif_gps_altitude_and_timestamp() {
        // GPS IFD altitude ref (BYTE), altitude (RATIONAL metres) and
        // timestamp (three RATIONALs) decode to human-readable values.
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes());
        // IFD0: one entry — 0x8825 GPSInfo pointer to offset 26.
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x8825u16.to_le_bytes());
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&26u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
        // GPS IFD at 26: three entries, then next-IFD 0 (ends at 68).
        tiff.extend_from_slice(&3u16.to_le_bytes());
        // 0x0005 GPSAltitudeRef — BYTE 0 inline.
        tiff.extend_from_slice(&0x0005u16.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&[0, 0, 0, 0]);
        // 0x0006 GPSAltitude — RATIONAL 12345/1000 at 68.
        tiff.extend_from_slice(&0x0006u16.to_le_bytes());
        tiff.extend_from_slice(&5u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&68u32.to_le_bytes());
        // 0x0007 GPSTimeStamp — RATIONAL ×3 at 76.
        tiff.extend_from_slice(&0x0007u16.to_le_bytes());
        tiff.extend_from_slice(&5u16.to_le_bytes());
        tiff.extend_from_slice(&3u32.to_le_bytes());
        tiff.extend_from_slice(&76u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
        // Altitude data at 68.
        tiff.extend_from_slice(&12345u32.to_le_bytes());
        tiff.extend_from_slice(&1000u32.to_le_bytes());
        // Timestamp data at 76: 14:30:00.
        tiff.extend_from_slice(&14u32.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&30u32.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());

        let map = map_of(tiff_meta(&tiff));
        assert_eq!(map["GPS altitude ref"], "Above sea level");
        assert_eq!(map["GPS altitude"], "12.3 m");
        assert_eq!(map["GPS timestamp"], "14:30:00");
    }

    /// Synthetic IFD0 carrying one entry (tag `tag`) as a single
    /// inline SHORT with value 6; `le` flips the endianness for the
    /// big-endian shape both phone DNGs in the tree carry.
    fn tiff_with_orientation(le: bool, tag: u16) -> Vec<u8> {
        let w16 = |v: u16| {
            if le {
                v.to_le_bytes().to_vec()
            } else {
                v.to_be_bytes().to_vec()
            }
        };
        let w32 = |v: u32| {
            if le {
                v.to_le_bytes().to_vec()
            } else {
                v.to_be_bytes().to_vec()
            }
        };
        let mut t = Vec::new();
        t.extend_from_slice(if le { b"II" } else { b"MM" });
        t.extend_from_slice(&w16(42));
        t.extend_from_slice(&w32(8)); // IFD0 immediately follows the header
        t.extend_from_slice(&w16(1)); // one entry
        t.extend_from_slice(&w16(tag));
        t.extend_from_slice(&w16(3)); // SHORT
        t.extend_from_slice(&w32(1)); // count 1
        t.extend_from_slice(&w16(6)); // value 6 (portrait, rotated 90 CW)
        t.extend_from_slice(&[0, 0]); // value padding
        t.extend_from_slice(&w32(0)); // next IFD: none
        t
    }

    #[test]
    fn exif_orientation_reads_tiff_and_jpeg_app1() {
        // Little- and big-endian raw TIFF (the DNG shape).
        assert_eq!(
            exif_orientation(&tiff_with_orientation(true, 0x0112)),
            Some(6)
        );
        assert_eq!(
            exif_orientation(&tiff_with_orientation(false, 0x0112)),
            Some(6)
        );
        // Same layout without the tag (ImageWidth instead): None.
        assert_eq!(exif_orientation(&tiff_with_orientation(true, 0x0100)), None);
        // JPEG with an APP1 Exif block carrying the same IFD0.
        let tiff = tiff_with_orientation(true, 0x0112);
        let mut jpeg = vec![0xFF, 0xD8]; // SOI
        jpeg.extend_from_slice(&[0xFF, 0xE1]); // APP1
        jpeg.extend_from_slice(&((8 + tiff.len()) as u16).to_be_bytes()); // length includes itself
        jpeg.extend_from_slice(b"Exif\0\0");
        jpeg.extend_from_slice(&tiff);
        jpeg.extend_from_slice(&[0xFF, 0xDA]); // SOS ends the marker walk
        assert_eq!(exif_orientation(&jpeg), Some(6));
        // Not an image at all: None, not a panic.
        assert_eq!(exif_orientation(b"not an image, not even close"), None);
    }

    /// IF-5: the phone-DNG shape — big-endian IFD0 carrying Compression
    /// 7 (NewJPEG) plus single-strip offsets/lengths pointing at a
    /// baseline JPEG — is found by `tiff_embedded_jpeg` and decodes
    /// end-to-end through `decode_image`.
    #[test]
    fn dng_shaped_tiff_strip_decodes() {
        // A tiny baseline JPEG built in-crate; no fixture file needed.
        let mut jpeg = Vec::new();
        image::DynamicImage::new_rgb8(4, 3)
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .expect("jpeg encode");

        let mut t = Vec::new();
        t.extend_from_slice(b"MM\x00\x2a"); // big-endian, like phone DNGs
        t.extend_from_slice(&8u32.to_be_bytes()); // IFD0 at offset 8
        t.extend_from_slice(&3u16.to_be_bytes()); // three entries
        // 0x0103 Compression = 7 (NewJPEG); a single SHORT is stored
        // left-justified in the 4-byte value field (TIFF 6.0 §3).
        t.extend_from_slice(&0x0103u16.to_be_bytes());
        t.extend_from_slice(&3u16.to_be_bytes()); // SHORT
        t.extend_from_slice(&1u32.to_be_bytes());
        t.extend_from_slice(&7u16.to_be_bytes()); // value 7
        t.extend_from_slice(&[0, 0]); // padding
        // 0x0111 StripOffsets -> the JPEG appended after this IFD
        let strip_off: u32 = 8 + 2 + 12 * 3 + 4; // header + count + entries + next-IFD
        t.extend_from_slice(&0x0111u16.to_be_bytes());
        t.extend_from_slice(&4u16.to_be_bytes()); // LONG
        t.extend_from_slice(&1u32.to_be_bytes());
        t.extend_from_slice(&strip_off.to_be_bytes());
        // 0x0117 StripByteCounts = the JPEG's length
        t.extend_from_slice(&0x0117u16.to_be_bytes());
        t.extend_from_slice(&4u16.to_be_bytes()); // LONG
        t.extend_from_slice(&1u32.to_be_bytes());
        t.extend_from_slice(&(jpeg.len() as u32).to_be_bytes());
        t.extend_from_slice(&0u32.to_be_bytes()); // next IFD: none
        t.extend_from_slice(&jpeg);

        let strip = tiff_embedded_jpeg(&t).expect("DNG-shaped strip found");
        assert_eq!(strip, jpeg);
        // End-to-end: the same bytes decode through the public API.
        let img = crate::decode_image(&t).expect("DNG-shaped TIFF decodes");
        assert_eq!((img.width(), img.height()), (4, 3));
    }
}
