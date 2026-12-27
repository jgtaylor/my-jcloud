# Status — my-jcloud

> **Status:** current snapshot only (rewrite wholesale, keep ≤ 100 lines).
> **Authoritative for:** current repo state and active blockers. Full log: `docs/history/PROJECT_STATUS.md`.
> **Last verified:** 2026-12-27 · commit `00186be` (main; 0.1.0-24 deployed + wire-verified)

## Current State
- **Release / Prod:** `0.1.0-24` deployed on `cloud1.lan` behind Apache2 (`instance_id = oc7dg27jdg5s`, service active, journal clean). Packaged `00186be`, deployed 2026-12-27 14:19 CET, wire-verified (`/status.php`, PROPFIND 207 with 44 entries + canonical `oc:id`, PUT 201/GET 200/DELETE 204 round-trip through the new C-4 quota path).
- **Test Gate:** `cargo test --workspace` **186 passed / 0 failed / 1 ignored** at `344cd81` (main, post hardening-batch merge); `cargo clippy --workspace --all-targets` 0 warnings; `cargo fmt --check` clean.
- **Git:** tree clean; **pushed in this pass** — the hardening batch, packaging `00186be` and the deploy record land on `origin/main` with this commit.
- **Milestone Phase:** MVP complete (`2026-12-24`, V1+V2 sign-off); iOS dogfood-and-fix (V5) effectively complete; 2026-12-27 audit hardening batch **complete** (all six items merged, gated).

## Active / Open Verification & Dogfood Items
- [x] **V1** — Desktop sync against prod (`2026-12-23` sign-off; see `docs/history/IRL_TESTS.md`).
- [x] **V2** — Mobile Login Flow v2 (`2026-12-24` sign-off, `88ff6ea`..`d1dd158`).
- [x] **V5 (media, albums, tap, SEARCH/PROPFIND parity)** — Photos albums (`503e0a3`..`adee3a5`, `e3c65ec`, `4c43e67`, `f7a1e69`), video/DNG previews & `nc-token` (`8a84f7c`, `7828921`, `5c1eecb`), canonical `<oc:id>` (`c813dac`), and album-member PROPFIND + SEARCH `oc:id` parity (`16bd25c`) deployed in `0.1.0-23` (`169348f`). In-album photo tap resolved by clearing stale client cache (`2026-12-27`); stray `albums/Doggies/` 404 closed benign as a delete-time race (`310e1d2`, `docs/reference/CLIENT_REFERENCE.md` §9).
- [ ] **V5 (remaining):** On-device confirmation that album member removal stays removed (`7cfdc05` basename fix verified in tests, unverified on device; verified at `0ddfa09`).
- [ ] **V4:** Re-verify desktop-client sync after Caddy + Authelia cutover (currently behind Apache2; `docs/planning/FEATURE_TRIAGE.md` V4).

## Backlog Pointers (authoritative details live in `docs/planning/`)
- **Hardening Batch 1 (`docs/history/plans/HARDENING-2026-12-27-PLAN.md`, archived):** **complete, shipped in `0.1.0-24`.** P-1 DAV-auth TTL cache (`9e0b056`), P-7 256 KiB `ReaderStream` (`8b3a6c4`), C-4 atomic reserve-then-settle quota with abort rollback (`6378426`), P-3/C-2 index-driven PROPFIND listings (`1330b58`), C-1 async request-path IO (`0a5f80a`, `b0c36af`, `df81260`), S-1/C-9 escaped `LIKE` wildcards (`0911f8b`); merged to main at `344cd81`, gate 186/186.
- **2026-12-27 Five-Dimension Audit (`docs/planning/AUDIT-2026-12-27-FOLLOWUPS.md`):** complete (`6f11bf4`, `161fb95`, `c95793d`). Six ranked items now done via the hardening batch; remaining: O-1/P-14 re-index batching, O-2 `xml_escape`, readability highs (N1–N5 / `etag_list_matches` unification / stale docs), low-severity batch.
- **Core Parity & Protocol Hardening (`docs/planning/FEATURE_TRIAGE.md`):** M1–M11, D1–D3, D5–D8, D11, D15, D18, D24–D31 done; low-impact protocol items (D4, D9, D10, D12 partial, D13, D14) and optional features (D16, D17, D19, D20 partial, D21–D23) open.
- **Deferred Perf / Plugins:** Tier 3–4 items in `docs/planning/OPTIMIZATION_CANDIDATES.md`; plugin/CalDAV/CardDAV/editing roadmap in `docs/planning/PLUGIN_ARCHITECTURE.md` (unimplemented, `388b3e1`).