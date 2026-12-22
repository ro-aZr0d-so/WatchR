use super::desktop::DialogPick;
use super::paths::non_empty_env_path;
use super::updater::write_part_verified;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use watchr_shared::ClientRelease;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn legacy_data_dir() -> PathBuf {
    non_empty_env_path("LOCALAPPDATA")
        .or_else(|| non_empty_env_path("APPDATA"))
        .or_else(|| non_empty_env_path("USERPROFILE").map(|h| h.join("AppData").join("Local")))
        .unwrap_or_else(std::env::temp_dir)
        .join("watchr")
}

pub fn watchr_dirs(fallback_dir: &Path) -> (PathBuf, PathBuf) {
    let profile = non_empty_env_path("USERPROFILE");
    let cfg = non_empty_env_path("APPDATA")
        .or_else(|| profile.as_ref().map(|h| h.join("AppData").join("Roaming")));
    let data = non_empty_env_path("LOCALAPPDATA")
        .or_else(|| non_empty_env_path("APPDATA"))
        .or_else(|| profile.as_ref().map(|h| h.join("AppData").join("Local")));
    (
        cfg.map(|p| p.join("watchr"))
            .unwrap_or_else(|| fallback_dir.join("config")),
        data.map(|p| p.join("watchr"))
            .unwrap_or_else(|| fallback_dir.join("data")),
    )
}

pub fn cache_dir() -> PathBuf {
    non_empty_env_path("LOCALAPPDATA")
        .or_else(|| non_empty_env_path("USERPROFILE").map(|h| h.join("AppData").join("Local")))
        .unwrap_or_else(std::env::temp_dir)
        .join("watchr-rust")
}

/// Restricts ACLs on private files (SQLite DB, backups) to the current Windows user.
pub fn restrict_file_acl(path: &Path) {
    let Some(user) = std::env::var_os("USERNAME").filter(|u| !u.is_empty()) else {
        return;
    };
    let grant = format!("{}:(F)", user.to_string_lossy());
    let res = std::process::Command::new("icacls")
        .arg(path)
        .args(["/inheritance:r", "/grant:r", &grant])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    if let Err(err) = res {
        tracing::warn!(
            target: "watchr::store",
            path = %path.display(),
            error = %err,
            "Impossible de restreindre les ACL Windows"
        );
    }
}

pub fn pick_save_path(default_file: &Path) -> DialogPick {
    let dir = default_file
        .parent()
        .map(|p| p.to_string_lossy().replace('\'', "''"))
        .unwrap_or_default();
    let name = default_file
        .file_name()
        .map(|n| n.to_string_lossy().replace('\'', "''"))
        .unwrap_or_else(|| "watchr-backup.json".into());
    let ps = format!(
        "Add-Type -AssemblyName System.Windows.Forms; \
         $d = New-Object System.Windows.Forms.SaveFileDialog; \
         $d.Filter = 'JSON (*.json)|*.json'; \
         $d.InitialDirectory = '{dir}'; \
         $d.FileName = '{name}'; \
         if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.FileName }} else {{ exit 1 }}"
    );
    run_powershell_dialog(&ps)
}

pub fn pick_subtitle_path() -> DialogPick {
    let ps = "Add-Type -AssemblyName System.Windows.Forms; \
              $d = New-Object System.Windows.Forms.OpenFileDialog; \
              $d.Filter = 'Sous-titres (*.srt;*.ass;*.ssa;*.vtt;*.sub)|*.srt;*.ass;*.ssa;*.vtt;*.sub'; \
              if ($d.ShowDialog() -eq 'OK') { Write-Output $d.FileName } else { exit 1 }";
    run_powershell_dialog(ps)
}

pub fn pick_open_path(default_dir: &Path) -> DialogPick {
    let dir = default_dir.to_string_lossy().replace('\'', "''");
    let ps = format!(
        "Add-Type -AssemblyName System.Windows.Forms; \
         $d = New-Object System.Windows.Forms.OpenFileDialog; \
         $d.Filter = 'JSON (*.json)|*.json'; \
         $d.InitialDirectory = '{dir}'; \
         if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.FileName }} else {{ exit 1 }}"
    );
    run_powershell_dialog(&ps)
}

fn run_powershell_dialog(ps: &str) -> DialogPick {
    match std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", ps])
        .creation_flags(CREATE_NO_WINDOW)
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

pub fn running_portable_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let name = exe.file_name()?.to_string_lossy().to_ascii_lowercase();
    (name == "watchr-rust.exe" || name == "watchr.exe").then_some(exe)
}

