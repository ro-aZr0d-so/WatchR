use crate::core::models::{
    ResolutionTier, ResolvedStream, StreamTransportKind, StremioStream, UserSettings,
};
use crate::core::stream_parser::{is_addon_error_stream, parse_stream_metadata};
use std::collections::HashMap;
use url::Url;

pub fn is_playable_http_url(raw: Option<&str>) -> bool {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Ok(parsed) = Url::parse(s) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https")
}

pub fn classify_stream_kind(stream: &StremioStream) -> StreamTransportKind {
    if is_playable_http_url(stream.url.as_deref()) {
        let url_lower = stream.url.as_deref().unwrap_or("").to_ascii_lowercase();
        if url_lower.contains(".m3u8") || url_lower.contains("format=hls") {
            return StreamTransportKind::Hls;
        }
        return StreamTransportKind::Http;
    }
    if stream
        .info_hash
        .as_deref()
        .map(str::trim)
        .is_some_and(|h| !h.is_empty())
    {
        return StreamTransportKind::P2p;
    }
    if stream
        .yt_id
        .as_deref()
        .map(str::trim)
        .is_some_and(|y| !y.is_empty())
    {
        return StreamTransportKind::Youtube;
    }
    if stream
        .external_url
        .as_deref()
        .map(str::trim)
        .is_some_and(|e| !e.is_empty())
    {
        return StreamTransportKind::External;
    }
    StreamTransportKind::Unsupported
}

pub fn score_stream_recommendation(item: &ResolvedStream, settings: &UserSettings) -> i32 {
    if is_addon_error_stream(&item.stream) {
        return -2000;
    }
    let is_playable = matches!(
        item.kind,
        StreamTransportKind::Http | StreamTransportKind::Hls
    );
    if !is_playable {
        return -1000;
    }

    let mut score = 0i32;

    // 1. Quality alignment
    let target_res = settings.preferred_quality.as_str();
    match item.parsed.resolution {
        Some(ResolutionTier::Cam) => {
            score -= if settings.exclude_cam { 250 } else { 60 };
        }
        Some(res) => {
            let label = res.label();
            if target_res.eq_ignore_ascii_case("auto") {
                score += if item.parsed.resolution_score >= 1080 {
                    30
                } else {
                    15
                };
            } else if label.eq_ignore_ascii_case(target_res) {
                score += 45;
            } else if target_res == "1080p" && res == ResolutionTier::Uhd4k {
                score += 25;
            } else if target_res == "4K" && res == ResolutionTier::Fhd1080p {
                score += 28;
            } else if res == ResolutionTier::Hd720p {
                score += 12;
            }
        }
        None => {}
    }

    // 2. Language preference
    let langs = &item.parsed.languages;
    let pref_lang = settings.default_audio_language.as_str();
    if pref_lang == "fr" || pref_lang == "auto" {
        if langs
            .iter()
            .any(|l| matches!(l.as_str(), "FR" | "TRUEFRENCH" | "VFF" | "VFQ"))
        {
            score += 85;
        } else if langs.iter().any(|l| l == "MULTI") {
            score += 75;
        } else if langs.iter().any(|l| l == "VOSTFR") {
            score += 45;
        }
    } else if pref_lang == "en" && langs.iter().any(|l| matches!(l.as_str(), "EN" | "MULTI")) {
        score += 65;
    }

    // 3. Transport & Debrid instant cache
    score += 35;
    if item.parsed.is_debrid_cached == Some(true) {
        score += 25;
    } else if item.parsed.is_torbox {
        score += 6;
    }

    // 4. Native libmpv handles all containers/codecs effortlessly
    score += 24;

    // 5. Avoid massive >45GB remux unless 4K explicitly chosen, and honor user size/HDR limits.
    if settings.exclude_hdr && !item.parsed.hdr_formats.is_empty() {
        score -= 90;
    }
    if settings.max_stream_size_gb > 0 {
        let max_bytes = (settings.max_stream_size_gb as u64).saturating_mul(1024 * 1024 * 1024);
        if item.parsed.size_bytes > max_bytes {
            score -= 120;
        }
    } else if item.parsed.size_bytes > 45 * 1024 * 1024 * 1024 && target_res != "4K" {
        score -= 12;
    }

    score
}

