//! Messages of the `/ws` WebSocket: `{"type": "player:seek", "data": {...}}`.
//!
//! The first client message must be `auth`. Watch party state is only the
//! playback state: the server never relays or even sees a video stream URL.

use serde::{Deserialize, Serialize};

use crate::friends::Activity;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlMode {
    #[default]
    HostOnly,
    Everyone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticipantStatus {
    Ready,
    Buffering,
}

/// Helps every client pick a source matching the host's: never a URL.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamHint {
    pub info_hash: Option<String>,
    pub file_idx: Option<i64>,
    pub filename: Option<String>,
    pub size_bytes: Option<u64>,
    pub duration_secs: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomMedia {
    pub media_id: String,
    pub media_type: String,
    #[serde(default)]
    pub season: Option<i64>,
    #[serde(default)]
    pub episode: Option<i64>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub stream_hint: Option<StreamHint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Participant {
    pub user_id: i64,
    pub username: String,
    pub status: ParticipantStatus,
    pub is_host: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomState {
    pub code: String,
    pub host_id: i64,
    pub control: ControlMode,
    pub auto_pause_on_buffering: bool,
    pub media: RoomMedia,
    pub playing: bool,
    /// Position at `server_ts_ms`; add the elapsed time when `playing`.
    pub position_secs: f64,
    pub server_ts_ms: i64,
    pub participants: Vec<Participant>,
}

fn yes() -> bool {
    true
}

/// Client → server. No `Debug`: `Auth` carries a token.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum ClientEvent {
    #[serde(rename = "auth")]
    Auth { access_token: String },
    /// Clock-offset estimation: the server answers `sys:pong`.
    #[serde(rename = "sys:ping")]
    Ping { client_ts_ms: i64 },
    #[serde(rename = "presence:set")]
    PresenceSet {
        #[serde(default)]
        activity: Option<Activity>,
    },
    #[serde(rename = "presence:invisible")]
    PresenceInvisible { invisible: bool },
    #[serde(rename = "room:create")]
    RoomCreate {
        media: RoomMedia,
        #[serde(default)]
        control: ControlMode,
        #[serde(default = "yes")]
        auto_pause_on_buffering: bool,
        #[serde(default)]
        position_secs: f64,
        #[serde(default)]
        playing: bool,
    },
    #[serde(rename = "room:join")]
    RoomJoin { code: String },
    #[serde(rename = "room:leave")]
    RoomLeave,
    /// Sends a `notify:party_invite` to an accepted friend.
    #[serde(rename = "room:invite")]
    RoomInvite { user_id: i64 },
    /// Host only: change film or episode (playback restarts paused at 0).
    #[serde(rename = "room:media")]
    RoomMedia { media: RoomMedia },
    /// Host only.
    #[serde(rename = "room:control")]
    RoomControl {
        control: ControlMode,
        auto_pause_on_buffering: bool,
    },
    #[serde(rename = "room:chat")]
    Chat { text: String },
    #[serde(rename = "room:react")]
    React { emoji: String },
    #[serde(rename = "player:play")]
    Play { position_secs: f64 },
    #[serde(rename = "player:pause")]
    Pause { position_secs: f64 },
    #[serde(rename = "player:seek")]
    Seek { position_secs: f64 },
    #[serde(rename = "player:buffering")]
    Buffering { buffering: bool },
    /// Every 5–10 s while in a room; answered by `player:sync` when the
    /// client drifts more than one second.
    #[serde(rename = "player:heartbeat")]
    Heartbeat { position_secs: f64, playing: bool },
}

/// Server → client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum ServerEvent {
    #[serde(rename = "auth:ok")]
    AuthOk { user_id: i64 },
    #[serde(rename = "error")]
    Error { code: String, message: String },
    #[serde(rename = "sys:pong")]
    Pong {
        client_ts_ms: i64,
        server_ts_ms: i64,
    },
    #[serde(rename = "presence:update")]
    Presence {
        user_id: i64,
        online: bool,
        activity: Option<Activity>,
    },
    #[serde(rename = "notify:friend_request")]
    FriendRequest {
        user_id: i64,
        username: String,
        friend_code: String,
    },
    #[serde(rename = "notify:friend_accepted")]
    FriendAccepted { user_id: i64, username: String },
    /// The admin published a new shared addon list.
    #[serde(rename = "notify:addons_updated")]
    AddonsUpdated { updated_at: i64 },
    #[serde(rename = "notify:recommendation")]
    Recommendation(crate::friends::Recommendation),
    #[serde(rename = "notify:party_invite")]
    PartyInvite {
        from_user_id: i64,
        from_username: String,
        code: String,
        media: RoomMedia,
    },
    /// Full snapshot: on create/join and whenever members, host or media change.
    #[serde(rename = "room:state")]
    RoomState(RoomState),
    #[serde(rename = "room:left")]
    RoomLeft { code: String },
    /// `by: None` when the server resumes after everyone finished buffering.
    #[serde(rename = "player:play")]
    Play {
        by: Option<i64>,
        position_secs: f64,
        server_ts_ms: i64,
    },
    /// `by: None` for an automatic pause because someone is buffering.
    #[serde(rename = "player:pause")]
    Pause {
        by: Option<i64>,
        position_secs: f64,
        server_ts_ms: i64,
    },
    #[serde(rename = "player:seek")]
    Seek {
        by: i64,
        position_secs: f64,
        server_ts_ms: i64,
    },
    #[serde(rename = "player:buffering")]
    Buffering { user_id: i64, buffering: bool },
    /// Correction for a drifting client: jump to this state.
    #[serde(rename = "player:sync")]
    Sync {
        position_secs: f64,
        playing: bool,
        server_ts_ms: i64,
    },
    #[serde(rename = "room:chat")]
    Chat {
        user_id: i64,
        username: String,
        text: String,
        server_ts_ms: i64,
    },
    #[serde(rename = "room:react")]
    React { user_id: i64, emoji: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_format_uses_namespaced_types() {
        let ev: ClientEvent = serde_json::from_str(r#"{"type":"room:leave"}"#).unwrap();
        assert!(matches!(ev, ClientEvent::RoomLeave));
        let ev: ClientEvent = serde_json::from_str(
            r#"{"type":"room:create","data":{"media":{"media_id":"tt1","media_type":"movie"}}}"#,
        )
        .unwrap();
        let ClientEvent::RoomCreate {
            control,
            auto_pause_on_buffering,
            ..
        } = ev
        else {
            panic!("wrong variant")
        };
        assert_eq!(control, ControlMode::HostOnly);
        assert!(auto_pause_on_buffering);

        let out = serde_json::to_value(ServerEvent::Seek {
            by: 1,
            position_secs: 12.5,
            server_ts_ms: 7,
        })
        .unwrap();
        assert_eq!(out["type"], "player:seek");
        assert_eq!(out["data"]["position_secs"], 12.5);
    }
}
