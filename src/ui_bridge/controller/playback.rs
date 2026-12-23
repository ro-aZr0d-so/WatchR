use super::detail::pick_best_stream_index;
use super::{close_player_ui, open_in_browser, ActiveMediaSession, AppController};
use crate::core::models::{ContentType, EpisodeVideo, StreamTransportKind};
use crate::core::trakt::ScrobbleAction;
use crate::player::engine::{
    clamp_sub_scale, MpvExternalSubtitle, MpvOpenRequest, MpvPlaybackState, MpvTrackInfo,
    PlayerEvent,
};
use crate::ui_bridge::formatters::{episode_to_item, playback_state_to_ui};
use serde_json::json;
use slint::{ModelRc, VecModel};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

impl AppController {
    pub(super) fn next_playable_stream_index(&self, current: Option<usize>) -> i32 {
        let Some(cur) = current else {
            return -1;
        };
        let Ok(guard) = self.detail.lock() else {
            return -1;
        };
        let Some(ctx) = guard.as_ref() else {
            return -1;
        };
        ctx.all_streams
            .iter()
            .enumerate()
            .skip(cur + 1)
            .find(|(_, s)| matches!(s.kind, StreamTransportKind::Http | StreamTransportKind::Hls))
            .map(|(i, _)| i as i32)
            .unwrap_or(-1)
    }

