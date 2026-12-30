# Android Client API Research — my-jcloud ↔ Nextcloud Android compatibility

Status: RESEARCH — live-checked, record-only (no code changed)
Date: 2026-12-29
Tree: `9e48ba4` (deployed `0.1.0-29`, cloud1)
Researcher: Hermes Agent
Method: source-verified at exact tags — `nextcloud/android` 35.1.1, `nextcloud/android-library` 2.27.1 (the version 35.1.1 pins, `gradle/libs.versions.toml:8`), NC 36 Developer Manual (docs.nextcloud.com/server/36/developer_manual, 2026-12-23). IRL evidence: server journal `/tmp/android-test-journal.log` (475 client-UA lines, 2026-12-29 round) + client log `~/Nextcloud/android-client-logs.txt` (9313 lines). Claims not marked UNVERIFIED are source-confirmed at the cited tag. Evidence extracts: `~/.hermes/cache/scratch/android-deepdive-{1..18}.txt`, `android-lib-contracts.txt` (129-op sweep), `docs-contracts-digest.txt`.

## 0. Cheat sheets (terse — keep these in mind)

### CS-01 Identity
- app `nextcloud/android` 35.1.1 (2026-12-16; min NC 23); library `android-library` 2.27.1.
- UA `Mozilla/5.0 (Android) Nextcloud-android/35.1.1`. Auth: Basic (app password). OCS calls send `OCS-APIRequest: true`; **no `Accept` header** — format chosen by `?format=json`, else XML default.
- IRL identity: `bob` / `bob@papertigerautomatons.ch` @ `papertigerautomatons.ch`; client 192.168.1.2.

### CS-02 URL map (base = scheme://host)
- DAV: `{base}/remote.php/dav[/files/{user} | uploads | trashbin/{user}/trash | versions/{user}/versions/{fid} | comments/files/{fid}[/{cid}] | photos/{user}[/albums[/{name}]]]`
- OCS: `/ocs/v{1,2}.php/cloud/{capabilities,user,users/{id}}`, `/ocs/v2.php/apps/files_sharing/api/v1/{shares,shares/{id},sharees,sharees_recommended}`, `.../notifications/api/v2/{push,notifications,notifications/{id}}`, `.../recommendations/api/v1/recommendations[/always]`, `.../user_status/api/v1/user_status[+/status|/message|/message/predefined|/{userId}]`, `.../activity/api/v2/activity[+/{tail}]`, `.../files/api/v1/directEditing[+/open|/create|/templates]`, `.../external/api/v1`, `.../security_guard/diagnostics`.
- index.php: `/index.php/204` (walled-garden: must be **204 + empty body**); `/index.php/core/preview?fileId&x&y&a=1&mode=cover&forceIcon=0`; `/index.php/apps/files_trashbin/preview`; `/index.php/avatar/{user}`; `/index.php/login/flow` (v1 webview); `POST /index.php/login/v2` + `POST login/v2/poll` (v2); `/index.php/core/wipe/{check,success}`; `/ocs/v2.php/core/{getapppassword,apppassword}`.
- `{base}/status.php`.

### CS-03 OCS envelope
- req: `OCS-APIRequest: true`; `?format=json` or `Accept: application/json` → JSON; **else XML** (default).
- resp: `ocs.meta{status ok|failure, statuscode, message}` + `ocs.data`. v1 success statuscode=100; v2=200.
- capabilities: 200 ok; 304 + ETag → not-modified (client caches); else failure with `meta.message`.
- my-jcloud `ocs_response` already negotiates format (`src/api/ocs.rs:70-150`) ✓.

### CS-04 status → ResultCode (`RemoteOperationResult.java:470-505`)
`200 OK | 401 UNAUTHORIZED | 403 FORBIDDEN | 404 FILE_NOT_FOUND | 409 CONFLICT | 423 LOCKED | 500 INSTANCE_NOT_CONFIGURED | 503 MAINTENANCE_MODE | 507 QUOTA_EXCEEDED | other UNHANDLED_HTTP_CODE` (400 → `INVALID_CHARACTER_DETECT_IN_SERVER` if body has invalid chars). **Shares create: 200 || 403 = success.**
Exceptions: `ENOTCONN→NO_NETWORK_CONNECTION`; SSL handshake/`SSLException→SECURITY_EXCEPTION` (protocol→`SSL_PROTOCOL`); clear-text→`CLEARTEXT_NOT_ALLOWED`; timeouts→`TIMEOUT`; EOF→`CONNECTION_CLOSED`; unexpected→`UNHANDLED_HTTP_CODE` via `ResultCode.valueOf(status)`.

