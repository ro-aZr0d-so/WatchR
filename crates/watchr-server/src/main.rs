use std::net::SocketAddr;
use std::process::ExitCode;
use std::time::Duration;

use tracing_subscriber::EnvFilter;
use watchr_server::{AppState, Config, app, db, util::now_ms};

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,sqlx=warn")),
        )
        .init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!("{err}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), String> {
    let cfg = Config::from_env()?;
    let pool = db::connect(&cfg.database_path).await.map_err(|err| {
        format!(
            "cannot open database {}: {err}",
            cfg.database_path.display()
        )
    })?;

    tokio::spawn(purge_expired_tokens(pool.clone()));
    if let Some(dir) = cfg.backup_dir.clone() {
        tokio::spawn(daily_backups(pool.clone(), dir, cfg.backup_keep));
    }

    let bind = cfg.bind;
    if bind.ip().is_loopback() && !cfg.trust_proxy {
        tracing::warn!(
            %bind,
            "WATCHR_BIND is loopback while WATCHR_TRUST_PROXY=false; behind tailscale serve all users will share one 127.0.0.1 rate-limit bucket"
        );
    }
    let state = AppState::new(pool, cfg)?;
    tokio::spawn(expire_empty_rooms(state.hub.clone()));
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .map_err(|err| format!("cannot listen on {bind}: {err}"))?;
    tracing::info!(%bind, "watchr-server listening");
    axum::serve(
        listener,
        app(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .map_err(|err| format!("server error: {err}"))
}

async fn daily_backups(pool: sqlx::SqlitePool, dir: std::path::PathBuf, keep: usize) {
    let mut tick = tokio::time::interval(Duration::from_secs(86_400));
    loop {
        tick.tick().await;
        match db::backup(&pool, &dir, keep).await {
            Ok(path) => tracing::info!(path = %path.display(), "database backup written"),
            Err(err) => tracing::error!(error = %err, "database backup failed"),
        }
    }
}

async fn purge_expired_tokens(pool: sqlx::SqlitePool) {
    let mut tick = tokio::time::interval(Duration::from_secs(3600));
    loop {
        tick.tick().await;
        let now = now_ms();
        let revoked_cutoff = now.saturating_sub(7 * 86_400 * 1000);
        let tombstone_cutoff = now.saturating_sub(90 * 86_400 * 1000);
        if let Err(err) = sqlx::query(
            "DELETE FROM refresh_tokens
             WHERE expires_at < ?1 OR (revoked_at IS NOT NULL AND revoked_at < ?2)",
        )
        .bind(now)
        .bind(revoked_cutoff)
        .execute(&pool)
        .await
        {
            tracing::warn!(error = %err, "refresh token purge failed");
        }
        let _ = sqlx::query("DELETE FROM watch_history WHERE deleted = 1 AND updated_at < ?1")
            .bind(tombstone_cutoff)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM watchlist WHERE deleted = 1 AND updated_at < ?1")
            .bind(tombstone_cutoff)
            .execute(&pool)
            .await;
    }
}

async fn expire_empty_rooms(hub: std::sync::Arc<watchr_server::hub::Hub>) {
    let mut tick = tokio::time::interval(Duration::from_secs(15));
    loop {
        tick.tick().await;
        let removed = hub.with_rooms(|rooms| rooms.gc(now_ms()));
        if removed > 0 {
            tracing::debug!(removed, "expired empty watch party rooms");
        }
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = term => {},
    }
    tracing::info!("shutting down");
}
