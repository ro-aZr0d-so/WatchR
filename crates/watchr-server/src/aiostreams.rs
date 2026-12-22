//! Personal AIOStreams configuration per account, created on the instance
//! named by `WATCHR_AIOSTREAMS_URL` from a minimal template without debrid
//! (P2P Torrentio). The user adds a debrid service on its configure page.

use serde::Deserialize;
use watchr_shared::AioStreamsAccount;

use crate::AppState;
use crate::error::{AppError, AppResult};
use crate::util::{hex, now_ms, random_bytes};

// shortcut: built-in template, make it a WATCHR_AIOSTREAMS_TEMPLATE file if admins need their own.
const TEMPLATE: &str = include_str!("aiostreams_template.json");

#[derive(Deserialize)]
struct CreateResponse {
    data: Option<CreatedUser>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreatedUser {
    uuid: String,
    encrypted_password: String,
}

fn account(base: &str, uuid: String, password: String, manifest_url: String) -> AioStreamsAccount {
    AioStreamsAccount {
        configure_url: format!("{base}/stremio/configure"),
        manifest_url,
        uuid,
        password,
    }
}

fn valid_aio_segment(s: &str) -> bool {
    !s.is_empty()
        && !s
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '?' | '#'))
}

async fn load_existing(
    state: &AppState,
    user_id: i64,
    base: &str,
) -> AppResult<Option<AioStreamsAccount>> {
    let existing: Option<(String, String, String)> = sqlx::query_as(
        "SELECT uuid, password, manifest_url FROM user_aiostreams WHERE user_id = ?1",
    )
    .bind(user_id)
    .fetch_optional(&state.db)
    .await?;
    let Some((uuid, stored_password, stored_manifest)) = existing else {
        return Ok(None);
    };
    let (password, pw_legacy) = state.data_key.open(&stored_password)?;
    let (manifest, mf_legacy) = state.data_key.open(&stored_manifest)?;
    if pw_legacy || mf_legacy {
        let sealed_pw = state.data_key.seal(&password)?;
        let sealed_mf = state.data_key.seal(&manifest)?;
        let _ = sqlx::query(
            "UPDATE user_aiostreams SET password = ?1, manifest_url = ?2 WHERE user_id = ?3",
        )
        .bind(&sealed_pw)
        .bind(&sealed_mf)
        .bind(user_id)
        .execute(&state.db)
        .await;
    }
    Ok(Some(account(base, uuid, password, manifest)))
}

fn is_metadata_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_link_local(),
        std::net::IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

async fn reject_metadata_target(base: &str) -> AppResult<()> {
    let parsed = reqwest::Url::parse(base).map_err(|_| AppError::Internal)?;
    let Some(host) = parsed.host_str() else {
        return Err(AppError::Internal);
    };
    let lower = host.to_ascii_lowercase();
    if lower == "metadata.google.internal" || lower == "metadata" {
        tracing::warn!(host = %host, "blocked AIOStreams metadata hostname");
        return Err(AppError::Internal);
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        if is_metadata_ip(ip) {
            tracing::warn!(%ip, "blocked AIOStreams link-local metadata IP");
            return Err(AppError::Internal);
        }
        return Ok(());
    }
    let port = parsed.port_or_known_default().unwrap_or(443);
    if let Ok(addrs) = tokio::net::lookup_host((host, port)).await {
        for addr in addrs {
            if is_metadata_ip(addr.ip()) {
                tracing::warn!(host = %host, ip = %addr.ip(), "blocked AIOStreams DNS resolving to metadata IP");
                return Err(AppError::Internal);
            }
        }
    }
    Ok(())
}

/// The user's account, created on first call. `None` when no instance is configured.
pub async fn ensure(state: &AppState, user_id: i64) -> AppResult<Option<AioStreamsAccount>> {
    let Some(base) = state.cfg.aiostreams_url.as_deref() else {
        return Ok(None);
    };
    if let Some(acc) = load_existing(state, user_id, base).await? {
        return Ok(Some(acc));
    }
    // Per-user lock: double-checked so concurrent calls for one user never create
    // orphaned configs, while slow/failing AIOStreams never stalls other users.
    let user_lock = state.aiostreams_lock_for(user_id);
    let _creating = user_lock.lock().await;
    if let Some(acc) = load_existing(state, user_id, base).await? {
        return Ok(Some(acc));
    }
    reject_metadata_target(base).await?;

    let password = hex(&random_bytes::<16>().map_err(|_| AppError::Internal)?);
    let config: serde_json::Value =
        serde_json::from_str(TEMPLATE).map_err(|_| AppError::Internal)?;
    let res = state
        .http
        .post(format!("{base}/api/v1/user"))
        .json(&serde_json::json!({ "config": config, "password": password }))
        .send()
        .await
        .map_err(|err| {
            tracing::warn!(%err, "AIOStreams unreachable");
            AppError::Internal
        })?;
    let status = res.status();
    if !status.is_success() {
        tracing::warn!(%status, "AIOStreams returned non-success status");
        return Err(AppError::Internal);
    }
    let created = res
        .json::<CreateResponse>()
        .await
        .ok()
        .and_then(|r| r.data)
        .filter(|c| valid_aio_segment(&c.uuid) && valid_aio_segment(&c.encrypted_password))
        .ok_or_else(|| {
            tracing::warn!(%status, "AIOStreams refused the configuration");
            AppError::Internal
        })?;
    let manifest = format!(
        "{base}/stremio/{}/{}/manifest.json",
        created.uuid, created.encrypted_password
    );
    let sealed_password = state.data_key.seal(&password)?;
    let sealed_manifest = state.data_key.seal(&manifest)?;
    sqlx::query(
        "INSERT INTO user_aiostreams (user_id, uuid, password, manifest_url, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(user_id)
    .bind(&created.uuid)
    .bind(&sealed_password)
    .bind(&sealed_manifest)
    .bind(now_ms())
    .execute(&state.db)
    .await?;
    tracing::info!(user_id, "AIOStreams configuration created");
    load_existing(state, user_id, base).await
}
