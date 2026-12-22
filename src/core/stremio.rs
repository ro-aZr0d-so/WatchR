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
const CIRCUIT_BREAKER_THRESHOLD: u32 = 3;
const CIRCUIT_BREAKER_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Default)]
pub struct AddonHealth {
    pub consecutive_failures: u32,
    pub tripped_until: Option<Instant>,
    pub last_latency_ms: Option<u64>,
    pub last_status: String,
}
/// Largest JSON body accepted from an addon (manifest, catalog, meta, streams,
/// subtitles): a broken or hostile addon cannot fill memory.
pub(crate) const MAX_ADDON_JSON_BYTES: usize = 8 * 1024 * 1024;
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
    health: std::sync::Mutex<HashMap<String, AddonHealth>>,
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
            health: std::sync::Mutex::new(HashMap::new()),
        })
    }

    pub fn is_addon_tripped(&self, addon_id: &str) -> bool {
        let now = Instant::now();
        self.health
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(addon_id)
            .and_then(|h| h.tripped_until)
            .is_some_and(|until| now < until)
    }

    pub fn record_addon_success(&self, addon_id: &str, latency_ms: u64, stream_count: usize) {
        let mut map = self.health.lock().unwrap_or_else(|e| e.into_inner());
        map.insert(
            addon_id.to_string(),
            AddonHealth {
                consecutive_failures: 0,
                tripped_until: None,
                last_latency_ms: Some(latency_ms),
                last_status: format!("{stream_count} flux"),
            },
        );
    }

    pub fn record_addon_failure(&self, addon_id: &str, err: &str) {
        let mut map = self.health.lock().unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(addon_id.to_string()).or_default();
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        entry.last_status = err.to_string();
        if entry.consecutive_failures >= CIRCUIT_BREAKER_THRESHOLD {
            entry.tripped_until = Some(Instant::now() + CIRCUIT_BREAKER_COOLDOWN);
        }
    }

    pub fn addon_health_label(&self, addon_id: &str) -> String {
        let now = Instant::now();
        let map = self.health.lock().unwrap_or_else(|e| e.into_inner());
        let Some(h) = map.get(addon_id) else {
            return String::new();
        };
        if h.tripped_until.is_some_and(|until| now < until) {
            return format!("En pause ({} échecs)", h.consecutive_failures);
        }
        if h.consecutive_failures > 0 {
            return format!("Erreur : {}", h.last_status);
        }
        if let Some(ms) = h.last_latency_ms {
            return format!("OK · {ms} ms");
        }
        String::new()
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

        let raw_json: Value = json_limited(res)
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

        let val: Value = json_limited(res)
            .await
            .map_err(|e| format!("JSON Stremio invalide : {e}"))?;

        let mut guard = self.cache.lock().await;
        insert_cache_entry(&mut guard, url.to_string(), ttl, val.clone());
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
        let mut json = self.fetch_json_cached(&url, CATALOG_TTL, false).await?;
        fill_missing_meta_type(&mut json, media_type);
        Ok(parse_catalog_metas(&json, &addon.id))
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
                let addon_id = addon.id.clone();
                let ctype_owned = ctype.to_string();
                join_set.spawn(async move {
                    let Ok(res) = http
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
                    let Ok(mut val) = json_limited(res).await else {
                        return Vec::new();
                    };
                    fill_missing_meta_type(&mut val, &ctype_owned);
                    parse_catalog_metas(&val, &addon_id)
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
        if candidates.is_empty() {
            return Err("Métadonnées introuvables auprès des addons actifs.".into());
        }

        let mut completed = vec![false; candidates.len()];
        let mut pending: Vec<(usize, String)> = Vec::with_capacity(candidates.len());
        {
            let mut guard = self.cache.lock().await;
            for (idx, addon) in candidates.iter().enumerate() {
                let url =
                    build_stremio_resource_url(&addon.base_url, "meta", media_type, media_id, None);
                if let Some((fetched_at, item_ttl, val)) = guard.get(&url) {
                    if fetched_at.elapsed() < *item_ttl {
                        if let Some(meta) = parse_meta_detail(val, media_type) {
                            return Ok(meta);
                        }
                        completed[idx] = true;
                        continue;
                    }
                    guard.remove(&url);
                }
                pending.push((idx, url));
            }
        }

        let mut join_set = JoinSet::new();
        for (idx, url) in pending {
            let http = self.http.clone();
            join_set.spawn(async move {
                let Ok(res) = http
                    .get(&url)
                    .header("Accept", "application/json")
                    .send()
                    .await
                else {
                    return (idx, url, None);
                };
                if !res.status().is_success() {
                    return (idx, url, None);
                }
                let Ok(val) = json_limited(res).await else {
                    return (idx, url, None);
                };
                (idx, url, Some(val))
            });
        }

        let mut best: Option<(usize, MetaDetail)> = None;
        let mut grace_deadline: Option<tokio::time::Instant> = None;

        loop {
            if let Some((best_idx, _)) = best {
                if (0..best_idx).all(|i| completed[i]) {
                    if let Some((_, meta)) = best.take() {
                        return Ok(meta);
                    }
                }
            }

            let next_res = match grace_deadline {
                Some(dl) => match tokio::time::timeout_at(dl, join_set.join_next()).await {
                    Ok(res) => res,
                    Err(_) => {
                        if let Some((_, meta)) = best.take() {
                            return Ok(meta);
                        }
                        break;
                    }
                },
                None => join_set.join_next().await,
            };

            let Some(join_res) = next_res else {
                break;
            };
            let Ok((idx, url, maybe_val)) = join_res else {
                continue;
            };
            completed[idx] = true;

            if let Some(val) = maybe_val {
                {
                    let mut guard = self.cache.lock().await;
                    insert_cache_entry(&mut guard, url, CATALOG_TTL, val.clone());
                }
                if let Some(meta) = parse_meta_detail(&val, media_type) {
                    if best.as_ref().is_none_or(|(b_idx, _)| idx < *b_idx) {
                        best = Some((idx, meta));
                    }
                    grace_deadline.get_or_insert_with(|| {
                        tokio::time::Instant::now() + Duration::from_millis(250)
                    });
                }
            }
        }

        best.map(|(_, meta)| meta)
            .ok_or_else(|| "Métadonnées introuvables auprès des addons actifs.".into())
    }

    /// Queries every enabled stream addon in parallel (with `STREAM_TTL` cache unless `bypass_cache`),
    /// preserves addon order, parses individual `Stream` entries tolerantly, and reports errors cleanly.
    pub async fn fetch_streams_detailed(
        &self,
        addons: &[LocalInstalledAddon],
        media_type: &str,
        video_id: &str,
        settings: &UserSettings,
        bypass_cache: bool,
    ) -> StreamFetchReport {
        self.fetch_streams_progressive(addons, media_type, video_id, settings, bypass_cache, |_| {})
            .await
    }

    /// Queries enabled stream addons in parallel, invoking `on_partial` with ranked intermediate
    /// snapshots as fast addons respond while waiting up to 5 s for slower addons.
    pub async fn fetch_streams_progressive<F>(
        &self,
        addons: &[LocalInstalledAddon],
        media_type: &str,
        video_id: &str,
        settings: &UserSettings,
        bypass_cache: bool,
        mut on_partial: F,
    ) -> StreamFetchReport
    where
        F: FnMut(StreamFetchReport) + Send,
    {
        let mut join_set = JoinSet::new();
        let mut addon_errors = Vec::new();
        let mut addons_queried = 0usize;
        let mut batches: Vec<(usize, String, String, Vec<StremioStream>)> = Vec::new();
        let mut empty_addons: Vec<String> = Vec::new();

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

            if !bypass_cache && self.is_addon_tripped(&addon_id) {
                addon_errors.push(format!(
                    "{addon_name} : en pause temporaire (échecs répétés)"
                ));
                continue;
            }

            addons_queried += 1;
            let url =
                build_stremio_resource_url(&addon.base_url, "stream", media_type, video_id, None);

            {
                let mut guard = self.cache.lock().await;
                if bypass_cache {
                    guard.remove(&url);
                } else if let Some((fetched_at, item_ttl, val)) = guard.get(&url) {
                    if fetched_at.elapsed() < *item_ttl {
                        let streams = parse_stream_array(val, &addon_name);
                        if streams.is_empty() {
                            empty_addons.push(addon_name.clone());
                        }
                        batches.push((order_idx, addon_id, addon_name, streams));
                        continue;
                    }
                    guard.remove(&url);
                }
            }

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
                let started = Instant::now();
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
                        return (order_idx, addon_id, addon_name, url, 0u64, Err(msg));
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
                    return (order_idx, addon_id, addon_name, url, 0u64, Err(msg));
                }

                let val: Value = match json_limited(res).await {
                    Ok(v) => v,
                    Err(e) => {
                        let msg = format!("JSON invalide ({e})");
                        tracing::warn!(target: "watchr::stremio", addon = %addon_name, error = %msg, "JSON /stream illisible");
                        return (order_idx, addon_id, addon_name, url, 0u64, Err(msg));
                    }
                };

                let latency_ms = started.elapsed().as_millis() as u64;
                let streams = parse_stream_array(&val, &addon_name);
                tracing::info!(
                    target: "watchr::stremio",
                    addon = %addon_name,
                    count = streams.len(),
                    latency_ms,
                    "Flux reçus depuis l'addon"
                );
                (order_idx, addon_id, addon_name, url, latency_ms, Ok((streams, val)))
            });
        }

        // Emit already-cached streams right away if other network addons are still pending.
        if !join_set.is_empty() && batches.iter().any(|(_, _, _, s)| !s.is_empty()) {
            on_partial(StreamFetchReport {
                streams: rank_batches(&batches, settings),
                addon_errors: addon_errors.clone(),
                addons_queried,
            });
        }

        // Once at least one addon has returned playable streams, allow slow addons a 5s grace window
        // instead of blocking the entire UI for the full 30s HTTP timeout.
        let mut grace_deadline: Option<tokio::time::Instant> = None;
        loop {
            let next_res = match grace_deadline {
                Some(dl) => match tokio::time::timeout_at(dl, join_set.join_next()).await {
                    Ok(res) => res,
                    Err(_) => {
                        let pending = join_set.len();
                        if pending > 0 {
                            tracing::debug!(
                                target: "watchr::stremio",
                                pending,
                                "Fenêtre de grâce /stream expirée, restitution des sources déjà reçues"
                            );
                            addon_errors.push(format!(
                                "{pending} addon(s) trop lent(s) ignoré(s) après 5 s"
                            ));
                        }
                        join_set.abort_all();
                        break;
                    }
                },
                None => join_set.join_next().await,
            };
            let Some(res) = next_res else {
                break;
            };
            match res {
                Ok((idx, addon_id, addon_name, url, latency_ms, Ok((streams, val)))) => {
                    self.record_addon_success(&addon_id, latency_ms, streams.len());
                    let had_streams = !streams.is_empty();
                    if had_streams {
                        let mut guard = self.cache.lock().await;
                        insert_cache_entry(&mut guard, url, STREAM_TTL, val);
                        if grace_deadline.is_none() {
                            grace_deadline =
                                Some(tokio::time::Instant::now() + Duration::from_secs(5));
                        }
                    } else {
                        empty_addons.push(addon_name.clone());
                    }
                    batches.push((idx, addon_id, addon_name, streams));
                    if had_streams && !join_set.is_empty() {
                        on_partial(StreamFetchReport {
                            streams: rank_batches(&batches, settings),
                            addon_errors: addon_errors.clone(),
                            addons_queried,
                        });
                    }
                }
                Ok((_, addon_id, addon_name, _, _, Err(err))) => {
                    self.record_addon_failure(&addon_id, &err);
                    addon_errors.push(format!("{addon_name} : {err}"));
                }
                Err(e) => {
                    tracing::warn!(target: "watchr::stremio", error = %e, "Tâche /stream interrompue");
                }
            }
        }

        let ranked = rank_batches(&batches, settings);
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

    /// Follows HTTP 301/302/303/307/308 redirects (TorBox, AIOStreams, CDNs) using `HEAD` first
    /// to avoid consuming one-time links, falling back to `Range: bytes=0-0` GET when needed,
    /// passing HLS playlists directly to libmpv.
    pub async fn resolve_playable_url(
        &self,
        raw_url: &str,
        headers: Option<&HashMap<String, String>>,
    ) -> Result<ResolvedPlayableUrl, String> {
        let mut current =
            Url::parse(raw_url.trim()).map_err(|_| "URL de flux invalide.".to_string())?;
        if !matches!(current.scheme(), "http" | "https") {
            return Err(format!(
                "Protocole de flux non supporté : {}",
                current.scheme()
            ));
        }

        let mut forward_headers = sanitize_proxy_headers(headers);
        tracing::debug!(
            target: "watchr::resolve",
            host = %current.host_str().unwrap_or("?"),
            header_count = forward_headers.len(),
            "Résolution du flux HTTP"
        );

        for hop in 0..=MAX_REDIRECT_HOPS {
            if is_hls_url(&current) {
                tracing::debug!(
                    target: "watchr::resolve",
                    host = %current.host_str().unwrap_or("?"),
                    redirect_hops = hop,
                    "Flux HLS détecté, passage direct à libmpv"
                );
                return Ok(ResolvedPlayableUrl {
                    url: current.to_string(),
                    headers: forward_headers,
                    redirect_hops: hop,
                });
            }

            let head_res = self
                .resolve_http
                .head(current.as_str())
                .headers(build_probe_headers(&forward_headers, false))
                .send()
                .await
                .map_err(|e| map_resolve_error(&e, current.as_str(), hop))?;

            let head_status = head_res.status();
            if is_redirect_status(head_status) {
                match resolve_redirect_hop(head_res.headers(), &current, &mut forward_headers, hop)?
                {
                    Some(next) => {
                        current = next;
                        continue;
                    }
                    None => {
                        return Ok(ResolvedPlayableUrl {
                            url: current.to_string(),
                            headers: forward_headers,
                            redirect_hops: hop,
                        });
                    }
                }
            }

            if head_status.is_success() {
                let is_json = head_res
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json"));
                if is_json {
                    if let Ok(get_res) = self
                        .resolve_http
                        .get(current.as_str())
                        .headers(build_probe_headers(&forward_headers, false))
                        .send()
                        .await
                    {
                        check_json_stream_error(get_res).await?;
                    }
                }
                tracing::info!(
                    target: "watchr::resolve",
                    host = %current.host_str().unwrap_or("?"),
                    status = head_status.as_u16(),
                    redirect_hops = hop,
                    "Flux prêt pour libmpv (HEAD)"
                );
                return Ok(ResolvedPlayableUrl {
                    url: current.to_string(),
                    headers: forward_headers,
                    redirect_hops: hop,
                });
            }

            if !matches!(
                head_status,
                StatusCode::BAD_REQUEST
                    | StatusCode::FORBIDDEN
                    | StatusCode::METHOD_NOT_ALLOWED
                    | StatusCode::RANGE_NOT_SATISFIABLE
                    | StatusCode::NOT_IMPLEMENTED
            ) {
                let err = format_http_stream_error(head_status);
                tracing::warn!(
                    target: "watchr::resolve",
                    host = %current.host_str().unwrap_or("?"),
                    status = head_status.as_u16(),
                    "Flux rejeté par le serveur (HEAD)"
                );
                return Err(err);
            }

            // Fallback to Range: bytes=0-0 GET for presigned S3/R2 links or servers refusing HEAD.
            let get_res = self
                .resolve_http
                .get(current.as_str())
                .headers(build_probe_headers(&forward_headers, true))
                .send()
                .await
                .map_err(|e| map_resolve_error(&e, current.as_str(), hop))?;

            let status = get_res.status();
            if is_redirect_status(status) {
                match resolve_redirect_hop(get_res.headers(), &current, &mut forward_headers, hop)?
                {
                    Some(next) => {
                        current = next;
                        continue;
                    }
                    None => {
                        return Ok(ResolvedPlayableUrl {
                            url: current.to_string(),
                            headers: forward_headers,
                            redirect_hops: hop,
                        });
                    }
                }
            }

            if status.is_success() {
                check_json_stream_error(get_res).await?;
                tracing::info!(
                    target: "watchr::resolve",
                    host = %current.host_str().unwrap_or("?"),
                    status = status.as_u16(),
                    redirect_hops = hop,
                    "Flux prêt pour libmpv (GET)"
                );
                return Ok(ResolvedPlayableUrl {
                    url: current.to_string(),
                    headers: forward_headers,
                    redirect_hops: hop,
                });
            }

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
    /// forwarding `tr=` trackers, otherwise returns an explicit actionable error.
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

        let tracker_count = sources
            .iter()
            .filter(|s| s.trim_start().starts_with("tracker:"))
            .count();

        for probe_path in ["stats.json", "settings"] {
            let probe_url = format!("{base}/{probe_path}");
            if let Ok(res) = probe_client.get(&probe_url).send().await {
                if res.status().is_success() {
                    let idx = file_idx.unwrap_or(0).max(0);
                    let stream_url = build_p2p_server_url(base, hash, idx, sources);
                    tracing::info!(
                        target: "watchr::resolve",
                        server = %base,
                        file_idx = idx,
                        trackers = tracker_count,
                        "Torrent P2P routé vers serveur local"
                    );
                    return Ok(stream_url);
                }
            }
        }

        let short_hash: String = hash.chars().take(8).collect();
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
                let Ok(val) = json_limited(res).await else {
                    return Vec::new();
                };
                parse_subtitle_array(&val)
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

    #[cfg(test)]
    pub async fn clear_cache(&self) {
        self.cache.lock().await.clear();
    }

    #[cfg(test)]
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
                let prefix_ok = root_prefixes.is_empty()
                    || root_prefixes.iter().any(|p| media_id.starts_with(p));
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
            let prefix_ok = prefixes.is_empty() || prefixes.iter().any(|p| media_id.starts_with(p));
            if type_ok && prefix_ok {
                return true;
            }
        }
    }

    false
}

