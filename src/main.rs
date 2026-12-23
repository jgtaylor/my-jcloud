//! Binary entry point: loads configuration, initialises the database and
//! session secret, spawns the background sweeps, and binds the HTTP and SSH
//! servers.
use actix_web::{App, HttpServer, web};
use my_jcloud::web as ui;
use my_jcloud::{api, auth, config, db, webdav};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    // Observability
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "my_jcloud=info,actix_web=warn,sqlx=warn".into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    // Bridge `log` crate output (actix-web request/access/error logs) into
    // the tracing subscriber so RUST_LOG covers everything uniformly.
    tracing_log::LogTracer::init().ok();

    run().await.map_err(std::io::Error::other)
}

async fn run() -> anyhow::Result<()> {
    // Configuration: optional --config <path>; falls back to
    // /config/config.toml if present; MYJCLOUD_* env vars override all.
    let config_path = config::parse_config_arg(std::env::args().skip(1))?;
    let config = config::AppConfig::load(config_path.as_ref())?;
    config.ensure_data_dirs()?;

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

    HttpServer::new(move || {
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(config.clone()))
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
            .service(api::status::healthz)
            .service(api::status::status_php)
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
                web::resource("/remote.php/dav/trashbin/{username}/{entry:.*}")
                    .route(web::route().to(webdav::trashbin::trashbin_entry)),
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
            .service(
                web::resource("/logout")
                    .route(web::get().to(ui::login::logout))
                    .route(web::post().to(ui::login::logout)),
            )
            .service(web::resource("/files").route(web::get().to(ui::files::list)))
            .service(web::resource("/files/download").route(web::get().to(ui::files::download)))
            .service(web::resource("/files/thumb").route(web::get().to(ui::files::thumb)))
            .service(
                web::resource("/files/details").route(web::get().to(ui::files::details_fragment)),
            )
            .service(web::resource("/files/mkdir").route(web::post().to(ui::files::mkdir)))
            .service(web::resource("/files/upload").route(web::post().to(ui::files::upload)))
            .service(web::resource("/files/rename").route(web::post().to(ui::files::rename)))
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
            .service(web::resource("/settings").route(web::get().to(ui::settings::show)))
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
            .service(web::resource("/admin/reindex").route(web::post().to(ui::admin::reindex)))
            .service(
                web::resource("/admin/password").route(web::post().to(ui::admin::set_password)),
            )
            .service(
                web::resource("/admin/share-delete").route(web::post().to(ui::admin::share_delete)),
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
