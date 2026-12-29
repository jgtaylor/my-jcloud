# OPEN_ITEMS — consolidated open backlog

> **Status:** PLANNING · created 2026-12-29 by merging the open items out
> of the planning docs; item = one ID.
> **Rule:** this file is the single source of open items. Completed items
> stay listed with their completion commit hash (append, don't delete —
> the ledger is the record). New open items land here, not in new docs.

Sources merged (now archived under `docs/history/plans/`):

| Source doc | What moved here |
| --- | --- |
| `FEATURE_TRIAGE.md` | D19, D22 (Nice-to-Have), V5, D21 residual, UNVERIFIED investigation questions |
| `CLIENT_API_GAPS.md` | CS6 residual (production re-verification, tied to V5) |
| `IMAGE_FORMAT_SUPPORT.md` | IF-9, IF-10, IF-11, IF-12–IF-16 |
| `PLUGIN_ARCHITECTURE.md` | PA-1–PA-4 phases, open questions §10 |
| `implementation-gantt.html` | archived with the sources (roadmap visualization of the above) |

---

## 1. Client verification

- **V5 — iOS client re-verification against production** (source:
  FEATURE_TRIAGE V5 / CLIENT_API_GAPS CS6). On-device observation of
  avatars, search results, and dashboard widgets against the live server.
  Partially confirmed 2026-12-28: album member removal via V2 login flow
  works (`7cfdc05`, production-proven). **ON HOLD** per user 2026-12-27 —
  the web-UI overhaul took precedence; server-side blockers cleared with
  0.1.0-25. Resume when the user says so; the gate is the observation,
  not the deploy.
- **Android first-device verification** (source: FEATURE_TRIAGE
  verification item 2 — marked DONE 2026-12-24 on **iOS** evidence only;
  the Android NPE fix `88ff6ea` was server-side verified). Covered by
  `docs/planning/ANDROID_CLIENT_TEST_PLAN.md` (T0). Plan reviewed and in
  execution: first on-device round run 2026-12-29 16:53–17:24 with client
  35.1.1 (account `bob`); T0 outcomes recorded in-plan (`d6067ac`,
  `429da02`). Round findings + client-API research write-up pending.
- **UNVERIFIED investigation questions** (source: FEATURE_TRIAGE
  verification plan item 3): (a) whether any client reads
  `status.php extendedSupport`; (b) Android hard-failure semantics when
  capabilities parsing fails; (c) actual consumers of `webdav-root`
  divergence (`remote.php/dav` vs NC default `remote.php/webdav`);
  (d) `files.locking` capability origin in current server master;
  (e) `424 FailedDependency` (historical ownCloud semantics; no client
  branch found); (f) live captures were against NC 35.0.4.3 —
  master-source claims may differ per deployment. (b)/(c)/(d) are
  Android test-plan watch items.

## 2. D21 residual — desktop lock verification

- **Desktop still reads the `files.locking` capability?** UNVERIFIED;
  the capability's origin in current server master was not found.
  Confirm whether the desktop client honors it (source: FEATURE_TRIAGE
  D21; lock enforcement itself shipped as option B, `8e74707`).

## 3. Nice-to-Have features (deprioritized 2026-12-28)

- **D19 — External storage mounts (SMB/SFTP/WebDAV)** — no mounts table;
  client syncs whatever the server exposes, so purely additive.
  Decision needed: build or skip.
- **D22 — Server-side encryption at rest** — plaintext on disk today.
  Decision needed: per-user keys vs re-encryption policy.

## 4. Image formats (media pipeline)

- **IF-9 — AI / Illustrator (44 files)** — decision: `hayro` (pure Rust,
  MSRV 1.92 vs our declared 1.89 → MSRV-bump decision or older pin) vs
  `pdfboss-render` (younger, less battle-tested). Render page 1 at
  thumbnail size.
- **IF-10 — EPS (1 file)** — Ghostscript approved by user 2026-12-28;
  decide Depends vs Recommends at implementation. Low value — do last
  or skip.
- **IF-11 — PXM / Pixelmator (46 files)** — research task: identify the
  Pixelmator generation, then decide decode vs metadata-only. Fallback:
  no thumbnail.
- **IF-12–IF-16 — dormant, only when files appear**: AVIF (reverse the
  2026-12-19 drop via libdav1d), JPEG XL (`jxl-oxide`), EXR
  (`openexr`), more camera RAW (CR2/NEF/ARW/RAF/ORF via `rawloader`),
  TGA/DDS/QOI/HDR/PCX.

## 5. Plugin architecture / parity roadmap

All PA items UNIMPLEMENTED (source: PLUGIN_ARCHITECTURE; recommendation
was PA-O1 first, PA-O4 as the dynamic tier — decision stands, work not
started):

- **PA-1** — PA-O1 compile-time registry + host API + first-party
  CalDAV/CardDAV apps (S–M host, L/XL apps).
- **PA-2** — rhai admin/lifecycle hooks (S), alongside PA-O1.
- **PA-3** — wasmtime + WIT dynamic tier (L). First task: the async
  WIT ↔ actix bridge spike (the main technical risk).
- **PA-4** (optional) — StarlingMonkey/jco JS guests; sidecar bridge as
  an O1 plugin type (M–L).
- **Open questions:** benchmark `yrs` maturity for long-lived shared docs
  before committing editing rung C; decide whether a third-party plugin
  ecosystem is a goal — if not, PA-3/PA-4 defer indefinitely and PA-O1
  alone carries parity; re-verify Sabre internals against docs during
  implementation.
- **Already delivered outside PA tracking (do not re-derive):** rung B
  WebDAV locks (D21, `8e74707`), rung F directEditing (CS8, `103b42f`),
  W2 Collabora office previews (`15d2582`, `90702dc`), W3 image editing
  (`b78308c`, `7c271b2`).