//! Watch party rooms, kept in memory. Pure state machine: every operation
//! returns the events to deliver (`Outbox`) and the hub sends them, so the
//! lock is never held while talking to a socket.

use std::collections::{HashMap, HashSet};

use watchr_shared::ws::{
    ControlMode, Participant, ParticipantStatus, RoomMedia, RoomState, ServerEvent, StreamHint,
};

pub type ConnId = u64;
pub type Outbox = Vec<(ConnId, ServerEvent)>;

pub const MAX_MEMBERS: usize = 16;
pub const MAX_ROOMS: usize = 256;
pub const EMPTY_ROOM_TTL_MS: i64 = 60_000;
/// Small on purpose: the `player:sync` it triggers keeps each guest's clock on
/// the host's, and the guest then absorbs the gap by adjusting its speed.
pub const DRIFT_TOLERANCE_SECS: f64 = 0.1;
const MAX_POSITION_SECS: f64 = 1e7;

/// `(code, message)` sent back to the caller as an `error` event.
#[derive(Debug, PartialEq)]
pub struct PartyError(pub &'static str, pub &'static str);

const NOT_IN_ROOM: PartyError = PartyError("not_in_room", "join a room first");
const HOST_ONLY: PartyError = PartyError("forbidden", "only the host can do this");

pub struct Caller<'a> {
    pub conn: ConnId,
    pub user_id: i64,
    pub username: &'a str,
}

struct Member {
    conn: ConnId,
    user_id: i64,
    username: String,
    buffering: bool,
}

pub struct Room {
    code: String,
    host_id: i64,
    control: ControlMode,
    auto_pause: bool,
    media: RoomMedia,
    playing: bool,
    position_secs: f64,
    last_updated_ms: i64,
    paused_for_buffering: bool,
    members: Vec<Member>,
    invited_users: HashSet<i64>,
    empty_since: Option<i64>,
}

impl Room {
    fn position_at(&self, now: i64) -> f64 {
        if self.playing {
            self.position_secs + (now - self.last_updated_ms).max(0) as f64 / 1000.0
        } else {
            self.position_secs
        }
    }

    fn anchor(&mut self, position_secs: f64, playing: bool, now: i64) {
        self.position_secs = position_secs;
        self.playing = playing;
        self.last_updated_ms = now;
    }

    fn snapshot(&self, now: i64) -> RoomState {
        RoomState {
            code: self.code.clone(),
            host_id: self.host_id,
            control: self.control,
            auto_pause_on_buffering: self.auto_pause,
            media: self.media.clone(),
            playing: self.playing,
            position_secs: self.position_at(now),
            server_ts_ms: now,
            participants: self
                .members
                .iter()
                .map(|m| Participant {
                    user_id: m.user_id,
                    username: m.username.clone(),
                    status: if m.buffering {
                        ParticipantStatus::Buffering
                    } else {
                        ParticipantStatus::Ready
                    },
                    is_host: m.user_id == self.host_id,
                })
                .collect(),
        }
    }

    fn broadcast(&self, event: ServerEvent) -> Outbox {
        self.members
            .iter()
            .map(|m| (m.conn, event.clone()))
            .collect()
    }

    fn broadcast_state(&self, now: i64) -> Outbox {
        self.broadcast(ServerEvent::RoomState(self.snapshot(now)))
    }

    fn require_host(&self, user_id: i64) -> Result<(), PartyError> {
        if user_id == self.host_id {
            Ok(())
        } else {
            Err(HOST_ONLY)
        }
    }

    fn require_control(&self, user_id: i64) -> Result<(), PartyError> {
        match self.control {
            ControlMode::Everyone => Ok(()),
            ControlMode::HostOnly => self.require_host(user_id),
        }
    }

