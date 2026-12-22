//! Live link to watchr-server: friends list, presence and notifications.
//! One WebSocket task per connected session, restarted with backoff.

use super::AppController;
use crate::core::store::scrub_secrets_from_text;
use crate::core::watchr_server::{ws_url, ApiError, ServerApi};
use crate::ui_bridge::formatters::friend_to_ui;
use futures_util::{SinkExt, StreamExt};
use slint::{ModelRc, VecModel};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use watchr_shared::friends::{Activity, FriendRequest, FriendStatus};
use watchr_shared::ws::{ClientEvent, ServerEvent};
use watchr_shared::PatchMeRequest;

const PING_EVERY: Duration = Duration::from_secs(30);
/// No message (pong included) for this long: the link is dead even if TCP has not noticed.
const IDLE_LIMIT: Duration = Duration::from_secs(75);
const MIN_BACKOFF: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// A session that lasted this long was healthy: the next reconnect starts fast again.
const STABLE_SESSION: Duration = Duration::from_secs(60);

/// Drops what was queued while offline: replayed after a reconnect, an old
/// seek or pause would rewind or stop the whole watch party.
fn drain_stale(rx: &mut mpsc::Receiver<ClientEvent>) -> usize {
    std::iter::from_fn(|| rx.try_recv().ok()).count()
}

/// The room we think we are in no longer exists (server restart, expiry).
fn party_gone(code: &str) -> bool {
    matches!(code, "room_not_found" | "not_in_room")
}

/// French text for a realtime error code; the server's own message is English.
fn ws_error_text(code: &str) -> &'static str {
    match code {
        "room_not_found" | "not_in_room" => "La séance n'existe plus.",
        "room_full" => "Cette séance est complète.",
        "forbidden" => "Seul l'hôte peut faire cela dans cette séance.",
        "rate_limited" => "Trop de messages envoyés, ralentis un peu.",
        "too_many_connections" => "Trop de sessions ouvertes sur ce compte.",
        "bad_request" | "bad_message" => "Action refusée par le serveur WatchR.",
        _ => "Erreur du serveur WatchR.",
    }
}

enum LinkEnd {
    /// The session was closed on purpose: stop for good.
    Stopped,
    /// The access token was refused: refresh it, then reconnect.
    Unauthorized,
    Lost,
}

fn unauthorized_retry_delay(streak: u32, backoff: Duration) -> Option<Duration> {
    (streak > 1).then_some(backoff)
}

impl AppController {
    pub(super) fn start_realtime(self: &Arc<Self>) {
        let gen = self.realtime_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let (tx, rx) = mpsc::channel(128);
        *self.realtime_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        let ctrl = Arc::clone(self);
        self.rt
            .spawn(async move { ctrl.realtime_loop(gen, rx).await });
        self.refresh_friends();
    }

    pub(super) fn stop_realtime(self: &Arc<Self>) {
        self.realtime_gen.fetch_add(1, Ordering::AcqRel);
        self.realtime_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.friends
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.show_friends();
        self.clear_party();
    }

