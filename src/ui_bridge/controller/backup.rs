use super::AppController;
use crate::core::store::{scrub_secrets_from_text, write_private_file};
use chrono::Utc;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError};

const MAX_BACKUP_BYTES: u64 = 20 * 1024 * 1024;

fn expand_user_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" || trimmed.starts_with("~/") || trimmed.starts_with("~\\") {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        if let Some(base) = home {
            if trimmed == "~" {
                return base;
            }
            return base.join(&trimmed[2..]);
        }
    }
    PathBuf::from(trimmed)
}

enum DialogPick {
    Selected(PathBuf),
    Cancelled,
    Unavailable,
}

#[cfg(all(unix, not(target_os = "macos")))]
fn run_linux_file_dialog(save: bool, target_hint: &Path) -> DialogPick {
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

fn pick_backup_save_path(default_file: &Path) -> DialogPick {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        run_linux_file_dialog(true, default_file)
    }
    #[cfg(target_os = "macos")]
    {
        let dir = default_file
            .parent()
            .map(|p| p.to_string_lossy().replace('"', "\\\""))
            .unwrap_or_default();
        let name = default_file
            .file_name()
            .map(|n| n.to_string_lossy().replace('"', "\\\""))
            .unwrap_or_else(|| "watchr-backup.json".into());
        let script = format!(
            "POSIX path of (choose file name with prompt \"Exporter la sauvegarde WatchR\" default name \"{name}\" default location POSIX file \"{dir}\")"
        );
        match std::process::Command::new("osascript")
            .args(["-e", &script])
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
    #[cfg(target_os = "windows")]
    {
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
        match std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps])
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
}

fn pick_backup_open_path(default_dir: &Path) -> DialogPick {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        run_linux_file_dialog(false, default_dir)
    }
    #[cfg(target_os = "macos")]
    {
        let dir = default_dir.to_string_lossy().replace('"', "\\\"");
        let script = format!(
            "POSIX path of (choose file with prompt \"Importer une sauvegarde WatchR\" of type {{\"public.json\"}} default location POSIX file \"{dir}\")"
        );
        match std::process::Command::new("osascript")
            .args(["-e", &script])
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
    #[cfg(target_os = "windows")]
    {
        let dir = default_dir.to_string_lossy().replace('\'', "''");
        let ps = format!(
            "Add-Type -AssemblyName System.Windows.Forms; \
             $d = New-Object System.Windows.Forms.OpenFileDialog; \
             $d.Filter = 'JSON (*.json)|*.json'; \
             $d.InitialDirectory = '{dir}'; \
             if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.FileName }} else {{ exit 1 }}"
        );
        match std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps])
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
}

