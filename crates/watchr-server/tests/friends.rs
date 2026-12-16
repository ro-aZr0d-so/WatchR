//! Friend requests over REST, presence and notifications over `/ws`.

mod common;

use axum::http::{Method, StatusCode};
use common::*;
use serde_json::{Value, json};

async fn request(p: &Pair, token: &str, body: Value) -> (StatusCode, Value) {
    call(
        &p.app,
        Method::POST,
        "/api/friends/request",
        Some(token),
        Some(body),
    )
    .await
}

async fn list(p: &Pair, token: &str) -> Value {
    call(&p.app, Method::GET, "/api/friends", Some(token), None)
        .await
        .1
}

#[tokio::test]
async fn requests_presence_activity_invisibility_and_blocking() {
    let p = pair(false).await;
    let neo_code = me(&p.app, &p.neo_token).await["friend_code"]
        .as_str()
        .unwrap()
        .to_string();
    let mut neo_ws = ws_connect(p.addr, &p.neo_token).await;
    let mut admin_ws = ws_connect(p.addr, &p.admin_token).await;

    let (status, friend) = request(
        &p,
        &p.admin_token,
        json!({"friend_code": neo_code.to_lowercase()}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{friend}");
    assert_eq!(friend["status"], "pending_outgoing");
    assert_eq!(friend["online"], false, "no presence before acceptance");
    let note = expect(&mut neo_ws, "notify:friend_request").await;
    assert_eq!(note["username"], "Morpheus");

    assert_eq!(
        request(&p, &p.admin_token, json!({"username": "Neo"}))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(&p, &p.admin_token, json!({"username": "Morpheus"}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(&p, &p.admin_token, json!({"username": "Smith"}))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&p, &p.admin_token, json!({})).await.0,
        StatusCode::BAD_REQUEST
    );

    assert_eq!(
        list(&p, &p.neo_token).await[0]["status"],
        "pending_incoming"
    );

    let accept = format!("/api/friends/{}/accept", p.admin_id);
    let (status, friend) = call(&p.app, Method::POST, &accept, Some(&p.neo_token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(friend["status"], "accepted");
    assert_eq!(friend["online"], true);
    expect(&mut admin_ws, "notify:friend_accepted").await;
    let neo_id = p.neo_id;
    expect_where(&mut admin_ws, "presence:update", |d| {
        d["user_id"] == neo_id && d["online"] == true
    })
    .await;

    ws_send(
        &mut neo_ws,
        json!({"type": "presence:set", "data": {"activity": {
            "media_id": "tt0903747", "media_type": "series", "season": 1, "episode": 2, "name": "Breaking Bad"
        }}}),
    )
    .await;
    expect_where(&mut admin_ws, "presence:update", |d| {
        d["activity"]["episode"] == 2
    })
    .await;
    let friends = list(&p, &p.admin_token).await;
    assert_eq!(friends[0]["online"], true);
    assert_eq!(friends[0]["activity"]["name"], "Breaking Bad");

    ws_send(
        &mut neo_ws,
        json!({"type": "presence:invisible", "data": {"invisible": true}}),
    )
    .await;
    expect_where(&mut admin_ws, "presence:update", |d| {
        d["user_id"] == neo_id && d["online"] == false
    })
    .await;
    let friends = list(&p, &p.admin_token).await;
    assert_eq!(friends[0]["online"], false);
    assert!(friends[0]["activity"].is_null());

    // Neo blocks Morpheus: Morpheus no longer sees Neo and cannot lift the block.
    let block = format!("/api/friends/{}/block", p.admin_id);
    let status = call(&p.app, Method::POST, &block, Some(&p.neo_token), None)
        .await
        .0;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        list(&p, &p.admin_token)
            .await
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(list(&p, &p.neo_token).await[0]["status"], "blocked");
    assert_eq!(
        request(&p, &p.admin_token, json!({"username": "Neo"}))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let remove_neo = format!("/api/friends/{neo_id}");
    let status = call(
        &p.app,
        Method::DELETE,
        &remove_neo,
        Some(&p.admin_token),
        None,
    )
    .await
    .0;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Counter-blocking must not overwrite or remove Neo's block.
    let status = call(
        &p.app,
        Method::POST,
        &format!("/api/friends/{neo_id}/block"),
        Some(&p.admin_token),
        None,
    )
    .await
    .0;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(list(&p, &p.neo_token).await[0]["status"], "blocked");
    assert_eq!(
        call(
            &p.app,
            Method::DELETE,
            &remove_neo,
            Some(&p.admin_token),
            None,
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&p, &p.admin_token, json!({"username": "Neo"}))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let remove_admin = format!("/api/friends/{}", p.admin_id);
    let status = call(
        &p.app,
        Method::DELETE,
        &remove_admin,
        Some(&p.neo_token),
        None,
    )
    .await
    .0;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn mutual_requests_become_friends_and_ws_requires_auth() {
    let p = pair(false).await;
    assert_eq!(
        request(&p, &p.admin_token, json!({"username": "Neo"}))
            .await
            .0,
        StatusCode::CREATED
    );
    let (status, friend) = request(&p, &p.neo_token, json!({"username": "Morpheus"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(friend["status"], "accepted");

    use futures_util::StreamExt;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", p.addr))
        .await
        .unwrap();
    ws_send(
        &mut ws,
        json!({"type": "auth", "data": {"access_token": "forged"}}),
    )
    .await;
    assert_eq!(expect(&mut ws, "error").await["code"], "unauthorized");
    let closed = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            match ws.next().await {
                None | Some(Err(_)) => return,
                Some(Ok(msg)) if msg.is_close() => return,
                Some(Ok(_)) => {}
            }
        }
    })
    .await;
    assert!(closed.is_ok(), "server closes unauthenticated sockets");
}
