# Plugin architecture & Nextcloud parity — options + implementation plans

> **Status:** PLANNING · options study; item = one ID (PA-O1–PA-O5, PA-1–PA-4 phases).
> **Authoritative for:** the plugin/extensibility architecture decision for
> my-jcloud and the parity roadmap it unlocks.
> **Research record:** `docs/reviews/NC-RESEARCH-2026-12-24-{core-architecture,
> caldav-carddav,document-editing,rust-plugin-runtimes}.md` (frozen snapshots;
> built against a local `nextcloud/server` clone of the NC 36.0.0-dev tree and
> NextcloudKit sources, all crate versions verified on crates.io 2026-12-24).
> Claims not confirmed from source are marked UNVERIFIED.
> **Date:** 2026-12-24 · **Tree:** `37db201` · no code changes yet.
> **Re-synced 2026-12-26 (tree `388b3e1`):** the CS batch shipped after
> this doc was frozen — SEARCH/REPORT (`05cbd7f`, `028fdf2`), avatars
> (`2b9f9e5`), the OCS apps surface (`782cce9`), routing hygiene
> (`1f4f80e`). The PA items below remain unimplemented.

---

## 1. The question

Nextcloud's extensibility model is the **app**: a unit that ships routes,
DB tables, event listeners, capabilities, settings, navigation entries,
dashboard widgets, and background jobs. `my-jcloud` is a single Rust binary
with none of that machinery. The ask: what would it take to reach parity with
Nextcloud — including web-UI document editing, CalDAV, and CardDAV — and what
plugin architectures are available to us in Rust?

## 2. jcloud baseline (verified)

- Single binary, workspace: `my-jcloud` + `crates/jcloud-media` (source
  organization only; everything links into `target/release/my-jcloud`).
- Frontend constraint (AGENTS.md): askama SSR + HTMX + Alpine + Tailwind 4,
  **no bundler**. Assets embedded into the binary.
- Storage: filesystem source of truth; SQLite (`files_metadata`) index; WAL +
  FK pragmas. 10 tables today: `users`, `app_passwords`, `login_flow_sessions`,
  `ssh_keys`, `files_metadata`, `public_shares`, `user_archives`,
  `lifecycle_audit_log`, `trashbin`, `session_revocations`.
- Editor today: plain `<textarea>`, 2 MiB cap (`EDIT_MAX_BYTES`,
  `src/web/files/editor.rs`). No rich text, no collaboration, no Office docs.
- WebDAV: PROPFIND/GET/PUT/DELETE/MKCOL/MOVE/COPY/OPTIONS/HEAD over
  `/remote.php/dav/files/{user}`; chunked uploads; trashbin. SEARCH/REPORT
  shipped (CS1/CS2 — `src/webdav/reports.rs`, `05cbd7f`, `028fdf2`).
  **No LOCK/UNLOCK**
  (verified absent from the method table, `src/webdav/handlers.rs`).
- Deployment: rootless Podman, Debian trixie, single `.deb`.

## 3. What Nextcloud actually is (research digest)

Full record: `docs/reviews/NC-RESEARCH-2026-12-24-core-architecture.md`.

- App = directory under `apps/` with `appinfo/info.xml`; discovered by
  directory scan, no registry file. Two-phase lifecycle via
  `IBootstrap::register` + `IBootContext::boot` (the legacy `app.php` hook is
  gone).
- Enable/disable is a DB row (`oc_appconfig`: `enabled`, `installed_version`);
  per-group availability is first-class (JSON group-id list).
- Routes are collected by reflection from PHP attributes (`#[ApiRoute]`,
  `#[OCSRoute]`, `#[PublicPage]`, `#[NoCSRFRequired]`, rate-limit attrs);
  OCS envelope with pseudo-statuses 996–999 mapped only in OCS v2.
- `RegistrationContext` exposes **~35 extension points** (event listeners,
  capabilities, dashboard widgets, services, middleware, search/preview
  providers, task-processing providers, …). This is the parity surface a
  plugin system must reproduce — at least the subset that matters.
- Events: typed event bus with priorities and lazy service listeners; the
  only supported way apps observe core lifecycle.
