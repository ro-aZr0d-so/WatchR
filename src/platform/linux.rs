use super::desktop::DialogPick;
use std::path::{Path, PathBuf};

pub fn running_appimage() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE").map(PathBuf::from)
}

pub fn is_steam_deck_gaming_mode() -> bool {
    std::env::var_os("STEAM_GAMEPADUI").is_some_and(|v| v == "1")
        || std::env::var_os("SteamDeck").is_some_and(|v| v == "1")
}

pub fn run_subtitle_dialog() -> DialogPick {
    use std::io::ErrorKind;
    match std::process::Command::new("zenity")
        .args([
            "--file-selection",
            "--title=Choisir un sous-titre local",
            "--file-filter=Sous-titres (*.srt *.ass *.ssa *.vtt *.sub) | *.srt *.ass *.ssa *.vtt *.sub",
        ])
        .output()
    {
        Ok(out) => {
            if !out.status.success() {
                return DialogPick::Cancelled;
            }
            let picked = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return if picked.is_empty() {
                DialogPick::Cancelled
            } else {
                DialogPick::Selected(PathBuf::from(picked))
            };
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(_) => return DialogPick::Unavailable,
    }
    match std::process::Command::new("kdialog")
        .args([
            "--getopenfilename",
            ".",
            "*.srt *.ass *.ssa *.vtt *.sub|Sous-titres",
        ])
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

pub fn run_file_dialog(save: bool, target_hint: &Path) -> DialogPick {
    use std::io::ErrorKind;
    let hint = target_hint.to_string_lossy().to_string();
    let mut zenity = std::process::Command::new("zenity");
    zenity.arg("--file-selection");
    if save {
        zenity
            .args([
                "--save",
                "--confirm-overwrite",
                "--title=Exporter la sauvegarde WatchR",
            ])
            .arg(format!("--filename={hint}"));
    } else {
        zenity
            .args(["--title=Importer une sauvegarde WatchR"])
            .arg(format!("--filename={hint}/"));
    }
    zenity.args(["--file-filter=Sauvegarde JSON (*.json) | *.json"]);
    match zenity.output() {
        Ok(out) => {
            if !out.status.success() {
                return DialogPick::Cancelled;
            }
            let picked = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return if picked.is_empty() {
                DialogPick::Cancelled
            } else {
                DialogPick::Selected(PathBuf::from(picked))
            };
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(_) => return DialogPick::Unavailable,
    }

    let mut kdialog = std::process::Command::new("kdialog");
    if save {
        kdialog.args([
            "--getsavefilename",
            &hint,
            "*.json|Sauvegarde JSON (*.json)",
        ]);
    } else {
        kdialog.args([
            "--getopenfilename",
            &hint,
            "*.json|Sauvegarde JSON (*.json)",
        ]);
    }
    match kdialog.output() {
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
