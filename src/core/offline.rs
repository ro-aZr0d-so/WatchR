//! Local offline media storage: streams HTTP downloads into `<data_dir>/offline/`
//! with an `index.json` catalog so titles can be played with zero connectivity.

use crate::core::store::scrub_secrets_from_text;
use crate::player::types::MpvExternalSubtitle;
use chrono::Utc;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use url::Url;

pub const MAX_OFFLINE_FILE_BYTES: u64 = 25 * 1024 * 1024 * 1024;
const MAX_OFFLINE_SUBTITLE_BYTES: usize = 5 * 1024 * 1024;
const MAX_OFFLINE_SUBTITLES: usize = 3;
const MAX_OFFLINE_REDIRECTS: usize = 5;

static STORE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static ACTIVE_DOWNLOADS: OnceLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = OnceLock::new();

fn store_lock() -> &'static Mutex<()> {
    STORE_LOCK.get_or_init(|| Mutex::new(()))
}

fn active_downloads() -> &'static Mutex<HashMap<String, Arc<AtomicBool>>> {
    ACTIVE_DOWNLOADS.get_or_init(|| Mutex::new(HashMap::new()))
}

struct DownloadGuard(String);
impl Drop for DownloadGuard {
    fn drop(&mut self) {
        active_downloads()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

pub fn cancel_download(key: &str) -> bool {
    let map = active_downloads().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(flag) = map.get(key) {
        flag.store(true, Ordering::Release);
        true
    } else {
        false
    }
}

#[allow(dead_code)]
pub fn is_downloading(key: &str) -> bool {
    active_downloads()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(key)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OfflineDownload {
    pub key: String,
    pub media_id: String,
    pub media_type: String,
    pub title: String,
    pub poster: Option<String>,
    pub season: Option<i64>,
    pub episode: Option<i64>,
    pub file_path: String,
    #[serde(default)]
    pub subtitle_paths: Vec<String>,
    pub size_bytes: u64,
    pub downloaded_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadProgress {
    pub percent: u8,
    pub bytes_per_sec: u64,
    pub eta_secs: Option<u64>,
    pub resumed: bool,
}

pub fn format_download_status(p: &DownloadProgress) -> String {
    let prefix = if p.resumed {
        "Reprise…"
    } else {
        "Téléchargement"
    };
    let mut parts = vec![format!("{prefix} {} %", p.percent)];
    if p.bytes_per_sec > 0 {
        let mbps = p.bytes_per_sec as f64 / (1024.0 * 1024.0);
        if mbps >= 1.0 {
            parts.push(format!("{mbps:.1} Mo/s"));
        } else {
            parts.push(format!(
                "{:.0} Ko/s",
                (p.bytes_per_sec as f64 / 1024.0).max(1.0)
            ));
        }
    }
    if let Some(eta) = p.eta_secs {
        if eta >= 60 {
            parts.push(format!("~{} min {:02} s", eta / 60, eta % 60));
        } else {
            parts.push(format!("~{eta} s"));
        }
    }
    format!("{}…", parts.join(" · "))
}

pub struct OfflineMeta {
    pub media_id: String,
    pub media_type: String,
    pub title: String,
    pub poster: Option<String>,
    pub season: Option<i64>,
    pub episode: Option<i64>,
}

pub fn default_offline_data_dir() -> PathBuf {
    let fallback = crate::core::store::default_legacy_app_data_dir();
    crate::core::store::resolve_watchr_dirs(&fallback).1
}

pub fn offline_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("offline")
}

fn index_path(data_dir: &Path) -> PathBuf {
    offline_dir(data_dir).join("index.json")
}

pub fn offline_key(media_id: &str, season: Option<i64>, episode: Option<i64>) -> String {
    let id = media_id.trim();
    match (season, episode) {
        (Some(s), Some(e)) => format!("{id}:s{s}e{e}"),
        _ => id.to_string(),
    }
}

pub fn safe_offline_filename(key: &str, url: &str) -> String {
    let sanitized: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    let base = if sanitized.is_empty() {
        "media"
    } else {
        sanitized.as_str()
    };
    let lower_path = url
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let ext = if lower_path.ends_with(".mp4") {
        "mp4"
    } else if lower_path.ends_with(".webm") {
        "webm"
    } else {
        "mkv"
    };
    format!("{base}.{ext}")
}

fn safe_subtitle_ext(url: &str) -> &'static str {
    let lower_path = url
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if lower_path.ends_with(".vtt") {
        "vtt"
    } else if lower_path.ends_with(".ass") {
        "ass"
    } else if lower_path.ends_with(".ssa") {
        "ssa"
    } else {
        "srt"
    }
}

fn validate_http_url(raw: &str) -> Result<Url, String> {
    let parsed =
        Url::parse(raw.trim()).map_err(|_| "URL de téléchargement invalide.".to_string())?;
    if matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some() {
        Ok(parsed)
    } else {
        Err(format!("Protocole refusé : {}", parsed.scheme()))
    }
}

fn create_private_file(path: &Path) -> Result<fs::File, String> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("Création du fichier temporaire échouée : {e}"))?;
    crate::platform::permissions::restrict_private_file(path);
    Ok(file)
}