    /// Resumes an automatic pause once nobody is buffering any more.
    fn maybe_resume(&mut self, now: i64) -> Option<ServerEvent> {
        if !self.paused_for_buffering || self.members.iter().any(|m| m.buffering) {
            return None;
        }
        self.paused_for_buffering = false;
        self.anchor(self.position_secs, true, now);
        Some(ServerEvent::Play {
            by: None,
            position_secs: self.position_secs,
            server_ts_ms: now,
        })
    }
}

/// All rooms, plus which room each connection is in (at most one).
#[derive(Default)]
pub struct Rooms {
    rooms: HashMap<String, Room>,
    by_conn: HashMap<ConnId, String>,
}

impl Rooms {
    pub fn len(&self) -> usize {
        self.rooms.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rooms.is_empty()
    }

    pub fn room_of(&self, conn: ConnId) -> Option<(String, RoomMedia)> {
        let code = self.by_conn.get(&conn)?;
        let room = self.rooms.get(code)?;
        Some((code.clone(), room.media.clone()))
    }

    pub fn mark_invited(&mut self, conn: ConnId, user_id: i64) {
        if let Some(code) = self.by_conn.get(&conn)
            && let Some(room) = self.rooms.get_mut(code)
        {
            room.invited_users.insert(user_id);
        }
    }

    /// Returns `(host_id, already_allowed)` for a room code if it exists.
    /// `already_allowed` is true for the host, existing members, or explicitly invited users.
    pub fn join_access(&self, code: &str, user_id: i64) -> Option<(i64, bool)> {
        let code = code.trim().to_ascii_uppercase();
        let room = self.rooms.get(&code)?;
        let allowed = user_id == room.host_id
            || room.members.iter().any(|m| m.user_id == user_id)
            || room.invited_users.contains(&user_id);
        Some((room.host_id, allowed))
    }

    fn room_mut(&mut self, conn: ConnId) -> Result<&mut Room, PartyError> {
        let code = self.by_conn.get(&conn).ok_or(NOT_IN_ROOM)?;
        self.rooms.get_mut(code).ok_or(NOT_IN_ROOM)
    }

    /// Fails with `code_collision` if `code` is taken: retry with a new one.
    #[allow(clippy::too_many_arguments)]
    pub fn create(
        &mut self,
        c: &Caller,
        code: String,
        media: RoomMedia,
        control: ControlMode,
        auto_pause: bool,
        initial_position: f64,
        initial_playing: bool,
        now: i64,
    ) -> Result<Outbox, PartyError> {
        validate_media(&media)?;
        let position_secs = validate_position(initial_position)?;
        self.gc(now);
        if self.rooms.contains_key(&code) {
            return Err(PartyError("code_collision", "room code already in use"));
        }
        let prev_code = self.by_conn.get(&c.conn).cloned();
        let would_free_old = prev_code
            .as_ref()
            .and_then(|old| self.rooms.get(old))
            .is_some_and(|r| r.members.len() == 1 && r.members[0].conn == c.conn);
        if self.rooms.len() >= MAX_ROOMS && !would_free_old {
            return Err(PartyError(
                "too_many_rooms",
                "too many active watch parties",
            ));
        }
        let mut out = self.leave(c.conn, now);
        if let Some(old) = prev_code
            && self.rooms.get(&old).is_some_and(|r| r.members.is_empty())
        {
            self.rooms.remove(&old);
        }
        let room = Room {
            code: code.clone(),
            host_id: c.user_id,
            control,
            auto_pause,
            media,
            playing: initial_playing,
            position_secs,
            last_updated_ms: now,
            paused_for_buffering: false,
            members: vec![Member {
                conn: c.conn,
                user_id: c.user_id,
                username: c.username.to_string(),
                buffering: false,
            }],
            invited_users: HashSet::new(),
            empty_since: None,
        };
        out.push((c.conn, ServerEvent::RoomState(room.snapshot(now))));
        self.by_conn.insert(c.conn, code.clone());
        self.rooms.insert(code, room);
        Ok(out)
    }

