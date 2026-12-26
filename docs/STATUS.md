# Status — my-jcloud

> **Status:** STATUS — current snapshot only. Rewrite wholesale; the full
> work log lives in `docs/history/PROJECT_STATUS.md` (append-only).
> **Authoritative for:** where the project stands right now.
> **Last verified:** 2026-12-26 · commit `e3c65ec` (main; F-2 photos
> albums + Round 2 rendering fixes (`697f64d`, `efb45a0`, `f87066d`) +
> Round 2b SEARCH page-size (`b4baa8d`, `e091d6f`) + HEIC previews
> (`e18164b`) + RC-7 video-preview OOM fix (`8a84f7c`) — deployed as
> **0.1.0-16** 21:51 CET, production-proven (cold preview 200/0.45 s, RSS
> flat, NRestarts 0) · Round 4: album root cause found + fixed (`e3c65ec`,
> single 200 propstat — see CLIENT_REFERENCE.md Round 4 addendum),
> 0.1.0-17 packaging/deploy + on-device confirmation pending · clean tree

## Commit-hash convention (new, 2026-12-23)

Every completion claim in this file and `planning/*` must cite the commit
that delivered it (e.g. "fixed — `c255f5a`"); every open claim must cite the
hash the tree was at when the claim was last verified. Two drift classes then
become cheap to detect and repair:

- A **"done" claim with no hash** (or a hash whose tree lacks the work) is
  unverifiable — check `git show <hash> --stat` / `git log <hash>..HEAD`.
- An **"open" claim whose cited hash is behind HEAD** is stale by
  construction — `git log <hash>..HEAD --oneline -- <relevant paths>` gives
  exactly what changed since the claim, and the snapshot gets re-synced in
  the same pass.

This extends the existing "Last verified: date + commit" rule for reference
docs to *every* status claim. The 2026-12-23 audit suite found the docs
calling committed work "uncommitted" in five places precisely because bare
prose drifts faster than hashes; from now on the hash is the claim.

## Product vision (one paragraph)

A **lightweight, high-performance, Nextcloud-compatible cloud storage server**
in Rust — zero-bloat file sync, WebDAV compatibility with official
Nextcloud desktop/mobile clients, rsync-over-SSH, clean Caddy + Authelia
integration, single-binary delivery, filesystem-as-source-of-truth with
SQLite indexing. Full statement: `docs/history/PROJECT_STATUS.md` §1.

**"MVP done"** requires: (1) an official desktop client completes a live sync
session, (2) Android completes Login Flow v2 without the spurious alert (M9),
(3) all six roadmap phases implemented and wired. **Achieved 2026-12-24 —
user sign-off; see "Bottom line".**

## Where we are

| Area | Done | Notes |
| --- | --- | --- |
| Roadmap phases 1–6 | ~100% | All implemented and running |
| MVP protocol parity (M1–M11) | 100% | Source-verified; live client verification complete: V1 done (2026-12-23 sign-off); **V2 signed off (2026-12-24)** — iOS completed Login Flow v2 end to end on production `0.1.0-3` (`88ff6ea`, `ee92e4e`, `b94cdf4`, `e5d2828`, `d1dd158`) |
| Web UI | ~97% | Tree view, detail pane, context menu, DnD upload, editor, trashbin, share panels; live-verified at 100k-file scale; in-UI move missing |
| rsync-over-SSH | ~100% | Working + indexed on disconnect; D24/D25 done (`c255f5a`, `d8fdd2c`) |
| Deployment (Caddy/Authelia/Podman) | ~100% | Templates + Containerfile + compose + dev-pod stack (`ca46b12`) + Debian package (`c4f8271`, feature D26 — produced on every build); production runs **`0.1.0-16`** (installed 2026-12-26) behind an **Apache2 reverse proxy** (Caddy + Authelia configured in-repo, not yet deployed); no known gaps |
| Protocol hardening (D1–D15) | ~60% | D1–D3, D5–D8, D11, D15 done; M8 done (`6b8b64c`, flipped 2026-12-25); 6 low-impact items remain |
| Product features (D16–D26) | ~40% | D18 favorites (`028fdf2`), D24/D25 (`c255f5a`, `d8fdd2c`), D26 Debian package (`c4f8271`) done; D20 partial; rest optional |
| iOS Photos albums (F-2) | code done | MKCOL/PROPFIND/DELETE on the photos DAV tree + DB-backed album membership with FK cascades (`503e0a3`, `800a007`, `f7343c7`, `974cb24`, `adee3a5`); Round 2 album-rendering fixes — XML prolog (`697f64d`), percent-decoded album names (`efb45a0`), client-requested property set incl. `nc:last-photo`/`nc:dateRange` (`f87066d`, red test `4fba99a`); Round 3 (2026-12-26): pipeline verified end-to-end on 0.1.0-16 — in-app album creation 201 + DB rows, PROPFIND listing grows with each album (2511→2948→3425 B) (`CLIENT_REFERENCE.md` Round 3 addendum); **Round 4 (2026-12-26): album root cause found + fixed (`e3c65ec`)** — shipped NextcloudKit 7.8.2 (35.3.1's pin, not client main) cannot parse multi-propstat responses (SwiftyXMLParser `.sequence` → nil status → every album skipped → empty Albums tab), so `album_propstat` now emits a single 200 propstat with empty elements for value-less props; gate 162/162; on-device grid confirmation pending (0.1.0-17); member add/remove wire format open (501 + journal) |
| Video previews (RC-7) | done | Bounded `duration_secs` head/tail-window lookup replaces the whole-file `gather` slurp on the video-preview path (the iOS grid OOM-killed the 15 GB host on multi-GB `.mov`, 2026-12-26 21:18); `gather()` itself bounded above 64 MiB; 11 regression tests, gate 162/162 (`8a84f7c`) — **deployed as 0.1.0-16, production-proven** (cold preview 200/0.45 s, RSS flat 566 MB, NRestarts 0, user-confirmed OOM averted + more thumbnails) |
| Verification plan | V1+V2 done | V1 desktop sync (2026-12-23 sign-off); V2 mobile Login Flow v2 (2026-12-24 sign-off); V4 pending — re-verify after the Caddy + Authelia cutover; V5 pending — on-device iOS confirmation of the 0.1.0-10 parity surface |

Detail and rationale: `docs/history/PROJECT_STATUS.md` §§3–4.

## Open items (blocking MVP first)

- [x] **V1** — live desktop-client sync session. Complete against the
  production deployment `https://papertigerautomatons.ch/` on 2026-12-23
  (whole-client sync, all 16 folders, user sign-off; front end is an
  Apache2 reverse proxy — Caddy + Authelia not yet deployed). Evidence:
  `docs/history/IRL_TESTS.md` §"V1 verification" + screenshot
  `docs/assets/irl-tests/Screenshot_20261223_195614-Nextcloud-client-sync-running.png`.
  (Supersedes the 2026-12-19/20 :8081 session that rebooted at ~14k files.)
- [x] **V2** — Mobile Login Flow v2 sign-off. Complete 2026-12-24: the
  user installed `0.1.0-3` on production and the iOS client
  (`Nextcloud-iOS/35.3.1`) completed Login Flow v2 end to end — handshake,
  approval page, poll, OCS profile, account sign-in — and confirmed all
  verification items complete. Server-side delivery: `88ff6ea` (M9
  404-while-pending semantics, the Android spurious-alert path), `ee92e4e`
  (query-string poll token, path-style approval URL, nextcloud/server#50619),
  `b94cdf4` (external_url trailing-slash trim), `e5d2828` (text/html
  approval page), `d1dd158` (OCS Accept-header negotiation, NextcloudKit
  profile fields, `/cloud/users/{user_id}`). Evidence:
  `docs/history/IRL_TESTS.md` §"V2 verification".
- [x] **Push:** `git push origin main` — done 2026-12-25
  (`3d16889..e418ad0`: `23b6241`, `80478dd`, `103b42f`, `e418ad0`); second
  push same day (`f71e4cc..262aa1a`: `4ab57bc`, `ca3b3b7`, `262aa1a`) —
  `origin/main` now at `262aa1a`.
- [x] **Security review fixes** — 7 critical/high from the frozen SEC-ARCH
  review (`docs/reviews/Muse-Glimmer-SEC-ARCH-REVIEW.md`) all fixed and
  regression-tested; committed `c255f5a` (fixes) + `2bc8228` (triage/docs).
  Per-finding evidence: `docs/planning/SECURITY_TRIAGE.md` #1–#7.
- [x] **`jcloud-media` audit fixes** — all 12 findings from
  `docs/reviews/JCLOUD-MEDIA-AUDIT-2026-12-22.md` fixed and regression-
  tested (EXIF panics, LE rationals, Ogg channels/sample-rate, full MP4
  rewrite, dispatch + ID3 fragility); committed `ca46b12`. See §2.6y.
- [x] **Audit suite (2026-12-23)** — five frozen reviews committed `75a354f`
  (`MY-JCLOUD-{DOC-AMBIGUITY,ERRORS,GUIDES,LSP-DOCS,NAMING}-AUDIT-2026-12-23.md`);
  findings absorbed into `planning/SECURITY_TRIAGE.md` #8–#14 and
  `planning/OPTIMIZATION_CANDIDATES.md` §6 (E8–E16) + §7 (LDP1–LDP5).
  **All triage points now closed:** #8–#9 fixed `a2118e7` (flip `6d15af9`),
  #10–#14 fixed `35ac3aa` (flip `c1e71e8`), E8–E16 fixed `008b3af` (flip
  `456da00`), LDP1–LDP5 fixed `2981254`/`68c84dd`/`4b70e91`. `#![warn(missing_docs)]`
  is enabled and enforced. No jail-escape or auth-bypass class findings;
  worst single defect was the editor 32 KiB cap (triage #8, fixed).

## Remaining work (non-blocking)

- **Protocol hardening:** D9 (etag granularity), D4, D10, D13, D14 —
  all low impact; D11 done (`ee92e4e`); D12 partial (groups + quota
  percentage keys emitted, `d1dd158`; language/timezone/
  additional_mail missing); see `planning/FEATURE_TRIAGE.md`.
- **Product features (pick by demand):** D16 versioning, D17 file drop,
  D19 external-storage mounts, D20 activity feed (partial — writes exist,
  no feed surface reads them), D21 locking, D22 encryption at rest, D23
  offboarding lifecycle. D18/D24/D25 done (`028fdf2`, `c255f5a`,
  `d8fdd2c`).
- **UI gaps:** shared-links page, modified-date column, per-user
  re-index/purge/quota controls, app-password revoke UI, in-UI file move.
- **Audit follow-ups (2026-12-23):** all closed — triage #8–#14,
  §6 E8–E16 and §7 LDP1–LDP5 fixed and flipped in the planning files
  (`a2118e7`, `35ac3aa`, `008b3af`, `2981254`, `68c84dd`, `4b70e91`).
- **V4 — re-verify desktop-client sync after the Caddy + Authelia
  cutover** (V1 rode an Apache2 proxy; the official client has not yet
  exercised the Caddy `Remote-*`/`forward_auth` path — see
  `planning/FEATURE_TRIAGE.md` verification item 4).
- **Performance:** Tier 3/4 candidates in
  `planning/OPTIMIZATION_CANDIDATES.md` (deferred).

## Verified state (latest)

- **Tests:** 151/151 green on `main` at `9df313c` — `cargo test
  --workspace` re-run 2026-12-26 after the Round 2b fixes (my-jcloud 126:
  lib unit 34, `auth_flow` 6, `discovery` 3, `ssh_rsync` 4, `web_ui` 31,
  `webdav` 42, `media_backfill` 6; plus `crates/jcloud-media` 25).
  `media_backfill` is the new Round 2b suite: 4 page-size/date-cursor
  tests (red first, `b4baa8d`) + 2 HEIC fixture tests (`e18164b`).
  Previous: 145/145 at `b2e09c2` (Round 2 album-rendering fixes; the work
  extended the existing album test rather than adding one, so webdav stays
  42); 145/145 at `adee3a5` (F-2 album CRUD: `503e0a3`, `f7343c7`,
  `974cb24`, `adee3a5`); 140/140 at `f03b76e` (per-user thumbnail cache).
  Breakdown: `docs/history/PROJECT_STATUS.md` §3 + the 2026-12-26
  work-log entries.
- **Clippy:** `--workspace --all-targets` clean — 0 warnings (re-run
  2026-12-26 after the Round 2b fixes + `9df313c` gate commit).
  `cargo fmt --check` clean for the whole tree; `cargo doc -p jcloud-media`
  zero warnings.
- **Working tree:** clean at `8a84f7c` + its docs commit (RC-7 fix +
  write-up); push is a user decision (the F-2 + Round 2 + Round 2b +
  RC-7 commits are local-only for now).
- **Deploy:** 0.1.0-15 live on cloud1 since 2026-12-26 ~21:15 CET.
  Wire-level smoke (all pass): SEARCH `nresults=1000` +
  `X-NC-Paginate-Count: 200` returns **1000** responses (was 200) with a
  correct next-offset token; HEIC preview `fileId=210007` → **200 JPEG
  246 KB** (was 400); album PROPFIND returns the full client property set
  (`nc:last-photo`/`nc:nbItems`/`nc:location`/`nc:dateRange`/
  `nc:collaborators`) with a clean 207 prolog; RC-1 date cursor intact
  (55 responses, all ≤ 2000-01-01, under the new page-size semantics);
  journal clean post-restart; album `Test%204ish` renamed to `Test 4ish`
  (href now single-encoded). On-device confirmation is the user's next
  step; member add/remove wire-format capture follows it.
- **RC-7 video-preview OOM (2026-12-26 21:18 CET):** the first 0.1.0-15
  session ended in a `global_oom` kill (anon-rss 14.9 GB, `NRestarts=1`,
  auto-restarted in 6 s) while the iOS grid previewed multi-GB `.mov`
  files (largest 11.9 GB) — the preview path slurped whole files via
  `gather()` just to read the duration. Fixed `8a84f7c`: bounded
  `duration_secs` head/tail-window lookup (fast-start `moov` head window;
  camera `moov`-at-end tail scan; EBML head scan), both call sites
  migrated, `gather()` bounded above 64 MiB; 11 regression tests, gate
  162/162 + clippy 0 + fmt clean. 0.1.0-16 packaging + cloud1 deploy
  pending; after deploy, re-run the Photos grid and confirm RSS stays
  flat and video tiles render.
- **Production `0.1.0-9` (2026-12-25):** installed on `cloud1` behind the
  Apache2 proxy; migrations 0005–0007 applied (`success=1`); server-side
  curl verification of the iOS-parity surface — `files_sharing`
  capabilities (XML+JSON), `directEditing` capabilities/open/create
  (idempotent), shares OCS CRUD incl. camelCase fields + attribute
  removal, `/sharees`, and SEARCH hits carrying `nc:has-preview`,
  `nc:upload_time`, `nc:metadata-files-live-photo` (HEIC+MOV live-photo
  pair confirmed) — all passing; `seq` survives a full re-index
  (`103b42f`). On-device iOS confirmation rides the V5 gate.
- **Live stress test (2026-12-19):** 100,686 files / 9,625 dirs / 5.79 GB drop
  in 111.8 s, zero WARN/ERROR; DB = disk = source byte-for-byte; forced
  re-index converged; quota byte-exact; RSS flat at 592 MB.
- **IRL:** Dolphin/KIO WebDAV mount verified end-to-end
  (`docs/history/IRL_TESTS.md`); bulk-transfer + CPU analyses with graphs.
  V1 desktop-client sync (2026-12-23) and V2 mobile Login Flow v2
  (2026-12-24, iOS on production `0.1.0-3`) signed off.

## Bottom line

**MVP complete (2026-12-24, user sign-off).** All three MVP criteria are
met: (1) the Nextcloud desktop client completed a whole-client sync
session against production (`https://papertigerautomatons.ch/`, V1,
2026-12-23 — evidence in `docs/history/IRL_TESTS.md`); (2) mobile Login
Flow v2 completed end to end on the iOS client against production
`0.1.0-3` (V2, 2026-12-24 — same file, §"V2 verification"); (3) every
roadmap phase is implemented and wired, backed by a live 100k-file stress
test. Every roadmap-phase and M-item is implemented and tested; the frozen
security review's 7 critical/high findings are **all fixed** (`c255f5a` —
see `docs/planning/SECURITY_TRIAGE.md`), and the 2026-12-23 audit suite's
follow-ups are **all closed**: triage #8–#14 (`a2118e7`, `35ac3aa`),
optimization E8–E16 (`008b3af`) and LSP-docs LDP1–LDP5 (`2981254`,
`68c84dd`, `4b70e91`) — no new correctness-critical or security-critical
defects were found beyond those. What remains is optional polish
(D4, D9–D14), optional product features (D16–D23; D24–D26 done), UI gaps, and V4/V5
(re-verify desktop sync after the Caddy + Authelia cutover; on-device iOS
confirmation of the 0.1.0-10 parity surface) — none of it blocks
official-client sync.

Post-MVP, **`0.1.0-9` shipped 2026-12-25** (`103b42f`): the iOS-client
parity batch — media-search `nc:` fields + live-photo sidecars,
`files_sharing` capabilities, the `directEditing` apps API, and the
public-link shares OCS API (numeric share ids, migration 0007) — deployed
to production and curl-verified server-side; on-device confirmation rides
the V5 gate.

Recommended path: push → V4 when the Caddy + Authelia cutover happens →
D9 → pick P3 features by demand.