    pub(super) fn launch_stream_index(
        self: &Arc<Self>,
        stream_idx: usize,
        start_time: Option<f64>,
        keep_player_open: bool,
    ) {
        let open_gen = self.cancel_stream_open_task();
        let settings = self.current_settings();

        enum StreamAction {
            Http {
                req: MpvOpenRequest,
                session: ActiveMediaSession,
                addon_name: String,
            },
            P2p {
                req: MpvOpenRequest,
                session: ActiveMediaSession,
                info_hash: String,
                file_idx: Option<i64>,
                sources: Vec<String>,
            },
            OpenBrowser {
                url: String,
                toast: &'static str,
            },
            Error(String),
        }

        let action = {
            let Ok(guard) = self.detail.lock() else {
                return;
            };
            let Some(ctx) = guard.as_ref() else {
                return;
            };
            let Some(chosen) = ctx.all_streams.get(stream_idx) else {
                return;
            };

            let meta_name = ctx
                .meta
                .as_ref()
                .map(|m| m.name.clone())
                .unwrap_or_else(|| ctx.media_id.clone());

            let current_ep = ctx
                .all_episodes
                .iter()
                .find(|e| e.id == ctx.selected_episode_id)
                .cloned();
            let next_ep = current_ep.as_ref().and_then(|cur| {
                let mut ordered = ctx.all_episodes.clone();
                ordered.sort_by_key(|e| (e.season.unwrap_or(0), e.episode.unwrap_or(0)));
                let pos = ordered.iter().position(|e| e.id == cur.id)?;
                ordered.get(pos + 1).cloned()
            });

            let title = if let Some(ref ep) = current_ep {
                format!(
                    "{meta_name} · S{:02}E{:02} — {}",
                    ep.season.unwrap_or(1),
                    ep.episode.unwrap_or(1),
                    ep.display_title()
                )
            } else {
                meta_name.clone()
            };

            let mut subs: Vec<MpvExternalSubtitle> = chosen
                .stream
                .subtitles
                .iter()
                .chain(ctx.subtitles.iter())
                .map(|s| MpvExternalSubtitle {
                    url: s.url.clone(),
                    title: s.title.clone(),
                    lang: s.lang.clone(),
                })
                .collect();
            subs.truncate(8);

            let headers = chosen
                .stream
                .behavior_hints
                .as_ref()
                .and_then(|h| h.proxy_headers.as_ref())
                .map(|p| p.request.clone())
                .filter(|m| !m.is_empty());

            let (audio_pref, sub_pref) = self
                .store
                .lock()
                .map(|st| {
                    (
                        st.media_language(&ctx.media_id, "audio"),
                        st.media_language(&ctx.media_id, "subtitle"),
                    )
                })
                .unwrap_or_default();
            let alang = with_preferred_language(
                audio_pref.as_deref(),
                match settings.default_audio_language.as_str() {
                    "en" => "eng,en,fre,fra,fr",
                    _ => "fre,fra,fr,eng,en",
                },
            );
            let slang = with_preferred_language(
                sub_pref.as_deref(),
                match settings.default_subtitle_language.as_str() {
                    "off" => "",
                    "en" => "eng,en,fre,fra,fr",
                    _ => "fre,fra,fr,eng,en",
                },
            );
            let sub_scale = clamp_sub_scale(settings.subtitle_scale as f64 / 100.0);

            match chosen.kind {
                StreamTransportKind::Http | StreamTransportKind::Hls => {
                    let Some(url) = chosen
                        .stream
                        .url
                        .clone()
                        .map(|u| u.trim().to_string())
                        .filter(|u| !u.is_empty())
                    else {
                        return;
                    };
                    let req = MpvOpenRequest {
                        url,
                        title,
                        start_time,
                        headers,
                        subtitles: if subs.is_empty() { None } else { Some(subs) },
                        local_subtitles: Vec::new(),
                        external_window: Some(false),
                        alang: Some(alang.clone()),
                        slang: Some(slang.clone()),
                        sub_scale: Some(sub_scale),
                        sub_color: Some(settings.subtitle_color.clone()),
                        sub_pos: Some(settings.subtitle_pos),
                        buffer_profile: Some(settings.buffer_profile.clone()),
                        hwdec: Some(settings.hardware_decoding.clone()),
                        tone_mapping: Some(settings.hdr_tone_mapping),
                    };
                    let session = ActiveMediaSession {
                        media_type: ctx.media_type.clone(),
                        media_id: ctx.media_id.clone(),
                        name: meta_name,
                        poster: ctx.meta.as_ref().and_then(|m| m.poster.clone()),
                        background: ctx.meta.as_ref().and_then(|m| m.background.clone()),
                        season: current_ep.as_ref().and_then(|e| e.season),
                        episode: current_ep.as_ref().and_then(|e| e.episode),
                        episode_title: current_ep.as_ref().map(|e| e.display_title()),
                        stream_name: chosen.parsed.clean_title.clone(),
                        next_episode: next_ep,
                        last_saved_at: Instant::now(),
                        last_scrobble_paused: None,
                        auto_skipped_target: None,
                        next_ep_prefetched: false,
                        active_stream_index: Some(stream_idx),
                        auto_fallback: true,
                        stall_since: None,
                        offline_key: None,
                    };
                    StreamAction::Http {
                        req,
                        session,
                        addon_name: chosen.addon_name.clone(),
                    }
                }
                StreamTransportKind::P2p => {
                    let hash = chosen
                        .stream
                        .info_hash
                        .clone()
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    let req = MpvOpenRequest {
                        url: String::new(),
                        title,
                        start_time,
                        headers,
                        subtitles: if subs.is_empty() { None } else { Some(subs) },
                        local_subtitles: Vec::new(),
                        external_window: Some(false),
                        alang: Some(alang.clone()),
                        slang: Some(slang.clone()),
                        sub_scale: Some(sub_scale),
                        sub_color: Some(settings.subtitle_color.clone()),
                        sub_pos: Some(settings.subtitle_pos),
                        buffer_profile: Some(settings.buffer_profile.clone()),
                        hwdec: Some(settings.hardware_decoding.clone()),
                        tone_mapping: Some(settings.hdr_tone_mapping),
                    };
                    let session = ActiveMediaSession {
                        media_type: ctx.media_type.clone(),
                        media_id: ctx.media_id.clone(),
                        name: meta_name,
                        poster: ctx.meta.as_ref().and_then(|m| m.poster.clone()),
                        background: ctx.meta.as_ref().and_then(|m| m.background.clone()),
                        season: current_ep.as_ref().and_then(|e| e.season),
                        episode: current_ep.as_ref().and_then(|e| e.episode),
                        episode_title: current_ep.as_ref().map(|e| e.display_title()),
                        stream_name: chosen.parsed.clean_title.clone(),
                        next_episode: next_ep,
                        last_saved_at: Instant::now(),
                        last_scrobble_paused: None,
                        auto_skipped_target: None,
                        next_ep_prefetched: false,
                        active_stream_index: Some(stream_idx),
                        // Torrent startup is slow by nature: never treat it as a dead stream.
                        auto_fallback: false,
                        stall_since: None,
                        offline_key: None,
                    };
                    StreamAction::P2p {
                        req,
                        session,
                        info_hash: hash,
                        file_idx: chosen.stream.file_idx,
                        sources: chosen.stream.sources.clone(),
                    }
                }
                StreamTransportKind::Youtube => {
                    let yt = chosen.stream.yt_id.as_deref().and_then(super::youtube_url);
                    match yt {
                        Some(url) => StreamAction::OpenBrowser {
                            url,
                            toast: "Lien YouTube ouvert dans le navigateur.",
                        },
                        None => StreamAction::Error("Identifiant YouTube manquant.".into()),
                    }
                }
                StreamTransportKind::External => {
                    match chosen
                        .stream
                        .external_url
                        .as_deref()
                        .and_then(super::browser_url)
                    {
                        Some(url) => StreamAction::OpenBrowser {
                            url,
                            toast: "Lien externe ouvert dans le navigateur.",
                        },
                        None => StreamAction::Error(
                            "Lien externe absent ou non autorisé (http/https uniquement).".into(),
                        ),
                    }
                }
                StreamTransportKind::Unsupported => StreamAction::Error(
                    "Flux non supporté : aucune URL HTTP ni infoHash Torrent.".into(),
                ),
            }
        };

        match action {
            StreamAction::OpenBrowser { url, toast } => {
                open_in_browser(&url);
                self.show_toast(toast);
                return;
            }
            StreamAction::Error(msg) => {
                let weak = self.ui_weak.clone();
                let err_ui = msg.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_detail_resolving_stream(false);
                        ui.set_detail_stream_error(err_ui.into());
                    }
                });
                self.show_toast(msg);
                return;
            }
            StreamAction::Http { .. } | StreamAction::P2p { .. } => {}
        }

        let weak_busy = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak_busy.upgrade() {
                ui.set_detail_resolving_stream(true);
                ui.set_detail_stream_error("".into());
            }
        });

        let ctrl = Arc::clone(self);
        let task_handle = self.rt.spawn(async move {
            let resolved = match action {
                StreamAction::Http {
                    mut req,
                    session,
                    addon_name,
                } => {
                    tracing::info!(
                        target: "watchr::controller",
                        addon = %addon_name,
                        stream_idx,
                        "Résolution de la source sélectionnée"
                    );
                    match ctrl
                        .stremio
                        .resolve_playable_url(&req.url, req.headers.as_ref())
                        .await
                    {
                        Ok(res) => {
                            tracing::debug!(
                                target: "watchr::controller",
                                hops = res.redirect_hops,
                                "Flux HTTP résolu"
                            );
                            req.url = res.url.clone();
                            req.headers = (!res.headers.is_empty()).then_some(res.headers);
                            Ok((req, session))
                        }
                        Err(err) => Err((err, req.title)),
                    }
                }
                StreamAction::P2p {
                    mut req,
                    session,
                    info_hash,
                    file_idx,
                    sources,
                } => match ctrl
                    .stremio
                    .resolve_p2p_stream(&info_hash, file_idx, &sources)
                    .await
                {
                    Ok(url) => {
                        req.url = url;
                        Ok((req, session))
                    }
                    Err(err) => Err((err, req.title)),
                },
                StreamAction::OpenBrowser { .. } | StreamAction::Error(_) => return,
            };

            if ctrl.stream_open_gen.load(Ordering::Acquire) != open_gen {
                return;
            }

            match resolved {
                Err((err, title)) => {
                    let weak = ctrl.ui_weak.clone();
                    let err_copy = err.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.set_detail_resolving_stream(false);
                            ui.set_detail_stream_error(err_copy.clone().into());
                            if keep_player_open {
                                let mut ps = ui.get_player_state();
                                ps.status = "error".into();
                                ps.title = title.into();
                                ps.buffering = false;
                                ps.error = err_copy.into();
                                ui.set_player_state(ps);
                            } else {
                                ui.set_current_page("detail".into());
                            }
                        }
                    });
                    ctrl.show_toast(err);
                }
                Ok((req, session)) => {
                    ctrl.set_activity(Some(super::realtime::activity_of(&session)));
                    if let Ok(mut guard) = ctrl.active_session.lock() {
                        *guard = Some(session.clone());
                    }
                    ctrl.party_sync_media_if_host(&session);
                    if let Ok(mut guard) = ctrl.last_open_request.lock() {
                        *guard = Some(req.clone());
                    }

                    let has_next = session.next_episode.is_some();
                    let next_label = session
                        .next_episode
                        .as_ref()
                        .map(|e| {
                            format!(
                                "S{:02}E{:02}",
                                e.season.unwrap_or(1),
                                e.episode.unwrap_or(1)
                            )
                        })
                        .unwrap_or_default();

                    let next_fallback_index = ctrl.next_playable_stream_index(Some(stream_idx));
                    let weak = ctrl.ui_weak.clone();
                    let initial_title = req.title.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.set_detail_resolving_stream(false);
                            ui.set_detail_stream_error("".into());
                            ui.set_player_active_stream_index(stream_idx as i32);
                            ui.set_player_open(true);
                            let init_state = playback_state_to_ui(
                                &MpvPlaybackState {
                                    status: "starting".into(),
                                    title: initial_title,
                                    buffering: true,
                                    ..Default::default()
                                },
                                has_next,
                                &next_label,
                                next_fallback_index,
                            );
                            ui.set_player_state(init_state);
                        }
                    });

                    let intro_meta =
                        if let (Some(season), Some(episode)) = (session.season, session.episode) {
                            Some((session.media_id.clone(), season, episode))
                        } else {
                            None
                        };
                    let player = Arc::clone(&ctrl.player);
                    let player_intro = Arc::clone(&ctrl.player);
                    let c = Arc::clone(&ctrl);
                    let _ = ctrl
                        .rt
                        .spawn_blocking(move || {
                            if c.stream_open_gen.load(Ordering::Acquire) != open_gen {
                                return;
                            }
                            let res = player.open(req, "");
                            if !res.ok {
                                if let Some(err) = res.error {
                                    let w = c.ui_weak.clone();
                                    let err_copy = err.clone();
                                    let _ = slint::invoke_from_event_loop(move || {
                                        if let Some(ui) = w.upgrade() {
                                            ui.set_detail_stream_error(err_copy.into());
                                        }
                                    });
                                    c.show_toast(err);
                                }
                            }
                        })
                        .await;
                    if let Some((imdb_id, season, episode)) = intro_meta {
                        let c_intro = Arc::clone(&ctrl);
                        ctrl.rt.spawn(async move {
                            if let Some((start, end)) =
                                crate::core::skip_segments::fetch_intro_segment(
                                    &imdb_id, season, episode,
                                )
                                .await
                            {
                                if c_intro.stream_open_gen.load(Ordering::Acquire) == open_gen {
                                    player_intro.merge_fallback_intro_chapter(start, end);
                                }
                            }
                        });
                    }
                }
            }
        });
        if let Ok(mut guard) = self.stream_open_task.lock() {
            *guard = Some(task_handle);
        }
    }

    /// Plays a YouTube trailer in the embedded player when yt-dlp is installed (mpv's ytdl
    /// hook needs it), otherwise in the browser. No session: trailers never record progress.
    pub(super) fn open_trailer(self: &Arc<Self>, yt_id: &str, title: &str) {
        let Some(url) = super::youtube_url(yt_id) else {
            self.show_toast("Bande-annonce introuvable.");
            return;
        };
        if !self.player.check_info().available || !ytdlp_available() {
            open_in_browser(&url);
            return;
        }
        let state = self.player.get_state();
        self.finish_active_session(&state, false);
        self.stream_open_gen.fetch_add(1, Ordering::AcqRel);
        let req = MpvOpenRequest {
            url,
            title: format!("Bande-annonce · {title}"),
            ..Default::default()
        };
        let initial_title = req.title.clone();
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_player_active_stream_index(-1);
                ui.set_player_open(true);
                ui.set_player_state(playback_state_to_ui(
                    &MpvPlaybackState {
                        status: "starting".into(),
                        title: initial_title,
                        buffering: true,
                        ..Default::default()
                    },
                    false,
                    "",
                    -1,
                ));
            }
        });
        let ctrl = Arc::clone(self);
        self.rt.spawn_blocking(move || {
            let res = ctrl.player.open(req, "");
            if let (false, Some(err)) = (res.ok, res.error) {
                ctrl.show_toast(err);
            }
        });
    }

    pub(super) fn persist_progress(
        self: &Arc<Self>,
        state: &MpvPlaybackState,
        refresh_after: bool,
    ) {
        let payload = self.active_session.lock().ok().and_then(|mut guard| {
            guard.as_mut().and_then(|session| {
                if state.time_pos <= 2.0 {
                    return None;
                }
                session.last_saved_at = Instant::now();
                Some(json!({
                    "mediaId": session.media_id,
                    "type": session.media_type,
                    "name": session.name,
                    "poster": session.poster,
                    "background": session.background,
                    "season": session.season,
                    "episode": session.episode,
                    "episodeTitle": session.episode_title,
                    "currentTime": state.time_pos,
                    "duration": state.duration,
                    "lastStreamName": session.stream_name,
                }))
            })
        });
        if payload.is_none() && !refresh_after {
            return;
        }
        let ctrl = Arc::clone(self);
        self.store_worker.enqueue(move || {
            if let Some(p) = payload {
                if let Ok(mut store) = ctrl.store.lock() {
                    let _ = store.upsert_progress(p);
                }
            }
            if refresh_after {
                ctrl.refresh_local_views();
            }
        });
    }

    pub(super) fn finish_active_session(
        self: &Arc<Self>,
        state: &MpvPlaybackState,
        refresh_views: bool,
    ) {
        self.persist_progress(state, refresh_views);
        self.spawn_server_sync(false);
        self.set_activity(None);
        self.desktop.publish(None);
        let closed_session = self
            .active_session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(session) = closed_session {
            if let Some(key) = session.offline_key.as_deref() {
                if self.current_settings().delete_watched_downloads && watched_to_end(state) {
                    self.delete_watched_download(key);
                }
            }
            if state.duration > 0.0 {
                self.spawn_trakt_scrobble(
                    ScrobbleAction::Stop,
                    ContentType::from_str_lossy(&session.media_type),
                    session.media_id,
                    session.season,
                    session.episode,
                    state.time_pos,
                    state.duration,
                );
            }
        }
    }

    pub(super) fn bind_player_events(self: &Arc<Self>) {
        let ctrl = Arc::clone(self);
        self.player.set_event_callback(Arc::new(move |ev| match ev {
            PlayerEvent::State(state) => {
                let settings = ctrl.current_settings();
                let is_guest = ctrl.party_is_guest();
                let (
                    has_next,
                    next_label,
                    should_save,
                    scrobble_info,
                    active_stream_idx,
                    auto_skip_to,
                    prefetch_target,
                    stall_action,
                ) = {
                    let mut guard = ctrl
                        .active_session
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    if let Some(session) = guard.as_mut() {
                        let has_next = session.next_episode.is_some();
                        let next_label = session
                            .next_episode
                            .as_ref()
                            .map(|e| {
                                format!(
                                    "S{:02}E{:02}",
                                    e.season.unwrap_or(1),
                                    e.episode.unwrap_or(1)
                                )
                            })
                            .unwrap_or_default();
                        let should_save = state.video_ready
                            && session.last_saved_at.elapsed() >= Duration::from_secs(10);

                        let mut auto_skip_to = None;
                        if settings.auto_skip_intro && !is_guest && state.video_ready {
                            if let Some((label, target)) =
                                crate::ui_bridge::formatters::skip_segment(
                                    &state.chapters,
                                    state.time_pos,
                                    state.duration,
                                )
                            {
                                let is_intro =
                                    label == "Passer l'intro" || label == "Passer le récap";
                                let key = target.round() as i64;
                                if is_intro && session.auto_skipped_target != Some(key) {
                                    session.auto_skipped_target = Some(key);
                                    auto_skip_to = Some(target);
                                }
                            }
                        }

                        let mut prefetch_target = None;
                        if state.video_ready
                            && state.duration > 60.0
                            && (state.time_pos / state.duration) >= 0.85
                            && !session.next_ep_prefetched
                        {
                            if let Some(ref next_ep) = session.next_episode {
                                session.next_ep_prefetched = true;
                                prefetch_target =
                                    Some((session.media_type.clone(), next_ep.id.clone()));
                            }
                        }

                        let mut scrobble_action = None;
                        if state.video_ready
                            && state.duration > 30.0
                            && session.last_scrobble_paused != Some(state.paused)
                        {
                            session.last_scrobble_paused = Some(state.paused);
                            scrobble_action = Some((
                                if state.paused {
                                    ScrobbleAction::Pause
                                } else {
                                    ScrobbleAction::Start
                                },
                                ContentType::from_str_lossy(&session.media_type),
                                session.media_id.clone(),
                                session.season,
                                session.episode,
                                state.time_pos,
                                state.duration,
                            ));
                        }
                        let stall_action = if session.auto_fallback {
                            stall_step(&state, session, Instant::now())
                        } else {
                            None
                        };
                        (
                            has_next,
                            next_label,
                            should_save,
                            scrobble_action,
                            session.active_stream_index,
                            auto_skip_to,
                            prefetch_target,
                            stall_action,
                        )
                    } else {
                        (false, String::new(), false, None, None, None, None, None)
                    }
                };

                match stall_action {
                    Some(StallAction::SwitchNow) => {
                        if let Some(from) = active_stream_idx {
                            ctrl.switch_to_next_stream(from, state.time_pos);
                        }
                    }
                    Some(StallAction::Watch { since, limit }) => ctrl.watch_stall(since, limit),
                    None => {}
                }

                if let Some(target) = auto_skip_to {
                    let p_skip = Arc::clone(&ctrl.player);
                    let c_skip = Arc::clone(&ctrl);
                    ctrl.rt.spawn_blocking(move || {
                        if p_skip.seek(target, "absolute").ok {
                            c_skip.show_toast("Intro passée automatiquement.");
                        }
                    });
                }

                if let Some((media_type, ep_id)) = prefetch_target {
                    let c_pre = Arc::clone(&ctrl);
                    let addons = ctrl.enabled_addons();
                    ctrl.rt.spawn(async move {
                        let _ = c_pre
                            .stremio
                            .fetch_streams_detailed(&addons, &media_type, &ep_id, &settings, false)
                            .await;
                    });
                }

                if should_save {
                    ctrl.persist_progress(&state, false);
                }
                ctrl.party_on_player_state(&state);
                ctrl.publish_now_playing(&state);

                if let Some((action, mtype, mid, s, e, pos, dur)) = scrobble_info {
                    ctrl.spawn_trakt_scrobble(action, mtype, mid, s, e, pos, dur);
                }

                let next_fallback_index = ctrl.next_playable_stream_index(active_stream_idx);
                let weak = ctrl.ui_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_player_state(playback_state_to_ui(
                            &state,
                            has_next,
                            &next_label,
                            next_fallback_index,
                        ));
                    }
                });
            }
            PlayerEvent::Closed(state) => {
                let next_ep_opt = ctrl
                    .active_session
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().and_then(|s| s.next_episode.clone()));

                let settings = ctrl.current_settings();
                let should_autoplay = state.eof_reached
                    && settings.auto_play_next_episode
                    && next_ep_opt.is_some()
                    && !ctrl.party_is_guest();

                ctrl.finish_active_session(&state, !should_autoplay);
                if !should_autoplay {
                    ctrl.leave_party();
                }

                if should_autoplay {
                    if let Some(next_ep) = next_ep_opt {
                        ctrl.play_episode_auto(next_ep);
                        return;
                    }
                }

                let weak = ctrl.ui_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        close_player_ui(&ui);
                    }
                });
            }
        }));
    }

    pub(super) fn play_episode_auto(self: &Arc<Self>, ep: EpisodeVideo) {
        let gen = self.detail_gen.load(Ordering::Acquire);
        let sgen = self.cancel_streams_task();
        let (media_type, media_id, ep_id, target_season, season_eps) = {
            let Ok(mut guard) = self.detail.lock() else {
                return;
            };
            let Some(ctx) = guard.as_mut() else {
                return;
            };
            ctx.selected_episode_id = ep.id.clone();
            ctx.all_streams.clear();
            let target_season = ep.season.map(|s| s as i32);
            let mut season_eps = Vec::new();
            if let Some(s) = target_season {
                season_eps = ctx
                    .all_episodes
                    .iter()
                    .filter(|e| e.season.unwrap_or(1) as i32 == s)
                    .cloned()
                    .collect();
                season_eps.sort_by_key(|e| e.episode.unwrap_or(0));
            }
            (
                ctx.media_type.clone(),
                ctx.media_id.clone(),
                ep.id.clone(),
                target_season,
                season_eps,
            )
        };

        let ep_progress = self.episode_progress(&media_id);
        let weak_sel = self.ui_weak.clone();
        let ep_id_ui = ep_id.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak_sel.upgrade() {
                ui.set_detail_loading_streams(true);
                ui.set_detail_stream_error("".into());
                ui.set_detail_streams(ModelRc::from(Rc::new(VecModel::default())));
                ui.set_detail_quality_filter("all".into());
                ui.set_detail_lang_filter("all".into());
                ui.set_detail_sort_mode("default".into());
                ui.set_detail_selected_episode_id(ep_id_ui.into());
                if let Some(season) = target_season {
                    if ui.get_detail_selected_season() != season {
                        let ui_eps: Vec<_> = season_eps
                            .iter()
                            .map(|item| episode_to_item(item, &ep_progress))
                            .collect();
                        ui.set_detail_selected_season(season);
                        ui.set_detail_episodes(ModelRc::from(Rc::new(VecModel::from(ui_eps))));
                    }
                }
            }
        });

        let addons = self.enabled_addons();
        let settings = self.current_settings();
        let ctrl = Arc::clone(self);
        let task_handle = self.rt.spawn(async move {
            let (stream_report, subs) = tokio::join!(
                ctrl.stremio
                    .fetch_streams_detailed(&addons, &media_type, &ep_id, &settings, false),
                ctrl.stremio.fetch_subtitles(&addons, &media_type, &ep_id)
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
                    ctx.last_stream_error = err_banner;
                    ctx.subtitles = subs;
                }
            }
            let weak_err = ctrl.ui_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak_err.upgrade() {
                    ui.set_detail_stream_error(err_banner_ui.into());
                }
            });
            ctrl.apply_stream_filters("all", "all", "default");

            if let Some(best_idx) = pick_best_stream_index(&streams) {
                ctrl.launch_stream_index(best_idx, None, true);
            } else {
                let weak = ctrl.ui_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        close_player_ui(&ui);
                    }
                });
                ctrl.show_toast("Aucun flux trouvé pour l'épisode suivant.");
            }
        });
        if let Ok(mut guard) = self.streams_task.lock() {
            *guard = Some(task_handle);
        }
    }
}

