use super::AppController;
use crate::core::models::{LibraryEntry, MetaDetail, ProgressEntry};
use crate::{CalendarDayData, CalendarEpisodeData, MainWindow};
use chrono::{Datelike, Duration as ChronoDuration, Local, Months, NaiveDate, Utc};
use slint::Model;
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
            ctrl.announce_new_episodes(&items, today);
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

impl AppController {
    /// Notifies episodes released since the last announced day. The first run only sets the
    /// marker, so installing or upgrading does not flood the desktop with past episodes.
    fn announce_new_episodes(&self, items: &[CalendarEpisodeData], today: NaiveDate) {
        let since = NaiveDate::parse_from_str(
            &self.current_settings().episodes_notified_through,
            "%Y-%m-%d",
        )
        .ok();
        if since == Some(today) {
            return;
        }
        let lines = episodes_to_announce(items, since, today);
        match lines.len() {
            0 => {}
            1..=3 => lines
                .iter()
                .for_each(|l| self.notify_desktop("Nouvel épisode", l)),
            n => self.notify_desktop(
                &format!("{n} nouveaux épisodes"),
                &format!("{}…", lines[..3].join(", ")),
            ),
        }
        if let Ok(mut store) = self.store.lock() {
            store.update_settings(
                serde_json::json!({ "episodesNotifiedThrough": today.format("%Y-%m-%d").to_string() }),
            );
        }
    }
}

/// "Series · S01E02" for each episode released after `since` and up to `today`.
fn episodes_to_announce(
    items: &[CalendarEpisodeData],
    since: Option<NaiveDate>,
    today: NaiveDate,
) -> Vec<String> {
    let Some(since) = since else {
        return Vec::new();
    };
    items
        .iter()
        .filter(|e| {
            NaiveDate::parse_from_str(&e.released, "%Y-%m-%d")
                .is_ok_and(|d| d > since && d <= today)
        })
        .map(|e| format!("{} · {}", e.series_name, e.code))
        .collect()
}

/// Rebuilds the visible Calendar list according to the selected mode (`upcoming`, `recent`, `all`).
impl AppController {
    /// Writes the calendar as an `.ics` file other calendar apps can import.
    pub(super) fn export_calendar(self: &Arc<Self>, items: Vec<CalendarEpisodeData>) {
        if items.is_empty() {
            self.show_toast("Aucun épisode à exporter.");
            return;
        }
        let ctrl = Arc::clone(self);
        self.rt.spawn_blocking(move || {
            let dir = crate::platform::paths::export_dir();
            let path = dir.join("watchr-calendrier.ics");
            let stamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
            let written = std::fs::create_dir_all(&dir)
                .and_then(|()| std::fs::write(&path, calendar_ics(&items, &stamp)));
            match written {
                Ok(()) => {
                    ctrl.show_toast(format!("Calendrier exporté : {}", path.display()));
                    #[cfg(not(target_os = "android"))]
                    crate::platform::desktop::open_local_folder(&dir);
                }
                Err(err) => ctrl.show_toast(format!("Export du calendrier impossible : {err}")),
            }
        });
    }
}

/// RFC 5545 text escaping.
fn ics_text(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace(';', "\\;")
        .replace(',', "\\,")
        .replace('\n', "\\n")
}

/// Folds a content line at 75 octets without splitting a UTF-8 character.
fn ics_fold(line: &str) -> String {
    let mut out = String::new();
    let mut width = 0;
    for c in line.chars() {
        if width + c.len_utf8() > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(c);
        width += c.len_utf8();
    }
    out
}

/// One all-day event per episode; `stamp` is the export time (`DTSTAMP`).
fn calendar_ics(items: &[CalendarEpisodeData], stamp: &str) -> String {
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_string(),
        "VERSION:2.0".into(),
        "PRODID:-//WatchR//Calendrier//FR".into(),
        "CALSCALE:GREGORIAN".into(),
    ];
    for ep in items {
        let day = ep.released.replace('-', "");
        let summary = format!("{} {} – {}", ep.series_name, ep.code, ep.title);
        lines.extend([
            "BEGIN:VEVENT".to_string(),
            format!("UID:{}@watchr", ics_text(&ep.episode_id)),
            format!("DTSTAMP:{stamp}"),
            format!("DTSTART;VALUE=DATE:{day}"),
            format!("SUMMARY:{}", ics_text(&summary)),
            "END:VEVENT".into(),
        ]);
    }
    lines.push("END:VCALENDAR".into());
    lines.iter().map(|l| ics_fold(l) + "\r\n").collect()
}

pub(super) fn apply_calendar_view(ui: &MainWindow) {
    let source = ui.get_calendar_items();
    let mode = ui.get_calendar_filter().to_string();
    let filtered = FilterModel::new(source, move |ep: &CalendarEpisodeData| {
        calendar_matches_mode(ep.is_upcoming, &mode)
    });
    ui.set_calendar_visible_items(ModelRc::new(filtered));

    let items: Vec<CalendarEpisodeData> = ui.get_calendar_items().iter().collect();
    let (label, days) = month_grid(
        &items,
        Local::now().date_naive(),
        ui.get_calendar_month_offset(),
    );
    ui.set_calendar_month_label(label.into());
    ui.set_calendar_days(ModelRc::from(Rc::new(VecModel::from(days))));
}