fn dedup_key(item: &ResolvedStream) -> Option<String> {
    if is_playable_http_url(item.stream.url.as_deref()) {
        let raw = item.stream.url.as_deref().unwrap_or("").trim();
        let normalized = Url::parse(raw)
            .map(|mut u| {
                u.set_fragment(None);
                u.to_string()
            })
            .unwrap_or_else(|_| raw.to_string());
        return Some(format!("url:{normalized}"));
    }
    if let Some(hash) = item
        .stream
        .info_hash
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
    {
        let idx = item
            .stream
            .file_idx
            .map(|i| i.to_string())
            .unwrap_or_else(|| "none".into());
        return Some(format!("p2p:{}:{idx}", hash.to_ascii_lowercase()));
    }
    None
}

pub fn deduplicate_streams(items: Vec<ResolvedStream>) -> Vec<ResolvedStream> {
    let mut by_key: HashMap<String, usize> = HashMap::new();
    let mut result: Vec<ResolvedStream> = Vec::with_capacity(items.len());

    for item in items {
        let Some(key) = dedup_key(&item) else {
            result.push(item);
            continue;
        };
        if let Some(&existing_idx) = by_key.get(&key) {
            let existing = &mut result[existing_idx];
            if existing.addon_id != item.addon_id
                && !existing
                    .mirrored_from_addons
                    .iter()
                    .any(|a| a == &item.addon_name)
            {
                existing.mirrored_from_addons.push(item.addon_name);
            }
        } else {
            by_key.insert(key, result.len());
            result.push(item);
        }
    }
    result
}

pub fn stream_priority_tier(item: &ResolvedStream) -> u8 {
    if is_addon_error_stream(&item.stream) {
        return 4;
    }
    match item.kind {
        StreamTransportKind::Http | StreamTransportKind::Hls => {
            if item.parsed.is_debrid_cached == Some(true) {
                0
            } else {
                1
            }
        }
        StreamTransportKind::P2p => 2,
        _ => 3,
    }
}

/// Builds a `magnet:?xt=urn:btih:...` URI for raw P2P Stremio streams (`infoHash` + `sources`).
#[allow(dead_code)]
pub fn build_magnet_uri(stream: &StremioStream, display_name: &str) -> Option<String> {
    let hash = stream
        .info_hash
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())?;
    let mut uri = format!("magnet:?xt=urn:btih:{hash}");
    let clean_dn = display_name.trim();
    if !clean_dn.is_empty() {
        let encoded_dn: String =
            url::form_urlencoded::byte_serialize(clean_dn.as_bytes()).collect();
        uri.push_str(&format!("&dn={encoded_dn}"));
    }
    for src in &stream.sources {
        let trimmed = src.trim();
        if let Some(tracker) = trimmed.strip_prefix("tracker:") {
            let t = tracker.trim();
            if !t.is_empty() {
                let encoded_tr: String =
                    url::form_urlencoded::byte_serialize(t.as_bytes()).collect();
                uri.push_str(&format!("&tr={encoded_tr}"));
            }
        }
    }
    Some(uri)
}

