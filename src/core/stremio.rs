use crate::core::models::{
    CatalogMeta, MetaDetail, ResolvedStream, StreamFetchReport, StremioStream, SubtitleItem,
    UserSettings,
};
use crate::core::store::{
    build_stremio_resource_url, normalize_and_validate_manifest, normalize_stremio_manifest_url,
    scrub_secrets_from_text, LocalInstalledAddon,
};
use crate::core::stream_intel::build_and_rank_streams;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::StatusCode;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio::task::JoinSet;
use url::Url;

const CATALOG_TTL: Duration = Duration::from_secs(300);
const STREAM_TTL: Duration = Duration::from_secs(90);
const MAX_REDIRECT_HOPS: usize = 10;
const BROWSER_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/131.0.0.0";

#[derive(Debug, Clone)]
pub struct ResolvedPlayableUrl {
    pub url: String,
    pub headers: HashMap<String, String>,
    pub redirect_hops: usize,
}

pub struct StremioClient {
    http: reqwest::Client,
    stream_http: reqwest::Client,
    resolve_http: reqwest::Client,
    cache: Mutex<HashMap<String, (Instant, Duration, Value)>>,
}

impl StremioClient {
    pub fn new() -> Arc<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(15))
            .redirect(Policy::limited(MAX_REDIRECT_HOPS))
            .user_agent(BROWSER_UA)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let stream_http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .redirect(Policy::limited(MAX_REDIRECT_HOPS))
            .user_agent(BROWSER_UA)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let resolve_http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .redirect(Policy::none())
            .user_agent(BROWSER_UA)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Arc::new(Self {
            http,
            stream_http,
            resolve_http,
            cache: Mutex::new(HashMap::new()),
        })
    }

    pub async fn fetch_manifest(&self, raw_url: &str) -> Result<(String, String, Value), String> {
        let (manifest_url, base_url) = normalize_stremio_manifest_url(raw_url)?;
        tracing::debug!(
            target: "watchr::stremio",
            url = %scrub_secrets_from_text(&manifest_url, &manifest_url),
            "Chargement du manifest addon"
        );
        let res = self
            .http
            .get(&manifest_url)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| scrub_secrets_from_text(&format!("Erreur réseau : {e}"), &manifest_url))?;

        if !res.status().is_success() {
            let code = res.status().as_u16();
            tracing::warn!(target: "watchr::stremio", status = code, "Échec chargement manifest");
            return Err(format!("L'addon a répondu HTTP {code}"));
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
        self.fetch_streams_detailed(addons, media_type, video_id, settings)
            .await
            .streams
    }

    /// Queries every enabled stream addon in parallel, preserves addon order, parses
    /// individual `Stream` entries tolerantly, and reports per-addon errors cleanly.
    pub async fn fetch_streams_detailed(
        &self,
        addons: &[LocalInstalledAddon],
        media_type: &str,
        video_id: &str,
        settings: &UserSettings,
    ) -> StreamFetchReport {
        let mut join_set = JoinSet::new();
        let mut addon_errors = Vec::new();
        let mut addons_queried = 0usize;

        for (order_idx, addon) in addons.iter().filter(|a| a.enabled).enumerate() {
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

            if addon.base_url.trim().is_empty() {
                tracing::warn!(
                    target: "watchr::stremio",
                    addon = %addon_name,
                    "Addon ignoré pour /stream : base_url vide"
                );
                addon_errors.push(format!("{addon_name} : URL de base vide"));
                continue;
            }

            addons_queried += 1;
            let url =
                build_stremio_resource_url(&addon.base_url, "stream", media_type, video_id, None);
            let client = self.stream_http.clone();
            tracing::debug!(
                target: "watchr::stremio",
                addon = %addon_name,
                media_type,
                video_id,
                url = %scrub_secrets_from_text(&url, &url),
                "Requête /stream envoyée"
            );

            join_set.spawn(async move {
                let res = match client
                    .get(&url)
                    .header("Accept", "application/json")
                    .send()
                    .await
                {
                    Ok(r) => r,
                    Err(e) => {
                        let msg = if e.is_timeout() {
                            "délai dépassé (timeout)".to_string()
                        } else if e.is_connect() {
                            "serveur injoignable (hors ligne)".to_string()
                        } else {
                            scrub_secrets_from_text(&e.to_string(), &url)
                        };
                        tracing::warn!(target: "watchr::stremio", addon = %addon_name, error = %msg, "Échec requête /stream");
                        return (order_idx, addon_id, addon_name, Err(msg));
                    }
                };

                let status = res.status();
                if !status.is_success() {
                    let code = status.as_u16();
                    let msg = match code {
                        401 | 403 => format!("HTTP {code} (accès refusé / clé invalide)"),
                        502..=504 => format!("HTTP {code} (serveur addon indisponible)"),
                        _ => format!("HTTP {code}"),
                    };
                    tracing::warn!(target: "watchr::stremio", addon = %addon_name, status = code, "Réponse /stream non 2xx");
                    return (order_idx, addon_id, addon_name, Err(msg));
                }

                let val: Value = match res.json().await {
                    Ok(v) => v,
                    Err(e) => {
                        let msg = format!("JSON invalide ({e})");
                        tracing::warn!(target: "watchr::stremio", addon = %addon_name, error = %msg, "JSON /stream illisible");
                        return (order_idx, addon_id, addon_name, Err(msg));
                    }
                };

                let streams = parse_stream_array(&val, &addon_name);
                tracing::info!(
                    target: "watchr::stremio",
                    addon = %addon_name,
                    count = streams.len(),
                    "Flux reçus depuis l'addon"
                );
                (order_idx, addon_id, addon_name, Ok(streams))
            });
        }

        let mut batches: Vec<(usize, String, String, Vec<StremioStream>)> = Vec::new();
        let mut empty_addons: Vec<String> = Vec::new();
        while let Some(res) = join_set.join_next().await {
            match res {
                Ok((idx, addon_id, addon_name, Ok(streams))) => {
                    if streams.is_empty() {
                        empty_addons.push(addon_name.clone());
                    }
                    batches.push((idx, addon_id, addon_name, streams));
                }
                Ok((_, _, addon_name, Err(err))) => {
                    addon_errors.push(format!("{addon_name} : {err}"));
                }
                Err(e) => {
                    tracing::warn!(target: "watchr::stremio", error = %e, "Tâche /stream interrompue");
                }
            }
        }

        batches.sort_by_key(|(idx, _, _, _)| *idx);
        let mut raw_entries = Vec::new();
        for (_, addon_id, addon_name, streams) in batches {
            for s in streams {
                raw_entries.push((addon_id.clone(), addon_name.clone(), s));
            }
        }

        let ranked = build_and_rank_streams(raw_entries, settings);
        if ranked.is_empty() && addon_errors.is_empty() && !empty_addons.is_empty() {
            addon_errors.push(format!(
                "0 source retournée par {} — vérifiez la configuration de vos addons.",
                empty_addons.join(", ")
            ));
        }
        StreamFetchReport {
            streams: ranked,
            addon_errors,
            addons_queried,
        }
    }

    /// Follows HTTP 301/302/303/307/308 redirects (TorBox, AIOStreams, CDNs), preserves
    /// `behaviorHints.proxyHeaders`, probes reachability, and surfaces exact HTTP error codes.
    pub async fn resolve_playable_url(
        &self,
        raw_url: &str,
        headers: Option<&HashMap<String, String>>,
    ) -> Result<ResolvedPlayableUrl, String> {
        let mut current = Url::parse(raw_url.trim())
            .map_err(|_| "URL de flux invalide.".to_string())?;
        if !matches!(current.scheme(), "http" | "https") {
            return Err(format!("Protocole de flux non supporté : {}", current.scheme()));
        }

        let mut forward_headers = sanitize_proxy_headers(headers);
        tracing::debug!(
            target: "watchr::resolve",
            host = %current.host_str().unwrap_or("?"),
            header_count = forward_headers.len(),
            "Résolution du flux HTTP"
        );

        for hop in 0..=MAX_REDIRECT_HOPS {
            let mut req = self.resolve_http.get(current.as_str());
            let mut header_map = HeaderMap::new();
            let mut has_ua = false;
            for (k, v) in &forward_headers {
                if k.eq_ignore_ascii_case("user-agent") {
                    has_ua = true;
                }
                if let (Ok(name), Ok(val)) = (
                    HeaderName::from_bytes(k.as_bytes()),
                    HeaderValue::from_str(v),
                ) {
                    header_map.insert(name, val);
                }
            }
            if !has_ua {
                if let Ok(val) = HeaderValue::from_str(BROWSER_UA) {
                    header_map.insert(reqwest::header::USER_AGENT, val);
                }
            }
            header_map.insert(reqwest::header::RANGE, HeaderValue::from_static("bytes=0-0"));
            req = req.headers(header_map);

            let res = req.send().await.map_err(|e| {
                let msg = if e.is_timeout() {
                    "Délai dépassé lors de la connexion au flux (timeout). Essayez une autre source."
                        .to_string()
                } else {
                    scrub_secrets_from_text(
                        &format!("Erreur réseau lors de l'ouverture du flux : {e}"),
                        current.as_str(),
                    )
                };
                tracing::warn!(target: "watchr::resolve", hop, error = %msg, "Échec connexion flux");
                msg
            })?;

            let status = res.status();
            if is_redirect_status(status) {
                let Some(loc) = res.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()) else {
                    tracing::warn!(target: "watchr::resolve", status = status.as_u16(), "Redirection sans en-tête Location");
                    return Ok(ResolvedPlayableUrl {
                        url: current.to_string(),
                        headers: forward_headers,
                        redirect_hops: hop,
                    });
                };
                if hop == MAX_REDIRECT_HOPS {
                    return Err(format!(
                        "Trop de redirections HTTP (>{MAX_REDIRECT_HOPS}). Essayez une autre source."
                    ));
                }
                let next = current
                    .join(loc.trim())
                    .map_err(|_| "URL de redirection invalide retournée par l'addon.".to_string())?;
                if !matches!(next.scheme(), "http" | "https") {
                    return Err(format!("Redirection vers un protocole non supporté : {}", next.scheme()));
                }
                if next.origin() != current.origin() {
                    strip_sensitive_cross_origin_headers(&mut forward_headers);
                }
                tracing::debug!(
                    target: "watchr::resolve",
                    hop = hop + 1,
                    status = status.as_u16(),
                    next_host = %next.host_str().unwrap_or("?"),
                    "Redirection flux suivie"
                );
                current = next;
                continue;
            }

            if status.is_success() {
                let content_type = res
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if content_type.contains("application/json") {
                    if let Ok(bytes) = res.bytes().await {
                        if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
                            if let Some(err_txt) = extract_json_error_message(&val) {
                                tracing::warn!(
                                    target: "watchr::resolve",
                                    error = %err_txt,
                                    "Le résolveur JSON a renvoyé une erreur"
                                );
                                return Err(format!("Erreur source : {err_txt}"));
                            }
                        }
                    }
                }
                tracing::info!(
                    target: "watchr::resolve",
                    host = %current.host_str().unwrap_or("?"),
                    status = status.as_u16(),
                    redirect_hops = hop,
                    "Flux prêt pour libmpv"
                );
                return Ok(ResolvedPlayableUrl {
                    url: current.to_string(),
                    headers: forward_headers,
                    redirect_hops: hop,
                });
            }

            // Some servers refuse byte-range probes (405/416/501) while allowing regular GET by libmpv.
            if matches!(
                status,
                StatusCode::METHOD_NOT_ALLOWED
                    | StatusCode::RANGE_NOT_SATISFIABLE
                    | StatusCode::NOT_IMPLEMENTED
            ) {
                tracing::debug!(
                    target: "watchr::resolve",
                    status = status.as_u16(),
                    redirect_hops = hop,
                    "Range non supporté sur le probe, passage direct à libmpv"
                );
                return Ok(ResolvedPlayableUrl {
                    url: current.to_string(),
                    headers: forward_headers,
                    redirect_hops: hop,
                });
            }

            let err = format_http_stream_error(status);
            tracing::warn!(
                target: "watchr::resolve",
                host = %current.host_str().unwrap_or("?"),
                status = status.as_u16(),
                "Flux rejeté par le serveur"
            );
            return Err(err);
        }

        Err("Trop de redirections lors de la résolution du flux.".into())
    }

    /// Routes raw P2P torrent streams (`infoHash` + `fileIdx` + `sources`) to a local
    /// Stremio/torrent streaming server (`WATCHR_TORRENT_SERVER` or `127.0.0.1:11470`) if active,
    /// otherwise returns an explicit actionable error.
    pub async fn resolve_p2p_stream(
        &self,
        info_hash: &str,
        file_idx: Option<i64>,
        sources: &[String],
    ) -> Result<String, String> {
        let hash = info_hash.trim();
        if hash.is_empty() {
            return Err("Torrent P2P invalide : infoHash manquant.".into());
        }
        let server = std::env::var("WATCHR_TORRENT_SERVER")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "http://127.0.0.1:11470".into());
        let base = server.trim_end_matches('/');

        let probe_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(350))
            .timeout(Duration::from_millis(450))
            .build()
            .unwrap_or_else(|_| self.http.clone());

        for probe_path in ["stats.json", "settings"] {
            let probe_url = format!("{base}/{probe_path}");
            if let Ok(res) = probe_client.get(&probe_url).send().await {
                if res.status().is_success() {
                    let idx = file_idx.unwrap_or(0).max(0);
                    let stream_url = format!("{base}/{hash}/{idx}");
                    tracing::info!(
                        target: "watchr::resolve",
                        server = %base,
                        file_idx = idx,
                        "Torrent P2P routé vers serveur local"
                    );
                    return Ok(stream_url);
                }
            }
        }

        let short_hash: String = hash.chars().take(8).collect();
        let tracker_count = sources
            .iter()
            .filter(|s| s.trim_start().starts_with("tracker:"))
            .count();
        tracing::warn!(
            target: "watchr::resolve",
            info_hash = %short_hash,
            trackers = tracker_count,
            "Torrent P2P non débridé sans serveur torrent local"
        );
        Err(format!(
            "Torrent P2P non débridé ({short_hash}…, {tracker_count} tracker(s)) : aucun serveur torrent local (127.0.0.1:11470 / WATCHR_TORRENT_SERVER) actif. Choisissez une source HTTP/débridée (TorBox, AIOStreams) ou configurez un débrideur."
        ))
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

