use super::explore_catalogs::{
    all_catalogs, catalog_types, catalogs_for, compare, home_catalogs, interleave, type_label,
    CatalogRef,
};
use super::{AppController, CardTarget, HERO_SLIDES};

/// Rails on the home page, spread across addons.
const HOME_RAILS: usize = 12;
use crate::core::models::CatalogMeta;
use crate::core::store::{scrub_secrets_from_text, LocalInstalledAddon};
use crate::ui_bridge::formatters::{catalog_meta_to_card, decoded_to_slint_image, string_model};
use crate::{CatalogRailData, MainWindow, MediaCardData};
use slint::ComponentHandle;
use slint::{Model, ModelRc, VecModel};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

impl AppController {
    /// Fills the Discover preview with full meta (logo, backdrop, credits); `fetch_meta` caches
    /// responses in memory, and loads for a previously selected title are dropped.
    pub(super) fn load_explore_preview(self: &Arc<Self>, media_type: String, media_id: String) {
        let gen = self.preview_gen.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut p) = self.preview.lock() {
            p.media_id = media_id.clone();
            p.meta = None;
        }
        let watched = media_type == "movie" && self.is_movie_watched(&media_id);
        let _ = slint::invoke_from_event_loop({
            let weak = self.ui_weak.clone();
            move || {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                ui.set_has_explore_preview_logo(false);
                ui.set_has_explore_preview_backdrop(false);
                ui.set_explore_preview_runtime("".into());
                ui.set_explore_preview_description("".into());
                ui.set_explore_preview_genres(string_model(&[]));
                ui.set_explore_preview_cast(string_model(&[]));
                ui.set_explore_preview_directors(string_model(&[]));
                ui.set_explore_preview_has_trailer(false);
                ui.set_explore_preview_watched(watched);
                ui.set_explore_preview_loading(true);
            }
        });

