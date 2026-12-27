# Status — my-jcloud

> **Status:** STATUS — current snapshot only. Rewrite wholesale; the full
> work log lives in `docs/history/PROJECT_STATUS.md` (append-only).
> **Authoritative for:** where the project stands right now.
> **Last verified:** 2026-12-27 · commit `0ddfa09` (main; **0.1.0-22
> deployed** to production ~03:10 CET — canonical `<oc:id>` on every DAV
> identity surface `c813dac`, wire-verified live; gate **179/179** at
> `c813dac`, clippy 0, fmt clean · V5 dogfood arc 0.1.0-14→22 recorded
> below · **one open on-device defect:** in-album photo tap shows the
> "Unable to load photos" banner — diagnosed as stale pre-fix `oc:id`
> rows in the iOS client's local cache; the client's full re-sync ran
> *after* the failed tap, so a fresh re-test is the next step · tree
> clean, **56 commits unpushed** (origin/main `51c2c5a`)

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
user sign-off; see "Bottom line".** The project is now in the
**dogfood-and-fix** phase: the official iOS client (35.3.1 / NextcloudKit
7.8.2) runs against production under the rule *"clients should not break"*.

## Where we are

| Area | Done | Notes |
| --- | --- | --- |
| Roadmap phases 1–6 | ~100% | All implemented and running |
| MVP protocol parity (M1–M11) | 100% | Source-verified; live client verification complete: V1 done (2026-12-23 sign-off); **V2 signed off (2026-12-24)** — iOS completed Login Flow v2 end to end on production `0.1.0-3` (`88ff6ea`, `ee92e4e`, `b94cdf4`, `e5d2828`, `d1dd158`) |
| Web UI | ~97% | Tree view, detail pane, context menu, DnD upload, editor, trashbin, share panels; live-verified at 100k-file scale; in-UI move missing |
| rsync-over-SSH | ~100% | Working + indexed on disconnect; D24/D25 done (`c255f5a`, `d8fdd2c`) |
| Deployment (Caddy/Authelia/Podman) | ~100% | Templates + Containerfile + compose + dev-pod stack (`ca46b12`) + Debian package (`c4f8271`, feature D26 — produced on every build); production runs **`0.1.0-22`** (installed 2026-12-27 ~03:10 CET, service active, `instance_id = oc7dg27jdg5s`, journal clean) behind an **Apache2 reverse proxy** (Caddy + Authelia configured in-repo, not yet deployed); no known gaps |
| Protocol hardening (D1–D15) | ~60% | D1–D3, D5–D8, D11, D15 done; M8 done (`6b8b64c`, flipped 2026-12-25); 6 low-impact items remain |
| Product features (D16–D26) | ~40% | D18 favorites (`028fdf2`), D24/D25 (`c255f5a`, `d8fdd2c`), D26 Debian package (`c4f8271`) done; D20 partial; rest optional |
| iOS Photos albums (F-2) | code done, one open on-device defect | Full arc: F-2 album CRUD (`503e0a3`, `800a007`, `f7343c7`, `974cb24`, `adee3a5`); Round 2 rendering fixes (`697f64d`, `efb45a0`, `f87066d`, red `4fba99a`); Round 4 propstat root cause (`e3c65ec`); Round 5 write ops (`4c43e67`) + MOVE membership preservation (`f7a1e69`, plan gap fixed by RED test); V5 media fixes — `nc-token` signed URLs (`7828921`), DNG IFD1 previews (`5f3a383`), member-DELETE by basename (`7cfdc05`), DNG strip-JPEG fallback (`5c1eecb`); **canonical `<oc:id> = {file_id:08}{instance_id}` on every identity surface** (`c813dac`, docs `87999e9`) — deployed as 0.1.0-22 (`0ddfa09`) and wire-verified live. **Open:** in-album tap banner — stale client-side `oc:id` cache, see "Open items". Album-member propstat parity + SEARCH `d:eq`/`oc:id` fixed `16bd25c` (FROM_GOOGLE.md gaps) |
| Video previews (RC-7) | done | Bounded `duration_secs` head/tail-window lookup (`8a84f7c`); short-clip retry (`cb9aca4`); DNG preview path fixed twice (`5f3a383`, `5c1eecb`) — user-confirmed on-device 2026-12-27: videos play, DNG previews render |
| Verification plan | V1+V2 done; V5 in progress | V1 desktop sync (2026-12-23 sign-off); V2 mobile Login Flow v2 (2026-12-24 sign-off); **V5 (iOS dogfood) in progress** — videos, previews, album covers, album MOVE user-confirmed working on 0.1.0-21/22 (2026-12-27); in-album tap re-test pending (stale-cache diagnosis, see Open items); V4 pending — re-verify after the Caddy + Authelia cutover |

Detail and rationale: `docs/history/PROJECT_STATUS.md` §§3–4 and the
2026-12-26/27 work-log entries; iOS wire-contract findings in
`docs/reference/CLIENT_REFERENCE.md` §10.

## Open items (blocking MVP first)

- [x] **V1** — live desktop-client sync session. Complete against the
  production deployment on 2026-12-23 (whole-client sync, all 16 folders,
  user sign-off; front end is an Apache2 reverse proxy — Caddy + Authelia
  not yet deployed). Evidence: `docs/history/IRL_TESTS.md`
  §"V1 verification".
- [x] **V2** — Mobile Login Flow v2 sign-off. Complete 2026-12-24
  (`88ff6ea`, `ee92e4e`, `b94cdf4`, `e5d2828`, `d1dd158`). Evidence:
  `docs/history/IRL_TESTS.md` §"V2 verification".
- [ ] **In-album photo tap (V5, open defect — re-test first).** On
  0.1.0-21 the user confirmed "everything plays back and displays
  wonderfully" **except** tapping a photo inside an album, which shows the
  `_albums_photos_error_msg_` banner ("Unable to load photos. Please try
  again later!"). The canonical-`<oc:id>` server fix (`c813dac`, deployed
  0.1.0-22 `0ddfa09`) is **wire-verified correct** on album contents, the
  files tree, and SEARCH-by-`oc:fileid`. Diagnosis (2026-12-27 ~03:50
  client log + server journal, tree at `0ddfa09`): the tap fails
  **client-side before any image GET** — the iOS Realm cache still holds
  pre-fix `oc:id` rows (bare `00234663`, one `"oc"`-part) which
  `NCUtility.splitOcId` rejects (requires exactly two parts), so the
  `PhotosGridView.openPhotoViewer` guard shows the banner. The client's
  full-tree re-sync (`updateMetadatasFilesAsync`, unconditional
  delete+re-insert) ran at 03:50:45/47 — *after* the failed tap at
  03:50:18–32 — so it should have re-keyed the rows. **Next step: fresh
  re-test on-device; if the banner persists, force a complete re-sync or
  reset app data. No further server change needed for this defect.**
  Sanitised diagnosis document for external review: `~/tmp/FOR_GOOGLE.md`
  (untracked, outside the repo). Google's reply (`~/tmp/FROM_GOOGLE.md`,
  2026-12-27) confirmed the diagnosis and flagged two client-visible
  server gaps, both fixed in `16bd25c`: SEARCH `d:eq` on `oc:id` (was
  unfiltered) and album-member PROPFIND property parity (member listing
  omitted `oc:permissions`/`d:getetag`/`d:getcontenttype`/`oc:size`).
  Re-test the tap on-device after the next release carries `16bd25c`.
