//! `AppError` — the domain error type and its mapping onto HTTP responses.
use actix_web::{ResponseError, http::StatusCode};

/// Unified application error type.
///
/// Use `AppError` in request handlers and shared application logic;
/// reserve `anyhow` for one-shot startup code in `main`.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// Configuration could not be loaded or is invalid (HTTP 500).
    #[error("configuration error: {0}")]
    Config(String),

    /// SQLx database failure (HTTP 503).
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),

    /// An embedded migration failed to apply (HTTP 503).
    #[error("migration error: {0}")]
    Migration(#[from] sqlx::migrate::MigrateError),

    /// Filesystem or socket I/O failure (HTTP 503).
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    /// Missing or invalid credentials (HTTP 401, with a `Basic realm`
    /// challenge so WebDAV clients retry with the supplied credentials).
    #[error("unauthorized: {0}")]
    Unauthorized(String),

    /// Authenticated but not permitted to perform this action (HTTP 403).
    #[error("forbidden: {0}")]
    Forbidden(String),

    /// The requested resource does not exist (HTTP 404).
    #[error("not found: {0}")]
    NotFound(String),

    /// The resource existed but has been deleted (HTTP 410).
    #[error("gone: {0}")]
    Gone(String),

    /// The operation conflicts with the current state, e.g. a restore over
    /// an occupied path (HTTP 409).
    #[error("conflict: {0}")]
    Conflict(String),

    /// The method is not allowed for the target resource (HTTP 405).
    #[error("method not allowed: {0}")]
    MethodNotAllowed(String),

    /// Malformed request data (HTTP 400).
    #[error("bad request: {0}")]
    BadRequest(String),

    /// A conditional request's precondition failed, e.g. a stale ETag (HTTP
    /// 412).
    #[error("precondition failed: {0}")]
    PreconditionFailed(String),

    /// The resource is locked by another user and the write was rejected
    /// (HTTP 423; files_lock `ManuallyLockedException` parity).
    #[error("locked: {0}")]
    Locked(String),

    /// The target node is not of the required type, e.g. a MOVE/COPY
    /// destination parent that exists but is not a collection (HTTP 415;
    /// sabre convention, D4).
    #[error("unsupported media type: {0}")]
    UnsupportedMediaType(String),

    /// The write would exceed the user's quota (HTTP 507).
    #[error("insufficient storage: {0}")]
    InsufficientStorage(String),

    /// The request body exceeds the configured maximum (HTTP 413).
    #[error("request entity too large: {0}")]
    RequestEntityTooLarge(String),

    /// The operation is recognised but not implemented yet (HTTP 501).
    #[error("not implemented: {0}")]
    NotImplemented(String),

    /// Catch-all internal failure (HTTP 500).
    #[error("internal error: {0}")]
    Internal(String),
}

impl AppError {
    /// The error's human-readable detail WITHOUT the status-class prefix
    /// that `Display` adds ("bad request: ", "not found: ", ...).
    ///
    /// Admin form handlers render this into an HTML error flash instead of
    /// a JSON body: a native-form POST must never come back as raw JSON
    /// (IRL F-4 fix-B, extended to the whole admin console). The text is
    /// identical to the old JSON `"message"` field minus the prefix.
    pub fn user_message(&self) -> String {
        match self {
            AppError::Config(m)
            | AppError::Unauthorized(m)
            | AppError::Forbidden(m)
            | AppError::NotFound(m)
            | AppError::Gone(m)
            | AppError::Conflict(m)
            | AppError::MethodNotAllowed(m)
            | AppError::BadRequest(m)
            | AppError::PreconditionFailed(m)
            | AppError::Locked(m)
            | AppError::UnsupportedMediaType(m)
            | AppError::InsufficientStorage(m)
            | AppError::RequestEntityTooLarge(m)
            | AppError::NotImplemented(m)
            | AppError::Internal(m) => m.clone(),
            AppError::Database(e) => e.to_string(),
            AppError::Io(e) => e.to_string(),
            AppError::Migration(e) => e.to_string(),
        }
    }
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
            AppError::Locked(_) => StatusCode::LOCKED,
            AppError::UnsupportedMediaType(_) => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            AppError::InsufficientStorage(_) => StatusCode::INSUFFICIENT_STORAGE,
            AppError::RequestEntityTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            AppError::NotImplemented(_) => StatusCode::NOT_IMPLEMENTED,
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
                AppError::Locked(_) => "locked",
                AppError::UnsupportedMediaType(_) => "unsupported media type",
                AppError::InsufficientStorage(_) => "insufficient storage",
                AppError::RequestEntityTooLarge(_) => "payload too large",
                AppError::NotImplemented(_) => "not implemented",
                AppError::Internal(_) => "internal server error",
            },
            "message": self.to_string(),
        }))
    }
}
