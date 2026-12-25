//! Small shared binary/number helpers used by every format parser.

use crate::MetaEntry;

/// Build a [`MetaEntry`] with the given label and string value.
pub(crate) fn entry(label: &str, value: String) -> MetaEntry {
    MetaEntry {
        label: label.to_string(),
        value,
    }
}

/// Big-endian unsigned 16-bit read at byte offset `off` (no bounds check —
/// callers must ensure the slice is long enough).
pub(crate) fn be_u16(b: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([b[off], b[off + 1]])
}

/// Big-endian unsigned 32-bit read at byte offset `off` (no bounds check).
pub(crate) fn be_u32(b: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// Big-endian unsigned 64-bit read at byte offset `off` (no bounds check).
pub(crate) fn be_u64(b: &[u8], off: usize) -> u64 {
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

/// Little-endian unsigned 16-bit read at byte offset `off` (no bounds check).
pub(crate) fn le_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

/// Little-endian unsigned 32-bit read at byte offset `off` (no bounds check).
pub(crate) fn le_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// Little-endian unsigned 64-bit read at byte offset `off` (no bounds check).
pub(crate) fn le_u64(b: &[u8], off: usize) -> u64 {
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

/// Decode a byte slice as UTF-8 text, trimming trailing NUL padding and
/// surrounding whitespace (container string fields are often NUL-padded).
pub(crate) fn ascii(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).trim().to_string()
}

/// Format seconds as `H:MM:SS` (or `M:SS` under an hour).
pub(crate) fn fmt_duration(seconds: f64) -> String {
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

/// Parse a duration string of the shape `fmt_duration` emits (`H:MM:SS`,
/// or `M:SS` under an hour; a bare number is accepted too) into seconds.
/// `None` on anything unparseable — best-effort, like the rest of the crate.
pub fn parse_duration_secs(value: &str) -> Option<f64> {
    let nums: Vec<f64> = value
        .split(':')
        .filter_map(|p| p.trim().parse().ok())
        .collect();
    match nums.len() {
        3 => Some(nums[0] * 3600.0 + nums[1] * 60.0 + nums[2]),
        2 => Some(nums[0] * 60.0 + nums[1]),
        1 => Some(nums[0]),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_duration_secs_inverts_fmt_duration() {
        // Every shape `fmt_duration` can emit must parse back to the same
        // (rounded) seconds — the format and its inverse live together so
        // they cannot drift apart silently.
        for secs in [0.0, 9.0, 59.0, 60.0, 61.0, 3599.0, 3600.0, 3723.0, 86_399.0] {
            let formatted = fmt_duration(secs);
            let parsed = parse_duration_secs(&formatted);
            assert!(
                (parsed.unwrap_or(f64::NAN) - secs).abs() < 0.01,
                "{secs} -> {formatted:?} -> {parsed:?}"
            );
        }
    }

    #[test]
    fn parse_duration_secs_shapes_and_garbage() {
        assert_eq!(parse_duration_secs("0:10"), Some(10.0));
        assert_eq!(parse_duration_secs("1:02:03"), Some(3723.0));
        assert_eq!(parse_duration_secs("42"), Some(42.0));
        assert_eq!(parse_duration_secs(""), None);
        assert_eq!(parse_duration_secs("abc"), None);
        assert_eq!(parse_duration_secs("1:2:3:4"), None);
    }
}