        let addons = self.enabled_addons();
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            let res = ctrl
                .stremio
                .fetch_meta(&addons, &media_type, &media_id)
                .await;
            if ctrl.preview_gen.load(Ordering::Acquire) != gen {
                return;
            }
            let Ok(meta) = res else {
                let c = Arc::clone(&ctrl);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = c.ui_weak.upgrade() {
                        ui.set_explore_preview_loading(false);
                    }
                });
                return;
            };

            let logo_url = meta.logo.clone().unwrap_or_default();
            let backdrop_url = meta
                .background
                .clone()
                .or_else(|| meta.poster.clone())
                .unwrap_or_default();
            let genres: Vec<String> = meta.genres.iter().take(4).cloned().collect();
            let cast: Vec<String> = meta.cast.iter().take(4).cloned().collect();
            let directors: Vec<String> = meta.director.iter().take(3).cloned().collect();
            let runtime = meta.runtime.clone().unwrap_or_default();
            let description = meta.description.clone().unwrap_or_default();
            let has_trailer = meta.youtube_trailer_id().is_some();
            if let Ok(mut p) = ctrl.preview.lock() {
                p.meta = Some(meta);
            }

            let c = Arc::clone(&ctrl);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = c.ui_weak.upgrade() else {
                    return;
                };
                if c.preview_gen.load(Ordering::Acquire) != gen {
                    return;
                }
                ui.set_explore_preview_runtime(runtime.into());
                ui.set_explore_preview_description(description.into());
                ui.set_explore_preview_genres(string_model(&genres));
                ui.set_explore_preview_cast(string_model(&cast));
                ui.set_explore_preview_directors(string_model(&directors));
                ui.set_explore_preview_has_trailer(has_trailer);
                ui.set_explore_preview_loading(false);
            });

            ctrl.load_preview_image(gen, logo_url, (960, 360), |ui, img| {
                ui.set_explore_preview_logo(img);
                ui.set_has_explore_preview_logo(true);
            });
            ctrl.load_preview_image(gen, backdrop_url, (960, 540), |ui, img| {
                ui.set_explore_preview_backdrop(img);
                ui.set_has_explore_preview_backdrop(true);
            });
        });
    }

    fn load_preview_image(
        self: &Arc<Self>,
        gen: u64,
        url: String,
        (max_w, max_h): (u32, u32),
        apply: fn(&MainWindow, slint::Image),
    ) {
        if url.is_empty() {
            return;
        }
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            let Some(decoded) = ctrl.images.fetch_or_load(&url, max_w, max_h).await else {
                return;
            };
            let c = Arc::clone(&ctrl);
            let _ = slint::invoke_from_event_loop(move || {
                if c.preview_gen.load(Ordering::Acquire) != gen {
                    return;
                }
                if let Some(ui) = c.ui_weak.upgrade() {
                    apply(&ui, decoded_to_slint_image(&decoded));
                }
            });
        });
    }

    /// Displays hero slide `idx` (wrapping) and loads its backdrop; stale loads are dropped.
    pub(super) fn show_hero(self: &Arc<Self>, idx: i32) {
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
        let runtime = meta.runtime.clone().unwrap_or_default();
        let genres = meta.genres.clone();
        let watched = meta.media_type == "movie" && self.is_movie_watched(&meta.id);
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<crate::SettingsExtras>()
                    .set_spotlight_preview_title(card_meta.name.as_str().into());
                ui.set_hero_item(catalog_meta_to_card(&card_meta));
                ui.set_hero_index(idx);
                ui.set_hero_extra(crate::HeroExtraData {
                    runtime: runtime.into(),
                    genres: string_model(&genres),
                    watched,
                    logo: slint::Image::default(),
                    has_logo: false,
                });
                ui.set_hero_in_library(in_lib);
            }
        });
        if let Some(logo_url) = meta.logo.clone().filter(|u| !u.is_empty()) {
            let ctrl = Arc::clone(self);
            self.rt.spawn(async move {
                let Some(decoded) = ctrl.images.fetch_or_load(&logo_url, 840, 260).await else {
                    return;
                };
                if ctrl.hero_gen.load(Ordering::Acquire) != gen {
                    return;
                }
                let weak = ctrl.ui_weak.clone();
                let ctrl_ui = Arc::clone(&ctrl);
                let _ = slint::invoke_from_event_loop(move || {
                    if ctrl_ui.hero_gen.load(Ordering::Acquire) != gen {
                        return;
                    }
                    if let Some(ui) = weak.upgrade() {
                        let mut extra = ui.get_hero_extra();
                        extra.logo = decoded_to_slint_image(&decoded);
                        extra.has_logo = true;
                        ui.set_hero_extra(extra);
                    }
                });
            });
        }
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
            let ctrl_ui = Arc::clone(&ctrl);
            let _ = slint::invoke_from_event_loop(move || {
                if ctrl_ui.hero_gen.load(Ordering::Acquire) != gen {
                    return;
                }
                if let Some(ui) = weak.upgrade() {
                    let image = decoded_to_slint_image(&decoded);
                    let extras = ui.global::<crate::SettingsExtras>();
                    extras.set_spotlight_preview(image.clone());
                    extras.set_has_spotlight_preview(true);
                    ui.set_hero_backdrop(image);
                    ui.set_has_hero_backdrop(true);
                }
            });
        });
    }

    pub(super) fn load_discover(self: &Arc<Self>) {
        let gen = self.discover_gen.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut guard) = self.discover_task.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
        let addons = self.enabled_addons();
        let spotlight_key = self.current_settings().spotlight_catalog;
        let spotlight = (!spotlight_key.is_empty())
            .then(|| {
                catalogs_for(&addons, "all")
                    .into_iter()
                    .find(|c| c.key() == spotlight_key)
            })
            .flatten();
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_discover_loading(true);
                ui.set_discover_error("".into());
            }
        });

        let ctrl = Arc::clone(self);
        let task_handle = self.rt.spawn(async move {
            let catalog_specs: Vec<(LocalInstalledAddon, CatalogRef, String)> =
                home_catalogs(&addons, HOME_RAILS)
                    .into_iter()
                    .filter_map(|cat| {
                        let addon = addons.iter().find(|a| a.id == cat.addon_id)?.clone();
                        let label = format!(
                            "{} · {}|{}",
                            type_label(&cat.media_type),
                            cat.name,
                            cat.addon_name
                        );
                        Some((addon, cat, label))
                    })
                    .collect();

            let total_specs = catalog_specs.len();
            let mut join_set = tokio::task::JoinSet::new();
            for (spec_idx, (addon, cat, combined_label)) in catalog_specs.into_iter().enumerate() {
                let stremio = Arc::clone(&ctrl.stremio);
                let manifest_url = addon.manifest_url.clone();
                join_set.spawn(async move {
                    let res = stremio
                        .fetch_catalog(
                            &addon,
                            &cat.media_type,
                            &cat.id,
                            cat.extra(None, 0).as_ref(),
                        )
                        .await;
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

            if let Some(cat) = &spotlight {
                if let Some(addon) = addons.iter().find(|a| a.id == cat.addon_id) {
                    if let Ok(items) = ctrl
                        .stremio
                        .fetch_catalog(addon, &cat.media_type, &cat.id, cat.extra(None, 0).as_ref())
                        .await
                    {
                        let picked: Vec<CatalogMeta> = items
                            .iter()
                            .filter(|m| m.background.is_some() && m.description.is_some())
                            .take(HERO_SLIDES)
                            .cloned()
                            .collect();
                        if !picked.is_empty() {
                            hero_candidates = picked;
                        }
                    }
                }
            }
            if ctrl.discover_gen.load(Ordering::Acquire) != gen {
                return;
            }
            let hero_count = hero_candidates.len();
            if let Ok(mut h) = ctrl.hero_items.lock() {
                *h = hero_candidates;
            }

            let discover_error = if rails_data.is_empty() {
                if total_specs == 0 {
                    "Aucun catalogue actif. Vérifiez vos addons dans l'onglet Addons.".to_string()
                } else if !errors.is_empty() {
                    format!(
                        "Impossible de charger les catalogues : {}",
                        errors.join(" · ")
                    )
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

    pub(super) fn hydrate_list_urls(
        self: &Arc<Self>,
        jobs: Vec<(usize, String)>,
        target: CardTarget,
    ) {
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
                        CardTarget::Continue => Some(ui.get_continue_items()),
                        CardTarget::Watchlist => Some(ui.get_watchlist_items()),
                        CardTarget::History => Some(ui.get_history_items()),
                        CardTarget::Offline => Some(ui.get_offline_items()),
                        CardTarget::CustomList(index) => {
                            ui.get_custom_lists().row_data(index).map(|list| list.items)
                        }
                        CardTarget::Explore(_) => Some(ui.get_explore_items()),
                    };
                    let Some(model) = model else { return };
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

    /// Fills the Spotlight catalog selector of the settings page (UI thread).
    pub(super) fn refresh_spotlight_options(&self, ui: &MainWindow) {
        let current = self.current_settings().spotlight_catalog;
        let refs = all_catalogs(&self.enabled_addons());
        let mut labels = vec!["Par défaut (premier catalogue)".to_string()];
        let mut keys = vec![String::new()];
        for c in &refs {
            labels.push(c.label.clone());
            keys.push(c.key());
        }
        let index = keys.iter().position(|k| *k == current).unwrap_or(0);
        let extras = ui.global::<crate::SettingsExtras>();
        extras.set_spotlight_labels(string_model(&labels));
        extras.set_spotlight_keys(string_model(&keys));
        extras.set_spotlight_index(i32::try_from(index).unwrap_or(0));
    }

    /// Fills the catalog and genre selectors of Discover for `media_type`.
    /// Runs on the UI thread.
    pub(super) fn refresh_explore_selectors(
        &self,
        ui: &MainWindow,
        media_type: &str,
        catalog_index: i32,
    ) {
        let addons = self.enabled_addons();
        let mut type_keys = vec!["all".to_string()];
        type_keys.extend(catalog_types(&addons));
        let type_labels: Vec<String> = type_keys
            .iter()
            .map(|t| {
                if t == "all" {
                    "Tout".into()
                } else {
                    type_label(t).to_string()
                }
            })
            .collect();
        let type_index = type_keys.iter().position(|t| t == media_type).unwrap_or(0);
        ui.set_explore_type_keys(string_model(&type_keys));
        ui.set_explore_type_labels(string_model(&type_labels));
        ui.set_explore_type_index(i32::try_from(type_index).unwrap_or(0));
        let refs = catalogs_for(&addons, media_type);
        let mut labels = vec!["Par défaut".to_string()];
        labels.extend(refs.iter().map(|c| c.label.clone()));
        let genres = usize::try_from(catalog_index - 1)
            .ok()
            .and_then(|i| refs.get(i))
            .filter(|c| !c.genres.is_empty())
            .map(|c| c.genres.clone())
            .unwrap_or_else(|| {
                DEFAULT_GENRES
                    .iter()
                    .skip(1)
                    .map(|g| g.to_string())
                    .collect()
            });
        let mut genre_options = vec!["Tous".to_string()];
        genre_options.extend(genres);
        ui.set_explore_catalogs(string_model(&labels));
        ui.set_explore_genres(string_model(&genre_options));
    }

    /// Loads Discover: the chosen catalog, or by default the first catalog of the
    /// type (one per type, interleaved, for "all"). Genre is applied when supported.
    pub(super) fn load_explore(
        self: &Arc<Self>,
        media_type: &str,
        genre: &str,
        catalog_index: i32,
    ) {
        let gen = self.explore_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let addons = self.enabled_addons();
        let genre = (genre != "Tous" && !genre.is_empty()).then(|| genre.to_string());
        let refs = catalogs_for(&addons, media_type);
        let chosen: Vec<CatalogRef> = match usize::try_from(catalog_index - 1) {
            Ok(i) => refs.get(i).cloned().into_iter().collect(),
            Err(_) => {
                let types: &[&str] = if media_type == "all" {
                    &["movie", "series"]
                } else {
                    std::slice::from_ref(&media_type)
                };
                types
                    .iter()
                    .filter_map(|t| {
                        refs.iter()
                            .find(|c| c.media_type == *t && (genre.is_none() || c.supports_genre))
                            .cloned()
                    })
                    .collect()
            }
        };
        if let Ok(mut pages) = self.explore_pages.lock() {
            *pages = ExplorePages {
                genre,
                pages: chosen
                    .into_iter()
                    .map(|cat| ExplorePage {
                        cat,
                        fetched: 0,
                        failures: 0,
                        done: false,
                    })
                    .collect(),
                shown: 0,
                loading: false,
            };
        }
        self.fetch_explore_page(gen);
    }

    /// Next page (`skip`) of the catalogs Discover shows; appends to the grid.
    pub(super) fn load_more_explore(self: &Arc<Self>) {
        self.fetch_explore_page(self.explore_gen.load(Ordering::Acquire));
    }

    /// Fetches the pending page of every catalog of `explore_pages`, each addon
    /// independently: one failing or slow addon only adds an error line.
    fn fetch_explore_page(self: &Arc<Self>, gen: u64) {
        let Some(state) = self
            .explore_pages
            .lock()
            .ok()
            .and_then(|mut s| s.try_start_load())
        else {
            return;
        };
        let addons = self.enabled_addons();
        let append = state.shown > 0;
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_explore_loading(true);
                ui.set_explore_error("".into());
            }
        });

        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            let mut join_set = tokio::task::JoinSet::new();
            for (idx, page) in state.pages.iter().enumerate().filter(|(_, p)| !p.done) {
                let Some(addon) = addons.iter().find(|a| a.id == page.cat.addon_id).cloned() else {
                    continue;
                };
                let stremio = Arc::clone(&ctrl.stremio);
                let cat = page.cat.clone();
                let extra = cat.extra(state.genre.as_deref(), page.fetched);
                join_set.spawn(async move {
                    let res = stremio
                        .fetch_catalog(&addon, &cat.media_type, &cat.id, extra.as_ref())
                        .await
                        .map_err(|e| {
                            let e = scrub_secrets_from_text(&e, &addon.manifest_url);
                            format!("{} : {e}", cat.addon_name)
                        });
                    (idx, res)
                });
            }
            let mut results: Vec<(usize, Result<Vec<CatalogMeta>, String>)> = Vec::new();
            while let Some(res) = join_set.join_next().await {
                results.extend(res.ok());
            }
            results.sort_by_key(|(idx, _)| *idx);

            let mut pages = state.pages;
            let mut lists = Vec::new();
            let mut errors = Vec::new();
            for (idx, res) in results {
                let page = &mut pages[idx];
                match res {
                    Ok(items) => {
                        page.fetched += items.len();
                        page.failures = 0;
                        page.done = items.is_empty() || !page.cat.supports_skip;
                        lists.push(items);
                    }
                    Err(e) => {
                        // A timeout should not end the catalog: give up after a few in a row.
                        page.failures += 1;
                        page.done = page.failures >= MAX_PAGE_FAILURES;
                        if !errors.contains(&e) {
                            errors.push(e);
                        }
                    }
                }
            }
            let batch: Vec<CatalogMeta> = interleave(lists);
            let offset = state.shown;
            let can_more = pages.iter().any(|p| !p.done);
            {
                let Ok(mut guard) = ctrl.explore_pages.lock() else {
                    return;
                };
                if ctrl.explore_gen.load(Ordering::Acquire) != gen {
                    guard.loading = false;
                    return;
                }
                guard.finish_load(pages, offset + batch.len());
            }
            let error = if errors.is_empty() {
                String::new()
            } else {
                format!("Catalogue indisponible — {}", errors.join(" · "))
            };
            ctrl.show_explore_batch(gen, batch, append.then_some(offset), can_more, error);
        });
    }

    /// Sets (or, with `append_at`, extends) Discover's source model and loads its posters.
    fn show_explore_batch(
        self: &Arc<Self>,
        gen: u64,
        batch: Vec<CatalogMeta>,
        append_at: Option<usize>,
        can_load_more: bool,
        error: String,
    ) {
        let offset = append_at.unwrap_or(0);
        let poster_jobs: Vec<(usize, String)> = batch
            .iter()
            .enumerate()
            .filter_map(|(i, m)| {
                m.poster
                    .as_ref()
                    .filter(|u| !u.is_empty())
                    .map(|u| (offset + i, u.clone()))
            })
            .collect();
        let weak_ui = self.ui_weak.clone();
        let ctrl_gen = Arc::clone(self);
        let _ = slint::invoke_from_event_loop(move || {
            if ctrl_gen.explore_gen.load(Ordering::Acquire) != gen {
                return;
            }
            if let Some(ui) = weak_ui.upgrade() {
                let cards: Vec<MediaCardData> = batch.iter().map(catalog_meta_to_card).collect();
                ui.set_explore_loading(false);
                ui.set_explore_can_load_more(can_load_more);
                ui.set_explore_error(error.into());
                let current = ui.get_explore_items();
                match (
                    append_at,
                    current.as_any().downcast_ref::<VecModel<MediaCardData>>(),
                ) {
                    (Some(_), Some(model)) => model.extend(cards),
                    _ => {
                        ui.set_explore_items(ModelRc::from(Rc::new(VecModel::from(cards))));
                        apply_explore_view(&ui);
                    }
                }
            }
        });
        self.hydrate_list_urls(poster_jobs, CardTarget::Explore(gen));
    }

    /// Top-bar suggestions: the first titles matching what is being typed.
    pub(super) fn suggest_search(self: &Arc<Self>, query: String) {
        const SUGGESTIONS: usize = 8;
        let gen = self.suggest_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let query = query.trim().to_string();
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            // Cards hold a Slint image (not Send): convert on the UI thread.
            let metas: Vec<CatalogMeta> = if query.chars().count() < 2 {
                Vec::new()
            } else {
                tokio::time::sleep(Duration::from_millis(250)).await;
                if ctrl.suggest_gen.load(Ordering::Acquire) != gen {
                    return;
                }
                let addons = ctrl.enabled_addons();
                let items = ctrl.stremio.search_all_addons(&addons, &query, None).await;
                items.into_iter().take(SUGGESTIONS).collect()
            };
            if ctrl.suggest_gen.load(Ordering::Acquire) != gen {
                return;
            }
            let weak = ctrl.ui_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    let cards: Vec<MediaCardData> =
                        metas.iter().map(catalog_meta_to_card).collect();
                    ui.set_search_suggestions(ModelRc::new(VecModel::from(cards)));
                }
            });
        });
    }

    pub(super) fn search_explore(
        self: &Arc<Self>,
        query: String,
        media_type: String,
        genre: String,
    ) {
        let trimmed = query.trim().to_string();
        if trimmed.is_empty() {
            self.load_explore(&media_type, &genre, 0);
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

            let items = ctrl
                .stremio
                .search_all_addons(&addons, &trimmed, None)
                .await;
            if ctrl.explore_gen.load(Ordering::Acquire) != gen {
                return;
            }
            if let Ok(mut pages) = ctrl.explore_pages.lock() {
                *pages = ExplorePages::default();
            }
            let batch: Vec<CatalogMeta> = items.into_iter().take(80).collect();
            ctrl.show_explore_batch(gen, batch, None, false, String::new());
        });
    }
}

