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

/// Folder holding the desktop log files (`watchr.log`, previous run in `watchr.log.1`).
pub fn log_dir() -> PathBuf {
    resolve_watchr_dirs(&default_legacy_app_data_dir())
        .1
        .join("logs")
}

/// Folder for files WatchR exports for other apps (calendar, ...).
pub fn export_dir() -> PathBuf {
    resolve_watchr_dirs(&default_legacy_app_data_dir())
        .1
        .join("exports")
}

/// Opens this run's log file, keeping the previous run's as `.1`.
// shortcut: one file per launch with no size cap; add rotation by size if sessions get huge.
pub fn open_log_file(dir: &Path) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("watchr.log");
    let _ = std::fs::rename(&path, dir.join("watchr.log.1"));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(path)
}

#[cfg(test)]
mod log_file_tests {
    use super::open_log_file;
    use std::io::Write;

    #[test]
    fn keeps_previous_run_as_dot_one() {
        let dir = std::env::temp_dir().join(format!("watchr-logs-{}", std::process::id()));
        open_log_file(&dir).unwrap().write_all(b"first").unwrap();
        open_log_file(&dir).unwrap().write_all(b"second").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("watchr.log.1")).unwrap(),
            "first"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("watchr.log")).unwrap(),
            "second"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
