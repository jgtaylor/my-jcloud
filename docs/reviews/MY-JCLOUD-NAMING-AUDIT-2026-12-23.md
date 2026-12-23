# Audit — Name & Code Readability (`src/`, `crates/jcloud-media`)

> **Status:** REVIEW — frozen snapshot (2026-12-23). Do not edit;
> fixes are tracked in `docs/STATUS.md` and `docs/planning/`.

**Date:** 2026-12-23 · **Scope:** `src/` + `crates/jcloud-media/` (14,659 LOC
Rust, 34 files); deepest review on the largest files — `src/web/files.rs`
(2,200), `src/webdav/handlers.rs` (1,263), `src/webdav/storage.rs` (1,139),
`src/web/share.rs` (991), `src/ssh_rsync/mod.rs` (894), `src/auth/*`,
`crates/jcloud-media/src/*`
**Method:** Manual line-by-line review of the files above, plus repo-wide
greps for single-letter bindings (`let [a-z] =`), function-name sweeps, and a
scripted indentation-depth measurement per file. `cargo check` run as a build
sanity check (clean, 0.3 s warm). No tests were executed; no code was changed.

## Verdict

Naming in this codebase is, overall, unusually strong for its size: almost
every non-trivial function carries a doc comment stating its contract, and
the domain vocabulary (`resolve_within`, `sanitize_rel_path`, `DavTree`,
`user_uploads_root`, `etag_list_matches`, `ThumbServed`) is self-explanatory
and consistent. Nextcloud-protocol tokens (`oc:`/`nc:`, `OCS-APIRequest`,
`poll_token`/`login_token`) are legitimate domain names, not cryptic ones.
The failures are concentrated, not systemic: one genuinely dense function
(`upload`, ~295 lines with a quota-check loop that exits via `break true` /
`break false`), a boolean-trap parameter on the DAV `serve` handler, a family
of DAV handlers with adjacent same-type positional parameters that can be
swapped silently, and a cluster of single-letter cursors inside the media
parsers that are readable only because of inline comments. Nothing here
breaks correctness today; the risk is maintenance and review cost.

## What's genuinely good

- Doc-comment discipline: `resolve_within` (`src/webdav/storage.rs:95`),
  `dispatch_authed` (`src/webdav/handlers.rs:222`), `upload`'s header block
  (`src/web/files.rs:695`), `thumb` (`src/web/files.rs:1326`) all state the
  contract, the failure modes, and the reason for past designs — this is the
  single biggest readability asset in the repo.
- `crates/jcloud-media` public API is exactly four well-named items
  (`MetaEntry`, `media_kind`, `gather`, `cover_art`); `util.rs` time math
  (`h`/`m`/`s`, lines 65–67) is standard domain convention, not cryptic.
- Well-chosen types where it matters: `DavTree`, `PollSession`, `ZipCentral`,
  `ShareEntry`, `TreeEntryJson`, `ThumbServed` — each encodes intent the
  primitives around it do not.
- `fs_error`, `canonical_root`, `prune_empty_staging_dirs`,
  `track_touched_parent`, `unix_mode`, `dos_datetime_from` — names that
  predict their side effects exactly.
- Test names in `src/ssh_rsync/mod.rs` read as sentences
  (`root_forms_address_the_files_root`, `escaping_paths_reject_the_whole_command`).

## Critical / High

### 1. 🔴 `upload` is a 295-line function whose quota logic exits a loop via `break true` / `break false` — `src/web/files.rs:714–1008`

The handler mixes multipart field dispatch, staging-file creation, the quota
check, rename-commit, directory indexing, and response rendering in one
`async` block. The worst stretch is the per-file streaming loop
(`src/web/files.rs:831–855`):

```rust
let quota_hit = loop {
    match field.next().await {
        Some(Ok(chunk)) => {
            written += chunk.len() as i64;
            incoming_so_far += chunk.len() as i64;
            if user.quota_bytes >= 0
                && user.used_bytes + incoming_so_far - overwritten
                    > user.quota_bytes
            {
                break true;
            }
            ...
        }
        None => break false,
    }
```

`break true` / `break false` is a control-flow idiom that reads as a value
but is really "quota exceeded vs stream ended" — a future reader must trace
the whole loop to learn what the bool means, and the four accumulators
(`written`, `incoming_so_far`, `overwritten`, plus `staged`/`dnames`
declared 30 lines up) make the accounting hard to hold in one's head. The
file also reaches indentation depth 40 (repo max), confirming the nesting is
real, not an artifact.

**Fix:** extract `fn stream_field_to_staging(field, tmp_path, quota_state)
-> Result<StagingOutcome, AppError>` where `StagingOutcome` is an enum
(`Completed { written: i64 } | QuotaExceeded`), replacing the bool-via-break
with a named result. Move staging cleanup into the existing `staged` vector's
owner (a small `StagingGuard` struct) so the error path is a `Drop`, not
inline code.

## Medium

### 2. 🟡 `serve` takes a boolean-trap parameter — `src/webdav/handlers.rs:326`

`pub(crate) async fn serve(headers, abs, head_only: bool)` changes both the
directory behavior (200-empty vs 404) and the body. Call sites at
`src/webdav/handlers.rs:301–303` read `serve(&headers, &abs, false)` /
`serve(&headers, &abs, true)` — at the call site you cannot tell what the
literal means without the signature.

