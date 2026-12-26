//! Matroska/WebM (EBML): element walk, Info/Tracks parsing, title tags.

use crate::{MetaEntry, audio::label_for_comment, util::*};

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
    /// `Segment` — the top-level element holding everything else.
    pub(super) const SEGMENT: u64 = 0x18538067;
    /// `Info` — duration, timestamp scale, title and muxer info.
    pub(super) const INFO: u64 = 0x1549A966;
    /// `TimestampScale` — nanoseconds per TimestampScale tick (default 1e6,
    /// i.e. 1 ns).
    pub(super) const TIMESTAMP_SCALE: u64 = 0x2AD7B1;
    /// `Duration` — float, measured in TimestampScale ticks.
    pub(super) const DURATION: u64 = 0x4489;
    /// `Title` — the container's title tag.
    pub(super) const TITLE: u64 = 0x7BA9;
    /// `MuxingApp` — name of the tool that muxed the file.
    pub(super) const MUXING_APP: u64 = 0x4D80;
    /// `WritingApp` — name of the library/application that wrote it.
    pub(super) const WRITING_APP: u64 = 0x5741;
    /// `Tracks` — the track layout container.
    pub(super) const TRACKS: u64 = 0x1654AE6B;
    /// `TrackEntry` — one track (video, audio or subtitle).
    pub(super) const TRACKENTRY: u64 = 0xAE;
    /// `TrackType` — 1 video, 2 audio, 3 complex, 17 subtitle …
    pub(super) const TRACK_TYPE: u64 = 0x83;
    /// `CodecID` — the muxer's codec identifier (e.g. `V_VP8`, `A_VORBIS`).
    pub(super) const CODEC_ID: u64 = 0x86;
    /// `CodecName` — human-readable codec description.
    pub(super) const CODEC_NAME: u64 = 0x258688;
    /// `DefaultDuration` — nominal duration per frame, in nanoseconds.
    pub(super) const DEFAULT_DURATION: u64 = 0x23E383;
    /// `Video` — video-track properties container.
    pub(super) const VIDEO: u64 = 0xE0;
    /// `PixelWidth` — video frame width in pixels.
    pub(super) const PIXEL_WIDTH: u64 = 0xB0;
    /// `PixelHeight` — video frame height in pixels.
    pub(super) const PIXEL_HEIGHT: u64 = 0xBA;
    /// `Tags` — the tag container mkvmerge writes; some tools emit the
    /// alternate ID below instead.
    pub(super) const TAGS: u64 = 0x1254C367;
    /// `Tags` (alternate element ID seen in older/other muxers).
    pub(super) const TAGS_ALT: u64 = 0x1254C66B;
    /// `Tag` — one tagged target inside the tag container.
    pub(super) const TAG: u64 = 0x7373;
    /// `SimpleTag` — a name/value pair inside a tag.
    pub(super) const SIMPLETAG: u64 = 0x67C8;
    /// `TagName` — the tag's name (e.g. `TITLE`).
    pub(super) const TAG_NAME: u64 = 0x45A3;
    /// `TagString` — the tag's UTF-8 value.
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

/// Bounded duration lookup over an EBML head window (RC-7): scans for the
/// `Duration` element (id 0x4489, 8-byte float) and an optional
/// `TimestampScale` (id 0x2AD7B1) instead of walking the whole document —
/// the video-preview path must not slurp a multi-GB Matroska file just for
/// the seek point. `seconds = ticks * scale / 1e9` (same formula as
/// [`ebml_meta`]); `None` when the window carries no usable Duration
/// (live/misordered muxes) — callers fall back to a default seek.
pub(crate) fn ebml_duration(head: &[u8]) -> Option<f64> {
    let mut ticks: Option<f64> = None;
    let mut scale: Option<f64> = None;
    let mut i = 0;
    while i + 2 < head.len() {
        // Duration: id [0x44 0x89], size VINT 0x88 (8 bytes), 8-byte float.
        if head[i] == 0x44 && head[i + 1] == 0x89 && i + 11 <= head.len() && head[i + 2] == 0x88 {
            let mut b = [0u8; 8];
            b.copy_from_slice(&head[i + 3..i + 11]);
            ticks = Some(f64::from_bits(u64::from_be_bytes(b)));
            i += 11;
            continue;
        }
        // TimestampScale: id [0x2A 0xD7 0xB1], size VINT (1..=8 bytes), BE int.
        if head[i] == 0x2A && head[i + 1] == 0xD7 && head[i + 2] == 0xB1 && i + 4 <= head.len() {
            let size_byte = head[i + 3];
            if (0x80..=0x8F).contains(&size_byte) {
                let len = (size_byte & 0x7F) as usize;
                if (1..=8).contains(&len) && i + 4 + len <= head.len() {
                    let mut b = [0u8; 8];
                    b[8 - len..].copy_from_slice(&head[i + 4..i + 4 + len]);
                    scale = Some(u64::from_be_bytes(b) as f64);
                    i += 4 + len;
                    continue;
                }
            }
        }
        i += 1;
    }
    let ticks = ticks?;
    let seconds = ticks * scale.unwrap_or(1_000_000.0) / 1e9;
    (seconds.is_finite() && seconds > 0.0).then_some(seconds)
}

