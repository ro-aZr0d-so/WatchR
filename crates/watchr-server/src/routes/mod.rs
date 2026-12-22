mod admin;
mod auth;
mod client;
mod friends;
mod me;
mod social;
mod sync;
mod web;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Request};
use axum::http::{HeaderValue, Method, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use tower_http::cors::{AllowOrigin, Any, CorsLayer};
use tower_http::trace::TraceLayer;

use crate::AppState;

const SYNC_AND_ADDONS_BODY_LIMIT: usize = 4 * 1024 * 1024;

pub fn router(state: AppState) -> Router {
    let api = Router::new()
        .route("/auth/register", post(auth::register))
        .route("/auth/login", post(auth::login))
        .route("/auth/refresh", post(auth::refresh))
        .route("/auth/logout", post(auth::logout))
        .route("/me", get(me::get_me).patch(me::patch_me))
        .route("/friends", get(friends::list))
        .route("/friends/request", post(friends::request))
        .route("/friends/{id}/accept", post(friends::accept))
        .route("/friends/{id}/block", post(friends::block))
        .route("/friends/{id}", delete(friends::remove))
        .route("/recommendations", get(social::list).post(social::send))
        .route("/recommendations/{id}", delete(social::remove))
        .route("/sync/pull", get(sync::pull))
        .route(
            "/sync/push",
            post(sync::push).layer(DefaultBodyLimit::max(SYNC_AND_ADDONS_BODY_LIMIT)),
        )
        .route(
            "/admin/shared-addons",
            put(admin::publish_shared_addons)
                .layer(DefaultBodyLimit::max(SYNC_AND_ADDONS_BODY_LIMIT)),
        )
        .route("/shared-addons", get(admin::shared_addons))
        .route("/me/aiostreams", post(me::aiostreams))
        .route("/client/latest", get(client::latest));

    let mut app = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/app", get(web::index))
        .route("/app/", get(web::index))
        .route("/app/style.css", get(web::style))
        .route("/app/app.js", get(web::script))
        .route("/app/manifest.webmanifest", get(web::manifest))
        .route("/app/sw.js", get(web::sw))
        .route("/ws", get(crate::ws::upgrade))
        .route("/download/WatchR.AppImage", get(client::download))
        .route(
            "/download/{os}/{arch}/{filename}",
            get(client::download_artifact),
        )
        .route(
            "/download/beta/{os}/{arch}/{filename}",
            get(client::download_beta_artifact),
        )
        .nest("/api", api)
        .layer(middleware::from_fn(security_headers))
        .layer(TraceLayer::new_for_http());
    if let Some(cors) = cors_layer(&state.cfg.cors_origins) {
        app = app.layer(cors);
    }
    app.with_state(state)
}

async fn security_headers(req: Request, next: Next) -> Response {
    let is_api = req.uri().path().starts_with("/api/");
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    headers
        .entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert(HeaderValue::from_static("nosniff"));
    headers
        .entry(header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static("no-referrer"));
    headers
        .entry(header::X_FRAME_OPTIONS)
        .or_insert(HeaderValue::from_static("DENY"));
    if is_api {
        headers
            .entry(header::CACHE_CONTROL)
            .or_insert(HeaderValue::from_static("no-store"));
    }
    res
}

fn cors_layer(origins: &[String]) -> Option<CorsLayer> {
    if origins.is_empty() {
        return None;
    }
    let base = CorsLayer::new()
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE]);
    if origins.iter().any(|o| o == "*") {
        return Some(base.allow_origin(Any));
    }
    let list: Vec<HeaderValue> = origins
        .iter()
        .filter_map(|o| match o.parse() {
            Ok(v) => Some(v),
            Err(_) => {
                tracing::warn!(origin = %o, "ignoring invalid CORS origin");
                None
            }
        })
        .collect();
    Some(base.allow_origin(AllowOrigin::list(list)))
}
