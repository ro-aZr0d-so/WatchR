use super::calendar::apply_calendar_view;
use super::detail::pick_best_stream_index;
use super::playback::next_track_id;
use super::{
    apply_addons_view, apply_fullscreen, apply_library_view, close_player_ui, set_cursor_visible,
    toggle_library_in_store, AppController, CardOpenInput, LibraryToggleInput,
};
use crate::core::models::EpisodeVideo;
use crate::core::store::scrub_secrets_from_text;
use crate::core::trakt::{self, TraktPollResult};
use crate::player::engine::clamp_sub_scale;
use crate::ui_bridge::formatters::episode_to_item;
use crate::{MainWindow, SettingsData};
use chrono::Utc;
use serde_json::json;
use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use watchr_shared::ws::ClientEvent;

impl AppController {
    pub(super) fn bind_ui_callbacks(self: &Arc<Self>, ui: &MainWindow) {
        self.bind_nav_and_catalog_callbacks(ui);
        self.bind_detail_callbacks(ui);
        self.bind_addons_and_settings_callbacks(ui);
        self.bind_social_and_party_callbacks(ui);
        self.bind_player_callbacks(ui);
    }

    fn bind_nav_and_catalog_callbacks(self: &Arc<Self>, ui: &MainWindow) {
        {
            let weak_fs = ui.as_weak();
            ui.window().on_winit_window_event(move |win, event| {
                if let EventResult::PreventDefault =
                    crate::ui_bridge::zoom::on_window_event(win, event)
                {
                    return EventResult::PreventDefault;
                }
                if matches!(event, winit::event::WindowEvent::Resized(_)) {
                    let real_fs = win
                        .with_winit_window(|w| w.fullscreen().is_some())
                        .unwrap_or_else(|| win.is_fullscreen());
                    if let Some(ui) = weak_fs.upgrade() {
                        if ui.get_is_fullscreen() != real_fs {
                            ui.set_is_fullscreen(real_fs);
                        }
                    }
                }
                EventResult::Propagate
            });
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_navigate(move |page| {
                let page_str = page.to_string();
                if page_str == "addons" && !ctrl.server_session().can_manage_addons() {
                    ctrl.show_toast(super::ADDONS_ADMIN_ONLY);
                    return;
                }
                if let Ok(mut prev) = ctrl.previous_page.lock() {
                    *prev = page_str.clone();
                }
                if let Some(ui) = weak.upgrade() {
                    ui.set_current_page(page);
                }
                if page_str == "library" {
                    ctrl.refresh_local_views();
                } else if page_str == "calendar" {
                    ctrl.load_calendar();
                }
            });
        }
        {
            let weak = ui.as_weak();
            ui.on_calendar_filter_changed(move || {
                if let Some(ui) = weak.upgrade() {
                    apply_calendar_view(&ui);
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_refresh_calendar(move || {
                ctrl.load_calendar();
            });
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_open_calendar_episode(move |ep| {
                if let Some(ui) = weak.upgrade() {
                    if let Ok(mut prev) = ctrl.previous_page.lock() {
                        *prev = "calendar".into();
                    }
                    let _ = ui;
                }
                ctrl.open_detail_page(
                    CardOpenInput {
                        id: ep.media_id.to_string(),
                        media_type: "series".into(),
                        title: ep.series_name.to_string(),
                        episode_id: ep.episode_id.to_string(),
                        season: ep.season,
                        ..CardOpenInput::default()
                    },
                    false,
                );
            });
        }

        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_open_detail(move |card| {
                if let Some(ui) = weak.upgrade() {
                    let cur = ui.get_current_page().to_string();
                    if cur != "detail" {
                        if let Ok(mut prev) = ctrl.previous_page.lock() {
                            *prev = cur;
                        }
                    }
                }
                ctrl.open_detail_page(CardOpenInput::from_card(&card), false);
            });
        }

        {
            let ctrl = Arc::clone(self);
            ui.on_retry_discover(move || {
                ctrl.load_discover();
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_quick_play(move |card| {
                ctrl.open_detail_page(CardOpenInput::from_card(&card), true);
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_resume_play(move |card| {
                ctrl.open_detail_page(CardOpenInput::from_card(&card), true);
            });
        }

        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            let suggest = Arc::clone(&ctrl);
            ui.on_search_suggest(move |query| suggest.suggest_search(query.to_string()));
            ui.on_explore_search_changed(move |query| {
                let (mtype, genre) = weak
                    .upgrade()
                    .map(|u| {
                        (
                            u.get_explore_type().to_string(),
                            u.get_explore_genre().to_string(),
                        )
                    })
                    .unwrap_or_else(|| ("movie".into(), "Tous".into()));
                ctrl.search_explore(query.to_string(), mtype, genre);
            });
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_explore_filter_changed(move |mtype, genre| {
                let Some(ui) = weak.upgrade() else { return };
                let catalog = ui.get_explore_catalog_index();
                ctrl.refresh_explore_selectors(&ui, mtype.as_str(), catalog);
                ctrl.load_explore(mtype.as_str(), genre.as_str(), catalog);
            });
            let extras = ui.global::<crate::SettingsExtras>();
            let aio = Arc::clone(self);
            extras.on_aio_setup(move || {
                let aio = Arc::clone(&aio);
                aio.rt
                    .clone()
                    .spawn(async move { aio.ensure_personal_aiostreams(false).await });
            });
            let aio = Arc::clone(self);
            extras.on_aio_open_configure(move || aio.open_aiostreams_configure());
            let publisher = Arc::clone(self);
            ui.on_publish_shared_addons(move || publisher.publish_shared_addons());
            let more = Arc::clone(self);
            ui.on_explore_load_more(move || more.load_more_explore());
            let weak = ui.as_weak();
            ui.on_explore_view_changed(move || {
                if let Some(ui) = weak.upgrade() {
                    super::catalog::apply_explore_view(&ui);
                }
            });
        }

        {
            let ctrl = Arc::clone(self);
            ui.on_clear_history(move || {
                let c = Arc::clone(&ctrl);
                ctrl.store_worker.enqueue(move || {
                    if let Ok(mut store) = c.store.lock() {
                        store.clear_all_progress();
                    }
                    c.refresh_local_views();
                    c.show_toast("Historique vidé.");
                });
            });
        }

        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_page_changed(move |page| {
                if page == "settings" {
                    if let Some(ui) = weak.upgrade() {
                        ctrl.refresh_spotlight_options(&ui);
                    }
                }
                let mut nav = ctrl.nav.lock().unwrap_or_else(|e| e.into_inner());
                nav.visit(page.as_str());
                if let Some(ui) = weak.upgrade() {
                    ui.set_nav_can_back(nav.can_back());
                    ui.set_nav_can_forward(nav.can_forward());
                }
            });
            for forward in [false, true] {
                let ctrl = Arc::clone(self);
                let weak = ui.as_weak();
                let go = move || {
                    let target = {
                        let mut nav = ctrl.nav.lock().unwrap_or_else(|e| e.into_inner());
                        if forward {
                            nav.forward()
                        } else {
                            nav.back()
                        }
                    };
                    let (Some(target), Some(ui)) = (target, weak.upgrade()) else {
                        return;
                    };
                    if ui.get_current_page() == "detail" {
                        ctrl.leave_detail(&ui);
                    }
                    // page-changed then records it as the current entry (no-op visit).
                    ui.set_current_page(target.into());
                };
                if forward {
                    ui.on_nav_forward(go);
                } else {
                    ui.on_nav_back(go);
                }
            }
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_detail_back(move || {
                if let Some(ui) = weak.upgrade() {
                    ctrl.leave_detail(&ui);
                }
                let target = ctrl
                    .previous_page
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_else(|_| "discover".into());
                if let Some(ui) = weak.upgrade() {
                    ui.set_current_page(target.into());
                }
            });
        }
        {
            let weak = ui.as_weak();
            ui.on_detail_dismiss_stream_error(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_detail_stream_error("".into());
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_detail_toggle_library(move || {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                let input = LibraryToggleInput::from_card(&ui.get_detail_media());
                let expected_id = input.id.clone();
                let c = Arc::clone(&ctrl);
                let w = weak.clone();
                ctrl.store_worker.enqueue(move || {
                    let now_in = {
                        let Ok(mut store) = c.store.lock() else {
                            return;
                        };
                        toggle_library_in_store(&mut store, &input)
                    };
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            if ui.get_detail_media().id == expected_id.as_str() {
                                ui.set_detail_in_library(now_in);
                            }
                        }
                    });
                    c.refresh_local_views();
                    c.show_toast(if now_in {
                        "Ajouté à ma liste."
                    } else {
                        "Retiré de ma liste."
                    });
                });
            });
        }

        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_detail_toggle_watched(move || {
                if let Some(ui) = weak.upgrade() {
                    ctrl.set_movie_watched(&ui.get_detail_media(), !ui.get_detail_watched());
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_hero_goto(move |idx| ctrl.show_hero(idx));
        }
        {
            let weak = ui.as_weak();
            ui.on_library_filter(move || {
                if let Some(ui) = weak.upgrade() {
                    apply_library_view(&ui);
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_explore_preview_selected(move |card| {
                let in_lib = ctrl
                    .store
                    .lock()
                    .map(|s| s.is_in_library(card.media_type.as_str(), card.id.as_str()))
                    .unwrap_or(false);
                if let Some(ui) = weak.upgrade() {
                    ui.set_explore_preview_in_library(in_lib);
                }
                ctrl.load_explore_preview(card.media_type.to_string(), card.id.to_string());
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_dismiss_continue(move |card| ctrl.dismiss_continue(&card));
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_explore_toggle_watched(move |card| {
                if let Some(ui) = weak.upgrade() {
                    ctrl.set_movie_watched(&card, !ui.get_explore_preview_watched());
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_explore_preview_trailer(move || {
                let yt = ctrl.preview.lock().ok().and_then(|p| {
                    let meta = p.meta.as_ref()?;
                    Some((meta.youtube_trailer_id()?, meta.name.clone()))
                });
                match yt {
                    Some((id, title)) => ctrl.open_trailer(&id, &title),
                    None => ctrl.show_toast("Aucune bande-annonce disponible."),
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_toggle_library_card(move |card| {
                let input = LibraryToggleInput::from_card(&card);
                let c = Arc::clone(&ctrl);
                let w = weak.clone();
                ctrl.store_worker.enqueue(move || {
                    let now_in = {
                        let Ok(mut store) = c.store.lock() else {
                            return;
                        };
                        toggle_library_in_store(&mut store, &input)
                    };
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            ui.set_explore_preview_in_library(now_in);
                        }
                    });
                    c.refresh_local_views();
                    c.show_toast(if now_in {
                        "Ajouté à ma liste."
                    } else {
                        "Retiré de ma liste."
                    });
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_hero_toggle_library(move || {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                let input = LibraryToggleInput::from_card(&ui.get_hero_item());
                let expected_id = input.id.clone();
                let c = Arc::clone(&ctrl);
                let w = weak.clone();
                ctrl.store_worker.enqueue(move || {
                    let now_in = {
                        let Ok(mut store) = c.store.lock() else {
                            return;
                        };
                        toggle_library_in_store(&mut store, &input)
                    };
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            if ui.get_hero_item().id == expected_id.as_str() {
                                ui.set_hero_in_library(now_in);
                            }
                        }
                    });
                    c.refresh_local_views();
                    c.show_toast(if now_in {
                        "Ajouté à ma liste."
                    } else {
                        "Retiré de ma liste."
                    });
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_hero_toggle_watched({
                let ctrl = Arc::clone(&ctrl);
                let weak = ui.as_weak();
                move || {
                    if let Some(ui) = weak.upgrade() {
                        ctrl.set_movie_watched(&ui.get_hero_item(), !ui.get_hero_extra().watched);
                    }
                }
            });
            ui.on_hero_trailer(move |idx| {
                let yt = ctrl.hero_items.lock().ok().and_then(|h| {
                    h.get(idx.max(0) as usize).and_then(|m| {
                        let id = m.trailer_streams.iter().find_map(|t| t.yt_id.clone())?;
                        Some((id, m.name.clone()))
                    })
                });
                match yt {
                    Some((id, title)) => ctrl.open_trailer(&id, &title),
                    None => ctrl.show_toast("Aucune bande-annonce disponible."),
                }
            });
        }
    }

    fn bind_detail_callbacks(self: &Arc<Self>, ui: &MainWindow) {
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

    fn bind_addons_and_settings_callbacks(self: &Arc<Self>, ui: &MainWindow) {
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
            .on_matches(|section, query| super::settings_search::matches(&section, &query));
        {
            let ctrl = Arc::clone(self);
            ui.on_save_settings(move |s: SettingsData| {
                let patch = json!({
                    "preferredQuality": s.preferred_quality.to_string(),
                    "defaultAudioLanguage": s.default_audio_language.to_string(),
                    "defaultSubtitleLanguage": s.default_subtitle_language.to_string(),
                    "subtitleScale": s.subtitle_scale.clamp(50, 250),
                    "autoPlayNextEpisode": s.auto_play_next_episode,
                    "respectAddonOrder": s.respect_addon_order,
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

    fn bind_social_and_party_callbacks(self: &Arc<Self>, ui: &MainWindow) {
        {
            let ctrl = Arc::clone(self);
            ui.on_server_connect(move |url, username, password, register| {
                ctrl.connect_server(url.into(), username.into(), password.into(), register);
            });
            let ctrl = Arc::clone(self);
            ui.on_server_disconnect(move || ctrl.disconnect_server());
            let ctrl = Arc::clone(self);
            ui.on_server_skip_login(move || ctrl.dismiss_login());
            let ctrl = Arc::clone(self);
            ui.on_friends_refresh(move || ctrl.refresh_friends());
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_social_save_profile(move |bio, genres, color| {
                ctrl.save_profile(bio.to_string(), genres.to_string(), color.to_string());
            });
            let ctrl = Arc::clone(self);
            ui.on_social_join_code(move |code| ctrl.join_party_code(&code));
            let ctrl = Arc::clone(self);
            ui.on_detail_recommend(move |id| ctrl.recommend_detail(i64::from(id), String::new()));
            let ctrl = Arc::clone(self);
            ui.on_social_delete_recommendation(move |id| ctrl.delete_recommendation(i64::from(id)));
            let ctrl = Arc::clone(self);
            ui.on_update_install(move || ctrl.install_update());
            let ctrl = Arc::clone(self);
            ui.on_update_restart(move || ctrl.restart_app());
            let ctrl = Arc::clone(self);
            ui.on_show_toast(move |msg| ctrl.show_toast(msg.to_string()));
            let ctrl = Arc::clone(self);
            ui.on_server_sync(move || ctrl.spawn_server_sync(true));
            let ctrl = Arc::clone(self);
            ui.on_friend_add(move |input| ctrl.add_friend(input.into()));
            let ctrl = Arc::clone(self);
            ui.on_friend_accept(move |id| {
                ctrl.friend_action("", move |api, token| async move {
                    api.friend_accept(token, i64::from(id)).await
                });
            });
            let ctrl = Arc::clone(self);
            ui.on_friend_remove(move |id| {
                ctrl.friend_action("", move |api, token| async move {
                    api.friend_remove(token, i64::from(id)).await
                });
            });
            let ctrl = Arc::clone(self);
            ui.on_friend_block(move |id| {
                ctrl.friend_action("Utilisateur bloqué.", move |api, token| async move {
                    api.friend_block(token, i64::from(id)).await
                });
            });
            let ctrl = Arc::clone(self);
            ui.on_friend_invite(move |id| ctrl.invite_to_party(i64::from(id)));
            let ctrl = Arc::clone(self);
            ui.on_set_invisible(move |on| ctrl.set_invisible(on));
            let ctrl = Arc::clone(self);
            ui.on_party_join(move || ctrl.join_party_invite());
            let ctrl = Arc::clone(self);
            ui.on_party_decline(move || ctrl.decline_party_invite());
            let ctrl = Arc::clone(self);
            ui.on_party_leave(move || ctrl.leave_party());
            let ctrl = Arc::clone(self);
            ui.on_party_send_chat(move |text| ctrl.send_party_chat(text.into()));
            let ctrl = Arc::clone(self);
            ui.on_party_react(move |emoji| ctrl.send_party_reaction(emoji.into()));
            let ctrl = Arc::clone(self);
            ui.on_party_set_everyone(move |on| ctrl.set_party_everyone_controls(on));
        }
    }

    fn bind_player_callbacks(self: &Arc<Self>, ui: &MainWindow) {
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
                    let currently_fs = ui
                        .window()
                        .with_winit_window(|w| w.fullscreen().is_some())
                        .unwrap_or_else(|| ui.window().is_fullscreen() || ui.get_is_fullscreen());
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
    }
}