/// Returns the canonicalized path only when `candidate` is an existing regular file
/// strictly inside `data_dir/offline/`. Prevents arbitrary local file playback.
pub fn is_allowed_offline_path(data_dir: &Path, candidate: &str) -> Option<PathBuf> {
    let root = fs::canonicalize(offline_dir(data_dir)).ok()?;
    let target = fs::canonicalize(candidate.trim()).ok()?;
    if target.is_file() && target.starts_with(&root) {
        Some(target)
    } else {
        None
    }
}

pub struct OfflineStore {
    data_dir: PathBuf,
    entries: Vec<OfflineDownload>,
}

impl OfflineStore {
    pub fn open(data_dir: &Path) -> Self {
        let path = index_path(data_dir);
        let entries = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<OfflineDownload>>(&raw).ok())
            .unwrap_or_default();
        Self {
            data_dir: data_dir.to_path_buf(),
            entries,
        }
    }

    pub fn list(&self) -> Vec<OfflineDownload> {
        self.entries
            .iter()
            .filter(|e| Path::new(&e.file_path).is_file())
            .cloned()
            .collect()
    }

    #[allow(dead_code)]
    pub fn total_bytes(&self) -> u64 {
        self.list()
            .into_iter()
            .map(|e| e.size_bytes)
            .fold(0u64, u64::saturating_add)
    }

    pub fn find(&self, key: &str) -> Option<&OfflineDownload> {
        self.entries
            .iter()
            .find(|e| e.key == key && Path::new(&e.file_path).is_file())
    }

    pub fn upsert(&mut self, entry: OfflineDownload) -> Result<(), String> {
        let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        self.reload_locked();
        self.entries.retain(|e| e.key != entry.key);
        self.entries.push(entry);
        self.save_locked()
    }

    pub fn remove(&mut self, key: &str) -> Result<bool, String> {
        let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        self.reload_locked();
        let before = self.entries.len();
        let mut removed_paths = Vec::new();
        self.entries.retain(|e| {
            if e.key == key {
                removed_paths.push(e.file_path.clone());
                removed_paths.extend(e.subtitle_paths.iter().cloned());
                false
            } else {
                true
            }
        });
        for p in removed_paths {
            if let Some(allowed) = is_allowed_offline_path(&self.data_dir, &p) {
                let _ = fs::remove_file(allowed);
            }
        }
        if self.entries.len() != before {
            self.save_locked()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn reload_locked(&mut self) {
        let path = index_path(&self.data_dir);
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(parsed) = serde_json::from_str::<Vec<OfflineDownload>>(&raw) {
                self.entries = parsed;
            }
        }
    }

    fn save_locked(&self) -> Result<(), String> {
        let dir = offline_dir(&self.data_dir);
        fs::create_dir_all(&dir).map_err(|e| format!("Création dossier hors-ligne : {e}"))?;
        let data = serde_json::to_vec_pretty(&self.entries)
            .map_err(|e| format!("Sérialisation index hors-ligne : {e}"))?;
        let tmp = index_path(&self.data_dir).with_extension("json.tmp");
        crate::platform::permissions::write_private_file(&tmp, &data)?;
        fs::rename(&tmp, index_path(&self.data_dir))
            .map_err(|e| format!("Sauvegarde index hors-ligne : {e}"))
    }

    /// Removes unindexed files and stale `.part` leftovers from `offline/`.
    /// When `include_recent_parts` is `false`, `.part` files modified within 24 h are kept for Range resume.
    pub fn prune_orphans(&self, include_recent_parts: bool) -> usize {
        let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let dir = offline_dir(&self.data_dir);
        let Ok(entries) = fs::read_dir(&dir) else {
            return 0;
        };
        let mut keep = std::collections::HashSet::new();
        keep.insert("index.json".to_string());
        keep.insert("index.json.tmp".to_string());
        for entry in &self.entries {
            if let Some(name) = Path::new(&entry.file_path).file_name() {
                keep.insert(name.to_string_lossy().into_owned());
            }
            for sub in &entry.subtitle_paths {
                if let Some(name) = Path::new(sub).file_name() {
                    keep.insert(name.to_string_lossy().into_owned());
                }
            }
        }
        let active_stems: Vec<String> = active_downloads()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .map(|k| {
                let s: String = k
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                            c
                        } else {
                            '_'
                        }
                    })
                    .take(80)
                    .collect();
                if s.is_empty() {
                    "media".to_string()
                } else {
                    s
                }
            })
            .collect();

        let now = std::time::SystemTime::now();
        let max_part_age = Duration::from_secs(24 * 3600);
        let mut removed = 0usize;

        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if keep.contains(&name) {
                continue;
            }
            if name.ends_with(".part") {
                let stem_active = active_stems
                    .iter()
                    .any(|stem| name.starts_with(&format!("{stem}.")));
                if stem_active {
                    continue;
                }
                if !include_recent_parts {
                    let is_recent = entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|mt| now.duration_since(mt).ok())
                        .is_some_and(|age| age < max_part_age);
                    if is_recent {
                        continue;
                    }
                }
            }
            if fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        removed
    }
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

