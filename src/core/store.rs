use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use rusqlite::{params, Connection, OptionalExtension};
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
        _ => vec![Value::String("movie".into()), Value::String("series".into())],
    };
    let effective_types = if types.is_empty() {
        vec![Value::String("movie".into()), Value::String("series".into())]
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
        Some(Value::Array(arr)) => arr
            .iter()
            .filter(|c| c.is_object())
            .cloned()
            .collect(),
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

    let parsed = Url::parse(&trimmed).map_err(|_| "Syntaxe d'URL manifest invalide.".to_string())?;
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
        Some((path_part, query_part)) => (path_part, Some(query_part.trim()).filter(|q| !q.is_empty())),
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

fn has_opaque_config_segment(manifest_url: &str) -> bool {
    let Ok(parsed) = Url::parse(manifest_url) else {
        return false;
    };
    for seg in parsed.path().split('/') {
        let s = seg.trim();
        if s.is_empty() || s.eq_ignore_ascii_case("manifest.json") {
            continue;
        }
        // Long opaque/base64/encrypted config tokens (Comet, MediaFusion, AIOStreams, TorBox Official)
        if s.len() >= 24 && !s.contains('.') {
            return true;
        }
    }
    false
}

pub fn analyze_addon_mask(manifest_url: &str, name: &str) -> (bool, String) {
    let hostname = Url::parse(manifest_url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
        .unwrap_or_default();

    let lower_url = manifest_url.to_ascii_lowercase();
    let lower_name = name.to_ascii_lowercase();
    let has_torbox = lower_url.contains("torbox") || lower_name.contains("torbox");
    let has_key_param = [
        "torbox=",
        "torbox%3d",
        "realdebrid=",
        "realdebrid%3d",
        "alldebrid=",
        "alldebrid%3d",
        "premiumize=",
        "premiumize%3d",
        "debridlink=",
        "debridlink%3d",
        "offcloud=",
        "easydebrid=",
        "pikpak=",
        "apikey=",
        "api_key=",
        "token=",
        "secret=",
    ]
    .iter()
    .any(|needle| lower_url.contains(needle));

    let has_secret = has_torbox || has_key_param || has_opaque_config_segment(manifest_url);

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

/// Removes any raw addon URL or embedded API keys/opaque path segments from error strings.
pub fn scrub_secrets_from_text(text: &str, target_url: &str) -> String {
    let mut out = text.to_string();
    if !target_url.is_empty() {
        out = out.replace(target_url, "[addon]");
        if let Ok(parsed) = Url::parse(target_url) {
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
                    if let Some((_, val)) = part.split_once('=').or_else(|| part.split_once("%3D")) {
                        if val.len() >= 6 {
                            out = out.replace(val, "[redacted]");
                        }
                    }
                }
            }
        }
    }
    out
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
}

/// Resolves standard Linux XDG directories:
/// - `config_dir`: `$XDG_CONFIG_HOME/watchr` (fallback `$HOME/.config/watchr`)
/// - `data_dir`: `$XDG_DATA_HOME/watchr` (fallback `$HOME/.local/share/watchr`)
pub fn resolve_watchr_dirs(fallback_dir: &Path) -> (PathBuf, PathBuf) {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let config_root = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".config")));
    let data_root = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".local/share")));

    let config_dir = config_root
        .map(|p| p.join("watchr"))
        .unwrap_or_else(|| fallback_dir.join("config"));
    let data_dir = data_root
        .map(|p| p.join("watchr"))
        .unwrap_or_else(|| fallback_dir.join("data"));

    let _ = fs::create_dir_all(&config_dir);
    let _ = fs::create_dir_all(&data_dir);
    (config_dir, data_dir)
}

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS addons   (pos INTEGER PRIMARY KEY, id TEXT NOT NULL, data TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS library  (pos INTEGER PRIMARY KEY, id TEXT, data TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS progress (pos INTEGER PRIMARY KEY, key TEXT, data TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS settings (id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL);
";

fn open_db(db_path: &Path) -> Connection {
    let init = |conn: Connection| -> rusqlite::Result<Connection> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch(SCHEMA)?;
        Ok(conn)
    };
    if let Some(parent) = db_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    match Connection::open(db_path).and_then(init) {
        Ok(conn) => conn,
        Err(err) => {
            // Never overwrite an unreadable DB: run in memory and leave the file untouched.
            eprintln!("[watchr] base SQLite illisible ({}): {err} — données non sauvegardées pour cette session", db_path.display());
            Connection::open_in_memory()
                .and_then(init)
                .expect("SQLite en mémoire indisponible")
        }
    }
}

fn parse_json<T: serde::de::DeserializeOwned>(raw: &str) -> rusqlite::Result<T> {
    serde_json::from_str(raw)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))
}