### CS-05 Capabilities (`GetCapabilitiesRemoteOperation`)
- `GET ocs/v2.php/cloud/capabilities?format=json` + `OCS-APIRequest` + optional `OCS-ETAG` header (304 support).
- `data.version` must be an **object** `{major,minor,micro,string,edition,extendedSupport?}` (unguarded `getInt`/`getString`).
- nodes read: `core{pollinterval}`, `files_sharing{api_enabled,default_permissions,public{enabled,password{enforced},expire_date{ENFORCED?,**enabled UNGUARDED**,days}},user{send_mail},resharing UNGUARDED,federation}`, `files{bigfilechunking UNGUARDED,chunked_upload.upload_max_size,undelete,versioning,locking,directEditing{etag},forbidden_*}`, `theming`, `notifications{ocs-endpoints[]}`, `external_links`, `fullnextsearch`, `end-to-end-encryption{enabled,keys-exist,api-version}`, `activity`(presence), `richdocuments`, `user_status{enabled,supports_emoji,supports_busy}`, `groupfolders`, `recommendations`, `drop-account`, `security_guard`, `governance`, `client_integration`, `support`, `files.downloadlimit`, `notes`, `sharing`.
- **ROOT CAUSE (IRL):** our `files_sharing.public.expire_date` lacks `"enabled"` → unguarded `getBoolean("enabled")` → JSONException → `E Exception while getting capabilities` ×~10 (client log 173,237,323,366,567,730,870). Fix: add `enabled:true` (JSON+XML arms), `src/api/ocs.rs` `capabilities_payload`.

