//! SQLite connection pool bootstrap and embedded-migration application.
pub mod activity;

use std::{path::Path, str::FromStr};

use sqlx::{
    Executor, SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};

use crate::error::AppError;

/// Initialize the SQLite connection pool against `<data_dir>/db/jcloud.db`.
///
/// - Ensures `<data_dir>/db` exists and the database file is created if missing.
/// - Sets pool-level pragmas on every new connection:
///   `journal_mode = WAL`, `synchronous = NORMAL`, `foreign_keys = ON`,
///   `busy_timeout = 5000`.
/// - Applies embedded migrations from `./migrations`.
pub async fn init_pool(data_dir: &Path) -> Result<SqlitePool, AppError> {
    let db_dir = data_dir.join("db");
    std::fs::create_dir_all(&db_dir)?;

    let db_path = db_dir.join("jcloud.db");

    let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", db_path.display()))?
        .create_if_missing(true);

    let pool = SqlitePoolOptions::new()
        .max_connections(10)
        .min_connections(1)
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                conn.execute(sqlx::raw_sql("PRAGMA journal_mode = WAL;"))
                    .await?;
                conn.execute(sqlx::raw_sql("PRAGMA synchronous = NORMAL;"))
                    .await?;
                conn.execute(sqlx::raw_sql("PRAGMA foreign_keys = ON;"))
                    .await?;
                conn.execute(sqlx::raw_sql("PRAGMA busy_timeout = 5000;"))
                    .await?;
                Ok(())
            })
        })
        .connect_with(options)
        .await?;

    sqlx::migrate!("./migrations").run(&pool).await?;

    tracing::debug!(path = %db_path.display(), "sqlite pool ready");
    Ok(pool)
}

/// Verify database connectivity with a trivial query.
pub async fn check_connectivity(pool: &SqlitePool) -> Result<(), AppError> {
    sqlx::query("SELECT 1").execute(pool).await?;
    Ok(())
}