/// Discover's current catalogs and how far each has been paged.
#[derive(Debug, Clone, Default)]
pub(super) struct ExplorePages {
    genre: Option<String>,
    pages: Vec<ExplorePage>,
    /// Cards already in the grid, i.e. the row index of the next page.
    shown: usize,
    loading: bool,
}

impl ExplorePages {
    fn try_start_load(&mut self) -> Option<Self> {
        if self.loading || self.pages.iter().all(|p| p.done) {
            return None;
        }
        self.loading = true;
        Some(self.clone())
    }

    fn finish_load(&mut self, pages: Vec<ExplorePage>, shown: usize) {
        self.pages = pages;
        self.shown = shown;
        self.loading = false;
    }
}

#[cfg(test)]
mod explore_pages_tests {
    use super::*;

    #[test]
    fn explore_pages_blocks_concurrent_load_more() {
        let mut state = ExplorePages {
            genre: None,
            pages: vec![ExplorePage {
                cat: CatalogRef {
                    addon_id: "cinemeta".into(),
                    addon_name: "Cinemeta".into(),
                    media_type: "movie".into(),
                    id: "top".into(),
                    name: "Top".into(),
                    label: "Top (Film - Cinemeta)".into(),
                    supports_genre: false,
                    genre_required: false,
                    supports_skip: true,
                    genres: Vec::new(),
                },
                fetched: 0,
                failures: 0,
                done: false,
            }],
            shown: 0,
            loading: false,
        };
        let started = state.try_start_load();
        assert!(started.is_some());
        assert!(state.try_start_load().is_none());
        let pages = started.unwrap().pages;
        state.finish_load(pages, 20);
        assert!(state.try_start_load().is_some());
    }
}

