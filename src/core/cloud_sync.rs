//! Conversion between local store items (camelCase JSON) and the sync DTOs of
//! watchr-server. Values the server would reject are cleaned or skipped here,
//! so one odd local entry cannot block a whole push.

use chrono::{TimeZone, Utc};
use serde_json::{json, Value};
use watchr_shared::sync::{HistoryItem, PushRequest, WatchlistItem};

use crate::core::store::{item_updated_ms, Tombstone};

/// The server accepts 1000 items per push.
pub const PUSH_BATCH: usize = 500;

fn text(item: &Value, key: &str, max: usize) -> String {
    item.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect()
}

fn id(item: &Value, key: &str, max: usize) -> Option<String> {
    let value = item.get(key)?.as_str()?.trim();
    (!value.is_empty() && value.chars().count() <= max && !value.chars().any(char::is_control))
        .then(|| value.to_string())
}

fn poster(item: &Value) -> Option<String> {
    let url = item.get("poster")?.as_str()?.trim();
    ((url.starts_with("https://") || url.starts_with("http://"))
        && url.len() <= 2048
        && !url.chars().any(char::is_control))
    .then(|| url.to_string())
}

fn number(item: &Value, key: &str) -> Option<i64> {
    item.get(key)
        .and_then(Value::as_i64)
        .filter(|n| (0..=100_000).contains(n))
}

fn seconds(item: &Value, key: &str) -> f64 {
    item.get(key)
        .and_then(Value::as_f64)
        .filter(|s| s.is_finite())
        .map_or(0.0, |s| s.clamp(0.0, 1e7))
}

pub fn ms_to_rfc3339(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms)
        .single()
        .unwrap_or_else(Utc::now)
        .to_rfc3339()
}

pub fn progress_to_history(item: &Value, deleted: bool, updated_at: i64) -> Option<HistoryItem> {
    if updated_at <= 0 {
        return None;
    }
    let episode_title = text(item, "episodeTitle", 512);
    Some(HistoryItem {
        item_key: id(item, "key", 256)?,
        media_id: id(item, "mediaId", 128)?,
        media_type: id(item, "type", 32).unwrap_or_else(|| "movie".into()),
        season: number(item, "season"),
        episode: number(item, "episode"),
        name: text(item, "name", 512),
        poster: poster(item),
        episode_title: (!episode_title.is_empty()).then_some(episode_title),
        position_secs: seconds(item, "currentTime"),
        duration_secs: seconds(item, "duration"),
        watched: item
            .get("watched")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        dismissed: item
            .get("dismissed")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        deleted,
        updated_at,
    })
}

pub fn history_to_progress(h: &HistoryItem) -> Value {
    json!({
        "key": h.item_key,
        "mediaId": h.media_id,
        "type": h.media_type,
        "name": h.name,
        "poster": h.poster,
        "season": h.season,
        "episode": h.episode,
        "episodeTitle": h.episode_title,
        "currentTime": h.position_secs,
        "duration": h.duration_secs,
        "watched": h.watched,
        "dismissed": h.dismissed,
        "updatedAt": ms_to_rfc3339(h.updated_at),
    })
}

pub fn library_to_watchlist(item: &Value, deleted: bool, updated_at: i64) -> Option<WatchlistItem> {
    if updated_at <= 0 {
        return None;
    }
    let media_id = id(item, "id", 128).or_else(|| id(item, "mediaId", 128))?;
    let media_type = id(item, "type", 32).unwrap_or_else(|| "movie".into());
    Some(WatchlistItem {
        item_key: format!("{media_type}:{media_id}"),
        media_id,
        media_type,
        name: text(item, "name", 512),
        poster: poster(item),
        deleted,
        updated_at,
    })
}

pub fn watchlist_to_library(w: &WatchlistItem) -> Value {
    let at = ms_to_rfc3339(w.updated_at);
    json!({
        "id": w.media_id,
        "type": w.media_type,
        "name": if w.name.is_empty() { w.media_id.clone() } else { w.name.clone() },
        "poster": w.poster,
        "addedAt": at,
        "updatedAt": at,
    })
}

