# Status — my-jcloud

> **Status:** STATUS — current snapshot only. Rewrite wholesale; the full
> work log lives in `docs/history/PROJECT_STATUS.md` (append-only).
> **Authoritative for:** where the project stands right now.
> **Last verified:** 2026-12-23 · committed on `main` (`79fba34`) · clean
> tree · 4 commits ahead of `origin/main` (`76476a0`; `ee92e4e`, `04c5acb`,
> `7f6c908`, `79fba34` unpushed)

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
(3) all six roadmap phases implemented and wired.

## Where we are

| Area | Done | Notes |
| --- | --- | --- |
| Roadmap phases 1–6 | ~100% | All implemented and running |
| MVP protocol parity (M1–M11) | 100% | Source-verified; live client verification: V1 done (2026-12-23 sign-off); V2 server-side done (`ee92e4e`), device verification pending |
| Web UI | ~97% | Tree view, detail pane, context menu, DnD upload, editor, trashbin, share panels; live-verified at 100k-file scale; in-UI move missing |
| rsync-over-SSH | ~97% | Working + indexed on disconnect; D24 remainder pending |
| Deployment (Caddy/Authelia/Podman) | ~100% | Templates + Containerfile + compose + dev-pod stack (`ca46b12`) + Debian package (`c4f8271`, feature D26 — produced on every build); production front end is currently an **Apache2 reverse proxy** (Caddy + Authelia configured in-repo, not yet deployed); no known gaps |
| Protocol hardening (D1–D15) | ~60% | D1–D3, D5–D8, D11, D15 done; 6 low-impact items remain |
| Product features (D16–D26) | ~8% | Trashbin + upload staging landed; D26 Debian package deliverable done (`c4f8271`); rest optional |
| Verification plan | 1/3 | V1 done — full desktop-client sync on production (2026-12-23, user sign-off); V2 server-side ready (`ee92e4e`), device check next |

Detail and rationale: `docs/history/PROJECT_STATUS.md` §§3–4.

## Open items (blocking MVP first)

- [x] **V1** — live desktop-client sync session. Complete against the
  production deployment `https://papertigerautomatons.ch/` on 2026-12-23
  (whole-client sync, all 16 folders, user sign-off; front end is an
  Apache2 reverse proxy — Caddy + Authelia not yet deployed). Evidence:
  `docs/history/IRL_TESTS.md` §"V1 verification" + screenshot
  `docs/assets/irl-tests/Screenshot_20261223_195614-Nextcloud-client-sync-running.png`.
  (Supersedes the 2026-12-19/20 :8081 session that rebooted at ~14k files.)
- [ ] **V2** — Android Login Flow v2 without the spurious alert. Last
  remaining blocker for "MVP done". Server-side compatibility landed at
  `ee92e4e`: path-style `/index.php/login/v2/flow/<token>` approval URL,
  poll token resolved from the query string as the iOS client sends it
  (nextcloud/server#50619 — the user-reported iPhone failure at
  `/login/v2`), 128-char tokens, 20-minute TTL. Remaining: run the real
  iPhone/Android clients against a build with `ee92e4e` and sign off.
- [ ] After V2: `git push origin main` (4 commits ahead: `ee92e4e`,
  `04c5acb`, `7f6c908`, `79fba34`; `origin/main` is at `76476a0` — the
  audit-suite and LDP commits were pushed since the last record).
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

- **Protocol hardening:** D9 (etag granularity), D4, D10, D12, D13, D14 —
  all low impact; D11 done (`ee92e4e`); see `planning/FEATURE_TRIAGE.md`.
- **Product features (pick by demand):** D16 versioning, D17 file drop, D18
  favorites, D19 external-storage mounts, D20 activity feed, D21 locking,
  D22 encryption at rest, D23 offboarding lifecycle, D24 remainder, D25
  `last_used_at` hygiene.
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

- **Tests:** 106/106 green on `main` (`ee92e4e`) — re-run 2026-12-23 after
  the Login Flow v2 client-compatibility work: lib unit (28 in `my-jcloud`,
  incl. the 8 `jail_tests` resolver regressions and the rsync flag-
  validation tests), `auth_flow` (6, incl. the new
  `login_flow_v2_ios_query_poll` iOS request-shape regression),
  `discovery`, `ssh_rsync`, `web_ui`, `webdav`, plus 23 in `jcloud-media`
  (incl. the 2026-12-22 audit regression fixtures and the E16
  `parser_extensions_are_all_classified` drift test). Breakdown:
  `docs/history/PROJECT_STATUS.md` §3.
- **Clippy:** `--all-targets -D warnings` clean (re-run 2026-12-23 after
  every LDP commit). `cargo fmt --check` clean for the whole tree.
- **Working tree:** clean at `79fba34` + this record. 4 commits ahead of
  `origin/main` (user decision on push).
- **Live stress test (2026-12-19):** 100,686 files / 9,625 dirs / 5.79 GB drop
  in 111.8 s, zero WARN/ERROR; DB = disk = source byte-for-byte; forced
  re-index converged; quota byte-exact; RSS flat at 592 MB.
- **IRL:** Dolphin/KIO WebDAV mount verified end-to-end
  (`docs/history/IRL_TESTS.md`); bulk-transfer + CPU analyses with graphs.

## Bottom line

Functionally complete as an MVP: every roadmap phase and M-item implemented
and tested, backed by a live 100k-file stress test and first-authenticated
WebDAV verification. **V1 is done** (2026-12-23): the Nextcloud desktop
client completed a whole-client sync against production
(`https://papertigerautomatons.ch/`, user sign-off — evidence in
`docs/history/IRL_TESTS.md`). What remains before "MVP done" is the
device-side V2 check; the server now speaks the official Login Flow v2
shape (`ee92e4e`). Roughly 75–80% of the remaining surface is optional polish
(D9–D15) or optional product features (D16–D25, D26 done); none of it blocks
official-client sync. The frozen security review's 7 critical/high findings
are **all fixed** (committed `c255f5a` — see `docs/planning/SECURITY_TRIAGE.md`).
The 2026-12-23 audit suite's follow-ups are **all closed**: triage #8–#14
(`a2118e7`, `35ac3aa`), optimization E8–E16 (`008b3af`) and LSP-docs
LDP1–LDP5 (`2981254`, `68c84dd`, `4b70e91`) — no new correctness-critical
or security-critical defects were found beyond those.

Recommended path: V2 device check → push → D9 → pick P3 features by demand.
