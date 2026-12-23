# Status — my-jcloud

> **Status:** STATUS — current snapshot only. Rewrite wholesale; the full
> work log lives in `docs/history/PROJECT_STATUS.md` (append-only).
> **Authoritative for:** where the project stands right now.
> **Last verified:** 2026-12-23 · committed on `main` (`75a354f`) · clean
> tree · 7 commits ahead of `origin/main` (none pushed)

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
| MVP protocol parity (M1–M11) | 100% | Source-verified; live client verification: V1 done (2026-12-23 sign-off), V2 pending |
| Web UI | ~97% | Tree view, detail pane, context menu, DnD upload, editor, trashbin, share panels; live-verified at 100k-file scale; in-UI move missing |
| rsync-over-SSH | ~97% | Working + indexed on disconnect; D24 remainder pending |
| Deployment (Caddy/Authelia/Podman) | ~100% | Templates + Containerfile + compose + dev-pod stack (`ca46b12`) + Debian package (`c4f8271`, feature D26 — produced on every build); production front end is currently an **Apache2 reverse proxy** (Caddy + Authelia configured in-repo, not yet deployed); no known gaps |
| Protocol hardening (D1–D15) | ~53% | D1–D3, D5–D8, D15 done; 7 low-impact items remain |
| Product features (D16–D26) | ~8% | Trashbin + upload staging landed; D26 Debian package deliverable done (`c4f8271`); rest optional |
| Verification plan | 1/3 | V1 done — full desktop-client sync on production (2026-12-23, user sign-off); V2 next |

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
  remaining blocker for "MVP done".
- [ ] After V2: `git push origin main` (8 commits staged locally:
  `ca46b12`…`52d0f92` + this record).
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
  findings absorbed into `planning/SECURITY_TRIAGE.md` #8–#14 (PENDING) and
  `planning/OPTIMIZATION_CANDIDATES.md` §6 (E8–E16) + §7 (LDP1–LDP5).
  No jail-escape or auth-bypass class findings; worst single defect is the
  editor 32 KiB cap (triage #8).

## Remaining work (non-blocking)

- **Protocol hardening:** D9 (etag granularity), D4, D10, D11, D12, D13, D14 —
  all low impact; see `planning/FEATURE_TRIAGE.md`.
- **Product features (pick by demand):** D16 versioning, D17 file drop, D18
  favorites, D19 external-storage mounts, D20 activity feed, D21 locking,
  D22 encryption at rest, D23 offboarding lifecycle, D24 remainder, D25
  `last_used_at` hygiene.
- **UI gaps:** shared-links page, modified-date column, per-user
  re-index/purge/quota controls, app-password revoke UI, in-UI file move.
- **Audit follow-ups (2026-12-23):** triage #8–#14 (security, #8 is High),
  §6 E8–E16 + §7 LDP1–LDP5 (quality) in the planning files.
- **V4 — re-verify desktop-client sync after the Caddy + Authelia
  cutover** (V1 rode an Apache2 proxy; the official client has not yet
  exercised the Caddy `Remote-*`/`forward_auth` path — see
  `planning/FEATURE_TRIAGE.md` verification item 4).
- **Performance:** Tier 3/4 candidates in
  `planning/OPTIMIZATION_CANDIDATES.md` (deferred).

## Verified state (latest)

- **Tests:** 103/103 green on `main` (`75a354f`) — re-run 2026-12-23 as the
  errors-audit baseline: lib unit (28 in `my-jcloud`, incl. the 8 `jail_tests`
  resolver regressions and the rsync flag-validation tests), `auth_flow`,
  `discovery`, `ssh_rsync`, `web_ui`, `webdav`, plus 22 in `jcloud-media`
  (incl. the 2026-12-22 audit regression fixtures). Breakdown:
  `docs/history/PROJECT_STATUS.md` §3.
- **Clippy:** `--all-targets -D warnings` clean (re-run 2026-12-23).
  `cargo fmt --check` clean for the whole tree.
- **Working tree:** clean at `75a354f`. The items previously described as
  "uncommitted / awaiting commit decision" are committed: the security fixes
  in `c255f5a` (+`2bc8228`), the media audit fixes and the Trixie→dev-pod
  stack (`deploy/dev/`) in `ca46b12` (2026-12-22). Nothing is staged or
  unstaged; 7 commits await push (user decision).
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
`docs/history/IRL_TESTS.md`). What remains before "MVP done" is the Android
check (V2). Roughly 75–80% of the remaining surface is optional polish
(D9–D15) or optional product features (D16–D25, D26 done); none of it blocks
official-client sync. The frozen security review's 7 critical/high findings
are **all fixed** (committed `c255f5a` — see `docs/planning/SECURITY_TRIAGE.md`).
The 2026-12-23 audit suite added one High (editor 32 KiB cap, triage #8)
and a batch of quality items — no new correctness-critical or
security-critical defects.

Recommended path: V2 → push → triage #8 (one-line fix + test) → D9 →
pick P3 features by demand.
