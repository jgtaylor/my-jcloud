//! ISO BMFF (MP4/M4A/MOV): box walk, duration, track info, iTunes tags,
//! covr cover art.

use crate::MetaEntry;
use crate::util::*;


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

pub(crate) fn mp4_meta(data: &[u8]) -> Vec<MetaEntry> {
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

pub(crate) fn mp4_cover(data: &[u8]) -> Option<(String, Vec<u8>)> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn map_of(entries: Vec<MetaEntry>) -> HashMap<String, String> {
        entries.into_iter().map(|e| (e.label, e.value)).collect()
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

}
