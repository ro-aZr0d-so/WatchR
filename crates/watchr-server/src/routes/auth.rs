use axum::Json;
use axum::extract::State;
use axum::http::{Extensions, HeaderMap, StatusCode};
use watchr_shared::{AuthResponse, LoginRequest, RefreshRequest, RegisterRequest, Role, TokenPair};

use super::me::load_profile;
use crate::AppState;
use crate::auth::{
    hash_password, hash_refresh_token, issue_tokens, revoke_family, verify_password,
};
use crate::error::{AppError, AppResult, is_unique_violation};
use crate::rate_limit::{RateLimiter, client_rate_key};
use crate::util::{friend_code, now_ms};

const PASSWORD_MIN: usize = 8;
const PASSWORD_MAX: usize = 256;

fn throttle(
    limiter: &RateLimiter<String>,
    state: &AppState,
    ext: &Extensions,
    headers: &HeaderMap,
) -> AppResult<()> {
    limiter.check(client_rate_key(ext, headers, state.cfg.trust_proxy))
}

pub(super) fn validate_username(raw: &str) -> AppResult<&str> {
    let name = raw.trim();
    let valid_chars = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if !(3..=24).contains(&name.len()) || !valid_chars {
        return Err(AppError::BadRequest(
            "username: 3-24 characters among letters, digits, '_', '-' and '.'",
        ));
    }
    Ok(name)
}

pub(crate) fn validate_password(password: &str) -> AppResult<()> {
    if (PASSWORD_MIN..=PASSWORD_MAX).contains(&password.chars().count()) {
        Ok(())
    } else {
        Err(AppError::BadRequest("password: 8-256 characters"))
    }
}

pub async fn register(
    State(state): State<AppState>,
    ext: Extensions,
    headers: HeaderMap,
    Json(req): Json<RegisterRequest>,
) -> AppResult<(StatusCode, Json<AuthResponse>)> {
    throttle(&state.limiter, &state, &ext, &headers)?;
    let username = validate_username(&req.username)?.to_string();
    validate_password(&req.password)?;
    // Hash before opening the transaction so the write lock is held briefly.
    let password_hash = hash_password(req.password).await?;

    let now = now_ms();
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
    // Enforce optional invite code for all registrations after the initial admin account.
    if let Some(expected_code) = state.cfg.invite_code.as_deref() {
        let has_users: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users)")
            .fetch_one(&mut *tx)
            .await?;
        if has_users {
            let provided = req.invite_code.as_deref().unwrap_or("").trim();
            if !crate::util::ct_eq(provided, expected_code) {
                return Err(AppError::Forbidden);
            }
        }
    }
    let taken: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE username = ?1)")
        .bind(&username)
        .fetch_one(&mut *tx)
        .await?;
    if taken {
        return Err(AppError::Conflict("username already taken"));
    }
    let mut attempts = 0;
    let (user_id, role): (i64, String) = loop {
        // The first account on the server becomes its admin.
        let inserted = sqlx::query_as(
            "INSERT INTO users (username, friend_code, password_hash, role, created_at)
             VALUES (?1, ?2, ?3,
                     CASE WHEN EXISTS (SELECT 1 FROM users) THEN 'user' ELSE 'admin' END, ?4)
             RETURNING id, role",
        )
        .bind(&username)
        .bind(friend_code()?)
        .bind(&password_hash)
        .bind(now)
        .fetch_one(&mut *tx)
        .await;
        match inserted {
            Ok(row) => break row,
            // A friend code collision (1 in 33 million per user): draw again.
            Err(err) if is_unique_violation(&err) && attempts < 3 => attempts += 1,
            Err(err) if is_unique_violation(&err) => {
                return Err(AppError::Conflict("username already taken"));
            }
            Err(err) => return Err(err.into()),
        }
    };
    let role = Role::parse(&role).unwrap_or(Role::User);
    let tokens = issue_tokens(&mut tx, &state, user_id, role, None).await?;
    tx.commit().await?;

    tracing::info!(user_id, role = role.as_str(), "account created");
    let aio_state = state.clone();
    tokio::spawn(async move {
        if let Err(err) = crate::aiostreams::ensure(&aio_state, user_id).await {
            tracing::warn!(user_id, ?err, "AIOStreams setup deferred to the client");
        }
    });
    let user = load_profile(&state.db, user_id).await?;
    Ok((StatusCode::CREATED, Json(AuthResponse { tokens, user })))
}

pub async fn login(
    State(state): State<AppState>,
    ext: Extensions,
    headers: HeaderMap,
    Json(req): Json<LoginRequest>,
) -> AppResult<Json<AuthResponse>> {
    throttle(&state.limiter, &state, &ext, &headers)?;
    state
        .login_limiter
        .check(Some(req.username.trim().to_lowercase()))?;
    let row: Option<(i64, String, String, bool)> = sqlx::query_as(
        "SELECT id, password_hash, role, totp_enabled FROM users WHERE username = ?1",
    )
    .bind(req.username.trim())
    .fetch_optional(&state.db)
    .await?;
    let ok = verify_password(req.password, row.as_ref().map(|r| r.1.clone())).await?;
    let (user_id, role, totp_enabled) = match row {
        Some((id, _, role, totp)) if ok => (id, Role::parse(&role).unwrap_or(Role::User), totp),
        _ => return Err(AppError::Unauthorized),
    };
    if totp_enabled {
        let code = req.totp_code.as_deref().map(str::trim).unwrap_or("");
        if code.is_empty() {
            return Err(AppError::TotpRequired);
        }
        if !super::totp::consume_code(&state, user_id, code, true).await? {
            return Err(AppError::Unauthorized);
        }
    }

    let tokens = {
        let mut conn = state.db.acquire().await?;
        issue_tokens(&mut conn, &state, user_id, role, None).await?
    };
    let user = load_profile(&state.db, user_id).await?;
    Ok(Json(AuthResponse { tokens, user }))
}

