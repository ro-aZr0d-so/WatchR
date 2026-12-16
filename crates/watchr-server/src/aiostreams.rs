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
    Ok(existing.map(|(uuid, password, manifest)| account(base, uuid, password, manifest)))
}

/// The user's account, created on first call. `None` when no instance is configured.
pub async fn ensure(state: &AppState, user_id: i64) -> AppResult<Option<AioStreamsAccount>> {
    let Some(base) = state.cfg.aiostreams_url.as_deref() else {
        return Ok(None);
    };
    if let Some(acc) = load_existing(state, user_id, base).await? {
        return Ok(Some(acc));
    }
    // Double-checked under lock so already-provisioned users never wait on another user's HTTP call.
    let _creating = state.aiostreams_lock.lock().await;
    if let Some(acc) = load_existing(state, user_id, base).await? {
        return Ok(Some(acc));
    }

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
    sqlx::query(
        "INSERT INTO user_aiostreams (user_id, uuid, password, manifest_url, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(user_id)
    .bind(&created.uuid)
    .bind(&password)
    .bind(&manifest)
    .bind(now_ms())
    .execute(&state.db)
    .await?;
    tracing::info!(user_id, "AIOStreams configuration created");
    load_existing(state, user_id, base).await
}
