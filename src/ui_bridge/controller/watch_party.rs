//! Watch party: play/pause/seek shared over the realtime link. Each guest
//! plays the title from their own addons; only the playback state travels.

use super::{AppController, CardOpenInput};
use crate::player::engine::MpvPlaybackState;
use std::sync::Arc;
use std::time::{Duration, Instant};
use watchr_shared::ws::{ClientEvent, ControlMode, RoomMedia, RoomState, ServerEvent};

const HEARTBEAT_EVERY: Duration = Duration::from_secs(5);
const DRIFT_TOLERANCE_SECS: f64 = 1.5;

pub(in crate::ui_bridge) struct PartyState {
    room: RoomState,
    me: i64,
    /// When `room.position_secs` was last anchored, to extrapolate it.
    /// shortcut: ignores network latency and server clock skew (≈ tens of ms), fine within the drift tolerance.
    anchored_at: Instant,
    last_heartbeat: Option<Instant>,
    last_buffering: bool,
    /// A guest syncs once their player is ready.
    needs_initial_sync: bool,
}

impl PartyState {
    fn position_now(&self) -> f64 {
        let elapsed = if self.room.playing {
            self.anchored_at.elapsed().as_secs_f64()
        } else {
            0.0
        };
        self.room.position_secs + elapsed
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
}

pub(in crate::ui_bridge) struct PartyInvite {
    code: String,
    media: RoomMedia,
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
                *self.party_invite.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(PartyInvite { code, media });
                self.show_party_invite(text);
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
            // shortcut: chat, reactions and per-guest buffering are not shown yet; the server already auto-pauses.
            _ => {}
        }
    }

    fn on_room_state(self: &Arc<Self>, room: RoomState) {
        let me = self.server_session().user_id;
        let joined = {
            let mut party = self.party.lock().unwrap_or_else(|e| e.into_inner());
            let joined = party.is_none();
            let created_here = joined && room.host_id == me;
            let next = PartyState {
                anchored_at: Instant::now(),
                last_heartbeat: party.as_ref().and_then(|p| p.last_heartbeat),
                last_buffering: party.as_ref().is_some_and(|p| p.last_buffering),
                needs_initial_sync: party
                    .as_ref()
                    .map_or(!created_here, |p| p.needs_initial_sync),
                room,
                me,
            };
            *party = Some(next);
            joined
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
        let guest_must_start = joined && self.with_party(|p| !p.is_host()).unwrap_or(false);
        if guest_must_start {
            self.start_party_media();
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
        self.with_party(|p| {
            if p.needs_initial_sync {
                p.needs_initial_sync = false;
                initial_sync = true;
            }
            if p.is_host()
                && p.last_heartbeat
                    .is_none_or(|at| at.elapsed() >= HEARTBEAT_EVERY)
            {
                p.last_heartbeat = Some(Instant::now());
                out.push(ClientEvent::Heartbeat {
                    position_secs: state.time_pos,
                    playing: !state.paused,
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
        if initial_sync {
            self.apply_party_position();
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

    /// Shares a local play/pause (after the toggle) or seek with the room.
    pub(super) fn party_after_local(self: &Arc<Self>, event: ClientEvent) {
        if self.with_party(|_| ()).is_none() || !self.playing_party_media() {
            return;
        }
        match &event {
            ClientEvent::Play { position_secs } => {
                self.with_party(|p| p.anchor(true, *position_secs));
            }
            ClientEvent::Pause { position_secs } => {
                self.with_party(|p| p.anchor(false, *position_secs));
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
        self.realtime_send(ClientEvent::RoomCreate {
            media,
            control: ControlMode::HostOnly,
            auto_pause_on_buffering: true,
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

    pub(super) fn clear_party(self: &Arc<Self>) {
        self.party.lock().unwrap_or_else(|e| e.into_inner()).take();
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
        let status = self
            .with_party(|p| {
                let n = p.room.participants.len();
                let role = if p.is_host() { " · tu es l'hôte" } else { "" };
                format!(
                    "Séance {} · {n} participant{}{role}",
                    p.room.code,
                    if n > 1 { "s" } else { "" }
                )
            })
            .unwrap_or_default();
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_party_status(status.into());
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
            last_heartbeat: None,
            last_buffering: false,
            needs_initial_sync: false,
        }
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
    fn only_host_controls_in_host_only_mode() {
        assert!(party(1, 1, ControlMode::HostOnly).can_control());
        assert!(!party(1, 2, ControlMode::HostOnly).can_control());
        assert!(party(1, 2, ControlMode::Everyone).can_control());
    }
}
