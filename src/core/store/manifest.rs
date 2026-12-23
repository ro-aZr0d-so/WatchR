use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use url::Url;

pub const DEFAULT_CINEMETA_URL: &str = "https://v3-cinemeta.strem.io/manifest.json";
pub const DEFAULT_CINEMETA_BASE: &str = "https://v3-cinemeta.strem.io";
/// Playback ratio from which an item counts as watched.
pub const WATCHED_RATIO: f64 = 0.9;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalInstalledAddon {
    pub id: String,
    pub manifest_url: String,
    pub base_url: String,
    pub manifest: Value,
    pub enabled: bool,
    pub sort_order: i64,
    pub is_default: bool,
    #[serde(default = "default_scope")]
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_secret_config: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub masked_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub urls_masked: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
}

fn default_scope() -> String {
    "personal".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalStateFile {
    pub addons: Vec<LocalInstalledAddon>,
    pub library: Vec<Value>,
    pub progress: Vec<Value>,
    pub settings: Value,
}

pub fn default_cinemeta_manifest() -> Value {
    let movie_genres: Vec<&str> = vec![
        "Action",
        "Adventure",
        "Animation",
        "Biography",
        "Comedy",
        "Crime",
        "Documentary",
        "Drama",
        "Family",
        "Fantasy",
        "History",
        "Horror",
        "Mystery",
        "Romance",
        "Sci-Fi",
        "Sport",
        "Thriller",
        "War",
        "Western",
    ];
    let mut series_genres = movie_genres.clone();
    series_genres.extend(["Reality-TV", "Talk-Show", "Game-Show"]);
    let years: Vec<String> = (1980..=2026).rev().map(|y| y.to_string()).collect();

    json!({
        "id": "com.linvo.cinemeta",
        "version": "3.0.14",
        "name": "Cinemeta",
        "description": "The official addon for movie and series catalogs & metadata",
        "logo": "https://v3-cinemeta.strem.io/logo.png",
        "types": ["movie", "series"],
        "resources": ["catalog", "meta"],
        "idPrefixes": ["tt"],
        "catalogs": [
            {
                "type": "movie",
                "id": "top",
                "name": "Popular",
                "genres": movie_genres,
                "extra": [
                    { "name": "genre", "options": movie_genres },
                    { "name": "search" },
                    { "name": "skip" }
                ],
                "extraSupported": ["search", "genre", "skip"]
            },
            {
                "type": "series",
                "id": "top",
                "name": "Popular",
                "genres": series_genres,
                "extra": [
                    { "name": "genre", "options": series_genres },
                    { "name": "search" },
                    { "name": "skip" }
                ],
                "extraSupported": ["search", "genre", "skip"]
            },
            {
                "type": "movie",
                "id": "imdbRating",
                "name": "Featured",
                "genres": movie_genres,
                "extra": [
                    { "name": "genre", "options": movie_genres },
                    { "name": "skip" }
                ],
                "extraSupported": ["genre", "skip"]
            },
            {
                "type": "series",
                "id": "imdbRating",
                "name": "Featured",
                "genres": series_genres,
                "extra": [
                    { "name": "genre", "options": series_genres },
                    { "name": "skip" }
                ],
                "extraSupported": ["genre", "skip"]
            },
            {
                "type": "movie",
                "id": "year",
                "name": "New",
                "genres": years,
                "extra": [
                    { "name": "genre", "options": years, "isRequired": true },
                    { "name": "skip" }
                ],
                "extraSupported": ["genre", "skip"],
                "extraRequired": ["genre"]
            },
            {
                "type": "series",
                "id": "year",
                "name": "New",
                "genres": years,
                "extra": [
                    { "name": "genre", "options": years, "isRequired": true },
                    { "name": "skip" }
                ],
                "extraSupported": ["genre", "skip"],
                "extraRequired": ["genre"]
            }
        ],
        "behaviorHints": {
            "newEpisodeNotifications": true
        }
    })
}

/// Exact match with `DEFAULT_USER_SETTINGS` in `shared/src/types/domain.ts`.
pub fn default_settings() -> Value {
    json!({
        "uiLanguage": "fr",
        "interfaceZoom": 100,
        "showSpotlight": true,
        "spotlightCatalogKeys": [
            "com.linvo.cinemeta:movie:top",
            "com.linvo.cinemeta:series:top"
        ],
        "preferredQuality": "4K",
        "defaultAudioLanguage": "fr",
        "defaultSubtitleLanguage": "fr",
        "subtitleFontSize": "medium",
        "subtitleScale": 100,
        "subtitleColor": "#FFFFFF",
        "subtitlePos": 95,
        "bufferProfile": "travel",
        "subtitleBgOpacity": 75,
        "subtitleOutline": "shadow",
        "subtitleFontWeight": "semibold",
        "subtitleVerticalOffset": 10,
        "autoPlayNextEpisode": true,
        "autoSkipIntro": false,
        "deleteWatchedDownloads": false,
        "respectAddonOrder": true,
        "maxStreamSizeGb": 0,
        "excludeHdr": false,
        "excludeCam": true,
        "oledTheme": false,
        "accentIndex": 0,
        "hardwareDecoding": "auto-safe",
        "hdrToneMapping": true,
        "desktopNotifications": true,
        "discordPresence": false,
        "discordClientId": "",
        "prebufferEnabled": false,
        "prebufferSeconds": 8,
        "profileName": "WatchR Desktop",
        "profileSubtitle": "Mode autonome local"
    })
}

pub(super) fn merge_with_default_settings(existing: &Value) -> Value {
    let mut base = match default_settings() {
        Value::Object(map) => map,
        _ => Map::new(),
    };

    if let Value::Object(src) = existing {
        // Migrate legacy standalone keys gracefully if present
        if let Some(v) = src.get("interfaceLanguage").filter(|v| v.is_string()) {
            base.insert("uiLanguage".into(), v.clone());
        }
        if let Some(v) = src.get("subtitleLanguage").filter(|v| v.is_string()) {
            base.insert("defaultSubtitleLanguage".into(), v.clone());
        }
        if let Some(v) = src.get("subtitleSize").filter(|v| v.is_string()) {
            base.insert("subtitleFontSize".into(), v.clone());
        }
        if let Some(v) = src.get("preferredAudioLanguage").filter(|v| v.is_string()) {
            base.insert("defaultAudioLanguage".into(), v.clone());
        }

        for (k, v) in src {
            if matches!(
                k.as_str(),
                "interfaceLanguage"
                    | "subtitleLanguage"
                    | "subtitleSize"
                    | "subtitleBackground"
                    | "preferredAudioLanguage"
                    | "hideUncachedStreams"
                    | "defaultVolume"
            ) {
                continue;
            }
            if k == "spotlightCatalogKeys" && !v.is_array() {
                continue;
            }
            if !v.is_null() {
                base.insert(k.clone(), v.clone());
            }
        }
    }

    Value::Object(base)
}

/// Validates and normalizes an upstream Stremio manifest so partial manifests
/// (e.g. stream-only addons omitting `catalogs` or descriptor `types`) never crash the UI.
pub fn normalize_and_validate_manifest(raw: Value) -> Result<Value, String> {
    let mut obj = match raw {
        Value::Object(map) => map,
        _ => return Err("Le manifest Stremio doit être un objet JSON.".into()),
    };

    let id = obj
        .get("id")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Manifest Stremio invalide : champ \"id\" manquant.".to_string())?;
    obj.insert("id".into(), Value::String(id.clone()));

    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| id.clone());
    obj.insert("name".into(), Value::String(name));

    let version = obj
        .get("version")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "1.0.0".to_string());
    obj.insert("version".into(), Value::String(version));

    let types: Vec<Value> = match obj.get("types") {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.trim()).filter(|s| !s.is_empty()))
            .map(|s| Value::String(s.to_string()))
            .collect(),
        _ => vec![
            Value::String("movie".into()),
            Value::String("series".into()),
        ],
    };
    let effective_types = if types.is_empty() {
        vec![
            Value::String("movie".into()),
            Value::String("series".into()),
        ]
    } else {
        types
    };
    obj.insert("types".into(), Value::Array(effective_types.clone()));

    let resources: Vec<Value> = match obj.get("resources") {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|entry| match entry {
                Value::String(s) if !s.trim().is_empty() => {
                    Some(Value::String(s.trim().to_string()))
                }
                Value::Object(desc) => {
                    let mut clean = desc.clone();
                    let res_name = clean
                        .get("name")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())?;
                    clean.insert("name".into(), Value::String(res_name.to_string()));
                    if !matches!(clean.get("types"), Some(Value::Array(_))) {
                        clean.insert("types".into(), Value::Array(effective_types.clone()));
                    }
                    Some(Value::Object(clean))
                }
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    if resources.is_empty() {
        return Err("Manifest Stremio invalide : aucune ressource déclarée.".into());
    }
    obj.insert("resources".into(), Value::Array(resources));

    let catalogs: Vec<Value> = match obj.get("catalogs") {
        Some(Value::Array(arr)) => arr.iter().filter(|c| c.is_object()).cloned().collect(),
        _ => Vec::new(),
    };
    obj.insert("catalogs".into(), Value::Array(catalogs));

    Ok(Value::Object(obj))
}

