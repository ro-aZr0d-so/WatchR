//! Self-update of the AppImage from the user's own watchr-server: the server
//! publishes one build, a client whose file hash differs offers to replace itself.

use super::AppController;
use crate::core::store::scrub_secrets_from_text;
use crate::core::watchr_server::normalize_base_url;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use watchr_shared::ClientRelease;

const MAX_APPIMAGE_BYTES: u64 = 512 * 1024 * 1024;

fn validate_release_size(size: u64) -> Result<(), String> {
    if size == 0 || size > MAX_APPIMAGE_BYTES {
        return Err("taille de mise à jour invalide".into());
    }
    Ok(())
}

struct UpdateBusyGuard<'a>(&'a AtomicBool);
impl Drop for UpdateBusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Path of the running AppImage, set by the AppImage runtime. None when run from cargo.
fn running_appimage() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE").map(PathBuf::from)
}

fn http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .user_agent(concat!("WatchR-Desktop/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

fn sha256_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_file(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(sha256_hex(&hasher.finalize()))
}

/// The hash comes from the same server as the binary, so only HTTPS proves
/// integrity of both release metadata and binary.
/// shortcut: no offline ed25519 signature yet; add one before distributing beyond trusted private servers.
fn update_channel_trusted(base: &str) -> bool {
    let Ok(url) = url::Url::parse(base) else {
        return false;
    };
    url.scheme() == "https" && url.host().is_some()
}

impl AppController {
    fn show_update(self: &Arc<Self>, status: &'static str) {
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_update_status(status.into());
            }
        });
    }

    async fn latest_release(&self) -> Option<(String, ClientRelease)> {
        let session = self.server_session();
        let base = normalize_base_url(&session.url)
            .ok()
            .filter(|b| update_channel_trusted(b))?;
        let res = http()
            .ok()?
            .get(format!("{base}/api/client/latest"))
            .send()
            .await
            .ok()?;
        let release = res.error_for_status().ok()?.json().await.ok()?;
        Some((base, release))
    }

    /// Shows the update banner when the server publishes a different build.
    pub(super) fn check_for_update(self: &Arc<Self>) {
        let Some(path) = running_appimage() else {
            return;
        };
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            let Some((_, release)) = ctrl.latest_release().await else {
                return;
            };
            let current = tokio::task::spawn_blocking(move || sha256_file(&path))
                .await
                .ok()
                .flatten();
            if current.is_some_and(|sha| sha != release.sha256) {
                ctrl.show_update("available");
            }
        });
    }

    pub(super) fn install_update(self: &Arc<Self>) {
        let Some(path) = running_appimage() else {
            return;
        };
        if self.update_in_progress.swap(true, Ordering::AcqRel) {
            return;
        }
        let ctrl = Arc::clone(self);
        self.show_update("downloading");
        self.rt.spawn(async move {
            let _busy = UpdateBusyGuard(&ctrl.update_in_progress);
            match ctrl.download_update(&path).await {
                Ok(()) => ctrl.show_update("ready"),
                Err(err) => {
                    ctrl.show_update("available");
                    ctrl.show_toast(format!(
                        "Mise à jour impossible : {}",
                        scrub_secrets_from_text(&err, "")
                    ));
                }
            }
        });
    }

    /// Streams to `<AppImage>.part.<pid>`, checks the hash on a blocking worker, then swaps in place.
    async fn download_update(self: &Arc<Self>, target: &Path) -> Result<(), String> {
        let (base, release) = self.latest_release().await.ok_or("serveur injoignable")?;
        validate_release_size(release.size)?;
        let mut res = http()?
            .get(format!("{base}/download/WatchR.AppImage"))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| e.to_string())?;
        let part = target.with_extension(format!("part.{}", std::process::id()));
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(4);
        let expected_size = release.size;
        let expected_sha = release.sha256.clone();
        let target_owned = target.to_path_buf();
        let part_owned = part.clone();

        let writer = tokio::task::spawn_blocking(move || {
            write_and_verify_part(&part_owned, &target_owned, expected_size, &expected_sha, rx)
        });

        let mut stream_err = None;
        loop {
            match res.chunk().await {
                Ok(Some(chunk)) => {
                    if tx.send(chunk.to_vec()).is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    stream_err = Some(err.to_string());
                    break;
                }
            }
        }
        drop(tx);
        let write_res = writer.await.map_err(|e| e.to_string())?;
        if let Some(err) = stream_err {
            let _ = tokio::task::spawn_blocking(move || std::fs::remove_file(&part)).await;
            return Err(err);
        }
        write_res
    }

    pub(super) fn restart_app(self: &Arc<Self>) {
        let Some(path) = running_appimage() else {
            return;
        };
        self.flush_store();
        match std::process::Command::new(&path).spawn() {
            Ok(_) => {
                let _ = slint::quit_event_loop();
            }
            Err(err) => self.show_toast(format!("Redémarrage impossible : {err}")),
        }
    }
}

fn write_and_verify_part(
    part: &Path,
    target: &Path,
    expected_size: u64,
    expected_sha: &str,
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
) -> Result<(), String> {
    let mut file = std::fs::File::create(part).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    let res: Result<(), String> = (|| {
        for chunk in rx {
            written = written.saturating_add(chunk.len() as u64);
            if written > expected_size {
                return Err("fichier plus gros qu'annoncé".into());
            }
            hasher.update(&chunk);
            file.write_all(&chunk).map_err(|e| e.to_string())?;
        }
        if written != expected_size {
            return Err("téléchargement incomplet".into());
        }
        file.sync_all().map_err(|e| e.to_string())?;
        drop(file);
        if sha256_hex(&hasher.finalize()) != expected_sha {
            return Err("fichier corrompu (empreinte différente)".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(part, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| e.to_string())?;
        }
        // rename keeps the running AppImage mapped: its old inode stays valid until exit.
        std::fs::rename(part, target).map_err(|e| e.to_string())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(part);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_only_over_authenticated_channels() {
        assert!(update_channel_trusted("https://pc.tail1234.ts.net"));
        assert!(!update_channel_trusted("http://100.101.102.103:8080"));
        assert!(!update_channel_trusted("http://192.168.1.10:8080"));
        assert!(!update_channel_trusted("http://pc.tail1234.ts.net"));
        assert!(!update_channel_trusted("https://"));
    }

    #[test]
    fn release_size_and_part_verification_reject_oversized_and_corrupt_files() {
        assert!(validate_release_size(0).is_err());
        assert!(validate_release_size(MAX_APPIMAGE_BYTES + 1).is_err());
        assert!(validate_release_size(1024).is_ok());

        let dir = std::env::temp_dir().join(format!("watchr-update-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let part = dir.join("app.part");
        let target = dir.join("app.AppImage");

        // Corrupt hash removes `.part` and refuses to replace target
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        tx.send(b"abc".to_vec()).unwrap();
        drop(tx);
        assert!(write_and_verify_part(&part, &target, 3, "deadbeef", rx).is_err());
        assert!(!part.exists());
        assert!(!target.exists());

        // Oversized chunk stream is rejected
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        tx.send(b"abcd".to_vec()).unwrap();
        drop(tx);
        assert!(write_and_verify_part(
            &part,
            &target,
            3,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            rx
        )
        .is_err());

        // Valid write succeeds and moves `.part` to target
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        tx.send(b"abc".to_vec()).unwrap();
        drop(tx);
        assert!(write_and_verify_part(
            &part,
            &target,
            3,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            rx
        )
        .is_ok());
        assert!(target.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sha256_matches_known_vector() {
        assert_eq!(
            sha256_hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
