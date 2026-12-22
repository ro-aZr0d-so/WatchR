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
        let Ok((_, mut res)) = get_following_safe_redirects(client, &sub.url, None).await else {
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

pub async fn download_to_offline(
    data_dir: &Path,
    meta: OfflineMeta,
    resolved_url: &str,
    headers: Option<&HashMap<String, String>>,
    subtitles: &[MpvExternalSubtitle],
    on_progress: impl Fn(u8) + Send + 'static,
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
    on_progress: impl Fn(u8) + Send + 'static,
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
    let (_, mut res) = get_following_safe_redirects(&client, resolved_url, headers).await?;

    let total = res.content_length().unwrap_or(0);
    if total > max_bytes {
        return Err("Fichier hors-ligne trop volumineux.".into());
    }
    let mut file = create_private_file(&part_path)?;
    let mut written = 0u64;
    let mut last_pct = 255u8;

    while let Some(chunk) = match res.chunk().await {
        Ok(c) => c,
        Err(e) => {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(scrub_secrets_from_text(
                &format!("Erreur réseau pendant le téléchargement : {e}"),
                resolved_url,
            ));
        }
    } {
        if cancel_flag.load(Ordering::Acquire) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err("Téléchargement annulé.".into());
        }
        written = written.saturating_add(chunk.len() as u64);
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
                on_progress(pct);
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
}