pub async fn refresh(
    State(state): State<AppState>,
    ext: Extensions,
    headers: HeaderMap,
    Json(req): Json<RefreshRequest>,
) -> AppResult<Json<TokenPair>> {
    throttle(&state.refresh_limiter, &state, &ext, &headers)?;
    let hash = hash_refresh_token(req.refresh_token.trim());
    let now = now_ms();
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;

    // Claim the token atomically: two concurrent refreshes cannot both succeed.
    let claimed: Option<(i64, String)> = sqlx::query_as(
        "UPDATE refresh_tokens SET revoked_at = ?1, rotated = 1
         WHERE token_hash = ?2 AND revoked_at IS NULL AND expires_at > ?1
         RETURNING user_id, family_id",
    )
    .bind(now)
    .bind(&hash)
    .fetch_optional(&mut *tx)
    .await?;

    let (user_id, family) = match claimed {
        Some(claimed) => claimed,
        None => match replay_within_grace(&mut tx, &hash, now).await? {
            Replay::Retry(user_id, family) => {
                // The client lost the previous answer: its unseen successor is
                // dropped and a fresh pair continues the session.
                revoke_family(&mut tx, &family).await?;
                (user_id, family)
            }
            Replay::Attack(user_id, family) => {
                revoke_family(&mut tx, &family).await?;
                tx.commit().await?;
                tracing::warn!(user_id, "refresh token replayed: session revoked");
                return Err(AppError::Unauthorized);
            }
            Replay::Unknown => return Err(AppError::Unauthorized),
        },
    };

    let role: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE id = ?1")
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?;
    let role = role
        .as_deref()
        .and_then(Role::parse)
        .ok_or(AppError::Unauthorized)?;
    let tokens = issue_tokens(&mut tx, &state, user_id, role, Some(family)).await?;
    tx.commit().await?;
    Ok(Json(tokens))
}

/// A token rotated normally and presented again within this delay, while its
/// session is still alive, is taken as a retry after a lost response, not as
/// theft. Only once: the retry clears `rotated`, so a second replay (or a
/// replay of the successor it dropped) still revokes the whole session.
const REFRESH_GRACE_MS: i64 = 30_000;

enum Replay {
    Retry(i64, String),
    Attack(i64, String),
    Unknown,
}

async fn replay_within_grace(
    conn: &mut sqlx::SqliteConnection,
    hash: &[u8],
    now: i64,
) -> AppResult<Replay> {
    let replayed: Option<(i64, String, i64, bool)> = sqlx::query_as(
        "SELECT user_id, family_id, revoked_at, rotated FROM refresh_tokens
         WHERE token_hash = ?1 AND revoked_at IS NOT NULL",
    )
    .bind(hash)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((user_id, family, revoked_at, rotated)) = replayed else {
        return Ok(Replay::Unknown);
    };
    // Logout and theft detection revoke the whole family: no token left alive.
    let alive: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM refresh_tokens
         WHERE family_id = ?1 AND revoked_at IS NULL AND expires_at > ?2)",
    )
    .bind(&family)
    .bind(now)
    .fetch_one(&mut *conn)
    .await?;
    Ok(
        if rotated && alive && now - revoked_at <= REFRESH_GRACE_MS {
            sqlx::query("UPDATE refresh_tokens SET rotated = 0 WHERE token_hash = ?1")
                .bind(hash)
                .execute(&mut *conn)
                .await?;
            Replay::Retry(user_id, family)
        } else {
            Replay::Attack(user_id, family)
        },
    )
}

/// Ends the session the refresh token belongs to. Always 204, known token or not.
pub async fn logout(
    State(state): State<AppState>,
    ext: Extensions,
    headers: HeaderMap,
    Json(req): Json<RefreshRequest>,
) -> AppResult<StatusCode> {
    throttle(&state.refresh_limiter, &state, &ext, &headers)?;
    let row: Option<(i64, String)> =
        sqlx::query_as("SELECT user_id, family_id FROM refresh_tokens WHERE token_hash = ?1")
            .bind(hash_refresh_token(req.refresh_token.trim()))
            .fetch_optional(&state.db)
            .await?;
    if let Some((user_id, family)) = row {
        let mut conn = state.db.acquire().await?;
        revoke_family(&mut conn, &family).await?;
        let active_sessions: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM refresh_tokens
             WHERE user_id = ?1 AND revoked_at IS NULL AND expires_at > ?2",
        )
        .bind(user_id)
        .bind(now_ms())
        .fetch_one(&mut *conn)
        .await
        .unwrap_or(0);
        if active_sessions == 0 {
            state.hub.disconnect_user(user_id);
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn username_and_password_rules() {
        assert_eq!(validate_username("  Neo_1.x ").unwrap(), "Neo_1.x");
        for bad in ["ab", "has space", "tag#1234", "é-accent", &"a".repeat(25)] {
            assert!(validate_username(bad).is_err(), "{bad}");
        }
        assert!(validate_password("1234567").is_err());
        assert!(validate_password("12345678").is_ok());
        assert!(validate_password(&"p".repeat(257)).is_err());
    }
}