async fn get_following_safe_redirects(
    client: &reqwest::Client,
    start_url: &str,
    headers: Option<&HashMap<String, String>>,
    range_from: Option<u64>,
) -> Result<(Url, reqwest::Response), String> {
    let mut current = validate_http_url(start_url)?;
    let mut req_headers = HeaderMap::new();
    if let Some(map) = headers {
        for (k, v) in map {
            if let Some((clean_k, clean_v)) = crate::player::helpers::sanitize_http_header(k, v) {
                if let (Ok(name), Ok(val)) = (
                    HeaderName::from_bytes(clean_k.as_bytes()),
                    HeaderValue::from_str(&clean_v),
                ) {
                    req_headers.insert(name, val);
                }
            }
        }
    }
    if let Some(offset) = range_from.filter(|&o| o > 0) {
        if let Ok(val) = HeaderValue::from_str(&format!("bytes={offset}-")) {
            req_headers.insert(reqwest::header::RANGE, val);
        }
    }

    for hop in 0..=MAX_OFFLINE_REDIRECTS {
        let res = client
            .get(current.clone())
            .headers(req_headers.clone())
            .send()
            .await
            .map_err(|e| {
                scrub_secrets_from_text(&format!("Téléchargement impossible : {e}"), start_url)
            })?;
        let status = res.status();
        if is_redirect_status(status) {
            if hop == MAX_OFFLINE_REDIRECTS {
                return Err("Trop de redirections HTTP lors du téléchargement.".into());
            }
            let location = res
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "Redirection HTTP sans destination.".to_string())?;
            let next = current
                .join(location.trim())
                .map_err(|_| "URL de redirection invalide.".to_string())?;
            if !matches!(next.scheme(), "http" | "https") || next.host_str().is_none() {
                return Err("Protocole de redirection refusé.".into());
            }
            if next.origin() != current.origin() {
                req_headers.remove(reqwest::header::AUTHORIZATION);
                req_headers.remove(reqwest::header::COOKIE);
                req_headers.remove(reqwest::header::PROXY_AUTHORIZATION);
            }
            current = next;
            continue;
        }
        if status == StatusCode::RANGE_NOT_SATISFIABLE && range_from.is_some() {
            return Ok((current, res));
        }
        let res = res.error_for_status().map_err(|e| {
            scrub_secrets_from_text(&format!("Téléchargement impossible : {e}"), start_url)
        })?;
        return Ok((current, res));
    }
    Err("Trop de redirections HTTP lors du téléchargement.".into())
}

