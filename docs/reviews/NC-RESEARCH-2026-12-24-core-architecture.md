<!-- TOC -->
- [Nextcloud Core Architecture — Findings (source: local clone of nextcloud/server, v36)](#nextcloud-core-architecture-findings-source-local-clone-of-nextcloud-server-v36)
  - [1. App lifecycle & registration](#1-app-lifecycle-registration)
    - [1.1 Where apps live and how they are discovered](#1-1-where-apps-live-and-how-they-are-discovered)
    - [1.2 appinfo/info.xml structure](#1-2-appinfo-info-xml-structure)
    - [1.3 Application / AppInfo classes and the bootstrap protocol](#1-3-application-appinfo-classes-and-the-bootstrap-protocol)
    - [1.4 Enable/disable semantics and persistence](#1-4-enable-disable-semantics-and-persistence)
    - [1.5 Dependency resolution](#1-5-dependency-resolution)
    - [1.6 DI container & services registration](#1-6-di-container-services-registration)
    - [1.7 "App as unit of extensibility" summary](#1-7-app-as-unit-of-extensibility-summary)
  - [2. Routing & HTTP surface](#2-routing-http-surface)
    - [2.1 Front controllers and entry points](#2-1-front-controllers-and-entry-points)
    - [2.2 Route registration — attributes, not annotations](#2-2-route-registration-attributes-not-annotations)
    - [2.3 Middleware stack](#2-3-middleware-stack)
    - [2.4 OCSController vs regular controllers; OCS envelope](#2-4-ocscontroller-vs-regular-controllers-ocs-envelope)
  - [3. Event system](#3-event-system)
    - [3.1 Public contract](#3-1-public-contract)
    - [3.2 Implementation & registration](#3-2-implementation-registration)
    - [3.3 Why this matters for parity](#3-3-why-this-matters-for-parity)
  - [4. Integration surfaces apps use](#4-integration-surfaces-apps-use)
  - [5. Core DB schema](#5-core-db-schema)
    - [5.1 How migrations work](#5-1-how-migrations-work)
    - [5.2 oc_filecache column list (the central parity surface)](#5-2-oc-filecache-column-list-the-central-parity-surface)
    - [5.3 Core-owned tables (one line each)](#5-3-core-owned-tables-one-line-each)
    - [5.4 Core-owned vs app-owned tables](#5-4-core-owned-vs-app-owned-tables)
  - [6. App installation mechanics](#6-app-installation-mechanics)
    - [6.1 occ app:install](#6-1-occ-app-install)
    - [6.2 App store vs bundled apps](#6-2-app-store-vs-bundled-apps)
  - [7. Synthesis](#7-synthesis)
    - [7.1 What a minimal first-class app must provide (checklist)](#7-1-what-a-minimal-first-class-app-must-provide-checklist)
    - [7.2 Key abstractions a Rust/SQLite reimplementation must mirror for parity](#7-2-key-abstractions-a-rust-sqlite-reimplementation-must-mirror-for-parity)
    - [7.3 Surprises / corrections to common assumptions](#7-3-surprises-corrections-to-common-assumptions)
<!-- /TOC -->

# Nextcloud Core Architecture — Findings (source: local clone of nextcloud/server, v36)

Clone root: `/home/jgtaylor/.hermes/profiles/rust-debian-packager/cache/scratch/research/nc-server`
Version: `$OC_Version = [36, 0, 0, 5]` (`version.php:17`), i.e. Nextcloud 36.0.0 dev.
All paths below are relative to that clone root. Line citations are from that checkout.

---

## 1. App lifecycle & registration

### 1.1 Where apps live and how they are discovered

- Apps live in `apps/<appid>/` directories (33 bundled in this tree, e.g. `apps/files`, `apps/dashboard`, `apps/appstore`). Discovery is directory scanning: `AppManager::getAllAppsInAppsFolders()` (`lib/private/App/AppManager.php:218`) iterates `\OC::$APPSROOTS` and treats any directory containing `appinfo/info.xml` as an app (lines 218–240). There is no manifest registry file — the filesystem *is* the registry.
- Apps can also be discovered in additional roots (`\OC::$APPSROOTS` is an array, `lib/private/Installer.php:137` iterates it the same way), which is how the app-store downloads a second copy into a data-directory root; `AppManager::findAppInDirectories()` (`lib/private/App/AppManager.php:865`) picks the newest version when an app id exists in multiple roots (lines 865–890, "If multiple copies are found, the apps root the latest version is returned").
- `core` is a pseudo-app: `getAppPath('core')` returns `<serverroot>/core` (`lib/private/App/AppManager.php:830-836`).

### 1.2 `appinfo/info.xml` structure

Schema: `resources/app-info.xsd` (store apps) and `resources/app-info-shipped.xsd` (bundled apps). Required elements per the XSD: `<id>` is mandatory (`resources/app-info.xsd:12`); `InfoParser` (`lib/private/App/InfoParser.php`) normalizes: defaults `types` to `[]` (line 67) and `dependencies` to `[]` with a `dependencies.backend` sub-array (lines 124–128), coerces navigation `name`/`route` (lines 231–233, 299–302).

Key elements observed in real info.xml files (e.g. `apps/dashboard/appinfo/info.xml`, `apps/appstore/appinfo/info.xml`):

- `<id>`, `<name>`, `<summary>`, `<description>` (CDATA), `<version>`, `<licence>`, `<author>`, `<namespace>` (PHP namespace root; built as `OCA\<App>\AppInfo\Application` via `App::buildAppNamespace`, `lib/public/AppFramework/App.php:43`), `<category>`, `<bugs>`, `<dependencies><nextcloud min-version max-version/></dependencies>`.
- `<navigations>` — declarative app-menu entries: `<navigation><name>Dashboard</name><route>dashboard.dashboard.index</route><icon>dashboard.svg</icon><order>-10</order></navigation>`; also `role="admin"` and `type="settings"` attributes (`apps/appstore/appinfo/info.xml` navigation block).
- `<settings>` with `<admin>`, `<admin-section>`, `<admin-delegation>`, `<admin-delegation-section>`, `<personal>`, `<personal-section>` sub-elements — consumed at load time (see 1.4).
- `<activity>` with `<filters>`, `<settings>`, `<providers>` — consumed at load time (`lib/private/App/AppManager.php:557-578`).
- `<collaboration><plugins type="collaborator-search" share-type="...">Class</plugins>` — consumed at load time (lines 580–595).
- `<repair-steps>` (install/post-install/uninstall) — executed by `Installer`/`AppManager::executeRepairSteps` (disable path cites line 809).

### 1.3 Application / AppInfo classes and the bootstrap protocol

- There is **no `Application` base class with `preBoot()/boot()` anymore**. The public contract is `OCP\AppFramework\Bootstrap\IBootstrap` (`lib/public/AppFramework/Bootstrap/IBootstrap.php:15-34`) with two methods: `register(IRegistrationContext $context)` and `boot(IBootContext $context)`. `loadApp()` logs an error if a legacy `appinfo/app.php` still exists: "/appinfo/app.php is not supported anymore, use \OCP\AppFramework\Bootstrap\IBootstrap on the application class instead" (`lib/private/App/AppManager.php:548-553`).
- Concrete apps implement it on `<Namespace>\AppInfo\Application` — e.g. `apps/files/lib/AppInfo/Application.php` (imports `OCP\AppFramework\App`, `IBootstrap`, and registers capabilities/listeners/widgets, lines 85–97).
- `AppManager::loadApp()` (`lib/private/App/AppManager.php:529`) flow:
  1. Marks app loaded; resolves app path (`getAppPath`, throws → logged + skipped, lines 536–545).
  2. Registers PSR-4 autoloading for the app namespace (`registerAppsAutoloading`, line 547; `registerAutoloading` at line 660).
  3. Hands off to `OC\AppFramework\Bootstrap\Coordinator::bootApp($app)` (line 555).
  4. Parses `info.xml` via `getAppInfo()` and registers the declarative pieces found there (activity filters/settings/providers lines 557–578; settings admin/personal sections + delegation lines 580–617; collaboration plugins lines 619–637).
- `Coordinator` (`lib/private/AppFramework/Bootstrap/Coordinator.php`):
  - `runInitialRegistration()` (line 46) registers *all* enabled apps' `register()` methods in one pass; `runLazyRegistration($appId)` (line 55) registers a single app on demand.
  - `registerApps()` (line 62): for each app — set up autoloader (line 73), instantiate the `Application` class (lines 96–106), call `$application->register($this->registrationContext->for($appId))` (line 109), then *apply* all collected registrations after every app's `register()` has run (lines 123–133) — so app A can reference a service that app B registers, as long as both are loaded in the same pass.
  - `bootApp()` (line 141) creates/boots the app instance so `boot()` can query ready services; `isBootable()` (line 179).
- `RegistrationContext` (`lib/private/AppFramework/Bootstrap/RegistrationContext.php`, 1272 lines) is the full extension-point catalog an app can use from `register()`. Each `for($appId)` returns a scoped registrar (lines 202–210). Confirmed registration methods (with line numbers): `registerCapability` (211), `registerCrashReporter` (219), `registerDashboardWidget` (227), `registerService` (235), `registerServiceAlias` (245), `registerParameter` (254), `registerEventListener` (263), `registerMiddleware` (273), `registerSearchProvider` (282), `registerAccountScopedSearchProvider` (290), `registerAlternativeLogin` (298), `registerAlternativeLoginProvider` (306), `registerInitialStateProvider` (314), `registerWellKnownHandler` (322), `registerSpeechToTextProvider` (330), `registerTextProcessingProvider` (337), `registerTextToImageProvider` (345), `registerTemplateProvider` (353), `registerTranslationProvider` (361), `registerNotifierService` (369), `registerTwoFactorProvider` (377), `registerPreviewProvider` (385, takes a mime regex), `registerCalendarProvider` (394), `registerReferenceProvider` (402), `registerProfileLinkAction` (410), `registerTalkBackend` (418), `registerCalendarResourceBackend` (426), `registerTeamResourceProvider` (434), `registerCalendarRoomBackend` (442), `registerUserMigrator` (450), `registerSensitiveMethods` (458), `registerPublicShareTemplateProvider` (467), `registerSetupCheck` (475), `registerSystemReportSection` (483), `registerDeclarativeSettings` (491), `registerTaskProcessingProvider` (499), `registerTaskProcessingTaskType` (507). Supporting registration classes live in `lib/private/AppFramework/Bootstrap/`: `ServiceRegistration.php`, `ServiceAliasRegistration.php`, `EventListenerRegistration.php`, `MiddlewareRegistration.php`, `ParameterRegistration.php`, `PreviewProviderRegistration.php`, `ServiceFactoryRegistration.php`, plus `BootContext.php`, `FunctionInjector.php`.
- The legacy base class `OCP\AppFramework\App` (`lib/public/AppFramework/App.php`) still exists: `buildAppNamespace` (line 43), constructor (line 52) that bootstraps the old query-resolver style, `getContainer()` (line 105), `dispatch($controllerName, $methodName)` (line 117) — the entry point the router calls into for classic dispatch.
- `OCP\App\IAppManager` (`lib/public/App/IAppManager.php`) is the stable public contract; methods confirmed: `getAppInfo` (39), `getAppVersion` (58), `isEnabledForUser` (86), `isInstalled` (98), `isEnabledForAnyone` (105), `isDefaultEnabled` (116), `loadApp` (123), `isAppLoaded` (130), `enableApp` (140), `hasProtectedAppType` (149), `enableAppForGroups` (160), `disableApp` (169), `getAppPath` (178), `getAppWebPath` (188), `getEnabledAppsForUser` (197), `getInstalledApps` (206, deprecated alias of getEnabledApps), `getEnabledApps` (216), `clearAppsCache` (222), `isShipped` (229), `loadApps` (241), `isType` (249), `getAlwaysEnabledApps` (255), `getDefaultEnabledApps` (261), `getEnabledAppsForGroup` (268), `getAppRestriction` (275), `getDefaultAppForUser` (292), `getDefaultApps` (302).
- Note: `OCP\Notification\IApp` (`lib/public/Notification/IApp.php:15`) is a *different* `IApp` — notification-app contract (`notify`, `markProcessed`, `getUserScopeObject`). There is no `OCP\App\IApp` "application interface" in v36; the `IApp`-as-application abstraction was replaced by `IBootstrap`.

### 1.4 Enable/disable semantics and persistence

- App enable state is stored **in the DB**, not in config files: `oc_appconfig` row `(appid='X', configkey='enabled', configvalue='yes'|'no'|json-group-ids)`. `AppManager::getEnabledAppsValues()` (`lib/private/App/AppManager.php:170-190`) reads via `AppConfig::searchValues('enabled', ...)`, overlays `getAlwaysEnabledApps()`, and filters out `'no'`. `installed_version` (also an appconfig value) marks installation.
- `enableApp()` (line 703): requires app installed (`installed_version` set, else `InvalidArgumentException`), optionally overwrites the Nextcloud-version requirement (`overwriteNextcloudRequirement`, line 507), sets cache + `appconfig.enabled='yes'`, dispatches typed `AppEnableEvent` *and* legacy `ManagerEvent::EVENT_APP_ENABLE`, clears caches, migrates config-lexicon keys (lines 703–725).
- `disableApp()` (line 792): throws if always-enabled; remembers the previous value for auto-disable (lines 797–802), sets `enabled='no'`, runs `<repair-steps><uninstall>` from info.xml (lines 805–809), dispatches `AppDisableEvent` + `ManagerEvent` (811–816), clears cache.
- Per-user/per-group enabling: `enabled` configvalue may be a JSON list of group ids (`getEnabledAppsForGroup`, line 312; `checkAppForGroups`, line 464) and per-user restrictions via `IAppAccessFilter` (`lib/public/App/IAppAccessFilter.php`, wired at `getAppAccessFilters`, line 285). `isEnabledForUser` (line 417) / `checkAppForUser` (line 434).
- `isType($app, $types)` (line 359) + `getAppTypes($app)` (line 375): apps can declare `<types><file/><folder/></types>`-style capabilities; `hasProtectedAppType` (line 734) guards apps that own protected types.
- Auto-disabled apps tracked in `getAutoDisabledApps()` (line 391).

### 1.5 Dependency resolution

- `DependencyAnalyzer` (`lib/private/App/DependencyAnalyzer.php:17`): `analyze(array $appInfo, bool $ignoreMax)` (line 34) checks `dependencies.nextcloud` min/max version against the running `ServerVersion`, `dependencies.lib`, `dependencies.ocs` (server OCS version), PHP version (`analyzePhpVersion`, line 110) and architecture (`analyzeArchitecture`, line 136). `isMarkedCompatible` (line 52) short-circuits. Version comparison helpers at lines 67–108 (`normalizeVersions`, `compare`, `compareBigger`, `compareSmaller`).
- In-app dependencies: `dependencies.backend` is a *list of app ids* (normalized in `InfoParser.php:200-201`); `AppManager`/`Installer` order installs/enables by this graph — apps are enabled in dependency order and a missing dependency blocks enabling. `AppStore`/`Installer` also enforce it during download (signature + CRL validation in `lib/private/Installer.php:189, 242-244, 340`).

### 1.6 DI container & services registration

- The DI container is `OC\AppFramework\Utility\SimpleContainer` (`lib/private/AppFramework/Utility/SimpleContainer.php`), with a lazy-object mode toggled by `enable_lazy_objects` config (`lib/OC.php:744`). There is a separate `lib/private/AppFramework/DependencyInjection/DIContainer.php` used for legacy registration files.
- Core services are registered by closures in `Server.php` (`lib/private/Server.php:341+`, hundreds of `registerService(...)` calls; e.g. `userId` 341, `View` 367, `IRootFolder` 406, `IUserFolder` 433, cache factory 516). `Server` implements `OCP\IContainer`.
- Apps register services into their own app container via `RegistrationContext::registerService($name, $factory, $shared)` (`RegistrationContext.php:235`) and `registerServiceAlias` (245); these are collected by `Coordinator` and applied to the global container after all `register()` calls (`Coordinator.php:123-133`). `IAppContainer` (`lib/public/AppFramework/IAppContainer.php`): `getAppName` (32), `getServer` (39), `registerMiddleWare` (47), `registerCapability` (56).
- `IAppConfig` (`lib/public/IAppConfig.php` / `lib/private/AppConfig.php`): key-value per-app config persisted in `oc_appconfig`; methods include `getValue/setValue/searchKeys/searchValues/getAllValues` (e.g. `searchKeys` `lib/private/AppConfig.php:151`, `getAllValues` 266).

### 1.7 "App as unit of extensibility" summary

An app = a directory with `appinfo/info.xml` (metadata + declarative registration) + PSR-4-namespaced `lib/` code implementing `IBootstrap` (programmatic registration of services/listeners/middleware/etc.) + optional `lib/Migration` (own DB schema) + templates/JS/assets served through `IURLGenerator`. Everything an app can do is mediated by the registration context and the public `OCP\*` interfaces — core never knows app names (except a small allow-list in `RouteParser` `lib/private/AppFramework/Routing/RouteParser.php:21-33` for root-URL apps: appstore, cloud_federation_api, core, files_sharing(_raw), files, globalsiteselector, profile, settings, spreed).

---

## 2. Routing & HTTP surface

### 2.1 Front controllers and entry points

- `index.php` (boot → `OC::boot()` → `OC::handleRequest()`, `index.php:19-31`), `remote.php` (WebDAV), `public.php` (public links), `ocs/v2.php` (OCS API), `cron.php` (jobs), `occ` (CLI). `OC::handleRequest()` at `lib/OC.php:1149`.
- App-framework HTTP objects: `OC\AppFramework\Http` extends the public `OCP\AppFramework\Http` status-code class (`lib/private/AppFramework/Http.php:14`).

### 2.2 Route registration — attributes, not annotations

- v36 uses **PHP attributes** under `lib/public/AppFramework/Http/Attribute/`. Confirmed files: `Route.php` (base), `ApiRoute.php`, `OCSRoute`-equivalent via base types, `PublicPage.php`, `NoCSRFRequired.php`, `CORS.php`, `AnonRateLimit.php`, `UserRateLimit.php`, `ARateLimit.php`, `BruteForceProtection.php`, `PasswordConfirmationRequired.php`, `SubAdminRequired.php`, `AuthorizedAdminSetting.php`, `ExAppRequired.php`, `RequestHeader.php`, `StrictCookiesRequired.php`, `NoSameSiteCookieRequired.php`, `UseSession.php`, `IgnoreOpenAPI.php`, `OpenAPI.php`, `AppApiAdminAccessWithoutUser.php`, `NoTwoFactorRequired.php`.
- Route discovery is reflection-based in `OC\Route\Router::getAttributeRoutes()` (`lib/private/Route/Router.php:479`): for app `X` it scans `<app>/lib/Controller/*Controller.php` (or `core/Controller` for core, line 484), reflects every method, and collects `RouteAttribute::class` instances with `ReflectionAttribute::IS_INSTANCEOF` (lines 506–507). Route names are auto-generated as `"<ControllerClassWithoutSuffix>#<method>"` (line 510), then normalized (e.g. `files_sharing.sharecontroller.downloadshare` → `files_sharing.share.downloadshare`, lines 440–455).
- `loadAttributeRoutes($app)` (line 458) turns the serialized routes into Symfony `RouteCollection`s via `RouteParser`, adds the app's default collection and an OCS collection prefixed `/ocsapp` (lines 458–474, 546–560).
- `RouteParser` (`lib/private/AppFramework/Routing/RouteParser.php`): `parseDefaultRoutes`/`parseOCSRoutes` (lines 29–38); `setupRoutes` accepts a plain array route spec (`Router.php:546-560`) — the legacy `routes.php` array format still works; OCS routes get the `/ocsapp` prefix (line 555).
- `RouteActionHandler` (`lib/private/AppFramework/Routing/RouteActionHandler.php`) bridges Symfony routes to `OC\AppFramework\Http\Dispatcher`, which instantiates the controller from the app's container (`OCP\AppFramework\App::dispatch`, `lib/public/AppFramework/App.php:117`) and invokes the method.

### 2.3 Middleware stack

- `MiddlewareDispatcher` (`lib/private/AppFramework/Middleware/MiddlewareDispatcher.php:19`): ordered list of `Middleware`; `registerMiddleware` (43), `getMiddlewares` (51). Apps can add app-scoped middleware via `registerMiddleware($class, bool $global)` (`RegistrationContext.php:273`) or legacy `IAppContainer::registerMiddleWare` (`lib/public/AppFramework/IAppContainer.php:47`).
- Core middlewares in `lib/private/AppFramework/Middleware/`: `AdditionalScriptsMiddleware`, `CompressionMiddleware`, `InvalidParameterMiddleware`, `NotModifiedMiddleware`, `OCSMiddleware` (OCS-specific: content-type negotiation, OCS status handling), `SessionMiddleware`, plus a `PublicShare/` subdir.
- Security middlewares in `lib/private/AppFramework/Middleware/Security/`: `BruteForceMiddleware`, `CORSMiddleware` (the `#[CORS]` attribute consumer, `lib/private/AppFramework/Middleware/Security/CORSMiddleware.php`), `CSPMiddleware`, `FeaturePolicyMiddleware`, `PasswordConfirmationMiddleware`, `RateLimitingMiddleware` (+ `lib/private/Security/RateLimiting/`).
- Auth gating attributes are honored by the framework: `PublicPage` (no login required), `NoCSRFRequired` (skips CSRF token check; request-token flow still applies), `SubAdminRequired`, `AuthorizedAdminSetting`, `PasswordConfirmationRequired`, `NoTwoFactorRequired`, rate limits (`UserRateLimit`, `AnonRateLimit`, base `ARateLimit`), `RequestHeader` (trusts `Remote-User` etc. — the proxy-auth surface my-jcloud mirrors), `BruteForceProtection`.

### 2.4 OCSController vs regular controllers; OCS envelope

- `OCP\AppFramework\OCSController` (`lib/public/AppFramework/OCSController.php:19`, abstract, extends `ApiController`) defines pseudo-status codes: `RESPOND_UNAUTHORISED = 997` (23), `RESPOND_SERVER_ERROR = 996` (28), `RESPOND_NOT_FOUND = 998` (33), `RESPOND_UNKNOWN_ERROR = 999` (38). OCS endpoints therefore always return HTTP 200 and encode success in the body.
- Envelope implementation: `OC\AppFramework\OCS\V1Response` / `V2Response` (`lib/private/AppFramework/OCS/V1Response.php`, `V2Response.php`). `V2Response::render()` (line 50) builds `{ meta: { status: 'ok'|'failure', statuscode, message, [totalitems], [itemsperpage] }, data }` (lines 53–66); V2 maps OCS pseudo-codes onto real HTTP statuses (`V2Response::getStatus`, lines 28–40). `BaseResponse` (`lib/private/AppFramework/OCS/BaseResponse.php`) is shared plumbing.
- Clients consume `GET /ocs/v2.php/cloud/capabilities` (and per-app OCS routes under `/ocs/v2.php/apps/<app>/...`); server-side: `lib/private/CapabilitiesManager.php:41 getCapabilities(bool $public, bool $initialState)` aggregates all registered `OCP\Capabilities\ICapability` providers (`lib/public/Capabilities/ICapability.php:39 getCapabilities()`), with `registerCapability(Closure)` (line 121) for lazy registration. `lib/private/OCS/CoreCapabilities.php` contributes core capabilities. Apps contribute via `$context->registerCapability(Capabilities::class)` (example: `apps/files/lib/AppInfo/Application.php:85-88`). There is also an OCM (server federation) capability set (`lib/public/OCM/OCMCapabilities.php`).

---

## 3. Event system

### 3.1 Public contract

- `OCP\EventDispatcher\IEventDispatcher` (`lib/public/EventDispatcher/IEventDispatcher.php`): `addListener(string $eventName, callable $listener, int $priority = 0)` (29), `removeListener` (40), `addServiceListener(string $eventName, string $className, int $priority)` (53) — service-listener = class instantiated lazily from the DI container per dispatch, `hasListeners` (62), `dispatch(string $eventName, Event $event)` (74), `dispatchTyped(Event $event)` (86) — typed dispatch infers the event name from the class (modern style).
- `OCP\EventDispatcher\Event` (`lib/public/EventDispatcher/Event.php`) is the base; `GenericEvent`, `ABroadcastedEvent` (events forwarded to federated servers), `IEventListener` (`lib/public/EventDispatcher/IEventListener.php:16`, `handle(Event $event)`), `IWebhookCompatibleEvent`, and a `JsonSerializer` for webhook serialization all live in the same namespace.

### 3.2 Implementation & registration

- Implementation: `OC\EventDispatcher\EventDispatcher` (`lib/private/EventDispatcher/EventDispatcher.php:24`); also `ServiceEventListener` and a legacy `EventDispatcher` compat shim in `lib/private/EventDispatcher/`. (Note: `lib/public/EventDispatcher/` holds the public interfaces; `lib/private/EventDispatcher/` the impl.)
- Apps register listeners **at registration time**, not by patching core: `$context->registerEventListener(LoadSidebar::class, LoadSidebarListener::class)` and with priority `..., 1` (example: `apps/files/lib/AppInfo/Application.php:92-97`, incl. `BeforeNodeRenamedEvent`, `BeforeNodeDeletedEvent`, `CacheEntriesRemovedEvent` with priority 1 "to happen before the metadata are deleted"). `EventListenerRegistration.php` (`lib/private/AppFramework/Bootstrap/EventListenerRegistration.php`) applies these into the dispatcher.
- Core lifecycle events that apps hook (evidence from `apps/files/lib/AppInfo/Application.php` imports, lines 29–52): `OCP\Files\Events\BeforeNodeRenamedEvent`, `BeforeNodeDeletedEvent`, `BeforeNodeCopiedEvent`, `NodeAddedToFavoriteEvent`, `NodeRemovedFromFavoriteEvent`, `CacheEntriesRemovedEvent`, `OC\Files_Trashbin\Events\MoveToTrashEvent`, `OCA\Files\Event\LoadSidebar`, `LoadSearchPlugins`, `RenderReferenceEvent`, plus user login (`UserFirstTimeLoggedInListener`). Navigation also has a registration event: `OCP\Navigation\Events\LoadAdditionalEntriesEvent` (`lib/public/Navigation/Events/LoadAdditionalEntriesEvent.php`).
- App enable/disable themselves are events: `AppEnableEvent`/`AppDisableEvent` + legacy `ManagerEvent` (`lib/private/App/AppManager.php:719-723, 811-816`).

### 3.3 Why this matters for parity

The event bus is the *only* supported way an app observes or extends core behavior (files changed, user logged in, nav rendered, settings page built). A reimplementation needs a typed pub/sub with priorities and lazy/service-based listeners to reach app compatibility.

---

## 4. Integration surfaces apps use

- **Settings**: declarative via `info.xml` `<settings><admin>/<personal>/<admin-delegation>` — registered by `AppManager::loadApp` into `ISettingsManager` (`lib/private/App/AppManager.php:580-617`; `lib/private/Settings/Manager.php::registerSection` line 61, `registerSetting` line 138). Programmatic: implement `OCP\Settings\ISettings` (`lib/public/Settings/ISettings.php:20 getForm()`, `:26 getSection()`, `:36 getPriority()`); also `IDelegatedSettings`, `ISubAdminSettings`, `IIconSection`, and newer `IDeclarativeManager`/`IDeclarativeSettingsForm` (registered via `registerDeclarativeSettings`, `RegistrationContext.php:491`).
- **Navigation**: declarative via `info.xml` `<navigations><navigation><name>/<route>/<icon>/<order></navigation></navigations>` (see `apps/dashboard/appinfo/info.xml`), consumed by `OC\NavigationManager` (`lib/private/NavigationManager.php`: `add(array|callable $entry)` line 95, `getAll(string $type='link')` 147, `setActiveEntry` 226, `getDefaultEntryIds` 475, `setUnreadCounter` 413 — badges/counters are part of the entry model). The `INavigationEntry` interface file is not present under `lib/public/Navigation` in v36 (only `Events/LoadAdditionalEntriesEvent.php`); entries are arrays/callables now.
- **Dashboard widgets**: `registerDashboardWidget($widgetClass)` (`RegistrationContext.php:227`); public interfaces `OCP\Dashboard\IWidget` (`lib/public/Dashboard/IWidget.php`: `getId` 27, `getTitle` 33, `getOrder` 39, `getIconClass` 52, `getUrl` 58, `load` 64), `IAPIWidget` (`getItems(string $userId, ?string $since, int $limit = 7)` line 24), `IAPIWidgetV2` (`getItemsV2` → `WidgetItems`, line 24), `IButtonWidget`, `IConditionalWidget`, `IReloadableWidget`. Example registration: `OCA\Files\Dashboard\FavoriteWidget` imported in `apps/files/lib/AppInfo/Application.php:47`. Dashboard aggregates via `OCP\Dashboard\IManager` (`lib/public/Dashboard/IManager.php`).
- **Capabilities advertisement**: `OCP\Capabilities\ICapability::getCapabilities()` (`lib/public/Capabilities/ICapability.php:39`), registered via `registerCapability` (`RegistrationContext.php:211`), aggregated by `CapabilitiesManager` (`lib/private/CapabilitiesManager.php:41`), exposed at `/ocs/v2.php/cloud/capabilities`. Also `IInitialStateExcludedCapability` / `IPublicCapability` variants (`lib/public/Capabilities/`) control *when* a capability is visible (public vs initial-state vs logged-in).
- **Background jobs**: `OCP\BackgroundJob\IJobList` (`lib/public/BackgroundJob/IJobList.php`): `add(IJob|string $job, mixed $argument)` (43), `scheduleAfter(string $job, int $runAfter, mixed $argument)` (56), `remove`/`removeById` (65/73), `has` (82), `getJobs`/`getJobsIterator` (92/101), `getNext(bool $onlyTimeSensitive, ?array $jobClasses)` (111). Jobs are persisted in `oc_jobs` (schema in `core/Migrations/Version13000Date20170718121200.php:474-512`: `id`, `class`, `argument`, `last_run`, `last_checked`, `reserved_at`, `execution_duration`, indexes `job_class_index` and `job_lastcheck_reserved`). Execution: `cron.php` (`cron.php:37` `CronService`) plus repair steps; there is also a `job_runs` table (created in a later core migration) for run history.
- **How clients discover all this**: capabilities endpoint (above), navigation entries (rendered server-side into the web UI and `LoadAdditionalEntriesEvent`), dashboard widget list (OCS/dashboard API), app list via provisioning API (`apps/provisioning_api/lib/Controller/AppsController.php`: `getApps` line 55 with filter, `getAppInfo` 85, `enable` 109, `disable` 140), and the settings pages themselves (sections registered at load time). Login-flow/app-password tokens: `core/Controller/AppPasswordController.php`, `ClientFlowLoginV2Controller.php` (table `login_flow_v2`, created by a core migration — see §5.4).

---

## 5. Core DB schema

### 5.1 How migrations work

- Doctrine-based `MigrationService` (`lib/private/DB/MigrationService.php`): core migrations live in `core/Migrations/` under namespace `OC\Core\Migrations` (lines 71–72); **app migrations** live in `<app>/lib/Migration/` under `<App>\Migration` (lines 78–79). `createMigrationTable()` (line 114) creates the tracking table named `migrations` (prefixed → `oc_migrations`; `getMigrationsTableName` line 308) recording each executed version; `getMigratedVersions` (183), `getAvailableVersions` (204), `sortMigrations` (211), `migrate($to='latest', $schemaOnly)` (395), `migrateSchemaOnly` (419). On a *fresh install* the whole migration chain from the first version (13000) is executed — there is no separate baseline SQL dump anywhere in the repo (verified: zero `.sql` files outside 3rdparty; zero `CREATE TABLE` strings in `lib/`).
- Schema changes are expressed via `ISchemaWrapper`/Doctrine table objects inside `SimpleMigrationStep::changeSchema()` closures (example: `core/Migrations/Version13000Date20170705121758.php:24-37` — creates `personal_sections`).
- The *initial baseline* migration for the classic core tables is `core/Migrations/Version13000Date20170718121200.php` (1032 lines) — it creates `appconfig` (line 53), `storages` (73), `mounts` (95), `mimetypes` (140), `filecache` (156), `group_user` (250), `group_admin` (266), `groups` (282), `preferences` (292), `properties` (316), `share` (370), `jobs` (474), `users` (513), `authtoken` (532), `bruteforce_attempts` (599), `vcategory` (637), `vcategory_to_object` (667), `systemtag` (690), `systemtag_object_mapping` (717), `systemtag_group` (744), `file_locks` (758), `comments` (785), `comments_read_markers` (855), `admin_sections` (897), `admin_settings` (917), `personal_sections` (943), `personal_settings` (963), `accounts` (989).
- Every table name is prefixed with `oc_` at runtime: `DBConnectionFactory::DEFAULT_DBTABLEPREFIX = 'oc_'` (`lib/private/DB/ConnectionFactory.php:32`), applied via `dbtableprefix` config (line 209). So `oc_filecache`, `oc_users`, etc. are `filecache`, `users`, ... in code.
- Adapters: `Adapter.php`, `AdapterMySQL.php`, `AdapterPgSql.php`, `AdapterOCI8.php`, `AdapterSqlite.php`, `SQLiteMigrator.php`, `OCSqlitePlatform.php` under `lib/private/DB/` — SQLite is a first-class supported backend (relevant for a Rust reimplementation).

### 5.2 `oc_filecache` column list (the central parity surface)

From `core/Migrations/Version13000Date20170718121200.php:156-233`:

| Column | Type | Notes |
|---|---|---|
| `fileid` | BIGINT autoincrement | PK; the `oc:fileid` exposed to clients |
| `storage` | BIGINT | FK to `oc_storages.id`; 0 = local |
| `path` | string(4000) | full path within the storage |
| `path_hash` | string(32) | md5 of path; uniqueness component |
| `parent` | BIGINT | parent `fileid` (0 for root of storage) |
| `name` | string(250) | basename |
| `mimetype` | BIGINT | FK to `oc_mimetypes.id` |
| `mimepart` | BIGINT | FK to `oc_mimetypes.id` (top-level part) |
| `size` | bigint | |
| `mtime` | BIGINT | mtime as int |
| `storage_mtime` | BIGINT | mtime as stored in backend |
| `encrypted` | integer | 0/1 (encryption app flag) |
| `unencrypted_size` | bigint | |
| `etag` | string(40) | file etag (parity surface for sync clients) |
| `permissions` | integer | bitmask of DAV+ permissions |
| `checksum` | string(255) | e.g. `SHA1:xxx` / `adler32:xxx` |

Constraints/indexes (lines 216–232): PK `fileid`; **unique `(storage, path_hash)`** (`fs_storage_path_hash` — the dedupe/identity key); indexes `(parent,name)` (`fs_parent_name_hash`), `(storage,mimetype)`, `(storage,mimepart)`, `(storage,size,fileid)`, `(fileid,storage,size)`, `(parent)`, `(name)`, `(mtime)`, `(size)`, and a 64-char-prefix `(storage,path)` index on non-Postgres. Later core migrations add `filecache_extended` (storage-side extra metadata) and repair-index listeners (`core/Listener/AddMissingIndicesListener.php`).

### 5.3 Core-owned tables (one line each)

From the createTable inventory across `core/Migrations/*`:

- `appconfig` — per-app key/value config; holds `enabled`, `installed_version` (app enable/install state).
- `storages` / `storages_credentials` — external storage backends (id, root, backend class; credentials encrypted).
- `mounts` — legacy mount point table.
- `mimetypes` — id → mimetype string (filecache references).
- `filecache` / `filecache_extended` — the filesystem index (see 5.2).
- `file_locks` — DAV lock records.
- `file_metadata` / `files_metadata` / `files_metadata_index` — per-file metadata (systemtags etc.).
- `users` / `groups` / `group_user` / `group_admin` — identity & membership.
- `preferences` — user/app-scoped key-value preference store (`configvalue`, `appid`, `userid`, `prefer` etc.).
- `properties` — generic entity attributes (entityId, propertyName, type, value, shareid, fileid, uri).
- `share` (+ `share_external`, `share_user_status`, `sharing_share`, `sharing_share_sources/recipients/permissions/properties/permissions/instance_map`, `sharing_classmap` added later) — the sharing system (link shares, user/group shares, federated shares, new share schema).
- `authtoken` — web auth tokens (client flow, app tokens).
- `bruteforce_attempts` — login throttling.
- `vcategory`, `vcategory_to_object` — legacy "categories" (calendar categories).
- `systemtag`, `systemtag_object_mapping`, `systemtag_group` — tagging (tables live in core schema but the `systemtags` app owns the logic; app ships migrations too).
- `comments`, `comments_read_markers` — comment threads per entity (core schema; `comments` app logic).
- `jobs` (+ `job_runs`, `job_classes_registry` later) — background job queue.
- `accounts` / `accounts_data` — federated cloud (OCM) accounts.
- `admin_sections` / `admin_settings` / `personal_sections` / `personal_settings` — settings framework storage (section metadata + rendered settings values).
- `credentials`, `direct_edit`, `webauthn`, `remember_login_tokens`, `login_flow_v2`, `ratelimit_entries`, `trusted_servers`, `known_users`, `user_status`, `user_transfer_owner`, `twofactor_providers`, `twofactor_backupcodes`, `previews`, `preview_versions`, `preview_locations`, `collres_collections/collres_resources/collres_accesscache`, `sec_signatory`, `schedulingobjects`, `llm_tasks`, `taskprocessing_tasks`, `text2image_tasks`, `textprocessing_tasks`, `migrations` (version tracking).
- `login_flow_v2` — Nextcloud Login Flow v2 state (the flow my-jcloud's `/index.php/login/v2` mirrors).

### 5.4 Core-owned vs app-owned tables

- Core-owned: everything in `core/Migrations/` (list above). Notably `share`, `systemtag*`, `comments*`, `vcategory*`, `credentials`, `collres_*` are in the *core* schema even though their feature logic lives in bundled apps (`files_sharing`, `systemtags`, `comments`, ...) — the apps then add/alter via their own `lib/Migration`.
- App-owned examples (verified createTable calls in app code): `apps/user_ldap` (`ldap_group_mapping`), `twofactor_backupcodes` (`twofactor_backupcodes`), `user_status` (`user_status`), `webauthn`, plus `webhook_listeners`, `files_reminders`, `files_versions`, `files_trashbin` tables from later migrations.
- Apps ship migrations in `<app>/lib/Migration/` with version-tagged classes (e.g. `apps/user_ldap/lib/Migration/Version1130Date20220110154718.php`, `Version1190Date20230706134109.php`) or ad-hoc repair migrations (`SetMasterKeyStatus.php`, `UUIDFixGroup.php`, `GroupMappingMigration.php`) — `MigrationService` picks them up per app (lines 78–79), and `markAsExecuted` (298) records them in the shared `oc_migrations` table with the app's version string. `getMigration(string $alias)` (331) resolves legacy aliases.

---

## 6. App installation mechanics

### 6.1 `occ app:install`

- `core/Command/App/Install.php` (`execute`, line 61): (1) `getAppPath` → if found, "already installed", exit 1; (2) `Installer::downloadApp($appId, --allow-unstable)`; (3) `Installer::installApp($appId, $forceEnable)`; (4) print version; (5) `enableApp` unless `--keep-disabled`. Sibling commands: `Disable.php`, `Enable.php`, `Remove.php`, `Update.php`, `ListApps.php`, `GetPath.php` in `core/Command/App/`.
- `Installer` (`lib/private/Installer.php`): downloads the app tarball from the app store; validates a certificate-chain + **signature**: `openssl_verify(..., base64_decode($app['releases'][0]['signature']), $certificate, OPENSSL_ALGO_SHA512)` (line 244), CRL check (line 189), rejects "App with id %s has invalid signature" (line 340). After unpacking it runs `<repair-steps><install>` and the app's own `lib/Migration` via `MigrationService` (legacy `appinfo/install.php` still supported but deprecated — warning at line 564-569). Install target directory is an `APPSROOTS` entry (lines 137, 426, 501).
- `enableApp` (above) writes `oc_appconfig` and dispatches events; the app's `IBootstrap::register/boot` runs on the next request via `Coordinator`.

### 6.2 App store vs bundled apps

- **Bundled apps** ship inside `apps/` in the server release, are version-locked to the server (`min-version`/`max-version` in their info.xml, e.g. `min-version="36" max-version="36"` in `apps/dashboard/appinfo/info.xml`), and are enabled by default (some are "always enabled", `getAlwaysEnabledApps` `AppManager.php:255`/`getAutoDisabledApps` 391; `isShipped` at `IAppManager.php:229`).
- **Store apps** are downloaded at runtime by the `appstore` app (`apps/appstore/`, a bundled *catalog/browser* app, not the store itself): `apps/appstore/lib/Controller/ApiController.php` — `listCategories()` (line 80, `#[ApiRoute(verb:'GET', url:'/api/v1/apps/categories')]` at line 79), `listApps(bool $details)` (101), `enableApp` (174), `disableApp` (214), `uninstallApp` (237), `updateApp` (271), `enableBundle` (300, installs a bundle of apps at once), plus `fetchApps()` (332) pulling the remote catalog and `USERCONTENT_PROXY_URL = 'https://usercontent.apps.nextcloud.com/'` (line 48) proxying screenshots. Search: `apps/appstore/lib/Search/AppSearch.php`. The actual download+verify+install is delegated to `OC\Installer` (used by both `occ` and the store UI path).
- Provisioning API exposes app management over OCS: `apps/provisioning_api/lib/Controller/AppsController.php` — `getApps(?string $filter)` (55, filters `alwaysenabled|appstore|core|disabled|enabled|needsupdate`), `getAppInfo` (85), `enable` (109), `disable` (140). This is what the official clients and admin tools use.
- Signing/verification: store releases carry a signature + certificate chain (see 6.1); `InfoParser`/`AppStore` also surface `<maintainer>`, `<developer>`, `<types>`, `<categories>` for filtering. Bundled apps are trusted by virtue of shipping with the server (no per-app signature check).

---

## 7. Synthesis

### 7.1 What a minimal first-class app must provide (checklist)

1. `appinfo/info.xml` conforming to `resources/app-info.xsd`: `<id>`, `<name>`, `<summary>`, `<description>`, `<version>`, `<licence>`, `<author>`, `<namespace>`, `<category>`, `<dependencies><nextcloud min-version max-version/>`.
2. A PSR-4 namespace rooted at `OCA\<App>\` (or `OCA\<App>\AppInfo\Application`).
3. An `Application` class implementing `OCP\AppFramework\Bootstrap\IBootstrap`:
   - `register(IRegistrationContext)`: register services, event listeners, middleware, capabilities, widgets, navigation (declaratively via info.xml or programmatically).
   - `boot(IBootContext)`: run after DI is ready (lazy side effects, warm caches).
4. Controllers under `lib/Controller/*Controller.php` with `#[ApiRoute]`/OCS route attributes, `#[PublicPage]`/`#[NoCSRFRequired]`/rate-limit attributes as needed; responses via the `OCP\AppFramework\Http\*Response` classes; OCS endpoints via an `OCSController` subclass.
5. If stateful: own tables via `lib/Migration/Version<NNNN>Date<Timestamp>.php` (Doctrine schema-change style), tracked in `oc_migrations`; own config via `IAppConfig` (`oc_appconfig`).
6. Integration choices as needed: settings sections (info.xml or `ISettings`), navigation entries (info.xml), dashboard widget (`IWidget`/`IAPIWidget`), capabilities (`ICapability`), background jobs (`IJobList` + `oc_jobs`), event listeners (`IEventListener` + `registerEventListener`).
7. For sync-client compatibility: participate in the file cache/etag/permissions model (`oc_filecache` parity), OCS envelope semantics for client APIs.

### 7.2 Key abstractions a Rust/SQLite reimplementation must mirror for parity

1. **App registry**: filesystem-discovered app directories + `info.xml` parsing (typed manifest: id/namespace/version/deps/categories/navigations/settings), enable-state persisted as a per-app KV row (`appconfig`: `enabled`, `installed_version`), always-enabled/auto-disabled bookkeeping, per-user/group visibility filters, and multi-root lookup with newest-version-wins.
2. **Bootstrap/DI model**: a two-phase per-app protocol — *register* (collect service factories, event listeners, middleware, extension points; apply after all apps register) then *boot* (services resolvable). In Rust this maps to a registrar trait + an extension-point registry, not eager trait objects.
3. **Event bus**: typed events with class-derived names, priorities, and service/lazy listeners; core must emit lifecycle events (node added/renamed/deleted, user login, app enable/disable, nav load) so apps hook without patches.
4. **Routing/middleware**: convention+attribute route discovery (controller-class scan), per-app middleware chain, CSRF/session/rate-limit/CORS middlewares keyed off route attributes, and a public-page bypass path.
5. **OCS envelope**: `{meta:{status,statuscode,message},data}` responses with the 996–999 pseudo-status mapping (for legacy client compatibility), plus the `/ocsapp` prefix convention and OCS content negotiation.
6. **Capabilities system**: aggregated per-server capability tree assembled from registered providers, with public vs logged-in vs initial-state visibility tiers, served at `/ocs/v2.php/cloud/capabilities` — clients feature-detect through this.
7. **Job scheduling**: durable `jobs` table (class, serialized argument, last_run/last_checked/reserved_at, execution duration) + a cron-style scheduler with single-worker reservation semantics (`reserved_at` as the lock) — parity requires the same "reserved_at acts as lease" behavior.
8. **Settings storage**: two distinct stores — `preferences` (user key-value), `appconfig` (app KV), and `personal_settings`/`admin_settings` + sections tables (rendered settings framework with priority-ordered sections) — plus per-app settings sections that must merge into one admin/personal UI.
9. **Navigation entries**: server-assembled app menu with order/role/unread-counter semantics.
10. **Migration tracking**: a single `migrations` table recording executed version strings across core *and* per-app migration namespaces, applied in sorted version order, with schema-change-only vs data phases.
11. **`oc_filecache` parity**: the exact column set + unique `(storage, path_hash)` constraint + the index set, since every sync client's delta/etag/checksum flows depend on it (plus `mimetypes`, `share` permission bitmasks, `properties` for extensible attributes).
12. **Proxy auth surface**: trust of `Remote-User`/`Remote-Groups` headers on non-public routes, and the Login Flow v2 token exchange (`login_flow_v2` state) for Nextcloud clients — the exact surfaces my-jcloud already targets.

### 7.3 Surprises / corrections to common assumptions

- `IBootstrap` (register+boot) fully replaced the old `Application` class lifecycle; a stray `appinfo/app.php` now only produces a log error, it is not executed.
- There is **no baseline SQL dump**: a fresh install runs the entire Doctrine migration chain from version 13000 (first migration `Version13000Date20170705121758.php`), so the "schema" is 99+ migration files, not one `schema.sql`.
- Route declarations are PHP **attributes** (`#[ApiRoute]` etc. under `lib/public/AppFramework/Http/Attribute/`), collected by reflection in `Router::getAttributeRoutes` — not docblock annotations, and not a central routes file.
- `share`, `systemtag*`, `comments*`, `vcategory*` tables are **core-created** even though their feature apps are bundled separately; app-owned tables are the exception (user_ldap, twofactor_backupcodes, user_status, ...).
- The `appstore` app in `apps/` is only a catalog browser/UI; download+signature verification lives in `lib/private/Installer.php` (openssl SHA512 verify against a cert chain + CRL), shared by `occ app:install` and the store.
- `OCP\App\IApp` no longer exists as an application interface (the only `IApp` interfaces are `OCP\Notification\IApp` and `OCP\Files\IAppData`); the "app object" abstraction is `IAppManager` + `IBootstrap`.
- Navigation entries are plain arrays/callables (`INavigationManager::add(array|callable)`); the old `INavigationEntry` interface is gone from `lib/public/Navigation` in v36.
- `OCSMiddleware` and friends mean OCS routes are dispatched through the same app-framework stack as regular routes (with `/ocsapp` prefixing for app OCS collections), not a separate subsystem.
- App enable state can be a JSON list of group ids, not just yes/no — per-group app availability is a first-class feature (`enableAppForGroups`, `checkAppForGroups`).
