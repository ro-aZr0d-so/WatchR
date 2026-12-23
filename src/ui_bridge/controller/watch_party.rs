//! Watch party: play/pause/seek shared over the realtime link. Each guest
//! plays the title from their own addons; only the playback state travels.

use super::{AppController, CardOpenInput};
use crate::player::engine::MpvPlaybackState;
use crate::{PartyChatData, PartyMemberData};
use slint::{ModelRc, VecModel};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use watchr_shared::ws::{
    ClientEvent, ControlMode, ParticipantStatus, RoomMedia, RoomState, ServerEvent,
};

const HEARTBEAT_EVERY: Duration = Duration::from_secs(2);
const PING_EVERY: Duration = Duration::from_secs(10);
/// Beyond this a guest seeks; below, it speeds up or slows down slightly to catch up.
const DRIFT_TOLERANCE_SECS: f64 = 1.5;
const CATCH_UP_START_SECS: f64 = 0.15;
const CATCH_UP_STOP_SECS: f64 = 0.04;
const CATCH_UP_RATE: f64 = 0.05;
const CHAT_HISTORY: usize = 50;
const FLASH_FOR: Duration = Duration::from_secs(4);

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(in crate::ui_bridge) struct PartyState {
    room: RoomState,
    me: i64,
    /// When `room.position_secs` was last anchored, to extrapolate it.
    anchored_at: Instant,
    /// Smoothed round-trip time (ms) measured via `Ping`/`Pong` for guest latency compensation.
    rtt_ms: f64,
    last_ping_sent: Option<Instant>,
    last_heartbeat: Option<Instant>,
    last_buffering: bool,
    /// A guest syncs once their player is ready.
    needs_initial_sync: bool,
    /// Playback speed this guest runs at to absorb a small drift (1.0 when in sync).
    speed_nudge: f64,
    /// Guest-only label of the drift to the host, shown in the party status.
    sync_label: String,
    /// True when the host paused automatically because a guest was buffering.
    auto_paused_for_buffer: bool,
    /// (author, text), oldest first, at most `CHAT_HISTORY`.
    chat: Vec<(String, String)>,
}

impl PartyState {
    fn position_now(&self) -> f64 {
        let elapsed = if self.room.playing {
            let latency = if self.is_host() {
                0.0
            } else {
                (self.rtt_ms / 2000.0).clamp(0.0, 2.5)
            };
            self.anchored_at.elapsed().as_secs_f64() + latency
        } else {
            0.0
        };
        self.room.position_secs + elapsed
    }

    fn record_rtt_sample(&mut self, sample_ms: f64) {
        if !sample_ms.is_finite() || !(0.0..=10_000.0).contains(&sample_ms) {
            return;
        }
        self.rtt_ms = if self.rtt_ms == 0.0 {
            sample_ms
        } else {
            0.3 * sample_ms + 0.7 * self.rtt_ms
        };
    }

    fn anchor(&mut self, playing: bool, position_secs: f64) {
        self.room.playing = playing;
        self.room.position_secs = position_secs;
        self.anchored_at = Instant::now();
    }

    fn is_host(&self) -> bool {
        self.room.host_id == self.me
    }

    fn can_control(&self) -> bool {
        self.is_host() || self.room.control == ControlMode::Everyone
    }

    fn username_of(&self, user_id: i64) -> String {
        self.room
            .participants
            .iter()
            .find(|m| m.user_id == user_id)
            .map(|m| m.username.clone())
            .unwrap_or_default()
    }