    pub fn join(&mut self, c: &Caller, code: &str, now: i64) -> Result<Outbox, PartyError> {
        self.gc(now);
        let code = code.trim().to_ascii_uppercase();
        let room = self.rooms.get(&code).ok_or(PartyError(
            "room_not_found",
            "no watch party with this code",
        ))?;
        if self.by_conn.get(&c.conn) == Some(&code) {
            return Ok(vec![(c.conn, ServerEvent::RoomState(room.snapshot(now)))]);
        }
        let already_member = room.members.iter().any(|m| m.user_id == c.user_id);
        if !already_member && room.members.len() >= MAX_MEMBERS {
            return Err(PartyError("room_full", "this watch party is full"));
        }
        let mut out = self.leave(c.conn, now);
        let Some(room) = self.rooms.get_mut(&code) else {
            return Err(PartyError(
                "room_not_found",
                "no watch party with this code",
            ));
        };
        let mut evicted = Vec::new();
        room.members.retain(|m| {
            if m.user_id == c.user_id && m.conn != c.conn {
                evicted.push(m.conn);
                false
            } else {
                true
            }
        });
        for old_conn in evicted {
            self.by_conn.remove(&old_conn);
            out.push((old_conn, ServerEvent::RoomLeft { code: code.clone() }));
        }
        if room.members.is_empty() {
            room.host_id = c.user_id;
        }
        room.members.push(Member {
            conn: c.conn,
            user_id: c.user_id,
            username: c.username.to_string(),
            buffering: false,
        });
        room.empty_since = None;
        if let Some(play) = room.maybe_resume(now) {
            out.extend(room.broadcast(play));
        }
        out.extend(room.broadcast_state(now));
        self.by_conn.insert(c.conn, code);
        Ok(out)
    }

    /// Also called when a connection drops. No-op outside a room.
    pub fn leave(&mut self, conn: ConnId, now: i64) -> Outbox {
        let Some(code) = self.by_conn.remove(&conn) else {
            return Vec::new();
        };
        let mut out = vec![(conn, ServerEvent::RoomLeft { code: code.clone() })];
        let Some(room) = self.rooms.get_mut(&code) else {
            return out;
        };
        room.members.retain(|m| m.conn != conn);
        let Some(first) = room.members.first() else {
            let position = room.position_at(now);
            room.anchor(position, false, now);
            room.paused_for_buffering = false;
            room.empty_since = Some(now);
            return out;
        };
        if !room.members.iter().any(|m| m.user_id == room.host_id) {
            room.host_id = first.user_id;
        }
        if let Some(play) = room.maybe_resume(now) {
            out.extend(room.broadcast(play));
        }
        out.extend(room.broadcast_state(now));
        out
    }

    pub fn set_media(
        &mut self,
        c: &Caller,
        media: RoomMedia,
        now: i64,
    ) -> Result<Outbox, PartyError> {
        validate_media(&media)?;
        let room = self.room_mut(c.conn)?;
        room.require_host(c.user_id)?;
        room.media = media;
        room.anchor(0.0, false, now);
        room.paused_for_buffering = false;
        room.members.iter_mut().for_each(|m| m.buffering = false);
        Ok(room.broadcast_state(now))
    }

    pub fn set_control(
        &mut self,
        c: &Caller,
        control: ControlMode,
        auto_pause: bool,
        now: i64,
    ) -> Result<Outbox, PartyError> {
        let room = self.room_mut(c.conn)?;
        room.require_host(c.user_id)?;
        room.control = control;
        room.auto_pause = auto_pause;
        let mut out = Vec::new();
        if !auto_pause && let Some(play) = room.maybe_resume_forced(now) {
            out.extend(room.broadcast(play));
        }
        out.extend(room.broadcast_state(now));
        Ok(out)
    }