    /// Sends over an active P2P Watch Party session if present, else over `watchr-server`.
    /// Queued while offline is not kept: the full state is resent on reconnect.
    pub(super) fn realtime_send(&self, event: ClientEvent) {
        if let Some(tx) = self
            .p2p_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let _ = tx.try_send(event);
            return;
        }
        if let Some(tx) = self
            .realtime_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let _ = tx.try_send(event);
        }
    }

    pub(super) fn set_activity(&self, activity: Option<Activity>) {
        *self
            .current_activity
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = activity.clone();
        let playing = activity.is_some();
        self.realtime_send(ClientEvent::PresenceSet { activity });
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_party_can_invite(playing);
            }
        });
    }

    async fn realtime_loop(self: &Arc<Self>, gen: u64, mut rx: mpsc::Receiver<ClientEvent>) {
        let mut backoff = MIN_BACKOFF;
        let mut unauth_streak: u32 = 0;
        while self.realtime_gen.load(Ordering::Acquire) == gen {
            let session = self.server_session();
            let Some(url) = ws_url(&session.url).filter(|_| session.is_connected()) else {
                return;
            };
            let started = std::time::Instant::now();
            let end = self
                .realtime_session(&url, session.access_token, &mut rx)
                .await;
            if started.elapsed() >= STABLE_SESSION {
                backoff = MIN_BACKOFF;
                unauth_streak = 0;
            }
            match end {
                LinkEnd::Stopped => return,
                LinkEnd::Unauthorized => {
                    unauth_streak = unauth_streak.saturating_add(1);
                    let Ok(api) = ServerApi::new(&session.url) else {
                        return;
                    };
                    let mut session = self.server_session();
                    if self
                        .refresh_server_session(&api, &mut session)
                        .await
                        .is_err()
                    {
                        return;
                    }
                    if unauthorized_retry_delay(unauth_streak, backoff).is_none() {
                        continue;
                    }
                }
                LinkEnd::Lost => {
                    unauth_streak = 0;
                }
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(MAX_BACKOFF);
            if self.realtime_gen.load(Ordering::Acquire) == gen {
                self.refresh_friends();
            }
        }
    }

    async fn realtime_session(
        self: &Arc<Self>,
        url: &str,
        token: String,
        rx: &mut mpsc::Receiver<ClientEvent>,
    ) -> LinkEnd {
        let connect = tokio::time::timeout(
            Duration::from_secs(15),
            tokio_tungstenite::connect_async(url),
        );
        let Ok(Ok((mut ws, _))) = connect.await else {
            return LinkEnd::Lost;
        };
        let dropped = drain_stale(rx);
        if dropped > 0 {
            tracing::debug!(target: "watchr::server", dropped, "Événements hors ligne ignorés");
        }
        let mut hello = vec![ClientEvent::Auth {
            access_token: token,
        }];
        let session = self.server_session();
        if session.invisible {
            hello.push(ClientEvent::PresenceInvisible { invisible: true });
        }
        let activity = self
            .current_activity
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if activity.is_some() {
            hello.push(ClientEvent::PresenceSet { activity });
        }
        hello.extend(self.party_resume_events());
        for event in hello {
            if send_event(&mut ws, &event).await.is_err() {
                return LinkEnd::Lost;
            }
        }

        let mut ping = tokio::time::interval(PING_EVERY);
        ping.tick().await;
        let mut last_seen = std::time::Instant::now();
        loop {
            tokio::select! {
                incoming = ws.next() => {
                    last_seen = std::time::Instant::now();
                    let text = match incoming {
                        Some(Ok(Message::Text(text))) => text,
                        Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return LinkEnd::Lost,
                        Some(Ok(_)) => continue,
                    };
                    match serde_json::from_str::<ServerEvent>(text.as_str()) {
                        Ok(ServerEvent::Error { code, .. }) if code == "unauthorized" => {
                            return LinkEnd::Unauthorized;
                        }
                        Ok(event) => self.on_server_event(event),
                        Err(err) => tracing::debug!(target: "watchr::server", %err, "Message WebSocket ignoré"),
                    }
                }
                outgoing = rx.recv() => {
                    let Some(event) = outgoing else {
                        let _ = ws.close(None).await;
                        return LinkEnd::Stopped;
                    };
                    if send_event(&mut ws, &event).await.is_err() {
                        return LinkEnd::Lost;
                    }
                }
                _ = ping.tick() => {
                    if last_seen.elapsed() > IDLE_LIMIT {
                        tracing::info!(target: "watchr::server", "Lien temps réel muet, reconnexion");
                        return LinkEnd::Lost;
                    }
                    let event = ClientEvent::Ping { client_ts_ms: chrono::Utc::now().timestamp_millis() };
                    if send_event(&mut ws, &event).await.is_err() {
                        return LinkEnd::Lost;
                    }
                }
            }
        }
    }

    fn on_server_event(self: &Arc<Self>, event: ServerEvent) {
        match event {
            ServerEvent::Presence {
                user_id,
                online,
                activity,
            } => {
                let mut friends = self.friends.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(friend) = friends.iter_mut().find(|f| f.user_id == user_id) {
                    friend.online = online;
                    friend.activity = activity;
                }
                drop(friends);
                self.show_friends();
            }
            ServerEvent::FriendRequest { username, .. } => {
                self.show_toast(format!("{username} veut t'ajouter en ami."));
                self.notify_desktop(
                    "Demande d'ami",
                    &format!("{username} veut t'ajouter en ami."),
                );
                self.refresh_friends();
            }
            ServerEvent::FriendAccepted { username, .. } => {
                self.show_toast(format!("{username} a accepté ta demande d'ami."));
                self.refresh_friends();
            }
            ServerEvent::Recommendation(rec) => {
                self.show_toast(format!(
                    "{} te recommande {}.",
                    rec.from_username, rec.title
                ));
                let ctrl = Arc::clone(self);
                self.rt
                    .spawn(async move { ctrl.refresh_recommendations().await });
            }
            ServerEvent::AddonsUpdated { .. } => {
                let ctrl = Arc::clone(self);
                self.rt
                    .spawn(async move { ctrl.pull_shared_addons().await });
            }
            ServerEvent::Error { code, message } => {
                tracing::debug!(target: "watchr::server", %code, %message, "Erreur temps réel");
                *self
                    .party_pending_invite
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
                if party_gone(&code) && self.party_active() {
                    self.clear_party();
                } else if party_gone(&code) {
                    return;
                }
                self.show_toast(ws_error_text(&code));
            }
            ServerEvent::AuthOk { .. } | ServerEvent::Pong { .. } => {}
            party => self.on_party_event(party),
        }
    }

    pub(super) fn refresh_friends(self: &Arc<Self>) {
        self.refresh_social();
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            match ctrl.friends_call(|api, token| async move { api.friends(token).await }).await {
                Ok(list) => {
                    *ctrl.friends.lock().unwrap_or_else(|e| e.into_inner()) = list;
                    ctrl.show_friends();
                }
                Err(err) => tracing::warn!(target: "watchr::server", error = %err, "Liste d'amis indisponible"),
            }
        });
    }

    /// Runs an authenticated friends call, then reloads the list.
    pub(super) fn friend_action<T, F, Fut>(self: &Arc<Self>, done: &'static str, call: F)
    where
        T: Send + 'static,
        F: Fn(ServerApi, String) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<T, ApiError>> + Send,
    {
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            match ctrl.friends_call(call).await {
                Ok(_) => {
                    if !done.is_empty() {
                        ctrl.show_toast(done);
                    }
                    ctrl.refresh_friends();
                }
                Err(err) => ctrl.show_toast(scrub_secrets_from_text(&err, "")),
            }
        });
    }

    pub(super) async fn friends_call<T, F, Fut>(self: &Arc<Self>, call: F) -> Result<T, String>
    where
        F: Fn(ServerApi, String) -> Fut,
        Fut: std::future::Future<Output = Result<T, ApiError>>,
    {
        let mut session = self.server_session();
        if !session.is_connected() {
            return Err("Connecte-toi d'abord à un serveur WatchR.".into());
        }
        let api = ServerApi::new(&session.url)?;
        let base = api.clone();
        self.authed(&base, &mut session, |token| call(api.clone(), token))
            .await
    }

    pub(super) fn add_friend(self: &Arc<Self>, input: String) {
        let input = input.trim().to_string();
        if input.is_empty() {
            return;
        }
        let is_code = input.contains('#') || input.to_ascii_uppercase().starts_with("WR-");
        let body = if is_code {
            FriendRequest {
                username: None,
                friend_code: Some(input),
            }
        } else {
            FriendRequest {
                username: Some(input),
                friend_code: None,
            }
        };
        self.friend_action("Demande d'ami envoyée.", move |api, token| {
            let body = body.clone();
            async move { api.friend_request(token, &body).await }
        });
    }

    pub(super) fn set_invisible(self: &Arc<Self>, invisible: bool) {
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            ctrl.update_server_session(move |s| s.invisible = invisible)
                .await;
            let body = PatchMeRequest {
                invisible: Some(invisible),
                ..PatchMeRequest::default()
            };
            let saved = ctrl
                .friends_call(move |api, token| {
                    let body = body.clone();
                    async move { api.patch_me(token, &body).await }
                })
                .await;
            if let Err(err) = saved {
                ctrl.show_toast(scrub_secrets_from_text(&err, ""));
            }
            ctrl.show_friends();
        });
    }

    pub(super) fn show_friends(self: &Arc<Self>) {
        let mut friends = self
            .friends
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        friends.sort_by_key(|f| {
            (
                f.status != FriendStatus::PendingIncoming,
                !f.online,
                f.username.to_lowercase(),
            )
        });
        let session = self.server_session();
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let items: Vec<_> = friends
                .iter()
                .filter(|f| f.status != FriendStatus::Blocked)
                .map(friend_to_ui)
                .collect();
            ui.set_friends(ModelRc::from(Rc::new(VecModel::from(items))));
            let accepted = friends
                .iter()
                .filter(|f| f.status == FriendStatus::Accepted)
                .count();
            ui.set_friends_count(i32::try_from(accepted).unwrap_or(i32::MAX));
            let accepted_items: Vec<_> = friends
                .iter()
                .filter(|f| f.status == FriendStatus::Accepted)
                .map(friend_to_ui)
                .collect();
            ui.set_accepted_friends(ModelRc::from(Rc::new(VecModel::from(accepted_items))));
            ui.set_server_invisible(session.invisible);
        });
    }
}

