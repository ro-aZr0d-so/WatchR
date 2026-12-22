use super::super::playback::next_track_id;
use super::super::{apply_fullscreen, close_player_ui, set_cursor_visible, AppController};
use crate::player::engine::clamp_sub_scale;
use crate::MainWindow;
use serde_json::json;
use slint::ComponentHandle;
use std::sync::Arc;
use watchr_shared::ws::ClientEvent;

impl AppController {
    pub(super) fn bind_player_callbacks(self: &Arc<Self>, ui: &MainWindow) {
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_player_close(move || {
                let _ = ctrl.cancel_stream_open_task();
                let state = ctrl.player.get_state();
                ctrl.finish_active_session(&state, true);
                ctrl.leave_party();
                let player = Arc::clone(&ctrl.player);
                ctrl.rt.spawn_blocking(move || {
                    let _ = player.stop();
                });
                if let Some(ui) = weak.upgrade() {
                    ui.set_detail_resolving_stream(false);
                    close_player_ui(&ui);
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_player_switch_stream(move |idx| {
                if idx >= 0 {
                    let pos = ctrl.player.get_state().time_pos;
                    let resume = (pos > 5.0).then_some(pos);
                    ctrl.launch_stream_index(idx as usize, resume, true);
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_player_toggle_pause(move || {
                if !ctrl.party_allows_local_control() {
                    return;
                }
                let c = Arc::clone(&ctrl);
                ctrl.rt.spawn_blocking(move || {
                    let before = c.player.get_state();
                    if c.player.toggle_pause().ok {
                        let position_secs = before.time_pos;
                        c.party_after_local(if before.paused {
                            ClientEvent::Play { position_secs }
                        } else {
                            ClientEvent::Pause { position_secs }
                        });
                    }
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_player_seek_relative(move |secs| {
                if !ctrl.party_allows_local_control() {
                    return;
                }
                let c = Arc::clone(&ctrl);
                ctrl.rt.spawn_blocking(move || {
                    let target = (c.player.get_state().time_pos + secs as f64).max(0.0);
                    if c.player.seek(secs as f64, "relative").ok {
                        c.party_after_local(ClientEvent::Seek {
                            position_secs: target,
                        });
                    }
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_player_seek_absolute(move |secs| {
                if !ctrl.party_allows_local_control() {
                    return;
                }
                let c = Arc::clone(&ctrl);
                ctrl.rt.spawn_blocking(move || {
                    if c.player.seek(secs as f64, "absolute").ok {
                        c.party_after_local(ClientEvent::Seek {
                            position_secs: secs as f64,
                        });
                    }
                });
            });
        }
        {
            let p = Arc::clone(&self.player);
            let rt = self.rt.clone();
            ui.on_player_set_volume(move |vol| {
                let p2 = Arc::clone(&p);
                rt.spawn_blocking(move || {
                    if vol > 0 && p2.get_state().muted {
                        let _ = p2.set_muted(false);
                    }
                    let _ = p2.set_volume(vol as f64);
                });
            });
        }
        {
            let p = Arc::clone(&self.player);
            let rt = self.rt.clone();
            ui.on_player_toggle_mute(move || {
                let muted = p.get_state().muted;
                let p2 = Arc::clone(&p);
                rt.spawn_blocking(move || {
                    let _ = p2.set_muted(!muted);
                });
            });
        }
        {
            let p = Arc::clone(&self.player);
            let rt = self.rt.clone();
            let ctrl = Arc::clone(self);
            ui.on_player_select_audio(move |id| {
                let p2 = Arc::clone(&p);
                rt.spawn_blocking(move || {
                    let _ = p2.set_audio_track(id as i64);
                });
                ctrl.remember_track_language("audio", Some(id as i64));
            });
        }
        {
            let p = Arc::clone(&self.player);
            let rt = self.rt.clone();
            let ctrl = Arc::clone(self);
            ui.on_player_select_subtitle(move |id| {
                let p2 = Arc::clone(&p);
                rt.spawn_blocking(move || {
                    let val = if id <= 0 { json!("no") } else { json!(id) };
                    let _ = p2.set_subtitle_track(val);
                });
                ctrl.remember_track_language("subtitle", (id > 0).then_some(id as i64));
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_player_cycle_speed(move || {
                if ctrl.party_active() {
                    ctrl.show_toast("Vitesse verrouillée à 1x pendant une Watch Party.");
                    return;
                }
                let cur = ctrl.player.get_state().speed;
                let next = if cur < 1.15 {
                    1.25
                } else if cur < 1.4 {
                    1.5
                } else if cur < 1.9 {
                    2.0
                } else {
                    1.0
                };
                let p2 = Arc::clone(&ctrl.player);
                ctrl.rt.spawn_blocking(move || {
                    let _ = p2.set_speed(next);
                });
            });
        }
        {
            let weak = ui.as_weak();
            ui.on_player_cursor_visible(move |visible| {
                if let Some(ui) = weak.upgrade() {
                    set_cursor_visible(&ui, visible);
                }
            });
            let weak = ui.as_weak();
            ui.on_player_toggle_fullscreen(move || {
                if let Some(ui) = weak.upgrade() {
                    let currently_fs = crate::platform::window::is_fullscreen(ui.window());
                    apply_fullscreen(&ui, !currently_fs);
                }
            });
        }
        {
            let p = Arc::clone(&self.player);
            let rt = self.rt.clone();
            let ctrl = Arc::clone(self);
            ui.on_player_adjust(move |action, value| {
                let state = p.get_state();
                let value = f64::from(value);
                let p2 = Arc::clone(&p);
                match action.as_str() {
                    "audio-cycle" => {
                        if let Some(id) = next_track_id(&state.audio_tracks, false) {
                            rt.spawn_blocking(move || p2.set_audio_track(id));
                            ctrl.remember_track_language("audio", Some(id));
                        }
                    }
                    "sub-cycle" => {
                        let next = next_track_id(&state.subtitle_tracks, true);
                        let target = next.map_or(json!("no"), |id| json!(id));
                        rt.spawn_blocking(move || p2.set_subtitle_track(target));
                        ctrl.remember_track_language("subtitle", next);
                    }
                    "sub-delay" => {
                        let delay = state.sub_delay + value;
                        rt.spawn_blocking(move || p2.set_sub_delay(delay));
                    }
                    "sub-scale" => {
                        let scale = clamp_sub_scale(state.sub_scale + value);
                        rt.spawn_blocking(move || p2.set_sub_scale(scale));
                    }
                    "audio-delay" => {
                        let delay = state.audio_delay + value;
                        rt.spawn_blocking(move || p2.set_audio_delay(delay));
                    }
                    "sub-pos" => {
                        let next = state.sub_pos + value.round() as i64;
                        rt.spawn_blocking(move || p2.set_sub_pos(next));
                    }
                    "aspect-cycle" => {
                        let c = Arc::clone(&ctrl);
                        rt.spawn_blocking(move || {
                            let (mode, res) = p2.cycle_aspect_ratio();
                            if res.ok {
                                c.show_toast(format!("Format vidéo : {mode}"));
                            }
                        });
                    }
                    "night-audio" => {
                        let c = Arc::clone(&ctrl);
                        rt.spawn_blocking(move || {
                            let (on, res) = p2.toggle_night_audio();
                            if res.ok {
                                c.show_toast(if on {
                                    "Mode nuit audio activé (dialogues renforcés)."
                                } else {
                                    "Mode nuit audio désactivé."
                                });
                            }
                        });
                    }
                    "screenshot" => {
                        let c = Arc::clone(&ctrl);
                        rt.spawn_blocking(move || match p2.take_screenshot() {
                            Ok(path) => c.show_toast(format!("Capture enregistrée : {path}")),
                            Err(err) => c.show_toast(err),
                        });
                    }
                    "chapter-prev" | "chapter-next" => {
                        if !ctrl.party_allows_local_control() {
                            return;
                        }
                        let delta = if action == "chapter-next" { 1 } else { -1 };
                        let c = Arc::clone(&ctrl);
                        rt.spawn_blocking(move || {
                            if let (Some(target), _) = p2.seek_chapter(delta) {
                                c.party_after_local(ClientEvent::Seek {
                                    position_secs: target,
                                });
                            }
                        });
                    }
                    "fallback-stream" if value >= 0.0 => {
                        let resume = (state.time_pos > 5.0).then_some(state.time_pos);
                        ctrl.launch_stream_index(value as usize, resume, true);
                    }
                    _ => {}
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_player_next_episode(move || {
                if !ctrl.party_allows_episode_change() {
                    return;
                }
                let next_ep = ctrl
                    .active_session
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().and_then(|s| s.next_episode.clone()));
                if let Some(ep) = next_ep {
                    let state = ctrl.player.get_state();
                    ctrl.finish_active_session(&state, false);
                    ctrl.play_episode_auto(ep);
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_player_open_external(move || {
                let req_opt = ctrl.last_open_request.lock().ok().and_then(|g| g.clone());
                let Some(mut req) = req_opt else {
                    return;
                };
                let state = ctrl.player.get_state();
                ctrl.finish_active_session(&state, true);
                ctrl.leave_party();
                if state.time_pos > 2.0 {
                    req.start_time = Some(state.time_pos);
                }
                req.external_window = Some(true);
                let player = Arc::clone(&ctrl.player);
                let c = Arc::clone(&ctrl);
                ctrl.rt.spawn_blocking(move || {
                    let res = player.open(req, "");
                    if !res.ok {
                        if let Some(e) = res.error {
                            c.show_toast(e);
                        }
                    }
                });
                if let Some(ui) = weak.upgrade() {
                    close_player_ui(&ui);
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_player_load_local_subtitle(move |path| {
                let path_str = path.to_string();
                let player = Arc::clone(&ctrl.player);
                let c = Arc::clone(&ctrl);
                ctrl.rt.spawn_blocking(move || {
                    let res = player.add_external_subtitle(&path_str);
                    if res.ok {
                        c.show_toast("Sous-titres locaux chargés.");
                    } else if let Some(err) = res.error {
                        c.show_toast(err);
                    }
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_player_browse_local_subtitle(move || {
                let player = Arc::clone(&ctrl.player);
                let c = Arc::clone(&ctrl);
                ctrl.rt.spawn_blocking(move || {
                    match crate::platform::desktop::pick_subtitle_open_path() {
                        crate::platform::desktop::DialogPick::Selected(path) => {
                            let res = player.add_external_subtitle(&path.to_string_lossy());
                            if res.ok {
                                c.show_toast("Sous-titres locaux chargés.");
                            } else if let Some(err) = res.error {
                                c.show_toast(err);
                            }
                        }
                        crate::platform::desktop::DialogPick::Cancelled => {}
                        crate::platform::desktop::DialogPick::Unavailable => {
                            c.show_toast(
                                "Sélecteur indisponible : collez le chemin du fichier sous-titre.",
                            );
                        }
                    }
                });
            });
        }
    }
}
