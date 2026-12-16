//! HTTP client of a self-hosted watchr-server. Tokens are passed in, never logged.

use std::fmt;
use std::time::Duration;

use reqwest::{Client, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use watchr_shared::sync::{PullResponse, PushRequest, PushResponse};
use watchr_shared::{
    ApiError as ServerError, AuthResponse, LoginRequest, RefreshRequest, RegisterRequest, TokenPair,
};

#[derive(Debug, PartialEq)]
pub enum ApiError {
    /// 401: bad credentials or expired token.
    Unauthorized,
    Message(String),
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApiError::Unauthorized => f.write_str("authentification refusée par le serveur"),
            ApiError::Message(m) => f.write_str(m),
        }
    }
}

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
        let res = req.send().await.map_err(network_error)?;
        let status = res.status();
        if status == StatusCode::UNAUTHORIZED {
            return Err(ApiError::Unauthorized);
        }
        if !status.is_success() {
            let message = res
                .json::<ServerError>()
                .await
                .map(|e| e.message)
                .unwrap_or_else(|_| format!("Erreur HTTP {}", status.as_u16()));
            return Err(ApiError::Message(message));
        }
        res.json()
            .await
            .map_err(|_| ApiError::Message("Réponse du serveur illisible.".into()))
    }

    pub async fn login(&self, username: &str, password: &str) -> Result<AuthResponse, ApiError> {
        let body = LoginRequest {
            username: username.into(),
            password: password.into(),
        };
        self.send(self.http.post(self.url("/api/auth/login")).json(&body))
            .await
    }

    pub async fn register(
        &self,
        invite_code: &str,
        username: &str,
        password: &str,
    ) -> Result<AuthResponse, ApiError> {
        let body = RegisterRequest {
            invite_code: invite_code.into(),
            username: username.into(),
            password: password.into(),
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
    fn base_url_is_normalized_and_checked() {
        assert_eq!(
            normalize_base_url(" https://watchr.example.org/ ").unwrap(),
            "https://watchr.example.org"
        );
        assert_eq!(
            normalize_base_url("http://192.168.1.10:8080").unwrap(),
            "http://192.168.1.10:8080"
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
