# AUDIT 2026-12-27 — Security

> **Scope:** deep security audit of `my-jcloud` @ `f663f7f` (main).
> **Method:** delegated subagent (50 tool calls; hit iteration cap before
> writing this file — findings reconstructed from its structured payload by
> the parent, who spot-verified the headline LIKE finding against the tree).
> **Gate at audit time:** 179/179 tests, clippy 0, fmt clean (re-run by the
> correctness-audit sibling, exit 0).
> **Prior art (NOT re-reported):** `docs/planning/SECURITY_TRIAGE.md` #1–#14
> (all closed), `docs/reviews/Muse-Glimmer-SEC-ARCH-REVIEW.md`,
> `docs/reviews/JCLOUD-MEDIA-AUDIT-2026-12-22.md`.

## Overall assessment

The codebase is in good shape on the surfaces examined. Every prior
Critical/High fix that could be cheaply re-verified still holds, and the
request-path SQL is fully bound-parameterised. **No new critical or high
findings.** The only medium is the unescaped-LIKE-wildcard family in
`storage.rs` (quota drift + silent loss of sibling public shares when folder
names contain `_` or `%`; worst case a folder named `%` wipes a user's index
and over-decrements quota until re-index). The remaining items are low-
severity robustness nits.

## Findings

### S-1 (medium) — Unescaped LIKE wildcards in rel_path/prefix patterns over-match siblings

- **Location:** `src/webdav/storage.rs:631-639` (`remove_metadata`),
  `:652-659` (`subtree_used_bytes`), `:722-733` (`snapshot_shares`).
  Contrast the correct pattern already in the tree:
  `src/webdav/reports.rs:196-201` (`escape_like`) and `:114-116`/`:135-137`
  (`ESCAPE '\\'`).
- **Evidence:** `remove_metadata`:
  `"DELETE FROM files_metadata WHERE user_id = ? AND (rel_path = ? OR rel_path LIKE ?)"`
  with `.bind(format!("{rel_path}/%"))` — no `escape_like`, no `ESCAPE`
  clause. Same pattern in `subtree_used_bytes` (`format!("{rel_path}/%")`)
  and `snapshot_shares` (`format!("{prefix}/%")`).
- **Why it matters:** SQLite LIKE treats `_` and `%` inside the pattern as
  wildcards. A folder named `my_folder` yields pattern `my_folder/%`, whose
  `_` matches any char, so it also matches sibling `myXfolder/...`.
  Consequences: (1) DELETE over-deletes sibling index rows; (2)
  `subtree_used_bytes` returns a quota delta that includes the sibling
  subtree, so `users.used_bytes` drifts; (3) `snapshot_shares` captures the
  sibling's public shares, but `restore_shares` (`storage.rs:768-782`) only
  re-maps rows whose rel_path starts with `{from}/` — sibling shares hit
  `continue` and are dropped, so public share links to `myXfolder/*` die
  during a move/re-index of `my_folder`. Worst case: a folder literally
  named `%` produces pattern `%/%`, matching every row — deleting it wipes
  the user's whole index and decrements quota by the entire tree while the
  files remain on disk (heals only on re-index).
- **Fix:** route rel_path/prefix through an escape_like helper (reuse or
  promote `reports.rs:197`) and add `ESCAPE '\'` to the three LIKE clauses;
  keep the `rel_path = ?` exact branch as-is.
- **Note:** independently found by the correctness audit as its SQL finding
  (same lines, same mechanism) — corroborated, and the codebase's own IRL
  tests show `%` in filenames is a real shape.

### S-2 (low) — `parse_oc_mtime`: negation of `i64::MIN` saturating cast

- **Location:** `src/webdav/handlers.rs:705-717`.
- **Evidence:** `let secs = secs.trunc() as i64;` (f64→i64 cast saturates at
  `i64::MIN` for very negative headers) then
  `SystemTime::UNIX_EPOCH.checked_sub(Duration::from_secs((-secs) as u64))`
  — `-secs` overflows when `secs == i64::MIN`: panic in debug builds (500
  via assert), wrap in release (`checked_sub` then returns None → 400, safe).
- **Why it matters:** a crafted `X-OC-Mtime: -9e18` header on PUT/MOVE/
  assembly panics a debug-assert build; release degrades gracefully.
  Cosmetic/robustness only. (Also reported by the correctness audit.)
- **Fix:** use `secs.unsigned_abs()` with a sign branch, or clamp secs to a
  sane epoch range before negating.

