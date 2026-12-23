//! Types exchanged between the WatchR desktop client and `watchr-server`.
//!
//! Serde only, so the client can depend on it without pulling any server crate.
//! Structs that carry a password or a token deliberately do not derive `Debug`.

use serde::{Deserialize, Serialize};

pub mod addon_url;
pub mod friends;
pub mod sync;
pub mod ws;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Admin,
    User,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::User => "user",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "admin" => Some(Role::Admin),
            "user" => Some(Role::User),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserPrefs {
    pub audio_language: Option<String>,
    pub subtitle_language: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserProfile {
    pub id: i64,
    pub username: String,
    /// Shareable handle, `WR-XXXXX`.
    pub friend_code: String,
    pub role: Role,
    pub avatar_url: Option<String>,
    pub prefs: UserPrefs,
    pub invisible: bool,
    /// Unix milliseconds.
    pub created_at: i64,
    #[serde(default)]
    pub bio: String,
    #[serde(default)]
    pub favorite_genres: Vec<String>,
    /// `#RRGGBB` behind the avatar initial.
    #[serde(default)]
    pub avatar_color: Option<String>,
    #[serde(default)]
    pub totp_enabled: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub invite_code: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
    /// Authenticator code, required once two-factor login is enabled.
    #[serde(default)]
    pub totp_code: Option<String>,
}

/// Answer of `/api/me/totp/setup`: the secret to add to an authenticator app.
#[derive(Clone, Serialize, Deserialize)]
pub struct TotpSetupResponse {
    pub secret: String,
    pub otpauth_uri: String,
}

/// Body of `/api/me/totp/enable` and `/api/me/totp/disable`.
#[derive(Clone, Serialize, Deserialize)]
pub struct TotpCodeRequest {
    pub code: String,
}

/// Body of `/api/auth/refresh` and `/api/auth/logout`.
#[derive(Clone, Serialize, Deserialize)]
pub struct RefreshRequest {
    pub refresh_token: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TokenPair {
    pub access_token: String,
    pub refresh_token: String,
    pub token_type: String,
    /// Access token lifetime in seconds.
    pub expires_in: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AuthResponse {
    pub tokens: TokenPair,
    pub user: UserProfile,
}

/// Absent fields are left unchanged; `avatar_url: ""` clears the avatar.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PatchMeRequest {
    pub avatar_url: Option<String>,
    pub prefs: Option<UserPrefs>,
    pub invisible: Option<bool>,
    /// At most 280 characters.
    pub bio: Option<String>,
    /// At most 8 genres of 1 to 32 characters.
    pub favorite_genres: Option<Vec<String>>,
    /// `#RRGGBB`, or `""` to clear.
    pub avatar_color: Option<String>,
}

/// The user's own AIOStreams configuration (`POST /api/me/aiostreams`).
/// `uuid` + `password` sign in on `configure_url` to add a debrid service.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct AioStreamsAccount {
    pub manifest_url: String,
    pub configure_url: String,
    pub uuid: String,
    pub password: String,
}

impl std::fmt::Debug for AioStreamsAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AioStreamsAccount")
            .field("manifest_url", &"[redacted]")
            .field("configure_url", &self.configure_url)
            .field("uuid", &self.uuid)
            .field("password", &"[redacted]")
            .finish()
    }
}

/// Addon list the admin publishes to every user (`/api/shared-addons`).
/// `data` is the client's JSON array of installed addons.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SharedAddons {
    pub data: String,
    /// Unix milliseconds, set by the server on publish.
    #[serde(default)]
    pub updated_at: i64,
}

/// Desktop or mobile client release published by the server (`GET /api/client/latest`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientRelease {
    pub sha256: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

impl ClientRelease {
    pub fn new(sha256: String, size: u64) -> Self {
        Self {
            sha256,
            size,
            version: None,
            download_url: None,
            signature: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiError {
    /// Stable machine-readable code (`unauthorized`, `conflict`…).
    pub error: String,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_and_prefs_wire_format() {
        assert_eq!(serde_json::to_string(&Role::Admin).unwrap(), "\"admin\"");
        let prefs: UserPrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(prefs, UserPrefs::default());
        let patch: PatchMeRequest = serde_json::from_str(r#"{"invisible":true}"#).unwrap();
        assert_eq!(patch.invisible, Some(true));
        assert!(patch.avatar_url.is_none() && patch.prefs.is_none());
    }

    #[test]
    fn aiostreams_account_debug_redacts_secrets() {
        let account = AioStreamsAccount {
            manifest_url: "https://aio.example/stremio/uuid-1/SUPERSECRET_KEY/manifest.json".into(),
            configure_url: "https://aio.example/stremio/configure".into(),
            uuid: "uuid-1".into(),
            password: "my-secret-password".into(),
        };
        let rendered = format!("{account:?}");
        assert!(!rendered.contains("my-secret-password"));
        assert!(!rendered.contains("SUPERSECRET_KEY"));
        assert!(rendered.contains("uuid-1"));
        assert!(rendered.contains("https://aio.example/stremio/configure"));
    }
}