    pub fn play(&mut self, c: &Caller, position: f64, now: i64) -> Result<Outbox, PartyError> {
        let position = validate_position(position)?;
        let room = self.room_mut(c.conn)?;
        room.require_control(c.user_id)?;
        room.anchor(position, true, now);
        room.paused_for_buffering = false;
        Ok(room.broadcast(ServerEvent::Play {
            by: Some(c.user_id),
            position_secs: position,
            server_ts_ms: now,
        }))
    }

    pub fn pause(&mut self, c: &Caller, position: f64, now: i64) -> Result<Outbox, PartyError> {
        let position = validate_position(position)?;
        let room = self.room_mut(c.conn)?;
        room.require_control(c.user_id)?;
        room.anchor(position, false, now);
        room.paused_for_buffering = false;
        Ok(room.broadcast(ServerEvent::Pause {
            by: Some(c.user_id),
            position_secs: position,
            server_ts_ms: now,
        }))
    }

    pub fn seek(&mut self, c: &Caller, position: f64, now: i64) -> Result<Outbox, PartyError> {
        let position = validate_position(position)?;
        let room = self.room_mut(c.conn)?;
        room.require_control(c.user_id)?;
        let playing = room.playing;
        room.anchor(position, playing, now);
        Ok(room.broadcast(ServerEvent::Seek {
            by: c.user_id,
            position_secs: position,
            server_ts_ms: now,
        }))
    }

    /// Anyone may report buffering. With auto-pause on, the room pauses until
    /// every member is ready again, then resumes by itself.
    pub fn buffering(
        &mut self,
        c: &Caller,
        buffering: bool,
        now: i64,
    ) -> Result<Outbox, PartyError> {
        let room = self.room_mut(c.conn)?;
        if let Some(member) = room.members.iter_mut().find(|m| m.conn == c.conn) {
            member.buffering = buffering;
        }
        let mut out = room.broadcast(ServerEvent::Buffering {
            user_id: c.user_id,
            buffering,
        });
        if buffering && room.auto_pause && room.playing {
            let position = room.position_at(now);
            room.anchor(position, false, now);
            room.paused_for_buffering = true;
            out.extend(room.broadcast(ServerEvent::Pause {
                by: None,
                position_secs: position,
                server_ts_ms: now,
            }));
        } else if let Some(play) = room.maybe_resume(now) {
            out.extend(room.broadcast(play));
        }
        Ok(out)
    }

    /// The host's player is the reference while the room plays: its heartbeat
    /// re-anchors the room. Any other member drifting more than
    /// `DRIFT_TOLERANCE_SECS` (or in the wrong play state) gets a `player:sync`.
    pub fn heartbeat(
        &mut self,
        c: &Caller,
        position: f64,
        playing: bool,
        now: i64,
    ) -> Result<Outbox, PartyError> {
        let position = validate_position(position)?;
        let room = self.room_mut(c.conn)?;
        if c.user_id == room.host_id && room.playing && playing {
            room.anchor(position, true, now);
            return Ok(Vec::new());
        }
        let expected = room.position_at(now);
        if playing != room.playing || (position - expected).abs() > DRIFT_TOLERANCE_SECS {
            return Ok(vec![(
                c.conn,
                ServerEvent::Sync {
                    position_secs: expected,
                    playing: room.playing,
                    server_ts_ms: now,
                },
            )]);
        }
        Ok(Vec::new())
    }

    /// shortcut: no per-user chat throttle, members are friends with the code; add one if rooms become public.
    pub fn chat(&mut self, c: &Caller, text: &str, now: i64) -> Result<Outbox, PartyError> {
        let text = text.trim();
        if text.is_empty() || text.chars().count() > 500 || text.chars().any(char::is_control) {
            return Err(PartyError("bad_request", "chat: 1-500 characters"));
        }
        let room = self.room_mut(c.conn)?;
        Ok(room.broadcast(ServerEvent::Chat {
            user_id: c.user_id,
            username: c.username.to_string(),
            text: text.to_string(),
            server_ts_ms: now,
        }))
    }

