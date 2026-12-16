//! Personal AIOStreams configuration created through the instance API.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::{Method, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use common::*;
use serde_json::{Value, json};
use watchr_server::{AppState, Config, app, db};

/// Fake AIOStreams answering `POST /api/v1/user`; counts the configs created.
async fn fake_aiostreams() -> (String, Arc<AtomicUsize>) {
    let created = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&created);
    let router = Router::new().route(
        "/api/v1/user",
        post(move |Json(body): Json<Value>| {
            let counter = Arc::clone(&counter);
            async move {
                assert!(body["config"]["presets"].is_array());
                assert!(body["password"].as_str().is_some_and(|p| p.len() >= 32));
                let n = counter.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::CREATED,
                    Json(json!({"success": true, "data": {"uuid": format!("uuid-{n}"), "encryptedPassword": "enc"}})),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (format!("http://{addr}/"), created)
}

#[tokio::test]
async fn each_account_gets_one_aiostreams_config() {
    let (url, created) = fake_aiostreams().await;
    let pool = db::connect_in_memory().await.unwrap();
    let secret = "s".repeat(32);
    let cfg = Config::from_lookup(|key| match key {
        "WATCHR_JWT_SECRET" => Some(secret.clone()),
        "WATCHR_AIOSTREAMS_URL" => Some(url.clone()),
        _ => None,
    })
    .unwrap();
    let app = app(AppState::new(pool.clone(), cfg).unwrap());
    let token = admin(&app, &pool).await;

    let (status, first) = call(&app, Method::POST, "/api/me/aiostreams", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let base = url.trim_end_matches('/');
    let uuid = first["uuid"].as_str().unwrap().to_string();
    assert_eq!(
        first["manifest_url"],
        format!("{base}/stremio/{uuid}/enc/manifest.json")
    );
    assert_eq!(first["configure_url"], format!("{base}/stremio/configure"));

    let (_, again) = call(&app, Method::POST, "/api/me/aiostreams", Some(&token), None).await;
    assert_eq!(again, first, "created once, then reused");
    // Registration also provisions it in the background: still a single config.
    let (a, b) = tokio::join!(
        call(&app, Method::POST, "/api/me/aiostreams", Some(&token), None),
        call(&app, Method::POST, "/api/me/aiostreams", Some(&token), None),
    );
    assert_eq!((a.1.clone(), b.1), (first.clone(), first));
    assert_eq!(created.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn without_an_instance_the_endpoint_is_not_found() {
    let (app, pool) = setup().await;
    let token = admin(&app, &pool).await;
    let (status, _) = call(&app, Method::POST, "/api/me/aiostreams", Some(&token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
