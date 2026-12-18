use crate::core::models::{ContentType, TraktSettings};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::OnceLock;
use std::time::Duration;

const TRAKT_API_BASE: &str = "https://api.trakt.tv";
const TRAKT_REFRESH_LEEWAY_SECS: i64 = 300;
const TRAKT_OOB_REDIRECT_URI: &str = "urn:ietf:wg:oauth:2.0:oob";

static TRAKT_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn trakt_client() -> &'static reqwest::Client {
    TRAKT_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .user_agent("WatchR-Rust/0.1")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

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
    pub expires_in: u64,
    #[serde(default)]
    pub created_at: Option<u64>,
}

impl TraktTokenResponse {
    pub fn expires_at_unix(&self, now_unix: i64) -> i64 {
        let base = self
            .created_at
            .and_then(|c| i64::try_from(c).ok())
            .filter(|&c| c > 0)
            .unwrap_or(now_unix);
        let ttl = i64::try_from(self.expires_in).unwrap_or(i64::MAX / 2);
        base.saturating_add(ttl)
    }
}

pub fn token_needs_refresh(trakt: &TraktSettings, now_unix: i64) -> bool {
    trakt.enabled
        && !trakt.client_id.trim().is_empty()
        && !trakt.client_secret.trim().is_empty()
        && !trakt.refresh_token.trim().is_empty()
        && trakt.token_expires_at > 0
        && now_unix.saturating_add(TRAKT_REFRESH_LEEWAY_SECS) >= trakt.token_expires_at
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScrobbleResult {
    Ok,
    Unauthorized,
    Skipped,
    Error(String),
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

pub async fn request_device_code(client_id: &str) -> Result<TraktDeviceCodeResponse, String> {
    let cid = client_id.trim();
    if cid.is_empty() {
        return Err("Client ID Trakt requis.".into());
    }
    let res = trakt_client()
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
    let res = trakt_client()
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

fn build_refresh_body(
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> serde_json::Value {
    json!({
        "refresh_token": refresh_token.trim(),
        "client_id": client_id.trim(),
        "client_secret": client_secret.trim(),
        "redirect_uri": TRAKT_OOB_REDIRECT_URI,
        "grant_type": "refresh_token",
    })
}

pub async fn refresh_access_token(
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> Result<TraktTokenResponse, String> {
    let cid = client_id.trim();
    let csec = client_secret.trim();
    let rtok = refresh_token.trim();
    if cid.is_empty() || csec.is_empty() || rtok.is_empty() {
        return Err("Identifiants de rafraîchissement Trakt incomplets.".into());
    }

    let res = trakt_client()
        .post(format!("{TRAKT_API_BASE}/oauth/token"))
        .header("Content-Type", "application/json")
        .header("trakt-api-version", "2")
        .header("trakt-api-key", cid)
        .json(&build_refresh_body(cid, csec, rtok))
        .send()
        .await
        .map_err(|e| format!("Erreur réseau refresh Trakt : {e}"))?;

    if !res.status().is_success() {
        return Err(format!(
            "Échec du rafraîchissement OAuth Trakt (HTTP {}).",
            res.status().as_u16()
        ));
    }

    res.json::<TraktTokenResponse>()
        .await
        .map_err(|e| format!("Réponse refresh Trakt invalide : {e}"))
}

pub async fn fetch_username(client_id: &str, access_token: &str) -> Option<String> {
    let res = trakt_client()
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

fn build_scrobble_body(
    media_type: ContentType,
    media_id: &str,
    season: Option<i64>,
    episode: Option<i64>,
    current_time: f64,
    duration: f64,
) -> serde_json::Value {
    let progress = ((current_time / duration) * 100.0).clamp(0.0, 100.0);
    let progress = (progress * 100.0).round() / 100.0;

    match (media_type, season, episode) {
        (ContentType::Series, Some(s), Some(e)) => json!({
            "show": { "ids": { "imdb": media_id } },
            "episode": { "season": s, "number": e },
            "progress": progress,
        }),
        _ => json!({
            "movie": { "ids": { "imdb": media_id } },
            "progress": progress,
        }),
    }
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
) -> ScrobbleResult {
    if !trakt.enabled || trakt.client_id.trim().is_empty() || trakt.access_token.trim().is_empty() {
        return ScrobbleResult::Skipped;
    }
    if !media_id.starts_with("tt") || duration <= 0.0 {
        return ScrobbleResult::Skipped;
    }
    let body = build_scrobble_body(
        media_type,
        media_id,
        season,
        episode,
        current_time,
        duration,
    );

    let res = match trakt_client()
        .post(format!("{TRAKT_API_BASE}/scrobble/{}", action.as_str()))
        .header("Content-Type", "application/json")
        .header("trakt-api-version", "2")
        .header("trakt-api-key", trakt.client_id.trim())
        .header(
            "Authorization",
            format!("Bearer {}", trakt.access_token.trim()),
        )
        .json(&body)
        .send()
        .await
    {
        Ok(res) => res,
        Err(err) => return ScrobbleResult::Error(format!("Erreur réseau scrobble Trakt : {err}")),
    };

    let status = res.status();
    if status.as_u16() == 401 {
        ScrobbleResult::Unauthorized
    } else if status.is_success() {
        ScrobbleResult::Ok
    } else {
        ScrobbleResult::Error(format!("HTTP {} lors du scrobble Trakt", status.as_u16()))
    }
}

trait ResponseOkExt {
    fn ok_status_check(&self) -> bool;
}

impl ResponseOkExt for reqwest::Response {
    fn ok_status_check(&self) -> bool {
        self.status().is_success()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trakt_client_is_reused_singleton() {
        assert!(std::ptr::eq(trakt_client(), trakt_client()));
    }

    #[test]
    fn token_refresh_window_and_expiry_calculation() {
        let tok = TraktTokenResponse {
            access_token: "a".into(),
            refresh_token: "r".into(),
            expires_in: 7200,
            created_at: Some(1_000_000),
        };
        assert_eq!(tok.expires_at_unix(999_999), 1_007_200);

        let fallback_tok = TraktTokenResponse {
            access_token: "a".into(),
            refresh_token: "r".into(),
            expires_in: 3600,
            created_at: None,
        };
        assert_eq!(fallback_tok.expires_at_unix(2_000_000), 2_003_600);

        let base = TraktSettings {
            enabled: true,
            client_id: "cid".into(),
            client_secret: "csec".into(),
            access_token: "tok".into(),
            refresh_token: "rtok".into(),
            token_expires_at: 10_000,
            username: "user".into(),
        };
        assert!(!token_needs_refresh(&base, 9_500));
        assert!(token_needs_refresh(&base, 9_700));
        assert!(token_needs_refresh(&base, 10_500));

        let legacy = TraktSettings {
            token_expires_at: 0,
            ..base.clone()
        };
        assert!(!token_needs_refresh(&legacy, 10_500));
    }

    #[test]
    fn refresh_and_scrobble_payload_builders() {
        let refresh = build_refresh_body(" cid ", " sec ", " rtok ");
        assert_eq!(refresh["grant_type"], "refresh_token");
        assert_eq!(refresh["redirect_uri"], TRAKT_OOB_REDIRECT_URI);
        assert_eq!(refresh["client_id"], "cid");
        assert_eq!(refresh["client_secret"], "sec");
        assert_eq!(refresh["refresh_token"], "rtok");

        let ep = build_scrobble_body(
            ContentType::Series,
            "tt0944947",
            Some(1),
            Some(2),
            450.0,
            1800.0,
        );
        assert_eq!(ep["show"]["ids"]["imdb"], "tt0944947");
        assert_eq!(ep["episode"]["season"], 1);
        assert_eq!(ep["episode"]["number"], 2);
        assert_eq!(ep["progress"], 25.0);
    }
}
