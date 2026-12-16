//! Social profile fields, `WR-` friend codes and recommendations.

mod common;

use axum::http::{Method, StatusCode};
use common::*;
use serde_json::json;

#[tokio::test]
async fn profile_fields_and_wr_friend_codes() {
    let p = pair(false).await;
    let neo = me(&p.app, &p.neo_token).await;
    let code = str_at(&neo, &["friend_code"]).to_string();
    assert!(code.starts_with("WR-") && code.len() == 8, "{code}");
    assert_eq!(neo["bio"], "");
    assert_eq!(neo["favorite_genres"], json!([]));

    let (status, body) = call(
        &p.app,
        Method::PATCH,
        "/api/me",
        Some(&p.neo_token),
        Some(json!({"bio": " Je suis l'élu ", "favorite_genres": ["Sci-Fi", "sci-fi", "Action"], "avatar_color": "#7c3aed"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["bio"], "Je suis l'élu");
    assert_eq!(body["favorite_genres"], json!(["Sci-Fi", "Action"]));
    assert_eq!(body["avatar_color"], "#7C3AED");

    let (status, _) = call(
        &p.app,
        Method::PATCH,
        "/api/me",
        Some(&p.neo_token),
        Some(json!({"avatar_color": "violet"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // The bare code, in lower case, finds Neo.
    let (status, friend) = call(
        &p.app,
        Method::POST,
        "/api/friends/request",
        Some(&p.admin_token),
        Some(json!({"friend_code": code[3..].to_lowercase()})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{friend}");
    assert_eq!(friend["avatar_color"], "#7C3AED");
}

#[tokio::test]
async fn recommendations_between_friends_and_party_invites() {
    let p = pair(true).await;
    let mut neo_ws = ws_connect(p.addr, &p.neo_token).await;
    let send = |body| {
        call(
            &p.app,
            Method::POST,
            "/api/recommendations",
            Some(&p.admin_token),
            Some(body),
        )
    };

    let (status, rec) = send(json!({
        "to_user_id": p.neo_id, "media_id": "tt0133093", "media_type": "movie",
        "title": "The Matrix", "poster": "https://img.example/m.jpg", "message": "À voir !"
    }))
    .await;
    assert_eq!(status, StatusCode::CREATED, "{rec}");
    assert_eq!(rec["from_username"], "Morpheus");
    let note = expect(&mut neo_ws, "notify:recommendation").await;
    assert_eq!(note["title"], "The Matrix");

    for bad in [
        json!({"to_user_id": p.neo_id, "media_id": "", "media_type": "movie", "title": "x"}),
        json!({"to_user_id": p.neo_id, "media_id": "a", "media_type": "book", "title": "x"}),
        json!({"to_user_id": p.neo_id, "media_id": "a", "media_type": "movie", "title": "x", "poster": "javascript:1"}),
        json!({"to_user_id": p.neo_id, "media_id": "a", "media_type": "movie", "title": "x", "party_code": "nope"}),
    ] {
        assert_eq!(send(bad).await.0, StatusCode::BAD_REQUEST);
    }
    let to_self =
        json!({"to_user_id": p.admin_id, "media_id": "a", "media_type": "movie", "title": "x"});
    assert_eq!(send(to_self).await.0, StatusCode::FORBIDDEN);

    // A party invitation is stored, once per room.
    let mut host = ws_connect(p.addr, &p.admin_token).await;
    ws_send(
        &mut host,
        json!({"type": "room:create", "data": {"media": {
            "media_id": "tt0234215", "media_type": "movie", "name": "The Matrix Reloaded"
        }}}),
    )
    .await;
    let code = expect(&mut host, "room:state").await["code"]
        .as_str()
        .unwrap()
        .to_string();
    for _ in 0..2 {
        ws_send(
            &mut host,
            json!({"type": "room:invite", "data": {"user_id": p.neo_id}}),
        )
        .await;
        expect(&mut neo_ws, "notify:party_invite").await;
    }

    let (status, list) = call(
        &p.app,
        Method::GET,
        "/api/recommendations",
        Some(&p.neo_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list = list.as_array().unwrap().clone();
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(list[0]["party_code"], code.as_str());
    assert_eq!(list[0]["title"], "The Matrix Reloaded");
    assert_eq!(list[1]["message"], "À voir !");

    // Only the recipient deletes.
    let path = format!("/api/recommendations/{}", list[1]["id"]);
    assert_eq!(
        call(&p.app, Method::DELETE, &path, Some(&p.admin_token), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&p.app, Method::DELETE, &path, Some(&p.neo_token), None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );

    // Ending the friendship hides what they sent.
    let unfriend = format!("/api/friends/{}", p.admin_id);
    assert_eq!(
        call(&p.app, Method::DELETE, &unfriend, Some(&p.neo_token), None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let (_, list) = call(
        &p.app,
        Method::GET,
        "/api/recommendations",
        Some(&p.neo_token),
        None,
    )
    .await;
    assert_eq!(list, json!([]));
}
