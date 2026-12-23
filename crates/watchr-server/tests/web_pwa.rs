//! Tests for the embedded iOS / browser companion PWA served under `/app`.

mod common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::*;
use http_body_util::BodyExt;
use tower::ServiceExt;

#[tokio::test]
async fn serves_pwa_shell_manifest_and_csp_headers() {
    let (app, _) = setup().await;

    for (path, expected_ct) in [
        ("/app", "text/html"),
        ("/app/style.css", "text/css"),
        ("/app/app.js", "application/javascript"),
        ("/app/manifest.webmanifest", "application/manifest+json"),
        ("/app/sw.js", "application/javascript"),
    ] {
        let req = Request::builder()
            .method(Method::GET)
            .uri(path)
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "path {path}");
        let ct = res
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(ct.contains(expected_ct), "{path}: {ct}");
        assert!(
            res.headers().get(header::CONTENT_SECURITY_POLICY).is_some(),
            "{path} missing CSP"
        );
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        assert!(!bytes.is_empty(), "{path} empty body");
    }
}

#[tokio::test]
async fn sets_security_headers_and_api_no_store() {
    let (app, _) = setup().await;

    let health = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/healthz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        health
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        health
            .headers()
            .get(header::X_FRAME_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    assert_eq!(
        health
            .headers()
            .get(header::REFERRER_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("no-referrer")
    );

    let api = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/client/latest")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        api.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        api.headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
}

#[tokio::test]
async fn metrics_endpoint_requires_token_and_returns_prometheus_format() {
    let (app_no_tok, _) = setup().await;
    let res = app_no_tok
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    let pool = watchr_server::db::connect_in_memory().await.unwrap();
    let secret = "m".repeat(32);
    let cfg = watchr_server::Config::from_lookup(|k| match k {
        "WATCHR_JWT_SECRET" => Some(secret.clone()),
        "WATCHR_METRICS_TOKEN" => Some("prom-secret".into()),
        _ => None,
    })
    .unwrap();
    let app = watchr_server::app(watchr_server::AppState::new(pool, cfg).unwrap());

    let bad = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/metrics")
                .header(header::AUTHORIZATION, "Bearer wrong")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);

    let ok = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/metrics")
                .header(header::AUTHORIZATION, "Bearer prom-secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    let body =
        String::from_utf8(ok.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(body.contains("watchr_users_total"));
    assert!(body.contains("watchr_active_ws_connections"));
}

#[tokio::test]
async fn invite_code_allows_bootstrap_admin_then_gates_signups() {
    let pool = watchr_server::db::connect_in_memory().await.unwrap();
    let secret = "i".repeat(32);
    let cfg = watchr_server::Config::from_lookup(|k| match k {
        "WATCHR_JWT_SECRET" => Some(secret.clone()),
        "WATCHR_INVITE_CODE" => Some("SECRET-42".into()),
        _ => None,
    })
    .unwrap();
    let app = watchr_server::app(watchr_server::AppState::new(pool, cfg).unwrap());

    let (st_admin, body_admin) = register(&app, "Admin").await;
    assert_eq!(st_admin, StatusCode::CREATED, "{body_admin}");

    let (st_blocked, _) = register(&app, "Intruder").await;
    assert_eq!(st_blocked, StatusCode::FORBIDDEN);

    let (st_ok, _) = call(
        &app,
        Method::POST,
        "/api/auth/register",
        None,
        Some(serde_json::json!({
            "username": "Invited",
            "password": "hunter2-hunter2",
            "invite_code": "SECRET-42"
        })),
    )
    .await;
    assert_eq!(st_ok, StatusCode::CREATED);
}

#[tokio::test]
async fn admin_can_list_users_and_revoke_sessions() {
    let (app, pool) = setup().await;
    let admin_tok = admin(&app, &pool).await;
    let (user_tok, user_id) = invited_user(&app, &admin_tok, "Alice").await;

    let (st_forbidden, _) =
        call(&app, Method::GET, "/api/admin/users", Some(&user_tok), None).await;
    assert_eq!(st_forbidden, StatusCode::FORBIDDEN);

    let (st_list, users) = call(
        &app,
        Method::GET,
        "/api/admin/users",
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st_list, StatusCode::OK);
    assert_eq!(users.as_array().unwrap().len(), 2);

    let (st_rev, body) = call(
        &app,
        Method::POST,
        &format!("/api/admin/users/{user_id}/revoke-sessions"),
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st_rev, StatusCode::OK);
    assert!(body["revoked"].as_u64().unwrap() >= 1);
}

#[tokio::test]
async fn admin_resets_a_password_and_signs_the_user_out() {
    let (app, pool) = setup().await;
    let admin_tok = admin(&app, &pool).await;
    let (user_tok, user_id) = invited_user(&app, &admin_tok, "Bob").await;
    let path = format!("/api/admin/users/{user_id}/password");
    let body = |pw: &str| Some(serde_json::json!({ "password": pw }));

    let (st, _) = call(
        &app,
        Method::POST,
        &path,
        Some(&user_tok),
        body("new-password-1"),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = call(&app, Method::POST, &path, Some(&admin_tok), body("short")).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = call(
        &app,
        Method::POST,
        "/api/admin/users/9999/password",
        Some(&admin_tok),
        body("new-password-1"),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = call(
        &app,
        Method::POST,
        &path,
        Some(&admin_tok),
        body("new-password-1"),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let login = |pw: &str| Some(serde_json::json!({ "username": "Bob", "password": pw }));
    let (st, _) = call(
        &app,
        Method::POST,
        "/api/auth/login",
        None,
        login("new-password-1"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let revoked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM refresh_tokens WHERE user_id = ?1 AND revoked_at IS NOT NULL",
    )
    .bind(user_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(revoked >= 1);
}