- Background jobs: durable rows in `oc_jobs` with a `reserved_at` lease
  column — a single-worker queue pattern.
- Migrations: shared `oc_migrations` table; apps ship their own migration
  classes in `<app>/lib/Migration/`. A fresh install runs ~99 migrations;
  there is no baseline schema snapshot.
- Capabilities: aggregated from `ICapability` providers, tiered public /
  logged-in / initial-state, served at `/ocs/v2.php/cloud/capabilities`.
- App store: the bundled `appstore` app is only a catalog browser; install /
  verify lives in `OC\Installer` — download tarball, SHA512 signature against
  a cert chain + CRL check, then enable.

**Key Nextcloud facts that shape our design** (all verified in the clone):

1. CalDAV/CardDAV live in `apps/dav` as hand-written SQL backends
   (`CalDavBackend.php`, `CardDavBackend.php`, ~3 800 lines each, no ORM)
   extending Sabre DAV plugins. There is no calendar/contacts app in the
   server repo — those UIs are separate repos.
2. Object ETag = **MD5 of the raw stored bytes**; NC 36 has **no `revision`
   column and no `schedule-tag` implementation** — ETag is the only per-object
   revision token. Sync uses per-collection monotonic `synctoken` counters +
   change tables (`calendarchanges`, `addressbookchanges`; ops 1=add/2=modify/
   3=delete) with the subtle truncation contract (return the *highest returned*
   token when truncated, the *current* token otherwise — get it wrong and
   every client drifts one change per cycle).
3. Nextcloud Text has **no WebSocket server** — y-websocket is patched for
   HTTP transport with 300 ms polling (or the separate Rust `notify_push`
   sidecar). Embedding `yrs` would beat NC's own design on latency.
4. The server repo ships **zero client-visible WebDAV locking** — only an
   internal `file_locks` TTL-counter table + `FakeLockerPlugin`; real
   LOCK/UNLOCK/lock-discovery lives in the external `files_lock` app.
5. The "open in editor" surface is the OCS `directEditing` API + one-time
   token webview + `openlocaleditor` (`nc://` protocol, 128-char token,
   10-min TTL). The `/apps/files/api/v2/openeditor` endpoint does not exist.
6. Office previews are LibreOffice headless `--convert-to png` (or
   Collabora `/cool/convert-to/png`). Richdocuments WOPI auth is an opaque
   `access_token` query param (not JWT); OnlyOffice is the JWT alternative.
7. Unreadable DAV subtrees return **404, not 403**; multiget hrefs are
   silently dropped — deliberate client-compat behavior to replicate.

## 4. Parity target inventory

| Group | Nextcloud provides | jcloud today | Gap |
| --- | --- | --- | --- |
| Files | filecache, shares, versions, trashbin, external storage, comments, systemtags | files + trashbin + public shares | versions, comments, tags, external mounts, user/group shares |
| Search | DAV SEARCH/REPORT + unified search providers | shipped (CS1/CS2/CS4: `05cbd7f`, `028fdf2`, `782cce9`) | unified providers only |
| CalDAV | calendars, sync-collection, iTIP scheduling, free-busy | none | full (PA-1) |
| CardDAV | addressbooks, sync, vCard CRUD | none | full (PA-1) |
| Editing | Text app (collab), richdocuments (Collabora/OnlyOffice), viewer, file locks | textarea | full (PA-2) |
| Apps surface | OCS app APIs, dashboard, notifications, settings | capabilities + user endpoints | stubs + real endpoints (CS4), plugin host (PA-3) |
| Auth | OAuth2, 2FA, SSO, provisioning API | Login Flow v2 + app passwords + Authelia | partial (by design) |

## 5. Plugin architecture options

- **PA-O1: Compile-time app registry (in-binary trait objects)** — apps are
  Rust modules registered at startup via `linkme` distributed slices; no
  dynamic loading, no sandbox (trusted code).
- **PA-O2: Native dynamic libraries (`cdylib` + libloading)** — Rust `.so`
  plugins loaded at runtime; full speed, no sandbox, ABI/crash coupling.
- **PA-O3: Embedded scripting** — Lua/JS/Rhai hooks for admin-level
  automation; not full-app parity.