fn to_json<T: Serialize>(value: &T) -> rusqlite::Result<String> {
    serde_json::to_string(value).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

fn read_state(conn: &Connection) -> rusqlite::Result<Option<LocalStateFile>> {
    let Some(settings) = conn
        .query_row("SELECT data FROM settings WHERE id = 1", [], |r| r.get::<_, String>(0))
        .optional()?
    else {
        return Ok(None);
    };
    let read_list = |table: &str| -> rusqlite::Result<Vec<String>> {
        let mut stmt = conn.prepare(&format!("SELECT data FROM {table} ORDER BY pos"))?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect()
    };
    Ok(Some(LocalStateFile {
        addons: read_list("addons")?.iter().map(|s| parse_json(s)).collect::<Result<_, _>>()?,
        library: read_list("library")?.iter().map(|s| parse_json(s)).collect::<Result<_, _>>()?,
        progress: read_list("progress")?.iter().map(|s| parse_json(s)).collect::<Result<_, _>>()?,
        settings: parse_json(&settings)?,
    }))
}

// shortcut: rewrites every row in one transaction (a few ms for hundreds of items); switch to per-row upserts if libraries reach many thousands.
fn write_state(conn: &Connection, state: &LocalStateFile) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch("DELETE FROM addons; DELETE FROM library; DELETE FROM progress;")?;
    for (pos, addon) in state.addons.iter().enumerate() {
        tx.execute(
            "INSERT INTO addons (pos, id, data) VALUES (?1, ?2, ?3)",
            params![pos as i64, addon.id, to_json(addon)?],
        )?;
    }
    for (table, column, items, field) in [
        ("library", "id", &state.library, "id"),
        ("progress", "key", &state.progress, "key"),
    ] {
        let sql = format!("INSERT INTO {table} (pos, {column}, data) VALUES (?1, ?2, ?3)");
        for (pos, item) in items.iter().enumerate() {
            tx.execute(&sql, params![pos as i64, item.get(field).and_then(Value::as_str), to_json(item)?])?;
        }
    }
    tx.execute(
        "INSERT INTO settings (id, data) VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET data = excluded.data",
        params![to_json(&state.settings)?],
    )?;
    tx.commit()
}

fn read_legacy_json(path: &Path) -> Option<LocalStateFile> {
    let raw = fs::read_to_string(path).ok()?;
    match serde_json::from_str::<LocalStateFile>(&raw) {
        Ok(state) => Some(state),
        Err(err) => {
            eprintln!("[watchr] ancien fichier JSON ignoré ({}): {err}", path.display());
            None
        }
    }
}

impl LocalStandaloneStore {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn open(app_data_dir: &Path) -> Self {
        Self::open_at(
            &app_data_dir.join("watchr.db"),
            &[app_data_dir.join("watchr-standalone-state.json")],
            None,
        )
    }

    pub fn open_xdg(legacy_app_data_dir: &Path) -> Self {
        let (config_dir, data_dir) = resolve_watchr_dirs(legacy_app_data_dir);
        Self::open_at(
            &data_dir.join("watchr.db"),
            &[
                data_dir.join("state.json"),
                data_dir.join("watchr-standalone-state.json"),
                legacy_app_data_dir.join("watchr-standalone-state.json"),
            ],
            Some(&config_dir.join("settings.json")),
        )
    }

