# Nextcloud Client API Architecture — tight outline

Status: RESEARCH reference — generalized (no project-specific parts), record-only
Date: 2026-12-29
Sources: Nextcloud 36 Developer Manual (docs.nextcloud.com/server/latest/developer_manual — every link verified live 2026-12-29, §Links); `nextcloud/android` 35.1.1 + `nextcloud/android-library` 2.27.1 sources; notifications-app `docs/push-v3.md`.
Companions: `ANDROID_CLIENT_API_RESEARCH.md` (IRL evidence + project gap analysis), `docs/reviews/NC-RESEARCH-2026-12-24-core-architecture.md` (server internals), `docs/reviews/NC-RESEARCH-2026-12-24-caldav-carddav.md` (source-verified DAV app topology — cited in CS-08).

## 0. Big picture

- Nextcloud exposes a handful of front controllers; everything a client needs is behind one of them:
  - `index.php` — web UI plus app routes under `/index.php/...` (login flows, previews, wipe, avatar).
  - `remote.php` — WebDAV (files, uploads staging, trashbin, versions, comments, CalDAV, CardDAV, app DAV trees).
  - `public.php` — public-link DAV (`/public.php/dav/files/{shareToken}`, since NC 29; no auth except share password).
  - `ocs/v1.php` / `ocs/v2.php` — the OCS REST API (enveloped JSON/XML), per-app under `/ocs/v2.php/apps/<app>/api/v1/...`.
  - `status.php` — install/version probe.
- Auth: Basic (user password or **app password**), session cookies, or Bearer (OIDC). Every OCS call needs `OCS-APIRequest: true`.
- Feature detection is **capability-driven**: clients read `GET /ocs/v2.php/cloud/capabilities` and branch on capability nodes, not on the server version string.
- Two API styles coexist: OCS (structured REST) for account/sharing/notifications/etc., WebDAV (XML PROPFIND) for data planes (files, calendars, address books).

## CS-01 Identity & versions

- Official clients: `nextcloud/android` (35.1.1 at research time) built on `nextcloud/android-library` (2.27.1); desktop client separate. The Android library is the reference implementation of the client API surface — its per-operation route constants are the authoritative endpoint list.
- User-agent pattern: `Mozilla/5.0 (Android) Nextcloud-android/<version>`.
- Clients authenticate with per-device **app passwords** (never the user password) after a login flow.

## CS-02 URL map (base = scheme://host)

- Entry probes / flows:
  - `/status.php` — `{installed, version, extendedSupport}`.
  - `/index.php/204` — connectivity/walled-garden check; healthy server answers **204 + empty body**.
  - `/index.php/login/flow` (v1 webview), `POST /index.php/login/v2` + `POST /login/v2/poll` (v2) — see CS-06.
  - `/index.php/core/preview?fileId=&x=&y=&a=1&mode=cover&forceIcon=0` — file thumbnails; `/index.php/apps/files_trashbin/preview` — trash previews; `/index.php/avatar/{user}` — avatars.
  - `/index.php/core/wipe/{check,success}` — remote wipe (CS-13).
- WebDAV (`/remote.php/dav`, authenticated):
  - `files/{user}/{path}` — the file tree.
  - `uploads/{user}/{md5}` — chunked-upload staging area.
  - `trashbin/{user}/trash`, `versions/{user}/versions/{fileId}`, `comments/files/{fileId}[/{commentId}]`.
  - `calendars/{user}[/{calendar}]` — CalDAV; `addressbooks/{user}[/{addressbook}]` — CardDAV (CS-08).
  - `photos/{user}[/albums[/{name}]]` — Photos-app DAV tree (albums are DAV collections with `nc:` properties).