### S-3 (low) — SEARCH pagination: `count + 1` overflow on hostile `d:nresults`

- **Location:** `src/webdav/reports.rs:330` (limit parse), `:468-470`
  (paginate arithmetic), `:96` (clamp).
- **Evidence:** `"limit" | "nresults" => parsed.limit = text.parse().ok()`
  accepts `i64::MAX`; then `let count = paginate_count.max(parsed.limit
  .unwrap_or(paginate_count)); (count + 1, paginate_offset)` — `count + 1`
  overflows i64 (debug panic / release wraps to `i64::MIN`; the later
  `hits.truncate(count as usize)` guard then no-ops). The query itself is
  safe because `query_files` clamps (`q.limit.clamp(1, MAX_LIMIT)`,
  `reports.rs:96`).
- **Why it matters:** an authenticated client sending `X-NC-Paginate: true`
  plus a SEARCH body with `d:nresults` near `i64::MAX` 500s a debug build;
  release serves a full page. Robustness nit.
- **Fix:** `count.saturating_add(1)`, or clamp count to MAX_LIMIT before the
  +1.

### S-4 (low) — OCS capabilities interpolate config values unescaped; user profile id unescaped

- **Location:** `src/api/ocs.rs:205-214` (`capabilities_payload`),
  `:382-405` (`render_user_profile`, esp. line 396 `id = user.username`).
- **Evidence:** `<version>{version}</version>` and
  `<server><version>{version}</version><product ... url=\"{url}\" /></server>`
  interpolate `config.server.version` / `config.server.external_url` raw;
  `render_user_profile` escapes display_name and email but emits
  `<id>{id}</id>` with the raw username.
- **Why it matters:** config-sourced (e.g. `MYJCLOUD_*` env override), so
  not request-controlled: a `"` or `&` in external_url breaks the OCS XML
  attribute/element for every client. The raw username is currently safe
  only because `valid_username` restricts the charset to `[A-Za-z0-9._-]` —
  matches the already-open triage item "OCS id unescaped"; report as
  confirmed-still-open, not new.
- **Fix:** xml_escape version/url (and username for consistency); cheap,
  removes the config-injection footgun.

## Prior fixes verified still holding

- `storage.rs:132-188` `resolve_within` — normalise-first lexical component
  filter + nearest-existing-ancestor canonicalisation + dangling-symlink
  target check; `jail_tests` (`storage.rs:1105+`) cover the SEC-ARCH #2
  escape cases. **Holds.**
- `storage.rs:16-21` `fs_error` — ENOENT mapped to 404 (errors-audit #13).
  **Holds.**
- `api/avatar.rs:268-275` — size stem parse + clamp(MIN_SIZE=16,
  MAX_SIZE=1024) bounds the RgbaImage allocation; render_png arithmetic
  (block_w ≤ 23·scale for ≤2 initials, saturating_sub origins, put_pixel
  bounds) cannot panic. **Holds.**
- `storage.rs:1013-1065` `parse_range` — `value.get(..6)` guards the
  `&value[6..]` slice (char-boundary safe), u64 parses via `.ok()?`,
  `total.saturating_sub`; no panics, total==0 → Unsatisfiable. **Holds.**
- `webdav/reports.rs:91-183` `query_files` — QueryBuilder, all values bound,
  escape_like + `ESCAPE '\'` on term/base/mime patterns (the LIKE-escape gap
  is storage.rs only). **Holds.**
- `webdav/proppatch.rs:121-148` — only `oc:favorite` writable, value must be
  `"0"`/`"1"`, per-property 403 propstat, href xml_escaped, 207. **Holds.**
- `api/ocs.rs:56-61` — OCS-APIRequest gate → 412 PreconditionFailed.
  **Holds.**
- `error.rs:104-123` — JSON error envelope with Basic challenge on 401;
  message leaks io/sql strings (known open triage item, not new).

## Budget-limited unverified (follow-up if desired)

- `auth/direct_token.rs:98,100` `.unwrap()` sites — not confirmed whether
  test-only or request-path; verify before reporting as a finding.
- `web/files/upload.rs` multipart `name` sanitisation (names containing `/`
  or `..` into staging) — body pruned this window; earlier-window read
  suggested hidden-dir staging but the sanitisation line could not be
  re-confirmed.
- `web/share.rs` unlock-cookie signing (HMAC vs plain token cookie) and
  `/s/{token}/download` password(403)/expiry(410) enforcement.
- `webdav/handlers.rs` `put()` mid-write quota-overflow partial-file
  truncation (~line 1028).