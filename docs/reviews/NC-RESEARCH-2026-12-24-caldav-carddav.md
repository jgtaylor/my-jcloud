# Nextcloud CalDAV & CardDAV — Findings for a Rust Re-implementation

Clone root: `/home/jgtaylor/.hermes/profiles/rust-debian-packager/cache/scratch/research/nc-server`
Version: Nextcloud `$OC_Version = [36, 0, 0, 5]` (`version.php`), i.e. **36.0.0 dev**; `apps/dav/appinfo/info.xml:13` → dav app **3.0.0-dev.3**.
All paths below are relative to that clone root. Line citations were verified against the checkout unless marked otherwise.

> **Methodology caveat:** this clone does **not vendor its composer dependencies** — there is no `vendor/`, `3rdparty/` is empty, and `lib/composer/composer/installed.json` is a 70-byte stub with zero `sabre` matches. `sabre/dav`, `sabre/vobject`, `sabre/http` etc. are therefore *not* readable here. Anything that lives purely inside Sabre (REPORT request classes, VObject reader, `Sabre\CalDAV\CalendarObject` internals) is cited via Nextcloud's usage of it and marked **UNVERIFIED (sabre-side)**. Everything else below is read directly from Nextcloud code.

---

## 1. Where CalDAV/CardDAV live and how the server is assembled

### 1.1 App layout

All DAV functionality lives in a single bundled app: `apps/dav/`. There are **no** `calendar` or `contacts` web-UI apps in this repo (see §4). Key directories under `apps/dav/lib/`:

- `CalDAV/` — the entire CalDAV backend: `CalDavBackend.php` (~3 800 lines, the DB-backed DAV backend), `Plugin.php`, `Calendar.php`, `CalendarHome.php`, `CalendarRoot.php`, `CalendarObject.php`, `CalendarProvider.php`, `CalendarManager.php`, `PublicCalendar*.php`, `SharingPlugin.php`, `Outbox.php`, `SyncService.php`, `TipBroker.php`, `Search/`, `Schedule/`, `Trashbin/`, `Subscriptions`-related (`CachedSubscription*.php`), `Federation/`, `Reminder/`, `ResourceBooking/`, `BirthdayCalendar/`, `ICSExportPlugin/`, `Publishing/`, `Import/`, `Export/`, `Integration/`, `InvitationResponse/`, `AppCalendar/`, `FreeBusy/`, `Principal/`, `Proxy/`.
- `CardDAV/` — `CardDavBackend.php`, `Plugin.php`, `AddressBook.php`, `AddressBookRoot.php`, `Card.php`, `ContactsManager.php`, `MultiGetExportPlugin.php`, `HasPhotoPlugin.php`, `ImageExportPlugin.php`, `SyncService.php`, `Search/`, `Sharing/`, `Xml/Groups`, `Import/`, `Converter/`, `PhotoCache.php`.
- `Connector/Sabre/` — Nextcloud's Sabre glue: `Server.php` (subclass), `DavAclPlugin.php` (ACL/sharing), `Node.php`, `FilesPlugin.php`, `Principal.php` (user principal backend), plus ~40 other plugins (auth, chunked upload, quota, tags, comments, avatars, Apple quirks, rate limiting, maintenance mode, …).
- `DAV/` — `Sharing/` (generic calendar/addressbook sharing over `dav_shares`), `RemoteUserPrincipalBackend.php`, `SystemPrincipalBackend.php`, `GroupPrincipalBackend.php`, `CustomPropertiesBackend.php`.
- `Db/` — entity mappers only (`PropertyMapper.php:21` → table `properties`, etc.). **There is no ORM layer over calendars/cards** — all SQL is hand-written query-builder code in the two backends.
- `Migration/` — schema migrations (`Version1004Date20170825134824.php` is the big one that creates every DAV table; see §2).
- `Controller/` — OCS/REST controllers: `UpcomingEventsController.php`, `InvitationResponseController.php`, `CalendarExportController.php`, `CalendarImportController.php`, `ContactsImportController.php`, `FederatedCalendarController.php`, `OutOfOfficeController.php`, `BirthdayCalendarController.php`, `DirectController.php`.
- `ServerFactory.php:15` — tiny factory that builds two standalone `InvitationResponseServer` instances (`createInviationResponseServer`, `createAttendeeAvailabilityServer`); **not** the main server factory. The main DAV server is constructed directly in `apps/dav/appinfo/v2/remote.php` (`$server = new Server($request, $baseuri); $server->exec();`).

### 1.2 Entry points / URI space

`remote.php:82-92` (`resolveService`) maps URL prefixes to scripts:

| Prefix | Script |
|---|---|
| `webdav`, `files` | `dav/appinfo/v1/webdav.php` |
| `dav` | `dav/appinfo/v2/remote.php` (main DAV endpoint) |
| `caldav`, `calendar` | `dav/appinfo/v1/caldav.php` (legacy alias) |
| `carddav`, `contacts` | `dav/appinfo/v1/carddav.php` (legacy alias) |
| `direct` | `dav/appinfo/v2/direct.php` |

So the canonical DAV base URI is **`/remote.php/dav/…`**. `public.php` serves the same tree for unauthenticated public-link access (public calendars via `dav_shares.publicuri`).

The tree itself is assembled in `apps/dav/lib/RootCollection.php` (`SimpleCollection` subclass, `:56`; constructor builds `parent::__construct('root', $children)` at `:197-231`). Top-level children (`:197-230`):

- `principals` → simple collection of `principals/users`, `principals/groups`, `principals/system`, `principals/calendar-resources`, `principals/calendar-rooms`, `principals/remote-users` (`:94-102`, backed by `Collection` (`CalDAV/Principal/Collection.php`), `Connector/Sabre/Principal.php`, `DAV/GroupPrincipalBackend.php`, `DAV/SystemPrincipalBackend.php`, `CalDAV/ResourceBooking/ResourcePrincipalBackend.php`, `…/RoomPrincipalBackend.php`, `DAV/RemoteUserPrincipalBackend.php:18` (`PRINCIPAL_PREFIX = 'principals/remote-users'`)).
- `files` (files DAV), `calendars` (user calendar roots), `remote-calendars` (federated), `system-calendars` (resource + room roots), `public-calendars`, `addressbooks`, system-tag collections, comments, upload (chunked upload scratch), avatars, `provisioning` (Apple).

Calendar/addressbook home resolution:

- `CalDAV/Plugin.php:11-38` — `class Plugin extends \Sabre\CalDAV\Plugin`; `SYSTEM_CALENDAR_ROOT = 'system-calendars'` (`:12`); `getCalendarHomeForPrincipal()` (`:25`) maps `principals/users/<id>` → `calendars/<id>`, `principals/calendar-resources/<id>` → `system-calendars/calendar-resources/<id>`, `principals/calendar-rooms/<id>` → `system-calendars/calendar-rooms/<id>`. (`CALENDAR_ROOT` itself is the inherited Sabre constant = `calendars`; the value is **UNVERIFIED (sabre-side)** but NC code paths assume it.)
- `CardDAV/Plugin.php:18` — `class Plugin extends \Sabre\CardDAV\Plugin`; `getAddressbookHomeForPrincipal()` (`:32`) maps `principals/users` → `addressbooks/users/<id>`, `principals/groups` → `addressbooks/groups/<id>`, `principals/system` → `addressbooks/system/<id>`.
- `CalDAV/CalendarRoot.php:60-68` — `getName()` returns `calendar-resources`/`calendar-rooms` for those prefixes, `remote-calendars` for remote users, else the inherited `calendars`.
- `CardDAV/AddressBookRoot.php:15,45-58` — extends `\Sabre\CardDAV\AddressBookRoot`; `getChildForPrincipal()` → `UserAddressBooks`; `getName()` returns the second path component (i.e. `users`, `system`).
- `CalDAV/PublicCalendarRoot.php:41-56` — `getChild($name)` → `PublicCalendar` via `CalDavBackend::getPublicCalendar($name)` (`CalDavBackend.php:586`, looks up `dav_shares.publicuri` at `:595-602`); gated by `core shareapi_allow_links`; `getChildren()` returns `[]` (public calendars are not listable).

