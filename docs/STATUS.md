# Status — my-jcloud

> **Status:** STATUS — current snapshot only. Rewrite wholesale; the full
> work log lives in `docs/history/PROJECT_STATUS.md` (append-only).
> **Authoritative for:** where the project stands right now.
> **Last verified:** 2026-12-22 · uncommitted on `main` (`415c507`)

## Product vision (one paragraph)

A **lightweight, high-performance, Nextcloud-compatible cloud storage server**
in Rust — zero-bloat file sync, WebDAV compatibility with official Nextcloud
desktop/mobile clients, rsync-over-SSH, clean Caddy + Authelia integration,
single-binary delivery, filesystem-as-source-of-truth with SQLite indexing.
Full statement: `docs/history/PROJECT_STATUS.md` §1.

**"MVP done"** requires: (1) an official desktop client completes a live sync
session, (2) Android completes Login Flow v2 without the spurious alert (M9),
(3) all six roadmap phases implemented and wired.

## Where we are

| Area | Done | Notes |
| --- | --- | --- |
| Roadmap phases 1–6 | ~100% | All implemented and running |
| MVP protocol parity (M1–M11) | 100% | Source-verified; live client verification pending (V1/V2) |
| Web UI | ~97% | Tree view, detail pane, context menu, DnD upload, editor, trashbin, share panels; live-verified at 100k-file scale; in-UI move missing |
| rsync-over-SSH | ~97% | Working + indexed on disconnect; D24 remainder pending |
| Deployment (Caddy/Authelia/Podman) | ~100% | Templates + Containerfile + compose; no known gaps |
| Protocol hardening (D1–D15) | ~53% | D1–D3, D5–D8, D15 done; 7 low-impact items remain |
| Product features (D16–D25) | ~7% | Trashbin + upload staging landed; rest is optional |
| Verification plan | 0/3 | V1 unblocked (connection-check fixes); awaiting successful sync retry |

Detail and rationale: `docs/history/PROJECT_STATUS.md` §§3–4.

## Open items (blocking MVP first)

- [ ] **V1** — live desktop-client sync session against :8081 (first attempt
  transferred ~14k/100k files before a reboot; resumes etag-based).
- [ ] **V2** — Android Login Flow v2 without the spurious alert.
- [ ] After V1/V2: `git push origin main`.
- [x] **Security review fixes** — `docs/reviews/Muse-Glimmer-SEC-ARCH-REVIEW.md`
  (frozen, 2026-12-20) listed 7 critical/high findings. **All fixed
  2026-12-23** (uncommitted): shared normalise-first jail resolver wired into
  download/delete/mkdir, username validation, `proxy_mode = false` default +
  group-driven role sync, rsync argv exec with flag deny list + `--safe-links`
  + quota pre-check + shell/pty rejection, CSP + `nosniff` for inline
  HTML/SVG. Per-finding evidence: `docs/planning/SECURITY_TRIAGE.md`.
- [x] **`jcloud-media` audit fixes** — all 12 findings from
  `docs/reviews/JCLOUD-MEDIA-AUDIT-2026-12-22.md` fixed and regression-
  tested (EXIF panics, LE rationals, Ogg channels/sample-rate, full MP4
  rewrite, dispatch + ID3 fragility). Uncommitted; see §2.6y.

## Remaining work (non-blocking)

- **Protocol hardening:** D9 (etag granularity), D4, D10, D11, D12, D13, D14 —
  all low impact; see `planning/FEATURE_TRIAGE.md`.
- **Product features (pick by demand):** D16 versioning, D17 file drop, D18
  favorites, D19 external-storage mounts, D20 activity feed, D21 locking,
  D22 encryption at rest, D23 offboarding lifecycle, D24 remainder, D25
  `last_used_at` hygiene.
- **UI gaps:** shared-links page, modified-date column, per-user
  re-index/purge/quota controls, app-password revoke UI, in-UI file move.
- **Performance:** Tier 3/4 candidates in
  `planning/OPTIMIZATION_CANDIDATES.md` (deferred).

## Verified state (latest)

- **Tests:** 103/103 green on `main` + uncommitted security fixes — lib unit
  (28 in `my-jcloud`, incl. the 8 `jail_tests` resolver regressions, and the
  rsync flag-validation tests), `auth_flow`, `discovery`, `ssh_rsync`,
  `web_ui`, `webdav`, plus 22 in `jcloud-media` (incl. the 2026-12-22 audit
  regression fixtures). Breakdown: `docs/history/PROJECT_STATUS.md` §3.
- **Clippy:** `--all-targets -D warnings` clean. `cargo fmt --check` clean
  for the whole tree (the pre-existing `src/`/`tests/` formatting drift was
  formatted in the security-fix pass; older note about two untouched files is
  superseded).
- **Uncommitted local work:** Trixie→dev-pod stack (`deploy/dev/`, pod-based
  Caddy + Authelia + my-jcloud via podman-compose, `*.localhost`,
  `tls internal`) and the §2.6y media audit fixes — both verified live /
  in tests, awaiting user commit decision.
- **Live stress test (2026-12-19):** 100,686 files / 9,625 dirs / 5.79 GB drop
  in 111.8 s, zero WARN/ERROR; DB = disk = source byte-for-byte; forced
  re-index converged; quota byte-exact; RSS flat at 592 MB.
- **IRL:** Dolphin/KIO WebDAV mount verified end-to-end
  (`docs/history/IRL_TESTS.md`); bulk-transfer + CPU analyses with graphs.

## Bottom line

Functionally complete as an MVP: every roadmap phase and M-item implemented
and tested, backed by a live 100k-file stress test and first-authenticated
WebDAV verification. What stands between it and "MVP done" is the live
desktop-client sync (V1) and the Android check (V2). Roughly 75–80% of the
remaining surface is optional polish (D9–D15) or optional product features
(D16–D25); none of it blocks official-client sync. The frozen security
review's 7 critical/high findings are **all fixed** (2026-12-23, uncommitted —
see `docs/planning/SECURITY_TRIAGE.md`).

Recommended path: commit security fixes → V1/V2 → push → D9 → pick P3
features by demand.
