//! Optional intro segment lookup via IntroDB (silent fallback when no MKV
//! intro chapter is present in the stream).

use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::Mutex;

type CacheMap = HashMap<String, Option<(f64, f64)>>;

const MAX_CACHE_ENTRIES: usize = 500;

static CACHE: OnceLock<Arc<Mutex<CacheMap>>> = OnceLock::new();
static HTTP_CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();

#[derive(Debug, Deserialize)]
struct IntroDbResponse {
    start_sec: Option<f64>,
    end_sec: Option<f64>,
}

fn cache() -> &'static Arc<Mutex<CacheMap>> {
    CACHE.get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
}

fn http_client() -> Option<&'static reqwest::Client> {
    HTTP_CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(2))
                .timeout(Duration::from_secs(3))
                .build()
                .ok()
        })
        .as_ref()
}

fn is_valid_imdb_id(id: &str) -> bool {
    let Some(digits) = id.strip_prefix("tt") else {
        return false;
    };
    (5..=12).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
}

fn parse_intro_response(body: &str) -> Option<(f64, f64)> {
    let parsed: IntroDbResponse = serde_json::from_str(body).ok()?;
    let (start, end) = (parsed.start_sec?, parsed.end_sec?);
    if !start.is_finite()
        || !end.is_finite()
        || start < 0.0
        || end <= start
        || (end - start) > 600.0
    {
        return None;
    }
    Some((start, end))
}

/// Fetches `(start_sec, end_sec)` for an IMDb episode ID (`tt...`).
/// Returns `None` silently on network error, timeout, or missing data.
pub async fn fetch_intro_segment(imdb_id: &str, season: i64, episode: i64) -> Option<(f64, f64)> {
    let id = imdb_id.trim();
    if !is_valid_imdb_id(id) || season <= 0 || episode <= 0 {
        return None;
    }
    let key = format!("{id}:{season}:{episode}");
    if let Some(hit) = cache().lock().await.get(&key).copied() {
        return hit;
    }

    let url = format!(
        "https://api.introdb.app/intro?imdb_id={}&season={season}&episode={episode}",
        id
    );
    let client = http_client()?;
    let result = match client.get(&url).send().await {
        Ok(res) if res.status().is_success() => res
            .text()
            .await
            .ok()
            .and_then(|txt| parse_intro_response(&txt)),
        _ => None,
    };
    let mut map = cache().lock().await;
    if map.len() >= MAX_CACHE_ENTRIES {
        map.clear();
    }
    map.insert(key, result);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_imdb_ids() {
        assert!(is_valid_imdb_id("tt0944947"));
        assert!(is_valid_imdb_id("tt12345"));
        assert!(!is_valid_imdb_id("tt0944947&foo=bar"));
        assert!(!is_valid_imdb_id("tt1234"));
        assert!(!is_valid_imdb_id("imdb1234567"));
    }

    #[test]
    fn parses_valid_intro_and_rejects_bad_ranges() {
        assert_eq!(
            parse_intro_response(r#"{"start_sec": 12.5, "end_sec": 95.0}"#),
            Some((12.5, 95.0))
        );
        assert_eq!(
            parse_intro_response(r#"{"start_sec": 50.0, "end_sec": 20.0}"#),
            None
        );
        assert_eq!(
            parse_intro_response(r#"{"start_sec": -1.0, "end_sec": 20.0}"#),
            None
        );
        assert_eq!(
            parse_intro_response(r#"{"start_sec": 0.0, "end_sec": 999.0}"#),
            None
        );
        assert_eq!(parse_intro_response("not json"), None);
    }
}
