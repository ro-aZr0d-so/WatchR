use image::imageops::FilterType;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct ImageCache {
    client: reqwest::Client,
    disk_dir: PathBuf,
    mem: Mutex<HashMap<String, DecodedImage>>,
    order: Mutex<Vec<String>>,
    in_flight: Mutex<HashSet<String>>,
    max_entries: usize,
}

impl ImageCache {
    pub fn new() -> Arc<Self> {
        let cache_root = std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
            .unwrap_or_else(std::env::temp_dir);
        let disk_dir = cache_root.join("watchr-rust").join("images");
        let _ = std::fs::create_dir_all(&disk_dir);

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .user_agent("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/131.0.0.0")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Arc::new(Self {
            client,
            disk_dir,
            mem: Mutex::new(HashMap::new()),
            order: Mutex::new(Vec::new()),
            in_flight: Mutex::new(HashSet::new()),
            max_entries: 260,
        })
    }

    fn cache_key(url: &str, max_w: u32, max_h: u32) -> String {
        format!("{max_w}x{max_h}:{url}")
    }

    fn disk_path(&self, key: &str) -> PathBuf {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in key.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        self.disk_dir.join(format!("{h:016x}.img"))
    }

    #[allow(dead_code)]
    pub async fn get_cached(&self, url: &str, max_w: u32, max_h: u32) -> Option<DecodedImage> {
        let key = Self::cache_key(url, max_w, max_h);
        self.mem.lock().await.get(&key).cloned()
    }

    pub async fn fetch_or_load(
        &self,
        url: &str,
        max_w: u32,
        max_h: u32,
    ) -> Option<DecodedImage> {
        let trimmed = url.trim();
        if trimmed.is_empty()
            || (!trimmed.starts_with("http://") && !trimmed.starts_with("https://"))
        {
            return None;
        }
        let key = Self::cache_key(trimmed, max_w, max_h);
        if let Some(hit) = self.mem.lock().await.get(&key).cloned() {
            return Some(hit);
        }

        {
            let mut flight = self.in_flight.lock().await;
            if !flight.insert(key.clone()) {
                return None;
            }
        }

        let result = self.load_and_decode(trimmed, &key, max_w, max_h).await;
        self.in_flight.lock().await.remove(&key);

        if let Some(ref img) = result {
            let mut mem = self.mem.lock().await;
            let mut order = self.order.lock().await;
            if !mem.contains_key(&key) {
                order.push(key.clone());
            }
            mem.insert(key, img.clone());
            while order.len() > self.max_entries {
                let oldest = order.remove(0);
                mem.remove(&oldest);
            }
        }
        result
    }

    async fn load_and_decode(
        &self,
        url: &str,
        key: &str,
        max_w: u32,
        max_h: u32,
    ) -> Option<DecodedImage> {
        let disk_file = self.disk_path(key);
        let disk_file_read = disk_file.clone();
        let bytes = if let Ok(Ok(existing)) =
            tokio::task::spawn_blocking(move || std::fs::read(&disk_file_read)).await
        {
            existing
        } else {
            let res = self.client.get(url).send().await.ok()?;
            if !res.status().is_success() {
                return None;
            }
            let data = res.bytes().await.ok()?.to_vec();
            if data.len() <= 5 * 1024 * 1024 {
                let data_copy = data.clone();
                let disk_file_write = disk_file.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    std::fs::write(&disk_file_write, &data_copy)
                })
                .await;
            }
            data
        };

        tokio::task::spawn_blocking(move || decode_and_resize(&bytes, max_w, max_h))
            .await
            .ok()
            .flatten()
    }
}

fn decode_and_resize(bytes: &[u8], max_w: u32, max_h: u32) -> Option<DecodedImage> {
    let img = image::load_from_memory(bytes).ok()?;
    let resized = if img.width() > max_w || img.height() > max_h {
        img.resize(max_w, max_h, FilterType::Triangle)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let (width, height) = rgba.dimensions();
    Some(DecodedImage {
        width,
        height,
        rgba: rgba.into_raw(),
    })
}
