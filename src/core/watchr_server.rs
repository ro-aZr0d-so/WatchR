//! HTTP client of a self-hosted watchr-server. Tokens are passed in, never logged.

use std::fmt;
use std::time::Duration;

use reqwest::{Client, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use watchr_shared::friends::{Friend, FriendRequest, Recommendation, SendRecommendation};
use watchr_shared::sync::{PullResponse, PushRequest, PushResponse};
use watchr_shared::{
    AioStreamsAccount, PatchMeRequest, SharedAddons, TotpCodeRequest, TotpSetupResponse,
    UserProfile,
};
use watchr_shared::{
    ApiError as ServerError, AuthResponse, LoginRequest, RefreshRequest, RegisterRequest, TokenPair,
};

#[derive(Debug, PartialEq)]
pub enum ApiError {
    /// 401: bad credentials or expired token.
    Unauthorized,
    /// 401 on login: the account also needs its authenticator code.
    TotpRequired,
    Message(String),
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApiError::Unauthorized => f.write_str("authentification refusée par le serveur"),
            ApiError::TotpRequired => f.write_str("code de double authentification requis"),
            ApiError::Message(m) => f.write_str(m),
        }
    }
}

#[derive(Clone)]
pub struct ServerApi {
    http: Client,
    base: String,
}

/// `https://host[:port][/prefix]` without trailing slash; http(s) only.
pub fn normalize_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let url = url::Url::parse(trimmed).map_err(|_| "Adresse du serveur invalide.".to_string())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("L'adresse du serveur doit commencer par http:// ou https://.".into());
    }
    if url.query().is_some() || url.fragment().is_some() || !url.username().is_empty() {
        return Err("L'adresse du serveur ne doit contenir ni identifiants ni paramètres.".into());
    }
    Ok(trimmed.to_string())
}

