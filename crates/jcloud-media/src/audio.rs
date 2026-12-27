//! Lossless/compressed-audio comments: FLAC (STREAMINFO, VORBIS_COMMENT,
//! PICTURE), Ogg (Vorbis + OpusTags), RIFF/WAVE (INFO + BEXT chunks).

use crate::{MetaEntry, util::*};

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
    vendor = String::from_utf8_lossy(&payload[4..4 + vendor_len])
        .trim()
        .to_string();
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

/// Map a Vorbis/Opus comment key to a human-readable label: known keys use
/// the curated table, unknown keys get their first letter uppercased.
pub(crate) fn label_for_comment(key: &str) -> String {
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

/// Decode one FLAC metadata-block header: `(last, block type, length)`.
/// The 32-bit header is last(1) | type(7) | length(24, big-endian).
fn flac_block_header(header: u32) -> (bool, u8, usize) {
    (
        header >> 31 & 1 != 0,
        (header >> 24 & 0x7f) as u8,
        ((header >> 16 & 0xff) as usize) << 16
            | ((header >> 8 & 0xff) as usize) << 8
            | (header & 0xff) as usize,
    )
}

/// Extract metadata from a FLAC file: STREAMINFO dimensions/sample rate,
/// VORBIS_COMMENT tags and the first embedded PICTURE. Best-effort.
pub(crate) fn flac_meta(data: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    if data.len() < 4 || &data[0..4] != b"fLaC" {
        return out;
    }
    let mut pos = 4;
    while pos + 4 <= data.len() {
        let (last, btype, len) = flac_block_header(be_u32(data, pos));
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
        if last {
            break;
        }
    }
    out
}

/// Extract the first embedded cover image from a FLAC PICTURE block as
/// `(mime type, bytes)`, or `None` when the file carries no picture.
pub(crate) fn flac_picture(data: &[u8]) -> Option<(String, Vec<u8>)> {
    if data.len() < 4 || &data[0..4] != b"fLaC" {
        return None;
    }
    let mut pos = 4;
    while pos + 4 <= data.len() {
        let (last, btype, len) = flac_block_header(be_u32(data, pos));
        pos += 4;
        if pos + len > data.len() {
            break;
        }
        let payload = &data[pos..pos + len];
        if btype == 6 && len > 8 {
            // PICTURE: type u32, mime len u32 + mime, desc len u32 + desc,
            // width/height/depth 3×u32, data len u32 + data.
            let mut offset = 4; // picture type
            if offset + 4 > len {
                break;
            }
            let mime_len = be_u32(payload, offset) as usize;
            offset += 4;
            if offset + mime_len + 4 > len {
                break;
            }
            let mime = String::from_utf8_lossy(&payload[offset..offset + mime_len]).to_string();
            offset += mime_len;
            let desc_len = be_u32(payload, offset) as usize;
            offset += 4 + desc_len + 12; // width/height/depth
            if offset + 4 > len {
                break;
            }
            let img_len = be_u32(payload, offset) as usize;
            offset += 4;
            if img_len > 0 && offset + img_len <= len {
                return Some((
                    if mime.is_empty() {
                        "image/jpeg".into()
                    } else {
                        mime
                    },
                    payload[offset..offset + img_len].to_vec(),
                ));
            }
        }
        pos += len;
        if last {
            break;
        }
    }
    None
}

/// Extract metadata from an Ogg container: Vorbis comment headers or Opus
/// `OpusTags`, depending on the first page's codec identification.
/// Best-effort.
pub(crate) fn ogg_meta(data: &[u8]) -> Vec<MetaEntry> {
    let mut out = Vec::new();
    // (sample rate, channels) plus the Opus pre-skip, when present: Ogg
    // granule positions count from the stream start including pre-skip.
    let mut samples: Option<(u32, u8)> = None;
    let mut pre_skip: u64 = 0;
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
                    // Identification header: magic(7), version(4),
                    // channels(1), sample rate(4).
                    let ch = packet[11];
                    let sr = le_u32(packet, 12);
                    samples = Some((sr, ch));
                } else if packet.starts_with(b"\x03vorbis") && packet.len() > 7 {
                    let (vendor, comments) = vorbis_comment(&packet[7..]);
                    if !vendor.is_empty() {
                        out.push(entry("Vendor", vendor));
                    }
                    push_comments(&mut out, comments);
                } else if packet.starts_with(b"OpusHead") && packet.len() >= 16 {
                    // Head: magic(8), version(1), channels(1),
                    // pre-skip(2), input sample rate(4).
                    let ch = packet[9];
                    pre_skip = le_u16(packet, 10) as u64;
                    samples = Some((le_u32(packet, 12), ch));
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
            let audible = duration_granule.saturating_sub(pre_skip);
            fmt.push_str(&format!(" · {}", fmt_duration(audible as f64 / sr as f64)));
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

/// Extract metadata from a RIFF/WAVE file: the INFO chunk's text subchunks
/// (IART/INAM/ICRD/…) and the BEXT broadcast-audio extension. Best-effort.
pub(crate) fn riff_meta(data: &[u8]) -> Vec<MetaEntry> {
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
                    let mut offset = 4;
                    while offset + 8 <= len {
                        let sub_id = ascii(&payload[offset..offset + 4]);
                        let sub_len = le_u32(payload, offset + 4) as usize;
                        offset += 8;
                        if offset + sub_len > len {
                            break;
                        }
                        let value = ascii(&payload[offset..offset + sub_len]);
                        offset += sub_len + (sub_len % 2);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn map_of(entries: Vec<MetaEntry>) -> HashMap<String, String> {
        entries.into_iter().map(|e| (e.label, e.value)).collect()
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

    fn ogg_page(serial: u32, granule: u64, packet: &[u8]) -> Vec<u8> {
        // One-page Ogg stream: 27-byte fixed header (nseg at 26), then the
        // segment table, then the packet, split into <=255-byte segments.
        let mut segs: Vec<u8> = Vec::new();
        let mut rest = packet;
        loop {
            let n = rest.len().min(255);
            segs.push(n as u8);
            rest = &rest[n..];
            if n < 255 {
                break;
            }
        }
        let mut p = Vec::new();
        p.extend_from_slice(b"OggS");
        p.push(0); // version
        p.push(2); // header_type (continued)
        p.extend_from_slice(&granule.to_le_bytes());
        p.extend_from_slice(&serial.to_le_bytes());
        p.extend_from_slice(&0u32.to_le_bytes()); // unused padding field
        p.extend_from_slice(&0u32.to_le_bytes()); // crc (unused)
        p.push(segs.len() as u8);
        p.extend_from_slice(&segs);
        p.extend_from_slice(packet);
        p
    }

    #[test]
    fn ogg_vorbis_channels_from_ident_header() {
        // Stereo identification header: channels at offset 11, rate at 12.
        let mut pkt = Vec::new();
        pkt.extend_from_slice(b"\x01vorbis");
        pkt.extend_from_slice(&0u32.to_le_bytes());
        pkt.push(2);
        pkt.extend_from_slice(&48_000u32.to_le_bytes());
        pkt.extend_from_slice(&[0u8; 12]); // bitrate fields
        pkt.push(0xB8);
        pkt.push(1);
        let map = map_of(ogg_meta(&ogg_page(1, 48_000, &pkt)));
        assert!(map["Format"].contains("48000 Hz"), "{}", map["Format"]);
        assert!(map["Format"].contains("2 ch"), "{}", map["Format"]);
        assert!(map["Format"].contains("0:01"), "{}", map["Format"]);
    }

    #[test]
    fn ogg_opus_uses_input_sample_rate() {
        // OpusHead: channels=2, pre-skip=312, input sample rate=48000.
        // Granule 48000 must report 1 second, not 280 s at 312 Hz.
        let mut pkt = Vec::new();
        pkt.extend_from_slice(b"OpusHead");
        pkt.push(1);
        pkt.push(2);
        pkt.extend_from_slice(&312u16.to_le_bytes());
        pkt.extend_from_slice(&48_000u32.to_le_bytes());
        let map = map_of(ogg_meta(&ogg_page(1, 48_000, &pkt)));
        assert!(map["Format"].contains("48000 Hz"), "{}", map["Format"]);
        assert_eq!(map["Format"], "Ogg · 48000 Hz · 2 ch · 0:01");
    }
}
