use super::{AppController, CardTarget};
use crate::core::models::{EpisodeVideo, ProgressEntry};
use crate::ui_bridge::formatters::progress_entry_to_card;
use crate::MediaCardData;
use chrono::{DateTime, Utc};
use slint::{Model, VecModel};
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub(super) const CONTINUE_LIMIT: usize = 15;
const UP_NEXT_LIMIT: usize = 5;

/// Started, unfinished and not dismissed: shown as a resumable card.
pub(super) fn is_resumable(p: &ProgressEntry) -> bool {
    p.current_time > 5.0 && !p.watched && !p.dismissed
}

/// One-line summary of the watch history: hours watched, finished films and episodes, series,
/// and hours this month. A finished entry counts its full duration, others their position.
pub(super) fn watch_stats_label(progress: &[ProgressEntry], now: DateTime<Utc>) -> String {
    let watched_secs = |p: &ProgressEntry| {
        let secs = if p.watched {
            p.duration.max(p.current_time)
        } else {
            p.current_time
        };
        if secs.is_finite() {
            secs.max(0.0)
        } else {
            0.0
        }
    };
    let month = now.format("%Y-%m").to_string();
    let mut total = 0.0;
    let mut this_month = 0.0;
    let (mut films, mut episodes) = (0, 0);
    let mut series = std::collections::HashSet::new();
    for p in progress {
        let secs = watched_secs(p);
        total += secs;
        if p.updated_at
            .as_deref()
            .is_some_and(|d| d.starts_with(&month))
        {
            this_month += secs;
        }
        if p.media_type == "series" {
            series.insert(p.media_id.as_str());
            episodes += usize::from(p.watched);
        } else {
            films += usize::from(p.watched);
        }
    }
    if total < 60.0 {
        return String::new();
    }
    let hours = |secs: f64| format!("{} h", (secs / 3600.0).round() as i64);
    format!(
        "{} regardées · {films} film{} · {episodes} épisode{} · {} série{} · {} ce mois-ci",
        hours(total),
        if films > 1 { "s" } else { "" },
        if episodes > 1 { "s" } else { "" },
        series.len(),
        if series.len() > 1 { "s" } else { "" },
        hours(this_month),
    )
}

/// Series whose most recent entry is a finished, non-dismissed episode, with nothing of that
/// series still resumable. `progress` is ordered most recent first.
pub(super) fn up_next_candidates(progress: &[ProgressEntry]) -> Vec<ProgressEntry> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for p in progress {
        if !seen.insert(p.media_id.as_str()) {
            continue;
        }
        let finished_episode = p.season.is_some() && p.episode.is_some() && p.watched;
        let resumable_elsewhere = progress
            .iter()
            .any(|o| o.media_id == p.media_id && is_resumable(o));
        if finished_episode && !p.dismissed && !resumable_elsewhere {
            out.push(p.clone());
            if out.len() == UP_NEXT_LIMIT {
                break;
            }
        }
    }
    out
}

/// First released regular episode after `(season, episode)`; specials (season 0) are skipped.
pub(super) fn next_episode_after(
    videos: &[EpisodeVideo],
    season: i64,
    episode: i64,
    now: DateTime<Utc>,
) -> Option<&EpisodeVideo> {
    let released = |v: &EpisodeVideo| {
        v.released
            .as_deref()
            .and_then(|r| DateTime::parse_from_rfc3339(r).ok())
            .is_none_or(|d| d <= now)
    };
    videos
        .iter()
        .filter_map(|v| Some((v.season?, v.episode?, v)))
        .filter(|&(s, e, v)| s > 0 && (s, e) > (season, episode) && released(v))
        .min_by_key(|&(s, e, _)| (s, e))
        .map(|(_, _, v)| v)
}

fn up_next_card(last: &ProgressEntry, next: &EpisodeVideo) -> MediaCardData {
    let entry = ProgressEntry {
        season: next.season,
        episode: next.episode,
        episode_title: Some(next.display_title()),
        current_time: 0.0,
        duration: 0.0,
        watched: false,
        dismissed: false,
        ..last.clone()
    };
    let mut card = progress_entry_to_card(&entry);
    card.episode_id = next.id.as_str().into();
    card.progress_label = "À suivre".into();
    card
}

