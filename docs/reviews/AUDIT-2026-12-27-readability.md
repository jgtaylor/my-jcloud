# Audit — readability & maintainability — my-jcloud

> **Status:** REVIEW — frozen snapshot (2026-12-27, HEAD `6f11bf4`). Do not edit;
> fixes are tracked in `docs/planning/` and `docs/STATUS.md`.

**Date:** 2026-12-27 · **Scope:** `src/` (20,540 lines across `api/`, `auth/`,
`config/`, `db/`, `ssh_rsync/`, `web/`, `webdav/`, `main.rs`, `lib.rs`,
`error.rs`) + `crates/jcloud-media/`. Prior audits consulted but **not**
re-reported wholesale: `MY-JCLOUD-NAMING-AUDIT-2026-12-23.md`,
`MY-JCLOUD-ERRORS-AUDIT-2026-12-23.md`, `MY-JCLOUD-DOC-AMBIGUITY-AUDIT-2026-12-23.md`,
`MY-JCLOUD-LSP-DOCS-AUDIT-2026-12-23.md`, `AUDIT-2026-12-27-security.md`,
`AUDIT-2026-12-27-correctness.md`.
**Method:** `wc -l` size census over every `.rs` file; a scripted
function-length census (fn-start → next-fn-start) over `src/` + `crates/`;
repo-wide `grep` inventories of duplicated helper names and bodies (diffed, not
just name-matched); line-level reads of the oversized files and every duplicate;
`cargo clippy --workspace` (clean, no `dead_code`); `cargo check --workspace`
(clean, 2.87 s). The 179/179 test gate is taken from the wave-1 audit header and
was **not** re-run this session. No code was modified; no commit; no push.

## Verdict

The codebase is, as the 2026-12-23 naming audit concluded, **naming-strong and
concentrated-failure, not systemically weak**. Doc-comment discipline, named
types (`DavTree`, `PollSession`, `ShareEntry`, `TreeEntryJson`), and sentence-like
test names all still hold. `cargo clippy` is clean with zero `dead_code`, and
there is **no `unwrap()` in production request handlers** (every `.unwrap()`
found sits inside a `#[cfg(test)]` block). The earlier 2,200-line `files.rs`
monolith has been successfully split into `web/files/{upload,thumbs,editor,api,
actions,media,shares}.rs`.

The readability problems that remain are of three kinds, none of them bugs:

1. **Divergent duplication** — the same helper is copy-pasted across modules and
   the copies have *drifted* (`etag_list_matches` handles the `*` wildcard in one
   copy and not the other). This is the most dangerous class: a reader cannot tell
   which semantics apply without reading every copy.
2. **Stale / merged doc comments** — the Photos DAV stubs still claim "no album
   storage exists yet" although `albums.rs` (777 lines) is implemented, migrated,
   and routed; one doc block is two doc comments glued together.
3. **The 2026-12-23 naming-audit hand-off (N1–N5) was never actioned *and* never
   entered into the planning docs** — `OPTIMIZATION_CANDIDATES.md` and
   `STATUS.md` contain no reference to N1–N5, so the P0 item (the quota
   `break true`/`break false` loop) has been sitting untracked for four days.

