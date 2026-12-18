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
    match serde_json::from_str::<serde_json::Value>(&req.data) {
        Ok(serde_json::Value::Array(list)) if list.len() <= MAX_SHARED_ADDONS => {
            for item in &list {
                let Some(obj) = item.as_object() else {
                    return Err(AppError::BadRequest(
                        "data: each shared addon must be a JSON object",
                    ));
                };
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
            }
        }
        _ => {
            return Err(AppError::BadRequest(
                "data: JSON array of at most 100 addons",
            ));
        }
    }
    let now = now_ms();
    sqlx::query(
        "INSERT INTO shared_addons (id, data, updated_at, updated_by) VALUES (1, ?1, ?2, ?3)
         ON CONFLICT (id) DO UPDATE SET
            data = excluded.data, updated_at = excluded.updated_at, updated_by = excluded.updated_by",
    )
    .bind(&req.data)
    .bind(now)
    .bind(user.id)
    .execute(&state.db)
    .await?;
    tracing::info!(admin_id = user.id, "shared addons published");
    state
        .hub
        .broadcast(&ServerEvent::AddonsUpdated { updated_at: now });
    Ok(Json(SharedAddons {
        data: req.data,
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