/// Local changes and removals as push requests of at most `PUSH_BATCH` items.
pub fn build_pushes(
    progress: &[Value],
    library: &[Value],
    tombstones: &[Tombstone],
) -> Vec<PushRequest> {
    let removed = |kind: &'static str| tombstones.iter().filter(move |t| t.kind == kind);
    let history: Vec<HistoryItem> = progress
        .iter()
        .filter_map(|p| progress_to_history(p, false, item_updated_ms(p)))
        .chain(removed("progress").filter_map(|t| progress_to_history(&t.data, true, t.deleted_at)))
        .collect();
    let watchlist: Vec<WatchlistItem> = library
        .iter()
        .filter_map(|l| library_to_watchlist(l, false, item_updated_ms(l)))
        .chain(removed("library").filter_map(|t| library_to_watchlist(&t.data, true, t.deleted_at)))
        .collect();

    let mut pushes: Vec<PushRequest> = history
        .chunks(PUSH_BATCH)
        .map(|chunk| PushRequest {
            history: chunk.to_vec(),
            ..PushRequest::default()
        })
        .collect();
    pushes.extend(watchlist.chunks(PUSH_BATCH).map(|chunk| PushRequest {
        watchlist: chunk.to_vec(),
        ..PushRequest::default()
    }));
    pushes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress_item() -> Value {
        json!({
            "key": "series:kitsu:42:1:3",
            "mediaId": "kitsu:42",
            "type": "series",
            "name": "Frieren",
            "poster": "https://img.example/p.jpg",
            "season": 1,
            "episode": 3,
            "episodeTitle": "Ep 3",
            "currentTime": 600.5,
            "duration": 1440.0,
            "watched": false,
            "lastStreamUrl": "https://debrid.example/secret-token/file.mkv",
            "updatedAt": "2026-12-16T10:00:00+00:00"
        })
    }

    #[test]
    fn progress_round_trips_without_stream_urls() {
        let item = progress_item();
        let h = progress_to_history(&item, false, item_updated_ms(&item)).unwrap();
        assert_eq!(h.item_key, "series:kitsu:42:1:3");
        assert_eq!((h.season, h.episode), (Some(1), Some(3)));
        assert_eq!(h.updated_at, 1_797_415_200_000);
        let json = serde_json::to_string(&h).unwrap();
        assert!(
            !json.contains("debrid"),
            "stream URLs never leave the device"
        );

        let back = history_to_progress(&h);
        assert_eq!(back["currentTime"], 600.5);
        assert_eq!(item_updated_ms(&back), h.updated_at);
    }

    #[test]
    fn invalid_values_are_cleaned_or_skipped() {
        let mut item = progress_item();
        item["poster"] = json!("file:///etc/passwd");
        item["currentTime"] = json!(-5.0);
        item["season"] = json!(-1);
        let h = progress_to_history(&item, false, 1).unwrap();
        assert!(h.poster.is_none());
        assert_eq!(h.position_secs, 0.0);
        assert!(h.season.is_none());

        item["mediaId"] = json!("");
        assert!(progress_to_history(&item, false, 1).is_none());
        assert!(progress_to_history(&progress_item(), false, 0).is_none());
    }

    #[test]
    fn library_items_and_tombstones_become_pushes() {
        let lib = json!({"id": "tt0133093", "type": "movie", "name": "The Matrix", "addedAt": "2026-01-01T00:00:00Z"});
        let w = library_to_watchlist(&lib, false, item_updated_ms(&lib)).unwrap();
        assert_eq!(w.item_key, "movie:tt0133093");
        assert_eq!(watchlist_to_library(&w)["name"], "The Matrix");

        let tomb = Tombstone {
            kind: "library".into(),
            key: "movie:tt1".into(),
            deleted_at: 5,
            data: json!({"id": "tt1", "type": "movie"}),
        };
        let progress: Vec<Value> = (0..PUSH_BATCH + 1)
            .map(|i| {
                let mut p = progress_item();
                p["key"] = json!(format!("movie:tt{i}"));
                p
            })
            .collect();
        let pushes = build_pushes(&progress, &[lib], &[tomb]);
        assert_eq!(pushes.len(), 3, "two history batches + one watchlist batch");
        assert_eq!(pushes[0].history.len(), PUSH_BATCH);
        let removed = pushes[2].watchlist.iter().find(|w| w.deleted).unwrap();
        assert_eq!(
            (removed.item_key.as_str(), removed.updated_at),
            ("movie:tt1", 5)
        );
    }
}
