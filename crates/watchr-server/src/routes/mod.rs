mod admin;
mod auth;
mod client;
mod friends;
mod me;
mod social;
mod sync;
mod totp;
mod web;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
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
        .route("/admin/users", get(admin::list_users))
        .route(
            "/admin/users/{id}/revoke-sessions",
            post(admin::revoke_user_sessions),
        )
        .route(
            "/admin/users/{id}/password",
            post(admin::reset_user_password),
        )
        .route("/shared-addons", get(admin::shared_addons))
        .route("/me/aiostreams", post(me::aiostreams))
        .route("/me/totp/setup", post(totp::setup))
        .route("/me/totp/enable", post(totp::enable))
        .route("/me/totp/disable", post(totp::disable))
        .route("/client/latest", get(client::latest));

    let mut app = Router::new()
        .route("/healthz", get(healthz))
        .route("/metrics", get(metrics))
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

async fn healthz(State(state): State<AppState>) -> Response {
    match sqlx::query_scalar::<_, i64>("SELECT 1")
        .fetch_one(&state.db)
        .await
    {
        Ok(_) => (StatusCode::OK, "ok").into_response(),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "db unavailable").into_response(),
    }
}

async fn metrics(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(expected) = state.cfg.metrics_token.as_deref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let provided = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .unwrap_or("");
    if !crate::util::ct_eq(provided, expected) {
        return StatusCode::UNAUTHORIZED.into_response();
    }

    let now = crate::util::now_ms();
    let users_total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(&state.db)
        .await
        .unwrap_or(0);
    let active_tokens: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM refresh_tokens WHERE revoked_at IS NULL AND expires_at > ?1",
    )
    .bind(now)
    .fetch_one(&state.db)
    .await
    .unwrap_or(0);
    let uptime = state.started_at.elapsed().as_secs();
    let ws_conns = state.hub.total_connections();
    let party_rooms = state.hub.room_count();

    let body = format!(
        "# TYPE watchr_uptime_seconds counter\nwatchr_uptime_seconds {uptime}\n\
         # TYPE watchr_users_total gauge\nwatchr_users_total {users_total}\n\
         # TYPE watchr_refresh_tokens_active gauge\nwatchr_refresh_tokens_active {active_tokens}\n\
         # TYPE watchr_active_ws_connections gauge\nwatchr_active_ws_connections {ws_conns}\n\
         # TYPE watchr_active_party_rooms gauge\nwatchr_active_party_rooms {party_rooms}\n"
    );
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
        )],
        body,
    )
        .into_response()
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
