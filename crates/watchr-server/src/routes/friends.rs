use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use watchr_shared::friends::{Friend, FriendRequest, FriendStatus};
use watchr_shared::ws::ServerEvent;

use crate::AppState;
use crate::auth::AuthUser;
use crate::error::{AppError, AppResult};
use crate::friends::{broadcast_presence, hide_from};
use crate::util::now_ms;

#[derive(sqlx::FromRow)]
struct UserCard {
    id: i64,
    username: String,
    friend_code: String,
    avatar_url: Option<String>,
    avatar_color: Option<String>,
    invisible: bool,
}

impl UserCard {
    fn into_friend(self, state: &AppState, status: FriendStatus) -> Friend {
        let (online, activity) = if status == FriendStatus::Accepted {
            state.hub.presence_of(self.id, self.invisible)
        } else {
            (false, None)
        };
        Friend {
            user_id: self.id,
            username: self.username,
            friend_code: self.friend_code,
            avatar_url: self.avatar_url,
            avatar_color: self.avatar_color,
            status,
            online,
            activity,
        }
    }
}

async fn user_card(state: &AppState, user_id: i64) -> AppResult<UserCard> {
    sqlx::query_as(
        "SELECT id, username, friend_code, avatar_url, avatar_color, invisible FROM users WHERE id = ?1",
    )
    .bind(user_id)
    .fetch_optional(&state.db)
    .await?
    .ok_or(AppError::NotFound)
}

/// `(id, requester_id, status)` of the row linking two users, if any.
async fn pair(state: &AppState, a: i64, b: i64) -> AppResult<Option<(i64, i64, String)>> {
    Ok(sqlx::query_as(
        "SELECT id, requester_id, status FROM friendships
         WHERE (requester_id = ?1 AND addressee_id = ?2) OR (requester_id = ?2 AND addressee_id = ?1)",
    )
    .bind(a)
    .bind(b)
    .fetch_optional(&state.db)
    .await?)
}

/// Sends a request, or accepts theirs if they already asked. Blocked pairs
/// answer 404, as if the user did not exist.
pub async fn request(
    user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<FriendRequest>,
) -> AppResult<(StatusCode, Json<Friend>)> {
    state.user_action_limiter.check(Some(user.id))?;
    let lookup = match (req.friend_code.as_deref(), req.username.as_deref()) {
        (Some(code), _) if !code.trim().is_empty() => {
            sqlx::query_as::<_, UserCard>(
                "SELECT id, username, friend_code, avatar_url, avatar_color, invisible FROM users WHERE friend_code = ?1 OR legacy_friend_code = ?1",
            )
            .bind(crate::util::normalize_friend_code(code))
            .fetch_optional(&state.db)
            .await?
        }
        (_, Some(name)) if !name.trim().is_empty() => {
            sqlx::query_as::<_, UserCard>(
                "SELECT id, username, friend_code, avatar_url, avatar_color, invisible FROM users WHERE username = ?1",
            )
            .bind(name.trim())
            .fetch_optional(&state.db)
            .await?
        }
        _ => return Err(AppError::BadRequest("give a username or a friend_code")),
    };
    let target = lookup.ok_or(AppError::NotFound)?;
    if target.id == user.id {
        return Err(AppError::BadRequest("you cannot add yourself"));
    }

    let now = now_ms();
    let me = user_card(&state, user.id).await?;
    match pair(&state, user.id, target.id).await? {
        None => {
            sqlx::query(
                "INSERT INTO friendships (requester_id, addressee_id, status, created_at, updated_at)
                 VALUES (?1, ?2, 'pending', ?3, ?3)",
            )
            .bind(user.id)
            .bind(target.id)
            .bind(now)
            .execute(&state.db)
            .await?;
            state.hub.send_to_user(
                target.id,
                &ServerEvent::FriendRequest {
                    user_id: me.id,
                    username: me.username,
                    friend_code: me.friend_code,
                },
            );
            Ok((
                StatusCode::CREATED,
                Json(target.into_friend(&state, FriendStatus::PendingOutgoing)),
            ))
        }
        Some((_, _, status)) if status == "accepted" => {
            Err(AppError::Conflict("you are already friends"))
        }
        Some((_, requester, status)) if status == "pending" && requester == user.id => {
            Err(AppError::Conflict("request already sent"))
        }
        Some((id, _, status)) if status == "pending" => {
            accept_row(&state, id, user.id, &me.username, target.id).await?;
            Ok((
                StatusCode::OK,
                Json(target.into_friend(&state, FriendStatus::Accepted)),
            ))
        }
        Some(_) => Err(AppError::NotFound),
    }
}