- [x] **SEARCH by `oc:id` string is unfiltered** — fixed in `16bd25c`.
  `src/webdav/reports.rs` special-cases `eq`/`oc:fileid` only; an equality
  on the composite `oc:id` string falls through to the generic query and
  returns the whole tree in reverse-mtime order (reproduced by curl on
  production 2026-12-27). NCK's `getFileFromFileId` sends numeric
  `oc:fileid`, which works — but any client searching by the `oc:id`
  string got wrong results. Fix (`16bd25c`): an `eq`/`oc:id` branch
  resolving the canonical `dav_oc_id(file_id, instance_id)` (plus the
  legacy bare-number shape); a foreign-instance suffix now matches
  nothing instead of the whole tree. Test:
  `search_by_oc_id_resolves_single_file`.
- [x] **Album-member PROPFIND property parity** — fixed in `16bd25c`.
  Google's reply (`~/tmp/FROM_GOOGLE.md`, 2026-12-27) confirmed the
  album-tap diagnosis and flagged that the album-member listing
  (`PROPFIND …/albums/{album}/`) omitted `oc:permissions`, `d:getetag`,
  `d:getcontenttype` and `oc:size` that the main tree emits. NextcloudKit
  parses `oc:permissions` into `file.permissions` and strips etag quotes
  (`NKDataFileXML.swift`), so the gap is client-visible. Fix (`16bd25c`):
  the member propstat now carries the full file property set
  (`d:resourcetype/`, `d:getlastmodified`, `d:getcontentlength`,
  `d:getcontenttype`, quoted `d:getetag`, `oc:permissions` RGDNVW,
  `oc:size`, `oc:fileid`, `oc:id`, `oc:favorite`, `oc:owner-id`,
  `nc:has-preview`). Test:
  `album_member_propfind_carries_full_file_properties` (asserts the
  member etag equals the main-tree etag for the same file). Not yet
  deployed — re-test on-device after the next release.