async fn send_event<S>(ws: &mut S, event: &ClientEvent) -> Result<(), ()>
where
    S: futures_util::Sink<Message> + Unpin,
{
    let text = serde_json::to_string(event).map_err(drop)?;
    ws.send(Message::Text(text.into())).await.map_err(drop)
}

pub(super) fn activity_of(session: &super::ActiveMediaSession) -> Activity {
    Activity {
        media_id: session.media_id.clone(),
        media_type: session.media_type.clone(),
        season: session.season,
        episode: session.episode,
        name: session.name.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_queue_is_dropped_before_reconnecting() {
        let (tx, mut rx) = mpsc::channel(16);
        for p in [1.0, 2.0, 3.0] {
            tx.try_send(ClientEvent::Seek { position_secs: p }).unwrap();
        }
        assert_eq!(drain_stale(&mut rx), 3);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn room_errors_end_the_party_in_french() {
        assert!(party_gone("room_not_found") && party_gone("not_in_room"));
        assert!(!party_gone("room_full"));
        assert_eq!(ws_error_text("not_in_room"), "La séance n'existe plus.");
        assert!(!ws_error_text("whatever").is_empty());
    }

    #[test]
    fn repeated_unauthorized_triggers_backoff() {
        let b = Duration::from_secs(2);
        assert_eq!(unauthorized_retry_delay(1, b), None);
        assert_eq!(unauthorized_retry_delay(2, b), Some(b));
    }
}
