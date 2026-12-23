# Security Triage: Muse-Glimmer SEC-ARCH review (2026-12-20)

> **Status:** PLANNING · triage of the frozen review; item = review finding #.
> **Authoritative for:** current fix status of each review finding, verified
> against the code (not against the review's own claims).

Date: 2026-12-23 · Tree: `ca46b12` + security fixes (uncommitted) ·
Tests: 103/103 green · clippy `-D warnings` clean · `cargo fmt --check` clean.

## Verdict

**All seven Critical/High findings are FIXED** (2026-12-23). Post-review
commits (`ca46b12` media rework, `415c507` trixie base, D24 rsync path-rewrite
`1e8491b`, Caddyfile `Remote-*` stripping) improved usability and added one
defence-in-depth strip, but had fixed none of the findings; the fixes below
close each exploit path and are covered by regression tests.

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

## Medium / Low (not re-verified; triage when scheduling)

Chunked-upload quota bypass, symlink-loop walks (`sync_subtree`/`etag_of`/
`copy_tree`), no login rate limiting or password policy, no CSRF tokens
(`GET /logout` is state-changing), share-unlock cookie stores plaintext,
error-message leakage (sqlx/Io `to_string()` to clients), unbounded payload
sizes, `jcloud-media::gather()` whole-file RAM reads, `THUMB_FLIGHTS` growth,
heavy `std::fs` on async workers. Low items (OCS `id` escaping, login-flow
HTML interpolation, `files.html` `x-init` JS-context XSS, bootstrap race,
`OnceLock` capabilities) ride along with the fixes above where touched — the
`..` strictness from #2 also neutralises reflected-XSS vectors that needed
`..`-shaped payloads.

## Review checklist

- [x] All 7 Critical/High fixed with regression tests (103/103 green).
- [x] `cargo clippy --all-targets -- -D warnings` clean.
- [x] `cargo fmt --check` clean (whole tree — the pre-existing drift in
  `src/`/`tests/` was formatted in the same pass; the older STATUS.md note
  about two untouched unformatted files is superseded).
- [x] Docs updated: README config table, CONFIG_AND_PODMAN.md, STATUS.md.
- [ ] Commit + push (user decision).