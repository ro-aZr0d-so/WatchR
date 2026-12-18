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
