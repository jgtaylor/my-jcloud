//! ISO BMFF (MP4/M4A/MOV): box walk, duration, track info, iTunes tags,
//! covr cover art.
//!
//! All walks mirror the real nesting encoders emit:
//! `moov` → `udta` → `meta` → `ilst` → item → `data`, and
//! `trak` → `mdia` → `hdlr` / `minf` → `stbl` → `stsd`.

use crate::{MetaEntry, util::*};

/// Iterate the child boxes of `buf`, invoking `f` with each box's type and
/// body (the bytes after its header). Handles `size == 1` (64-bit
/// largesize) and `size == 0` (box runs to the end of the parent); stops
/// at the first malformed header or truncated box.
fn children<'a>(buf: &'a [u8], mut f: impl FnMut([u8; 4], &'a [u8])) {
    let mut pos = 0;
    while pos + 8 <= buf.len() {
        let size = be_u32(buf, pos);
        let mut typ = [0u8; 4];
        typ.copy_from_slice(&buf[pos + 4..pos + 8]);
        if size == 1 {
            if pos + 16 > buf.len() {
                break;
            }
            let total = be_u64(buf, pos + 8) as usize;
            if total < 16 || pos + total > buf.len() {
                break;
            }
            f(typ, &buf[pos + 16..pos + total]);
            pos += total;
        } else if size == 0 {
            f(typ, &buf[pos + 8..]);
            break;
        } else if size < 8 || pos + size as usize > buf.len() {
            break;
        } else {
            f(typ, &buf[pos + 8..pos + size as usize]);
            pos += size as usize;
        }
    }
}

/// Body of the first child box of `buf` with type `want`, or `None`.
fn first_child<'a>(buf: &'a [u8], want: &[u8; 4]) -> Option<&'a [u8]> {
    let mut found = None;
    children(buf, |typ, body| {
        if found.is_none() && typ == *want {
            found = Some(body);
        }
    });
    found
}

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

/// Decode one `data` box body: type(4) + locale(4) + payload. Type 0 is
/// UTF-8, type 1 is UTF-16BE (optional BOM); anything else falls back to
/// lossy ASCII. Returns `None` when the box is too short or the value is
/// blank.
fn data_value(body: &[u8]) -> Option<String> {
    if body.len() < 8 {
        return None;
    }
    let typ = be_u32(body, 0);
    let payload = &body[8..];
    let value = match typ {
        0 => {
            let end = payload
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(payload.len());
            String::from_utf8_lossy(&payload[..end]).trim().to_string()
        }
        1 => decode_type1(payload),
        _ => ascii(payload),
    };
    (!value.is_empty()).then_some(value)
}

/// Decode a type-1 (UTF-16BE) payload. A BOM is unambiguous UTF-16BE.
/// ffmpeg writes type 1 with plain ASCII bytes instead (verified against
/// real output), so a pure-ASCII payload without a BOM decodes as UTF-8;
/// anything else is taken as UTF-16BE.
fn decode_type1(payload: &[u8]) -> String {
    let bytes = payload.strip_prefix(&[0xFE, 0xFF]).unwrap_or(payload);
    if !payload.starts_with(&[0xFE, 0xFF]) && bytes.iter().all(|&b| b < 0x80) {
        return String::from_utf8_lossy(bytes).trim().to_string();
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units).trim().to_string()
}

/// Walk an ISO BMFF container (MP4/M4A/MOV) and extract iTunes-style tags,
/// duration, brand and track codec entries with dimensions. Best-effort.
pub(crate) fn mp4_meta(data: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    let mut ftyp_brand = String::new();
    let mut moov: Option<&[u8]> = None;
    children(data, |typ, body| match &typ {
        b"ftyp" if body.len() >= 4 => {
            ftyp_brand = String::from_utf8_lossy(&body[..4]).trim().to_string();
        }
        b"moov" if moov.is_none() => moov = Some(body),
        _ => {}
    });
    if !ftyp_brand.is_empty() {
        out.push(entry(
            "Container",
            format!("ISO BMFF ({} brand)", ftyp_brand),
        ));
    }
    let Some(moov) = moov else {
        return out;
    };
    children(moov, |typ, body| match &typ {
        b"mvhd" => {
            if let Some((ts, dur)) = mvhd_timescale_duration(body)
                && ts != 0
            {
                out.push(entry("Duration", fmt_duration(dur as f64 / ts as f64)));
            }
        }
        b"trak" => out.extend(trak_info(body)),
        b"udta" => udta_tags(body, &mut out),
        _ => {}
    });
    out
}

