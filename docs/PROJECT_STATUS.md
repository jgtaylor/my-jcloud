# Project Status — my-jcloud

Date: 2026-12-14 · Tree: `dev` @ `1b49e2c`, `main` @ `e391fcb` · Tests: 27/27 green on both branches

This document is the living record of everything built, what has been verified,
where the gaps are, and the prioritized todo list to reach the end state.
`docs/FEATURE_TRIAGE.md` remains the authoritative spec for each D/M item;
this file tracks *status*.

---

## 1. Product vision and end-state definition

From `AGENTS.md` + `docs/ARCHITECTURE.md`: a **lightweight, high-performance,
Nextcloud-compatible cloud storage server** in Rust — zero-bloat file sync,
WebDAV compatibility with official Nextcloud desktop/mobile clients,
rsync-over-SSH, clean Caddy + Authelia integration, single-binary delivery,
filesystem-as-source-of-truth with SQLite indexing.

**"MVP done"** is defined as (per the triage verification plan):

1. Official desktop client completes a live sync session against this server.
2. Android completes Login Flow v2 without the spurious alert (M9).
3. All 6 roadmap phases implemented and the documented features actually wired.

**End state including nice-to-haves** additionally covers the remaining
D-series items: protocol-hardening polish (D3–D5, D8–D15) and the product
feature set (D16–D25), plus the UI gaps listed in §4.4.

---

## 2. Work log (full review)

### 2.1 Roadmap phases 1–6 — complete

| Commit | Scope |
| --- | --- |
| `14ae6f9` | Initial scaffolding (Cargo, config, SQLite pool, `/status.php`) |
| `8fc251b` | Phases 2–5: auth extractors, Login Flow v2, WebDAV engine, web UI (askama+HTMX+Alpine+Tailwind), rsync-over-SSH (`russh` :2222) |
| `94da672` | Phase 6: Podman compose stack, Caddy/Authelia templates, config fixes |

All six phases exist and run: single binary, WAL-mode SQLite with embedded
migrations, WebDAV at `/remote.php/dav`, OCS endpoints, Login Flow v2, web UI
(files/settings/admin), embedded SSH server, `deploy/` (Caddyfile, compose,
Authelia rules), multi-stage `Containerfile`.

### 2.2 M-series (MVP protocol parity) — complete (M1–M11)

| Commit | Items |
| --- | --- |
| `2aa942f` | M1 (207 Multi-Status), M2 (`oc:id`), M3 (permission letters `RGDNVW`/`RGDNVCK`), M7 (`X-OC-Mtime`) |
| `88ff6ea` | M4 (OCS envelope/statuscode 100/JSON), M6 (v1 user route), M9 (Login Flow poll 404-while-pending), M10 (`extendedSupport`), M11 (`undelete=false` — later flipped `true` by D1) |
| `6b8b64c` | M5 (chunked-upload NG protocol: sibling staging, `.file` assembly, `OC-FileID`, `OC-Total-Length` quota pre-check), M8 (share password/expiry wired) |

Verified by source audit (commit `72483dc` recorded the baseline; every M
item confirmed implemented in ancestors of both branches).

### 2.3 IRL tests and resulting fixes

| Commit | Content |
| --- | --- |
| `d4f4ca4` | Dev-only local-testing conveniences (not promoted) |
| `204afa6` | B1 fix: PROPFIND on missing resource → 404 not 503 |
| `321402d` | IRL report: KDE Dolphin WebDAV mount session |
| `f9285e9` | B2 fix: inbound copies retain source timestamps |
| `0bae3e2`/`9849dc5`/`ef08fb5` | Report addendum, clean-env procedure, `scripts/run-test-env.sh` |

Results (see `docs/IRL_TESTS.md`): Dolphin mount works end-to-end; two
server bugs found and fixed (B1, B2); one client-side finding documented
(kioworker fd exhaustion — user deferred, data-collection only).

### 2.4 Performance work

| Commit | Content |
| --- | --- |
| `c85ea1a` | Free CPU wins for large transfers |
| `21e3da1` | CPU-during-large-transfers analysis (before/after graphs) |
| `983a96c` | Bulk transfer analysis: 9,826 files / 6.8 GB, three graphs |
| `3082ab0` | **Incremental ETag propagation + delta quota** — O(N²) → O(N) per write (`children_digest` dir etags, early-exit propagation, delta `adjust_used_bytes`, SQL-aggregate recompute) |

### 2.5 Design (Stitch) — complete

`0d0e46d`: all web templates rewritten to the Stitch designs via a shared
`templates/base.html` (sidebar, header, quota widget, Tailwind v4 CDN setup,
dark mode). 100% of existing routes/fields/form names preserved; verified by
headless-Chromium walkthrough (two latent bugs fixed en route: Tailwind v4
`.hidden` cascade, HTMX 2.x `hx-target="body"`).