impl AppController {
    pub(super) fn export_backup_flow(self: &Arc<Self>, raw: String) {
        let Some(ui) = self.ui_weak.upgrade() else {
            return;
        };
        if ui.get_backup_busy() {
            return;
        }
        ui.set_backup_busy(true);
        ui.set_backup_status("Export en cours...".into());

        let c = Arc::clone(self);
        let w = self.ui_weak.clone();
        self.rt.spawn(async move {
            let config_dir = {
                let guard = c.store.lock().unwrap_or_else(PoisonError::into_inner);
                guard.config_dir().to_path_buf()
            };
            let default_name = format!("watchr-backup-{}.json", Utc::now().format("%Y%m%d-%H%M%S"));
            let default_file = config_dir.join(&default_name);

            let target_opt =
                c.rt.spawn_blocking(move || {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() {
                        let expanded = expand_user_path(trimmed);
                        if expanded.is_dir() {
                            return Ok(Some(expanded.join(&default_name)));
                        }
                        return Ok(Some(expanded));
                    }
                    match pick_backup_save_path(&default_file) {
                        DialogPick::Selected(p) => Ok(Some(p)),
                        DialogPick::Cancelled => Ok(None),
                        DialogPick::Unavailable => Ok(Some(default_file)),
                    }
                })
                .await
                .unwrap_or_else(|e| Err(format!("Erreur tâche export : {e}")));

            let target = match target_opt {
                Ok(Some(p)) => p,
                Ok(None) => {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            ui.set_backup_busy(false);
                            ui.set_backup_status("".into());
                        }
                    });
                    return;
                }
                Err(err) => {
                    let clean = scrub_secrets_from_text(&err, "");
                    let clean_ui = clean.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            ui.set_backup_busy(false);
                            ui.set_backup_status(clean_ui.into());
                        }
                    });
                    c.show_toast(clean);
                    return;
                }
            };

            let payload = {
                let guard = c.store.lock().unwrap_or_else(PoisonError::into_inner);
                guard.export_backup()
            };
            let target_write = target.clone();
            let write_res =
                c.rt.spawn_blocking(move || {
                    let bytes = serde_json::to_vec_pretty(&payload)
                        .map_err(|e| format!("Sérialisation JSON impossible : {e}"))?;
                    write_private_file(&target_write, &bytes)
                })
                .await
                .unwrap_or_else(|e| Err(format!("Erreur écriture sauvegarde : {e}")));

            match write_res {
                Ok(()) => {
                    let display_path = target.to_string_lossy().to_string();
                    let status = format!("Sauvegarde exportée : {display_path}");
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            ui.set_backup_busy(false);
                            ui.set_backup_path(display_path.into());
                            ui.set_backup_status(status.into());
                        }
                    });
                    c.show_toast("Sauvegarde exportée.");
                }
                Err(err) => {
                    let clean = scrub_secrets_from_text(&err, "");
                    let clean_ui = clean.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            ui.set_backup_busy(false);
                            ui.set_backup_status(clean_ui.into());
                        }
                    });
                    c.show_toast(clean);
                }
            }
        });
    }

    pub(super) fn import_backup_flow(self: &Arc<Self>, raw: String) {
        let Some(ui) = self.ui_weak.upgrade() else {
            return;
        };
        if ui.get_backup_busy() {
            return;
        }
        ui.set_backup_busy(true);
        ui.set_backup_status("Import en cours...".into());

        let c = Arc::clone(self);
        let w = self.ui_weak.clone();
        self.rt.spawn(async move {
            let config_dir = {
                let guard = c.store.lock().unwrap_or_else(PoisonError::into_inner);
                guard.config_dir().to_path_buf()
            };

            let picked =
                c.rt.spawn_blocking(move || -> Result<Option<PathBuf>, String> {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() {
                        return Ok(Some(expand_user_path(trimmed)));
                    }
                    match pick_backup_open_path(&config_dir) {
                        DialogPick::Selected(p) => Ok(Some(p)),
                        DialogPick::Cancelled => Ok(None),
                        DialogPick::Unavailable => {
                            Err("Indiquez le chemin du fichier JSON à importer.".into())
                        }
                    }
                })
                .await
                .unwrap_or_else(|e| Err(format!("Erreur sélection sauvegarde : {e}")));

            let source_path = match picked {
                Ok(Some(p)) => p,
                Ok(None) => {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            ui.set_backup_busy(false);
                            ui.set_backup_status("".into());
                        }
                    });
                    return;
                }
                Err(err) => {
                    let clean = scrub_secrets_from_text(&err, "");
                    let clean_ui = clean.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            ui.set_backup_busy(false);
                            ui.set_backup_status(clean_ui.into());
                        }
                    });
                    c.show_toast(clean);
                    return;
                }
            };

            let read_path = source_path.clone();
            let parsed_res =
                c.rt.spawn_blocking(move || -> Result<serde_json::Value, String> {
                    let meta = std::fs::metadata(&read_path)
                        .map_err(|e| format!("Fichier introuvable : {e}"))?;
                    if meta.len() > MAX_BACKUP_BYTES {
                        return Err("Fichier de sauvegarde trop volumineux (max 20 Mo).".into());
                    }
                    let raw_bytes = std::fs::read(&read_path)
                        .map_err(|e| format!("Lecture impossible : {e}"))?;
                    let val: serde_json::Value = serde_json::from_slice(&raw_bytes)
                        .map_err(|e| format!("JSON invalide : {e}"))?;
                    let obj = val.as_object().ok_or_else(|| {
                        "Format de sauvegarde invalide (objet JSON attendu).".to_string()
                    })?;
                    let has_known_key = ["addons", "library", "progress", "settings"]
                        .iter()
                        .any(|k| obj.contains_key(*k));
                    if !has_known_key {
                        return Err(
                            "Ce fichier JSON ne semble pas être une sauvegarde WatchR.".into()
                        );
                    }
                    Ok(val)
                })
                .await
                .unwrap_or_else(|e| Err(format!("Erreur lecture sauvegarde : {e}")));

            let payload = match parsed_res {
                Ok(v) => v,
                Err(err) => {
                    let clean = scrub_secrets_from_text(&err, "");
                    let clean_ui = clean.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            ui.set_backup_busy(false);
                            ui.set_backup_status(clean_ui.into());
                        }
                    });
                    c.show_toast(clean);
                    return;
                }
            };

            let allow_addons = c.server_session().can_manage_addons();
            let report = match c
                .run_store_write(move |store| {
                    store.import_backup_with_options(payload, allow_addons)
                })
                .await
            {
                Ok(r) => r,
                Err(err) => {
                    let clean = scrub_secrets_from_text(&err, "");
                    let clean_ui = clean.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            ui.set_backup_busy(false);
                            ui.set_backup_status(clean_ui.into());
                        }
                    });
                    c.show_toast(clean);
                    return;
                }
            };

            let imported = report.get("imported");
            let addons_n = imported
                .and_then(|v| v.get("addons"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let lib_n = imported
                .and_then(|v| v.get("library"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let prog_n = imported
                .and_then(|v| v.get("progress"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let has_settings = imported
                .and_then(|v| v.get("settings"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let summary = format!(
                "Import terminé : {addons_n} addons, {lib_n} titres, {prog_n} progressions{}.",
                if has_settings {
                    ", réglages appliqués"
                } else {
                    ""
                }
            );
            let display_path = source_path.to_string_lossy().to_string();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = w.upgrade() {
                    ui.set_backup_busy(false);
                    ui.set_backup_path(display_path.into());
                    ui.set_backup_status(summary.into());
                }
            });
            c.refresh_local_views();
            c.load_discover();
            c.show_toast("Sauvegarde importée.");
        });
    }
}
