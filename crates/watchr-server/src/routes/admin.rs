use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use watchr_shared::{CreateInviteRequest, Invite, Role};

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
