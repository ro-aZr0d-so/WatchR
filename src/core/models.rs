use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContentType {
    Movie,
    Series,
    #[serde(other)]
    Other,
}

impl ContentType {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "series" | "tv" | "show" => ContentType::Series,
            "movie" => ContentType::Movie,
            _ => ContentType::Movie,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogMeta {
    pub id: String,
    #[serde(rename = "type")]
    pub media_type: String,
    pub name: String,
    #[serde(default)]
    pub poster: Option<String>,
    #[serde(default)]
    pub background: Option<String>,
    #[serde(default)]
    pub logo: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub release_info: Option<String>,
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub imdb_rating: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub genres: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub trailer_streams: Vec<TrailerStream>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrailerStream {
    #[serde(default)]
    pub yt_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetaTrailer {
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpisodeVideo {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub released: Option<String>,
    #[serde(default)]
    pub thumbnail: Option<String>,
    #[serde(default)]
    pub episode: Option<i64>,
    #[serde(default)]
    pub season: Option<i64>,
    #[serde(default)]
    pub overview: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

impl EpisodeVideo {
    pub fn display_title(&self) -> String {
        self.title
            .as_deref()
            .or(self.name.as_deref())
            .filter(|s| !s.trim().is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| match (self.season, self.episode) {
                (Some(s), Some(e)) => format!("S{s:02}E{e:02}"),
                (_, Some(e)) => format!("Épisode {e}"),
                _ => self.id.clone(),
            })
    }

    pub fn summary(&self) -> String {
        self.overview
            .as_deref()
            .or(self.description.as_deref())
            .unwrap_or("")
            .trim()
            .to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetaDetail {
    pub id: String,
    #[serde(rename = "type")]
    pub media_type: String,
    pub name: String,
    #[serde(default)]
    pub poster: Option<String>,
    #[serde(default)]
    pub background: Option<String>,
    #[serde(default)]
    pub logo: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub release_info: Option<String>,
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub imdb_rating: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub genres: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub director: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub cast: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub videos: Vec<EpisodeVideo>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub trailers: Vec<MetaTrailer>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub trailer_streams: Vec<TrailerStream>,
}

impl MetaDetail {
    /// Returns the first non-empty YouTube trailer ID from `trailer_streams` or `trailers`.
    pub fn youtube_trailer_id(&self) -> Option<String> {
        self.trailer_streams
            .iter()
            .filter_map(|t| t.yt_id.as_deref())
            .chain(self.trailers.iter().filter_map(|t| t.source.as_deref()))
            .map(str::trim)
            .find(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamProxyHeaders {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub request: HashMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamBehaviorHints {
    #[serde(default)]
    pub not_web_ready: Option<bool>,
    #[serde(default)]
    pub binge_group: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub video_size: Option<u64>,
    #[serde(default)]
    pub proxy_headers: Option<StreamProxyHeaders>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleItem {
    #[serde(default)]
    pub id: Option<String>,
    pub url: String,
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioStream {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub external_url: Option<String>,
    #[serde(default)]
    pub yt_id: Option<String>,
    #[serde(default)]
    pub info_hash: Option<String>,
    #[serde(default)]
    pub file_idx: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub sources: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub subtitles: Vec<SubtitleItem>,
    #[serde(default)]
    pub behavior_hints: Option<StreamBehaviorHints>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamTransportKind {
    Http,
    Hls,
    P2p,
    Youtube,
    External,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionTier {
    Uhd4k,
    Fhd1080p,
    Hd720p,
    Sd480p,
    Cam,
}

impl ResolutionTier {
    pub fn label(self) -> &'static str {
        match self {
            ResolutionTier::Uhd4k => "4K",
            ResolutionTier::Fhd1080p => "1080p",
            ResolutionTier::Hd720p => "720p",
            ResolutionTier::Sd480p => "480p",
            ResolutionTier::Cam => "CAM",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ParsedStreamMetadata {
    pub resolution: Option<ResolutionTier>,
    pub resolution_score: i32,
    pub hdr_formats: Vec<String>,
    pub video_codecs: Vec<String>,
    pub audio_formats: Vec<String>,
    pub languages: Vec<String>,
    pub size_label: Option<String>,
    pub size_bytes: u64,
    pub seeders: Option<u32>,
    pub clean_title: String,
    pub is_torbox: bool,
    pub is_debrid_cached: Option<bool>,
    pub debrid_label: Option<String>,
    #[cfg(test)]
    pub filename: Option<String>,
    pub not_web_ready: bool,
}

#[derive(Debug, Clone)]
pub struct ResolvedStream {
    pub addon_id: String,
    pub addon_name: String,
    pub mirrored_from_addons: Vec<String>,
    pub kind: StreamTransportKind,
    pub stream: StremioStream,
    pub parsed: ParsedStreamMetadata,
    pub recommendation_score: i32,
    pub is_recommended: bool,
}

#[derive(Debug, Clone, Default)]
pub struct StreamFetchReport {
    pub streams: Vec<ResolvedStream>,
    pub addon_errors: Vec<String>,
    pub addons_queried: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TraktSettings {
    pub enabled: bool,
    pub client_id: String,
    pub client_secret: String,
    pub access_token: String,
    pub refresh_token: String,
    #[serde(default)]
    pub token_expires_at: i64,
    pub username: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserSettings {
    pub ui_language: String,
    pub interface_zoom: i64,
    pub show_spotlight: bool,
    /// `addon_id|type|catalog_id` feeding the Spotlight; empty = first catalog.
    pub spotlight_catalog: String,
    pub preferred_quality: String,
    pub default_audio_language: String,
    pub default_subtitle_language: String,
    pub subtitle_scale: i64,
    pub subtitle_color: String,
    pub subtitle_pos: i64,
    pub buffer_profile: String,
    pub auto_play_next_episode: bool,
    pub auto_skip_intro: bool,
    /// Delete an offline download once it has been watched to the end.
    pub delete_watched_downloads: bool,
    pub respect_addon_order: bool,
    pub max_stream_size_gb: i64,
    pub exclude_hdr: bool,
    pub exclude_cam: bool,
    pub oled_theme: bool,
    /// Accent colour preset, an index into `Theme.accents`.
    pub accent_index: i64,
    pub hardware_decoding: String,
    pub hdr_tone_mapping: bool,
    pub desktop_notifications: bool,
    pub discord_presence: bool,
    pub discord_client_id: String,
    /// Last day whose released episodes were announced, `YYYY-MM-DD`.
    pub episodes_notified_through: String,
    pub trakt: TraktSettings,
    pub watchr_server: WatchrServerSettings,
}

/// Session on a self-hosted watchr-server. Stored with the other settings in the
/// 0600 database; excluded from JSON backups. Empty tokens: not connected.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WatchrServerSettings {
    pub url: String,
    pub username: String,
    pub friend_code: String,
    pub user_id: i64,
    pub access_token: String,
    pub refresh_token: String,
    /// Hidden from friends (mirrors the server profile).
    pub invisible: bool,
    /// Server sync cursor (`since` of the next pull).
    pub cursor: i64,
    /// Local changes newer than this (Unix ms) still have to be pushed.
    pub last_push_ms: i64,
    pub last_sync_ms: i64,
    /// The user chose "Continuer sans compte" on the login screen.
    pub login_dismissed: bool,
    /// Server role, `admin` or `user` (empty until known).
    pub role: String,
    /// `updated_at` of the shared addon list last applied or published.
    pub shared_addons_at: i64,
    /// Fingerprint of the addon list last published by this admin.
    pub published_addons_hash: String,
    /// Manifest of the user's own AIOStreams addon: never shared nor replaced.
    pub aiostreams_manifest: String,
    /// Two-factor login is on for this account (mirrors the server profile).
    pub totp_enabled: bool,
}

impl WatchrServerSettings {
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }

    /// Addons are managed locally without an account, and only by the admin with one.
    pub fn can_manage_addons(&self) -> bool {
        !self.is_connected() || self.is_admin()
    }

    pub fn is_connected(&self) -> bool {
        !self.url.trim().is_empty() && !self.refresh_token.trim().is_empty()
    }
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            ui_language: "fr".into(),
            interface_zoom: 100,
            show_spotlight: true,
            spotlight_catalog: String::new(),
            preferred_quality: "4K".into(),
            default_audio_language: "fr".into(),
            default_subtitle_language: "fr".into(),
            subtitle_scale: 100,
            subtitle_color: "#FFFFFF".into(),
            subtitle_pos: 95,
            buffer_profile: "travel".into(),
            auto_play_next_episode: true,
            auto_skip_intro: false,
            delete_watched_downloads: false,
            respect_addon_order: true,
            max_stream_size_gb: 0,
            exclude_hdr: false,
            exclude_cam: true,
            oled_theme: false,
            accent_index: 0,
            hardware_decoding: "auto-safe".into(),
            hdr_tone_mapping: true,
            desktop_notifications: true,
            discord_presence: false,
            discord_client_id: String::new(),
            episodes_notified_through: String::new(),
            trakt: TraktSettings::default(),
            watchr_server: WatchrServerSettings::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryEntry {
    pub id: String,
    #[serde(rename = "type")]
    pub media_type: String,
    pub name: String,
    #[serde(default)]
    pub poster: Option<String>,
    #[serde(default)]
    pub background: Option<String>,
    #[serde(default)]
    pub release_info: Option<String>,
    #[serde(default)]
    pub imdb_rating: Option<String>,
    #[serde(default)]
    pub added_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressEntry {
    pub key: String,
    pub media_id: String,
    #[serde(rename = "type")]
    pub media_type: String,
    pub name: String,
    #[serde(default)]
    pub poster: Option<String>,
    #[serde(default)]
    pub background: Option<String>,
    #[serde(default)]
    pub season: Option<i64>,
    #[serde(default)]
    pub episode: Option<i64>,
    #[serde(default)]
    pub episode_title: Option<String>,
    #[serde(default)]
    pub current_time: f64,
    #[serde(default)]
    pub duration: f64,
    #[serde(default)]
    pub last_stream_url: Option<String>,
    #[serde(default)]
    pub last_stream_name: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub watched: bool,
    #[serde(default)]
    pub dismissed: bool,
}