**Fix:** replace the bool with the request method or a named enum
(`ResponseMode::Get | ResponseMode::Head`), or split into `serve_get` /
`serve_head` sharing a private core.

### 3. 🟡 DAV method handlers take adjacent same-type positional parameters that can swap silently — `src/webdav/handlers.rs:636, 876, 910, 990, 1184`

`propfind(pool, user, username, root, abs, depth, tree)`, `mkcol`, `delete`,
`move_resource`, `copy_resource` all accept `root: &Path, abs: &Path` (and
often `rel: &str`) adjacently. Two `&Path` arguments next to each other are
the classic silent-swap hazard: passing `(root, abs)` as `(abs, root)`
compiles and resolves "successfully" against the wrong tree. `run`
(`src/webdav/handlers.rs:248`) is also a generic name for the core
dispatcher — acceptable privately, but `dispatch_dav` or similar would carry
intent.

**Fix:** group the path arguments into a small struct (`DavTarget { root,
abs, rel }`) passed as one value, which makes the call sites
self-documenting and removes the swap class entirely; rename `run` →
`dispatch_dav`.

### 4. 🟡 `random_token` is defined twice under the same name — `src/auth/app_passwords.rs:20` and `src/auth/login_flow.rs:278`

Both modules define a private `fn random_token(len: usize) -> String` with
identical bodies (`Alphanumeric.sample_string`). Same name, same behavior,
two homes: a future change to entropy or alphabet lands in one and silently
misses the other.

**Fix:** keep one `pub(crate) fn random_token` in `auth::app_passwords`
(it already owns token generation) and have `login_flow` call it.

## Low

### 5. ⚪ Single-letter cursors in media parsers are comment-carried, not name-carried — `crates/jcloud-media/src/exif.rs:44, 59, 78, 91`, `id3.rs:265–290`, `audio.rs:159, 339`

`exif.rs:44` `let o = ...` (orientation code), `:59` `let f = ...`
(rational value), `:78/:91` `let v = ...` (tag value); `id3.rs:265–290`
reuse `k` for the MIME terminator scan and `d` for both the UTF-16 and
ASCII description scans; `audio.rs:159` `let mut p = 4` (FLAC picture
offset), `:339` `let mut q = 4` (OGG LIST sub-element offset). Each is
currently readable *only* because of an adjacent comment, and `d` in
`id3.rs` is rebound across two branches with different semantics. These are
parser internals, so the cost is bounded — but the comments are the only
thing holding them up.

**Fix:** rename to `orientation_code`, `rational_value`, `mime_end`,
`desc_scan_end`, `picture_type_pos`, `sub_elem_pos`. Mechanical, no
behavior change.

### 6. ⚪ `pct_encode` abbreviates where the sibling function does not — `src/web/share.rs:111`

`storage::percent_decode` is spelled out; the share module's encoder is
`pct_encode`. The abbreviation is the only one of its kind in the codebase
and forces a lookup to confirm it is the inverse.

**Fix:** rename to `percent_encode`.

### 7. ⚪ `thumb_flight` reads like it returns a future or a ticket — `src/web/files.rs:1301`

The function returns `Arc<tokio::sync::Mutex<()>>` — a single-flight guard
lock — but the name suggests a flight token/handle. The doc comment on
`THUMB_FLIGHTS` explains the pattern; the function name does not.

**Fix:** rename to `thumb_single_flight_lock` (or return a named guard
struct), so the call site reads `let _lock = thumb_single_flight_lock(&key);`.

### 8. ⚪ Stray single-letter binding in production code — `src/web/files.rs:690`

`track_touched_parent` ends with `let p = parent.to_string_lossy().to_string();`
— the only production-code single-letter binding outside the media parsers
(found by the repo-wide grep). Everything else (`let n = file.read(...)` in
`share.rs:832`, `let i = 0` loops) is standard.

**Fix:** `let parent_rel = ...`.

---

## Hand-off

Proposed triage items for `docs/planning/OPTIMIZATION_CANDIDATES.md` (new
stable IDs; existing C1–C4 and tier numbering untouched):

- **N1 — P0:** Extract `upload`'s staging/quota loop into a named
  `StagingOutcome` enum (`src/web/files.rs:714–1008`).
- **N2 — P1:** Replace `serve`'s `head_only: bool` with a named mode
  (`src/webdav/handlers.rs:326`).
- **N3 — P1:** Group DAV handler path args into a `DavTarget` struct; rename
  `run` → `dispatch_dav` (`src/webdav/handlers.rs`).
- **N4 — P1:** Deduplicate `random_token` into one `pub(crate)` definition
  (`src/auth/`).
- **N5 — P2:** Rename single-letter parser cursors in `jcloud-media`
  (`exif.rs`, `id3.rs`, `audio.rs`); `pct_encode` → `percent_encode`;
  `thumb_flight` → `thumb_single_flight_lock`; `files.rs:690` `p` →
  `parent_rel`.

`docs/STATUS.md` delta: no status change required — this audit found no
correctness defects; items N1–N5 are readability/maintenance work that can
ride the next planning pass. The frozen snapshot is this file.