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
    pub limiter: Arc<rate_limit::RateLimiter>,
    pub hub: Arc<hub::Hub>,
    /// Outgoing calls (AIOStreams).
    pub http: reqwest::Client,
}

impl AppState {
    pub fn new(db: SqlitePool, cfg: Config) -> Result<Self, String> {
        Ok(Self {
            db,
            jwt: Arc::new(auth::JwtKeys::new(&cfg.jwt_secret)?),
            limiter: Arc::new(rate_limit::RateLimiter::new(cfg.auth_rate_per_min)),
            cfg: Arc::new(cfg),
            hub: Arc::default(),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .map_err(|e| e.to_string())?,
        })
    }
}

pub fn app(state: AppState) -> Router {
    routes::router(state)
}