Findings below are grouped by theme. Severity reflects *readability/maintainability
impact*, not correctness risk (that is the correctness audit's domain).

---

## Theme 1 — Naming

### 1.1 The 2026-12-23 naming-audit hand-off (N1–N5) was dropped — **medium** (process)

**Location:** `docs/planning/OPTIMIZATION_CANDIDATES.md`, `docs/STATUS.md`,
`docs/reviews/MY-JCLOUD-NAMING-AUDIT-2026-12-23.md:184-198`.

**Evidence:** `grep -rn "N1\b\|N2\b\|N3\b\|N4\b\|N5\b\|StagingOutcome\|DavTarget"
docs/planning/*.md docs/STATUS.md` returns **no hits**. The naming audit's
"Hand-off" section listed N1–N5 as the actionable readability work:

```
- N1 — P0: Extract `upload`'s staging/quota loop into a named …  (StagingOutcome)
- N2 — P1: Replace `serve`'s `head_only: bool` with a named mode
- N3 — P1: Group DAV handler path args into a `DavTarget` struct; rename `run`
- N4 — P1: Deduplicate `random_token` into one `pub(crate)` definition
- N5 — P2: Rename single-letter parser cursors in `jcloud-media`
```

**Why it hurts:** The audit series is the project's memory. A hand-off that is
never transcribed into `OPTIMIZATION_CANDIDATES.md` is effectively invisible to
the next agent — exactly how the P0 item (N1) went unaddressed while the tree
grew ~40 %. The commit-hash convention in `AGENTS.override.md` exists to make
drift cheap to detect; this is drift of the *planning* layer, not the code layer.

**Suggested fix:** Add an "N1–N5 (naming audit 2026-12-23, open)" section to
`docs/planning/OPTIMIZATION_CANDIDATES.md` with current status per item (see
1.2–1.6). Do **not** re-litigate the items themselves — they are settled; only
their tracking is missing.

### 1.2 N1 (P0) — `upload` quota loop still exits via `break true` / `break false` — **medium** (carried, P0)

**Location:** `src/web/files/upload.rs:251` (`break true`), `:262`
(`None => break false`).

**Evidence:**
```rust
// upload.rs:251
                                break true;
// upload.rs:262
                        None => break false,
```
There is no `StagingOutcome` enum anywhere in the tree
(`grep -rn StagingOutcome src/` → empty). The function *was* split out of
`files.rs` into `upload.rs` with `stage_multipart` / `check_upload_quota` /
`commit_upload` helpers, so the structural half of the concern improved — but
the boolean-trap loop the audit flagged is intact.

**Why it hurts:** `break true` / `break false` forces the reader to hold the
loop's exit convention in their head; the two booleans mean "quota ok" vs
"quota exceeded" but nothing in the name says so. A named
`enum StagingOutcome { Stored, QuotaExceeded, … }` makes the exit self-documenting.

**Suggested fix:** Introduce `StagingOutcome` and return it from the staging
loop; the caller matches on the variant. (This is N1 verbatim — do not redesign.)

### 1.3 N2 (P1) — `serve` still takes a `head_only: bool` boolean trap — **medium** (carried)

**Location:** `src/webdav/handlers.rs:499-502`.

**Evidence:**
```rust
pub(crate) async fn serve(
    headers: &HeaderMap,
    abs: &Path,
    head_only: bool,
) -> Result<HttpResponse, AppError> {
```
`head_only` is branched on in two places (the directory-HEAD 200 shortcut at
`:510`, and the body-suppression at `:550`).

**Why it hurts:** At the call site `serve(h, path, true)` the `true` is
meaningless without the signature; a named mode (`enum ServeMode { Get, Head }`)
removes the boolean trap the naming audit called out.

**Suggested fix:** N2 verbatim — replace `head_only: bool` with a named mode
enum.

### 1.4 N3 (P1) — DAV dispatcher is still `run` with adjacent positional path args — **medium** (carried)

**Location:** `src/webdav/handlers.rs:336`.

**Evidence:**
```rust
async fn run(
    req: HttpRequest,
    payload: actix_web::web::Payload,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    username: Option<&str>,
    rel_path_raw: &str,
    tree: DavTree,
) -> Result<HttpResponse, AppError> {
```
`run` was never renamed to `dispatch_dav`; `username` / `rel_path_raw` / `tree`
remain adjacent same-type-ish positional args (the N3 "swap silently" hazard).

**Why it hurts:** `run` is the most generic possible name for the 144-line DAV
method dispatcher; `username: Option<&str>` immediately followed by
`rel_path_raw: &str` is exactly the adjacent-`&str` pair the audit warned can
swap without a type error.

**Suggested fix:** N3 verbatim — group the path args into a `DavTarget` struct
and rename `run` → `dispatch_dav`.

### 1.5 N4 (P1) — `random_token` duplication got *worse* (now three copies) — **medium** (carried, regressed)

**Location:** `src/auth/app_passwords.rs:23` (`pub fn random_token`),
`src/auth/login_flow.rs:330` (`fn random_token`), `src/auth/sessions.rs:79`
(`fn app_passwords_random`); plus `src/config/mod.rs:309` uses `Alphanumeric`
inline for the instance id.

**Evidence:**
```rust
// app_passwords.rs:23
pub fn random_token(len: usize) -> String {
// login_flow.rs:330  (private, same body)
fn random_token(len: usize) -> String {
// sessions.rs:79  (third copy, different name)
fn app_passwords_random(len: usize) -> String {
```
The audit recommended collapsing to one `pub(crate)` definition. `random_token`
was made `pub` (good — it is now reused by `files/shares.rs` and
`api/apps/sharing.rs`), but `login_flow.rs` kept its own private copy and
`sessions.rs` grew a third, differently-named copy. Net: the duplication the
audit wanted removed has multiplied.

**Why it hurts:** Three functions, two names, one job (`Alphanumeric.sample_string`).
A reader auditing "where do tokens come from?" must find all three. The
`app_passwords_random` name in `sessions.rs` is especially misleading — it
generates the *session* secret, not an app password.

**Suggested fix:** N4 verbatim — one `pub(crate) fn random_token` in
`src/auth/` (the `app_passwords` copy is already `pub`); delete the `login_flow`
and `sessions` copies and call the shared one. Rename the session-secret call
site to `random_token` so the name stops lying.

### 1.6 N5 (P2) — single-letter parser cursors and abbreviated names all still present — **low** (carried)

**Location:** `crates/jcloud-media/src/exif.rs:43,58,77,90,127` (`o`,`f`,`v`,`v`,`n`);
`id3.rs:264,274,283` (`k`,`d`,`d`); `audio.rs:164,349` (`p`,`q`);
`src/web/share.rs:111` (`pct_encode`); `src/web/files/thumbs.rs:101`
(`thumb_flight`); `src/web/files/upload.rs:110` (`let p = parent…`).

**Evidence:**
```rust
// exif.rs:43
            let o = if le { le_u16(raw, 0) } else { be_u16(raw, 0) };
// upload.rs:110
        let p = parent.to_string_lossy().to_string();
```
None of the five N5 renames were applied.

**Why it hurts:** These are the *lowest*-severity items and the naming audit
already rated them ⚪; they are comment-carried, not name-carried. Listed here
only so the hand-off is closed out, not re-argued.

**Suggested fix:** N5 verbatim when convenient; batch with 1.2–1.5 if the
`jcloud-media` cursors are touched anyway.

### 1.7 `jcloud-media` public surface is 7 items, docs say 5 — **low** (doc drift)

**Location:** `crates/jcloud-media/src/lib.rs:30,36,135,175,250,273,302`;
`AGENTS.override.md` ("consumed only through its five public items
(`MetaEntry`, `media_kind`, `gather`, `cover_art`, `parse_duration_secs`)").

**Evidence:** `lib.rs` exports `parse_duration_secs`, `MetaEntry`, `media_kind`,
`duration_secs`, `gather`, `cover_art`, **and** `decode_image` — seven.
`AGENTS.override.md` and the crate-boundary rule still say five.

**Why it hurts:** The crate boundary is the single most-enforced architectural
rule in this repo; a stale count on that boundary invites an agent to "fix" the
crate back to five items or to route new format logic through the wrong item.

**Suggested fix:** Re-sync `AGENTS.md`/`AGENTS.override.md` and
`docs/reference/MEDIA_CRATE.md` to the current public surface, or document which
of `duration_secs` / `decode_image` are intended-public vs incidental.

---

## Theme 2 — Duplication & redundant abstractions

### 2.1 `etag_list_matches` exists twice with *divergent* semantics — **high**

**Location:** `src/webdav/handlers.rs:599` (`pub(crate)`) vs
`src/api/ocs.rs:67` (private).

**Evidence:**
```rust
// handlers.rs:599 — handles the "*" wildcard, strips quotes from `current`
pub(crate) fn etag_list_matches(requested: &str, current: &str) -> bool {
    let current = current.trim_matches('"');
    requested.split(',').any(|token| {
        let token = token.trim();
        token == "*" || { token.trim_start_matches("W/").trim_matches('"')
            .trim().eq_ignore_ascii_case(current) }
    })
}
// ocs.rs:67 — NO "*" handling; trims quotes from `current` inline per-token
fn etag_list_matches(requested: &str, current: &str) -> bool {
    requested.split(',').any(|token| {
        token.trim().trim_start_matches("W/").trim_matches('"').trim()
            .eq_ignore_ascii_case(current.trim_matches('"'))
    })
}
```

**Why it hurts:** Same name, two contracts. The DAV copy treats a
conditional-GET `If-None-Match: *` as a match; the OCS copy treats `*` as a
literal etag and returns false. A reader who has internalised one copy will
wrongly predict the other's behaviour, and a future "fix the etag matching"
change applied to one copy will silently diverge the two. This is the single
worst readability trap in the tree because the divergence is *semantic*, not
cosmetic.

**Suggested fix:** One `pub(crate) fn etag_list_matches` (the `handlers.rs`
copy, which is the RFC-correct one) consumed by both `webdav/` and `api/ocs.rs`.
If the OCS path genuinely must *not* honour `*`, give it a different name
(`etag_list_matches_no_wildcard`) so the difference is name-carried.

### 2.2 `xml_escape` copy-pasted five times — **medium**

**Location:** `src/webdav/handlers.rs:589` (`pub(crate)`),
`src/webdav/trashbin.rs:366`, `src/webdav/proppatch.rs:164`,
`src/webdav/reports.rs:735`, `src/api/ocs.rs:450`.

**Evidence:** All five bodies are byte-identical:
`s.replace('&',"&amp").replace('<',"&lt").replace('>',"&gt").replace('"',"&quot")`.
Only `albums.rs` imports the `handlers.rs` one; the other four are private
copies.

**Why it hurts:** Five definitions of a four-line pure function. The
`pub(crate)` one in `handlers.rs` is already the shared implementation — the
other four are redundant. A reader looking for "the xml escaper" finds five
hits and must check whether they agree (they do, today; nothing enforces that).

**Suggested fix:** Move `xml_escape` to a single `pub(crate)` location
(`src/webdav/mod.rs` or a tiny `src/webdav/xml.rs`) and delete the four private
copies; have `api/ocs.rs` import it.

### 2.3 Percent-encoding family — five functions, five names, drifting byte sets — **medium**

**Location:** `src/web/share.rs:111` (`pct_encode`),
`src/web/mod.rs:76` (`url_encode_path`), `src/web/mod.rs:95`
(`url_encode_component`), `src/webdav/storage.rs:48`
(`percent_encode_segment`, `pub`), `src/api/apps/search_providers.rs:134`
(`percent_encode`).

**Evidence:** Five functions that percent-encode a string, with **different**
unreserved sets — `search_providers.rs:134` notably leaves `/` unencoded while
the others encode it. `pct_encode` (share.rs) is the abbreviated name the
naming audit flagged (N5/#6) and it was never renamed.

**Why it hurts:** "Encode this path/component/segment" has five entry points and
no rule for which to use; the `/`-handling divergence in `search_providers` is
the kind of difference that bites when a provider URL is built from a path that
was encoded elsewhere. The naming audit already named `pct_encode` as the odd
one out.

**Suggested fix:** Consolidate to one canonical `percent_encode_segment`
(`storage.rs`, already `pub`) plus, if genuinely needed, one
`percent_encode_path` that documents the `/` exception. Delete `pct_encode`,
`url_encode_component`, and the `search_providers` private copy.

### 2.4 `mtime_epoch` duplicated — **low**

**Location:** `src/web/files.rs:243` (`pub(crate)`) and
`src/webdav/storage.rs:610` (private). Identical bodies modulo the
`std::time::` path prefix.

**Why it hurts:** Two definitions of a one-line metadata→epoch conversion; the
`pub(crate)` one in `files.rs` is the obvious shared home.

**Suggested fix:** Keep `files::mtime_epoch` (`pub(crate)`), delete the
`storage.rs` copy, import.

### 2.5 `http_date` vs `http_date_from_epoch` — two RFC-7231 formatters — **low**

**Location:** `src/webdav/storage.rs:1068` (`http_date`, takes `&Metadata`),
`src/webdav/reports.rs:729` (`http_date_from_epoch`, takes `i64`).

**Why it hurts:** Two functions formatting the same `%a, %d %b %Y %H:%M:%S GMT`
string from different inputs. Not wrong, but a reader maintaining date headers
must keep both in sync.

**Suggested fix:** Make `http_date` delegate to `http_date_from_epoch`
(`meta.modified()` → epoch → format), so the format string lives once.

### 2.6 `ResponseResult` trait is used exactly once — **low** (redundant abstraction)

**Location:** `src/web/files.rs:208-217` (trait + impl), single call site
`src/web/files.rs:201`.

**Evidence:**
```rust
/// Small helper so the Ok/Err branches above stay readable.
trait ResponseResult {
    fn error_response_fallback(self) -> HttpResponse;
}
impl ResponseResult for Result<HttpResponse, AppError> { … }
```
The identical `match result { Ok(r) => r, Err(e) => e.error_response() }` is
written *inline* in at least `photos_collection` (`handlers.rs:255-258`) and
every other handler that ends in `match result`. `AppError` already implements
actix `ResponseError`.

**Why it hurts:** A trait whose only purpose is to save four lines, used once,
while the same four lines are duplicated inline everywhere else. It adds a
concept (`ResponseResult`) that the reader must learn and that no other module
shares.

**Suggested fix:** Delete the trait; either (a) rely on actix's `Responder`
impl for `Result<HttpResponse, AppError>` so handlers can return the `Result`
directly, or (b) make `error_response_fallback` a single free function used
consistently by every handler instead of an inline `match` in some.

### 2.7 Ownership check duplicated four times with the same message template — **low**

**Location:** `src/webdav/handlers.rs:225` and `:384`,
`src/webdav/albums.rs:423` (`authed_albums_user`),
`src/webdav/trashbin.rs:384`.

**Evidence:** All four produce
`"path belongs to '{username}' but authenticated as '{}'"` via
authenticate-then-compare. `albums.rs:408 authed_albums_user` is a whole
helper that re-implements what `handlers.rs:384` already does inline.

**Why it hurts:** The "does this path belong to the authenticated user?" gate is
the security-critical DAV invariant; having four independent implementations
means a change to the rule must be made four times.

**Suggested fix:** One `pub(crate) fn ensure_owner(user, path_owner) -> Result<(), AppError>`
in `webdav/`, used by `run`, `photos_collection`, `authed_albums_user`, and
trashbin.

### 2.8 0600 secret-file writers duplicated — **low**

**Location:** `src/auth/sessions.rs:62` (`write_secret_file`) and
`src/config/mod.rs:331/342` (`write_instance_id_file`), both
`cfg(unix)`/`cfg(not(unix))` pairs that write a secret file mode `0600`.

**Why it hurts:** Two near-identical "write secret atomically with 0600"
implementations; a fix to the unix-mode path must be mirrored.

**Suggested fix:** One `pub(crate) fn write_secret_file_0600(path, bytes)` in
`auth/` or `config/`, used by both.

---

## Theme 3 — Misleading & stale doc comments

### 3.1 Photos stubs claim "no album storage exists yet" — albums are implemented — **high**

**Location:** `src/webdav/handlers.rs:201-208` (`photos_collection` doc),
`:261` (`photos_not_found` doc).

**Evidence:**
```rust
/// No album storage exists yet: answer an empty multistatus listing
/// only the collection itself, so the iOS app renders "no albums"
/// instead of failing on a 404. Album support is planned
/// (see `docs/planning/FEATURE_TRIAGE.md`).
pub async fn photos_collection(
```
But `src/webdav/albums.rs` is **777 lines**, migration `0008_photos_albums.sql`
exists, and `src/main.rs:182-199` routes `albums_collection` / `album_entry` /
`member_entry` **ahead of** the generic `{collection}` routes. Moreover
`docs/planning/FEATURE_TRIAGE.md` contains **zero** occurrences of "album"
(`grep -in album` → empty), so the doc's own cross-reference dangles.

**Why it hurts:** This is the most actively misleading comment in the tree. An
agent or maintainer reading `photos_collection` will conclude albums are
unimplemented and may "add" album support that already exists, or trust the
404-on-deeper-path behaviour without checking `albums.rs`. The stale
`FEATURE_TRIAGE.md` pointer sends the reader to a document that says nothing
about albums.

**Suggested fix:** Rewrite both doc comments to describe current behaviour
(`photos_collection` is the fallback PROPFIND for non-album Photos collections;
`photos_not_found` 404s deeper paths that are not albums), and point at
`albums.rs` / `docs/planning/PHOTOS_ALBUMS_PLAN.md` instead of the dangling
`FEATURE_TRIAGE.md` reference.

### 3.2 Two doc comments merged into one block above `photos_collection` — **medium**

**Location:** `src/webdav/handlers.rs:201`.

**Evidence:**
```rust
/// `/remote.php/dav/uploads/{username}/{upload_id}/{path:.*}`
/// `PROPFIND` on a Photos DAV collection
/// (`/remote.php/dav/photos/<user>[/albums|sharedalbums|places]`).
```
The first line is the `uploads_path` route doc (`/remote.php/dav/uploads/...`);
the next three lines are the `photos_collection` doc. They were concatenated —
the uploads doc belongs to `uploads_path` (`:269`), not to the Photos PROPFIND
handler.

**Why it hurts:** A reader sees an uploads URL above a Photos handler and must
reconstruct which doc line belongs to which function. `cargo doc` will render
the uploads path as if it documented `photos_collection`.

**Suggested fix:** Move the `/// /remote.php/dav/uploads/{username}/{upload_id}/{path:.*}`
line down to `uploads_path` (`:269`); leave `photos_collection` with its own
PROPFIND doc only.

### 3.3 `AppError::Internal(e.to_string())` drops context where siblings keep it — **low**

**Location:** `src/web/files/upload.rs:162`
(`let chunk = chunk.map_err(|e| AppError::Internal(e.to_string()))?;`) vs the
dominant pattern elsewhere, e.g. `thumbs.rs:197`
(`format!("ffmpeg spawn failed: {e}")`), `share.rs:298`
(`format!("share listing task join error: {e}")`).

**Why it hurts:** ~29 `AppError::Internal` sites; almost all wrap the error with
a context string, but `upload.rs:162` and a few others use bare `e.to_string()`,
so the resulting log line loses the "which operation failed" signal. Inconsistent
error *context*, not inconsistent error *type* (the type discipline is sound per
the 2026-12-23 errors audit).

**Suggested fix:** Give the bare `Internal(e.to_string())` sites a context
`format!` matching their neighbours. (Low — cosmetic, but it is a real
inconsistency in the one place the errors audit did not cover.)

---

## Theme 4 — Control flow & signatures

### 4.1 `main.rs::run()` is 446 lines — startup + 30-route table in one function — **medium**

**Location:** `src/main.rs:13-458` (`run`), with `init_tracing` at `:459`.

**Evidence:** `run()` performs config load → tracing init → `db::init_pool` →
`ensure_secret` → `ensure_instance_id` → three `tokio::spawn` background tasks
(`:53`, `:63`, `:81`) → and then a `HttpServer::new(move || { … })` closure
(`:91`) that registers ~30 routes inline. The route-registration block alone is
~250 lines.

**Why it hurts:** The longest function in the repo. A maintainer adding a route
must scroll past all of startup; a maintainer changing startup must scroll past
all of routing. The three spawned sweeps are anonymous closures with no names,
so "what background work runs?" requires reading the whole function.

**Suggested fix:** Extract (a) `fn configure_routes(cfg: &mut web::ServiceConfig)`
holding the route table, and (b) named `fn spawn_thumb_sweep(...)`,
`spawn_staging_sweep(...)`, `spawn_ssh_server(...)` for the three tasks. `run()`
then reads as an ordered list of named steps. This stays within `main.rs` /
`web/` per the AGENTS.md layout.

### 4.2 `settings::load_and_render_with` takes 8 params, 5 of them positional `String` messages — **medium**

**Location:** `src/web/settings.rs:84-95` (`#[allow(clippy::too_many_arguments)]`),
10 call sites across `settings.rs` and `admin.rs`.

**Evidence:**
```rust
#[allow(clippy::too_many_arguments)]
async fn load_and_render_with(
    req: &HttpRequest,
    pool: &sqlx::SqlitePool,
    config: &AppConfig,
    new_app_password: String,
    password_message: String,
    profile_message: String,
    shares_message: String,
    app_password_message: String,
) -> HttpResponse {
```
The wrapper `load_and_render` (`:62`) forwards `String::new()` for the last
param. Call sites pass bare `String::new()` / `"user re-enabled".to_string()`
positionally (`admin.rs:188,401`, etc.).

**Why it hurts:** Five adjacent `String` params that can swap silently
(`password_message` ↔ `profile_message` ↔ `shares_message` are all `String`).
The `#[allow(too_many_arguments)]` is the compiler telling you the signature is
carrying too much positional state.

**Suggested fix:** Bundle the four message `String`s into a small
`struct SettingsMessages { password, profile, shares, app_password }` (or an
enum of "flash message" variants) so the call sites are
`SettingsMessages { profile: "user re-enabled".into(), ..Default::default() }`.
Removes the allow-attr and the swap hazard.

### 4.3 `admin.rs::render_dashboard` reads an 8-field DB row by index — **low**

**Location:** `src/web/admin.rs:97`
(`sqlx::query_as::<_, (String, String, String, String, String, i64, i64, bool)>`),
mapped into `UserAdminRow` at `:149` via positional `r.4` / `r.5` / `r.6`
access.

**Evidence:** The query returns an anonymous 8-tuple; the mapping to the named
`UserAdminRow` struct (defined at `:39`) reads fields by index, so
`status`/`quota`/`used` are `r.4`/`r.5`/`r.6` with no name at the point of use.

**Why it hurts:** A named struct exists one screen away, but the row is consumed
positionally, so reordering the `SELECT` silently mis-assigns fields. The rest
of the admin code uses named `sqlx::FromRow` structs
(`EditTargetRow` at `:621`).

**Suggested fix:** Make the dashboard query `sqlx::query_as::<_, UserAdminRow>`
(or an intermediate named `FromRow` struct) so the field names are carried from
the query to the view model.

### 4.4 `ssh_rsync::serve` is a ~237-line connection handler — **low**

**Location:** `src/ssh_rsync/mod.rs:727` (function-length census).

**Why it hurts:** The largest function in `ssh_rsync/`; mixes the SSH accept
loop, channel handling, and the rsync bridge. `mod.rs` is 962 lines total and
also holds the path-rewriting and shell-tokenisation helpers.

**Suggested fix:** Split `ssh_rsync/mod.rs` into `ssh_rsync/{server,bridge,
tokenize}.rs` submodules (still under `ssh_rsync/` per AGENTS.md), moving the
tokeniser and path-rewriter out first — they are the most self-contained.

---

## Theme 5 — File size & cohesion (measured with `wc -l`)

Size alone is not the criterion; responsibility count is. Files below the line
are judged on how many *distinct* jobs they do.

### 5.1 `src/webdav/handlers.rs` — 1,524 lines, four responsibilities — **medium**

**Jobs:** (a) DAV route adapters (`files_root`, `site_root`, `dav_root`,
`uploads_root/id/path`, `photos_collection`, `photos_not_found`); (b) the
`dispatch`/`run` method dispatcher; (c) per-method handlers (`serve`,
`propstat`, `propfind`, `put`, `mkcol`, `delete`, `move_resource`,
`copy_resource`); (d) XML/ETag helpers (`xml_escape`, `etag_list_matches`,
`check_precondition`, `parse_oc_mtime`).

**What should split off & where:**
- **(d) XML/ETag helpers → `src/webdav/xml.rs`** (new module under `webdav/`).
  This also resolves 2.1/2.2: `xml_escape` and the canonical `etag_list_matches`
  get one home that `api/ocs.rs`, `trashbin.rs`, `proppatch.rs`, `reports.rs`
  can all import. Highest-value split.
- **`photos_collection` / `photos_not_found` → `src/webdav/albums.rs`** — they
  are Photos-tree stubs superseded by the album implementation; co-locating them
  with `albums.rs` makes the "albums exist" story one file instead of two
  (and fixes the 3.1 stale-doc context).
- **(c) `serve` + range/GET/HEAD body could move to `src/webdav/serve.rs`** if
  further trimming is wanted, but (a)+(b)+(d) are the core DAV surface and
  should stay.

### 5.2 `src/webdav/storage.rs` — 1,222 lines, ~7 responsibilities — **medium**

**Jobs:** (a) path jail (`resolve_within`, `canonical_root`,
`nearest_existing_ancestor`); (b) percent-encode; (c) ETag computation
(`etag_of`, `children_digest`, `propagate_*`); (d) index sync
(`sync_entry`, `sync_subtree`, `sync_tree`, `remove_metadata`); (e) quota
(`subtree_used_bytes`, `adjust_used_bytes`, `recompute_used_bytes`); (f) share
snapshots (`ShareSnapshot`, `snapshot_shares`, `restore_shares`); (g) HTTP
utilities (`RangePlan`, `parse_range`, `http_date`, `mime_for`,
`inline_xss_risk`).

**What should split off & where:**
- **(g) HTTP range/date/mime → `src/webdav/http.rs`** (new). `parse_range` /
  `RangePlan` are already consumed by `web/files.rs:164` and `web/share.rs:566`,
  so they are not really "storage" — they are HTTP protocol helpers that happen
  to live in storage. `http_date`/`mime_for`/`inline_xss_risk` likewise. This
  is the cleanest cohesion win.
- **(f) share snapshots → `src/db/` or `src/webdav/shares.rs`** — snapshot/
  restore is DB-shaped work, arguably `db/` per the AGENTS.md "SQLite tracks
  … shares" rule, but it is DAV-coupled; `webdav/shares.rs` is the safer split.
- **(a) the path jail** is the file's identity and should stay. (b)–(e) can
  stay together as "filesystem + index" once (g)/(f) leave.

### 5.3 `src/main.rs` — 627 lines, `run()` 446 — **medium** (see 4.1)

Cohesion is fine (it *is* startup); the issue is function length, not module
splitting. Split `run()` into named steps (4.1); no new module needed.

### 5.4 `src/webdav/albums.rs` — 777 lines, DB + DAV + XML mixed — **low/medium**

**Jobs:** album DB queries, DAV handlers (`albums_collection`, `album_entry`,
`member_entry`), path parsing, XML rendering, and the duplicated ownership gate
(2.7).

**What should split off & where:** the **album DB queries → `src/db/albums.rs`**
(per the AGENTS.md "SQLite tracks metadata, … shares" rule, `db/` is the natural
home for album SQL); keep the DAV handlers in `webdav/albums.rs`. Lower priority
than 5.1/5.2 because the file is coherent (it is all "albums").

### 5.5 `src/web/admin.rs` — 941 lines — **low**

Dashboard + user CRUD + archive/onboard/reindex + password + share-delete +
edit forms. Large but cohesive (it is all "admin UI"). The concrete fix is 4.3
(named row struct), not a module split. `edit_user_save` (227 lines) could be
lifted into a named sub-function but need not leave the file.

### 5.6 `crates/jcloud-media/` parsers — long functions, correct boundary — **low**

`id3.rs` 756 / `exif.rs` 634 / `audio.rs` 535 / `ebml.rs` 504 / `mp4.rs` 485.
Longest functions: `id3v2_parse` (335), `mp3_meta` (269), `ebml_meta` (244),
`riff_meta` (224), `mp4_cover` (172). These are flat binary-format parsers
where length is inherent; the readability issue is the **single-letter cursors**
(1.6 / N5), not the file sizes. The crate boundary (7 pub items, 1.7) is
respected and should stay. No split recommended.

### 5.7 Files that are *right-sized* (no action)

`web/files.rs` (319 — successfully de-monopolised), `webdav/reports.rs` (740,
cohesive SEARCH/REPORT), `web/share.rs` (685, cohesive public-share),
`web/settings.rs` (657, the issue is 4.2 not size), `db/mod.rs` (56),
`api/apps/*` (all < 430). Noted so the next audit does not re-flag them.

---

## Summary table

| # | Theme | Severity | Location | One-line fix |
|---|-------|----------|----------|--------------|
| 1.1 | Naming/process | medium | `OPTIMIZATION_CANDIDATES.md`, `STATUS.md` | Transcribe N1–N5 hand-off into planning docs |
| 1.2 | Naming | medium (P0, carried) | `upload.rs:251,262` | `StagingOutcome` enum for the quota loop (N1) |
| 1.3 | Naming | medium (carried) | `handlers.rs:499` | Named `ServeMode` replaces `head_only: bool` (N2) |
| 1.4 | Naming | medium (carried) | `handlers.rs:336` | `DavTarget` struct + rename `run`→`dispatch_dav` (N3) |
| 1.5 | Naming | medium (regressed) | `auth/{app_passwords,login_flow,sessions}.rs` | One `pub(crate) random_token` (N4) |
| 1.6 | Naming | low (carried) | `jcloud-media`, `share.rs:111`, `thumbs.rs:101`, `upload.rs:110` | N5 renames |
| 1.7 | Naming/doc | low | `jcloud-media/src/lib.rs`, `AGENTS*.md` | Re-sync "five public items" → seven |
| 2.1 | Duplication | **high** | `handlers.rs:599` vs `ocs.rs:67` | One RFC-correct `etag_list_matches` |
| 2.2 | Duplication | medium | 5× `xml_escape` | Single `pub(crate)` escaper |
| 2.3 | Duplication | medium | 5× percent-encode | One canonical encoder + documented `/` exception |
| 2.4 | Duplication | low | `files.rs:243`, `storage.rs:610` | Keep `files::mtime_epoch`, delete copy |
| 2.5 | Duplication | low | `storage.rs:1068`, `reports.rs:729` | `http_date` delegates to `http_date_from_epoch` |
| 2.6 | Redundant abstraction | low | `files.rs:208` | Delete single-use `ResponseResult` trait |
| 2.7 | Duplication | low | 4× ownership check | One `ensure_owner` helper |
| 2.8 | Duplication | low | `sessions.rs:62`, `config/mod.rs:331` | One 0600 secret-file writer |
| 3.1 | Misleading doc | **high** | `handlers.rs:201,261` | Rewrite "no album storage" → albums exist |
| 3.2 | Misleading doc | medium | `handlers.rs:201` | Un-merge the uploads/photos doc block |
| 3.3 | Error consistency | low | `upload.rs:162` | Add context to bare `Internal(e.to_string())` |
| 4.1 | Control flow | medium | `main.rs:13-458` | Extract `configure_routes` + named spawn fns |
| 4.2 | Signatures | medium | `settings.rs:84` | Bundle 4 message `String`s into a struct |
| 4.3 | Signatures | low | `admin.rs:97,149` | Named `FromRow` struct for dashboard query |
| 4.4 | Control flow | low | `ssh_rsync/mod.rs:727` | Split `ssh_rsync/` into submodules |
| 5.1 | Cohesion | medium | `webdav/handlers.rs` (1524) | → `webdav/xml.rs` + photos stubs → `albums.rs` |
| 5.2 | Cohesion | medium | `webdav/storage.rs` (1222) | → `webdav/http.rs` (range/date/mime) |
| 5.3 | Cohesion | medium | `main.rs` (627) | See 4.1 (function split, not module) |
| 5.4 | Cohesion | low/med | `webdav/albums.rs` (777) | Album SQL → `db/albums.rs` |
| 5.5 | Cohesion | low | `web/admin.rs` (941) | See 4.3; no split needed |
| 5.6 | Cohesion | low | `jcloud-media/*` | Cursors only (1.6); boundary correct |

**Counts:** 2 high · 11 medium · 14 low. No bugs; all findings are
readability/maintainability.

---

## Overall assessment

`my-jcloud` is a **readably-named, well-documented codebase with three
systemic leaks**: (1) copy-paste duplication that has *drifted* semantically
(`etag_list_matches`), (2) doc comments that have *staled* faster than the code
they describe (the Photos stubs denying that albums exist), and (3) a planning
hand-off that was never recorded, so the one P0 readability item from the
2026-12-23 audit has been invisible for four days. None of these are correctness
defects — the correctness and security waves own those — but each is cheap to
fix and expensive to leave, because each one misleads the next reader.

The highest-leverage single change is **5.1 + 2.1 + 2.2 together**: create
`src/webdav/xml.rs`, move the canonical `xml_escape` and `etag_list_matches`
there, and point `api/ocs.rs` / `trashbin.rs` / `proppatch.rs` / `reports.rs`
at it. That one module resolves the only *high*-severity duplication finding,
the five-copy `xml_escape`, and trims `handlers.rs` toward a single
responsibility. The second-highest is **3.1**: a two-line doc rewrite that stops
the tree from lying about whether albums exist.

Everything else is incremental: transcribe N1–N5 into the planning docs (1.1),
then action them in priority order (1.2–1.6); split `storage.rs`'s HTTP helpers
into `webdav/http.rs` (5.2); extract `main.rs::run()`'s route table and named
background tasks (4.1). The `jcloud-media` crate boundary and the de-monopolised
`web/files/` split are working as intended and should not be touched.