fn starts_with_ascii_ci(input: &str, prefix: &[u8]) -> bool {
    input
        .as_bytes()
        .get(..prefix.len())
        .map(|slice| slice.eq_ignore_ascii_case(prefix))
        .unwrap_or(false)
}

/// Normalizes a Stremio addon manifest URL (including `stremio://...`) while preserving
/// the exact configuration path segment verbatim (e.g. `sort=qualitysize|language=french|torbox=<KEY>`)
/// with zero truncation, zero double-encoding of `|` / `%7C`, and UTF-8 panic safety.
pub fn normalize_stremio_manifest_url(raw_input: &str) -> Result<(String, String), String> {
    let mut trimmed = raw_input.trim().to_string();
    if trimmed.is_empty() {
        return Err("L'URL du manifest ne peut pas être vide.".into());
    }
    if starts_with_ascii_ci(&trimmed, b"stremio://") {
        let rest = &trimmed[10..];
        if starts_with_ascii_ci(rest, b"http://") || starts_with_ascii_ci(rest, b"https://") {
            trimmed = rest.to_string();
        } else {
            trimmed = format!("https://{rest}");
        }
    }

    let parsed =
        Url::parse(&trimmed).map_err(|_| "Syntaxe d'URL manifest invalide.".to_string())?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err("Seuls http:// et https:// sont supportés.".into());
    }

    let origin = parsed.origin().ascii_serialization();
    let clean_path = parsed.path().trim_end_matches('/');
    let base_path = if clean_path.len() >= 14
        && clean_path.as_bytes()[clean_path.len() - 14..].eq_ignore_ascii_case(b"/manifest.json")
    {
        &clean_path[..clean_path.len() - 14]
    } else {
        clean_path
    };

    let base_path_url = format!("{origin}{base_path}");
    let (manifest_url, base_url) = if let Some(q) = parsed.query().filter(|q| !q.is_empty()) {
        (
            format!("{base_path_url}/manifest.json?{q}"),
            format!("{base_path_url}?{q}"),
        )
    } else {
        (format!("{base_path_url}/manifest.json"), base_path_url)
    };
    Ok((manifest_url, base_url))
}

