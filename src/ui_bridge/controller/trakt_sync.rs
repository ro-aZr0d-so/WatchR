use super::AppController;
use crate::core::models::{ContentType, TraktSettings};
use crate::core::trakt::{self, ScrobbleAction, ScrobbleResult};
use chrono::Utc;
use serde_json::json;
use std::sync::Arc;

impl AppController {
    async fn refresh_trakt_token_if_needed(
        self: &Arc<Self>,
        failed_access_token: Option<&str>,
    ) -> Option<TraktSettings> {
        let _guard = self.trakt_refresh_lock.lock().await;
        let current = self.current_settings().trakt;
        if !current.enabled
            || current.client_id.trim().is_empty()
            || current.client_secret.trim().is_empty()
            || current.refresh_token.trim().is_empty()
        {
            return None;
        }
        if let Some(failed) = failed_access_token {
            if current.access_token != failed && !current.access_token.trim().is_empty() {
                return Some(current);
            }
        } else if !trakt::token_needs_refresh(&current, Utc::now().timestamp()) {
            return Some(current);
        }

        match trakt::refresh_access_token(
            &current.client_id,
            &current.client_secret,
            &current.refresh_token,
        )
        .await
        {
            Ok(tok) => {
                let expires_at = tok.expires_at_unix(Utc::now().timestamp());
                let mut updated = current;
                updated.access_token = tok.access_token;
                updated.refresh_token = tok.refresh_token;
                updated.token_expires_at = expires_at;

                let cid = updated.client_id.clone();
                let csec = updated.client_secret.clone();
                let atok = updated.access_token.clone();
                let rtok = updated.refresh_token.clone();
                let uname = updated.username.clone();
                let _ = self
                    .run_store_write(move |store| {
                        store.update_settings(json!({
                            "trakt": {
                                "enabled": true,
                                "clientId": cid,
                                "clientSecret": csec,
                                "accessToken": atok,
                                "refreshToken": rtok,
                                "tokenExpiresAt": expires_at,
                                "username": uname,
                            }
                        }));
                    })
                    .await;
                Some(updated)
            }
            Err(err) => {
                tracing::warn!(target: "watchr::trakt", error = %err, "Échec du refresh OAuth Trakt");
                None
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_trakt_scrobble(
        self: &Arc<Self>,
        action: ScrobbleAction,
        media_type: ContentType,
        media_id: String,
        season: Option<i64>,
        episode: Option<i64>,
        pos: f64,
        dur: f64,
    ) {
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            let mut trakt_cfg = ctrl.current_settings().trakt;
            if !trakt_cfg.enabled || !media_id.starts_with("tt") || dur <= 0.0 {
                return;
            }
            if trakt::token_needs_refresh(&trakt_cfg, Utc::now().timestamp()) {
                if let Some(refreshed) = ctrl.refresh_trakt_token_if_needed(None).await {
                    trakt_cfg = refreshed;
                }
            }
            if trakt::scrobble(
                &trakt_cfg,
                action,
                media_type.clone(),
                &media_id,
                season,
                episode,
                pos,
                dur,
            )
            .await
                == ScrobbleResult::Unauthorized
            {
                let failed = trakt_cfg.access_token.clone();
                if let Some(refreshed) = ctrl.refresh_trakt_token_if_needed(Some(&failed)).await {
                    let _ = trakt::scrobble(
                        &refreshed,
                        action,
                        media_type,
                        &media_id,
                        season,
                        episode,
                        pos,
                        dur,
                    )
                    .await;
                }
            }
        });
    }
}
