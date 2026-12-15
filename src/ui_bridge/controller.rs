use crate::core::image_cache::ImageCache;
use crate::core::models::{
    CatalogMeta, ContentType, EpisodeVideo, LibraryEntry, MetaDetail, ProgressEntry, ResolvedStream,
    StreamTransportKind, SubtitleItem, TraktSettings, UserSettings,
};
use crate::core::store::{
    scrub_secrets_from_text, write_private_file, LocalInstalledAddon, LocalStandaloneStore,
};
use crate::core::stream_parser::is_addon_error_stream;
use crate::core::stremio::{catalog_supports_extra, StremioClient};
use crate::core::trakt::{self, ScrobbleAction, ScrobbleResult, TraktPollResult};
use crate::player::engine::{
    clamp_sub_scale, EmbeddedMpvPlayer, MpvExternalSubtitle, MpvOpenRequest, MpvPlaybackState,
    MpvTrackInfo, PlayerEvent,
};
use crate::ui_bridge::formatters::{
    addon_to_item, catalog_meta_to_card, decoded_to_slint_image, episode_to_item,
    library_entry_to_card, playback_state_to_ui, progress_entry_to_card, settings_to_ui,
    stream_to_item, trakt_to_ui,
};
use crate::{AddonItemData, CalendarEpisodeData, CatalogRailData, MainWindow, MediaCardData, SettingsData};
use chrono::{Duration as ChronoDuration, NaiveDate, Utc};
use serde_json::json;
use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, FilterModel, Image, Model, ModelRc, SortModel, VecModel};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

type StoreJob = Box<dyn FnOnce() + Send>;

struct StoreWorker {
    tx: Mutex<Option<std::sync::mpsc::Sender<StoreJob>>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    thread_id: std::thread::ThreadId,
}

impl StoreWorker {
    fn new() -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<StoreJob>();
        let handle = std::thread::Builder::new()
            .name("watchr-store-writer".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    job();
                }
            })
            .expect("Impossible de démarrer le thread d'écriture SQLite");
        let thread_id = handle.thread().id();
        Self {
            tx: Mutex::new(Some(tx)),
            thread: Mutex::new(Some(handle)),
            thread_id,
        }
    }

    fn enqueue(&self, job: impl FnOnce() + Send + 'static) {
        if std::thread::current().id() == self.thread_id {
            job();
            return;
        }
        if let Ok(guard) = self.tx.lock() {
            if let Some(tx) = guard.as_ref() {
                let _ = tx.send(Box::new(job));
            }
        }
    }

    fn flush(&self) {
        if std::thread::current().id() == self.thread_id {
            return;
        }
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<()>(0);
        let sent = self
            .tx
            .lock()
            .ok()
            .and_then(|g| {
                g.as_ref().map(|tx| {
                    tx.send(Box::new(move || {
                        let _ = done_tx.send(());
                    }))
                    .is_ok()
                })
            })
            .unwrap_or(false);
        if sent {
            let _ = done_rx.recv();
        }
    }
}

impl Drop for StoreWorker {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.tx.lock() {
            guard.take();
        }
        if std::thread::current().id() != self.thread_id {
            if let Ok(mut guard) = self.thread.lock() {
                if let Some(handle) = guard.take() {
                    let _ = handle.join();
                }
            }
        }
    }
}

#[derive(Clone)]
struct LibraryToggleInput {
    id: String,
    media_type: String,
    title: String,
    poster_url: String,
    backdrop_url: String,
    year: String,
    rating: String,
}

impl LibraryToggleInput {
    fn from_card(media: &MediaCardData) -> Self {
        Self {
            id: media.id.to_string(),
            media_type: media.media_type.to_string(),
            title: media.title.to_string(),
            poster_url: media.poster_url.to_string(),
            backdrop_url: media.backdrop_url.to_string(),
            year: media.year.to_string(),
            rating: media.rating.to_string(),
        }
    }
}

fn toggle_library_in_store(store: &mut LocalStandaloneStore, input: &LibraryToggleInput) -> bool {
    if store.is_in_library(&input.media_type, &input.id) {
        store.remove_library(&input.media_type, &input.id);
        return false;
    }
    let _ = store.upsert_library(json!({
        "id": input.id,
        "type": input.media_type,
        "name": input.title,
        "poster": input.poster_url,
        "background": input.backdrop_url,
        "releaseInfo": input.year,
        "imdbRating": input.rating,
    }));
    true
}

#[derive(Clone)]
struct ActiveMediaSession {
    media_type: String,
    media_id: String,
    name: String,
    poster: Option<String>,
    background: Option<String>,
    season: Option<i64>,
    episode: Option<i64>,
    episode_title: Option<String>,
    stream_name: String,
    next_episode: Option<EpisodeVideo>,
    last_saved_at: Instant,
    last_scrobble_paused: Option<bool>,
}

struct DetailContext {
    media_type: String,
    media_id: String,
    meta: Option<MetaDetail>,
    all_episodes: Vec<EpisodeVideo>,
    selected_episode_id: String,
    all_streams: Vec<ResolvedStream>,
    last_stream_error: String,
    subtitles: Vec<SubtitleItem>,
}

/// Pure `Send` snapshot extracted from `MediaCardData` on the UI thread.
#[derive(Clone)]
struct CardOpenInput {
    id: String,
    media_type: String,
    title: String,
    year: String,
    rating: String,
    poster_url: String,
    backdrop_url: String,
    description: String,
    episode_id: String,
    season: i32,
    resume_seconds: f32,
}

impl CardOpenInput {
    fn from_card(c: &MediaCardData) -> Self {
        Self {
            id: c.id.to_string(),
            media_type: c.media_type.to_string(),
            title: c.title.to_string(),
            year: c.year.to_string(),
            rating: c.rating.to_string(),
            poster_url: c.poster_url.to_string(),
            backdrop_url: c.backdrop_url.to_string(),
            description: c.description.to_string(),
            episode_id: c.episode_id.to_string(),
            season: c.season,
            resume_seconds: c.resume_seconds,
        }
    }

    fn to_card(&self) -> MediaCardData {
        MediaCardData {
            id: self.id.as_str().into(),
            media_type: self.media_type.as_str().into(),
            title: self.title.as_str().into(),
            year: self.year.as_str().into(),
            rating: self.rating.as_str().into(),
            poster_url: self.poster_url.as_str().into(),
            poster: Image::default(),
            has_poster: false,
            backdrop_url: self.backdrop_url.as_str().into(),
            description: self.description.as_str().into(),
            progress_ratio: 0.0,
            progress_label: "".into(),
            episode_id: self.episode_id.as_str().into(),
            season: self.season,
            episode: 0,
            resume_seconds: self.resume_seconds,
        }
    }
}

pub struct AppController {
    store: Arc<Mutex<LocalStandaloneStore>>,
    store_worker: StoreWorker,
    stremio: Arc<StremioClient>,
    player: Arc<EmbeddedMpvPlayer>,
    images: Arc<ImageCache>,
    rt: tokio::runtime::Handle,
    ui_weak: slint::Weak<MainWindow>,
    previous_page: Mutex<String>,
    detail: Mutex<Option<DetailContext>>,
    active_session: Mutex<Option<ActiveMediaSession>>,
    last_open_request: Mutex<Option<MpvOpenRequest>>,
    explore_gen: AtomicU64,
    discover_gen: AtomicU64,
    detail_gen: AtomicU64,
    streams_gen: AtomicU64,
    stream_open_gen: AtomicU64,
    discover_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    streams_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    stream_open_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    poster_semaphore: Arc<tokio::sync::Semaphore>,
    trakt_refresh_lock: Arc<tokio::sync::Mutex<()>>,
    toast_gen: AtomicU64,
    hero_items: Mutex<Vec<CatalogMeta>>,
    hero_gen: AtomicU64,
    calendar_gen: AtomicU64,
}

impl AppController {
    pub fn init(
        store: Arc<Mutex<LocalStandaloneStore>>,
        player: Arc<EmbeddedMpvPlayer>,
        rt: tokio::runtime::Handle,
        ui: &MainWindow,
    ) -> Arc<Self> {
        let controller = Arc::new(Self {
            store,
            store_worker: StoreWorker::new(),
            stremio: StremioClient::new(),
            player: Arc::clone(&player),
            images: ImageCache::new(),
            rt,
            ui_weak: ui.as_weak(),
            previous_page: Mutex::new("discover".into()),
            detail: Mutex::new(None),
            active_session: Mutex::new(None),
            last_open_request: Mutex::new(None),
            explore_gen: AtomicU64::new(0),
            discover_gen: AtomicU64::new(0),
            detail_gen: AtomicU64::new(0),
            streams_gen: AtomicU64::new(0),
            stream_open_gen: AtomicU64::new(0),
            discover_task: Mutex::new(None),
            streams_task: Mutex::new(None),
            stream_open_task: Mutex::new(None),
            poster_semaphore: Arc::new(tokio::sync::Semaphore::new(8)),
            trakt_refresh_lock: Arc::new(tokio::sync::Mutex::new(())),
            toast_gen: AtomicU64::new(0),
            hero_items: Mutex::new(Vec::new()),
            hero_gen: AtomicU64::new(0),
            calendar_gen: AtomicU64::new(0),
        });

        controller.bind_player_events();
        controller.bind_ui_callbacks(ui);
        if let Some(warning) = controller
            .store
            .lock()
            .ok()
            .and_then(|s| s.storage_warning().map(str::to_string))
        {
            ui.set_storage_warning(warning.into());
        }
        controller.refresh_local_views();
        controller.load_discover();
        controller.load_explore("movie", "Tous");

        controller
    }