Resulting URI space (verified via code paths above):

```
/remote.php/dav/principals/users/<uid>          (and /groups/, /system/, /calendar-resources/, /calendar-rooms/, /remote-users/)
/remote.php/dav/calendars/<user>/<calendar>.ics
/remote.php/dav/calendars/<user>/inbox|outbox   (CalendarHome.php:105-106)
/remote.php/dav/system-calendars/calendar-resources/<id>/...
/remote.php/dav/system-calendars/calendar-rooms/<id>/...
/remote.php/dav/public-calendars/<public-uri>
/remote.php/dav/addressbooks/users/<user>/<book>.vcf
/remote.php/dav/addressbooks/groups/<gid>/...
/remote.php/dav/addressbooks/system/<...>
```

### 1.3 Server bootstrap and plugin wiring (`apps/dav/lib/Server.php`)

`OCA\DAV\Server` wraps `OCA\DAV\Connector\Sabre\Server` (itself `extends \Sabre\DAV\Server`, `Connector/Sabre/Server.php:27`; sets `$exposeVersion = false`, `enablePropfindDepthInfinity = true`, tracks per-plugin query counts, excludes `PropFindPreloadNotifyPlugin`) over a `CachingTree(RootCollection)`.

Registration order (verified line numbers in `Server.php`):

- `:196-198` `ExceptionLoggerPlugin('webdav')`, `LockPlugin`
- `:199` **`\Sabre\DAV\Sync\Plugin()`** — the generic sync-collection REPORT handler (sabre-side; drives `ICalendar::getChanges` / `IAddressBook::getChanges`)
- `:202-207` **`DavAclPlugin(restrictPublicPrincipal: true)`** with `principalCollectionSet = ['principals/users','principals/groups','principals/calendar-resources','principals/calendar-rooms']`
- `:211-234` calendar subtree plugins (only when the request targets `calendars|public-calendars|system-calendars|principals`):
  - `:214` `\OCA\DAV\CalDAV\Plugin()` (home resolution + report wiring)
  - `:215` `ICSExportPlugin`
  - `:216` `\OCA\DAV\CalDAV\Schedule\Plugin()` (iTIP scheduling; ctor takes `IConfig`, `LoggerInterface`, `DefaultCalendarValidator`)
  - `:218` `Trashbin\Plugin`
  - `:221` `\Sabre\CalDAV\Subscriptions\Plugin()` (webcal subscriptions)
  - `:225` `SharingPlugin` (calendar sharing UI hints)
  - `:226` `PublishPlugin` (calendarserver publish)
  - rate-limiting + `CalDavValidatePlugin` (input validation)
- `:238-242` addressbook plugins: `\OCA\DAV\CardDAV\Plugin()`, `VCFExportPlugin`, `MultiGetExportPlugin`, `HasPhotoPlugin`, `ImageExportPlugin`
- `:296` `SearchDAV\DAV\SearchPlugin` (lazy backend) — the generic DAV search REPORT
- `:361-372` `IMipPlugin` — **only when app config `sendInvitations` is true** (`ConfigLexicon.php:27`), wired with `IMailer`, `IMipService`, `IEmailValidator`, `IAccountManager`, …
- `:375` `\OCA\DAV\CalDAV\Search\SearchPlugin` — the Nextcloud-specific `nc-calendar-search` REPORT (see §3.5)
- Files-side plugins (`FilesPlugin`, `ChecksumUpdatePlugin`, `QuotaPlugin`, `TagsPlugin`, `SharesPlugin`, `CommentPropertiesPlugin`, `BulkUploadPlugin`, …) registered for the `files/` subtree.

Auth: session auth (cookie, for the web UI) + `BearerAuth` + basic auth via Sabre's auth plugins; `TokenScopePlugin` restricts tokens by scope; `Connector/Sabre/Auth.php` bridges NC user sessions. (Details in `Connector/Sabre/` — not re-verified line-by-line here.)

### 1.4 What comes from Sabre vs. Nextcloud

**From `sabre/dav` (vendor, not in clone → UNVERIFIED internals, confirmed via NC usage):**
- `Sabre\DAV\Server` — HTTP method dispatch, tree walking, PROPFIND/REPORT machinery, `Sabre\DAV\Sync\Plugin` (sync-collection), `Sabre\DAV\LockPlugin`, XML request/response classes.
- `Sabre\DAVACL\Plugin` — principals/ACL core (`DavAclPlugin.php:37` extends it; imports `Sabre\DAVACL\IACL`, `IPrincipal` at `:24-25`).
- `Sabre\CalDAV\Plugin`, `Sabre\CalDAV\Calendar`, `CalendarHome`, `CalendarObject`, `Sabre\CalDAV\Xml\Request\CalendarQueryReport`, `…CalendarMultiGetReport`, `Sabre\CalDAV\Schedule\{Plugin,Inbox,Outbox,TipBroker}`, `Sabre\CalDAV\Subscriptions\Plugin`, `Sabre\CalDAV\Backend\SchedulingSupport/SyncSupport/SubscriptionSupport`.
- `Sabre\CardDAV\Plugin`, `AddressBook`, `AddressBookRoot`, `Sabre\CardDAV\Xml\Request\{AddressBookQueryReport,AddressBookMultiGetReport}`, `Sabre\CardDAV\VCFExportPlugin`.
- `Sabre\VObject` — the iCalendar/vCard object model (`Reader::read` at `CalDavBackend.php:3472`), including `Sabre\VObject\FreeBusyGenerator` (`CalDAV/FreeBusy/FreeBusyGenerator.php:17` extends it).

**Nextcloud's own code (all citable in the clone):**
- The DB-backed implementations: `CalDavBackend.php:115` — `class CalDavBackend extends AbstractBackend implements SyncSupport, SubscriptionSupport, SchedulingSupport`; `CardDavBackend.php` likewise. These own every SQL statement.
- Node subclasses that adapt Sabre nodes to NC semantics: `Calendar.php:34` (`extends \Sabre\CalDAV\Calendar implements IRestorable, IShareable, IMoveTarget`), `CalendarObject.php:16`, `CalendarHome.php:34`, `Outbox.php:22` (`extends \Sabre\CalDAV\Schedule\Outbox`), `AddressBook.php`, `Card.php`, `PublicCalendar.php:13` (`extends Calendar`).
- ACL/sharing semantics: `Connector/Sabre/DavAclPlugin.php`, `DAV/Sharing/*`, per-node `getACL()` overrides.
- Everything scheduling beyond iTIP message routing: `CalDAV/Schedule/IMipService.php` (invitation tokens), `Controller/InvitationResponseController.php`, `CalDAV/Schedule/Plugin.php::isAvailableAtTime` free-busy logic.
- Principal backends for NC's user/group/group-member model, federation (`principals/remote-users`), resources/rooms.
- Search index (`calendarobjects_props`, `cards_properties`, `nc-calendar-search` REPORT), reminders, trashbin, import/export, OCS controllers, capabilities.