    pub fn react(&mut self, c: &Caller, emoji: &str) -> Result<Outbox, PartyError> {
        let emoji = emoji.trim();
        if emoji.is_empty() || emoji.chars().count() > 8 || emoji.chars().any(char::is_control) {
            return Err(PartyError("bad_request", "reaction: 1-8 characters"));
        }
        let room = self.room_mut(c.conn)?;
        Ok(room.broadcast(ServerEvent::React {
            user_id: c.user_id,
            emoji: emoji.to_string(),
        }))
    }

    /// Drops rooms that have been empty for `EMPTY_ROOM_TTL_MS`. Returns how many.
    pub fn gc(&mut self, now: i64) -> usize {
        let before = self.rooms.len();
        self.rooms
            .retain(|_, room| room.empty_since.is_none_or(|t| now - t < EMPTY_ROOM_TTL_MS));
        before - self.rooms.len()
    }
}

impl Room {
    /// Turning auto-pause off releases a room stuck waiting on a buffering member.
    fn maybe_resume_forced(&mut self, now: i64) -> Option<ServerEvent> {
        if !self.paused_for_buffering {
            return None;
        }
        self.members.iter_mut().for_each(|m| m.buffering = false);
        self.maybe_resume(now)
    }
}

fn validate_position(position: f64) -> Result<f64, PartyError> {
    if position.is_finite() && (0.0..=MAX_POSITION_SECS).contains(&position) {
        Ok(position)
    } else {
        Err(PartyError(
            "bad_request",
            "position_secs: 0 or more seconds",
        ))
    }
}

fn short_text_ok(value: &str, max: usize) -> bool {
    value.chars().count() <= max && !value.chars().any(char::is_control)
}

