# Client API gaps: SEARCH/REPORT, avatars, OCS "apps"

> **Status:** PLANNING · backlog; item = one ID (CS1–CS9).
> **Authoritative for:** closing the client-visible 404 gap observed on
> production, with acceptance criteria.

Date: 2026-12-24 · Tree: `37db201` · Trigger: production log
`jcloud-3-2.log` (2026-12-24) — iOS client (Nextcloud-iOS 35.3.1,
NextcloudKit) 404ing on avatar, REPORT search, and dashboard-widget
endpoints. Desktop client (mirall 35.0.7) is unaffected — its traffic in
the log is PROPFIND polling plus GET sync, all 200/207.
Added 2026-12-25: CS1 follow-up + **CS7–CS9** (iOS-parity batch, all
delivered the same day in `103b42f` / `0.1.0-9`).

Cross-references: `FEATURE_TRIAGE.md` — CS2 ↔ **D18**, CS1/CS3/CS4 ↔
**D27–D29** (added there 2026-12-24), CS6 ↔ **V5** (verification plan),
CS9 ↔ **M8** (M8 covers the web-UI share half, done `6b8b64c`; CS9 is the
client-facing OCS API half).
Each item below carries a one-line `Triage:` notation (item, source,
blockers). CS5 stays CLIENT_API_GAPS-only — a defect fix, not a feature
(decided 2026-12-24, no FEATURE_TRIAGE D item).

Primary sources consulted: `nextcloud/NextcloudKit` (main, downloaded
2026-12-24 — the networking library behind the official iOS app),
`nextcloud/server` (Avatar, dashboard OCS controller), ownCloud/Nextcloud
developer manuals (WebDAV search, filter-files). Items not confirmed from
primary sources are marked **UNVERIFIED**.

---

## 1. What the clients actually send (verified from client source)

| Request | Client code | Real server answer |
| --- | --- | --- |
| `SEARCH <base>/remote.php/dav` with `d:searchrequest/d:basicsearch`, scope `/files/<user>`, `d:like` on `d:displayname` (`%term%`), also `d:eq` on `oc:fileid` | `NextcloudKit+WebDAV.swift` `search()`/`searchLiteral()` — note: **no user segment in the URL**; the user comes from auth and the scope comes from the body | 207 multistatus (SearchDAV + files app) |
| `REPORT /remote.php/dav/files/<user>` with `oc:filter-files` + `<oc:favorite>1</oc:favorite>` (and `<oc:systemtag>` for tags) | `NextcloudKit+WebDAV.swift:966` + `NKDataFileXML.getRequestBodyFileListingFavorites` | 207 multistatus (files DAV plugin, Sabre) |
| `oc:search-files` REPORT with `oc:pattern`/`oc:limit`/`oc:offset` (ownCloud legacy shape) | ownCloud/Nextcloud developer manual; ocis implements it | 207 multistatus |
| `GET index.php/avatar/<user>/<size>` — decoded with `UIImage(data:)`, so the body **must be raster (PNG/JPEG); SVG does not decode** | `NextcloudKit+API.swift:649` | generated initials-on-color PNG (or uploaded avatar), public |
| `GET ocs/v2.php/apps/dashboard/api/v1/widgets` — parses `ocs.data` as a widget map; a 404 is *tolerated* but logged as a failure | `NextcloudKit+Dashboard.swift` | dashboard app OCS controller; 404 when the app is off |
| `GET ocs/v2.php/search/providers` then `ocs/v2.php/search/providers/<id>/search?term=` — unified search; the app falls back to the literal `SEARCH` above when providers are missing | `NextcloudKit+Search.swift` | search app / files provider |

