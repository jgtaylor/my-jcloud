//! ID3v2 (text frames, USLT lyrics, APIC cover art) and ID3v1 for MP3.

use crate::{MetaEntry, util::*};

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
            let body = if enc == 1 && raw.len() >= 2 {
                &raw[2..]
            } else {
                raw
            };
            let mut chars = Vec::with_capacity(body.len() / 2);
            let mut offset = 0;
            while offset + 1 < body.len() {
                let code_unit = if enc == 1 {
                    u16::from_le_bytes([body[offset], body[offset + 1]])
                } else {
                    be_u16(body, offset)
                };
                if code_unit == 0 {
                    break;
                }
                chars.push(char::from_u32(code_unit as u32).unwrap_or('\u{fffd}'));
                offset += 2;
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
    let mut offset = start;
    if enc == 1 || enc == 2 {
        while offset + 1 < payload.len() {
            if payload[offset] == 0 && payload[offset + 1] == 0 {
                return offset + 2;
            }
            offset += 2;
        }
    } else {
        while offset < payload.len() {
            if payload[offset] == 0 {
                return offset + 1;
            }
            offset += 1;
        }
    }
    payload.len()
}

/// Strip an ID3v2 unsynchronisation stream (`FF 00` → `FF`).
fn desync(input: Vec<u8>) -> Vec<u8> {
    let mut clean = Vec::with_capacity(input.len());
    let mut offset = 0;
    while offset < input.len() {
        if offset + 1 < input.len() && input[offset] == 0xFF && input[offset + 1] == 0x00 {
            clean.push(0xFF);
            offset += 2;
        } else {
            clean.push(input[offset]);
            offset += 1;
        }
    }
    clean
}

