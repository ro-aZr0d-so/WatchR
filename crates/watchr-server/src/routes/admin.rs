use axum::Json;
use axum::extract::State;
use watchr_shared::SharedAddons;
use watchr_shared::ws::ServerEvent;

use crate::AppState;
use crate::auth::{AuthUser, require_admin};
use crate::error::{AppError, AppResult};
use crate::util::now_ms;

const MAX_SHARED_ADDONS_BYTES: usize = 1024 * 1024;
const MAX_SHARED_ADDONS: usize = 100;

const ALLOWED_ADDON_KEYS: &[&str] = &[
    "id",
    "manifestUrl",
    "baseUrl",
    "manifest",
    "enabled",
    "sortOrder",
    "isDefault",
    "scope",
    "createdAt",
    "updatedAt",
];

const BLOCKED_MANIFEST_KEYS: &[&str] = &[
    "config", "headers", "secrets", "secret", "token", "apiKey", "apikey", "userData",
];

fn sanitize_addon_object(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> AppResult<serde_json::Value> {
    let Some(manifest_url) = obj.get("manifestUrl").and_then(|v| v.as_str()) else {
        return Err(AppError::BadRequest("data: missing or invalid manifestUrl"));
    };
    if watchr_shared::addon_url::validate_shared_addon_url(manifest_url).is_err() {
        return Err(AppError::BadRequest(
            "data: invalid or private addon manifestUrl",
        ));
    }
    if let Some(base_val) = obj.get("baseUrl") {
        let Some(base_url) = base_val.as_str() else {
            return Err(AppError::BadRequest("data: invalid baseUrl"));
        };
        if !base_url.is_empty()
            && watchr_shared::addon_url::validate_shared_addon_url(base_url).is_err()
        {
            return Err(AppError::BadRequest(
                "data: invalid or private addon baseUrl",
            ));
        }
    }

    let mut clean = serde_json::Map::new();
    for &key in ALLOWED_ADDON_KEYS {
        let Some(val) = obj.get(key) else { continue };
        if key == "manifest"
            && let Some(mf) = val.as_object()
        {
            let mut clean_mf = serde_json::Map::new();
            for (mk, mv) in mf {
                if !BLOCKED_MANIFEST_KEYS
                    .iter()
                    .any(|b| b.eq_ignore_ascii_case(mk))
                {
                    clean_mf.insert(mk.clone(), mv.clone());
                }
            }
            clean.insert(key.to_string(), serde_json::Value::Object(clean_mf));
            continue;
        }
        clean.insert(key.to_string(), val.clone());
    }
    Ok(serde_json::Value::Object(clean))
}

/// Admin: replaces the addon list every user's client installs, and tells the
/// connected clients to pick it up.
pub async fn publish_shared_addons(
    user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<SharedAddons>,
) -> AppResult<Json<SharedAddons>> {
    require_admin(&state.db, user).await?;
    if req.data.len() > MAX_SHARED_ADDONS_BYTES {
        return Err(AppError::BadRequest("data: at most 1 MiB"));
    }
    let sanitized_list = match serde_json::from_str::<serde_json::Value>(&req.data) {
        Ok(serde_json::Value::Array(list)) if list.len() <= MAX_SHARED_ADDONS => {
            let mut out = Vec::with_capacity(list.len());
            for item in &list {
                let Some(obj) = item.as_object() else {
                    return Err(AppError::BadRequest(
                        "data: each shared addon must be a JSON object",
                    ));
                };
                out.push(sanitize_addon_object(obj)?);
            }
            out
        }
        _ => {
            return Err(AppError::BadRequest(
                "data: JSON array of at most 100 addons",
            ));
        }
    };
    let sanitized_data = serde_json::to_string(&sanitized_list).map_err(|_| AppError::Internal)?;
    let now = now_ms();
    sqlx::query(
        "INSERT INTO shared_addons (id, data, updated_at, updated_by) VALUES (1, ?1, ?2, ?3)
         ON CONFLICT (id) DO UPDATE SET
            data = excluded.data, updated_at = excluded.updated_at, updated_by = excluded.updated_by",
    )
    .bind(&sanitized_data)
    .bind(now)
    .bind(user.id)
    .execute(&state.db)
    .await?;
    tracing::info!(admin_id = user.id, "shared addons published");
    state
        .hub
        .broadcast(&ServerEvent::AddonsUpdated { updated_at: now });
    Ok(Json(SharedAddons {
        data: sanitized_data,
        updated_at: now,
    }))
}

/// Any user: the shared addon list, `null` until the admin publishes one.
pub async fn shared_addons(
    _user: AuthUser,
    State(state): State<AppState>,
) -> AppResult<Json<Option<SharedAddons>>> {
    let row: Option<(String, i64)> =
        sqlx::query_as("SELECT data, updated_at FROM shared_addons WHERE id = 1")
            .fetch_optional(&state.db)
            .await?;
    Ok(Json(row.map(|(data, updated_at)| SharedAddons {
        data,
        updated_at,
    })))
}

#[derive(serde::Serialize)]
pub struct AdminUserRow {
    pub id: i64,
    pub username: String,
    pub friend_code: String,
    pub role: String,
    pub created_at: i64,
    pub active_sessions: i64,
}

pub async fn list_users(
    user: AuthUser,
    State(state): State<AppState>,
) -> AppResult<Json<Vec<AdminUserRow>>> {
    require_admin(&state.db, user).await?;
    let now = now_ms();
    let rows: Vec<(i64, String, String, String, i64, i64)> = sqlx::query_as(
        "SELECT u.id, u.username, u.friend_code, u.role, u.created_at,
                (SELECT COUNT(*) FROM refresh_tokens r
                 WHERE r.user_id = u.id AND r.revoked_at IS NULL AND r.expires_at > ?1)
         FROM users u
         ORDER BY u.id ASC",
    )
    .bind(now)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(
        rows.into_iter()
            .map(
                |(id, username, friend_code, role, created_at, active_sessions)| AdminUserRow {
                    id,
                    username,
                    friend_code,
                    role,
                    created_at,
                    active_sessions,
                },
            )
            .collect(),
    ))
}