fn mvhd_timescale_duration(box_body: &[u8]) -> Option<(u32, u64)> {
    if box_body.len() < 20 {
        return None;
    }
    if box_body[0] == 1 && box_body.len() >= 32 {
        Some((be_u32(box_body, 20), be_u64(box_body, 24)))
    } else {
        Some((be_u32(box_body, 12), be_u32(box_body, 16) as u64))
    }
}

/// Duration in seconds from a whole ISO BMFF container (`moov` → `mvhd`).
pub(crate) fn mp4_duration(data: &[u8]) -> Option<f64> {
    let moov = first_child(data, b"moov")?;
    mp4_duration_from_moov_body(moov)
}

/// Duration in seconds from a `moov` box BODY — for windowed callers that
/// located the box first (RC-7: an 11 GB phone video's `moov` sits at the
/// end of the file, and slurping the whole file just to read one `mvhd`
/// OOMed the 15 GB host).
pub(crate) fn mp4_duration_from_moov_body(moov_body: &[u8]) -> Option<f64> {
    let mvhd = first_child(moov_body, b"mvhd")?;
    let (timescale, duration) = mvhd_timescale_duration(mvhd)?;
    (timescale != 0).then(|| duration as f64 / timescale as f64)
}

#[derive(Default)]
struct TrackData {
    handler: String,
    codec: String,
    dims: String,
    audio: String,
    tkhd_dims: Option<(u16, u16)>,
}

fn trak_info(trak: &[u8]) -> Vec<MetaEntry> {
    let mut d = TrackData::default();
    children(trak, |typ, body| match &typ {
        b"tkhd" => {
            let dims = match body.first().copied() {
                // ver-0 tkhd: width/height u16 at body+76/+80 (integer
                // part of a 16.16 fixed-point value).
                Some(0) if body.len() >= 82 => (be_u16(body, 76), be_u16(body, 80)),
                // ver-1 tkhd: width/height u16 at body+88/+92.
                Some(1) if body.len() >= 96 => (be_u16(body, 88), be_u16(body, 92)),
                _ => (0, 0),
            };
            if dims.0 > 0 && dims.1 > 0 {
                d.tkhd_dims = Some(dims);
            }
        }
        b"mdia" => scan_mdia(body, &mut d),
        _ => {}
    });
    let kind = match d.handler.as_str() {
        "vide" => "Video",
        "soun" => "Audio",
        other if !other.is_empty() => other,
        _ => return Vec::new(),
    };
    let dims = if d.dims.is_empty() {
        d.tkhd_dims
            .map(|(w, h)| format!("{w}×{h}"))
            .unwrap_or_default()
    } else {
        d.dims
    };
    let mut desc = d.codec;
    if !dims.is_empty() {
        if desc.is_empty() {
            desc = dims;
        } else {
            desc.push_str(&format!(" ({dims})"));
        }
    }
    if !d.audio.is_empty() {
        desc.push_str(&format!(" — {}", d.audio));
    }
    if !desc.is_empty() {
        vec![entry(kind, desc)]
    } else {
        Vec::new()
    }
}

fn scan_mdia(mdia: &[u8], d: &mut TrackData) {
    children(mdia, |typ, body| match &typ {
        b"hdlr" if body.len() >= 12 => {
            // hdlr body: version/flags(4) + pre_defined(4) + handler_type(4)
            d.handler = String::from_utf8_lossy(&body[8..12]).trim().to_string();
        }
        b"minf" => {
            if let Some(stbl) = first_child(body, b"stbl") {
                scan_stbl(stbl, d);
            }
        }
        _ => {}
    });
}

fn scan_stbl(stbl: &[u8], d: &mut TrackData) {
    children(stbl, |typ, body| {
        if typ != *b"stsd" || body.len() < 8 {
            return;
        }
        // stsd body: version/flags(4) + entry count(4), then sample-entry boxes.
        children(&body[8..], |format, sample| {
            if !d.codec.is_empty() {
                return; // first sample entry only
            }
            d.codec = String::from_utf8_lossy(&format).trim().to_string();
            match d.handler.as_str() {
                "vide" if sample.len() >= 28 => {
                    let w = be_u16(sample, 24);
                    let h = be_u16(sample, 26);
                    if w > 0 && h > 0 {
                        d.dims = format!("{w}×{h}");
                    }
                }
                "soun" if sample.len() >= 28 => {
                    let ch = be_u16(sample, 16);
                    let sr = be_u32(sample, 24) >> 16;
                    if ch > 0 && sr > 0 {
                        d.audio = format!("{ch} ch · {sr} Hz");
                    }
                }
                _ => {}
            }
        });
    });
}

