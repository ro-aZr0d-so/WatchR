use crate::core::models::{
    CatalogMeta, MetaDetail, ResolvedStream, StremioStream, SubtitleItem, UserSettings,
};
use crate::core::store::{
    build_stremio_resource_url, normalize_and_validate_manifest, normalize_stremio_manifest_url,
    scrub_secrets_from_text, LocalInstalledAddon,
};
use crate::core::stream_intel::build_and_rank_streams;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio::task::JoinSet;

const CATALOG_TTL: Duration = Duration::from_secs(300);
const STREAM_TTL: Duration = Duration::from_secs(90);

pub struct StremioClient {
    http: reqwest::Client,
    stream_http: reqwest::Client,
    cache: Mutex<HashMap<String, (Instant, Duration, Value)>>,
}

impl StremioClient {
    pub fn new() -> Arc<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/131.0.0.0")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let stream_http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/131.0.0.0")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Arc::new(Self {
            http,
            stream_http,
            cache: Mutex::new(HashMap::new()),
        })
    }

    pub async fn fetch_manifest(&self, raw_url: &str) -> Result<(String, String, Value), String> {
        let (manifest_url, base_url) = normalize_stremio_manifest_url(raw_url)?;
        let res = self
            .http
            .get(&manifest_url)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| scrub_secrets_from_text(&format!("Erreur réseau : {e}"), &manifest_url))?;

        if !res.status().is_success() {
            return Err(format!(
                "L'addon a répondu HTTP {}",
                res.status().as_u16()
            ));
        }

        let raw_json: Value = res
            .json()
            .await
            .map_err(|e| format!("JSON manifest invalide : {e}"))?;
        let normalized = normalize_and_validate_manifest(raw_json)?;
        Ok((manifest_url, base_url, normalized))
    }

    async fn fetch_json_cached(
        &self,
        url: &str,
        ttl: Duration,
        is_stream: bool,
    ) -> Result<Value, String> {
        {
            let mut guard = self.cache.lock().await;
            if let Some((fetched_at, item_ttl, val)) = guard.get(url) {
                if fetched_at.elapsed() < *item_ttl {
                    return Ok(val.clone());
                }
                guard.remove(url);
            }
        }

        let client = if is_stream {
            &self.stream_http
        } else {
            &self.http
        };
        let res = client
            .get(url)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| scrub_secrets_from_text(&format!("Erreur réseau : {e}"), url))?;

        if !res.status().is_success() {
            return Err(format!("HTTP {}", res.status().as_u16()));
        }

        let val: Value = res
            .json()
            .await
            .map_err(|e| format!("JSON Stremio invalide : {e}"))?;

        let mut guard = self.cache.lock().await;
        if guard.len() > 250 {
            guard.clear();
        }
        guard.insert(url.to_string(), (Instant::now(), ttl, val.clone()));
        Ok(val)
    }

    pub async fn fetch_catalog(
        &self,
        addon: &LocalInstalledAddon,
        media_type: &str,
        catalog_id: &str,
        extra: Option<&Value>,
    ) -> Result<Vec<CatalogMeta>, String> {
        let extra_str = extra.map(|v| v.to_string());
        let url = build_stremio_resource_url(
            &addon.base_url,
            "catalog",
            media_type,
            catalog_id,
            extra_str.as_deref(),
        );
        let json = self.fetch_json_cached(&url, CATALOG_TTL, false).await?;
        let metas_val = json
            .get("metas")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        let metas: Vec<CatalogMeta> = serde_json::from_value(metas_val)
            .map_err(|e| format!("Catalogue invalide : {e}"))?;
        Ok(metas)
    }

    pub async fn search_all_addons(
        &self,
        addons: &[LocalInstalledAddon],
        query: &str,
        type_filter: Option<&str>,
    ) -> Vec<CatalogMeta> {
        let q = query.trim();
        if q.is_empty() {
            return Vec::new();
        }
        let extra = serde_json::json!({ "search": q });
        let mut join_set = JoinSet::new();

        for addon in addons.iter().filter(|a| a.enabled) {
            let Some(catalogs) = addon.manifest.get("catalogs").and_then(|v| v.as_array()) else {
                continue;
            };
            for cat in catalogs {
                let ctype = cat.get("type").and_then(|v| v.as_str()).unwrap_or("");
                let cid = cat.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if ctype.is_empty() || cid.is_empty() {
                    continue;
                }
                if let Some(tf) = type_filter {
                    if tf != "all" && ctype != tf {
                        continue;
                    }
                }
                if !catalog_supports_extra(cat, "search") {
                    continue;
                }
                let extra_str = extra.to_string();
                let url = build_stremio_resource_url(
                    &addon.base_url,
                    "catalog",
                    ctype,
                    cid,
                    Some(&extra_str),
                );
                let http = self.http.clone();
                join_set.spawn(async move {
                    let Ok(res) = http.get(&url).header("Accept", "application/json").send().await
                    else {
                        return Vec::new();
                    };
                    if !res.status().is_success() {
                        return Vec::new();
                    }
                    let Ok(val) = res.json::<Value>().await else {
                        return Vec::new();
                    };
                    let metas_val = val
                        .get("metas")
                        .cloned()
                        .unwrap_or_else(|| Value::Array(Vec::new()));
                    serde_json::from_value::<Vec<CatalogMeta>>(metas_val).unwrap_or_default()
                });
            }
        }

        let mut out = Vec::new();
        let mut seen = HashSet::new();
        while let Some(res) = join_set.join_next().await {
            if let Ok(items) = res {
                for item in items {
                    let key = format!("{}:{}", item.media_type, item.id);
                    if seen.insert(key) {
                        out.push(item);
                    }
                }
            }
        }
        out
    }

    pub async fn fetch_meta(
        &self,
        addons: &[LocalInstalledAddon],
        media_type: &str,
        media_id: &str,
    ) -> Result<MetaDetail, String> {
        let mut candidates: Vec<&LocalInstalledAddon> = addons
            .iter()
            .filter(|a| a.enabled && addon_supports_resource(a, "meta", media_type, media_id))
            .collect();
        if candidates.is_empty() {
            candidates = addons.iter().filter(|a| a.enabled).collect();
        }

        for addon in candidates {
            let url = build_stremio_resource_url(&addon.base_url, "meta", media_type, media_id, None);
            if let Ok(json) = self.fetch_json_cached(&url, CATALOG_TTL, false).await {
                if let Some(meta_val) = json.get("meta").filter(|v| v.is_object()) {
                    if let Ok(meta) = serde_json::from_value::<MetaDetail>(meta_val.clone()) {
                        return Ok(meta);
                    }
                }
            }
        }
        Err("Métadonnées introuvables auprès des addons actifs.".into())
    }

    pub async fn fetch_streams(
        &self,
        addons: &[LocalInstalledAddon],
        media_type: &str,
        video_id: &str,
        settings: &UserSettings,
    ) -> Vec<ResolvedStream> {
        let mut join_set = JoinSet::new();
        for addon in addons.iter().filter(|a| a.enabled) {
            if !addon_supports_resource(addon, "stream", media_type, video_id) {
                continue;
            }
            let addon_id = addon.id.clone();
            let addon_name = addon
                .manifest
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(&addon.id)
                .to_string();
            let url =
                build_stremio_resource_url(&addon.base_url, "stream", media_type, video_id, None);
            let client = self.stream_http.clone();
            join_set.spawn(async move {
                let Ok(res) = client
                    .get(&url)
                    .header("Accept", "application/json")
                    .send()
                    .await
                else {
                    return Vec::new();
                };
                if !res.status().is_success() {
                    return Vec::new();
                }
                let Ok(val) = res.json::<Value>().await else {
                    return Vec::new();
                };
                let streams_val = val
                    .get("streams")
                    .cloned()
                    .unwrap_or_else(|| Value::Array(Vec::new()));
                let streams =
                    serde_json::from_value::<Vec<StremioStream>>(streams_val).unwrap_or_default();
                streams
                    .into_iter()
                    .map(|s| (addon_id.clone(), addon_name.clone(), s))
                    .collect::<Vec<_>>()
            });
        }

        let mut raw_entries = Vec::new();
        while let Some(res) = join_set.join_next().await {
            if let Ok(batch) = res {
                raw_entries.extend(batch);
            }
        }

        build_and_rank_streams(raw_entries, settings)
    }

    pub async fn fetch_subtitles(
        &self,
        addons: &[LocalInstalledAddon],
        media_type: &str,
        video_id: &str,
    ) -> Vec<SubtitleItem> {
        let mut join_set = JoinSet::new();
        for addon in addons.iter().filter(|a| a.enabled) {
            if !addon_supports_resource(addon, "subtitles", media_type, video_id) {
                continue;
            }
            let url = build_stremio_resource_url(
                &addon.base_url,
                "subtitles",
                media_type,
                video_id,
                None,
            );
            let client = self.http.clone();
            join_set.spawn(async move {
                let Ok(res) = client
                    .get(&url)
                    .header("Accept", "application/json")
                    .send()
                    .await
                else {
                    return Vec::new();
                };
                if !res.status().is_success() {
                    return Vec::new();
                }
                let Ok(val) = res.json::<Value>().await else {
                    return Vec::new();
                };
                let subs_val = val
                    .get("subtitles")
                    .cloned()
                    .unwrap_or_else(|| Value::Array(Vec::new()));
                serde_json::from_value::<Vec<SubtitleItem>>(subs_val).unwrap_or_default()
            });
        }

        let mut out = Vec::new();
        let mut seen = HashSet::new();
        while let Some(res) = join_set.join_next().await {
            if let Ok(subs) = res {
                for sub in subs {
                    if !sub.url.trim().is_empty() && seen.insert(sub.url.clone()) {
                        out.push(sub);
                    }
                }
            }
        }
        out
    }

    #[allow(dead_code)]
    pub async fn clear_cache(&self) {
        self.cache.lock().await.clear();
    }

    #[allow(dead_code)]
    pub fn stream_ttl() -> Duration {
        STREAM_TTL
    }
}