/// Parse ID3v2 text/comment/URL/picture frames. Returns `(entries, cover)`.
pub(crate) fn id3v2_parse(data: &[u8]) -> (Vec<MetaEntry>, Option<(String, Vec<u8>)>) {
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
                String::from_utf8_lossy(&data[pos..pos + 4])
                    .trim_matches('\0')
                    .to_string(),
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
        if id.is_empty() || frame_size == 0 {
            // Empty or zero-length frames carry nothing; skip past the
            // header rather than aborting the rest of the tag.
            pos += header_len;
            continue;
        }
        if pos + header_len + frame_size > data.len() {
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
                let lyrics = decode_id3_text(&payload[lyrics_start.min(payload.len())..], enc);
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
                let label = if desc.is_empty() {
                    "Link".to_string()
                } else {
                    desc
                };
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
                let mut mime_end = 1;
                while mime_end < payload.len() && payload[mime_end] != 0 {
                    mime_end += 1;
                }
                let mime = String::from_utf8_lossy(&payload[1..mime_end]).to_string();
                let utf16 = enc == 1 || enc == 2;
                let mut img_start = payload.len() + 1;
                if utf16 {
                    // Scan the description in 2-byte units (its own
                    // alignment): a 00 00 unit terminates it.
                    let mut desc_pos = mime_end + 2; // past the MIME terminator + picture type
                    while desc_pos + 1 < payload.len() {
                        if payload[desc_pos] == 0 && payload[desc_pos + 1] == 0 {
                            img_start = desc_pos + 2;
                            break;
                        }
                        desc_pos += 2;
                    }
                } else {
                    let mut desc_pos = mime_end + 2;
                    while desc_pos < payload.len() {
                        if payload[desc_pos] == 0 {
                            img_start = desc_pos + 1;
                            break;
                        }
                        desc_pos += 1;
                    }
                }
                if img_start <= payload.len() {
                    let img = payload[img_start..].to_vec();
                    if !img.is_empty() {
                        cover = Some((
                            if mime.is_empty() {
                                "image/jpeg".to_string()
                            } else {
                                mime
                            },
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
    "Blues",
    "Classic Rock",
    "Country",
    "Dance",
    "Disco",
    "Funk",
    "Grunge",
    "Hip-Hop",
    "Jazz",
    "Metal",
    "New Age",
    "Oldies",
    "Other",
    "Pop",
    "R&B",
    "Rap",
    "Reggae",
    "Rock",
    "Techno",
    "Industrial",
    "Alternative",
    "Ska",
    "Death Metal",
    "Pranks",
    "Soundtrack",
    "Euro-Techno",
    "Ambient",
    "Trip-Hop",
    "Vocal",
    "Jazz+Funk",
    "Fusion",
    "Trance",
    "Classical",
    "Instrumental",
    "Acid",
    "House",
    "Game",
    "Sound Clip",
    "Gospel",
    "Noise",
    "AlternRock",
    "Bass",
    "Soul",
    "Punk",
    "Space",
    "Meditative",
    "Instrumental Pop",
    "Instrumental Rock",
    "Ethnic",
    "Gothic",
    "Darkwave",
    "Techno-Industrial",
    "Electronic",
    "Pop-Folk",
    "Eurodance",
    "Dream",
    "Southern Rock",
    "Comedy",
    "Cult",
    "Gangsta",
    "Top 40",
    "Christian Rap",
    "Pop/Funk",
    "Jungle",
    "Native American",
    "Cabaret",
    "New Wave",
    "Psychadelic",
    "Rave",
    "Showtunes",
    "Trailer",
    "Lo-Fi",
    "Tribal",
    "Acid Punk",
    "Acid Jazz",
    "Polka",
    "Retro",
    "Musical",
    "Rock & Roll",
    "Hard Rock",
    "Folk",
    "Folk-Rock",
    "National Folk",
    "Swing",
    "Fast Fusion",
    "Bebop",
    "Latin",
    "Revival",
    "Celtic",
    "Bluegrass",
    "Avantgarde",
    "Gothic Rock",
    "Progressive Rock",
    "Psychedelic Rock",
    "Symphonic Rock",
    "Slow Rock",
    "Big Band",
    "Chorus",
    "Easy Listening",
    "Acoustic",
    "Humour",
    "Speech",
    "Chanson",
    "Opera",
    "Chamber Music",
    "Sonata",
    "Symphony",
    "Booty Bass",
    "Primus",
    "Porn Groove",
    "Satire",
    "Slow Jam",
    "Club",
    "Tango",
    "Samba",
    "Folklore",
    "Ballad",
    "Power Ballad",
    "Rhythmic Soul",
    "Freestyle",
    "Duet",
    "Punk Rock",
    "Drum Solo",
    "A cappella",
    "Euro-House",
    "Dance Hall",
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

/// Extract ID3 metadata from an MP3 file: ID3v2 tags first, then the legacy
/// ID3v1 tag at the end of the file. Best-effort.
pub(crate) fn mp3_meta(data: &[u8]) -> Vec<MetaEntry> {
    let (mut out, _cover) = id3v2_parse(data);
    if out.is_empty() {
        out = id3v1_parse(data);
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
    fn id3v2_zero_size_frame_does_not_abort_tag() {
        // A zero-length frame between valid ones must be skipped, not end
        // the parse (previously the first bad frame discarded the rest).
        fn text_frame(id: &[u8], text: &str) -> Vec<u8> {
            let mut f = id.to_vec();
            f.extend_from_slice(&((text.len() + 2) as u32).to_be_bytes());
            f.extend_from_slice(&[0, 0]);
            f.push(0);
            f.extend_from_slice(text.as_bytes());
            f.push(0);
            f
        }
        let mut frames = text_frame(b"TIT2", "Before Zero");
        frames.extend_from_slice(b"XXXX"); // zero-length frame
        frames.extend_from_slice(&0u32.to_be_bytes());
        frames.extend_from_slice(&[0, 0]);
        frames.extend_from_slice(&text_frame(b"TPE1", "After Zero"));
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
        assert_eq!(map["Title"], "Before Zero");
        assert_eq!(map["Artist"], "After Zero");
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
        assert_eq!(
            bytes,
            jpeg.to_vec(),
            "extracted image starts at the JPEG magic"
        );
    }
}
