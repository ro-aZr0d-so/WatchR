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
}
