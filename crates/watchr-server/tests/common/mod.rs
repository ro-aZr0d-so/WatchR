//! Helpers shared by the integration tests.
#![allow(dead_code)]

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tower::ServiceExt;
use watchr_server::{AppState, Config, app, bootstrap, db};

pub const ADMIN_INVITE: &str = "BOOT-STRAP-TEST-0001";

pub async fn setup() -> (Router, SqlitePool) {
    let (state, pool) = state().await;
    (app(state), pool)
}

pub async fn state() -> (AppState, SqlitePool) {
    let pool = db::connect_in_memory().await.unwrap();
    let secret = "s".repeat(32);
    let cfg =
        Config::from_lookup(|key| (key == "WATCHR_JWT_SECRET").then(|| secret.clone())).unwrap();
    (AppState::new(pool.clone(), cfg).unwrap(), pool)
}

/// Serves the app on a random local port (for WebSocket tests).
pub async fn serve(state: AppState) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app(state);
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    addr
}

pub async fn call(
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

pub async fn register(app: &Router, invite: &str, username: &str) -> (StatusCode, Value) {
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
pub async fn admin(app: &Router, pool: &SqlitePool) -> String {
    bootstrap::ensure_bootstrap_invite(pool, Some(ADMIN_INVITE))
        .await
        .unwrap();
    let (status, body) = register(app, &ADMIN_INVITE.to_lowercase(), "Morpheus").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["tokens"]["access_token"].as_str().unwrap().to_string()
}

pub fn str_at<'a>(v: &'a Value, path: &[&str]) -> &'a str {
    path.iter().fold(v, |v, key| &v[key]).as_str().unwrap()
}

/// Has the admin invite `name` and returns `(access token, user id)`.
pub async fn invited_user(app: &Router, admin_token: &str, name: &str) -> (String, i64) {
    let (status, invite) = call(
        app,
        Method::POST,
        "/api/admin/invites",
        Some(admin_token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = register(app, str_at(&invite, &["code"]), name).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    (
        str_at(&body, &["tokens", "access_token"]).to_string(),
        body["user"]["id"].as_i64().unwrap(),
    )
}