### 2.6 D-series (protocol hardening) — 4 of 15 done

| Commit | Item | Content |
| --- | --- | --- |
| `c1c6755` | D6 | OCS hardening: `OCS-APIRequest` enforcement (412), capabilities ETag/304, stray response header removed, configurable `server.version` |
| `e6ec15d` | D2 | `If`/`If-Match` → 412 on PUT/MOVE; `If-None-Match` → 304 on GET/HEAD |
| `9fbe170` | D7 | Byte ranges: 206/`Content-Range`, 416, `Accept-Ranges` on DAV + web-UI/share downloads; `storage::parse_range` |
| `1b49e2c` | D1 | **Trashbin**: soft-delete with quota-preserving semantics, lazy 30-day retention purge (`retention.trashbin_retention_days`), DAV trashbin API (PROPFIND/GET/PUT/DELETE), `undelete=true` honest, web-UI delete routes through it |

### 2.7 Branch/promotion state

- `dev` = working branch (25 commits; includes dev-only `d4f4ca4`).
- `main` = 24 commits, **21 ahead of `origin/main`** (`fac938c`), unpushed.
- Promotion flow used: `git checkout main && git cherry-pick <sha>` — D6, D2,
  D7, D1 all cherry-picked cleanly (`696a07a`, `dfd05f0`, `7739726`, `e391fcb`).

---

## 3. Currently verified state

- **Tests:** 27/27 green on `dev` and `main` — 1 lib unit (`parse_basics`),
  `auth_flow` 3, `discovery` 3, `ssh_rsync` 3, `web_ui` 6, `webdav` 11.
- **Live server (:8081, user `jgtaylor`):** spot-checked end of the D-series
  round — capabilities `undelete=true`, OCS 412 without `OCS-APIRequest`,
  DAV ranges 206/416, web-UI range 206, `If-None-Match` → 304, full trashbin
  flow (soft delete → quota retained → list → download → restore/409 →
  permanent delete → quota freed).
- **IRL:** Dolphin mount verified; bulk-transfer + CPU analyses in
  `docs/IRL_TESTS.md` with graphs.
- **Known deferred warnings:** 4 unused deps (`actix-files`, `dav-server`,
  `quick-xml`, `rust-embed`) + pre-existing `ShareTemplate` never-read
  fields. Addressed by D15 housekeeping (todo).

---

## 4. Gap analysis vs. end state

### 4.1 Verification (the only MVP gate left)

| # | Item | Status |
| --- | --- | --- |
| V1 | Live desktop-client sync session | **Unblocked** (all D-items landed) — not yet run |
| V2 | Android Login Flow without spurious alert (M9) | Not yet run |
| V3 | UNVERIFIED-items list (extendedSupport readers, Android capability-parse failure semantics, `webdav-root` consumers, `files.locking` origin, 424 semantics) | Carried; none block MVP |

### 4.2 Remaining protocol hardening (11 of D1–D15)

| Item | One-liner | Impact |
| --- | --- | --- |
| D3 | Quota exceeded → 507 (currently 403) | Low — clients treat both alike |
| D4 | Sabre error-code alignment (PUT-on-dir 409, MKCOL-exists 405, etc.) | Low — clients don't branch |
| D5 | `WWW-Authenticate: Basic realm` on 401s | Low — masked by Login Flow today |
| D8 | Upload staging cleanup (72 h TTL) | Medium — orphans accumulate once chunked uploads are exercised live |
| D9 | ETag granularity (same-second same-size rewrite collision) | Medium — known correctness limit; change counter or ctime |
| D10 | `Depth: infinity` recursion | Low-Medium — desktop uses Depth: 1; third-party tools may need it |
| D11 | Login Flow niceties (TTL 1200 s, 128-char tokens, path-style URLs) | Very low — byte-parity only |
| D12 | More OCS user fields (groups, language, timezone, quota %) | Low |
| D13 | `oc:checksums`, `oc:quota-*` PROPFIND properties | Low — client tolerates absence |
| D14 | `Overwrite` header on MOVE/COPY (412 semantics) | Low — rare sync edge |
| D15 | Housekeeping: drop unused deps, create `docs/API_SPEC.md`, align AGENTS.md | Hygiene |

### 4.3 Product features (D16–D25, none started except D1-class work)

D16 versioning · D17 file drop · D18 favorites · D19 external-storage mounts ·
D20 activity feed · D21 file locking · D22 encryption at rest ·
D23 complete offboarding lifecycle (state machine, wipe-after-archive, purge
path — archiving itself works) · D24 SSH/rsync spec alignment (argv parsing,
`--safe-links`, quota pre-check; `last_used_at` never updated) · D25
`app_passwords.last_used_at` hygiene.

### 4.4 UI gaps (design ↔ backend, deliberately omitted during the Stitch round)

