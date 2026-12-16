use serde::{Deserialize, Serialize};

/// Body of `POST /api/friends/request`: one of the two identifiers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FriendRequest {
    pub username: Option<String>,
    /// `WR-XXXXX`; the former `Pseudo#1234` is still accepted.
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
    #[serde(default)]
    pub avatar_color: Option<String>,
    pub status: FriendStatus,
    /// Always false unless `status` is `accepted` and the friend is visible.
    pub online: bool,
    pub activity: Option<Activity>,
}

/// A title a friend shared with me (`GET /api/recommendations`).
/// `party_code` is set when it is a Watch Party invitation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recommendation {
    pub id: i64,
    pub from_user_id: i64,
    pub from_username: String,
    pub from_avatar_color: Option<String>,
    pub media_id: String,
    pub media_type: String,
    pub title: String,
    pub poster: Option<String>,
    pub message: String,
    pub party_code: Option<String>,
    /// Unix milliseconds.
    pub created_at: i64,
}

/// Body of `POST /api/recommendations`, to an accepted friend.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SendRecommendation {
    pub to_user_id: i64,
    pub media_id: String,
    pub media_type: String,
    pub title: String,
    pub poster: Option<String>,
    pub message: String,
    pub party_code: Option<String>,
}
