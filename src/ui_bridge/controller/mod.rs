mod backup;
mod calendar;
mod callbacks;
mod catalog;
mod continue_watching;
mod deep_link;
mod detail;
mod explore_catalogs;
mod nav_history;
mod playback;
mod ratings;
mod realtime;
mod recent_searches;
mod self_update;
mod server_sync;
mod settings_search;
mod shared_addons;
mod social;
mod trakt_sync;
mod watch_party;

const ADDONS_ADMIN_ONLY: &str = "Seul l'admin du serveur peut gérer les addons.";

pub use deep_link::{parse_cli_deep_links, DeepLink};

use crate::core::image_cache::ImageCache;
use crate::core::models::{
    CatalogMeta, EpisodeVideo, LibraryEntry, MetaDetail, ProgressEntry, ResolvedStream,
    SubtitleItem, UserSettings,
};
use crate::core::store::{scrub_secrets_from_text, LocalInstalledAddon, LocalStandaloneStore};
use crate::core::stremio::StremioClient;
use crate::player::engine::{EmbeddedMpvPlayer, MpvOpenRequest};
use crate::ui_bridge::formatters::{
    addon_to_item, library_entry_to_card, progress_entry_to_card, settings_to_ui, trakt_to_ui,
};
use crate::{AddonItemData, CustomListData, MainWindow, MediaCardData, Theme};
use serde_json::json;
use slint::{ComponentHandle, FilterModel, Image, Model, ModelRc, SortModel, VecModel};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

type StoreJob = Box<dyn FnOnce() + Send>;

pub(super) struct StoreWorker {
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