pub fn catalog_supports_extra(cat: &Value, extra_name: &str) -> bool {
    if let Some(extras) = cat.get("extra").and_then(|v| v.as_array()) {
        if extras
            .iter()
            .any(|e| e.get("name").and_then(|n| n.as_str()) == Some(extra_name))
        {
            return true;
        }
    }
    if let Some(supported) = cat.get("extraSupported").and_then(|v| v.as_array()) {
        if supported.iter().any(|v| v.as_str() == Some(extra_name)) {
            return true;
        }
    }
    false
}

pub fn addon_supports_resource(
    addon: &LocalInstalledAddon,
    resource_name: &str,
    media_type: &str,
    media_id: &str,
) -> bool {
    let manifest = &addon.manifest;
    let Some(resources) = manifest.get("resources").and_then(|v| v.as_array()) else {
        return false;
    };

    let root_types: Vec<&str> = manifest
        .get("types")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    let root_prefixes: Vec<&str> = manifest
        .get("idPrefixes")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();

    for res in resources {
        if let Some(s) = res.as_str() {
            if s == resource_name {
                let type_ok = root_types.is_empty() || root_types.contains(&media_type);
                let prefix_ok =
                    root_prefixes.is_empty() || root_prefixes.iter().any(|p| media_id.starts_with(p));
                if type_ok && prefix_ok {
                    return true;
                }
            }
        } else if let Some(obj) = res.as_object() {
            if obj.get("name").and_then(|v| v.as_str()) != Some(resource_name) {
                continue;
            }
            let types: Vec<&str> = obj
                .get("types")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
                .unwrap_or_else(|| root_types.clone());
            let prefixes: Vec<&str> = obj
                .get("idPrefixes")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
                .unwrap_or_else(|| root_prefixes.clone());

            let type_ok = types.is_empty() || types.contains(&media_type);
            let prefix_ok =
                prefixes.is_empty() || prefixes.iter().any(|p| media_id.starts_with(p));
            if type_ok && prefix_ok {
                return true;
            }
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_matching_respects_types_and_id_prefixes() {
        let addon = LocalInstalledAddon {
            id: "test.addon".into(),
            manifest_url: "https://example.com/manifest.json".into(),
            base_url: "https://example.com".into(),
            manifest: serde_json::json!({
                "id": "test.addon",
                "name": "Test",
                "types": ["movie", "series"],
                "idPrefixes": ["tt"],
                "resources": [
                    { "name": "stream", "types": ["movie"], "idPrefixes": ["tt"] }
                ]
            }),
            enabled: true,
            sort_order: 0,
            is_default: false,
            scope: "personal".into(),
            has_secret_config: None,
            masked_label: None,
            urls_masked: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        assert!(addon_supports_resource(&addon, "stream", "movie", "tt0133093"));
        assert!(!addon_supports_resource(&addon, "stream", "series", "tt0944947:1:1"));
        assert!(!addon_supports_resource(&addon, "stream", "movie", "kitsu:123"));
    }
}