/// Next track after the selected one, wrapping around. With `allow_off`, the cycle passes through
/// "disabled" (`None`) after the last track.
fn watched_to_end(state: &MpvPlaybackState) -> bool {
    state.eof_reached
        || (state.duration > 0.0
            && state.time_pos / state.duration >= crate::core::store::WATCHED_RATIO)
}

impl AppController {
    fn delete_watched_download(self: &Arc<Self>, key: &str) {
        let data_dir = crate::core::offline::default_offline_data_dir();
        match crate::core::offline::OfflineStore::open(&data_dir).remove(key) {
            Ok(true) => {
                self.refresh_detail_offline();
                self.show_toast("Téléchargement vu : fichier supprimé.");
            }
            Ok(false) => {}
            Err(err) => self.show_toast(err),
        }
    }
}

const STARTUP_STALL_LIMIT: Duration = Duration::from_secs(20);
const PLAYBACK_STALL_LIMIT: Duration = Duration::from_secs(45);

#[derive(Debug, PartialEq)]
enum StallAction {
    SwitchNow,
    Watch { since: Instant, limit: Duration },
}

/// How long the stream may stay stuck before it counts as dead, `None` when it is not stuck.
fn stall_limit(state: &MpvPlaybackState) -> Option<Duration> {
    if state.paused || state.eof_reached || state.error.is_some() {
        None
    } else if !state.video_ready {
        Some(STARTUP_STALL_LIMIT)
    } else if state.buffering {
        Some(PLAYBACK_STALL_LIMIT)
    } else {
        None
    }
}

