use std::sync::OnceLock;

use argon2::{Argon2, PasswordHasher, PasswordVerifier};
use axum::extract::FromRequestParts;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqliteConnection;
use watchr_shared::{Role, TokenPair};

use crate::AppState;
use crate::error::{AppError, AppResult};
use crate::util::{hex, now_ms, random_bytes};

#[derive(Serialize, Deserialize)]
struct Claims {
    sub: String,
    role: Role,
    iat: u64,
    exp: u64,
}

pub struct JwtKeys {
    encoding: EncodingKey,
    decoding: DecodingKey,
    validation: Validation,
}

impl JwtKeys {
    pub fn new(secret: &str) -> Result<Self, String> {
        let invalid = |_| "invalid JWT secret".to_string();
        let mut validation = Validation::new(Algorithm::HS256);
        validation.leeway = 5;
        Ok(Self {
            encoding: EncodingKey::from_secret(secret.as_bytes()).map_err(invalid)?,
            decoding: DecodingKey::from_secret(secret.as_bytes()).map_err(invalid)?,
            validation,
        })
    }

    pub fn issue_access(&self, user_id: i64, role: Role, ttl_secs: u64) -> AppResult<String> {
        let iat = (now_ms() / 1000) as u64;
        let claims = Claims {
            sub: user_id.to_string(),
            role,
            iat,
            exp: iat + ttl_secs,
        };
        encode(&Header::new(Algorithm::HS256), &claims, &self.encoding).map_err(|err| {
            tracing::error!(error = %err, "JWT encoding failed");
            AppError::Internal
        })
    }

    pub fn verify_access(&self, token: &str) -> Option<AuthUser> {
        let data = decode::<Claims>(token, &self.decoding, &self.validation).ok()?;
        Some(AuthUser {
            id: data.claims.sub.parse().ok()?,
            role: data.claims.role,
            exp: data.claims.exp,
        })
    }
}

/// Caller authenticated by a `Bearer` access token. The role is the one at
/// token issue time: endpoints that need admin rights re-check it in the DB.
#[derive(Debug, Clone, Copy)]
pub struct AuthUser {
    pub id: i64,
    pub role: Role,
    pub exp: u64,
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> AppResult<Self> {
        parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .and_then(|token| state.jwt.verify_access(token.trim()))
            .ok_or(AppError::Unauthorized)
    }
}

pub async fn require_admin(conn: &sqlx::SqlitePool, user: AuthUser) -> AppResult<()> {
    let role: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE id = ?1")
        .bind(user.id)
        .fetch_optional(conn)
        .await?;
    match role.as_deref() {
        Some("admin") => Ok(()),
        Some(_) => Err(AppError::Forbidden),
        None => Err(AppError::Unauthorized),
    }
}

/// Argon2id with the crate defaults (19 MiB, t=2), off the async runtime.
pub async fn hash_password(password: String) -> AppResult<String> {
    blocking(move || {
        Argon2::default()
            .hash_password(password.as_bytes())
            .map(|hash| hash.to_string())
            .map_err(|err| {
                tracing::error!(error = %err, "password hashing failed");
                AppError::Internal
            })
    })
    .await?
}

/// Unknown users are checked against a dummy hash so timing does not reveal
/// which usernames exist.
pub async fn verify_password(password: String, hash: Option<String>) -> AppResult<bool> {
    static DUMMY: OnceLock<String> = OnceLock::new();
    blocking(move || {
        let argon = Argon2::default();
        match hash {
            Some(hash) => argon
                .verify_password(password.as_bytes(), hash.as_str())
                .is_ok(),
            None => {
                let dummy = DUMMY.get_or_init(|| {
                    argon
                        .hash_password(b"watchr-timing-dummy")
                        .map(|h| h.to_string())
                        .unwrap_or_default()
                });
                let _ = argon.verify_password(password.as_bytes(), dummy.as_str());
                false
            }
        }
    })
    .await
}

async fn blocking<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> AppResult<T> {
    tokio::task::spawn_blocking(job).await.map_err(|err| {
        tracing::error!(error = %err, "blocking task failed");
        AppError::Internal
    })
}

pub fn hash_refresh_token(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// Issues an access token and stores a new refresh token. `family` continues an
/// existing session (rotation); `None` starts a new one.
pub async fn issue_tokens(
    conn: &mut SqliteConnection,
    state: &AppState,
    user_id: i64,
    role: Role,
    family: Option<String>,
) -> AppResult<TokenPair> {
    let ttl = state.cfg.access_ttl_secs;
    let access_token = state.jwt.issue_access(user_id, role, ttl)?;
    let refresh_token = hex(&random_bytes::<32>()?);
    let family = match family {
        Some(family) => family,
        None => hex(&random_bytes::<16>()?),
    };
    let now = now_ms();
    sqlx::query(
        "INSERT INTO refresh_tokens (user_id, token_hash, family_id, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )
    .bind(user_id)
    .bind(hash_refresh_token(&refresh_token))
    .bind(family)
    .bind(now)
    .bind(now + (state.cfg.refresh_ttl_secs * 1000) as i64)
    .execute(conn)
    .await?;
    Ok(TokenPair {
        access_token,
        refresh_token,
        token_type: "Bearer".into(),
        expires_in: ttl,
    })
}

pub async fn revoke_family(conn: &mut SqliteConnection, family: &str) -> AppResult<()> {
    sqlx::query(
        "UPDATE refresh_tokens SET revoked_at = ?1 WHERE family_id = ?2 AND revoked_at IS NULL",
    )
    .bind(now_ms())
    .bind(family)
    .execute(conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_tokens_round_trip_and_reject_tampering() {
        let keys = JwtKeys::new(&"k".repeat(32)).unwrap();
        let token = keys.issue_access(42, Role::Admin, 60).unwrap();
        let user = keys.verify_access(&token).unwrap();
        assert_eq!((user.id, user.role), (42, Role::Admin));

        let other = JwtKeys::new(&"z".repeat(32)).unwrap();
        assert!(other.verify_access(&token).is_none());
        assert!(keys.verify_access("not.a.jwt").is_none());
    }

    #[tokio::test]
    async fn passwords_hash_and_verify() {
        let hash = hash_password("correct horse".into()).await.unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert!(
            verify_password("correct horse".into(), Some(hash.clone()))
                .await
                .unwrap()
        );
        assert!(!verify_password("wrong".into(), Some(hash)).await.unwrap());
        assert!(!verify_password("anything".into(), None).await.unwrap());
    }
}
