//! `/ws`: one socket per client for presence, notifications and watch parties.

use std::time::{Duration, Instant};

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{Extensions, HeaderMap};
use axum::response::{IntoResponse, Response};
use watchr_shared::friends::Activity;
use watchr_shared::ws::{ClientEvent, ServerEvent};

use crate::AppState;
use crate::auth::AuthUser;
use crate::friends::{are_friends, broadcast_presence};
use crate::hub::channel;
use crate::party::{Caller, ConnId, Outbox, PartyError};
use crate::rate_limit::client_rate_key;
use crate::util::{now_ms, room_code};

const AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_MESSAGE_BYTES: usize = 16 * 1024;
/// A socket silent this long (no message, no pong) is a dead link: a sleeping
/// laptop or a dropped Wi-Fi would otherwise stay in its room for many minutes.
#[cfg(not(test))]
const PING_EVERY: Duration = Duration::from_secs(30);
#[cfg(not(test))]
const IDLE_LIMIT: Duration = Duration::from_secs(75);
#[cfg(test)]
const PING_EVERY: Duration = Duration::from_millis(200);
#[cfg(test)]
const IDLE_LIMIT: Duration = Duration::from_millis(600);
/// Chat messages and reactions a connection may send per second; the rest are
/// refused so a flood cannot fill the other members' queues and drop their
/// play/pause events.
const CHATTY_PER_SEC: u32 = 5;
const ROOM_OPS_WINDOW: Duration = Duration::from_secs(10);
const ROOM_OPS_PER_WINDOW: u32 = 10;
const PRESENCE_WINDOW: Duration = Duration::from_secs(10);
const PRESENCE_PER_WINDOW: u32 = 5;
const BUFFERING_WINDOW: Duration = Duration::from_secs(10);
const BUFFERING_PER_WINDOW: u32 = 10;

pub async fn upgrade(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    ext: Extensions,
    headers: HeaderMap,
) -> Response {
    if let Err(err) = state
        .ws_limiter
        .check(client_rate_key(&ext, &headers, state.cfg.trust_proxy))
    {
        return err.into_response();
    }
    ws.max_message_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| session(socket, state))
}

struct Session {
    conn: ConnId,
    user_id: i64,
    username: String,
    token_exp: u64,
}

async fn session(mut socket: WebSocket, state: AppState) {
    let Some(user) = authenticate(&mut socket, &state).await else {
        let _ = send(
            &mut socket,
            &error("unauthorized", "send a valid auth message first"),
        )
        .await;
        return;
    };
    let username: Option<String> = sqlx::query_scalar("SELECT username FROM users WHERE id = ?1")
        .bind(user.id)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten();
    let Some(username) = username else { return };

    let (tx, mut rx) = channel();
    let Some((conn, is_first_conn)) = state.hub.register(user.id, tx) else {
        let _ = send(
            &mut socket,
            &error("too_many_connections", "too many open sessions"),
        )
        .await;
        return;
    };
    let me = Session {
        conn,
        user_id: user.id,
        username,
        token_exp: user.exp,
    };
    if send(&mut socket, &ServerEvent::AuthOk { user_id: user.id })
        .await
        .is_ok()
    {
        if is_first_conn {
            broadcast_presence(&state, user.id).await;
        }
        run(&mut socket, &mut rx, &state, &me).await;
    }

    let outbox = state.hub.with_rooms(|rooms| rooms.leave(conn, now_ms()));
    state.hub.deliver(outbox);
    if !state.hub.unregister(conn) {
        broadcast_presence(&state, user.id).await;
    }
}