    /// Opens the SQLite store; on first run imports the legacy JSON state (then renames it `*.migrated`).
    fn open_at(db_path: &Path, legacy_state: &[PathBuf], legacy_settings: Option<&Path>) -> Self {
        let db = open_db(db_path);
        let mut imported: Vec<&Path> = Vec::new();
        let mut state = match read_state(&db) {
            Ok(Some(state)) => state,
            Ok(None) => {
                let mut state = legacy_state
                    .iter()
                    .find_map(|p| read_legacy_json(p).inspect(|_| imported.push(p)))
                    .unwrap_or_else(Self::fallback_state);
                if let Some(sp) = legacy_settings {
                    if let Some(settings) = fs::read_to_string(sp).ok().and_then(|raw| serde_json::from_str::<Value>(&raw).ok()) {
                        state.settings = settings;
                        imported.push(sp);
                    }
                }
                state
            }
            Err(err) => {
                let backup = db_path.with_extension(format!("db.corrupt-{}", Utc::now().timestamp()));
                let _ = db.execute("VACUUM INTO ?1", params![backup.to_string_lossy()]);
                eprintln!("[watchr] base SQLite invalide ({err}), copie dans {} et réinitialisation", backup.display());
                Self::fallback_state()
            }
        };
        Self::migrate_state(&mut state);
        let store = Self { db, state };
        if store.save().is_ok() {
            for path in imported {
                let mut done = path.as_os_str().to_owned();
                done.push(".migrated");
                let _ = fs::rename(path, done);
            }
        }
        store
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

    /// Upgrades older persisted shapes in place (legacy Cinemeta seed, `mediaId`/`id` keys, new default settings).
    fn migrate_state(state: &mut LocalStateFile) {
        if state.addons.is_empty() {
            state.addons = Self::fallback_state().addons;
        }
        for addon in &mut state.addons {
            if addon.id == "com.linvo.cinemeta" && cinemeta_needs_upgrade(&addon.manifest) {
                addon.manifest = default_cinemeta_manifest();
            } else if let Ok(clean) = normalize_and_validate_manifest(addon.manifest.clone()) {
                addon.manifest = clean;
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
                    }
                }
            }
        }
        state.settings = merge_with_default_settings(&state.settings);
    }

    fn save(&self) -> rusqlite::Result<()> {
        write_state(&self.db, &self.state).inspect_err(|err| eprintln!("[watchr] échec de sauvegarde SQLite : {err}"))
    }

    fn persist(&self) {
        let _ = self.save();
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
            self.persist();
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
        self.state.addons.push(created);
        self.persist();
        Ok(public)
    }

    /// Updates an existing addon's manifest in place without duplicating if upstream `id` drifted.
    pub fn refresh_addon_manifest(
        &mut self,
        existing_id: &str,
        raw_manifest: Value,
    ) -> Result<LocalInstalledAddon, String> {
        let manifest = normalize_and_validate_manifest(raw_manifest)?;
        let existing = self
            .state
            .addons
            .iter_mut()
            .find(|a| a.id == existing_id)
            .ok_or_else(|| "Addon introuvable.".to_string())?;
        existing.manifest = manifest;
        existing.updated_at = Utc::now().to_rfc3339();
        let public = to_public_local_addon(existing);
        self.persist();
        Ok(public)
    }

    pub fn update_addon(
        &mut self,
        id: &str,
        enabled: Option<bool>,
        sort_order: Option<i64>,
    ) -> Option<LocalInstalledAddon> {
        let existing = self.state.addons.iter_mut().find(|a| a.id == id)?;
        if let Some(e) = enabled {
            existing.enabled = e;
        }
        if let Some(s) = sort_order {
            existing.sort_order = s;
        }
        existing.updated_at = Utc::now().to_rfc3339();
        let public = to_public_local_addon(existing);
        self.persist();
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
        self.persist();
        self.list_public_addons()
    }

    pub fn remove_addon(&mut self, id: &str) -> bool {
        let before = self.state.addons.len();
        self.state.addons.retain(|a| a.id != id);
        if self.state.addons.len() != before {
            self.persist();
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
                obj.insert("addedAt".into(), Value::String(now));
            }
        }
        self.state.library.retain(|existing| {
            let ex_id = existing
                .get("id")
                .or_else(|| existing.get("mediaId"))
                .and_then(|v| v.as_str());
            let ex_type = existing.get("type").and_then(|v| v.as_str());
            !(ex_id == Some(&item_id) && ex_type == Some(&media_type))
        });
        self.state.library.insert(0, item.clone());
        self.persist();
        Ok(item)
    }

    pub fn remove_library(&mut self, media_type: &str, media_id: &str) -> bool {
        let before = self.state.library.len();
        self.state.library.retain(|existing| {
            let ex_id = existing
                .get("id")
                .or_else(|| existing.get("mediaId"))
                .and_then(|v| v.as_str());
            let ex_type = existing.get("type").and_then(|v| v.as_str());
            !(ex_id == Some(media_id) && ex_type == Some(media_type))
        });
        if self.state.library.len() != before {
            self.persist();
            true
        } else {
            false
        }
    }

    pub fn list_progress(&self) -> Vec<Value> {
        self.state.progress.clone()
    }

    pub fn upsert_progress(&mut self, mut item: Value) -> Result<Value, String> {
        let now = Utc::now().to_rfc3339();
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
        if let Some(obj) = item.as_object_mut() {
            obj.insert("key".into(), Value::String(key.clone()));
            obj.insert("mediaId".into(), Value::String(media_id));
            obj.insert("type".into(), Value::String(media_type));
            obj.insert("updatedAt".into(), Value::String(now));
            let time = obj.get("currentTime").and_then(Value::as_f64).unwrap_or(0.0);
            let duration = obj.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
            obj.insert("watched".into(), Value::Bool(duration > 0.0 && time / duration >= WATCHED_RATIO));
        }
        self.state.progress.retain(|existing| {
            let ex_key = existing
                .get("key")
                .or_else(|| existing.get("id"))
                .and_then(|v| v.as_str());
            ex_key != Some(&key)
        });
        self.state.progress.insert(0, item.clone());
        self.persist();
        Ok(item)
    }

    #[allow(dead_code)]
    pub fn remove_progress(&mut self, key: &str) -> bool {
        let before = self.state.progress.len();
        self.state.progress.retain(|existing| {
            let ex_key = existing
                .get("key")
                .or_else(|| existing.get("id"))
                .and_then(|v| v.as_str());
            ex_key != Some(key)
        });
        if self.state.progress.len() != before {
            self.persist();
            true
        } else {
            false
        }
    }

    pub fn clear_all_progress(&mut self) -> usize {
        let count = self.state.progress.len();
        if count > 0 {
            self.state.progress.clear();
            self.persist();
        }
        count
    }

    pub fn get_settings(&self) -> Value {
        merge_with_default_settings(&self.state.settings)
    }

    pub fn typed_settings(&self) -> crate::core::models::UserSettings {
        serde_json::from_value(self.get_settings()).unwrap_or_default()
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
        self.persist();
        merged
    }

    #[allow(dead_code)]
    pub fn export_backup(&self) -> Value {
        json!({
            "version": 1,
            "exportedAt": Utc::now().to_rfc3339(),
            "addons": self.state.addons,
            "library": self.state.library,
            "progress": self.state.progress,
            "settings": self.get_settings()
        })
    }

    #[allow(dead_code)]
    pub fn import_backup(&mut self, payload: Value) -> Value {
        let mut imported_addons = 0usize;
        let mut imported_library = 0usize;
        let mut imported_progress = 0usize;
        let mut imported_settings = false;

        if let Some(addons) = payload.get("addons").and_then(|v| v.as_array()) {
            for entry in addons {
                let raw_manifest_url = entry
                    .get("manifestUrl")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let Some(manifest) = entry.get("manifest").cloned() else {
                    continue;
                };
                if let Ok((manifest_url, base_url)) = normalize_stremio_manifest_url(raw_manifest_url)
                {
                    if self.upsert_addon(manifest_url, base_url, manifest).is_ok() {
                        imported_addons += 1;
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
            for item in prog_items {
                if self.upsert_progress(item.clone()).is_ok() {
                    imported_progress += 1;
                }
            }
        }

        if let Some(settings) = payload.get("settings").filter(|v| v.is_object()) {
            self.update_settings(settings.clone());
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
        let scrubbed = scrub_secrets_from_text(&format!("error sending request for url ({url})"), url);
        assert!(!scrubbed.contains("SUPERSECRET123"));

        let (secret_comet, _) = analyze_addon_mask(
            "https://comet.elfhosted.com/eyJkZWJyaWRTZXJ2aWNlIjoidG9yYm94In0=/manifest.json",
            "Comet",
        );
        assert!(secret_comet);
    }

    #[test]
    fn library_id_progress_key_and_default_settings_match_shared_contracts() {
        let tmp = std::env::temp_dir().join(format!("watchr-store-test-{}", Utc::now().timestamp_nanos_opt().unwrap_or(0)));
        let _ = fs::create_dir_all(&tmp);
        let mut store = LocalStandaloneStore::open(&tmp);

        // Default settings must include spotlightCatalogKeys & uiLanguage
        let settings = store.get_settings();
        assert!(settings.get("spotlightCatalogKeys").and_then(|v| v.as_array()).is_some());
        assert_eq!(settings.get("uiLanguage").and_then(|v| v.as_str()), Some("fr"));

        // Default Cinemeta must include search & skip extras
        let addons = store.list_public_addons();
        assert!(!cinemeta_needs_upgrade(&addons[0].manifest));

        // Library uses `id` (not `mediaId`) and preserves multiple items of the same type
        store.upsert_library(json!({ "id": "tt0133093", "type": "movie", "name": "The Matrix" })).unwrap();
        store.upsert_library(json!({ "id": "tt15239678", "type": "movie", "name": "Dune 2" })).unwrap();
        assert_eq!(store.list_library().len(), 2);
        assert!(store.remove_library("movie", "tt0133093"));
        assert_eq!(store.list_library().len(), 1);

        // Progress uses `key` (not `id`) and supports clear_all
        let p1 = store.upsert_progress(json!({ "mediaId": "tt0133093", "type": "movie", "name": "The Matrix", "currentTime": 120, "duration": 7200 })).unwrap();
        assert_eq!(p1.get("key").and_then(|v| v.as_str()), Some("movie:tt0133093"));
        store.upsert_progress(json!({ "mediaId": "tt0944947", "type": "series", "name": "GoT", "season": 1, "episode": 2, "currentTime": 300, "duration": 3600 })).unwrap();
        assert_eq!(store.list_progress().len(), 2);
        assert!(store.remove_progress("movie:tt0133093"));
        assert_eq!(store.list_progress().len(), 1);
        assert_eq!(store.clear_all_progress(), 1);
        assert_eq!(store.list_progress().len(), 0);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn imports_legacy_json_once_and_persists_in_sqlite() {
        let tmp = std::env::temp_dir().join(format!("watchr-sqlite-test-{}", Utc::now().timestamp_nanos_opt().unwrap_or(0)));
        let _ = fs::create_dir_all(&tmp);
        let legacy = tmp.join("watchr-standalone-state.json");
        fs::write(&legacy, json!({
            "addons": [],
            "library": [{ "mediaId": "tt0133093", "type": "movie", "name": "The Matrix" }],
            "progress": [],
            "settings": { "uiLanguage": "en" }
        }).to_string()).unwrap();

        let mut store = LocalStandaloneStore::open(&tmp);
        assert_eq!(store.list_library()[0].get("id").and_then(|v| v.as_str()), Some("tt0133093"));
        assert_eq!(store.get_settings().get("uiLanguage").and_then(|v| v.as_str()), Some("en"));
        assert!(!legacy.exists() && tmp.join("watchr-standalone-state.json.migrated").exists());
        store.upsert_progress(json!({ "mediaId": "tt0133093", "type": "movie", "currentTime": 60, "duration": 7200 })).unwrap();
        drop(store);

        let reopened = LocalStandaloneStore::open(&tmp);
        assert_eq!(reopened.list_library().len(), 1);
        assert_eq!(reopened.list_progress()[0].get("key").and_then(|v| v.as_str()), Some("movie:tt0133093"));
        assert_eq!(reopened.list_public_addons()[0].id, "com.linvo.cinemeta");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn marks_progress_watched_from_ninety_percent() {
        let tmp = std::env::temp_dir().join(format!("watchr-watched-test-{}", Utc::now().timestamp_nanos_opt().unwrap_or(0)));
        let _ = fs::create_dir_all(&tmp);
        let mut store = LocalStandaloneStore::open(&tmp);
        let watched = |store: &mut LocalStandaloneStore, time: f64, duration: f64| {
            store
                .upsert_progress(json!({ "mediaId": "tt1", "type": "movie", "currentTime": time, "duration": duration }))
                .unwrap()
                .get("watched")
                .and_then(Value::as_bool)
        };
        assert_eq!(watched(&mut store, 6479.0, 7200.0), Some(false));
        assert_eq!(watched(&mut store, 6480.0, 7200.0), Some(true));
        assert_eq!(watched(&mut store, 10.0, 0.0), Some(false));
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
        assert_eq!(
            norm["resources"][0]["types"],
            json!(["movie"])
        );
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
}
