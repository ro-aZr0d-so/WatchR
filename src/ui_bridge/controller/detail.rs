use super::{AppController, CardOpenInput, DetailContext};
use crate::core::models::{EpisodeVideo, ResolvedStream, StreamTransportKind};
use crate::core::stream_parser::is_addon_error_stream;
use crate::ui_bridge::formatters::{
    decoded_to_slint_image, episode_to_item, stream_to_item, string_model,
};
use slint::{ModelRc, VecModel};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub(super) type DetailOfflineTarget = (
    String,
    String,
    String,
    Option<String>,
    Option<i64>,
    Option<i64>,
);

impl AppController {
    pub(super) fn open_detail_page(self: &Arc<Self>, card: CardOpenInput, auto_play_best: bool) {
        let gen = self.detail_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let sgen = self.cancel_streams_task();
        let _ = self.cancel_stream_open_task();
        let media_id = card.id.clone();
        let media_type = card.media_type.clone();
        if media_id.is_empty() {
            return;
        }

        let in_lib = self
            .store
            .lock()
            .map(|s| s.is_in_library(&media_type, &media_id))
            .unwrap_or(false);

        if let Ok(mut d) = self.detail.lock() {
            *d = Some(DetailContext {
                media_type: media_type.clone(),
                media_id: media_id.clone(),
                meta: None,
                all_episodes: Vec::new(),
                selected_episode_id: card.episode_id.clone(),
                all_streams: Vec::new(),
                last_stream_error: String::new(),
                subtitles: Vec::new(),
            });
        }

        let my_rating = self.rating_of(&media_id);
        let weak = self.ui_weak.clone();
        let initial_input = card.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if !auto_play_best {
                ui.set_current_page("detail".into());
            }
            ui.set_detail_media(initial_input.to_card());
            ui.set_has_detail_logo(false);
            ui.set_has_detail_backdrop(false);
            ui.set_detail_in_library(in_lib);
            ui.set_detail_my_rating(my_rating);
            ui.set_detail_genres(string_model(&[]));
            ui.set_detail_directors(string_model(&[]));
            ui.set_detail_cast(string_model(&[]));
            ui.set_detail_watched(false);
            ui.set_detail_runtime("".into());
            ui.set_detail_has_trailer(false);
            ui.set_detail_can_resume(false);
            ui.set_detail_loading_meta(true);
            ui.set_detail_loading_streams(true);
            ui.set_detail_resolving_stream(false);
            ui.set_detail_stream_error("".into());
            ui.set_detail_has_offline(false);
            ui.set_detail_offline_status("".into());
            ui.set_player_active_stream_index(-1);
            ui.set_detail_seasons(ModelRc::from(Rc::new(VecModel::<i32>::default())));
            ui.set_detail_episodes(ModelRc::from(Rc::new(VecModel::default())));
            ui.set_detail_streams(ModelRc::from(Rc::new(VecModel::default())));
            ui.set_detail_quality_filter("all".into());
            ui.set_detail_lang_filter("all".into());
            ui.set_detail_sort_mode("default".into());
        });
        self.refresh_detail_offline();

        let addons = self.enabled_addons();
        let settings = self.current_settings();
        let ctrl = Arc::clone(self);
        let resume_secs = if card.resume_seconds > 2.0 {
            Some(card.resume_seconds as f64)
        } else {
            None
        };
        let requested_ep_id = card.episode_id.clone();
        let requested_season = card.season;
        let fallback_poster = card.poster_url.clone();

        let task_handle = self.rt.spawn(async move {
            let meta_res = ctrl
                .stremio
                .fetch_meta(&addons, &media_type, &media_id)
                .await;
            if ctrl.detail_gen.load(Ordering::Acquire) != gen {
                return;
            }

            let mut target_video_id = media_id.clone();

            if let Ok(meta) = meta_res {
                let mut season_set = BTreeSet::new();
                for v in &meta.videos {
                    if let Some(s) = v.season {
                        season_set.insert(s as i32);
                    }
                }
                let mut seasons_list: Vec<i32> = season_set.into_iter().collect();
                // Specials (season 0) go last like in WatchR V1.
                seasons_list.sort_by_key(|&s| if s == 0 { i32::MAX } else { s });
                let mut active_season: i32 = 1;
                let mut season_eps: Vec<EpisodeVideo> = Vec::new();
                let mut active_ep_num: Option<i32> = None;

                if !seasons_list.is_empty() {
                    active_season =
                        if requested_season > 0 && seasons_list.contains(&requested_season) {
                            requested_season
                        } else if seasons_list.contains(&1) {
                            1
                        } else {
                            seasons_list[0]
                        };
                    season_eps = meta
                        .videos
                        .iter()
                        .filter(|v| v.season.unwrap_or(1) as i32 == active_season)
                        .cloned()
                        .collect();
                    season_eps.sort_by_key(|v| v.episode.unwrap_or(0));

                    if let Some(matched) = meta.videos.iter().find(|v| v.id == requested_ep_id) {
                        target_video_id = requested_ep_id.clone();
                        active_ep_num = matched.episode.map(|e| e as i32);
                    } else if let Some(first_ep) = season_eps.first() {
                        target_video_id = first_ep.id.clone();
                        active_ep_num = first_ep.episode.map(|e| e as i32);
                    }
                }

                let poster_url = meta
                    .poster
                    .clone()
                    .unwrap_or_else(|| fallback_poster.clone());
                let backdrop_url = meta
                    .background
                    .clone()
                    .or_else(|| meta.poster.clone())
                    .unwrap_or_default();

                let genres = meta.genres.clone();
                let directors = meta.director.clone();
                let cast: Vec<String> = meta.cast.iter().take(8).cloned().collect();
                let logo_url = meta.logo.clone().unwrap_or_default();
                let runtime_txt = meta.runtime.clone().unwrap_or_default();
                let has_trailer = meta.youtube_trailer_id().is_some();
                let selected_ep = target_video_id.clone();

                let meta_title = meta.name.clone();
                let meta_desc = meta.description.clone().unwrap_or_default();
                let meta_year = meta.release_info.clone().unwrap_or_default();
                let meta_rating = meta.imdb_rating.clone().unwrap_or_default();
                let backdrop_url_ui = backdrop_url.clone();

                if let Ok(mut d) = ctrl.detail.lock() {
                    if let Some(ctx) = d.as_mut() {
                        ctx.all_episodes = meta.videos.clone();
                        ctx.meta = Some(meta);
                        ctx.selected_episode_id = selected_ep.clone();
                    }
                }
                ctrl.refresh_detail_offline();

                let ep_progress = ctrl.episode_progress(&media_id);
                let watched = seasons_list.is_empty() && ctrl.is_movie_watched(&media_id);
                let can_resume = if seasons_list.is_empty() {
                    ctrl.resume_seconds_for(&media_id, None, None).is_some()
                } else {
                    ctrl.resume_seconds_for(&media_id, Some(active_season), active_ep_num)
                        .is_some()
                };
                let weak_ui = ctrl.ui_weak.clone();
                let ctrl_gen = Arc::clone(&ctrl);
                let _ = slint::invoke_from_event_loop(move || {
                    if ctrl_gen.detail_gen.load(Ordering::Acquire) != gen {
                        return;
                    }
                    let Some(ui) = weak_ui.upgrade() else {
                        return;
                    };
                    let mut updated = ui.get_detail_media();
                    updated.title = meta_title.into();
                    updated.description = meta_desc.into();
                    updated.year = meta_year.into();
                    updated.rating = meta_rating.into();
                    updated.poster_url = poster_url.into();
                    updated.backdrop_url = backdrop_url_ui.into();

                    let ui_eps: Vec<_> = season_eps
                        .iter()
                        .map(|ep| episode_to_item(ep, &ep_progress))
                        .collect();
                    ui.set_detail_loading_meta(false);
                    ui.set_detail_media(updated);
                    ui.set_detail_genres(string_model(&genres));
                    ui.set_detail_directors(string_model(&directors));
                    ui.set_detail_cast(string_model(&cast));
                    ui.set_detail_watched(watched);
                    ui.set_detail_runtime(runtime_txt.into());
                    ui.set_detail_has_trailer(has_trailer);
                    ui.set_detail_can_resume(can_resume);
                    ui.set_detail_seasons(ModelRc::from(Rc::new(VecModel::from(seasons_list))));
                    ui.set_detail_selected_season(active_season);
                    ui.set_detail_episodes(ModelRc::from(Rc::new(VecModel::from(ui_eps))));
                    ui.set_detail_selected_episode_id(selected_ep.into());
                });

                if !logo_url.is_empty() {
                    let ctrl_p = Arc::clone(&ctrl);
                    let media_id_p = media_id.clone();
                    ctrl.rt.spawn(async move {
                        let Some(decoded) = ctrl_p.images.fetch_or_load(&logo_url, 960, 360).await
                        else {
                            return;
                        };
                        if ctrl_p.detail_gen.load(Ordering::Acquire) != gen {
                            return;
                        }
                        let weak_p = ctrl_p.ui_weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak_p.upgrade() {
                                if ui.get_detail_media().id == media_id_p.as_str() {
                                    ui.set_detail_logo(decoded_to_slint_image(&decoded));
                                    ui.set_has_detail_logo(true);
                                }
                            }
                        });
                    });
                }
                if !backdrop_url.is_empty() {
                    let ctrl_b = Arc::clone(&ctrl);
                    let media_id_b = media_id.clone();
                    ctrl.rt.spawn(async move {
                        let Some(decoded) =
                            ctrl_b.images.fetch_or_load(&backdrop_url, 1280, 720).await
                        else {
                            return;
                        };
                        if ctrl_b.detail_gen.load(Ordering::Acquire) != gen {
                            return;
                        }
                        let weak_b = ctrl_b.ui_weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak_b.upgrade() {
                                if ui.get_detail_media().id == media_id_b.as_str() {
                                    ui.set_detail_backdrop(decoded_to_slint_image(&decoded));
                                    ui.set_has_detail_backdrop(true);
                                }
                            }
                        });
                    });
                }
            } else {
                let weak_ui = ctrl.ui_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak_ui.upgrade() {
                        ui.set_detail_loading_meta(false);
                    }
                });
            }

            if ctrl.detail_gen.load(Ordering::Acquire) != gen
                || ctrl.streams_gen.load(Ordering::Acquire) != sgen
            {
                return;
            }

            let ctrl_partial = Arc::clone(&ctrl);
            let (stream_report, subs) = tokio::join!(
                ctrl.stremio.fetch_streams_progressive(
                    &addons,
                    &media_type,
                    &target_video_id,
                    &settings,
                    false,
                    move |partial| {
                        ctrl_partial.apply_partial_streams(gen, sgen, partial.streams);
                    }
                ),
                ctrl.stremio
                    .fetch_subtitles(&addons, &media_type, &target_video_id)
            );

            if ctrl.detail_gen.load(Ordering::Acquire) != gen
                || ctrl.streams_gen.load(Ordering::Acquire) != sgen
            {
                return;
            }

            let streams = stream_report.streams;
            let err_banner = if streams.is_empty() && !stream_report.addon_errors.is_empty() {
                stream_report.addon_errors.join(" · ")
            } else if streams.is_empty() && stream_report.addons_queried == 0 {
                "Aucun addon de sources actif pour ce type de média.".into()
            } else {
                String::new()
            };

            let err_banner_ui = err_banner.clone();
            if let Ok(mut d) = ctrl.detail.lock() {
                if let Some(ctx) = d.as_mut() {
                    ctx.all_streams = streams.clone();
                    ctx.last_stream_error = err_banner.clone();
                    ctx.subtitles = subs;
                }
            }

            let weak_err = ctrl.ui_weak.clone();
            let ctrl_gen = Arc::clone(&ctrl);
            let _ = slint::invoke_from_event_loop(move || {
                if ctrl_gen.detail_gen.load(Ordering::Acquire) != gen
                    || ctrl_gen.streams_gen.load(Ordering::Acquire) != sgen
                {
                    return;
                }
                if let Some(ui) = weak_err.upgrade() {
                    ui.set_detail_stream_error(err_banner_ui.into());
                }
            });

            ctrl.apply_stream_filters("all", "all", "default");

            if auto_play_best {
                if let Some(best_idx) = pick_best_stream_index(&streams) {
                    ctrl.launch_stream_index(best_idx, resume_secs, false);
                } else {
                    let msg = if !err_banner.is_empty() {
                        err_banner
                    } else {
                        "Aucune source jouable trouvée : vérifiez vos addons dans l'onglet Addons."
                            .into()
                    };
                    let weak_ui = ctrl.ui_weak.clone();
                    let msg_ui = msg.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak_ui.upgrade() {
                            ui.set_current_page("detail".into());
                            ui.set_detail_stream_error(msg_ui.into());
                        }
                    });
                    ctrl.show_toast(msg);
                }
            }
        });
        if let Ok(mut guard) = self.streams_task.lock() {
            *guard = Some(task_handle);
        }
    }

    pub(super) fn reload_streams_for_video(self: &Arc<Self>, video_id: String, bypass_cache: bool) {
        let gen = self.detail_gen.load(Ordering::Acquire);
        let sgen = self.cancel_streams_task();
        let media_type = {
            let Ok(mut guard) = self.detail.lock() else {
                return;
            };
            let Some(ctx) = guard.as_mut() else {
                return;
            };
            ctx.selected_episode_id = video_id.clone();
            ctx.all_streams.clear();
            ctx.media_type.clone()
        };

        let weak = self.ui_weak.clone();
        let ctrl_off = Arc::clone(self);
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_detail_loading_streams(true);
                ui.set_detail_stream_error("".into());
                ui.set_detail_streams(ModelRc::from(Rc::new(VecModel::default())));
                ui.set_detail_quality_filter("all".into());
                ui.set_detail_lang_filter("all".into());
                ui.set_detail_sort_mode("default".into());
            }
        });
        ctrl_off.refresh_detail_offline();

        let addons = self.enabled_addons();
        let settings = self.current_settings();
        let ctrl = Arc::clone(self);

        let task_handle = self.rt.spawn(async move {
            let ctrl_partial = Arc::clone(&ctrl);
            let (stream_report, subs) = tokio::join!(
                ctrl.stremio.fetch_streams_progressive(
                    &addons,
                    &media_type,
                    &video_id,
                    &settings,
                    bypass_cache,
                    move |partial| {
                        ctrl_partial.apply_partial_streams(gen, sgen, partial.streams);
                    }
                ),
                ctrl.stremio
                    .fetch_subtitles(&addons, &media_type, &video_id)
            );
            if ctrl.detail_gen.load(Ordering::Acquire) != gen
                || ctrl.streams_gen.load(Ordering::Acquire) != sgen
            {
                return;
            }
            let err_banner =
                if stream_report.streams.is_empty() && !stream_report.addon_errors.is_empty() {
                    stream_report.addon_errors.join(" · ")
                } else if stream_report.streams.is_empty() && stream_report.addons_queried == 0 {
                    "Aucun addon de sources actif pour ce type de média.".into()
                } else {
                    String::new()
                };
            let err_banner_ui = err_banner.clone();
            if let Ok(mut d) = ctrl.detail.lock() {
                if let Some(ctx) = d.as_mut() {
                    ctx.all_streams = stream_report.streams;
                    ctx.last_stream_error = err_banner;
                    ctx.subtitles = subs;
                }
            }
            let weak_err = ctrl.ui_weak.clone();
            let ctrl_gen = Arc::clone(&ctrl);
            let _ = slint::invoke_from_event_loop(move || {
                if ctrl_gen.detail_gen.load(Ordering::Acquire) != gen
                    || ctrl_gen.streams_gen.load(Ordering::Acquire) != sgen
                {
                    return;
                }
                if let Some(ui) = weak_err.upgrade() {
                    ui.set_detail_stream_error(err_banner_ui.into());
                }
            });
            ctrl.apply_stream_filters("all", "all", "default");
        });
        if let Ok(mut guard) = self.streams_task.lock() {
            *guard = Some(task_handle);
        }
    }

    pub(super) fn current_detail_offline_key(&self) -> Option<DetailOfflineTarget> {
        let guard = self.detail.lock().ok()?;
        let ctx = guard.as_ref()?;
        let ep = ctx
            .all_episodes
            .iter()
            .find(|e| e.id == ctx.selected_episode_id);
        let season = ep.and_then(|e| e.season);
        let episode = ep.and_then(|e| e.episode);
        let key = crate::core::offline::offline_key(&ctx.media_id, season, episode);
        let title = ctx
            .meta
            .as_ref()
            .map(|m| m.name.clone())
            .unwrap_or_else(|| ctx.media_id.clone());
        let poster = ctx.meta.as_ref().and_then(|m| m.poster.clone());
        Some((key, ctx.media_id.clone(), title, poster, season, episode))
    }

    pub(super) fn refresh_detail_offline(&self) {
        let has_offline = self
            .current_detail_offline_key()
            .map(|(key, ..)| {
                let data_dir = crate::core::offline::default_offline_data_dir();
                crate::core::offline::OfflineStore::open(&data_dir)
                    .find(&key)
                    .is_some()
            })
            .unwrap_or(false);
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_detail_has_offline(has_offline);
            }
        });
    }

    fn apply_partial_streams(
        &self,
        gen: u64,
        sgen: u64,
        streams: Vec<crate::core::models::ResolvedStream>,
    ) {
        if self.detail_gen.load(Ordering::Acquire) != gen
            || self.streams_gen.load(Ordering::Acquire) != sgen
        {
            return;
        }
        if let Ok(mut d) = self.detail.lock() {
            if let Some(ctx) = d.as_mut() {
                ctx.all_streams = streams;
            }
        }
        self.apply_stream_filters_inner("all", "all", "default", false);
    }

    pub(super) fn apply_stream_filters(
        &self,
        quality_filter: &str,
        lang_filter: &str,
        sort_mode: &str,
    ) {
        self.apply_stream_filters_inner(quality_filter, lang_filter, sort_mode, true);
    }

    fn apply_stream_filters_inner(
        &self,
        quality_filter: &str,
        lang_filter: &str,
        sort_mode: &str,
        clear_loading: bool,
    ) {
        let mut filtered: Vec<(usize, ResolvedStream)> = {
            let Ok(guard) = self.detail.lock() else {
                return;
            };
            let Some(ctx) = guard.as_ref() else {
                return;
            };
            ctx.all_streams
                .iter()
                .enumerate()
                .filter(|(_, s)| stream_matches_filters(s, quality_filter, lang_filter))
                .map(|(idx, s)| (idx, s.clone()))
                .collect()
        };
        sort_streams(&mut filtered, sort_mode);

        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                let ui_items: Vec<_> = filtered
                    .iter()
                    .map(|(idx, s)| stream_to_item(*idx, s))
                    .collect();
                if clear_loading {
                    ui.set_detail_loading_streams(false);
                }
                ui.set_detail_streams(ModelRc::from(Rc::new(VecModel::from(ui_items))));
            }
        });
    }
}

