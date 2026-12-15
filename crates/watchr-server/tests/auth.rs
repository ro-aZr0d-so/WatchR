//! End-to-end checks of the auth flow against an in-memory database.

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tower::ServiceExt;
use watchr_server::{AppState, Config, app, bootstrap, db};

const ADMIN_INVITE: &str = "BOOT-STRAP-TEST-0001";

async fn setup() -> (Router, SqlitePool) {
    let pool = db::connect_in_memory().await.unwrap();
    let secret = "s".repeat(32);
    let cfg =
        Config::from_lookup(|key| (key == "WATCHR_JWT_SECRET").then(|| secret.clone())).unwrap();
    let state = AppState::new(pool.clone(), cfg).unwrap();
    (app(state), pool)
}

async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let req = match body {
        Some(body) => req
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => req.body(Body::empty()),
    }
    .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn register(app: &Router, invite: &str, username: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        "/api/auth/register",
        None,
        Some(json!({"invite_code": invite, "username": username, "password": "hunter2-hunter2"})),
    )
    .await
}

/// Registers the bootstrap admin and returns their access token.
async fn admin(app: &Router, pool: &SqlitePool) -> String {
    bootstrap::ensure_bootstrap_invite(pool, Some(ADMIN_INVITE))
        .await
        .unwrap();
    let (status, body) = register(app, &ADMIN_INVITE.to_lowercase(), "Morpheus").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["tokens"]["access_token"].as_str().unwrap().to_string()
}

fn str_at<'a>(v: &'a Value, path: &[&str]) -> &'a str {
    path.iter().fold(v, |v, key| &v[key]).as_str().unwrap()
}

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
    let (name, tag) = friend_code.split_once('#').unwrap();
    assert_eq!(name, "Morpheus");
    assert!(tag.len() == 4 && tag.parse::<u32>().is_ok());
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

    // Replaying the rotated token kills the whole family, including `second`.
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        Some(json!({"refresh_token": first})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        Some(json!({"refresh_token": second})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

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