async fn run(socket: &mut WebSocket, rx: &mut crate::hub::EventRx, state: &AppState, me: &Session) {
    let mut last_seen = Instant::now();
    let mut ping = tokio::time::interval(PING_EVERY);
    ping.tick().await;
    let mut chatty = FixedThrottle::new(Duration::from_secs(1), CHATTY_PER_SEC);
    let mut room_ops = FixedThrottle::new(ROOM_OPS_WINDOW, ROOM_OPS_PER_WINDOW);
    let mut presence_ops = FixedThrottle::new(PRESENCE_WINDOW, PRESENCE_PER_WINDOW);
    let mut buffering_ops = FixedThrottle::new(BUFFERING_WINDOW, BUFFERING_PER_WINDOW);
    loop {
        tokio::select! {
            incoming = socket.recv() => {
                last_seen = Instant::now();
                match incoming {
                    Some(Ok(Message::Text(text))) => match serde_json::from_str::<ClientEvent>(text.as_str()) {
                        Ok(ClientEvent::Chat { .. } | ClientEvent::React { .. })
                            if !chatty.allow(Instant::now()) =>
                        {
                            state.hub.send_to_conn(me.conn, error("rate_limited", "too many messages, slow down"));
                        }
                        Ok(
                            ClientEvent::RoomCreate { .. }
                            | ClientEvent::RoomJoin { .. }
                            | ClientEvent::RoomInvite { .. },
                        ) if !room_ops.allow(Instant::now()) => {
                            state.hub.send_to_conn(me.conn, error("rate_limited", "too many room actions, slow down"));
                        }
                        Ok(
                            ClientEvent::PresenceInvisible { .. }
                            | ClientEvent::PresenceSet { .. },
                        ) if !presence_ops.allow(Instant::now()) => {
                            state.hub.send_to_conn(me.conn, error("rate_limited", "too many presence updates, slow down"));
                        }
                        Ok(ClientEvent::Buffering { .. })
                            if !buffering_ops.allow(Instant::now()) =>
                        {
                            state.hub.send_to_conn(me.conn, error("rate_limited", "too many buffering updates, slow down"));
                        }
                        Ok(event) => handle(state, me, event).await,
                        Err(_) => state.hub.send_to_conn(me.conn, error("bad_message", "unknown or malformed event")),
                    },
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                    Some(Ok(_)) => {}
                }
            },
            outgoing = rx.recv() => match outgoing {
                Some(event) => if send(socket, &event).await.is_err() { return },
                None => return,
            },
            _ = ping.tick() => {
                if last_seen.elapsed() > IDLE_LIMIT
                    || socket.send(Message::Ping(Vec::new().into())).await.is_err()
                {
                    return;
                }
                if (now_ms() / 1000) as u64 >= me.token_exp && !has_active_session(&state.db, me.user_id).await {
                    let _ = send(socket, &error("unauthorized", "session expired")).await;
                    return;
                }
            },
        }
    }
}

/// Fixed-window per-connection rate limiter.
struct FixedThrottle {
    period: Duration,
    limit: u32,
    window: Option<Instant>,
    count: u32,
}

impl FixedThrottle {
    fn new(period: Duration, limit: u32) -> Self {
        Self {
            period,
            limit,
            window: None,
            count: 0,
        }
    }

    fn allow(&mut self, now: Instant) -> bool {
        match self.window {
            Some(start) if now.duration_since(start) < self.period => {}
            _ => {
                self.window = Some(now);
                self.count = 0;
            }
        }
        self.count += 1;
        self.count <= self.limit
    }
}

/// The first message must be `auth` with a valid access token.
/// Once `token_exp` passes, the ping loop verifies an active session still exists in DB.
async fn authenticate(socket: &mut WebSocket, state: &AppState) -> Option<AuthUser> {
    let first = tokio::time::timeout(AUTH_TIMEOUT, socket.recv())
        .await
        .ok()??
        .ok()?;
    let Message::Text(text) = first else {
        return None;
    };
    match serde_json::from_str::<ClientEvent>(text.as_str()).ok()? {
        ClientEvent::Auth { access_token } => state.jwt.verify_access(access_token.trim()),
        _ => None,
    }
}

async fn has_active_session(pool: &sqlx::SqlitePool, user_id: i64) -> bool {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM refresh_tokens
         WHERE user_id = ?1 AND revoked_at IS NULL AND expires_at > ?2)",
    )
    .bind(user_id)
    .bind(now_ms())
    .fetch_one(pool)
    .await
    .unwrap_or(false)
}

async fn send(socket: &mut WebSocket, event: &ServerEvent) -> Result<(), axum::Error> {
    let json = serde_json::to_string(event).map_err(axum::Error::new)?;
    socket.send(Message::Text(json.into())).await
}

fn error(code: &str, message: &str) -> ServerEvent {
    ServerEvent::Error {
        code: code.into(),
        message: message.into(),
    }
}