    pub(super) fn enqueue(&self, job: impl FnOnce() + Send + 'static) {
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
pub(super) struct LibraryToggleInput {
    id: String,
    media_type: String,
    title: String,
    poster_url: String,
    backdrop_url: String,
    year: String,
    rating: String,
}

impl LibraryToggleInput {
    pub(super) fn from_card(media: &MediaCardData) -> Self {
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

pub(super) fn toggle_library_in_store(
    store: &mut LocalStandaloneStore,
    input: &LibraryToggleInput,
) -> bool {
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
pub(super) struct ActiveMediaSession {
    pub media_type: String,
    pub media_id: String,
    pub name: String,
    pub poster: Option<String>,
    pub background: Option<String>,
    pub season: Option<i64>,
    pub episode: Option<i64>,
    pub episode_title: Option<String>,
    pub stream_name: String,
    pub next_episode: Option<EpisodeVideo>,
    pub last_saved_at: Instant,
    pub last_scrobble_paused: Option<bool>,
    pub auto_skipped_target: Option<i64>,
    pub next_ep_prefetched: bool,
    pub active_stream_index: Option<usize>,
    /// Switch to the next source when this one errors or stays stuck buffering.
    pub auto_fallback: bool,
    pub stall_since: Option<Instant>,
    /// Set when playing a local download, to delete it once watched.
    pub offline_key: Option<String>,
}

pub(super) struct DetailContext {
    pub media_type: String,
    pub media_id: String,
    pub meta: Option<MetaDetail>,
    pub all_episodes: Vec<EpisodeVideo>,
    pub selected_episode_id: String,
    pub all_streams: Vec<ResolvedStream>,
    pub last_stream_error: String,
    pub subtitles: Vec<SubtitleItem>,
}

/// Pure `Send` snapshot extracted from `MediaCardData` on the UI thread.
#[derive(Clone, Default)]
pub(super) struct CardOpenInput {
    pub id: String,
    pub media_type: String,
    pub title: String,
    pub year: String,
    pub rating: String,
    pub poster_url: String,
    pub backdrop_url: String,
    pub description: String,
    pub episode_id: String,
    pub season: i32,
    pub resume_seconds: f32,
}

impl CardOpenInput {
    pub(super) fn from_card(c: &MediaCardData) -> Self {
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

    pub(super) fn to_card(&self) -> MediaCardData {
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
            badge: "".into(),
            episode_id: self.episode_id.as_str().into(),
            season: self.season,
            episode: 0,
            resume_seconds: self.resume_seconds,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum CardTarget {
    Continue,
    Watchlist,
    History,
    Offline,
    CustomList(usize),
    Explore(u64),
}

pub(super) const HERO_SLIDES: usize = 6;

pub struct AppController {
    pub(super) store: Arc<Mutex<LocalStandaloneStore>>,
    pub(super) store_worker: StoreWorker,
    pub(super) stremio: Arc<StremioClient>,
    pub(super) player: Arc<EmbeddedMpvPlayer>,
    pub(super) images: Arc<ImageCache>,
    pub(super) rt: tokio::runtime::Handle,
    pub(super) ui_weak: slint::Weak<MainWindow>,
    pub(super) previous_page: Mutex<String>,
    pub(super) nav: Mutex<nav_history::NavHistory>,
    pub(super) detail: Mutex<Option<DetailContext>>,
    pub(super) active_session: Mutex<Option<ActiveMediaSession>>,
    pub(super) last_open_request: Mutex<Option<MpvOpenRequest>>,
    pub(super) explore_gen: AtomicU64,
    pub(super) suggest_gen: AtomicU64,
    pub(super) discover_gen: AtomicU64,
    explore_pages: Mutex<catalog::ExplorePages>,
    pub(super) detail_gen: AtomicU64,
    pub(super) streams_gen: AtomicU64,
    pub(super) stream_open_gen: AtomicU64,
    pub(super) discover_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub(super) streams_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub(super) stream_open_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub(super) poster_semaphore: Arc<tokio::sync::Semaphore>,
    pub(super) trakt_refresh_lock: Arc<tokio::sync::Mutex<()>>,
    pub(super) server_sync_lock: tokio::sync::Mutex<()>,
    pub(super) server_token_lock: tokio::sync::Mutex<()>,
    pub(super) addons_lock: tokio::sync::Mutex<()>,
    pub(super) update_in_progress: std::sync::atomic::AtomicBool,
    pub(super) trakt_auth_gen: AtomicU64,
    pub(super) realtime_tx:
        Mutex<Option<tokio::sync::mpsc::Sender<watchr_shared::ws::ClientEvent>>>,
    pub(super) p2p_tx: Mutex<Option<tokio::sync::mpsc::Sender<watchr_shared::ws::ClientEvent>>>,
    pub(super) p2p_stop: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    pub(super) p2p_local_uid: std::sync::atomic::AtomicI64,
    pub(super) p2p_code: Mutex<String>,
    pub(super) realtime_gen: AtomicU64,
    pub(super) pending_deep_link_addon: Mutex<Option<String>>,
    pub(super) friends: Mutex<Vec<watchr_shared::friends::Friend>>,
    pub(super) profile: Mutex<Option<watchr_shared::UserProfile>>,
    pub(super) current_activity: Mutex<Option<watchr_shared::friends::Activity>>,
    pub(super) party: Mutex<Option<watch_party::PartyState>>,
    pub(super) party_pending_invite: Mutex<Option<i64>>,
    pub(super) party_invite: Mutex<Option<watch_party::PartyInvite>>,
    pub(super) party_flash_gen: std::sync::atomic::AtomicU64,
    pub(super) toast_gen: AtomicU64,
    pub(super) hero_items: Mutex<Vec<CatalogMeta>>,
    pub(super) hero_gen: AtomicU64,
    pub(super) calendar_gen: AtomicU64,
    pub(super) preview_gen: AtomicU64,
    pub(super) preview: Mutex<ExplorePreview>,
    pub(super) continue_gen: AtomicU64,
    pub(super) desktop: crate::desktop::Desktop,
}

/// Title currently shown in the Discover preview panel, with its full meta once fetched.
#[derive(Default)]
pub(super) struct ExplorePreview {
    pub(super) media_id: String,
    pub(super) meta: Option<MetaDetail>,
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
            nav: Mutex::new(nav_history::NavHistory::new("discover")),
            detail: Mutex::new(None),
            active_session: Mutex::new(None),
            last_open_request: Mutex::new(None),
            explore_gen: AtomicU64::new(0),
            suggest_gen: AtomicU64::new(0),
            discover_gen: AtomicU64::new(0),
            explore_pages: Mutex::new(catalog::ExplorePages::default()),
            detail_gen: AtomicU64::new(0),
            streams_gen: AtomicU64::new(0),
            stream_open_gen: AtomicU64::new(0),
            discover_task: Mutex::new(None),
            streams_task: Mutex::new(None),
            stream_open_task: Mutex::new(None),
            poster_semaphore: Arc::new(tokio::sync::Semaphore::new(8)),
            trakt_refresh_lock: Arc::new(tokio::sync::Mutex::new(())),
            server_sync_lock: tokio::sync::Mutex::new(()),
            server_token_lock: tokio::sync::Mutex::new(()),
            addons_lock: tokio::sync::Mutex::new(()),
            update_in_progress: std::sync::atomic::AtomicBool::new(false),
            trakt_auth_gen: AtomicU64::new(0),
            realtime_tx: Mutex::new(None),
            p2p_tx: Mutex::new(None),
            p2p_stop: Mutex::new(None),
            p2p_local_uid: std::sync::atomic::AtomicI64::new(0),
            p2p_code: Mutex::new(String::new()),
            realtime_gen: AtomicU64::new(0),
            pending_deep_link_addon: Mutex::new(None),
            friends: Mutex::new(Vec::new()),
            profile: Mutex::new(None),
            current_activity: Mutex::new(None),
            party: Mutex::new(None),
            party_pending_invite: Mutex::new(None),
            party_invite: Mutex::new(None),
            party_flash_gen: std::sync::atomic::AtomicU64::new(0),
            toast_gen: AtomicU64::new(0),
            hero_items: Mutex::new(Vec::new()),
            hero_gen: AtomicU64::new(0),
            calendar_gen: AtomicU64::new(0),
            preview_gen: AtomicU64::new(0),
            preview: Mutex::new(ExplorePreview::default()),
            continue_gen: AtomicU64::new(0),
            desktop: crate::desktop::Desktop::start(media_command_sink(ui.as_weak())),
        });

        let theme = ui.global::<Theme>();
        theme.set_is_touch(crate::platform::is_touch_device());
        theme.set_is_tv(crate::platform::is_tv_mode());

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
        controller.show_server_state("", false);
        controller.show_login_if_needed();
        controller.start_server_sync_loop();
        if controller.server_session().is_connected() {
            controller.on_server_connected();
        } else {
            controller.check_for_update();
        }
        controller.load_discover();
        let _ = slint::invoke_from_event_loop({
            let ctrl = Arc::clone(&controller);
            move || {
                if let Some(ui) = ctrl.ui_weak.upgrade() {
                    ctrl.refresh_explore_selectors(&ui, "all", 0);
                }
            }
        });
        controller.load_explore("all", "Tous", 0);
        controller.apply_desktop_settings();
        // Also announces episodes released since the last launch.
        controller.load_calendar();
        controller.rt.spawn_blocking(|| {
            let data_dir = crate::core::offline::default_offline_data_dir();
            let removed = crate::core::offline::OfflineStore::open(&data_dir).prune_orphans(false);
            if removed > 0 {
                tracing::info!(
                    target: "watchr::offline",
                    removed,
                    "Fichiers hors-ligne orphelins nettoyés"
                );
            }
        });

        controller
    }

    pub(super) fn apply_desktop_settings(&self) {
        let s = self.current_settings();
        self.desktop
            .set_discord(s.discord_presence.then_some(s.discord_client_id.as_str()));
    }

    /// OS notification, when enabled in the settings.
    pub(super) fn notify_desktop(&self, summary: &str, body: &str) {
        if self.current_settings().desktop_notifications {
            crate::desktop::notify(summary, body);
        }
    }

    pub(super) fn confirm_deep_link_addon(self: &Arc<Self>) {
        let url = self
            .pending_deep_link_addon
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let has_url = url.is_some();
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_pending_deep_link_addon(String::new().into());
                if has_url {
                    ui.set_current_page("addons".into());
                }
            }
        });
        if let Some(url) = url {
            if !self.server_session().can_manage_addons() {
                self.show_toast(ADDONS_ADMIN_ONLY);
                return;
            }
            if let Ok(mut prev) = self.previous_page.lock() {
                *prev = "addons".into();
            }
            self.install_addon_from_url(url);
        }
    }

    pub(super) fn cancel_deep_link_addon(&self) {
        *self
            .pending_deep_link_addon
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_pending_deep_link_addon(String::new().into());
            }
        });
    }

    pub fn flush_store(&self) {
        self.store_worker.flush();
    }

    pub fn handle_deep_link(self: &Arc<Self>, link: DeepLink) {
        match link {
            DeepLink::AddonManifest(url) => {
                if !self.server_session().can_manage_addons() {
                    self.show_toast(ADDONS_ADMIN_ONLY);
                    return;
                }
                let already_installed = self
                    .store
                    .lock()
                    .ok()
                    .is_some_and(|s| s.list_addons().iter().any(|a| a.manifest_url == url));
                if already_installed {
                    self.show_toast("Cet addon est déjà installé.");
                    return;
                }
                let host = url::Url::parse(&url)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_string))
                    .unwrap_or_else(|| "source externe".to_string());
                *self
                    .pending_deep_link_addon
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(url);
                let weak = self.ui_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_pending_deep_link_addon(
                            format!("Installer l'addon externe depuis {host} ?").into(),
                        );
                    }
                });
            }
            DeepLink::Detail {
                media_type,
                media_id,
                episode_id,
            } => {
                let card = CardOpenInput {
                    id: media_id.clone(),
                    media_type,
                    title: media_id,
                    episode_id: episode_id.unwrap_or_default(),
                    ..CardOpenInput::default()
                };
                self.open_detail_page(card, false);
            }
        }
    }

    pub(super) fn install_addon_from_url(self: &Arc<Self>, raw_url: String) {
        let url_str = raw_url.trim().to_string();
        if url_str.is_empty() {
            return;
        }
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_addon_installing(true);
            }
        });
        let c = Arc::clone(self);
        let w = self.ui_weak.clone();
        self.rt.spawn(async move {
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
                            c.load_discover();
                            format!("Addon « {name} » installé.")
                        }
                        Ok(Err(e)) => scrub_secrets_from_text(&e, &url_str),
                        Err(e) => scrub_secrets_from_text(&e, &url_str),
                    }
                }
                Err(err) => scrub_secrets_from_text(&err, &url_str),
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = w.upgrade() {
                    ui.set_addon_installing(false);
                }
            });
            c.show_toast(msg);
        });
    }

    pub(super) async fn run_store_write<F, R>(&self, f: F) -> Result<R, String>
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

    pub(super) fn show_toast(self: &Arc<Self>, msg: impl Into<String>) {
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

    pub(super) fn current_settings(&self) -> UserSettings {
        self.store
            .lock()
            .map(|s| s.typed_settings())
            .unwrap_or_default()
    }

    pub(super) fn enabled_addons(&self) -> Vec<LocalInstalledAddon> {
        self.store
            .lock()
            .map(|s| s.list_addons())
            .unwrap_or_default()
    }

    pub(super) fn cancel_streams_task(&self) -> u64 {
        let gen = self.streams_gen.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut guard) = self.streams_task.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
        gen
    }

    pub(super) fn cancel_stream_open_task(&self) -> u64 {
        let gen = self.stream_open_gen.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut guard) = self.stream_open_task.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
        gen
    }

    /// Per-episode `(progress_ratio, watched)` map for `media_id`.
    pub(super) fn episode_progress(&self, media_id: &str) -> HashMap<(i64, i64), (f32, bool)> {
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

    pub(super) fn is_movie_watched(&self, media_id: &str) -> bool {
        let Ok(store) = self.store.lock() else {
            return false;
        };
        store
            .list_progress()
            .into_iter()
            .filter_map(|v| serde_json::from_value::<ProgressEntry>(v).ok())
            .any(|p| p.media_id == media_id && p.season.is_none() && p.watched)
    }

    /// Marks a movie watched (full progress entry) or unwatched (entry removed), then reflects
    /// it on the detail page and Discover preview.
    pub(super) fn set_movie_watched(self: &Arc<Self>, card: &MediaCardData, watched: bool) {
        let media_id = card.id.to_string();
        let key = format!("{}:{media_id}", card.media_type);
        let payload = json!({
            "mediaId": media_id,
            "type": card.media_type.as_str(),
            "name": card.title.as_str(),
            "poster": card.poster_url.as_str(),
            "background": card.backdrop_url.as_str(),
            "currentTime": 100.0,
            "duration": 100.0,
            "watched": true,
        });
        let ctrl = Arc::clone(self);
        self.store_worker.enqueue(move || {
            let saved = ctrl.store.lock().ok().is_some_and(|mut s| {
                if watched {
                    s.upsert_progress(payload).is_ok()
                } else {
                    s.remove_progress(&key);
                    true
                }
            });
            if !saved {
                ctrl.show_toast("Impossible d'enregistrer la progression.");
                return;
            }
            let c = Arc::clone(&ctrl);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = c.ui_weak.upgrade() else {
                    return;
                };
                if ui.get_detail_media().id == media_id.as_str() {
                    ui.set_detail_watched(watched);
                    ui.set_detail_can_resume(false);
                }
                if c.preview.lock().is_ok_and(|p| p.media_id == media_id) {
                    ui.set_explore_preview_watched(watched);
                }
                if ui.get_hero_item().id == media_id.as_str() {
                    let mut extra = ui.get_hero_extra();
                    extra.watched = watched;
                    ui.set_hero_extra(extra);
                }
            });
            ctrl.refresh_local_views();
            ctrl.show_toast(if watched {
                "Marqué comme vu."
            } else {
                "Marqué comme non vu."
            });
        });
    }

    pub(super) fn resume_seconds_for(
        &self,
        media_id: &str,
        season: Option<i32>,
        episode: Option<i32>,
    ) -> Option<f64> {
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

    pub(super) fn current_detail_resume_seconds(&self) -> Option<f64> {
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

    pub(super) fn refresh_local_views(self: &Arc<Self>) {
        let (addons, library, progress, custom_lists, settings, config_path, data_path) = {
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
            let custom_lists = guard
                .get_settings()
                .get("customLists")
                .cloned()
                .unwrap_or_default();
            let config_path = guard.config_dir().to_path_buf();
            let data_path = if guard.is_in_memory() {
                PathBuf::from("(mode mémoire — non sauvegardé)")
            } else {
                guard.db_path().to_path_buf()
            };
            (
                addons,
                lib,
                prog,
                custom_lists,
                settings,
                config_path,
                data_path,
            )
        };

        let mpv_info = self.player.check_info();
        let addons_unpublished = self.addons_unpublished();

        let continue_urls: Vec<(usize, String)> = progress
            .iter()
            .filter(|p| continue_watching::is_resumable(p))
            .take(continue_watching::CONTINUE_LIMIT)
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
        let custom_list_urls: Vec<(usize, Vec<(usize, String)>)> = custom_lists
            .as_array()
            .into_iter()
            .flatten()
            .filter(|list| {
                list.get("name")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|name| !name.trim().is_empty())
            })
            .enumerate()
            .map(|(list_index, list)| {
                let entries: Vec<LibraryEntry> = list
                    .get("items")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|item| serde_json::from_value(item.clone()).ok())
                    .collect();
                let urls = entries
                    .iter()
                    .enumerate()
                    .filter_map(|(item_index, entry)| {
                        entry
                            .poster
                            .as_deref()
                            .filter(|url| !url.is_empty())
                            .map(|url| (item_index, url.to_string()))
                    })
                    .collect();
                (list_index, urls)
            })
            .collect();

        let up_next = continue_watching::up_next_candidates(&progress);
        let history_stats = continue_watching::watch_stats_label(&progress, chrono::Utc::now());
        let offline_entries = crate::core::offline::OfflineStore::open(
            &crate::core::offline::default_offline_data_dir(),
        )
        .list();
        let offline_total_bytes: u64 = offline_entries
            .iter()
            .map(|e| e.size_bytes)
            .fold(0u64, u64::saturating_add);
        let offline_stats = if offline_entries.is_empty() {
            String::new()
        } else {
            let count = offline_entries.len();
            let mb = offline_total_bytes as f64 / (1024.0 * 1024.0);
            let size_label = if mb >= 1024.0 {
                format!("{:.1} Go", mb / 1024.0)
            } else {
                format!("{:.0} Mo", mb.max(1.0))
            };
            format!(
                "{count} titre{} · {size_label} sur cet appareil",
                if count > 1 { "s" } else { "" }
            )
        };
        let offline_urls: Vec<(usize, String)> = offline_entries
            .iter()
            .enumerate()
            .filter_map(|(idx, e)| {
                e.poster
                    .as_deref()
                    .filter(|u| !u.is_empty())
                    .map(|u| (idx, u.to_string()))
            })
            .collect();

        let addon_healths: Vec<String> = addons
            .iter()
            .map(|a| self.stremio.addon_health_label(&a.id))
            .collect();
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let addon_items: Vec<_> = addons
                .iter()
                .zip(addon_healths.iter())
                .map(|(a, h)| {
                    let mut item = addon_to_item(a);
                    item.health_label = h.as_str().into();
                    item
                })
                .collect();
            let watchlist_cards: Vec<_> = library.iter().map(library_entry_to_card).collect();
            let continue_cards: Vec<_> = progress
                .iter()
                .filter(|p| continue_watching::is_resumable(p))
                .take(continue_watching::CONTINUE_LIMIT)
                .map(progress_entry_to_card)
                .collect();
            let history_cards: Vec<_> = progress.iter().map(progress_entry_to_card).collect();
            let offline_cards: Vec<MediaCardData> = offline_entries
                .iter()
                .map(|e| {
                    let mb = e.size_bytes as f64 / (1024.0 * 1024.0);
                    let size_lbl = if mb >= 1024.0 {
                        format!("{:.1} Go", mb / 1024.0)
                    } else {
                        format!("{:.0} Mo", mb.max(1.0))
                    };
                    let ep_lbl = match (e.season, e.episode) {
                        (Some(s), Some(ep)) => format!("S{s}E{ep} · {size_lbl}"),
                        _ => size_lbl,
                    };
                    MediaCardData {
                        id: e.media_id.clone().into(),
                        media_type: e.media_type.clone().into(),
                        title: e.title.clone().into(),
                        progress_label: ep_lbl.into(),
                        poster_url: e.poster.clone().unwrap_or_default().into(),
                        badge: "Hors-ligne".into(),
                        season: e.season.and_then(|s| i32::try_from(s).ok()).unwrap_or(0),
                        episode: e.episode.and_then(|ep| i32::try_from(ep).ok()).unwrap_or(0),
                        episode_id: match (e.season, e.episode) {
                            (Some(s), Some(ep)) => format!("{}:{s}:{ep}", e.media_id).into(),
                            _ => "".into(),
                        },
                        ..MediaCardData::default()
                    }
                })
                .collect();
            let custom_list_cards = custom_lists_to_ui(&custom_lists);
            let custom_list_names: Vec<_> = custom_list_cards
                .iter()
                .map(|list| list.name.clone())
                .collect();

            let has_cinemeta = addons.iter().any(|a| a.id == "com.linvo.cinemeta");
            let has_opensubtitles = addons.iter().any(|a| a.id == "org.stremio.opensubtitlesv3");
            let has_watchhub = addons.iter().any(|a| a.id == "com.stremio.watchhub");
            let has_stream_addon = addons.iter().any(|a| {
                a.enabled
                    && a.manifest
                        .get("resources")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|arr| {
                            arr.iter().any(|r| {
                                r.as_str() == Some("stream")
                                    || r.get("name").and_then(serde_json::Value::as_str)
                                        == Some("stream")
                            })
                        })
            });
            ui.set_has_cinemeta(has_cinemeta);
            ui.set_has_opensubtitles(has_opensubtitles);
            ui.set_has_watchhub(has_watchhub);
            ui.set_has_stream_addon(has_stream_addon);
            ui.set_addons(ModelRc::from(Rc::new(VecModel::from(addon_items))));
            ui.set_addons_unpublished(addons_unpublished);
            apply_addons_view(&ui);
            ui.set_watchlist_items(ModelRc::from(Rc::new(VecModel::from(watchlist_cards))));
            ui.set_continue_items(ModelRc::from(Rc::new(VecModel::from(continue_cards))));
            ui.set_history_items(ModelRc::from(Rc::new(VecModel::from(history_cards))));
            ui.set_offline_items(ModelRc::from(Rc::new(VecModel::from(offline_cards))));
            ui.set_offline_stats(offline_stats.into());
            ui.set_custom_list_names(ModelRc::from(Rc::new(VecModel::from(custom_list_names))));
            ui.set_custom_lists(ModelRc::from(Rc::new(VecModel::from(custom_list_cards))));
            ui.set_history_stats(history_stats.into());
            apply_library_view(&ui);
            ui.global::<Theme>().set_oled_mode(settings.oled_theme);
            ui.global::<Theme>()
                .set_accent_index(settings.accent_index.clamp(0, 4) as i32);
            ui.set_settings(settings_to_ui(
                &settings,
                &mpv_info,
                &config_path,
                &data_path,
            ));
            ui.set_trakt(trakt_to_ui(&settings, ""));
        });

        self.hydrate_list_urls(continue_urls, CardTarget::Continue);
        self.hydrate_list_urls(watchlist_urls, CardTarget::Watchlist);
        self.hydrate_list_urls(history_urls, CardTarget::History);
        self.hydrate_list_urls(offline_urls, CardTarget::Offline);
        for (list_index, urls) in custom_list_urls {
            self.hydrate_list_urls(urls, CardTarget::CustomList(list_index));
        }
        self.resolve_up_next(up_next);
    }
}

