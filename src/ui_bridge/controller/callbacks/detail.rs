use super::super::detail::pick_best_stream_index;
use super::super::AppController;
use crate::core::models::EpisodeVideo;
use crate::ui_bridge::formatters::episode_to_item;
use crate::MainWindow;
use serde_json::json;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;

impl AppController {
    pub(super) fn bind_detail_callbacks(self: &Arc<Self>, ui: &MainWindow) {
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_detail_select_season(move |season| {
                let eps = {
                    let Ok(guard) = ctrl.detail.lock() else {
                        return;
                    };
                    let Some(ctx) = guard.as_ref() else {
                        return;
                    };
                    let mut list: Vec<EpisodeVideo> = ctx
                        .all_episodes
                        .iter()
                        .filter(|e| e.season.unwrap_or(1) as i32 == season)
                        .cloned()
                        .collect();
                    list.sort_by_key(|e| e.episode.unwrap_or(0));
                    (list, ctx.media_id.clone())
                };
                let (eps, media_id) = eps;
                let ep_progress = ctrl.episode_progress(&media_id);
                let first_id = eps.first().map(|e| e.id.clone()).unwrap_or_default();
                let first_ep_num = eps.first().and_then(|e| e.episode).map(|e| e as i32);
                let can_resume = ctrl
                    .resume_seconds_for(&media_id, Some(season), first_ep_num)
                    .is_some();
                let ui_eps: Vec<_> = eps
                    .iter()
                    .map(|ep| episode_to_item(ep, &ep_progress))
                    .collect();
                if let Some(ui) = weak.upgrade() {
                    ui.set_detail_episodes(ModelRc::from(Rc::new(VecModel::from(ui_eps))));
                    ui.set_detail_selected_episode_id(first_id.clone().into());
                    ui.set_detail_can_resume(can_resume);
                }
                if !first_id.is_empty() {
                    ctrl.reload_streams_for_video(first_id, false);
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_detail_select_episode(move |ep| {
                let media_id = ctrl
                    .detail
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|c| c.media_id.clone()))
                    .unwrap_or_default();
                let can_resume = ctrl
                    .resume_seconds_for(&media_id, Some(ep.season), Some(ep.episode))
                    .is_some();
                if let Some(ui) = weak.upgrade() {
                    ui.set_detail_can_resume(can_resume);
                }
                ctrl.reload_streams_for_video(ep.id.to_string(), false);
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_detail_trailer(move || {
                let yt = ctrl.detail.lock().ok().and_then(|g| {
                    g.as_ref()
                        .and_then(|c| c.meta.as_ref())
                        .and_then(|m| Some((m.youtube_trailer_id()?, m.name.clone())))
                });
                match yt {
                    Some((id, title)) => ctrl.open_trailer(&id, &title),
                    None => ctrl.show_toast("Aucune bande-annonce disponible."),
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_detail_refresh_streams(move || {
                let video_id = ctrl
                    .detail
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|c| c.selected_episode_id.clone()))
                    .unwrap_or_default();
                if !video_id.is_empty() {
                    ctrl.reload_streams_for_video(video_id, true);
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_detail_toggle_episode_watched(move |ep| {
                let snapshot = ctrl.detail.lock().ok().and_then(|g| {
                    let ctx = g.as_ref()?;
                    let meta = ctx.meta.as_ref()?;
                    Some((
                        ctx.media_type.clone(),
                        ctx.media_id.clone(),
                        meta.name.clone(),
                        meta.poster.clone(),
                        meta.background.clone(),
                    ))
                });
                let Some((mtype, media_id, name, poster, background)) = snapshot else {
                    return;
                };
                let watched = !ep.watched;
                let key = format!("{mtype}:{media_id}:{}:{}", ep.season, ep.episode);
                let payload = json!({
                    "mediaId": media_id,
                    "type": mtype,
                    "name": name,
                    "poster": poster,
                    "background": background,
                    "season": ep.season,
                    "episode": ep.episode,
                    "episodeTitle": ep.title.as_str(),
                    "currentTime": 100.0,
                    "duration": 100.0,
                    "watched": true,
                });
                let ep_id = ep.id.to_string();
                let c = Arc::clone(&ctrl);
                let w = weak.clone();
                ctrl.store_worker.enqueue(move || {
                    let saved = c.store.lock().ok().is_some_and(|mut s| {
                        if watched {
                            s.upsert_progress(payload).is_ok()
                        } else {
                            s.remove_progress(&key);
                            true
                        }
                    });
                    if !saved {
                        c.show_toast("Impossible d'enregistrer la progression.");
                        return;
                    }
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(ui) = w.upgrade() else {
                            return;
                        };
                        let model = ui.get_detail_episodes();
                        for i in 0..model.row_count() {
                            let Some(mut row) = model.row_data(i) else {
                                continue;
                            };
                            if row.id == ep_id.as_str() {
                                row.watched = watched;
                                row.progress_ratio = if watched { 1.0 } else { 0.0 };
                                model.set_row_data(i, row);
                            }
                        }
                    });
                    c.refresh_local_views();
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_detail_mark_season_watched(move |season| {
                let gen = ctrl.detail_gen.load(Ordering::Acquire);
                let snapshot = ctrl.detail.lock().ok().and_then(|g| {
                    let ctx = g.as_ref()?;
                    let meta = ctx.meta.as_ref()?;
                    let mut eps: Vec<EpisodeVideo> = ctx
                        .all_episodes
                        .iter()
                        .filter(|e| e.season.unwrap_or(1) as i32 == season)
                        .cloned()
                        .collect();
                    eps.sort_by_key(|e| e.episode.unwrap_or(0));
                    Some((
                        ctx.media_type.clone(),
                        ctx.media_id.clone(),
                        meta.name.clone(),
                        meta.poster.clone(),
                        meta.background.clone(),
                        eps,
                    ))
                });
                let Some((mtype, media_id, name, poster, background, eps)) = snapshot else {
                    return;
                };
                if eps.is_empty() {
                    return;
                }
                let payloads: Vec<_> = eps
                    .iter()
                    .map(|ep| {
                        json!({
                            "mediaId": media_id,
                            "type": mtype,
                            "name": name,
                            "poster": poster,
                            "background": background,
                            "season": ep.season.unwrap_or(i64::from(season)),
                            "episode": ep.episode.unwrap_or(1),
                            "episodeTitle": ep.display_title(),
                            "currentTime": 100.0,
                            "duration": 100.0,
                        })
                    })
                    .collect();

                let c = Arc::clone(&ctrl);
                let w = weak.clone();
                ctrl.store_worker.enqueue(move || {
                    if let Ok(mut store) = c.store.lock() {
                        let _ = store.upsert_progress_batch(payloads);
                    }
                    if c.detail_gen.load(Ordering::Acquire) == gen {
                        let ep_progress = c.episode_progress(&media_id);
                        let w2 = w.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = w2.upgrade() {
                                if ui.get_detail_selected_season() == season {
                                    let ui_eps: Vec<_> = eps
                                        .iter()
                                        .map(|ep| episode_to_item(ep, &ep_progress))
                                        .collect();
                                    ui.set_detail_episodes(ModelRc::from(Rc::new(VecModel::from(
                                        ui_eps,
                                    ))));
                                    ui.set_detail_can_resume(false);
                                }
                            }
                        });
                    }
                    c.refresh_local_views();
                    c.show_toast(format!("Saison {season} marquée comme vue."));
                });
            });
        }

        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_detail_play_best(move || {
                let (best_idx, err_msg) = {
                    let Ok(guard) = ctrl.detail.lock() else {
                        return;
                    };
                    let Some(ctx) = guard.as_ref() else {
                        return;
                    };
                    (
                        pick_best_stream_index(&ctx.all_streams),
                        ctx.last_stream_error.clone(),
                    )
                };
                if let Some(idx) = best_idx {
                    let resume_at = ctrl.current_detail_resume_seconds();
                    ctrl.launch_stream_index(idx, resume_at, false);
                } else {
                    let msg = if !err_msg.is_empty() {
                        err_msg
                    } else {
                        "Aucune source jouable trouvée : vérifiez vos addons dans l'onglet Addons."
                            .into()
                    };
                    if let Some(ui) = weak.upgrade() {
                        ui.set_detail_stream_error(msg.clone().into());
                    }
                    ctrl.show_toast(msg);
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_detail_play_stream(move |idx| {
                if idx >= 0 {
                    let resume_at = ctrl.current_detail_resume_seconds();
                    ctrl.launch_stream_index(idx as usize, resume_at, false);
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_detail_filter_streams(move |q, l, s| {
                ctrl.apply_stream_filters(q.as_str(), l.as_str(), s.as_str());
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_detail_download_stream(move |idx| {
                if idx < 0 {
                    return;
                }
                let idx = idx as usize;
                let Some((key, media_id, title, poster, season, episode)) =
                    ctrl.current_detail_offline_key()
                else {
                    return;
                };
                let (media_type, stream_opt, subtitles) = {
                    let Ok(g) = ctrl.detail.lock() else {
                        return;
                    };
                    let Some(ctx) = g.as_ref() else {
                        return;
                    };
                    let subs: Vec<crate::player::types::MpvExternalSubtitle> = ctx
                        .subtitles
                        .iter()
                        .take(3)
                        .map(|s| crate::player::types::MpvExternalSubtitle {
                            url: s.url.clone(),
                            title: s.title.clone(),
                            lang: s.lang.clone(),
                        })
                        .collect();
                    (
                        ctx.media_type.clone(),
                        ctx.all_streams.get(idx).cloned(),
                        subs,
                    )
                };
                let Some(stream) = stream_opt else {
                    return;
                };
                let Some(raw_url) = stream
                    .stream
                    .url
                    .clone()
                    .map(|u| u.trim().to_string())
                    .filter(|u| !u.is_empty())
                else {
                    ctrl.show_toast(
                        "Téléchargement hors-ligne disponible uniquement pour les sources HTTP directes.",
                    );
                    return;
                };
                let headers = stream
                    .stream
                    .behavior_hints
                    .as_ref()
                    .and_then(|h| h.proxy_headers.as_ref())
                    .map(|p| p.request.clone());
                let c = Arc::clone(&ctrl);
                let weak_start = ctrl.ui_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak_start.upgrade() {
                        ui.set_detail_offline_status("Préparation du téléchargement…".into());
                    }
                });
                let _ = key;
                ctrl.rt.spawn(async move {
                    let resolved = match c
                        .stremio
                        .resolve_playable_url(&raw_url, headers.as_ref())
                        .await
                    {
                        Ok(r) => r,
                        Err(err) => {
                            let w = c.ui_weak.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = w.upgrade() {
                                    ui.set_detail_offline_status("".into());
                                }
                            });
                            c.show_toast(format!("Téléchargement impossible : {err}"));
                            return;
                        }
                    };
                    let data_dir = crate::core::offline::default_offline_data_dir();
                    let w_prog = c.ui_weak.clone();
                    let meta = crate::core::offline::OfflineMeta {
                        media_id,
                        media_type,
                        title: title.clone(),
                        poster,
                        season,
                        episode,
                    };
                    let res = crate::core::offline::download_to_offline_detailed(
                        &data_dir,
                        meta,
                        &resolved.url,
                        (!resolved.headers.is_empty()).then_some(&resolved.headers),
                        &subtitles,
                        move |progress| {
                            let label = crate::core::offline::format_download_status(&progress);
                            let w = w_prog.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = w.upgrade() {
                                    ui.set_detail_offline_status(label.into());
                                }
                            });
                        },
                    )
                    .await;
                    let w_done = c.ui_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w_done.upgrade() {
                            ui.set_detail_offline_status("".into());
                        }
                    });
                    match res {
                        Ok(_) => {
                            c.refresh_detail_offline();
                            c.refresh_local_views();
                            c.show_toast(format!("{title} enregistré hors-ligne."));
                        }
                        Err(err) => {
                            c.show_toast(crate::core::store::scrub_secrets_from_text(
                                &err,
                                &resolved.url,
                            ));
                        }
                    }
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_detail_play_offline(move || {
                let Some((key, media_id, title, poster, season, episode)) =
                    ctrl.current_detail_offline_key()
                else {
                    return;
                };
                let data_dir = crate::core::offline::default_offline_data_dir();
                let Some(entry) = crate::core::offline::OfflineStore::open(&data_dir)
                    .find(&key)
                    .cloned()
                else {
                    ctrl.refresh_detail_offline();
                    ctrl.show_toast("Fichier hors-ligne introuvable.");
                    return;
                };
                let settings = ctrl.current_settings();
                let resume_secs = ctrl.current_detail_resume_seconds();
                let media_type = entry.media_type.clone();
                let background = ctrl
                    .detail
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().and_then(|d| d.meta.as_ref()?.background.clone()));
                let req = crate::player::types::MpvOpenRequest {
                    url: entry.file_path,
                    title: format!("{title} (Hors-ligne)"),
                    start_time: resume_secs,
                    local_subtitles: entry.subtitle_paths,
                    sub_scale: Some(crate::player::engine::clamp_sub_scale(
                        settings.subtitle_scale as f64 / 100.0,
                    )),
                    sub_color: Some(settings.subtitle_color),
                    sub_pos: Some(settings.subtitle_pos),
                    buffer_profile: Some(settings.buffer_profile),
                    hwdec: Some(settings.hardware_decoding),
                    tone_mapping: Some(settings.hdr_tone_mapping),
                    ..Default::default()
                };
                if let Ok(mut guard) = ctrl.active_session.lock() {
                    *guard = Some(super::super::ActiveMediaSession {
                        media_type,
                        media_id,
                        name: title.clone(),
                        poster,
                        background,
                        season,
                        episode,
                        episode_title: None,
                        stream_name: "Hors-ligne".into(),
                        next_episode: None,
                        last_saved_at: std::time::Instant::now(),
                        last_scrobble_paused: None,
                        auto_skipped_target: None,
                        next_ep_prefetched: false,
                        active_stream_index: None,
                        auto_fallback: false,
                        stall_since: None,
                        offline_key: Some(key.clone()),
                    });
                }
                let weak = ctrl.ui_weak.clone();
                let init_title = req.title.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_player_open(true);
                        let ps = crate::ui_bridge::formatters::playback_state_to_ui(
                            &crate::player::types::MpvPlaybackState {
                                status: "starting".into(),
                                title: init_title,
                                buffering: true,
                                ..Default::default()
                            },
                            false,
                            "",
                            -1,
                        );
                        ui.set_player_state(ps);
                    }
                });
                let player = Arc::clone(&ctrl.player);
                let c = Arc::clone(&ctrl);
                ctrl.rt.spawn_blocking(move || {
                    let res = player.open(req, "");
                    if !res.ok {
                        if let Some(err) = res.error {
                            c.show_toast(err);
                        }
                    }
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_detail_delete_offline(move || {
                let Some((key, ..)) = ctrl.current_detail_offline_key() else {
                    return;
                };
                let data_dir = crate::core::offline::default_offline_data_dir();
                match crate::core::offline::OfflineStore::open(&data_dir).remove(&key) {
                    Ok(true) => {
                        ctrl.refresh_detail_offline();
                        ctrl.refresh_local_views();
                        ctrl.show_toast("Fichier hors-ligne supprimé.");
                    }
                    Ok(false) => ctrl.refresh_detail_offline(),
                    Err(err) => ctrl.show_toast(err),
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_detail_cancel_offline(move || {
                let Some((key, ..)) = ctrl.current_detail_offline_key() else {
                    return;
                };
                if crate::core::offline::cancel_download(&key) {
                    ctrl.show_toast("Annulation du téléchargement…");
                }
            });
        }
    }
}
