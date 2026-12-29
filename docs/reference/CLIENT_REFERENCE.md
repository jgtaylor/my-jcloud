# CLIENT_REFERENCE — Nextcloud client dogfood (iOS Photos/Media focus)

**Last verified:** 2026-12-27 @ `f6ad3ef` (batch-2 docs slice: C-8
`nc-token` indexed-file note in §10.1; batch-2 completion record).
Earlier: 2026-12-27 @ `00186be` (0.1.0-24 deployed + wire-verified:
status.php, PROPFIND 207×44 canonical `oc:id`, PUT/GET/DELETE round-trip;
plan pointers re-pointed to `history/plans/`). Earlier: 2026-12-27 @ `d4de5b0`
0.1.0-23; 2026-12-26 @ `a4db4ae` Round 5.)
**Status:** living investigation log + memory for client-compat work. This doc
is the working record of the 2026-12-26 dogfood session: what the clients did,
what the server answered, why the iOS Photos experience is wrong, and the fix
plan. Keep it updated as findings land (append, dated).

Companion docs: `API_SPEC.md` (protocol contract), `ARCHITECTURE.md`
(route/handler map), `planning/FEATURE_TRIAGE.md` (acceptance criteria, item
IDs), `planning/CLIENT_API_GAPS.md` (earlier iOS gap analysis).

---

## 1. Topology and identity

| Piece | Value |
| --- | --- |
| iOS client | Nextcloud-iOS **35.3.1** ("Nextcloud Matheria"), user `jgtaylor`, app-password Basic auth (29 chars) |
| Endpoint | `https://papertigerautomatons.ch` → Apache → **my-jcloud 0.1.0-12** on `cloud1.lan` (`localhost:8080`), DAV at `/remote.php/dav` |
| Desktop client | `nala.lan` mirrors `~/Nextcloud` ↔ `/files/jgtaylor` (WebDAV sync); rsync-over-SSH also available (port 2222) |
| Server data | `/var/lib/my-jcloud/users/jgtaylor/files` — Photos: **8,936 files / 110 GB** |
| Server DB | `/var/lib/my-jcloud/db/jcloud.db`, table `files_metadata(file_id, rel_path, mime_type, size_bytes, is_dir, mtime, updated_at)` |
| App-password credential | cloud1 `/tmp/jc_cred` (`user:password`, used with `curl -u "$(cat /tmp/jc_cred)"`) |

## 2. Evidence sources and time rules

- `~/Nextcloud/Client-log.txt` — iOS client log, 2026-12-26 **08:28:27–09:55:09 CET**
  (16,941 lines). Format: `2026-12-26 08:29:09 [DEBUG] Request started: SEARCH …`,
  then `Headers:` / `Body:` lines, then `Network response result: success (N bytes)`.
- `~/Nextcloud/server_log.txt` — cloud1 journal snapshot, Dec 26 **00:07–09:55 CET**.
  Format: `Dec 26 08:29:09 cloud1 my-jcloud[43017]: 2026-12-26T07:29:09Z INFO …`
  — **syslog timestamp = local (CET), embedded tracing timestamp = UTC**.
  Remote addr is always `192.168.1.2` (Apache in front).
- Matching rule: client log time (CET) ↔ server line = syslog time (CET) directly,
  or embedded UTC + 1 h.
- The client uploaded its own log mid-session: `PUT …/Client-log.txt → 201`
  at 08:55:31 CET, so the log covers the session it describes.

## 3. Reconstructed timeline (2026-12-26)