#[derive(Debug, Clone)]
struct ExplorePage {
    cat: CatalogRef,
    fetched: usize,
    failures: u8,
    done: bool,
}

const MAX_PAGE_FAILURES: u8 = 3;

const DEFAULT_GENRES: [&str; 14] = [
    "Tous",
    "Action",
    "Adventure",
    "Animation",
    "Comedy",
    "Crime",
    "Documentary",
    "Drama",
    "Fantasy",
    "Horror",
    "Mystery",
    "Romance",
    "Sci-Fi",
    "Thriller",
];

/// Grid shown by Discover: the source model filtered by title and sorted, as
/// adapters so poster loading keeps updating the source rows.
pub(super) fn apply_explore_view(ui: &MainWindow) {
    use slint::{FilterModel, SortModel};
    let query = ui.get_explore_grid_filter().trim().to_lowercase();
    let decade = ui.get_explore_decade_index();
    let min_rating = match ui.get_explore_rating_index() {
        1 => Some(6.0),
        2 => Some(7.0),
        3 => Some(8.0),
        _ => None,
    };
    let filtered = FilterModel::new(ui.get_explore_items(), move |m: &MediaCardData| {
        explore_card_matches(
            m.title.as_str(),
            m.year.as_str(),
            m.rating.as_str(),
            &query,
            decade,
            min_rating,
        )
    });
    let sort = ui.get_explore_sort_index();
    let view: ModelRc<MediaCardData> = if sort == 0 {
        ModelRc::new(filtered)
    } else {
        ModelRc::new(SortModel::new(filtered, move |a, b| compare(sort, a, b)))
    };
    ui.set_explore_view_items(view);
}

