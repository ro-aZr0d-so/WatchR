use sqlx::SqlitePool;
use watchr_shared::ws::ServerEvent;

use crate::AppState;

pub async fn accepted_friend_ids(db: &SqlitePool, user_id: i64) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT CASE WHEN requester_id = ?1 THEN addressee_id ELSE requester_id END
         FROM friendships
         WHERE status = 'accepted' AND (requester_id = ?1 OR addressee_id = ?1)",
    )
    .bind(user_id)
    .fetch_all(db)
    .await
}

pub async fn are_friends(db: &SqlitePool, a: i64, b: i64) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM friendships WHERE status = 'accepted'
            AND ((requester_id = ?1 AND addressee_id = ?2) OR (requester_id = ?2 AND addressee_id = ?1)))",
    )
    .bind(a)
    .bind(b)
    .fetch_one(db)
    .await
}

/// Tells every online friend of `user_id` what they may see of them now.
pub async fn broadcast_presence(state: &AppState, user_id: i64) {
    let lookup = async {
        let invisible: bool = sqlx::query_scalar("SELECT invisible FROM users WHERE id = ?1")
            .bind(user_id)
            .fetch_optional(&state.db)
            .await?
            .unwrap_or(true);
        Ok::<_, sqlx::Error>((invisible, accepted_friend_ids(&state.db, user_id).await?))
    };
    match lookup.await {
        Ok((invisible, friends)) => {
            let (online, activity) = state.hub.presence_of(user_id, invisible);
            let event = ServerEvent::Presence {
                user_id,
                online,
                activity,
            };
            for friend in friends {
                state.hub.send_to_user(friend, &event);
            }
        }
        Err(err) => tracing::warn!(error = %err, user_id, "presence broadcast failed"),
    }
}

/// Makes `user_id` look offline to `other` (unfriended or blocked).
pub fn hide_from(state: &AppState, user_id: i64, other: i64) {
    state.hub.send_to_user(
        other,
        &ServerEvent::Presence {
            user_id,
            online: false,
            activity: None,
        },
    );
}