/// Tracks the stall clock of the session; switching is one-shot per session.
fn stall_step(
    state: &MpvPlaybackState,
    session: &mut ActiveMediaSession,
    now: Instant,
) -> Option<StallAction> {
    if state.error.is_some() {
        session.auto_fallback = false;
        return Some(StallAction::SwitchNow);
    }
    let Some(limit) = stall_limit(state) else {
        session.stall_since = None;
        return None;
    };
    if session.stall_since.is_some() {
        return None;
    }
    session.stall_since = Some(now);
    Some(StallAction::Watch { since: now, limit })
}

impl AppController {
    /// mpv emits nothing while a dead stream hangs, so the stall is re-checked after its limit.
    fn watch_stall(self: &Arc<Self>, since: Instant, limit: Duration) {
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            tokio::time::sleep(limit).await;
            let still_stuck = stall_limit(&ctrl.player.get_state()).is_some();
            let from = {
                let mut guard = ctrl
                    .active_session
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                match guard.as_mut() {
                    Some(s) if s.auto_fallback && s.stall_since == Some(since) => {
                        if still_stuck {
                            s.auto_fallback = false;
                            s.active_stream_index
                        } else {
                            s.stall_since = None;
                            None
                        }
                    }
                    _ => None,
                }
            };
            if let Some(from) = from {
                ctrl.switch_to_next_stream(from, ctrl.player.get_state().time_pos);
            }
        });
    }

    fn switch_to_next_stream(self: &Arc<Self>, from: usize, time_pos: f64) {
        let next = self.next_playable_stream_index(Some(from));
        if next < 0 {
            self.show_toast("Flux bloqué et aucune autre source lisible.");
            return;
        }
        self.show_toast("Flux bloqué : passage automatique à la source suivante.");
        let resume = (time_pos > 5.0).then_some(time_pos);
        let ctrl = Arc::clone(self);
        // Never reopen the player from inside its own event callback.
        self.rt
            .spawn(async move { ctrl.launch_stream_index(next as usize, resume, true) });
    }
}