/// Builds `{baseUrl}/{resource}/{type}/{id}[/{extra}].json[?{query}]` preserving `baseUrl` verbatim.
pub fn build_stremio_resource_url(
    base_url: &str,
    resource: &str,
    content_type: &str,
    id: &str,
    extra_json: Option<&str>,
) -> String {
    let (raw_base, base_query) = match base_url.split_once('?') {
        Some((path_part, query_part)) => {
            (path_part, Some(query_part.trim()).filter(|q| !q.is_empty()))
        }
        None => (base_url, None),
    };
    let clean_base = raw_base.trim_end_matches('/');
    let enc_res = percent_encode_component(resource);
    let enc_type = percent_encode_component(content_type);
    let enc_id = percent_encode_component(id);

    let mut url = format!("{clean_base}/{enc_res}/{enc_type}/{enc_id}.json");
    if let Some(raw_extra) = extra_json {
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw_extra) {
            let mut pairs = Vec::new();
            for (k, v) in map {
                let val_str = match v {
                    Value::String(s) if !s.is_empty() => s,
                    Value::Number(n) => n.to_string(),
                    _ => continue,
                };
                pairs.push(format!(
                    "{}={}",
                    percent_encode_component(&k),
                    percent_encode_component(&val_str)
                ));
            }
            if !pairs.is_empty() {
                url = format!(
                    "{clean_base}/{enc_res}/{enc_type}/{enc_id}/{}.json",
                    pairs.join("&")
                );
            }
        }
    }

    if let Some(q) = base_query {
        format!("{url}?{q}")
    } else {
        url
    }
}