- **PA-O4: WASM plugins (wasmtime Component Model + WIT)** — plugins as
  `.wasm` data loaded at runtime; sandboxed, typed versioned contract,
  language-agnostic guests.
- **PA-O5: Sidecar services** — plugins as separate processes (HTTP/gRPC or
  containers); closest to Nextcloud's AppAPI/exApps model.

Full per-option analysis with verified crate versions:
`docs/reviews/NC-RESEARCH-2026-12-24-rust-plugin-runtimes.md`.

## 6. Implementation plans per option

Effort scale: **S** < ~1 day · **M** ~2–5 days · **L** ~1–2 weeks ·
**XL** > 2 weeks (single experienced Rust dev, actix + sqlx/SQLite, existing
WebDAV plumbing reusable).

### PA-O1 — Compile-time app registry (foundation for everything)

**Mechanism.** A `jcloud-plugin` API crate defining a `Plugin` trait:
manifest (id, name, version, api-version, capabilities, event subscriptions,
route prefixes), lifecycle (`boot`/`shutdown`), and host services (request
context, sandboxed filesystem access, DB access, HTTP client, event
pub/sub, durable job scheduling). First-party apps (CalDAV, CardDAV, editor,
OCS stubs) are workspace modules or crates registered statically; `linkme`
(0.3.40, verified) provides distributed-slice registration without a
hand-maintained list.

**Stack additions.** New workspace member `crates/jcloud-plugin-api` (trait +
host-service types, `async-trait` or native async fn in trait — Rust 1.99/
edition 2024 makes RPITIT feasible, verify at implementation); `linkme`
dependency; in-binary event bus (tokio broadcast or a small ordered
dispatcher); plugin-owned tables via a naming convention
(`<plugin-id>_*`), each app shipping its own `sqlx` migrations registered
alongside `sqlx::migrate!` (the single-binary rule holds: migrations embedded
with `include_str!`-style embedding, exactly as today).

**DB delta.** New core tables: `app_registry` (Nextcloud `oc_appconfig`
analogue: id, enabled, installed_version, config JSON — enable/disable as DB
rows, per-group availability optional), `app_jobs` (durable `oc_jobs`
analogue with `reserved_at` lease). Everything else is per-plugin prefixed
tables. See §9.

**Effort.** Host API + registry: **S–M**. It exercises the plugin contract
before it becomes a runtime contract — every other option needs the same API,
so this is the common foundation, not a detour.

**Blocks / limits.** Third parties must build against our API crate on our
release train (Rust-only). No runtime install/upgrade of plugins. Fine for
first-party parity; insufficient as the *only* tier if a third-party ecosystem
is a goal.

**Packaging.** Perfect: single binary unchanged; `.deb` and trixie-slim image
untouched.

### PA-O2 — `cdylib` + libloading (rejected as primary)

**Mechanism.** Plugins as `.so` loaded with `libloading` (0.9.1, verified);
`abi_stable` (0.11.3, verified) or `ghost-cell` (0.2.6, verified) for
type-stable FFI across rustc versions.

**Why rejected.** Rust's ABI is unstable across compiler versions; `abi_stable`
fixes layout-UB with load-time checksums but does **not** fix crashes (a
segfaulting plugin kills the host), unload (rarely safe), or glibc/rustc
coupling — and under rootless Podman the toolchain-matrix problem gets worse.
The postgres/nginx/redis precedents all use *narrow C ABIs with version
checks*, which is a lot of hand-built surface for less safety than WASM.

**Effort.** Build **M**, maintain **L** (ABI/versioning forever).

### PA-O3 — Embedded scripting (a feature, not the architecture)

**Verified engines:** `rhai` 1.27.0, `mlua` 0.12.3, `rlua` 0.20.1,
`deno_core` 0.415.0, `boa_engine` 0.22.0, `rquickjs` 0.15.0.

- `rhai` — fast, memory-safe, but synchronous/blocking: good for admin and
  lifecycle hooks (retention policies, webhook hooks), cannot carry full apps.
  Effort **S**.
