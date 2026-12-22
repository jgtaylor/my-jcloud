# Audit — `crates/jcloud-media`

> **Status:** REVIEW — frozen snapshot (2026-12-22). Do not edit;
> fixes are tracked in `docs/planning/` and `docs/STATUS.md`.

**Date:** 2026-12-22 · **Scope:** `crates/jcloud-media` (2,442 lines across
`lib.rs`, `audio.rs`, `ebml.rs`, `exif.rs`, `id3.rs`, `mp4.rs`, `util.rs`)
**Method:** Manual line-by-line review, then empirical verification through
the public API (`gather` / `cover_art` / `media_kind`) against hand-built
fixtures, real files generated with ffmpeg 7 (`opus_test.opus`,
`ogg_test.ogg`, `with_cover.m4a`), a truncation sweep (1,977 prefixes) and
a deterministic mutation fuzz (2,800 cases). `cargo test -p jcloud-media`
(12 tests, all passing) and `cargo clippy -p jcloud-media --all-targets
-- -D warnings` (clean) were run before probing.

## Verdict

The crate is clean in the ways that matter most for a parser: zero `unsafe`,
no `unwrap()`/`expect()` in production code, checked bounds in nearly every
walker, and a single public API. It fails, however, on the contract its own
reference doc claims: **"Nothing in the request path can panic on hostile
or truncated metadata"** (`docs/reference/MEDIA_CRATE.md`) is false — one
JPEG truncation class panics on every truncated prefix past a boundary,
and MP4 metadata/cover-art extraction is **non-functional on real files**:
`gather()` on a real ffmpeg-built M4A returned only `Container` +
`Duration` (no Title/Artist/Encoder, no Video/Audio tracks), and
`cover_art()` returned `None` for a file carrying a well-formed `covr`
box. The existing 12 tests pass because their MP4/EXIF fixtures use
nesting and `data`-box layouts real encoders never produce (MP4 test has
no `ilst` level and no `trak` at all; the `data` box is built with one
4-byte field instead of the spec's two).

## What's genuinely good

- Zero `unsafe`; production code has no `unwrap`/`expect`/`panic!` (only
  `unwrap()` in two `#[cfg(test)]` modules and `expect` in test code).
- `util.rs` helpers are intentionally unchecked but every caller bounds-checks
  first — the pattern works: 1,977 truncation prefixes + 2,800 mutations
  produced panics at only two sites, both in `exif.rs` (`find_exif_app1`,
  below). No arithmetic overflow class was found (verified by reading).
- FLAC, RIFF, EBML, Ogg-page, ID3v2/v1 parsing are genuinely well-guarded,
  including two real-world regressions already fixed and covered by
  tests (SHORT dtype reading, UTF-16 COMM/APIC description alignment).
- `ebml` VINT/size handling is spec-correct and tested (unknown-size
  `0xFF` / `0x7F 0xFF` encodings).
- `gather` / `cover_art` are best-effort end to end — every malformed
  structure degrades to fewer entries, never an error type the caller
  must handle.

## Security (panic / DoS)

### 1. 🟠 `find_exif_app1` panics on truncated JPEG APP1 — `src/exif.rs:237–238`

Both indexing expressions assume the whole segment is present:

```rust
if marker == 0xE1 && len >= 8 && data[i + 4..i + 10] == *b"Exif\0\0" {
    return Some(data[i + 10..i + 2 + len].to_vec());
}
```

`len` is the segment's own length claim; nothing checks `i + 10 <=
data.len()` or `i + 2 + len <= data.len()`. Two verified triggers:

- `FF D8 FF E1 00 08 'E' 'x'` (8 bytes) → panic at `:237`
  (`range end index 12 out of range for slice of length 8`).
- `FF D8 FF E1 00 64 'Exif\0\0'` (12 bytes, length claims 100) →
  panic at `:238` (`range end index 104 out of range for slice of length 12`).

The truncation fuzz found 57/1,977 prefixes panicking, all at these two
lines, and 75/2,800 mutations likewise. `gather()` is called from the
viewer request path, so a crafted thumbnail/metadata request panics the
worker. This is the crate's only confirmed panic class: **all** other
parsers survived both fuzz suites.

**Fix:** require `i + 10 <= data.len()` before the signature test and
clamp with `data[i + 10..(i + 2 + len).min(data.len())]`.

### 2. 🟠 `ifd_value` reads SHORT from short buffers — `src/exif.rs:41–49, 75–78`

Orientation (`0x0112`) and ISO (`0x8827`) call `le_u16`/`be_u16` on `raw`
without checking `raw.len() >= 2`. `raw` is `tiff[ptr..ptr + total]` where
`total` comes from the entry's declared type/count — a hostile TIFF can
declare Orientation as `BYTE` (dtype 1) count 1, making `raw.len() == 1`
and panicking in `util.rs:34` (`index out of bounds: the len is 1 but the
index is 1`). Verified with a hand-built little-endian TIFF. The fuzz did
not generate this case (it needs a valid IFD skeleton), so this is a
second, independent panic class.

**Fix:** guard by dtype (`raw.len() < 2` → `None`), or route these tags
through the same width-aware branch as the generic `dtype 3 | 4` case
below them.

### 3. 🟡 Minor

- `find_exif_app1` keeps scanning past the start-of-scan marker `0xDA`;
  compressed data can contain `0xFF 0xE1` and a false `Exif\0\0` hit.
  Acceptable best-effort, but stop at `0xDA`/`0xD9` for correctness.
- `exif.rs:57–58` date arm `.replace(':', "")` is **dead code**: the
  `dtype == 2` early return at `:37` fires first for every date tag, so
  dates render verbatim (the test asserts this). Harmless, but the arm
  and comment misstate behavior.

## Correctness

### 4. 🔴 MP4: `ilst` never descended — all iTunes tags dropped on real files — `src/mp4.rs:207–243`

`meta_ilst` handles a `meta` box by skipping the `hdlr` child and calling
`inner_items` on the remainder — which begins at the `ilst` header.
`inner_items` only acts on boxes whose type is an iTunes label
(`©nam`, `©ART`, …), so the whole `ilst` container is treated as one
unknown box and skipped. Real encoders always nest
`udta` → `meta` → `ilst` → `©nam`; the unit-test fixture puts `©nam`
directly under `meta`, masking the bug. Verified: `gather()` on a real
ffmpeg M4A with title/artist/encoder returned only `Container` and
`Duration`.

**Fix:** when `inner_items` meets an `ilst` box, recurse into its
children; equivalently, descend `meta` → `ilst` before scanning labels.

### 5. 🔴 MP4: track info never found on real files — `src/mp4.rs:109–204`

`trak_info` scans only direct children of `trak` for `hdlr` and `stsd`.
Real files nest both: `trak` → `mdia` → `hdlr` / `minf` → `stbl` →
`stsd`. Both stay unset, the function returns empty at the handler
match, and Video/Audio entries are lost entirely — even though the
`tkhd` width/height fallback it implements (correct offsets at
`:136–137`) would have produced dimensions. Verified on the same real
M4A: no track entries. The test fixture contains no `trak` at all.

**Fix:** recurse `trak` → `mdia` → (`hdlr`, `minf` → `stbl` → `stsd`),
or collect `hdlr`/`stsd` from any nesting depth while keeping the
`tkhd` fallback.

### 6. 🔴 `mp4_cover` is broken three ways — `src/mp4.rs:287–330`

Verified against a real ffmpeg M4A carrying a `covr` box (and a
well-formed hand-built fixture): `cover_art` returns `None` for every
well-formed file. And on a byte pattern shaped the way the code expects,
it returns a false positive.

1. **Start pointer off by four.** `idx` is the first byte of the `covr`
   type; the following box header starts at `idx + 4`, but the code
   uses `start = idx + 4 + 4` (`:290`). It then reads `"data"` as the
   next box size and the type field as its type — never matching.
2. **`item_size = be_u32(data, idx)` (`:294`) reads the ASCII `covr`
   bytes as a size** (`0x636f7672`). The resulting `item_end` is
   clamped by `.min(data.len())`, so it "works" only by accident.
3. **MIME and payload offsets.** `mime` maps `data[dstart]` — the
   *first byte* of the 4-byte type field, which is `0` for every
   standard type (13 = JPEG, 14 = PNG) — to `"image/png"` / else
   `"image/jpeg"`. A crafted-but-real-shaped file with type 13 was
   reported as `image/png`. The payload `data[dstart + 4..dend]`
   skips only the type and includes the trailing 4-byte locale field,
   so returned image bytes begin with four `0x00` bytes.

The raw `windows(4)` search for `covr` is also not box-aware: `"covr"`
inside a `free` box can be a false anchor once the start offset is
fixed. A correct fix should walk `moov` → `udta` → `meta` → `ilst`
like the (fixed) metadata path and read only structurally valid
`covr` → `data` children.

### 7. 🟡 MP4 `data`-box decoding skips one field too few — `src/mp4.rs:270–278`

`inner_items` slices the value from `dstart + 4`, skipping only the
4-byte type, not the 4-byte locale that follows it in every spec-correct
`data` box. Verified: a spec-layout `©nam` (type 1, locale 0,
`"Probe Title"`) yields `Title = "\0\0\0\0Probe Title"`. Relatedly,
`match items[dstart]` reads only the first byte of the type, so the
UTF-16/`ascii` arm is unreachable for all standard types — UTF-16
values would be decoded as UTF-8 lossy if the `ilst` descent ever worked.
The existing test passes because its `data` box has a single 4-byte
field (invalid per spec but matching the bug).

**Fix:** read the full `u32` type, skip type + locale (8 bytes), decode
type 1 as UTF-16BE (trimming the BOM) and type 0 as UTF-8.

### 8. 🟠 Ogg: Opus sample rate read from the pre-skip field — `src/audio.rs:245–246`

`OpusHead` layout is magic(8), version(1), channels(1), pre_skip(2),
input sample rate(4). The code reads `sr = le_u16(packet, 10)` — the
pre-skip count — and never reads the sample rate at offset 12. A real
ffmpeg Opus file (48 kHz, pre-skip 312) renders `Ogg · 312 Hz · 2 ch ·
5:09` (duration is `granule / 312`, so a 2-second file reports 5:09).
Granule positions are also defined relative to pre-skip; duration
should be `(granule - pre_skip) / input_sr`.

### 9. 🟠 Ogg: Vorbis channel count read from the wrong offset — `src/audio.rs:235`

The `\x01vorbis` identification header is magic(7), version(4),
channels(1), sample rate(4), … — channels = `packet[11]`, sample rate =
`le_u32(packet, 12)`. The code reads `ch = packet[22]`, which is inside
the maximum-bitrate field. A real stereo ffmpeg file renders `1 ch`
(packet[22] happens to be 1 in that header; packet[11] is 2).

### 10. 🟡 EXIF: little-endian rationals are byte-swapped — `src/exif.rs:21–33`

`rational_to_f64` reads numerator and denominator with `be_u32`
unconditionally, but `ifd_value` knows the TIFF byte order (`le`) and
doesn't pass it in. Single-byte-valued rationals accidentally survive
(28/10 → `f/2.8` ✓), but 1200/100 renders `2 mm` instead of `12 mm`
(byte-swapped to 1.76). Affects F-number, exposure, aperture, focal
length, max aperture for every little-endian TIFF (the common case).

**Fix:** take `le: bool` into `rational_to_f64` and read with the
matching accessors.

### 11. 🟡 `media_kind` extension table lags `gather`'s dispatch — `src/lib.rs:57–64`

`gather` handles `mp3`, `ogg`, `mp4`, and `mov`; `media_kind`'s
extension fallback returns `None` for all four (video list omits
`mp4` and `mov`; audio list omits `mp3` and `ogg`, and `application/ogg`
is the only mime-covered Ogg form). When the mime lookup misses, e.g. a
bare `.mp3` via `name` + empty mime, the viewer shows no media UI at
all. This is also a "one question, two answers" drift: the lists should
derive from one source.

### 12. 🟢 Smaller correctness notes

- `ebml_meta` suppresses the `Info` title when any `TITLE` tag exists,
  even if the tag value is the same string — fine, but the suppression
  check runs against the raw name before uppercase mapping; covered by
  `eq_ignore_ascii_case`, no defect.
- `read_ifd` skips entries with `n > 1024` — generous but arbitrary;
  a legitimate tag with >1024 elements (e.g. a large `GPS` coordinate
  array) is dropped. Acceptable given the curated tag set.
- `id3v2_parse` breaks the frame loop on the first zero-size or
  out-of-bounds frame rather than skipping it; trailing garbage frames
  therefore truncate the remaining parse. ID3v2.x tags are usually
  ordered, so low impact.

## Readability

Overall good: functions are small, comments state the *why* (e.g. the
UTF-16 APIC alignment note in `id3.rs`, the STREAMINFO bit-packing in
`audio.rs`), and the `util.rs` "unchecked helpers, callers bound-check"
contract is genuinely honored.

- **Duplicated FLAC metadata-block header decoding.** `flac_meta`
  (`audio.rs:81–133`) and `flac_picture` (`audio.rs:136–184`) repeat
  the identical `last`/`btype`/`len` decode; factor it into one helper
  returning `(last, btype, len)`. Same for the two `while pos + 4 <=`
  walk loops.
- **`mp4_meta` mutates a `Option<Vec<u8>>` `moov` and rebinds `pos`**
  (`:58, :80`) instead of walking the top level and recursing into the
  `moov` slice directly; the copy (see Performance) is a side effect of
  that shape.
- **`inner_items` / `meta_ilst` nesting is hard to follow** because the
  "descend one level, then scan labels" split only makes sense once you
  know the `ilst` level is missing (finding #4). Fixing #4 and #7 will
  largely fix this, too.
- **The `if let ... &&` let-chains are used well** in `exif.rs` and
  `audio.rs`; no readability regressions from edition 2024 syntax.
- Duplicated test helper `map_of` in all five `#[cfg(test)]` modules —
  acceptable isolation, but a shared `tests/common` would trim ~60
  lines. Low priority.

## Performance / optimizations

- **Whole-file reads (documented, known).** `gather`/`cover_art` read
  the entire file into RAM; a 1.1 GB MKV spike is already on record
  ([`docs/reference/MEDIA_CRATE.md`]. Only fixable by header-bounded
  reads — worth keeping as a planning item, not a surprise finding.
- **`dimensions()` clones the entire file.** `exif.rs:324` passes
  `Cursor::new(data.to_vec())` to the `image` crate for a header-only
  read. `Cursor<&[u8]>` implements `Read + Seek`, so `Cursor::new(data)`
  borrows and saves a full-file copy on every JPEG/PNG/WebP/HEIF call.
- **`mp4_meta` copies the whole `moov` box** (`:58`) into a new `Vec`
  before parsing. Parse the slice in place; the top-level walk already
  has the bounds.
- **`find_tiff` (`exif.rs:311`) is a byte-by-byte scan**, while
  `mp4_cover` already uses `windows(4).position(...)`. Use the same
  idiom (or a `memchr`-style search for the first byte).
- **`meta_ilst` / `inner_items` allocate per box** with `to_vec()` and
  `String::from_utf8_lossy` copies — fine at metadata sizes; nothing to
  change until the structural walk is rewritten (findings #4, #6).
- `read_vint_size` recomputes `leading_zeros()` already computed in
  `read_vint` — trivial, skip.

## Suggested fix order

1. `find_exif_app1` bounds checks + `ifd_value` short guard (panic/DoS).
2. MP4 structural rewrite: recurse `moov` → `udta` → `meta` → `ilst`
   → items; `trak` → `mdia` → …; `covr` via the same walk; proper
   `data`-box type/locale decode. Update the MP4 fixture to a real
   ffmpeg-produced file (or byte-identical layout) so the tests stop
   masking nesting bugs.
3. Ogg offsets (Opus sample rate at 12, Vorbis channels at 11).
4. EXIF rational endianness; sync `media_kind` lists with `gather`.
5. `Cursor::new(data)` borrow in `dimensions()`; drop the `moov` copy.

## Test coverage

12 tests, all passing. Coverage is good where it exists (UTF-16 ID3,
SHORT dtype panic regression, EBML VINT), but every MP4 test is built
by hand against the code's assumptions rather than a real encoder's
output, and there is no test for a spec-layout `data` box (type +
locale), for `ilst`, for `trak`, for LE rationals with multi-byte
numerators, for Opus/Vorbis header fields, or for truncated input.
The two panic findings both have simple regression tests (the `P1` /
`P2` probes used for this review). A truncation-sweep test like the one
run here would keep the "no panics" claim honest.

## Artifacts / evidence

Probes and fuzz harnesses used for this review were temporary
(`crates/jcloud-media/tests/probe_*.rs`, deleted before write-up); real
sample files were generated with ffmpeg 7. All findings above were
reproduced through the public API, not by private internals.
