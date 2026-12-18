//! Embedded iOS / browser companion PWA served under `/app`.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

const INDEX_HTML: &str = include_str!("../../web/index.html");
const STYLE_CSS: &str = include_str!("../../web/style.css");
const APP_JS: &str = include_str!("../../web/app.js");
const MANIFEST_JSON: &str = include_str!("../../web/manifest.webmanifest");
const SW_JS: &str = include_str!("../../web/sw.js");

const CSP: &str = "default-src 'self'; connect-src 'self' https: wss: ws:; img-src 'self' https: http: data:; style-src 'self'; script-src 'self'; media-src 'self' https: http:; frame-ancestors 'none'";

fn asset(content_type: &'static str, body: &'static str) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(CSP),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            ),
        ],
        body,
    )
        .into_response()
}

pub async fn index() -> Response {
    asset("text/html; charset=utf-8", INDEX_HTML)
}

pub async fn style() -> Response {
    asset("text/css; charset=utf-8", STYLE_CSS)
}

pub async fn script() -> Response {
    asset("application/javascript; charset=utf-8", APP_JS)
}

pub async fn manifest() -> Response {
    asset("application/manifest+json; charset=utf-8", MANIFEST_JSON)
}

pub async fn sw() -> Response {
    asset("application/javascript; charset=utf-8", SW_JS)
}
