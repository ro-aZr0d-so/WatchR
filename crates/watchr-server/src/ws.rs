//! `/ws`: one socket per client for presence, notifications and watch parties.

use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use watchr_shared::friends::Activity;
use watchr_shared::ws::{ClientEvent, ServerEvent};

use crate::AppState;
use crate::auth::AuthUser;
use crate::friends::{are_friends, broadcast_presence};
use crate::hub::channel;
use crate::party::{Caller, ConnId, Outbox, PartyError};
use crate::util::{now_ms, room_code};

const AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_MESSAGE_BYTES: usize = 16 * 1024;

pub async fn upgrade(ws: WebSocketUpgrade, State(state): State<AppState>) -> Response {
    ws.max_message_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| session(socket, state))
}

struct Session {
    conn: ConnId,
    user_id: i64,
    username: String,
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
    let Some(conn) = state.hub.register(user.id, tx) else {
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
    };
    if send(&mut socket, &ServerEvent::AuthOk { user_id: user.id })
        .await
        .is_ok()
    {
        if state.hub.connection_count(user.id) == 1 {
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
    loop {
        tokio::select! {
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => match serde_json::from_str::<ClientEvent>(text.as_str()) {
                    Ok(event) => handle(state, me, event).await,
                    Err(_) => state.hub.send_to_conn(me.conn, error("bad_message", "unknown or malformed event")),
                },
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                Some(Ok(_)) => {}
            },
            outgoing = rx.recv() => match outgoing {
                Some(event) => if send(socket, &event).await.is_err() { return },
                None => return,
            },
        }
    }
}

/// The first message must be `auth` with a valid access token.
/// shortcut: the session outlives the access token's expiry; re-check on a timer if sessions must end at logout.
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
                        now,
                    )
                });
                if !matches!(result, Err(PartyError("code_collision", _))) {
                    break;
                }
            }
            result
        }
        ClientEvent::RoomJoin { code } => hub.with_rooms(|r| r.join(&c, &code, now)),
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