/// Gather iTunes tags from an `udta` box body (its `meta` child).
fn udta_tags(udta: &[u8], out: &mut Vec<MetaEntry>) {
    let Some(meta) = first_child(udta, b"meta").filter(|m| m.len() >= 4) else {
        return;
    };
    // meta body: version/flags(4) + hdlr + ilst
    let Some(ilst) = first_child(&meta[4..], b"ilst") else {
        return;
    };
    ilst_items(ilst, out);
}

fn ilst_items(items: &[u8], out: &mut Vec<MetaEntry>) {
    children(items, |typ, body| {
        if typ == *b"data" {
            return;
        }
        let Some(label) = itunes_label(&typ) else {
            return;
        };
        children(body, |inner, inner_body| {
            if inner == *b"data"
                && let Some(value) = data_value(inner_body)
            {
                out.push(entry(label, value));
            }
        });
    });
}

/// Extract the first `covr` picture structurally:
/// `moov` → `udta` → `meta` → `ilst` → `covr` → first `data` box.
pub(crate) fn mp4_cover(data: &[u8]) -> Option<(String, Vec<u8>)> {
    let moov = first_child(data, b"moov")?;
    let udta = first_child(moov, b"udta")?;
    let meta = first_child(udta, b"meta")?.get(4..)?;
    let ilst = first_child(meta, b"ilst")?;
    let covr = first_child(ilst, b"covr")?;
    let data_box = first_child(covr, b"data")?;
    if data_box.len() < 8 {
        return None;
    }
    let bytes = data_box[8..].to_vec();
    if bytes.is_empty() {
        return None;
    }
    Some((
        match be_u32(data_box, 0) {
            13 => "image/jpeg".into(),
            14 => "image/png".into(),
            _ => "image/jpeg".into(),
        },
        bytes,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn map_of(entries: Vec<MetaEntry>) -> HashMap<String, String> {
        entries.into_iter().map(|e| (e.label, e.value)).collect()
    }

    fn bx(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((8 + body.len()) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(typ);
        v.extend_from_slice(body);
        v
    }

    fn data_box(typ: u32, payload: &[u8]) -> Vec<u8> {
        let mut body = typ.to_be_bytes().to_vec();
        body.extend_from_slice(&0u32.to_be_bytes()); // locale
        body.extend_from_slice(payload);
        bx(b"data", &body)
    }

    fn ilst_item(typ: &[u8; 4], typ_code: u32, payload: &[u8]) -> Vec<u8> {
        bx(typ, &data_box(typ_code, payload))
    }

    fn hdlr_box(handler: &[u8; 4]) -> Vec<u8> {
        let mut body = [0u8; 4].to_vec();
        body.extend_from_slice(&[0, 0, 0, 0]); // pre_defined
        body.extend_from_slice(handler);
        bx(b"hdlr", &body)
    }

    fn mvhd_box(timescale: u32, duration: u32) -> Vec<u8> {
        let mut body = [0u8; 4].to_vec(); // version/flags
        body.extend_from_slice(&[0, 0, 0, 0]); // creation
        body.extend_from_slice(&[0, 0, 0, 0]); // modification
        body.extend_from_slice(&timescale.to_be_bytes());
        body.extend_from_slice(&duration.to_be_bytes());
        bx(b"mvhd", &body)
    }

    fn trak_box(handler: &[u8; 4], format: &[u8; 4], w: u16, h: u16) -> Vec<u8> {
        // Sample entry: reserved(6) + data_reference_index(2) + reserved(16)
        // + width(2) + height(2).
        let mut sample = vec![0u8; 24];
        sample.extend_from_slice(&w.to_be_bytes());
        sample.extend_from_slice(&h.to_be_bytes());
        let stsd_body = [0u8; 8].to_vec();
        let mut stsd = stsd_body;
        stsd.extend_from_slice(&bx(format, &sample));
        let mut mdia = hdlr_box(handler);
        mdia.extend_from_slice(&bx(b"minf", &bx(b"stbl", &bx(b"stsd", &stsd))));
        bx(b"trak", &bx(b"mdia", &mdia))
    }

    fn meta_box(ilst: &[u8]) -> Vec<u8> {
        let mut body = [0u8; 4].to_vec(); // version/flags
        body.extend_from_slice(&hdlr_box(b"mdir"));
        body.extend_from_slice(&bx(b"ilst", ilst));
        bx(b"meta", &body)
    }

    #[test]
    fn mp4_duration_and_tags() {
        // ftyp + moov[mvhd + trak + udta[meta[ilst[©nam, ©ART]]]]
        let mut ilst = ilst_item(b"\xa9nam", 0, b"Tagged Title");
        ilst.extend_from_slice(&ilst_item(b"\xa9ART", 0, b"Some Artist"));
        let mut moov = mvhd_box(1000, 42_000);
        moov.extend_from_slice(&trak_box(b"vide", b"avc1", 640, 480));
        moov.extend_from_slice(&bx(b"udta", &meta_box(&ilst)));
        let mut v = bx(b"ftyp", b"isom\0\0\0\0isom");
        v.extend_from_slice(&bx(b"moov", &moov));

        let map = map_of(mp4_meta(&v));
        assert_eq!(map["Duration"], "0:42");
        assert_eq!(map["Title"], "Tagged Title");
        assert_eq!(map["Artist"], "Some Artist");
        assert!(map["Container"].contains("isom"));
        assert_eq!(map["Video"], "avc1 (640×480)");
    }

    #[test]
    fn mp4_utf16_ilst_value() {
        let mut payload = [0xFE, 0xFF].to_vec();
        for unit in "Ünïcode".encode_utf16() {
            payload.extend_from_slice(&unit.to_be_bytes());
        }
        let ilst = ilst_item(b"\xa9nam", 1, &payload);
        let mut v = bx(b"ftyp", b"isom\0\0\0\0isom");
        v.extend_from_slice(&bx(b"moov", &bx(b"udta", &meta_box(&ilst))));
        let map = map_of(mp4_meta(&v));
        assert_eq!(map["Title"], "Ünïcode");
    }

    #[test]
    fn mp4_cover_structural() {
        let png: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let ilst = bx(b"covr", &data_box(14, &png));
        let mut v = bx(b"ftyp", b"isom\0\0\0\0isom");
        v.extend_from_slice(&bx(b"moov", &bx(b"udta", &meta_box(&ilst))));
        let (mime, bytes) = mp4_cover(&v).expect("cover");
        assert_eq!(mime, "image/png");
        assert_eq!(bytes, png.to_vec());
    }

    #[test]
    fn mp4_cover_ignores_covr_text_inside_free_box() {
        // A bare "covr" byte sequence in a free box is not a cover.
        let mut v = bx(b"ftyp", b"isom\0\0\0\0isom");
        v.extend_from_slice(&bx(b"free", b"coverageXXXX"));
        v.extend_from_slice(&data_box(1, b"GARBAGE"));
        assert!(mp4_cover(&v).is_none());
    }

    // ---- RC-7: bounded duration lookup (video-preview OOM fix) ----

    fn synth_mvhd(timescale: u32, duration: u32) -> Vec<u8> {
        // mvhd v0 body: version/flags + ctime + mtime + timescale + duration
        let mut body = vec![0u8; 12];
        body.extend_from_slice(&timescale.to_be_bytes());
        body.extend_from_slice(&duration.to_be_bytes());
        bx(b"mvhd", &body)
    }

    #[test]
    fn mp4_duration_reads_mvhd_from_whole_buffer() {
        let mut v = bx(b"ftyp", b"isom\0\0\0\0isom");
        v.extend_from_slice(&bx(b"moov", &synth_mvhd(1000, 42_000)));
        assert_eq!(mp4_duration(&v), Some(42.0));
    }

    #[test]
    fn mp4_duration_from_moov_body_skips_box_header() {
        // Windowed callers hand over the moov BODY (its 8-byte header is
        // consumed before the bounded read); mvhd must still be found.
        let moov_body = synth_mvhd(90_000, 180_000);
        assert_eq!(mp4_duration_from_moov_body(&moov_body), Some(2.0));
    }

    #[test]
    fn mp4_duration_none_without_moov() {
        let v = bx(b"ftyp", b"isom\0\0\0\0isom");
        assert_eq!(mp4_duration(&v), None);
    }
}