/// Picks the best non-error HTTP/HLS stream, falling back to P2P if no direct stream exists.
pub(super) fn pick_best_stream_index(streams: &[ResolvedStream]) -> Option<usize> {
    streams
        .iter()
        .position(|s| {
            matches!(s.kind, StreamTransportKind::Http | StreamTransportKind::Hls)
                && !is_addon_error_stream(&s.stream)
        })
        .or_else(|| {
            streams.iter().position(|s| {
                s.kind == StreamTransportKind::P2p && !is_addon_error_stream(&s.stream)
            })
        })
}

/// Filters a resolved stream by quality (`all`, `4K`, `1080p`, `torbox_cached`) and language (`all`, `fr`, `vostfr`).
fn stream_matches_filters(s: &ResolvedStream, quality_filter: &str, lang_filter: &str) -> bool {
    let quality_ok = match quality_filter {
        "all" => true,
        "torbox_cached" => s.parsed.is_debrid_cached == Some(true),
        q => s
            .parsed
            .resolution
            .map(|r| r.label())
            .unwrap_or("")
            .eq_ignore_ascii_case(q),
    };
    let lang_ok = match lang_filter {
        "fr" => s
            .parsed
            .languages
            .iter()
            .any(|l| matches!(l.as_str(), "FR" | "TRUEFRENCH" | "VFF" | "VFQ" | "MULTI")),
        "vostfr" => s.parsed.languages.iter().any(|l| l == "VOSTFR"),
        _ => true,
    };
    quality_ok && lang_ok
}