**Design takeaway for my-jcloud:** Nextcloud's split is "Sabre = DAV protocol engine + object model; NC = storage backend + ACL + integrations". A Rust re-implementation without a Sabre equivalent must hand-roll the protocol engine (method dispatch, PROPFIND/REPORT XML, ETag/If headers, lock handling) and keep the clean backend/node separation — which actually matches my-jcloud's existing custom-WebDAV approach (AGENTS.md: "Custom Actix handlers (no `dav-server` dependency)").

---

## 2. Data model & database schema

All tables are created/migrated in `apps/dav/lib/Migration/` (Doctrine DBAL schema wrappers). Column definitions verified below.

### 2.1 Calendar side

**`calendars`** — `Version1004Date20170825134824.php:187-232`:
`id` (bigint autoincrement unsigned, PK), `principaluri` (string 255), `displayname` (255), `uri` (255), `synctoken` (integer unsigned, **default 1**), `description` (255), `calendarorder` (int unsigned default 0), `calendarcolor`, `timezone` (text), `components` (string 64), `transparent` (smallint default 0). Unique index `calendars_index(principaluri, uri)`. `calendartype` was added later for the CalDAV "calendar collection type" concept (birthdays etc.): `Version1006Date20180628111625.php`.

**`calendarchanges`** — `Version1004Date20170825134824.php:246-266`:
`id`, `uri` (255), `synctoken` (int unsigned default 1), `calendarid` (int), `operation` (smallint 1 byte), index `calendarid_synctoken`. `calendartype` + index `calid_type_synctoken` added in `Version1006Date20180628111625.php:32,40`. `created_at` added later (used by `PruneOutdatedSyncTokensJob`; see `addChanges` inserting `created_at` at `CalDavBackend.php:3387`).

**`calendarobjects`** — `Version1004Date20170825134824.php:127-186` + later migrations:
`id`, `calendardata` (blob — the **entire serialized .ics**), `uri` (255), `calendarid` (int), `lastmodified` (int unsigned), `etag` (string 32), `size` (bigint unsigned), `componenttype` (string 8 — `VEVENT`/`VTODO`/`VJOURNAL`/`VCALENDAR`), `firstoccurence`/`lastoccurence` (bigint unsigned — denormalized time-range bounds for time-range queries), `uid` (string 255), `classification` (int default 0).
Later: `calendartype` (`Version1006Date20180628111625.php:45`), unique indexes `calobjects_index(calendarid, calendartype, uri)` (`:53`) and **`calobjects_by_uid_index(calendarid, calendartype, uid)`** (`:54`), `deleted_at` for trashbin (`Version1018Date20210312100735.php:43`), and `firstoccurence`/`lastoccurence` widened to signed in `Version3000Date20261214000000.php` (to support dates before 1970 / far-future recurrence).

**`calendarobjects_props`** — `Version1004Date20170825134824.php:411-437`:
`id`, `calendarid`, `objectid`, `name` (64), `parameter` (64), `value` (255); indexes on `objectid`, `name`, `value`; `calendartype` added in `Version1006Date20180628111625.php:59`. This is a **denormalized property index** kept in sync by `CalDavBackend::updateProperties()` (`CalDavBackend.php:3778`), populated from a whitelist `INDEXED_PROPERTIES` (`CalDavBackend.php:189-197`: `CATEGORIES, COMMENT, DESCRIPTION, LOCATION, RESOURCES, STATUS, SUMMARY, ATTENDEE, …` — kept in sync with `OCP\Calendar\ICalendarQuery::SEARCH_PROPERTY_*`, `lib/public/Calendar/ICalendarQuery.php:23-58`). Feeds search (§3.5).

**`calendarsubscriptions`** — `Version1004Date20170825134824.php:275-330`:
`id`, `uri`, `principaluri`, `source` (the webcal URL), `displayname`, `refreshrate`, `calendarorder`, `calendarcolor`, `striptodos`, `stripalarms`, `stripattachments` (each smallint), `lastmodified`; unique `calsub_index(principaluri, uri)`. Subscribed calendars are stored as rows here and served through `CachedSubscription*.php`; sync changes for subscriptions also flow through `calendarchanges` (the backend switches the changes table by `calendartype`: `addChanges`/`getChangesForCalendar` use `'calendars'` vs `'calendarsubscriptions'` — `CalDavBackend.php:3374,2917`).

**`schedulingobjects`** — `Version1004Date20170825134824.php:336-370`:
`id`, `principaluri`, `calendardata` (blob — serialized iTIP message), `uri`, `lastmodified`, `etag` (32), `size`; indexes on `principaluri` and `lastmodified`. These are the per-principal **inbox/outbox message store** (backend methods `getSchedulingObject` `:3227`, `getSchedulingObjects` `:3262`, `createSchedulingObject` `:3348`).

**`calendar_invitations`** — `Version1006Date20180619154313.php:32-70`:
`id`, `uid` (255), `recurrenceid` (255, nullable), `attendee` (255), `organizer` (255), `sequence` (bigint unsigned), **`token` (string 60, indexed `calendar_invitation_tokens`)**, `expiration` (bigint unsigned). One row per (event, attendee) invitation sent by mail; the token is the secret in the accept/decline URLs (§3.6).

**`calendar_reminders`** — `Version1012Date20190808122342.php:37-105`:
`id`, `calendar_id`, `object_id`, `is_recurring`, `uid`, `recurrence_id`, `is_recurrence_exception`, `event_hash` (255), `alarm_hash` (255), `type`, `is_relative`, `notification_date` (bigint unsigned), `is_repeat_based`; indexes `calendar_reminder_objid(object_id)` and `calendar_reminder_uidrec(uid, recurrence_id)`. Consumed by `EventReminderJob` + `Reminder/` services; `{http://nextcloud.com/ns}disable-alarm-notifications` per-calendar opt-out lives in the `properties` table (`CalDAV/CalendarProvider.php:25-33` USER_PROPERTIES).

**`dav_shares`** — `Version1004Date20170825134824.php:448-479` + `Version1034Date20250605132605.php`:
`id`, `principaluri` (255 — the sharee), `type` (255 — `'calendar'`/`'addressbook'`), `access` (smallint), `resourceid` (int), `publicuri` (255), plus **`token` (added `Version1034Date20250605132605.php:22,31-32`** for federated sharing via `SharingMapper::shareWithToken` `DAV/Sharing/SharingMapper.php:87`). Unique index `dav_shares_index(principaluri, resourceid, type, publicuri)` (`:476`), indexes on `(resourceid,type)` and `(resourceid,access)`.
Access codes (constants in `DAV/Sharing/Backend.php:27-32` and `CalDavBackend.php:143`): `1=ACCESS_OWNER`, `2=ACCESS_READ_WRITE`, `3=ACCESS_READ`, **`4=ACCESS_PUBLIC`** (`CalDavBackend.php:143` — public link shares), `5=ACCESS_UNSHARED` (a tombstone row meaning "unshared with this principal", filtered out of share lists, e.g. `CalDavBackend.php:411,1396`, `Command/ClearCalendarUnshares.php:69`).

**`properties`** (generic custom-DAV-properties store, `DAV/CustomPropertiesBackend.php` + `Db/PropertyMapper.php:21`): per-principal/per-resource custom properties (calendar order/color, `disable-alarm-notifications`, etc.).

### 2.2 Contact side

**`addressbooks`** — `Version1004Date20170825134824.php:28-59`:
`id`, `principaluri` (255), `displayname` (255), `uri` (255), `description` (255), `synctoken` (int unsigned **default 1**); unique `addressbook_index(principaluri, uri)`.