impl AppController {
    /// Appends "up next" episode cards to Continue watching once series metas are fetched.
    pub(super) fn resolve_up_next(self: &Arc<Self>, candidates: Vec<ProgressEntry>) {
        let gen = self.continue_gen.fetch_add(1, Ordering::AcqRel) + 1;
        if candidates.is_empty() {
            return;
        }
        let addons = self.enabled_addons();
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            // Cards hold a Slint image (not Send): they are built on the UI thread.
            let mut found: Vec<(ProgressEntry, EpisodeVideo)> = Vec::new();
            for last in candidates {
                let (Some(s), Some(e)) = (last.season, last.episode) else {
                    continue;
                };
                let Ok(meta) = ctrl
                    .stremio
                    .fetch_meta(&addons, &last.media_type, &last.media_id)
                    .await
                else {
                    continue;
                };
                if let Some(next) = next_episode_after(&meta.videos, s, e, Utc::now()) {
                    found.push((last.clone(), next.clone()));
                }
            }
            if found.is_empty() || ctrl.continue_gen.load(Ordering::Acquire) != gen {
                return;
            }
            let c = Arc::clone(&ctrl);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = c.ui_weak.upgrade() else {
                    return;
                };
                if c.continue_gen.load(Ordering::Acquire) != gen {
                    return;
                }
                let model = ui.get_continue_items();
                let Some(vec) = model.as_any().downcast_ref::<VecModel<MediaCardData>>() else {
                    return;
                };
                let mut jobs = Vec::new();
                for (last, next) in found {
                    let card = up_next_card(&last, &next);
                    let poster = last.poster.unwrap_or_default();
                    if vec.iter().any(|m| m.id == card.id) || vec.row_count() >= CONTINUE_LIMIT {
                        continue;
                    }
                    if !poster.is_empty() {
                        jobs.push((vec.row_count(), poster));
                    }
                    vec.push(card);
                }
                c.hydrate_list_urls(jobs, CardTarget::Continue);
            });
        });
    }

    /// Hides a Continue watching card; an "up next" card has no entry of its own, so the
    /// series' latest entry is dismissed instead.
    pub(super) fn dismiss_continue(self: &Arc<Self>, card: &MediaCardData) {
        let media_type = card.media_type.to_string();
        let media_id = card.id.to_string();
        let key = if card.season > 0 || card.episode > 0 {
            format!("{media_type}:{media_id}:{}:{}", card.season, card.episode)
        } else {
            format!("{media_type}:{media_id}")
        };
        let ctrl = Arc::clone(self);
        self.store_worker.enqueue(move || {
            if let Ok(mut store) = ctrl.store.lock() {
                if !store.dismiss_progress(&key) {
                    let latest = store
                        .list_progress()
                        .into_iter()
                        .filter_map(|v| serde_json::from_value::<ProgressEntry>(v).ok())
                        .find(|p| p.media_id == media_id && p.media_type == media_type);
                    if let Some(p) = latest {
                        store.dismiss_progress(&p.key);
                    }
                }
            }
            ctrl.refresh_local_views();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        id: &str,
        season: Option<i64>,
        episode: Option<i64>,
        time: f64,
        watched: bool,
    ) -> ProgressEntry {
        serde_json::from_value(serde_json::json!({
            "key": format!("series:{id}:{season:?}:{episode:?}"),
            "mediaId": id,
            "type": "series",
            "name": id,
            "season": season,
            "episode": episode,
            "currentTime": time,
            "duration": 100.0,
            "watched": watched,
        }))
        .unwrap()
    }

    #[test]
    fn watch_stats_counts_finished_items_and_month_hours() {
        let now = DateTime::parse_from_rfc3339("2026-12-17T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut ep1 = entry("tt1", Some(1), Some(1), 3000.0, true);
        ep1.duration = 3600.0;
        ep1.updated_at = Some("2026-12-02T20:00:00Z".into());
        let mut ep2 = entry("tt1", Some(1), Some(2), 1800.0, false);
        ep2.updated_at = Some("2026-11-30T20:00:00Z".into());
        let mut film = entry("tt9", None, None, 7200.0, true);
        film.media_type = "movie".into();
        film.duration = 7200.0;
        film.updated_at = Some("2026-12-10T20:00:00Z".into());
        assert_eq!(
            watch_stats_label(&[ep1, ep2, film], now),
            "4 h regardées · 1 film · 1 épisode · 1 série · 3 h ce mois-ci"
        );
        assert_eq!(watch_stats_label(&[], now), "");
    }

    fn video(season: i64, episode: i64, released: &str) -> EpisodeVideo {
        serde_json::from_value(serde_json::json!({
            "id": format!("tt:{season}:{episode}"),
            "season": season,
            "episode": episode,
            "released": released,
        }))
        .unwrap()
    }

    #[test]
    fn up_next_takes_finished_latest_episode_only() {
        let progress = vec![
            entry("a", Some(1), Some(3), 100.0, true),
            entry("b", Some(2), Some(1), 40.0, false),
            entry("a", Some(1), Some(2), 100.0, true),
            entry("c", None, None, 100.0, true),
        ];
        let ids: Vec<_> = up_next_candidates(&progress)
            .into_iter()
            .map(|p| (p.media_id, p.episode))
            .collect();
        assert_eq!(ids, vec![("a".to_string(), Some(3))]);
    }

    #[test]
    fn up_next_skips_dismissed_and_resumable_series() {
        let mut dismissed = entry("a", Some(1), Some(3), 100.0, true);
        dismissed.dismissed = true;
        let progress = vec![
            dismissed,
            entry("b", Some(1), Some(2), 100.0, true),
            entry("b", Some(1), Some(1), 50.0, false),
        ];
        assert!(up_next_candidates(&progress).is_empty());
    }

    #[test]
    fn next_episode_crosses_seasons_and_skips_unreleased_and_specials() {
        let now = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let videos = vec![
            video(0, 1, "2020-01-01T00:00:00Z"),
            video(2, 1, "2021-01-01T00:00:00Z"),
            video(1, 10, "2020-06-01T00:00:00Z"),
            video(3, 1, "2027-01-01T00:00:00Z"),
        ];
        let next = next_episode_after(&videos, 1, 10, now).unwrap();
        assert_eq!((next.season, next.episode), (Some(2), Some(1)));
        assert!(next_episode_after(&videos, 2, 1, now).is_none());
    }
}