Known 404-noise consequence: repeated client 404s can trip admin
fail2ban-style rules on the production host (nextcloud/ios#4278 — same
shape of 404 storm; the issue is closed as "client should not request
non-existing URLs", i.e. the server side is considered correct but noisy).
Quieting our 404s has operational value, not just cosmetic value.

## 2. How real Nextcloud handles these situations

- **Search is a server feature, not an app:** Nextcloud implements RFC
  5323 `SEARCH` (SearchDAV plugin + files search provider) and the
  ownCloud-era `REPORT` shapes. The scope/depth/limit in the request body
  bound the result set; the response is a normal `d:multistatus` with the
  requested properties.
- **"Apps" are just URL conventions + the OCS envelope:** every feature
  beyond core (dashboard, notifications, user_status, …) is an app that
  registers controllers under `/ocs/v2.php/apps/<app>/api/v1/...` (or
  `/apps/<app>/...`); `OCSController`/AppFramework produce the
  `<ocs><meta><data>` envelope. A missing/disabled app 404s, and clients
  are built to degrade: dashboard tab hides, unified search falls back to
  literal search. Capabilities advertise *server* features; app presence
  is discovered by probing. **There is no plugin protocol to emulate —
  the interface is the URL prefix plus the envelope.** That is exactly
  reproducible in a single Rust binary as compile-time modules.
- **Avatars:** `OC\Avatar\Avatar` generates a square of a color derived
  from a hash of the display name with the user's initials (first letter
  of the first two words, `?` when empty), rendered from an SVG template
  to PNG via GD/Imagick; a user-uploaded avatar takes precedence. The
  endpoint is public and cacheable.
- **Key asymmetry to exploit:** Nextcloud searches the filesystem
  (SearchProvider walks/re-indexes); jcloud already has
  `files_metadata` — an indexed rel_path/parent_path/etag/size/mime
  store. Search for us is one SQL query, not a tree walk.

## 3. Items

### CS1. WebDAV `SEARCH` + `REPORT` file search — priority 1