fn ytdlp_available() -> bool {
    let exe = if cfg!(windows) {
        "yt-dlp.exe"
    } else {
        "yt-dlp"
    };
    std::env::var_os("PATH").is_some_and(|path| in_path(exe, &path))
}

fn in_path(exe: &str, path: &std::ffi::OsStr) -> bool {
    std::env::split_paths(path).any(|dir| dir.join(exe).is_file())
}

/// Puts the title's remembered language first in mpv's priority list; "off" disables subtitles.
fn with_preferred_language(preferred: Option<&str>, defaults: &str) -> String {
    match preferred.map(str::trim).filter(|p| !p.is_empty()) {
        Some("off") => String::new(),
        Some(p) if defaults.is_empty() => p.to_string(),
        Some(p) => format!("{p},{defaults}"),
        None => defaults.to_string(),
    }
}

impl AppController {
    fn publish_now_playing(&self, state: &crate::player::engine::MpvPlaybackState) {
        let now = self.active_session.lock().ok().and_then(|g| {
            let s = g.as_ref()?;
            state.video_ready.then(|| crate::desktop::NowPlaying {
                title: s.name.clone(),
                subtitle: match (s.season, s.episode) {
                    (Some(se), Some(ep)) => {
                        let code = format!("S{se:02}E{ep:02}");
                        match s.episode_title.as_deref().filter(|t| !t.is_empty()) {
                            Some(t) => format!("{code} · {t}"),
                            None => code,
                        }
                    }
                    _ => String::new(),
                },
                poster: s.poster.clone(),
                duration: state.duration,
                // Whole seconds: publish() skips identical snapshots, so this caps updates at 1/s.
                position: state.time_pos.floor(),
                paused: state.paused,
            })
        });
        self.desktop.publish(now);
    }

