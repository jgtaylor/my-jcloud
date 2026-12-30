//! Binary entry point: loads configuration, initialises the database and
//! session secret, spawns the background sweeps, and binds the HTTP and SSH
//! servers.
use actix_web::{App, HttpServer, web};
use my_jcloud::{api, auth, config, db, telemetry, web as ui, webdav, wopi};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    run().await.map_err(std::io::Error::other)
}

async fn run() -> anyhow::Result<()> {
    // Configuration: optional --config <path>; falls back to
    // /config/config.toml if present; MYJCLOUD_* env vars override all.
    let config_path = config::parse_config_arg(std::env::args().skip(1))?;
    let config = config::AppConfig::load(config_path.as_ref())?;
    config.ensure_data_dirs()?;

    // Observability: build the subscriber from the `[tracing]` config
    // section. Initialised here — after the config load — so the file can
    // shape logging; a config-load failure above is reported on stderr by
    // the runtime instead. RUST_LOG, when set, still overrides the level
    // (quick operational lever without editing the file).
    init_tracing(&config.tracing);
    // Bridge `log` crate output (actix-web request/access/error logs) into
    // the tracing subscriber so the configured verbosity covers everything.
    tracing_log::LogTracer::init().ok();

    tracing::info!(
        data_dir = %config.server.data_dir.display(),
        external_url = %config.server.external_url,
        "configuration loaded"
    );

    let pool = db::init_pool(&config.server.data_dir).await?;

    // Session secret for the local-login fallback channel: use the configured
    // value, or generate and persist one under <data_dir>/db/session_secret.
    let mut config = config;
    auth::sessions::ensure_secret(&mut config)?;
    // Instance id for WebDAV <oc:id> namespacing (the iOS client's
    // splitOcId contract): use the configured value, or generate and
    // persist one under <data_dir>/db/instance_id.
    config::ensure_instance_id(&mut config)?;

    // Drop thumbnail cache entries older than 30 days (the cache is otherwise
    // unbounded: every distinct path/mtime/size/width ever requested stays).
    // Spawned, not run inline (triage E15): a slow filesystem must not delay
    // bind — the staging sweep below already uses this pattern.
    {
        let sweep_dir = config.server.data_dir.clone();
        tokio::spawn(async move {
            my_jcloud::web::files::sweep_thumb_cache(&sweep_dir);
        });
    }

    // Sweep orphaned upload staging files at startup (a server that died
    // mid-upload leaves them behind) and every 6 hours thereafter.
    {
        let sweep_pool = pool.clone();
        let sweep_config = config.clone();
        tokio::spawn(async move {
            loop {
                match my_jcloud::webdav::storage::sweep_stale_parts(&sweep_pool, &sweep_config)
                    .await
                {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(deleted = n, "swept stale upload staging files"),
                    Err(err) => tracing::warn!(%err, "stale upload staging sweep failed"),
                }
                tokio::time::sleep(std::time::Duration::from_secs(6 * 3600)).await;
            }
        });
    }

    // Embedded SSH server for rsync-over-SSH (port 2222 by default).
    if config.ssh_rsync.enabled {
        let ssh_pool = pool.clone();
        let ssh_config = config.clone();
        tokio::spawn(async move {
            if let Err(err) = my_jcloud::ssh_rsync::run(&ssh_config, ssh_pool).await {
                tracing::error!(%err, "ssh/rsync server stopped");
            }
        });
    }

    let bind = format!("{}:{}", config.server.bind_address, config.server.port);
    tracing::info!(%bind, "starting my-jcloud");

    // Shared across workers: one login-throttle budget map (batch-2 item).
    let login_throttle = auth::rate_limit::LoginThrottle::default();
    // Shared across workers: one WOPI signing secret + discovery cache
    // owner (task A5). Cloned per worker so every worker verifies tokens
    // minted by any other worker.
    let wopi_state = wopi::WopiState::new();

    // Traffic/auth telemetry (Phase 2.2, plan task W5): the bounded channel
    // keeps ingestion off the request path (`try_send` drops on overflow),
    // the writer batches inserts in the background, and the pruner enforces
    // the `[admin_logs]` retention policy.
    let (telemetry_handle, telemetry_rx) = telemetry::TelemetryHandle::channel();
    let _telemetry_writer = telemetry::spawn_writer(pool.clone(), telemetry_rx);
    let _telemetry_pruner = telemetry::pruner::spawn_pruner(
        pool.clone(),
        config.admin_logs.retention_days,
        config.admin_logs.max_rows,
    );

    HttpServer::new(move || {
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(config.clone()))
            .app_data(web::Data::new(login_throttle.clone()))
            .app_data(web::Data::new(wopi_state.clone()))
            // The auth choke points (extractor, login, share unlock) look
            // the handle up here; see `record_basic_auth_failure` et al.
            .app_data(web::Data::new(telemetry_handle.clone()))
            // Request/access logging (bridged into tracing by LogTracer in
            // main), so every WebDAV/OCS/UI request shows up in the log.
            .wrap(actix_web::middleware::Logger::default())
            // Gzip for text-like responses (HTML/JSON/XML/PROPFIND). The
            // built-in predicate skips video and raster images, so media
            // streams pass through untouched; `Vary: Accept-Encoding` and
            // `Content-Encoding` are managed by the middleware.
            .wrap(actix_web::middleware::Compress::default())
            // Hardening headers (SEC-ARCH review #7): never let a browser
            // MIME-sniff a response body into a different type. Per-response
            // CSP for inline HTML/SVG is added by the file-serving handlers.
            .wrap(
                actix_web::middleware::DefaultHeaders::new()
                    .add(("X-Content-Type-Options", "nosniff")),
            )
            // Traffic/auth telemetry (Phase 2.2): outermost wrap, so the
            // measured latency covers the full middleware pipeline. With
            // `[admin_logs] enabled = false` the middleware passes every
            // request through untouched.
            .wrap(telemetry::middleware::TrafficTelemetry::new(
                telemetry_handle.clone(),
                &config,
            ))
            .service(api::status::healthz)
            .service(api::status::status_php)
            // Walled-garden probe: the official clients gate uploads on
            // this path answering `204 + empty body` (anything else —
            // including the unknown-path 404 — reads as "walled" and
            // blocks every PUT; IRL Android test 2026-12-29, R-1).
            .service(api::status::walled_garden_probe)
            .service(api::avatar::avatar_index_php)
            .service(api::avatar::avatar_legacy)
            .service(api::avatar::avatar_dav)
            .service(auth::login_flow::login_v2_start)
            .service(auth::login_flow::login_v2_browser)
            .service(auth::login_flow::login_v2_browser_path)
            .service(auth::login_flow::login_v2_poll)
            // WebDAV storage engine
            .service(
                web::resource("/remote.php/dav/files/{username}")
                    .route(web::route().to(webdav::handlers::files_root)),
            )
            .service(
                web::resource("/remote.php/dav/files/{username}/{path:.*}")
                    .route(web::route().to(webdav::handlers::files_path)),
            )
            // DAV-root discovery anchors: `/remote.php/dav[/]` and
            // `/remote.php/dav/files[/]` — clients probe these to find the
            // WebDAV root (a stock Nextcloud answers them). Anonymous → 401 +
            // challenge, authenticated → the user's files root as a
            // collection. These literals don't overlap the `{username}`
            // routes: a missing or empty username segment never matches.
            .service(
                web::resource("/remote.php/dav").route(web::route().to(webdav::handlers::dav_root)),
            )
            .service(
                web::resource("/remote.php/dav/")
                    .route(web::route().to(webdav::handlers::dav_root)),
            )
            .service(
                web::resource("/remote.php/dav/files")
                    .route(web::route().to(webdav::handlers::dav_root)),
            )
            .service(
                web::resource("/remote.php/dav/files/")
                    .route(web::route().to(webdav::handlers::dav_root)),
            )
            .service(
                web::resource("/remote.php/dav/uploads/{username}")
                    .route(web::route().to(webdav::handlers::uploads_root)),
            )
            .service(
                web::resource("/remote.php/dav/uploads/{username}/{upload_id}")
                    .route(web::route().to(webdav::handlers::uploads_id)),
            )
            .service(
                web::resource("/remote.php/dav/uploads/{username}/{upload_id}/{path:.*}")
                    .route(web::route().to(webdav::handlers::uploads_path)),
            )
            // Trashbin API (soft-deleted files)
            .service(
                web::resource("/remote.php/dav/trashbin/{username}")
                    .route(web::route().to(webdav::trashbin::trashbin_root)),
            )
            .service(
                web::resource("/remote.php/dav/trashbin/{username}/trash")
                    .route(web::route().to(webdav::trashbin::trashbin_collection)),
            )
            .service(
                web::resource("/remote.php/dav/trashbin/{username}/trash/")
                    .route(web::route().to(webdav::trashbin::trashbin_collection)),
            )
            .service(
                web::resource("/remote.php/dav/trashbin/{username}/{entry:.*}")
                    .route(web::route().to(webdav::trashbin::trashbin_entry)),
            )
            // Photos albums (F-2): DB-backed collections under the photos
            // tree. Registered ahead of the generic {collection} routes so
            // `albums` paths resolve here instead of the stub/404.
            .service(
                web::resource("/remote.php/dav/photos/{username}/albums")
                    .route(web::route().to(webdav::albums::albums_collection)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/albums/")
                    .route(web::route().to(webdav::albums::albums_collection)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/albums/{album}")
                    .route(web::route().to(webdav::albums::album_entry)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/albums/{album}/")
                    .route(web::route().to(webdav::albums::album_entry)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/albums/{album}/{tail:.*}")
                    .route(web::route().to(webdav::albums::member_entry)),
            )
            // Photos DAV tree root: non-album collections (sharedalbums,
            // places) answer an empty multistatus — the iOS app degrades
            // gracefully instead of a 404.
            .service(
                web::resource("/remote.php/dav/photos/{username}")
                    .route(web::route().to(webdav::handlers::photos_collection)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/{collection}")
                    .route(web::route().to(webdav::handlers::photos_collection)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/{collection}/")
                    .route(web::route().to(webdav::handlers::photos_collection)),
            )
            .service(
                web::resource("/remote.php/dav/photos/{username}/{collection}/{tail:.*}")
                    .route(web::route().to(webdav::handlers::photos_not_found)),
            )
            // OCS discovery
            .service(
                web::resource("/ocs/v1.php/cloud/capabilities")
                    .route(web::get().to(api::ocs::capabilities)),
            )
            .service(
                web::resource("/ocs/v2.php/cloud/capabilities")
                    .route(web::get().to(api::ocs::capabilities)),
            )
            .service(
                web::resource("/ocs/v2.php/cloud/user").route(web::get().to(api::ocs::ocs_user)),
            )
            .service(
                // The desktop client only ever calls the v1 user endpoint.
                web::resource("/ocs/v1.php/cloud/user").route(web::get().to(api::ocs::ocs_user)),
            )
            .service(
                // Per-user metadata — the official mobile clients call this
                // right after login to refresh the stored profile.
                web::resource("/ocs/v2.php/cloud/users/{user_id}")
                    .route(web::get().to(api::ocs::ocs_user_by_id)),
            )
            .service(
                web::resource("/ocs/v1.php/cloud/users/{user_id}")
                    .route(web::get().to(api::ocs::ocs_user_by_id)),
            )
            // OCS apps (CS4): dashboard stub + unified-search providers,
            // the activity feed, the push stub, then the unknown-app OCS
            // 404 catch-all.
            // All methods: a POST/PUT/DELETE probe at an unimplemented app
            // path must answer the OCS 404 envelope, not actix's bare 405
            // (IRL test 2026-12-25 — the iOS client probes
            // `apps/dav/api/v1/direct` with POST).
            .service(api::apps::dashboard::widgets)
            .service(api::apps::dashboard::widget_items)
            .service(api::apps::search_providers::providers)
            .service(api::apps::search_providers::provider_search)
            .service(
                web::resource("/ocs/v2.php/apps/notifications/api/v2/push")
                    .route(web::post().to(api::apps::misc::push_register))
                    .route(web::put().to(api::apps::misc::push_register))
                    // DELETE answers the 2xx the client's unregister
                    // operation requires (the method-unmatched resource
                    // used to return a bare 405; IRL 2026-12-29, R-7).
                    .route(web::delete().to(api::apps::misc::push_unregister)),
            )
            // Notification list: no backend, so a protocol-valid empty
            // list — the catch-all 404 made every client poll fail
            // (IRL Android test 2026-12-29, R-5).
            .service(
                web::resource("/ocs/v2.php/apps/notifications/api/v2/notifications")
                    .route(web::get().to(api::apps::misc::notifications_list)),
            )
            // Recommendations feed: disabled + empty (IRL 2026-12-29, R-6).
            .service(
                web::resource("/ocs/v2.php/apps/recommendations/api/v1/recommendations")
                    .route(web::get().to(api::apps::misc::recommendations_list)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/activity/api/v2/activity")
                    .route(web::get().to(api::apps::activity::list)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/activity/api/v2/activity/{tail:.*}")
                    .route(web::get().to(api::apps::activity::list)),
            )
            // Direct editing (the built-in text editor) and public-link
            // sharing — the official mobile clients' "Text" settings row
            // and share sheet. Registered before the unknown-app catch-all.
            .service(
                web::resource("/ocs/v2.php/apps/files/api/v1/directEditing")
                    .route(web::get().to(api::apps::direct_editing::capabilities)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/files/api/v1/directEditing/open")
                    .route(web::post().to(api::apps::direct_editing::open)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/files/api/v1/directEditing/create")
                    .route(web::post().to(api::apps::direct_editing::create)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/files_sharing/api/v1/shares")
                    .route(web::get().to(api::apps::sharing::list_shares))
                    .route(web::post().to(api::apps::sharing::create_share)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/files_sharing/api/v1/shares/{id}")
                    .route(web::get().to(api::apps::sharing::get_share))
                    .route(web::put().to(api::apps::sharing::update_share))
                    .route(web::delete().to(api::apps::sharing::delete_share)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/files_sharing/api/v1/sharees")
                    .route(web::get().to(api::apps::sharing::sharees)),
            )
            .service(
                // NextcloudKit's pre-download media probe (dogfood
                // 2026-12-26). Registered before the unknown-app
                // catch-all, which used to answer it 404.
                web::resource("/ocs/v2.php/apps/dav/api/v1/direct")
                    .route(web::post().to(api::apps::misc::direct)),
            )
            .service(
                // D16: file versions (OCS files-app API).
                web::resource("/ocs/v2.php/apps/files/api/v1/versions")
                    .route(web::get().to(api::apps::versions::list)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/files/api/v1/versions/download")
                    .route(web::get().to(api::apps::versions::download)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/files/api/v1/versions/restore")
                    .route(web::post().to(api::apps::versions::restore)),
            )
            .service(
                web::resource("/ocs/v2.php/apps/{tail:.*}")
                    .route(web::route().to(api::apps::unknown_app)),
            )
            .service(
                web::resource("/ocs/v1.php/apps/{tail:.*}")
                    .route(web::route().to(api::apps::unknown_app)),
            )
            // Web UI (HTMX + askama)
            .service(
                // `/` is the UI front door (GET → /files) and the DAV root
                // alias: KIO mounts `webdav://host/` by PROPFINDing exactly
                // this path, and a stock Nextcloud answers its DAV root here.
                // DAV methods resolve to the authenticated user's files root;
                // anonymous → 401 + Basic challenge so clients prompt.
                web::resource("/").route(web::route().to(webdav::handlers::site_root)),
            )
            // Local login (Authelia-less fallback channel)
            .service(
                web::resource("/login")
                    .route(web::get().to(ui::login::show))
                    .route(web::post().to(ui::login::submit)),
            )
            .service(web::resource("/logout").route(web::post().to(ui::login::logout)))
            .service(web::resource("/files").route(web::get().to(ui::files::list)))
            .service(web::resource("/files/download").route(web::get().to(ui::files::download)))
            .service(web::resource("/files/thumb").route(web::get().to(ui::files::thumb)))
            .service(
                web::resource("/index.php/core/preview").route(web::get().to(ui::files::preview)),
            )
            .service(
                web::resource("/files/details").route(web::get().to(ui::files::details_fragment)),
            )
            .service(web::resource("/files/mkdir").route(web::post().to(ui::files::mkdir)))
            .service(web::resource("/files/upload").route(web::post().to(ui::files::upload)))
            .service(web::resource("/files/rename").route(web::post().to(ui::files::rename)))
            .service(web::resource("/files/move").route(web::post().to(ui::files::move_entry)))
            .service(web::resource("/files/compress").route(web::post().to(ui::files::compress)))
            .service(
                web::resource("/files/office-preview")
                    .route(web::get().to(ui::files::office_preview)),
            )
            .service(
                web::resource("/files/image-edit").route(web::post().to(ui::files::image_edit)),
            )
            // Collabora Online / WOPI (task A5). Callback endpoints
            // authenticate with signed access tokens only; the launch page
            // and status probe use session auth.
            .service(
                web::resource("/files/wopi/open").route(web::get().to(wopi::handlers::wopi_open)),
            )
            .service(
                web::resource("/files/wopi/status")
                    .route(web::get().to(wopi::handlers::wopi_status)),
            )
            .service(
                web::resource("/wopi/files/{file_id}")
                    .route(web::get().to(wopi::handlers::check_file_info))
                    .route(web::post().to(wopi::handlers::lock_op)),
            )
            .service(
                web::resource("/wopi/files/{file_id}/contents")
                    .route(web::get().to(wopi::handlers::get_file))
                    .route(web::post().to(wopi::handlers::put_file)),
            )
            .service(web::resource("/files/delete").route(web::post().to(ui::files::delete)))
            .service(web::resource("/files/share").route(web::post().to(ui::files::create_share)))
            .service(
                web::resource("/files/share-dismiss")
                    .route(web::post().to(ui::files::dismiss_share)),
            )
            // Client-side file tree (JSON endpoints backing the tree view).
            .service(web::resource("/files/tree").route(web::get().to(ui::files::tree_json)))
            .service(web::resource("/files/meta").route(web::get().to(ui::files::meta_json)))
            .service(
                // triage #8: actix's `FormConfig` defaults to a 32 KiB body
                // limit, which silently capped editor saves far below the
                // 2 MiB the editor advertises. Raise it for this route to
                // cover EDIT_MAX_BYTES at worst-case percent-encoding
                // expansion (3×) plus envelope overhead.
                web::resource("/files/edit")
                    .app_data(
                        web::FormConfig::default().limit(my_jcloud::web::files::EDIT_FORM_MAX_BODY),
                    )
                    .route(web::get().to(ui::files::edit_form))
                    .route(web::post().to(ui::files::edit_save)),
            )
            .service(
                web::resource("/files/share-delete").route(web::post().to(ui::files::delete_share)),
            )
            // A6: internal (user/group) sharing + Shared-with-me.
            .service(
                web::resource("/files/share-targets")
                    .route(web::get().to(ui::files::share_targets)),
            )
            .service(web::resource("/files/shares-for").route(web::get().to(ui::files::shares_for)))
            .service(
                web::resource("/files/share-internal")
                    .route(web::post().to(ui::files::share_internal)),
            )
            .service(
                web::resource("/files/share-internal/revoke")
                    .route(web::post().to(ui::files::revoke_internal_share)),
            )
            .service(web::resource("/files/shared").route(web::get().to(ui::files::shared_with_me)))
            .service(
                web::resource("/files/shared/download")
                    .route(web::get().to(ui::files::shared_download)),
            )
            // Trashbin management (sidebar under All Files).
            .service(web::resource("/files/trash").route(web::get().to(ui::trashbin::trash)))
            .service(
                web::resource("/files/trash/restore").route(web::post().to(ui::trashbin::restore)),
            )
            .service(web::resource("/files/trash/purge").route(web::post().to(ui::trashbin::purge)))
            .service(web::resource("/files/trash/empty").route(web::post().to(ui::trashbin::empty)))
            .service(
                web::resource("/s/{token}")
                    .route(web::get().to(ui::share::show))
                    .route(web::post().to(ui::share::show)),
            )
            .service(web::resource("/s/{token}/children").route(web::get().to(ui::share::children)))
            .service(
                web::resource("/s/{token}/download")
                    .route(web::get().to(ui::share::download))
                    .route(web::post().to(ui::share::download)),
            )
            .service(
                web::resource("/s/{token}/download.zip")
                    .route(web::get().to(ui::share::download_zip)),
            )
            // D17 file drop: the anonymous multipart upload for an
            // upload-only share (the handler rejects non-upload-only tokens).
            .service(web::resource("/s/{token}/upload").route(web::post().to(ui::share::upload)))
            .service(web::resource("/settings").route(web::get().to(ui::settings::show)))
            .service(web::resource("/help").route(web::get().to(ui::help::show)))
            .service(
                web::resource("/settings/app-password")
                    .route(web::post().to(ui::settings::create_app_password)),
            )
            .service(
                web::resource("/settings/ssh-key").route(web::post().to(ui::settings::add_ssh_key)),
            )
            .service(
                web::resource("/settings/ssh-key-delete")
                    .route(web::post().to(ui::settings::delete_ssh_key)),
            )
            .service(
                web::resource("/settings/password")
                    .route(web::post().to(ui::settings::change_password)),
            )
            .service(
                web::resource("/settings/profile")
                    .route(web::post().to(ui::settings::save_profile)),
            )
            .service(
                web::resource("/settings/share-delete")
                    .route(web::post().to(ui::settings::share_delete)),
            )
            .service(
                web::resource("/settings/app-password-delete")
                    .route(web::post().to(ui::settings::delete_app_password)),
            )
            .service(
                web::resource("/settings/app-password-rotate")
                    .route(web::post().to(ui::settings::rotate_app_password)),
            )
            .service(web::resource("/admin").route(web::get().to(ui::admin::dashboard)))
            .service(
                web::resource("/admin/edit")
                    .route(web::get().to(ui::admin::edit_user_form))
                    .route(web::post().to(ui::admin::edit_user_save)),
            )
            .service(web::resource("/admin/user").route(web::post().to(ui::admin::create_user)))
            .service(web::resource("/admin/offboard").route(web::post().to(ui::admin::offboard)))
            .service(web::resource("/admin/onboard").route(web::post().to(ui::admin::onboard)))
            .service(web::resource("/admin/archive").route(web::post().to(ui::admin::archive)))
            .service(web::resource("/admin/purge").route(web::post().to(ui::admin::purge)))
            .service(web::resource("/admin/reindex").route(web::post().to(ui::admin::reindex)))
            .service(
                web::resource("/admin/password").route(web::post().to(ui::admin::set_password)),
            )
            .service(
                web::resource("/admin/share-delete").route(web::post().to(ui::admin::share_delete)),
            )
            // ---- Phase 2.2 (B-track wiring): admin logs, groups,
            // integrations, notifications (plan tasks B1-B6). Registered
            // before the catch-all below so the DAV fallback never shadows
            // them; handler bodies live in `src/web/admin/*`.
            .service(web::resource("/admin/logs").route(web::get().to(ui::admin::logs::logs_page)))
            .service(
                web::resource("/admin/logs/table")
                    .route(web::get().to(ui::admin::logs::logs_table)),
            )
            .service(
                web::resource("/admin/logs/export")
                    .route(web::get().to(ui::admin::logs::logs_export)),
            )
            .service(
                web::resource("/admin/groups").route(web::get().to(ui::admin::groups::groups_page)),
            )
            .service(
                web::resource("/admin/groups/create")
                    .route(web::post().to(ui::admin::groups::create_group)),
            )
            .service(
                web::resource("/admin/groups/delete")
                    .route(web::post().to(ui::admin::groups::delete_group)),
            )
            .service(
                web::resource("/admin/groups/members")
                    .route(web::post().to(ui::admin::groups::add_member)),
            )
            .service(
                web::resource("/admin/groups/members/remove")
                    .route(web::post().to(ui::admin::groups::remove_member)),
            )
            .service(
                web::resource("/admin/integrations")
                    .route(web::get().to(ui::admin::integrations::integrations_page)),
            )
            .service(
                web::resource("/admin/integrations/collabora")
                    .route(web::post().to(ui::admin::integrations::save_collabora)),
            )
            .service(
                web::resource("/admin/integrations/collabora/test")
                    .route(web::post().to(ui::admin::integrations::test_discovery)),
            )
            .service(
                web::resource("/admin/integrations/apps")
                    .route(web::post().to(ui::admin::integrations::save_app_configs)),
            )
            .service(
                web::resource("/admin/notifications")
                    .route(web::get().to(ui::admin::notifications::notifications_page)),
            )
            .service(
                web::resource("/admin/notifications/send")
                    .route(web::post().to(ui::admin::notifications::send_notification)),
            )
            .service(
                web::resource("/admin/notifications/delete")
                    .route(web::post().to(ui::admin::notifications::delete_notification)),
            )
            // Catch-all: DAV methods on any other path resolve into the
            // authenticated user's files tree, so a client mounted at
            // `webdav://host/` can write children directly. Non-DAV methods
            // keep the default 404. Must stay last — every route above wins.
            .service(
                web::resource("/{path:.*}").route(web::route().to(webdav::handlers::path_fallback)),
            )
    })
    .bind(&bind)?
    .run()
    .await
    .map_err(Into::into)
}

/// Initialise the global tracing subscriber from the `[tracing]` config
/// section.
///
/// Precedence: `RUST_LOG` (when set and non-empty) overrides
/// `tracing_cfg.level`; an empty level falls back to
/// [`config::DEFAULT_LOG_FILTER`]. An unparseable directive, an unknown
/// `format` name or an unopenable log file is collected as a warning,
/// emitted once the subscriber is live, and falls back to sane behaviour
/// rather than failing the whole start.
fn init_tracing(tracing_cfg: &config::TracingConfig) {
    let mut warnings: Vec<String> = Vec::new();

    // 1. Resolve the filter directive: RUST_LOG wins, then the config
    //    level, then the built-in default.
    let directive = match std::env::var("RUST_LOG") {
        Ok(value) if !value.trim().is_empty() => value,
        _ => tracing_cfg.level.clone(),
    };
    let directive = if directive.trim().is_empty() {
        config::DEFAULT_LOG_FILTER.to_string()
    } else {
        directive
    };
    let env_filter = directive
        .parse::<tracing_subscriber::EnvFilter>()
        .unwrap_or_else(|err| {
            warnings.push(format!(
                "invalid tracing directive {directive:?}: {err}; using built-in default"
            ));
            tracing_subscriber::EnvFilter::new(config::DEFAULT_LOG_FILTER)
        });

    // 2./3. Build the fmt layer (pretty or JSON) with the optional log-file
    // tee, then install it. The two formats are distinct concrete types, so
    // installation goes through a generic helper; the tee writer is always
    // present (file-less when `[tracing].log_file` is empty) to keep the
    // layer type stable.
    let tee = open_log_file(&tracing_cfg.log_file, &mut warnings);
    let json = match tracing_cfg.format.trim().to_ascii_lowercase().as_str() {
        "" | "pretty" => false,
        "json" => true,
        other => {
            warnings.push(format!(
                "unknown [tracing].format {other:?}; falling back to 'pretty'"
            ));
            false
        }
    };
    if json {
        install_tracing(
            env_filter,
            tracing_subscriber::fmt::layer().json().with_writer(tee),
        );
    } else {
        install_tracing(
            env_filter,
            tracing_subscriber::fmt::layer().with_writer(tee),
        );
    }

    for warning in warnings {
        tracing::warn!(%warning, "tracing configuration");
    }
}

/// Install the global registry with the resolved filter and a concrete fmt
/// layer. Generic over the layer type because the pretty and JSON layers
/// are distinct concrete types.
fn install_tracing<L>(env_filter: tracing_subscriber::EnvFilter, layer: L)
where
    L: tracing_subscriber::Layer<tracing_subscriber::registry::Registry> + Send + Sync + 'static,
{
    tracing_subscriber::registry()
        .with(layer)
        .with(env_filter)
        .init();
}

/// Open the optional `[tracing].log_file` for appending and wrap it in a
/// stdout-teeing writer. A file-less `TeeWriter` (stdout only) is returned
/// when the option is empty or cannot be opened (the reason lands in
/// `warnings` and the process keeps stdout-only logging rather than dying
/// at startup). The parent directory is created when missing.
fn open_log_file(path: &str, warnings: &mut Vec<String>) -> TeeWriter {
    if path.trim().is_empty() {
        return TeeWriter { file: None };
    }
    let file_path = std::path::Path::new(path.trim());
    // Create the parent directory when missing; a failure here downgrades
    // to stdout-only logging with a warning rather than aborting the start.
    let parent_result = match file_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) => std::fs::create_dir_all(parent).map_err(|err| (parent.to_path_buf(), err)),
        None => Ok(()),
    };
    if let Err((parent, err)) = parent_result {
        warnings.push(format!(
            "[tracing].log_file: could not create {}: {err}; logging to stdout only",
            parent.display()
        ));
        return TeeWriter { file: None };
    }
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file_path)
    {
        Ok(file) => TeeWriter {
            file: Some(std::sync::Arc::new(std::sync::Mutex::new(file))),
        },
        Err(err) => {
            warnings.push(format!(
                "[tracing].log_file: could not open {}: {err}; logging to stdout only",
                file_path.display()
            ));
            TeeWriter { file: None }
        }
    }
}

/// [`tracing_subscriber::fmt::MakeWriter`] that sends every log line to
/// stdout and, when `[tracing].log_file` is configured, to that file as
/// well.
struct TeeWriter {
    file: Option<std::sync::Arc<std::sync::Mutex<std::fs::File>>>,
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for TeeWriter {
    type Writer = Box<dyn std::io::Write + Send>;

    fn make_writer(&self) -> Self::Writer {
        match &self.file {
            None => Box::new(std::io::stdout()),
            // One writer per event: stdout plus the shared log file.
            Some(file) => Box::new(Tee {
                file: FileTee(std::sync::Arc::clone(file)),
            }),
        }
    }
}

/// Writes a log line to stdout and, when `[tracing].log_file` is set, to
/// the shared log file.
struct Tee {
    file: FileTee,
}

impl std::io::Write for Tee {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = std::io::stdout().write(buf)?;
        self.file.write(&buf[..n])?;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stdout().flush()?;
        self.file.flush()
    }
}

/// Appending writer for the shared log file; tolerates a poisoned mutex so
/// one panicking logger cannot silence all later writes.
struct FileTee(std::sync::Arc<std::sync::Mutex<std::fs::File>>);

impl std::io::Write for FileTee {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .flush()
    }
}
