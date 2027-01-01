# `jcloud-media` — the media metadata crate

> **Status:** REFERENCE · edit in place, keep in sync with code.
> **Authoritative for:** the `jcloud-media` workspace crate — public API and format ownership.
> **Last verified:** 2027-01-01 · commit `95f0671` (main; EXIF sync — GPS IFD
> decoding (coordinates merged with N/S/E/W refs, altitude + timestamp), lens
> tags 0xA433–0xA435, `f/` F-number format; §2 module-table exif row updated
> with the three new unit tests).

`crates/jcloud-media/` is a workspace member of the my-jcloud repo. It owns
**all file-format knowledge** for the web viewer's media features: metadata
extraction (EXIF, ID3, FLAC/Ogg/RIFF comments, ISO BMFF tags, EBML tags) and
media-kind classification. It is the sole source of the Details-box metadata
shown on `/files/edit` previews and the source of embedded cover art behind
audio thumbnails.

- **Pure Rust, no ffmpeg, no codec stack.** The external dependencies are
  all workspace members and pure Rust: `image` 0.25 (raster I/O and header
  reads — the server's thumbnail endpoint does the actual resize/encode),
  `heic-rs` (HEIC/HEIF), `xcf` 0.4 (GIMP XCF), `ag-psd` 0.3 (Adobe PSD/PSB),
  `icns` (Apple icon families) and `zip` (Krita containers).
- **Best-effort contract:** unparseable files simply yield no entries; the
  viewer always renders what it got. Nothing in the request path can panic on
  hostile or truncated metadata.
- **Single-binary delivery is unaffected:** the crate links statically into
  `target/release/my-jcloud` like any other dependency of the app.

## 1. Why this crate exists

`src/media.rs` grew to 2,343 lines inside the server crate, mixing format
parsing with nothing else — but it *was* the only module with zero
actix/sqlx dependencies, which made it an obvious extraction candidate:

1. **Separation of concerns.** The server crate (`src/`) keeps HTTP, auth,
   storage, and UI wiring; format knowledge lives behind a small API.
   `files.rs` no longer contains a curated extension table or tag-label maps.
2. **Testability.** The parsers are pure functions over `&[u8]`; the 53 unit
   tests run in-process with hand-built fixtures and no server, database, or
   network. `cargo test -p jcloud-media` is a sub-second feedback loop
   (12 at the §2.6n split; grew with the 2026-12-22 audit fixes, §2.6y).
3. **A seam for the D26 roadmap.** Seek-based/tail-read parsing (the 1.1 GB
   mkv RAM spike), structured metadata results, and a future WASM player all
   land *inside* this crate without touching the app's call sites — the
   public items are deliberately signature-stable (§3).

The split (commit `82475a8`) was mechanical: code moved verbatim into
format-scoped modules, behavior and test counts unchanged (62 total: 12 in the
crate, 50 in the app). The audit fixes (§2.6y) grew it to 22 crate tests
(95 workspace total); the video frame grabber's duration parser
(`parse_duration_secs`, 2026-12-25) grew it to 25 (138 workspace total); the
V5 on-device fixes (`decode_image` DNG-IFD1/IFD0 + bounded HEIC fallback,
`duration_secs` RC-7) grew it to 39 (207 workspace total); the image-format
workstream (XCF `e4897d4`, Batch 1 `8c39ef8`: ICNS/KRA/XBM decoders + the
PNM feature, Batch 2 `621ca83`: PSD composites + the orientation reader)
grew it to 53 (281 workspace total).

## 2. Layout & module responsibilities

```text
crates/jcloud-media/
├── Cargo.toml          # edition 2024, rust-version 1.89; image + heic-rs +
│                       #   xcf + ag-psd + icns + zip (all workspace deps)
└── src/
    ├── lib.rs          # public API + extension dispatch (~786 lines)
    ├── util.rs         # shared binary/number helpers (~129)
    ├── exif.rs         # EXIF/TIFF + image containers + DNG embedded-JPEG
    │                   #   + orientation reader (~816)
    ├── id3.rs          # ID3v2/v1 + MP3 (~756)
    ├── audio.rs        # FLAC / Ogg / RIFF-WAVE comments (~535)
    ├── mp4.rs          # ISO BMFF boxes + iTunes tags (~485)
    ├── ebml.rs         # Matroska/WebM elements (~504)
    ├── xcf.rs          # GIMP XCF visible-layer flatten (~146)
    ├── icns.rs         # Apple .icns largest-entry decode (~52)
    ├── kra.rs          # Krita .kra merged-image extract (~52)
    ├── xbm.rs          # XBM declaration parse (~104)
    └── psd.rs          # Adobe PSD/PSB composite via ag-psd (~62)
```

| Module  | Formats | Key functions | Unit tests |
|---------|---------|---------------|------------|
| `util`  | — | `entry`, `be_u16/u32/u64`, `le_u16/u32/u64`, `ascii`, `fmt_duration`, `parse_duration_secs` | `parse_duration_secs_inverts_fmt_duration`, `parse_duration_secs_shapes_and_garbage` |
| `exif`  | JPEG APP1, PNG eXIf, WebP RIFF-EXIF, raw TIFF, HEIF/AVIF fallback, DNG embedded JPEG, orientation tag, GPS coordinates | `tiff_walk`, `ifd_value`, `exif_label`, `jpeg_meta`, `png_meta`, `webp_meta`, `tiff_meta`, `heif_meta`, `dimensions`, `tiff_embedded_jpeg`, `exif_orientation` | `tiff_short_entries_do_not_panic`, `exif_jpeg_make_model`, `exif_jpeg_truncated_app1_does_not_panic`, `tiff_orientation_byte_dtype_does_not_panic`, `tiff_little_endian_rational`, `exif_orientation_reads_tiff_and_jpeg_app1`, `dng_shaped_tiff_strip_decodes`, `exif_gps_position_combines_refs`, `exif_gps_altitude_and_timestamp`, `exif_fnumber_renders_f_prefix` |
| `id3`   | MP3 (ID3v2.2/3/4, ID3v1) | `id3v2_parse`, `mp3_meta`, `id3v1_parse`, `decode_id3_text`, `desync` | `id3v2_text_frames`, `id3v2_utf16_frames`, `id3v1_fallback`, `id3v2_cover_art`, `id3v2_cover_art_utf16_description` |
| `audio` | FLAC, Ogg (Vorbis/Opus), RIFF/WAVE | `flac_meta`, `flac_picture`, `ogg_meta`, `riff_meta`, `vorbis_comment` | `flac_streaminfo_and_comments`, `wav_info_chunks` |
| `mp4`   | MP4/M4A/MOV (ISO BMFF) | `mp4_meta`, `mp4_cover`, `children`, `first_child`, `udta_tags`, `scan_mdia`, `trak_info`, `mvhd_timescale_duration` | `mp4_duration_and_tags`, `mp4_utf16_ilst_value`, `mp4_cover_structural`, `mp4_cover_ignores_covr_text_inside_free_box` |
| `ebml`  | Matroska/WebM | `ebml_meta`, `read_vint`, `read_vint_size`, `track_entry`, `ebml_children` (+ `mkv` element-ID constants) | `ebml_vint_encoding`, `ebml_metadata` |
| `xcf`   | GIMP XCF (RGB canvases, v ≤ 11, RLE tiles) | `decode` (bottom-up alpha-over of visible layers) | `decode_image_flattens_two_layer_xcf`, `decode_image_decodes_v11_xcf`, `xcf_classifies_as_image_without_a_mime`, `decode_image_ignores_non_xcf_bytes` |
| `icns`  | Apple .icns (legacy RGB24+mask, PNG-encoded) | `decode` (largest entry by area) | `decode_image_decodes_icns_largest_entry` |
| `kra`   | Krita .kra (zip container) | `decode` (`mergedimage.png` → `preview.png`) | `decode_image_decodes_kra_merged_image` |
| `xbm`   | XBM monochrome bitmap | `decode` | `decode_image_decodes_xbm`, `batch1_extensions_classify_as_image`, `decode_image_ignores_non_batch1_bytes` |
| `psd`   | Adobe PSD/PSB | `decode` (visible-layers composite via ag-psd) | `decode_image_reads_psd_composite`, `psd_classification_and_header_guards` |

Internal visibility is `pub(crate)` at most: only the format entry points
called from `lib.rs`'s dispatch are crate-visible; everything else is private
to its module. Two exceptions are re-exported from `lib.rs` because the
server crate consumes them: `parse_duration_secs` (the inverse of
`fmt_duration`, kept beside it) and `exif_orientation` (the thumbnail
path's orientation correction). Tests are white-box (they call module
internals directly): the parser tests are colocated per module; the decoder
smoke tests live in `lib.rs`'s test module next to the dispatch they
exercise.

## 3. Public API

Exactly eight items — this surface is the contract with the server:

```rust
/// One metadata item: display label + value, order preserved as returned.
pub struct MetaEntry { pub label: String, pub value: String }

/// "image" | "audio" | "video"; mime-type prefix first, curated extension
/// list second. None for everything else.
pub fn media_kind(name: &str, mime: &str) -> Option<&'static str>;

/// All text metadata for a file; empty when the format is unknown or
/// carries nothing parseable.
pub fn gather(path: &Path) -> Vec<MetaEntry>;

/// First embedded cover picture as (mime, bytes); None when absent.
pub fn cover_art(path: &Path) -> Option<(String, Vec<u8>)>;

/// Parse a `Duration` metadata value this crate emits ("H:MM:SS", or
/// "M:SS" under an hour; a bare number is accepted too) into seconds.
/// None on anything unparseable.
pub fn parse_duration_secs(value: &str) -> Option<f64>;

/// Container duration in seconds with BOUNDED reads (head/tail windows,
/// never a whole-file slurp — RC-7). None for unknown/unparseable
/// containers; callers fall back.
pub fn duration_secs(path: &Path) -> Option<f64>;

/// Decode image bytes into a raster for the thumbnail/preview endpoints:
/// `image`-crate formats first (incl. the PNM feature), then the
/// DNG/TIFF IFD0/IFD1 embedded-JPEG fallback (RAW members), then the
/// XCF / ICNS / KRA / XBM / PSD composite decoders, then `heic-rs`
/// (HEIC/HEIF, allocation-bounded). None when no decoder recognises the
/// bytes — callers map that to 404, never a 500.
pub fn decode_image(data: &[u8]) -> Option<image::DynamicImage>;

/// EXIF/TIFF orientation tag (1–8) of an image's bytes: raw TIFF-family
/// containers (incl. DNG) via IFD0, JPEG via APP1. None when absent or
/// unparseable. The thumbnail handler applies the correction before the
/// resize; the edit endpoint deliberately keeps the stored (unoriented)
/// pixels so its explicit rotate/flip controls stay meaningful.
pub fn exif_orientation(data: &[u8]) -> Option<u8>;
```

How `src/web/files/` consumes them (the only consumer):

- `gather(&abs)` → `meta_entries` for the Details box of the media preview
  page (`/files/edit?dir=…&file=…`), rendered as label/value rows.
- `cover_art(&abs)` → the pixel source for audio thumbnails in the
  `/files/thumb` handler (decoded + Lanczos-resized + JPEG-encoded server-side,
  cached under the user's own `<data_dir>/users/<username>/thumbs/`).
- `media_kind(&name, &mime)` → UI branching: which player element the preview
  page mounts, whether a thumbnail is attempted, and the `media_kind` field
  in the `/files/tree` JSON.
- `parse_duration_secs(&entry.value)` → seconds for the ffmpeg seek point of
  the video frame grab in the `/files/thumb` handler (the inverse of the
  crate's own `Duration` formatting).
- `duration_secs(&abs)` → the bounded container-duration lookup for the same
  seek point (RC-7: a multi-GB phone video's duration must not cost a
  whole-file read; the seek falls back to 1 s on `None`).
- `decode_image(&bytes)` → the pixel source for every image thumbnail and
  preview (`/files/thumb`, `/index.php/core/preview`), including the DNG
  embedded-JPEG fallback, the XCF/ICNS/KRA/XBM/PSD decoders and the
  allocation-bounded HEIC path (V5 on-device: phone RAW members and HEIC
  photos 404'd without it).
- `exif_orientation(&bytes)` → applied in the `/files/thumb` image path
  before the resize (thumb cache keys carry a `-v2` generation marker);
  phone photos stored with an orientation tag were thumbnails sideways.
  The edit endpoint does not apply it (explicit rotate/flip controls).

**Stability note:** the `&Path` signatures are intentional. Future evolution
(seek-based parsing, a structured result with typed duration/dimension/codec
fields, reader-based variants) should land as *new* items or crate-internal
changes first, so the app's call sites never need to move.

## 4. Engineering choices & trade-offs

**Hand-rolled parsers instead of a crate.** The alternatives were considered
and rejected for this project's constraints (zero-bloat, MSRV 1.89,
single-binary, hostile-input robustness):

- *ffmpeg / bindings* — a C toolchain dependency and ~tens of MB of library
  for features the viewer does not use (decoding, transcoding). Revisit only
  for video frame grabs (D26).
- *symphonia* — a full codec stack (decode-to-samples) far beyond tag reading;
  its probed-file handling also fights the best-effort contract.
- *kamino / similar tag libs* — reasonable for ID3 alone, but they would not
  cover EBML/BMFF/EXIF uniformly, and each adds a transitive tree.
- *quick-xml* — unused: every container in scope (EBML, BMFF, RIFF, FLAC
  blocks, TIFF) is binary; the only XML-adjacent need is EXIF-in-XMP, which is
  not parsed at all.

Hand-rolling buys exact control over partial/corrupt files — the real-world
bugs fixed in-place prove the point: ID3 APIC descriptions encoded as UTF-16
with an *empty* string (naive single-NUL scans misalign), mkvmerge placing the
`Tags` element at the end of a 1 GB file with NUL padding, and EXIF SHORT
(2-byte) IFD entries read as u32 and panicking the request (§2.6m of
PROJECT_STATUS). Each was a one-line-class fix inside the crate, with a
regression fixture.

**`image` only for header reads.** `image` 0.25 with `default-features = false`
and exactly the decoders/encoders the product needs (jpeg/png/gif/webp/bmp/
tiff/ico in, jpeg out — `avif` was dropped 2026-12-19: in image 0.25 that
feature is encode-only, so AVIF thumbnails never worked and the rav1e tree was
dead weight; see Cargo.toml). The crate uses its `ImageReader` for header-only
dimension probes (`dimensions()`); the app uses it for thumbnail decode +
resize + encode. The dep is declared once in `[workspace.dependencies]` and
referenced by both packages.

**Extension-first dispatch, mime-first classification.** `gather`/`cover_art`
switch on file extension (cheap, total, and every format in scope has an
unambiguous extension); `media_kind` trusts the mime type first because the
caller already computed it, then falls back to a curated extension list for
containers `mime_guess` misses. Coverage is intentionally broad: every format
a major browser can play natively.

**Pre-rendered strings, not structured metadata.** `MetaEntry` carries
display-ready label/value strings because the only consumer renders a
`<dl>`. A typed result (dimensions as `(u32, u32)`, codecs as enums) is
deferred — no consumer needs it yet. The one typed need that did arrive
(duration in seconds, for the video frame grabber's seek point) landed
additively as `parse_duration_secs`, the inverse of `fmt_duration`;
`MetaEntry` itself still carries display strings (§3 stability note).

**White-box fixture tests, no corpus in the repo.** The 39 unit tests build
synthetic containers byte-by-byte (hand-rolled ID3v2.3/4 frames, a little-
endian TIFF, a FLAC block sequence, spec-layout BMFF box trees and Ogg pages,
an EBML segment), which
makes them deterministic and offline. Real-file regressions (iPhone EXIF,
mkvmerge tags, tagged mp3s) are exercised against the live test instance
instead — see PROJECT_STATUS §2.6l/§2.6m.

## 5. Known limitations & roadmap

- **Whole-file reads.** `gather`/`cover_art` read the entire file into RAM.
  A 1.1 GB mkv therefore spikes memory during metadata extraction (documented
  D26 follow-up). The module split means the fix — seek-based parsing, or
  tail-reading ID3v1/EBML `Tags` — happens inside `ebml.rs`/`id3.rs` with no
  API change.
- **Video frames come from system `ffmpeg`, not the crate.** The
  `/files/thumb` handler grabs one representative frame per video via the
  system `ffmpeg` binary (debian/control Recommends), seeking with the
  `Duration` metadata this crate reports; absent ffmpeg the grid degrades to
  a placeholder. The crate itself ships no codec stack.
- **Browser playback codecs are out of scope.** EAC3/HEVC in mkv plays
  degraded in Firefox (no native decoders); the user accepted this — the WASM
  player (D26) is the long-term answer. The crate only reports what is in the
  file.

## 6. Development

```sh
cargo test -p jcloud-media                              # 39 crate tests
cargo test --workspace                                 # full workspace gate
cargo clippy --workspace --all-targets -- -D warnings   # zero-warning bar
```

Adding a new format: create a module under `src/`, move its parsing there,
add one dispatch arm to `gather` (and `cover_art` if it can carry pictures),
and add a fixture test. Keeping the public surface at eight items is a feature
— resist adding format-specific getters to `lib.rs`.

MSRV 1.89 / edition 2024, matching the app. The crate has no runtime assets
and no build script; it ships inside the single binary (the Containerfile's
dependency-cache layer stubs its `lib.rs` alongside the app's, and the source
layer copies `crates/`).

## 7. Cross-references

- `docs/reference/ARCHITECTURE.md` §6 — repo/workspace layout.
- `docs/history/PROJECT_STATUS.md` — §2.6l (thumbnails + metadata + keyboard nav),
  §2.6m (EXIF SHORT panic hotfix), §2.6n (this split), §2.6y (2026-12-22
  audit: all 12 findings fixed — EXIF panics, LE rationals, Ogg offsets,
  MP4 rewrite), D26 roadmap items.
- `docs/reviews/JCLOUD-MEDIA-AUDIT-2026-12-22.md` — frozen audit behind §2.6y.
- `docs/reference/API_SPEC.md` — the `/files/thumb` and preview contracts are
  unchanged by the split; the wire format of every endpoint it touches is
  identical before and after.