async fn handle(state: &AppState, me: &Session, event: ClientEvent) {
    let hub = &state.hub;
    let now = now_ms();
    let c = Caller {
        conn: me.conn,
        user_id: me.user_id,
        username: &me.username,
    };
    let result: Result<Outbox, PartyError> = match event {
        ClientEvent::Auth { .. } => Err(PartyError("bad_message", "already authenticated")),
        ClientEvent::Ping { client_ts_ms } => Ok(vec![(
            me.conn,
            ServerEvent::Pong {
                client_ts_ms,
                server_ts_ms: now,
            },
        )]),
        ClientEvent::PresenceSet { activity } => {
            if activity.as_ref().is_some_and(|a| !activity_ok(a)) {
                Err(PartyError("bad_request", "activity: invalid media fields"))
            } else {
                hub.set_activity(me.user_id, activity);
                broadcast_presence(state, me.user_id).await;
                Ok(Vec::new())
            }
        }
        ClientEvent::PresenceInvisible { invisible } => {
            set_invisible(state, me.user_id, invisible).await
        }
        ClientEvent::RoomCreate {
            media,
            control,
            auto_pause_on_buffering,
            position_secs,
            playing,
        } => {
            let mut result = Err(PartyError("internal", "could not create the room"));
            for _ in 0..5 {
                let Ok(code) = room_code() else { break };
                result = hub.with_rooms(|r| {
                    r.create(
                        &c,
                        code,
                        media.clone(),
                        control,
                        auto_pause_on_buffering,
                        position_secs,
                        playing,
                        now,
                    )
                });
                if !matches!(result, Err(PartyError("code_collision", _))) {
                    break;
                }
            }
            result
        }
        ClientEvent::RoomJoin { code } => {
            if let Some((host_id, false)) = hub.with_rooms(|r| r.join_access(&code, me.user_id)) {
                match are_friends(&state.db, me.user_id, host_id).await {
                    Ok(true) => hub.with_rooms(|r| r.join(&c, &code, now)),
                    Ok(false) => Err(PartyError(
                        "forbidden",
                        "only friends or invited users can join this room",
                    )),
                    Err(err) => {
                        tracing::error!(error = %err, "room join friendship lookup failed");
                        Err(PartyError("internal", "could not verify room access"))
                    }
                }
            } else {
                hub.with_rooms(|r| r.join(&c, &code, now))
            }
        }
        ClientEvent::RoomLeave => Ok(hub.with_rooms(|r| r.leave(me.conn, now))),
        ClientEvent::RoomInvite { user_id } => invite(state, me, user_id).await,
        ClientEvent::RoomMedia { media } => hub.with_rooms(|r| r.set_media(&c, media, now)),
        ClientEvent::RoomControl {
            control,
            auto_pause_on_buffering,
        } => hub.with_rooms(|r| r.set_control(&c, control, auto_pause_on_buffering, now)),
        ClientEvent::Chat { text } => hub.with_rooms(|r| r.chat(&c, &text, now)),
        ClientEvent::React { emoji } => hub.with_rooms(|r| r.react(&c, &emoji)),
        ClientEvent::Play { position_secs } => hub.with_rooms(|r| r.play(&c, position_secs, now)),
        ClientEvent::Pause { position_secs } => hub.with_rooms(|r| r.pause(&c, position_secs, now)),
        ClientEvent::Seek { position_secs } => hub.with_rooms(|r| r.seek(&c, position_secs, now)),
        ClientEvent::Buffering { buffering } => hub.with_rooms(|r| r.buffering(&c, buffering, now)),
        ClientEvent::Heartbeat {
            position_secs,
            playing,
        } => hub.with_rooms(|r| r.heartbeat(&c, position_secs, playing, now)),
    };
    match result {
        Ok(outbox) => hub.deliver(outbox),
        Err(PartyError(code, message)) => hub.send_to_conn(me.conn, error(code, message)),
    }
}

fn activity_ok(a: &Activity) -> bool {
    let ok = |v: &str, max: usize| v.chars().count() <= max && !v.chars().any(char::is_control);
    !a.media_id.trim().is_empty()
        && ok(&a.media_id, 128)
        && !a.media_type.trim().is_empty()
        && ok(&a.media_type, 32)
        && ok(&a.name, 512)
}

async fn set_invisible(
    state: &AppState,
    user_id: i64,
    invisible: bool,
) -> Result<Outbox, PartyError> {
    sqlx::query("UPDATE users SET invisible = ?1 WHERE id = ?2")
        .bind(invisible)
        .bind(user_id)
        .execute(&state.db)
        .await
        .map_err(|err| {
            tracing::error!(error = %err, "invisible update failed");
            PartyError("internal", "could not update presence")
        })?;
    broadcast_presence(state, user_id).await;
    Ok(Vec::new())
}

