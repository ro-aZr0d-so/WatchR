//! WatchR self-hosted backend. `main.rs` only wires configuration and the
//! listener; everything testable lives here.

pub mod aiostreams;
pub mod auth;
pub mod config;
pub mod crypto;
pub mod db;
pub mod error;
pub mod friends;
pub mod hub;
pub mod party;
pub mod rate_limit;
mod routes;
pub mod social;
pub mod totp;
pub mod util;
mod ws;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use sqlx::SqlitePool;

pub use config::Config;

#[derive(Clone)]
pub struct AppState {
    pub db: SqlitePool,
    pub cfg: Arc<Config>,
    pub jwt: Arc<auth::JwtKeys>,
    pub data_key: Arc<crypto::DataKey>,
    /// Login and register attempts per client IP/proxy identity.
    pub limiter: Arc<rate_limit::RateLimiter<String>>,
    /// Login attempts per username: forged or shared client IPs cannot bypass it.
    pub login_limiter: Arc<rate_limit::RateLimiter<String>>,
    /// Token refreshes per client IP/proxy identity, apart so a login flood cannot log everyone out.
    pub refresh_limiter: Arc<rate_limit::RateLimiter<String>>,
    /// WebSocket upgrade attempts per client IP/proxy identity.
    pub ws_limiter: Arc<rate_limit::RateLimiter<String>>,
    /// Authenticated social mutations (friend requests, blocks, recommendations) per user_id.
    pub user_action_limiter: Arc<rate_limit::RateLimiter<i64>>,
    /// AIOStreams provisioning attempts per user_id.
    pub aiostreams_limiter: Arc<rate_limit::RateLimiter<i64>>,
    pub hub: Arc<hub::Hub>,
    /// Outgoing calls (AIOStreams).
    pub http: reqwest::Client,
    /// Per-user lock serialising AIOStreams provisioning so one slow user never blocks others.
    pub aiostreams_locks: Arc<Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>>,
    pub started_at: std::time::Instant,
}

impl AppState {
    pub fn new(db: SqlitePool, cfg: Config) -> Result<Self, String> {
        let key_material = cfg.data_key.as_deref().unwrap_or(&cfg.jwt_secret);
        let data_key = Arc::new(crypto::DataKey::derive(key_material)?);
        let ws_rate = cfg.auth_rate_per_min.saturating_mul(3).max(30);
        Ok(Self {
            db,
            jwt: Arc::new(auth::JwtKeys::new(&cfg.jwt_secret)?),
            data_key,
            limiter: Arc::new(rate_limit::RateLimiter::new(cfg.auth_rate_per_min)),
            login_limiter: Arc::new(rate_limit::RateLimiter::new(cfg.auth_rate_per_min)),
            refresh_limiter: Arc::new(rate_limit::RateLimiter::new(
                cfg.auth_rate_per_min.saturating_mul(6),
            )),
            ws_limiter: Arc::new(rate_limit::RateLimiter::new(ws_rate)),
            user_action_limiter: Arc::new(rate_limit::RateLimiter::new(30)),
            aiostreams_limiter: Arc::new(rate_limit::RateLimiter::new(5)),
            cfg: Arc::new(cfg),
            hub: Arc::default(),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .map_err(|e| e.to_string())?,
            aiostreams_locks: Arc::new(Mutex::new(HashMap::new())),
            started_at: std::time::Instant::now(),
        })
    }

    pub fn aiostreams_lock_for(&self, user_id: i64) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self
            .aiostreams_locks
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if map.len() > 4096 {
            map.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        Arc::clone(map.entry(user_id).or_default())
    }
}

pub fn app(state: AppState) -> Router {
    routes::router(state)
}