impl ServerApi {
    pub fn new(base_url: &str) -> Result<Self, String> {
        let base = normalize_base_url(base_url)?;
        let http = Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent(concat!("WatchR-Desktop/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("Client HTTP indisponible : {e}"))?;
        Ok(Self { http, base })
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    async fn send<R: DeserializeOwned>(&self, req: RequestBuilder) -> Result<R, ApiError> {
        self.checked(req)
            .await?
            .json()
            .await
            .map_err(|_| ApiError::Message("Réponse du serveur illisible.".into()))
    }

    /// For endpoints answering 204 No Content.
    async fn send_empty(&self, req: RequestBuilder) -> Result<(), ApiError> {
        self.checked(req).await.map(drop)
    }

    async fn checked(&self, req: RequestBuilder) -> Result<reqwest::Response, ApiError> {
        let res = req.send().await.map_err(network_error)?;
        let status = res.status();
        if status == StatusCode::UNAUTHORIZED {
            let totp = res
                .json::<ServerError>()
                .await
                .is_ok_and(|e| e.error == "totp_required");
            return Err(if totp {
                ApiError::TotpRequired
            } else {
                ApiError::Unauthorized
            });
        }
        if !status.is_success() {
            let message = res
                .json::<ServerError>()
                .await
                .map(|e| french_error(&e.error, &e.message))
                .unwrap_or_else(|_| format!("Erreur HTTP {}", status.as_u16()));
            return Err(ApiError::Message(message));
        }
        Ok(res)
    }

    pub async fn patch_me(
        &self,
        token: String,
        body: &PatchMeRequest,
    ) -> Result<UserProfile, ApiError> {
        let req = self.http.patch(self.url("/api/me")).bearer_auth(token);
        self.send(req.json(body)).await
    }

    pub async fn totp_setup(&self, token: String) -> Result<TotpSetupResponse, ApiError> {
        self.send(
            self.http
                .post(self.url("/api/me/totp/setup"))
                .bearer_auth(token),
        )
        .await
    }

    /// `enable` confirms a pending setup; otherwise turns two-factor login off.
    pub async fn totp_set(&self, token: String, enable: bool, code: &str) -> Result<(), ApiError> {
        let path = if enable {
            "/api/me/totp/enable"
        } else {
            "/api/me/totp/disable"
        };
        let body = TotpCodeRequest {
            code: code.trim().into(),
        };
        let req = self.http.post(self.url(path)).bearer_auth(token);
        self.send_empty(req.json(&body)).await
    }

    pub async fn me(&self, token: String) -> Result<UserProfile, ApiError> {
        self.send(self.http.get(self.url("/api/me")).bearer_auth(token))
            .await
    }

    pub async fn recommendations(&self, token: String) -> Result<Vec<Recommendation>, ApiError> {
        let req = self
            .http
            .get(self.url("/api/recommendations"))
            .bearer_auth(token);
        self.send(req).await
    }

    pub async fn recommend(
        &self,
        token: String,
        body: &SendRecommendation,
    ) -> Result<Recommendation, ApiError> {
        let req = self
            .http
            .post(self.url("/api/recommendations"))
            .bearer_auth(token);
        self.send(req.json(body)).await
    }

    pub async fn delete_recommendation(&self, token: String, id: i64) -> Result<(), ApiError> {
        let url = self.url(&format!("/api/recommendations/{id}"));
        self.send_empty(self.http.delete(url).bearer_auth(token))
            .await
    }

    pub async fn friends(&self, token: String) -> Result<Vec<Friend>, ApiError> {
        let req = self.http.get(self.url("/api/friends")).bearer_auth(token);
        self.send(req).await
    }

    pub async fn friend_request(
        &self,
        token: String,
        body: &FriendRequest,
    ) -> Result<Friend, ApiError> {
        let req = self
            .http
            .post(self.url("/api/friends/request"))
            .bearer_auth(token);
        self.send(req.json(body)).await
    }

    pub async fn friend_accept(&self, token: String, user_id: i64) -> Result<Friend, ApiError> {
        let url = self.url(&format!("/api/friends/{user_id}/accept"));
        self.send(self.http.post(url).bearer_auth(token)).await
    }

    pub async fn friend_block(&self, token: String, user_id: i64) -> Result<(), ApiError> {
        let url = self.url(&format!("/api/friends/{user_id}/block"));
        self.send_empty(self.http.post(url).bearer_auth(token))
            .await
    }

    pub async fn friend_remove(&self, token: String, user_id: i64) -> Result<(), ApiError> {
        let url = self.url(&format!("/api/friends/{user_id}"));
        self.send_empty(self.http.delete(url).bearer_auth(token))
            .await
    }

    pub async fn login(
        &self,
        username: &str,
        password: &str,
        totp_code: Option<&str>,
    ) -> Result<AuthResponse, ApiError> {
        let body = LoginRequest {
            username: username.into(),
            password: password.into(),
            totp_code: totp_code.map(Into::into),
        };
        self.send(self.http.post(self.url("/api/auth/login")).json(&body))
            .await
    }

    pub async fn register(&self, username: &str, password: &str) -> Result<AuthResponse, ApiError> {
        let body = RegisterRequest {
            username: username.into(),
            password: password.into(),
            invite_code: None,
        };
        self.send(self.http.post(self.url("/api/auth/register")).json(&body))
            .await
    }

    pub async fn refresh(&self, refresh_token: &str) -> Result<TokenPair, ApiError> {
        let body = RefreshRequest {
            refresh_token: refresh_token.into(),
        };
        self.send(self.http.post(self.url("/api/auth/refresh")).json(&body))
            .await
    }

    pub async fn logout(&self, refresh_token: &str) -> Result<(), ApiError> {
        let body = RefreshRequest {
            refresh_token: refresh_token.into(),
        };
        let res = self
            .http
            .post(self.url("/api/auth/logout"))
            .json(&body)
            .send()
            .await
            .map_err(network_error)?;
        if res.status().is_success() {
            Ok(())
        } else {
            Err(ApiError::Message(format!(
                "Erreur HTTP {}",
                res.status().as_u16()
            )))
        }
    }

    /// The caller's AIOStreams configuration, created by the server on first call.
    pub async fn aiostreams(&self, token: String) -> Result<AioStreamsAccount, ApiError> {
        self.send(
            self.http
                .post(self.url("/api/me/aiostreams"))
                .bearer_auth(token),
        )
        .await
    }

    pub async fn shared_addons(&self, token: String) -> Result<Option<SharedAddons>, ApiError> {
        self.send(
            self.http
                .get(self.url("/api/shared-addons"))
                .bearer_auth(token),
        )
        .await
    }

    pub async fn publish_shared_addons(
        &self,
        token: String,
        body: &SharedAddons,
    ) -> Result<SharedAddons, ApiError> {
        let req = self.http.put(self.url("/api/admin/shared-addons"));
        self.send(req.bearer_auth(token).json(body)).await
    }

    pub async fn pull(&self, access_token: String, since: i64) -> Result<PullResponse, ApiError> {
        let req = self
            .http
            .get(self.url("/api/sync/pull"))
            .bearer_auth(access_token)
            .query(&[("since", since), ("limit", 500)]);
        self.send(req).await
    }

    pub async fn push(
        &self,
        access_token: String,
        body: &PushRequest,
    ) -> Result<PushResponse, ApiError> {
        let req = self
            .http
            .post(self.url("/api/sync/push"))
            .bearer_auth(access_token)
            .json(body);
        self.send(req).await
    }
}

/// The server answers in English (`code`, `message`): what the user reads is French.
fn french_error(code: &str, message: &str) -> String {
    let text = match (code, message) {
        ("not_found", _) => "Introuvable sur le serveur.",
        ("forbidden", m) if m.contains("friends") => {
            "Tu ne peux recommander un titre qu'à tes amis."
        }
        ("forbidden", _) => "Action réservée à l'admin du serveur.",
        ("rate_limited", _) => "Trop de tentatives, réessaie dans une minute.",
        ("internal", _) => "Erreur interne du serveur WatchR.",
        (_, "username already taken") => "Ce pseudo est déjà pris.",
        (_, "you are already friends") => "Vous êtes déjà amis.",
        (_, "request already sent") => "Demande d'ami déjà envoyée.",
        (_, "you cannot add yourself") => "Tu ne peux pas t'ajouter toi-même.",
        (_, "you cannot block yourself") => "Tu ne peux pas te bloquer toi-même.",
        (_, m) if m.starts_with("username:") => {
            "Pseudo : 3 à 24 caractères parmi lettres, chiffres, « _ », « - » et « . »."
        }
        (_, m) if m.starts_with("password:") => "Mot de passe : 8 à 256 caractères.",
        (_, m) if m.starts_with("code:") => "Code invalide ou expiré.",
        (_, "two-factor login is already enabled") => "La double authentification est déjà active.",
        (_, m) if m.starts_with("bio:") => "Bio : 280 caractères au maximum.",
        (_, m) if m.starts_with("message:") => "Message : 280 caractères au maximum.",
        ("conflict", _) => "Action impossible : conflit avec l'état du serveur.",
        _ => "Données refusées par le serveur WatchR.",
    };
    text.to_string()
}

/// `ws(s)://…/ws` for a normalized `http(s)://` base URL.
pub fn ws_url(base: &str) -> Option<String> {
    base.strip_prefix("https://")
        .map(|rest| format!("wss://{rest}/ws"))
        .or_else(|| {
            base.strip_prefix("http://")
                .map(|rest| format!("ws://{rest}/ws"))
        })
}

fn network_error(err: reqwest::Error) -> ApiError {
    let reason = if err.is_timeout() {
        "délai dépassé"
    } else if err.is_connect() {
        "connexion impossible"
    } else {
        "erreur réseau"
    };
    ApiError::Message(format!("Serveur WatchR injoignable ({reason})."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_errors_are_shown_in_french() {
        assert_eq!(
            french_error("conflict", "username already taken"),
            "Ce pseudo est déjà pris."
        );
        assert_eq!(
            french_error("bad_request", "password: 8-256 characters"),
            "Mot de passe : 8 à 256 caractères."
        );
        assert_eq!(
            french_error("forbidden", "only friends can receive recommendations"),
            "Tu ne peux recommander un titre qu'à tes amis."
        );
        assert_eq!(
            french_error("forbidden", "not allowed"),
            "Action réservée à l'admin du serveur."
        );
        assert_eq!(
            french_error("bad_request", "something new"),
            "Données refusées par le serveur WatchR."
        );
    }

    #[test]
    fn base_url_is_normalized_and_checked() {
        assert_eq!(
            normalize_base_url(" https://watchr.example.org/ ").unwrap(),
            "https://watchr.example.org"
        );
        assert_eq!(
            normalize_base_url("http://192.168.1.10:8080").unwrap(),
            "http://192.168.1.10:8080"
        );
        assert_eq!(
            ws_url("https://w.example/sub").as_deref(),
            Some("wss://w.example/sub/ws")
        );
        assert_eq!(
            ws_url("http://10.0.0.2:8080").as_deref(),
            Some("ws://10.0.0.2:8080/ws")
        );
        for bad in [
            "",
            "watchr.example.org",
            "ftp://x",
            "https://u:p@x",
            "https://x/?t=1",
        ] {
            assert!(normalize_base_url(bad).is_err(), "{bad}");
        }
    }
}
