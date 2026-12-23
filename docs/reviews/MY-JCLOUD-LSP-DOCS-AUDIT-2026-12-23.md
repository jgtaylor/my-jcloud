# LSP-Conformant Documentation Audit — my-jcloud

> **Status:** REVIEW — frozen snapshot (2026-12-23). Do not edit;
> fixes are tracked in `docs/STATUS.md` and `docs/planning/`.

**Date:** 2026-12-23 · **Scope:** `src/` (27 files, 11,826 lines),
`crates/jcloud-media/` (7 files, 2,833 lines), `healthcheck.sh`,
`scripts/run-test-env.sh`, `deploy/dev/setup.sh`, `deploy/dev/pod.sh`
**Method:** Scripted sweeps (Python, in scratch): for every
`pub fn|pub struct|pub enum|pub trait|pub mod|pub type|pub const|
pub(crate)|pub(super)` declaration, classified the immediately preceding
non-blank/non-attribute line as `///` doc, plain `//`, or nothing; a second
pass checked for blank-line-separated plain comments and trailing `//`
comments on `pub` items; a third pass checked every `///` block for
`# Errors` / `# Panics` / `# Examples` / `# Safety` sections. Cross-checked
with `grep -rEn '^\s*pub(\((crate|super)\))?'`. Ran
`cargo doc --workspace --no-deps` (clean, zero warnings; no `missing_docs`
lint is configured). Read `docs/reference/MEDIA_CRATE.md` and the two model
reviews. No source edits; no `cargo test`/`clippy` run.

## Verdict

Documentation culture is better than average for a repo this size: the
`jcloud-media` public API is 100 % documented and matches the
`MEDIA_CRATE.md` §3 four-item contract exactly (`MetaEntry`, `media_kind`,
`gather`, `cover_art` — all four carry `///` at `lib.rs:27/37/70/97`), the
app crate documents most security- and config-critical functions
(`AppError`, `AppConfig` and friends, `hash_password`, `resolve_within`,
`parse_range`, …), and all four shell scripts have accurate header
comments. But the app crate itself is the weak half: `src/lib.rs` has no crate-level `//!`
docs, 22 of 27 `src/` files lack inner module docs, and **56 of 115 `pub`
items in `src/` carry no doc comment at all**
(28 form/query structs, `is_admin`/`is_active`/`from_user`, 25 `pub mod`
re-exports whose target modules are themselves undocumented). Across the
whole workspace, **zero of 69 documented items use any `# Errors`,
`# Panics`, or `# Examples` section** — including all 7 documented
`Result`-returning public functions. Inside `jcloud-media`, 43 of 46
`pub(crate)`/`pub(super)` items (21 functions + 22 element-ID consts) are
undocumented and 5 element-ID consts carry trailing `//` comments
rust-analyzer will drop on hover. No item is
*wrongly* documented (no state drift found between doc text and behaviour);
the gaps are coverage and structure, not accuracy.

## What's genuinely good

- **`jcloud-media` public API is complete and contract-accurate.** All four
  items claimed by `docs/reference/MEDIA_CRATE.md` §3 exist with `///` docs
  whose wording matches the reference ("empty when the format is unknown",
  "`(mime, bytes)` … `None` when absent"). The 14-line `//!` module header
  (`crates/jcloud-media/src/lib.rs:1-14`) is the only crate-level inner doc
  in the workspace and it is excellent: it states the best-effort contract
  and the format coverage up front.
- **The documented `pub` surface of the app is concentrated where it
  matters.** `AppError` (`src/error.rs:9`), the five `AppConfig` structs and
  `load`/`ensure_data_dirs`/`parse_config_arg` (`src/config/mod.rs`), the
  whole auth layer (`hash_password`, `verify_password`, `ensure_secret`,
  `generate_app_password`, `hash_app_password`, `verify_app_password`,
  `lookup_digest`, cookie helpers), the WebDAV storage helpers
  (`user_root`, `resolve_within`, `mime_for`, `parse_range`, `http_date`,
  `ShareSnapshot`, `RangePlan`) and the UI helpers in `src/web/mod.rs`
  (`render`, `size_display`, `quota_*`, `url_encode_*`, `login_redirect`,
  `PageContext`, `ShareListRow`) all carry `///`. 59 of 115 `pub` items are
  documented — the undocumented half is almost entirely handler-input
  plumbing (see H2).
