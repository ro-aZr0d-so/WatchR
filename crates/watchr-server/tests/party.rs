//! Watch party over `/ws`, two real WebSocket clients.

mod common;

use common::*;
use serde_json::json;

#[tokio::test]
async fn two_friends_watch_together() {
    let p = pair(true).await;
    let (admin_id, neo_id) = (p.admin_id, p.neo_id);
    let mut host = ws_connect(p.addr, &p.admin_token).await;
    let mut guest = ws_connect(p.addr, &p.neo_token).await;

    ws_send(
        &mut host,
        json!({"type": "room:create", "data": {"media": {
            "media_id": "tt0133093", "media_type": "movie", "name": "The Matrix",
            "stream_hint": {"info_hash": "abc123", "duration_secs": 8160.0}
        }}}),
    )
    .await;
    let state = expect(&mut host, "room:state").await;
    let code = state["code"].as_str().unwrap().to_string();
    assert_eq!(state["host_id"], admin_id);
    assert_eq!(state["control"], "host_only");
    assert_eq!(state["participants"].as_array().unwrap().len(), 1);

    ws_send(
        &mut host,
        json!({"type": "room:invite", "data": {"user_id": neo_id}}),
    )
    .await;
    let invite = expect(&mut guest, "notify:party_invite").await;
    assert_eq!(invite["code"], code.as_str());
    assert_eq!(invite["media"]["stream_hint"]["info_hash"], "abc123");

    ws_send(
        &mut guest,
        json!({"type": "room:join", "data": {"code": code.to_lowercase()}}),
    )
    .await;
    let joined = expect(&mut guest, "room:state").await;
    assert_eq!(joined["participants"].as_array().unwrap().len(), 2);
    expect_where(&mut host, "room:state", |s| {
        s["participants"].as_array().unwrap().len() == 2
    })
    .await;

    ws_send(
        &mut host,
        json!({"type": "player:play", "data": {"position_secs": 10.0}}),
    )
    .await;
    let play = expect(&mut guest, "player:play").await;
    assert_eq!(play["by"], admin_id);
    assert_eq!(play["position_secs"], 10.0);

    ws_send(
        &mut guest,
        json!({"type": "player:seek", "data": {"position_secs": 50.0}}),
    )
    .await;
    assert_eq!(expect(&mut guest, "error").await["code"], "forbidden");

    ws_send(
        &mut guest,
        json!({"type": "player:buffering", "data": {"buffering": true}}),
    )
    .await;
    expect_where(&mut host, "player:pause", |d| d["by"].is_null()).await;
    ws_send(
        &mut guest,
        json!({"type": "player:buffering", "data": {"buffering": false}}),
    )
    .await;
    expect_where(&mut host, "player:play", |d| d["by"].is_null()).await;

    ws_send(
        &mut guest,
        json!({"type": "player:heartbeat", "data": {"position_secs": 500.0, "playing": true}}),
    )
    .await;
    let sync = expect(&mut guest, "player:sync").await;
    assert!(sync["position_secs"].as_f64().unwrap() < 20.0);
    assert_eq!(sync["playing"], true);

    ws_send(
        &mut guest,
        json!({"type": "room:chat", "data": {"text": "  salut  "}}),
    )
    .await;
    let chat = expect(&mut host, "room:chat").await;
    assert_eq!(
        (chat["text"].as_str(), chat["username"].as_str()),
        (Some("salut"), Some("Neo"))
    );

    ws_send(
        &mut guest,
        json!({"type": "sys:ping", "data": {"client_ts_ms": 42}}),
    )
    .await;
    assert_eq!(expect(&mut guest, "sys:pong").await["client_ts_ms"], 42);

    // The host's socket drops: Neo becomes host.
    drop(host);
    expect_where(&mut guest, "room:state", |s| s["host_id"] == neo_id).await;
}