- Public DAV: `/public.php/dav/files/{shareToken}` (NC 29+; non-GET methods need `X-Requested-With: XMLHttpRequest`; password-protected share → Basic `anonymous:<password>`).
- OCS core:
  - `/ocs/v{1,2}.php/cloud/capabilities`, `/cloud/user`, `/cloud/users/{id}` (user metadata).
  - `/ocs/v2.php/apps/provisioning_api/api/v1/...` (users, apps, groups — admin/client management).
  - `/ocs/v2.php/core/getapppassword`, `/ocs/v2.php/core/apppassword` (app-password migration).
- OCS app APIs (examples; full index in §Links):
  - `files_sharing/api/v1/{shares,shares/{id},sharees,sharees_recommended}` — CS-09/CS-10.
  - `notifications/api/v2|v3/{notifications,notifications/{id},push}` — CS-11.
  - `user_status/api/v1/user_status[/status|/message|/{userId}]` — CS-12.
  - `recommendations/api/v1/recommendations[/always]` — CS-12.
  - `activity/api/v2/activity[/{tail}]` — CS-12.
  - `dav/api/v1/outOfOffice/{userId}[/now]` — CS-12.
  - `files/api/v1/directEditing[/open|/create|/templates]` — direct editing hand-off.
  - `assistant`, `textprocessing`, `text2image`, `taskprocessing` OCS APIs — AI surfaces.
  - FullTextSearch collection APIs; external links; security-guard diagnostics; client-integration endpoint.

## CS-03 OCS envelope & format negotiation

- Response shape: `ocs.meta{status: ok|failure, statuscode, message}` + `ocs.data`.
- Success `statuscode`: **100 on v1, 200 on v2**. Documented error codes are OCS *meta* statuscodes, not always the HTTP status.
- Format: `?format=json` or `Accept: application/json` → JSON; **default is XML**. Clients that want JSON always send `format=json`.
- Capabilities support conditional requests: send `OCS-ETAG` header; server answers **304** when unchanged → client uses its cache.

## CS-04 Status codes → client result codes

- Client libraries map HTTP status onto result codes: `200 OK`, `401 UNAUTHORIZED`, `403 FORBIDDEN`, `404 FILE_NOT_FOUND`, `409 CONFLICT`, `423 LOCKED`, `500 INSTANCE_NOT_CONFIGURED`, `503 MAINTENANCE_MODE` (header `x-nextcloud-maintenance-mode: 1`), `507 QUOTA_EXCEEDED`; anything else → unhandled-HTTP-code.
- Notable client semantics: **share creation treats 200 || 403 as success**; DAV `DELETE` 404 counts as success; album `MKCOL` 405 = already exists; `MOVE` 412 = overwrite conflict.
- Network-layer mapping: no route → network error; SSL errors → security/protocol errors; timeouts → timeout; unexpected EOF → connection closed.

## CS-05 Capabilities & feature detection