pub fn build_and_rank_streams(
    raw_entries: Vec<(String, String, StremioStream)>,
    settings: &UserSettings,
) -> Vec<ResolvedStream> {
    let mut addon_order: HashMap<String, usize> = HashMap::new();
    for (addon_id, _, _) in &raw_entries {
        let next_idx = addon_order.len();
        addon_order.entry(addon_id.clone()).or_insert(next_idx);
    }

    let items: Vec<ResolvedStream> = raw_entries
        .into_iter()
        .map(|(addon_id, addon_name, stream)| {
            let kind = classify_stream_kind(&stream);
            let parsed = parse_stream_metadata(&stream, Some(&addon_name));
            ResolvedStream {
                addon_id,
                addon_name,
                mirrored_from_addons: Vec::new(),
                kind,
                stream,
                parsed,
                recommendation_score: 0,
                is_recommended: false,
            }
        })
        .collect();

    let mut deduped = deduplicate_streams(items);
    let mut best_score = i32::MIN;
    let mut best_idx: Option<usize> = None;

    for (idx, item) in deduped.iter_mut().enumerate() {
        let score = score_stream_recommendation(item, settings);
        item.recommendation_score = score;
        if score > best_score && score > 0 {
            best_score = score;
            best_idx = Some(idx);
        }
    }

    if let Some(idx) = best_idx {
        deduped[idx].is_recommended = true;
    }

    if settings.respect_addon_order {
        deduped.sort_by(|a, b| {
            let a_err = is_addon_error_stream(&a.stream);
            let b_err = is_addon_error_stream(&b.stream);
            let a_ord = addon_order.get(&a.addon_id).copied().unwrap_or(usize::MAX);
            let b_ord = addon_order.get(&b.addon_id).copied().unwrap_or(usize::MAX);
            a_err
                .cmp(&b_err)
                .then_with(|| a_ord.cmp(&b_ord))
                .then_with(|| stream_priority_tier(a).cmp(&stream_priority_tier(b)))
                .then_with(|| b.recommendation_score.cmp(&a.recommendation_score))
        });
    } else {
        deduped.sort_by(|a, b| {
            stream_priority_tier(a)
                .cmp(&stream_priority_tier(b))
                .then_with(|| b.recommendation_score.cmp(&a.recommendation_score))
        });
    }

    deduped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_cached_torbox_french_stream_first() {
        let settings = UserSettings::default();
        let raw = vec![
            (
                "addon1".into(),
                "Torrentio".into(),
                StremioStream {
                    name: Some("1080p".into()),
                    title: Some("Movie.2024.1080p.ENGLISH\n👤 80".into()),
                    url: Some("https://example.com/en.mkv".into()),
                    ..Default::default()
                },
            ),
            (
                "addon1".into(),
                "Torrentio".into(),
                StremioStream {
                    name: Some("[TB+] 4K".into()),
                    title: Some("Movie.2024.2160p.FRENCH.x265\n👤 40".into()),
                    url: Some("https://cdn.torbox.app/fr4k.mkv".into()),
                    ..Default::default()
                },
            ),
        ];
        let ranked = build_and_rank_streams(raw, &settings);
        assert_eq!(ranked.len(), 2);
        assert!(ranked[0].is_recommended);
        assert!(ranked[0].parsed.languages.contains(&"FR".to_string()));
    }

    #[test]
    fn deserializes_stremio_stream_with_sources_nulls_and_proxy_headers() {
        let json_str = r#"{
            "name": "[RD+] AIOStreams",
            "title": "Dune 2024",
            "description": "2160p WEB-DL MULTI x265\n💾 12.5 GB",
            "url": "https://aiostreams.example/resolve/abc",
            "sources": ["tracker:udp://tracker.opentrackr.org:1337/announce", "dht:abc"],
            "subtitles": null,
            "behaviorHints": {
                "notWebReady": true,
                "filename": "Dune.2024.2160p.mkv",
                "proxyHeaders": {
                    "request": {
                        "User-Agent": "CustomUA/1.0",
                        "Referer": "https://example.com/"
                    }
                }
            }
        }"#;
        let stream: StremioStream = serde_json::from_str(json_str).unwrap();
        assert_eq!(stream.sources.len(), 2);
        assert!(stream.subtitles.is_empty());
        let hints = stream.behavior_hints.as_ref().unwrap();
        assert_eq!(hints.not_web_ready, Some(true));
        assert_eq!(hints.filename.as_deref(), Some("Dune.2024.2160p.mkv"));
        assert_eq!(
            hints
                .proxy_headers
                .as_ref()
                .unwrap()
                .request
                .get("Referer")
                .map(String::as_str),
            Some("https://example.com/")
        );

        let parsed = parse_stream_metadata(&stream, Some("AIOStreams"));
        assert_eq!(parsed.is_debrid_cached, Some(true));
        assert_eq!(parsed.debrid_label.as_deref(), Some("⚡ RD+"));
        assert!(parsed.not_web_ready);
        assert_eq!(parsed.filename.as_deref(), Some("Dune.2024.2160p.mkv"));
        assert_eq!(parsed.resolution, Some(ResolutionTier::Uhd4k));
        assert!(parsed.languages.contains(&"MULTI".to_string()));
    }

    #[test]
    fn builds_magnet_uri_from_info_hash_and_trackers() {
        let stream = StremioStream {
            info_hash: Some("deadbeef1234567890".into()),
            file_idx: Some(1),
            sources: vec![
                "tracker:udp://tracker.opentrackr.org:1337/announce".into(),
                "dht:deadbeef1234567890".into(),
            ],
            ..Default::default()
        };
        let magnet = build_magnet_uri(&stream, "Dune Part Two").unwrap();
        assert!(magnet.starts_with("magnet:?xt=urn:btih:deadbeef1234567890"));
        assert!(magnet.contains("&dn=Dune+Part+Two"));
        assert!(magnet.contains("&tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337%2Fannounce"));
        assert!(!magnet.contains("dht%3A"));
    }

    #[test]
    fn respects_addon_order_setting_across_addons() {
        let raw = vec![
            (
                "addon1".into(),
                "AddonOne".into(),
                StremioStream {
                    name: Some("TB error".into()),
                    title: Some("invalid api key".into()),
                    url: Some("https://addon1.example/err.mkv".into()),
                    ..Default::default()
                },
            ),
            (
                "addon1".into(),
                "AddonOne".into(),
                StremioStream {
                    name: Some("1080p".into()),
                    title: Some("Movie.2024.1080p.FRENCH".into()),
                    url: Some("https://addon1.example/1080.mkv".into()),
                    ..Default::default()
                },
            ),
            (
                "addon2".into(),
                "AddonTwo".into(),
                StremioStream {
                    name: Some("[TB+] 4K".into()),
                    title: Some("Movie.2024.2160p.FRENCH".into()),
                    url: Some("https://cdn.torbox.app/4k.mkv".into()),
                    ..Default::default()
                },
            ),
        ];

        let ordered_settings = UserSettings {
            respect_addon_order: true,
            ..UserSettings::default()
        };
        let ordered = build_and_rank_streams(raw.clone(), &ordered_settings);
        assert_eq!(ordered.len(), 3);
        assert_eq!(ordered[0].addon_id, "addon1");
        assert_eq!(ordered[1].addon_id, "addon2");
        assert_eq!(ordered[2].addon_id, "addon1");
        assert!(is_addon_error_stream(&ordered[2].stream));

        let global_settings = UserSettings {
            respect_addon_order: false,
            ..UserSettings::default()
        };
        let global = build_and_rank_streams(raw, &global_settings);
        assert_eq!(global[0].addon_id, "addon2");
        assert_eq!(global[1].addon_id, "addon1");
    }

    #[test]
    fn scoring_applies_cam_hdr_and_max_size_preferences() {
        let base_item =
            |res: Option<ResolutionTier>, hdr: Vec<&str>, size_gb: u64| ResolvedStream {
                addon_id: "a".into(),
                addon_name: "A".into(),
                mirrored_from_addons: Vec::new(),
                kind: StreamTransportKind::Http,
                stream: StremioStream::default(),
                parsed: crate::core::models::ParsedStreamMetadata {
                    resolution: res,
                    resolution_score: if res == Some(ResolutionTier::Fhd1080p) {
                        1080
                    } else {
                        0
                    },
                    hdr_formats: hdr.into_iter().map(String::from).collect(),
                    size_bytes: size_gb * 1024 * 1024 * 1024,
                    ..Default::default()
                },
                recommendation_score: 0,
                is_recommended: false,
            };

        let cam = base_item(Some(ResolutionTier::Cam), vec![], 1);
        let s_cam_allowed = UserSettings {
            exclude_cam: false,
            ..UserSettings::default()
        };
        let s_cam_excluded = UserSettings {
            exclude_cam: true,
            ..UserSettings::default()
        };
        assert_eq!(
            score_stream_recommendation(&cam, &s_cam_allowed)
                - score_stream_recommendation(&cam, &s_cam_excluded),
            190
        );

        let hdr = base_item(Some(ResolutionTier::Uhd4k), vec!["HDR10", "DV"], 12);
        let s_no_hdr = UserSettings {
            exclude_hdr: true,
            ..UserSettings::default()
        };
        assert_eq!(
            score_stream_recommendation(&hdr, &UserSettings::default())
                - score_stream_recommendation(&hdr, &s_no_hdr),
            90
        );

        let big = base_item(Some(ResolutionTier::Uhd4k), vec![], 25);
        let s_max10 = UserSettings {
            max_stream_size_gb: 10,
            ..UserSettings::default()
        };
        assert_eq!(
            score_stream_recommendation(&big, &UserSettings::default())
                - score_stream_recommendation(&big, &s_max10),
            120
        );
    }
}