async fn download_subtitles_best_effort(
    client: &reqwest::Client,
    dir: &Path,
    base_stem: &str,
    subtitles: &[MpvExternalSubtitle],
) -> Vec<String> {
    let mut saved = Vec::new();
    for (idx, sub) in subtitles.iter().take(MAX_OFFLINE_SUBTITLES).enumerate() {
        let Ok((_, mut res)) = get_following_safe_redirects(client, &sub.url, None, None).await
        else {
            continue;
        };
        if res
            .content_length()
            .is_some_and(|len| len > MAX_OFFLINE_SUBTITLE_BYTES as u64)
        {
            continue;
        }
        let mut buf = Vec::new();
        let mut ok = true;
        while let Ok(Some(chunk)) = res.chunk().await {
            if buf.len().saturating_add(chunk.len()) > MAX_OFFLINE_SUBTITLE_BYTES {
                ok = false;
                break;
            }
            buf.extend_from_slice(&chunk);
        }
        if !ok || buf.is_empty() {
            continue;
        }
        let ext = safe_subtitle_ext(&sub.url);
        let path = dir.join(format!("{base_stem}.sub{idx}.{ext}"));
        if crate::platform::permissions::write_private_file(&path, &buf).is_ok() {
            saved.push(path.to_string_lossy().into_owned());
        }
    }
    saved
}

#[allow(dead_code)]
pub async fn download_to_offline(
    data_dir: &Path,
    meta: OfflineMeta,
    resolved_url: &str,
    headers: Option<&HashMap<String, String>>,
    subtitles: &[MpvExternalSubtitle],
    on_progress: impl Fn(u8) + Send + 'static,
) -> Result<OfflineDownload, String> {
    download_to_offline_detailed(data_dir, meta, resolved_url, headers, subtitles, move |p| {
        on_progress(p.percent)
    })
    .await
}

pub async fn download_to_offline_detailed(
    data_dir: &Path,
    meta: OfflineMeta,
    resolved_url: &str,
    headers: Option<&HashMap<String, String>>,
    subtitles: &[MpvExternalSubtitle],
    on_progress: impl Fn(DownloadProgress) + Send + 'static,
) -> Result<OfflineDownload, String> {
    download_to_offline_with_limit(
        data_dir,
        meta,
        resolved_url,
        headers,
        subtitles,
        MAX_OFFLINE_FILE_BYTES,
        on_progress,
    )
    .await
}