- `mlua` (async + serde support) or `rquickjs` — broader hooks; effort **M**.
- `deno_core`/V8 — full JS apps but ~30 MB prebuilt glibc-coupled static lib;
  poor fit for the trixie-slim image. Effort **L**, rejected for weight.
- `boa_engine` — pure Rust but too slow for app workloads.

**Plan.** Add rhai hooks in phase PA-2 *alongside* PA-O1; treat it as
automation glue, never as the app runtime.

### PA-O4 — WASM: wasmtime Component Model + WIT (recommended dynamic tier)

**Mechanism.** A WIT world `jcloud:plugin` (the host API of §6-PA-O1,
expressed as a component interface) compiled with `wit-bindgen` (0.64.1,
verified) on both sides. Plugins are `.wasm` components stored as data under
`/var/lib/my-jcloud/plugins/` (in-container: the same path on the `/data`
volume). `wasmtime` (52.0.1, verified) hosts them with linear-memory
isolation, no ambient syscalls, per-plugin stores, epoch/fuel metering.
Enable/disable = DB rows (`app_registry`); signature verification on upload
mirrors Nextcloud's app-store posture (SHA512 + cert chain).

**Guest language freedom.** Rust today; JS via StarlingMonkey (not on
crates.io — ships as Wasm artifacts; latest release 2026-11-24) or
`jco`/ComponentizeJS (UNVERIFIED exact versions); Python via componentize-py
(UNVERIFIED). The WIT contract is what makes this durable: plugins survive
host upgrades, which is exactly what kills cdylib and forces hand-rolled
protocols on extism.

**Alternatives considered.** `extism` (1.42.0, verified; PDK 1.4.1) — fast
bytes-in/bytes-out ABI, ~15 language PDKs, but not Component Model, no WIT,
and project-momentum questions (zeroclaw migration story; hivebook health
note). Use only if schedule forces it, with a planned migration to the WIT
host. `wasmer` (7.6.0, verified) — equivalent engine choice; wasmtime is the
reference Component Model implementation and every guest toolchain targets it
first, so wasmtime wins on ecosystem gravity.

**Risks.** (a) Async WIT ↔ actix integration is the main unknown — spike it
first in this phase (host functions that drive actix handlers from
component futures, or a channel bridge). (b) WASI transitive C deps need a
`cargo tree` audit before packaging. (c) DB access design: prefer
"plugin owns `<plugin-id>_*` tables, host brokers queries" over raw SQL
passthrough.

**Effort.** Build **L**, maintain **M** (WIT is versioned; the host API is a
contract). Perf: wasmtime/wasmer measured near-native for CPU; Wasmtime-based
containers ~8% median compute slowdown vs Docker (ACM 10.1145/3712197) — but
plugin hot paths are I/O-bound, so overhead lands on host-function
marshalling, not compute.

### PA-O5 — Sidecar services (last resort)

**Mechanism.** Plugins as separate processes/containers speaking HTTP or
gRPC to the host; matches Nextcloud's AppAPI/exApps (Docker/Podman deploy
daemon) model. Best isolation, any language.

**Why last.** Breaks the single-binary identity; adds a process fleet to
operate; the `.deb` story would need a Podman socket jcloud doesn't have
today. Revisit only when a real non-Rust service plugin (e.g. an ML indexer)
actually appears — and even then an HTTP sidecar can be implemented *on top
of* the PA-O1 host API as one more plugin type.

**Effort.** **L–XL**.

## 7. Comparison tables

### 7.1 Runtime options matrix

Scores: ✗✗ poor → ✓✓✓ excellent. From
`docs/reviews/NC-RESEARCH-2026-12-24-rust-plugin-runtimes.md` §6 (crate
versions verified on crates.io 2026-12-24).