fn parse_stream_array(root: &Value, addon_name: &str) -> Vec<StremioStream> {
    let Some(arr) = root.get("streams").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        match serde_json::from_value::<StremioStream>(item.clone()) {
            Ok(stream) => out.push(stream),
            Err(err) => {
                tracing::warn!(
                    target: "watchr::stremio",
                    addon = %addon_name,
                    index = idx,
                    error = %err,
                    "Objet Stream malformé ignoré"
                );
            }
        }
    }
    out
}

fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

fn sanitize_proxy_headers(headers: Option<&HashMap<String, String>>) -> HashMap<String, String> {
    let mut clean = HashMap::new();
    if let Some(map) = headers {
        for (k, v) in map {
            let key = k.trim();
            let val = v.replace(['\r', '\n'], " ").trim().to_string();
            if key.is_empty() || val.is_empty() {
                continue;
            }
            let lower = key.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "host" | "content-length" | "transfer-encoding" | "connection" | "range"
            ) {
                continue;
            }
            clean.insert(key.to_string(), val);
        }
    }
    clean
}

fn strip_sensitive_cross_origin_headers(headers: &mut HashMap<String, String>) {
    headers.retain(|k, _| {
        !matches!(
            k.to_ascii_lowercase().as_str(),
            "authorization" | "cookie" | "proxy-authorization"
        )
    });
}

