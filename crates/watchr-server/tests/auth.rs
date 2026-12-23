//! End-to-end checks of the auth flow against an in-memory database.

mod common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use common::*;
use serde_json::json;
use tower::ServiceExt;

#[tokio::test]
async fn first_account_is_admin_and_later_ones_are_users() {
    let (app, _) = setup().await;
    let (status, body) = register(&app, "Morpheus").await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["user"]["role"], "admin");
    let friend_code = str_at(&body, &["user", "friend_code"]);
    let tag = friend_code.strip_prefix("WR-").unwrap();
    assert!(tag.len() == 5 && tag.bytes().all(|b| b.is_ascii_alphanumeric()));
    assert!(body["user"].get("password_hash").is_none());

    let (status, _) = register(&app, "morpheus").await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "usernames are case-insensitive"
    );
    let (status, body) = register(&app, "Neo").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["user"]["role"], "user");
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
    let (status, body) = register(&app, "a b").await;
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

fn totp_code(secret_b32: &str, step: u64) -> String {
    let secret = watchr_server::totp::base32_decode(secret_b32).unwrap();
    format!("{:06}", watchr_server::totp::code_at(&secret, step))
}

#[tokio::test]
async fn two_factor_login_requires_a_fresh_code() {
    let (app, _) = setup().await;
    let (_, body) = register(&app, "Trinity").await;
    let token = str_at(&body, &["tokens", "access_token"]).to_string();
    let post = |path: &'static str, body: serde_json::Value| {
        let app = app.clone();
        let token = token.clone();
        async move { call(&app, Method::POST, path, Some(&token), Some(body)).await }
    };

    let (st, setup) = call(&app, Method::POST, "/api/me/totp/setup", Some(&token), None).await;
    assert_eq!(st, StatusCode::OK, "{setup}");
    let secret = str_at(&setup, &["secret"]).to_string();
    // Fixed once: the server accepts one step either side, so a 30 s boundary cannot flake.
    let now = (watchr_server::util::now_ms() / 1000) as u64 / 30;
    assert!(str_at(&setup, &["otpauth_uri"]).starts_with("otpauth://totp/WatchR:Trinity?secret="));

    let (st, _) = post("/api/me/totp/enable", json!({"code": "000000"})).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = post(
        "/api/me/totp/enable",
        json!({"code": totp_code(&secret, now)}),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(me(&app, &token).await["totp_enabled"], true);
    let (st, _) = call(&app, Method::POST, "/api/me/totp/setup", Some(&token), None).await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "setup cannot replace an active secret"
    );

    let login = |code: Option<String>| {
        let app = app.clone();
        async move {
            let mut body = json!({"username": "Trinity", "password": "hunter2-hunter2"});
            if let Some(code) = code {
                body["totp_code"] = json!(code);
            }
            call(&app, Method::POST, "/api/auth/login", None, Some(body)).await
        }
    };
    let (st, err) = login(None).await;
    assert_eq!(
        (st, err["error"].as_str()),
        (StatusCode::UNAUTHORIZED, Some("totp_required"))
    );
    let (st, _) = login(Some(totp_code(&secret, now))).await;
    assert_eq!(
        st,
        StatusCode::UNAUTHORIZED,
        "the code used to enable cannot be replayed"
    );
    let (st, _) = login(Some(totp_code(&secret, now + 1))).await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = post("/api/me/totp/disable", json!({"code": "123"})).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    // The next step was spent by the login: disabling needs a later one.
    let (st, _) = post(
        "/api/me/totp/disable",
        json!({"code": totp_code(&secret, now + 1)}),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(me(&app, &token).await["totp_enabled"], true);
}