| Criterion | PA-O1 compile-time | PA-O2 cdylib (abi_stable) | PA-O3 scripting | PA-O4 WASM (wasmtime+WIT) | PA-O5 sidecar |
| --- | --- | --- | --- | --- | --- |
| Isolation | ✗ none (trusted Rust) | ✗ none in-process; crash kills host | ~ engine sandbox, bounded | ✓✓✓ linear memory, no ambient syscalls | ✓✓✓ OS process/container |
| Language support | Rust only | Rust (+C) | Rust host; Lua/JS scripts | Rust, JS (StarlingMonkey/jco), Python (componentize-py) | anything |
| Third-party authorability | poor–fair (your API crate, your release train) | poor (toolchain/glibc coupling) | fair (script scope only) | good (WIT stable contract; WASI toolchains) | excellent (HTTP contract) |
| Perf overhead (non-CPU work) | none | none | low (interp) | low–none; ~8% compute penalty measured vs Docker; marshalling on host calls | high (process/network hop) |
| Packaging (.deb + podman) | perfect | good (.so; glibc/rustc coupling) | good (static link) | good (.wasm as data; pure-Rust host) | stretches story (extra images; Podman socket) |
| Effort-to-build | S–M | M | S (rhai) … L (deno_core) | L | L–XL |
| Effort-to-maintain | S first-party / M public API | L (ABI forever) | M | M (WIT versioned) | L (process fleet) |
| Blocks a 3rd-party calendar app? | no — but only in-Rust authors on your train | no — only if they match toolchain | yes for full apps (hooks only) | no | no |

### 7.2 Parity-feature effort tables

CalDAV/CardDAV (from `docs/reviews/NC-RESEARCH-2026-12-24-caldav-carddav.md`
§6.1 — NC reference column points into the frozen research record):

| Phase | Item | Effort |
| --- | --- | --- |
| P0 | DAV method dispatch over virtual calendars/addressbooks trees + ETag/`If` handling | L |
| P0 | Principals endpoint (`calendar-home-set`, schedule URLs, email) | M |
| P0 | URI-space routing (`/remote.php/dav/calendars/…`, `/addressbooks/…`) + auth reuse | S |
| P1 | Calendar CRUD (MKCALENDAR, PROPPATCH, synctoken) | M |
| P1 | Calendar-object CRUD (raw .ics blob, UID-conflict 409, ETag=md5(data)) | M |
| P1 | ACL engine incl. hide-unreadable-as-404 | L |
| P1 | calendar-query REPORT (time-range → occurrence-bounds SQL) | M |
| P1 | calendar-multiget | S |
| P2 | Change tracking (calendarchanges/addressbookchanges) + sync-collection REPORT with truncation contract | M |
| P3 | CardDAV core (addressbook + card CRUD, RFC 6352 UID conflict, query REPORT, multiget) | M + M + S |
| P4 | Sharing (`dav_shares`, POST-share, public links, group proxies) | M ×3 |
| P5 | iTIP scheduling (message model, inbox/outbox, mail invitations + token accept/decline, free-busy) | L ×3 + M |
| P6 | Deferred: webcal subscriptions, trashbin/restore, reminders, search index, import/export, federation, rooms, birthday calendar | each M–XL |

Document editing ladder (from `docs/reviews/NC-RESEARCH-2026-12-24-document-editing.md`
§4):

| Rung | Scope | Effort | Parity type | Deps |
| --- | --- | --- | --- | --- |
| B | WebDAV LOCK/UNLOCK/discovery + 423 enforcement + TTL cleanup | M | **official-client** + web | — |
| A | CodeMirror 6 + md preview + highlighting + ETag conflict on save | S | jcloud-web | — |
| E | Text/PDF/office previews + cache (LibreOffice headless or converter) | S–M | jcloud-web | — |
| C | Embedded `yrs` WebSocket collaborative editing (CodeMirror+yjs client) | M–L | jcloud-web | A, B |
| D | Office editing via Collabora WOPI (extra container) — **decided 2026-12-24; OnlyOffice dropped** | L | jcloud-web | B |
| F | directEditing + openlocaleditor OCS emulation for official clients | S | official-client | C |

Sequencing: **B → A → E → C → D → F**. B is the only editing rung with
official-client value and unblocks everything editor-related; A/E are visible
wins with no dependencies; C is the highest-leverage jcloud-web feature (and
cheaper than NC's own implementation thanks to embedded yrs over their HTTP
polling); D lands once locks + file serving are solid; F is cheap final
polish.

### 7.3 Plugin-tier effort

