use super::{AppController, CardTarget, HERO_SLIDES};
use crate::core::models::CatalogMeta;
use crate::core::store::scrub_secrets_from_text;
use crate::core::stremio::catalog_supports_extra;
use crate::ui_bridge::formatters::{catalog_meta_to_card, decoded_to_slint_image, string_model};
use crate::{CatalogRailData, MainWindow, MediaCardData};
use serde_json::json;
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
                let _ = slint::invoke_from_event_loop(move || {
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
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_hero_backdrop(decoded_to_slint_image(&decoded));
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
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_discover_loading(true);
                ui.set_discover_error("".into());
            }
        });

        let ctrl = Arc::clone(self);
        let task_handle = self.rt.spawn(async move {
            let mut catalog_specs = Vec::new();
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

    pub(super) fn load_explore(self: &Arc<Self>, media_type: &str, genre: &str) {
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

    pub(super) fn search_explore(
        self: &Arc<Self>,
        query: String,
        media_type: String,
        genre: String,
    ) {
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

            let items = ctrl
                .stremio
                .search_all_addons(&addons, &trimmed, None)
                .await;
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
}
