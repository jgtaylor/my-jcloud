# Nextcloud Document Editing — Findings (source: local clone of nextcloud/server v36 + web research)

Clone root: `/home/jgtaylor/.hermes/profiles/rust-debian-packager/cache/scratch/research/nc-server`
Version: `$OC_Version = [36, 0, 0, 5]` (Nextcloud 36.0.0 dev, commit `b5c60d1d`, master).
Prior findings: `01-core-architecture.md`, `02-caldav-carddav.md` in this directory.

**Verification legend**
- `[CLONE]` = verified directly in the local clone (path + line citations).
- `[WEB]` = UNVERIFIED-IN-CLONE: sourced from the web (GitHub repos of the separate apps, docs). These apps are **not** in the server repo (verified: `ls apps/` in the clone shows 33 bundled apps — `text`, `richdocuments`, `calendar`, `contacts`, `files_lock` are all absent; they are separate repositories installed from the app store or cloned into `apps/`).

---

## 0. Repo layout reality check (why the task said what it said)

`[CLONE]` `ls apps/` → `admin_audit appstore cloud_federation_api comments contactsinteraction dashboard dav encryption federatedfilesharing federation files files_external files_reminders files_sharing files_trashbin files_versions lookup_server_connector oauth2 profile provisioning_api settings sharebymail sharing systemtags testing theming twofactor_backupcodes updatenotification user_ldap user_status viewer weather_status webhook_listeners workflowengine`.

No `text`, no `richdocuments`, no `calendar`, no `contacts` (only `contactsinteraction`), no `files_lock`. All editing/office/locking UI lives in separate repos:
- Text editor: https://github.com/nextcloud/text `[WEB]`
- Office (Collabora): https://github.com/nextcloud/richdocuments `[WEB]`
- Office (OnlyOffice): https://github.com/ONLYOFFICE/onlyoffice-nextcloud `[WEB]`
- WebDAV locking: https://github.com/nextcloud/files_lock `[WEB]`
- Viewer frontend: https://github.com/nextcloud-libraries/nextcloud-viewer (`@nextcloud/viewer` npm) `[WEB]`

The server clone does contain the **API surface** those apps plug into (OCP interfaces, the files-app direct-editing controllers, the locking interfaces, the preview engine), which is what sections 1 and 3 document.

---

## 1. In-clone editing hooks

### 1.1 Files-app editor integration points

**There is no `/apps/files/api/v2/openeditor` endpoint in NC 36.** `[CLONE]` `git grep -i openeditor` over the whole tree only hits a Playwright test helper name (`tests/playwright/e2e/files_sharing/admin-settings-expiry-date.spec.ts`). The modern equivalents, all in `apps/files`:

- **Direct-editing OCS API** (`apps/files/lib/Controller/DirectEditingController.php`, routes in `apps/files/appinfo/routes.php:117-132`):
  - `GET /ocs/v2.php/apps/files/api/v1/directEditing` → `DirectEditing#info` — returns capabilities: `editors[]` (id, name, mimetypes, optionalMimetypes, secure) and `creators[]` (id, editor, name, extension, templates, mimetype). Built by `apps/files/lib/Service/DirectEditingService.php::getDirectEditingCapabilitites()` which dispatches `RegisterDirectEditorEvent` and collects every registered `OCP\DirectEditing\IEditor`.
  - `POST .../directEditing/open?path=...&editorId=...` → `DirectEditing#open` → `IManager::open()` returns a one-time token; response `{"url": "<absolute>/apps/files/directEditing/{token}"}`.
  - `POST .../directEditing/create?path=...&editorId=...&creatorId=...&templateId=...` → `DirectEditing#create` (new file from template, e.g. "New document → Text/Writer").
  - `GET .../directEditing/templates/{editorId}/{creatorId}` → template listing.
- **Editor webview render route** (`apps/files/lib/Controller/DirectEditingViewController.php`, route `apps/files/appinfo/routes.php:93-96`): `GET /apps/files/directEditing/{token}` — `#[PublicPage] #[NoCSRFRequired] #[UseSession]`; dispatches `RegisterDirectEditorEvent`, then `IManager::edit($token)` → the *editor app's* `IEditor::open(IToken)` returns a template response (this is how Text/Richdocuments render their editor inside the files-app shell). `[CLONE]`
- **OCP DirectEditing contract** (`lib/public/DirectEditing/`): `IEditor` (getId/getName/getMimetypes/getMimetypesOptional/getCreators/isSecure/open(IToken)), `IManager` (registerDirectEditor/edit/create/open/getToken/cleanup/isEnabled/getEditors), `IToken`, `ACreateEmpty`, `ACreateFromTemplate`. `IEditor::open()` docblock explicitly describes the two-phase token pattern: *"open can only be called once … one-time-use token … editors need to implement their own token handling … similar to the current direct editing implementation in collabora where we generate a one-time token and switch over to the regular wopi token for the actual editing/saving process"* (`lib/public/DirectEditing/IEditor.php:52-60`). `[CLONE]`
- **Open-local-editor flow (desktop clients)** (`apps/files/lib/Controller/OpenLocalEditorController.php` + `lib/Db/OpenLocalEditor.php`, table migration `apps/files/lib/Migration/Version12101Date20221011153334.php`, routes `apps/files/appinfo/routes.php:171-180`):
  - `POST /ocs/v2.php/apps/files/api/v1/openlocaleditor` with `{path}` → inserts row `(user_id, path_hash=sha1(path), expiration_time=now+600s, token=*** 128-char alphanumeric)` (unique constraint + up to 50 retries), returns `{userId, pathHash, expirationTime, token}`. Rate limit 10 req/120 s.
  - `POST .../openlocaleditor/{token}` (validate, `#[BruteForceProtection]`) → deletes the row, 404s if expired/unknown.
  - Frontend (`apps/files/src/actions/openLocallyAction.ts`): POSTs to that endpoint, then opens `nc://open/{uid}@{host}/{path}?token=***` via `window.open` (Nextcloud desktop client protocol handler); if the client doesn't take it, a dialog offers "Open online" → `getViewer().open(files, node)`.
  - Expiry cleanup: `apps/files/lib/BackgroundJob/DeleteExpiredOpenLocalEditor.php` (job registered in `apps/files/appinfo/info.xml:35`).