    /// Remembers the language of a track the user picked, so the next episodes start with it.
    pub(super) fn remember_track_language(&self, kind: &str, track_id: Option<i64>) {
        let Some(media_id) = self
            .active_session
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.media_id.clone()))
        else {
            return;
        };
        let state = self.player.get_state();
        let tracks = if kind == "audio" {
            &state.audio_tracks
        } else {
            &state.subtitle_tracks
        };
        let lang = match track_id {
            None => Some("off".to_string()),
            Some(id) => tracks
                .iter()
                .find(|t| t.id == id)
                .and_then(|t| t.lang.clone()),
        };
        if let (Some(lang), Ok(mut store)) = (lang, self.store.lock()) {
            store.set_media_language(&media_id, kind, &lang);
        }
    }
}

pub(super) fn next_track_id(tracks: &[MpvTrackInfo], allow_off: bool) -> Option<i64> {
    let current = tracks.iter().position(|t| t.selected);
    match current {
        Some(i) if i + 1 < tracks.len() => Some(tracks[i + 1].id),
        Some(_) if allow_off => None,
        _ => tracks.first().map(|t| t.id),
    }
}

#[cfg(test)]
mod track_cycle_tests {
    use super::*;

    #[test]
    fn preferred_language_goes_first_and_off_disables() {
        assert_eq!(
            with_preferred_language(Some("jpn"), "fre,eng"),
            "jpn,fre,eng"
        );
        assert_eq!(with_preferred_language(Some("off"), "fre,eng"), "");
        assert_eq!(with_preferred_language(Some("fre"), ""), "fre");
        assert_eq!(with_preferred_language(None, "fre,eng"), "fre,eng");
    }