pub fn cleanup_old_binary() {
    if let Ok(exe) = std::env::current_exe() {
        let old = exe.with_extension("exe.old");
        if old.exists() {
            let _ = std::fs::remove_file(&old);
        }
        if let Some(dir) = exe.parent() {
            let old_dll = dir.join("libmpv-2.dll.old");
            if old_dll.exists() {
                let _ = std::fs::remove_file(&old_dll);
            }
        }
    }
}

pub fn apply_portable_update(
    exe_path: &Path,
    release: &ClientRelease,
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
) -> Result<(), String> {
    let part = exe_path.with_extension(format!("zip.part.{}", std::process::id()));
    let old = exe_path.with_extension("exe.old");
    write_part_verified(&part, release.size, &release.sha256, rx, || {
        let stage = exe_path.with_extension("stage");
        if stage.exists() {
            let _ = std::fs::remove_dir_all(&stage);
        }
        let zip_esc = part.to_string_lossy().replace('\'', "''");
        let stage_esc = stage.to_string_lossy().replace('\'', "''");
        let expand_ps = format!(
            "Add-Type -AssemblyName System.IO.Compression.FileSystem; \
             $dest = [System.IO.Path]::GetFullPath('{stage_esc}') + [System.IO.Path]::DirectorySeparatorChar; \
             [System.IO.Directory]::CreateDirectory($dest) | Out-Null; \
             $zip = [System.IO.Compression.ZipFile]::OpenRead('{zip_esc}'); \
             try {{ \
               foreach ($entry in $zip.Entries) {{ \
                 $target = [System.IO.Path]::GetFullPath([System.IO.Path]::Combine($dest, $entry.FullName)); \
                 if (-not $target.StartsWith($dest, [System.StringComparison]::OrdinalIgnoreCase)) {{ throw 'Zip Slip detected' }} \
                 if ($entry.FullName.EndsWith('/') -or $entry.FullName.EndsWith('\\')) {{ \
                   [System.IO.Directory]::CreateDirectory($target) | Out-Null; \
                 }} else {{ \
                   [System.IO.Directory]::CreateDirectory([System.IO.Path]::GetDirectoryName($target)) | Out-Null; \
                   [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $target, $true); \
                 }} \
               }} \
             }} finally {{ $zip.Dispose() }}"
        );
        let status = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &expand_ps])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&part);
        if !status.success() {
            let _ = std::fs::remove_dir_all(&stage);
            return Err("Extraction de la mise à jour Windows impossible".into());
        }
        let new_exe = stage.join("watchr-rust.exe");
        if !new_exe.is_file() {
            let _ = std::fs::remove_dir_all(&stage);
            return Err("Exécutable watchr-rust.exe manquant dans l'archive".into());
        }
        if old.exists() {
            let _ = std::fs::remove_file(&old);
        }
        std::fs::rename(exe_path, &old).map_err(|e| e.to_string())?;
        if let Err(err) = std::fs::rename(&new_exe, exe_path) {
            let _ = std::fs::rename(&old, exe_path);
            let _ = std::fs::remove_dir_all(&stage);
            return Err(err.to_string());
        }
        let new_dll = stage.join("libmpv-2.dll");
        if new_dll.is_file() {
            if let Some(dir) = exe_path.parent() {
                let dst_dll = dir.join("libmpv-2.dll");
                let old_dll = dir.join("libmpv-2.dll.old");
                if old_dll.exists() {
                    let _ = std::fs::remove_file(&old_dll);
                }
                if dst_dll.exists() {
                    let _ = std::fs::rename(&dst_dll, &old_dll);
                }
                if std::fs::rename(&new_dll, &dst_dll).is_err() {
                    let _ = std::fs::copy(&new_dll, &dst_dll);
                }
            }
        }
        let _ = std::fs::remove_dir_all(&stage);
        Ok(())
    })
}

/// Registers `stremio://` handler in HKCU without administrator privileges.
#[allow(dead_code)]
pub fn register_stremio_protocol() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let cmd = format!("\"{}\" \"%1\"", exe.display());
    for args in [
        vec![
            "add",
            r"HKCU\Software\Classes\stremio",
            "/ve",
            "/d",
            "URL:Stremio Protocol",
            "/f",
        ],
        vec![
            "add",
            r"HKCU\Software\Classes\stremio",
            "/v",
            "URL Protocol",
            "/d",
            "",
            "/f",
        ],
        vec![
            "add",
            r"HKCU\Software\Classes\stremio\shell\open\command",
            "/ve",
            "/d",
            &cmd,
            "/f",
        ],
    ] {
        let status = std::process::Command::new("reg")
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err("Enregistrement stremio:// échoué".into());
        }
    }
    Ok(())
}
