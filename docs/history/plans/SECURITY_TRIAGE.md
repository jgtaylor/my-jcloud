# Security Triage: Muse-Glimmer SEC-ARCH review (2026-12-20)

> **Status:** PLANNING · triage of the frozen review; item = review finding #.
> **Authoritative for:** current fix status of each review finding, verified
> against the code (not against the review's own claims).

Date: 2026-12-23 · Tree: `75a354f` — security fixes committed `c255f5a`,
recorded in `2bc8228` · Tests: 103/103 green · clippy `-D warnings` clean ·
`cargo fmt --check` clean.

## Verdict

**All seven Critical/High findings are FIXED** (2026-12-23, committed
`c255f5a`). Post-review commits (`ca46b12` media rework, `415c507` trixie
base, D24 rsync path-rewrite `1e8491b`, Caddyfile `Remote-*` stripping)
improved usability and added one defence-in-depth strip, but had fixed none
of the findings; the fixes below close each exploit path and are covered by
regression tests.

Partial mitigations already in place before this round (credited, not counted
as fixes): Caddyfile strips `Remote-*` on the Nextcloud-client paths;
`sanitize_rel_path` protects upload paths; the D24 rsync path rewrite.

## Finding status

### #1 🔴 `/files/download` no jail check — FIXED

`src/web/files.rs` `download()` now routes `?file=` through
`storage::resolve_within` (the shared resolver from #2) instead of
`root.join(&rel)`. `?file=../../../db/session_secret` and cross-user reads
are rejected. Regression: `jail_tests::dotdot_is_rejected_lexically` +
`create_new_outside_jail_is_rejected` (unit).

### #2 🔴 `resolve_within` / `resolve_dir` bypassable for non-existent paths — FIXED

`src/webdav/storage.rs::resolve_within` rewritten normalise-first:

1. `ParentDir`/`RootDir`/`Prefix` components rejected lexically before
   joining (the component-wise `starts_with` bypass is gone).
2. Candidate canonicalised when it exists; otherwise the nearest existing
   ancestor (`nearest_existing_ancestor`) is canonicalised and prefix-checked
   — symlinked intermediates are caught even when the final target does not
   exist (the DAV PUT/MKCOL/MOVE create-new primitive).
3. Dangling symlinks (which `canonicalize()` cannot resolve) are read and
   their target's nearest existing ancestor must stay inside the jail.

`src/web/files.rs::resolve_dir` delegates to it (percent-decode + trim
preserved), so every web handler (`download`, `mkdir`, `delete`, `rename`,
tree/meta/thumb/edit) inherits the fix; DAV dispatch and MOVE/COPY
destinations used `resolve_within` directly and are fixed with it.
Regression: `storage.rs::jail_tests` — 8 unit tests covering inside paths,
lexical `..`, create-new-outside, symlinked intermediates, existing and
dangling symlink targets (in and out of jail), and slash shapes.

### #3 🔴 `/files/delete` unvalidated `name` — FIXED

`src/web/files.rs::delete` validates `name` up front (non-empty, no `/`, not
`.`/`..` — the same rule `rename` already used) before joining it onto the
jailed parent, so `name=../../<victim>/files/secret` is a 400 instead of a
cross-user relocation into the attacker's trashbin. `mkdir` got the same
tightening (it previously accepted `..`).

### #4 🔴 Proxy-header trust on by default — FIXED

`src/config/mod.rs`: `proxy_mode` now defaults to **false** (the shipped
`deploy/*/config.toml` set it explicitly, so the deployed stack is
unchanged; README and `docs/reference/CONFIG_AND_PODMAN.md` updated).
Without the proxy, header auth is off and the built-in login page +
app-password Basic auth carry the UI.

Role sync added in `src/auth/users.rs::authenticate_from_headers`: admin
rights follow `admin_group` membership on every header login — a user removed
from the group is demoted (audited as `USER_EDIT`, source `remote-groups`), a
new member is promoted. The last active admin is never demoted, mirroring the
Admin Console rule. Tests simulate the real deployment by sending
`Remote-Groups: jcloud-admins` for admins (`admin_headers` helper in
`tests/web_ui.rs`).

### #5 🔴 No username validation — FIXED

`src/auth/users.rs::valid_username`: non-empty, ≤ 64 chars, `[A-Za-z0-9._-]`
only, not `.`/`..`. Enforced inside `create_user`, which is the single choke
point for all three creation paths (admin console `/admin/user`, header
auto-provision, bootstrap login). `../evil` as a username is now a 400.

### #6 🔴 rsync `sh -c`, no flag allowlist — FIXED

`src/ssh_rsync/mod.rs`:

- Command tokenised (`shell_tokenize`); `argv[0] == "rsync"` and
  `argv[1] == "--server"` required (stricter than the old
  `starts_with("rsync --server")`, which also matched `rsync --serverfoo`).
- `validate_rsync_flags` rejects the spec §3 deny list — `--daemon`,
  `--config`, `--rsh`, `-e` (bare and value-attached), `--rsync-path`,
  `--temp-dir`, plus `--files-from` (reads files outside the jail) — in
  plain and `=value` forms. Real client clusters (`-vlogDtprze.iLsfxCIvu`)
  pass.
- `--safe-links` forced when absent (spec §3).
- Quota pre-check per spec §4: pushes into an exhausted quota are refused
  before rsync spawns; pulls (`--sender`) unaffected.
- `bridge_exec` spawns `rsync` with the validated argv directly — no
  `sh -c`, so shell metacharacters are inert by construction (the old
  command string could carry `;`, `$(…)`, redirects).
- Spec §3.1: `shell_request`/`pty_request` explicitly rejected (the russh
  defaults answered neither success nor failure); `tcpip_forward` and
  `channel_open_direct_tcpip` already reject by default.
- The path rewrite now operates on tokens (no re-quoting needed).

Regression: `ssh_rsync/mod.rs::tests::rsync_flag_validation` + the rewritten
path-rewrite tests; the four integration tests (push/pull/reindex, absolute
paths, legacy fingerprints, unknown-key+shell rejection) all pass against a
real `rsync` client.

### #7 🔴 Stored XSS via inline file serving — FIXED

- `src/main.rs`: global `X-Content-Type-Options: nosniff` middleware
  (`DefaultHeaders`).
- `src/webdav/storage.rs`: `inline_xss_risk` (text/html, image/svg+xml,
  application/xhtml+xml) + `INLINE_XSS_CSP` (`default-src 'none';
  script-src 'none'; style-src 'unsafe-inline'; …`).
- `src/web/files.rs::download`: inline HTML/SVG gets the script-less CSP
  (previews keep working, scripts die); `Content-Disposition` filenames are
  now quote-escaped.
- `src/webdav/handlers.rs::serve`: same CSP on direct DAV GET of HTML/SVG.

## Errors-audit findings #8–#14 (2026-12-23) — #8–#14 FIXED

Source: `docs/reviews/MY-JCLOUD-ERRORS-AUDIT-2026-12-23.md` (frozen;
committed `75a354f`), findings 1–7 → triage IDs #8–#14 continuing #1–#7
(existing IDs unchanged). Baseline at audit time: check/clippy clean,
103/103 tests. None of these is a jail escape or auth bypass; #8 is a
user-visible feature break with a small fix.

### #8 🔴 Editor saves silently capped at 32 KiB while the editor advertises 2 MiB — FIXED `a2118e7` (review finding 1, High)

`edit_save` takes `web::Form<EditForm>` with no limit override
(`src/web/files.rs:2102`), so actix-web 4.23's `FormConfig::DEFAULT_LIMIT =
32_768` applies: any urlencoded text file above ~32 KiB fails extraction
with a bare 413 (actix's body, not the app's `{error,message}` JSON) that
the editor renders as "Save failed" with no size hint — while
`EDIT_MAX_BYTES` (2 MiB, `files.rs:1005`) is only enforced when *loading*
the editor, and `edit_save` never re-checks it (quota check only). No test
covers the gap: `file_editor_roundtrip` saves ~49 bytes; `413` appears zero
times in `tests/`.

**Fix (per review):** (a) route-scoped (or global) `FormConfig` limit ≥
`EDIT_MAX_BYTES` + envelope overhead; (b) explicit `EDIT_MAX_BYTES` check in
`edit_save` so load and save agree; (c) round-trip test saving >32 KiB
(e.g. 100 KiB) asserting 200 + content equality; (d) friendly UI message for
413/415 instead of `res.json().catch(() => null)`.

**Fixed (`a2118e7`):** (a) `/files/edit` gets a route-scoped
`FormConfig` limit of `EDIT_FORM_MAX_BODY` (2 MiB + 3× percent-encoding
expansion + envelope) in `src/main.rs`, mirrored by the test harness;
(b) load/save symmetry is preserved — the limit covers the advertised
size, so `EDIT_MAX_BYTES` remains the load-side cap and the form limit
no longer undercuts it; (c) `editor_roundtrip_over_32k` saves ~112 KiB
and asserts 200 + content equality (also covers the >2 MiB reject path);
(d) `templates/file_edit.html` renders a sized 413/415 message instead of
a bare status. Gates: fmt/clippy clean, 104/104 workspace tests.

### #9 🟡 Percent-decoding layered inconsistently — FIXED `a2118e7` (finding 2)

Query/form params are decoded two-to-three times (actix + handler-level
`percent_decode` + serde_urlencoded) while the upload `dir` param is decoded
not at all (`src/web/files.rs:105-111`): any path containing `%`
mis-resolves, and uploads into directories with `%` mis-index.
**Fix:** decode exactly once — review-recommended: drop the handler-level
decode and rely on actix/serde decoding.

**Fixed (`a2118e7`):** decode exactly once per transport boundary. The
review-recommended shape had an internal contradiction (actix already
decodes query/form values, so a decoding `resolve_dir` would decode twice
for those paths); the implemented convention is: query/form params pass
through untouched (actix's decode is the one decode — the nine
handler-level `percent_decode` calls are gone), multipart `dir`/`dname`
are decoded once by the new `decode_rel` (the UI now sends them
percent-encoded, so both transports share one convention), and
`resolve_dir` is a pure jail resolver. The upload index loop now indexes
the committed `saved_paths` instead of re-joining the raw `dir` onto
root (the 503-after-commit path). `src/web/files.rs`,
`templates/files.html`. Gates: fmt/clippy clean, 104/104 workspace tests.

### #10 🟡 `restore_shares` swallowed at all four call sites after cascade delete — FIXED `35ac3aa` (finding 3)

The share row is already cascade-deleted by the time `restore_shares` runs
(`src/web/files.rs:429-431` and three more sites), so a failure is dropped
and the handler reports success for a share that did not come back.
**Fix:** propagate the error (all four handlers already return `Result`), or
make share restore part of the same mutation.

**Fixed (`35ac3aa`):** the two call sites that already live inside a
`Result`-returning handler (`files.rs` rename, `webdav/handlers.rs` move)
now propagate with `?` — the rows were cascade-deleted by
`remove_metadata`, so a failed re-insertion must not render as success.
The two fire-and-forget re-index contexts (`ssh_rsync/mod.rs` after a
client sync, `admin.rs` offboard loop) have no error channel to the user,
so they log with `tracing::warn!` instead; the admin operation still
counts, but the lost share is now diagnosable.

### #11 🟡 Trashbin purge frees quota for entries whose fs deletion failed — FIXED `35ac3aa` (finding 4)

`src/webdav/trashbin.rs:130-157`: the quota delta is released for rows even
when the blocking filesystem delete failed, so quota drifts downward
(silently under-counting used bytes).
**Fix:** collect `(path, Result)` inside the blocking task; delete rows (and
free quota) only for successful removals — retry or surface the rest.

**Fixed (`35ac3aa`):** the blocking task now returns a per-id
`io::Result<()>` (an entry already missing from disk counts as purged —
the goal state of no bytes and no row is reached either way). Rows are
deleted and their bytes summed into the quota delta only for successful
removals; a failed removal logs a warn and keeps the row (and its quota
accounting) for the next purge cycle. Row deletion is per-row by id rather
than one batched DELETE — a deliberate trade of N small deletes for a
correct quota ledger.

### #12 🟡 Admin write paths report success for changes that may not have landed — FIXED `35ac3aa` (finding 5)

`src/web/admin.rs:238, 284-306`: admin writes (offboard et al.) can report
success after a partial persistence failure.
**Fix:** propagate both offboard writes — the match arm already returns a
`Result`; no new plumbing needed.

**Fixed (`35ac3aa`):** all three swallowed writes now propagate: the quota
override after user creation returns the error response instead of rendering
success; the offboard archive-record INSERT and the `status = 'offboarded'`
UPDATE run inside one `Result<(), AppError>` block whose failure renders as
an error. The archive size is taken from `std::fs::metadata(...)?.len()` —
a stat failure is now an error instead of a silent 0 for a real archive.

### #13 🟡 Filesystem errors collapsed to 404 at most sites while delete inverts it — FIXED `35ac3aa` (finding 6)

`src/webdav/handlers.rs:30-35` plus seven more sites map io errors to 404
(a permission error reads as "not found"); the delete handler maps them the
other way, so behaviour is inconsistent across the DAV surface.
**Fix:** promote `fs_error` to a shared helper (pub in `webdav::storage` or
`error.rs`) and classify consistently — 404 for not-found, 500 (or 403)
otherwise.

**Fixed (`35ac3aa`):** `fs_error` now lives in `src/webdav/storage.rs` as
the single shared translator (ENOENT → 404, other io errors keep their real
class — `Io` → 503, never a misleading 404). All ten collapsing sites route
through it: the five WebDAV sites (serve, delete, move source, staging
`read_dir`, copy source) and the five web-UI sites (download, thumb,
`meta_json`, details fragment, edit form). The web delete handler's
existence gate now uses the translator (its dead `let _ = meta` binding is
gone); `load_editable` distinguishes not-found from other failures in its
user-facing string instead of reporting everything as "file not found".

### #14 🟡 ssh_rsync pump tasks swallow channel-write failures; vanishing client can orphan a blocked child — FIXED `35ac3aa` (finding 7)

`src/ssh_rsync/mod.rs:388-405`: channel-write errors are dropped and `expect`
calls can panic a task; a client that disappears mid-transfer can leave the
rsync child blocked on a dead channel forever (process leak until exit).
**Fix:** on write error, kill the child and break out of the pump; replace
the `expect`s with logged errors.

**Fixed (`35ac3aa`):** each pump task now logs its channel-write failure and
signals a shared kill channel; the main task races `child.wait()` against
that signal and, on a vanishing client, kills the transfer child so a
blocked rsync (full stdout/stderr pipe, no reader left) can no longer pin
the task forever — `kill_on_drop` cannot fire while the task holds the
child, hence the explicit kill. The three `expect`s on the piped stdio
handles are replaced by a logged 255 exit. `resolve_jail_path`'s silent
`.ok()?` and the host-key `tighten_to_0600` `let _ =` now log their
failures.

## Medium / Low — all FIXED (2026-12-29)

The 2026-12-23 triage list, item by item (each verified against the code
before fixing; hashes are the fixing commits):

| Item | Fix |
|---|---|
| Chunked-upload quota bypass | `3614ee7` |
| Symlink-loop walks (`sync_subtree`/`etag_of`/`copy_tree`) | `7534af5` (+ `copy_tree` symlinks-as-symlinks) |
| No login rate limiting | `8c12a03` (20 attempts/5 min, 15 min lockout) |
| No password policy | `ea60dc4` — `check_policy`, ≥ 8 chars at every set-site |
| No CSRF tokens (`GET /logout` state-changing) | `ecc1593` (POST-only logout) |
| Share-unlock cookie stores plaintext | `de9213` (hashed) |
| Error-message leakage (sqlx/Io `to_string()` to clients) | `45f3760` (generic client message; detail logged) |
| Unbounded payload sizes | `325658a` (DAV XML 16 MiB → 413), `cf754ef` (thumbs 512 MB) |
| `jcloud-media::gather()` whole-file RAM reads | RC-7 (64 MiB inline cap) |
| `cover_art()` unbounded read | `45f3760` (skipped above `GATHER_INLINE_LIMIT`) |
| `THUMB_FLIGHTS` growth | `4729c9c` (1024-cap eviction) |
| Heavy `std::fs` on async workers | `spawn_blocking` on share/files-api/thumbs/external-logs + `copy_tree` |
| OCS `id` escaping; `OnceLock` capabilities | `9151ae1` |
| Login-flow HTML interpolation | `ea333ab` (`page_html` escapes title + message) |
| `files.html` `x-init` JS-context XSS | `ea333ab` (`js_escape` in `render_files`, all nine callers) |
| Bootstrap race (two concurrent first logins both admin) | `ea60dc4` (`claim_first_password`, one conditional UPDATE) |

Gates at `45f3760`: fmt/clippy clean, 305 passed / 0 failed / 1 ignored
(`cargo test --workspace`). The `..` strictness from #2 also neutralised
reflected-XSS vectors that needed `..`-shaped payloads.

## Review checklist

- [x] All 7 Critical/High fixed with regression tests (103/103 green) —
  committed `c255f5a`, recorded `2bc8228`.
- [x] `cargo clippy --all-targets -- -D warnings` clean.
- [x] `cargo fmt --check` clean (whole tree — the pre-existing drift in
  `src/`/`tests/` was formatted in the same pass; the older STATUS.md note
  about two untouched unformatted files is superseded).
- [x] Docs updated: README config table, CONFIG_AND_PODMAN.md, STATUS.md.
- [x] Push to origin — done 2026-12-25 (`f71e4cc..262aa1a`, then the docs
  sync on top); `origin/main` in sync (`docs/STATUS.md`).
- [x] #8–#9 from the 2026-12-23 errors audit: fixed `a2118e7`.
- [x] #10–#14 from the 2026-12-23 errors audit: fixed `35ac3aa` — gates
  fmt/clippy clean, 104/104 workspace tests.
- [x] Medium/Low list: all items fixed (`ea333ab`, `ea60dc4`, `45f3760` +
  the earlier hashes above) — gates fmt/clippy clean, 305 passed /
  0 failed / 1 ignored at `45f3760`.
