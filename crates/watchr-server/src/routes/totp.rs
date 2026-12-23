//! Two-factor login setup: `/api/me/totp/{setup,enable,disable}`.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use watchr_shared::{TotpCodeRequest, TotpSetupResponse};

use crate::AppState;
use crate::auth::AuthUser;
use crate::error::{AppError, AppResult};
use crate::totp;
use crate::util::random_bytes;

/// Checks `code` against the user's secret and records its step so it cannot be reused.
/// `enabled` says whether the check is for a login (true) or for confirming setup (false).
pub(crate) async fn consume_code(
    state: &AppState,
    user_id: i64,
    code: &str,
    enabled: bool,
) -> AppResult<bool> {
    let row: Option<(Option<String>, i64)> = sqlx::query_as(
        "SELECT totp_secret, totp_last_step FROM users WHERE id = ?1 AND totp_enabled = ?2",
    )
    .bind(user_id)
    .bind(enabled)
    .fetch_optional(&state.db)
    .await?;
    let Some((Some(sealed), last_step)) = row else {
        return Ok(false);
    };
    let (secret_b32, _) = state.data_key.open(&sealed)?;
    let secret = totp::base32_decode(&secret_b32).ok_or(AppError::Internal)?;
    let now_secs = (crate::util::now_ms() / 1000).max(0) as u64;
    let Some(step) = totp::verify(&secret, code, now_secs, last_step.max(0) as u64) else {
        return Ok(false);
    };
    // Two requests racing with the same code: only one moves the step forward.
    let claimed =
        sqlx::query("UPDATE users SET totp_last_step = ?1 WHERE id = ?2 AND totp_last_step < ?1")
            .bind(step as i64)
            .bind(user_id)
            .execute(&state.db)
            .await?;
    Ok(claimed.rows_affected() == 1)
}

pub async fn setup(
    user: AuthUser,
    State(state): State<AppState>,
) -> AppResult<Json<TotpSetupResponse>> {
    let secret = totp::base32_encode(&random_bytes::<20>()?);
    let sealed = state.data_key.seal(&secret)?;
    let username: Option<String> = sqlx::query_scalar(
        "UPDATE users SET totp_secret = ?1, totp_last_step = 0
         WHERE id = ?2 AND totp_enabled = 0 RETURNING username",
    )
    .bind(&sealed)
    .bind(user.id)
    .fetch_optional(&state.db)
    .await?;
    let username = username.ok_or(AppError::Conflict("two-factor login is already enabled"))?;
    Ok(Json(TotpSetupResponse {
        otpauth_uri: totp::otpauth_uri(&username, &secret),
        secret,
    }))
}

pub async fn enable(
    user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<TotpCodeRequest>,
) -> AppResult<StatusCode> {
    if !consume_code(&state, user.id, &req.code, false).await? {
        return Err(AppError::BadRequest("code: invalid or expired"));
    }
    sqlx::query("UPDATE users SET totp_enabled = 1 WHERE id = ?1")
        .bind(user.id)
        .execute(&state.db)
        .await?;
    tracing::info!(user_id = user.id, "two-factor login enabled");
    Ok(StatusCode::NO_CONTENT)
}

pub async fn disable(
    user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<TotpCodeRequest>,
) -> AppResult<StatusCode> {
    if !consume_code(&state, user.id, &req.code, true).await? {
        return Err(AppError::BadRequest("code: invalid or expired"));
    }
    sqlx::query("UPDATE users SET totp_enabled = 0, totp_secret = NULL WHERE id = ?1")
        .bind(user.id)
        .execute(&state.db)
        .await?;
    tracing::info!(user_id = user.id, "two-factor login disabled");
    Ok(StatusCode::NO_CONTENT)
}
