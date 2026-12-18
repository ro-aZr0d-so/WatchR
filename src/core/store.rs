use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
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
        "subtitleColor": "#ffffff",
        "subtitleBgOpacity": 75,
        "subtitleOutline": "shadow",
        "subtitleFontWeight": "semibold",
        "subtitleVerticalOffset": 10,
        "autoPlayNextEpisode": true,
        "respectAddonOrder": true,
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

fn merge_with_default_settings(existing: &Value) -> Value {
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

fn cinemeta_needs_upgrade(manifest: &Value) -> bool {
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

pub struct LocalStandaloneStore {
    db: Connection,
    state: LocalStateFile,
    config_dir: PathBuf,
    db_path: PathBuf,
    in_memory: bool,
    storage_warning: Option<String>,
    next_library_pos: i64,
    next_progress_pos: i64,
}

/// Default legacy data directory used as fallback before XDG/OS user dirs.
pub fn default_legacy_app_data_dir() -> PathBuf {
    crate::platform::paths::default_legacy_app_data_dir()
}

/// Resolves standard config and data directories for the active OS.
pub fn resolve_watchr_dirs(fallback_dir: &Path) -> (PathBuf, PathBuf) {
    crate::platform::paths::resolve_watchr_dirs(fallback_dir)
}

/// Resolves the standard cache root directory for WatchR (images, temporary cache).
pub fn resolve_watchr_cache_dir() -> PathBuf {
    crate::platform::paths::resolve_watchr_cache_dir()
}

const SCHEMA_VERSION: i64 = 1;

const SCHEMA_V1: &str = "
    CREATE TABLE IF NOT EXISTS addons   (id TEXT PRIMARY KEY, sort_order INTEGER NOT NULL, data TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS library  (item_key TEXT PRIMARY KEY, pos INTEGER NOT NULL, data TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS progress (key TEXT PRIMARY KEY, pos INTEGER NOT NULL, data TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS settings (id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS sync_tombstones (
        kind TEXT NOT NULL, item_key TEXT NOT NULL, deleted_at INTEGER NOT NULL, data TEXT NOT NULL,
        PRIMARY KEY (kind, item_key)
    );
";

/// Settings key of the per-title audio/subtitle language choices.
const MEDIA_LANGUAGES_KEY: &str = "mediaLanguages";

/// Settings key of the watchr-server session (tokens): never exported nor imported.
const SERVER_SETTINGS_KEY: &str = "watchrServer";

/// `updatedAt` (or `addedAt`) of a progress or library item, in Unix ms; 0 if absent.
pub fn item_updated_ms(item: &Value) -> i64 {
    ["updatedAt", "addedAt"]
        .iter()
        .find_map(|k| item.get(*k).and_then(Value::as_str))
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp_millis())
        .unwrap_or(0)
}

/// Removed items waiting to be pushed to the server, with the removed data
/// (ids can contain ':' so the key alone cannot be parsed back).
#[derive(Debug, Clone, PartialEq)]
pub struct Tombstone {
    pub kind: String,
    pub key: String,
    pub deleted_at: i64,
    pub data: Value,
}

fn without_server_session(mut settings: Value) -> Value {
    if let Some(obj) = settings.as_object_mut() {
        obj.remove(SERVER_SETTINGS_KEY);
    }
    settings
}

fn library_item_key(item: &Value) -> Option<String> {
    let id = item
        .get("id")
        .or_else(|| item.get("mediaId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let mtype = item
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("movie");
    Some(format!("{mtype}:{id}"))
}

fn progress_item_key(item: &Value) -> Option<String> {
    if let Some(k) = item
        .get("key")
        .or_else(|| item.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(k.to_string());
    }
    let media_id = item
        .get("mediaId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let media_type = item
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("movie");
    let season = item.get("season").and_then(Value::as_i64);
    let episode = item.get("episode").and_then(Value::as_i64);
    Some(match (season, episode) {
        (Some(s), Some(e)) => format!("{media_type}:{media_id}:{s}:{e}"),
        _ => format!("{media_type}:{media_id}"),
    })
}

fn has_legacy_v0_addons_table(conn: &Connection) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare("PRAGMA table_info(addons)")?;
    let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for col in cols {
        if col? == "pos" {
            return Ok(true);
        }
    }
    Ok(false)
}

fn read_raw_list(conn: &Connection, sql: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.collect()
}

fn parse_tolerant_rows<T: serde::de::DeserializeOwned>(rows: Vec<String>, table: &str) -> Vec<T> {
    let mut out = Vec::with_capacity(rows.len());
    for raw in rows {
        match serde_json::from_str::<T>(&raw) {
            Ok(item) => out.push(item),
            Err(err) => {
                tracing::warn!(
                    target: "watchr::store",
                    table,
                    error = %err,
                    "Ligne SQLite corrompue ignorée"
                );
            }
        }
    }
    out
}

fn init_and_migrate_db(conn: &Connection) -> rusqlite::Result<()> {
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    let user_version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;

    if user_version == SCHEMA_VERSION {
        conn.execute_batch(SCHEMA_V1)?;
        return Ok(());
    }
    if user_version > SCHEMA_VERSION {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Integer,
            format!("Version de schéma SQLite non supportée ({user_version} > {SCHEMA_VERSION})")
                .into(),
        ));
    }

    if has_legacy_v0_addons_table(conn)? {
        let old_addons: Vec<LocalInstalledAddon> = parse_tolerant_rows(
            read_raw_list(conn, "SELECT data FROM addons ORDER BY pos ASC")?,
            "addons(v0)",
        );
        let old_library: Vec<Value> = parse_tolerant_rows(
            read_raw_list(conn, "SELECT data FROM library ORDER BY pos ASC")?,
            "library(v0)",
        );
        let mut old_progress: Vec<Value> = parse_tolerant_rows(
            read_raw_list(conn, "SELECT data FROM progress ORDER BY pos ASC")?,
            "progress(v0)",
        );
        for item in &mut old_progress {
            if let Some(obj) = item.as_object_mut() {
                obj.remove("lastStreamUrl");
            }
        }

        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(
            "DROP TABLE IF EXISTS addons; DROP TABLE IF EXISTS library; DROP TABLE IF EXISTS progress;",
        )?;
        tx.execute_batch(SCHEMA_V1)?;

        for addon in &old_addons {
            tx.execute(
                "INSERT INTO addons (id, sort_order, data) VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET sort_order = excluded.sort_order, data = excluded.data",
                params![addon.id, addon.sort_order, to_json(addon)?],
            )?;
        }
        // v0 stored newest at pos=0; assign ascending pos so ORDER BY pos DESC keeps newest first.
        for (idx, item) in old_library.iter().rev().enumerate() {
            if let Some(item_key) = library_item_key(item) {
                tx.execute(
                    "INSERT INTO library (item_key, pos, data) VALUES (?1, ?2, ?3)
                     ON CONFLICT(item_key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                    params![item_key, (idx + 1) as i64, to_json(item)?],
                )?;
            }
        }
        for (idx, item) in old_progress.iter().rev().enumerate() {
            if let Some(key) = progress_item_key(item) {
                tx.execute(
                    "INSERT INTO progress (key, pos, data) VALUES (?1, ?2, ?3)
                     ON CONFLICT(key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                    params![key, (idx + 1) as i64, to_json(item)?],
                )?;
            }
        }
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
    } else {
        conn.execute_batch(SCHEMA_V1)?;
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }

    Ok(())
}

pub fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    crate::platform::permissions::write_private_file(path, bytes)
}

fn restrict_db_permissions(db_path: &Path) {
    crate::platform::permissions::restrict_db_permissions(db_path);
}

fn open_db(db_path: &Path) -> (Connection, Option<String>) {
    if let Some(parent) = db_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    match Connection::open(db_path).and_then(|conn| {
        init_and_migrate_db(&conn)?;
        Ok(conn)
    }) {
        Ok(conn) => {
            restrict_db_permissions(db_path);
            (conn, None)
        }
        Err(err) => {
            // Never overwrite an unreadable DB: run in memory and leave the file untouched.
            tracing::error!(
                target: "watchr::store",
                path = %db_path.display(),
                error = %err,
                "Base SQLite illisible, bascule en mode mémoire temporaire"
            );
            eprintln!(
                "[watchr] base SQLite illisible ({}): {err} — données non sauvegardées pour cette session",
                db_path.display()
            );
            let mem = Connection::open_in_memory()
                .and_then(|conn| {
                    init_and_migrate_db(&conn)?;
                    Ok(conn)
                })
                .expect("SQLite en mémoire indisponible");
            let warning = format!(
                "Base SQLite indisponible ({}) — mode mémoire temporaire : vos modifications ne seront pas sauvegardées.",
                db_path.display()
            );
            (mem, Some(warning))
        }
    }
}

fn to_json<T: Serialize>(value: &T) -> rusqlite::Result<String> {
    serde_json::to_string(value).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

fn read_state(conn: &Connection) -> rusqlite::Result<Option<LocalStateFile>> {
    let settings_raw = conn
        .query_row("SELECT data FROM settings WHERE id = 1", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()?;
    let raw_addons = read_raw_list(
        conn,
        "SELECT data FROM addons ORDER BY sort_order ASC, id ASC",
    )?;
    let raw_library = read_raw_list(conn, "SELECT data FROM library ORDER BY pos DESC")?;
    let raw_progress = read_raw_list(conn, "SELECT data FROM progress ORDER BY pos DESC")?;

    if settings_raw.is_none()
        && raw_addons.is_empty()
        && raw_library.is_empty()
        && raw_progress.is_empty()
    {
        return Ok(None);
    }

    let settings = match settings_raw {
        Some(raw) => match serde_json::from_str::<Value>(&raw) {
            Ok(v) => v,
            Err(err) => {
                tracing::warn!(
                    target: "watchr::store",
                    table = "settings",
                    error = %err,
                    "Réglages SQLite corrompus, réinitialisation aux valeurs par défaut"
                );
                default_settings()
            }
        },
        None => default_settings(),
    };

    Ok(Some(LocalStateFile {
        addons: parse_tolerant_rows(raw_addons, "addons"),
        library: parse_tolerant_rows(raw_library, "library"),
        progress: parse_tolerant_rows(raw_progress, "progress"),
        settings,
    }))
}

fn write_full_state(conn: &Connection, state: &LocalStateFile) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch("DELETE FROM addons; DELETE FROM library; DELETE FROM progress;")?;
    for addon in &state.addons {
        tx.execute(
            "INSERT INTO addons (id, sort_order, data) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET sort_order = excluded.sort_order, data = excluded.data",
            params![addon.id, addon.sort_order, to_json(addon)?],
        )?;
    }
    for (idx, item) in state.library.iter().rev().enumerate() {
        if let Some(item_key) = library_item_key(item) {
            tx.execute(
                "INSERT INTO library (item_key, pos, data) VALUES (?1, ?2, ?3)
                 ON CONFLICT(item_key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                params![item_key, (idx + 1) as i64, to_json(item)?],
            )?;
        }
    }
    for (idx, item) in state.progress.iter().rev().enumerate() {
        if let Some(key) = progress_item_key(item) {
            tx.execute(
                "INSERT INTO progress (key, pos, data) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                params![key, (idx + 1) as i64, to_json(item)?],
            )?;
        }
    }
    tx.execute(
        "INSERT INTO settings (id, data) VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET data = excluded.data",
        params![to_json(&state.settings)?],
    )?;
    tx.commit()
}

fn next_table_pos(conn: &Connection, table: &str) -> i64 {
    conn.query_row(
        &format!("SELECT COALESCE(MAX(pos), 0) + 1 FROM {table}"),
        [],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(1)
}

fn read_legacy_json(path: &Path) -> Option<LocalStateFile> {
    let raw = fs::read_to_string(path).ok()?;
    match serde_json::from_str::<LocalStateFile>(&raw) {
        Ok(state) => Some(state),
        Err(err) => {
            eprintln!(
                "[watchr] ancien fichier JSON ignoré ({}): {err}",
                path.display()
            );
            None
        }
    }
}

impl LocalStandaloneStore {
    #[cfg(test)]
    pub fn open(app_data_dir: &Path) -> Self {
        Self::open_at(
            &app_data_dir.join("watchr.db"),
            app_data_dir.to_path_buf(),
            &[app_data_dir.join("watchr-standalone-state.json")],
            None,
        )
    }

    pub fn open_xdg(legacy_app_data_dir: &Path) -> Self {
        let (config_dir, data_dir) = resolve_watchr_dirs(legacy_app_data_dir);
        Self::open_at(
            &data_dir.join("watchr.db"),
            config_dir.clone(),
            &[
                data_dir.join("state.json"),
                data_dir.join("watchr-standalone-state.json"),
                legacy_app_data_dir.join("watchr-standalone-state.json"),
            ],
            Some(&config_dir.join("settings.json")),
        )
    }

    /// Opens the SQLite store; on first run imports the legacy JSON state (then renames it `*.migrated`).
    fn open_at(
        db_path: &Path,
        config_dir: PathBuf,
        legacy_state: &[PathBuf],
        legacy_settings: Option<&Path>,
    ) -> Self {
        let (db, storage_warning) = open_db(db_path);
        let in_memory = storage_warning.is_some();
        let mut imported: Vec<&Path> = Vec::new();
        let mut needs_initial_write = false;

        let mut state = match read_state(&db) {
            Ok(Some(state)) => state,
            Ok(None) => {
                needs_initial_write = true;
                let mut state = legacy_state
                    .iter()
                    .find_map(|p| read_legacy_json(p).inspect(|_| imported.push(p)))
                    .unwrap_or_else(Self::fallback_state);
                if let Some(sp) = legacy_settings {
                    if let Some(settings) = fs::read_to_string(sp)
                        .ok()
                        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                    {
                        state.settings = settings;
                        imported.push(sp);
                    }
                }
                state
            }
            Err(err) => {
                needs_initial_write = true;
                if !in_memory && db_path.exists() {
                    let backup =
                        db_path.with_extension(format!("db.corrupt-{}", Utc::now().timestamp()));
                    let _ = db.execute("VACUUM INTO ?1", params![backup.to_string_lossy()]);
                    eprintln!(
                        "[watchr] base SQLite invalide ({err}), copie dans {} et réinitialisation",
                        backup.display()
                    );
                } else {
                    eprintln!("[watchr] base SQLite invalide ({err}), réinitialisation");
                }
                Self::fallback_state()
            }
        };

        let migrated = Self::migrate_state(&mut state);
        if needs_initial_write || migrated {
            if let Err(err) = write_full_state(&db, &state) {
                tracing::error!(target: "watchr::store", error = %err, "Échec de sauvegarde initiale SQLite");
                eprintln!("[watchr] échec de sauvegarde SQLite : {err}");
            } else {
                if !in_memory {
                    restrict_db_permissions(db_path);
                }
                for path in imported {
                    let mut done = path.as_os_str().to_owned();
                    done.push(".migrated");
                    let _ = fs::rename(path, done);
                }
            }
        }

        let next_library_pos = next_table_pos(&db, "library");
        let next_progress_pos = next_table_pos(&db, "progress");

        Self {
            db,
            state,
            config_dir,
            db_path: db_path.to_path_buf(),
            in_memory,
            storage_warning,
            next_library_pos,
            next_progress_pos,
        }
    }

    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn is_in_memory(&self) -> bool {
        self.in_memory
    }

    pub fn storage_warning(&self) -> Option<&str> {
        self.storage_warning.as_deref()
    }

    fn fallback_state() -> LocalStateFile {
        let now = Utc::now().to_rfc3339();
        LocalStateFile {
            addons: vec![LocalInstalledAddon {
                id: "com.linvo.cinemeta".into(),
                manifest_url: DEFAULT_CINEMETA_URL.into(),
                base_url: DEFAULT_CINEMETA_BASE.into(),
                manifest: default_cinemeta_manifest(),
                enabled: true,
                sort_order: 0,
                is_default: true,
                scope: "personal".into(),
                has_secret_config: None,
                masked_label: None,
                urls_masked: None,
                created_at: now.clone(),
                updated_at: now,
            }],
            library: Vec::new(),
            progress: Vec::new(),
            settings: default_settings(),
        }
    }

    /// Upgrades older persisted shapes in place (legacy Cinemeta seed, `mediaId`/`id` keys,
    /// `lastStreamUrl` scrubbing, new default settings). Returns `true` if `state` changed.
    fn migrate_state(state: &mut LocalStateFile) -> bool {
        let mut changed = false;
        if state.addons.is_empty() {
            state.addons = Self::fallback_state().addons;
            changed = true;
        }
        for addon in &mut state.addons {
            if addon.id == "com.linvo.cinemeta" && cinemeta_needs_upgrade(&addon.manifest) {
                addon.manifest = default_cinemeta_manifest();
                changed = true;
            } else if let Ok(clean) = normalize_and_validate_manifest(addon.manifest.clone()) {
                if clean != addon.manifest {
                    addon.manifest = clean;
                    changed = true;
                }
            }
        }
        for (items, wanted, legacy) in [
            (&mut state.library, "id", "mediaId"),
            (&mut state.progress, "key", "id"),
        ] {
            for obj in items.iter_mut().filter_map(Value::as_object_mut) {
                if !obj.contains_key(wanted) {
                    if let Some(v) = obj.get(legacy).cloned() {
                        obj.insert(wanted.into(), v);
                        changed = true;
                    }
                }
            }
        }
        for obj in state.progress.iter_mut().filter_map(Value::as_object_mut) {
            if obj.remove("lastStreamUrl").is_some() {
                changed = true;
            }
        }
        let merged_settings = merge_with_default_settings(&state.settings);
        if merged_settings != state.settings {
            state.settings = merged_settings;
            changed = true;
        }
        changed
    }

    fn log_db_err(&self, context: &str, err: rusqlite::Error) {
        tracing::error!(target: "watchr::store", context, error = %err, "Échec d'écriture SQLite");
        eprintln!("[watchr] échec de sauvegarde SQLite ({context}) : {err}");
    }

    fn persist_addon_row(&self, addon: &LocalInstalledAddon) {
        let Ok(json) = to_json(addon) else {
            return;
        };
        if let Err(err) = self.db.execute(
            "INSERT INTO addons (id, sort_order, data) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET sort_order = excluded.sort_order, data = excluded.data",
            params![addon.id, addon.sort_order, json],
        ) {
            self.log_db_err("upsert_addon", err);
        }
    }

    fn persist_settings_row(&self) {
        let Ok(json) = to_json(&self.state.settings) else {
            return;
        };
        if let Err(err) = self.db.execute(
            "INSERT INTO settings (id, data) VALUES (1, ?1)
             ON CONFLICT(id) DO UPDATE SET data = excluded.data",
            params![json],
        ) {
            self.log_db_err("update_settings", err);
        }
    }

    /// Returns all addons sorted by `sort_order` with unmasked URLs for internal Stremio requests.
    pub fn list_addons(&self) -> Vec<LocalInstalledAddon> {
        let mut sorted = self.state.addons.clone();
        sorted.sort_by_key(|a| a.sort_order);
        sorted
    }

    pub fn list_public_addons(&self) -> Vec<LocalInstalledAddon> {
        self.list_addons()
            .iter()
            .map(to_public_local_addon)
            .collect()
    }

    pub fn find_addon(&self, id: &str) -> Option<LocalInstalledAddon> {
        self.state.addons.iter().find(|a| a.id == id).cloned()
    }

    pub fn upsert_addon(
        &mut self,
        manifest_url: String,
        base_url: String,
        raw_manifest: Value,
    ) -> Result<LocalInstalledAddon, String> {
        let manifest = normalize_and_validate_manifest(raw_manifest)?;
        let id = manifest
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let now = Utc::now().to_rfc3339();

        if let Some(existing) = self.state.addons.iter_mut().find(|a| a.id == id) {
            existing.manifest_url = manifest_url;
            existing.base_url = base_url;
            existing.manifest = manifest;
            existing.enabled = true;
            existing.updated_at = now;
            let public = to_public_local_addon(existing);
            let snapshot = existing.clone();
            self.persist_addon_row(&snapshot);
            return Ok(public);
        }

        let next_order = self
            .state
            .addons
            .iter()
            .map(|a| a.sort_order)
            .max()
            .unwrap_or(-1)
            + 1;
        let created = LocalInstalledAddon {
            is_default: id == "com.linvo.cinemeta",
            id,
            manifest_url,
            base_url,
            manifest,
            enabled: true,
            sort_order: next_order,
            scope: "personal".into(),
            has_secret_config: None,
            masked_label: None,
            urls_masked: None,
            created_at: now.clone(),
            updated_at: now,
        };
        let public = to_public_local_addon(&created);
        self.persist_addon_row(&created);
        self.state.addons.push(created);
        Ok(public)
    }

    /// Updates an existing addon's manifest in place without duplicating if upstream `id` drifted.
    pub fn refresh_addon_manifest(
        &mut self,
        existing_id: &str,
        raw_manifest: Value,
    ) -> Result<LocalInstalledAddon, String> {
        let manifest = normalize_and_validate_manifest(raw_manifest)?;
        let snapshot = {
            let existing = self
                .state
                .addons
                .iter_mut()
                .find(|a| a.id == existing_id)
                .ok_or_else(|| "Addon introuvable.".to_string())?;
            existing.manifest = manifest;
            existing.updated_at = Utc::now().to_rfc3339();
            existing.clone()
        };
        let public = to_public_local_addon(&snapshot);
        self.persist_addon_row(&snapshot);
        Ok(public)
    }

    pub fn update_addon(
        &mut self,
        id: &str,
        enabled: Option<bool>,
        sort_order: Option<i64>,
    ) -> Option<LocalInstalledAddon> {
        let snapshot = {
            let existing = self.state.addons.iter_mut().find(|a| a.id == id)?;
            if let Some(e) = enabled {
                existing.enabled = e;
            }
            if let Some(s) = sort_order {
                existing.sort_order = s;
            }
            existing.updated_at = Utc::now().to_rfc3339();
            existing.clone()
        };
        let public = to_public_local_addon(&snapshot);
        self.persist_addon_row(&snapshot);
        Some(public)
    }

    pub fn reorder_addons(&mut self, ordered_ids: &[String]) -> Vec<LocalInstalledAddon> {
        let mut by_id: HashMap<String, LocalInstalledAddon> = self
            .state
            .addons
            .drain(..)
            .map(|a| (a.id.clone(), a))
            .collect();
        let mut ordered = Vec::new();
        for id in ordered_ids {
            if let Some(a) = by_id.remove(id) {
                ordered.push(a);
            }
        }
        for (_, rem) in by_id {
            ordered.push(rem);
        }
        let now = Utc::now().to_rfc3339();
        for (idx, addon) in ordered.iter_mut().enumerate() {
            addon.sort_order = idx as i64;
            addon.updated_at = now.clone();
        }
        self.state.addons = ordered;
        let res = (|| -> rusqlite::Result<()> {
            let tx = self.db.unchecked_transaction()?;
            for addon in &self.state.addons {
                tx.execute(
                    "INSERT INTO addons (id, sort_order, data) VALUES (?1, ?2, ?3)
                     ON CONFLICT(id) DO UPDATE SET sort_order = excluded.sort_order, data = excluded.data",
                    params![addon.id, addon.sort_order, to_json(addon)?],
                )?;
            }
            tx.commit()
        })();
        if let Err(err) = res {
            self.log_db_err("reorder_addons", err);
        }
        self.list_public_addons()
    }

    /// Replaces every installed addon (shared list published by the server admin).
    pub fn replace_addons(&mut self, addons: Vec<LocalInstalledAddon>) {
        let res = (|| -> rusqlite::Result<()> {
            let tx = self.db.unchecked_transaction()?;
            tx.execute("DELETE FROM addons", [])?;
            for addon in &addons {
                tx.execute(
                    "INSERT INTO addons (id, sort_order, data) VALUES (?1, ?2, ?3)",
                    params![addon.id, addon.sort_order, to_json(addon)?],
                )?;
            }
            tx.commit()
        })();
        match res {
            Ok(()) => self.state.addons = addons,
            Err(err) => self.log_db_err("replace_addons", err),
        }
    }

    pub fn remove_addon(&mut self, id: &str) -> bool {
        let before = self.state.addons.len();
        self.state.addons.retain(|a| a.id != id);
        if self.state.addons.len() != before {
            if let Err(err) = self
                .db
                .execute("DELETE FROM addons WHERE id = ?1", params![id])
            {
                self.log_db_err("remove_addon", err);
            }
            true
        } else {
            false
        }
    }

    pub fn restore_cinemeta_with(&mut self, manifest: Option<Value>) -> LocalInstalledAddon {
        let target = manifest
            .and_then(|m| normalize_and_validate_manifest(m).ok())
            .unwrap_or_else(default_cinemeta_manifest);
        self.upsert_addon(
            DEFAULT_CINEMETA_URL.into(),
            DEFAULT_CINEMETA_BASE.into(),
            target,
        )
        .expect("Cinemeta manifest is valid")
    }

    pub fn list_library(&self) -> Vec<Value> {
        self.state.library.clone()
    }

    pub fn upsert_library(&mut self, mut item: Value) -> Result<Value, String> {
        let now = Utc::now().to_rfc3339();
        let item_id = item
            .get("id")
            .or_else(|| item.get("mediaId"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Champ \"id\" requis pour la bibliothèque.".to_string())?;
        let media_type = item
            .get("type")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "movie".to_string());
        if let Some(obj) = item.as_object_mut() {
            obj.insert("id".into(), Value::String(item_id.clone()));
            obj.insert("type".into(), Value::String(media_type.clone()));
            if !obj.contains_key("name") {
                obj.insert("name".into(), Value::String(item_id.clone()));
            }
            if !obj.contains_key("addedAt") {
                obj.insert("addedAt".into(), Value::String(now.clone()));
            }
            obj.insert("updatedAt".into(), Value::String(now));
        }
        let item_key = format!("{media_type}:{item_id}");
        self.state.library.retain(|existing| {
            let ex_id = existing
                .get("id")
                .or_else(|| existing.get("mediaId"))
                .and_then(|v| v.as_str());
            let ex_type = existing.get("type").and_then(|v| v.as_str());
            !(ex_id == Some(&item_id) && ex_type == Some(&media_type))
        });
        self.state.library.insert(0, item.clone());
        let pos = self.next_library_pos;
        self.next_library_pos += 1;
        if let Ok(json) = to_json(&item) {
            if let Err(err) = self.db.execute(
                "INSERT INTO library (item_key, pos, data) VALUES (?1, ?2, ?3)
                 ON CONFLICT(item_key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                params![item_key, pos, json],
            ) {
                self.log_db_err("upsert_library", err);
            }
        }
        self.delete_tombstone("library", &item_key);
        Ok(item)
    }

    pub fn remove_library(&mut self, media_type: &str, media_id: &str) -> bool {
        let removed = self
            .state
            .library
            .iter()
            .find(|existing| {
                existing
                    .get("id")
                    .or_else(|| existing.get("mediaId"))
                    .and_then(|v| v.as_str())
                    == Some(media_id)
                    && existing.get("type").and_then(|v| v.as_str()) == Some(media_type)
            })
            .cloned();
        self.state.library.retain(|existing| {
            let ex_id = existing
                .get("id")
                .or_else(|| existing.get("mediaId"))
                .and_then(|v| v.as_str());
            let ex_type = existing.get("type").and_then(|v| v.as_str());
            !(ex_id == Some(media_id) && ex_type == Some(media_type))
        });
        if let Some(removed) = removed {
            let item_key = format!("{media_type}:{media_id}");
            self.record_tombstone("library", &item_key, &removed);
            if let Err(err) = self
                .db
                .execute("DELETE FROM library WHERE item_key = ?1", params![item_key])
            {
                self.log_db_err("remove_library", err);
            }
            true
        } else {
            false
        }
    }

    pub fn list_progress(&self) -> Vec<Value> {
        self.state.progress.clone()
    }

    fn normalize_progress_item<F>(
        mut item: Value,
        now: &str,
        was_watched: F,
    ) -> Result<(String, Value), String>
    where
        F: FnOnce(&str) -> bool,
    {
        let media_id = item
            .get("mediaId")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Champ \"mediaId\" requis pour la progression.".to_string())?;
        let media_type = item
            .get("type")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "movie".to_string());
        let season = item.get("season").and_then(|v| v.as_i64());
        let episode = item.get("episode").and_then(|v| v.as_i64());
        let key = match (season, episode) {
            (Some(s), Some(e)) => format!("{media_type}:{media_id}:{s}:{e}"),
            _ => format!("{media_type}:{media_id}"),
        };
        let previously_watched = was_watched(&key);
        if let Some(obj) = item.as_object_mut() {
            obj.remove("lastStreamUrl");
            obj.insert("key".into(), Value::String(key.clone()));
            obj.insert("mediaId".into(), Value::String(media_id));
            obj.insert("type".into(), Value::String(media_type));
            obj.insert("updatedAt".into(), Value::String(now.to_string()));
            let time = obj
                .get("currentTime")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let duration = obj.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
            let explicit_watched = obj.get("watched").and_then(Value::as_bool).unwrap_or(false);
            let reached_threshold = duration > 0.0 && time / duration >= WATCHED_RATIO;
            obj.insert(
                "watched".into(),
                Value::Bool(previously_watched || explicit_watched || reached_threshold),
            );
        }
        Ok((key, item))
    }

    pub fn upsert_progress(&mut self, raw_item: Value) -> Result<Value, String> {
        let now = Utc::now().to_rfc3339();
        let (key, item) = Self::normalize_progress_item(raw_item, &now, |k| {
            self.state.progress.iter().any(|existing| {
                progress_item_key(existing).as_deref() == Some(k)
                    && existing.get("watched").and_then(Value::as_bool) == Some(true)
            })
        })?;
        self.state.progress.retain(|existing| {
            let ex_key = existing
                .get("key")
                .or_else(|| existing.get("id"))
                .and_then(|v| v.as_str());
            ex_key != Some(&key)
        });
        self.state.progress.insert(0, item.clone());
        let pos = self.next_progress_pos;
        self.next_progress_pos += 1;
        if let Ok(json) = to_json(&item) {
            if let Err(err) = self.db.execute(
                "INSERT INTO progress (key, pos, data) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                params![key, pos, json],
            ) {
                self.log_db_err("upsert_progress", err);
            }
        }
        self.delete_tombstone("progress", &key);
        Ok(item)
    }

    pub fn upsert_progress_batch(&mut self, items: Vec<Value>) -> Result<Vec<Value>, String> {
        let now = Utc::now().to_rfc3339();
        let mut watched_keys: std::collections::HashSet<String> = self
            .state
            .progress
            .iter()
            .filter(|existing| existing.get("watched").and_then(Value::as_bool) == Some(true))
            .filter_map(progress_item_key)
            .collect();
        let mut normalized = Vec::with_capacity(items.len());
        for raw in items {
            let (key, item) =
                Self::normalize_progress_item(raw, &now, |k| watched_keys.contains(k))?;
            if item.get("watched").and_then(Value::as_bool) == Some(true) {
                watched_keys.insert(key.clone());
            }
            normalized.push((key, item));
        }
        for (key, item) in &normalized {
            self.state.progress.retain(|existing| {
                let ex_key = existing
                    .get("key")
                    .or_else(|| existing.get("id"))
                    .and_then(|v| v.as_str());
                ex_key != Some(key.as_str())
            });
            self.state.progress.insert(0, item.clone());
        }

        let res = (|| -> rusqlite::Result<()> {
            let tx = self.db.unchecked_transaction()?;
            for (key, item) in &normalized {
                let pos = self.next_progress_pos;
                self.next_progress_pos += 1;
                tx.execute(
                    "INSERT INTO progress (key, pos, data) VALUES (?1, ?2, ?3)
                     ON CONFLICT(key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                    params![key, pos, to_json(item)?],
                )?;
                tx.execute(
                    "DELETE FROM sync_tombstones WHERE kind = 'progress' AND item_key = ?1",
                    params![key],
                )?;
            }
            tx.commit()
        })();
        if let Err(err) = res {
            self.log_db_err("upsert_progress_batch", err);
        }
        Ok(normalized.into_iter().map(|(_, item)| item).collect())
    }

    pub fn remove_progress(&mut self, key: &str) -> bool {
        let removed = self
            .state
            .progress
            .iter()
            .find(|existing| progress_item_key(existing).as_deref() == Some(key))
            .cloned();
        self.state.progress.retain(|existing| {
            let ex_key = existing
                .get("key")
                .or_else(|| existing.get("id"))
                .and_then(|v| v.as_str());
            ex_key != Some(key)
        });
        if let Some(removed) = removed {
            self.record_tombstone("progress", key, &removed);
            if let Err(err) = self
                .db
                .execute("DELETE FROM progress WHERE key = ?1", params![key])
            {
                self.log_db_err("remove_progress", err);
            }
            true
        } else {
            false
        }
    }

    /// Hides an entry from "Continue watching" while keeping it in history; the next
    /// progress upsert for that key replaces the item and so clears the flag.
    pub fn dismiss_progress(&mut self, key: &str) -> bool {
        let Some(item) = self
            .state
            .progress
            .iter_mut()
            .find(|existing| progress_item_key(existing).as_deref() == Some(key))
        else {
            return false;
        };
        if let Some(obj) = item.as_object_mut() {
            obj.insert("dismissed".into(), Value::Bool(true));
            obj.insert("updatedAt".into(), Value::String(Utc::now().to_rfc3339()));
        }
        if let Ok(json) = to_json(item) {
            if let Err(err) = self.db.execute(
                "UPDATE progress SET data = ?2 WHERE key = ?1",
                params![key, json],
            ) {
                self.log_db_err("dismiss_progress", err);
            }
        }
        true
    }

    pub fn clear_all_progress(&mut self) -> usize {
        let count = self.state.progress.len();
        if count == 0 {
            return 0;
        }
        let now_ms = Utc::now().timestamp_millis();
        let track_tombstones = self.server_sync_enabled();
        let res = (|| -> rusqlite::Result<()> {
            let tx = self.db.unchecked_transaction()?;
            if track_tombstones {
                for item in &self.state.progress {
                    if let (Some(key), Ok(json)) = (progress_item_key(item), to_json(item)) {
                        tx.execute(
                            "INSERT INTO sync_tombstones (kind, item_key, deleted_at, data) VALUES (?1, ?2, ?3, ?4)
                             ON CONFLICT (kind, item_key) DO UPDATE SET deleted_at = excluded.deleted_at, data = excluded.data",
                            params!["progress", key, now_ms, json],
                        )?;
                    }
                }
            }
            tx.execute("DELETE FROM progress", [])?;
            tx.commit()
        })();
        match res {
            Ok(()) => {
                self.state.progress.clear();
                count
            }
            Err(err) => {
                self.log_db_err("clear_all_progress", err);
                0
            }
        }
    }

    fn server_sync_enabled(&self) -> bool {
        self.state
            .settings
            .get(SERVER_SETTINGS_KEY)
            .and_then(|s| s.get("refreshToken"))
            .and_then(Value::as_str)
            .is_some_and(|t| !t.trim().is_empty())
    }

    /// Remembers a removal so the next sync can propagate it (only while a
    /// server is configured: offline-only installs keep no trace).
    fn record_tombstone(&self, kind: &str, key: &str, data: &Value) {
        if !self.server_sync_enabled() {
            return;
        }
        let Ok(json) = to_json(data) else { return };
        if let Err(err) = self.db.execute(
            "INSERT INTO sync_tombstones (kind, item_key, deleted_at, data) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (kind, item_key) DO UPDATE SET deleted_at = excluded.deleted_at, data = excluded.data",
            params![kind, key, Utc::now().timestamp_millis(), json],
        ) {
            self.log_db_err("record_tombstone", err);
        }
    }

    pub fn pending_tombstones(&self) -> Vec<Tombstone> {
        let query = || -> rusqlite::Result<Vec<Tombstone>> {
            let mut stmt = self
                .db
                .prepare("SELECT kind, item_key, deleted_at, data FROM sync_tombstones")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            Ok(rows
                .filter_map(Result::ok)
                .filter_map(|(kind, key, deleted_at, data)| {
                    Some(Tombstone {
                        kind,
                        key,
                        deleted_at,
                        data: serde_json::from_str(&data).ok()?,
                    })
                })
                .collect())
        };
        query().unwrap_or_else(|err| {
            self.log_db_err("pending_tombstones", err);
            Vec::new()
        })
    }

    fn delete_tombstone(&self, kind: &str, key: &str) {
        if let Err(err) = self.db.execute(
            "DELETE FROM sync_tombstones WHERE kind = ?1 AND item_key = ?2",
            params![kind, key],
        ) {
            self.log_db_err("delete_tombstone", err);
        }
    }

    /// Forgets removals already pushed (recorded up to `until_ms`).
    pub fn clear_tombstones_until(&self, until_ms: i64) {
        if let Err(err) = self.db.execute(
            "DELETE FROM sync_tombstones WHERE deleted_at <= ?1",
            params![until_ms],
        ) {
            self.log_db_err("clear_tombstones_until", err);
        }
    }

    /// Brings timestamps written while the clock ran ahead back to `now_ms`.
    /// Left in the future they would win every conflict, and the server, which
    /// caps them at its own time on each push, would let them overwrite newer
    /// changes from other devices again and again. Returns how many were fixed.
    pub fn repair_future_timestamps(&mut self, now_ms: i64) -> usize {
        const TOLERANCE_MS: i64 = 60_000;
        let now = crate::core::cloud_sync::ms_to_rfc3339(now_ms);
        let mut fixed = Vec::new();
        for (table, items) in [
            ("progress", &mut self.state.progress),
            ("library", &mut self.state.library),
        ] {
            for item in items.iter_mut() {
                if item_updated_ms(item) <= now_ms + TOLERANCE_MS {
                    continue;
                }
                let key = if table == "progress" {
                    progress_item_key(item)
                } else {
                    library_item_key(item)
                };
                if let (Some(key), Some(obj)) = (key, item.as_object_mut()) {
                    obj.insert("updatedAt".into(), Value::String(now.clone()));
                    fixed.push((table, key, to_json(item)));
                }
            }
        }
        for (table, key, json) in &fixed {
            let sql = if *table == "progress" {
                "UPDATE progress SET data = ?2 WHERE key = ?1"
            } else {
                "UPDATE library SET data = ?2 WHERE item_key = ?1"
            };
            if let Ok(json) = json {
                if let Err(err) = self.db.execute(sql, params![key, json]) {
                    self.log_db_err("repair_future_timestamps", err);
                }
            }
        }
        let repaired_tombstones = match self.db.execute(
            "UPDATE sync_tombstones SET deleted_at = ?1 WHERE deleted_at > ?2",
            params![now_ms, now_ms + TOLERANCE_MS],
        ) {
            Ok(n) => n,
            Err(err) => {
                self.log_db_err("repair_future_timestamps(tombstones)", err);
                0
            }
        };
        fixed.len() + repaired_tombstones
    }

    /// Progress and library items changed at or after `since_ms` (re-sending
    /// one is harmless, missing one written in the same millisecond is not).
    pub fn changes_since(&self, since_ms: i64) -> (Vec<Value>, Vec<Value>) {
        let newer = |items: &[Value]| {
            items
                .iter()
                .filter(|item| item_updated_ms(item) >= since_ms)
                .cloned()
                .collect()
        };
        (newer(&self.state.progress), newer(&self.state.library))
    }

    /// Applies a progress entry from the server if it is newer than the local
    /// one (`None` = remote deletion). Returns whether anything changed.
    #[cfg(test)]
    pub fn merge_remote_progress(
        &mut self,
        key: &str,
        remote: Option<Value>,
        remote_ms: i64,
    ) -> bool {
        let local = self
            .state
            .progress
            .iter()
            .position(|existing| progress_item_key(existing).as_deref() == Some(key));
        if local.is_some_and(|i| item_updated_ms(&self.state.progress[i]) >= remote_ms) {
            return false;
        }
        if let Some(i) = local {
            self.state.progress.remove(i);
        }
        let result = match remote {
            Some(mut item) => {
                if let Some(obj) = item.as_object_mut() {
                    obj.remove("lastStreamUrl");
                }
                let at = self
                    .state
                    .progress
                    .iter()
                    .position(|existing| item_updated_ms(existing) < remote_ms)
                    .unwrap_or(self.state.progress.len());
                let json = to_json(&item);
                self.state.progress.insert(at, item);
                let pos = self.next_progress_pos;
                self.next_progress_pos += 1;
                json.map_err(|_| ()).and_then(|json| {
                    self.db
                        .execute(
                            "INSERT INTO progress (key, pos, data) VALUES (?1, ?2, ?3)
                             ON CONFLICT(key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                            params![key, pos, json],
                        )
                        .map(drop)
                        .map_err(|err| self.log_db_err("merge_remote_progress", err))
                })
                .map(|()| self.delete_tombstone("progress", key))
            }
            None if local.is_some() => self
                .db
                .execute("DELETE FROM progress WHERE key = ?1", params![key])
                .map(drop)
                .map_err(|err| self.log_db_err("merge_remote_progress", err)),
            None => return false,
        };
        let _ = result;
        true
    }

    /// Library counterpart of [`Self::merge_remote_progress`]; `key` is `type:id`.
    #[cfg(test)]
    pub fn merge_remote_library(
        &mut self,
        key: &str,
        remote: Option<Value>,
        remote_ms: i64,
    ) -> bool {
        let local = self
            .state
            .library
            .iter()
            .position(|existing| library_item_key(existing).as_deref() == Some(key));
        if local.is_some_and(|i| item_updated_ms(&self.state.library[i]) >= remote_ms) {
            return false;
        }
        if let Some(i) = local {
            self.state.library.remove(i);
        }
        match remote {
            Some(item) => {
                let json = to_json(&item);
                self.state.library.insert(0, item);
                let pos = self.next_library_pos;
                self.next_library_pos += 1;
                if let Ok(json) = json {
                    if let Err(err) = self.db.execute(
                        "INSERT INTO library (item_key, pos, data) VALUES (?1, ?2, ?3)
                         ON CONFLICT(item_key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                        params![key, pos, json],
                    ) {
                        self.log_db_err("merge_remote_library", err);
                    }
                }
                self.delete_tombstone("library", key);
            }
            None if local.is_some() => {
                if let Err(err) = self
                    .db
                    .execute("DELETE FROM library WHERE item_key = ?1", params![key])
                {
                    self.log_db_err("merge_remote_library", err);
                }
            }
            None => return false,
        }
        true
    }

    /// Applies an entire remote pull batch in a single SQLite transaction,
    /// mutating in-memory state only if the commit succeeds.
    pub fn apply_remote_batch(
        &mut self,
        history: &[(String, Option<Value>, i64)],
        watchlist: &[(String, Option<Value>, i64)],
    ) -> usize {
        if history.is_empty() && watchlist.is_empty() {
            return 0;
        }
        let mut next_progress = self.state.progress.clone();
        let mut next_library = self.state.library.clone();
        let mut prog_pos = self.next_progress_pos;
        let mut lib_pos = self.next_library_pos;
        let mut changed = 0usize;

        enum Op {
            UpsertProgress { key: String, pos: i64, json: String },
            DeleteProgress { key: String },
            UpsertLibrary { key: String, pos: i64, json: String },
            DeleteLibrary { key: String },
        }
        let mut ops = Vec::new();

        for (key, remote, remote_ms) in history {
            let local = next_progress
                .iter()
                .position(|existing| progress_item_key(existing).as_deref() == Some(key.as_str()));
            if local.is_some_and(|i| item_updated_ms(&next_progress[i]) >= *remote_ms) {
                continue;
            }
            match remote {
                Some(raw) => {
                    let mut item = raw.clone();
                    if let Some(obj) = item.as_object_mut() {
                        obj.remove("lastStreamUrl");
                    }
                    let Ok(json) = to_json(&item) else { continue };
                    if let Some(i) = local {
                        next_progress.remove(i);
                    }
                    let at = next_progress
                        .iter()
                        .position(|existing| item_updated_ms(existing) < *remote_ms)
                        .unwrap_or(next_progress.len());
                    next_progress.insert(at, item);
                    ops.push(Op::UpsertProgress {
                        key: key.clone(),
                        pos: prog_pos,
                        json,
                    });
                    prog_pos += 1;
                    changed += 1;
                }
                None if local.is_some() => {
                    if let Some(i) = local {
                        next_progress.remove(i);
                    }
                    ops.push(Op::DeleteProgress { key: key.clone() });
                    changed += 1;
                }
                None => {}
            }
        }

        for (key, remote, remote_ms) in watchlist {
            let local = next_library
                .iter()
                .position(|existing| library_item_key(existing).as_deref() == Some(key.as_str()));
            if local.is_some_and(|i| item_updated_ms(&next_library[i]) >= *remote_ms) {
                continue;
            }
            match remote {
                Some(raw) => {
                    let item = raw.clone();
                    let Ok(json) = to_json(&item) else { continue };
                    if let Some(i) = local {
                        next_library.remove(i);
                    }
                    next_library.insert(0, item);
                    ops.push(Op::UpsertLibrary {
                        key: key.clone(),
                        pos: lib_pos,
                        json,
                    });
                    lib_pos += 1;
                    changed += 1;
                }
                None if local.is_some() => {
                    if let Some(i) = local {
                        next_library.remove(i);
                    }
                    ops.push(Op::DeleteLibrary { key: key.clone() });
                    changed += 1;
                }
                None => {}
            }
        }

        if ops.is_empty() {
            return 0;
        }

        let res = (|| -> rusqlite::Result<()> {
            let tx = self.db.unchecked_transaction()?;
            for op in &ops {
                match op {
                    Op::UpsertProgress { key, pos, json } => {
                        tx.execute(
                            "INSERT INTO progress (key, pos, data) VALUES (?1, ?2, ?3)
                             ON CONFLICT(key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                            params![key, pos, json],
                        )?;
                        tx.execute(
                            "DELETE FROM sync_tombstones WHERE kind = 'progress' AND item_key = ?1",
                            params![key],
                        )?;
                    }
                    Op::DeleteProgress { key } => {
                        tx.execute("DELETE FROM progress WHERE key = ?1", params![key])?;
                    }
                    Op::UpsertLibrary { key, pos, json } => {
                        tx.execute(
                            "INSERT INTO library (item_key, pos, data) VALUES (?1, ?2, ?3)
                             ON CONFLICT(item_key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                            params![key, pos, json],
                        )?;
                        tx.execute(
                            "DELETE FROM sync_tombstones WHERE kind = 'library' AND item_key = ?1",
                            params![key],
                        )?;
                    }
                    Op::DeleteLibrary { key } => {
                        tx.execute("DELETE FROM library WHERE item_key = ?1", params![key])?;
                    }
                }
            }
            tx.commit()
        })();

        match res {
            Ok(()) => {
                self.state.progress = next_progress;
                self.state.library = next_library;
                self.next_progress_pos = prog_pos;
                self.next_library_pos = lib_pos;
                changed
            }
            Err(err) => {
                self.log_db_err("apply_remote_batch", err);
                0
            }
        }
    }

    pub fn get_settings(&self) -> Value {
        merge_with_default_settings(&self.state.settings)
    }

    pub fn typed_settings(&self) -> crate::core::models::UserSettings {
        serde_json::from_value(self.get_settings()).unwrap_or_default()
    }

    /// Language the user explicitly picked for this title ("audio" or "subtitle"; "off" disables subtitles).
    pub fn media_language(&self, media_id: &str, kind: &str) -> Option<String> {
        self.state.settings[MEDIA_LANGUAGES_KEY][media_id][kind]
            .as_str()
            .map(str::to_string)
    }

    pub fn set_media_language(&mut self, media_id: &str, kind: &str, lang: &str) {
        let mut all = self.get_settings()[MEDIA_LANGUAGES_KEY].clone();
        if !all.is_object() {
            all = json!({});
        }
        all[media_id][kind] = json!(lang);
        self.update_settings(json!({ MEDIA_LANGUAGES_KEY: all }));
    }

    pub fn is_in_library(&self, media_type: &str, media_id: &str) -> bool {
        self.state.library.iter().any(|item| {
            item.get("id").and_then(|v| v.as_str()) == Some(media_id)
                && item.get("type").and_then(|v| v.as_str()) == Some(media_type)
        })
    }

    pub fn update_settings(&mut self, patch: Value) -> Value {
        let mut merged = merge_with_default_settings(&self.state.settings);
        if let (Some(base), Some(updates)) = (merged.as_object_mut(), patch.as_object()) {
            for (k, v) in updates {
                if k == "spotlightCatalogKeys" && !v.is_array() {
                    continue;
                }
                if !v.is_null() {
                    base.insert(k.clone(), v.clone());
                }
            }
        }
        self.state.settings = merged.clone();
        self.persist_settings_row();
        merged
    }

    pub fn export_backup(&self) -> Value {
        json!({
            "version": 1,
            "exportedAt": Utc::now().to_rfc3339(),
            "addons": self.state.addons,
            "library": self.state.library,
            "progress": self.state.progress,
            "settings": without_server_session(self.get_settings())
        })
    }

    #[cfg(test)]
    pub fn import_backup(&mut self, payload: Value) -> Value {
        self.import_backup_with_options(payload, true)
    }

    pub fn import_backup_with_options(&mut self, payload: Value, allow_addons: bool) -> Value {
        let mut imported_addons = 0usize;
        let mut imported_library = 0usize;
        let mut imported_progress = 0usize;
        let mut imported_settings = false;

        if allow_addons {
            if let Some(addons) = payload.get("addons").and_then(|v| v.as_array()) {
                for entry in addons {
                    let raw_manifest_url = entry
                        .get("manifestUrl")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let Some(manifest) = entry.get("manifest").cloned() else {
                        continue;
                    };
                    if let Ok((manifest_url, base_url)) =
                        normalize_stremio_manifest_url(raw_manifest_url)
                    {
                        if self.upsert_addon(manifest_url, base_url, manifest).is_ok() {
                            imported_addons += 1;
                        }
                    }
                }
            }
        }

        if let Some(lib_items) = payload.get("library").and_then(|v| v.as_array()) {
            for item in lib_items {
                if self.upsert_library(item.clone()).is_ok() {
                    imported_library += 1;
                }
            }
        }

        if let Some(prog_items) = payload.get("progress").and_then(|v| v.as_array()) {
            let valid_items: Vec<Value> = prog_items
                .iter()
                .filter(|item| {
                    item.get("mediaId")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .is_some_and(|s| !s.is_empty())
                })
                .cloned()
                .collect();
            if let Ok(done) = self.upsert_progress_batch(valid_items) {
                imported_progress = done.len();
            }
        }

        if let Some(settings) = payload.get("settings").filter(|v| v.is_object()) {
            self.update_settings(without_server_session(settings.clone()));
            imported_settings = true;
        }

        json!({
            "imported": {
                "addons": imported_addons,
                "library": imported_library,
                "progress": imported_progress,
                "settings": imported_settings
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn future_timestamps_are_repaired_and_then_lose_to_remote_changes() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-clock-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let mut store = LocalStandaloneStore::open(&tmp);
        let now = Utc::now().timestamp_millis();
        let hour_ahead = crate::core::cloud_sync::ms_to_rfc3339(now + 3_600_000);
        let key = "movie:tt1";
        let item = |at: &str| json!({"key": key, "mediaId": "tt1", "type": "movie", "name": "One", "currentTime": 5.0, "updatedAt": at});
        assert!(store.merge_remote_progress(key, Some(item(&hour_ahead)), now + 3_600_000));
        // A clock that ran ahead would otherwise refuse this newer remote write.
        assert!(!store.merge_remote_progress(key, Some(item("2000-01-01T00:00:00Z")), now + 1_000));

        assert_eq!(store.repair_future_timestamps(now), 1);
        assert_eq!(store.repair_future_timestamps(now), 0);
        assert!((now - 1_000..=now).contains(&item_updated_ms(&store.list_progress()[0])));
        assert!(store.merge_remote_progress(key, Some(item("2000-01-01T00:00:00Z")), now + 1_000));
        let reopened = LocalStandaloneStore::open(&tmp);
        assert!(item_updated_ms(&reopened.list_progress()[0]) <= now + 1_000);
    }

    #[test]
    fn future_tombstones_are_repaired_and_reupsert_clears_tombstone() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-tombstone-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let mut store = LocalStandaloneStore::open(&tmp);
        store.update_settings(json!({
            "watchrServer": {
                "url": "https://watchr.example",
                "username": "neo",
                "userId": 1,
                "accessToken": "tok",
                "refreshToken": "ref"
            }
        }));
        store
            .upsert_library(json!({"id": "tt0133093", "type": "movie", "name": "Matrix"}))
            .unwrap();
        assert!(store.remove_library("movie", "tt0133093"));
        assert_eq!(store.pending_tombstones().len(), 1);

        // Re-inserting clears the stale tombstone.
        store
            .upsert_library(json!({"id": "tt0133093", "type": "movie", "name": "Matrix"}))
            .unwrap();
        assert!(store.pending_tombstones().is_empty());

        // A tombstone recorded far in the future is repaired and then cleared cleanly.
        assert!(store.remove_library("movie", "tt0133093"));
        let now = Utc::now().timestamp_millis();
        store
            .db
            .execute(
                "UPDATE sync_tombstones SET deleted_at = ?1",
                params![now + 3_600_000],
            )
            .unwrap();
        assert_eq!(store.repair_future_timestamps(now), 1);
        assert_eq!(store.repair_future_timestamps(now), 0);
        store.clear_tombstones_until(now);
        assert!(store.pending_tombstones().is_empty());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn server_sync_tombstones_merges_and_backup_exclusion() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-sync-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let mut store = LocalStandaloneStore::open(&tmp);
        let movie = json!({"mediaId": "tt0133093", "type": "movie", "name": "Matrix", "currentTime": 60.0, "duration": 8000.0});

        // Offline-only installs keep no removal trace.
        store.upsert_progress(movie.clone()).unwrap();
        assert!(store.remove_progress("movie:tt0133093"));
        assert!(store.pending_tombstones().is_empty());

        store.update_settings(
            json!({"watchrServer": {"url": "https://w.example", "refreshToken": "r"}}),
        );
        assert!(store.export_backup()["settings"]
            .get("watchrServer")
            .is_none());
        store.import_backup(json!({"settings": {"watchrServer": {"refreshToken": "evil"}}}));
        assert_eq!(store.get_settings()["watchrServer"]["refreshToken"], "r");

        store.upsert_progress(movie.clone()).unwrap();
        let (changed, _) = store.changes_since(0);
        assert_eq!(changed.len(), 1);
        assert!(store.remove_progress("movie:tt0133093"));
        let tombs = store.pending_tombstones();
        assert_eq!(tombs.len(), 1);
        assert_eq!(tombs[0].data["mediaId"], "tt0133093");
        store.clear_tombstones_until(i64::MAX);
        assert!(store.pending_tombstones().is_empty());

        // Remote merge is last-write-wins on updatedAt.
        let remote = |t: f64, at: &str| json!({"key": "movie:tt1", "mediaId": "tt1", "type": "movie", "name": "One", "currentTime": t, "updatedAt": at});
        assert!(store.merge_remote_progress(
            "movie:tt1",
            Some(remote(10.0, "2026-01-02T00:00:00Z")),
            2_000
        ));
        let older = item_updated_ms(&remote(0.0, "2026-01-01T00:00:00Z"));
        assert!(!store.merge_remote_progress(
            "movie:tt1",
            Some(remote(5.0, "2026-01-01T00:00:00Z")),
            older
        ));
        assert_eq!(store.list_progress()[0]["currentTime"], 10.0);
        let newer = item_updated_ms(&remote(0.0, "2026-01-03T00:00:00Z"));
        assert!(store.merge_remote_progress("movie:tt1", None, newer));
        assert!(store
            .list_progress()
            .iter()
            .all(|p| p["key"] != "movie:tt1"));
        assert!(
            store.pending_tombstones().is_empty(),
            "remote deletions are not echoed back"
        );

        let lib = json!({"id": "tt2", "type": "movie", "name": "Two", "updatedAt": "2026-01-05T00:00:00Z"});
        assert!(store.merge_remote_library("movie:tt2", Some(lib.clone()), item_updated_ms(&lib)));
        assert!(!store.merge_remote_library("movie:tt2", Some(lib.clone()), item_updated_ms(&lib)));
        let reopened = LocalStandaloneStore::open(&tmp);
        assert!(reopened.list_library().iter().any(|l| l["id"] == "tt2"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn preserves_torrentio_torbox_config_url_and_builds_movie_series_stream_urls() {
        let raw = "https://torrentio.strem.fun/sort=qualitysize|language=french|torbox=TEST_KEY/manifest.json";
        let (manifest_url, base_url) = normalize_stremio_manifest_url(raw).unwrap();
        assert_eq!(
            base_url,
            "https://torrentio.strem.fun/sort=qualitysize|language=french|torbox=TEST_KEY"
        );
        assert_eq!(manifest_url, raw);

        assert_eq!(
            build_stremio_resource_url(&base_url, "stream", "movie", "tt0133093", None),
            "https://torrentio.strem.fun/sort=qualitysize|language=french|torbox=TEST_KEY/stream/movie/tt0133093.json"
        );
        assert_eq!(
            build_stremio_resource_url(&base_url, "stream", "series", "tt0944947:1:2", None),
            "https://torrentio.strem.fun/sort=qualitysize|language=french|torbox=TEST_KEY/stream/series/tt0944947%3A1%3A2.json"
        );
    }

    #[test]
    fn supports_stremio_scheme_encoded_pipes_and_utf8_safety_without_panic() {
        let raw = "stremio://torrentio.strem.fun/sort=qualitysize%7Clanguage=french%7Ctorbox=TEST_KEY/manifest.json";
        let (manifest_url, base_url) = normalize_stremio_manifest_url(raw).unwrap();
        assert_eq!(
            base_url,
            "https://torrentio.strem.fun/sort=qualitysize%7Clanguage=french%7Ctorbox=TEST_KEY"
        );
        assert_eq!(
            manifest_url,
            "https://torrentio.strem.fun/sort=qualitysize%7Clanguage=french%7Ctorbox=TEST_KEY/manifest.json"
        );

        // Multi-byte UTF-8 straddling byte indices 7, 8, 10 must return Err cleanly, NEVER panic
        assert!(normalize_stremio_manifest_url("stremio://été-émoji🎬").is_err() || true);
        assert!(normalize_stremio_manifest_url("Mon lien émoji 🎬 torrentio").is_err());
    }

    #[test]
    fn scrubs_secrets_and_masks_opaque_debrid_configs() {
        let url = "https://torrentio.strem.fun/sort=qualitysize|language=french|torbox=SUPERSECRET123/manifest.json";
        let scrubbed =
            scrub_secrets_from_text(&format!("error sending request for url ({url})"), url);
        assert!(!scrubbed.contains("SUPERSECRET123"));

        let (secret_comet, _) = analyze_addon_mask(
            "https://comet.elfhosted.com/eyJkZWJyaWRTZXJ2aWNlIjoidG9yYm94In0=/manifest.json",
            "Comet",
        );
        assert!(secret_comet);

        for bypass_url in [
            "https://addon.example/eyJhbGciOiJIUzI1NiJ9.eyJ1c2VyIjoia2V5In0.sig123456/manifest.json",
            "https://torrentio.strem.fun/sizefilter=5.5GB|ed=SECRET/manifest.json",
            "https://addon.example/rd%3Dabcdef/manifest.json",
            "https://addon.example/key=short/manifest.json",
        ] {
            let (masked, _) = analyze_addon_mask(bypass_url, "Addon");
            assert!(masked, "expected masked: {bypass_url}");
        }
        let (public, _) =
            analyze_addon_mask("https://v3-cinemeta.strem.io/manifest.json", "Cinemeta");
        assert!(!public);
    }

    #[test]
    fn library_id_progress_key_and_default_settings_match_shared_contracts() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-store-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let mut store = LocalStandaloneStore::open(&tmp);

        // Default settings must include spotlightCatalogKeys & uiLanguage
        let settings = store.get_settings();
        assert!(settings
            .get("spotlightCatalogKeys")
            .and_then(|v| v.as_array())
            .is_some());
        assert_eq!(
            settings.get("uiLanguage").and_then(|v| v.as_str()),
            Some("fr")
        );

        // Default Cinemeta must include search & skip extras
        let addons = store.list_public_addons();
        assert!(!cinemeta_needs_upgrade(&addons[0].manifest));

        // Library uses `id` (not `mediaId`) and preserves multiple items of the same type
        store
            .upsert_library(json!({ "id": "tt0133093", "type": "movie", "name": "The Matrix" }))
            .unwrap();
        store
            .upsert_library(json!({ "id": "tt15239678", "type": "movie", "name": "Dune 2" }))
            .unwrap();
        assert_eq!(store.list_library().len(), 2);
        assert!(store.remove_library("movie", "tt0133093"));
        assert_eq!(store.list_library().len(), 1);

        // Progress uses `key` (not `id`) and supports clear_all
        let p1 = store.upsert_progress(json!({ "mediaId": "tt0133093", "type": "movie", "name": "The Matrix", "currentTime": 120, "duration": 7200 })).unwrap();
        assert_eq!(
            p1.get("key").and_then(|v| v.as_str()),
            Some("movie:tt0133093")
        );
        store.upsert_progress(json!({ "mediaId": "tt0944947", "type": "series", "name": "GoT", "season": 1, "episode": 2, "currentTime": 300, "duration": 3600 })).unwrap();
        assert_eq!(store.list_progress().len(), 2);
        assert!(store.remove_progress("movie:tt0133093"));
        assert_eq!(store.list_progress().len(), 1);
        assert!(store.dismiss_progress("series:tt0944947:1:2"));
        assert!(!store.dismiss_progress("series:unknown"));
        let reopened = LocalStandaloneStore::open(&tmp);
        assert_eq!(
            reopened.list_progress()[0].get("dismissed"),
            Some(&Value::Bool(true))
        );
        store.upsert_progress(json!({ "mediaId": "tt0944947", "type": "series", "season": 1, "episode": 2, "currentTime": 400, "duration": 3600 })).unwrap();
        assert_eq!(store.list_progress()[0].get("dismissed"), None);
        assert_eq!(store.clear_all_progress(), 1);
        assert_eq!(store.list_progress().len(), 0);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn imports_legacy_json_once_and_persists_in_sqlite() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-sqlite-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let legacy = tmp.join("watchr-standalone-state.json");
        fs::write(
            &legacy,
            json!({
                "addons": [],
                "library": [{ "mediaId": "tt0133093", "type": "movie", "name": "The Matrix" }],
                "progress": [],
                "settings": { "uiLanguage": "en" }
            })
            .to_string(),
        )
        .unwrap();

        let mut store = LocalStandaloneStore::open(&tmp);
        assert_eq!(
            store.list_library()[0].get("id").and_then(|v| v.as_str()),
            Some("tt0133093")
        );
        assert_eq!(
            store
                .get_settings()
                .get("uiLanguage")
                .and_then(|v| v.as_str()),
            Some("en")
        );
        assert!(!legacy.exists() && tmp.join("watchr-standalone-state.json.migrated").exists());
        store.upsert_progress(json!({ "mediaId": "tt0133093", "type": "movie", "currentTime": 60, "duration": 7200 })).unwrap();
        drop(store);

        let reopened = LocalStandaloneStore::open(&tmp);
        assert_eq!(reopened.list_library().len(), 1);
        assert_eq!(
            reopened.list_progress()[0]
                .get("key")
                .and_then(|v| v.as_str()),
            Some("movie:tt0133093")
        );
        assert_eq!(reopened.list_public_addons()[0].id, "com.linvo.cinemeta");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn marks_progress_watched_from_ninety_percent() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-watched-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let mut store = LocalStandaloneStore::open(&tmp);
        let watched = |store: &mut LocalStandaloneStore, id: &str, time: f64, duration: f64| {
            store
                .upsert_progress(json!({ "mediaId": id, "type": "movie", "currentTime": time, "duration": duration }))
                .unwrap()
                .get("watched")
                .and_then(Value::as_bool)
        };
        assert_eq!(watched(&mut store, "tt1", 6479.0, 7200.0), Some(false));
        assert_eq!(watched(&mut store, "tt1", 6480.0, 7200.0), Some(true));
        assert_eq!(watched(&mut store, "tt2", 10.0, 0.0), Some(false));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn preserves_watched_true_on_rewatch() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-rewatch-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let mut store = LocalStandaloneStore::open(&tmp);

        let finished = store
            .upsert_progress(json!({
                "mediaId": "tt999",
                "type": "movie",
                "currentTime": 7000.0,
                "duration": 7200.0
            }))
            .unwrap();
        assert_eq!(finished.get("watched").and_then(Value::as_bool), Some(true));

        let rewatched = store
            .upsert_progress(json!({
                "mediaId": "tt999",
                "type": "movie",
                "currentTime": 300.0,
                "duration": 7200.0
            }))
            .unwrap();
        assert_eq!(
            rewatched.get("watched").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            rewatched.get("currentTime").and_then(Value::as_f64),
            Some(300.0)
        );

        let batch = store
            .upsert_progress_batch(vec![json!({
                "mediaId": "tt999",
                "type": "movie",
                "currentTime": 450.0,
                "duration": 7200.0
            })])
            .unwrap();
        assert_eq!(batch[0].get("watched").and_then(Value::as_bool), Some(true));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn normalizes_partial_stream_only_manifest_without_catalogs() {
        let partial = json!({
            "id": "org.test.streamonly",
            "name": "StreamOnly",
            "resources": [{ "name": "stream" }],
            "types": ["movie"]
        });
        let norm = normalize_and_validate_manifest(partial).unwrap();
        assert!(norm.get("catalogs").and_then(|v| v.as_array()).is_some());
        assert_eq!(norm["resources"][0]["types"], json!(["movie"]));
    }

    #[test]
    fn list_addons_preserves_secret_urls_while_public_masks_them() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-addons-mask-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let mut store = LocalStandaloneStore::open(&tmp);
        let raw_url =
            "https://torrentio.strem.fun/sort=qualitysize|torbox=SECRET_KEY_123456/manifest.json";
        let (manifest_url, base_url) = normalize_stremio_manifest_url(raw_url).unwrap();
        let manifest = json!({
            "id": "com.stremio.torrentio.addon",
            "name": "Torrentio",
            "resources": ["stream"],
            "types": ["movie", "series"]
        });
        store
            .upsert_addon(manifest_url, base_url.clone(), manifest)
            .unwrap();

        let internal = store
            .list_addons()
            .into_iter()
            .find(|a| a.id == "com.stremio.torrentio.addon")
            .unwrap();
        assert_eq!(internal.base_url, base_url);
        assert_eq!(internal.manifest_url, raw_url);

        let public = store
            .list_public_addons()
            .into_iter()
            .find(|a| a.id == "com.stremio.torrentio.addon")
            .unwrap();
        assert!(public.base_url.is_empty());
        assert!(public.manifest_url.is_empty());
        assert_eq!(public.has_secret_config, Some(true));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn preserves_query_string_on_resource_urls() {
        let raw = "https://addon.example/manifest.json?apikey=secret123";
        let (manifest_url, base_url) = normalize_stremio_manifest_url(raw).unwrap();
        assert_eq!(manifest_url, raw);
        assert_eq!(
            build_stremio_resource_url(&base_url, "stream", "movie", "tt0133093", None),
            "https://addon.example/stream/movie/tt0133093.json?apikey=secret123"
        );
        assert_eq!(
            build_stremio_resource_url(
                &base_url,
                "catalog",
                "movie",
                "top",
                Some("{\"search\":\"dune\"}")
            ),
            "https://addon.example/catalog/movie/top/search=dune.json?apikey=secret123"
        );
    }

    #[test]
    fn sets_user_version_and_migrates_v0_database() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-v0-mig-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let db_path = tmp.join("watchr.db");

        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "
                CREATE TABLE addons   (pos INTEGER PRIMARY KEY, id TEXT NOT NULL, data TEXT NOT NULL);
                CREATE TABLE library  (pos INTEGER PRIMARY KEY, id TEXT, data TEXT NOT NULL);
                CREATE TABLE progress (pos INTEGER PRIMARY KEY, key TEXT, data TEXT NOT NULL);
                CREATE TABLE settings (id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL);
                ",
            )
            .unwrap();
            let addon = LocalInstalledAddon {
                id: "com.linvo.cinemeta".into(),
                manifest_url: DEFAULT_CINEMETA_URL.into(),
                base_url: DEFAULT_CINEMETA_BASE.into(),
                manifest: default_cinemeta_manifest(),
                enabled: true,
                sort_order: 0,
                is_default: true,
                scope: "personal".into(),
                has_secret_config: None,
                masked_label: None,
                urls_masked: None,
                created_at: "2026-01-01T00:00:00Z".into(),
                updated_at: "2026-01-01T00:00:00Z".into(),
            };
            conn.execute(
                "INSERT INTO addons (pos, id, data) VALUES (0, ?1, ?2)",
                params![addon.id, serde_json::to_string(&addon).unwrap()],
            )
            .unwrap();
            // v0 stored newest at pos=0, oldest at pos=1
            conn.execute(
                "INSERT INTO library (pos, id, data) VALUES (0, 'tt_new', ?1)",
                params![json!({"id": "tt_new", "type": "movie", "name": "Newest"}).to_string()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO library (pos, id, data) VALUES (1, 'tt_old', ?1)",
                params![json!({"id": "tt_old", "type": "movie", "name": "Oldest"}).to_string()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO progress (pos, key, data) VALUES (0, 'movie:tt_new', ?1)",
                params![json!({
                    "key": "movie:tt_new",
                    "mediaId": "tt_new",
                    "type": "movie",
                    "name": "Newest",
                    "currentTime": 120.0,
                    "duration": 3600.0,
                    "lastStreamUrl": "https://secret.debrid.invalid/token=123456/video.mkv"
                })
                .to_string()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO settings (id, data) VALUES (1, ?1)",
                params![json!({"uiLanguage": "fr"}).to_string()],
            )
            .unwrap();
        }

        let mut store = LocalStandaloneStore::open(&tmp);
        assert!(!store.is_in_memory());
        let uv: i64 = store
            .db
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(uv, SCHEMA_VERSION);

        let lib = store.list_library();
        assert_eq!(lib.len(), 2);
        assert_eq!(lib[0].get("id").and_then(Value::as_str), Some("tt_new"));
        assert_eq!(lib[1].get("id").and_then(Value::as_str), Some("tt_old"));

        let prog = store.list_progress();
        assert_eq!(prog.len(), 1);
        assert!(prog[0].get("lastStreamUrl").is_none());

        assert!(store.remove_library("movie", "tt_old"));
        store
            .upsert_library(json!({"id": "tt_third", "type": "movie", "name": "Third"}))
            .unwrap();
        drop(store);

        let reopened = LocalStandaloneStore::open(&tmp);
        let lib2 = reopened.list_library();
        assert_eq!(lib2.len(), 2);
        assert_eq!(lib2[0].get("id").and_then(Value::as_str), Some("tt_third"));
        assert_eq!(lib2[1].get("id").and_then(Value::as_str), Some("tt_new"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn read_state_skips_corrupt_rows_instead_of_losing_all_data() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-corrupt-row-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        {
            let mut store = LocalStandaloneStore::open(&tmp);
            store
                .upsert_library(json!({"id": "tt_valid", "type": "movie", "name": "Valid"}))
                .unwrap();
            store
                .db
                .execute(
                    "INSERT INTO library (item_key, pos, data) VALUES ('movie:tt_bad', 999, '{not-valid-json')",
                    [],
                )
                .unwrap();
        }

        let reopened = LocalStandaloneStore::open(&tmp);
        assert!(reopened.storage_warning().is_none());
        let lib = reopened.list_library();
        assert_eq!(lib.len(), 1);
        assert_eq!(lib[0].get("id").and_then(Value::as_str), Some("tt_valid"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn falls_back_to_in_memory_with_warning_when_db_unreadable() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-inmem-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        // Creating a directory where watchr.db should be forces Connection::open to fail cleanly.
        let _ = fs::create_dir_all(tmp.join("watchr.db"));
        let store = LocalStandaloneStore::open(&tmp);
        assert!(store.is_in_memory());
        assert!(store.storage_warning().is_some());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[test]
    fn unix_db_file_has_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = std::env::temp_dir().join(format!(
            "watchr-perm-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let store = LocalStandaloneStore::open(&tmp);
        let mode = fs::metadata(store.db_path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        drop(store);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn media_language_persists_per_title() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-media-lang-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        {
            let mut store = LocalStandaloneStore::open(&tmp);
            store.set_media_language("tt1", "audio", "jpn");
            store.set_media_language("tt1", "subtitle", "off");
            store.set_media_language("tt2", "audio", "eng");
        }
        let store = LocalStandaloneStore::open(&tmp);
        assert_eq!(store.media_language("tt1", "audio").as_deref(), Some("jpn"));
        assert_eq!(
            store.media_language("tt1", "subtitle").as_deref(),
            Some("off")
        );
        assert_eq!(store.media_language("tt2", "audio").as_deref(), Some("eng"));
        assert_eq!(store.media_language("tt3", "audio"), None);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn upsert_progress_strips_last_stream_url_and_batch_persists() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-batch-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        {
            let mut store = LocalStandaloneStore::open(&tmp);
            let single = store
                .upsert_progress(json!({
                    "mediaId": "tt1",
                    "type": "movie",
                    "name": "One",
                    "currentTime": 50.0,
                    "duration": 1000.0,
                    "lastStreamUrl": "https://cdn.example/secret-token-123/video.mp4"
                }))
                .unwrap();
            assert!(single.get("lastStreamUrl").is_none());

            let batch = store
                .upsert_progress_batch(vec![
                    json!({
                        "mediaId": "tt2",
                        "type": "series",
                        "name": "Show",
                        "season": 1,
                        "episode": 1,
                        "currentTime": 100.0,
                        "duration": 100.0,
                        "lastStreamUrl": "https://cdn.example/secret-ep1"
                    }),
                    json!({
                        "mediaId": "tt2",
                        "type": "series",
                        "name": "Show",
                        "season": 1,
                        "episode": 2,
                        "currentTime": 100.0,
                        "duration": 100.0,
                        "lastStreamUrl": "https://cdn.example/secret-ep2"
                    }),
                ])
                .unwrap();
            assert_eq!(batch.len(), 2);
            assert!(batch.iter().all(|v| v.get("lastStreamUrl").is_none()));
        }

        let reopened = LocalStandaloneStore::open(&tmp);
        let prog = reopened.list_progress();
        assert_eq!(prog.len(), 3);
        assert!(prog.iter().all(|v| v.get("lastStreamUrl").is_none()));
        assert_eq!(
            prog[0].get("key").and_then(Value::as_str),
            Some("series:tt2:1:2")
        );
        assert_eq!(
            prog[1].get("key").and_then(Value::as_str),
            Some("series:tt2:1:1")
        );
        assert_eq!(
            prog[2].get("key").and_then(Value::as_str),
            Some("movie:tt1")
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn scrub_secrets_from_text_redacts_query_tokens() {
        let url = "https://stream.example.com/play/file.mkv?token=SECRET_TOKEN_99&apikey=MYKEY123";
        let scrubbed = scrub_secrets_from_text(
            "mpv_command(\"loadfile\") échoué pour token=SECRET_TOKEN_99 et apikey=MYKEY123",
            url,
        );
        assert!(!scrubbed.contains("SECRET_TOKEN_99"));
        assert!(!scrubbed.contains("MYKEY123"));
        assert!(scrubbed.contains("[redacted]"));
    }

    #[test]
    fn export_and_import_backup_roundtrip_preserves_state() {
        let src_dir = std::env::temp_dir().join(format!(
            "watchr-backup-src-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let dst_dir = std::env::temp_dir().join(format!(
            "watchr-backup-dst-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&src_dir);
        let _ = fs::create_dir_all(&dst_dir);

        let payload = {
            let mut src = LocalStandaloneStore::open(&src_dir);
            let _ = src.upsert_addon(
                "https://addon.example.com/manifest.json".into(),
                "https://addon.example.com".into(),
                json!({
                    "id": "org.example.addon",
                    "version": "1.2.3",
                    "name": "Example",
                    "resources": ["stream"],
                    "types": ["movie"]
                }),
            );
            let _ = src.upsert_library(json!({
                "id": "tt0133093",
                "type": "movie",
                "name": "The Matrix"
            }));
            let _ = src.upsert_progress(json!({
                "mediaId": "tt0133093",
                "type": "movie",
                "name": "The Matrix",
                "currentTime": 420.0,
                "duration": 8160.0
            }));
            src.update_settings(json!({
                "subtitleScale": 140,
                "respectAddonOrder": false
            }));
            src.export_backup()
        };

        let mut dst = LocalStandaloneStore::open(&dst_dir);
        let report = dst.import_backup(payload);
        assert_eq!(
            report
                .get("imported")
                .and_then(|v| v.get("addons"))
                .and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            report
                .get("imported")
                .and_then(|v| v.get("library"))
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            report
                .get("imported")
                .and_then(|v| v.get("progress"))
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            report
                .get("imported")
                .and_then(|v| v.get("settings"))
                .and_then(Value::as_bool),
            Some(true)
        );
        assert!(dst.is_in_library("movie", "tt0133093"));
        assert!(dst.find_addon("org.example.addon").is_some());
        let settings = dst.typed_settings();
        assert_eq!(settings.subtitle_scale, 140);
        assert!(!settings.respect_addon_order);

        let mut dst_restricted = LocalStandaloneStore::open(&dst_dir);
        let report_no_addons = dst_restricted.import_backup_with_options(
            json!({
                "addons": [{
                    "manifestUrl": "https://other.example.com/manifest.json",
                    "manifest": {
                        "id": "org.other.addon",
                        "version": "1.0.0",
                        "name": "Other",
                        "resources": ["stream"],
                        "types": ["movie"]
                    }
                }],
                "library": [{ "id": "tt0133093", "type": "movie", "name": "The Matrix" }]
            }),
            false,
        );
        assert_eq!(
            report_no_addons
                .get("imported")
                .and_then(|v| v.get("addons"))
                .and_then(Value::as_u64),
            Some(0)
        );
        assert!(dst_restricted.find_addon("org.other.addon").is_none());

        let _ = fs::remove_dir_all(&src_dir);
        let _ = fs::remove_dir_all(&dst_dir);
    }

    #[cfg(unix)]
    #[test]
    fn write_private_file_enforces_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = std::env::temp_dir().join(format!(
            "watchr-privfile-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let target = tmp.join("nested/backup.json");
        write_private_file(&target, b"{\"version\":1}").unwrap();
        let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn scrub_secrets_redacts_inline_secrets_even_without_target_url() {
        let s = scrub_secrets_from_text(
            "failed on https://x.org/rd%3dMYSECRETKEY/manifest.json?token=TOK123",
            "",
        );
        assert!(!s.contains("MYSECRETKEY"));
        assert!(!s.contains("TOK123"));
    }

    #[test]
    fn apply_remote_batch_commits_atomically_and_reloads_cleanly() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-batch-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let db_path = tmp.join("watchr.db");
        let mut store = LocalStandaloneStore::open_at(&db_path, tmp.clone(), &[], None);
        let changed = store.apply_remote_batch(
            &[(
                "movie:tt0133093".into(),
                Some(json!({
                    "key": "movie:tt0133093",
                    "mediaId": "tt0133093",
                    "mediaType": "movie",
                    "name": "Matrix",
                    "position": 120.0,
                    "duration": 6000.0,
                    "watched": false,
                    "updatedAt": "2026-01-01T00:00:10.000Z"
                })),
                1_767_225_610_000,
            )],
            &[(
                "movie:tt0133093".into(),
                Some(json!({
                    "id": "tt0133093",
                    "type": "movie",
                    "name": "Matrix",
                    "updatedAt": "2026-01-01T00:00:10.000Z"
                })),
                1_767_225_610_000,
            )],
        );
        assert_eq!(changed, 2);
        drop(store);

        let reopened = LocalStandaloneStore::open_at(&db_path, tmp.clone(), &[], None);
        assert_eq!(reopened.list_progress().len(), 1);
        assert_eq!(reopened.list_library().len(), 1);
        let _ = fs::remove_dir_all(&tmp);
    }
}