- [ ] **On-device confirmation that member removal stays removed** (tree
  at `0ddfa09`). The basename fix (`7cfdc05`, 0.1.0-20) has test coverage
  but no production wire replay yet; last open V5 write-op item.
- [ ] **Stray `PROPFIND …/albums/Doggies/ → 404`** (tree at `0ddfa09`).
  One client-log line, 2026-12-26; never explained — confirm or dismiss in
  the next device session.
- [x] **Push:** `git push origin main` — three pushes done (2026-12-25
  `3d16889..e418ad0`; 2026-12-25 `f71e4cc..262aa1a`; 2026-12-26 up to
  `51c2c5a`). **origin/main is at `51c2c5a`** (remote-verified via
  `git ls-remote` 2026-12-27; the previous claim "origin at `262aa1a`" was
  stale). Local `0ddfa09` is **56 commits ahead** (`537aedf`…`0ddfa09`,
  the whole F-2 + V5 dogfood arc) — push is a user decision ("no pushing
  yet").
- [x] **Security review fixes** — 7 critical/high from the frozen SEC-ARCH
  review (`docs/reviews/Muse-Glimmer-SEC-ARCH-REVIEW.md`) all fixed and
  regression-tested; committed `c255f5a` (fixes) + `2bc8228` (triage/docs).
  Per-finding evidence: `docs/planning/SECURITY_TRIAGE.md` #1–#7.
- [x] **`jcloud-media` audit fixes** — all 12 findings from
  `docs/reviews/JCLOUD-MEDIA-AUDIT-2026-12-22.md` fixed and regression-
  tested; committed `ca46b12`.
- [x] **Audit suite (2026-12-23)** — five frozen reviews committed `75a354f`;
  findings absorbed into `planning/SECURITY_TRIAGE.md` #8–#14 and
  `planning/OPTIMIZATION_CANDIDATES.md` §6 (E8–E16) + §7 (LDP1–LDP5).
  **All triage points closed:** #8–#9 fixed `a2118e7` (flip `6d15af9`),
  #10–#14 fixed `35ac3aa` (flip `c1e71e8`), E8–E16 fixed `008b3af` (flip
  `456da00`), LDP1–LDP5 fixed `2981254`/`68c84dd`/`4b70e91`.
  `#![warn(missing_docs)]` is enabled and enforced.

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
- **V4 — re-verify desktop-client sync after the Caddy + Authelia
  cutover** (V1 rode an Apache2 proxy; the official client has not yet
  exercised the Caddy `Remote-*`/`forward_auth` path — see
  `planning/FEATURE_TRIAGE.md` verification item 4).
- **Performance:** Tier 3/4 candidates in
  `planning/OPTIMIZATION_CANDIDATES.md` (deferred).
- **Five-dimension codebase audit (2026-12-27): COMPLETE.** Security,
  correctness, readability, optimisation, performance via three waves of
  subagents; reports in `docs/reviews/AUDIT-2026-12-27-{security,correctness,
  readability,optimisation,performance}.md` (`6f11bf4`, `161fb95`,
  `c95793d`); ranked follow-up list in
  `docs/planning/AUDIT-2026-12-27-FOLLOWUPS.md`. No critical/high security
  findings; top headroom = per-request Argon2 verify (P-1), per-child PROPFIND
  stat (P-3/C-2), re-index autocommit (O-1/P-14), unescaped LIKEs (S-1/C-9).
  No code changed by the audit; gate 179/179 re-verified at `f663f7f`.

## Verified state (latest)