    pub fn flush_store(&self) {
        self.store_worker.flush();
    }

    async fn run_store_write<F, R>(&self, f: F) -> Result<R, String>
    where
        F: FnOnce(&mut LocalStandaloneStore) -> R + Send + 'static,
        R: Send + 'static,
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let store = Arc::clone(&self.store);
        self.store_worker.enqueue(move || {
            let result = {
                let Ok(mut guard) = store.lock() else {
                    let _ = tx.send(Err("Erreur de verrouillage store.".to_string()));
                    return;
                };
                f(&mut guard)
            };
            let _ = tx.send(Ok(result));
        });
        rx.await
            .map_err(|_| "Tâche d'écriture SQLite interrompue.".to_string())?
    }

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
    fn spawn_trakt_scrobble(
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

    fn show_toast(self: &Arc<Self>, msg: impl Into<String>) {
        let text = msg.into();
        let gen = self.toast_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_toast_message(text.into());
            }
        });

        let weak_clear = self.ui_weak.clone();
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            if ctrl.toast_gen.load(Ordering::Acquire) == gen {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak_clear.upgrade() {
                        ui.set_toast_message("".into());
                    }
                });
            }
        });
    }

    fn current_settings(&self) -> UserSettings {
        self.store
            .lock()
            .map(|s| s.typed_settings())
            .unwrap_or_default()
    }

    fn enabled_addons(&self) -> Vec<LocalInstalledAddon> {
        self.store
            .lock()
            .map(|s| s.list_addons())
            .unwrap_or_default()
    }

    fn cancel_streams_task(&self) -> u64 {
        let gen = self.streams_gen.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut guard) = self.streams_task.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
        gen
    }

    fn cancel_stream_open_task(&self) -> u64 {
        let gen = self.stream_open_gen.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut guard) = self.stream_open_task.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
        gen
    }

    /// Displays hero slide `idx` (wrapping) and loads its backdrop; stale loads are dropped.
    fn show_hero(self: &Arc<Self>, idx: i32) {
        let Some((meta, idx)) = self.hero_items.lock().ok().and_then(|h| {
            let len = h.len() as i32;
            (len > 0).then(|| {
                let i = idx.rem_euclid(len);
                (h[i as usize].clone(), i)
            })
        }) else {
            return;
        };
        let gen = self.hero_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let in_lib = self
            .store
            .lock()
            .map(|s| s.is_in_library(&meta.media_type, &meta.id))
            .unwrap_or(false);
        let card_meta = meta.clone();
        let genres = meta.genres.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
        let details = [meta.runtime.clone().unwrap_or_default(), genres]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("   ");
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_hero_item(catalog_meta_to_card(&card_meta));
                ui.set_hero_index(idx);
                ui.set_hero_details(details.into());
                ui.set_hero_in_library(in_lib);
            }
        });
        let Some(bg_url) = meta.background.clone().or_else(|| meta.poster.clone()) else {
            return;
        };
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            let Some(decoded) = ctrl.images.fetch_or_load(&bg_url, 1280, 720).await else {
                return;
            };
            if ctrl.hero_gen.load(Ordering::Acquire) != gen {
                return;
            }
            let weak = ctrl.ui_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_hero_backdrop(decoded_to_slint_image(&decoded));
                    ui.set_has_hero_backdrop(true);
                }
            });
        });
    }

    /// Per-episode `(progress_ratio, watched)` map for `media_id`.
    fn episode_progress(&self, media_id: &str) -> HashMap<(i64, i64), (f32, bool)> {
        let Ok(store) = self.store.lock() else {
            return HashMap::new();
        };
        store
            .list_progress()
            .into_iter()
            .filter_map(|v| serde_json::from_value::<ProgressEntry>(v).ok())
            .filter(|p| p.media_id == media_id)
            .filter_map(|p| {
                let s = p.season?;
                let e = p.episode?;
                let ratio = if p.duration > 1.0 {
                    (p.current_time / p.duration).clamp(0.0, 1.0) as f32
                } else if p.watched {
                    1.0
                } else {
                    0.0
                };
                Some(((s, e), (ratio, p.watched)))
            })
            .collect()
    }

    fn resume_seconds_for(&self, media_id: &str, season: Option<i32>, episode: Option<i32>) -> Option<f64> {
        let Ok(store) = self.store.lock() else {
            return None;
        };
        store
            .list_progress()
            .into_iter()
            .filter_map(|v| serde_json::from_value::<ProgressEntry>(v).ok())
            .find(|p| {
                p.media_id == media_id
                    && !p.watched
                    && p.current_time > 15.0
                    && match (season, episode) {
                        (Some(s), Some(e)) => {
                            p.season == Some(i64::from(s)) && p.episode == Some(i64::from(e))
                        }
                        (Some(s), None) => p.season == Some(i64::from(s)),
                        (None, None) => p.season.is_none() && p.episode.is_none(),
                        _ => true,
                    }
            })
            .map(|p| p.current_time)
    }

    fn current_detail_resume_seconds(&self) -> Option<f64> {
        let (media_id, season, episode) = {
            let Ok(guard) = self.detail.lock() else {
                return None;
            };
            let ctx = guard.as_ref()?;
            let cur_ep = ctx
                .all_episodes
                .iter()
                .find(|e| e.id == ctx.selected_episode_id);
            (
                ctx.media_id.clone(),
                cur_ep.and_then(|e| e.season).map(|s| s as i32),
                cur_ep.and_then(|e| e.episode).map(|e| e as i32),
            )
        };
        self.resume_seconds_for(&media_id, season, episode)
    }

    fn refresh_local_views(self: &Arc<Self>) {
        let (addons, library, progress, settings, config_path, data_path) = {
            let guard = self.store.lock().unwrap_or_else(PoisonError::into_inner);
            let addons = guard.list_public_addons();
            let lib: Vec<LibraryEntry> = guard
                .list_library()
                .into_iter()
                .filter_map(|v| serde_json::from_value(v).ok())
                .collect();
            let prog: Vec<ProgressEntry> = guard
                .list_progress()
                .into_iter()
                .filter_map(|v| serde_json::from_value(v).ok())
                .collect();
            let settings = guard.typed_settings();
            let config_path = guard.config_dir().to_path_buf();
            let data_path = if guard.is_in_memory() {
                PathBuf::from("(mode mémoire — non sauvegardé)")
            } else {
                guard.db_path().to_path_buf()
            };
            (addons, lib, prog, settings, config_path, data_path)
        };

        let mpv_info = self.player.check_info();

        let continue_urls: Vec<(usize, String)> = progress
            .iter()
            .filter(|p| p.current_time > 5.0 && !p.watched)
            .take(15)
            .enumerate()
            .filter_map(|(i, p)| p.poster.clone().filter(|u| !u.is_empty()).map(|u| (i, u)))
            .collect();
        let watchlist_urls: Vec<(usize, String)> = library
            .iter()
            .enumerate()
            .filter_map(|(i, l)| l.poster.clone().filter(|u| !u.is_empty()).map(|u| (i, u)))
            .collect();
        let history_urls: Vec<(usize, String)> = progress
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.poster.clone().filter(|u| !u.is_empty()).map(|u| (i, u)))
            .collect();

        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let addon_items: Vec<_> = addons.iter().map(addon_to_item).collect();
            let watchlist_cards: Vec<_> = library.iter().map(library_entry_to_card).collect();
            let continue_cards: Vec<_> = progress
                .iter()
                .filter(|p| p.current_time > 5.0 && !p.watched)
                .take(15)
                .map(progress_entry_to_card)
                .collect();
            let history_cards: Vec<_> = progress.iter().map(progress_entry_to_card).collect();

            let has_cinemeta = addons.iter().any(|a| a.id == "com.linvo.cinemeta");
            let has_opensubtitles = addons.iter().any(|a| a.id == "org.stremio.opensubtitlesv3");
            let has_watchhub = addons.iter().any(|a| a.id == "com.stremio.watchhub");
            ui.set_has_cinemeta(has_cinemeta);
            ui.set_has_opensubtitles(has_opensubtitles);
            ui.set_has_watchhub(has_watchhub);
            ui.set_addons(ModelRc::from(Rc::new(VecModel::from(addon_items))));
            apply_addons_view(&ui);
            ui.set_watchlist_items(ModelRc::from(Rc::new(VecModel::from(watchlist_cards))));
            ui.set_continue_items(ModelRc::from(Rc::new(VecModel::from(continue_cards))));
            ui.set_history_items(ModelRc::from(Rc::new(VecModel::from(history_cards))));
            apply_library_view(&ui);
            ui.set_settings(settings_to_ui(&settings, &mpv_info, &config_path, &data_path));
            ui.set_trakt(trakt_to_ui(&settings, ""));
        });

        self.hydrate_list_urls(continue_urls, CardTarget::Continue);
        self.hydrate_list_urls(watchlist_urls, CardTarget::Watchlist);
        self.hydrate_list_urls(history_urls, CardTarget::History);
    }

    fn load_discover(self: &Arc<Self>) {
        let gen = self.discover_gen.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut guard) = self.discover_task.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
        let addons = self.enabled_addons();
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_discover_loading(true);
                ui.set_discover_error("".into());
            }
        });

        let ctrl = Arc::clone(self);
        let task_handle = self.rt.spawn(async move {
            let mut catalog_specs: Vec<(LocalInstalledAddon, String, String, String)> = Vec::new();
            for addon in addons.iter().filter(|a| a.enabled) {
                let addon_name = addon
                    .manifest
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&addon.id)
                    .to_string();
                let Some(catalogs) = addon.manifest.get("catalogs").and_then(|v| v.as_array())
                else {
                    continue;
                };
                for cat in catalogs {
                    let ctype = cat.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    let cid = cat.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let cname = cat.get("name").and_then(|v| v.as_str()).unwrap_or(cid);
                    if ctype.is_empty() || cid.is_empty() {
                        continue;
                    }
                    let label = match ctype {
                        "movie" => format!("Films · {cname}"),
                        "series" => format!("Séries · {cname}"),
                        _ => cname.to_string(),
                    };
                    catalog_specs.push((
                        addon.clone(),
                        ctype.to_string(),
                        cid.to_string(),
                        format!("{label}|{addon_name}"),
                    ));
                    if catalog_specs.len() >= 6 {
                        break;
                    }
                }
                if catalog_specs.len() >= 6 {
                    break;
                }
            }

            let total_specs = catalog_specs.len();
            let mut join_set = tokio::task::JoinSet::new();
            for (spec_idx, (addon, ctype, cid, combined_label)) in
                catalog_specs.into_iter().enumerate()
            {
                let stremio = Arc::clone(&ctrl.stremio);
                let manifest_url = addon.manifest_url.clone();
                join_set.spawn(async move {
                    let res = stremio.fetch_catalog(&addon, &ctype, &cid, None).await;
                    (spec_idx, combined_label, manifest_url, res)
                });
            }

            let mut fetched: Vec<(usize, String, Vec<CatalogMeta>)> = Vec::new();
            let mut errors: Vec<String> = Vec::new();
            let mut error_count = 0usize;
            while let Some(res) = join_set.join_next().await {
                match res {
                    Ok((spec_idx, combined_label, _, Ok(items))) => {
                        if !items.is_empty() {
                            fetched.push((spec_idx, combined_label, items));
                        }
                    }
                    Ok((_, _, manifest_url, Err(err))) => {
                        error_count += 1;
                        let clean = scrub_secrets_from_text(&err, &manifest_url);
                        if !clean.is_empty() && !errors.contains(&clean) && errors.len() < 2 {
                            errors.push(clean);
                        }
                    }
                    Err(_) => {
                        error_count += 1;
                    }
                }
            }

            if ctrl.discover_gen.load(Ordering::Acquire) != gen {
                return;
            }
            fetched.sort_by_key(|(idx, _, _)| *idx);

            let mut rails_data: Vec<(String, String, Vec<CatalogMeta>)> = Vec::new();
            let mut hero_candidates: Vec<CatalogMeta> = Vec::new();

            for (_, combined_label, items) in fetched {
                let (title, sub) = combined_label
                    .split_once('|')
                    .unwrap_or((&combined_label, ""));
                if hero_candidates.is_empty() {
                    hero_candidates = items
                        .iter()
                        .filter(|m| m.background.is_some() && m.description.is_some())
                        .take(HERO_SLIDES)
                        .cloned()
                        .collect();
                    if hero_candidates.is_empty() {
                        hero_candidates.extend(items.first().cloned());
                    }
                }
                let batch: Vec<CatalogMeta> = items.into_iter().take(24).collect();
                rails_data.push((title.to_string(), sub.to_string(), batch));
            }

            let hero_count = hero_candidates.len();
            if let Ok(mut h) = ctrl.hero_items.lock() {
                *h = hero_candidates;
            }

            let discover_error = if rails_data.is_empty() {
                if total_specs == 0 {
                    "Aucun catalogue actif. Vérifiez vos addons dans l'onglet Addons.".to_string()
                } else if !errors.is_empty() {
                    format!("Impossible de charger les catalogues : {}", errors.join(" · "))
                } else if error_count > 0 {
                    "Impossible de charger les catalogues.".to_string()
                } else {
                    "Aucun contenu retourné par vos catalogues.".to_string()
                }
            } else if error_count > 0 && !errors.is_empty() {
                format!(
                    "Certains catalogues n'ont pas répondu ({error_count}/{total_specs}) : {}",
                    errors.join(" · ")
                )
            } else if error_count > 0 {
                format!("Certains catalogues n'ont pas répondu ({error_count}/{total_specs}).")
            } else {
                String::new()
            };

            let rail_poster_jobs: Vec<(usize, usize, String)> = rails_data
                .iter()
                .enumerate()
                .flat_map(|(r_idx, (_, _, items))| {
                    items.iter().enumerate().filter_map(move |(c_idx, m)| {
                        m.poster
                            .as_ref()
                            .filter(|u| !u.is_empty())
                            .map(|u| (r_idx, c_idx, u.clone()))
                    })
                })
                .collect();

            let weak_ui = ctrl.ui_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak_ui.upgrade() else {
                    return;
                };
                ui.set_discover_loading(false);
                ui.set_discover_error(discover_error.into());
                ui.set_hero_count(hero_count as i32);
                let ui_rails: Vec<CatalogRailData> = rails_data
                    .into_iter()
                    .map(|(title, subtitle, items)| {
                        let cards: Vec<MediaCardData> =
                            items.iter().map(catalog_meta_to_card).collect();
                        CatalogRailData {
                            title: title.into(),
                            subtitle: subtitle.into(),
                            items: ModelRc::from(Rc::new(VecModel::from(cards))),
                        }
                    })
                    .collect();
                ui.set_discover_rails(ModelRc::from(Rc::new(VecModel::from(ui_rails))));
            });

            if hero_count > 0 {
                ctrl.show_hero(0);
            }

            for (rail_idx, card_idx, url) in rail_poster_jobs {
                let images = Arc::clone(&ctrl.images);
                let sem = Arc::clone(&ctrl.poster_semaphore);
                let weak_p = ctrl.ui_weak.clone();
                let ctrl_p = Arc::clone(&ctrl);
                ctrl.rt.spawn(async move {
                    if ctrl_p.discover_gen.load(Ordering::Acquire) != gen {
                        return;
                    }
                    let Ok(_permit) = sem.acquire_owned().await else {
                        return;
                    };
                    if ctrl_p.discover_gen.load(Ordering::Acquire) != gen {
                        return;
                    }
                    let Some(decoded) = images.fetch_or_load(&url, 260, 390).await else {
                        return;
                    };
                    if ctrl_p.discover_gen.load(Ordering::Acquire) != gen {
                        return;
                    }
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(ui) = weak_p.upgrade() else {
                            return;
                        };
                        let rails = ui.get_discover_rails();
                        let Some(rail) = rails.row_data(rail_idx) else {
                            return;
                        };
                        let Some(mut item) = rail.items.row_data(card_idx) else {
                            return;
                        };
                        if item.poster_url == url.as_str() {
                            item.poster = decoded_to_slint_image(&decoded);
                            item.has_poster = true;
                            rail.items.set_row_data(card_idx, item);
                        }
                    });
                });
            }
        });
        if let Ok(mut guard) = self.discover_task.lock() {
            *guard = Some(task_handle);
        }
    }

    fn hydrate_list_urls(self: &Arc<Self>, jobs: Vec<(usize, String)>, target: CardTarget) {
        let gen = match target {
            CardTarget::Explore(g) => g,
            _ => 0,
        };
        for (idx, url) in jobs {
            let images = Arc::clone(&self.images);
            let sem = Arc::clone(&self.poster_semaphore);
            let weak = self.ui_weak.clone();
            let ctrl = Arc::clone(self);
            self.rt.spawn(async move {
                if let CardTarget::Explore(_) = target {
                    if ctrl.explore_gen.load(Ordering::Acquire) != gen {
                        return;
                    }
                }
                let Ok(_permit) = sem.acquire_owned().await else {
                    return;
                };
                if let CardTarget::Explore(_) = target {
                    if ctrl.explore_gen.load(Ordering::Acquire) != gen {
                        return;
                    }
                }
                let Some(decoded) = images.fetch_or_load(&url, 260, 390).await else {
                    return;
                };
                if let CardTarget::Explore(_) = target {
                    if ctrl.explore_gen.load(Ordering::Acquire) != gen {
                        return;
                    }
                }
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else {
                        return;
                    };
                    let model = match target {
                        CardTarget::Continue => ui.get_continue_items(),
                        CardTarget::Watchlist => ui.get_watchlist_items(),
                        CardTarget::History => ui.get_history_items(),
                        CardTarget::Explore(_) => ui.get_explore_items(),
                    };
                    let Some(mut item) = model.row_data(idx) else {
                        return;
                    };
                    if item.poster_url == url.as_str() {
                        item.poster = decoded_to_slint_image(&decoded);
                        item.has_poster = true;
                        model.set_row_data(idx, item);
                    }
                });
            });
        }
    }

    fn load_explore(self: &Arc<Self>, media_type: &str, genre: &str) {
        let gen = self.explore_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let addons = self.enabled_addons();
        let mtype = media_type.to_string();
        let genre_str = genre.to_string();
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_explore_loading(true);
            }
        });

        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            let extra = if genre_str != "Tous" && !genre_str.is_empty() {
                Some(json!({ "genre": genre_str }))
            } else {
                None
            };

            let mut results = Vec::new();
            for addon in addons.iter().filter(|a| a.enabled) {
                let Some(catalogs) = addon.manifest.get("catalogs").and_then(|v| v.as_array())
                else {
                    continue;
                };
                let matching = catalogs.iter().find(|c| {
                    c.get("type").and_then(|v| v.as_str()) == Some(mtype.as_str())
                        && (extra.is_none() || catalog_supports_extra(c, "genre"))
                });
                let Some(cat) = matching else {
                    continue;
                };
                let Some(cid) = cat.get("id").and_then(|v| v.as_str()) else {
                    continue;
                };
                if let Ok(items) = ctrl
                    .stremio
                    .fetch_catalog(addon, &mtype, cid, extra.as_ref())
                    .await
                {
                    results = items;
                    break;
                }
            }

            if ctrl.explore_gen.load(Ordering::Acquire) != gen {
                return;
            }
            let batch: Vec<CatalogMeta> = results.into_iter().take(60).collect();
            let poster_jobs: Vec<(usize, String)> = batch
                .iter()
                .enumerate()
                .filter_map(|(i, m)| {
                    m.poster
                        .as_ref()
                        .filter(|u| !u.is_empty())
                        .map(|u| (i, u.clone()))
                })
                .collect();

            let weak_ui = ctrl.ui_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak_ui.upgrade() {
                    let cards: Vec<MediaCardData> =
                        batch.iter().map(catalog_meta_to_card).collect();
                    ui.set_explore_loading(false);
                    ui.set_explore_items(ModelRc::from(Rc::new(VecModel::from(cards))));
                }
            });
            ctrl.hydrate_list_urls(poster_jobs, CardTarget::Explore(gen));
        });
    }

    fn search_explore(self: &Arc<Self>, query: String, media_type: String, genre: String) {
        let trimmed = query.trim().to_string();
        if trimmed.is_empty() {
            self.load_explore(&media_type, &genre);
            return;
        }
        let gen = self.explore_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let addons = self.enabled_addons();
        let ctrl = Arc::clone(self);

        self.rt.spawn(async move {
            tokio::time::sleep(Duration::from_millis(280)).await;
            if ctrl.explore_gen.load(Ordering::Acquire) != gen {
                return;
            }
            let weak_load = ctrl.ui_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak_load.upgrade() {
                    ui.set_explore_loading(true);
                }
            });

            let items = ctrl.stremio.search_all_addons(&addons, &trimmed, None).await;
            if ctrl.explore_gen.load(Ordering::Acquire) != gen {
                return;
            }
            let batch: Vec<CatalogMeta> = items.into_iter().take(60).collect();
            let poster_jobs: Vec<(usize, String)> = batch
                .iter()
                .enumerate()
                .filter_map(|(i, m)| {
                    m.poster
                        .as_ref()
                        .filter(|u| !u.is_empty())
                        .map(|u| (i, u.clone()))
                })
                .collect();

            let weak_ui = ctrl.ui_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak_ui.upgrade() {
                    let cards: Vec<MediaCardData> =
                        batch.iter().map(catalog_meta_to_card).collect();
                    ui.set_explore_loading(false);
                    ui.set_explore_items(ModelRc::from(Rc::new(VecModel::from(cards))));
                }
            });
            ctrl.hydrate_list_urls(poster_jobs, CardTarget::Explore(gen));
        });
    }

    fn open_detail_page(self: &Arc<Self>, card: CardOpenInput, auto_play_best: bool) {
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
            ui.set_has_detail_poster(false);
            ui.set_has_detail_backdrop(false);
            ui.set_detail_in_library(in_lib);
            ui.set_detail_genres("".into());
            ui.set_detail_director("".into());
            ui.set_detail_cast("".into());
            ui.set_detail_runtime("".into());
            ui.set_detail_has_trailer(false);
            ui.set_detail_can_resume(false);
            ui.set_detail_loading_meta(true);
            ui.set_detail_loading_streams(true);
            ui.set_detail_resolving_stream(false);
            ui.set_detail_stream_error("".into());
            ui.set_player_active_stream_index(-1);
            ui.set_detail_seasons(ModelRc::from(Rc::new(VecModel::<i32>::default())));
            ui.set_detail_episodes(ModelRc::from(Rc::new(VecModel::default())));
            ui.set_detail_streams(ModelRc::from(Rc::new(VecModel::default())));
            ui.set_detail_quality_filter("all".into());
            ui.set_detail_lang_filter("all".into());
            ui.set_detail_sort_mode("default".into());
        });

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

                let poster_url = meta.poster.clone().unwrap_or_else(|| fallback_poster.clone());
                let backdrop_url = meta
                    .background
                    .clone()
                    .or_else(|| meta.poster.clone())
                    .unwrap_or_default();

                let genres_txt = meta.genres.join(" · ");
                let director_txt = meta.director.join(", ");
                let cast_txt = meta
                    .cast
                    .iter()
                    .take(8)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                let runtime_txt = meta.runtime.clone().unwrap_or_default();
                let has_trailer = meta.youtube_trailer_id().is_some();
                let selected_ep = target_video_id.clone();

                let meta_title = meta.name.clone();
                let meta_desc = meta.description.clone().unwrap_or_default();
                let meta_year = meta.release_info.clone().unwrap_or_default();
                let meta_rating = meta.imdb_rating.clone().unwrap_or_default();
                let poster_url_ui = poster_url.clone();
                let backdrop_url_ui = backdrop_url.clone();

                if let Ok(mut d) = ctrl.detail.lock() {
                    if let Some(ctx) = d.as_mut() {
                        ctx.all_episodes = meta.videos.clone();
                        ctx.meta = Some(meta);
                        ctx.selected_episode_id = selected_ep.clone();
                    }
                }

                let ep_progress = ctrl.episode_progress(&media_id);
                let can_resume = if seasons_list.is_empty() {
                    ctrl.resume_seconds_for(&media_id, None, None).is_some()
                } else {
                    ctrl.resume_seconds_for(&media_id, Some(active_season), active_ep_num)
                        .is_some()
                };
                let weak_ui = ctrl.ui_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak_ui.upgrade() else {
                        return;
                    };
                    let mut updated = ui.get_detail_media();
                    updated.title = meta_title.into();
                    updated.description = meta_desc.into();
                    updated.year = meta_year.into();
                    updated.rating = meta_rating.into();
                    updated.poster_url = poster_url_ui.into();
                    updated.backdrop_url = backdrop_url_ui.into();

                    let ui_eps: Vec<_> = season_eps
                        .iter()
                        .map(|ep| episode_to_item(ep, &ep_progress))
                        .collect();
                    ui.set_detail_loading_meta(false);
                    ui.set_detail_media(updated);
                    ui.set_detail_genres(genres_txt.into());
                    ui.set_detail_director(director_txt.into());
                    ui.set_detail_cast(cast_txt.into());
                    ui.set_detail_runtime(runtime_txt.into());
                    ui.set_detail_has_trailer(has_trailer);
                    ui.set_detail_can_resume(can_resume);
                    ui.set_detail_seasons(ModelRc::from(Rc::new(VecModel::from(seasons_list))));
                    ui.set_detail_selected_season(active_season);
                    ui.set_detail_episodes(ModelRc::from(Rc::new(VecModel::from(ui_eps))));
                    ui.set_detail_selected_episode_id(selected_ep.into());
                });

                if !poster_url.is_empty() {
                    let ctrl_p = Arc::clone(&ctrl);
                    let media_id_p = media_id.clone();
                    ctrl.rt.spawn(async move {
                        let Some(decoded) = ctrl_p.images.fetch_or_load(&poster_url, 320, 480).await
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
                                    ui.set_detail_poster(decoded_to_slint_image(&decoded));
                                    ui.set_has_detail_poster(true);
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

            let (stream_report, subs) = tokio::join!(
                ctrl.stremio.fetch_streams_detailed(
                    &addons,
                    &media_type,
                    &target_video_id,
                    &settings,
                    false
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
            let _ = slint::invoke_from_event_loop(move || {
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

    fn reload_streams_for_video(self: &Arc<Self>, video_id: String, bypass_cache: bool) {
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

        let addons = self.enabled_addons();
        let settings = self.current_settings();
        let ctrl = Arc::clone(self);

        let task_handle = self.rt.spawn(async move {
            let (stream_report, subs) = tokio::join!(
                ctrl.stremio.fetch_streams_detailed(
                    &addons,
                    &media_type,
                    &video_id,
                    &settings,
                    bypass_cache
                ),
                ctrl.stremio
                    .fetch_subtitles(&addons, &media_type, &video_id)
            );
            if ctrl.detail_gen.load(Ordering::Acquire) != gen
                || ctrl.streams_gen.load(Ordering::Acquire) != sgen
            {
                return;
            }
            let err_banner = if stream_report.streams.is_empty() && !stream_report.addon_errors.is_empty() {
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
            let _ = slint::invoke_from_event_loop(move || {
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

    fn apply_stream_filters(&self, quality_filter: &str, lang_filter: &str, sort_mode: &str) {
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
                ui.set_detail_loading_streams(false);
                ui.set_detail_streams(ModelRc::from(Rc::new(VecModel::from(ui_items))));
            }
        });
    }

    fn launch_stream_index(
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

            let alang = match settings.default_audio_language.as_str() {
                "en" => "eng,en,fre,fra,fr",
                _ => "fre,fra,fr,eng,en",
            };
            let slang = match settings.default_subtitle_language.as_str() {
                "off" => "",
                "en" => "eng,en,fre,fra,fr",
                _ => "fre,fra,fr,eng,en",
            };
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
                        url: url.clone(),
                        title,
                        start_time,
                        headers,
                        subtitles: if subs.is_empty() { None } else { Some(subs) },
                        external_window: Some(false),
                        alang: Some(alang.into()),
                        slang: Some(slang.into()),
                        sub_scale: Some(sub_scale),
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
                        external_window: Some(false),
                        alang: Some(alang.into()),
                        slang: Some(slang.into()),
                        sub_scale: Some(sub_scale),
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
                    let yt = chosen
                        .stream
                        .yt_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|y| !y.is_empty())
                        .map(|y| format!("https://www.youtube.com/watch?v={y}"));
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
                        .map(str::trim)
                        .filter(|u| !u.is_empty())
                    {
                        Some(url) => StreamAction::OpenBrowser {
                            url: url.to_string(),
                            toast: "Lien externe ouvert dans le navigateur.",
                        },
                        None => StreamAction::Error("URL externe manquante.".into()),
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
                        req.url = url.clone();
                        Ok((req, session))
                    }
                    Err(err) => Err((err, req.title)),
                },
                StreamAction::OpenBrowser { .. } | StreamAction::Error(_) => unreachable!(),
            };

            if ctrl.stream_open_gen.load(Ordering::Acquire) != open_gen {
                return;
            }

            match resolved {
                Err((err, req_title)) => {
                    let weak = ctrl.ui_weak.clone();
                    let err_detail = err.clone();
                    let err_player = err.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.set_detail_resolving_stream(false);
                            ui.set_detail_stream_error(err_detail.into());
                            if keep_player_open {
                                let mut ps = ui.get_player_state();
                                ps.status = "error".into();
                                ps.title = req_title.into();
                                ps.buffering = false;
                                ps.error = err_player.into();
                                ui.set_player_state(ps);
                            }
                        }
                    });
                    ctrl.show_toast(err);
                }
                Ok((req, session)) => {
                    if let Ok(mut guard) = ctrl.active_session.lock() {
                        *guard = Some(session.clone());
                    }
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
                            );
                            ui.set_player_state(init_state);
                        }
                    });

                    let player = Arc::clone(&ctrl.player);
                    let c = Arc::clone(&ctrl);
                    let _ = ctrl
                        .rt
                        .spawn_blocking(move || {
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
                }
            }
        });
        if let Ok(mut guard) = self.stream_open_task.lock() {
            *guard = Some(task_handle);
        }
    }

    fn persist_progress(self: &Arc<Self>, state: &MpvPlaybackState, refresh_after: bool) {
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

    fn finish_active_session(self: &Arc<Self>, state: &MpvPlaybackState, refresh_views: bool) {
        self.persist_progress(state, refresh_views);
        let closed_session = self
            .active_session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(session) = closed_session {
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

    fn bind_player_events(self: &Arc<Self>) {
        let ctrl = Arc::clone(self);
        self.player.set_event_callback(Arc::new(move |ev| match ev {
            PlayerEvent::State(state) => {
                let (has_next, next_label, should_save, scrobble_info) = {
                    let mut guard = ctrl.active_session.lock().unwrap_or_else(PoisonError::into_inner);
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

                        (has_next, next_label, should_save, scrobble_action)
                    } else {
                        (false, String::new(), false, None)
                    }
                };

                if should_save {
                    ctrl.persist_progress(&state, false);
                }

                if let Some((action, mtype, mid, s, e, pos, dur)) = scrobble_info {
                    ctrl.spawn_trakt_scrobble(action, mtype, mid, s, e, pos, dur);
                }

                let weak = ctrl.ui_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        let ui_state = playback_state_to_ui(&state, has_next, &next_label);
                        ui.set_player_state(ui_state);
                    }
                });
            }
            PlayerEvent::Closed(state) => {
                let next_ep_opt = ctrl
                    .active_session
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_ref()
                    .and_then(|session| session.next_episode.clone());

                let settings = ctrl.current_settings();
                let should_autoplay =
                    state.eof_reached && settings.auto_play_next_episode && next_ep_opt.is_some();

                ctrl.finish_active_session(&state, !should_autoplay);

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

    fn play_episode_auto(self: &Arc<Self>, ep: EpisodeVideo) {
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
                ctrl.stremio.fetch_streams_detailed(
                    &addons,
                    &media_type,
                    &ep_id,
                    &settings,
                    false
                ),
                ctrl.stremio
                    .fetch_subtitles(&addons, &media_type, &ep_id)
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

    fn load_calendar(self: &Arc<Self>) {
        let gen = self.calendar_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let series_ids: Vec<String> = {
            let guard = self.store.lock().unwrap_or_else(PoisonError::into_inner);
            let mut seen = BTreeSet::new();
            let mut ids = Vec::new();
            for entry in guard
                .list_library()
                .into_iter()
                .filter_map(|v| serde_json::from_value::<LibraryEntry>(v).ok())
            {
                if entry.media_type == "series" && seen.insert(entry.id.clone()) {
                    ids.push(entry.id);
                }
            }
            for entry in guard
                .list_progress()
                .into_iter()
                .filter_map(|v| serde_json::from_value::<ProgressEntry>(v).ok())
            {
                if entry.media_type == "series" && seen.insert(entry.media_id.clone()) {
                    ids.push(entry.media_id);
                }
            }
            ids.truncate(15);
            ids
        };

        if series_ids.is_empty() {
            let weak = self.ui_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_calendar_loading(false);
                    ui.set_calendar_items(ModelRc::from(Rc::new(VecModel::default())));
                    apply_calendar_view(&ui);
                }
            });
            return;
        }

        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_calendar_loading(true);
            }
        });

        let addons = self.enabled_addons();
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            let mut handles = Vec::with_capacity(series_ids.len());
            for id in series_ids {
                let stremio = ctrl.stremio.clone();
                let addons = addons.clone();
                handles.push(tokio::spawn(async move {
                    stremio.fetch_meta(&addons, "series", &id).await.ok()
                }));
            }
            let mut metas = Vec::new();
            for h in handles {
                if let Ok(Some(meta)) = h.await {
                    metas.push(meta);
                }
            }
            if ctrl.calendar_gen.load(Ordering::Acquire) != gen {
                return;
            }
            let today = Utc::now().date_naive();
            let items = collect_calendar_episodes(&metas, today);
            let weak = ctrl.ui_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_calendar_loading(false);
                    ui.set_calendar_items(ModelRc::from(Rc::new(VecModel::from(items))));
                    apply_calendar_view(&ui);
                }
            });
        });
    }

    fn bind_ui_callbacks(self: &Arc<Self>, ui: &MainWindow) {
        {
            let weak_fs = ui.as_weak();
            ui.window().on_winit_window_event(move |win, event| {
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
            ui.on_open_calendar_episode(move |ep| {
                if let Ok(mut prev) = ctrl.previous_page.lock() {
                    *prev = "calendar".into();
                }
                let input = CardOpenInput {
                    id: ep.media_id.to_string(),
                    media_type: "series".into(),
                    title: ep.series_name.to_string(),
                    year: String::new(),
                    rating: String::new(),
                    poster_url: String::new(),
                    backdrop_url: String::new(),
                    description: String::new(),
                    episode_id: ep.episode_id.to_string(),
                    season: ep.season,
                    resume_seconds: 0.0,
                };
                ctrl.open_detail_page(input, false);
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
            ui.on_explore_filter_changed(move |mtype, genre| {
                ctrl.load_explore(mtype.as_str(), genre.as_str());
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
            ui.on_detail_back(move || {
                let _ = ctrl.cancel_streams_task();
                let _ = ctrl.cancel_stream_open_task();
                let prev = ctrl
                    .previous_page
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_else(|_| "discover".into());
                if let Some(ui) = weak.upgrade() {
                    ui.set_detail_resolving_stream(false);
                    ui.set_current_page(prev.into());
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
            ui.on_hero_trailer(move |idx| {
                let yt = ctrl.hero_items.lock().ok().and_then(|h| {
                    h.get(idx.max(0) as usize)
                        .and_then(|m| m.trailer_streams.iter().find_map(|t| t.yt_id.clone()))
                });
                match yt {
                    Some(id) => open_in_browser(&format!("https://www.youtube.com/watch?v={id}")),
                    None => ctrl.show_toast("Aucune bande-annonce disponible."),
                }
            });
        }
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
                let yt = ctrl
                    .detail
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().and_then(|c| c.meta.as_ref()?.youtube_trailer_id()));
                match yt {
                    Some(id) => open_in_browser(&format!("https://www.youtube.com/watch?v={id}")),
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
                                    ui.set_detail_episodes(ModelRc::from(Rc::new(VecModel::from(ui_eps))));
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
            let weak = ui.as_weak();
            ui.on_filter_addons(move || {
                if let Some(ui) = weak.upgrade() {
                    apply_addons_view(&ui);
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_install_addon(move |raw_url| {
                let url_str = raw_url.trim().to_string();
                if url_str.is_empty() {
                    return;
                }
                if let Some(ui) = weak.upgrade() {
                    ui.set_addon_installing(true);
                }
                let c = Arc::clone(&ctrl);
                let w = weak.clone();
                ctrl.rt.spawn(async move {
                    let res = c.stremio.fetch_manifest(&url_str).await;
                    let msg = match res {
                        Ok((manifest_url, base_url, manifest)) => {
                            let name = manifest
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("Addon")
                                .to_string();
                            let saved = c
                                .run_store_write(move |store| {
                                    store.upsert_addon(manifest_url, base_url, manifest)
                                })
                                .await;
                            match saved {
                                Ok(Ok(_)) => {
                                    c.refresh_local_views();
                                    format!("Addon « {name} » installé.")
                                }
                                Ok(Err(e)) => e,
                                Err(e) => e,
                            }
                        }
                        Err(err) => err,
                    };
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            ui.set_addon_installing(false);
                        }
                    });
                    c.show_toast(msg);
                });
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
                    "interfaceZoom": s.interface_zoom,
                    "showSpotlight": s.show_spotlight,
                });
                let c = Arc::clone(&ctrl);
                ctrl.store_worker.enqueue(move || {
                    if let Ok(mut store) = c.store.lock() {
                        store.update_settings(patch);
                    }
                    c.show_toast("Préférences enregistrées.");
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_export_backup(move |raw_path| {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                if ui.get_backup_busy() {
                    return;
                }
                ui.set_backup_busy(true);
                ui.set_backup_status("Export en cours...".into());

                let raw = raw_path.to_string();
                let c = Arc::clone(&ctrl);
                let w = weak.clone();
                ctrl.rt.spawn(async move {
                    let config_dir = {
                        let guard = c.store.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.config_dir().to_path_buf()
                    };
                    let default_name = format!(
                        "watchr-backup-{}.json",
                        Utc::now().format("%Y%m%d-%H%M%S")
                    );
                    let default_file = config_dir.join(&default_name);

                    let target_opt = c
                        .rt
                        .spawn_blocking(move || {
                            let trimmed = raw.trim();
                            if !trimmed.is_empty() {
                                let expanded = expand_user_path(trimmed);
                                if expanded.is_dir() {
                                    return Ok(Some(expanded.join(&default_name)));
                                }
                                return Ok(Some(expanded));
                            }
                            match pick_backup_save_path(&default_file) {
                                DialogPick::Selected(p) => Ok(Some(p)),
                                DialogPick::Cancelled => Ok(None),
                                DialogPick::Unavailable => Ok(Some(default_file)),
                            }
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("Erreur tâche export : {e}")));

                    let target = match target_opt {
                        Ok(Some(p)) => p,
                        Ok(None) => {
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = w.upgrade() {
                                    ui.set_backup_busy(false);
                                    ui.set_backup_status("".into());
                                }
                            });
                            return;
                        }
                        Err(err) => {
                            let clean = scrub_secrets_from_text(&err, "");
                            let clean_ui = clean.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = w.upgrade() {
                                    ui.set_backup_busy(false);
                                    ui.set_backup_status(clean_ui.into());
                                }
                            });
                            c.show_toast(clean);
                            return;
                        }
                    };

                    let payload = {
                        let guard = c.store.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.export_backup()
                    };
                    let target_write = target.clone();
                    let write_res = c
                        .rt
                        .spawn_blocking(move || {
                            let bytes = serde_json::to_vec_pretty(&payload)
                                .map_err(|e| format!("Sérialisation JSON impossible : {e}"))?;
                            write_private_file(&target_write, &bytes)
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("Erreur écriture sauvegarde : {e}")));

                    match write_res {
                        Ok(()) => {
                            let display_path = target.to_string_lossy().to_string();
                            let status = format!("Sauvegarde exportée : {display_path}");
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = w.upgrade() {
                                    ui.set_backup_busy(false);
                                    ui.set_backup_path(display_path.into());
                                    ui.set_backup_status(status.into());
                                }
                            });
                            c.show_toast("Sauvegarde exportée.");
                        }
                        Err(err) => {
                            let clean = scrub_secrets_from_text(&err, "");
                            let clean_ui = clean.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = w.upgrade() {
                                    ui.set_backup_busy(false);
                                    ui.set_backup_status(clean_ui.into());
                                }
                            });
                            c.show_toast(clean);
                        }
                    }
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_import_backup(move |raw_path| {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                if ui.get_backup_busy() {
                    return;
                }
                ui.set_backup_busy(true);
                ui.set_backup_status("Import en cours...".into());

                let raw = raw_path.to_string();
                let c = Arc::clone(&ctrl);
                let w = weak.clone();
                ctrl.rt.spawn(async move {
                    let config_dir = {
                        let guard = c.store.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.config_dir().to_path_buf()
                    };

                    let picked = c
                        .rt
                        .spawn_blocking(move || -> Result<Option<PathBuf>, String> {
                            let trimmed = raw.trim();
                            if !trimmed.is_empty() {
                                return Ok(Some(expand_user_path(trimmed)));
                            }
                            match pick_backup_open_path(&config_dir) {
                                DialogPick::Selected(p) => Ok(Some(p)),
                                DialogPick::Cancelled => Ok(None),
                                DialogPick::Unavailable => {
                                    Err("Indiquez le chemin du fichier JSON à importer.".into())
                                }
                            }
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("Erreur sélection sauvegarde : {e}")));

                    let source_path = match picked {
                        Ok(Some(p)) => p,
                        Ok(None) => {
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = w.upgrade() {
                                    ui.set_backup_busy(false);
                                    ui.set_backup_status("".into());
                                }
                            });
                            return;
                        }
                        Err(err) => {
                            let clean = scrub_secrets_from_text(&err, "");
                            let clean_ui = clean.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = w.upgrade() {
                                    ui.set_backup_busy(false);
                                    ui.set_backup_status(clean_ui.into());
                                }
                            });
                            c.show_toast(clean);
                            return;
                        }
                    };

                    let read_path = source_path.clone();
                    let parsed_res = c
                        .rt
                        .spawn_blocking(move || -> Result<serde_json::Value, String> {
                            let meta = std::fs::metadata(&read_path)
                                .map_err(|e| format!("Fichier introuvable : {e}"))?;
                            if meta.len() > MAX_BACKUP_BYTES {
                                return Err("Fichier de sauvegarde trop volumineux (max 20 Mo).".into());
                            }
                            let raw_bytes = std::fs::read(&read_path)
                                .map_err(|e| format!("Lecture impossible : {e}"))?;
                            let val: serde_json::Value = serde_json::from_slice(&raw_bytes)
                                .map_err(|e| format!("JSON invalide : {e}"))?;
                            let obj = val.as_object().ok_or_else(|| {
                                "Format de sauvegarde invalide (objet JSON attendu).".to_string()
                            })?;
                            let has_known_key = ["addons", "library", "progress", "settings"]
                                .iter()
                                .any(|k| obj.contains_key(*k));
                            if !has_known_key {
                                return Err(
                                    "Ce fichier JSON ne semble pas être une sauvegarde WatchR.".into(),
                                );
                            }
                            Ok(val)
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("Erreur lecture sauvegarde : {e}")));

                    let payload = match parsed_res {
                        Ok(v) => v,
                        Err(err) => {
                            let clean = scrub_secrets_from_text(&err, "");
                            let clean_ui = clean.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = w.upgrade() {
                                    ui.set_backup_busy(false);
                                    ui.set_backup_status(clean_ui.into());
                                }
                            });
                            c.show_toast(clean);
                            return;
                        }
                    };

                    let report = match c
                        .run_store_write(move |store| store.import_backup(payload))
                        .await
                    {
                        Ok(r) => r,
                        Err(err) => {
                            let clean = scrub_secrets_from_text(&err, "");
                            let clean_ui = clean.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = w.upgrade() {
                                    ui.set_backup_busy(false);
                                    ui.set_backup_status(clean_ui.into());
                                }
                            });
                            c.show_toast(clean);
                            return;
                        }
                    };

                    let imported = report.get("imported");
                    let addons_n = imported
                        .and_then(|v| v.get("addons"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let lib_n = imported
                        .and_then(|v| v.get("library"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let prog_n = imported
                        .and_then(|v| v.get("progress"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let has_settings = imported
                        .and_then(|v| v.get("settings"))
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);

                    let summary = format!(
                        "Import terminé : {addons_n} addons, {lib_n} titres, {prog_n} progressions{}.",
                        if has_settings { ", réglages appliqués" } else { "" }
                    );
                    let display_path = source_path.to_string_lossy().to_string();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            ui.set_backup_busy(false);
                            ui.set_backup_path(display_path.into());
                            ui.set_backup_status(summary.into());
                        }
                    });
                    c.refresh_local_views();
                    c.load_discover();
                    c.show_toast("Sauvegarde importée.");
                });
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
                let c = Arc::clone(&ctrl);
                let w = weak.clone();
                ctrl.rt.spawn(async move {
                    match trakt::request_device_code(&cid).await {
                        Ok(dev) => {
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

                            let interval = dev.interval.max(4);
                            let max_polls = (dev.expires_in / interval).min(60);
                            for _ in 0..max_polls {
                                tokio::time::sleep(Duration::from_secs(interval)).await;
                                match trakt::poll_device_token(&cid, &csec, &dev.device_code).await {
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
                                    Ok(TraktPollResult::Pending)
                                    | Ok(TraktPollResult::SlowDown) => continue,
                                    Ok(TraktPollResult::Expired) | Err(_) => break,
                                }
                            }
                            c.show_toast("Autorisation Trakt expirée.");
                        }
                        Err(err) => c.show_toast(err),
                    }
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_disconnect_trakt(move || {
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

        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_player_close(move || {
                let _ = ctrl.cancel_stream_open_task();
                let state = ctrl.player.get_state();
                ctrl.finish_active_session(&state, true);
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
            let p = Arc::clone(&self.player);
            let rt = self.rt.clone();
            ui.on_player_toggle_pause(move || {
                let p2 = Arc::clone(&p);
                rt.spawn_blocking(move || {
                    let _ = p2.toggle_pause();
                });
            });
        }
        {
            let p = Arc::clone(&self.player);
            let rt = self.rt.clone();
            ui.on_player_seek_relative(move |secs| {
                let p2 = Arc::clone(&p);
                rt.spawn_blocking(move || {
                    let _ = p2.seek(secs as f64, "relative");
                });
            });
        }
        {
            let p = Arc::clone(&self.player);
            let rt = self.rt.clone();
            ui.on_player_seek_absolute(move |secs| {
                let p2 = Arc::clone(&p);
                rt.spawn_blocking(move || {
                    let _ = p2.seek(secs as f64, "absolute");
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
            ui.on_player_select_audio(move |id| {
                let p2 = Arc::clone(&p);
                rt.spawn_blocking(move || {
                    let _ = p2.set_audio_track(id as i64);
                });
            });
        }
        {
            let p = Arc::clone(&self.player);
            let rt = self.rt.clone();
            ui.on_player_select_subtitle(move |id| {
                let p2 = Arc::clone(&p);
                rt.spawn_blocking(move || {
                    let val = if id <= 0 { json!("no") } else { json!(id) };
                    let _ = p2.set_subtitle_track(val);
                });
            });
        }
        {
            let p = Arc::clone(&self.player);
            let rt = self.rt.clone();
            ui.on_player_cycle_speed(move || {
                let cur = p.get_state().speed;
                let next = if cur < 1.15 {
                    1.25
                } else if cur < 1.4 {
                    1.5
                } else if cur < 1.9 {
                    2.0
                } else {
                    1.0
                };
                let p2 = Arc::clone(&p);
                rt.spawn_blocking(move || {
                    let _ = p2.set_speed(next);
                });
            });
        }
        {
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
            ui.on_player_adjust(move |action, value| {
                let state = p.get_state();
                let value = f64::from(value);
                let p2 = Arc::clone(&p);
                match action.as_str() {
                    "audio-cycle" => {
                        if let Some(id) = next_track_id(&state.audio_tracks, false) {
                            rt.spawn_blocking(move || p2.set_audio_track(id));
                        }
                    }
                    "sub-cycle" => {
                        let target = next_track_id(&state.subtitle_tracks, true).map_or(json!("no"), |id| json!(id));
                        rt.spawn_blocking(move || p2.set_subtitle_track(target));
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
                let req_opt = ctrl
                    .last_open_request
                    .lock()
                    .ok()
                    .and_then(|g| g.clone());
                let Some(mut req) = req_opt else {
                    return;
                };
                let state = ctrl.player.get_state();
                ctrl.finish_active_session(&state, true);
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

#[derive(Clone, Copy)]
enum CardTarget {
    Continue,
    Watchlist,
    History,
    Explore(u64),
}

const HERO_SLIDES: usize = 6;
const MAX_BACKUP_BYTES: u64 = 20 * 1024 * 1024;

fn expand_user_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" || trimmed.starts_with("~/") || trimmed.starts_with("~\\") {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        if let Some(base) = home {
            if trimmed == "~" {
                return base;
            }
            return base.join(&trimmed[2..]);
        }
    }
    PathBuf::from(trimmed)
}

enum DialogPick {
    Selected(PathBuf),
    Cancelled,
    Unavailable,
}

#[cfg(all(unix, not(target_os = "macos")))]
fn run_linux_file_dialog(save: bool, target_hint: &std::path::Path) -> DialogPick {
    use std::io::ErrorKind;
    let hint = target_hint.to_string_lossy().to_string();
    let mut zenity = std::process::Command::new("zenity");
    zenity.arg("--file-selection");
    if save {
        zenity
            .args(["--save", "--confirm-overwrite", "--title=Exporter la sauvegarde WatchR"])
            .arg(format!("--filename={hint}"));
    } else {
        zenity
            .args(["--title=Importer une sauvegarde WatchR"])
            .arg(format!("--filename={hint}/"));
    }
    zenity.args(["--file-filter=Sauvegarde JSON (*.json) | *.json"]);
    match zenity.output() {
        Ok(out) => {
            if !out.status.success() {
                return DialogPick::Cancelled;
            }
            let picked = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return if picked.is_empty() {
                DialogPick::Cancelled
            } else {
                DialogPick::Selected(PathBuf::from(picked))
            };
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(_) => return DialogPick::Unavailable,
    }

    let mut kdialog = std::process::Command::new("kdialog");
    if save {
        kdialog.args([
            "--getsavefilename",
            &hint,
            "*.json|Sauvegarde JSON (*.json)",
        ]);
    } else {
        kdialog.args([
            "--getopenfilename",
            &hint,
            "*.json|Sauvegarde JSON (*.json)",
        ]);
    }
    match kdialog.output() {
        Ok(out) => {
            if !out.status.success() {
                return DialogPick::Cancelled;
            }
            let picked = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if picked.is_empty() {
                DialogPick::Cancelled
            } else {
                DialogPick::Selected(PathBuf::from(picked))
            }
        }
        Err(_) => DialogPick::Unavailable,
    }
}

fn pick_backup_save_path(default_file: &std::path::Path) -> DialogPick {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        run_linux_file_dialog(true, default_file)
    }
    #[cfg(target_os = "macos")]
    {
        let dir = default_file
            .parent()
            .map(|p| p.to_string_lossy().replace('"', "\\\""))
            .unwrap_or_default();
        let name = default_file
            .file_name()
            .map(|n| n.to_string_lossy().replace('"', "\\\""))
            .unwrap_or_else(|| "watchr-backup.json".into());
        let script = format!(
            "POSIX path of (choose file name with prompt \"Exporter la sauvegarde WatchR\" default name \"{name}\" default location POSIX file \"{dir}\")"
        );
        match std::process::Command::new("osascript")
            .args(["-e", &script])
            .output()
        {
            Ok(out) => {
                if !out.status.success() {
                    return DialogPick::Cancelled;
                }
                let picked = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if picked.is_empty() {
                    DialogPick::Cancelled
                } else {
                    DialogPick::Selected(PathBuf::from(picked))
                }
            }
            Err(_) => DialogPick::Unavailable,
        }
    }
    #[cfg(target_os = "windows")]
    {
        let dir = default_file
            .parent()
            .map(|p| p.to_string_lossy().replace('\'', "''"))
            .unwrap_or_default();
        let name = default_file
            .file_name()
            .map(|n| n.to_string_lossy().replace('\'', "''"))
            .unwrap_or_else(|| "watchr-backup.json".into());
        let ps = format!(
            "Add-Type -AssemblyName System.Windows.Forms; \
             $d = New-Object System.Windows.Forms.SaveFileDialog; \
             $d.Filter = 'JSON (*.json)|*.json'; \
             $d.InitialDirectory = '{dir}'; \
             $d.FileName = '{name}'; \
             if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.FileName }} else {{ exit 1 }}"
        );
        match std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps])
            .output()
        {
            Ok(out) => {
                if !out.status.success() {
                    return DialogPick::Cancelled;
                }
                let picked = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if picked.is_empty() {
                    DialogPick::Cancelled
                } else {
                    DialogPick::Selected(PathBuf::from(picked))
                }
            }
            Err(_) => DialogPick::Unavailable,
        }
    }
}

fn pick_backup_open_path(default_dir: &std::path::Path) -> DialogPick {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        run_linux_file_dialog(false, default_dir)
    }
    #[cfg(target_os = "macos")]
    {
        let dir = default_dir.to_string_lossy().replace('"', "\\\"");
        let script = format!(
            "POSIX path of (choose file with prompt \"Importer une sauvegarde WatchR\" of type {{\"public.json\"}} default location POSIX file \"{dir}\")"
        );
        match std::process::Command::new("osascript")
            .args(["-e", &script])
            .output()
        {
            Ok(out) => {
                if !out.status.success() {
                    return DialogPick::Cancelled;
                }
                let picked = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if picked.is_empty() {
                    DialogPick::Cancelled
                } else {
                    DialogPick::Selected(PathBuf::from(picked))
                }
            }
            Err(_) => DialogPick::Unavailable,
        }
    }
    #[cfg(target_os = "windows")]
    {
        let dir = default_dir.to_string_lossy().replace('\'', "''");
        let ps = format!(
            "Add-Type -AssemblyName System.Windows.Forms; \
             $d = New-Object System.Windows.Forms.OpenFileDialog; \
             $d.Filter = 'JSON (*.json)|*.json'; \
             $d.InitialDirectory = '{dir}'; \
             if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.FileName }} else {{ exit 1 }}"
        );
        match std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps])
            .output()
        {
            Ok(out) => {
                if !out.status.success() {
                    return DialogPick::Cancelled;
                }
                let picked = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if picked.is_empty() {
                    DialogPick::Cancelled
                } else {
                    DialogPick::Selected(PathBuf::from(picked))
                }
            }
            Err(_) => DialogPick::Unavailable,
        }
    }
}

fn close_player_ui(ui: &MainWindow) {
    ui.set_player_open(false);
    apply_fullscreen(ui, false);
    ui.invoke_restore_focus();
}

/// Applies borderless fullscreen reliably on Wayland/KDE, X11, Windows, and macOS.
fn apply_fullscreen(ui: &MainWindow, enabled: bool) {
    ui.set_is_fullscreen(enabled);
    if enabled {
        ui.window().set_maximized(false);
    }
    ui.window().set_fullscreen(enabled);
    ui.window().with_winit_window(|w| {
        let target = if enabled {
            Some(winit::window::Fullscreen::Borderless(w.current_monitor()))
        } else {
            None
        };
        w.set_fullscreen(target);
        w.request_redraw();
    });
    ui.window().request_redraw();
}

/// Picks the best non-error HTTP/HLS stream, falling back to P2P if no direct stream exists.
fn pick_best_stream_index(streams: &[ResolvedStream]) -> Option<usize> {
    streams
        .iter()
        .position(|s| {
            matches!(
                s.kind,
                StreamTransportKind::Http | StreamTransportKind::Hls
            ) && !is_addon_error_stream(&s.stream)
        })
        .or_else(|| {
            streams
                .iter()
                .position(|s| s.kind == StreamTransportKind::P2p && !is_addon_error_stream(&s.stream))
        })
}

/// Opens `url` in the system browser without blocking the UI.
fn open_in_browser(url: &str) {
    #[cfg(target_os = "windows")]
    let result = std::process::Command::new("cmd").args(["/C", "start", "", url]).spawn();
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open").arg(url).spawn();
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let result = std::process::Command::new("xdg-open").arg(url).spawn();
    if let Err(err) = result {
        tracing::warn!("Impossible d'ouvrir le navigateur : {err}");
    }
}

/// Rebuilds the visible Calendar list according to the selected mode (`upcoming`, `recent`, `all`).
fn apply_calendar_view(ui: &MainWindow) {
    let source = ui.get_calendar_items();
    let mode = ui.get_calendar_filter().to_string();
    let filtered = FilterModel::new(source, move |ep: &CalendarEpisodeData| {
        calendar_matches_mode(ep.is_upcoming, &mode)
    });
    ui.set_calendar_visible_items(ModelRc::new(filtered));
}

fn calendar_matches_mode(is_upcoming: bool, mode: &str) -> bool {
    match mode {
        "upcoming" => is_upcoming,
        "recent" => !is_upcoming,
        _ => true,
    }
}

/// Collects episodes from `metas` released within the last 30 days or upcoming, sorted chronologically.
fn collect_calendar_episodes(metas: &[MetaDetail], today: NaiveDate) -> Vec<CalendarEpisodeData> {
    let min_date = today - ChronoDuration::days(30);
    let mut rows: Vec<(NaiveDate, i32, i32, CalendarEpisodeData)> = Vec::new();
    for meta in metas {
        for v in &meta.videos {
            let Some(raw) = v.released.as_deref() else {
                continue;
            };
            let Some(date) = raw.get(..10).and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()) else {
                continue;
            };
            if date < min_date {
                continue;
            }
            let s = v.season.unwrap_or(1) as i32;
            let e = v.episode.unwrap_or(1) as i32;
            rows.push((
                date,
                s,
                e,
                CalendarEpisodeData {
                    media_id: meta.id.as_str().into(),
                    episode_id: v.id.as_str().into(),
                    series_name: meta.name.as_str().into(),
                    season: s,
                    episode: e,
                    code: format!("S{s:02}E{e:02}").into(),
                    title: v.display_title().into(),
                    released: date.format("%Y-%m-%d").to_string().into(),
                    is_upcoming: date >= today,
                },
            ));
        }
    }
    rows.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.3.series_name.cmp(&b.3.series_name))
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    rows.into_iter().map(|(_, _, _, item)| item).collect()
}

/// Rebuilds the visible Addons list filtered by title/id/description.
fn apply_addons_view(ui: &MainWindow) {
    let source = ui.get_addons();
    let query = ui.get_addons_query().trim().to_lowercase();
    if query.is_empty() {
        ui.set_addons_visible(source);
        return;
    }
    let filtered = FilterModel::new(source, move |a: &AddonItemData| {
        a.name.to_lowercase().contains(&query)
            || a.id.to_lowercase().contains(&query)
            || a.description.to_lowercase().contains(&query)
    });
    ui.set_addons_visible(ModelRc::new(filtered));
}

/// Rebuilds the visible Library grid (tab, type, title filter, sort) as live views over the
/// source models, so posters hydrated later still show up.
fn apply_library_view(ui: &MainWindow) {
    let source = if ui.get_library_tab() == "history" {
        ui.get_history_items()
    } else {
        ui.get_watchlist_items()
    };
    let media_type = ui.get_library_type().to_string();
    let query = ui.get_library_query().trim().to_lowercase();
    let filtered = FilterModel::new(source, move |m: &MediaCardData| {
        (media_type == "all" || m.media_type == media_type.as_str())
            && (query.is_empty() || m.title.to_lowercase().contains(&query))
    });
    let view: ModelRc<MediaCardData> = match ui.get_library_sort().as_str() {
        "title" => ModelRc::new(SortModel::new(filtered, |a: &MediaCardData, b: &MediaCardData| {
            a.title.to_lowercase().cmp(&b.title.to_lowercase())
        })),
        "rating" => ModelRc::new(SortModel::new(filtered, |a: &MediaCardData, b: &MediaCardData| {
            let r = |m: &MediaCardData| m.rating.parse::<f32>().unwrap_or(0.0);
            r(b).total_cmp(&r(a))
        })),
        _ => ModelRc::new(filtered),
    };
    ui.set_library_view_items(view);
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
            (b.parsed.resolution_score, cached(b), b.parsed.size_bytes)
                .cmp(&(a.parsed.resolution_score, cached(a), a.parsed.size_bytes))
        }),
        "size" => streams.sort_by_key(|(_, s)| std::cmp::Reverse(s.parsed.size_bytes)),
        "seeders" => streams.sort_by_key(|(_, s)| std::cmp::Reverse(s.parsed.seeders)),
        _ => {}
    }
}

/// Next track after the selected one, wrapping around. With `allow_off`, the cycle passes through
/// "disabled" (`None`) after the last track.
fn next_track_id(tracks: &[MpvTrackInfo], allow_off: bool) -> Option<i64> {
    let current = tracks.iter().position(|t| t.selected);
    match current {
        Some(i) if i + 1 < tracks.len() => Some(tracks[i + 1].id),
        Some(_) if allow_off => None,
        _ => tracks.first().map(|t| t.id),
    }
}

#[cfg(test)]
mod stream_sort_tests {
    use super::*;
    use crate::core::models::{ParsedStreamMetadata, StreamTransportKind, StremioStream};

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
        use crate::core::models::{MetaTrailer, ResolutionTier, TrailerStream};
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
            trailers: vec![MetaTrailer { source: Some("abc123".into()) }],
            trailer_streams: vec![TrailerStream { yt_id: Some("   ".into()) }],
        };
        assert_eq!(meta.youtube_trailer_id().as_deref(), Some("abc123"));
    }

    #[test]
    fn collects_and_filters_calendar_episodes() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let meta = MetaDetail {
            id: "tt2".into(),
            media_type: "series".into(),
            name: "Show".into(),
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
            videos: vec![
                EpisodeVideo {
                    id: "old".into(),
                    title: Some("Too old".into()),
                    name: None,
                    released: Some("2026-10-01T00:00:00Z".into()),
                    thumbnail: None,
                    episode: Some(1),
                    season: Some(1),
                    overview: None,
                    description: None,
                },
                EpisodeVideo {
                    id: "recent".into(),
                    title: Some("Recent".into()),
                    name: None,
                    released: Some("2026-12-01T00:00:00Z".into()),
                    thumbnail: None,
                    episode: Some(2),
                    season: Some(1),
                    overview: None,
                    description: None,
                },
                EpisodeVideo {
                    id: "next".into(),
                    title: Some("Next".into()),
                    name: None,
                    released: Some("2026-12-20T00:00:00Z".into()),
                    thumbnail: None,
                    episode: Some(3),
                    season: Some(1),
                    overview: None,
                    description: None,
                },
            ],
            trailers: Vec::new(),
            trailer_streams: Vec::new(),
        };
        let collected = collect_calendar_episodes(&[meta], today);
        assert_eq!(collected.len(), 2);
        assert_eq!(collected[0].episode_id.as_str(), "recent");
        assert!(!collected[0].is_upcoming);
        assert_eq!(collected[1].episode_id.as_str(), "next");
        assert!(collected[1].is_upcoming);
        assert!(calendar_matches_mode(collected[1].is_upcoming, "upcoming"));
        assert!(!calendar_matches_mode(collected[0].is_upcoming, "upcoming"));
        assert!(calendar_matches_mode(collected[0].is_upcoming, "recent"));
    }
}

#[cfg(test)]
mod track_cycle_tests {
    use super::*;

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
    fn cycles_tracks_and_optionally_through_off() {
        assert_eq!(next_track_id(&tracks(Some(0)), true), Some(2));
        assert_eq!(next_track_id(&tracks(Some(1)), true), None);
        assert_eq!(next_track_id(&tracks(None), true), Some(1));
        assert_eq!(next_track_id(&tracks(Some(1)), false), Some(1));
        assert_eq!(next_track_id(&[], false), None);
    }
}