async fn invite(state: &AppState, me: &Session, friend_id: i64) -> Result<Outbox, PartyError> {
    let (code, media) = state
        .hub
        .with_rooms(|r| r.room_of(me.conn))
        .ok_or(PartyError("not_in_room", "join a room first"))?;
    let friends = are_friends(&state.db, me.user_id, friend_id)
        .await
        .map_err(|err| {
            tracing::error!(error = %err, "friendship lookup failed");
            PartyError("internal", "could not send the invite")
        })?;
    if !friends {
        return Err(PartyError("forbidden", "you can only invite friends"));
    }
    state.hub.with_rooms(|r| r.mark_invited(me.conn, friend_id));
    // Kept so the friend still sees it after a restart or while offline.
    let stored = crate::social::NewRecommendation {
        media_id: media.media_id.clone(),
        media_type: media.media_type.clone(),
        title: media.name.clone(),
        poster: None,
        message: String::new(),
        party_code: Some(code.clone()),
    };
    if let Err(err) = crate::social::insert(&state.db, me.user_id, friend_id, stored).await {
        tracing::error!(error = %err, "storing the party invitation failed");
    }
    state.hub.send_to_user(
        friend_id,
        &ServerEvent::PartyInvite {
            from_user_id: me.user_id,
            from_username: me.username.clone(),
            code,
            media,
        },
    );
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as Msg;

    #[test]
    fn chat_is_throttled_per_second() {
        let mut t = FixedThrottle::new(Duration::from_secs(1), CHATTY_PER_SEC);
        let start = Instant::now();
        assert!((0..CHATTY_PER_SEC).all(|_| t.allow(start)));
        assert!(!t.allow(start));
        assert!(t.allow(start + Duration::from_millis(1001)));
    }

    #[test]
    fn room_ops_are_throttled_per_10_seconds() {
        let mut t = FixedThrottle::new(ROOM_OPS_WINDOW, ROOM_OPS_PER_WINDOW);
        let start = Instant::now();
        assert!((0..ROOM_OPS_PER_WINDOW).all(|_| t.allow(start)));
        assert!(!t.allow(start));
        assert!(t.allow(start + ROOM_OPS_WINDOW + Duration::from_millis(1)));
    }

    #[tokio::test]
    async fn silent_connections_are_dropped() {
        let pool = crate::db::connect_in_memory().await.unwrap();
        sqlx::query(
            "INSERT INTO users (id, username, friend_code, password_hash, role, created_at)
             VALUES (1, 'neo', 'WR-AAAAA', 'x', 'user', 0)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let secret = "s".repeat(32);
        let cfg =
            crate::Config::from_lookup(|k| (k == "WATCHR_JWT_SECRET").then(|| secret.clone()))
                .unwrap();
        let state = AppState::new(pool, cfg).unwrap();
        let token = state
            .jwt
            .issue_access(1, watchr_shared::Role::User, 60)
            .unwrap();
        let hub = state.hub.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, crate::app(state)).await.unwrap() });

        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
            .await
            .unwrap();
        let auth = serde_json::json!({"type": "auth", "data": {"access_token": token}});
        ws.send(Msg::Text(auth.to_string().into())).await.unwrap();
        assert!(matches!(ws.next().await, Some(Ok(Msg::Text(_)))));
        assert!(hub.is_online(1));

        // Not reading means not answering pings, like a frozen client.
        tokio::time::sleep(IDLE_LIMIT + PING_EVERY * 3).await;
        assert!(
            !hub.is_online(1),
            "the server must drop a silent connection"
        );
    }

    #[tokio::test]
    async fn expired_token_without_active_session_is_dropped_on_tick() {
        let pool = crate::db::connect_in_memory().await.unwrap();
        sqlx::query(
            "INSERT INTO users (id, username, friend_code, password_hash, role, created_at)
             VALUES (1, 'trinity', 'WR-BBBBB', 'x', 'user', 0)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let secret = "s".repeat(32);
        let cfg =
            crate::Config::from_lookup(|k| (k == "WATCHR_JWT_SECRET").then(|| secret.clone()))
                .unwrap();
        let state = AppState::new(pool, cfg).unwrap();
        let token = state
            .jwt
            .issue_access(1, watchr_shared::Role::User, 0)
            .unwrap();
        let hub = state.hub.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, crate::app(state)).await.unwrap() });

        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
            .await
            .unwrap();
        let auth = serde_json::json!({"type": "auth", "data": {"access_token": token}});
        ws.send(Msg::Text(auth.to_string().into())).await.unwrap();
        assert!(matches!(ws.next().await, Some(Ok(Msg::Text(_)))));
        assert!(hub.is_online(1));

        tokio::time::sleep(PING_EVERY * 2).await;
        assert!(
            !hub.is_online(1),
            "an expired token without an active refresh session must be disconnected"
        );
    }
}