- **Tests:** **179/179 green** at `c813dac` — the gate for the canonical
  `<oc:id>` work (two new tests: `ocid_is_canonical_fileid_plus_instance_id_on_every_surface`
  and the album-member contract; instance id pinned to `ocb1smt20ext3` in
  tests). `0ddfa09` is a packaging-only bump (debian/changelog + rules), so
  the gate carries. Previous gates: 177/177 at `5c1eecb` (DNG strip
  fallback), 167/167 at `4c43e67` (Round 5 write ops), 162/162 at `8a84f7c`
  (RC-7), 151/151 at `9df313c` (Round 2b). Breakdown:
  `docs/history/PROJECT_STATUS.md` §3 + work-log entries.
- **Clippy:** `--workspace --all-targets` clean — 0 warnings (re-run at
  `c813dac`). `cargo fmt --check` clean for the whole tree.
- **Working tree:** clean at `0ddfa09`; **56 commits ahead of origin/main**
  (`51c2c5a`, remote-verified) — push is a user decision.
- **Deploy:** **0.1.0-22 live on cloud1 since 2026-12-27 ~03:10 CET**
  (`dpkg` 0.1.0-22, service `active`, journal `-p err` empty,
  `instance_id = oc7dg27jdg5s` mode 0600 at `/var/lib/my-jcloud/db/instance_id`).
  Wire-level verification (all pass, production curl 2026-12-27): album
  contents PROPFIND carries canonical `<oc:id>00234663oc7dg27jdg5s</oc:id>`
  alongside `<oc:fileid>`; files-tree PROPFIND canonical on every member +
  `root-<username>` sentinel; SEARCH by numeric `<oc:fileid>234662</oc:fileid>`
  returns exactly the right file with canonical `<oc:id>`. Release history
  this arc: 0.1.0-18 (`66866f4`), 0.1.0-19 (`8eddf31`), 0.1.0-20
  (`bca404a`), 0.1.0-21 (`82e9cb7`), 0.1.0-22 (`0ddfa09`).
- **V5 on-device results (2026-12-26→27, iOS 35.3.1 / NCK 7.8.2):**
  user-confirmed working — video playback, preview generation incl. DNG
  (via the IFD1 + strip-JPEG fallbacks, `5f3a383`/`5c1eecb`), album cover
  art, album MOVE, avatar, search, file-tree browsing. **Open:** in-album
  tap (stale-cache diagnosis above; re-test pending). Client wire-contract
  findings recorded in `docs/reference/CLIENT_REFERENCE.md` §10.1/§10.2
  (`117d813`, `87999e9`).
- **Live stress test (2026-12-19):** 100,686 files / 9,625 dirs / 5.79 GB
  drop in 111.8 s, zero WARN/ERROR; DB = disk = source byte-for-byte;
  forced re-index converged; quota byte-exact; RSS flat at 592 MB.
- **IRL:** Dolphin/KIO WebDAV mount verified end-to-end
  (`docs/history/IRL_TESTS.md`); bulk-transfer + CPU analyses with graphs.

## Bottom line

**MVP complete (2026-12-24, user sign-off); project is in the dogfood-and-fix
phase.** The official iOS client has been run against production since
2026-12-26 under the "clients should not break" rule. The F-2 photos-albums
surface went from 404-on-MKCOL to a working, wire-conformant implementation
across five fix rounds (F-2 → Round 2 → Round 2b → Round 4 → Round 5 → V5
media fixes → canonical `<oc:id>`), taking production from 0.1.0-13 to
**0.1.0-22** (deployed 2026-12-27, wire-verified). The user has confirmed on
device that videos, previews (incl. DNG), album covers and album MOVE all
work.

**One open on-device defect:** tapping a photo inside an album shows the
"Unable to load photos" banner. The server side is fixed and verified
(`c813dac`); the failure is stale pre-fix `oc:id` rows in the client's local
cache, and the client's own full re-sync ran *after* the failed tap — a fresh
re-test is the next step (diagnosis: `~/tmp/FOR_GOOGLE.md`, Open items above).
Also open: the unfiltered SEARCH-by-`oc:id` fall-through (`0ddfa09`, not a
live bug), on-device member-removal confirmation (`7cfdc05`), the stray
`albums/Doggies/` 404, and **56 unpushed commits** (origin/main `51c2c5a`).

Recommended path: **morning re-test of the in-album tap → push the 56
commits → V4 when the Caddy + Authelia cutover happens** → D9 → pick P3
features by demand.