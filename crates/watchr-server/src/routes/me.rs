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
    bio: String,
    favorite_genres: String,
    avatar_color: Option<String>,
    totp_enabled: bool,
}

pub(crate) async fn load_profile(db: &SqlitePool, user_id: i64) -> AppResult<UserProfile> {
    let row: UserRow = sqlx::query_as(
        "SELECT id, username, friend_code, role, avatar_url, prefs, invisible, created_at,
                bio, favorite_genres, avatar_color, totp_enabled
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
        bio: row.bio,
        favorite_genres: serde_json::from_str(&row.favorite_genres).unwrap_or_default(),
        avatar_color: row.avatar_color,
        totp_enabled: row.totp_enabled,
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

    let bio = req.bio.as_deref().map(validate_bio).transpose()?;
    let genres = req
        .favorite_genres
        .as_deref()
        .map(validate_genres)
        .transpose()?
        .map(|g| serde_json::to_string(&g).map_err(|_| AppError::Internal))
        .transpose()?;
    let color = req
        .avatar_color
        .as_deref()
        .map(validate_color)
        .transpose()?;

    sqlx::query(
        "UPDATE users SET
            avatar_url = CASE WHEN ?1 THEN ?2 ELSE avatar_url END,
            prefs = COALESCE(?3, prefs),
            invisible = COALESCE(?4, invisible),
            bio = COALESCE(?6, bio),
            favorite_genres = COALESCE(?7, favorite_genres),
            avatar_color = CASE WHEN ?8 THEN ?9 ELSE avatar_color END
         WHERE id = ?5",
    )
    .bind(avatar.is_some())
    .bind(avatar.flatten())
    .bind(prefs)
    .bind(req.invisible)
    .bind(user.id)
    .bind(bio)
    .bind(genres)
    .bind(color.is_some())
    .bind(color.flatten())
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

fn is_plain_text(text: &str) -> bool {
    !text.chars().any(|c| c.is_control() && c != '\n')
}

fn validate_bio(raw: &str) -> AppResult<String> {
    let bio = raw.trim();
    if bio.chars().count() > 280 || !is_plain_text(bio) {
        return Err(AppError::BadRequest("bio: at most 280 characters of text"));
    }
    Ok(bio.to_string())
}

/// Trims and drops duplicates (case ignored), keeping the first spelling.
fn validate_genres(raw: &[String]) -> AppResult<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for genre in raw.iter().map(|g| g.trim()) {
        let len = genre.chars().count();
        if !(1..=32).contains(&len) || genre.chars().any(char::is_control) {
            return Err(AppError::BadRequest(
                "favorite_genres: 1-32 characters each",
            ));
        }
        if !out.iter().any(|g| g.eq_ignore_ascii_case(genre)) {
            out.push(genre.to_string());
        }
    }
    if out.len() > 8 {
        return Err(AppError::BadRequest("favorite_genres: at most 8"));
    }
    Ok(out)
}

/// `""` clears the colour (`Some(None)`); otherwise `#RRGGBB`.
fn validate_color(raw: &str) -> AppResult<Option<String>> {
    let color = raw.trim();
    if color.is_empty() {
        return Ok(None);
    }
    let ok = color.len() == 7
        && color.starts_with('#')
        && color[1..].bytes().all(|b| b.is_ascii_hexdigit());
    if !ok {
        return Err(AppError::BadRequest("avatar_color: #RRGGBB"));
    }
    Ok(Some(color.to_ascii_uppercase()))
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

/// The caller's AIOStreams configuration, created on first call.
pub async fn aiostreams(
    user: AuthUser,
    State(state): State<AppState>,
) -> AppResult<Json<watchr_shared::AioStreamsAccount>> {
    state.aiostreams_limiter.check(Some(user.id))?;
    crate::aiostreams::ensure(&state, user.id)
        .await?
        .map(Json)
        .ok_or(AppError::NotFound)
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

    #[test]
    fn social_profile_validation() {
        assert_eq!(validate_bio("  Fan de SF \n").unwrap(), "Fan de SF");
        assert!(validate_bio(&"a".repeat(281)).is_err());
        assert!(validate_bio("a\u{7}b").is_err());
        let genres = vec![" Sci-Fi ".to_string(), "sci-fi".into(), "Drame".into()];
        assert_eq!(validate_genres(&genres).unwrap(), vec!["Sci-Fi", "Drame"]);
        assert!(validate_genres(&["".to_string()]).is_err());
        assert!(validate_genres(&(0..9).map(|i| i.to_string()).collect::<Vec<_>>()).is_err());
        assert_eq!(
            validate_color("#ff5a1f").unwrap().as_deref(),
            Some("#FF5A1F")
        );
        assert_eq!(validate_color("").unwrap(), None);
        assert!(validate_color("red").is_err());
    }
}
