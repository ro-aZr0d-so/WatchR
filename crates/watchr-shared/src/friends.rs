use serde::{Deserialize, Serialize};

/// Body of `POST /api/friends/request`: one of the two identifiers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FriendRequest {
    pub username: Option<String>,
    /// `Pseudo#1234`.
    pub friend_code: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FriendStatus {
    Accepted,
    /// They asked me.
    PendingIncoming,
    /// I asked them.
    PendingOutgoing,
    /// I blocked them.
    Blocked,
}

/// What a user is watching, shown to friends unless they are invisible.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Activity {
    pub media_id: String,
    pub media_type: String,
    #[serde(default)]
    pub season: Option<i64>,
    #[serde(default)]
    pub episode: Option<i64>,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Friend {
    pub user_id: i64,
    pub username: String,
    pub friend_code: String,
    pub avatar_url: Option<String>,
    pub status: FriendStatus,
    /// Always false unless `status` is `accepted` and the friend is visible.
    pub online: bool,
    pub activity: Option<Activity>,
}