| Phase | What | Effort |
| --- | --- | --- |
| PA-1 | PA-O1 registry + host API + first-party CalDAV/CardDAV apps | S–M (host) + L/XL (apps, §7.2) |
| PA-2 | rhai admin/lifecycle hooks | S |
| PA-3 | wasmtime + WIT dynamic tier (`.wasm` plugins, DB-row enable/disable, signature verification) | L |
| PA-4 (optional) | StarlingMonkey/jco JS guests; sidecar bridge as an O1 plugin type | M–L |

## 8. Recommendation

**Hybrid, phased: PA-O1 now (foundation + first-party parity), PA-O4 as the
dynamic third-party tier, rhai hooks alongside, sidecars only if ever forced.**

1. **PA-O1 first is the foundation, not a compromise.** Every option needs the
   same host API (lifecycle, route registration, DB, files, events,
   capabilities — WIT sketch in
   `docs/reviews/NC-RESEARCH-2026-12-24-rust-plugin-runtimes.md` §8). Building
   it as first-party trait-object apps delivers CalDAV/CardDAV/editing parity
   with zero new runtime deps and a perfect packaging story — and exercises
   the API before it becomes a contract.
2. **PA-O4 (wasmtime Component Model) is the right dynamic tier** — the only
   option that simultaneously gives real isolation, a *versioned typed
   contract* (WIT) so plugins survive host upgrades (the exact problem that
   kills cdylib and forces hand-rolled protocols on extism), near-native
   performance for I/O-bound work, pure-Rust host deps (single-binary story
   intact), and `.wasm` files as inert, verifiable data (Nextcloud's
   app-store verification posture).
3. **Extism** = fast-but-fragile alternative; only if the schedule forces it,
   with a planned WIT migration. **cdylib** = rejected structurally (ABI,
   crashes, glibc coupling under rootless Podman). **deno_core/V8** = rejected
   for weight. **Scripting** = a feature (PA-2), not the architecture.
4. **Versioning rule for all tiers:** the host publishes `api-version`;
   plugins outside the supported range are refused at load with a clear error
   (postgres `PG_MODULE_MAGIC` / nginx version-check / redis
   `RMAPI_FUNC_SUPPORTED` discipline). With WIT this is nearly free.
5. **Deployment mapping:** plugins (`.wasm`) in `/var/lib/my-jcloud/plugins`
   (same path on the container's `/data` volume — nothing in the trixie-slim
   image changes); enable/disable = `app_registry` DB rows; signature
   verification on upload.

## 9. How much of the Nextcloud DB do we replicate?

### 9.1 What we already replicate (lean subset)

Nextcloud's core schema is ~60+ tables (all created by a 99-migration chain;
no baseline snapshot — research record, core-architecture §5). `files_metadata`
is a lean analogue of `oc_filecache`:

| Nextcloud (`oc_filecache`) | jcloud (`files_metadata`) | Note |
| --- | --- | --- |
| `fileid` (PK) | `file_id` (PK autoincrement) | the `oc:fileid` clients see |
| `storage` + `path_hash` (unique) | *(omitted — single local storage)* | only needed with external mounts |
| `path` + `parent` + `name` | `rel_path` (single column) | NC normalizes; we keep the full path |
| `size`, `mtime`, `etag` | `size_bytes`, `updated_at`, `etag` | direct parity |
| `mimetype`/`mimepart` (FK to `oc_mimetypes`) | `mime_type` string | NC normalizes via table; we infer |
| `permissions` bitmask | *(omitted — ACLs per DAV tree)* | needed only if we add NC-style ACLs |
| `checksum`, `encrypted`, `storage_mtime` | *(omitted)* | encryption app territory |

Plus: `oc_users` ≈ `users`; `oc_authtoken` ≈ `app_passwords`; `oc_login_flow_v2`
≈ `login_flow_sessions`; `oc_share` (link shares only) ≈ `public_shares`;
trashbin ≈ `trashbin`. **Roughly 6 of Nextcloud's ~60 core tables have a
jcloud counterpart — and ours are leaner by design.** That is the intended
footprint, not a gap to close blindly.

### 9.2 What parity adds (new tables, all plugin/feature-scoped)

