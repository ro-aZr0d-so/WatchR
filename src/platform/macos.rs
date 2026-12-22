use super::desktop::DialogPick;
use super::paths::non_empty_env_path;
use super::updater::write_part_verified;
use std::path::{Path, PathBuf};
use watchr_shared::ClientRelease;

pub fn legacy_data_dir() -> PathBuf {
    non_empty_env_path("HOME")
        .map(|h| h.join("Library").join("Application Support").join("WatchR"))
        .unwrap_or_else(|| std::env::temp_dir().join("WatchR"))
}

pub fn watchr_dirs(fallback_dir: &Path) -> (PathBuf, PathBuf) {
    let Some(home) = non_empty_env_path("HOME") else {
        return (fallback_dir.join("config"), fallback_dir.join("data"));
    };
    let legacy_cfg = home.join(".config").join("watchr");
    let legacy_data = home.join(".local").join("share").join("watchr");
    if legacy_cfg.join("watchr.db").exists() {
        return (legacy_cfg, legacy_data);
    }
    let app_support = home
        .join("Library")
        .join("Application Support")
        .join("WatchR");
    (app_support.clone(), app_support)
}

pub fn cache_dir() -> PathBuf {
    non_empty_env_path("HOME")
        .map(|h| h.join("Library").join("Caches").join("WatchR"))
        .unwrap_or_else(|| std::env::temp_dir().join("watchr-rust"))
}

pub(crate) fn escape_applescript_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn pick_save_path(default_file: &Path) -> DialogPick {
    let dir = default_file
        .parent()
        .map(|p| escape_applescript_string(&p.to_string_lossy()))
        .unwrap_or_default();
    let name = default_file
        .file_name()
        .map(|n| escape_applescript_string(&n.to_string_lossy()))
        .unwrap_or_else(|| "watchr-backup.json".into());
    let script = format!(
        "POSIX path of (choose file name with prompt \"Exporter la sauvegarde WatchR\" default name \"{name}\" default location POSIX file \"{dir}\")"
    );
    run_osascript_dialog(&script)
}

pub fn pick_subtitle_path() -> DialogPick {
    let script = "POSIX path of (choose file with prompt \"Choisir un sous-titre local\" of type {\"srt\", \"ass\", \"ssa\", \"vtt\", \"sub\"})";
    run_osascript_dialog(script)
}

pub fn pick_open_path(default_dir: &Path) -> DialogPick {
    let dir = escape_applescript_string(&default_dir.to_string_lossy());
    let script = format!(
        "POSIX path of (choose file with prompt \"Importer une sauvegarde WatchR\" of type {{\"public.json\"}} default location POSIX file \"{dir}\")"
    );
    run_osascript_dialog(&script)
}

fn run_osascript_dialog(script: &str) -> DialogPick {
    match std::process::Command::new("osascript")
        .args(["-e", script])
        .output()
    {
        Ok(out) => {
            if !out.status.success() {
                return DialogPick::Cancelled;
            }
            let picked = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if picked.is_empty() {
                DialogPick::Cancelled
            } else {
                DialogPick::Selected(PathBuf::from(picked))
            }
        }
        Err(_) => DialogPick::Unavailable,
    }
}

pub fn running_app_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let contents = exe.parent()?.parent()?;
    if contents.file_name()? != "Contents" {
        return None;
    }
    let app_dir = contents.parent()?;
    let ext = app_dir.extension()?.to_string_lossy();
    ext.eq_ignore_ascii_case("app")
        .then(|| app_dir.to_path_buf())
}

pub fn apply_app_bundle_update(
    app_dir: &Path,
    release: &ClientRelease,
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
) -> Result<(), String> {
    let part = app_dir.with_extension(format!("zip.part.{}", std::process::id()));
    write_part_verified(&part, release.size, &release.sha256, rx, || {
        let stage = app_dir.with_extension("stage");
        if stage.exists() {
            let _ = std::fs::remove_dir_all(&stage);
        }
        std::fs::create_dir_all(&stage).map_err(|e| e.to_string())?;
        let status = std::process::Command::new("ditto")
            .args(["-xk"])
            .arg(&part)
            .arg(&stage)
            .status()
            .map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&part);
        if !status.success() {
            let _ = std::fs::remove_dir_all(&stage);
            return Err("Extraction de WatchR.app impossible".into());
        }
        let new_app = stage.join("WatchR.app");
        if !new_app.is_dir() {
            let _ = std::fs::remove_dir_all(&stage);
            return Err("Bundle WatchR.app introuvable dans l'archive".into());
        }
        let backup = app_dir.with_extension("app.old");
        if backup.exists() {
            let _ = std::fs::remove_dir_all(&backup);
        }
        std::fs::rename(app_dir, &backup).map_err(|e| e.to_string())?;
        if let Err(err) = std::fs::rename(&new_app, app_dir) {
            let _ = std::fs::rename(&backup, app_dir);
            let _ = std::fs::remove_dir_all(&stage);
            return Err(err.to_string());
        }
        let _ = std::fs::remove_dir_all(&backup);
        let _ = std::fs::remove_dir_all(&stage);
        Ok(())
    })
}
