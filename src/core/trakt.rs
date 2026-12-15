use crate::core::models::{ContentType, TraktSettings};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;

const TRAKT_API_BASE: &str = "https://api.trakt.tv";

#[derive(Debug, Clone, Deserialize)]
pub struct TraktDeviceCodeResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TraktTokenResponse {
    pub access_token: String,
    pub refresh_token: String,
    #[allow(dead_code)]
    pub expires_in: u64,
}

pub enum TraktPollResult {
    Ok(TraktTokenResponse),
    Pending,
    SlowDown,
    Expired,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ScrobbleAction {
    Start,
    Pause,
    Stop,
}

impl ScrobbleAction {
    fn as_str(self) -> &'static str {
        match self {
            ScrobbleAction::Start => "start",
            ScrobbleAction::Pause => "pause",
            ScrobbleAction::Stop => "stop",
        }
    }
}

fn build_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent("WatchR-Rust/0.1")
        .build()
        .map_err(|e| format!("Client HTTP Trakt impossible : {e}"))
}

pub async fn request_device_code(client_id: &str) -> Result<TraktDeviceCodeResponse, String> {
    let cid = client_id.trim();
    if cid.is_empty() {
        return Err("Client ID Trakt requis.".into());
    }
    let client = build_client()?;
    let res = client
        .post(format!("{TRAKT_API_BASE}/oauth/device/code"))
        .header("Content-Type", "application/json")
        .header("trakt-api-version", "2")
        .header("trakt-api-key", cid)
        .json(&json!({ "client_id": cid }))
        .send()
        .await
        .map_err(|e| format!("Erreur réseau Trakt : {e}"))?;

    if !res.ok_status_check() {
        return Err(format!(
            "Erreur Trakt OAuth ({}) — vérifiez votre Client ID.",
            res.status().as_u16()
        ));
    }

    res.json::<TraktDeviceCodeResponse>()
        .await
        .map_err(|e| format!("Réponse Trakt invalide : {e}"))
}

pub async fn poll_device_token(
    client_id: &str,
    client_secret: &str,
    device_code: &str,
) -> Result<TraktPollResult, String> {
    let client = build_client()?;
    let res = client
        .post(format!("{TRAKT_API_BASE}/oauth/device/token"))
        .header("Content-Type", "application/json")
        .header("trakt-api-version", "2")
        .header("trakt-api-key", client_id.trim())
        .json(&json!({
            "code": device_code,
            "client_id": client_id.trim(),
            "client_secret": client_secret.trim(),
        }))
        .send()
        .await
        .map_err(|e| format!("Erreur réseau Trakt : {e}"))?;

    match res.status().as_u16() {
        200 => {
            let tok = res
                .json::<TraktTokenResponse>()
                .await
                .map_err(|e| format!("Token Trakt invalide : {e}"))?;
            Ok(TraktPollResult::Ok(tok))
        }
        400 => Ok(TraktPollResult::Pending),
        429 => Ok(TraktPollResult::SlowDown),
        _ => Ok(TraktPollResult::Expired),
    }
}

pub async fn fetch_username(client_id: &str, access_token: &str) -> Option<String> {
    let client = build_client().ok()?;
    let res = client
        .get(format!("{TRAKT_API_BASE}/users/me"))
        .header("Content-Type", "application/json")
        .header("trakt-api-version", "2")
        .header("trakt-api-key", client_id.trim())
        .header("Authorization", format!("Bearer {}", access_token.trim()))
        .send()
        .await
        .ok()?;

    if !res.status().is_success() {
        return None;
    }
    let val = res.json::<serde_json::Value>().await.ok()?;
    val.get("username")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
}

#[allow(clippy::too_many_arguments)]
pub async fn scrobble(
    trakt: &TraktSettings,
    action: ScrobbleAction,
    media_type: ContentType,
    media_id: &str,
    season: Option<i64>,
    episode: Option<i64>,
    current_time: f64,
    duration: f64,
) {
    if !trakt.enabled || trakt.client_id.trim().is_empty() || trakt.access_token.trim().is_empty()
    {
        return;
    }
    if !media_id.starts_with("tt") || duration <= 0.0 {
        return;
    }
    let progress = ((current_time / duration) * 100.0).clamp(0.0, 100.0);
    let progress = (progress * 100.0).round() / 100.0;

    let body = match (media_type, season, episode) {
        (ContentType::Series, Some(s), Some(e)) => json!({
            "show": { "ids": { "imdb": media_id } },
            "episode": { "season": s, "number": e },
            "progress": progress,
        }),
        _ => json!({
            "movie": { "ids": { "imdb": media_id } },
            "progress": progress,
        }),
    };

    let Ok(client) = build_client() else {
        return;
    };

    let _ = client
        .post(format!("{TRAKT_API_BASE}/scrobble/{}", action.as_str()))
        .header("Content-Type", "application/json")
        .header("trakt-api-version", "2")
        .header("trakt-api-key", trakt.client_id.trim())
        .header("Authorization", format!("Bearer {}", trakt.access_token.trim()))
        .json(&body)
        .send()
        .await;
}

trait ResponseOkExt {
    fn ok_status_check(&self) -> bool;
}

impl ResponseOkExt for reqwest::Response {
    fn ok_status_check(&self) -> bool {
        self.status().is_success()
    }
}