const MONTHS: [&str; 12] = [
    "Janvier",
    "Février",
    "Mars",
    "Avril",
    "Mai",
    "Juin",
    "Juillet",
    "Août",
    "Septembre",
    "Octobre",
    "Novembre",
    "Décembre",
];
const EPISODES_PER_DAY: usize = 3;

/// The month `offset` months from `today`'s, as 42 cells starting on a Monday,
/// with the episodes released each day.
fn month_grid(
    items: &[CalendarEpisodeData],
    today: NaiveDate,
    offset: i32,
) -> (String, Vec<CalendarDayData>) {
    let this_month = today.with_day(1).unwrap_or(today);
    let shift = Months::new(offset.unsigned_abs());
    let first = if offset >= 0 {
        this_month.checked_add_months(shift)
    } else {
        this_month.checked_sub_months(shift)
    }
    .unwrap_or(this_month);
    let start = first - ChronoDuration::days(i64::from(first.weekday().num_days_from_monday()));
    let days = (0..42)
        .map(|i| {
            let date = start + ChronoDuration::days(i);
            let key = date.format("%Y-%m-%d").to_string();
            let eps: Vec<CalendarEpisodeData> = items
                .iter()
                .filter(|e| e.released == key.as_str())
                .cloned()
                .collect();
            let more = eps.len().saturating_sub(EPISODES_PER_DAY);
            CalendarDayData {
                day: date.day() as i32,
                in_month: date.month() == first.month(),
                is_today: date == today,
                episodes: ModelRc::from(Rc::new(VecModel::from(
                    eps.into_iter().take(EPISODES_PER_DAY).collect::<Vec<_>>(),
                ))),
                more: i32::try_from(more).unwrap_or(0),
            }
        })
        .collect();
    let label = format!("{} {}", MONTHS[first.month0() as usize], first.year());
    (label, days)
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
    fn exports_escaped_all_day_events() {
        let ep = CalendarEpisodeData {
            media_id: "tt1".into(),
            episode_id: "tt1:1:2".into(),
            series_name: "Lost, again".into(),
            season: 1,
            episode: 2,
            code: "S01E02".into(),
            title: "A; B".into(),
            released: "2026-12-24".into(),
            is_upcoming: true,
        };
        let ics = calendar_ics(&[ep], "20261223T000000Z");
        assert!(ics.starts_with("BEGIN:VCALENDAR\r\n"));
        assert!(ics.contains("DTSTART;VALUE=DATE:20261224\r\n"));
        assert!(ics.contains("SUMMARY:Lost\\, again S01E02 – A\\; B\r\n"));
        assert!(ics.ends_with("END:VCALENDAR\r\n"));
    }

    #[test]
    fn folds_long_lines_on_char_boundaries() {
        let folded = ics_fold(&"é".repeat(60));
        assert!(folded.split("\r\n").all(|l| l.len() <= 75));
        assert_eq!(folded.replace("\r\n ", ""), "é".repeat(60));
    }

    #[test]
    fn announces_only_episodes_released_since_last_run() {
        let ep = |name: &str, code: &str, released: &str| CalendarEpisodeData {
            series_name: name.into(),
            code: code.into(),
            released: released.into(),
            ..Default::default()
        };
        let items = [
            ep("A", "S01E01", "2026-12-10"),
            ep("A", "S01E02", "2026-12-15"),
            ep("B", "S02E05", "2026-12-17"),
            ep("B", "S02E06", "2026-12-24"),
        ];
        let d = |s| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        assert_eq!(
            episodes_to_announce(&items, Some(d("2026-12-10")), d("2026-12-17")),
            ["A · S01E02", "B · S02E05"]
        );
        assert!(episodes_to_announce(&items, None, d("2026-12-17")).is_empty());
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
        assert!(calendar_matches_mode(collected[0].is_upcoming, "month"));

        let (label, days) = month_grid(&collected, today, 0);
        assert_eq!(label, "Décembre 2026");
        assert_eq!(days.len(), 42);
        // 1 December 2026 is a Tuesday: the grid starts on Monday 30 November.
        assert_eq!((days[0].day, days[0].in_month), (30, false));
        assert_eq!((days[1].day, days[1].in_month), (1, true));
        assert_eq!(days[1].episodes.row_count(), 1, "recent episode on the 1st");
        assert!(days[15].is_today);
        assert_eq!(days[20].episodes.row_count(), 1, "next episode on the 20th");
        let (label, empty) = month_grid(&[], today, -12);
        assert_eq!(label, "Décembre 2025");
        assert!(empty.iter().all(|d| d.episodes.row_count() == 0));
    }
}