/// Stable sort of streams for display; "default" keeps the addon/recommendation order.
fn sort_streams(streams: &mut [(usize, ResolvedStream)], mode: &str) {
    let cached = |s: &ResolvedStream| s.parsed.is_debrid_cached == Some(true);
    match mode {
        "quality" => streams.sort_by(|(_, a), (_, b)| {
            (b.parsed.resolution_score, cached(b), b.parsed.size_bytes).cmp(&(
                a.parsed.resolution_score,
                cached(a),
                a.parsed.size_bytes,
            ))
        }),
        "size" => streams.sort_by_key(|(_, s)| std::cmp::Reverse(s.parsed.size_bytes)),
        "seeders" => streams.sort_by_key(|(_, s)| std::cmp::Reverse(s.parsed.seeders)),
        _ => {}
    }
}

#[cfg(test)]
mod stream_sort_tests {
    use super::*;
    use crate::core::models::{
        MetaDetail, MetaTrailer, ParsedStreamMetadata, ResolutionTier, StreamTransportKind,
        StremioStream, TrailerStream,
    };

    fn stream(res: i32, size: u64, seeders: u32, cached: bool) -> ResolvedStream {
        ResolvedStream {
            addon_id: String::new(),
            addon_name: String::new(),
            mirrored_from_addons: Vec::new(),
            kind: StreamTransportKind::Http,
            stream: StremioStream::default(),
            parsed: ParsedStreamMetadata {
                resolution_score: res,
                size_bytes: size,
                seeders: Some(seeders),
                is_debrid_cached: Some(cached),
                ..Default::default()
            },
            recommendation_score: 0,
            is_recommended: false,
        }
    }