1. **(earlier)** Photo library imported via rsync; every `files_metadata.updated_at`
   stamped inside a **2026-12-25 16:22–18:31 UTC** window (inferred from the
   client's date-cursor boundaries — see §4).
2. **08:28:27–09:55:09 CET** — iOS session (details §4).
3. **09:39:00–01 CET** — `0.1.0-12` installed on cloud1, service restarted
   (pid 43017 → **52789**).
4. **09:57:22 CET** — `POST /admin/reindex` → **200 in 5.28 s** (admin UI,
   Firefox). This is `remove_metadata` + `sync_tree` (`src/web/admin.rs:425–445`):
   all **8,936** rows re-stamped `updated_at = 2026-12-26T08:57:18/19Z`
   (5,830 at `:18`, 3,106 at `:19`).
5. **~10:20 CET** — SEARCH replay from nala: byte-size identical to the client's
   09:50 responses (340,201 B), now emitting `getlastmodified = 26 Dec 2026 08:57:19 GMT`.

## 4. Client ↔ server correlation

Client request totals (Client-log.txt): **1,112 PROPFIND, 209 GET** (almost all
`/index.php/core/preview?fileId=N`), **9 SEARCH, 1 REPORT, 1 POST, 1 MKCOL**.
**1,438/1,439** network results successful.

Server totals (server_log.txt snapshot): 401×5,999 (scanner noise — §9),
207×2,802, 200×138, 307×43, 404×32, 302×31, 304×16, 204×1, 201×1.
Methods: GET 6,202 / PROPFIND 2,791 / POST 16 / SEARCH 12 / REPORT 1 / PUT 1 /
MKCOL 1 / DELETE 1. Only DAV error: the MKCOL below.

| Client-log.txt (CET) | Server (server_log/journal) | Outcome |
| --- | --- | --- |
| 08:29:09 SEARCH nresults=300, dates 0001→4001, `getcontenttype like image/%\|video/%` | 07:29:09Z `SEARCH … 207 284410` | 300 hits; every `getlastmodified` = **2026-12-25** stamp |
| 08:29:10 SEARCH, window `2026-12-25T16:22:47Z…18:31:40Z` | 07:29:10Z `207 165` | **0 hits** (empty envelope) |
| 08:29:12 / 08:29:13 / 08:29:37 / 08:29:39 — repeats of the two shapes | same pattern | alternating 284410 / 165 B |
| **08:29:52 `MKCOL /remote.php/dav/photos/jgtaylor/albums/Doggies/`** | 07:29:53Z `MKCOL … 404` | client's **only ERROR**: "The requested resource could not be found" |
| 08:55:31 `PUT Client-log.txt` | 07:55:31Z `PUT 201` | log upload OK |
| 09:50:25 SEARCH (300, all dates) | 08:50:25Z `207 340201` | 300 hits |
| 09:50:26 SEARCH, window Dec-25 | 08:50:26Z `207 156` | 0 hits |
| 09:50:30 SEARCH `lte=2026-12-25T16:22:47Z` | 08:50:30Z `207 340201` (300) and `566934` (500) | **all** files match (mtimes 1999–2024 < 2026) |
| 09:50:37 SEARCH `lte=2026-12-25T18:31:40Z` | 08:50:37Z `207 340201` | 300 hits |
| 209 preview GETs | 200s | OK |
| POST `push-notifications.nextcloud.com/devices` | (external, not our server) | the one failed request |

The client's paging algorithm (from the 09:50 sequence): fetch newest 300 →
query a narrow date window derived from values it saw → query "everything older
than the oldest value seen" (nresults grows 300→500). The Dec-25 boundaries in
its queries are the **previous** `updated_at` stamps it had seen — direct proof
the timeline values it acts on are index stamps, not photo dates.

Server-side parse evidence (journal, `search request parsed kind=… conditions=[…]`):
the client's queries parse correctly —
`conditions=[("like","getcontenttype","image/%"),("like","getcontenttype","video/%"),("lte","getlastmodified","4001-01-01T00:00:00Z"),("gte","getlastmodified","0001-01-01T00:01:01Z")]`.

## 5. What works (verified 2026-12-26)

- **MIME classification**: DB histogram for `Photos/%`: `image/jpeg` 7,684,
  `image/png` 1,072, `image/heic` 80, `video/mp4` 557, `video/quicktime` 8, …
- **SEARCH content-type filter** (client's `d:literal` shape) — conditions parsed
  and applied (`mime_prefixes` → `mime_type LIKE 'image/%'`, `reports.rs:416–423,122–126`).
- **SEARCH date bounds** filter on `COALESCE(NULLIF(mtime,0), updated_at)`
  (`reports.rs:144,153`) — window query → 0 hits, "older than" query → all,
  exactly as mtime semantics predict.
- **nresults / paging** (300/500 batches honored).
- **Live photos**: targeted search (`displayname like 6506.heic`) on
  `24-12-07 15-16-15 6506.heic` (file_id 209596) returns
  `<nc:metadata-files-live-photo>24-12-07 15-16-15 6506.mov</nc:metadata-files-live-photo>`.
  6 HEIC/MOV same-stem pairs exist. The property is absent from the default
  first-500 only because those results are 1999–2007 files with the *highest*
  file_ids (import order is not chronological).
- **Previews**: `nc:has-preview=1` on every result; the client's 209 preview GETs succeed.
- **Standard props** present on all 300 replayed results: `oc:id`, `oc:fileid`,
  `oc:permissions`, `d:getetag`, `d:getcontenttype`, `d:getcontentlength`,
  `oc:size`, `nc:upload_time` (= filesystem mtime epoch), `nc:has-preview`.
- **Desktop sync**: nala holds 8,933/8,936 files; delta = 3 server-only `jpg~`
  files (§6 RC-4).

## 6. Root causes

### RC-1 (primary — "client completely wrong on Photos"): three different "last modified" clocks — fixed, `3eb82f1`

The search handler emits and sorts on the **index stamp**, filters on the
**file mtime**, and the files tree reports the **filesystem mtime**:

| Surface | "last modified" value | Code |
| --- | --- | --- |
| SEARCH output `d:getlastmodified` | `files_metadata.updated_at` (index stamp) | `reports.rs:546` `http_date_from_stamp(&hit.updated_at)` |
| SEARCH `d:lte`/`d:gte` filter | `COALESCE(NULLIF(mtime,0), strftime('%s',updated_at))` | `reports.rs:144,153` |
| SEARCH `ORDER BY` | `updated_at DESC, file_id DESC` | `reports.rs:162` |
| Regular PROPFIND `d:getlastmodified` | filesystem mtime | `storage.rs:1068` `http_date(&meta)` |

Consequences for the iOS Photos app:

- Every photo's timeline date = the date of the last reindex, not the photo's
  date. Before 09:57 everything read "25 December 2026"; after the reindex
  everything reads "26 December 2026 08:57". The real photo dates (1999–2024,
  preserved on disk and in `mtime`) are invisible to the client.
- Date-cursor paging is self-defeating: the client computes "older than X"
  from the *emitted* values (all equal), but the filter runs on *mtime* (all
  smaller) → the same first page comes back forever; narrow day-windows return
  0 hits (empty 156/165-byte envelopes).
- Files view (PROPFIND) and Photos view (SEARCH) disagree with each other.

Evidence: DB rows for file_id 218156 (`1999-10-16 16-39-6.JPG`):
`mtime = 946392568` (2000-01-28, on-disk truth) vs `updated_at = 2026-12-26T08:57:19Z`;
replayed response shows `getlastmodified = Sat, 26 Dec 2026 08:57:19 GMT` and
`nc:upload_time = 946392568` for that file.

**Fixed — `3eb82f1`.** The schema already held both clocks (`mtime` = filesystem
date, `updated_at` = index-write stamp — migration 0006 documents exactly
this); the handler ignored its own contract. `render_multistatus` now emits
`d:getlastmodified` from the filesystem-mtime expression (the same
`COALESCE(NULLIF(mtime,0), updated_at)` the date bounds filter on) and orders
by it; `nc:upload_time` now carries `updated_at` (Nextcloud semantics:
server-side write time = "when it appeared here"). Regression test:
`search_getlastmodified_is_filesystem_mtime_not_index_time` (back-dated files
keep their dates; ordering follows mtime, not file_id/index order). Not yet
deployed to cloud1 — re-run the replay recipe (§8) after the next release.

### RC-2: any full reindex resets the whole Photos timeline

`POST /admin/reindex` (`src/web/admin.rs:425–445`) = `remove_metadata` +
`sync_tree` → every row's `updated_at = now()`. Observed 09:57:22 CET, 5.28 s,
8,936 rows re-stamped in two one-second batches. The rsync path
(`sync_tree`, `src/webdav/storage.rs:602`, called from `ssh_rsync`) does the
same. RC-1 is fixed (`3eb82f1`), so this no longer affects the timeline
(mtime is stable), but `updated_at` remains the fallback for `mtime = 0` rows.

### RC-3: photos DAV tree is a PROPFIND-only stub → album MKCOL 404

`photos_collection` (`src/webdav/handlers.rs` ~202–235) handles PROPFIND only;
`MKCOL /remote.php/dav/photos/jgtaylor/albums/Doggies/` falls through to the
`{tail:.*}` catch-all → `photos_not_found` → **404** — the client's only hard
ERROR ("The requested resource could not be found"). PROPFIND of the photos
root returns an empty collection → the Albums tab shows nothing. Verified by
direct replay: `PROPFIND /remote.php/dav/photos/jgtaylor` → empty multistatus.
(Parked feature-triage item; see `planning/FEATURE_TRIAGE.md`.)

**Resolution (2026-12-26, F-2):** fixed — `503e0a3` (RED test), `800a007`
(migration 0008), `f7343c7` (MKCOL/PROPFIND/DELETE handlers), `974cb24`
(trashbin cascade test), `adee3a5` (membership survival across re-index +
rename). MKCOL now returns 201; albums are DB-backed
(`photos_albums`/`photos_album_members`, see DATABASE_SCHEMA.md) and list
via PROPFIND with `nc:nbItems`. **Still open:** the member add/remove wire
format is unobserved — member ops answer 501 and journal the request
(`member_entry`); capture it from the iOS client log after the next deploy
(post-deploy checklist step 4, `history/plans/PHOTOS_ALBUMS_PLAN.md`).

**Round 2 addendum (2026-12-26, post-deploy dogfood of `0.1.0-14`):** with
F-2 deployed (migration 0008 applied on cloud1), the Albums tab still
rendered empty. Three server-side root causes, all fixed and pinned by the
red contract test `4fba99a`:

- **F-2a — malformed XML prolog.** `XML_PROLOG` (`src/webdav/albums.rs:18`)
  carried a `\\\` line-continuation typo, so every album 207 body began
  `…?>\<d:multistatus …>` — a literal backslash between the prolog and the
  root element (live prod proof in the journal). Strict XML parsers reject
  the body → the client's album list renders empty. Fixed — `697f64d`
  (single-line constant; regression guard found no other occurrence).
- **F-2b — incomplete property set.** The client's album PROPFIND requests
  exactly five properties (`nc:last-photo`, `nc:nbItems`, `nc:location`,
  `nc:dateRange`, `nc:collaborators`); the server answered only
  `d:displayname`, `d:resourcetype`, `nc:nbItems`. Fixed — `f87066d`: one
  DRY propstat builder in `albums.rs` serves both the collection and the
  album entry; `nc:last-photo` = newest member's FILE_ID (max by
  `(mtime, file_id)` — a file-id string, not a date; the client resolves
  it through its file-id metadata cache); `nc:dateRange` =
  `{"start":<epoch>,"end":<epoch>}` JSON over member mtimes, matching real
  Nextcloud (`photos/lib/Sabre/PropFindPlugin.php` json_encodes
  `AlbumRootBase::getDateRange()`; the plan's open question was resolved
  there — `7e863c2`); value-less properties (`nc:location`,
  `nc:collaborators`, plus last-photo/dateRange on empty albums) go in a
  grouped 404 propstat, which clients parse as null.
- **F-2c — double-encoded album names.** MKCOL stored the percent-encoded
  name raw (prod row `Test%204ish`), so hrefs double-encoded to
  `Test%25204ish`. Fixed — `efb45a0`: `album_name_from_path`
  percent-decodes before storage/validation; `percent_encode_segment`
  then encodes exactly once.

Verified: webdav suite 42/42, `cargo test --workspace` 145/145, clippy 0
warnings, `cargo fmt --check` clean at `b2e09c2`. **Still open:** member
add/remove wire format (501 + journal, unchanged) and on-device
confirmation of album rendering — rides the next dogfood session / V5 gate.

**Round 3 addendum (2026-12-26, dogfood of `0.1.0-16` / `154c60d`, client
log 22:13–22:15 CET):** the album pipeline is now verified end-to-end
against production — the server side is proven correct; only on-device
confirmation remains.

- User-created albums from the album tab work: `MKCOL
  …/albums/Fake%20dates/` and `…/I%20did%20open%20yhe%20album%20thing/` →
  **201** (~16 ms each); rows land in `photos_albums` (ids 7, 8).
  `photos_album_members` still empty — member add/remove remains 501/unobserved.
- The album PROPFIND listing grows with each creation: 2511 B (5 albums) →
  2948 B (6) → 3425 B (7). Both new albums list with correct hrefs
  (`Fake%20dates/`, `I%20did%20open%20yhe%20album%20thing/`) and 200
  propstats (`d:displayname`, `d:resourcetype`, `nc:nbItems`); the grouped
  404 propstat covers `nc:last-photo`/`location`/`dateRange`/`collaborators`.
- Wire-shape proof: the server serves a **fixed propstat set** regardless of
  the request (a `nc:nbItems`-only PROPFIND returns a byte-identical body);
  the bundled 35.3.1 client requests 5 `nc:` properties, current NextcloudKit
  main requests 6 (+`nc:original-name`) — both are satisfied.
- Client source audit (NextcloudKit `NextcloudKit+Albums.swift`
  `parseAlbumsXML`; iOS client `AlbumsManager.refreshAlbums`,
  `NCManageDatabase+Albums.replaceAlbums/getAlbums`): no capability gate —
  the Album tab is unconditional in `Main.storyboard`; no filtering —
  `parseAlbumsXML` skips only the collection itself (pathComponents
  equality) and reads the first 200 propstat, ignoring 404s; album id is
  derived from account+href, so `oc:id` is not required. **[Round 4
  correction: this audit ran against client *main*; the shipping 35.3.1
  bundles NextcloudKit **7.8.2**, whose parser lacks the "first 200
  propstat" logic — see the Round 4 addendum.]**
- `sharedalbums/` and `places/` collections answer 207 with an empty
  collection — graceful; the client keeps its cached shared list on failure.

**Still open (supersedes the Round 2 note):** on-device confirmation that
the album grid renders — every server-observable link of the chain is now
proven; and the member add/remove wire format (501 + journal, unchanged).

**Round 4 addendum (2026-12-26, `e3c65ec`): album root cause FOUND — the
shipped parser cannot read multi-propstat responses.** The screenshot of the
empty Albums tab (22:25 CET, ~10 min after the two MKCOLs) plus a version
audit of what 35.3.1 *actually ships* (not client main — the Round 3 audit
error) closes the case:

- 35.3.1's `Package.resolved` pins **NextcloudKit 7.8.2** (not main) and
  SwiftyXMLParser 5.6.0. NK 7.8.2 `parseAlbumsXML` reads
  `element["d:propstat"]["d:prop"]` and `element["d:propstat"]["d:status"]`
  **once, unconditionally** — no "first 200 propstat" loop (that fix exists
  only on NK main).
- SwiftyXMLParser 5.6.0 (verified at the pinned revision `d7a1d23`): a
  subscript matching ≥2 same-name children yields an `.sequence` accessor;
  any further subscript on a sequence hits the `default` branch →
  `accessError("cannot access …, because of multiple elements")` →
  `.element` is **nil** → `status` becomes `""` → `"".contains("200")` is
  false → **the response is silently skipped**.
- Our F-2b wire shape emitted TWO propstats per album (200 group + grouped
  404 group) — so every album response was parse-poison: 7 albums in the
  DB, 7 in the 207 body, **0 parsed**, `AlbumsListViewModel` gets an empty
  array, `NoAlbumsEmptyView` renders. Exactly the screenshot.
- Corroboration: real Nextcloud must answer these PROPFINDs with a SINGLE
  200 propstat (otherwise the shipped client would show no albums against
  real NC either); NK main's later `first(where: 200)` fix is the same bug
  class.
- **Fix (F-2c, `e3c65ec`):** `album_propstat` (`src/webdav/albums.rs`) now
  emits exactly ONE 200 propstat per response; value-less properties
  (`nc:location`, `nc:collaborators`, and `nc:last-photo`/`nc:dateRange` on
  empty albums) go in as EMPTY elements inside it. TDD: the F-2b test
  assertions were flipped RED first (no 404 propstat; exactly one
  `<d:propstat>` per response), then GREEN. Gate 162/162, clippy 0, fmt
  clean.
- Also settled this round: 35.3.1's `AlbumsManager` never fetches
  `sharedalbums` (that fetch is main-only) — consistent with the journal
  showing zero `sharedalbums` traffic; our empty-collection 207 for
  `sharedalbums/`/`places/` is harmless either way.

**Round 5 addendum (2026-12-26, dogfood of `0.1.0-17` / `d71d7cf`, client
log 22:40–22:44 CET): album WRITE operations + video previews + direct
download fixed — `cb9aca4`, `4c43e67`, `a4db4ae`.**

The 22:44 log confirms the Round 4 fix on the wire: the client's
top-level album PROPFIND now answers 207 with the full 2830 B body —
the single-propstat shape is accepted by the shipped NK 7.8.2 parser.
The same log exposed four remaining failure classes, all fixed this
round (TDD; gate 165→167, clippy clean, fmt clean):

- **COPY add-to-album answered 404 (13 requests).** The client adds a
  photo with `COPY /remote.php/dav/files/{user}/…` +
  `Destination: …/dav/photos/{user}/albums/{album}/{file}`; the
  destination resolved against the files root, whose `photos/…` parent
  does not exist. `parse_destination` now strips the photos prefix and
  the album branch inserts the membership row (FK cascade keeps the
  bytes single-sourced in the files tree). New member → **201**;
  already a member → **204** (idempotent).
- **Album rename answered 405.** `MOVE` on the album collection is the
  client's rename wire format; `album_entry` now handles it:
  URL-decoded names, `Overwrite: F` collision → **412**, overwrite →
  membership merge + **204**, clean rename → **201**. Memberships key
  on `album_id`, so they survive a rename untouched.
- **Member removal is DELETE on the member URL**
  (`…/albums/{album}/{file}`): the membership row goes, the file stays
  in the files tree (albums are views), **204**; a second DELETE is
  **404**. Album-level DELETE already answered 204 with FK cascades.
- **Video previews answered 404 (`no video frame extracted`).** The
  frame-seek (10% of duration, clamped ≥0.5 s) overshoots clips shorter
  than the seek point — a 0.3 s .mov and a 1 s .MPG in the user's
  library. The preview now retries once from frame 0 before giving up
  (`cb9aca4`).
- **`POST /ocs/v2.php/apps/dav/api/v1/direct` answered 404.** NK 7.8.2
  `getDirectDownload` probes this endpoint (form-encoded `fileId`,
  `Accept: application/json`) before every media download; the
  unknown-app catch-all ate it. New OCS v2 handler answers with
  `data.url` = the user's WebDAV files URL built from
  `server.external_url`; the client re-authenticates with the same
  Basic credentials on the follow-up GET (`a4db4ae`).

All five behaviours were cross-checked against the
`nextcloud-ios-albums` skill (201/204 re-COPY, 412/merge rename, 405
MKCOL-existing, 204 member/album DELETE, direct endpoint) — every
delta in it is now implemented. The album wire formats remain
client-log-derived (the dogfood log shows no member DELETEs yet);
on-device confirmation rides the next session.

**Still open:** on-device confirmation of album add/remove/rename and
video playback (0.1.0-18 deployed + live-verified 2026-12-26);
date-jump UX re-check. **Closed since:** `/admin/reindex` membership
snapshot/restore shipped (`adee3a5`); F-4 `jpg~` leftovers deleted
(2026-12-27, RC-4); the WebDAV MOVE membership gap found during that
audit fixed in `f7a1e69`.

### RC-4 (data hygiene): 3 `jpg~` conflict leftovers — resolved 2026-12-27

`Photos/2023/23-08-08 23-34-39 3890.jpg~`,
`Photos/2023/23-08-11 17-24-28 3908.jpg~`,
`Photos/2023/23-08-11 17-25-30 3912.jpg~` existed on cloud1 but were never
synced to nala — the entire 8,936-vs-8,933 delta (verified by normalized
path diff; client-only set is empty). All three deleted via WebDAV DELETE
on 2026-12-27 (204 ×3, follow-up GET 404 ×3, `files_metadata` rows gone);
the count delta is closed. No sync-side `~` handling needed.

### RC-5: SEARCH page size truncated to `X-NC-Paginate-Count` — fixed, `e091d6f`

Every iOS SEARCH carries `X-NC-Paginate: true` + `X-NC-Paginate-Count: 200`
with body `d:nresults` 1000 (24×) or 300; the server truncated each page to
the header count (200 rows), so the 9,318-file library needed ~47 round trips
before the timeline/index finished — the date-jump feature was unusable until
the user scrolled to the bottom. The client never sends
`X-NC-Paginate-Token` back (offset always 0; it advances via the body date
cursor), so larger pages are strictly fewer round trips. Fixed — `b4baa8d`
(red tests: page-size override rows + RC-1 date-cursor assertion, new
`tests/media_backfill.rs`), `e091d6f` (effective page =
`max(paginate_count, d:nresults)` at both coupled truncation/token sites;
`MAX_LIMIT` 500 → 2000 so the client's nresults=1000 is not silently
re-clamped — this also lifts the cap for non-paginate nresults>500 requests).
~47 → ~10 round trips.

### RC-6: HEIC previews answer 400 — fixed, `e18164b`

183 preview requests in the session 400'd — all HEIC: the `image` crate
cannot decode HEIF/HEVC (`The image format could not be determined`), and the
handler answered 400, which the client treats as a failed request (no tile).
Fixed — `e18164b`: `crates/jcloud-media` gains `decode_image` (image crate
first, `heic-rs` 0.1.5 second; pure Rust — single-binary rule holds, no
libheif); undecodable bytes now answer **404** so the client renders a
placeholder tile. Oversized HEIC (>400 Mpx) also 404s (was a would-be 400) —
noted behaviour change for the 0.1.0-15 changelog. Fixture
`tests/fixtures/heic_sample.heic` (copied from cloud1) pinned with the tests;
garbage bytes → 404.

### RC-7: video previews OOM-kill the server on multi-GB `.mov` — fixed, `8a84f7c`

2026-12-26 21:18 CET: cloud1's my-jcloud was OOM-killed (`global_oom`,
anon-rss 14.9 GB, pid 94032; systemd auto-restarted 6 s later,
`NRestarts=1`). Immediately preceding: a burst of
`GET /index.php/core/preview?fileId=…&mode=cover` on multi-GB
`Photos/…/*.mov` (largest 11.9 GB; see `~/tmp/jcloud-0.1.0-15.log` L2458).

Root cause: the video-preview path (`src/web/files/thumbs.rs`) called
`jcloud_media::gather()`, which `std::fs::read`'d the **whole file** just
to extract the `Duration` string. The iOS grid requests previews for every
visible video in parallel → N × file-size allocations. The same unbounded
read existed in the browser viewer's metadata panel
(`src/web/files/media.rs`). The 0-byte `.mov` 404 (`fileId=208966`) is
correct behaviour (no frames → no thumbnail), not a bug.

Fix — `8a84f7c`: `jcloud_media::duration_secs(path)` — bounded
head/tail-window lookup (1 MiB head for fast-start `moov`; 32 MiB
backwards tail scan for camera-recorded `moov`-at-end — iPhone writes
`mdat` first, `moov` last; EBML head scan for Matroska/WebM). Never slurps
the whole file. Both call sites migrated: `video_frame_jpeg` seeks to
`duration_secs × 0.1` (clamp 0.5–30 s, fallback 1 s), and `gather()`
answers duration-only entries for files > 64 MiB (same crash class in the
viewer). Regression tests pin both container layouts
(`tests/fixtures/video_faststart.mov`, `video_moov_end.mov`) + a synthetic
tail-scan file; 11 new tests, gate 162/162.

Limitations (documented): a `moov` larger than the 32 MiB tail window
(very long high-bitrate recordings) falls back to a 1 s seek; audio/images
> 64 MiB yield no metadata entries (the bounded path covers video
containers only).

### Parser note (not client-facing)

The SEARCH parser (`reports.rs:270–400`) accepts comparison values only in
`<d:literal>`; a `<d:pattern>` inside `d:like` falls through to the
request-level filename `pattern` (last one wins) and the condition is dropped.
The iOS client uses `d:literal` everywhere → unaffected. **Hand-written probe
XML must use `d:literal`** (a `d:pattern`-style probe silently returns
unfiltered results — this nearly misdiagnosed the filter as broken). The
parser also copes with NextcloudKit's unclosed
`<d:prop><d:getlastmodified></d:prop>` template quirk.

## 7. Fix plan (priority order)

1. **F-1 — align SEARCH timestamps with PROPFIND (the primary fix) — done,
   `3eb82f1`.** `d:getlastmodified` and `ORDER BY` now use the filesystem-mtime
   expression (`COALESCE(NULLIF(mtime,0), strftime('%s',updated_at))`);
   `nc:upload_time` carries `updated_at` (server write time). Regression test
   in `tests/webdav.rs`. Remaining: build/deploy to cloud1 and re-run the
   replay recipe (§8) — after deploy `getlastmodified` must equal the file's
   on-disk mtime, and a same-day window query must return that day's files.
2. **F-2 — albums on the photos tree — done, `f7343c7` (+ `adee3a5`):**
   MKCOL/PROPFIND/DELETE on `/remote.php/dav/photos/<user>/albums/` backed
   by SQLite (migration `0008`, `800a007`); membership survives re-index and
   rename (`adee3a5`). Album creation no longer errors (201, was 404).
   Round 2 rendering fixes (prolog `697f64d`, percent-decoded names
   `efb45a0`, client property set `f87066d`) — see §6 RC-3 addendum.
   Round 5 (2026-12-26) implemented the member wire format — album-tree
   COPY/MOVE/DELETE-member, short-clip video preview, the NK `direct`
   endpoint (`4c43e67`, `cb9aca4`, `a4db4ae`), packaged 0.1.0-18
   (`66866f4`), deployed + live-verified on cloud1. Remaining: on-device
   confirmation (checklist step 4, `history/plans/PHOTOS_ALBUMS_PLAN.md`).
3. **F-3 — reindex semantics — done, `adee3a5` (+ `f7a1e69`).**
   `/admin/reindex`, rsync re-index, and the web-UI rename now snapshot
   and restore album memberships by rel_path (RC-2 cascade caveat);
   the post-reindex `updated_at` reset is documented-harmless since F-1
   decoupled the timeline from it. The remaining gap found 2026-12-27 —
   the WebDAV MOVE path (mirall renames) dropped memberships through the
   migration-0008 FK cascade — fixed in `f7a1e69` (red test
   `photos_album_member_survives_webdav_move`).
4. **F-4 — the 3 `jpg~` files — done 2026-12-27** (deleted via WebDAV
   DELETE; see RC-4). No `~`-suffix sync handling needed.
5. **F-5 (follow-up, optional) — EXIF-accurate dates.** Imported-library mtimes
   are copy dates, not capture dates (the 1999 file's mtime is 2000-01-28).
   `crates/jcloud-media` already parses EXIF; a capture-time source would make
   the timeline truly accurate. Real Nextcloud also uses file mtime for the
   Photos timeline, so F-1 alone reaches Nextcloud parity.
6. **Round 2b (2026-12-26) — SEARCH page-size override + HEIC previews —
   done, `e091d6f` + `e18164b`** (RC-5/RC-6 above; plan Round 2 section).
   Remaining: build/deploy `0.1.0-15` and confirm on device — date-jump must
   no longer need a full scroll, and HEIC tiles must render instead of
   failing.
7. **F-6 — video-preview OOM (RC-7) — fixed, `8a84f7c`.** Bounded
   `duration_secs` lookup replaces the whole-file `gather` slurp on the
   preview path; `gather()` itself is bounded above 64 MiB. Remaining:
   deploy `0.1.0-16` to cloud1 and re-run the Photos grid until the OOM
   would have reproduced — RSS must stay flat and video tiles must render
   (seeked past the fade-in, not the first frame).

## 8. Verification playbook (reusable)

```bash
# Replay the client's exact first SEARCH (files on cloud1; cred in /tmp/jc_cred):
curl -s -o /tmp/resp.xml -w '%{http_code} %{size_download}\n' \
  -X SEARCH 'http://localhost:8080/remote.php/dav' \
  -H 'Content-Type: application/xml; charset=utf-8' \
  -u "$(cat /tmp/jc_cred)" --data-binary @/tmp/search1.xml

# What the server parsed out of a request (conditions, hits, timing):
sudo journalctl -u my-jcloud | grep -E 'search request parsed|search query complete'

# Timeline check (read-only): every Photos row sharing one updated_at = reindex date
sudo python3 -c "import sqlite3; db=sqlite3.connect('file:/var/lib/my-jcloud/db/jcloud.db?mode=ro',uri=True); \
print(db.execute(\"SELECT updated_at, count(*) FROM files_metadata WHERE rel_path LIKE 'Photos/%' GROUP BY updated_at\").fetchall())"

# Live-photo sidecar check (use d:literal, NOT d:pattern — see §6 parser note):
# search scope /files/jgtaylor/Photos, where d:like displayname '<stem>.heic',
# select nc:metadata-files-live-photo — expect the same-stem .mov back.
```

Reference artefacts on cloud1: `/tmp/search1.xml` (client's first SEARCH body),
`/tmp/jc_cred`, `/tmp/search1_resp.xml` (300-result replay).

## 9. Notes and non-issues

- **5,999×401** are internet scanners hitting the Apache front; **zero** 401/403
  on `/remote.php/dav`. Not client-caused. (Hardening options in
  `history/plans/SECURITY_TRIAGE.md`.)
- **push-notifications.nextcloud.com** failure = external service unreachable;
  no push proxy configured. Not our server.
- **307/302** = proxy redirects; the Linux desktop client's 404s on
  `/index.php/204`, `terms_of_service`, `navigation/apps` are unimplemented
  Nextcloud-isms — harmless.
- `Client-log.txt` / `server_log.txt` sync themselves fine (PUT 201) — the
  dogfood loop works end to end.
- **The "5.6 MB log upload" mystery — closed 2026-12-27:** the iOS app
  rotates its log at midnight device-local — `log-YYYY-MM-DD.txt` holds
  yesterday's entries, `log.txt` today's. The "truncated" 470,939 B
  `Client-log.txt` was a stale 173-second snapshot; the real push landed
  `log-2026-12-26.txt` at its full 5,594,703 B (PUT 201, 0.96 s). Server
  and proxy exonerated: `put()` streams uncapped and three 6 MiB replay
  PUTs (direct, via Apache, chunked) all arrived complete. `"log (1).txt"`
  is a collision-rename artefact. When verifying log sync, watch
  `log*.txt`, not `Client-log.txt`.
- Repeated per-file PROPFINDs (329 distinct files, 185 of them ≥4×) were
  observed in the earlier analysis; with RC-1 fixed, re-check whether they
  persist before treating them as a separate defect.
- **Stray `PROPFIND …/albums/Doggies/ → 404` — closed benign (2026-12-27,
  tree `d4de5b0`).** One-shot client/server race at album-delete time:
  `deleteAlbum` (DELETE → 204, 01:03:08.572) and an already-queued
  `fetchAlbumPhotos(for: "Doggies")` (NCK `NextcloudKit+Albums.swift:195`)
  fire in the same burst — nothing cancels in-flight fetches — and the
  server correctly 404s, because `album_entry` resolves the name through a
  live `find_album` against `photos_albums` with no fallback
  (`albums.rs:571-573`). Zero further Doggies requests after 01:03:09;
  production DB then showed only the Kitties row (22 members, no orphaned
  memberships, no Doggies remnants). **Albums are resolved purely by live
  DB lookup — there is no server-side album cache** — so future "stale
  404" reports can close immediately. No server cleanup was needed.

## 10. V5 on-device checklist (added 2026-12-27, target: 0.1.0-19)

The V5 gate (`planning/FEATURE_TRIAGE.md` item 5) is the on-device
observation, not the deploy — deploy is done. Run Parts A and B, then
tell me what broke; I verify server-side from the journal and the
uploaded log (remember: watch `log*.txt`, not `Client-log.txt` —
midnight rotation, §9).

**Part A — iOS app (Nextcloud Matheria 35.3.1), ~5 minutes:**

1. Open the app with the existing session. Avatar/identity must load
   (CS1 — was 404). If logged out, log in via Login Flow v2.
2. Use search for a known photo/file name: results must come back
   (CS2 — was 404). Also check the web UI dashboard at
   `https://papertigerautomatons.ch` loads (CS3).
3. Photos timeline: renders; HEIC photos show real thumbnails, no gray
   tiles (RC-6/`e18164b`).
4. Date jump: scroll to the bottom once, then jump — must work after a
   short scroll (~10 page loads, not ~47; RC-5/`e091d6f`).
5. Play a video (any .mp4/.mov in the library): it must start playing —
   short clips exercise the frame-0 preview retry (`cb9aca4`) and the
   `direct` endpoint (`a4db4ae`).
6. Albums:
   - create a new album (e.g. "V5 Test") → appears as a tile, no error;
   - add 2–3 photos → they appear inside the album;
   - rename the album → renames cleanly (no 405/412);
   - remove one photo from the album → gone from the album, still in
     Photos (membership row only — bytes stay in the files tree);
   - album cover/tile thumbnail renders, including when the newest
     member is HEIC (preview path fixed in `e18164b`).
7. Settings → Advanced → Logs → Share → Nextcloud, so the session's
   wire trace reaches us for capture (member wire-format confirmation,
   plan checklist step 4).

**Part B — desktop client rename (the `f7a1e69` MOVE fix), ~2 minutes:**

1. On nala, wait for the Part A album/photos to sync into
   `~/Nextcloud` (30 s ETag poll).
2. Pick one photo that is a member of the "V5 Test" album and rename it
   (rename the file in `~/Nextcloud` directly, or via the client UI —
   either way mirall issues a WebDAV MOVE).
3. Report the old and new names. Server-side check (mine): the renamed
   file must still be listed in the album — PROPFIND the album and join
   `photos_album_members` → `files_metadata`; pre-`f7a1e69` the
   membership was cascade-dropped by the MOVE.

**Pass criteria:** every step above behaves as stated; then record user
sign-off in STATUS.md and close V5. Any deviation: note the step, the
expected vs observed behaviour, and the approximate time — the journal
grep + uploaded log pin it down.
### 10.1 V5 round 2 — on-device defects found 2026-12-27, fixed in 0.1.0-20/21

User report: videos do not play; album shows no cover; "inside the
album, I couldn't view the photo"; removing a photo appears to work but
the photo comes back. Journal + DB triage pinned three root causes,
all RED-tested then fixed:

1. **Video 401s (7828921).** VLC fetches the `direct` endpoint's URL
   with no `Authorization` header — five 401s per clip on
   `DSCN0744.MOV` (fileId 217104). The endpoint now appends a
   stateless HMAC-SHA256 `nc-token` bound to one (user, file), 2 h TTL,
   keyed on `auth.session_secret` (`src/auth/direct_token.rs`); the DAV
   files-tree handler accepts it when no header auth is present and
   403s a token replayed on a different path. The token verifies against
   the `files_metadata` index, so a tokenized direct URL requires the
   file to be indexed — an existing-but-unindexed file answers 403
   (C-8; normal flows always index before issuing a token).
2. **DNG previews 404 (5f3a383 + 5c1eecb).** The album's two
   `IMG_568x.DNG` members answered `core/preview … mode=cover` 404
   ~20× each — `decode_image()` had no RAW path, which blanked both
   the album tile and the in-album view (the user's "couldn't view the
   photo"). 0.1.0-20 added an IFD1 embedded-JPEG fallback; production
   check then showed the real shape: **phone DNGs carry no IFD1 at
   all** — the whole image is a baseline JPEG in the IFD0 strip
   (Compression 0x0103 = 7, strip magic `ffd8ffe0`, verified on
   IMG_5686/5687.DNG). `tiff_embedded_jpeg` now serves that strip too.
3. **Member removal 404 (7cfdc05).** The client removes members via
   the flat album view, so it DELETEs the member's *file name*
   (`DELETE …/albums/V5%20Test%20Rename/IMG_5686.DNG`) while the
   indexed `rel_path` carries directories — 404, the membership row
   survived, and the photo reappeared on the next album sync.
   `member_entry` now resolves through `photos_album_members`: exact
   `rel_path` wins, otherwise basename match.

**Deployment (cloud1, 2026-12-27):** 0.1.0-20 (`bca404a`) then
0.1.0-21 (`82e9cb7`, `5c1eecb` DNG strip fallback), both installed and
active. Production verification after 0.1.0-21: DNG previews
fileId 234663/234665 → 200 `image/jpeg` (125,367 B / 102,581 B, was
404 65 B); JPG members 200; `direct` URL fetched with no auth header →
200 (was 401 ×5); tampered token → 401; journal clean. Gate:
177/177 tests, clippy and fmt clean.

**Still open on-device:** user re-run of the V5 checklist against
0.1.0-21 — video playback in the client, album cover + in-album
photo view for the DNG members, and a member removal that stays
removed (the basename fix has no production wire replay yet; it is
covered by `photos_album_member_delete_by_basename_nested`).

### 10.2 V5 round 3 — in-album photo tap: canonical `<oc:id>` (2026-12-27, 0.1.0-22)

User report against 0.1.0-21: everything plays back and displays; the
album MOVE works; the only remaining failure is opening a photo
*inside* an album — a large "try again later" banner
(`_albums_photos_error_msg_`). Client log window 02:11:49→02:12:30:
181 lines, zero errors, **no request at all** for the tapped photo.

**Root cause (from the real 35.3.1 sources, not guessed).** The iOS
client stores each entry's `<oc:id>` and recovers the file id with
`NCUtility.splitOcId` (`iOSClient/Utility/NCUtility.swift:26`): it
splits the stored string on `"oc"` and requires **exactly two parts**,
returning `(nil, nil)` otherwise. The album photo tap guard
(`Albums/Presentation/Details/PhotosGridView.swift:168`) fails
*silently* when that guard returns nil — no request, no log line,
just the banner. my-jcloud emitted three mutually inconsistent shapes
and never emitted the property at all for album members:

| surface | emitted `<oc:id>` | iOS outcome |
|---|---|---|
| tree PROPFIND (`handlers.rs`) | `{file_id:08}` bare | 0 "oc" parts → nil |
| SEARCH (`reports.rs`) | `files/{owner}/{rel_path}` | >2 "oc" parts (e.g. "jgtaylor" has none, but paths with "oc" break; "0" parts here) → nil |
| album-member PROPFIND (`albums.rs`) | **absent** | `NKPhotoAlbum.id = ""` → nil |

The captured album PROPFIND (`scratch/album_propfind.xml`, replayed
from the client's own wire shape) confirmed members carry `oc:fileid`
but no `oc:id`.

**Fix — `c813dac` (0.1.0-22).** One canonical emitter,
`webdav::dav_oc_id(file_id, instance_id)` = `{file_id:08}{instance_id}`
(Nextcloud's own shape: `SyncJournalDb::formatDavFileIdPrefix`,
`minimumDavFileIdWidth = 8`; example `00234663oc9l3j5ur4db`). All
three emitters plus the MOVE `OC-FileID` header route through it. The
instance id is a persisted random `oc` + 10 lowercase alphanumerics at
`<data_dir>/db/instance_id` (mirrors the `session_secret` pattern,
overridable via `[server] instance_id`); the tail deliberately
excludes `"oc"` so `splitOcId` always sees exactly two parts, and the
prefix is pure digits so it parses back as the file id.

**Churn note:** the re-key changes every `<oc:id>` the clients have
stored. iOS `updateMetadatasFilesAsync` deletes and re-inserts by
`ocId`, and `TableAlbum.photos` is keyed by `ocId` — expect one
re-sync after deploy (possibly a full re-download of photos); album
membership itself is `file_id`-keyed server-side and unaffected.
Desktop compares `_fileId` for equality only in the propagation
path, and the MOVE `OC-FileID` header now matches `<oc:id>`, so
journal identity stays aligned.

**Gate:** 179/179 tests (2 new: instance-id generate/persist/
idempotence; canonical `<oc:id>` across album/tree/SEARCH + the
`splitOcId` two-part contract), clippy and fmt clean. On-device
re-test of the in-album tap is the remaining verification step.