- **Zero false docs.** Spot-reading every documented `pub` item against its
  body found no stale or misleading claim (e.g. `media_kind`'s doc matches
  its mime-first/extension-fallback implementation; `gather`'s "see module
  docs" pointer resolves to a real `//!` block).
- **Shell scripts follow the convention.** `healthcheck.sh`,
  `scripts/run-test-env.sh`, `deploy/dev/setup.sh` and `deploy/dev/pod.sh`
  all open with `#` header blocks describing purpose, arguments and
  environment; `run-test-env.sh` documents `DATA_DIR_NAME`, the
  `MYJCLOUD_*` injection and the first-login-claims-admin behaviour. The
  only miss is one helper function (L2).
- **No plain comments sitting where a doc comment was intended**, except
  one banner (L3) and the trailing-const case (L1): 0 adjacent plain
  comments above `pub` declarations across all 34 `.rs` files.

## Critical / High

### 1. 🔴 H1 — Crate root and 22 module files have no `//!` inner docs; 25 `pub mod` re-exports hover as bare names

`src/lib.rs:1-8` (starts directly with `pub mod api;` — zero `//!` lines),
plus `src/main.rs`, `src/error.rs`, `src/web/mod.rs`, `src/webdav/mod.rs`,
`src/db/mod.rs`, `src/config/mod.rs`, `src/api/mod.rs`, `src/auth/mod.rs`
and 13 more files without any inner doc (verified: `grep -c '^//!'` is 0 for
all except `crates/jcloud-media/src/lib.rs`).

**Risk:** hovering `my_jcloud` or any of its 25 `pub mod` re-exports in an
IDE shows nothing but the module path. The re-export lines
(`src/lib.rs:1-8`, `src/web/mod.rs:1-6`, `src/auth/mod.rs:1-6`,
`src/webdav/mod.rs:1-3`, `src/api/mod.rs:1-2`) are where a reader lands
first; rust-analyzer surfaces the *target* module's docs there, and those
targets have none. This also contradicts the sibling DOC-AMBIGUITY/GUIDES
finding that module-map drift matters — an undocumented module map is
drift-proof only by luck.

**Fix:** add a 3–10 line `//!` block to `src/lib.rs` stating the crate's
purpose, the single-binary embedding rule and the module-group map
(`api/`, `auth/`, `config/`, `db/`, `error/`, `ssh_rsync/`, `web/`,
`webdav/`), and one-line `//!` headers to each `mod.rs`/module file listing
what it owns. Mirror the `jcloud-media` `lib.rs` pattern.

### 2. 🔴 H2 — 56 of 115 `pub` items in `src/` have no doc comment; the undocumented set includes 28 `pub` structs and 3 `pub` methods

Undocumented `pub` items (scripted sweep; `pub(crate)` counted separately):

- 25 `pub mod` re-exports (see H1 — fixed by H1, not individually).
- 28 `pub` form/query structs used as actix extractor inputs:
  `src/auth/login_flow.rs:259` (`LoginBrowserQuery`),
  `src/web/admin.rs:211,257,465,528,684,689`,
  `src/web/files.rs:278,284,295,302,615,645,1262,2089,2164`,
  `src/web/login.rs:103,109`,
  `src/web/settings.rs:182,226,343,421,515,580,618`,
  `src/web/share.rs:361,435`, `src/web/trashbin.rs:168`.
- `src/auth/users.rs:24` `is_admin`, `:28` `is_active` (the only two
  undocumented `pub` methods on the central row type), and
  `src/web/mod.rs:145` `PageContext::from_user`.
- `src/auth/sessions.rs:56,66` — both `pub(crate) write_secret_file`
  variants (`#[cfg(unix)]` / `#[cfg(not(unix))]`) undocumented while every
  neighbouring function is documented.

**Risk:** these structs are the wire contract of every HTMX form and query
string; a hover on `CreateUserForm` or `LoginForm` shows field types with
no explanation of which route consumes them or what validation applies.
`is_admin`/`is_active` are called from every auth path. Inconsistent with
the 59 documented siblings — the gap reads as "forgot", not "decided".

**Fix:** one-line `///` per struct naming the route and query/form source
(e.g. `/// Query params for `GET /admin/users` — filters the user table.`);
one-liners for `is_admin`/`is_active`/`from_user`/`write_secret_file`.
Optionally gate with `#![warn(missing_docs)]` on `src/lib.rs` after the
backlog is cleared, so regressions are caught by `cargo doc`.

## Medium

### 3. 🟡 M1 — Zero `# Errors` / `# Panics` / `# Examples` sections anywhere; 7 documented `Result`-returning `pub` fns lack `# Errors`

Sweep result: 69 `///`-documented items workspace-wide, 0 containing any
section header. The 7 documented public functions that return `Result`
(`src/config/mod.rs:141` `load`, `:176` `ensure_data_dirs`,
`src/auth/passwords.rs:7` `hash_password`, `src/auth/app_passwords.rs:25`
`hash_app_password`, `src/auth/sessions.rs:31` `ensure_secret`,
`src/auth/users.rs:39` `provision_directories`,
`src/webdav/storage.rs:96` `resolve_within`) document *what* they do but
never *when they fail*.

**Risk:** `AppError` is a 10+-variant enum (`src/error.rs:9`); a caller
hovering `load()` cannot see which variants it can produce without reading
the body. The skill's convention (`# Errors` where applicable) is the
rustdoc-native way to surface that in hover and in `cargo doc`.

**Fix:** add `# Errors` to the 7 `Result` fns listing the `AppError`
variants each can yield (most are 1–3 lines); add `# Panics` only where a
panic path exists (none found in the documented set — if true, say so
implicitly by omission, which is fine). `# Examples` is optional here;
the pure helpers (`media_kind`, `parse_range`, `quota_percent`) would
benefit most if added later.

### 4. 🟡 M2 — `jcloud-media`: 43 of 46 `pub(crate)`/`pub(super)` items undocumented, including every format entry point

Undocumented crate-visible items (sweep): `util.rs:5,12,16,20,33,37,41,54`
(`entry`, `be_u16/u32/u64`, `le_u16/u32/u64`, `ascii`); the format entry
points `audio.rs:94,144,196,303` (`flac_meta`, `flac_picture`, `ogg_meta`,
`riff_meta`), `ebml.rs:195` (`ebml_meta`), `exif.rs:235,245,289,319,341`
(`tiff_meta`, `jpeg_meta`, `png_meta`, `webp_meta`, `heif_meta`),
`id3.rs:488` (`mp3_meta`), `mp4.rs:114` (`mp4_meta`), `audio.rs:61`
(`label_for_comment`); plus all 22 `pub(super)` element-ID consts
`ebml.rs:77-98` (only the 5 with trailing comments are noted in L1 — the
other 17 carry no comment at all). (`id3v2_parse`, `mp4_cover`,
`fmt_duration` and the `lib.rs` four *are* documented.)

**Risk:** `MEDIA_CRATE.md` §2's module table names these exact functions as
the crate's key functions and §1 promises the D26 seam lands "inside this
crate" — a future contributor editing `gather`'s dispatch hovers
`mp4_meta` and gets nothing, while `MEDIA_CRATE.md` says the crate "owns
all media file-format knowledge". `pub(crate)` visibility means rust-analyzer
*does* surface these on hover within the workspace, so the fix is cheap and
the payoff real.

**Fix:** one-line `///` per format entry point ("ID3v2.2/3/4 + v1 for MP3;
returns label/value rows, best-effort") and for the `util.rs` readers
("big-endian u16 at byte offset, saturating on short input" — adjust to
actual semantics). Matches the existing style of `id3v2_parse`/`mp4_cover`.

## Low

### 5. ⚪ L1 — Five `pub(super)` element-ID consts carry trailing `//` comments that rust-analyzer drops on hover

`crates/jcloud-media/src/ebml.rs:79` (`TIMESTAMP_SCALE … // ns per tick,
default 1e6`), `:80` (`DURATION … // float, in TimestampScale ticks`),
`:86` (`TRACK_TYPE … // 1 video, 2 audio, 3 complex, 17 subtitle…`),
`:89` (`DEFAULT_DURATION … // ns per frame`), `:93` (`TAGS … // mkvmerge
writes this; some tools 0x1254C66B`).

**Risk:** the trailing comments carry real semantics (units, the
`TAGS`/`TAGS_ALT` mkvmerge quirk that caused the §2.6m-class mkv bug) but
are *not* doc comments — they vanish from hover and from `cargo doc`. The
`TAGS` quirk note is exactly the kind of hard-won knowledge that should
survive.

**Fix:** convert each trailing `//` to a preceding `///` line (or a single
`///` block above the const group). Pure comment move; no code change.

### 6. ⚪ L2 — `deploy/dev/pod.sh:25` `compose()` has no comment block immediately above it

The script's header (lines 1–15) is good, and the comment above
`pod_flags` (lines 21–24) explains the flags, but the `compose()` function
definition itself has no directly-adjacent `#` comment, so
bash-language-server shows it bare.

**Risk:** minor — the only function in the four scripts; its behaviour is
implied by the header and the `pod_flags` comment.

**Fix:** add `# Wrap podman-compose with the pod flags (see header).`
immediately above line 25, no blank line between.

### 7. ⚪ L3 — Banner comment separated from `ShareActionForm` by a blank line

`src/web/admin.rs:523-527` — a `// ---` section banner sits two lines above
`pub struct ShareActionForm` (line 528) with a blank line between, and the
banner text ("Share links (admin view of public access)") describes the
section, not the struct. rust-analyzer will not attach it to the struct on
hover.

**Risk:** cosmetic; the struct is one of the 28 in H2 anyway.

**Fix:** when H2 lands, replace the orphaned banner intent with a proper
`///` on the struct; keep or drop the banner as section decoration (banners
are fine — they just aren't docs).

## Hand-off (proposed triage items — new stable IDs, no renumbering)

For `docs/planning/OPTIMIZATION_CANDIDATES.md` (existing C1–C4 and tiers
0–5 untouched; propose a new "## 6. LSP doc-comment coverage" section):

- [P0] **LDP1** — Add `//!` crate docs to `src/lib.rs` + one-line `//!`
  headers to the 21 undocumented module files (H1).
- [P0] **LDP2** — One-line `///` for the 56 undocumented `pub` items in
  `src/` — 28 extractor form/query structs, `is_admin`/`is_active`/
  `from_user`, both `write_secret_file` variants (H2).
- [P1] **LDP3** — `# Errors` sections on the 7 documented `Result`-returning
  `pub` fns; consider `#![warn(missing_docs)]` once LDP1/LDP2 land (M1).
- [P1] **LDP4** — One-line `///` for the 43 undocumented `pub(crate)`/
  `pub(super)` items in `jcloud-media` (21 functions incl. every format
  entry point, 22 element-ID consts) (M2).
- [P2] **LDP5** — Convert the 5 trailing `//` comments on `ebml.rs` consts
  to `///` (L1); comment above `compose()` in `deploy/dev/pod.sh` (L2);
  fold the `admin.rs:528` banner into a struct doc when LDP2 lands (L3).

`docs/STATUS.md` delta: no status change required — this audit found no
correctness defects; LDP1–LDP5 are documentation-coverage work that can
ride the next planning pass. The frozen snapshot is this file.