/// Reads at most `max` bytes of the (decompressed) body; more is an error.
pub(crate) async fn read_limited(
    mut res: reqwest::Response,
    max: usize,
) -> Result<Vec<u8>, String> {
    let too_big = || {
        format!(
            "réponse trop volumineuse (plus de {} Mo)",
            max / (1024 * 1024)
        )
    };
    if res.content_length().is_some_and(|n| n > max as u64) {
        return Err(too_big());
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|e| e.to_string())? {
        if body.len() + chunk.len() > max {
            return Err(too_big());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn json_limited(res: reqwest::Response) -> Result<Value, String> {
    let body = read_limited(res, MAX_ADDON_JSON_BYTES).await?;
    serde_json::from_slice(&body).map_err(|e| e.to_string())
}

fn insert_cache_entry(
    map: &mut HashMap<String, (Instant, Duration, Value)>,
    url: String,
    ttl: Duration,
    val: Value,
) {
    if map.len() >= 250 {
        map.retain(|_, (fetched_at, item_ttl, _)| fetched_at.elapsed() < *item_ttl);
    }
    if map.len() >= 250 {
        if let Some(oldest_key) = map
            .iter()
            .min_by_key(|(_, (fetched_at, _, _))| *fetched_at)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
        }
    }
    map.insert(url, (Instant::now(), ttl, val));
}

pub(crate) fn is_hls_url(url: &Url) -> bool {
    url.path().to_ascii_lowercase().ends_with(".m3u8")
        || url
            .query()
            .is_some_and(|q| q.to_ascii_lowercase().contains("format=hls"))
}

pub(crate) fn build_p2p_server_url(
    base: &str,
    hash: &str,
    file_idx: i64,
    sources: &[String],
) -> String {
    let base_clean = base.trim_end_matches('/');
    let mut trackers: Vec<&str> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for src in sources {
        if let Some(tr) = src.trim().strip_prefix("tracker:") {
            let clean = tr.trim();
            if !clean.is_empty() && seen.insert(clean) {
                trackers.push(clean);
            }
        }
    }
    let path = format!("{base_clean}/{hash}/{file_idx}");
    if trackers.is_empty() {
        return path;
    }
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for tr in trackers {
        ser.append_pair("tr", tr);
    }
    format!("{path}?{}", ser.finish())
}

fn build_probe_headers(
    forward_headers: &HashMap<String, String>,
    include_range: bool,
) -> HeaderMap {
    let mut header_map = HeaderMap::new();
    let mut has_ua = false;
    for (k, v) in forward_headers {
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
    if include_range {
        header_map.insert(
            reqwest::header::RANGE,
            HeaderValue::from_static("bytes=0-0"),
        );
    }
    header_map
}

fn map_resolve_error(e: &reqwest::Error, url: &str, hop: usize) -> String {
    let msg = if e.is_timeout() {
        "Délai dépassé lors de la connexion au flux (timeout). Essayez une autre source."
            .to_string()
    } else {
        scrub_secrets_from_text(
            &format!("Erreur réseau lors de l'ouverture du flux : {e}"),
            url,
        )
    };
    tracing::warn!(target: "watchr::resolve", hop, error = %msg, "Échec connexion flux");
    msg
}

fn resolve_redirect_hop(
    headers: &HeaderMap,
    current: &Url,
    forward_headers: &mut HashMap<String, String>,
    hop: usize,
) -> Result<Option<Url>, String> {
    let Some(loc) = headers
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
    else {
        tracing::warn!(target: "watchr::resolve", "Redirection sans en-tête Location");
        return Ok(None);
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
        return Err(format!(
            "Redirection vers un protocole non supporté : {}",
            next.scheme()
        ));
    }
    if next.origin() != current.origin() {
        strip_sensitive_cross_origin_headers(forward_headers);
    }
    tracing::debug!(
        target: "watchr::resolve",
        hop = hop + 1,
        next_host = %next.host_str().unwrap_or("?"),
        "Redirection flux suivie"
    );
    Ok(Some(next))
}

async fn check_json_stream_error(res: reqwest::Response) -> Result<(), String> {
    let is_json = res
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json"));
    if is_json {
        if let Ok(bytes) = read_limited(res, MAX_ADDON_JSON_BYTES).await {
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
    Ok(())
}

/// Some community addons omit `type` on their metas: it is the catalog's type.
fn parse_meta_detail(root: &Value, fallback_type: &str) -> Option<MetaDetail> {
    let mut obj = root.get("meta")?.as_object()?.clone();
    if !obj.get("type").is_some_and(Value::is_string) {
        obj.insert("type".into(), Value::String(fallback_type.to_string()));
    }
    serde_json::from_value(Value::Object(obj)).ok()
}

fn fill_missing_meta_type(root: &mut Value, media_type: &str) {
    let Some(metas) = root.get_mut("metas").and_then(Value::as_array_mut) else {
        return;
    };
    for meta in metas.iter_mut().filter_map(Value::as_object_mut) {
        if !meta.get("type").is_some_and(Value::is_string) {
            meta.insert("type".into(), Value::String(media_type.to_string()));
        }
    }
}

fn parse_catalog_metas(root: &Value, source_label: &str) -> Vec<CatalogMeta> {
    let Some(arr) = root.get("metas").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        match serde_json::from_value::<CatalogMeta>(item.clone()) {
            Ok(meta) => out.push(meta),
            Err(err) => {
                tracing::warn!(
                    target: "watchr::stremio",
                    addon = %source_label,
                    index = idx,
                    error = %err,
                    "Objet CatalogMeta malformé ignoré"
                );
            }
        }
    }
    out
}

fn parse_subtitle_array(root: &Value) -> Vec<SubtitleItem> {
    let Some(arr) = root.get("subtitles").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        if let Ok(sub) = serde_json::from_value::<SubtitleItem>(item.clone()) {
            out.push(sub);
        }
    }
    out
}

fn rank_batches(
    batches: &[(usize, String, String, Vec<StremioStream>)],
    settings: &UserSettings,
) -> Vec<ResolvedStream> {
    let mut sorted = batches.to_vec();
    sorted.sort_by_key(|(idx, _, _, _)| *idx);
    let mut raw_entries = Vec::new();
    for (_, addon_id, addon_name, streams) in sorted {
        for s in streams {
            raw_entries.push((addon_id.clone(), addon_name.clone(), s));
        }
    }
    build_and_rank_streams(raw_entries, settings)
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
            if let Some(nested) = v
                .as_object()
                .and_then(|o| o.get("message"))
                .and_then(|m| m.as_str())
            {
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
        429 => {
            "Limite de requêtes atteinte (HTTP 429). Patientez ou essayez une autre source.".into()
        }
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
        assert!(addon_supports_resource(
            &addon,
            "stream",
            "movie",
            "tt0133093"
        ));
        assert!(!addon_supports_resource(
            &addon,
            "stream",
            "series",
            "tt0944947:1:1"
        ));
        assert!(!addon_supports_resource(
            &addon,
            "stream",
            "movie",
            "kitsu:123"
        ));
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

    #[tokio::test]
    async fn oversized_addon_bodies_are_refused() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for size in [10usize, 2 * 1024 * 1024] {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req = [0u8; 1024];
                let _ = tokio::io::AsyncReadExt::read(&mut sock, &mut req).await;
                // No Content-Length: the limit must hold while streaming.
                let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&vec![b' '; size]).await;
            }
        });
        let url = format!("http://{addr}/");
        let small = reqwest::get(&url).await.unwrap();
        assert_eq!(read_limited(small, 1024 * 1024).await.unwrap().len(), 10);
        let big = reqwest::get(&url).await.unwrap();
        assert!(read_limited(big, 1024 * 1024).await.is_err());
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
        assert_eq!(
            clean.get("User-Agent").map(String::as_str),
            Some("WatchR/1.0")
        );
        assert_eq!(
            clean.get("Referer").map(String::as_str),
            Some("https://origin.example/")
        );
    }

    #[test]
    fn missing_meta_type_falls_back_to_catalog_type() {
        let mut payload = serde_json::json!({ "metas": [{ "id": "tt1", "name": "A" }] });
        fill_missing_meta_type(&mut payload, "anime");
        let metas = parse_catalog_metas(&payload, "x");
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].media_type, "anime");

        let detail_payload = serde_json::json!({ "meta": { "id": "tt1", "name": "A" } });
        let meta = parse_meta_detail(&detail_payload, "movie").unwrap();
        assert_eq!(meta.media_type, "movie");
    }

    #[test]
    fn parse_catalog_metas_skips_malformed_entries() {
        let payload = serde_json::json!({
            "metas": [
                { "id": "tt0133093", "type": "movie", "name": "The Matrix" },
                { "id": 42, "name": "Bad" },
                { "id": "tt0944947", "type": "series", "name": "Game of Thrones" }
            ]
        });
        let metas = parse_catalog_metas(&payload, "Cinemeta");
        assert_eq!(metas.len(), 2);
        assert_eq!(metas[0].id, "tt0133093");
        assert_eq!(metas[1].id, "tt0944947");
    }

    #[test]
    fn is_hls_url_detects_m3u8_and_hls_query() {
        let m3u8 = Url::parse("https://cdn.example/master.m3u8?token=abc").unwrap();
        let query_hls = Url::parse("https://cdn.example/play?format=hls&id=1").unwrap();
        let mp4 = Url::parse("https://cdn.example/movie.mp4").unwrap();
        assert!(is_hls_url(&m3u8));
        assert!(is_hls_url(&query_hls));
        assert!(!is_hls_url(&mp4));
    }

    #[test]
    fn build_p2p_server_url_forwards_deduplicated_trackers() {
        let url = build_p2p_server_url(
            "http://127.0.0.1:11470/",
            "deadbeef1234",
            2,
            &[
                "tracker:udp://tracker.opentrackr.org:1337/announce".into(),
                "tracker:udp://tracker.opentrackr.org:1337/announce".into(),
                "dht:deadbeef1234".into(),
                "tracker:https://tracker.example/announce".into(),
            ],
        );
        assert!(url.starts_with("http://127.0.0.1:11470/deadbeef1234/2?"));
        assert_eq!(url.matches("tr=").count(), 2);
        assert!(url.contains("tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337%2Fannounce"));
        assert!(url.contains("tr=https%3A%2F%2Ftracker.example%2Fannounce"));
    }

    #[tokio::test]
    async fn stream_cache_entry_hit_and_bypass() {
        let client = StremioClient::new();
        let key = "https://addon.example/stream/movie/tt0133093.json".to_string();
        let payload = serde_json::json!({
            "streams": [{ "name": "1080p", "url": "https://cdn.example/1.mkv" }]
        });
        {
            let mut guard = client.cache.lock().await;
            insert_cache_entry(
                &mut guard,
                key.clone(),
                StremioClient::stream_ttl(),
                payload,
            );
        }
        {
            let guard = client.cache.lock().await;
            let (fetched_at, ttl, _) = guard.get(&key).unwrap();
            assert!(fetched_at.elapsed() < *ttl);
        }
        client.clear_cache().await;
        assert!(client.cache.lock().await.is_empty());
    }

    #[test]
    fn rank_batches_preserves_order_for_progressive_snapshots() {
        let s_second = StremioStream {
            name: Some("Addon B 720p".into()),
            title: None,
            description: None,
            url: Some("https://cdn.example/b.mkv".into()),
            external_url: None,
            yt_id: None,
            info_hash: None,
            file_idx: None,
            sources: Vec::new(),
            behavior_hints: None,
            subtitles: Vec::new(),
        };
        let s_first = StremioStream {
            name: Some("Addon A 1080p".into()),
            title: None,
            description: None,
            url: Some("https://cdn.example/a.mkv".into()),
            external_url: None,
            yt_id: None,
            info_hash: None,
            file_idx: None,
            sources: Vec::new(),
            behavior_hints: None,
            subtitles: Vec::new(),
        };
        let batches = vec![
            (1usize, "b".into(), "Addon B".into(), vec![s_second]),
            (0usize, "a".into(), "Addon A".into(), vec![s_first]),
        ];
        let settings = UserSettings::default();
        let ranked = rank_batches(&batches, &settings);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].addon_name, "Addon A");
    }

    #[test]
    fn circuit_breaker_trips_after_three_failures_and_resets_on_success() {
        let client = StremioClient::new();
        assert_eq!(client.addon_health_label("com.test"), "");
        assert!(!client.is_addon_tripped("com.test"));

        client.record_addon_failure("com.test", "timeout");
        client.record_addon_failure("com.test", "timeout");
        assert!(!client.is_addon_tripped("com.test"));
        assert!(client
            .addon_health_label("com.test")
            .starts_with("Erreur :"));

        client.record_addon_failure("com.test", "HTTP 502");
        assert!(client.is_addon_tripped("com.test"));
        assert_eq!(client.addon_health_label("com.test"), "En pause (3 échecs)");

        client.record_addon_success("com.test", 142, 8);
        assert!(!client.is_addon_tripped("com.test"));
        assert_eq!(client.addon_health_label("com.test"), "OK · 142 ms");
    }
}