async fn accept_row(
    state: &AppState,
    row_id: i64,
    me: i64,
    my_name: &str,
    requester: i64,
) -> AppResult<()> {
    sqlx::query("UPDATE friendships SET status = 'accepted', updated_at = ?1 WHERE id = ?2")
        .bind(now_ms())
        .bind(row_id)
        .execute(&state.db)
        .await?;
    state.hub.send_to_user(
        requester,
        &ServerEvent::FriendAccepted {
            user_id: me,
            username: my_name.to_string(),
        },
    );
    broadcast_presence(state, me).await;
    broadcast_presence(state, requester).await;
    Ok(())
}

/// `{id}` is the user id of the person who sent the request.
pub async fn accept(
    user: AuthUser,
    State(state): State<AppState>,
    Path(other): Path<i64>,
) -> AppResult<Json<Friend>> {
    let row: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM friendships
         WHERE requester_id = ?1 AND addressee_id = ?2 AND status = 'pending'",
    )
    .bind(other)
    .bind(user.id)
    .fetch_optional(&state.db)
    .await?;
    let row = row.ok_or(AppError::NotFound)?;
    let me = user_card(&state, user.id).await?;
    accept_row(&state, row, user.id, &me.username, other).await?;
    let friend = user_card(&state, other).await?;
    Ok(Json(friend.into_friend(&state, FriendStatus::Accepted)))
}

pub async fn block(
    user: AuthUser,
    State(state): State<AppState>,
    Path(other): Path<i64>,
) -> AppResult<StatusCode> {
    state.user_action_limiter.check(Some(user.id))?;
    if other == user.id {
        return Err(AppError::BadRequest("you cannot block yourself"));
    }
    let now = now_ms();
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
    // A user blocked by `other` cannot overwrite that block (404, like an unknown user).
    let blocked_by_other: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM friendships
         WHERE requester_id = ?1 AND addressee_id = ?2 AND status = 'blocked')",
    )
    .bind(other)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    let target_exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id = ?1)")
            .bind(other)
            .fetch_one(&mut *tx)
            .await?;
    if blocked_by_other || !target_exists {
        return Err(AppError::NotFound);
    }
    sqlx::query(
        "DELETE FROM friendships
         WHERE (requester_id = ?1 AND addressee_id = ?2) OR (requester_id = ?2 AND addressee_id = ?1)",
    )
    .bind(user.id)
    .bind(other)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO friendships (requester_id, addressee_id, status, created_at, updated_at)
         VALUES (?1, ?2, 'blocked', ?3, ?3)",
    )
    .bind(user.id)
    .bind(other)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    hide_from(&state, user.id, other);
    hide_from(&state, other, user.id);
    Ok(StatusCode::NO_CONTENT)
}

/// Unfriend, cancel or decline a request, or lift my own block.
/// A block set by the other user cannot be removed (404, like an unknown user).
pub async fn remove(
    user: AuthUser,
    State(state): State<AppState>,
    Path(other): Path<i64>,
) -> AppResult<StatusCode> {
    let removed = sqlx::query(
        "DELETE FROM friendships
         WHERE ((requester_id = ?1 AND addressee_id = ?2) OR (requester_id = ?2 AND addressee_id = ?1))
           AND NOT (status = 'blocked' AND requester_id = ?2)",
    )
    .bind(user.id)
    .bind(other)
    .execute(&state.db)
    .await?
    .rows_affected();
    if removed == 0 {
        return Err(AppError::NotFound);
    }
    hide_from(&state, user.id, other);
    hide_from(&state, other, user.id);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(sqlx::FromRow)]
struct FriendRow {
    status: String,
    requester_id: i64,
    #[sqlx(flatten)]
    user: UserCard,
}

/// Friends, pending requests both ways and the users I blocked.
/// Users who blocked me are not listed.
pub async fn list(user: AuthUser, State(state): State<AppState>) -> AppResult<Json<Vec<Friend>>> {
    let rows: Vec<FriendRow> = sqlx::query_as(
        "SELECT f.status, f.requester_id, u.id, u.username, u.friend_code, u.avatar_url, u.avatar_color, u.invisible
         FROM friendships f
         JOIN users u ON u.id = CASE WHEN f.requester_id = ?1 THEN f.addressee_id ELSE f.requester_id END
         WHERE (f.requester_id = ?1 OR f.addressee_id = ?1)
           AND NOT (f.status = 'blocked' AND f.requester_id <> ?1)
         ORDER BY u.username",
    )
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;
    let friends = rows
        .into_iter()
        .map(|row| {
            let status = match (row.status.as_str(), row.requester_id == user.id) {
                ("accepted", _) => FriendStatus::Accepted,
                ("pending", true) => FriendStatus::PendingOutgoing,
                ("pending", false) => FriendStatus::PendingIncoming,
                _ => FriendStatus::Blocked,
            };
            row.user.into_friend(&state, status)
        })
        .collect();
    Ok(Json(friends))
}
