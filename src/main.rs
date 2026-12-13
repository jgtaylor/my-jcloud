use actix_web::{web, App, HttpServer};
use my_jcloud::{api, config, db};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    // Observability
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "my_jcloud=info,actix_web=warn,sqlx=warn".into()
            }),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    run().await.map_err(|err| std::io::Error::new(std::io::ErrorKind::Other, err))
}

async fn run() -> anyhow::Result<()> {
    // Configuration: optional --config <path>; falls back to
    // /config/config.toml if present; MYJCLOUD_* env vars override all.
    let config_path = config::parse_config_arg(std::env::args().skip(1));
    let config = config::AppConfig::load(config_path.as_ref())?;
    config.ensure_data_dirs()?;

    tracing::info!(
        data_dir = %config.server.data_dir.display(),
        external_url = %config.server.external_url,
        "configuration loaded"
    );

    let pool = db::init_pool(&config.server.data_dir).await?;

    let bind = format!("{}:{}", config.server.bind_address, config.server.port);
    tracing::info!(%bind, "starting my-jcloud");

    HttpServer::new(move || {
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .service(api::status::healthz)
            .service(api::status::status_php)
    })
    .bind(&bind)?
    .run()
    .await
    .map_err(Into::into)
}