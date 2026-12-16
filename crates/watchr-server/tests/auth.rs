//! End-to-end checks of the auth flow against an in-memory database.

mod common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use common::*;
use serde_json::json;
use tower::ServiceExt;
use watchr_server::bootstrap;

#[tokio::test]
async fn bootstrap_invite_is_single_use_and_creates_an_admin() {
    let (app, pool) = setup().await;
    let (status, _) = register(&app, "NOPE-NOPE-NOPE-NOPE", "Neo").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    bootstrap::ensure_bootstrap_invite(&pool, Some(ADMIN_INVITE))
        .await
        .unwrap();
    let (status, body) = register(&app, ADMIN_INVITE, "Morpheus").await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["user"]["role"], "admin");
    let friend_code = str_at(&body, &["user", "friend_code"]);
    let tag = friend_code.strip_prefix("WR-").unwrap();
    assert!(tag.len() == 5 && tag.bytes().all(|b| b.is_ascii_alphanumeric()));
    assert!(body["user"].get("password_hash").is_none());

    let (status, _) = register(&app, ADMIN_INVITE, "Trinity").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "invite reused");

    // Once a user exists, restarting the server issues no new bootstrap invite.
    let again = bootstrap::ensure_bootstrap_invite(&pool, None)
        .await
        .unwrap();
    assert!(again.is_none());
}

