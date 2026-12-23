use super::super::{apply_addons_view, AppController};
use crate::core::store::scrub_secrets_from_text;
use crate::core::trakt::{self, TraktPollResult};
use crate::{MainWindow, SettingsData};
use chrono::Utc;
use serde_json::json;
use slint::ComponentHandle;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

impl AppController {
    pub(super) fn bind_addons_and_settings_callbacks(self: &Arc<Self>, ui: &MainWindow) {
        {
            let weak = ui.as_weak();
            ui.on_filter_addons(move || {
                if let Some(ui) = weak.upgrade() {
                    apply_addons_view(&ui);
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_install_addon(move |raw_url| {
                ctrl.install_addon_from_url(raw_url.to_string());
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_toggle_addon(move |id, enabled| {
                let c = Arc::clone(&ctrl);
                let id_str = id.to_string();
                ctrl.store_worker.enqueue(move || {
                    if let Ok(mut store) = c.store.lock() {
                        let _ = store.update_addon(&id_str, Some(enabled), None);
                    }
                    c.refresh_local_views();
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_refresh_addon(move |id| {
                let addon_opt = ctrl
                    .store
                    .lock()
                    .ok()
                    .and_then(|s| s.find_addon(id.as_str()));
                let Some(addon) = addon_opt else {
                    return;
                };
                let c = Arc::clone(&ctrl);
                ctrl.rt.spawn(async move {
                    match c.stremio.fetch_manifest(&addon.manifest_url).await {
                        Ok((_, _, manifest)) => {
                            let id_copy = addon.id.clone();
                            let _ = c
                                .run_store_write(move |store| {
                                    store.refresh_addon_manifest(&id_copy, manifest)
                                })
                                .await;
                            c.refresh_local_views();
                            c.show_toast("Manifeste rafraîchi.");
                        }
                        Err(e) => c.show_toast(scrub_secrets_from_text(&e, &addon.manifest_url)),
                    }
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_move_addon(move |id, delta| {
                let c = Arc::clone(&ctrl);
                let id_str = id.to_string();
                ctrl.store_worker.enqueue(move || {
                    if let Ok(mut store) = c.store.lock() {
                        let mut ids: Vec<String> = store
                            .list_public_addons()
                            .into_iter()
                            .map(|a| a.id)
                            .collect();
                        if let Some(pos) = ids.iter().position(|x| x == &id_str) {
                            let new_pos =
                                (pos as i32 + delta).clamp(0, ids.len() as i32 - 1) as usize;
                            if new_pos != pos {
                                let item = ids.remove(pos);
                                ids.insert(new_pos, item);
                                store.reorder_addons(&ids);
                            }
                        }
                    }
                    c.refresh_local_views();
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_remove_addon(move |id| {
                let c = Arc::clone(&ctrl);
                let id_str = id.to_string();
                ctrl.store_worker.enqueue(move || {
                    if let Ok(mut store) = c.store.lock() {
                        store.remove_addon(&id_str);
                    }
                    c.refresh_local_views();
                    c.show_toast("Addon supprimé.");
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_restore_cinemeta(move || {
                let c = Arc::clone(&ctrl);
                ctrl.store_worker.enqueue(move || {
                    if let Ok(mut store) = c.store.lock() {
                        store.restore_cinemeta_with(None);
                    }
                    c.refresh_local_views();
                    c.show_toast("Cinemeta restauré.");
                });
            });
        }

        {
            let ctrl = Arc::clone(self);
            ui.on_zoom_step(move |step| {
                let Some(ui) = ctrl.ui_weak.upgrade() else {
                    return;
                };
                let mut settings = ui.get_settings();
                let zoom = if step == 0 {
                    100
                } else {
                    i64::from(settings.interface_zoom)
                        + i64::from(step) * crate::ui_bridge::zoom::STEP
                };
                settings.interface_zoom = crate::ui_bridge::zoom::clamp_zoom(zoom) as i32;
                ui.set_settings(settings.clone());
                ui.invoke_save_settings(settings);
            });
        }
        ui.global::<crate::SettingsExtras>()
            .on_matches(|section, query| super::super::settings_search::matches(&section, &query));
        {
            let ctrl = Arc::clone(self);
            ui.on_save_settings(move |s: SettingsData| {
                let patch = json!({
                    "preferredQuality": s.preferred_quality.to_string(),
                    "defaultAudioLanguage": s.default_audio_language.to_string(),
                    "defaultSubtitleLanguage": s.default_subtitle_language.to_string(),
                    "subtitleScale": s.subtitle_scale.clamp(50, 250),
                    "subtitleColor": s.subtitle_color.to_string(),
                    "subtitlePos": s.subtitle_pos.clamp(80, 100),
                    "bufferProfile": s.buffer_profile.to_string(),
                    "autoPlayNextEpisode": s.auto_play_next_episode,
                    "autoSkipIntro": s.auto_skip_intro,
                    "deleteWatchedDownloads": s.delete_watched_downloads,
                    "respectAddonOrder": s.respect_addon_order,
                    "maxStreamSizeGb": s.max_stream_size_gb.clamp(0, 200),
                    "excludeHdr": s.exclude_hdr,
                    "excludeCam": s.exclude_cam,
                    "oledTheme": s.oled_theme,
                    "accentIndex": s.accent_index.clamp(0, 4),
                    "hardwareDecoding": s.hardware_decoding.to_string(),
                    "hdrToneMapping": s.hdr_tone_mapping,
                    "desktopNotifications": s.desktop_notifications,
                    "discordPresence": s.discord_presence,
                    "discordClientId": s.discord_client_id.trim().to_string(),
                    "interfaceZoom": s.interface_zoom,
                    "showSpotlight": s.show_spotlight,
                    "spotlightCatalog": s.spotlight_catalog.to_string(),
                });
                let spotlight_changed =
                    ctrl.current_settings().spotlight_catalog != s.spotlight_catalog.as_str();
                if let Some(ui) = ctrl.ui_weak.upgrade() {
                    crate::ui_bridge::zoom::apply(&ui, i64::from(s.interface_zoom));
                    ui.global::<crate::Theme>().set_oled_mode(s.oled_theme);
                    ui.global::<crate::Theme>()
                        .set_accent_index(s.accent_index.clamp(0, 4));
                }
                let c = Arc::clone(&ctrl);
                ctrl.store_worker.enqueue(move || {
                    if let Ok(mut store) = c.store.lock() {
                        store.update_settings(patch);
                    }
                    c.show_toast("Préférences enregistrées.");
                    c.apply_desktop_settings();
                    if spotlight_changed {
                        c.load_discover();
                    }
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_export_backup(move |raw_path| {
                ctrl.export_backup_flow(raw_path.to_string());
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_open_logs(move || {
                #[cfg(not(target_os = "android"))]
                {
                    let _ = &ctrl;
                    crate::platform::desktop::open_local_folder(&crate::platform::paths::log_dir());
                }
                #[cfg(target_os = "android")]
                ctrl.show_toast("Sur Android, les logs sont disponibles via `adb logcat`.");
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_import_backup(move |raw_path| {
                ctrl.import_backup_flow(raw_path.to_string());
            });
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_start_trakt_auth(move |client_id, client_secret| {
                let cid = client_id.trim().to_string();
                let csec = client_secret.trim().to_string();
                if cid.is_empty() || csec.is_empty() {
                    ctrl.show_toast("Client ID et Client Secret Trakt requis.");
                    return;
                }
                let auth_gen = ctrl.trakt_auth_gen.fetch_add(1, Ordering::AcqRel) + 1;
                let c = Arc::clone(&ctrl);
                let w = weak.clone();
                ctrl.rt.spawn(async move {
                    match trakt::request_device_code(&cid).await {
                        Ok(dev) => {
                            if c.trakt_auth_gen.load(Ordering::Acquire) != auth_gen {
                                return;
                            }
                            let code = dev.user_code.clone();
                            let url = dev.verification_url.clone();
                            let w2 = w.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = w2.upgrade() {
                                    let mut tr = ui.get_trakt();
                                    tr.user_code = code.into();
                                    tr.verification_url = url.into();
                                    tr.status_message =
                                        "En attente d'autorisation dans votre navigateur...".into();
                                    ui.set_trakt(tr);
                                }
                            });

                            let mut interval = dev.interval.max(4);
                            let max_polls = (dev.expires_in / interval).min(60);
                            for _ in 0..max_polls {
                                tokio::time::sleep(Duration::from_secs(interval)).await;
                                if c.trakt_auth_gen.load(Ordering::Acquire) != auth_gen {
                                    return;
                                }
                                match trakt::poll_device_token(&cid, &csec, &dev.device_code).await
                                {
                                    Ok(TraktPollResult::Ok(tok)) => {
                                        let uname = trakt::fetch_username(&cid, &tok.access_token)
                                            .await
                                            .unwrap_or_else(|| "trakt".into());
                                        let cid_save = cid.clone();
                                        let csec_save = csec.clone();
                                        let expires_at =
                                            tok.expires_at_unix(Utc::now().timestamp());
                                        let _ = c
                                            .run_store_write(move |store| {
                                                store.update_settings(json!({
                                                    "trakt": {
                                                        "enabled": true,
                                                        "clientId": cid_save,
                                                        "clientSecret": csec_save,
                                                        "accessToken": tok.access_token,
                                                        "refreshToken": tok.refresh_token,
                                                        "tokenExpiresAt": expires_at,
                                                        "username": uname,
                                                    }
                                                }));
                                            })
                                            .await;
                                        c.refresh_local_views();
                                        c.show_toast("Compte Trakt connecté !");
                                        return;
                                    }
                                    Ok(TraktPollResult::Pending) => continue,
                                    Ok(TraktPollResult::SlowDown) => {
                                        interval = (interval + 5).min(60);
                                        continue;
                                    }
                                    Ok(TraktPollResult::Expired) | Err(_) => break,
                                }
                            }
                            if c.trakt_auth_gen.load(Ordering::Acquire) == auth_gen {
                                c.show_toast("Autorisation Trakt expirée.");
                            }
                        }
                        Err(err) => {
                            if c.trakt_auth_gen.load(Ordering::Acquire) == auth_gen {
                                c.show_toast(err);
                            }
                        }
                    }
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_disconnect_trakt(move || {
                ctrl.trakt_auth_gen.fetch_add(1, Ordering::AcqRel);
                let c = Arc::clone(&ctrl);
                ctrl.store_worker.enqueue(move || {
                    if let Ok(mut store) = c.store.lock() {
                        store.update_settings(json!({
                            "trakt": {
                                "enabled": false,
                                "clientId": "",
                                "clientSecret": "",
                                "accessToken": "",
                                "refreshToken": "",
                                "tokenExpiresAt": 0,
                                "username": "",
                            }
                        }));
                    }
                    c.refresh_local_views();
                    c.show_toast("Trakt déconnecté.");
                });
            });
        }
    }
}
