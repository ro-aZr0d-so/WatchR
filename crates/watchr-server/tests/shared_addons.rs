//! Addon list published by the admin to every user.

mod common;

use axum::http::{Method, StatusCode};
use common::*;
use serde_json::{Value, json};

#[tokio::test]
async fn admin_publishes_and_users_read_shared_addons() {
    let p = pair(false).await;
    let get = |token: String| {
        let app = p.app.clone();
        async move { call(&app, Method::GET, "/api/shared-addons", Some(&token), None).await }
    };
    let (status, body) = get(p.neo_token.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, Value::Null, "nothing published yet");

    let data = json!([{"id": "a", "manifestUrl": "https://x/manifest.json"}]).to_string();
    let publish = |token: String, data: String| {
        let app = p.app.clone();
        async move {
            call(
                &app,
                Method::PUT,
                "/api/admin/shared-addons",
                Some(&token),
                Some(json!({"data": data})),
            )
            .await
        }
    };
    let (status, _) = publish(p.neo_token.clone(), data.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "users cannot publish");
    let (status, _) = publish(p.admin_token.clone(), "{\"not\":\"a list\"}".into()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, published) = publish(p.admin_token.clone(), data.clone()).await;
    assert_eq!(status, StatusCode::OK, "{published}");
    let (status, body) = get(p.neo_token.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"], data);
    assert_eq!(body["updated_at"], published["updated_at"]);

    for bad_payload in [
        json!([{"id": "x", "manifestUrl": "https://addon.example/eyJhbGciOiJIUzI1NiJ9.eyJ1c2VyIjoia2V5In0.sig123456/manifest.json"}]),
        json!([{"id": "x", "manifestUrl": "https://torrentio.strem.fun/realdebrid=SECRET/manifest.json"}]),
        json!([{"id": "x", "manifestUrl": "https://addon.example/manifest.json?token=abc"}]),
        json!([{"id": "x", "manifestUrl": "file:///etc/passwd"}]),
        json!([{"id": "x", "manifestUrl": "https://x/manifest.json", "baseUrl": "https://x/rd=123"}]),
        json!([{"id": "x", "manifestUrl": "http://127.0.0.1:7000/manifest.json"}]),
        json!(["not-an-object"]),
    ] {
        let (status, _) = publish(p.admin_token.clone(), bad_payload.to_string()).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "server must reject {bad_payload}"
        );
    }

    // Disallowed arbitrary/secret fields are stripped when publishing.
    let dirty = json!([{
        "id": "clean",
        "manifestUrl": "https://x/manifest.json",
        "headers": {"Authorization": "Bearer TOP_SECRET"},
        "manifest": {
            "id": "clean",
            "name": "Clean",
            "config": [{"key": "debridKey"}],
            "secrets": "nope"
        }
    }])
    .to_string();
    let (status, published) = publish(p.admin_token.clone(), dirty).await;
    assert_eq!(status, StatusCode::OK);
    let stored = published["data"].as_str().unwrap();
    assert!(!stored.contains("TOP_SECRET"));
    assert!(!stored.contains("debridKey"));
    assert!(!stored.contains("\"headers\""));
    assert!(!stored.contains("\"secrets\""));
}