**`cards`** — `Version1004Date20170825134824.php:62-96` + `Version1008Date20181030113700.php:32`:
`id`, `addressbookid` (int), `carddata` (blob — full serialized vCard), `uri` (255), `lastmodified` (bigint unsigned), `etag` (string 32), `size` (bigint unsigned), **`uid` (string 255, added later)** — used for RFC 6352 no-uid-conflict (`getCardByUid` `CardDavBackend.php:600`, `UidConflict::forAddressBook`).

**`addressbookchanges`** — `Version1004Date20170825134824.php:98-125`:
`id`, `uri` (255), `synctoken` (int unsigned default 1), `addressbookid` (int), `operation` (smallint); index `addressbookid_synctoken`.

**`cards_properties`** — `Version1004Date20170825134824.php:373-409`:
`id`, `addressbookid`, `cardid`, `name` (64), `value` (255), `preferred` (int default 1); indexes on `cardid`, `name`, `value`. Denormalized contact-search index (`CardDavBackend::updateProperties`, `search`/`searchPrincipalUri` `:1233,1248`).

### 2.3 UID / revision / schedule-tag semantics

- **UID**: `calendarobjects.uid` + unique index `(calendarid, calendartype, uid)` enforce RFC 4791 §5.3.1.1 "no-uid-conflict": creating an object whose UID already exists in the target calendar throws `UidConflict::forCalendar` → **HTTP 409** (`CalDavBackend.php:1577,1743`; `Exception/UidConflict.php:25,36` — "RFC 4791 CALDAV:no-uid-conflict", carries the existing object's href). Cards do the same via RFC 6352 (`CardDavBackend::createCard` → `UidConflict::forAddressBook`, `:698-710`; UID extracted from card data by `getUID` `:1725`). Cross-calendar UID lookup exists for scheduling: `getCalendarObjectByUID` (`CalDavBackend.php:2711`).
- **Revision**: there is **no `revision` column** in NC 36 (verified: zero hits for `revision` in `apps/dav/lib`). The ownCloud-era revision integer was dropped; the **object ETag plays that role**: `etag = md5(<raw serialized data>)`, computed at write time and stored in `calendarobjects.etag`/`cards.etag` (`CalDavBackend::getDenormalizedData` `:3464-3468`; `CardDavBackend::createCard` `:699`, `updateCard` `:768`). Conditional requests (`If`/ETag) are handled by Sabre's layer against that stored value.
- **schedule-tag**: no NC code references a `schedule-tag` property (grep: zero hits). It is a Sabre/CalendarServer-era concept; in NC the client-visible change signal for objects is the ETag, and for collections the sync properties below. **UNVERIFIED (sabre-side)** whether `Sabre\CalDAV\CalendarObject` exposes a schedule-tag; my-jcloud can safely treat ETag as the only per-object revision token.

### 2.4 ETag computation & storage (verified)

- Object ETag = `md5(calendardata)` / `md5(carddata)`; stored in the `etag` column; returned to clients **quoted** (`return '"' . $etag . '"';` — `CardDavBackend.php:731`). `Connector/Sabre/Node.php:199 getETag()` and `CopyEtagHeaderPlugin.php:70` serve files; calendar/card objects use the DB value via Sabre's `ICalendarObject`/`ICard` interfaces.
- Collection-level change signal: `CalDavBackend.php:372-373` exposes on every calendar row
  - `{http://calendarserver.org/ns/}getctag` = `'http://sabre.io/ns/sync/' . (synctoken ?: '0')`
  - `{http://sabredav.org/ns}sync-token` = `synctoken ?: '0'`
  (`{DAV:}getctag` on collections is Sabre-side — UNVERIFIED.)
- `synctoken` on `calendars`/`addressbooks` is a **monotonic per-collection counter**: every write inserts change rows stamped with the *current* token and then increments the collection's token by 1 (`addChanges` `CalDavBackend.php:3372-3400`; `addChange` `CardDavBackend.php:1118`).

---

## 3. Sync protocols & REPORT support

### 3.1 SYNC-COLLECTION (RFC 6578) — supported

- Handler: `\Sabre\DAV\Sync\Plugin`, registered unconditionally at `Server.php:199`. It dispatches `sync-collection` REPORTs to collections implementing `getChanges`.
- Calendar path: `CalDAV/Calendar.php:410-416 getChanges()` → delegates to parent (Sabre) → `CalDavBackend::getChangesForCalendar` (`:2916`). Notable NC behavior: **initial sync with a `limit` throws `UnsupportedLimitOnInitialSyncException`** (`Calendar.php:411-413`; `Exception/UnsupportedLimitOnInitialSyncException.php`).
- Addressbook path: `CardDAV/AddressBook.php:255-258 getChanges()` → `CardDavBackend::getChangesForAddressBook` (`:963`).
- **Sync-token semantics (verified, both backends):**
  - `getChangesForCalendar` (`CalDavBackend.php:2916-2990`): reads current `synctoken`; if the client token is **non-numeric → initial sync**: returns *all* object URIs as `added`. Otherwise selects `uri, MAX(operation)` from `calendarchanges` where `synctoken >= clientToken AND synctoken < currentToken`, grouped by uri (latest operation wins).
  - Operation codes: **1 = added, 2 = modified, 3 = deleted** (docblock `CalDavBackend.php:3368`; mapping switch `CardDavBackend.php:1052-1066`).
  - **Truncation contract** (`CardDavBackend.php:1068-1080`, verbatim comment): the collection's `synctoken` is always `max(changes.synctoken)+1`; for truncated responses the server must return the *highest returned* token so the client can resume; for non-truncated responses it must return the *current* token, "otherwise the client will always think it is one change behind". Code: `if ($rowCount === $limit && $highestSyncToken < $currentToken) { syncToken = highestSyncToken; result_truncated = true; }`.
  - Limit: `carddav_sync_request_truncation` system config, default **2500** (`CardDavBackend.php:964`).
  - **Paginated initial sync for cards**: NC invents a continuation token `init_<lastCardId>_<initialSyncToken>` (`CardDavBackend.php:988-1005`) — clients that pass it resume listing from `cards.id > lastID`; when the page fills, the token is re-issued, otherwise the real initial token is returned with `result_truncated=false`.
- Token pruning: `PruneOutdatedSyncTokensJob` (registered `apps/dav/appinfo/info.xml:32`) deletes old `calendarchanges`/`addressbookchanges` rows; `created_at` column supports it.

### 3.2 calendar-query REPORT (time-range filters)

- Report class `Sabre\CalDAV\Xml\Request\CalendarQueryReport` (sabre-side) → `ICalendar::calendarQuery` → NC override `CalDAV/Calendar.php:344` → `CalDavBackend::calendarQuery` (`:1991-2060+`).
- Verified SQL strategy (`:1991-2040`): selects `id, uri, uid, lastmodified, etag, calendarid, size, calendardata, componenttype, classification, deleted_at` from `calendarobjects` filtered by `calendarid`, `calendartype`, `deleted_at IS NULL`; component filter → `componenttype = <VEVENT|…>`; **time-range → `lastoccurence > start AND firstoccurence < end`** using the denormalized bounds; `$requirePostFilter` decides whether remaining prop/comp filters must be evaluated in PHP after the SQL fetch (pure time-range-only queries skip post-filtering — the "100% accurate" fast path at `:2010-2017`).
- Same entry point is reused internally for scheduling availability (`Schedule/Plugin.php:600-610` builds a VEVENT time-range query programmatically) and for the `nc-calendar-search` REPORT.

### 3.3 calendar-multiget

- Report class `Sabre\CalDAV\Xml\Request\CalendarMultiGetReport` (sabre-side) → `ICalendar::getMultipleChildren(array $paths)` → NC `CalDAV/Calendar.php:317-328` → `CalDavBackend::getMultipleCalendarObjects` (`:1480`). Private-classification objects are skipped when the calendar is shared (`:321-323`); each returned object gets `acl = getChildACL()`.
- ACL filtering of multiget hrefs happens in `DavAclPlugin::beforeReport` (`Connector/Sabre/DavAclPlugin.php:258-283`): for every href in `CalendarMultiGetReport`/`AddressBookMultiGetReport`, if it sits under a collection the current principal cannot read, the href is replaced with a synthesized NotFound (`hideUnreadablePath`), so unreadable objects vanish from the response instead of 403-ing the whole report.

### 3.4 addressbook-query / addressbook-multiget

- `addressbook-query`: NC **overrides** the Sabre handler: `CardDAV/Plugin.php:73-140 addressbookQueryReport()`. Verified behavior: Depth-0 → single `ICard` node (else `ReportNotSupported`); otherwise iterates children, filters **in PHP** via `validateFilters($node->get(), $report->filters, $report->test)` (inherited from `Sabre\CardDAV\Plugin`, sabre-side), honors `$report->limit`, negotiates vCard version per node (`getVersion()`), appends `; version=` to the content type, converts vCard via `convertVCard`, and finally applies the `Prefer` header (`$this->server->getHTTPPrefer()`, `:139-140`) — i.e. the response can be reduced to brief/multistatus-minimal form. No SQL pushdown: filtering is per-card in memory (contrast with calendar-query's SQL time-range path).
- `addressbook-multiget`: `Sabre\CardDAV\Xml\Request\AddressBookMultiGetReport` → `AddressBook::getMultipleChildren` (`CardDAV/AddressBook.php:184-194`) → `CardDavBackend::getMultipleCards` (`:637`).
- Export variants: `MultiGetExportPlugin` (`Server.php:240`) and `ICSExportPlugin` (`:215`), `VCFExportPlugin` (`:239`, sabre-side).

### 3.5 Search REPORTs

- Generic DAV search: `SearchDAV\DAV\SearchPlugin` (`Server.php:296`).
- NC-specific: `CalDAV/Search/SearchPlugin.php` — REPORT name **`{http://nextcloud.com/ns}calendar-search`** (`:37,50`), element map registered at `:69`, `report` listener at `:67,81-84` sets `transactionType = 'report-nc-calendar-search'`. Backed by `INDEXED_PROPERTIES`/`calendarobjects_props` (§2.1) and `ICalendarQuery` (`lib/public/Calendar/IManager.php:134 searchForPrincipal`). Contact search similarly via `cards_properties` (`CardDavBackend::search` `:1233`).
- `BuildCalendarSearchIndex` repair step exists (`apps/dav/lib/Migration/BuildCalendarSearchIndex.php`).

### 3.6 iTIP scheduling (RFC 6638 / RFC 6047)

Verified architecture:

- **Protocol plugin**: `CalDAV/Schedule/Plugin.php` (`extends \Sabre\CalDAV\Schedule\Plugin`, registered `Server.php:216`). Hooks: `calendarObjectChange` (`:165`) fires when a calendar object with attendees is written; `scheduleLocalDelivery(ITip\Message)` (`:256`) delivers locally (writes into recipients' inboxes); inbox/outbox collections are Sabre's (`CalendarHome.php:105-106` add `Inbox` + NC's `Outbox`).
- **Outbox ACL** (`CalDAV/Outbox.php:22,55-105`): owner + `/calendar-proxy-read` + `/calendar-proxy-write` get `{DAV:}read`; aggregate `{caldav}schedule-send` = `schedule-send-invite` + `schedule-send-reply` + `schedule-send-freebusy`; when app config `disableFreeBusy` is set (`ConfigLexicon.php:30`), the freebusy sub-privilege is dropped (`:73-90`).
- **Mail delivery**: `Schedule/IMipPlugin` (`Server.php:362`, gated on `sendInvitations`) turns scheduling messages into mails via `IMailer`; `Schedule/IMipService.php` manages the **`calendar_invitations`** token table: `createInvitationToken` (`:1260-1288`) — 60-char alphanumeric token, stores attendee/organizer/sequence/recurrenceid/uid/expiration(=last occurrence); `deleteInvitationTokens` (`:1291-1310`) — on CANCEL, deletes all tokens for (uid, attendee, organizer), scoped to specific recurrence IDs when the message carries them.
- **Invitation response URLs**: `appinfo/routes.php:13-16` — `GET /invitation/accept/{token}`, `GET /invitation/decline/{token}`, `GET|POST /invitation/moreOptions/{token}` → `Controller/InvitationResponseController.php` (`accept` `:55`, `decline` `:78`) — public, token-authenticated pages; `BackgroundJob/CleanupInvitationTokenJob` (`info.xml:29`) expires them.
- **Message parsing/routing**: `CalDAV/TipBroker.php` (extends Sabre's tip broker; filters `METHOD, VEVENT, VTODO, VJOURNAL, VFREEBUSY` at `:286`); `Application.php` boot registers a VObject property map for `TipBroker::INVITATION_FORWARDING_PROPERTY`.
- **Storage**: sent/received scheduling objects live in `schedulingobjects` (§2.1) via `createSchedulingObject`/`getSchedulingObject(s)` (`CalDavBackend.php:3227-3348`).

### 3.7 Free-busy

- **No dedicated free-busy REPORT exists in this repo** (grep for `free-busy-query`/`FreeBusyQueryReport`: zero hits). NC computes availability on demand:
  - `CalDAV/Schedule/Plugin.php:580-700 isAvailableAtTime(email, start, end, ignoreUID)` — "heavily inspired by `Sabre\CalDAV\Schedule\Plugin::scheduleLocalDelivery` and `::getFreeBusyForEmail`" (comment `:581-582`). Verified algorithm: temporarily disables the ACL propFind hook, `principalSearch` by `{http://sabredav.org/ns}email-address`, walks the principal's `calendar-home-set` children, runs a per-calendar `calendarQuery` (VEVENT time-range + UID exclusion), then builds a `VFREEBUSY` with `Sabre\VObject\FreeBusyGenerator` (NC subclass `CalDAV/FreeBusy/FreeBusyGenerator.php:17`). Decision rules (verified `:677-700`): **no `VFREEBUSY` component ⇒ available; more than one ⇒ busy; a VFREEBUSY with no `FBTYPE` ⇒ busy**.
  - Inbox `{caldav}calendar-availability` property influences scheduling (`Schedule/Plugin.php:656-671`; also `TimezoneService.php:43`).
  - Privileges: `{caldav}read-free-busy` on cached subscriptions (`CachedSubscription.php:55`), `schedule-send-freebusy` (Outbox).
  - Admin/absence side: `OutOfOfficeController`, `IAppConfig::hide_absence_settings`, capabilities `absence-supported`/`absence-replacement` (`Capabilities.php:41-42`).
- **Client implication**: DAVx5/iOS/Android do free-busy via calendar-query time-range REPORTs (or the NC calendar app's OCS API), not a standard REPORT — my-jcloud only needs calendar-query with time-range to be client-compatible.

### 3.8 Subscriptions, trashbin, import/export (context for parity)

- Webcal subscriptions: `Sabre\CalDAV\Subscriptions\Plugin` (`Server.php:221`) + `calendarsubscriptions` table + `CachedSubscription*.php` (cached materialized views of remote feeds, with their own sync tokens).
- Trashbin: `CalDAV/Trashbin/Plugin` (`Server.php:218`) + `calendars.deleted_at`/`calendarobjects.deleted_at` (`Version1018Date20210312100735.php:32,43`); `Calendar::restore()` (`Calendar.php:424-431`, owner-only), `CalendarObject` hides trashed rows (`childExists` checks `PROPERTY_DELETED_AT`, `:333-336`).
- Import/export: `CalendarExportController`, `CalendarImportController`, `ContactsImportController` (OCS REST), `ICSExportPlugin`/`VCFExportPlugin`/`MultiGetExportPlugin`/`ImageExportPlugin` (DAV), `CalDAV/Import/`, `CardDAV/Import/`.

---

## 4. Calendar/contacts web UI vs. the DAV backend

**Verified:** this repo contains **no `calendar` or `contacts` app** (`ls apps/` → `calendar`/`contacts` absent; only `contactsinteraction` and `dashboard` match). The web UIs live in separate repos (`nextcloud/calendar`, `nextcloud/contacts` — external knowledge, UNVERIFIED here). What *is* in the repo is the server-side bridge those UIs consume:

- `CalDAV/CalendarProvider.php:20` — implements `OCA\DAV\CalDAV\Integration\ICalendarProvider` (`Integration/ICalendarProvider.php:18`); registered in `AppInfo/Application.php:239-240` together with `CachedSubscriptionProvider`. `USER_PROPERTIES` (`:25-33`) = the per-user view settings the UI may read/write: `{DAV:}displayname`, `{caldav}calendar-description`, `{caldav}calendar-timezone`, `{apple}calendar-order`, `{apple}calendar-color`, `{nextcloud}disable-alarm-notifications`, `{owncloud}calendar-enabled` — everything else (access decisions) comes from the backend.
- `CalDAV/CalendarManager.php:15` + `AppInfo/Application.php:264-265,295` — registers the `OCP\Calendar\IManager` implementation (`searchForPrincipal` etc., `:130-139`), which is how the calendar UI app queries calendars without speaking DAV.
- `CardDAV/ContactsManager.php:15,33` + `Application.php:264,270` — same pattern for `OCP\Contacts\IManager`.
- `CalDAV/AppCalendar/AppCalendarPlugin.php:21` — wraps *app-provided* virtual calendars (OCP `IManager` registrations) into the DAV tree as `ExternalCalendar` (`Integration/ExternalCalendar.php`); mirrors `CardDAV/Integration/IAddressBookProvider.php:15` + `ExternalAddressBook.php`.
- OCS controllers the UI/dashboard use: `UpcomingEventsController.php:27` (`GET /api/v1/events/upcoming`, route `appinfo/routes.php:23`), `OutOfOfficeController`, `BirthdayCalendarController`, `FederatedCalendarController`, `InvitationResponseController`.
- `dav` capabilities advertised (`Capabilities.php:24-44`): `chunking 1.0`, `public_shares_chunking`, search flags, optional `bulkupload 1.0`, `absence-supported/replacement`. **No calendar/carddav-specific capability flags here** — those come from the separate UI apps (UNVERIFIED).

**Minimal server vs. full UI:** a minimal my-jcloud parity target = DAV protocol + backend + ACL + sync + scheduling-mail. The full UI additionally needs: provider registration APIs (or direct DB access), OCS endpoints for upcoming events/notifications, reminders delivery jobs, subscription caching, import/export UX, and the calendar-app-specific capabilities. None of that is required for DAVx5/iOS/Android/Thunderbird clients to work.

---

## 5. Principals & sharing

### 5.1 Principals endpoint

`/remote.php/dav/principals/{users|groups|system|calendar-resources|calendar-rooms|remote-users}/<id>` — collections built in `RootCollection.php:94-102` (see §1.2). User principal data comes from `Connector/Sabre/Principal.php` (NC user/group manager, account manager, share manager, proxy mapper); the property set clients rely on includes (verified via usage):

- `{DAV:}displayname`, `{DAV:}principal-URL`
- `{http://sabredav.org/ns}email-address` — used for scheduling principal lookup (`Schedule/Plugin.php:590-596`)
- `{caldav}calendar-user-address-set`, `{caldav}calendar-home-set`, `{caldav}schedule-inbox-URL`, `{caldav}schedule-outbox-URL`, `{caldav}schedule-default-calendar-URL` (sabre-provided, NC-configured)
- CalendarServer proxy memberships: `{calendarserver}calendar-proxy-read-for`, `{calendarserver}calendar-proxy-write-for`, `{DAV:}group-membership` — `DavAclPlugin::MEMBERSHIP_PROPERTIES` (`DavAclPlugin.php:57-61`); non-self principals get these masked with 403 on PROPFIND (`:132-138`).
- `principals/remote-users` (`DAV/RemoteUserPrincipalBackend.php:18`) — federated Nextcloud users (cloud IDs); `RemoteUserCalendarRoot`/`RemoteUserCalendarHome` expose their calendars under `remote-calendars/...`.
- Resources/rooms: `CalDAV/ResourceBooking/ResourcePrincipalBackend.php`, `RoomPrincipalBackend.php` (resource-booking extension, room resources under `system-calendars/calendar-rooms/...`).

ACL enforcement: `DavAclPlugin` (`:37`, constructed `Server.php:202` with `restrictPublicPrincipal: true`): `hideNodesFromListings = true`, `allowUnauthenticatedAccess = false` (`:53-58`); public principal `principals/system/public` (`:63`) only gets explicitly granted privileges (`getAcl` filter `:69-77`, `principalSearch` returns `[]` for it `:80-86`); unreadable paths under `calendars/`/`addressbooks/` are *hidden* (NotFound, not Forbidden) — `hidesUnreadablePaths`/`hideUnreadablePath` (`:214-260`), applied in `beforeMethod` (`:143-158`), `propFind` (`:113-140`), `checkPrivileges` (`:92-110`), `beforeReport` multiget href filtering (`:258-283`), and `If`-condition handling (`hideUnreadableIfConditions` `:288+`).

### 5.2 Calendar/addressbook sharing (`dav_shares`)

- **Protocol**: DAV `POST` to a calendar/addressbook URL with an `{http://owncloud.org/ns}share` XML body (`DAV/Sharing/Plugin.php:87` element map, `:102 httpPost`). `DAV/Sharing/Backend.php:59 updateShares()` validates sharees (`principals/{users|groups|circles|remote-users}/…`, URL-decoded, owner skipped, user/group existence, sharing-allowed rules), computes access (`readOnly ? ACCESS_READ : ACCESS_READ_WRITE`, `:93`), writes `dav_shares`, and fires events + audit log. `ACCESS_UNSHARED=5` rows record "explicitly unshared".
- **ACL projection**: every shared node's `getACL()` merges share-derived ACEs — `Calendar::getACL()` (`Calendar.php:124-238`): base ACEs for owner + `/calendar-proxy-read` + `/calendar-proxy-write` (read; write + `write-acl` for non-birthday calendars; `write-properties` instead for the generated birthday calendar `:168-183`), then `applyShareAcl` (`CalDavBackend.php:3765-3768` → `DAV/Sharing/Backend.php:220-244`): sharees get `{DAV:}read`, plus `{DAV:}write` when not readOnly, plus `{DAV:}write-properties` for read-only calendar/addressbook shares "so users can change the visibility" (`:233-241`). Final filter restricts ACEs to an allow-list of principals (owner, proxies, public) (`Calendar.php:225-237`).
- **Shared-calendar semantics**: `Calendar::isShared()` suppresses the sharee's own `getShares()` view (`:99-103`); private-classification objects hidden from sharees (§3.3); deleting a shared calendar unshares instead of deleting (`Calendar.php:258-262`); trashbin entries of sharees are not owner-visible (`CalDavBackend.php:420` comment).
- **Owner tracking**: `{http://owncloud.org/ns}owner-principal` property distinguishes "shared with me" from "mine" on both calendars (`Calendar.php:246-252 getOwner`) and cards (`AddressBook.php:200-206`, `Card.php`).

### 5.3 Public link sharing

- `dav_shares.access = 4` (`ACCESS_PUBLIC`, `CalDavBackend.php:143`) + `publicuri` column; `PublicCalendarRoot` (`public-calendars/<publicuri>`) resolves via `getPublicCalendar` (`CalDavBackend.php:586-602`, matches on `s.publicuri`), gated by `core.shareapi_allow_links` (`PublicCalendarRoot.php:41-45`); public calendars are not listable (`getChildren() = []`, `:53-56`).
- ACL for public access: `{DAV:}read` granted to principal `principals/system/public` when `isPublic()` (`Calendar.php:217-223`; `CalendarObject.php:141-144 isPublic()` reads `{http://owncloud.org/ns}public`), and `DavAclPlugin` restricts that principal to explicitly granted privileges.
- `PublishPlugin` (`Server.php:226`) implements the CalendarServer `{calendarserver}publish` flow (subscribe-by-publish-token).
- Sharing rate limiting: `RATE_LIMIT_SHARE_ADDRESSBOOK_OR_CALENDAR` app config (default 100 shares / 3600s window, `ConfigLexicon.php:25-26`).
- Federated sharing: `dav_shares.token` (`Version1034Date20250605132605.php:22`) + `DAV/Sharing/SharingMapper.php:87 shareWithToken`, `CalDAV/Federation/FederationSharingService.php:129,208`; whole-calendar federation via `calendars_federated` table (`Version1034Date20250605132605.php:23`: `id, display_name, color, uri, principaluri, remote_url, token, sync_token, last_sync, shared_by, shared_by_display_name, components, permissions`) + `CalDAV/SyncService.php:21`/`Federation/FederatedCalendarSyncService.php:21` (client-side sync against remote NC servers) + `FederatedCalendarPeriodicSyncJob` (`info.xml:33`).

---

## 6. Synthesis — what my-jcloud needs for CalDAV/CardDAV parity

### 6.1 Prioritized implementation plan

Effort scale: **S** < ~1 day, **M** ~2-5 days, **L** ~1-2 weeks, **XL** > 2 weeks (single experienced Rust dev, actix-web + sqlx/SQLite, assuming the existing WebDAV plumbing in my-jcloud is reusable).

**P0 — DAV plumbing & identity (foundation)**
| Item | What it entails | NC reference | Effort |
|---|---|---|---|
| DAV method dispatch + tree | PROPFIND/GET/PUT/POST/DELETE/MKCALENDAR/MKCOL/COPY/MOVE/REPORT over a virtual tree; ETag + `If` conditional handling; XML body parsing/serializing | `Connector/Sabre/Server.php`, Sabre core | **L** |
| Auth | Basic + Bearer against my-jcloud users; per-principal identity | `Connector/Sabre/Auth.php` | **S** |
| Principals endpoint | `principals/users/<uid>` PROPFIND with `calendar-home-set`, `schedule-*-URL`, `email-address`; group principal | `RootCollection.php:94-102`, `Connector/Sabre/Principal.php` | **M** |
| URI space | `/remote.php/dav/calendars/<user>/…`, `/addressbooks/users/<user>/…` routing onto the tree | `remote.php:82-92` | **S** |

**P1 — CalDAV core**
| Item | What it entails | NC reference | Effort |
|---|---|---|---|
| Calendar CRUD | `calendars` table; MKCALENDAR/DELETE/PROPPATCH; `{DAV:}displayname`, description, timezone, supported-component-set; `synctoken` column | `CalDavBackend.php:833 createCalendar`, migration §2.1 | **M** |
| Calendar objects CRUD | `calendarobjects` table (store raw .ics BLOB + denormalized etag/uid/occurrence bounds); PUT with UID-conflict 409; ETag=md5(data); PROPFIND on objects | `CalDavBackend.php:1568,1651`, `Exception/UidConflict.php` | **M** |
| ACL engine | Per-node ACL list (owner, sharees, proxy sub-principals, public principal); hide-unreadable (404 not 403) | `DavAclPlugin.php`, `Calendar.php:124-238` | **L** |
| calendar-query REPORT | Time-range → occurrence-bounds SQL + post-filter for prop filters; component-type filter | `CalDavBackend.php:1991-2060` | **M** |
| calendar-multiget | HREF-list report → batch object fetch + ACL filtering of hrefs | `Calendar.php:317`, `DavAclPlugin.php:258` | **S** |

**P2 — Sync**
| Item | What it entails | NC reference | Effort |
|---|---|---|---|
| Change tracking | `calendarchanges`/`addressbookchanges` tables; stamp-on-write + token bump; ops 1/2/3 | `addChanges` `:3372`, `addChange` `:1118` | **M** |
| sync-collection REPORT | Initial vs incremental semantics, truncation contract (return highest vs current token), `result_truncated`, optional limit + pruning job | `getChangesForCalendar` `:2916`, `getChangesForAddressBook` `:963`, comment `:1068-1080` | **M** |
| sync-token properties | `getctag`/`{http://sabredav.org/ns}sync-token` on collections | `CalDavBackend.php:372-373` | **S** |

**P3 — CardDAV core** (mirrors P1/P2; vCard instead of iCal)
| Item | Effort | NC reference |
|---|---|---|
| Addressbook + card CRUD, UID conflict (RFC 6352), `cards_properties` search index | **M** | `CardDavBackend.php:393,698,766`, `Plugin.php:32` |
| addressbook-query REPORT (in-memory filter + `Prefer` negotiation + vCard version conversion) | **M** | `CardDAV/Plugin.php:73-140` |
| addressbook-multiget | **S** | `AddressBook.php:184` |

**P4 — Sharing**
| Item | Effort | NC reference |
|---|---|---|
| `dav_shares` + POST-share protocol + ACL projection (read / read-write / write-properties-for-readonly) | **M** | `DAV/Sharing/*`, §5.2 |
| Public link sharing (`access=4`, `publicuri`, public principal, non-listable root) | **M** | `PublicCalendarRoot.php:41-56` |
| Group sharing + proxy sub-principals | **M** | `calendar-proxy-read/write` ACLs |

**P5 — Scheduling (iTip)**
| Item | Effort | NC reference |
|---|---|---|
| iTIP message model + parser/serializer (REQUEST/REPLY/CANCEL, METHOD, ATTENDEE params) | **L** | `TipBroker.php`, Sabre iTip (UNVERIFIED) |
| Inbox/Outbox + `schedulingobjects` store; auto-delivery on calendar-object write with attendees | **L** | `Schedule/Plugin.php:165,256`, `CalendarHome.php:105-106` |
| Mail delivery + `calendar_invitations` tokens + accept/decline web endpoints + token cleanup job | **L** | `IMipService.php:1260-1310`, `InvitationResponseController.php`, `routes.php:13-16` |
| Free-busy availability (time-range query + VFREEBUSY generation) | **M** | `Schedule/Plugin.php:580-700`, `FreeBusy/FreeBusyGenerator.php:17` |

**P6 — Nice-to-haves for full NC parity (skip initially)**
webcal subscriptions (**M**, `Subscriptions\Plugin` + `calendarsubscriptions`), trashbin/restore (**M**, `deleted_at`), reminders + notification jobs (**L**, `calendar_reminders` + `EventReminderJob`), search index + `nc-calendar-search` (**M**), import/export controllers (**M**), calendar federation (**L/XL**), resource/room booking (**L**), Apple provisioning/profile (**S**), birthday calendar generation (**M**).

### 6.2 Rust crate landscape (verified via crates.io where noted)

- **No dominant Rust CalDAV/CardDAV *server* crate.** Hand-rolling the DAV layer on actix-web is the realistic path — and matches my-jcloud's existing "custom WebDAV handlers, no `dav-server` dependency" rule. Prior art: **`davbay` v0.1.0** (crates.io, verified) — a Rust CalDAV/CardDAV/WebDAV *server* (axum + PostgreSQL, RFC 6638 scheduling/iMIP, free-busy-query, own hardened XML parser) built as an SOGo replacement; useful as a reference design but young (v0.1.0) and axum/PostgreSQL-oriented, not a drop-in for actix/SQLite.
- **iCalendar parsing/serialization:**
  - **`ical` v0.11.0** (crates.io, verified; repo `Peltoche/ical-rs`) — "Ical/Vcard parser for Rust": `IcalParser`→`IcalCalendar`, `VcardParser`→`VcardContact`, plus a `generator` feature (`IcalCalendarBuilder`, `IcalEventBuilder`). ~1.9M all-time downloads. Good default choice; note it's a port of JS `ical.js` semantics — validate recurrence/RRULE behavior against NC fixtures.
  - **`ical-rs` v0.7.1** (crates.io, verified; repo `pimalaya/ical`) — separate, more spec-complete library: vCalendar 1.0 + iCalendar 2.0 read/write, iTIP (RFC 5618/6638) property ownership, jCal, non-Gregorian recurrence, availability (RFC 7953), JSCalendar. Worth evaluating specifically for the scheduling phase (its iTIP model maps well to my-jcloud P5).
  - **`ical_vcard` v0.5.1** (crates.io, verified) — low-level content-line parser/writer only (the RFC 5545/6350 line format); a building block if hand-rolling.
  - **`calcard-next` v4.0.0** (crates.io, verified) — maintained fork of `calcard`: iCalendar/JSCalendar + vCard/JSContact parse/build/convert, stream-based `Entry::VCard/ICalendar` API.
  - **`caldata` v0.19.1** (crates.io, verified) — another iCal/vCard parser variant.
- **vCard:** covered by the above (`ical`'s vcard feature, `ical-rs`, `calcard-next`); no separate dominant crate found. **`k9`** — could not confirm what this refers to (possibly an email/DAV-related crate); **UNVERIFIED**.
- **Client-side (for testing my-jcloud):** `minicaldav` v0.8.0 (crates.io, verified) — minimal CalDAV client.
- **Supporting crates (well-known, not re-verified here):** `quick-xml` or `xml-rs` for REPORT/PROPFIND XML, `actix-web`, `sqlx`/`rusqlite` (SQLite), `argon2` (already in my-jcloud's stack), `chrono`/`jiff` for recurrence math.
- **Key gap to plan around:** no Rust crate provides Sabre's *protocol engine* (tree/property/REPORT/lock/sync semantics). Budget that as the L/XL item in §6.1 P0/P1; everything else composes from the parser crates above.

### 6.3 Compatibility notes for my-jcloud's existing WebDAV work

- ETag convention: NC returns **quoted MD5 of the raw stored bytes** for objects; collection-level signals are `getctag`/`sync-token` (§2.4). Clients (DAVx5 etc.) key sync off these — replicate exactly, including the "return current token when not truncated" rule (§3.1), or sync will drift by one change per cycle.
- 404-vs-403 hiding for unreadable calendar/addressbook subtrees (§5.1) is a client-behavior requirement (some clients mishandle 403 on PROPFIND depth>0).
- `UidConflict` → 409 with the existing object's href in the error body (RFC 4791/6352) — clients use this to auto-resolve UID collisions on import.
- `UnsupportedLimitOnInitialSyncException` on calendar initial-sync-with-limit (`Calendar.php:411`) is NC-specific quirk; harmless to omit.

---

## 7. Unverified / open items

- All `Sabre\*` internals (Server core, DAVACL base, CalDAV/CardDAV plugin report handlers, VObject reader/writer, `Sabre\CalDAV\CalendarObject` property exposure incl. any schedule-tag, `Sabre\CalDAV\Subscriptions\Plugin`, `Sabre\CardDAV\VCFExportPlugin`) — vendor not present in this clone.
- `CALENDAR_ROOT`/`ADDRESSBOOK_ROOT` constant values (`calendars`/`addressbooks`) — inherited from Sabre; assumed from NC usage.
- `k9` crate identity (UNVERIFIED).
- `nextcloud/calendar` / `nextcloud/contacts` repo contents (not in this clone).
- `Connector/Sabre/Auth.php` and Bearer/token-scope details (directory confirmed, not read line-by-line).
- The `properties` table full column set (mapper confirmed at `Db/PropertyMapper.php:21`; DDL not read).

## 8. Surprise list (things that were not what I expected)

1. **No ORM for the DAV data**: despite NC 36 being heavily typed, `calendars`/`cards`/`calendarobjects` are touched exclusively via hand-written query-builder SQL in two ~3 800-line backend classes — closest analogue to what my-jcloud will do anyway.
2. **`revision` is gone**: the old ownCloud per-object revision integer no longer exists; ETag=MD5(data) is the whole story. And no `schedule-tag` property is implemented in NC at all.
3. **addressbook-query is filtered in PHP, not SQL** (`CardDAV/Plugin.php:73`), unlike calendar-query which pushes time-ranges into SQL via denormalized `firstoccurence`/`lastoccurence` bounds. The two "symmetric" REPORTs have deliberately asymmetric implementations.
4. **The truncation contract is subtle and documented in a comment**: returning the highest returned token on truncated sync but the *current* token otherwise — getting this wrong makes every client permanently one change behind (`CardDavBackend.php:1068-1080`).
5. **CardDAV initial sync uses a made-up pagination token** `init_<lastId>_<token>` embedded in the sync-token field — a client-visible extension beyond RFC 6578.
6. **Free-busy has no REPORT**: availability is computed ad hoc by walking calendars + VFREEBUSY generation with the "no component = available, >1 = busy, no FBTYPE = busy" rule (`Schedule/Plugin.php:677-700`).
7. **Unreadable subtrees return 404, not 403**, and multiget REPORTs silently drop unreadable hrefs (`DavAclPlugin` `hideUnreadablePath`/`beforeReport`) — a deliberate client-compat hack, not spec behavior.
8. **Read-only shares still get `{DAV:}write-properties`** on calendars/addressbooks so sharees can rename/recolor their view (`DAV/Sharing/Backend.php:233-241`).
9. **`ACCESS_UNSHARED=5` tombstone rows** in `dav_shares` ("I explicitly unshared this with you") — a third state beyond shared/unshared that easy implementations miss.
10. **The scheduling mail flow is token-based and public**: accept/decline are plain GET URLs with a 60-char token in `calendar_invitations`, expiring at the event's last occurrence, with CANCEL revoking per-recurrence tokens (`IMipService.php:1291-1310`).
11. **`ServerFactory.php` is a red herring** — it only builds the two standalone invitation-response servers; the main DAV server is `new OCA\DAV\Server(...)` straight from `appinfo/v2/remote.php`.
12. **NC 36 migrations are actively changing the DAV schema** (e.g. `Version3000Date20261214000000` makes occurrence bounds signed for pre-1970 dates; `Version1034` adds `dav_shares.token` + `calendars_federated`) — the schema is not frozen; a my-jcloud schema should be designed for these axes up front (signed 64-bit times, federated-share tokens).