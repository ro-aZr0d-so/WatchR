use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use watchr_shared::friends::{Recommendation, SendRecommendation};
use watchr_shared::ws::ServerEvent;

use crate::AppState;
use crate::auth::AuthUser;
use crate::error::{AppError, AppResult};
use crate::friends::are_friends;
use crate::social::{self, NewRecommendation};

pub async fn list(
    user: AuthUser,
    State(state): State<AppState>,
) -> AppResult<Json<Vec<Recommendation>>> {
    Ok(Json(social::received(&state.db, user.id).await?))
}

pub async fn send(
    user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<SendRecommendation>,
) -> AppResult<(StatusCode, Json<Recommendation>)> {
    state.user_action_limiter.check(Some(user.id))?;
    let to = req.to_user_id;
    let rec = validate(req)?;
    if to == user.id || !are_friends(&state.db, user.id, to).await? {
        return Err(AppError::ForbiddenMsg(
            "only friends can receive recommendations",
        ));
    }
    let saved = social::insert(&state.db, user.id, to, rec).await?;
    state
        .hub
        .send_to_user(to, &ServerEvent::Recommendation(saved.clone()));
    Ok((StatusCode::CREATED, Json(saved)))
}

pub async fn remove(
    user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> AppResult<StatusCode> {
    if social::delete(&state.db, user.id, id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(AppError::NotFound)
    }
}

fn text(raw: &str, max: usize) -> Option<String> {
    let t = raw.trim();
    (t.chars().count() <= max && !t.chars().any(|c| c.is_control() && c != '\n'))
        .then(|| t.to_string())
}

fn validate(req: SendRecommendation) -> AppResult<NewRecommendation> {
    let media_id = text(&req.media_id, 128)
        .filter(|m| !m.is_empty() && !m.contains(char::is_whitespace))
        .ok_or(AppError::BadRequest(
            "media_id: 1-128 characters, no spaces",
        ))?;
    let media_type = Some(req.media_type.trim())
        .filter(|t| matches!(*t, "movie" | "series" | "channel" | "tv"))
        .ok_or(AppError::BadRequest(
            "media_type: movie, series, channel or tv",
        ))?
        .to_string();
    let title = text(&req.title, 200)
        .filter(|t| !t.is_empty())
        .ok_or(AppError::BadRequest("title: 1-200 characters"))?;
    let message =
        text(&req.message, 280).ok_or(AppError::BadRequest("message: at most 280 characters"))?;
    let poster = match req
        .poster
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        None => None,
        Some(p)
            if p.len() <= 512
                && (p.starts_with("https://") || p.starts_with("http://"))
                && !p.contains(char::is_whitespace) =>
        {
            Some(p.to_string())
        }
        Some(_) => {
            return Err(AppError::BadRequest(
                "poster: http(s) URL of at most 512 characters",
            ));
        }
    };
    let party_code = match req
        .party_code
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        None => None,
        Some(c) if c.len() == 6 && c.bytes().all(|b| b.is_ascii_alphanumeric()) => {
            Some(c.to_ascii_uppercase())
        }
        Some(_) => return Err(AppError::BadRequest("party_code: 6 letters or digits")),
    };
    Ok(NewRecommendation {
        media_id,
        media_type,
        title,
        poster,
        message,
        party_code,
    })
}
