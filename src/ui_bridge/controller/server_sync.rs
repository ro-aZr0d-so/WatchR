//! Account on a self-hosted watchr-server and background sync of progress and
//! library. Without a configured server none of this runs: the app stays 100 %
//! local.

use super::AppController;
use crate::core::cloud_sync::{build_pushes, history_to_progress, watchlist_to_library};
use crate::core::models::WatchrServerSettings;
use crate::core::store::scrub_secrets_from_text;
use crate::core::watchr_server::{ApiError, ServerApi};
use crate::ui_bridge::formatters::server_to_ui;
use chrono::Utc;
use serde_json::json;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use watchr_shared::sync::{HistoryItem, WatchlistItem};

const SYNC_INTERVAL: Duration = Duration::from_secs(300);
const FIRST_SYNC_DELAY: Duration = Duration::from_secs(4);
const MAX_PULL_PAGES: usize = 50;

impl AppController {
    pub(super) fn server_session(&self) -> WatchrServerSettings {
        self.current_settings().watchr_server
    }

    /// Read-modify-write of the stored session in one store job, so concurrent
    /// tasks (sync, friends, realtime) never write back stale tokens.
    pub(super) async fn update_server_session(
        self: &Arc<Self>,
        change: impl FnOnce(&mut WatchrServerSettings) + Send + 'static,
    ) -> WatchrServerSettings {
        self.run_store_write(move |store| {
            let mut session = store.typed_settings().watchr_server;
            change(&mut session);
            let value = serde_json::to_value(&session).unwrap_or_default();
            store.update_settings(json!({ "watchrServer": value }));
            session
        })
        .await
        .unwrap_or_default()
    }

