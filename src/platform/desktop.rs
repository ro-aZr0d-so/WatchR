use std::path::{Path, PathBuf};

pub enum DialogPick {
    Selected(PathBuf),
    Cancelled,
    Unavailable,
}

/// Only plain web links reach the system opener: addons supply these URLs, and
/// `file://` or custom schemes would launch arbitrary local handlers.
pub fn browser_url(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw.trim()).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.host_str().is_some()).then(|| url.to_string())
}

/// Opens `url` in the system browser without blocking the UI or leaving zombie processes.
pub fn open_in_browser(url: &str) {
    let Some(url) = browser_url(url) else {
        tracing::warn!("Lien externe refusé (seuls http et https sont ouverts)");
        return;
    };

    #[cfg(target_os = "android")]
    {
        super::android::open_url(&url);
        return;
    }

    #[cfg(not(target_os = "android"))]
    {
        std::thread::Builder::new()
            .name("watchr-browser-open".into())
            .spawn(move || {
                // Not `cmd /C start`: cmd would interpret `&` in the URL as a command separator.
                #[cfg(target_os = "windows")]
                let res = std::process::Command::new("rundll32")
                    .args(["url.dll,FileProtocolHandler", &url])
                    .spawn();
                #[cfg(target_os = "macos")]
                let res = std::process::Command::new("open").arg(&url).spawn();
                #[cfg(not(any(target_os = "windows", target_os = "macos")))]
                let res = std::process::Command::new("xdg-open").arg(&url).spawn();

                match res {
                    Ok(mut child) => {
                        let _ = child.wait();
                    }
                    Err(err) => {
                        tracing::warn!("Impossible d'ouvrir le navigateur : {err}");
                    }
                }
            })
            .ok();
    }
}

/// Opens one of WatchR's own folders in the file manager (never a path from an addon).
#[cfg(not(target_os = "android"))]
pub fn open_local_folder(dir: &Path) {
    #[cfg(target_os = "windows")]
    let opener = "explorer";
    #[cfg(target_os = "macos")]
    let opener = "open";
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let opener = "xdg-open";
    match std::process::Command::new(opener).arg(dir).spawn() {
        // Reap the child off the UI thread so it never lingers as a zombie.
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(err) => tracing::warn!("Impossible d'ouvrir le dossier : {err}"),
    }
}

pub fn pick_backup_save_path(default_file: &Path) -> DialogPick {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
    {
        super::linux::run_file_dialog(true, default_file)
    }
    #[cfg(target_os = "macos")]
    {
        super::macos::pick_save_path(default_file)
    }
    #[cfg(target_os = "windows")]
    {
        super::windows::pick_save_path(default_file)
    }
    #[cfg(target_os = "android")]
    {
        let _ = default_file;
        DialogPick::Unavailable
    }
}

pub fn pick_subtitle_open_path() -> DialogPick {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
    {
        super::linux::run_subtitle_dialog()
    }
    #[cfg(target_os = "macos")]
    {
        super::macos::pick_subtitle_path()
    }
    #[cfg(target_os = "windows")]
    {
        super::windows::pick_subtitle_path()
    }
    #[cfg(target_os = "android")]
    {
        DialogPick::Unavailable
    }
}

pub fn pick_backup_open_path(default_dir: &Path) -> DialogPick {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
    {
        super::linux::run_file_dialog(false, default_dir)
    }
    #[cfg(target_os = "macos")]
    {
        super::macos::pick_open_path(default_dir)
    }
    #[cfg(target_os = "windows")]
    {
        super::windows::pick_open_path(default_dir)
    }
    #[cfg(target_os = "android")]
    {
        let _ = default_dir;
        DialogPick::Unavailable
    }
}