/// Walk an EBML/Matroska/WebM document and extract metadata: duration,
/// title, muxer info, track codec names and video dimensions, plus any
/// `SimpleTag` name/value pairs. Best-effort — unparseable files yield an
/// empty vec.
pub(crate) fn ebml_meta(data: &[u8]) -> Vec<MetaEntry> {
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
    ebml_children(data, |id, body| match id {
        mkv::SEGMENT => scan_segment(body),
        mkv::INFO | mkv::TRACKS | mkv::TAGS | mkv::TAGS_ALT => scan_segment(body),
        _ => {}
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
    let has_title_tag = tags.iter().any(|(n, _)| n.eq_ignore_ascii_case("TITLE"));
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn map_of(entries: Vec<MetaEntry>) -> HashMap<String, String> {
        entries.into_iter().map(|e| (e.label, e.value)).collect()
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
        el(
            &mut info,
            &id_be(mkv::TIMESTAMP_SCALE, 3),
            &1_000_000u64.to_be_bytes(),
        );
        el(
            &mut info,
            &id_be(mkv::DURATION, 2),
            &9_000.0f64.to_be_bytes(),
        );

        // Tracks: one video (VP9, 848×480, 25 fps) and one audio (E-AC-3).
        let mut tracks = Vec::new();
        let mut te = Vec::new();
        el(&mut te, &id_be(mkv::TRACK_TYPE, 1), &[1]);
        el(&mut te, &id_be(mkv::CODEC_ID, 1), b"V_VP9");
        el(&mut te, &id_be(mkv::CODEC_NAME, 3), b"VP9");
        el(
            &mut te,
            &id_be(mkv::DEFAULT_DURATION, 3),
            &40_000_000u64.to_be_bytes(),
        );
        let mut vid = Vec::new();
        el(&mut vid, &id_be(mkv::PIXEL_WIDTH, 1), &848u64.to_be_bytes());
        el(
            &mut vid,
            &id_be(mkv::PIXEL_HEIGHT, 1),
            &480u64.to_be_bytes(),
        );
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
            vec![
                0x20 | (n >> 16) as u8,
                ((n >> 8) & 0xFF) as u8,
                (n & 0xFF) as u8,
            ]
        }
    }

    // ---- RC-7: bounded (head-window) duration scan ----

    #[test]
    fn ebml_duration_scans_head_window_default_scale() {
        // Duration (id 0x4489, size VINT 0x88 = 8 bytes, 8-byte float) in
        // TimestampScale ticks; without a TimestampScale element the scale
        // defaults to 1e6 ns/tick: 5000 ticks -> 5.0 s.
        let mut buf = vec![0x44, 0x89, 0x88];
        buf.extend_from_slice(&5000.0f64.to_bits().to_be_bytes());
        assert_eq!(ebml_duration(&buf), Some(5.0));
    }

    #[test]
    fn ebml_duration_honours_timestamp_scale() {
        // Duration 7 ticks with TimestampScale (id 0x2AD7B1) = 1e9 ns/tick
        // -> 7.0 s.
        let mut buf = vec![0x44, 0x89, 0x88];
        buf.extend_from_slice(&7.0f64.to_bits().to_be_bytes());
        buf.extend_from_slice(&[0x2A, 0xD7, 0xB1, 0x84]); // size VINT 0x84 = 4 bytes
        buf.extend_from_slice(&1_000_000_000u32.to_be_bytes());
        assert_eq!(ebml_duration(&buf), Some(7.0));
    }

    #[test]
    fn ebml_duration_none_without_duration_element() {
        let buf = b"some ebml bytes without a duration element".to_vec();
        assert_eq!(ebml_duration(&buf), None);
    }
}
