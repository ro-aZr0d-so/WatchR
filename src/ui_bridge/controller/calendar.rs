use super::AppController;
use crate::core::models::{LibraryEntry, MetaDetail, ProgressEntry};
use crate::{CalendarEpisodeData, MainWindow};
use chrono::{Duration as ChronoDuration, NaiveDate, Utc};
use slint::{FilterModel, ModelRc, VecModel};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

impl AppController {
    pub(super) fn load_calendar(self: &Arc<Self>) {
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
}

/// Rebuilds the visible Calendar list according to the selected mode (`upcoming`, `recent`, `all`).
pub(super) fn apply_calendar_view(ui: &MainWindow) {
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
            let Some(date) = raw
                .get(..10)
                .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
            else {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::models::EpisodeVideo;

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