- **"Open in Files" action** (`apps/files/src/actions/openInFilesAction.ts`) — navigates the files SPA to the node with `openfile=true`; the SPA then uses the viewer/direct-editing machinery above. `[CLONE]`

**End-to-end "open in editor" flow (as implemented):** files UI (Vue SPA, `@nextcloud/files` + `@nextcloud/viewer`) → either (a) viewer handler registration decides the editor (see 1.3), or (b) direct-editing OCS API returns `{url}` → `GET /apps/files/directEditing/{token}` → editor app's `IEditor::open()` → editor-specific page/webview (Text: session bootstrap; Richdocuments: WOPI token + Collabora iframe). Locks are consulted by the editors, not by the files app (see 1.2, 3).

### 1.2 Locking: two distinct systems in the clone

**(a) Internal transactional locking (`OCP\Lock\ILockingProvider`)** — `[CLONE]`
- Interface `lib/public/Lock/ILockingProvider.php` (`LOCK_SHARED=1`, `LOCK_EXCLUSIVE=2`, since 8.1). Implementations registered in `lib/private/Server.php:835-855`: `MemcacheLockingProvider` if a locking memcache exists, else `DBLockingProvider` (TTL = `filelocking.ttl`, default `max(3600, max_execution_time)`; config.sample.php:3239-3267), else `NoopLockingProvider` when `filelocking.enabled=false`.
- `OC\Lock\DBLockingProvider` (`lib/private/Lock/DBLockingProvider.php`) stores rows in table `file_locks` **created by core migration** `core/Migrations/Version13000Date20170718121200.php:757-775`: `id` (autoincrement), `lock` (int, default 0), `key` (string 64 — the storage-internal path), `ttl` (int). Semantics are *not* RFC 4918 tokens: `lock` is a counter/state value — `0`/positive = N shared holders, `-1` = one exclusive holder (see `acquireLock`/`changeLock`/`releaseLock` at lines ~90-200; `changeLock` CAS-transitions `1 → -1` shared→exclusive and `-1 → 1` the other way). Shared locks are additionally cached in-process (`cacheSharedLocks`) so the same request can re-use them.
- Expired rows are purged by `apps/files/lib/BackgroundJob/CleanupFileLocks.php` (every 5 min, calls `cleanExpiredLocks()` which deletes `ttl < now`).
- Consumers: `OC\Files\View::lockFile/unlockFile/changeLock` (`lib/private/Files/View.php:2191-2205` walks mount points and locks each level), used by the WebDAV layer (below), the encryption layer, the scanner (`lib/private/Files/Cache/Scanner.php:300`).

**(b) Client-visible WebDAV locking — NOT in the server repo.** `[CLONE]` + `[WEB]`
- The dav app registers only:
  - `OCA\DAV\Connector\Sabre\LockPlugin` (`apps/dav/lib/Connector/Sabre/LockPlugin.php`, added at `apps/dav/lib/Connector/Sabre/ServerFactory.php:110` and `apps/dav/lib/Server.php:198`): on `beforeMethod:*` for **PUT** it acquires a *shared* internal lock on the target node (409/FileLocked on conflict); on `afterMethod:*` it releases it. `File::putFile` upgrades shared→exclusive (`changeLock`, falling back to a fresh `acquireLock` when the shared lock expired — `apps/dav/lib/Connector/Sabre/File.php:160-180`). `Node::acquireLock/releaseLock/changeLock` delegate to `View::lockFile/...` (`apps/dav/lib/Connector/Sabre/Node.php:377-395`). This is the internal system (a) in service of upload safety — not RFC 4918 LOCK semantics.
  - `FakeLockerPlugin` (`apps/dav/lib/Connector/Sabre/FakeLockerPlugin.php`, added only for user agents matching `/WebDAVFS/`, `/OneNote/`, `/Microsoft-WebDAV-MiniRedir/` — `ServerFactory.php:124-131`): emulates Class-2 locking with always-positive LOCK/UNLOCK responses and fake `{DAV:}lockdiscovery`/`{DAV:}supportedlock` props, so macOS Finder etc. can write. The comment is explicit: *"Some WebDAV clients do require Class 2 WebDAV support (locking), since we do not provide locking we emulate it using a fake locking plugin."*
- Real RFC 4918 LOCK/UNLOCK + lock discovery lives in the **external `files_lock` app** `[WEB]` (github.com/nextcloud/files_lock, AGENTS.md fetched): its `DAV/LockPlugin` (registered via `appinfo/info.xml` `<sabre><plugins><plugin>OCA\FilesLock\DAV\LockPlugin</plugin>` — the server loads app Sabre plugins through `apps/dav/lib/AppInfo/PluginManager.php:132-139`) extends Sabre's locks plugin with a DB-backed `LockBackend` ("native WebDAV token locks"), plus an OCS `PUT/DELETE /lock/{fileId}` controller, `nc:` DAV properties (`{http://nextcloud.org/ns}lock-owner-editor`, `lock-time`, `lock-timeout`, `lock-token` — constants in its `Application.php`), a `LockProvider` registered into `ILockManager` in `Application::boot()`, cron expiry, and capability `files.locking: 1.0`.
- **App-facing lock API in the server clone** `[CLONE]`: `lib/public/Files/Lock/` — `ILock` (TYPE_USER=0 manual UI lock, TYPE_APP=1 collaborative-editor lock, TYPE_TOKEN=2 client-bound lock; LOCK_EXCLUSIVE/SHARED scopes; depths 0/∞), `ILockProvider`, `ILockManager` (since 24; `registerLazyLockProvider` since 30), `LockContext`. Implementation `lib/private/Files/Lock/LockManager.php` is a *registry only* — `getLockProvider()` returns null unless an app registered one; there is **no provider implementation anywhere in the server repo** (`git grep "implements ILockProvider"` → nothing). The provider ships with `files_lock` `[WEB]`. Consumers in the clone: `apps/files_versions/lib/Versions/VersionManager.php:217` (rollback under an app lock). Consumers in the external apps `[WEB]`: Text (`lib/Service/LockService.php` — `ILock::TYPE_APP` owner `text`, 60 s distributed cache), Richdocuments (`WopiController::checkFileInfo` computes `UserCanWrite` from `lockManager->getLocks()` — a `TYPE_USER` lock held by *another* user blocks writing; `SupportsLocks` reported only when a provider exists).
- Owner-token semantics for jcloud parity: lock rows carry owner (user id or app name), a lock token (opaque, returned in the `Lock`/`Unlock` response header and re-presented via `If`/`X-WOPI-Lock`), TTL, and scope; writes require the matching token; `TYPE_APP` locks are only writable inside a matching `runInScope()` (files_lock AGENTS.md). Lock discovery = PROPFIND `{DAV:}lockdiscovery` + `{DAV:}supportedlock` (plus `nc:lock*` when files_lock is active).

