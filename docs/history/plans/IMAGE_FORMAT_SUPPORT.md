# Image Format Support — media-pipeline coverage

> **Status:** PLANNING · backlog; item = one ID (IF-n).
> **Authoritative for:** which image formats the media pipeline can
> classify + thumbnail, and the crate/system-tool path for each.
> **2026-12-29:** open items (IF-9–IF-16) consolidated into
> `docs/planning/OPEN_ITEMS.md`; this doc archived under
> `docs/history/plans/`.

Date: 2026-12-28 · Tree: `4df29ec` · Inventory basis: read-only scan of
`~/Nextcloud` (nala), 2026-12-28 — 28,665 files, **9,408 images**,
9,144 (97.2%) already supported today. User direction 2026-12-28:
support XCF, PSD "and really any other image format I happen to have in
that tree"; the no-bloat stance is relaxed for image codecs. Exclusions
per user: SJPG only. AI/EPS/PXM handling per user direction below.

Standing constraints (unchanged): single-binary delivery — all crates
link statically into `target/release/my-jcloud`; pure-Rust deps
preferred, system tools only where a format demands them (precedent:
video thumbnails already shell out to system ffmpeg; the AVIF drop of
2026-12-19); jcloud-media owns all format knowledge (AGENTS.md
workspace rule) and keeps its five public items.

## Inventory (2026-12-28, `~/Nextcloud`)

| Bucket | Formats (file counts) | Total |
| --- | --- | ---: |
| Supported today | JPEG 8,020 · PNG 602 · SVG 295 (+6 svgz) · HEIC 106 · GIF 77 · BMP 25 · TIFF 7 · ICO 4 · WebP 2 | 9,144 |
| Easy adds | ICNS 97 · PSD 64 · XCF 3 · KRA 3 · DNG 2 · PPM 1 · XBM 1 | 171 |
| Vector / system-tool | AI 44 · EPS 1 | 45 |
| Worth trying | PXM 46 (Pixelmator) | 46 |
| Excluded | SJPG 2 (LVGL sample assets; user decision 2026-12-28) | 2 |

Ambiguous extensions were verified with `file` + magic bytes before
classification. Verified **non-images** (do not chase): `.dcm` 7 (KiCad
symbol libs, *not* DICOM) · `.sfd` 2 (Spine fonts) · `.gbr`/`.drl`/
`.sla` (KiCad PCB) · `.stl`/`.wings`/`.skp` (3D) · `.dxf`/`.dwg` (CAD)
· `.sgi` 1 (shell script) · `.or5` 1 (NCEP data) · `.iffe`/`.clp`
(text/scripts) · `.appicon` 173 (VMware appListCache artefacts) ·
`.qif` 1 (ambiguous NeXT-era file). 2,462 extension-less files sampled:
text/zlib/scripts/Mach-O — no images.

## Current support (no work)

`image` 0.25 features `jpeg,png,gif,webp,bmp,tiff,ico` (workspace
`Cargo.toml`); SVG via `resvg`; HEIC via `heic-rs`. AVIF was dropped
2026-12-19 (image 0.25 `avif` is encode-only; the decoder needs
`avif-native` → libdav1d) — see IF-12 to reverse that if AVIF files
ever appear.

## Easy adds (pure Rust, one crate or feature each)

- **IF-1. ICNS (97 files) — DONE `8c39ef8`** — `icns` crate 0.5 (rust-icns, pure Rust;
  extracts the PNG/ICN entries of an icon family). Pick the largest
  entry for the thumbnail. Trivial. Landed with `icns` 0.5 `pngio`
  only (all 97 tree files carry legacy RGB24+mask elements, so
  `jp2io`/hayro-jpeg2000 stays off for binary budget): largest
  non-mask entry, alpha mask composited; IRL-verified 2026-12-28.
- **IF-2. PSD/PSB (64 files) — DONE `621ca83`** — `ag-psd` 0.3 (pure Rust,
  from-scratch port of the ag-psd TypeScript library; lazy decode;
  flattened composite via `get_composite_image_data`). Landed as
  `crates/jcloud-media/src/psd.rs`: 8BPS header guard + 400 MP cap
  before allocation, visible-layers composite with `use_raw_data`,
  guard-not-error (None → 404); `psd`/`psb` in RECOGNIZED_EXTS;
  IRL-verified 2026-12-28.
