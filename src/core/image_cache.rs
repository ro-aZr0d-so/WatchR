use image::imageops::FilterType;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::Duration;
use tokio::sync::{broadcast, Mutex};

const MAX_DISK_CACHE_BYTES: u64 = 150 * 1024 * 1024;
/// Posters and backdrops come from third-party addons: cap the download and
/// the decoded size so a huge or "decompression bomb" image cannot exhaust memory.
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const MAX_IMAGE_SIDE: u32 = 8192;
const MAX_DECODE_ALLOC: u64 = 256 * 1024 * 1024;
const DISK_PRUNE_EVERY: usize = 32;

type InFlightSender = broadcast::Sender<Option<DecodedImage>>;
type InFlightMap = Arc<std::sync::Mutex<HashMap<String, InFlightSender>>>;

struct InFlightGuard {
    map: InFlightMap,
    key: String,
    tx: InFlightSender,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut guard = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        guard.remove(&self.key);
    }
}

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
    in_flight: InFlightMap,
    max_entries: usize,
    max_disk_bytes: u64,
    disk_writes: AtomicUsize,
}

impl ImageCache {
    pub fn new() -> Arc<Self> {
        let disk_dir = crate::core::store::resolve_watchr_cache_dir().join("images");
        Self::with_dir(disk_dir, MAX_DISK_CACHE_BYTES)
    }

    pub(crate) fn with_dir(disk_dir: PathBuf, max_disk_bytes: u64) -> Arc<Self> {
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
            in_flight: Arc::new(std::sync::Mutex::new(HashMap::new())),
            max_entries: 260,
            max_disk_bytes,
            disk_writes: AtomicUsize::new(0),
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

    pub async fn fetch_or_load(&self, url: &str, max_w: u32, max_h: u32) -> Option<DecodedImage> {
        let trimmed = url.trim();
        if trimmed.is_empty()
            || (!trimmed.starts_with("http://") && !trimmed.starts_with("https://"))
        {
            return None;
        }
        let key = Self::cache_key(trimmed, max_w, max_h);

        for _ in 0..3 {
            if let Some(hit) = self.mem.lock().await.get(&key).cloned() {
                return Some(hit);
            }

            enum FlightRole {
                Leader(InFlightGuard),
                Follower(broadcast::Receiver<Option<DecodedImage>>),
            }

            let role = {
                let mut flight = self
                    .in_flight
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if let Some(existing_tx) = flight.get(&key) {
                    FlightRole::Follower(existing_tx.subscribe())
                } else {
                    let (tx, _rx) = broadcast::channel(1);
                    flight.insert(key.clone(), tx.clone());
                    FlightRole::Leader(InFlightGuard {
                        map: Arc::clone(&self.in_flight),
                        key: key.clone(),
                        tx,
                    })
                }
            };

            match role {
                FlightRole::Follower(mut rx) => match rx.recv().await {
                    Ok(img) => return img,
                    Err(_) => continue,
                },
                FlightRole::Leader(guard) => {
                    let result = self.load_and_decode(trimmed, &key, max_w, max_h).await;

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

                    let _ = guard.tx.send(result.clone());
                    drop(guard);
                    return result;
                }
            }
        }

        None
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
            let data = crate::core::stremio::read_limited(res, MAX_IMAGE_BYTES)
                .await
                .ok()?;
            if data.len() <= 5 * 1024 * 1024 {
                let data_copy = data.clone();
                let disk_file_write = disk_file.clone();
                let disk_dir = self.disk_dir.clone();
                let max_disk_bytes = self.max_disk_bytes;
                let should_prune = self
                    .disk_writes
                    .fetch_add(1, Ordering::Relaxed)
                    .is_multiple_of(DISK_PRUNE_EVERY);
                let _ = tokio::task::spawn_blocking(move || {
                    if std::fs::write(&disk_file_write, &data_copy).is_ok() && should_prune {
                        prune_disk_cache(&disk_dir, max_disk_bytes);
                    }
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

fn prune_disk_cache(dir: &Path, max_bytes: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total: u64 = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        let mtime = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        total = total.saturating_add(len);
        files.push((path, len, mtime));
    }
    if total <= max_bytes {
        return;
    }
    let target = (max_bytes * 80) / 100;
    files.sort_by_key(|(_, _, mtime)| *mtime);
    for (path, len, _) in files {
        if total <= target {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

fn decode_and_resize(bytes: &[u8], max_w: u32, max_h: u32) -> Option<DecodedImage> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let img = reader.decode().ok()?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn in_flight_guard_cleans_up_on_drop_and_deduplicates() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-img-guard-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cache = ImageCache::with_dir(tmp.clone(), 1024 * 1024);
        let key = "100x100:https://example.com/a.jpg".to_string();

        // Cancelled leader: Drop removes key and closes broadcast channel so follower wakes up.
        let mut rx = {
            let (tx, rx) = broadcast::channel(1);
            cache
                .in_flight
                .lock()
                .unwrap()
                .insert(key.clone(), tx.clone());
            let _guard = InFlightGuard {
                map: Arc::clone(&cache.in_flight),
                key: key.clone(),
                tx,
            };
            assert!(cache.in_flight.lock().unwrap().contains_key(&key));
            rx
        };
        assert!(!cache.in_flight.lock().unwrap().contains_key(&key));
        assert!(rx.recv().await.is_err());

        // Completed leader: follower receives broadcast DecodedImage and guard cleans up on drop.
        let mut rx2 = {
            let (tx, rx) = broadcast::channel(1);
            cache
                .in_flight
                .lock()
                .unwrap()
                .insert(key.clone(), tx.clone());
            let guard = InFlightGuard {
                map: Arc::clone(&cache.in_flight),
                key: key.clone(),
                tx,
            };
            let img = DecodedImage {
                width: 1,
                height: 1,
                rgba: vec![255, 0, 0, 255],
            };
            let _ = guard.tx.send(Some(img));
            rx
        };
        let received = rx2.recv().await.unwrap().unwrap();
        assert_eq!(received.width, 1);
        assert!(!cache.in_flight.lock().unwrap().contains_key(&key));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn oversized_images_are_not_decoded() {
        let encode = |w: u32, h: u32| {
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbaImage::new(w, h)
                .write_to(&mut out, image::ImageFormat::Png)
                .unwrap();
            out.into_inner()
        };
        assert!(decode_and_resize(&encode(64, 96), 32, 48).is_some());
        assert!(decode_and_resize(&encode(MAX_IMAGE_SIDE + 1, 1), 32, 48).is_none());
    }

    #[test]
    fn prune_disk_cache_evicts_oldest_files_over_limit() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-img-prune-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp).unwrap();

        let base_time = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        for (idx, name) in ["oldest.img", "middle.img", "newest.img"]
            .iter()
            .enumerate()
        {
            let p = tmp.join(name);
            let f = std::fs::File::create(&p).unwrap();
            use std::io::Write;
            (&f).write_all(&[1u8; 100]).unwrap();
            f.set_modified(base_time + Duration::from_secs(idx as u64 * 10))
                .unwrap();
        }

        // Total is 300 bytes > 200 max; target is 80% of 200 = 160 bytes -> only newest.img (100B) remains.
        prune_disk_cache(&tmp, 200);
        assert!(!tmp.join("oldest.img").exists());
        assert!(!tmp.join("middle.img").exists());
        assert!(tmp.join("newest.img").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