fn release_year(release_info: &str) -> Option<i32> {
    let year = release_info.trim().get(..4)?.parse::<i32>().ok()?;
    (1800..=3000).contains(&year).then_some(year)
}

fn explore_card_matches(
    title: &str,
    release_info: &str,
    rating: &str,
    query: &str,
    decade: i32,
    min_rating: Option<f32>,
) -> bool {
    let year = release_year(release_info);
    let decade_matches = match decade {
        1 => year.is_some_and(|y| (2020..=2029).contains(&y)),
        2 => year.is_some_and(|y| (2010..=2019).contains(&y)),
        3 => year.is_some_and(|y| (2000..=2009).contains(&y)),
        4 => year.is_some_and(|y| (1990..=1999).contains(&y)),
        5 => year.is_some_and(|y| y < 1990),
        _ => true,
    };
    let rating_matches = min_rating.is_none_or(|minimum| {
        rating
            .parse::<f32>()
            .is_ok_and(|value| value.is_finite() && value >= minimum)
    });
    (query.is_empty() || title.to_lowercase().contains(query)) && decade_matches && rating_matches
}

#[cfg(test)]
mod explore_filter_tests {
    use super::{explore_card_matches, release_year};

    #[test]
    fn parses_year_from_common_release_info_shapes() {
        assert_eq!(release_year("2024"), Some(2024));
        assert_eq!(release_year("2024-2025"), Some(2024));
        assert_eq!(release_year(" 1999 "), Some(1999));
        assert_eq!(release_year("N/A"), None);
        assert_eq!(release_year("1000"), None);
    }

    #[test]
    fn combines_title_decade_and_rating_filters() {
        assert!(explore_card_matches(
            "Example",
            "2024-2025",
            "8.2",
            "exam",
            1,
            Some(8.0)
        ));
        assert!(!explore_card_matches("Example", "2019", "9.0", "", 1, None));
        assert!(!explore_card_matches(
            "Example",
            "2024",
            "",
            "",
            1,
            Some(6.0)
        ));
        assert!(!explore_card_matches(
            "Example",
            "2024",
            "NaN",
            "",
            1,
            Some(6.0)
        ));
    }
}