    fn tracks(selected: Option<usize>) -> Vec<MpvTrackInfo> {
        (0..2)
            .map(|i| MpvTrackInfo {
                id: i as i64 + 1,
                track_type: "sub".into(),
                title: None,
                lang: None,
                codec: None,
                channels: None,
                selected: selected == Some(i),
                external: false,
                default_track: false,
                forced: false,
            })
            .collect()
    }

    #[test]
    fn finds_executables_in_path_only() {
        let dir = std::env::temp_dir().join(format!("watchr-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("yt-dlp"), "").unwrap();
        let path = std::env::join_paths([std::path::Path::new("/nonexistent"), &dir]).unwrap();
        assert!(in_path("yt-dlp", &path));
        assert!(!in_path("mpv-missing", &path));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cycles_tracks_and_optionally_through_off() {
        assert_eq!(next_track_id(&tracks(Some(0)), true), Some(2));
        assert_eq!(next_track_id(&tracks(Some(1)), true), None);
        assert_eq!(next_track_id(&tracks(None), true), Some(1));
        assert_eq!(next_track_id(&tracks(Some(1)), false), Some(1));
        assert_eq!(next_track_id(&[], false), None);
    }
}

#[cfg(test)]
mod stall_tests {
    use super::*;

    fn session() -> ActiveMediaSession {
        ActiveMediaSession {
            media_type: "movie".into(),
            media_id: "tt1".into(),
            name: String::new(),
            poster: None,
            background: None,
            season: None,
            episode: None,
            episode_title: None,
            stream_name: String::new(),
            next_episode: None,
            last_saved_at: Instant::now(),
            last_scrobble_paused: None,
            auto_skipped_target: None,
            next_ep_prefetched: false,
            active_stream_index: Some(0),
            auto_fallback: true,
            stall_since: None,
            offline_key: None,
        }
    }

    fn playing(buffering: bool) -> MpvPlaybackState {
        MpvPlaybackState {
            video_ready: true,
            buffering,
            ..Default::default()
        }
    }

    #[test]
    fn startup_and_rebuffering_use_their_own_limits() {
        assert_eq!(
            stall_limit(&MpvPlaybackState::default()),
            Some(STARTUP_STALL_LIMIT)
        );
        assert_eq!(stall_limit(&playing(true)), Some(PLAYBACK_STALL_LIMIT));
        assert_eq!(stall_limit(&playing(false)), None);
        let paused = MpvPlaybackState {
            paused: true,
            ..playing(true)
        };
        assert_eq!(stall_limit(&paused), None);
    }

    #[test]
    fn starts_one_watch_per_stall_and_resets_on_recovery() {
        let mut s = session();
        let t0 = Instant::now();
        let first = stall_step(&playing(true), &mut s, t0);
        assert_eq!(
            first,
            Some(StallAction::Watch {
                since: t0,
                limit: PLAYBACK_STALL_LIMIT
            })
        );
        assert_eq!(stall_step(&playing(true), &mut s, Instant::now()), None);
        assert_eq!(stall_step(&playing(false), &mut s, Instant::now()), None);
        assert_eq!(s.stall_since, None);
    }

    #[test]
    fn watched_to_end_needs_eof_or_the_watched_ratio() {
        let at = |time_pos| MpvPlaybackState {
            time_pos,
            duration: 100.0,
            ..Default::default()
        };
        assert!(watched_to_end(&at(95.0)));
        assert!(!watched_to_end(&at(50.0)));
        assert!(watched_to_end(&MpvPlaybackState {
            eof_reached: true,
            ..Default::default()
        }));
        assert!(!watched_to_end(&MpvPlaybackState::default()));
    }

    #[test]
    fn error_switches_once() {
        let mut s = session();
        let err = MpvPlaybackState {
            error: Some("x".into()),
            ..Default::default()
        };
        assert_eq!(
            stall_step(&err, &mut s, Instant::now()),
            Some(StallAction::SwitchNow)
        );
        assert!(!s.auto_fallback);
    }
}