### 1.3 Viewer app and preview pipeline

**Viewer app (`apps/viewer`) is a legacy shim.** `[CLONE]`
- `apps/viewer/appinfo/info.xml`: version `9.0.0-dev.0`, "Simple file viewer with slideshow for media". Only controller: `ConfigController` (PUT `/api/v1/config/{key}` — user prefs). `apps/viewer/src/legacy.ts` is an explicit deprecation shim: `const REMOVED_IN = 39`, it maps the old `IFileInfo`-shaped API onto `@nextcloud/viewer`'s node-based API (`getViewer().open(...)`).
- The real viewer is the npm package `@nextcloud/viewer` (repo nextcloud-libraries/nextcloud-viewer) `[WEB]`: `registerHandler({id, displayName, tagName, enabled(nodes), onInit, ...})` — apps define a custom element and the viewer opens it with navigation/actions/sharing wired up. `registerDefaultHandlers()` covers **images, video, audio, sheet music only**; everything else (markdown/text, office, pdf) is offered by app-registered handlers. The files app calls `getViewer().open(files, node)` (see `openLocallyAction.ts` "Open online" path).
- Editor/viewer registration hooks in the clone: apps add init scripts on `BeforeTemplateRenderedEvent`/`LoadAdditionalScriptsEvent` (Text: `LoadViewerListener` → `Util::addInitScript('text', 'text-viewer')`; Richdocuments: `ViewerListener` → adds `richdocuments-viewer` + capabilities initial state) `[WEB]`.