    fn push_chat(&mut self, author: String, text: String) {
        self.chat.push((author, text));
        let overflow = self.chat.len().saturating_sub(CHAT_HISTORY);
        self.chat.drain(..overflow);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BufferAutoAction {
    Pause,
    Resume,
    None,
}

fn decide_buffer_auto_pause(
    is_host: bool,
    room_playing: bool,
    auto_paused: bool,
    any_guest_buffering: bool,
) -> BufferAutoAction {
    if !is_host {
        return BufferAutoAction::None;
    }
    if any_guest_buffering && room_playing && !auto_paused {
        BufferAutoAction::Pause
    } else if !any_guest_buffering && auto_paused {
        BufferAutoAction::Resume
    } else {
        BufferAutoAction::None
    }
}

/// Drift to the host in coarse steps, so the label changes rarely.
fn sync_label(drift: f64) -> String {
    if drift.abs() < 0.2 {
        "synchro ✓".into()
    } else {
        let step = ((drift.abs() * 2.0).round() / 2.0).max(0.5);
        format!("décalage {:+.1} s", step.copysign(drift))
    }
}

/// Speed that closes a drift (`local - room`, seconds) smoothly. Starting needs
/// more drift than stopping, so the speed does not flicker around the threshold.
fn catch_up_speed(drift: f64, current: f64) -> f64 {
    let settle = if current == 1.0 {
        CATCH_UP_START_SECS
    } else {
        CATCH_UP_STOP_SECS
    };
    if drift.abs() <= settle || drift.abs() > DRIFT_TOLERANCE_SECS {
        1.0
    } else if drift < 0.0 {
        1.0 + CATCH_UP_RATE
    } else {
        1.0 - CATCH_UP_RATE
    }
}

pub(in crate::ui_bridge) struct PartyInvite {
    code: String,
    media: RoomMedia,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RoomStateTransition {
    created_here: bool,
    needs_initial_sync: bool,
    guest_must_start: bool,
    guest_must_resync: bool,
}

fn plan_room_transition(
    prev_media: Option<&RoomMedia>,
    prev_needs_initial_sync: bool,
    room: &RoomState,
    me: i64,
) -> RoomStateTransition {
    let joined = prev_media.is_none();
    let is_host = room.host_id == me;
    let created_here = joined && is_host;
    let media_changed = prev_media.is_some_and(|m| m != &room.media);
    let needs_initial_sync = if joined {
        !created_here
    } else if media_changed {
        !is_host
    } else {
        prev_needs_initial_sync
    };
    RoomStateTransition {
        created_here,
        needs_initial_sync,
        guest_must_start: (joined || media_changed) && !is_host,
        guest_must_resync: !joined && !media_changed && !is_host,
    }
}

impl AppController {
    /// Events to send after a reconnect so the room picks us up again.
    pub(super) fn party_resume_events(&self) -> Vec<ClientEvent> {
        self.party
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|p| ClientEvent::RoomJoin {
                code: p.room.code.clone(),
            })
            .into_iter()
            .collect()
    }

    pub(super) fn on_party_event(self: &Arc<Self>, event: ServerEvent) {
        match event {
            ServerEvent::RoomState(room) => self.on_room_state(room),
            ServerEvent::RoomLeft { .. } => {
                self.clear_party();
                self.show_toast("Tu as quitté la séance.");
            }
            ServerEvent::PartyInvite {
                from_username,
                code,
                media,
                ..
            } => {
                let text = format!("{from_username} t'invite à regarder {}", media.name);
                self.notify_desktop("Invitation Watch Party", &text);
                *self.party_invite.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(PartyInvite { code, media });
                self.show_party_invite(text);
                let ctrl = Arc::clone(self);
                self.rt
                    .spawn(async move { ctrl.refresh_recommendations().await });
            }
            ServerEvent::Play {
                by, position_secs, ..
            } => self.on_remote_playback(by, true, Some(position_secs)),
            ServerEvent::Pause {
                by, position_secs, ..
            } => self.on_remote_playback(by, false, Some(position_secs)),
            ServerEvent::Seek {
                by, position_secs, ..
            } => {
                let playing = self.with_party(|p| p.room.playing).unwrap_or(false);
                self.on_remote_playback(Some(by), playing, Some(position_secs));
            }
            ServerEvent::Sync {
                position_secs,
                playing,
                ..
            } => {
                let is_host = self.with_party(|p| p.is_host()).unwrap_or(true);
                self.with_party(|p| p.anchor(playing, position_secs));
                if !is_host {
                    self.apply_party_position();
                }
            }
            ServerEvent::Buffering { user_id, buffering } => {
                let outcome = self.with_party(|p| {
                    let mut who = String::new();
                    if let Some(m) = p
                        .room
                        .participants
                        .iter_mut()
                        .find(|m| m.user_id == user_id)
                    {
                        who = m.username.clone();
                        m.status = if buffering {
                            ParticipantStatus::Buffering
                        } else {
                            ParticipantStatus::Ready
                        };
                    }
                    let any_guest_buffering = p
                        .room
                        .participants
                        .iter()
                        .any(|m| !m.is_host && m.status == ParticipantStatus::Buffering);
                    let action = if p.room.auto_pause_on_buffering {
                        decide_buffer_auto_pause(
                            p.is_host(),
                            p.room.playing,
                            p.auto_paused_for_buffer,
                            any_guest_buffering,
                        )
                    } else {
                        BufferAutoAction::None
                    };
                    match action {
                        BufferAutoAction::Pause => {
                            p.auto_paused_for_buffer = true;
                            let pos = p.position_now();
                            p.anchor(false, pos);
                            (action, pos, who)
                        }
                        BufferAutoAction::Resume => {
                            p.auto_paused_for_buffer = false;
                            let pos = p.position_now();
                            p.anchor(true, pos);
                            (action, pos, who)
                        }
                        BufferAutoAction::None => (action, 0.0, who),
                    }
                });
                if let Some((action, pos, who)) = outcome {
                    match action {
                        BufferAutoAction::Pause => {
                            let player = Arc::clone(&self.player);
                            self.rt.spawn_blocking(move || {
                                let _ = player.set_paused(true);
                            });
                            self.realtime_send(ClientEvent::Pause { position_secs: pos });
                            let label = if who.is_empty() {
                                "Pause auto — un participant charge…".to_string()
                            } else {
                                format!("Pause auto — en attente de {who}…")
                            };
                            self.flash_party(label);
                        }
                        BufferAutoAction::Resume => {
                            let player = Arc::clone(&self.player);
                            self.rt.spawn_blocking(move || {
                                let _ = player.set_paused(false);
                            });
                            self.realtime_send(ClientEvent::Play { position_secs: pos });
                            self.flash_party("Tout le monde est prêt — reprise !".to_string());
                        }
                        BufferAutoAction::None => {}
                    }
                }
                self.show_party_status();
            }
            ServerEvent::Chat { username, text, .. } => {
                self.with_party(|p| p.push_chat(username.clone(), text.clone()));
                self.show_party_status();
                self.flash_party(format!("{username} : {text}"));
            }
            ServerEvent::React { user_id, emoji } => {
                let name = self
                    .with_party(|p| p.username_of(user_id))
                    .unwrap_or_default();
                self.flash_party(format!("{name} {emoji}"));
            }
            ServerEvent::Pong { client_ts_ms, .. } => {
                let sample = (now_ms() - client_ts_ms) as f64;
                self.with_party(|p| p.record_rtt_sample(sample));
            }
            _ => {}
        }
    }

    fn on_room_state(self: &Arc<Self>, room: RoomState) {
        let p2p_uid = self.p2p_local_uid.load(Ordering::Acquire);
        let me = if p2p_uid > 0 {
            p2p_uid
        } else {
            self.server_session().user_id
        };
        let transition = {
            let mut party = self.party.lock().unwrap_or_else(|e| e.into_inner());
            let prev_media = party.as_ref().map(|p| &p.room.media);
            let prev_sync = party.as_ref().is_some_and(|p| p.needs_initial_sync);
            let t = plan_room_transition(prev_media, prev_sync, &room, me);
            let next = PartyState {
                anchored_at: Instant::now(),
                rtt_ms: party.as_ref().map_or(0.0, |p| p.rtt_ms),
                last_ping_sent: party.as_ref().and_then(|p| p.last_ping_sent),
                last_heartbeat: party.as_ref().and_then(|p| p.last_heartbeat),
                last_buffering: party.as_ref().is_some_and(|p| p.last_buffering),
                needs_initial_sync: t.needs_initial_sync,
                speed_nudge: party.as_ref().map_or(1.0, |p| p.speed_nudge),
                sync_label: party
                    .as_ref()
                    .map(|p| p.sync_label.clone())
                    .unwrap_or_default(),
                auto_paused_for_buffer: party.as_ref().is_some_and(|p| p.auto_paused_for_buffer),
                chat: party
                    .as_mut()
                    .map(|p| std::mem::take(&mut p.chat))
                    .unwrap_or_default(),
                room,
                me,
            };
            *party = Some(next);
            t
        };
        if let Some(user_id) = self
            .party_pending_invite
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            self.realtime_send(ClientEvent::RoomInvite { user_id });
            self.show_toast("Invitation envoyée.");
        }
        if transition.created_here && self.playing_party_media() {
            let st = self.player.get_state();
            if st.video_ready {
                let playing = !st.paused;
                let pos = st.time_pos.max(0.0);
                let diverges = self
                    .with_party(|p| {
                        p.room.playing != playing
                            || (p.position_now() - pos).abs() > DRIFT_TOLERANCE_SECS
                    })
                    .unwrap_or(false);
                if diverges {
                    self.with_party(|p| p.anchor(playing, pos));
                    self.realtime_send(if playing {
                        ClientEvent::Play { position_secs: pos }
                    } else {
                        ClientEvent::Pause { position_secs: pos }
                    });
                }
            }
        }
        if transition.guest_must_start {
            self.start_party_media();
        } else if transition.guest_must_resync {
            self.apply_party_position();
        }
        self.show_party_status();
    }

    /// Opens the room's title and auto-plays the best stream from our own addons.
    fn start_party_media(self: &Arc<Self>) {
        let Some((media, position)) = self.with_party(|p| (p.room.media.clone(), p.position_now()))
        else {
            return;
        };
        let episode_id = match (media.season, media.episode) {
            (Some(s), Some(e)) => format!("{}:{s}:{e}", media.media_id),
            _ => String::new(),
        };
        let card = CardOpenInput {
            id: media.media_id.clone(),
            media_type: media.media_type.clone(),
            title: media.name.clone(),
            episode_id,
            season: media
                .season
                .and_then(|s| i32::try_from(s).ok())
                .unwrap_or(0),
            resume_seconds: position as f32,
            ..CardOpenInput::default()
        };
        self.show_toast(format!("Séance : lancement de {}…", media.name));
        self.open_detail_page(card, true);
    }

    fn on_remote_playback(self: &Arc<Self>, by: Option<i64>, playing: bool, position: Option<f64>) {
        let mine = self
            .with_party(|p| {
                let position = position.unwrap_or_else(|| p.position_now());
                p.anchor(playing, position);
                by == Some(p.me)
            })
            .unwrap_or(true);
        if !mine {
            self.apply_party_position();
        }
    }

    /// Brings the local player to the room's position and play state.
    fn apply_party_position(self: &Arc<Self>) {
        if !self.player.has_active_playback() || !self.playing_party_media() {
            return;
        }
        let Some((playing, position)) = self.with_party(|p| (p.room.playing, p.position_now()))
        else {
            return;
        };
        let player = Arc::clone(&self.player);
        self.rt.spawn_blocking(move || {
            let state = player.get_state();
            if (state.time_pos - position).abs() > DRIFT_TOLERANCE_SECS {
                let _ = player.seek(position, "absolute");
            }
            if state.paused == playing {
                let _ = player.set_paused(!playing);
            }
        });
    }

    fn playing_party_media(&self) -> bool {
        let active = self
            .active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let party = self.party.lock().unwrap_or_else(|e| e.into_inner());
        match (active.as_ref(), party.as_ref()) {
            (Some(s), Some(p)) => {
                let m = &p.room.media;
                s.media_id == m.media_id && s.season == m.season && s.episode == m.episode
            }
            _ => false,
        }
    }

    /// Called on every player state update: heartbeat, buffering, first sync.
    pub(super) fn party_on_player_state(self: &Arc<Self>, state: &MpvPlaybackState) {
        if !state.video_ready || !self.playing_party_media() {
            return;
        }
        let mut out = Vec::new();
        let mut initial_sync = false;
        let mut new_speed = None;
        let mut label_changed = false;
        self.with_party(|p| {
            let live = !p.is_host() && p.room.playing && !state.paused && !state.buffering;
            let drift = live.then(|| state.time_pos - p.position_now());
            let label = drift.map(sync_label).unwrap_or_default();
            if label != p.sync_label {
                p.sync_label = label;
                label_changed = true;
            }
            let target = drift.map_or(1.0, |d| catch_up_speed(d, p.speed_nudge));
            if target != p.speed_nudge {
                p.speed_nudge = target;
                new_speed = Some(target);
            }
            if p.needs_initial_sync {
                p.needs_initial_sync = false;
                initial_sync = true;
            }
            // Every member reports: the host's heartbeat anchors the room, a guest's
            // lets the server send back a `player:sync` when it drifts.
            if p.last_heartbeat
                .is_none_or(|at| at.elapsed() >= HEARTBEAT_EVERY)
            {
                p.last_heartbeat = Some(Instant::now());
                out.push(ClientEvent::Heartbeat {
                    position_secs: state.time_pos.max(0.0),
                    playing: !state.paused,
                });
            }
            if !p.is_host() && p.last_ping_sent.is_none_or(|at| at.elapsed() >= PING_EVERY) {
                p.last_ping_sent = Some(Instant::now());
                out.push(ClientEvent::Ping {
                    client_ts_ms: now_ms(),
                });
            }
            if p.last_buffering != state.buffering {
                p.last_buffering = state.buffering;
                out.push(ClientEvent::Buffering {
                    buffering: state.buffering,
                });
            }
        });
        for event in out {
            self.realtime_send(event);
        }
        if let Some(speed) = new_speed {
            self.set_party_speed(speed);
        }
        if initial_sync {
            self.apply_party_position();
        }
        if label_changed {
            self.show_party_status();
        }
    }

    /// Whether a local play/pause/seek may run; tells the user when it may not.
    pub(super) fn party_allows_local_control(self: &Arc<Self>) -> bool {
        let allowed = self.with_party(|p| p.can_control()).unwrap_or(true);
        if !allowed {
            self.show_toast("Seul l'hôte contrôle la lecture de la séance.");
        }
        allowed
    }

    pub(super) fn party_is_guest(&self) -> bool {
        self.with_party(|p| !p.is_host()).unwrap_or(false)
    }

    pub(super) fn party_allows_episode_change(self: &Arc<Self>) -> bool {
        if self.party_is_guest() {
            self.show_toast("Seul l'hôte peut changer d'épisode pendant la séance.");
            return false;
        }
        true
    }

    /// Host switching film/episode propagates the new media to the room.
    pub(super) fn party_sync_media_if_host(&self, session: &super::ActiveMediaSession) {
        let new_media = RoomMedia {
            media_id: session.media_id.clone(),
            media_type: session.media_type.clone(),
            season: session.season,
            episode: session.episode,
            name: session.name.clone(),
            stream_hint: None,
        };
        let should_send = self
            .with_party(|p| {
                if !p.is_host() {
                    return false;
                }
                let m = &p.room.media;
                m.media_id != new_media.media_id
                    || m.media_type != new_media.media_type
                    || m.season != new_media.season
                    || m.episode != new_media.episode
            })
            .unwrap_or(false);
        if should_send {
            self.realtime_send(ClientEvent::RoomMedia { media: new_media });
        }
    }

    /// Shares a local play/pause (after the toggle) or seek with the room.
    pub(super) fn party_after_local(self: &Arc<Self>, event: ClientEvent) {
        if self.with_party(|_| ()).is_none() || !self.playing_party_media() {
            return;
        }
        match &event {
            ClientEvent::Play { position_secs } => {
                self.with_party(|p| {
                    p.auto_paused_for_buffer = false;
                    p.anchor(true, *position_secs);
                });
            }
            ClientEvent::Pause { position_secs } => {
                self.with_party(|p| {
                    p.auto_paused_for_buffer = false;
                    p.anchor(false, *position_secs);
                });
            }
            ClientEvent::Seek { position_secs } => {
                self.with_party(|p| {
                    let playing = p.room.playing;
                    p.anchor(playing, *position_secs);
                });
            }
            _ => {}
        }
        self.realtime_send(event);
    }

    pub(super) fn invite_to_party(self: &Arc<Self>, user_id: i64) {
        if self.with_party(|_| ()).is_some() {
            self.realtime_send(ClientEvent::RoomInvite { user_id });
            self.show_toast("Invitation envoyée.");
            return;
        }
        let media = self
            .active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| RoomMedia {
                media_id: s.media_id.clone(),
                media_type: s.media_type.clone(),
                season: s.season,
                episode: s.episode,
                name: s.name.clone(),
                stream_hint: None,
            });
        let Some(media) = media else {
            self.show_toast("Lance un film ou un épisode pour créer une séance.");
            return;
        };
        *self
            .party_pending_invite
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(user_id);
        let st = self.player.get_state();
        self.realtime_send(ClientEvent::RoomCreate {
            media,
            control: ControlMode::HostOnly,
            auto_pause_on_buffering: true,
            position_secs: if st.video_ready {
                st.time_pos.max(0.0)
            } else {
                0.0
            },
            playing: st.video_ready && !st.paused,
        });
    }