async fn download_to_offline_with_limit(
    data_dir: &Path,
    meta: OfflineMeta,
    resolved_url: &str,
    headers: Option<&HashMap<String, String>>,
    subtitles: &[MpvExternalSubtitle],
    max_bytes: u64,
    on_progress: impl Fn(DownloadProgress) + Send + 'static,
) -> Result<OfflineDownload, String> {
    validate_http_url(resolved_url)?;
    let dir = offline_dir(data_dir);
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Impossible de créer le dossier offline : {e}"))?;

    let key = offline_key(&meta.media_id, meta.season, meta.episode);
    let cancel_flag = Arc::new(AtomicBool::new(false));
    {
        let mut active = active_downloads().lock().unwrap_or_else(|e| e.into_inner());
        if active.contains_key(&key) {
            return Err("Un téléchargement est déjà en cours pour ce titre.".into());
        }
        active.insert(key.clone(), Arc::clone(&cancel_flag));
    }
    let _guard = DownloadGuard(key.clone());

    let filename = safe_offline_filename(&key, resolved_url);
    let base_stem = filename
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or(&filename)
        .to_string();
    let final_path = dir.join(&filename);
    let part_path = dir.join(format!("{filename}.part"));

    let client = reqwest::Client::builder()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;

    let existing_bytes = fs::metadata(&part_path)
        .ok()
        .map(|m| m.len())
        .filter(|&len| len > 0 && len < max_bytes);

    let (_, first_res) =
        get_following_safe_redirects(&client, resolved_url, headers, existing_bytes).await?;
    let mut res = if first_res.status() == StatusCode::RANGE_NOT_SATISFIABLE {
        let _ = fs::remove_file(&part_path);
        get_following_safe_redirects(&client, resolved_url, headers, None)
            .await?
            .1
    } else {
        first_res
    };

    let resumed = existing_bytes.is_some() && res.status() == StatusCode::PARTIAL_CONTENT;
    let start_offset = if resumed {
        existing_bytes.unwrap_or(0)
    } else {
        0
    };
    let total = start_offset.saturating_add(res.content_length().unwrap_or(0));
    if total > max_bytes {
        return Err("Fichier hors-ligne trop volumineux.".into());
    }

    let mut file = if resumed {
        let mut opts = OpenOptions::new();
        opts.write(true).append(true);
        opts.open(&part_path)
            .map_err(|e| format!("Reprise du fichier temporaire échouée : {e}"))?
    } else {
        create_private_file(&part_path)?
    };
    crate::platform::permissions::restrict_private_file(&part_path);

    let mut written = start_offset;
    let mut session_bytes = 0u64;
    let started_at = std::time::Instant::now();
    let mut last_pct = 255u8;

    while let Some(chunk) = match res.chunk().await {
        Ok(c) => c,
        Err(e) => {
            // Keep `.part` on network interruption so the next attempt can resume via HTTP Range.
            let _ = file.flush();
            return Err(scrub_secrets_from_text(
                &format!("Erreur réseau pendant le téléchargement (reprise possible) : {e}"),
                resolved_url,
            ));
        }
    } {
        if cancel_flag.load(Ordering::Acquire) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err("Téléchargement annulé.".into());
        }
        let chunk_len = chunk.len() as u64;
        written = written.saturating_add(chunk_len);
        session_bytes = session_bytes.saturating_add(chunk_len);
        if written > max_bytes {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err("Fichier hors-ligne trop volumineux.".into());
        }
        if let Err(e) = file.write_all(&chunk) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(format!("Erreur d'écriture disque : {e}"));
        }
        if let Some(raw_pct) = written.saturating_mul(100).checked_div(total) {
            let pct = raw_pct.min(100) as u8;
            if pct != last_pct
                && (pct == 100 || last_pct == 255 || pct.saturating_sub(last_pct) >= 2)
            {
                last_pct = pct;
                let elapsed = started_at.elapsed().as_secs_f64();
                let bytes_per_sec = if elapsed > 0.05 {
                    (session_bytes as f64 / elapsed).round() as u64
                } else {
                    0
                };
                let eta_secs = if bytes_per_sec > 0 && total > written {
                    Some((total - written) / bytes_per_sec)
                } else {
                    None
                };
                on_progress(DownloadProgress {
                    percent: pct,
                    bytes_per_sec,
                    eta_secs,
                    resumed,
                });
            }
        }
    }
    if cancel_flag.load(Ordering::Acquire) {
        drop(file);
        let _ = fs::remove_file(&part_path);
        return Err("Téléchargement annulé.".into());
    }
    if let Err(e) = file.flush() {
        drop(file);
        let _ = fs::remove_file(&part_path);
        return Err(format!("Validation disque échouée : {e}"));
    }
    drop(file);

    fs::rename(&part_path, &final_path)
        .map_err(|e| format!("Finalisation du fichier hors-ligne échouée : {e}"))?;
    crate::platform::permissions::restrict_private_file(&final_path);

    let subtitle_paths = download_subtitles_best_effort(&client, &dir, &base_stem, subtitles).await;

    let entry = OfflineDownload {
        key,
        media_id: meta.media_id,
        media_type: meta.media_type,
        title: meta.title,
        poster: meta.poster,
        season: meta.season,
        episode: meta.episode,
        file_path: final_path.to_string_lossy().into_owned(),
        subtitle_paths,
        size_bytes: written,
        downloaded_at: Utc::now().to_rfc3339(),
    };
    let mut store = OfflineStore::open(data_dir);
    store.upsert(entry.clone())?;
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_filename_and_preserves_allowed_video_extension() {
        assert_eq!(
            safe_offline_filename("tt0133093:s1e2", "https://cdn.example/video.mp4?tok=1"),
            "tt0133093_s1e2.mp4"
        );
        assert_eq!(
            safe_offline_filename("../evil/path", "https://cdn.example/movie.bin"),
            "___evil_path.mkv"
        );
        assert!(validate_http_url("file:///etc/passwd").is_err());
        assert!(validate_http_url("https://cdn.example/video.mkv").is_ok());
    }

    #[test]
    fn cancel_download_sets_flag_for_active_key() {
        let key = "cancel-test-key";
        let flag = Arc::new(AtomicBool::new(false));
        active_downloads()
            .lock()
            .unwrap()
            .insert(key.into(), Arc::clone(&flag));
        assert!(is_downloading(key));
        assert!(cancel_download(key));
        assert!(flag.load(Ordering::Acquire));
        active_downloads().lock().unwrap().remove(key);
        assert!(!cancel_download(key));
    }

    #[test]
    fn store_roundtrip_lookup_delete_and_path_confinement() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-offline-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let dir = offline_dir(&tmp);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("tt123.mkv");
        let sub = dir.join("tt123.sub0.srt");
        fs::write(&file, b"video").unwrap();
        fs::write(&sub, b"1\n00:00:00,000 --> 00:00:01,000\nHi\n").unwrap();

        assert!(is_allowed_offline_path(&tmp, &file.to_string_lossy()).is_some());
        assert!(is_allowed_offline_path(&tmp, "/etc/passwd").is_none());

        let mut store = OfflineStore::open(&tmp);
        let entry = OfflineDownload {
            key: "tt123".into(),
            media_id: "tt123".into(),
            media_type: "movie".into(),
            title: "Test".into(),
            poster: None,
            season: None,
            episode: None,
            file_path: file.to_string_lossy().into_owned(),
            subtitle_paths: vec![sub.to_string_lossy().into_owned()],
            size_bytes: 5,
            downloaded_at: Utc::now().to_rfc3339(),
        };
        store.upsert(entry.clone()).unwrap();

        let reloaded = OfflineStore::open(&tmp);
        assert_eq!(reloaded.find("tt123"), Some(&entry));
        assert_eq!(reloaded.total_bytes(), 5);

        let mut remover = OfflineStore::open(&tmp);
        assert!(remover.remove("tt123").unwrap());
        assert!(!file.exists());
        assert!(!sub.exists());
        assert!(remover.find("tt123").is_none());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn download_rejects_oversized_payload() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-offline-limit-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            if let Ok((mut sock, _)) = listener.accept().await {
                let body = vec![b'x'; 2048];
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            }
        });
        let meta = OfflineMeta {
            media_id: "tt999".into(),
            media_type: "movie".into(),
            title: "Big".into(),
            poster: None,
            season: None,
            episode: None,
        };
        let url = format!("http://{addr}/big.mp4");
        let res = download_to_offline_with_limit(&tmp, meta, &url, None, &[], 512, |_| {}).await;
        assert!(res.is_err());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn download_resumes_with_http_range_206() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-offline-range-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let dir = offline_dir(&tmp);
        fs::create_dir_all(&dir).unwrap();
        let part = dir.join("tt777.mp4.part");
        fs::write(&part, b"hello").unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                assert!(req.contains("range: bytes=5-"));
                let body = b"-world";
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 5-10/11\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(body).await;
            }
        });
        let meta = OfflineMeta {
            media_id: "tt777".into(),
            media_type: "movie".into(),
            title: "Range".into(),
            poster: None,
            season: None,
            episode: None,
        };
        let url = format!("http://{addr}/video.mp4");
        let entry = download_to_offline_with_limit(&tmp, meta, &url, None, &[], 1024, |_| {})
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(entry.size_bytes, 11);
        assert_eq!(fs::read(&entry.file_path).unwrap(), b"hello-world");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn download_restarts_cleanly_when_server_ignores_range() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-offline-200-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let dir = offline_dir(&tmp);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("tt778.mp4.part"), b"stale").unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                let body = b"fresh-data";
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(body).await;
            }
        });
        let meta = OfflineMeta {
            media_id: "tt778".into(),
            media_type: "movie".into(),
            title: "Fresh".into(),
            poster: None,
            season: None,
            episode: None,
        };
        let url = format!("http://{addr}/video.mp4");
        let entry = download_to_offline_with_limit(&tmp, meta, &url, None, &[], 1024, |_| {})
            .await
            .unwrap();
        assert_eq!(entry.size_bytes, 10);
        assert_eq!(fs::read(&entry.file_path).unwrap(), b"fresh-data");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn prune_orphans_keeps_indexed_and_recent_parts() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-offline-prune-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let dir = offline_dir(&tmp);
        fs::create_dir_all(&dir).unwrap();
        let kept = dir.join("tt100.mkv");
        let orphan = dir.join("stray.mkv");
        let recent_part = dir.join("tt200.mkv.part");
        fs::write(&kept, b"ok").unwrap();
        fs::write(&orphan, b"junk").unwrap();
        fs::write(&recent_part, b"partial").unwrap();

        let mut store = OfflineStore::open(&tmp);
        store
            .upsert(OfflineDownload {
                key: "tt100".into(),
                media_id: "tt100".into(),
                media_type: "movie".into(),
                title: "Keep".into(),
                poster: None,
                season: None,
                episode: None,
                file_path: kept.to_string_lossy().into_owned(),
                subtitle_paths: Vec::new(),
                size_bytes: 2,
                downloaded_at: Utc::now().to_rfc3339(),
            })
            .unwrap();

        assert_eq!(store.prune_orphans(false), 1);
        assert!(kept.exists());
        assert!(!orphan.exists());
        assert!(recent_part.exists());

        assert_eq!(store.prune_orphans(true), 1);
        assert!(!recent_part.exists());
        let _ = fs::remove_dir_all(&tmp);
    }
}