**Preview generation pipeline (core, in clone)** `[CLONE]`:
- Endpoint: `core/Controller/PreviewController.php` — `GET /core/preview.png?file=&x=&y=&a=&forceIcon=&mode=&mimeFallback=` (line 65), `GET /core/preview` (by path, line 109; also file-id variant), `GET /core/mimeicon` (line 209). The files-app thumbnail endpoint `Api#getThumbnail` (`apps/files/lib/Controller/ApiController.php:107`) is marked `@deprecated 32.0.0 Use the preview endpoint provided by core instead`. A `preview-service-worker.js` is served at `/apps/files/preview-service-worker.js` (`routes.php:100`) to cache previews in the browser.
- Orchestration: `OC\PreviewManager` (`lib/private/PreviewManager.php`) implements `OCP\IPreview` — a registry of mime-regex → provider closures; default providers hard-wired in the import list (AVIF, BMP, CDR, EMF, Font, GIF, HEIC, Illustrator, Image, Imaginary, ImaginaryPDF, JP2, JPEG, Krita, MarkDown, Movie, MovieRemote, MP3, MSOffice2003/2007/Doc, OpenDocument, PDF, Photoshop, PNG, Postscript, SGI, StarOffice, SVG, TGA, TIFF, TXT, WebP, XBitmap); apps can register additional providers (`registerProviderClosure`, lines 116/305/442).
- Generation: `OC\Preview\Generator::getPreview()` (line 77) — cache-first lookup (`PreviewMapper`, `OC\Preview\Db\`), then `generatePreviews()` (line 121) per requested size spec, size calculation with `preview_max_x/y` (default max 4096) and `MAX_NON_IMAGE_PREVIEW_SIZE = 1024` for non-image docs.
- Caching: DB-backed since NC 33 — `core/Migrations/Version33000Date20250819110529.php` creates `previews`, `preview_versions`, `preview_locations`; storage abstraction `lib/private/Preview/Storage/` (`StorageFactory`, `IPreviewStorage`, `PreviewFile`; object-store/appdata variant `lib/private/Files/ObjectStore/AppdataPreviewObjectStoreStorage.php`); `PreviewMigrationService` migrates legacy file-cache previews.
- Notable providers for the parity plan:
  - **Office**: `lib/private/Preview/Office.php` (abstract, `ProviderV2`) shells out to a configured LibreOffice binary: `officeBinary -env:UserInstallation=... --headless --convert-to png --outdir <tmp> <file>` (lines ~50-80). `MSOffice2007` matches `/application\/vnd.openxmlformats-officedocument.*/` (docx/xlsx/pptx + templates), plus `MSOffice2003`, `MSOfficeDoc`, `OpenDocument`, `StarOffice`.
  - **Markdown/text**: `lib/private/Preview/MarkDown.php` — reads the first **3000 bytes**, regex-strips markdown symbols (`**bold**`, `_em_`, `~~strike~~`, links → `text (url)`), joins wrapped lines, renders as a text image via the `TXT` parent. No JS, no network.
  - **PDF**: `PDF.php` (+ `ImaginaryPDF` variant) — rasterizes via Imaginary/PDF renderer.
  - **Richdocuments app** `[WEB]`: registers its own preview providers (`lib/Preview/MSWord.php`, `MSExcel`, `MSPowerPoint`, `OOXML`, `OpenDocument`, `Pdf`, `Rtf`, `EMF`, all extending `Office`) whose `getThumbnail()` POSTs the file to Collabora: `RemoteService::convertFileTo()` → `POST {collaboraUrl}/cool/convert-to/{format}` (`lib/Service/RemoteService.php:85-120`). Availability gated on the `collabora.convert-to.available` capability + `previewGenerationEnabled` config.
- Files app itself ships **no** preview providers (`apps/files/lib/Preview/` does not exist); it consumes core previews and the viewer.

### 1.4 jcloud current state (verified in the jcloud repo)

`[CLONE-jcloud]` `/home/jgtaylor/workspace/my-jcloud`:
- `src/web/files.rs`: `EDIT_MAX_BYTES = 2 MiB` (line 1067), `EDIT_FORM_MAX_BODY = 3*2MiB+64KiB` (FormConfig limit workaround, lines 1078-1090), `edit_form` (line 2116) renders `templates/file_edit.html` (plain `<textarea>`, fetch-based POST, client-side 2 MiB check at template line ~132) or a media page (`media_page`, `/files/thumb`, `/files/details` via `crates/jcloud-media` `media_kind`). `edit_save` (line 2184) full-replacement write through `sync_entry` (ETag refresh like uploads). No ETag/If-Match conflict check on save.
- `src/webdav/handlers.rs:122`: DAV methods = `PROPFIND PUT DELETE MKCOL MOVE COPY OPTIONS HEAD GET` — **no LOCK/UNLOCK**, no `lockdiscovery`/`supportedlock` props; `OPTIONS` advertises them without LOCK (line 312).
- DB (`migrations/0001_init.sql`): `users, app_passwords, login_flow_sessions, ssh_keys, files_metadata, public_shares, user_archives, lifecycle_audit_log` — **no versions table, no locks table**.
- Frontend (`templates/base.html`): Tailwind 4 **browser** CDN, HTMX 2.0.4, Alpine 3.17.6 — no bundler (matches AGENTS.md).
- Auth: `Remote-User/Remote-Email/Remote-Groups` header extraction (`src/auth/extractor.rs`) + Nextcloud Login Flow v2 already implemented.

---

## 2. External pieces (all UNVERIFIED-IN-CLONE unless noted)

### 2.1 Nextcloud Text app (github.com/nextcloud/text)

**Stack** `[WEB]` (repo README + AGENTS.md): Tiptap 3 + ProseMirror + **Yjs** CRDT; Vue frontend; PHP backend (`lib/`); default text editor since NC 17; files are stored as **plain Markdown** on disk ("Files are saved as Markdown, so you can edit them from any other text app too"); mobile apps open the text editor via a direct-editing session.

**Document ↔ file mapping** `[WEB]`:
- `lib/Db/Document.php` (entity: id, contextType, contextId, currentVersion, lastSavedVersion, lastSavedVersionTime, initialVersion, checksum, schemaVersion), `lib/Db/Session.php`, `lib/Db/Step.php` — documents/sessions/yjs-steps live in **SQLite/DB tables**, while the document *content* is the actual user file. `lib/Context/FileContext.php::save()` does `getFile()->putContent($content)` inside `LockService::runInScope()` — i.e. saving writes the Markdown file itself.
- Opening: `FileContextFactory::build($user, 'file', $fileId, $file)`; a `baseVersionEtag` is attached at open time and re-checked on push/sync (`RequireDocumentBaseVersionEtag` middleware, `InvalidDocumentBaseVersionEtagException`, `DocumentSaveConflictException`, `CollisionResolveDialog.vue`) — optimistic-concurrency model, not server-side merge.
- Versioning: `DocumentService::updateDocumentVersionInfo` + `VersionRestoredListener` integrate with the `files_versions` app; a built-in comparison UI exists (`src/comparison/*`, `ViewerVersionComparison.vue`).

**Sync transport — the big surprise: no WebSocket server.** `[WEB]` (fetched files):
- Backend routes (`appinfo/routes.php`): `PUT /apps/text/session/{type}/{id}/create` (returns `{document, session, content, readOnly, lock, canAttachFiles}`), `POST /apps/text/session/{documentId}/push|sync|save|close|mention`, and `/public/session/...` variants for share links. No WS endpoint anywhere in the repo tree.
- `src/services/y-websocket.js`: *"Based on the awesome y-websocket … **Modified to match the needs of an http transport**"* — the y-websocket provider is patched to speak over HTTP.
- `src/services/WebSocketPolyfill.ts` emulates a `WebSocket` object on top of the HTTP `push`/`sync` API; `src/services/PollingBackend.ts` polls `POST .../sync` every **300 ms** (up to 5 s backoff; 5 s when a single editor; longer for read-only users).
- Instant push is optional via the separate **notify_push** app (Rust push server): `src/services/NotifyService.ts` `listen('text_steps', ...)` from `@nextcloud/notify_push`; without it, pure polling.
- `src/apis/sync.ts`: push payload = `{version, steps[], awareness}`; sync response = `{steps[], documentState, version, document, sessions[], readOnly?}`. Steps are base64-encoded Yjs update fragments (`lib/YjsMessage.php` server-side decode helper exists too).
- Concurrency control on save: `DocumentService::autosave()` — minimum autosave delay, serialized per-document by an *internal* `ILockingProvider` lock named `text/save/{documentId}` (`acquireSaveLock`, wait-vs-drop semantics), then `FileContext::save` under the app lock.

**Integration with the files app** `[WEB]`:
- `lib/DirectEditing/TextDirectEditor.php` implements `OCP\DirectEditing\IEditor`: id `text`, name "Nextcloud Text", default mimetypes = `text/markdown, text/plain, application/cmd, application/x-empty, application/javascript, application/json, text/css, text/csv, text/html, text/org, text/x-c*, text/x-java-source, text/x-python, text/x-shellscript, ...`; `isSecure() = false`; `open(IToken)` → `useTokenScope()`, builds a `FileContext`, `ApiService::create()` a session, provides initial state (fileId, mimetype, session JSON, direct-edit token) and renders the `text` template. Registered via `RegisterDirectEditorEventListener`.
- Creator: `TextDocumentCreator` (new empty `.md`).
- Locking: `lib/Service/LockService.php` — `ILockManager::runInScope(new LockContext($file, ILock::TYPE_APP, 'text'))` around edits; `getLockByOthers()` ignores own app locks; `lib/DAV/EditingLockPlugin.php` (a Sabre plugin shipped *by the Text app*) lets the lock-holding user delete/rename/move a file Text has locked, while blocking overwrites that would replace edited content. `lib/Cron/ReleaseAbandonedLocks.php` + `LockCleanupService` release locks when sessions die.
- Viewer: `src/viewer.js` registers a `text` handler (`text-viewer` custom element) for markdown/plain-text mimes via `@nextcloud/viewer/registerHandler`; `LoadViewerListener` adds the init script. So "open a .md in the Files UI" → viewer → Text editor embed (`src/TextEditorEmbed.ts`), *not* the direct-editing URL (that path is for external/direct invocations and mobile).

**What jcloud would need to emulate for Text parity**: session create/push/sync/close endpoints (or a real WS equivalent), document registry keyed to file paths, etag-based conflict detection, per-document save serialization, app-lock semantics. (See synthesis rung C.)

### 2.2 Richdocuments — Collabora Online (github.com/nextcloud/richdocuments)

**Protocol: WOPI** (Web Application Open Platform Interface — the same protocol Microsoft Office Online uses with SharePoint). `[WEB]`

**Server-side endpoints the app must be able to serve** (`lib/Controller/WopiController.php`, `FrontpageRoute` attributes):
- `GET wopi/files/{fileId}` — **CheckFileInfo**. Response includes `BaseFileName`, `OwnerId`, `UserCanWrite` (lock-aware: false when another user holds a `TYPE_USER` lock; see 1.2b), `SupportsRename`, `EnableOwnerTermination`, `SupportsLocks` (only when a lock provider exists), `IsUserLocked`, `UserSettings`/`SharedSettings`, `UserPrivateInfo` (Zotero API key, document-signing cert/key/CA), `ServerPrivateInfo` (e-signature), `WatermarkText`, `TemplateSource`. `[WEB]`
- `GET wopi/files/{fileId}/contents` — **GetFile** (stream the file).
- `POST wopi/files/{fileId}/contents` — **PutFile** (save; writes through the file manager, refreshes etag/versions).
- `POST wopi/files/{fileId}` — **PostFile** with `X-WOPI-Override` header: `LOCK`, `UNLOCK`, `REFRESH_LOCK`, `GET_LOCK`, `RENAME_FILE` (+ `X-WOPI-Lock`, `X-WOPI-RequestedName` headers). Lock ops map onto the `ILockManager` lock provider. `[WEB]`
- `GET/POST/DELETE wopi/settings`, `wopi/settings/upload` — editor settings files; `GET wopi/template/{fileId}` — template fetch.
- Token bootstrap (browser side): `DocumentController` — `POST /apps/richdocuments/token` returns `{urlSrc, token, token_ttl}` (or `{federatedUrl}` for federation); `GET/POST /heartbeat` keeps the WOPI session alive. `TokenManager::generateWopiToken(fileId, shareToken?, editoruid, direct)` persists a `Wopi` row (token types: user/guest/remote-user/remote-guest/initiator/setting-auth) with expiry. `[WEB]`
- `WOPISrc` URL shape (`src/helpers/url.js`): `<callback-base>/index.php/apps/richdocuments/wopi/files/{fileId}`; the UI embeds a Collabora iframe (`src/components/CoolFrame.vue`) with `WOPISrc` + `access_token` params.
- Auth model: **opaque bearer token in the `access_token` query param**, resolved via `WopiMapper::getWopiForToken()` and bound to the exact `{fileId}` (`WOPIMiddleware` also enforces `fileId === wopi.fileId`). Optional hardening: **WOPI proof keys** (`X-WOPI-Proof`/`X-WOPI-ProofOld`/`X-WOPI-TimeStamp`, 20-minute timestamp window, `ProofKeyService`) when the Collabora server advertises a proof key via discovery; plus an IP `wopi_allowlist`. No JWT. `[WEB]`
- Direct editing: `lib/DirectEditing/OfficeDirectEditor.php` implements `IEditor` (`isSecure() = true`); `lib/Controller/DirectViewController.php` serves `GET /apps/richdocuments/direct/{token}` → `DirectEditingViewService::render()` generates a WOPI token and renders the Collabora frame with `{fileId, token, token_ttl, urlsrc}`. `[WEB]`
- Capabilities: default mimes = OOXML doc/xls/ppt + templates; optional mimes include `application/pdf`; `mimetypesSecureView` list for SecureView mode. `[WEB]`
- Previews: see 1.3 — Collabora `/cool/convert-to/{format}`.

**What jcloud must implement for Collabora parity** (minimal WOPI server): a token table (token → user/file/can-write/expiry), `GET /wopi/files/{id}` (CheckFileInfo JSON), `GET/POST /wopi/files/{id}/contents` (file stream in/out through the existing storage layer), `POST /wopi/files/{id}` for LOCK/UNLOCK/REFRESH_LOCK/GET_LOCK (or simply report `SupportsLocks=false` and rely on jcloud locks for PutFile conflict checks — CODE accepts that), a WOPISrc URL builder, and an embed page that iframes the CODE container with `WOPISrc`/`access_token`. The CODE container (coolwsd) is a separate image; jcloud stays a single binary and points at it via config.

### 2.3 Richdocuments — OnlyOffice

OnlyOffice is a **separate connector app** (`ONLYOFFICE/onlyoffice-nextcloud`, app id `onlyoffice`; a Nextcloud/IONOS/Proton fork called "Euro-Office" exists from NC 33+). It does **not** use WOPI — it uses Ascensio's own JSON/JWT-signed API. `[WEB]` (repo tree + fetched controllers):

- Config endpoint: `GET /apps/onlyoffice/api/v1/config/{fileId}` (`EditorApiController::config`) returns the Document Server editor config: `documentServerUrl`, `editorConfig` with `files.docUrl`/`callbackUrl` (pointing back at jcloud), user info, JWT.
- File fetch: `GET /apps/onlyoffice/download?doc={hash}` (`CallbackController::download`, also `/empty`) — the hash embeds file id + action; request must carry a valid JWT (HS256) in a configurable header (`jwtHeader()`, default `Authorization`) signed with the shared **JWT secret** configured on both sides.
- Save/track: `POST /apps/onlyoffice/track` — the Document Server posts status (`TRACKERSTATUS_EDITING`, ready-to-save, `FORCESAVE`, `CORRUPTEDFORCESAVE`, …); on save statuses jcloud downloads the edited file from the `url` in the payload and writes it; JWT verified from body `token` or header.
- Locking: its own DB table (`KeyManager`, `*PREFIX*onlyoffice_keys`: per-file `key`, `lock`, `forcesave` flags) — a parallel lock mechanism, not `ILockManager`. `[WEB]`
- Routes of record: `/new`, `/{fileId}` (editor page), `/s/{shareToken}` (public), `/ajax/save|convert|history|version|restore`, settings endpoints. `[WEB]`

**What jcloud must implement for OnlyOffice parity**: a JWT secret config, a config endpoint emitting signed `documentServerUrl`/`files.url`/`files.callbackUrl`, a JWT-verifying download endpoint, and a track/callback endpoint that stores the saved file; plus a lock/forcesave table if concurrent editing matters. Conceptually simpler than WOPI (no CheckFileInfo/PutFile protocol) but couples jcloud to JWT signing.

---

## 3. File-locking parity for jcloud

**What the dav app implements in-clone** `[CLONE]`: only the *internal* lock plumbing (1.2a/b): `LockPlugin` (PUT-time shared→exclusive protection via `ILockingProvider`), `FakeLockerPlugin` (Finder/OneNote/MiniRedir emulation), `Node/File/Directory` lock bridging to `View::lockFile`, `DBLockingProvider` + `file_locks` table + 5-minute cleanup job. RFC 4918 LOCK/UNLOCK/LOCK-DISCOVERY is **not** in the server repo — it comes from the external `files_lock` app `[WEB]`, which the server merely provides hookpoints for (`ILockManager` registry, `PluginManager` info.xml plugin loading, capability slot).

**Which clients depend on locking**:
- Nextcloud desktop client: shows lock state/badges, refuses to sync over locked files, macOS File Provider creates/deletes server-side locks around office-app edits (files_lock + desktop issues thread). `[WEB]`
- Nextcloud mobile apps: acquire `TYPE_TOKEN`/app locks while editing via direct editing. `[WEB]`
- Office editors (Collabora/OnlyOffice connectors): WOPI LOCK/UNLOCK or forcesave tables; `UserCanWrite` gated on `TYPE_USER` locks. `[WEB]`
- Text app: `TYPE_APP` locks + `EditingLockPlugin` so rename/delete of an edited file is blocked for others. `[WEB]`
- macOS Finder / OneNote / MiniRedir: only need the *fake* Class-2 emulation. `[CLONE]`

**Minimal implementation jcloud needs** (recommended scope, S/M effort):
1. `file_locks` SQLite table: `path/user_owner` (or file id), `token` (opaque random), `scope` (exclusive|shared), `owner_type` (user|app|token), `expires_at`.
2. WebDAV `LOCK`/`UNLOCK` in `src/webdav/handlers.rs` (add to the method list at line 122 and the OPTIONS DAV header at line 312): parse `<lockrequest>`/`<lock>` bodies (or accept the simple form), return `Lock`/`Unlock` response headers with `opc: <token>` + `Expires`/`Timeout`, honor `If`/`If-Match` precondition checks → `412 Precondition Failed` / `423 Locked` (map existing `LockedException`/`FileLocked` errors).
3. PROPFIND: emit `{DAV:}supportedlock` (`<locksupport><exclusive/><shared/></locksupport>`) and `{DAV:}lockdiscovery` for locked resources; optional `nc:lock-owner-editor`/`nc:lock-time` props.
4. Enforce on `PUT`/`DELETE`/`MOVE`/`COPY`: 423 when another owner holds an exclusive lock and the request lacks the matching token; shared locks allow concurrent reads. TTL + cleanup (a periodic task or lazy expiry on read — jcloud already runs background-ish maintenance elsewhere).
5. Optional later: OCS `PUT/DELETE /ocs/v2.php/apps/files/api/v1/lock/{fileId}` and the `files.locking` capability for client discoverability.

This is a self-contained rung: no editor app required, and it immediately improves Nextcloud-desktop behavior and unblocks rungs B/C/D.

---

## 4. Synthesis: prioritized parity ladder for my-jcloud

Context for constraints: single Rust binary (AGENTS.md rule 1 — all assets embedded or served from the binary; CDN acceptable per existing Tailwind/HTMX/Alpine usage but offline-capable is better), HTMX + Alpine + Tailwind with **no bundler**, actix-web 4.23, SQLite, `Remote-User` proxy auth, Login Flow v2 already done. Current editor: 2 MiB textarea (`src/web/files.rs` `edit_form`/`edit_save`), no conflict detection, no locks, no versions table.

### Rung A — Modernize the single-user editor (effort: **S**)
- Replace the bare `<textarea>` with **CodeMirror 6** (ESM via import-map/CDN or an embedded vendored bundle — no bundler needed; `y-codemirror.next` later makes rung B cheap) + live **Markdown preview** (marked or markdown-it + DOMPurify) + syntax highlighting (highlight.js or Shiki, language-sniff by extension/mime). All can be served as embedded static assets to keep the single-binary promise.
- Server-side: raise `EDIT_MAX_BYTES` (the 3× urlencoded body limit scales with it; consider chunked/multipart or base64 if pushing past a few MiB), add **ETag conflict detection** to `edit_save` (`files_metadata.etag` already exists — accept `If-Match` or a hidden-field etag, 412 on mismatch; mirrors Text's `baseVersionEtag` model), optional autosave via HTMX polling (cheap: jcloud already has per-file etags).
- Parity character: **jcloud-web-only polish**. No official-client involvement. Dependencies: none.

### Rung B — WebDAV locking (effort: **M**) — *the keystone rung*
- As specified in section 3. This is the only rung that changes **official-client** behavior (Nextcloud desktop lock badges/sync gating, mobile lock flows, Finder/OneNote via a small fake-lock shim if desired).
- Dependencies: none. Unblocks C and D (editors need `UserCanWrite`/423 semantics), and is independently valuable.
- Parity character: official-client parity (partial — enough for desktop client lock UX; full NC lock features like `nc:` props/OCS lock API are optional extras).

### Rung C — Collaborative text editing (effort: **M–L**)
- **Recommended architecture: embed `yrs`** (the Rust port of Yjs — CRDT docs, update merging, awareness) in the jcloud binary behind a small WebSocket endpoint (actix-web-actors or a dedicated tokio task; actix-web 4 supports WS natively via `actix-web-actors`). This *beats* Nextcloud Text's own design on latency (Text polls HTTP every 300 ms or needs the notify_push sidecar) while staying single-binary.
- Design: `documents` table (doc_id ↔ file path, yjs state or step log, version, etag, schema_version); on open, load file bytes → `YDoc`; WS session = reader/writer bound to an authenticated user (reuse `Remote-User` extraction + Login-Flow app tokens); apply updates, broadcast to other sessions of the same doc; autosave to disk throttled (Text: min-delay + serialized save lock — copy that: one save-at-a-time per doc via an in-memory mutex or the rung-B lock table); bump etag/`files_metadata` on save; 409/`DocumentSaveConflict`-style handling via per-session base etag.
- Client: bundle `yjs` + `y-codemirror.next` (CodeMirror 6 binding) as embedded ESM assets — far smaller than Tiptap/ProseMirror and consistent with the no-bundler constraint. Full Text-app parity (Tiptap 3 + rich markdown extensions) is a bigger lift (L+) and mostly cosmetic; CRDT-collaborative plain markdown is the 90% win.
- Lock integration: an open editing session takes a `TYPE_APP`-style lock (owner "jcloud-editor") so other clients/DAV writers see 423 — exactly Text's `LockService` pattern.
- Alternative considered: sidecar Node `y-websocket`/Hocuspocus service — rejected: breaks single-binary delivery (though it's the pragmatic fallback if embedded yrs proves painful; yrs is mature and used in production Rust stacks).
- Dependencies: A (editor foundation), B (locks for session-vs-DAV exclusion). Parity character: **jcloud-web-only** (NC Text is web-only too; mobile "open in editor" would need the OCS directEditing emulation below — optional, S).

### Rung D — Office document editing (effort: **L**)
- **Collabora path (recommended)**: jcloud implements a minimal WOPI server (section 2.2): token table + `GET/POST /wopi/files/{id}` + `/contents` + lock overrides (or `SupportsLocks=false` + PutFile-time etag check), WOPISrc URL, embed page iframing a self-hosted `collabora/code` container (config: `JCLOUD_COLLABORA_URL`). Effort L because of the protocol surface + embedding + auth glue; all file I/O reuses existing storage/etag/version code.
- **OnlyOffice path**: JWT-signed config + download + track/callback endpoints (section 2.3). Comparable effort (L), different failure modes (JWT secret management, forcesave semantics); pick whichever container the operator prefers — the two are not interchangeable from the client side.
- Lock integration: WOPI LOCK/UNLOCK mapped onto the rung-B lock table (or OnlyOffice's own key/lock table); `UserCanWrite=false` when another user holds the lock (richdocuments `checkFileInfo` pattern).
- Dependencies: B (locks), file-serving endpoints (exist). Independent of C. Parity character: **jcloud-web-only** feature parity with NC Office (the official clients don't render office docs themselves); requires an extra container at deploy time (acceptable: jcloud already integrates with Caddy/Authelia as a multi-service stack).

### Rung E — Previews for office/PDF (effort: **M**, or S if text-only)
- Text/markdown previews: copy the NC `MarkDown` provider trick — first 3 KB, regex-strip markdown, render as text image (or render markdown → HTML → screenshot is overkill; even a styled HTML preview page is fine for jcloud-web). Effort **S**.
- PDF previews: rasterize first page (pdfium-render crate, or reuse an existing converter binary). Effort **S–M**.
- Office previews: shell out to LibreOffice headless (`--convert-to png`, exactly `lib/private/Preview/Office.php`) or, when a Collabora container is deployed (rung D), POST to `/cool/convert-to/png` (richdocuments pattern). Cache results in SQLite (mirror the `previews`/`preview_versions` tables or a single `previews` cache table keyed by file id + size + etag). Effort **M** (the subprocess + cache plumbing), **S** if scoped to "preview when a converter is configured, icon otherwise".
- jcloud already has on-demand media thumbnails (`/files/thumb` via `crates/jcloud-media`) — extend that route family rather than adding a new one. Dependencies: none (can run parallel to B/C); synergizes with D.

### Optional rung F — directEditing OCS emulation for official clients (effort: **S**)
- Implement `GET /ocs/v2.php/apps/files/api/v1/directEditing` (capabilities JSON: editors list with mimetypes) + `POST .../directEditing/open` (returns `{url}` to a jcloud-hosted editor page with a one-time token) + `POST .../openlocaleditor`/`{token}` (the nc:// token flow, 10-minute tokens — trivial port of `OpenLocalEditorController`). This is what makes NC mobile/desktop "open in editor" integrations point at jcloud. Pure jcloud-web surface + tiny token table. Dependencies: C (an editor to open).

### Dependency graph & sequencing

```
B (locks, M) ──────────────┬──► C (yjs collab, M–L) ◄── A (editor UX, S)
                           └──► D (office via Collabora/OnlyOffice, L)
E (previews, M/S)  — independent, can start now
F (directEditing OCS, S)   — after C
```

Recommended order: **B → A → E → C → D → F**. Rationale: B is the only rung with official-client value and it unblocks everything editor-related; A and E are visible wins with no dependencies; C is the highest-leverage jcloud-web feature (and years cheaper than NC's own implementation thanks to embedded yrs); D is the biggest lift and should land once locks and file-serving are solid; F is a cheap final polish for client integrations.

**Official-client parity vs jcloud-web polish, explicitly:**
- Official-client parity: **B** (WebDAV locks — desktop/mobile see and respect them) and partially **F** (directEditing/openlocaleditor OCS APIs). Everything else in NC's editing story (Text, Office, viewer) is server-side web UI that official clients do not replicate — for them, jcloud-web rungs A/C/D/E are pure polish.
- jcloud-web-only polish: **A, C, D, E**.

### Effort summary

| Rung | Scope | Effort | Parity type | Deps |
|---|---|---|---|---|
| A | CodeMirror 6 + md preview + highlighting + etag conflict on save | S | jcloud-web | — |
| B | WebDAV LOCK/UNLOCK/discovery + 423 enforcement + TTL cleanup | M | official-client + web | — |
| C | Embedded yrs WebSocket collab editing (CodeMirror+yjs client) | M–L | jcloud-web | A, B |
| D | WOPI (Collabora) or JWT (OnlyOffice) office editing | L | jcloud-web | B |
| E | Text/PDF/office preview generation + cache | S–M | jcloud-web | — |
| F | directEditing + openlocaleditor OCS emulation | S | official-client | C |

---

## 5. Surprises & notable findings

1. **Nextcloud Text has no WebSocket server.** The y-websocket client is patched ("Modified to match the needs of an http transport") and runs over HTTP POST push/sync with 300 ms polling, optionally accelerated by the separate Rust `notify_push` sidecar app. Embedding `yrs` in the jcloud binary would give *lower* latency than Nextcloud's own editor while staying single-binary. (Verified in text repo tree: `src/services/y-websocket.js`, `WebSocketPolyfill.ts`, `PollingBackend.ts`, `NotifyService.ts`; no WS endpoint in `appinfo/routes.php`.)
2. **The server repo ships zero client-visible WebDAV locking.** `git grep` for the Sabre locks plugin in `apps/` finds only `FakeLockerPlugin` (and its own comment admits "since we do not provide locking we emulate it"). Real LOCK/UNLOCK/lockdiscovery is in the external `files_lock` app; the server only provides the `ILockManager` *registry* (`lib/private/Files/Lock/LockManager.php` has no provider implementation of its own). jcloud's parity plan must therefore treat locking as a first-class self-built feature, not a "what NC already gives us" dependency.
3. **The `file_locks` table is not RFC 4918.** `lock` is an int counter/state (`0`=free/N-shared, `-1`=exclusive), `key` is a 64-char internal path, TTL-based expiry with a 5-minute cron — a transactional upload-safety mechanism, not lock tokens. The token-bearing semantics (owner, `If` header, 423) live in files_lock/Text/richdocuments.
4. **The "openeditor" endpoint doesn't exist in NC 36.** The task's guess (`/apps/files/api/v2/openeditor?`) is obsolete; the live surface is `POST /ocs/v2.php/apps/files/api/v1/directEditing/open` (+ `/create`, `/templates/...`) returning `{url: /apps/files/directEditing/{token}}`, and the separate `openlocaleditor` token flow for the `nc://` desktop protocol.
5. **The viewer app is a deprecation shim.** `apps/viewer/src/legacy.ts` says `REMOVED_IN = 39`; the real viewer is the `@nextcloud/viewer` npm package with a `registerHandler` API whose *default* handlers cover only images/video/audio/sheet music — markdown, office and PDF views are all app-registered handlers (custom elements). Any jcloud "viewer" should think in terms of per-mime handlers, not a monolithic viewer.
6. **Richdocuments WOPI auth is an opaque token in a query param, not JWT** — with optional WOPI proof keys (`X-WOPI-Proof`, 20-min timestamp window) and an IP allowlist as hardening. OnlyOffice is the JWT one. Two different auth models for the "same" feature — jcloud should pick one container and implement exactly its model.
7. **Office previews are just LibreOffice headless.** `lib/private/Preview/Office.php` shells `--headless --convert-to png`; richdocuments' alternative POSTs to Collabora `/cool/convert-to/{format}`. No exotic pipeline — jcloud can match this with a subprocess or its future Collabora container.
8. **Text's conflict model is optimistic etag + collision dialog**, with saves serialized by an internal lock (`text/save/{docId}`) and a minimum autosave delay — a directly portable design for jcloud's `edit_save` even before rungs B/C exist.
9. **jcloud's WebDAV surface currently omits LOCK/UNLOCK entirely** (`src/webdav/handlers.rs:122`) and its OPTIONS advertisement (line 312) doesn't list them either — adding them is a small, well-scoped change that unlocks the whole ladder above.
10. **Text's default-open mime list is huge** (27 mimes incl. `application/json`, `text/csv`, shell scripts, C/Java/Python sources) — NC treats "open in Text" as a general-purpose code/config editor, not just markdown. If jcloud wants that UX, mime gating should be config-driven, like `TextDirectEditor::getMimetypes()`.