fn percent_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", byte));
            }
        }
    }
    out
}

pub fn analyze_addon_mask(manifest_url: &str, name: &str) -> (bool, String) {
    let hostname = Url::parse(manifest_url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
        .unwrap_or_default();

    let lower_url = manifest_url.to_ascii_lowercase();
    let lower_name = name.to_ascii_lowercase();
    let has_torbox = lower_url.contains("torbox") || lower_name.contains("torbox");
    let has_secret =
        has_torbox || watchr_shared::addon_url::addon_url_has_private_config(manifest_url);

    let mut parts = Vec::new();
    if !hostname.is_empty() {
        parts.push(hostname);
    }
    if has_torbox {
        parts.push("TorBox configuré (clé masquée)".into());
    } else if has_secret {
        parts.push("Configuration privée (clé masquée)".into());
    }

    let label = if parts.is_empty() {
        name.to_string()
    } else {
        parts.join(" · ")
    };
    (has_secret, label)
}

/// Removes any raw addon URL or embedded API keys/opaque path segments/query tokens from error strings.
pub fn scrub_secrets_from_text(text: &str, target_url: &str) -> String {
    static RE_INLINE_SECRET: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(apikey|api_key|token|password|secret|rd|ad|pm|dl|ed|torbox|tb)(?:=|%3d)[^&\s|/]+",
        )
        .expect("static inline secret regex")
    });

    let mut out = text.to_string();
    if !target_url.is_empty() {
        out = out.replace(target_url, "[addon]");
        if let Ok(parsed) = Url::parse(target_url) {
            if let Some(pw) = parsed.password().filter(|p| !p.is_empty()) {
                out = out.replace(pw, "[redacted]");
            }
            let origin = parsed.origin().ascii_serialization();
            let path = parsed.path();
            if path.len() > 1 {
                out = out.replace(&format!("{origin}{path}"), &format!("{origin}/[redacted]"));
            }
            for seg in path.split('/') {
                let s = seg.trim();
                if s.len() >= 16 && !s.eq_ignore_ascii_case("manifest.json") {
                    out = out.replace(s, "[redacted]");
                }
                for part in s.split(['|', '&', ';']) {
                    let kv = part
                        .split_once('=')
                        .or_else(|| part.split_once("%3D"))
                        .or_else(|| part.split_once("%3d"));
                    if let Some((_, val)) = kv {
                        if val.len() >= 6 {
                            out = out.replace(val, "[redacted]");
                        }
                    }
                }
            }
            if let Some(query) = parsed.query().filter(|q| !q.is_empty()) {
                for part in query.split('&') {
                    if let Some((_, val)) = part.split_once('=') {
                        if val.len() >= 6 {
                            out = out.replace(val, "[redacted]");
                        }
                    }
                }
                out = out.replace(&format!("?{query}"), "?[redacted]");
            }
        }
    }
    RE_INLINE_SECRET
        .replace_all(&out, "$1=[redacted]")
        .into_owned()
}

pub fn to_public_local_addon(addon: &LocalInstalledAddon) -> LocalInstalledAddon {
    let name = addon
        .manifest
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or(&addon.id);
    let (has_secret, masked_label) = analyze_addon_mask(&addon.manifest_url, name);
    let mut public = addon.clone();
    public.scope = "personal".into();
    public.has_secret_config = Some(has_secret);
    public.masked_label = Some(masked_label);
    public.urls_masked = Some(has_secret);
    if has_secret {
        public.manifest_url = String::new();
        public.base_url = String::new();
    }
    public
}

pub(super) fn cinemeta_needs_upgrade(manifest: &Value) -> bool {
    let Some(catalogs) = manifest.get("catalogs").and_then(|v| v.as_array()) else {
        return true;
    };
    let has_search = catalogs.iter().any(|c| {
        c.get("extra")
            .and_then(|e| e.as_array())
            .map(|extras| {
                extras
                    .iter()
                    .any(|x| x.get("name").and_then(|n| n.as_str()) == Some("search"))
            })
            .unwrap_or(false)
    });
    !has_search
}
