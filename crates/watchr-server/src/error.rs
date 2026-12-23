use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use watchr_shared::ApiError;

/// Handler error. Internal causes are logged here and never sent to the client.
#[derive(Debug)]
pub enum AppError {
    BadRequest(&'static str),
    Unauthorized,
    /// Right password, but the account also needs its authenticator code.
    TotpRequired,
    Forbidden,
    ForbiddenMsg(&'static str),
    NotFound,
    Conflict(&'static str),
    TooManyRequests,
    Internal,
}

pub type AppResult<T> = Result<T, AppError>;

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            AppError::BadRequest(m) => (StatusCode::BAD_REQUEST, "bad_request", m),
            AppError::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "invalid or expired credentials",
            ),
            AppError::TotpRequired => (
                StatusCode::UNAUTHORIZED,
                "totp_required",
                "two-factor code required",
            ),
            AppError::Forbidden => (StatusCode::FORBIDDEN, "forbidden", "not allowed"),
            AppError::ForbiddenMsg(m) => (StatusCode::FORBIDDEN, "forbidden", m),
            AppError::NotFound => (StatusCode::NOT_FOUND, "not_found", "not found"),
            AppError::Conflict(m) => (StatusCode::CONFLICT, "conflict", m),
            AppError::TooManyRequests => (
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "too many attempts, retry in a minute",
            ),
            AppError::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "internal server error",
            ),
        };
        let body = ApiError {
            error: code.into(),
            message: message.into(),
        };
        (status, Json(body)).into_response()
    }
}

impl From<sqlx::Error> for AppError {
    fn from(err: sqlx::Error) -> Self {
        tracing::error!(error = %err, "database error");
        AppError::Internal
    }
}

impl From<getrandom::Error> for AppError {
    fn from(err: getrandom::Error) -> Self {
        tracing::error!(error = %err, "OS random generator failed");
        AppError::Internal
    }
}

pub fn is_unique_violation(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .is_some_and(|db| db.is_unique_violation())
}