### CS-06 Upload
- direct: `PUT {filesDavUri}{path}`; headers `OC-Total-Length`, `If-Match` (conflict), `X-OC-Mtime`, `X-OC-Ctime`, `X-NC-WebDAV-Auto-Mkcol:1`; success 201/204/200; read `etag` resp header; 412→CONFLICT.
- chunked: `uploadUri={dav}/uploads`; `MKCOL {uploads}/{user}/{md5}` + `Destination={filesDavUri}{path}`; chunk `PUT {folder}/{000000..}` + `Destination` + `OC-Total-Length`(full); resume via `PropFind DEPTH 1`; assemble `MOVE {folder}/.file→dest` + `X-OC-Mtime/Ctime`; abort `DELETE`.
- sizes: MIN 10,240,000; DEFAULT 40,960,000 (wifi); serverMax from capabilities `files.chunked_upload.upload_max_size` (ours: absent → client DEFAULT/MIN).
- NC32+: server auto-creates parents on plain PUT (issue #57875); client skips MKCOL chain when version≥32 && !chunked. Ours 0.1.0 → client does MKCOL chain (works; 409 noise).

### CS-07 DAV ops
`PROPFIND`(Depth 0/1)+propsets; `GET/PUT/DELETE/MKCOL/MOVE/COPY/PROPPATCH/REPORT/SEARCH`. 207 multi-status; 404=success (delete); 405=exists (album MKCOL); 412=conflict (`If-Match`/`Overwrite`). SEARCH basicsearch/NCSEARCH. Trashbin `PROPFIND /dav/trashbin/{user}/trash` (+3 props). Versions `PROPFIND /dav/versions/{user}/versions/{fid}`. Comments `/dav/comments/files/{fid}[/{cid}]`.

### CS-08 Albums/photos DAV
- `albumsDavUri={dav}/photos/{user}/albums`; album=`{albums}/{name}`.
- propset: `nc:last-photo`(fileId long, 0 ok), `nc:nb-items`(int), `nc:location`(uri), `nc:dateRange`(JSON `{"start":epochSec}`→ms), `nc:collaborators`(XML children `sharees-id`/`collaborators-share-label`/`sharees-share-type` → shareLink `{base}/apps/photos/public/{id}`).
- `PROPFIND albums DEPTH 1` keep per-resource 200; album items propset=all minus `oc:permissions`; `PROPPATCH oc:favorite 1/0`, `nc:collaborators`=JSON string; `MKCOL 405→EXISTS`; `MOVE 412→OVERWRITE`; `COPY` files→album; `DELETE 404=success`.
- IRL: `PROPFIND /photos/bob/albums` 207 ×4; `/photos/bob/albums/albums` 404 ×4 (double segment — UNVERIFIED cause); `DELETE /photos/...` 404.

### CS-09 Shares/sharees
- `SHARING_API_PATH=/ocs/v2.php/apps/files_sharing/api/v1/shares`; create `POST` form(`path,shareType,shareWith,publicUpload,password,permissions,note,attributes,sendPasswordByTalk`); success 200||403; resp **OCS XML** (`ShareXMLParser`): `ocs>meta+data>element{id,item_type,item_source,parent,share_type,share_with,file_source,path,permissions,stime,expiration,token,storage,mail_send,password,share_with_displayname,note,hide_download,send_password_by_talk,uid_owner,label,has_preview,mimetype,displayname_file_owner,tags,url,attributes}`.
- `GET shares?path&reshares&subfiles` (XML); `GET/PUT/DELETE shares/{id}`.
- sharees: `GET .../sharees?format=json&itemType=file&search&page&perPage&lookup=false` → JSON `ocs.data.exact.{users,groups,remotes,remote_groups,emails(req),circles?,rooms?}` + `data.{same}`. `sharees_recommended` same.
- IRL: our sharees = flat array (no envelope) → `E Exception while getting users/groups` ×3 (client log 5227,5231,5235); our `GET shares` XML data empty → `Got 0 shares` (5157); `GET shares/{id}` missing → 405 on getShareDetails.

### CS-10 Notifications/push
- `GET ocs/v2.php/apps/notifications/api/v2/notifications?format=json` → `ocs.data[Notification{notification_id,app,user,datetime,object_type,object_id,subject,subjectRich,subjectRichParameters,message,messageRich,messageRichParameters,link,icon,actions[]}]`; `DELETE .../notifications/{id}`; (docs also delete-all/icons/rich-strings/action-web).
- push register: `POST .../api/v2/push?format=json` JSON`{pushTokenHash,devicePublicKey,proxyServer}` → `ocs.data PushResponse{publicKey,deviceIdentifier,signature}`; unregister `DELETE .../api/v2/push` (2xx).
- proxy register: `POST {proxyUrl}/devices` form`{pushToken,deviceIdentifier,deviceIdentifierSignature,userPublicKey}`+UA; unregister `HttpDeleteWithBody /devices` same params. proxyUrl default `https://push-notifications.nextcloud.com` (`setup.xml:10`).
- IRL: notifications list 404 ×26 (`E Failed response...404`); `POST push` 200 ×13; `DELETE push` 405 ×1 (`UNHANDLED_HTTP_CODE: 405`, client log 197); proxy register `E` ×many (199,310,533,1027,1107).

### CS-11 Misc surfaces
- user_status: `GET/PUT ocs/v2.php/apps/user_status/api/v1/user_status` (`+/status /message /message/predefined /message/custom /{userId} predefined_statuses statuses /revert/{messageId}`); `Status{status,message,icon,clearAt}`; **404→success INVISIBLE "" "" -1**; `StatusType online|offline|dnd|away|invisible|busy`; `PUT /status {statusType}` 200|400.
- recommendations: `GET ocs/v2.php/apps/recommendations/api/v1/recommendations?format=json` → `ocs.data.recommendations[]`; `/always`; capability `recommendations{enabled}`. IRL 404 ×24.
- activity: `GET ocs/v2.php/apps/activity/api/v2/activity` (`+/{tail}`); capability `activity(apiv2)`. IRL 200 ×2.
- direct editing: `GET ocs/v2.php/apps/files/api/v1/directEditing?format=json`; `POST /open`; `POST /create`; `GET /templates`. IRL: routes exist.
- wipe: `POST /index.php/core/wipe/check -d token=<apptoken>` → 200 `{"wipe":true|false}`; `POST /index.php/core/wipe/success -d token=`. Triggered on 401/403. IRL: no route.
- app-password: `GET /ocs/v2.php/core/getapppassword` (Basic user:pass → OCS XML `data>apppassword`; 403 if already app pw); `DELETE /ocs/v2.php/core/apppassword` (Basic user:apppassword → 200). IRL: no route.
- login v2: `POST /index.php/login/v2` → `{poll:{token,endpoint},login}`; open login in browser; `POST endpoint -d token=` → 404 until auth → 200 `{server,loginName,appPassword}` (once; token 20min; poll 1s). IRL: T0 pass.
- login v1 webview: `/index.php/login/flow` (`OCS-APIREQUEST true`); redirect `nc://login/...` urlencode.
- status.php: `{installed,version,extendedSupport}`; `!installed→INSTANCE_NOT_CONFIGURED`; bad version→`BAD_OC_VERSION`; redirects manual; `OK_SSL/OK_NO_SSL/OK_REDIRECT_TO_NON_SECURE_CONNECTION`.
- maintenance: 503 + `x-nextcloud-maintenance-mode: 1` → `MAINTENANCE_MODE`.
- thumbnails: `GET /index.php/core/preview?fileId=N&x=W&y=H&a=1&mode=cover&forceIcon=0` + `Cookie nc_sameSiteCookielax=true;nc_sameSiteCookiestrict=true` + `OCS-APIRequest`; trashbin `/index.php/apps/files_trashbin/preview?fileId&x&y`.
- avatar: `/index.php/avatar/{user}` (`GetUserAvatarRemoteOperation` — UNVERIFIED details).
- credentials verify: `GET cloud/user?format=json` (`UserInfo{id,enabled,display-name|displayname,email,phone,address,website|webpage,twitter,quota{free,used,total,relative,quota},groups}`) then `ExistenceCheck` ROOT (`PROPFIND` files root must exist). IRL: cloud/user 200 ×33; existence `/files/bob/` ✓.
- quota sentinels: `SPACE_NOT_COMPUTED=-1, SPACE_UNKNOWN=-2, SPACE_UNLIMITED=-3, QUOTA_LIMIT_INFO_NOT_AVAILABLE=Long.MIN_VALUE`.

### CS-12 ResultCode enum (`RemoteOperationResult.java:80-174`)
`OK_SSL, OK_NO_SSL, OK_REDIRECT_TO_NON_SECURE_CONNECTION, OK_ETAG_UNCHANGED, OK_CAPABILITY_NOT_MODIFIED, OK_LOCALE_NOT_SUPPORTED, BAD_REQUEST, NOT_FOUND, CONFLICT, WRONG_PASSPHRASE, UNAUTHORIZED, USER_NOT_FOUND, USER_DISABLED, CANNOT_CHANGE_PASSWORD, USER_ALREADY_LOGGED_IN, FILE_NOT_FOUND, SERVICE_NOT_AVAILABLE, FORBIDDEN, APP_PASSWORD_EXPIRED, INVALID_CODE, INVALID_RESPONSE, NO_NETWORK_CONNECTION, UNKNOWN, NO_CRC, CANNOT_RENAME, EMPTY_RESPONSE, OPERATION_CANCELLED, UNKNOWN_ERROR, UNKNOWN_APPLICATIONATTRIBUTE, INTERNAL_SERVER_ERROR, NOT_EXTENDED, INVALID_CHARACTER_DETECT_IN_SERVER, BAD_OC_VERSION, INSTANCE_NOT_CONFIGURED, USERNAME_NOT_PERMITTED, PASSWORD_NOT_PERMITTED, USER_NOT_OWN, QUOTA_EXCEEDED, FIREWALL, INVALID_EMAIL, SERVER_CONFIG_PERS, OK` (+ ok-from-remote variants).

### CS-13 `oc:id` ↔ Android localId (`OCFile.java:637` / `OCFile.kt`; added 2026-12-30)
- `WebdavEntry.remoteId` ← `{owncloud.org/ns}id`; `WebdavEntry.localId` ← `{owncloud.org/ns}fileid`, parsed `toLong()` **at parse time** (empty/garbage `oc:fileid` throws there).
- `OCFile.getLocalId()`: `localId > 0` → use it; else if `remoteId != null && length > 8` → `Long.parseLong(remoteId.substring(0, 8).trimStart('0'))`; else `-1`.
- ⇒ every emitted `oc:id` must be ≤ 8 chars **or** carry an 8-char numeric prefix. Real NC: `{fileid:08}{instance}` everywhere; id-less nodes get the `-1` fallback (`Node::getId() ?? -1` → `getDavFileId(-1)` = `-0000001{instance_id}`).
- IRL incident 2026-12-30: my-jcloud's `root-{username}` files-root sentinel → `"root-mil"` → `NumberFormatException` in `RefreshFolderOperation.saveFolder` (crash-report screenshots, 20:37; upstream crash class #11390/#11444). Fixed server-side `551f6a8` (0.1.0-38): sentinel `dav_oc_id(-1, instance_id)`.

## 1. my-jcloud gap analysis (recorded, not implemented)

| # | Gap | IRL evidence | Fix direction |
|---|-----|--------------|---------------|
| R-1 | `/index.php/204` missing → 404 | 404 ×33; uploads gated `NO_NETWORK_CONNECTION` (0 PUTs); client log 1322-1502, 462/966/1257… | register `GET /index.php/204` → 204 + empty body |
| R-2 | capabilities `expire_date` lacks `enabled` | `E Exception while getting capabilities` ×~10 (client log 173,237,323,…); root cause verified in code | add `enabled:true` (JSON+XML), `src/api/ocs.rs` `capabilities_payload` |
| R-3 | sharees flat array (no OCS envelope) | `E Exception while getting users/groups` ×3 (client log 5227,5231,5235) | `ocs.data.exact{users,groups,remotes,remote_groups,emails}`+`data{...}` envelope |
| R-4 | `GET shares` XML data empty; `GET shares/{id}` missing | `Got 0 shares` ×4 (client log 5157); 405 on getShareDetails | full `<element>` XML + `GET shares/{id}` route |
| R-5 | notifications list missing | 404 ×26; `E Failed response...404` (client log 217-218) | route + `ocs.data[]` handler |
| R-6 | recommendations missing | 404 ×24 | route |
| R-7 | `DELETE push` 405 | 405 ×1 (`UNHANDLED_HTTP_CODE: 405`, client log 197) | add `DELETE` → 2xx |
| R-8 | user_status absent | no journal hits | routes (404→INVISIBLE semantics) |
| R-9 | wipe absent | grep: no route | `POST /index.php/core/wipe/{check,success}` |
| R-10 | app-password absent | grep: no route | `GET getapppassword` + `DELETE apppassword` |
| R-11 | proxy register `E` ×many | client log 199,310,533,1027,1107 | capabilities advertise push proxy / `notifications.ocs-endpoints` — mechanism UNVERIFIED |
| R-12 | albums double-segment | `PROPFIND /photos/bob/albums/albums` 404 ×4 | UNVERIFIED cause (client href vs our response href) |
| R-13 | albums propset values | `nc:location`/`nc:collaborators` empty; `nc:dateRange` seconds | verify vs `nextcloud/photos` |
| R-14 | chunked upload server support | 0 PUTs (uploads blocked) | UNVERIFIED — exercise after R-1 fix |
| R-15 | push register response shape | `ocs.data` empty vs `PushResponse{publicKey,deviceIdentifier,signature}` | verify + populate |

## 2. UNVERIFIED

- U-1 chunked upload server support (MKCOL+Destination, chunk PUT, MOVE `.file`) — not exercised (0 PUTs).
- U-2 albums double-segment `/photos/bob/albums/albums` cause — client href handling vs our response href.
- U-3 proxy registration call site + proxyUrl source (`PushConfigurationState` is a data class; call site not located in app sparse checkout).
- U-4 full exception→ResultCode mapping past `ENOTCONN` (constructor truncated at `RemoteOperationResult.java:510`).
- U-5 `GetUserAvatarRemoteOperation` details (operation not read).
- U-6 full capabilities `NODE_*` constant list (truncated in one output; PROPS list partial).
- U-7 assistant/textprocessing/chat response shapes (routes only).
- U-8 push v3 vs v2 (client uses v2; docs describe v3 — both may be valid; v3 adds rsa2048 keypair + sha512 `PushTokenHash`).
- U-9 notifications api/v2 vs v3 (client v2; docs v3 endpoints list).
- U-10 `GetShareesRemoteOperation` `lookup` param semantics.
- U-11 whether uploads succeed once walled-garden fixed (0 PUTs observed).
- U-12 ETag/304 live behavior of our OCS endpoints (code-verified, not live-tested).
- U-13 `GetShareesRemoteOperation` response `emails` required vs `circles`/`rooms` optional — confirmed in code but not live-diffed against real NC.