#[tokio::test]
async fn strangers_cannot_be_invited_and_bad_rooms_are_reported() {
    let p = pair(false).await;
    let mut host = ws_connect(p.addr, &p.admin_token).await;

    ws_send(
        &mut host,
        json!({"type": "room:invite", "data": {"user_id": p.neo_id}}),
    )
    .await;
    assert_eq!(expect(&mut host, "error").await["code"], "not_in_room");

    ws_send(&mut host, json!({"type": "room:create", "data": {"media": {"media_id": "tt1", "media_type": "movie"}}})).await;
    expect(&mut host, "room:state").await;
    ws_send(
        &mut host,
        json!({"type": "room:invite", "data": {"user_id": p.neo_id}}),
    )
    .await;
    assert_eq!(expect(&mut host, "error").await["code"], "forbidden");

    ws_send(
        &mut host,
        json!({"type": "room:join", "data": {"code": "ZZZZZZ"}}),
    )
    .await;
    assert_eq!(expect(&mut host, "error").await["code"], "room_not_found");
    ws_send(&mut host, json!({"type": "nope"})).await;
    assert_eq!(expect(&mut host, "error").await["code"], "bad_message");
}

#[tokio::test]
async fn room_created_mid_playback_preserves_host_position_and_playing_state() {
    let p = pair(true).await;
    let mut host = ws_connect(p.addr, &p.admin_token).await;
    let mut guest = ws_connect(p.addr, &p.neo_token).await;

    ws_send(
        &mut host,
        json!({"type": "room:create", "data": {
            "media": {"media_id": "tt0133093", "media_type": "movie", "name": "The Matrix"},
            "position_secs": 1500.0,
            "playing": true
        }}),
    )
    .await;
    let state = expect(&mut host, "room:state").await;
    let code = state["code"].as_str().unwrap().to_string();
    assert_eq!(state["playing"], true);
    assert!(state["position_secs"].as_f64().unwrap() >= 1500.0);

    ws_send(
        &mut guest,
        json!({"type": "room:join", "data": {"code": code}}),
    )
    .await;
    let joined = expect(&mut guest, "room:state").await;
    assert_eq!(joined["playing"], true);
    assert!(joined["position_secs"].as_f64().unwrap() >= 1500.0);
}

#[tokio::test]
async fn joining_empty_room_transfers_host_and_ws_presence_is_throttled() {
    let p = pair(true).await;
    let mut host = ws_connect(p.addr, &p.admin_token).await;
    ws_send(
        &mut host,
        json!({"type": "room:create", "data": {"media": {"media_id": "tt1", "media_type": "movie"}}}),
    )
    .await;
    let code = expect(&mut host, "room:state").await["code"]
        .as_str()
        .unwrap()
        .to_string();

    // Host disconnects alone: room stays alive for TTL, then Neo joins and becomes host.
    drop(host);
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    let mut guest = ws_connect(p.addr, &p.neo_token).await;
    ws_send(
        &mut guest,
        json!({"type": "room:join", "data": {"code": code}}),
    )
    .await;
    let joined = expect(&mut guest, "room:state").await;
    assert_eq!(joined["host_id"], p.neo_id);

    for _ in 0..8 {
        ws_send(
            &mut guest,
            json!({"type": "presence:invisible", "data": {"invisible": true}}),
        )
        .await;
    }
    let err = expect(&mut guest, "error").await;
    assert_eq!(err["code"], "rate_limited");
}

#[tokio::test]
async fn strangers_cannot_join_room_without_friendship_or_invite() {
    let p = pair(false).await;
    let mut host = ws_connect(p.addr, &p.admin_token).await;
    let mut stranger = ws_connect(p.addr, &p.neo_token).await;

    ws_send(
        &mut host,
        json!({"type": "room:create", "data": {"media": {"media_id": "tt1", "media_type": "movie"}}}),
    )
    .await;
    let code = expect(&mut host, "room:state").await["code"]
        .as_str()
        .unwrap()
        .to_string();

    ws_send(
        &mut stranger,
        json!({"type": "room:join", "data": {"code": code}}),
    )
    .await;
    assert_eq!(expect(&mut stranger, "error").await["code"], "forbidden");
}