    /// Updates the settings card. While disconnected, what the user is typing
    /// in the URL and username fields is kept.
    pub(super) fn show_server_state(self: &Arc<Self>, status: &str, busy: bool) {
        let session = self.server_session();
        let status = status.to_string();
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut next = server_to_ui(&session, &status, busy);
            let typed = ui.get_server();
            next.totp_code = typed.totp_code.clone();
            if next.connected && !next.totp_enabled {
                next.totp_secret = typed.totp_secret.clone();
                next.totp_uri = typed.totp_uri.clone();
            }
            if !next.connected {
                next.needs_totp = typed.needs_totp;
                if !typed.url.is_empty() {
                    next.url = typed.url;
                }
                if !typed.username.is_empty() {
                    next.username = typed.username;
                }
                // Keep what was typed on the login screen across status updates.
                next.password = typed.password;
            }
            ui.set_server(next);
        });
    }

    /// Logs in, or creates the account when `register` is set, then syncs.
    pub(super) fn connect_server(
        self: &Arc<Self>,
        url: String,
        username: String,
        password: String,
        totp_code: String,
        register: bool,
    ) {
        let ctrl = Arc::clone(self);
        self.show_server_state("Connexion…", true);
        self.rt.spawn(async move {
            let api = match ServerApi::new(&url) {
                Ok(api) => api,
                Err(err) => return ctrl.show_server_state(&err, false),
            };
            let username = username.trim().to_string();
            let result = if register {
                api.register(&username, &password).await
            } else {
                let code = Some(totp_code.trim()).filter(|c| !c.is_empty());
                api.login(&username, &password, code).await
            };
            let auth = match result {
                Ok(auth) => auth,
                Err(ApiError::Unauthorized) if !totp_code.trim().is_empty() => {
                    return ctrl
                        .show_server_state("Code de double authentification incorrect.", false);
                }
                Err(ApiError::Unauthorized) => {
                    return ctrl.show_server_state("Identifiant ou mot de passe incorrect.", false);
                }
                Err(ApiError::TotpRequired) => {
                    ctrl.show_server_state(
                        "Saisis le code à 6 chiffres de ton application d'authentification.",
                        false,
                    );
                    let weak = ctrl.ui_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            let mut s = ui.get_server();
                            s.needs_totp = true;
                            ui.set_server(s);
                        }
                    });
                    return;
                }
                Err(err) => {
                    let msg = scrub_secrets_from_text(&err.to_string(), "");
                    return ctrl.show_server_state(&msg, false);
                }
            };
            let session = WatchrServerSettings {
                url: api.base_url().to_string(),
                username: auth.user.username,
                friend_code: auth.user.friend_code,
                user_id: auth.user.id,
                access_token: auth.tokens.access_token,
                refresh_token: auth.tokens.refresh_token,
                invisible: auth.user.invisible,
                cursor: 0,
                last_push_ms: 0,
                last_sync_ms: 0,
                login_dismissed: false,
                role: auth.user.role.as_str().to_string(),
                shared_addons_at: 0,
                published_addons_hash: String::new(),
                aiostreams_manifest: String::new(),
                totp_enabled: auth.user.totp_enabled,
            };
            let stored = session.clone();
            let can_addons = stored.can_manage_addons();
            ctrl.update_server_session(move |s| *s = stored).await;
            let weak = ctrl.ui_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_show_login(false);
                    let mut s = ui.get_server();
                    s.needs_totp = false;
                    s.totp_code = "".into();
                    ui.set_server(s);
                    if !can_addons && ui.get_current_page() == "addons" {
                        ui.set_current_page("discover".into());
                    }
                }
            });
            ctrl.show_toast(format!(
                "Connecté au serveur WatchR ({})",
                session.friend_code
            ));
            ctrl.run_server_sync(true).await;
            ctrl.on_server_connected();
        });
    }

    /// Starts two-factor setup: shows the secret to add to an authenticator app.
    pub(super) fn totp_setup(self: &Arc<Self>) {
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            match ctrl
                .friends_call(|api, t| async move { api.totp_setup(t).await })
                .await
            {
                Ok(setup) => {
                    let weak = ctrl.ui_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            let mut s = ui.get_server();
                            s.totp_secret = setup.secret.into();
                            s.totp_uri = setup.otpauth_uri.into();
                            s.totp_code = "".into();
                            ui.set_server(s);
                        }
                    });
                }
                Err(err) => ctrl.show_toast(scrub_secrets_from_text(&err, "")),
            }
        });
    }

    /// Confirms a pending setup (`enable`) or turns two-factor login off.
    pub(super) fn totp_set(self: &Arc<Self>, enable: bool, code: String) {
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            let res = ctrl
                .friends_call(|api, t| {
                    let code = code.clone();
                    async move { api.totp_set(t, enable, &code).await }
                })
                .await;
            match res {
                Ok(()) => {
                    ctrl.update_server_session(move |s| s.totp_enabled = enable)
                        .await;
                    let weak = ctrl.ui_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            let mut s = ui.get_server();
                            s.totp_enabled = enable;
                            s.totp_secret = "".into();
                            s.totp_uri = "".into();
                            s.totp_code = "".into();
                            ui.set_server(s);
                        }
                    });
                    ctrl.show_toast(if enable {
                        "Double authentification activée."
                    } else {
                        "Double authentification désactivée."
                    });
                }
                Err(err) => ctrl.show_toast(scrub_secrets_from_text(&err, "")),
            }
        });
    }

    pub(super) fn disconnect_server(self: &Arc<Self>) {
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            let _guard = ctrl.server_sync_lock.lock().await;
            let session = ctrl.server_session();
            if let Ok(api) = ServerApi::new(&session.url) {
                let _ = api.logout(&session.refresh_token).await;
            }
            ctrl.update_server_session(|s| {
                *s = WatchrServerSettings {
                    url: std::mem::take(&mut s.url),
                    username: std::mem::take(&mut s.username),
                    ..WatchrServerSettings::default()
                }
            })
            .await;
            let _ = ctrl
                .run_store_write(|store| store.clear_tombstones_until(i64::MAX))
                .await;
            ctrl.on_server_disconnected();
            ctrl.show_server_state("Déconnecté. Les données locales sont conservées.", false);
            ctrl.show_login_if_needed();
        });
    }

    /// Fire-and-forget sync (no-op when no server is configured).
    pub(super) fn spawn_server_sync(self: &Arc<Self>, manual: bool) {
        let ctrl = Arc::clone(self);
        self.rt
            .spawn(async move { ctrl.run_server_sync(manual).await });
    }

    async fn run_server_sync(self: &Arc<Self>, manual: bool) {
        if !self.server_session().is_connected() {
            return;
        }
        if manual {
            self.show_server_state("Synchronisation…", true);
        }
        match self.sync_with_server().await {
            Ok(changed) => {
                if changed > 0 {
                    self.refresh_local_views();
                }
                self.show_server_state("", false);
            }
            Err(err) => {
                let msg = scrub_secrets_from_text(&err, "");
                tracing::warn!(target: "watchr::server", error = %msg, "Synchronisation impossible");
                self.show_server_state(&msg, false);
            }
        }
    }

    pub(super) fn start_server_sync_loop(self: &Arc<Self>) {
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            tokio::time::sleep(FIRST_SYNC_DELAY).await;
            let mut tick = tokio::time::interval(SYNC_INTERVAL);
            loop {
                tick.tick().await;
                ctrl.run_server_sync(false).await;
            }
        });
    }

    /// Push local changes, then pull everything newer than the cursor.
    /// Returns how many local items changed.
    async fn sync_with_server(self: &Arc<Self>) -> Result<usize, String> {
        let _guard = self.server_sync_lock.lock().await;
        let mut session = self.server_session();
        if !session.is_connected() {
            return Ok(0);
        }
        let api = ServerApi::new(&session.url)?;
        let started = Utc::now().timestamp_millis();
        // Clamp `since` to `started` so a backward NTP clock step never skips local writes.
        let since = session.last_push_ms.min(started);
        let pushes = self
            .run_store_write(move |store| {
                store.repair_future_timestamps(started);
                let (progress, library) = store.changes_since(since);
                build_pushes(&progress, &library, &store.pending_tombstones())
            })
            .await?;

        let mut changed = 0;
        for push in &pushes {
            let res = self
                .authed(&api, &mut session, |token| api.push(token, push))
                .await?;
            changed += self
                .apply_remote(res.stale.history, res.stale.watchlist)
                .await;
        }
        let _ = self
            .run_store_write(move |store| store.clear_tombstones_until(started))
            .await;
        session.last_push_ms = started;

        for _ in 0..MAX_PULL_PAGES {
            let since = session.cursor;
            let page = self
                .authed(&api, &mut session, |token| api.pull(token, since))
                .await?;
            changed += self.apply_remote(page.history, page.watchlist).await;
            session.cursor = page.cursor;
            if !page.has_more {
                break;
            }
        }
        self.pull_shared_addons().await;
        let (cursor, last_push_ms) = (session.cursor, session.last_push_ms);
        self.update_server_session(move |s| {
            if s.is_connected() {
                s.cursor = cursor;
                s.last_push_ms = last_push_ms;
                s.last_sync_ms = Utc::now().timestamp_millis();
            }
        })
        .await;
        Ok(changed)
    }

    /// Runs `call` with the access token, refreshing it once on 401.
    pub(super) async fn authed<T, F, Fut>(
        self: &Arc<Self>,
        api: &ServerApi,
        session: &mut WatchrServerSettings,
        call: F,
    ) -> Result<T, String>
    where
        F: Fn(String) -> Fut,
        Fut: Future<Output = Result<T, ApiError>>,
    {
        match call(session.access_token.clone()).await {
            Err(ApiError::Unauthorized) => {
                self.refresh_server_session(api, session).await?;
                call(session.access_token.clone())
                    .await
                    .map_err(|e| e.to_string())
            }
            other => other.map_err(|e| e.to_string()),
        }
    }

    /// Refresh tokens rotate: the new pair is saved at once, or the session is lost.
    pub(super) async fn refresh_server_session(
        self: &Arc<Self>,
        api: &ServerApi,
        session: &mut WatchrServerSettings,
    ) -> Result<(), String> {
        let _guard = self.server_token_lock.lock().await;
        // Another task may have rotated the pair while we waited: adopt it.
        let latest = self.server_session();
        if latest.is_connected() && latest.refresh_token != session.refresh_token {
            session.access_token = latest.access_token;
            session.refresh_token = latest.refresh_token;
            return Ok(());
        }
        match api.refresh(&session.refresh_token).await {
            Ok(pair) => {
                session.access_token = pair.access_token.clone();
                session.refresh_token = pair.refresh_token.clone();
                self.update_server_session(move |s| {
                    s.access_token = pair.access_token;
                    s.refresh_token = pair.refresh_token;
                })
                .await;
                Ok(())
            }
            Err(ApiError::Unauthorized) => {
                let failed = std::mem::take(&mut session.refresh_token);
                session.access_token.clear();
                self.update_server_session(move |s| {
                    if s.refresh_token == failed {
                        s.access_token.clear();
                        s.refresh_token.clear();
                    }
                })
                .await;
                self.on_server_disconnected();
                Err("Session expirée : reconnecte-toi au serveur WatchR.".into())
            }
            Err(err) => Err(err.to_string()),
        }
    }

    async fn apply_remote(
        self: &Arc<Self>,
        history: Vec<HistoryItem>,
        watchlist: Vec<WatchlistItem>,
    ) -> usize {
        if history.is_empty() && watchlist.is_empty() {
            return 0;
        }
        self.run_store_write(move |store| {
            let h_batch: Vec<(String, Option<serde_json::Value>, i64)> = history
                .iter()
                .map(|h| {
                    (
                        h.item_key.clone(),
                        (!h.deleted).then(|| history_to_progress(h)),
                        h.updated_at,
                    )
                })
                .collect();
            let w_batch: Vec<(String, Option<serde_json::Value>, i64)> = watchlist
                .iter()
                .map(|w| {
                    (
                        w.item_key.clone(),
                        (!w.deleted).then(|| watchlist_to_library(w)),
                        w.updated_at,
                    )
                })
                .collect();
            store.apply_remote_batch(&h_batch, &w_batch)
        })
        .await
        .unwrap_or(0)
    }

    /// Hooks for the realtime layer (friends, presence, watch party).
    /// Shows the login screen at startup unless signed in, dismissed before,
    /// or compiled as a standalone build (`WATCHR_STANDALONE=1`).
    pub(super) fn show_login_if_needed(self: &Arc<Self>) {
        if parse_standalone_flag(option_env!("WATCHR_STANDALONE")) {
            return;
        }
        let session = self.server_session();
        if session.is_connected() || session.login_dismissed {
            return;
        }
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_show_login(true);
            }
        });
    }

    pub(super) fn dismiss_login(self: &Arc<Self>) {
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            ctrl.update_server_session(|s| s.login_dismissed = true)
                .await;
        });
    }

    pub(super) fn on_server_connected(self: &Arc<Self>) {
        self.start_realtime();
        self.check_for_update();
    }

    pub(super) fn on_server_disconnected(self: &Arc<Self>) {
        self.stop_realtime();
    }
}

fn parse_standalone_flag(val: Option<&str>) -> bool {
    matches!(val.map(str::trim), Some("1" | "true" | "TRUE"))
}

#[cfg(test)]
mod tests {
    use super::parse_standalone_flag;

    #[test]
    fn standalone_flag_parses_truthy_values() {
        assert!(parse_standalone_flag(Some("1")));
        assert!(parse_standalone_flag(Some("true")));
        assert!(parse_standalone_flag(Some(" TRUE ")));
        assert!(!parse_standalone_flag(Some("0")));
        assert!(!parse_standalone_flag(Some("false")));
        assert!(!parse_standalone_flag(Some("")));
        assert!(!parse_standalone_flag(None));
    }
}
