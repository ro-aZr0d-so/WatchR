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
    }
}
