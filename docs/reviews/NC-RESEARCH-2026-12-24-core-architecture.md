<!-- TOC -->
- [Nextcloud Core Architecture — Findings (source: local clone of nextcloud/server, v36)](#nextcloud-core-architecture--findings-source-local-clone-of-nextcloudserver-v36)
  - [1. App lifecycle & registration](#1-app-lifecycle--registration)
    - [1.1 Where apps live & how discovered](#11-where-apps-live--how-discovered)
    - [1.2 appinfo/info.xml structure](#12-appinfoinfoxml-structure)
    - [1.3 Application/AppInfo classes & bootstrap protocol](#13-applicationappinfo-classes--bootstrap-protocol)
    - [1.4 Enable/disable semantics & persistence](#14-enabledisable-semantics--persistence)
    - [1.5 Dependency resolution](#15-dependency-resolution)
    - [1.6 DI container & services registration](#16-di-container--services-registration)
    - [1.7 App-as-extensibility summary](#17-app-as-extensibility-summary)
  - [2. Routing & HTTP surface](#2-routing--http-surface)
    - [2.1 Front controllers & entry points](#21-front-controllers--entry-points)
    - [2.2 Route registration — attributes, not annotations](#22-route-registration--attributes-not-annotations)
    - [2.3 Middleware stack](#23-middleware-stack)
    - [2.4 OCSController vs regular controllers; OCS envelope](#24-ocscontroller-vs-regular-controllers-ocs-envelope)
  - [3. Event system](#3-event-system)
    - [3.1 Public contract](#31-public-contract)
    - [3.2 Implementation & registration](#32-implementation--registration)
    - [3.3 Why this matters for parity](#33-why-this-matters-for-parity)
  - [4. Integration surfaces apps use](#4-integration-surfaces-apps-use)
  - [5. Core DB schema](#5-core-db-schema)
    - [5.1 How migrations work](#51-how-migrations-work)
    - [5.2 oc_filecache column list (central parity surface)](#52-oc_filecache-column-list-central-parity-surface)
    - [5.3 Core-owned tables (one line each)](#53-core-owned-tables-one-line-each)
    - [5.4 Core-owned vs app-owned tables](#54-core-owned-vs-app-owned-tables)
  - [6. App installation mechanics](#6-app-installation-mechanics)
    - [6.1 occ app:install](#61-occ-appinstall)
    - [6.2 App store vs bundled apps](#62-app-store-vs-bundled-apps)
  - [7. Synthesis](#7-synthesis)
    - [7.1 Minimal first-class app checklist](#71-minimal-first-class-app-checklist)
    - [7.2 Key abstractions a Rust/SQLite reimplementation must mirror](#72-key-abstractions-a-rustsqlite-reimplementation-must-mirror)
    - [7.3 Surprises / corrections to common assumptions](#73-surprises--corrections-to-common-assumptions)
<!-- /TOC -->

# Nextcloud Core Architecture — Findings (source: local clone of nextcloud/server, v36)

Clone root: `/home/jgtaylor/.hermes/profiles/rust-debian-packager/cache/scratch/research/nc-server`
Version: `$OC_Version = [36, 0, 0, 5]` (`version.php:17`) = NC 36.0.0 dev.
Paths rel. clone root; line citations from that checkout. Shorthand: `X@n` = method/symbol `X` at line `n` of cited file; `→` produces/calls/returns.

---

## 1. App lifecycle & registration

### 1.1 Where apps live & how discovered

- Apps = dirs `apps/<appid>/` (33 bundled here: `apps/files`, `apps/dashboard`, `apps/appstore`, …). Discovery = dir scan: `AppManager::getAllAppsInAppsFolders()` (`lib/private/App/AppManager.php:218`) iterates `\OC::$APPSROOTS`; dir w/ `appinfo/info.xml` = app (218–240). No manifest registry — filesystem *is* registry.
- Multi-root: `\OC::$APPSROOTS` (`lib/private/Installer.php:137` iterates same → app-store 2nd copy lands in data-dir root); `AppManager::findAppInDirectories()` (`AppManager.php:865`) → newest version wins across roots (865–890, "If multiple copies are found, the apps root the latest version is returned").
- `core` = pseudo-app: `getAppPath('core')` → `<serverroot>/core` (`AppManager.php:830-836`).

### 1.2 `appinfo/info.xml` structure

Schema `resources/app-info.xsd` (store) / `resources/app-info-shipped.xsd` (bundled). `<id>` mandatory (`app-info.xsd:12`). `InfoParser` (`lib/private/App/InfoParser.php`) normalizes: `types`→`[]` (67), `dependencies`→`[]` + `dependencies.backend` (124–128), navigation name/route coercion (231–233, 299–302).

Elements (real info.xml: `apps/dashboard/appinfo/info.xml`, `apps/appstore/appinfo/info.xml`):

- `<id>`, `<name>`, `<summary>`, `<description>` (CDATA), `<version>`, `<licence>`, `<author>`, `<namespace>` (PHP ns root; `OCA\<App>\AppInfo\Application` via `App::buildAppNamespace`, `lib/public/AppFramework/App.php:43`), `<category>`, `<bugs>`, `<dependencies><nextcloud min-version max-version/></dependencies>`.
- `<navigations>` — declarative menu entries `<navigation><name>/<route>/<icon>/<order></navigation>`; attrs `role="admin"`, `type="settings"` (appstore info.xml nav block).
- `<settings>` w/ `<admin>`, `<admin-section>`, `<admin-delegation>`, `<admin-delegation-section>`, `<personal>`, `<personal-section>` → consumed at load (see 1.4).
- `<activity>` w/ `<filters>`, `<settings>`, `<providers>` → consumed at load (`AppManager.php:557-578`).
- `<collaboration><plugins type="collaborator-search" share-type="…">Class</plugins>` → consumed at load (580–595).
- `<repair-steps>` (install/post-install/uninstall) → executed by `Installer`/`AppManager::executeRepairSteps` (disable path cites 809).

### 1.3 Application/AppInfo classes & bootstrap protocol

- **No `Application` base class w/ `preBoot()/boot()` anymore.** Contract = `OCP\AppFramework\Bootstrap\IBootstrap` (`lib/public/AppFramework/Bootstrap/IBootstrap.php:15-34`): `register(IRegistrationContext)`, `boot(IBootContext)`. Stray legacy `appinfo/app.php` → log error only: "/appinfo/app.php is not supported anymore, use \OCP\AppFramework\Bootstrap\IBootstrap on the application class instead" (`AppManager.php:548-553`).
- Concrete apps: `<Namespace>\AppInfo\Application` — ex. `apps/files/lib/AppInfo/Application.php` (imports `OCP\AppFramework\App`, `IBootstrap`; registers capabilities/listeners/widgets, 85–97).
- `AppManager::loadApp()` (`AppManager.php:529`) flow:
  1. mark loaded; resolve path (`getAppPath`, throws → logged+skipped, 536–545).
  2. PSR-4 autoload app ns (`registerAppsAutoloading` 547; `registerAutoloading` 660).
  3. `Coordinator::bootApp($app)` (555).
  4. parse `info.xml` (`getAppInfo()`) → register declarative pieces (activity 557–578; settings admin/personal + delegation 580–617; collaboration plugins 619–637).
- `Coordinator` (`lib/private/AppFramework/Bootstrap/Coordinator.php`):
  - `runInitialRegistration()`@46 registers all enabled apps' `register()` one pass; `runLazyRegistration($appId)`@55 single app on demand.
  - `registerApps()`@62: per app — autoloader (73), instantiate `Application` (96–106), `$application->register($registrationContext->for($appId))` (109), apply collected registrations only after every `register()` ran (123–133) → app A may reference service app B registers, same-pass load.
  - `bootApp()`@141 creates/boots instance so `boot()` may query ready services; `isBootable()`@179.
- `RegistrationContext` (`lib/private/AppFramework/Bootstrap/RegistrationContext.php`, 1272 lines) = extension-point catalog usable from `register()`. `for($appId)` → scoped registrar (202–210). Registration methods@line: `registerCapability@211`, `registerCrashReporter@219`, `registerDashboardWidget@227`, `registerService@235`, `registerServiceAlias@245`, `registerParameter@254`, `registerEventListener@263`, `registerMiddleware@273`, `registerSearchProvider@282`, `registerAccountScopedSearchProvider@290`, `registerAlternativeLogin@298`, `registerAlternativeLoginProvider@306`, `registerInitialStateProvider@314`, `registerWellKnownHandler@322`, `registerSpeechToTextProvider@330`, `registerTextProcessingProvider@337`, `registerTextToImageProvider@345`, `registerTemplateProvider@353`, `registerTranslationProvider@361`, `registerNotifierService@369`, `registerTwoFactorProvider@377`, `registerPreviewProvider@385` (mime regex), `registerCalendarProvider@394`, `registerReferenceProvider@402`, `registerProfileLinkAction@410`, `registerTalkBackend@418`, `registerCalendarResourceBackend@426`, `registerTeamResourceProvider@434`, `registerCalendarRoomBackend@442`, `registerUserMigrator@450`, `registerSensitiveMethods@458`, `registerPublicShareTemplateProvider@467`, `registerSetupCheck@475`, `registerSystemReportSection@483`, `registerDeclarativeSettings@491`, `registerTaskProcessingProvider@499`, `registerTaskProcessingTaskType@507`. Same dir: `ServiceRegistration.php`, `ServiceAliasRegistration.php`, `EventListenerRegistration.php`, `MiddlewareRegistration.php`, `ParameterRegistration.php`, `PreviewProviderRegistration.php`, `ServiceFactoryRegistration.php`, `BootContext.php`, `FunctionInjector.php`.
- Legacy base `OCP\AppFramework\App` (`lib/public/AppFramework/App.php`) still exists: `buildAppNamespace`@43, ctor@52 (old query-resolver style), `getContainer()`@105, `dispatch($controllerName, $methodName)`@117 → router entry for classic dispatch.
- `OCP\App\IAppManager` (`lib/public/App/IAppManager.php`) = stable public contract. Methods@line: `getAppInfo@39`, `getAppVersion@58`, `isEnabledForUser@86`, `isInstalled@98`, `isEnabledForAnyone@105`, `isDefaultEnabled@116`, `loadApp@123`, `isAppLoaded@130`, `enableApp@140`, `hasProtectedAppType@149`, `enableAppForGroups@160`, `disableApp@169`, `getAppPath@178`, `getAppWebPath@188`, `getEnabledAppsForUser@197`, `getInstalledApps@206` (deprecated alias getEnabledApps), `getEnabledApps@216`, `clearAppsCache@222`, `isShipped@229`, `loadApps@241`, `isType@249`, `getAlwaysEnabledApps@255`, `getDefaultEnabledApps@261`, `getEnabledAppsForGroup@268`, `getAppRestriction@275`, `getDefaultAppForUser@292`, `getDefaultApps@302`.
- `OCP\Notification\IApp` (`lib/public/Notification/IApp.php:15`) = *different* `IApp` — notification-app contract (`notify`, `markProcessed`, `getUserScopeObject`). No `OCP\App\IApp` application interface in v36; app-as-object replaced by `IBootstrap`.

### 1.4 Enable/disable semantics & persistence

- Enable state in **DB**, not config files: `oc_appconfig` row `(appid='X', configkey='enabled', configvalue='yes'|'no'|json-group-ids)`. `AppManager::getEnabledAppsValues()`@170 (`AppManager.php:170-190`) via `AppConfig::searchValues('enabled', …)` + overlay `getAlwaysEnabledApps()` + filter `'no'`. `installed_version` (appconfig value) marks install.
- `enableApp()`@703: requires installed (`installed_version` set else `InvalidArgumentException`), optional `overwriteNextcloudRequirement`@507, sets cache + `appconfig.enabled='yes'`, dispatches typed `AppEnableEvent` + legacy `ManagerEvent::EVENT_APP_ENABLE`, clears caches, migrates config-lexicon keys (703–725).
- `disableApp()`@792: throws if always-enabled; remembers previous value for auto-disable (797–802), `enabled='no'`, runs `<repair-steps><uninstall>` (805–809), dispatches `AppDisableEvent` + `ManagerEvent` (811–816), clears cache.
- Per-user/group: `enabled` configvalue may = JSON list of group ids (`getEnabledAppsForGroup`@312; `checkAppForGroups`@464); per-user restrictions via `IAppAccessFilter` (`lib/public/App/IAppAccessFilter.php`, wired `getAppAccessFilters`@285). `isEnabledForUser`@417 / `checkAppForUser`@434.
- `isType($app, $types)`@359 + `getAppTypes($app)`@375: apps declare `<types><file/><folder/></types>`-style capabilities; `hasProtectedAppType`@734 guards apps owning protected types. Auto-disabled apps: `getAutoDisabledApps()`@391.

### 1.5 Dependency resolution

- `DependencyAnalyzer` (`lib/private/App/DependencyAnalyzer.php:17`): `analyze(array $appInfo, bool $ignoreMax)`@34 checks `dependencies.nextcloud` min/max vs `ServerVersion`, `dependencies.lib`, `dependencies.ocs`, PHP version (`analyzePhpVersion`@110), architecture (`analyzeArchitecture`@136). `isMarkedCompatible`@52 short-circuits. Version helpers 67–108 (`normalizeVersions`, `compare`, `compareBigger`, `compareSmaller`).
- In-app deps: `dependencies.backend` = list of app ids (`InfoParser.php:200-201`); `AppManager`/`Installer` order installs/enables by this graph — missing dep blocks enabling. `Installer` enforces during download (signature + CRL, `lib/private/Installer.php:189, 242-244, 340`).

### 1.6 DI container & services registration

- DI container = `OC\AppFramework\Utility\SimpleContainer` (`lib/private/AppFramework/Utility/SimpleContainer.php`), lazy-object mode via `enable_lazy_objects` config (`lib/OC.php:744`). Separate `lib/private/AppFramework/DependencyInjection/DIContainer.php` for legacy registration files.
- Core services = closures in `Server.php` (`lib/private/Server.php:341+`, hundreds of `registerService(…)`; ex. `userId@341`, `View@367`, `IRootFolder@406`, `IUserFolder@433`, cache factory@516). `Server` implements `OCP\IContainer`.
- App services via `RegistrationContext::registerService($name, $factory, $shared)`@235 + `registerServiceAlias`@245; collected by `Coordinator`, applied to global container after all `register()` (`Coordinator.php:123-133`). `IAppContainer` (`lib/public/AppFramework/IAppContainer.php`): `getAppName`@32, `getServer`@39, `registerMiddleWare`@47, `registerCapability`@56.
- `IAppConfig` (`lib/public/IAppConfig.php` / `lib/private/AppConfig.php`): per-app KV in `oc_appconfig`; `getValue/setValue/searchKeys/searchValues/getAllValues` (`searchKeys` `AppConfig.php:151`, `getAllValues`@266).

### 1.7 App-as-extensibility summary

App = dir w/ `appinfo/info.xml` (metadata + declarative registration) + PSR-4 `lib/` code implementing `IBootstrap` (programmatic registration) + optional `lib/Migration` (own DB schema) + templates/JS/assets via `IURLGenerator`. Everything mediated by registration context + public `OCP\*` interfaces — core knows no app names (except small allow-list `RouteParser` `lib/private/AppFramework/Routing/RouteParser.php:21-33`: appstore, cloud_federation_api, core, files_sharing(_raw), files, globalsiteselector, profile, settings, spreed).

---

## 2. Routing & HTTP surface

### 2.1 Front controllers & entry points

- `index.php` (boot → `OC::boot()` → `OC::handleRequest()`, `index.php:19-31`), `remote.php` (WebDAV), `public.php` (public links), `ocs/v2.php` (OCS API), `cron.php` (jobs), `occ` (CLI). `OC::handleRequest()` `lib/OC.php:1149`.
- App-framework HTTP: `OC\AppFramework\Http` extends public `OCP\AppFramework\Http` status-code class (`lib/private/AppFramework/Http.php:14`).

### 2.2 Route registration — attributes, not annotations

- v36 = **PHP attributes** under `lib/public/AppFramework/Http/Attribute/`: `Route.php` (base), `ApiRoute.php`, `PublicPage.php`, `NoCSRFRequired.php`, `CORS.php`, `AnonRateLimit.php`, `UserRateLimit.php`, `ARateLimit.php`, `BruteForceProtection.php`, `PasswordConfirmationRequired.php`, `SubAdminRequired.php`, `AuthorizedAdminSetting.php`, `ExAppRequired.php`, `RequestHeader.php`, `StrictCookiesRequired.php`, `NoSameSiteCookieRequired.php`, `UseSession.php`, `IgnoreOpenAPI.php`, `OpenAPI.php`, `AppApiAdminAccessWithoutUser.php`, `NoTwoFactorRequired.php`.
- Discovery = reflection in `OC\Route\Router::getAttributeRoutes()` (`lib/private/Route/Router.php:479`): per app `X` scan `<app>/lib/Controller/*Controller.php` (or `core/Controller` for core, 484), reflect every method, collect `RouteAttribute::class` instances w/ `ReflectionAttribute::IS_INSTANCEOF` (506–507). Route names auto-generated `"<ControllerClassWithoutSuffix>#<method>"`@510, normalized (`files_sharing.sharecontroller.downloadshare` → `files_sharing.share.downloadshare`, 440–455).
- `loadAttributeRoutes($app)`@458 → Symfony `RouteCollection`s via `RouteParser`; app default collection + OCS collection prefixed `/ocsapp` (458–474, 546–560).
- `RouteParser` (`lib/private/AppFramework/Routing/RouteParser.php`): `parseDefaultRoutes`/`parseOCSRoutes` (29–38); `setupRoutes` accepts plain array route spec (`Router.php:546-560`) — legacy `routes.php` array format still works; OCS routes get `/ocsapp` prefix (555).
- `RouteActionHandler` (`lib/private/AppFramework/Routing/RouteActionHandler.php`) bridges Symfony routes → `OC\AppFramework\Http\Dispatcher`, instantiates controller from app container (`App::dispatch`, `App.php:117`), invokes method.

### 2.3 Middleware stack

- `MiddlewareDispatcher` (`lib/private/AppFramework/Middleware/MiddlewareDispatcher.php:19`): ordered `Middleware` list; `registerMiddleware`@43, `getMiddlewares`@51. App middleware via `registerMiddleware($class, bool $global)` (`RegistrationContext.php:273`) or legacy `IAppContainer::registerMiddleWare` (`IAppContainer.php:47`).
- Core middlewares `lib/private/AppFramework/Middleware/`: `AdditionalScriptsMiddleware`, `CompressionMiddleware`, `InvalidParameterMiddleware`, `NotModifiedMiddleware`, `OCSMiddleware` (content negotiation, OCS status handling), `SessionMiddleware`, + `PublicShare/` subdir.
- Security middlewares `…/Middleware/Security/`: `BruteForceMiddleware`, `CORSMiddleware` (`#[CORS]` consumer), `CSPMiddleware`, `FeaturePolicyMiddleware`, `PasswordConfirmationMiddleware`, `RateLimitingMiddleware` (+ `lib/private/Security/RateLimiting/`).
- Auth gating attributes: `PublicPage` (no login), `NoCSRFRequired` (skips CSRF token check; request-token flow still applies), `SubAdminRequired`, `AuthorizedAdminSetting`, `PasswordConfirmationRequired`, `NoTwoFactorRequired`, rate limits (`UserRateLimit`, `AnonRateLimit`, base `ARateLimit`), `RequestHeader` (trusts `Remote-User` etc. — proxy-auth surface), `BruteForceProtection`.

### 2.4 OCSController vs regular controllers; OCS envelope

- `OCP\AppFramework\OCSController` (`lib/public/AppFramework/OCSController.php:19`, abstract, extends `ApiController`): pseudo-status codes `RESPOND_UNAUTHORISED=997`@23, `RESPOND_SERVER_ERROR=996`@28, `RESPOND_NOT_FOUND=998`@33, `RESPOND_UNKNOWN_ERROR=999`@38. OCS endpoints always HTTP 200, success in body.
- Envelope: `OC\AppFramework\OCS\V1Response`/`V2Response` (`lib/private/AppFramework/OCS/`). `V2Response::render()`@50 → `{ meta: { status: 'ok'|'failure', statuscode, message, [totalitems], [itemsperpage] }, data }` (53–66); V2 maps pseudo-codes → real HTTP statuses (`getStatus`, 28–40). `BaseResponse` shared plumbing.
- Clients consume `GET /ocs/v2.php/cloud/capabilities` + per-app OCS `/ocs/v2.php/apps/<app>/…`; server: `lib/private/CapabilitiesManager.php:41 getCapabilities(bool $public, bool $initialState)` aggregates `OCP\Capabilities\ICapability` providers (`ICapability.php:39`), `registerCapability(Closure)`@121 lazy. `lib/private/OCS/CoreCapabilities.php` contributes core. Apps contribute via `$context->registerCapability(Capabilities::class)` (ex. `apps/files/lib/AppInfo/Application.php:85-88`). OCM (federation) set `lib/public/OCM/OCMCapabilities.php`.

---

## 3. Event system

### 3.1 Public contract

- `OCP\EventDispatcher\IEventDispatcher` (`lib/public/EventDispatcher/IEventDispatcher.php`): `addListener(string $eventName, callable $listener, int $priority = 0)`@29, `removeListener`@40, `addServiceListener(string $eventName, string $className, int $priority)`@53 — service-listener = class instantiated lazily from DI container per dispatch, `hasListeners`@62, `dispatch(string $eventName, Event $event)`@74, `dispatchTyped(Event $event)`@86 — typed dispatch infers event name from class.
- `OCP\EventDispatcher\Event` base; `GenericEvent`, `ABroadcastedEvent` (forwarded to federated servers), `IEventListener` (`IEventListener.php:16`, `handle(Event $event)`), `IWebhookCompatibleEvent`, `JsonSerializer` (webhook serialization) — same ns.

### 3.2 Implementation & registration

- Impl: `OC\EventDispatcher\EventDispatcher` (`lib/private/EventDispatcher/EventDispatcher.php:24`); + `ServiceEventListener`, legacy compat shim (`lib/private/EventDispatcher/`). (`lib/public/` = interfaces; `lib/private/` = impl.)
- Apps register listeners **at registration time**, not by patching core: `$context->registerEventListener(LoadSidebar::class, LoadSidebarListener::class)` + priority (ex. `apps/files/lib/AppInfo/Application.php:92-97`, incl. `BeforeNodeRenamedEvent`, `BeforeNodeDeletedEvent`, `CacheEntriesRemovedEvent` priority 1 "to happen before the metadata are deleted"). `EventListenerRegistration.php` applies into dispatcher.
- Core lifecycle events apps hook (evidence `apps/files/lib/AppInfo/Application.php` imports 29–52): `OCP\Files\Events\BeforeNodeRenamedEvent`, `BeforeNodeDeletedEvent`, `BeforeNodeCopiedEvent`, `NodeAddedToFavoriteEvent`, `NodeRemovedFromFavoriteEvent`, `CacheEntriesRemovedEvent`, `OC\Files_Trashbin\Events\MoveToTrashEvent`, `OCA\Files\Event\LoadSidebar`, `LoadSearchPlugins`, `RenderReferenceEvent`, + user login (`UserFirstTimeLoggedInListener`). Nav registration: `OCP\Navigation\Events\LoadAdditionalEntriesEvent` (`lib/public/Navigation/Events/LoadAdditionalEntriesEvent.php`).
- App enable/disable themselves are events: `AppEnableEvent`/`AppDisableEvent` + legacy `ManagerEvent` (`AppManager.php:719-723, 811-816`).

### 3.3 Why this matters for parity

Event bus = *only* supported way app observes/extends core behavior (files changed, user logged in, nav rendered, settings page built). Reimplementation needs typed pub/sub w/ priorities + lazy/service-based listeners for app compatibility.

---

## 4. Integration surfaces apps use

- **Settings**: declarative via info.xml `<settings><admin>/<personal>/<admin-delegation>` → registered by `AppManager::loadApp` into `ISettingsManager` (`AppManager.php:580-617`; `lib/private/Settings/Manager.php::registerSection`@61, `registerSetting`@138). Programmatic: `OCP\Settings\ISettings` (`ISettings.php:20 getForm()`, `:26 getSection()`, `:36 getPriority()`); also `IDelegatedSettings`, `ISubAdminSettings`, `IIconSection`, newer `IDeclarativeManager`/`IDeclarativeSettingsForm` (via `registerDeclarativeSettings`, `RegistrationContext.php:491`).
- **Navigation**: declarative via info.xml `<navigations>` (see `apps/dashboard/appinfo/info.xml`) → consumed by `OC\NavigationManager` (`lib/private/NavigationManager.php`: `add(array|callable $entry)`@95, `getAll(string $type='link')`@147, `setActiveEntry`@226, `getDefaultEntryIds`@475, `setUnreadCounter`@413 — badges/counters part of entry model). `INavigationEntry` absent under `lib/public/Navigation` in v36 (only `Events/LoadAdditionalEntriesEvent.php`); entries = arrays/callables now.
- **Dashboard widgets**: `registerDashboardWidget($widgetClass)` (`RegistrationContext.php:227`); interfaces `OCP\Dashboard\IWidget` (`IWidget.php`: `getId`@27, `getTitle`@33, `getOrder`@39, `getIconClass`@52, `getUrl`@58, `load`@64), `IAPIWidget` (`getItems(string $userId, ?string $since, int $limit = 7)`@24), `IAPIWidgetV2` (`getItemsV2` → `WidgetItems`, 24), `IButtonWidget`, `IConditionalWidget`, `IReloadableWidget`. Ex. registration: `OCA\Files\Dashboard\FavoriteWidget` (`apps/files/lib/AppInfo/Application.php:47`). Dashboard aggregates via `OCP\Dashboard\IManager` (`lib/public/Dashboard/IManager.php`).
- **Capabilities advertisement**: `OCP\Capabilities\ICapability::getCapabilities()` (`ICapability.php:39`) → registered via `registerCapability` (`RegistrationContext.php:211`) → aggregated by `CapabilitiesManager` (`CapabilitiesManager.php:41`) → served at `/ocs/v2.php/cloud/capabilities`. `IInitialStateExcludedCapability`/`IPublicCapability` variants control *when* visible (public vs initial-state vs logged-in).
- **Background jobs**: `OCP\BackgroundJob\IJobList` (`IJobList.php`): `add(IJob|string $job, mixed $argument)`@43, `scheduleAfter(string $job, int $runAfter, mixed $argument)`@56, `remove`/`removeById`@65/73, `has`@82, `getJobs`/`getJobsIterator`@92/101, `getNext(bool $onlyTimeSensitive, ?array $jobClasses)`@111. Jobs persisted in `oc_jobs` (schema `core/Migrations/Version13000Date20170718121200.php:474-512`: `id`, `class`, `argument`, `last_run`, `last_checked`, `reserved_at`, `execution_duration`; indexes `job_class_index`, `job_lastcheck_reserved`). Execution: `cron.php` (`cron.php:37` `CronService`) + repair steps; `job_runs` (later core migration) = run history.
- **Client discovery of all this**: capabilities endpoint (above), nav entries (server-rendered + `LoadAdditionalEntriesEvent`), dashboard widget list (OCS/dashboard API), app list via provisioning API (`apps/provisioning_api/lib/Controller/AppsController.php`: `getApps`@55 w/ filter, `getAppInfo`@85, `enable`@109, `disable`@140), + settings pages (sections registered at load). Login-flow/app-password tokens: `core/Controller/AppPasswordController.php`, `ClientFlowLoginV2Controller.php` (table `login_flow_v2`, core migration — see §5.4).

---

## 5. Core DB schema

### 5.1 How migrations work

- Doctrine-based `MigrationService` (`lib/private/DB/MigrationService.php`): core migrations `core/Migrations/` ns `OC\Core\Migrations` (71–72); **app migrations** `<app>/lib/Migration/` ns `<App>\Migration` (78–79). `createMigrationTable()`@114 → tracking table `migrations` (prefixed → `oc_migrations`; `getMigrationsTableName`@308) recording executed versions; `getMigratedVersions`@183, `getAvailableVersions`@204, `sortMigrations`@211, `migrate($to='latest', $schemaOnly)`@395, `migrateSchemaOnly`@419. Fresh install runs whole migration chain from first version (13000) — no baseline SQL dump anywhere in repo (verified: zero `.sql` outside 3rdparty; zero `CREATE TABLE` in `lib/`).
- Schema changes via `ISchemaWrapper`/Doctrine table objects inside `SimpleMigrationStep::changeSchema()` closures (ex. `core/Migrations/Version13000Date20170705121758.php:24-37` — creates `personal_sections`).
- Initial baseline for classic core tables = `core/Migrations/Version13000Date20170718121200.php` (1032 lines) — creates `appconfig`@53, `storages`@73, `mounts`@95, `mimetypes`@140, `filecache`@156, `group_user`@250, `group_admin`@266, `groups`@282, `preferences`@292, `properties`@316, `share`@370, `jobs`@474, `users`@513, `authtoken`@532, `bruteforce_attempts`@599, `vcategory`@637, `vcategory_to_object`@667, `systemtag`@690, `systemtag_object_mapping`@717, `systemtag_group`@744, `file_locks`@758, `comments`@785, `comments_read_markers`@855, `admin_sections`@897, `admin_settings`@917, `personal_sections`@943, `personal_settings`@963, `accounts`@989.
- Table prefix `oc_` at runtime: `DBConnectionFactory::DEFAULT_DBTABLEPREFIX = 'oc_'` (`lib/private/DB/ConnectionFactory.php:32`), via `dbtableprefix` config (209). So `oc_filecache`, `oc_users` etc. = `filecache`, `users`, … in code.
- Adapters `lib/private/DB/`: `Adapter.php`, `AdapterMySQL.php`, `AdapterPgSql.php`, `AdapterOCI8.php`, `AdapterSqlite.php`, `SQLiteMigrator.php`, `OCSqlitePlatform.php` — SQLite first-class backend.

### 5.2 `oc_filecache` column list (central parity surface)

From `core/Migrations/Version13000Date20170718121200.php:156-233`:

| Column | Type | Notes |
|---|---|---|
| `fileid` | BIGINT autoincrement | PK; the `oc:fileid` exposed to clients |
| `storage` | BIGINT | FK `oc_storages.id`; 0 = local |
| `path` | string(4000) | full path within storage |
| `path_hash` | string(32) | md5 of path; uniqueness component |
| `parent` | BIGINT | parent `fileid` (0 = storage root) |
| `name` | string(250) | basename |
| `mimetype` | BIGINT | FK `oc_mimetypes.id` |
| `mimepart` | BIGINT | FK `oc_mimetypes.id` (top-level part) |
| `size` | bigint | |
| `mtime` | BIGINT | mtime as int |
| `storage_mtime` | BIGINT | mtime as stored in backend |
| `encrypted` | integer | 0/1 (encryption app flag) |
| `unencrypted_size` | bigint | |
| `etag` | string(40) | file etag (sync-client parity surface) |
| `permissions` | integer | bitmask of DAV+ permissions |
| `checksum` | string(255) | e.g. `SHA1:xxx` / `adler32:xxx` |

Constraints/indexes (216–232): PK `fileid`; **unique `(storage, path_hash)`** (`fs_storage_path_hash` — dedupe/identity key); indexes `(parent,name)` (`fs_parent_name_hash`), `(storage,mimetype)`, `(storage,mimepart)`, `(storage,size,fileid)`, `(fileid,storage,size)`, `(parent)`, `(name)`, `(mtime)`, `(size)`, + 64-char-prefix `(storage,path)` on non-Postgres. Later core migrations add `filecache_extended` (storage-side extra metadata) + repair-index listeners (`core/Listener/AddMissingIndicesListener.php`).

### 5.3 Core-owned tables (one line each)

From createTable inventory across `core/Migrations/*`:

- `appconfig` — per-app KV config; holds `enabled`, `installed_version` (app enable/install state).
- `storages`/`storages_credentials` — external storage backends (id, root, backend class; creds encrypted).
- `mounts` — legacy mount point table.
- `mimetypes` — id → mimetype string (filecache refs).
- `filecache`/`filecache_extended` — filesystem index (see 5.2).
- `file_locks` — DAV lock records.
- `file_metadata`/`files_metadata`/`files_metadata_index` — per-file metadata (systemtags etc.).
- `users`/`groups`/`group_user`/`group_admin` — identity & membership.
- `preferences` — user/app-scoped KV preference store (`configvalue`, `appid`, `userid`, `prefer` etc.).
- `properties` — generic entity attributes (entityId, propertyName, type, value, shareid, fileid, uri).
- `share` (+ `share_external`, `share_user_status`, `sharing_share`, `sharing_share_sources/recipients/permissions/properties/instance_map`, `sharing_classmap` later) — sharing system (link/user/group/federated shares, new share schema).
- `authtoken` — web auth tokens (client flow, app tokens).
- `bruteforce_attempts` — login throttling.
- `vcategory`, `vcategory_to_object` — legacy "categories" (calendar categories).
- `systemtag`, `systemtag_object_mapping`, `systemtag_group` — tagging (core schema; `systemtags` app logic; app ships migrations too).
- `comments`, `comments_read_markers` — comment threads per entity (core schema; `comments` app logic).
- `jobs` (+ `job_runs`, `job_classes_registry` later) — background job queue.
- `accounts`/`accounts_data` — federated cloud (OCM) accounts.
- `admin_sections`/`admin_settings`/`personal_sections`/`personal_settings` — settings framework storage (section metadata + rendered values).
- `credentials`, `direct_edit`, `webauthn`, `remember_login_tokens`, `login_flow_v2`, `ratelimit_entries`, `trusted_servers`, `known_users`, `user_status`, `user_transfer_owner`, `twofactor_providers`, `twofactor_backupcodes`, `previews`, `preview_versions`, `preview_locations`, `collres_collections/collres_resources/collres_accesscache`, `sec_signatory`, `schedulingobjects`, `llm_tasks`, `taskprocessing_tasks`, `text2image_tasks`, `textprocessing_tasks`, `migrations` (version tracking).
- `login_flow_v2` — Login Flow v2 state (flow my-jcloud's `/index.php/login/v2` mirrors).

### 5.4 Core-owned vs app-owned tables

- Core-owned: everything in `core/Migrations/` (list above). Notably `share`, `systemtag*`, `comments*`, `vcategory*`, `credentials`, `collres_*` in *core* schema even though feature logic in bundled apps (`files_sharing`, `systemtags`, `comments`, …) — apps add/alter via own `lib/Migration`.
- App-owned examples (verified createTable calls): `apps/user_ldap` (`ldap_group_mapping`), `twofactor_backupcodes`, `user_status`, `webauthn`, plus `webhook_listeners`, `files_reminders`, `files_versions`, `files_trashbin` tables from later migrations.
- Apps ship migrations in `<app>/lib/Migration/` w/ version-tagged classes (ex. `apps/user_ldap/lib/Migration/Version1130Date20220110154718.php`, `Version1190Date20230706134109.php`) or ad-hoc repair migrations (`SetMasterKeyStatus.php`, `UUIDFixGroup.php`, `GroupMappingMigration.php`) — `MigrationService` picks up per app (78–79), `markAsExecuted`@298 records in shared `oc_migrations` w/ app's version string. `getMigration(string $alias)`@331 resolves legacy aliases.

---

## 6. App installation mechanics

### 6.1 `occ app:install`

- `core/Command/App/Install.php` (`execute`@61): (1) `getAppPath` → if found "already installed", exit 1; (2) `Installer::downloadApp($appId, --allow-unstable)`; (3) `Installer::installApp($appId, $forceEnable)`; (4) print version; (5) `enableApp` unless `--keep-disabled`. Siblings: `Disable.php`, `Enable.php`, `Remove.php`, `Update.php`, `ListApps.php`, `GetPath.php` in `core/Command/App/`.
- `Installer` (`lib/private/Installer.php`): downloads app tarball from store; validates cert-chain + **signature**: `openssl_verify(..., base64_decode($app['releases'][0]['signature']), $certificate, OPENSSL_ALGO_SHA512)`@244, CRL check@189, rejects "App with id %s has invalid signature"@340. After unpacking runs `<repair-steps><install>` + app's `lib/Migration` via `MigrationService` (legacy `appinfo/install.php` supported, deprecated — warning 564-569). Install target dir = `APPSROOTS` entry (137, 426, 501).
- `enableApp` (above) writes `oc_appconfig` + dispatches events; app's `IBootstrap::register/boot` runs on next request via `Coordinator`.

### 6.2 App store vs bundled apps

- **Bundled apps** ship inside `apps/` w/ server release, version-locked (`min-version`/`max-version` in info.xml, ex. `min-version="36" max-version="36"` in `apps/dashboard/appinfo/info.xml`), enabled by default (some "always enabled", `getAlwaysEnabledApps` `AppManager.php:255`/`getAutoDisabledApps`@391; `isShipped` `IAppManager.php:229`).
- **Store apps** downloaded at runtime by `appstore` app (`apps/appstore/`, bundled *catalog/browser* app, not store itself): `apps/appstore/lib/Controller/ApiController.php` — `listCategories()`@80 (`#[ApiRoute(verb:'GET', url:'/api/v1/apps/categories')]`@79), `listApps(bool $details)`@101, `enableApp`@174, `disableApp`@214, `uninstallApp`@237, `updateApp`@271, `enableBundle`@300 (installs bundle at once), + `fetchApps()`@332 pulls remote catalog, `USERCONTENT_PROXY_URL = 'https://usercontent.apps.nextcloud.com/'`@48 (screenshot proxy). Search: `apps/appstore/lib/Search/AppSearch.php`. Download+verify+install delegated to `OC\Installer` (shared w/ `occ` + store UI path).
- Provisioning API exposes app mgmt over OCS: `apps/provisioning_api/lib/Controller/AppsController.php` — `getApps(?string $filter)`@55 (filters `alwaysenabled|appstore|core|disabled|enabled|needsupdate`), `getAppInfo`@85, `enable`@109, `disable`@140. What official clients + admin tools use.
- Signing/verification: store releases carry signature + cert chain (see 6.1); `InfoParser`/`AppStore` surface `<maintainer>`, `<developer>`, `<types>`, `<categories>` for filtering. Bundled apps trusted by shipping w/ server (no per-app signature check).

---

## 7. Synthesis

### 7.1 Minimal first-class app checklist

1. `appinfo/info.xml` per `resources/app-info.xsd`: `<id>`, `<name>`, `<summary>`, `<description>`, `<version>`, `<licence>`, `<author>`, `<namespace>`, `<category>`, `<dependencies><nextcloud min-version max-version/>`.
2. PSR-4 ns rooted at `OCA\<App>\` (or `OCA\<App>\AppInfo\Application`).
3. `Application` class implementing `OCP\AppFramework\Bootstrap\IBootstrap`:
   - `register(IRegistrationContext)`: register services, event listeners, middleware, capabilities, widgets, navigation (declaratively via info.xml or programmatically).
   - `boot(IBootContext)`: run after DI ready (lazy side effects, warm caches).
4. Controllers under `lib/Controller/*Controller.php` w/ `#[ApiRoute]`/OCS route attributes, `#[PublicPage]`/`#[NoCSRFRequired]`/rate-limit attributes as needed; responses via `OCP\AppFramework\Http\*Response`; OCS endpoints via `OCSController` subclass.
5. If stateful: own tables via `lib/Migration/Version<NNNN>Date<Timestamp>.php` (Doctrine schema-change style), tracked in `oc_migrations`; own config via `IAppConfig` (`oc_appconfig`).
6. Integration choices as needed: settings sections (info.xml or `ISettings`), navigation entries (info.xml), dashboard widget (`IWidget`/`IAPIWidget`), capabilities (`ICapability`), background jobs (`IJobList` + `oc_jobs`), event listeners (`IEventListener` + `registerEventListener`).
7. For sync-client compat: participate in file cache/etag/permissions model (`oc_filecache` parity), OCS envelope semantics for client APIs.

### 7.2 Key abstractions a Rust/SQLite reimplementation must mirror

1. **App registry**: filesystem-discovered app dirs + `info.xml` parsing (typed manifest: id/ns/version/deps/categories/navigations/settings), enable-state per-app KV row (`appconfig`: `enabled`, `installed_version`), always-enabled/auto-disabled bookkeeping, per-user/group visibility filters, multi-root lookup w/ newest-version-wins.
2. **Bootstrap/DI model**: two-phase per-app protocol — *register* (collect service factories, event listeners, middleware, extension points; apply after all apps register) then *boot* (services resolvable). In Rust = registrar trait + extension-point registry, not eager trait objects.
3. **Event bus**: typed events w/ class-derived names, priorities, service/lazy listeners; core must emit lifecycle events (node added/renamed/deleted, user login, app enable/disable, nav load) so apps hook w/o patches.
4. **Routing/middleware**: convention+attribute route discovery (controller-class scan), per-app middleware chain, CSRF/session/rate-limit/CORS middlewares keyed off route attributes, public-page bypass path.
5. **OCS envelope**: `{meta:{status,statuscode,message},data}` responses w/ 996–999 pseudo-status mapping (legacy client compat), `/ocsapp` prefix convention, OCS content negotiation.
6. **Capabilities system**: aggregated per-server capability tree from registered providers, public vs logged-in vs initial-state visibility tiers, served at `/ocs/v2.php/cloud/capabilities` — clients feature-detect through this.
7. **Job scheduling**: durable `jobs` table (class, serialized argument, last_run/last_checked/reserved_at, execution duration) + cron-style scheduler w/ single-worker reservation semantics (`reserved_at` as lock) — parity requires same "reserved_at acts as lease" behavior.
8. **Settings storage**: two distinct stores — `preferences` (user KV), `appconfig` (app KV), `personal_settings`/`admin_settings` + sections tables (rendered settings framework w/ priority-ordered sections) + per-app sections merging into one admin/personal UI.
9. **Navigation entries**: server-assembled app menu w/ order/role/unread-counter semantics.
10. **Migration tracking**: single `migrations` table recording executed version strings across core *and* per-app migration ns, applied in sorted version order, schema-change-only vs data phases.
11. **`oc_filecache` parity**: exact column set + unique `(storage, path_hash)` constraint + index set, since every sync client's delta/etag/checksum flows depend on it (plus `mimetypes`, `share` permission bitmasks, `properties` for extensible attributes).
12. **Proxy auth surface**: trust of `Remote-User`/`Remote-Groups` headers on non-public routes, + Login Flow v2 token exchange (`login_flow_v2` state) for Nextcloud clients — exact surfaces my-jcloud already targets.

### 7.3 Surprises / corrections to common assumptions

- `IBootstrap` (register+boot) fully replaced old `Application` class lifecycle; stray `appinfo/app.php` now only logs error, not executed.
- **No baseline SQL dump**: fresh install runs entire Doctrine migration chain from version 13000 (first migration `Version13000Date20170705121758.php`), so "schema" = 99+ migration files, not one `schema.sql`.
- Route declarations = PHP **attributes** (`#[ApiRoute]` etc. under `lib/public/AppFramework/Http/Attribute/`), collected by reflection in `Router::getAttributeRoutes` — not docblock annotations, not central routes file.
- `share`, `systemtag*`, `comments*`, `vcategory*` tables **core-created** even though feature apps bundled separately; app-owned tables the exception (user_ldap, twofactor_backupcodes, user_status, …).
- `appstore` app in `apps/` = only catalog browser/UI; download+signature verification in `lib/private/Installer.php` (openssl SHA512 verify against cert chain + CRL), shared by `occ app:install` + store.
- `OCP\App\IApp` no longer exists as application interface (only `IApp` interfaces = `OCP\Notification\IApp`, `OCP\Files\IAppData`); "app object" abstraction = `IAppManager` + `IBootstrap`.
- Navigation entries = plain arrays/callables (`INavigationManager::add(array|callable)`); old `INavigationEntry` interface gone from `lib/public/Navigation` in v36.
- `OCSMiddleware` + friends mean OCS routes dispatched through same app-framework stack as regular routes (w/ `/ocsapp` prefixing for app OCS collections), not separate subsystem.
- App enable state can be JSON list of group ids, not just yes/no — per-group app availability first-class feature (`enableAppForGroups`, `checkAppForGroups`).