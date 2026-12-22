//! Local offline media storage: streams HTTP downloads into `<data_dir>/offline/`
//! with an `index.json` catalog so titles can be played with zero connectivity.

use chrono::Utc;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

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

    pub fn find(&self, key: &str) -> Option<&OfflineDownload> {
        self.entries
            .iter()
            .find(|e| e.key == key && Path::new(&e.file_path).is_file())
    }

    pub fn upsert(&mut self, entry: OfflineDownload) -> Result<(), String> {
        self.entries.retain(|e| e.key != entry.key);
        self.entries.push(entry);
        self.save()
    }

    pub fn remove(&mut self, key: &str) -> Result<bool, String> {
        let before = self.entries.len();
        let mut removed_paths = Vec::new();
        self.entries.retain(|e| {
            if e.key == key {
                removed_paths.push(e.file_path.clone());
                false
            } else {
                true
            }
        });
        for p in removed_paths {
            let _ = fs::remove_file(p);
        }
        if self.entries.len() != before {
            self.save()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn save(&self) -> Result<(), String> {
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

pub async fn download_to_offline(
    data_dir: &Path,
    meta: OfflineMeta,
    resolved_url: &str,
    headers: Option<&HashMap<String, String>>,
    on_progress: impl Fn(u8) + Send + 'static,
) -> Result<OfflineDownload, String> {
    let dir = offline_dir(data_dir);
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Impossible de créer le dossier offline : {e}"))?;

    let key = offline_key(&meta.media_id, meta.season, meta.episode);
    let filename = safe_offline_filename(&key, resolved_url);
    let final_path = dir.join(&filename);
    let part_path = dir.join(format!("{filename}.part"));

    let mut req_headers = HeaderMap::new();
    if let Some(map) = headers {
        for (k, v) in map {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.trim().as_bytes()),
                HeaderValue::from_str(v.trim()),
            ) {
                req_headers.insert(name, val);
            }
        }
    }
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;
    let mut res = client
        .get(resolved_url)
        .headers(req_headers)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Téléchargement impossible : {e}"))?;

    let total = res.content_length().unwrap_or(0);
    let mut file = fs::File::create(&part_path)
        .map_err(|e| format!("Création du fichier temporaire échouée : {e}"))?;
    let mut written = 0u64;
    let mut last_pct = 255u8;

    while let Some(chunk) = match res.chunk().await {
        Ok(c) => c,
        Err(e) => {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(format!("Erreur réseau pendant le téléchargement : {e}"));
        }
    } {
        if let Err(e) = file.write_all(&chunk) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(format!("Erreur d'écriture disque : {e}"));
        }
        written = written.saturating_add(chunk.len() as u64);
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
    if let Err(e) = file.flush() {
        drop(file);
        let _ = fs::remove_file(&part_path);
        return Err(format!("Validation disque échouée : {e}"));
    }
    drop(file);

    fs::rename(&part_path, &final_path)
        .map_err(|e| format!("Finalisation du fichier hors-ligne échouée : {e}"))?;

    let entry = OfflineDownload {
        key,
        media_id: meta.media_id,
        media_type: meta.media_type,
        title: meta.title,
        poster: meta.poster,
        season: meta.season,
        episode: meta.episode,
        file_path: final_path.to_string_lossy().into_owned(),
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
        fs::write(&file, b"video").unwrap();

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
            size_bytes: 5,
            downloaded_at: Utc::now().to_rfc3339(),
        };
        store.upsert(entry.clone()).unwrap();

        let reloaded = OfflineStore::open(&tmp);
        assert_eq!(reloaded.find("tt123"), Some(&entry));

        let mut remover = OfflineStore::open(&tmp);
        assert!(remover.remove("tt123").unwrap());
        assert!(!file.exists());
        assert!(remover.find("tt123").is_none());

        let _ = fs::remove_dir_all(&tmp);
    }
}