#[tokio::test]
async fn admin_invites_create_regular_users_only_admins_can_invite() {
    let (app, pool) = setup().await;
    let admin_token = admin(&app, &pool).await;

    let (status, invite) = call(
        &app,
        Method::POST,
        "/api/admin/invites",
        Some(&admin_token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(invite["role"], "user");
    let code = str_at(&invite, &["code"]).to_string();

    let (status, body) = register(&app, &code, "morpheus").await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "usernames are case-insensitive"
    );
    let (status, body2) = register(&app, &code, "Neo").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body2["user"]["role"], "user");
    let user_token = str_at(&body2, &["tokens", "access_token"]);

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/admin/invites",
        Some(user_token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/admin/invites",
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/admin/invites",
        Some(&admin_token),
        Some(json!({"expires_in_hours": 0})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, list) = call(
        &app,
        Method::GET,
        "/api/admin/invites",
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert!(list[0]["used_by"].is_i64());
}

#[tokio::test]
async fn expired_invites_are_rejected() {
    let (app, pool) = setup().await;
    sqlx::query(
        "INSERT INTO invite_codes (code, role, created_at, expires_at) VALUES ('OLD-CODE', 'user', 0, 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (status, _) = register(&app, "old-code", "Neo").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn login_me_and_profile_update() {
    let (app, pool) = setup().await;
    admin(&app, &pool).await;

    let bad = json!({"username": "Morpheus", "password": "wrong-password"});
    let (status, _) = call(&app, Method::POST, "/api/auth/login", None, Some(bad)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let unknown = json!({"username": "Nobody", "password": "hunter2-hunter2"});
    let (status, _) = call(&app, Method::POST, "/api/auth/login", None, Some(unknown)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let good = json!({"username": "morpheus", "password": "hunter2-hunter2"});
    let (status, body) = call(&app, Method::POST, "/api/auth/login", None, Some(good)).await;
    assert_eq!(status, StatusCode::OK);
    let token = str_at(&body, &["tokens", "access_token"]).to_string();

    let (status, _) = call(&app, Method::GET, "/api/me", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(&app, Method::GET, "/api/me", Some("garbage"), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let patch = json!({
        "avatar_url": "https://img.example/neo.png",
        "prefs": {"audio_language": "fr", "subtitle_language": "en"},
        "invisible": true
    });
    let (status, me) = call(&app, Method::PATCH, "/api/me", Some(&token), Some(patch)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["avatar_url"], "https://img.example/neo.png");
    assert_eq!(me["prefs"]["subtitle_language"], "en");
    assert_eq!(me["invisible"], true);

    // Partial update: only the avatar is cleared, the rest is kept.
    let (_, me) = call(
        &app,
        Method::PATCH,
        "/api/me",
        Some(&token),
        Some(json!({"avatar_url": ""})),
    )
    .await;
    assert!(me["avatar_url"].is_null());
    assert_eq!(me["prefs"]["audio_language"], "fr");

    let (status, _) = call(
        &app,
        Method::PATCH,
        "/api/me",
        Some(&token),
        Some(json!({"avatar_url": "ftp://x"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, me) = call(&app, Method::GET, "/api/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["username"], "Morpheus");
}

#[tokio::test]
async fn refresh_rotates_and_replay_revokes_the_session() {
    let (app, pool) = setup().await;
    admin(&app, &pool).await;
    let creds = json!({"username": "Morpheus", "password": "hunter2-hunter2"});
    let (_, body) = call(&app, Method::POST, "/api/auth/login", None, Some(creds)).await;
    let first = str_at(&body, &["tokens", "refresh_token"]).to_string();

    let (status, pair) = call(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        Some(json!({"refresh_token": first})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let second = str_at(&pair, &["refresh_token"]).to_string();
    assert_ne!(first, second);
    let (status, _) = call(
        &app,
        Method::GET,
        "/api/me",
        Some(str_at(&pair, &["access_token"])),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Retried right away (the answer was lost): a new pair, and the unseen
    // `second` is dropped.
    let refresh = |token: String| {
        let app = app.clone();
        async move {
            call(
                &app,
                Method::POST,
                "/api/auth/refresh",
                None,
                Some(json!({"refresh_token": token})),
            )
            .await
        }
    };
    let (status, retried) = refresh(first.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let third = str_at(&retried, &["refresh_token"]).to_string();
    // The successor it dropped is never retried: whoever holds it is an
    // attacker, and the whole session dies, `third` included.
    assert_eq!(refresh(second).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(refresh(third).await.0, StatusCode::UNAUTHORIZED);

    // A fresh session: replayed after the grace delay, the token is theft too.
    let creds = json!({"username": "Morpheus", "password": "hunter2-hunter2"});
    let (_, body) = call(&app, Method::POST, "/api/auth/login", None, Some(creds)).await;
    let old = str_at(&body, &["tokens", "refresh_token"]).to_string();
    let (status, pair) = refresh(old.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let current = str_at(&pair, &["refresh_token"]).to_string();
    sqlx::query(
        "UPDATE refresh_tokens SET revoked_at = revoked_at - 60000 WHERE revoked_at IS NOT NULL",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(refresh(old).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(refresh(current).await.0, StatusCode::UNAUTHORIZED);

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        Some(json!({"refresh_token": "unknown"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn logout_revokes_only_that_session() {
    let (app, pool) = setup().await;
    admin(&app, &pool).await;
    let creds = json!({"username": "Morpheus", "password": "hunter2-hunter2"});
    let (_, laptop) = call(
        &app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(creds.clone()),
    )
    .await;
    let (_, phone) = call(&app, Method::POST, "/api/auth/login", None, Some(creds)).await;
    let laptop = str_at(&laptop, &["tokens", "refresh_token"]).to_string();
    let phone = str_at(&phone, &["tokens", "refresh_token"]).to_string();

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/auth/logout",
        None,
        Some(json!({"refresh_token": laptop})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        Some(json!({"refresh_token": laptop})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        Some(json!({"refresh_token": phone})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn rejects_malformed_input_and_serves_health() {
    let (app, _) = setup().await;
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/auth/register",
        None,
        Some(json!({"username": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let (status, body) = register(&app, "ANY", "a b").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "bad_request");

    let res = app
        .clone()
        .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn logins_are_throttled_per_username_whatever_the_ip() {
    let (app, _pool) = setup().await;
    for attempt in 0..10 {
        let forged = format!("198.51.100.{attempt}");
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/auth/login")
            .header("content-type", "application/json")
            .header("x-forwarded-for", forged)
            .body(Body::from(
                json!({"username": "Alice", "password": "wrong-password"}).to_string(),
            ))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "attempt {attempt}");
    }
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(json!({"username": " alice ", "password": "wrong-password"})),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(json!({"username": "bob", "password": "wrong-password"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "other accounts are unaffected"
    );
}
