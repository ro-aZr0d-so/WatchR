use std::path::PathBuf;
use std::sync::OnceLock;

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
static ANDROID_TV: OnceLock<bool> = OnceLock::new();

pub fn init_from_android_app(internal_data: Option<PathBuf>, is_tv: bool) {
    if let Some(dir) = internal_data {
        let _ = DATA_DIR.set(dir);
    }
    let _ = ANDROID_TV.set(is_tv);
}

pub fn data_dir() -> PathBuf {
    DATA_DIR
        .get()
        .cloned()
        .unwrap_or_else(|| std::env::temp_dir().join("watchr-android"))
}

pub fn cache_dir() -> PathBuf {
    data_dir().join("cache")
}

pub fn is_android_tv() -> bool {
    *ANDROID_TV.get().unwrap_or(&false)
}

pub fn open_url(url: &str) {
    tracing::info!(target: "watchr::android", url, "Ouverture URL externe demandée sur Android");
}
