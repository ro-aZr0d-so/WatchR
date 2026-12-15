//! Offline-first sync. The client pushes its local changes and pulls the others
//! with an opaque server cursor. Conflicts are last-write-wins on `updated_at`
//! (client Unix ms). Deletions travel as tombstones (`deleted: true`).
//! There is deliberately no stream URL field: those never leave the device.

use serde::{Deserialize, Serialize};

/// Playback progress of a movie or an episode.
/// `item_key` follows the client format: `type:id` or `type:id:season:episode`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryItem {
    pub item_key: String,
    pub media_id: String,
    pub media_type: String,
    #[serde(default)]
    pub season: Option<i64>,
    #[serde(default)]
    pub episode: Option<i64>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub poster: Option<String>,
    #[serde(default)]
    pub episode_title: Option<String>,
    #[serde(default)]
    pub position_secs: f64,
    #[serde(default)]
    pub duration_secs: f64,
    #[serde(default)]
    pub watched: bool,
    /// Hidden from "Continue watching".
    #[serde(default)]
    pub dismissed: bool,
    #[serde(default)]
    pub deleted: bool,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatchlistItem {
    /// `type:id`.
    pub item_key: String,
    pub media_id: String,
    pub media_type: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub poster: Option<String>,
    #[serde(default)]
    pub deleted: bool,
    pub updated_at: i64,
}

/// Installed addons, encrypted by the client: manifest URLs often embed
/// debrid tokens, so the server only ever stores this opaque string.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddonsBlob {
    pub data: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PullResponse {
    pub history: Vec<HistoryItem>,
    pub watchlist: Vec<WatchlistItem>,
    pub addons: Option<AddonsBlob>,
    /// Pass back as `since` on the next pull.
    pub cursor: i64,
    /// More changes are waiting: pull again right away.
    pub has_more: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PushRequest {
    pub history: Vec<HistoryItem>,
    pub watchlist: Vec<WatchlistItem>,
    pub addons: Option<AddonsBlob>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PushResponse {
    pub applied: usize,
    /// Server versions that won over the pushed ones; the client should adopt them.
    pub stale: StaleItems,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StaleItems {
    pub history: Vec<HistoryItem>,
    pub watchlist: Vec<WatchlistItem>,
    pub addons: Option<AddonsBlob>,
}