fn custom_lists_to_ui(raw: &serde_json::Value) -> Vec<CustomListData> {
    raw.as_array()
        .into_iter()
        .flatten()
        .filter_map(|list| {
            let name = list.get("name")?.as_str()?.trim();
            if name.is_empty() {
                return None;
            }
            let items: Vec<MediaCardData> = list
                .get("items")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|item| {
                    let entry = serde_json::from_value::<LibraryEntry>(item.clone()).ok()?;
                    Some(library_entry_to_card(&entry))
                })
                .collect();
            Some(CustomListData {
                name: name.into(),
                items: ModelRc::from(Rc::new(VecModel::from(items))),
            })
        })
        .collect()
}

impl AppController {
    /// Stops the detail page's pending stream work before showing another page.
    pub(super) fn leave_detail(&self, ui: &MainWindow) {
        self.detail_gen.fetch_add(1, Ordering::AcqRel);
        let _ = self.cancel_streams_task();
        let _ = self.cancel_stream_open_task();
        ui.set_detail_resolving_stream(false);
    }
}

pub(super) fn close_player_ui(ui: &MainWindow) {
    ui.set_player_open(false);
    apply_fullscreen(ui, false);
    set_cursor_visible(ui, true);
    ui.invoke_restore_focus();
}

pub(super) fn set_cursor_visible(ui: &MainWindow, visible: bool) {
    crate::platform::window::set_cursor_visible(ui.window(), visible);
}

