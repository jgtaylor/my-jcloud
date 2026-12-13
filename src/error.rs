use actix_web::ResponseError;
use actix_web::http::StatusCode;

/// Unified application error type.
///
/// Use `AppError` in request handlers and shared application logic;
/// reserve `anyhow` for one-shot startup code in `main`.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("configuration error: {0}")]
    Config(String),

    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("migration error: {0}")]
    Migration(#[from] sqlx::migrate::MigrateError),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    #[error("internal error: {0}")]
    Internal(String),
}

impl ResponseError for AppError {
    fn status_code(&self) -> StatusCode {
        match self {
            AppError::Config(_) | AppError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
            AppError::Database(_) | AppError::Io(_) | AppError::Migration(_) => {
                StatusCode::SERVICE_UNAVAILABLE
            }
        }
    }

    fn error_response(&self) -> actix_web::HttpResponse {
        actix_web::HttpResponse::build(self.status_code()).json(serde_json::json!({
            "error": match self {
                AppError::Config(_) => "configuration error",
                AppError::Database(_) | AppError::Io(_) | AppError::Migration(_) => {
                    "service temporarily unavailable"
                }
                AppError::Internal(_) => "internal server error",
            },
            "message": self.to_string(),
        }))
    }
}