use std::fs;
use std::path::{Path, PathBuf};

pub(crate) fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Default legacy data directory used as fallback before XDG/OS user dirs.
pub fn default_legacy_app_data_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        super::windows::legacy_data_dir()
    }
    #[cfg(target_os = "macos")]
    {
        super::macos::legacy_data_dir()
    }
    #[cfg(target_os = "android")]
    {
        super::android::data_dir()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "android")))]
    {
        non_empty_env_path("HOME")
            .map(|h| h.join(".local").join("share").join("watchr"))
            .unwrap_or_else(|| std::env::temp_dir().join("watchr"))
    }
}

/// Resolves standard config and data directories for the active OS.
pub fn resolve_watchr_dirs(fallback_dir: &Path) -> (PathBuf, PathBuf) {
    #[cfg(target_os = "windows")]
    let (config_dir, data_dir) = super::windows::watchr_dirs(fallback_dir);

    #[cfg(target_os = "macos")]
    let (config_dir, data_dir) = super::macos::watchr_dirs(fallback_dir);

    #[cfg(target_os = "android")]
    let (config_dir, data_dir) = {
        let base = super::android::data_dir();
        let _ = fallback_dir;
        (base.join("config"), base.join("data"))
    };

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "android")))]
    let (config_dir, data_dir) = {
        let home = non_empty_env_path("HOME");
        let cfg = non_empty_env_path("XDG_CONFIG_HOME")
            .or_else(|| home.as_ref().map(|h| h.join(".config")));
        let data = non_empty_env_path("XDG_DATA_HOME")
            .or_else(|| home.as_ref().map(|h| h.join(".local").join("share")));
        (
            cfg.map(|p| p.join("watchr"))
                .unwrap_or_else(|| fallback_dir.join("config")),
            data.map(|p| p.join("watchr"))
                .unwrap_or_else(|| fallback_dir.join("data")),
        )
    };

    let _ = fs::create_dir_all(&config_dir);
    let _ = fs::create_dir_all(&data_dir);
    (config_dir, data_dir)
}

/// Resolves the standard cache root directory for WatchR (images, temporary cache).
pub fn resolve_watchr_cache_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        super::windows::cache_dir()
    }
    #[cfg(target_os = "macos")]
    {
        super::macos::cache_dir()
    }
    #[cfg(target_os = "android")]
    {
        super::android::cache_dir()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "android")))]
    {
        non_empty_env_path("XDG_CACHE_HOME")
            .or_else(|| non_empty_env_path("HOME").map(|h| h.join(".cache")))
            .unwrap_or_else(std::env::temp_dir)
            .join("watchr-rust")
    }
}