/// Applies borderless fullscreen reliably on Wayland/KDE, X11, Windows, and macOS.
pub(super) fn apply_fullscreen(ui: &MainWindow, enabled: bool) {
    ui.set_is_fullscreen(enabled);
    crate::platform::window::set_borderless_fullscreen(ui.window(), enabled);
}

/// Routes MPRIS commands through the player's UI callbacks, so Watch Party rules still apply.
fn media_command_sink(weak: slint::Weak<MainWindow>) -> crate::desktop::CommandSink {
    use crate::desktop::MediaCommand;
    Arc::new(move |cmd| {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            if cmd == MediaCommand::Raise {
                let _ = ui.show();
                return;
            }
            if !ui.get_player_open() {
                return;
            }
            let paused = ui.get_player_state().paused;
            match cmd {
                MediaCommand::PlayPause => ui.invoke_player_toggle_pause(),
                MediaCommand::Play if paused => ui.invoke_player_toggle_pause(),
                MediaCommand::Pause if !paused => ui.invoke_player_toggle_pause(),
                MediaCommand::Next if ui.get_player_state().has_next_episode => {
                    ui.invoke_player_next_episode();
                }
                MediaCommand::SeekRelative(s) => ui.invoke_player_seek_relative(s as f32),
                MediaCommand::SeekAbsolute(s) => ui.invoke_player_seek_absolute(s as f32),
                _ => {}
            }
        });
    })
}

