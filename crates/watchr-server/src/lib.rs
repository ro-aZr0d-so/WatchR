//! WatchR self-hosted backend. `main.rs` only wires configuration and the
//! listener; everything testable lives here.

pub mod aiostreams;
pub mod auth;
pub mod bootstrap;
pub mod config;
pub mod db;
pub mod error;
pub mod friends;
pub mod hub;
pub mod party;
pub mod rate_limit;
mod routes;
pub mod social;
pub mod util;
mod ws;

use std::sync::Arc;

use axum::Router;
use sqlx::SqlitePool;

pub use config::Config;

#[derive(Clone)]
pub struct AppState {
    pub db: SqlitePool,
    pub cfg: Arc<Config>,
    pub jwt: Arc<auth::JwtKeys>,
    /// Login and register attempts per client IP.
    pub limiter: Arc<rate_limit::RateLimiter>,
    /// Login attempts per username: forged or shared client IPs cannot bypass it.
    pub login_limiter: Arc<rate_limit::RateLimiter<String>>,
    /// Token refreshes per client IP, apart so a login flood cannot log everyone out.
    pub refresh_limiter: Arc<rate_limit::RateLimiter>,
    pub hub: Arc<hub::Hub>,
    /// Outgoing calls (AIOStreams).
    pub http: reqwest::Client,
    /// Serialises AIOStreams provisioning: registration and the client's first
    /// call would otherwise both create a config, leaving one orphaned.
    pub aiostreams_lock: Arc<tokio::sync::Mutex<()>>,
}

impl AppState {
    pub fn new(db: SqlitePool, cfg: Config) -> Result<Self, String> {
        Ok(Self {
            db,
            jwt: Arc::new(auth::JwtKeys::new(&cfg.jwt_secret)?),
            limiter: Arc::new(rate_limit::RateLimiter::new(cfg.auth_rate_per_min)),
            login_limiter: Arc::new(rate_limit::RateLimiter::new(cfg.auth_rate_per_min)),
            refresh_limiter: Arc::new(rate_limit::RateLimiter::new(
                cfg.auth_rate_per_min.saturating_mul(6),
            )),
            cfg: Arc::new(cfg),
            hub: Arc::default(),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .map_err(|e| e.to_string())?,
            aiostreams_lock: Arc::default(),
        })
    }
}

pub fn app(state: AppState) -> Router {
    routes::router(state)
}