    fn order(mode: &str) -> Vec<usize> {
        let mut list = vec![
            (0, stream(1080, 5, 10, false)),
            (1, stream(2160, 20, 1, false)),
            (2, stream(1080, 2, 50, true)),
        ];
        sort_streams(&mut list, mode);
        list.into_iter().map(|(i, _)| i).collect()
    }

    #[test]
    fn sorts_streams_by_mode() {
        assert_eq!(order("default"), vec![0, 1, 2]);
        assert_eq!(order("quality"), vec![1, 2, 0]);
        assert_eq!(order("size"), vec![1, 0, 2]);
        assert_eq!(order("seeders"), vec![2, 0, 1]);
    }

    #[test]
    fn filters_torbox_cached_and_vostfr() {
        let mut s = stream(2160, 10, 5, true);
        s.parsed.is_torbox = true;
        s.parsed.resolution = Some(ResolutionTier::Uhd4k);
        s.parsed.languages = vec!["VOSTFR".into()];
        assert!(stream_matches_filters(&s, "torbox_cached", "vostfr"));
        assert!(!stream_matches_filters(&s, "torbox_cached", "fr"));
        assert!(!stream_matches_filters(&s, "1080p", "all"));

        let meta = MetaDetail {
            id: "tt1".into(),
            media_type: "movie".into(),
            name: "Test".into(),
            poster: None,
            background: None,
            logo: None,
            description: None,
            release_info: None,
            runtime: None,
            imdb_rating: None,
            genres: Vec::new(),
            director: Vec::new(),
            cast: Vec::new(),
            videos: Vec::new(),
            trailers: vec![MetaTrailer {
                source: Some("abc123".into()),
            }],
            trailer_streams: vec![TrailerStream {
                yt_id: Some("   ".into()),
            }],
        };
        assert_eq!(meta.youtube_trailer_id().as_deref(), Some("abc123"));
    }
}