    pub(super) fn join_party_invite(self: &Arc<Self>) {
        let invite = self
            .party_invite
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.show_party_invite(String::new());
        let Some(invite) = invite else { return };
        if self.with_party(|_| ()).is_some() {
            self.realtime_send(ClientEvent::RoomLeave);
            self.clear_party();
        }
        tracing::debug!(target: "watchr::party", media = %invite.media.media_id, "Séance rejointe");
        self.realtime_send(ClientEvent::RoomJoin { code: invite.code });
    }

    pub(super) fn decline_party_invite(self: &Arc<Self>) {
        self.party_invite
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.show_party_invite(String::new());
    }

    pub(super) fn leave_party(self: &Arc<Self>) {
        if self.with_party(|_| ()).is_some() {
            self.realtime_send(ClientEvent::RoomLeave);
            self.clear_party();
        }
    }

    pub(super) fn party_active(&self) -> bool {
        self.with_party(|_| ()).is_some()
    }

    fn set_party_speed(self: &Arc<Self>, speed: f64) {
        let player = Arc::clone(&self.player);
        self.rt.spawn_blocking(move || {
            let _ = player.set_speed(speed);
        });
    }

    pub(super) fn start_p2p_party(self: &Arc<Self>) {
        let media = self
            .active_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| RoomMedia {
                media_id: s.media_id.clone(),
                media_type: s.media_type.clone(),
                season: s.season,
                episode: s.episode,
                name: s.name.clone(),
                stream_hint: None,
            });
        let Some(media) = media else {
            self.show_toast("Lance un film ou un épisode pour créer une séance P2P.");
            return;
        };
        self.leave_party();
        let st = self.player.get_state();
        let pos = if st.video_ready {
            st.time_pos.max(0.0)
        } else {
            0.0
        };
        let playing = st.video_ready && !st.paused;
        let username = {
            let u = self.server_session().username;
            if u.trim().is_empty() {
                "Hôte".into()
            } else {
                u
            }
        };
        let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel();
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            match crate::core::p2p_party::start_p2p_host(
                "0.0.0.0:0",
                None,
                username,
                media,
                pos,
                playing,
                ev_tx,
            )
            .await
            {
                Ok(handle) => {
                    let code = handle.invite_code.clone();
                    ctrl.p2p_local_uid
                        .store(handle.local_user_id, Ordering::Release);
                    *ctrl.p2p_tx.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(handle.outbound_tx);
                    *ctrl.p2p_stop.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle.stop_tx);
                    *ctrl.p2p_code.lock().unwrap_or_else(|e| e.into_inner()) = code.clone();
                    let weak = ctrl.ui_weak.clone();
                    let code_ui = code.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.set_party_code(code_ui.into());
                        }
                    });
                    ctrl.show_toast("Séance P2P créée : copie et partage le code WRP2P-…");
                    let c = Arc::clone(&ctrl);
                    ctrl.rt.spawn(async move {
                        while let Some(ev) = ev_rx.recv().await {
                            c.on_party_event(ev);
                        }
                    });
                }
                Err(err) => ctrl.show_toast(err),
            }
        });
    }

    pub(super) fn join_p2p_party(self: &Arc<Self>, raw: &str) {
        let target = match crate::core::p2p_party::decode_p2p_code(raw) {
            Ok(t) => t,
            Err(err) => {
                self.show_toast(err);
                return;
            }
        };
        self.leave_party();
        let username = {
            let u = self.server_session().username;
            if u.trim().is_empty() {
                "Invité".into()
            } else {
                u
            }
        };
        let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel();
        let ctrl = Arc::clone(self);
        self.show_toast("Connexion à la séance P2P…");
        self.rt.spawn(async move {
            match crate::core::p2p_party::connect_p2p_guest(target, username, ev_tx).await {
                Ok(handle) => {
                    let code = handle.invite_code.clone();
                    ctrl.p2p_local_uid
                        .store(handle.local_user_id, Ordering::Release);
                    *ctrl.p2p_tx.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(handle.outbound_tx);
                    *ctrl.p2p_stop.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle.stop_tx);
                    *ctrl.p2p_code.lock().unwrap_or_else(|e| e.into_inner()) = code.clone();
                    let weak = ctrl.ui_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.set_party_code(code.into());
                        }
                    });
                    let c = Arc::clone(&ctrl);
                    ctrl.rt.spawn(async move {
                        while let Some(ev) = ev_rx.recv().await {
                            c.on_party_event(ev);
                        }
                    });
                }
                Err(err) => ctrl.show_toast(err),
            }
        });
    }

    pub(super) fn clear_party(self: &Arc<Self>) {
        self.p2p_tx.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(stop) = self
            .p2p_stop
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = stop.send(());
        }
        self.p2p_local_uid.store(0, Ordering::Release);
        self.p2p_code
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let weak_code = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak_code.upgrade() {
                ui.set_party_code("".into());
            }
        });
        let nudged = self
            .party
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .is_some_and(|p| p.speed_nudge != 1.0);
        if nudged {
            self.set_party_speed(1.0);
        }
        self.party_pending_invite
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.show_party_status();
    }

    fn with_party<R>(&self, f: impl FnOnce(&mut PartyState) -> R) -> Option<R> {
        self.party
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .map(f)
    }

    fn show_party_status(self: &Arc<Self>) {
        // Plain data crosses threads; Slint models are built on the UI thread.
        type Members = Vec<(String, bool, bool, bool)>;
        type Snapshot = (String, Members, Vec<(String, String)>, bool, bool);
        let snapshot: Option<Snapshot> = self.with_party(|p| {
            let n = p.room.participants.len();
            let role = if p.is_host() { " · tu es l'hôte" } else { "" };
            let sync = if p.sync_label.is_empty() {
                String::new()
            } else {
                format!(" · {}", p.sync_label)
            };
            let rtt_label = if !p.is_host() && p.rtt_ms >= 1.0 {
                format!(" · {:.0} ms", p.rtt_ms)
            } else {
                String::new()
            };
            let label = if self.p2p_local_uid.load(Ordering::Acquire) > 0 {
                "P2P".to_string()
            } else {
                p.room.code.clone()
            };
            let status = format!(
                "Séance {label} · {n} participant{}{role}{rtt_label}{sync}",
                if n > 1 { "s" } else { "" }
            );
            let members = p
                .room
                .participants
                .iter()
                .map(|m| {
                    (
                        m.username.clone(),
                        m.is_host,
                        m.user_id == p.me,
                        m.status == ParticipantStatus::Buffering,
                    )
                })
                .collect();
            let everyone = p.room.control == ControlMode::Everyone;
            (status, members, p.chat.clone(), p.is_host(), everyone)
        });
        let (status, members, chat, is_host, everyone) = snapshot.unwrap_or_default();
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let members: Vec<PartyMemberData> = members
                .into_iter()
                .map(|(username, is_host, is_me, buffering)| PartyMemberData {
                    username: username.into(),
                    is_host,
                    is_me,
                    buffering,
                })
                .collect();
            let chat: Vec<PartyChatData> = chat
                .into_iter()
                .map(|(author, text)| PartyChatData {
                    author: author.into(),
                    text: text.into(),
                })
                .collect();
            ui.set_party_status(status.into());
            ui.set_party_members(ModelRc::from(Rc::new(VecModel::from(members))));
            ui.set_party_chat(ModelRc::from(Rc::new(VecModel::from(chat))));
            ui.set_party_is_host(is_host);
            ui.set_party_everyone_controls(everyone);
        });
    }

    pub(super) fn send_party_chat(self: &Arc<Self>, text: String) {
        let text = text.trim().to_string();
        if !text.is_empty() && self.with_party(|_| ()).is_some() {
            self.realtime_send(ClientEvent::Chat { text });
        }
    }

    pub(super) fn send_party_reaction(self: &Arc<Self>, emoji: String) {
        if self.with_party(|_| ()).is_some() {
            self.realtime_send(ClientEvent::React { emoji });
        }
    }

    /// Host only: let every guest play, pause and seek.
    pub(super) fn set_party_everyone_controls(self: &Arc<Self>, everyone: bool) {
        let Some(auto_pause) = self.with_party(|p| p.room.auto_pause_on_buffering) else {
            return;
        };
        let control = if everyone {
            ControlMode::Everyone
        } else {
            ControlMode::HostOnly
        };
        self.realtime_send(ClientEvent::RoomControl {
            control,
            auto_pause_on_buffering: auto_pause,
        });
    }

    fn flash_party(self: &Arc<Self>, text: String) {
        let gen = self.party_flash_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_party_flash(text.into());
            }
        });
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            tokio::time::sleep(FLASH_FOR).await;
            if ctrl.party_flash_gen.load(Ordering::Acquire) == gen {
                let weak = ctrl.ui_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_party_flash("".into());
                    }
                });
            }
        });
    }

    fn show_party_invite(self: &Arc<Self>, text: String) {
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_party_invite_text(text.into());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use watchr_shared::ws::{Participant, ParticipantStatus};

    fn party(host_id: i64, me: i64, control: ControlMode) -> PartyState {
        PartyState {
            room: RoomState {
                code: "ABC123".into(),
                host_id,
                control,
                auto_pause_on_buffering: true,
                media: RoomMedia {
                    media_id: "tt1".into(),
                    media_type: "movie".into(),
                    season: None,
                    episode: None,
                    name: "One".into(),
                    stream_hint: None,
                },
                playing: false,
                position_secs: 0.0,
                server_ts_ms: 0,
                participants: vec![Participant {
                    user_id: host_id,
                    username: "host".into(),
                    status: ParticipantStatus::Ready,
                    is_host: true,
                }],
            },
            me,
            anchored_at: Instant::now(),
            rtt_ms: 0.0,
            last_ping_sent: None,
            last_heartbeat: None,
            last_buffering: false,
            needs_initial_sync: false,
            speed_nudge: 1.0,
            sync_label: String::new(),
            auto_paused_for_buffer: false,
            chat: Vec::new(),
        }
    }

    #[test]
    fn sync_label_rounds_to_half_seconds() {
        assert_eq!(sync_label(0.1), "synchro ✓");
        assert_eq!(sync_label(-0.1), "synchro ✓");
        assert_eq!(sync_label(0.6), "décalage +0.5 s");
        assert_eq!(sync_label(-1.3), "décalage -1.5 s");
        assert_eq!(sync_label(0.22), "décalage +0.5 s");
    }

    #[test]
    fn small_drift_is_absorbed_by_speed_large_drift_left_to_seek() {
        assert_eq!(catch_up_speed(0.1, 1.0), 1.0, "within tolerance");
        assert_eq!(catch_up_speed(-0.5, 1.0), 1.05, "behind: speed up");
        assert_eq!(catch_up_speed(0.5, 1.0), 0.95, "ahead: slow down");
        assert_eq!(catch_up_speed(-0.1, 1.05), 1.05, "keeps going until close");
        assert_eq!(catch_up_speed(-0.03, 1.05), 1.0, "caught up");
        assert_eq!(catch_up_speed(-3.0, 1.0), 1.0, "too far: seek instead");
    }

    #[test]
    fn chat_keeps_only_the_latest_messages() {
        let mut p = party(1, 1, ControlMode::HostOnly);
        for i in 0..CHAT_HISTORY + 5 {
            p.push_chat("a".into(), i.to_string());
        }
        assert_eq!(p.chat.len(), CHAT_HISTORY);
        assert_eq!(p.chat[0].1, "5");
        assert_eq!(p.chat.last().unwrap().1, (CHAT_HISTORY + 4).to_string());
    }

    #[test]
    fn position_extrapolates_only_while_playing() {
        let mut p = party(1, 1, ControlMode::HostOnly);
        p.anchor(false, 100.0);
        p.anchored_at -= Duration::from_secs(10);
        assert_eq!(p.position_now(), 100.0);
        p.anchor(true, 100.0);
        p.anchored_at -= Duration::from_secs(10);
        assert!((p.position_now() - 110.0).abs() < 0.5);
    }

    #[test]
    fn rtt_compensation_adjusts_guest_position_only_while_playing() {
        let mut p = party(1, 2, ControlMode::HostOnly);
        p.record_rtt_sample(400.0);
        p.anchor(false, 100.0);
        assert_eq!(p.position_now(), 100.0);
        p.anchor(true, 100.0);
        assert!((p.position_now() - 100.2).abs() < 0.05);
    }

    #[test]
    fn only_host_controls_in_host_only_mode() {
        assert!(party(1, 1, ControlMode::HostOnly).can_control());
        assert!(!party(1, 2, ControlMode::HostOnly).can_control());
        assert!(party(1, 2, ControlMode::Everyone).can_control());
    }

    #[test]
    fn room_transition_plans_host_create_guest_resync_and_media_change() {
        let p = party(1, 2, ControlMode::HostOnly);
        let mut host_room = p.room.clone();
        let t_create = plan_room_transition(None, false, &host_room, 1);
        assert!(t_create.created_here);
        assert!(!t_create.needs_initial_sync);
        assert!(!t_create.guest_must_start);

        let t_guest_join = plan_room_transition(None, false, &host_room, 2);
        assert!(t_guest_join.needs_initial_sync);
        assert!(t_guest_join.guest_must_start);
        assert!(!t_guest_join.guest_must_resync);

        let t_reconnect = plan_room_transition(Some(&p.room.media), false, &host_room, 2);
        assert!(!t_reconnect.guest_must_start);
        assert!(t_reconnect.guest_must_resync);

        host_room.media.episode = Some(2);
        let t_next_ep = plan_room_transition(Some(&p.room.media), false, &host_room, 2);
        assert!(t_next_ep.needs_initial_sync);
        assert!(t_next_ep.guest_must_start);
        assert!(!t_next_ep.guest_must_resync);
    }

    #[test]
    fn decide_buffer_auto_pause_only_acts_for_host() {
        assert_eq!(
            decide_buffer_auto_pause(false, true, false, true),
            BufferAutoAction::None
        );
        assert_eq!(
            decide_buffer_auto_pause(true, true, false, true),
            BufferAutoAction::Pause
        );
        assert_eq!(
            decide_buffer_auto_pause(true, false, true, true),
            BufferAutoAction::None
        );
        assert_eq!(
            decide_buffer_auto_pause(true, false, true, false),
            BufferAutoAction::Resume
        );
        assert_eq!(
            decide_buffer_auto_pause(true, false, false, false),
            BufferAutoAction::None
        );
    }
}
