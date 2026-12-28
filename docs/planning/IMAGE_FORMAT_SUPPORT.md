# Image Format Support — media-pipeline coverage

> **Status:** PLANNING · backlog; item = one ID (IF-n).
> **Authoritative for:** which image formats the media pipeline can
> classify + thumbnail, and the crate/system-tool path for each.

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

- **IF-9. AI — Illustrator (44 files)** — sampled `.ai` files are
  PDF-compatible ("PDF document, version 1.4"), so a PDF rasterizer
  covers them. Pure-Rust candidates (user direction 2026-12-28: prefer
  pure Rust — "surely there's a pure rust PDF Rasterizer"):
  - `hayro` 0.10 — pure Rust, CPU rendering via vello, Apache-2.0/MIT,
    1000+ PDF regression corpus. Caveats: MSRV **1.92** vs our declared
    1.89 (needs an MSRV-bump decision or an older pin), no encrypted-PDF
    support, blending/isolation incomplete, experimental.
  - `pdfboss-render` 2.18 — clean-room ISO 32000 engine, safe Rust, no
    C, claims ~23% faster than C-backed renderers; younger, less
    battle-tested.
  Render page 1 at thumbnail size. Medium — blocked on the MSRV
  decision if hayro.
- **IF-10. EPS (1 file)** — Ghostscript as a system tool
  (`gs -sDEVICE=png16m`), user-approved 2026-12-28 ("we can install
  Ghostscript"); precedent: video thumbnails already use system ffmpeg.
  Add `ghostscript` to `debian/control` (Depends or Recommends — decide
  at implementation) + Containerfile. Low value (1 file) — do last or
  skip.

## Worth trying

- **IF-11. PXM — Pixelmator (46 files)** — magic `PXMT_DOC` (verified);
  user: image from the macOS app Pixelmator; "I doubt we can decode it,
  but mark it as a feature worth trying to implement, at least"
  (2026-12-28). No known Rust decoder. Research task: identify which
  Pixelmator generation wrote these (classic vs Pro; container vs
  flattened raster), then decide decode vs metadata-only. Fallback:
  no thumbnail.

## Available if they show up (not in the tree today)

- **IF-12. AVIF** — reverse the 2026-12-19 drop: `image` `avif-native`
  → libdav1d (C, statically linkable; single-binary rule holds).
- **IF-13. JPEG XL** — `jxl-oxide` (pure Rust).
- **IF-14. EXR** — `openexr` crate.
- **IF-15. More camera RAW (CR2/NEF/ARW/RAF/ORF)** — the same
  `rawloader` dep as IF-5 covers them.
- **IF-16. TGA/DDS/QOI/HDR/PCX** — `image` crate features / small
  crates; one line each when a file appears.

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