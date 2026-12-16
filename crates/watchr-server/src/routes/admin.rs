use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use watchr_shared::ws::ServerEvent;
use watchr_shared::{CreateInviteRequest, Invite, Role, SharedAddons};

use crate::AppState;
use crate::auth::{AuthUser, require_admin};
use crate::error::{AppError, AppResult};
use crate::util::{invite_code, now_ms};

const DEFAULT_INVITE_HOURS: u32 = 72;
const MAX_INVITE_HOURS: u32 = 30 * 24;

#[derive(sqlx::FromRow)]
struct InviteRow {
    code: String,
    role: String,
    created_at: i64,
    expires_at: i64,
    used_at: Option<i64>,
    used_by: Option<i64>,
}

impl From<InviteRow> for Invite {
    fn from(row: InviteRow) -> Self {
        Invite {
            code: row.code,
            role: Role::parse(&row.role).unwrap_or(Role::User),
            created_at: row.created_at,
            expires_at: row.expires_at,
            used_at: row.used_at,
            used_by: row.used_by,
        }
    }
}

pub async fn create_invite(
    user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<CreateInviteRequest>,
) -> AppResult<(StatusCode, Json<Invite>)> {
    require_admin(&state.db, user).await?;
    let hours = req.expires_in_hours.unwrap_or(DEFAULT_INVITE_HOURS);
    if !(1..=MAX_INVITE_HOURS).contains(&hours) {
        return Err(AppError::BadRequest("expires_in_hours: 1-720"));
    }
    let now = now_ms();
    let row: InviteRow = sqlx::query_as(
        "INSERT INTO invite_codes (code, role, created_by, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         RETURNING code, role, created_at, expires_at, used_at, used_by",
    )
    .bind(invite_code()?)
    .bind(req.role.unwrap_or(Role::User).as_str())
    .bind(user.id)
    .bind(now)
    .bind(now + i64::from(hours) * 3_600_000)
    .fetch_one(&state.db)
    .await?;
    tracing::info!(admin_id = user.id, hours, "invite created");
    Ok((StatusCode::CREATED, Json(row.into())))
}

/// The 100 most recent invites created by admins (bootstrap invite excluded).
pub async fn list_invites(
    user: AuthUser,
    State(state): State<AppState>,
) -> AppResult<Json<Vec<Invite>>> {
    require_admin(&state.db, user).await?;
    let rows: Vec<InviteRow> = sqlx::query_as(
        "SELECT code, role, created_at, expires_at, used_at, used_by FROM invite_codes
         WHERE created_by IS NOT NULL ORDER BY created_at DESC LIMIT 100",
    )
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows.into_iter().map(Invite::from).collect()))
}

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