- No "Shared Links" nav item / page; no trashbin page (D1 follow-up — DAV-only restore for now).
- No modified-date column in the file browser.
- Admin: no per-user re-index / purge / quota-edit / role-select controls.
- App passwords: no revoke UI.
- Files: no rename/move in the web UI (DAV MOVE exists).

### 4.5 Repo hygiene

- No `README.md` at repo root (vision lives in `AGENTS.md`/`docs/`).
- `docs/API_SPEC.md` referenced by `AGENTS.md` but missing (seed content is
  the triage doc — see D15).
- 21 unpushed commits on `main`; push decision pending (suggest after V1).

---

## 5. Todo list

### P0 — declare MVP done (blocking)
- [ ] **V1** Run the live desktop-client sync session against :8081 (verification plan item 1).
- [ ] **V2** Confirm Android completes Login Flow without the spurious alert.
- [ ] After V1/V2: `git push origin main` (and `dev`) — 21+ commits staged.

### P1 — cheap, high-value hardening
- [ ] **D15** Housekeeping: remove unused deps (`actix-files`, `dav-server`, `quick-xml`, `rust-embed`), create `docs/API_SPEC.md` from triage findings, align AGENTS.md tech-stack claims, add a root `README.md`.
- [ ] **D3** Quota exceeded → 507 `InsufficientStorage` (variant already exists from D2 work).
- [ ] **D5** `WWW-Authenticate: Basic realm="Nextcloud"` on 401 responses.

### P2 — robustness / correctness
- [ ] **D8** Upload staging cleanup: 72 h TTL sweep on staging access (lazy, like trashbin purge).
- [ ] **D9** ETag granularity: fix same-second same-size collisions (content-change counter or ctime-based etag).
- [ ] **D4** Sabre error-code alignment (PUT-on-dir 409, MKCOL-exists 405, MKCOL-parent-missing 409, MOVE/COPY dest-parent 409/415).
- [ ] **D10** `Depth: infinity` recursion in PROPFIND.
- [ ] **D11** Login Flow byte-parity niceties (TTL 1200 s, 128-char tokens, `/login/v2/flow/<token>` path style).
- [ ] **D13** `oc:checksums` (sha256 of content) + `oc:quota-*` properties.
- [ ] **D14** `Overwrite: F` header support on MOVE/COPY → 412.
- [ ] **D12** OCS user fields: groups, language, timezone, quota percentage.

### P3 — product features (nice-to-haves, pick by value)
- [ ] **D23** Complete offboarding lifecycle (offboarding → archived → purged state machine; wipe-after-archive; `retain_until`; checksum manifest; audit rows).
- [ ] **D24 + D25** SSH/rsync spec alignment + `last_used_at` hygiene (same touch surface).
- [ ] **D16** File versioning (retention patterns, 50 %-free-space cap).
- [ ] **D17** File Drop (upload-only public shares flag).
- [ ] **D18** Favorites (`oc:favorite` + PROPPATCH — requires adding PROPPATCH to dispatch).
- [ ] **D20** Activity feed from `lifecycle_audit_log`.
- [ ] **D19** External-storage mounts · **D21** file locking · **D22** encryption at rest (largest lifts; defer until demanded).
- [ ] UI: trashbin page (restore/empty), shared-links page, modified-date column, admin per-user actions, app-password revoke, file rename/move.

### Deferred (user decision pending)
- [ ] kioworker fd-exhaustion (client-side; user collecting data — server work only if data implicates us).

---

## 6. How close are we?

| Area | Done | Notes |
| --- | --- | --- |
| Roadmap phases 1–6 | ~100% | All phases implemented and running |
| MVP protocol parity (M1–M11) | 100% | Source-verified; **live client verification pending (V1/V2)** |
| Web UI | ~90% | Stitch redesign complete; trash page, rename/move, admin actions missing (§4.4) |
| rsync-over-SSH | ~95% | Working + indexed on disconnect; D24 spec-alignment pending |
| Deployment (Caddy/Authelia/Podman) | ~100% | Templates + Containerfile + compose; no known gaps |
| Protocol hardening (D1–D15) | ~27% | D1, D2, D6, D7 done; 11 items remain, mostly low-impact |
| Product features (D16–D25) | ~5% | Only trashbin (D1) landed; 9.5 items remain |
| Verification plan | 0/3 | V1 unblocked and ready to run |

**Bottom line:** the app is functionally complete as an MVP — every roadmap
phase and every M-item is implemented and unit/integration-tested; the only
thing standing between it and "MVP done" is the live desktop-client sync
session (V1) and the Android check (V2). Including all nice-to-haves, roughly
**75–80%** of the remaining surface is optional polish (D3–D5, D8–D15) and
optional product features (D16–D25); none of it blocks official-client sync.
Recommended path: run V1/V2 → push → D15/D3/D5/D8 (a week of cheap wins) →
then pick P3 features by demand.