> **Triage:** D27 (FEATURE_TRIAGE.md, added 2026-12-24) — revisits that
> doc's Out of Scope "PROPFIND REPORT/search" note: not needed for sync,
> needed for iOS in-app search. **Source:** NextcloudKit `searchLiteral` /
> `NKDataFileXML.swift`; ownCloud `oc:search-files` manual. **Blocked by:**
> — (`quick-xml` reintroduced deliberately, reversing D15's removal).
The recurring 404 in the log (`REPORT /remote.php/dav/files/jgtaylor` →
404) and the iOS in-app search both need this.

- New module `src/webdav/reports.rs`; wire `"SEARCH" | "REPORT"` into the
  method table in `run()` (`src/webdav/handlers.rs:284`). Both methods
  already reach `run()` — `web::route()` on the DAV resources matches any
  method and the log proves REPORT dispatches today; only the handler arm
  is missing.
- Body parsing: add `quick-xml` (small, pure-Rust, the only new dep) —
  the request bodies are fixed-shape and small; a hand-rolled scanner is
  possible but brittle across the three shapes.
- Support, in priority order:
  1. `d:searchrequest/d:basicsearch` — `d:like` on `d:displayname`
     (`rel_path LIKE '%term%'`), `d:eq` on `oc:fileid`
     (`file_id = ?`), scope `d:href` + `d:depth` (prefix filter on
     `rel_path`, depth 0 = exact match), `d:limit/d:nresults` (cap,
     default e.g. 500).
  2. `oc:search-files` REPORT — `oc:pattern`, `oc:limit`, `oc:offset`.
  3. `oc:filter-files` REPORT — favorite/systemtag rules (see CS2).
- Response: 207 `d:multistatus` reusing the existing `propstat` builder.
  Serve properties from the `files_metadata` row (etag/size are indexed —
  no fs stat needed); `oc:permissions` letters as in propstat.
- SEARCH must work at the DAV root (`/remote.php/dav`, user from
  credentials) because that is where NextcloudKit sends it; REPORT lands
  on the per-user files route.
- Performance note: `LIKE '%term%'` is a per-user full scan of
  `files_metadata`. At the verified 100k-file scale this is fine; the
  `nresults` cap bounds the response. FTS5/trigram is a documented
  future option, not part of this item.
- **DONE** (`05cbd7f`): `src/webdav/reports.rs` (quick-xml) serves
  `SEARCH` (RFC 5323: `d:like` on displayname, `d:eq` on `oc:fileid`,
  scope/depth, limit cap 500) and `REPORT` `oc:search-files`
  (pattern/limit/offset) from `files_metadata` only; 207 responses render
  from index rows. `oc:filter-files` parses and answers an empty
  multistatus until CS2. Five `tests/webdav.rs` fixtures cover all shapes,
  scope/depth, bad bodies (400) and unauthenticated (401). Deviations
  from the plan: responses render from index rows rather than reusing
  `propstat` (which stats the filesystem); `oc:filter-files` favorites
  return empty until CS2 rather than erroring.
- **Follow-up fix** (`cb1fb27`, deployed as `0.1.0-5` 2026-12-25): the
  first cut kept only the last `<d:literal>`, so NextcloudKit's
  `searchMedia` body (nested `d:and`/`d:or`, `d:like` on
  `d:getcontenttype`, `d:lt`/`d:gt` date bounds) searched filenames for a
  date string and returned an empty 207 — the iOS "search in progress"
  symptom in the `0.1.0-4` log. The parser now collects every
  `d:where` comparison as `(operator, property, literal)`; media
  searches map to MIME-prefix + `updated_at` filters. Tests added for the
  byte-exact `searchFileName` body and the `searchMedia` body.
- **Follow-up (`103b42f`, deployed as `0.1.0-9` 2026-12-25):** the media
  search now satisfies the iOS Photos surface — every hit renders
  `nc:has-preview`, `nc:upload_time` (epoch) and
  `nc:metadata-files-live-photo` (batched same-stem `.mov` sidecar
  lookup; HEIC live photos carry their MOV, the client hides the MOV and
  surfaces the video). Date bounds are inclusive `(epoch, operator)`
  tuples and `d:lte`/`d:gte` were added; the exclusive `d:lt` cursor the
  iOS "older media" paging sent previously dropped boundary items.
  `xmlns:nc` added to the multistatus root. Verified in production
  (incl. a real HEIC+MOV pair) — see CS7–CS9 for the rest of the batch.

### CS2. Favorites: `oc:filter-files` + the favorite flag — priority 1b (needs CS1)

> **Triage:** D18 (FEATURE_TRIAGE.md) — D18 covers the `oc:favorite` +
> PROPPATCH half; this item adds the `oc:filter-files` REPORT half and the
> `favorite` column. **Source:** FEATURE_TRIAGE.md D18; NextcloudKit
> favorites REPORT. **Blocked by:** CS1 (REPORT parsing), D18 (PROPPATCH
> write path).
- Migration `0005_favorites.sql`: `favorite INTEGER NOT NULL DEFAULT 0`
  on `files_metadata` (+ index on `(user_id, favorite)` if the index
  proves useful; decide during implementation).
- `oc:filter-files` with `<oc:favorite>1</oc:favorite>` →
  `WHERE favorite = 1`; `<oc:systemtag>` → empty result set initially
  (tags table deferred — note in the item, do not fake matches).
- Emit `<oc:favorite>` in propstat; support toggling via PROPFIND
  propertywrite. **UNVERIFIED:** which endpoint the iOS app uses to set
  favorites (DAV propertywrite vs an OCS call) — confirm from client
  source during implementation; the desktop client's favorite handling is
  a better-documented path.
- **DONE** (`028fdf2`): migration `0005_favorites.sql` adds
  `files_metadata.favorite` (partial index on favorites only).
  `src/webdav/proppatch.rs` toggles `oc:favorite` via PROPPATCH (207
  per-property results; 403 for read-only props, 404 for unknown
  paths); `propstat` emits `<oc:favorite>` from the index row; REPORT
  `oc:filter-files` `favorite=1` filters on the column, `oc:systemtag`
  stays empty (no tags table). Round-trip test in `tests/webdav.rs`.
  The iOS favorite-set path was not re-verified from client source;
  PROPPATCH is the standard DAV propertywrite the desktop client uses.

### CS3. User avatars — priority 2 (cheap, visible polish)

> **Triage:** D28 (FEATURE_TRIAGE.md, added 2026-12-24). **Source:**
> NextcloudKit `NextcloudKit+API.swift:649`; `nextcloud/server`
> `lib/private/Avatar/Avatar.php`. **Blocked by:** —
- Routes: `GET /index.php/avatar/{user}/{size}` and the legacy
  `/avatar/{user}/{size}` shape; public (no auth — Nextcloud avatars are
  fetchable anonymously); size clamped (e.g. 16–1024) to bound memory.
- Generation with the existing `image` crate (png encode already enabled —
  **zero new deps**): solid-color square, color deterministically derived
  from a hash of the display name (Nextcloud's scheme), initials = first
  letters of the first two words uppercased, `?` when empty. Text via a
  small embedded bitmap font scaled to the size (the `image` crate has no
  text renderer; a 5×7 font block is ~100 lines and dependency-free).
  Alternative if the font work grows legs: an SVG template served as
  `image/svg+xml` **only if** we confirm the client rasterizes it — it
  does not per `UIImage(data:)`, so PNG is the contract.
- Deterministic output → strong ETag + `Cache-Control: private, max-age`.
- Stage 2 (separate item if picked up): user-uploaded avatar per user
  (settings upload → stored under the user's data dir) takes precedence
  over the generated one, matching Nextcloud.
- **DONE** (`2b9f9e5`; test fix `c332a7c`): `src/api/avatar.rs` serves
  `GET /index.php/avatar/{user}/{size}` and legacy `/avatar/{user}/{size}`,
  public, PNG generated with the existing `image` crate (hashed palette
  color + 5×7 bitmap-font initials from the display name), size clamped
  16–1024, strong ETag + 304 + `Cache-Control: private, max-age=86400`,
  unknown user 404. Unit tests cover initials/color/glyph/PNG output;
  HTTP test covers public fetch, ETag, legacy shape, clamp and errors.
  Stage 2 (uploaded avatars) remains a separate future item.

### CS4. OCS "apps" surface — priority 3

> **Triage:** D29 (FEATURE_TRIAGE.md, added 2026-12-24) — builds on the
> done OCS envelope work (M4, D6). **Source:** NextcloudKit
> `NextcloudKit+Dashboard.swift` / `NextcloudKit+Search.swift`;
> `apps/dashboard` OCS controller. **Blocked by:** CS1 (search providers
> use its query engine); the unknown-app OCS 404 envelope is blocked by
> CS5.
Answer to "how can jcloud support this kind of API/interface": a
compile-time **apps registry** — small modules under a new
`src/api/apps/` (dashboard.rs, search_providers.rs), each registering its
endpoints through the existing `ocs_response` envelope helper in
`src/api/ocs.rs`. No plugin system, no dynamic loading: single binary,
same URL conventions as Nextcloud, so clients cannot tell the difference
until they probe for an app we deliberately don't ship.

- `GET /ocs/v2.php/apps/dashboard/api/v1/widgets` → 200 with empty data
  (`{}`). Protocol-valid, silent, and the dashboard tab simply shows no
  widgets — strictly better than the current 404 that the client logs as
  a failure. (Real widgets — recent files, storage — are a later option.)
- `GET /ocs/v2.php/search/providers` → one `files` provider entry
  (`{id, name, order}` per `NKSearchProvider`).
  `GET /ocs/v2.php/search/providers/files/search?term=&limit=&cursor=` →
  `NKSearchResult`-shaped entries built from the CS1 engine:
  `title` = file name, `subline` = path, `resourceUrl` = DAV href,
  `thumbnailUrl` = `/files/thumb?file=…` (thumbs exist for media),
  `icon`/`rounded` per entry kind, `attributes.fileId`/`attributes.path`.
  This makes iOS unified search work end to end.
- Unknown `/ocs/v2.php/apps/<app>/...` → a proper **OCS 404 envelope**
  (status failed/statuscode 404), not the files-tree fallback (see CS5).
- **DONE** (`782cce9`; test fix `3a0ea37`): `src/api/apps/` — dashboard
  `widgets`/`widget-items` answer protocol-valid empty data; unified
  search (`/ocs/v2.php/search/providers[/files/search]`) lists the
  `files` provider and returns `NKSearchResult`-shaped entries from the
  CS1 engine with `limit`/`cursor` pagination; unknown apps and
  providers answer the OCS 404 envelope. All controllers keep the
  `OCS-APIRequest` gate. `tests/webdav.rs` covers all four shapes.
  Real dashboard widgets remain a later option.

### CS5. Routing hygiene — quiet the 404 noise — priority 2 (cheap, do early)

> **Triage:** CLIENT_API_GAPS-only — a routing/defect fix, not a
> feature (decided 2026-12-24: no FEATURE_TRIAGE D item).
> **Blocked by:** —
Today `path_fallback` resolves *any* GET into the user's files tree, so
`ocs/...` and `index.php/...` URLs produce misleading
`tree="files"` dispatch lines and files-tree 404s (visible in the log:
`rel=ocs/v2.php/apps/dashboard/api/v1/widgets`,
`rel=index.php/avatar/jgtaylor/384`).

- In `path_fallback` (and before the files-tree resolution): paths under
  `ocs/`, `index.php/`, `apps/`, `core/` get a structured 404 — OCS
  envelope for `ocs/`, plain 404 otherwise — instead of files-tree
  resolution. Bare storage paths (KIO's `webdav://host/` mounts) keep
  current behavior.
- **DONE** (`1f4f80e`): `path_fallback` guards `ocs/` (OCS 404 envelope via
  `ocs_not_found_response`), `index.php/` / `apps/` / `core/` (plain 404)
  before files-tree resolution; KIO bare-path behavior unchanged
  (`tests/webdav.rs::path_fallback_api_prefixes_404_structured`).

### CS6. Docs + production re-verification — ongoing

> **Triage:** V5 (FEATURE_TRIAGE.md verification plan, added 2026-12-24).
> **Blocked by:** — (CS1–CS4 landed: `05cbd7f`, `028fdf2`, `2b9f9e5`,
> `782cce9`; what remains is the production deploy + the V5 on-device
> observation).
- Update `docs/reference/API_SPEC.md` **in the same commit** as each
  endpoint (repo rule), plus `TESTING_CHECKLISTS.md`; append work-log
  entries to `docs/history/PROJECT_STATUS.md`; refresh `STATUS.md` per
  the repo-docs-sync conventions (hash-cited claims).
- New verification item **V5** (open, gated on the production deploy +
  on-device observation — CS1–CS4 have landed): re-run
  the iOS client against production and confirm the avatar, search, and
  dashboard endpoints no longer 404 and the features work. Keep it open
  until the user confirms on device — the gate is the observation, not
  the deploy.

### CS7. `files_sharing` capabilities block — priority 1 (share sheet gate)

> **Triage:** no FEATURE_TRIAGE counterpart — client-driven gap found
> during the 2026-12-25 iOS parity pass. **Source:** NextcloudKit share
> sheet gates on `capabilities.files_sharing.api_enabled`.
> **Blocked by:** —.
- The iOS share sheet stays locked without a `files_sharing` block in the
  OCS capabilities payload (both XML and JSON shapes).
- **DONE** (`103b42f`, deployed as `0.1.0-9` 2026-12-25): the block is
  emitted in both payloads — `api_enabled: true` plus public-link config
  (password/expiry advertised as supported, `shareable` public links).
  Verified live in both formats against production.

### CS8. `directEditing` apps API — the iOS "Text" settings row — priority 2

> **Triage:** extends D29/CS4 (the OCS apps surface). **Source:**
> Nextcloud-iOS settings row probes
> `/ocs/v2.php/apps/files/api/v1/directEditing`. **Blocked by:** —.
- Without the endpoint the Text row 404s and the app falls back to a
  web-view editor; with it, the client offers the native editor picker.
- **DONE** (`103b42f`, deployed as `0.1.0-9` 2026-12-25):
  `src/api/apps/direct_editing.rs` — GET capabilities (editor `text`,
  creator `markdown`; mimetypes shared with the web UI via the new
  `TEXTUAL_MIMES` const), POST `open` (returns the `/files/edit?file=`
  editor URL for an existing path), POST `create` (idempotent
  empty-file creation + index). `path` is a query parameter, matching
  the real client's request shape. Verified live (capabilities, open,
  create idempotency).

### CS9. Public-link shares OCS API — the iOS share sheet backend — priority 1

> **Triage:** M8 (FEATURE_TRIAGE.md) covers the web-UI half (done
> `6b8b64c`); this item is the client-facing OCS API half. **Source:**
> NextcloudKit `NKShare`/share-sheet REST calls. **Blocked by:** —.
- The share sheet posts to `/ocs/v2.php/apps/files_sharing/api/v1/shares`
  and manages shares by **numeric id** (`PUT/DELETE /shares/{id}`); our
  `public_shares` rows were UUID-keyed and had no password/expiry write
  path from clients.
- **DONE** (`103b42f`, deployed as `0.1.0-9` 2026-12-25):
  `src/api/apps/sharing.rs` — GET/POST `/shares`, PUT/DELETE
  `/shares/{id}`, GET `/sharees`, over `public_shares`. Numeric ids via
  a new `seq` column (migration 0007: creation-order backfill + unique
  index). Form fields are the clients' camelCase (`shareType`,
  `shareWith`, `expireDate`) — the snake_case shape silently dropped
  `expireDate` in live testing. PUT with an empty `password`/`expireDate`
  removes that attribute (dynamic SET clause; `COALESCE(?, col)` cannot
  distinguish "clear" from "unchanged"). User/group shares answer a clear
  OCS error (server-side unsupported). The rsync share snapshot/restore
  cycle carries `seq` through index rebuilds (`restore_shares` had been
  re-inserting shares without it, wiping the migration backfill — found
  via a live NULL-seq share after the first 0.1.0-9 restart; fixed and
  verified by forcing `POST /admin/reindex`). Verified live end to end
  (create → password/expiry set → attribute removal → delete → 404 on
  re-delete; `/sharees`).

## 4. Explicit non-goals (for now)

Calendar/contacts DAV trees, the Photos app DAV tree
(`/remote.php/dav/photos/` — probed by newer iOS clients; jcloud-media
already classifies media, so a filtered media view is a plausible future
item, parked here), webhooks, E2EE, app store. Clients degrade on these
404s; the OCS-envelope 404 from CS4/CS5 is the compatibility baseline,
and implementing content is the enhancement.

## 5. Suggested execution order

1. **CS5** (hygiene, ~1 change) + **CS1** (search engine) — kills the
   recurring REPORT/SEARCH 404s, the main log noise.
2. **CS3** (avatars) — independent, cheap, immediately visible.
3. **CS4** (OCS apps: dashboard + search providers) — completes the iOS
   experience; depends on CS1's query engine.
4. **CS2** (favorites) — depends on CS1's REPORT parsing; the PROPFIND
   write path needs the client-source confirmation noted above.
5. **CS6** continuously; **V5** after deploy + user sign-off.