- **IF-3. XCF (3 files) — DONE `e4897d4`** — landed with `xcf` 0.4
  (pure Rust, Unlicense; byteorder + derive-error only): header
  pre-checks (magic, RGB colour type, 400 MP bound) answer `None` → 404
  for non-XCF/grayscale/oversized/GIMP-3.x (v014+) files, and visible
  layers flatten bottom-up with alpha-over at recorded offsets and
  opacities. Limits (documented in `crates/jcloud-media/src/xcf.rs`):
  RLE tiles only — GIMP writes `comp=1`, so this covers what GIMP
  produces, but zlib-tile files fail to parse; non-Normal blend modes
  composite as Normal; masks/groups not applied; RGB canvases only.
  `craft-xcf` retained as the zlib spec reference if that gap matters.
- **IF-4. KRA (3 files) — DONE `8c39ef8`** — `.kra` is a zip containing
  `mergedimage.png`; unzip + the existing PNG decode (`zip` is already
  in the dependency tree). Trivial. Landed via the workspace-promoted
  `zip` dep (shared with the folder-download path): `mergedimage.png`
  with `preview.png` fallback, 400 MP recorded-dimension guard before
  decode; layers/animation ignored by design; IRL-verified 2026-12-28.
- **IF-5. DNG (2 files) — DONE `621ca83`** — no new decoder needed:
  `exif::tiff_embedded_jpeg` (`5c1eecb`) already extracts the
  baseline-JPEG strip from phone DNGs. The original candidates are
  superseded — rawloader 0.37 panics on the tree's Apple strips
  (`ljpeg: sof.precision 10`; LGPL-2.1) and zenraw 0.3 needs rust
  1.93 > MSRV 1.89. New in-crate test builds the big-endian IFD0 +
  single-strip shape synthetically and decodes end-to-end; the same
  commit's EXIF-orientation fix corrects the sideways DNG thumbs
  (both tree DNGs are orientation 6). IRL-verified 2026-12-28.
- **IF-6. PPM/PBM/PGM (1 file) — DONE `8c39ef8`** — enable the `pnm` feature on the
  existing `image` dep. One line. Landed as one feature-list entry;
  IRL-verified 2026-12-28.
- **IF-7. XBM (1 file) — DONE `8c39ef8`** — trivial ASCII parser; no crate needed. Landed as `crates/jcloud-media/src/xbm.rs` (no crate in the tree decodes XBM): MSB-first packing, set bit = black on white, 400 MP bound; IRL-verified 2026-12-28.
- **IF-8. SVGZ (6 files) — DONE `8c39ef8`** — gunzip (flate2 is already in the dep tree
  via `zip`), then the existing resvg path. Trivial. Landed in
  `src/web/files/thumbs.rs`: gunzip then the existing resvg path;
  format identified by mime or `.svgz` extension with a gzip-magic
  re-check; IRL-verified 2026-12-28.

## Vector / system-tool adds

IF-9 (AI via PDF rasterizer — `hayro` MSRV decision vs `pdfboss-render`)
and IF-10 (EPS via Ghostscript) moved to `docs/planning/OPEN_ITEMS.md`
§4 on 2026-12-29.

## Worth trying

IF-11 (PXM / Pixelmator research) moved to `docs/planning/OPEN_ITEMS.md`
§4 on 2026-12-29.

## Available if they show up (not in the tree today)

IF-12–IF-16 (AVIF, JPEG XL, EXR, more camera RAW, TGA/DDS/QOI/HDR/PCX)
moved to `docs/planning/OPEN_ITEMS.md` §4 on 2026-12-29 — dormant until
the files appear.

## Suggested sequencing

1. **Batch 1** (trivial, pure Rust, no decisions): IF-1, IF-3 (=F-2),
   IF-4, IF-6, IF-7, IF-8 → +110 files.
2. **Batch 2**: IF-2 (PSD — largest single gap), IF-5 (DNG).
3. **Batch 3** (judgment calls): IF-9 (AI via hayro — MSRV decision),
   IF-11 (PXM research), IF-10 (EPS/Ghostscript).

## Definition of done (per item)

Format knowledge lands in `crates/jcloud-media` (decode dispatch +
`media_kind` classification + thumbnail path); public-surface additions
stay rare and are recorded in `docs/reference/MEDIA_CRATE.md` §3 (eight
items as of `621ca83`); `cargo test --workspace` green; one IRL check that
the new format thumbnails in the web UI.