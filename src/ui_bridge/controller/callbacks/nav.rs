use super::super::calendar::apply_calendar_view;
use super::super::{
    apply_library_view, toggle_library_in_store, AppController, CardOpenInput, LibraryToggleInput,
};
use crate::core::store::LocalStandaloneStore;
use crate::MainWindow;
use serde_json::{json, Value};
use slint::ComponentHandle;
use std::sync::Arc;

impl AppController {
    pub(super) fn bind_nav_and_catalog_callbacks(self: &Arc<Self>, ui: &MainWindow) {
        {
            let weak_fs = ui.as_weak();
            crate::platform::window::install_event_filter(ui.window(), move |win| {
                let real_fs = crate::platform::window::is_fullscreen(win);
                if let Some(ui) = weak_fs.upgrade() {
                    if ui.get_is_fullscreen() != real_fs {
                        ui.set_is_fullscreen(real_fs);
                    }
                }
            });
        }
        {
            let ctrl = Arc::clone(self);
            let weak = ui.as_weak();
            ui.on_navigate(move |page| {
                let page_str = page.to_string();
                if page_str == "addons" && !ctrl.server_session().can_manage_addons() {
                    ctrl.show_toast(super::super::ADDONS_ADMIN_ONLY);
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
            ui.on_export_calendar(move || {
                if let Some(ui) = weak.upgrade() {
                    ctrl.export_calendar(slint::Model::iter(&ui.get_calendar_items()).collect());
                }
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
                    super::super::catalog::apply_explore_view(&ui);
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
            ui.on_library_create_list(move |raw_name| {
                let name = raw_name.to_string();
                let c = Arc::clone(&ctrl);
                ctrl.store_worker.enqueue(move || {
                    let index = {
                        let Ok(mut store) = c.store.lock() else {
                            c.show_toast("Impossible d'enregistrer la liste.");
                            return;
                        };
                        let mut lists = read_custom_lists(&store);
                        let index = match create_custom_list(&mut lists, &name) {
                            Ok(index) => index,
                            Err(message) => {
                                c.show_toast(message);
                                return;
                            }
                        };
                        store.update_settings(json!({ "customLists": lists }));
                        index
                    };
                    c.refresh_local_views();
                    let weak = c.ui_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.set_library_list_index(index as i32);
                            ui.set_library_tab("custom".into());
                            apply_library_view(&ui);
                        }
                    });
                    c.show_toast("Liste créée. Ouvre une fiche pour y ajouter des titres.");
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_library_delete_list(move |name| {
                let name = name.to_string();
                let c = Arc::clone(&ctrl);
                ctrl.store_worker.enqueue(move || {
                    let removed = {
                        let Ok(mut store) = c.store.lock() else {
                            c.show_toast("Impossible de supprimer la liste.");
                            return;
                        };
                        let mut lists = read_custom_lists(&store);
                        let before = lists.len();
                        lists.retain(|list| {
                            list.get("name").and_then(Value::as_str) != Some(name.as_str())
                        });
                        if lists.len() == before {
                            false
                        } else {
                            store.update_settings(json!({ "customLists": lists }));
                            true
                        }
                    };
                    if removed {
                        c.refresh_local_views();
                        let weak = c.ui_weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak.upgrade() {
                                ui.set_library_list_index(0);
                                ui.set_library_tab("watchlist".into());
                                apply_library_view(&ui);
                            }
                        });
                        c.show_toast("Liste supprimée.");
                    }
                });
            });
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_custom_list_toggle(move |name, card| {
                let name = name.to_string();
                let input = LibraryToggleInput::from_card(&card);
                let c = Arc::clone(&ctrl);
                ctrl.store_worker.enqueue(move || {
                    let changed = {
                        let Ok(mut store) = c.store.lock() else {
                            c.show_toast("Impossible de modifier la liste.");
                            return;
                        };
                        let mut lists = read_custom_lists(&store);
                        let added = match toggle_custom_list_item(&mut lists, &name, &input) {
                            Ok(added) => added,
                            Err(message) => {
                                c.show_toast(message);
                                return;
                            }
                        };
                        store.update_settings(json!({ "customLists": lists }));
                        added
                    };
                    c.refresh_local_views();
                    c.show_toast(if changed {
                        format!("Ajouté à « {name} ».")
                    } else {
                        format!("Retiré de « {name} ».")
                    });
                });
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
}

fn read_custom_lists(store: &LocalStandaloneStore) -> Vec<Value> {
    store
        .get_settings()
        .get("customLists")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn create_custom_list(lists: &mut Vec<Value>, raw_name: &str) -> Result<usize, &'static str> {
    let name = raw_name.trim();
    if name.is_empty() || name.chars().count() > 48 {
        return Err("Le nom doit contenir entre 1 et 48 caractères.");
    }
    if lists.len() >= 30 {
        return Err("Tu as atteint la limite de 30 listes.");
    }
    if lists.iter().any(|list| {
        list.get("name")
            .and_then(Value::as_str)
            .is_some_and(|existing| existing.eq_ignore_ascii_case(name))
    }) {
        return Err("Une liste porte déjà ce nom.");
    }
    lists.push(json!({ "name": name, "items": [] }));
    Ok(lists.len() - 1)
}

fn toggle_custom_list_item(
    lists: &mut [Value],
    name: &str,
    input: &LibraryToggleInput,
) -> Result<bool, &'static str> {
    let Some(list) = lists
        .iter_mut()
        .find(|list| list.get("name").and_then(Value::as_str) == Some(name))
    else {
        return Err("Cette liste n'existe plus.");
    };
    if list.get("items").is_none_or(|items| !items.is_array()) {
        list["items"] = json!([]);
    }
    let Some(items) = list.get_mut("items").and_then(Value::as_array_mut) else {
        return Err("Impossible de lire les éléments de cette liste.");
    };
    if let Some(index) = items.iter().position(|item| {
        item.get("id").and_then(Value::as_str) == Some(input.id.as_str())
            && item.get("type").and_then(Value::as_str) == Some(input.media_type.as_str())
    }) {
        items.remove(index);
        return Ok(false);
    }
    items.push(json!({
        "id": input.id,
        "type": input.media_type,
        "name": input.title,
        "poster": input.poster_url,
        "background": input.backdrop_url,
        "releaseInfo": input.year,
        "imdbRating": input.rating,
    }));
    Ok(true)
}

#[cfg(test)]
mod custom_list_tests {
    use super::*;

    fn input(id: &str, media_type: &str, title: &str) -> LibraryToggleInput {
        LibraryToggleInput {
            id: id.into(),
            media_type: media_type.into(),
            title: title.into(),
            poster_url: "poster".into(),
            backdrop_url: "backdrop".into(),
            year: "2025".into(),
            rating: "8.0".into(),
        }
    }

    #[test]
    fn custom_list_names_are_trimmed_and_unique_case_insensitively() {
        let mut lists = Vec::new();
        assert_eq!(create_custom_list(&mut lists, "  Weekend  "), Ok(0));
        assert_eq!(
            lists[0].get("name").and_then(Value::as_str),
            Some("Weekend")
        );
        assert_eq!(
            create_custom_list(&mut lists, "weekend"),
            Err("Une liste porte déjà ce nom.")
        );
        assert_eq!(
            create_custom_list(&mut lists, "  "),
            Err("Le nom doit contenir entre 1 et 48 caractères.")
        );
    }

    #[test]
    fn custom_list_membership_can_be_added_and_removed() {
        let mut lists = vec![json!({ "name": "Weekend", "items": [] })];
        let item = input("tt123", "movie", "Film");
        assert_eq!(
            toggle_custom_list_item(&mut lists, "Weekend", &item),
            Ok(true)
        );
        assert_eq!(
            toggle_custom_list_item(&mut lists, "Weekend", &item),
            Ok(false)
        );
        assert_eq!(lists[0]["items"].as_array().map(Vec::len), Some(0));
        assert_eq!(
            toggle_custom_list_item(&mut lists, "Missing", &item),
            Err("Cette liste n'existe plus.")
        );
    }
}