fn extract_json_error_message(val: &Value) -> Option<String> {
    let obj = val.as_object()?;
    for key in ["error", "detail", "message"] {
        if let Some(v) = obj.get(key) {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(s.to_string());
            }
            if let Some(nested) = v.as_object().and_then(|o| o.get("message")).and_then(|m| m.as_str()) {
                let t = nested.trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
        }
    }
    None
}

pub fn format_http_stream_error(status: StatusCode) -> String {
    let code = status.as_u16();
    match code {
        401 => "Authentification requise (HTTP 401) — vérifiez la clé API de votre addon.".into(),
        403 => "Accès refusé par le serveur (HTTP 403) — headers manquants ou lien expiré.".into(),
        404 | 410 => format!("Flux introuvable ou expiré (HTTP {code}). Essayez une autre source."),
        429 => "Limite de requêtes atteinte (HTTP 429). Patientez ou essayez une autre source.".into(),
        500..=599 => format!("Erreur du serveur source (HTTP {code}). Essayez une autre source."),
        _ => format!("Le serveur source a répondu HTTP {code}. Essayez une autre source."),
    }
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

    #[test]
    fn element_by_element_stream_parsing_survives_malformed_entry() {
        let payload = serde_json::json!({
            "streams": [
                { "name": "OK", "url": "https://cdn.example/1.mkv" },
                { "name": "Bad", "url": 12345 },
                { "name": "OK2", "infoHash": "0123456789abcdef", "fileIdx": 0 }
            ]
        });
        let parsed = parse_stream_array(&payload, "TestAddon");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].url.as_deref(), Some("https://cdn.example/1.mkv"));
        assert_eq!(parsed[1].info_hash.as_deref(), Some("0123456789abcdef"));
    }

    #[test]
    fn http_status_error_messages_include_code() {
        assert!(format_http_stream_error(StatusCode::UNAUTHORIZED).contains("401"));
        assert!(format_http_stream_error(StatusCode::FORBIDDEN).contains("403"));
        assert!(format_http_stream_error(StatusCode::NOT_FOUND).contains("404"));
        assert!(format_http_stream_error(StatusCode::TOO_MANY_REQUESTS).contains("429"));
        assert!(format_http_stream_error(StatusCode::BAD_GATEWAY).contains("502"));
    }

    #[test]
    fn cross_origin_redirect_strips_sensitive_headers() {
        let mut raw = HashMap::new();
        raw.insert("Authorization".into(), "Bearer secret".into());
        raw.insert("Cookie".into(), "sid=abc".into());
        raw.insert("User-Agent".into(), "WatchR/1.0".into());
        raw.insert("Referer".into(), "https://origin.example/".into());
        let mut clean = sanitize_proxy_headers(Some(&raw));
        strip_sensitive_cross_origin_headers(&mut clean);
        assert!(!clean.contains_key("Authorization"));
        assert!(!clean.contains_key("Cookie"));
        assert_eq!(clean.get("User-Agent").map(String::as_str), Some("WatchR/1.0"));
        assert_eq!(clean.get("Referer").map(String::as_str), Some("https://origin.example/"));
    }
}