#[derive(serde::Serialize)]
pub struct RevokeSessionsResponse {
    pub revoked: u64,
}

pub async fn revoke_user_sessions(
    user: AuthUser,
    State(state): State<AppState>,
    axum::extract::Path(target_id): axum::extract::Path<i64>,
) -> AppResult<Json<RevokeSessionsResponse>> {
    require_admin(&state.db, user).await?;
    let now = now_ms();
    let res = sqlx::query(
        "UPDATE refresh_tokens SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL",
    )
    .bind(now)
    .bind(target_id)
    .execute(&state.db)
    .await?;
    state.hub.disconnect_user(target_id);
    tracing::info!(
        admin_id = user.id,
        target_id,
        revoked = res.rows_affected(),
        "admin revoked user sessions"
    );
    Ok(Json(RevokeSessionsResponse {
        revoked: res.rows_affected(),
    }))
}

#[derive(serde::Deserialize)]
pub struct ResetPasswordRequest {
    pub password: String,
}

/// Admin: sets a new password for a user who lost theirs and signs them out everywhere.
pub async fn reset_user_password(
    user: AuthUser,
    State(state): State<AppState>,
    axum::extract::Path(target_id): axum::extract::Path<i64>,
    Json(req): Json<ResetPasswordRequest>,
) -> AppResult<axum::http::StatusCode> {
    require_admin(&state.db, user).await?;
    super::auth::validate_password(&req.password)?;
    let hash = crate::auth::hash_password(req.password).await?;
    let mut tx = state.db.begin().await?;
    let updated = sqlx::query("UPDATE users SET password_hash = ?1 WHERE id = ?2")
        .bind(&hash)
        .bind(target_id)
        .execute(&mut *tx)
        .await?;
    if updated.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    sqlx::query(
        "UPDATE refresh_tokens SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL",
    )
    .bind(now_ms())
    .bind(target_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    state.hub.disconnect_user(target_id);
    tracing::info!(admin_id = user.id, target_id, "admin reset user password");
    Ok(axum::http::StatusCode::NO_CONTENT)
}