- `GET /ocs/v2.php/cloud/capabilities` (+ `OCS-APIRequest: true`, optional `OCS-ETAG` → 304).
- `data.version` is an object `{major, minor, micro, string, edition}`; `data.capabilities` carries per-area nodes: `core` (pollinterval, webdav-root), `files` (bigfilechunking, undelete, versioning, locking, forbidden filenames, `chunked_upload.upload_max_size`), `files_sharing` (api_enabled, default_permissions, public-link password/expire policy, resharing, federation), `notifications` (enable_push, poll_for_push, push proxy URL / ocs-endpoints), `user_status`, `recommendations`, `activity`, `directEditing`, `end-to-end-encryption`, `groupfolders`, `theming`, etc.
- Clients treat missing nodes as "feature absent" — every capability key is optional; servers that omit a node degrade clients quietly.
- Docs: [OCS APIs overview — Capabilities API](https://docs.nextcloud.com/server/latest/developer_manual/client_apis/OCS/ocs-api-overview.html).

## CS-06 Login & credentials

- **Login Flow v1 (webview)**: client opens `<server>/index.php/login/flow` with `OCS-APIREQUEST: true` in a cookie-less webview; on success the server redirects to `nc://login/server:<server>&user:<loginname>&password:<password>` (PHP `urlencode` — `+` means space). Login name may differ from the WebDAV user id (fetch real id from `/ocs/v1.php/cloud/user`).
- **Login Flow v2 (recommended)**: `POST /index.php/login/v2` → `{poll:{token,endpoint}, login}`; client opens `login` in the browser and polls `endpoint` (`POST -d token=…`) once per second — **404 until authentication completes**, then a **single 200** `{server, loginName, appPassword}`; token valid 20 minutes.
- **App-password migration**: `GET /ocs/v2.php/core/getapppassword` (Basic user:password → app password; **403 if already an app password**); `DELETE /ocs/v2.php/core/apppassword` (Basic user:appPassword → revoke).
- **Walled garden**: `GET /index.php/204` must answer 204 + empty body or clients report "no network".
- Docs: [Login Flow](https://docs.nextcloud.com/server/latest/developer_manual/client_apis/LoginFlow/index.html).

## CS-07 WebDAV file operations

- Base `/remote.php/dav`; Basic auth or session cookie. Listing = `PROPFIND` with `Depth: 0|1` and a propfind body over the `DAV:`, `oc:` (owncloud), `nc:` (nextcloud) namespaces; responses are 207 multi-status.
- Methods: `GET/PUT/DELETE` (data), `MKCOL` (folders), `MOVE/COPY` (+ `Destination` header), `PROPPATCH` (metadata), `REPORT` (reporting), `SEARCH` (basicsearch / NCSEARCH).
- Upload headers: `OC-Total-Length`, `If-Match` (etag conflict → 412), `X-OC-Mtime`, `X-OC-Ctime`, `X-NC-WebDAV-Auto-Mkcol`. Response headers on create/move/copy: `OC-Etag`, `OC-FileId` (padded id + instance id), `X-NC-OwnerId`, `X-NC-Permissions`.
- **Chunked upload**: `MKCOL /dav/uploads/{user}/{md5}` with `Destination` → chunk `PUT`s to `{folder}/{00000000…}` (each with `Destination` + full `OC-Total-Length`) → final `MOVE` of `.file` to the destination assembles. Legacy `OC-Chunked` header is deprecated. Server max chunk size is advertised in capabilities (`files.chunked_upload.upload_max_size`).
- Since NC 32 a plain `PUT` auto-creates missing parent folders (server issue #57875) — clients skip the MKCOL chain for direct uploads on NC ≥ 32.
- Trashbin, versions, comments, search each have a documented page — see §Links (WebDAV).

## CS-08 Groupware: CalDAV & CardDAV

- Everything lives in the bundled **dav app** (v3 dev at NC 36); the DAV root collection exposes these top-level children (source-verified in `NC-RESEARCH-2026-12-24-caldav-carddav.md` §1.2):
  - `files` — files tree (CS-07).
  - `calendars/{user}[/{calendar}]` — CalDAV home; plus per-calendar `inbox`/`outbox` pseudo-collections.
  - `system-calendars/calendar-resources/{id}` and `calendar-rooms/{id}` — resource booking / room lists.
  - `public-calendars/{public-uri}` — published calendars (not listable; lookup by public URI).
  - `remote-calendars` — federated calendars.
  - `addressbooks/{users/<user>|groups/<gid>|system}` — CardDAV books (`.vcf` resources); `system` is the read-only all-users book (NC 27+).
  - `principals/{users|groups|system|calendar-resources|calendar-rooms|remote-users}/<id>` — principal trees for sharing/discovery.
- **CalDAV** (RFC 4791): events, invitations, free-busy, reminders, scheduled meetings; offline sync uses **sync tokens** (`calendarchanges`) for differential sync.
- **CardDAV** (RFC 6350): contacts with photos; sync tokens via `addressbookchanges`.
- Public calendar subscription uses iCal links (RFC 5545); `public.php` serves the same DAV tree for unauthenticated public-link access.
- Legacy URL aliases: `/remote.php/caldav|calendar` → v1 caldav.php, `/remote.php/carddav|contacts` → carddav.php, `/remote.php/direct` → direct.php.
- The Developer Manual does **not** document a separate client API here — it is standard CalDAV/CardDAV over the DAV front controller; admin-side behavior (retention, rate limits, exposure toggles) is in the admin manual — §Links.

## CS-09 Sharing (files_sharing OCS API)

- Base `<base>/ocs/v2.php/apps/files_sharing/api/v1`; full CRUD on `shares` (+ `shares/{id}`, `sharees`, `sharees_recommended`).
- `shareType`: **0 user, 1 group, 3 public link, 4 email, 6 federated cloud, 7 circle, 10 Talk conversation**. `shareWith` = user/group id, email, circle id, or conversation name.
- `permissions` bitmask: 1 read, 2 update, 4 create, 8 delete, 16 share (default 31; public shares default 1).
- Required: `shareType`, `path`, `shareWith` (types 0/1). Other args: `publicUpload`, `password`, `expireDate` (YYYY-MM-DD), `note`, `label`, `attributes` (URI-encoded JSON), `sendMail`.
- Create returns the share id; responses follow the OCS envelope (CS-03).
- Docs: [OCS Share API](https://docs.nextcloud.com/server/latest/developer_manual/client_apis/OCS/ocs-share-api.html).

## CS-10 Sharee search (auto-complete)

- `GET .../files_sharing/api/v1/sharees?format=json&itemType=file&search=<term>&page=&perPage=&lookup=false` (and `sharees_recommended`).
- Response carries typed result buckets (users, groups, remotes, remote groups, emails, circles, rooms) split into exact vs partial matches — clients render them as separate sections.
- Docs: [OCS Sharee API](https://docs.nextcloud.com/server/latest/developer_manual/client_apis/OCS/ocs-sharee-api.html).

## CS-11 Notifications & push

- **List**: `GET /ocs/v2.php/apps/notifications/api/v2/notifications?format=json` (rich subject/message strings + rich-object parameters, actions, links); `DELETE .../notifications/{id}` dismisses one.
- **Push register** (v3 flow, notifications app): device generates an **rsa2048 keypair** + `sha512` hash of its FCM/APNS token (`PushTokenHash`), then `POST /ocs/v2.php/apps/notifications/api/v3/push` with `{pushTokenHash, devicePublicKey, proxyServer}`. Server answers **200** (already registered) / **201** (created — the token must then be sent to the push **proxy**) / 400 / 401.
- **Unregister**: `DELETE .../api/v3/push` with `{devicePublicKey}`.
- **Push proxy**: device also registers with the proxy (`POST {proxyUrl}/devices` with push token + encrypted device identifier + signature + user public key). The proxy URL comes from capabilities (`notifications` node).
- Docs: [push-v3.md (nextcloud/notifications)](https://github.com/nextcloud/notifications/blob/5a2d3607952bad675e4057620a9c7de8a7f84f0b/docs/push-v3.md), [OCS APIs overview — Notifications](https://docs.nextcloud.com/server/latest/developer_manual/client_apis/OCS/ocs-api-overview.html).

## CS-12 Presence, recommendations, activity, absence, preferences, AI

- **User status**: `GET/PUT /ocs/v2.php/apps/user_status/api/v1/user_status` (+ `/status`, `/message`, `/message/predefined`, `/{userId}`); status types `online | away | dnd | invisible | offline` (+ busy); a user who never set a status answers **404** — clients treat that as "invisible/empty", not an error.
- **Recommendations**: `GET /ocs/v2.php/apps/recommendations/api/v1/recommendations?format=json` (+ `/always` for the always-on variant).
- **Activity**: `GET /ocs/v2.php/apps/activity/api/v2/activity` (+ `/{tail}` for polling from a webhook id); capability `activity` advertises apiv2 filters.
- **Out-of-office**: `/ocs/v2.php/apps/dav/api/v1/outOfOffice/{userId}` (GET `/{userId}` upcoming-or-ongoing, GET `/{userId}/now`, POST set, DELETE clear).
- **User preferences**: `/ocs/v2.php/apps/provisioning_api/api/v1/config/users/{appId}[/{configKey}]` (POST set one/many, DELETE one/many).
- **AI surfaces**: Assistant, TextProcessing, Text-To-Image, TaskProcessing each have an OCS API page (§Links) — clients discover them via capabilities and call them for in-app AI features.
- **Client integration**: any app can expose client actions through a capability node + a generic endpoint — see [Client Integration](https://docs.nextcloud.com/server/latest/developer_manual/client_apis/ClientIntegration/index.html).

## CS-13 Remote wipe & device lifecycle

- `POST /index.php/core/wipe/check` with `-d token=<appToken>` → `{"wipe": true|false}` (server-side decision, e.g. admin policy).
- After the device wipes its data: `POST /index.php/core/wipe/success` with the same token to tell the server.
- Docs: [Remote wipe](https://docs.nextcloud.com/server/latest/developer_manual/client_apis/RemoteWipe/index.html).

## Open questions (generalized)

- Photos-app album DAV: exact `nc:` property values (location, collaborators, date ranges) as produced by the Photos app vs consumed by clients.
- Notifications API v2 vs v3 support matrix across server versions (clients use v2; push doc describes v3).
- Push-proxy discovery: capabilities `push_proxy_url` vs `notifications.ocs-endpoints` — which clients actually honor.
- Chunked-upload server behavior beyond the documented contract (resume semantics, quota interaction).

## Links (all verified live 2026-12-29)

Developer Manual — Clients and Client APIs (index of every page above):
- https://docs.nextcloud.com/server/latest/developer_manual/client_apis/index.html

Individual client-API pages:
- General / generic errors: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/general.html
- Activity API: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/activity-api.html
- Android library: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/android_library/index.html
- Files: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/files.html
- Login Flow (v1, v2, app passwords): https://docs.nextcloud.com/server/latest/developer_manual/client_apis/LoginFlow/index.html
- OCS APIs overview (auth, user metadata, capabilities, theming, direct download, notifications, auto-complete): https://docs.nextcloud.com/server/latest/developer_manual/client_apis/OCS/ocs-api-overview.html
- OCS Share API: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/OCS/ocs-share-api.html
- OCS Sharee API: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/OCS/ocs-sharee-api.html
- OCS Status API: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/OCS/ocs-status-api.html
- OCS Recommendations API: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/OCS/ocs-recommendations-api.html
- OCS user preferences API: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/OCS/ocs-user-preferences-api.html
- OCS Out-of-office API: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/OCS/ocs-out-of-office-api.html
- OCS Translation / TextProcessing / Text-To-Image / TaskProcessing / Assistant / FullTextSearch-collections APIs: linked from the client-apis index above.
- Remote wipe: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/RemoteWipe/index.html
- WebDAV: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/WebDAV/index.html
  - Basic ops: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/WebDAV/basic.html
  - Chunked upload: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/WebDAV/chunking.html
  - Bulk upload: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/WebDAV/bulkupload.html
  - Trashbin: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/WebDAV/trashbin.html
  - Versions: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/WebDAV/versions.html
  - Search: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/WebDAV/search.html
  - Comments: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/WebDAV/comments.html
- Client Integration: https://docs.nextcloud.com/server/latest/developer_manual/client_apis/ClientIntegration/index.html

Groupware (CalDAV/CardDAV) — admin manual (the dev manual has no client-API page for these):
- Calendar / CalDAV: https://docs.nextcloud.com/server/stable/admin_manual/groupware/calendar.html
- Contacts / CardDAV: https://docs.nextcloud.com/server/stable/admin_manual/groupware/contacts.html

Push notifications spec (notifications app repo):
- https://github.com/nextcloud/notifications/blob/5a2d3607952bad675e4057620a9c7de8a7f84f0b/docs/push-v3.md