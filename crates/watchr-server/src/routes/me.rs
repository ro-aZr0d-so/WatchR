use axum::Json;
use axum::extract::State;
use sqlx::SqlitePool;
use watchr_shared::{PatchMeRequest, Role, UserPrefs, UserProfile};

use crate::AppState;
use crate::auth::AuthUser;
use crate::error::{AppError, AppResult};

#[derive(sqlx::FromRow)]
struct UserRow {
    id: i64,
    username: String,
    friend_code: String,
    role: String,
    avatar_url: Option<String>,
    prefs: String,
    invisible: bool,
    created_at: i64,
}

pub(crate) async fn load_profile(db: &SqlitePool, user_id: i64) -> AppResult<UserProfile> {
    let row: UserRow = sqlx::query_as(
        "SELECT id, username, friend_code, role, avatar_url, prefs, invisible, created_at
         FROM users WHERE id = ?1",
    )
    .bind(user_id)
    .fetch_optional(db)
    .await?
    // A valid token for a user that no longer exists.
    .ok_or(AppError::Unauthorized)?;
    Ok(UserProfile {
        id: row.id,
        username: row.username,
        friend_code: row.friend_code,
        role: Role::parse(&row.role).unwrap_or(Role::User),
        avatar_url: row.avatar_url,
        prefs: serde_json::from_str(&row.prefs).unwrap_or_default(),
        invisible: row.invisible,
        created_at: row.created_at,
    })
}

pub async fn get_me(user: AuthUser, State(state): State<AppState>) -> AppResult<Json<UserProfile>> {
    Ok(Json(load_profile(&state.db, user.id).await?))
}

pub async fn patch_me(
    user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PatchMeRequest>,
) -> AppResult<Json<UserProfile>> {
    let avatar = req.avatar_url.as_deref().map(validate_avatar).transpose()?;
    let prefs = req
        .prefs
        .as_ref()
        .map(|p| {
            validate_prefs(p)?;
            serde_json::to_string(p).map_err(|_| AppError::Internal)
        })
        .transpose()?;

    sqlx::query(
        "UPDATE users SET
            avatar_url = CASE WHEN ?1 THEN ?2 ELSE avatar_url END,
            prefs = COALESCE(?3, prefs),
            invisible = COALESCE(?4, invisible)
         WHERE id = ?5",
    )
    .bind(avatar.is_some())
    .bind(avatar.flatten())
    .bind(prefs)
    .bind(req.invisible)
    .bind(user.id)
    .execute(&state.db)
    .await?;
    if req.invisible.is_some() {
        crate::friends::broadcast_presence(&state, user.id).await;
    }
    Ok(Json(load_profile(&state.db, user.id).await?))
}

/// `""` clears the avatar (`Some(None)`); otherwise an http(s) URL.
fn validate_avatar(raw: &str) -> AppResult<Option<String>> {
    let url = raw.trim();
    if url.is_empty() {
        return Ok(None);
    }
    let scheme_ok = url.starts_with("https://") || url.starts_with("http://");
    if !scheme_ok || url.len() > 512 || url.chars().any(char::is_whitespace) {
        return Err(AppError::BadRequest(
            "avatar_url: http(s) URL of at most 512 characters",
        ));
    }
    Ok(Some(url.to_string()))
}

fn validate_prefs(prefs: &UserPrefs) -> AppResult<()> {
    let lang_ok = |lang: &Option<String>| {
        lang.as_deref().is_none_or(|l| {
            (1..=16).contains(&l.len()) && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
    };
    if lang_ok(&prefs.audio_language) && lang_ok(&prefs.subtitle_language) {
        Ok(())
    } else {
        Err(AppError::BadRequest(
            "prefs: languages are 1-16 letters, digits or '-' (e.g. fr, pt-BR)",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_and_prefs_validation() {
        assert_eq!(validate_avatar(" ").unwrap(), None);
        assert_eq!(
            validate_avatar("https://img.example/a.png")
                .unwrap()
                .as_deref(),
            Some("https://img.example/a.png")
        );
        assert!(validate_avatar("javascript:alert(1)").is_err());
        assert!(validate_avatar("https://a b").is_err());

        let ok = UserPrefs {
            audio_language: Some("pt-BR".into()),
            subtitle_language: None,
        };
        assert!(validate_prefs(&ok).is_ok());
        let bad = UserPrefs {
            audio_language: Some("<script>".into()),
            subtitle_language: None,
        };
        assert!(validate_prefs(&bad).is_err());
    }
}
