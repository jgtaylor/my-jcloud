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
            // SEC-ARCH: sqlx/Io/migration internals stay in the log — the
            // flash (and the JSON `message`) shows the generic category.
            AppError::Database(_) | AppError::Io(_) | AppError::Migration(_) => {
                "service temporarily unavailable".to_string()
            }
        }
    }

    /// The client-facing message. The three wrapped-error variants
    /// (Database/Io/Migration) collapse to a generic string because their
    /// `Display` carries sqlx/Io internals (SEC-ARCH: schema names and OS
    /// error text leaked to clients). Every other variant carries an
    /// app-generated message and keeps `Display` verbatim.
    fn client_message(&self) -> String {
        match self {
            AppError::Database(_) | AppError::Io(_) | AppError::Migration(_) => {
                "service temporarily unavailable".to_string()
            }
            other => other.to_string(),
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
        // SEC-ARCH: log the wrapped-error detail (it no longer reaches the
        // client); operators read it in the journal.
        match self {
            AppError::Database(e) => tracing::warn!(
                error = %e,
                "database error (detail logged; client sees the generic category)"
            ),
            AppError::Io(e) => tracing::warn!(
                error = %e,
                "I/O error (detail logged; client sees the generic category)"
            ),
            AppError::Migration(e) => tracing::warn!(
                error = %e,
                "migration error (detail logged; client sees the generic category)"
            ),
            _ => {}
        }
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
            "message": self.client_message(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SEC-ARCH: wrapped sqlx/Io/migration details stay in the log; the
    /// client-facing message collapses to the generic category.
    #[test]
    fn wrapped_error_details_stay_out_of_client_messages() {
        let err = AppError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "secret-path-detail",
        ));
        assert_eq!(err.user_message(), "service temporarily unavailable");
        assert!(!err.user_message().contains("secret-path-detail"));
        // The Display used for logs keeps the detail.
        assert!(err.to_string().contains("secret-path-detail"));
    }
}