pub fn validate_media(media: &RoomMedia) -> Result<(), PartyError> {
    let hint_ok = media.stream_hint.as_ref().is_none_or(|h: &StreamHint| {
        h.info_hash
            .as_deref()
            .is_none_or(|v| v.len() <= 64 && v.chars().all(|c| c.is_ascii_alphanumeric()))
            && h.filename.as_deref().is_none_or(|v| short_text_ok(v, 512))
            && h.duration_secs
                .is_none_or(|d| d.is_finite() && (0.0..=MAX_POSITION_SECS).contains(&d))
    });
    let valid = !media.media_id.trim().is_empty()
        && short_text_ok(&media.media_id, 128)
        && !media.media_type.trim().is_empty()
        && short_text_ok(&media.media_type, 32)
        && short_text_ok(&media.name, 512)
        && hint_ok;
    if valid {
        Ok(())
    } else {
        Err(PartyError(
            "bad_request",
            "media: media_id (128), media_type (32), name (512), stream hint without URL",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media() -> RoomMedia {
        RoomMedia {
            media_id: "tt0133093".into(),
            media_type: "movie".into(),
            season: None,
            episode: None,
            name: "The Matrix".into(),
            stream_hint: Some(StreamHint {
                info_hash: Some("abcdef0123".into()),
                ..StreamHint::default()
            }),
        }
    }

    fn caller(conn: ConnId, user_id: i64) -> Caller<'static> {
        Caller {
            conn,
            user_id,
            username: if user_id == 1 { "host" } else { "guest" },
        }
    }

    /// Room "ROOM01" with host (conn 1, user 1) and guest (conn 2, user 2).
    fn two_member_room() -> Rooms {
        let mut rooms = Rooms::default();
        rooms
            .create(
                &caller(1, 1),
                "ROOM01".into(),
                media(),
                ControlMode::HostOnly,
                true,
                0.0,
                false,
                0,
            )
            .unwrap();
        rooms.join(&caller(2, 2), "room01", 0).unwrap();
        rooms
    }

    fn state_of(rooms: &Rooms, now: i64) -> RoomState {
        rooms.rooms["ROOM01"].snapshot(now)
    }

    #[test]
    fn position_extrapolates_while_playing() {
        let mut rooms = two_member_room();
        rooms.play(&caller(1, 1), 10.0, 1_000).unwrap();
        assert_eq!(state_of(&rooms, 3_500).position_secs, 12.5);
        rooms.pause(&caller(1, 1), 12.5, 3_500).unwrap();
        assert_eq!(state_of(&rooms, 60_000).position_secs, 12.5);
    }

    #[test]
    fn host_only_control_and_everyone_mode() {
        let mut rooms = two_member_room();
        assert_eq!(rooms.play(&caller(2, 2), 0.0, 0), Err(HOST_ONLY));
        assert_eq!(
            rooms
                .set_control(&caller(2, 2), ControlMode::Everyone, true, 0)
                .err(),
            Some(HOST_ONLY)
        );
        rooms
            .set_control(&caller(1, 1), ControlMode::Everyone, true, 0)
            .unwrap();
        let out = rooms.seek(&caller(2, 2), 42.0, 10).unwrap();
        assert_eq!(out.len(), 2, "both members are told");
        assert!(matches!(out[0].1, ServerEvent::Seek { by: 2, .. }));
    }

    #[test]
    fn buffering_pauses_then_resumes_automatically() {
        let mut rooms = two_member_room();
        rooms.play(&caller(1, 1), 0.0, 0).unwrap();
        let out = rooms.buffering(&caller(2, 2), true, 2_000).unwrap();
        assert!(out.iter().any(|(_, e)| matches!(
            e,
            ServerEvent::Pause { by: None, position_secs, .. } if *position_secs == 2.0
        )));
        assert!(!state_of(&rooms, 2_000).playing);

        let out = rooms.buffering(&caller(2, 2), false, 5_000).unwrap();
        assert!(
            out.iter()
                .any(|(_, e)| matches!(e, ServerEvent::Play { by: None, .. }))
        );
        let state = state_of(&rooms, 5_000);
        assert!(state.playing);
        assert_eq!(state.position_secs, 2.0, "resumes where it paused");
    }

    #[test]
    fn heartbeat_corrects_drift_and_host_anchors() {
        let mut rooms = two_member_room();
        rooms.play(&caller(1, 1), 100.0, 0).unwrap();
        assert!(
            rooms
                .heartbeat(&caller(2, 2), 105.05, true, 5_000)
                .unwrap()
                .is_empty()
        );
        let out = rooms.heartbeat(&caller(2, 2), 103.0, true, 5_000).unwrap();
        assert!(matches!(
            out.as_slice(),
            [(2, ServerEvent::Sync { position_secs, playing: true, .. })] if *position_secs == 105.0
        ));

        rooms.heartbeat(&caller(1, 1), 104.0, true, 5_000).unwrap();
        assert_eq!(state_of(&rooms, 5_000).position_secs, 104.0);
    }

    #[test]
    fn host_leaving_hands_over_and_empty_rooms_expire() {
        let mut rooms = two_member_room();
        let out = rooms.leave(1, 0);
        assert!(matches!(&out[0], (1, ServerEvent::RoomLeft { code }) if code == "ROOM01"));
        assert_eq!(state_of(&rooms, 0).host_id, 2);
        assert!(rooms.room_of(1).is_none());

        rooms.leave(2, 1_000);
        assert_eq!(
            rooms.gc(1_000 + EMPTY_ROOM_TTL_MS - 1),
            0,
            "can still rejoin"
        );
        rooms.join(&caller(3, 3), "ROOM01", 2_000).unwrap();
        rooms.leave(3, 2_000);
        assert_eq!(rooms.gc(2_000 + EMPTY_ROOM_TTL_MS), 1);
        assert!(rooms.is_empty());
    }

    #[test]
    fn rejects_bad_input_and_unknown_rooms() {
        let mut rooms = two_member_room();
        assert!(rooms.play(&caller(1, 1), f64::NAN, 0).is_err());
        assert!(rooms.chat(&caller(2, 2), "  ", 0).is_err());
        assert!(rooms.join(&caller(9, 9), "NOPE", 0).is_err());
        assert_eq!(rooms.play(&caller(9, 9), 0.0, 0), Err(NOT_IN_ROOM));
        let mut url_hint = media();
        url_hint.stream_hint = Some(StreamHint {
            info_hash: Some("https://debrid.example/secret".into()),
            ..StreamHint::default()
        });
        assert!(validate_media(&url_hint).is_err());
        assert_eq!(
            rooms
                .create(
                    &caller(5, 5),
                    "ROOM01".into(),
                    media(),
                    ControlMode::HostOnly,
                    true,
                    0.0,
                    false,
                    0
                )
                .err()
                .map(|e| e.0),
            Some("code_collision")
        );
    }

    #[test]
    fn room_create_caps_active_rooms_and_prunes_abandoned_room() {
        let mut rooms = Rooms::default();
        rooms
            .create(
                &caller(1, 1),
                "OLD001".into(),
                media(),
                ControlMode::HostOnly,
                true,
                0.0,
                false,
                0,
            )
            .unwrap();
        rooms
            .create(
                &caller(1, 1),
                "NEW001".into(),
                media(),
                ControlMode::HostOnly,
                true,
                0.0,
                false,
                0,
            )
            .unwrap();
        assert_eq!(rooms.len(), 1);

        for idx in 2..=MAX_ROOMS as u64 {
            rooms
                .create(
                    &caller(idx, idx as i64),
                    format!("R{idx:05}"),
                    media(),
                    ControlMode::HostOnly,
                    true,
                    0.0,
                    false,
                    0,
                )
                .unwrap();
        }
        assert_eq!(rooms.len(), MAX_ROOMS);
        assert_eq!(
            rooms
                .create(
                    &caller(999, 999),
                    "OVERFL".into(),
                    media(),
                    ControlMode::HostOnly,
                    true,
                    0.0,
                    false,
                    0,
                )
                .err()
                .map(|e| e.0),
            Some("too_many_rooms")
        );
        // Recreating from inside an exclusive room still succeeds because its old room is freed.
        rooms
            .create(
                &caller(1, 1),
                "REPLAC".into(),
                media(),
                ControlMode::HostOnly,
                true,
                0.0,
                false,
                0,
            )
            .unwrap();

        rooms.leave(2, 100);
        assert!(
            rooms
                .create(
                    &caller(999, 999),
                    "AFTER1".into(),
                    media(),
                    ControlMode::HostOnly,
                    true,
                    0.0,
                    false,
                    100 + EMPTY_ROOM_TTL_MS,
                )
                .is_ok()
        );
    }

    #[test]
    fn initial_playback_anchor_and_same_user_deduplication() {
        let mut rooms = Rooms::default();
        let out = rooms
            .create(
                &caller(1, 1),
                "INIT01".into(),
                media(),
                ControlMode::HostOnly,
                true,
                1500.0,
                true,
                1_000,
            )
            .unwrap();
        assert!(matches!(
            &out[0].1,
            ServerEvent::RoomState(s) if s.playing && s.position_secs == 1500.0
        ));

        let out = rooms.join(&caller(2, 2), "INIT01", 2_000).unwrap();
        assert!(out.iter().any(|(conn, ev)| matches!(
            ev,
            ServerEvent::RoomState(s) if *conn == 2 && s.playing && s.position_secs == 1501.0
        )));

        // Rejoining from another connection of user 2 replaces conn 2 cleanly.
        let out = rooms.join(&caller(20, 2), "INIT01", 3_000).unwrap();
        assert!(out.iter().any(|(conn, ev)| matches!(
            ev,
            ServerEvent::RoomLeft { code } if *conn == 2 && code == "INIT01"
        )));
        let snap = rooms.rooms["INIT01"].snapshot(3_000);
        assert_eq!(snap.participants.len(), 2);
        assert!(rooms.room_of(2).is_none());
        assert!(rooms.room_of(20).is_some());
    }
}
