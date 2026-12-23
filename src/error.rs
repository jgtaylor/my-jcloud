//! `AppError` — the domain error type and its mapping onto HTTP responses.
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

    #[error("unauthorized: {0}")]
    Unauthorized(String),

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("gone: {0}")]
    Gone(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("method not allowed: {0}")]
    MethodNotAllowed(String),

    #[error("bad request: {0}")]
    BadRequest(String),

    #[error("precondition failed: {0}")]
    PreconditionFailed(String),

    #[error("insufficient storage: {0}")]
    InsufficientStorage(String),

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
            AppError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            AppError::Forbidden(_) => StatusCode::FORBIDDEN,
            AppError::NotFound(_) => StatusCode::NOT_FOUND,
            AppError::Gone(_) => StatusCode::GONE,
            AppError::Conflict(_) => StatusCode::CONFLICT,
            AppError::MethodNotAllowed(_) => StatusCode::METHOD_NOT_ALLOWED,
            AppError::BadRequest(_) => StatusCode::BAD_REQUEST,
            AppError::PreconditionFailed(_) => StatusCode::PRECONDITION_FAILED,
            AppError::InsufficientStorage(_) => StatusCode::INSUFFICIENT_STORAGE,
        }
    }

    fn error_response(&self) -> actix_web::HttpResponse {
        // Advertise the Basic challenge on 401s, exactly like Nextcloud:
        // WebDAV clients (KIO/Dolphin, rclone, the Nextcloud desktop client)
        // read `WWW-Authenticate` to decide whether and how to (re-)send
        // credentials. Without it KIO never retries with the credentials
        // supplied in the URL and every PROPFIND 401s.
        let mut builder = actix_web::HttpResponse::build(self.status_code());
        if matches!(self, AppError::Unauthorized(_)) {
            builder.insert_header(("WWW-Authenticate", "Basic realm=\"Nextcloud\""));
        }
        builder.json(serde_json::json!({
            "error": match self {
                AppError::Config(_) => "configuration error",
                AppError::Database(_) | AppError::Io(_) | AppError::Migration(_) => {
                "service temporarily unavailable"
            }
                AppError::Unauthorized(_) => "unauthorized",
                AppError::Forbidden(_) => "forbidden",
                AppError::NotFound(_) => "not found",
                AppError::Gone(_) => "gone",
                AppError::Conflict(_) => "conflict",
                AppError::MethodNotAllowed(_) => "method not allowed",
                AppError::BadRequest(_) => "bad request",
                AppError::PreconditionFailed(_) => "precondition failed",
                AppError::InsufficientStorage(_) => "insufficient storage",
                AppError::Internal(_) => "internal server error",
            },
            "message": self.to_string(),
        }))
    }
}