| Feature | Tables to add (NC names in parens) | Count |
| --- | --- | --- |
| Plugin platform (PA-O1/O4) | `app_registry` (≈`oc_appconfig`), `app_jobs` (≈`oc_jobs`), `app_preferences` (≈`oc_preferences`) | 3 |
| CalDAV | `calendars`, `calendarobjects`, `calendarobjects_props`, `calendarchanges`, `schedulingobjects`, `calendar_invitations`, `calendar_reminders` (NC: same names, `apps/dav` migrations) | 7 |
| CardDAV | `addressbooks`, `cards`, `cards_properties`, `addressbookchanges` | 4 |
| DAV sharing | `dav_shares` (calendar/addressbook shares; reuse `public_shares` pattern for links) | 1 |
| WebDAV locks (rung B) | `file_locks` (NC's is a TTL counter, not RFC 4918 tokens — build real lock tokens) | 1 |
| Editing (rungs C/D) | `documents` (yjs state/step log per doc) — optional, only if collab needs state beyond file bytes | 1 |
| Previews (rung E) | `previews` cache (keyed file id + size + etag) | 1 |

**Total: ~17–18 new tables** takes jcloud from 10 to ~27–28 — still under
half of Nextcloud's core-schema footprint, and every added table is owned by
one feature/plugin with a stable ID prefix.

### 9.3 What we deliberately skip (and why)

| Nextcloud table group | Skip rationale |
| --- | --- |
| `oc_storages`, `oc_mounts` | no external-storage backend planned; local FS is the story |
| `oc_accounts*` (federation/OCM) | out of scope; Authelia/SSO covers identity federation |
| `oc_group*`, `oc_group_admin` | groups deferred; `Remote-Groups` header + Authelia already model this |
| `oc_properties`, `oc_systemtag*`, `oc_comments*`, `oc_vcategory*` | deferred product features (D-items); add only on demand |
| `oc_bruteforce_attempts` | covered by proxy/rate-limit layer (Caddy/Authelia) |
| `oc_webauthn`, `oc_twofactor*` | Authelia owns 2FA/SSO by design |
| `oc_previews*` variants | one lean cache table instead of NC's preview_locations/collres sprawl |
| `oc_llm_tasks`, `oc_taskprocessing_*`, `oc_text2image_*` | future AI surface; not parity-relevant |
| `oc_mimetypes` | infer from extension + `jcloud-media`; no mimetype registry table |
| `oc_filecache_extended`, `oc_share*` (new sharing schema) | NC's post-2022 share-schema complexity is not needed at our scale |

### 9.4 Migration mechanics to mirror

- Shared migration tracker + per-plugin migration files: jcloud already
  embeds migrations with `sqlx::migrate!`; extend with a second embedded
  migration set per plugin crate (or a `migrations/<plugin>/` directory) and
  a `schema_migrations`-style version table keyed by plugin — the Nextcloud
  pattern (apps ship `lib/Migration`, tracked in shared `oc_migrations`) maps
  cleanly onto sqlx.
- ETag discipline: object ETags = MD5 of raw bytes (NC-verified), collection
  signals via `getctag`/`sync-token` — replicate exactly or clients drift.

## 10. Open questions / risks

1. **Async WIT ↔ actix bridge** — the PA-3 spike item (main technical risk).
2. `yrs` maturity for long-lived shared docs under many concurrent sessions —
   benchmark before committing rung C (UNVERIFIED at production scale).
3. ~~Collabora vs OnlyOffice container choice~~ — **DECIDED 2026-12-24
   (user sign-off): Collabora Online via WOPI.** Rationale: WOPI lock ops
   (`X-WOPI-Lock`) map onto the rung-B lock tokens instead of a second
   lock table; WOPI is a public protocol vs Ascensio's vendor API; the
   same container's `/cool/convert-to` covers rung-E previews; opaque
   fileId-bound tokens vs a shared JWT secret. OnlyOffice remains viable
   but is dropped.
4. Whether a third-party plugin ecosystem is actually a goal — if not, PA-3/4
   can be deferred indefinitely and PA-O1 alone carries parity.
5. Sabre internals (server core, ACL plugin, VObject) are not vendored in the
   clone — those behaviors are cited via NC usage and marked UNVERIFIED in
   the research record; re-verify against sabre/dav docs during implementation.