/// Only plain web links reach the system opener: addons supply these URLs, and
/// `file://` or custom schemes would launch arbitrary local handlers.
pub(super) fn browser_url(raw: &str) -> Option<String> {
    crate::platform::desktop::browser_url(raw)
}

/// `https://www.youtube.com/watch?v=…` for a well-formed YouTube video id.
pub(super) fn youtube_url(yt_id: &str) -> Option<String> {
    let id = yt_id.trim();
    let valid = (6..=32).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    valid.then(|| format!("https://www.youtube.com/watch?v={id}"))
}

/// Opens `url` in the system browser without blocking the UI.
pub(super) fn open_in_browser(url: &str) {
    crate::platform::desktop::open_in_browser(url);
}

/// Rebuilds the visible Addons list filtered by title/id/description.
pub(super) fn apply_addons_view(ui: &MainWindow) {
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
/// Titles per tab of the Library: all, films, series.
fn library_counts(items: impl Iterator<Item = MediaCardData>) -> [i32; 3] {
    items.fold([0, 0, 0], |mut c, m| {
        c[0] += 1;
        match m.media_type.as_str() {
            "movie" => c[1] += 1,
            "series" => c[2] += 1,
            _ => {}
        }
        c
    })
}

pub(super) fn apply_library_view(ui: &MainWindow) {
    let source = match ui.get_library_tab().as_str() {
        "history" => ui.get_history_items(),
        "offline" => ui.get_offline_items(),
        "custom" => ui
            .get_custom_lists()
            .row_data(usize::try_from(ui.get_library_list_index()).unwrap_or(usize::MAX))
            .map(|list| list.items)
            .unwrap_or_else(|| ModelRc::from(Rc::new(VecModel::default()))),
        _ => ui.get_watchlist_items(),
    };
    let media_type = ui.get_library_type().to_string();
    let query = ui.get_library_query().trim().to_lowercase();
    let counts = library_counts(source.iter());
    ui.set_library_counts(ModelRc::from(Rc::new(VecModel::from(counts.to_vec()))));
    let matches = move |m: &MediaCardData| {
        (media_type == "all" || m.media_type == media_type.as_str())
            && (query.is_empty() || m.title.to_lowercase().contains(&query))
    };
    ui.set_library_continue_items(ModelRc::new(FilterModel::new(
        ui.get_continue_items(),
        matches.clone(),
    )));
    let filtered = FilterModel::new(source, matches);
    let view: ModelRc<MediaCardData> = match ui.get_library_sort().as_str() {
        "title" => ModelRc::new(SortModel::new(
            filtered,
            |a: &MediaCardData, b: &MediaCardData| {
                a.title.to_lowercase().cmp(&b.title.to_lowercase())
            },
        )),
        "rating" => ModelRc::new(SortModel::new(
            filtered,
            |a: &MediaCardData, b: &MediaCardData| {
                let r = |m: &MediaCardData| m.rating.parse::<f32>().unwrap_or(0.0);
                r(b).total_cmp(&r(a))
            },
        )),
        _ => ModelRc::new(filtered),
    };
    ui.set_library_view_items(view);
}

#[cfg(test)]
mod library_tests {
    use super::*;

    #[test]
    fn only_web_links_reach_the_browser() {
        assert_eq!(
            browser_url(" https://example.org/a?b=1 ").as_deref(),
            Some("https://example.org/a?b=1")
        );
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "smb://host/share",
            "stremio://x",
            "notaurl",
        ] {
            assert!(browser_url(bad).is_none(), "{bad}");
        }
        assert_eq!(
            youtube_url("dQw4w9WgXcQ").as_deref(),
            Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ")
        );
        assert!(youtube_url("x&calc").is_none());
        assert!(youtube_url("   ").is_none());
    }

    #[test]
    fn counts_titles_by_type() {
        let card = |t: &str| MediaCardData {
            media_type: t.into(),
            ..Default::default()
        };
        let items = vec![
            card("movie"),
            card("series"),
            card("movie"),
            card("channel"),
        ];
        assert_eq!(library_counts(items.into_iter()), [4, 2, 1]);
    }
}
