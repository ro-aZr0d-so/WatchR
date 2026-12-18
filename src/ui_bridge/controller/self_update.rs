//! Self-update from the user's own watchr-server: the server publishes
//! platform builds, a client whose artifact hash differs offers to replace itself.

use super::AppController;
use crate::core::store::scrub_secrets_from_text;
use crate::core::watchr_server::normalize_base_url;
use crate::platform::updater::{
    current_artifact_sha256, current_update_target, restart_target, validate_release_size,
    verify_configured_signature, write_and_verify_part, UpdateTarget,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use watchr_shared::ClientRelease;

struct UpdateBusyGuard<'a>(&'a AtomicBool);
impl Drop for UpdateBusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .user_agent(concat!("WatchR-Desktop/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

/// The hash comes from the same server as the binary (unless an offline Ed25519
/// key is embedded via `WATCHR_UPDATE_PUBKEY`), so only HTTPS proves integrity
/// of both release metadata and binary.
fn update_channel_trusted(base: &str) -> bool {
    let Ok(url) = url::Url::parse(base) else {
        return false;
    };
    url.scheme() == "https" && url.host().is_some()
}

fn release_query_url(base: &str, target: &UpdateTarget) -> String {
    if matches!(target, UpdateTarget::LinuxAppImage(_)) && target.arch() == "x86_64" {
        format!("{base}/api/client/latest")
    } else {
        format!(
            "{base}/api/client/latest?os={}&arch={}",
            target.os(),
            target.arch()
        )
    }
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

    async fn latest_release(&self, target: &UpdateTarget) -> Option<(String, ClientRelease)> {
        let session = self.server_session();
        let base = normalize_base_url(&session.url)
            .ok()
            .filter(|b| update_channel_trusted(b))?;
        let res = http()
            .ok()?
            .get(release_query_url(&base, target))
            .send()
            .await
            .ok()?;
        let release: ClientRelease = res.error_for_status().ok()?.json().await.ok()?;
        if let Err(err) = verify_configured_signature(&release) {
            tracing::warn!(target: "watchr::update", error = %err, "Signature de mise à jour refusée");
            return None;
        }
        Some((base, release))
    }

    /// Shows the update banner when the server publishes a different build.
    pub(super) fn check_for_update(self: &Arc<Self>) {
        let Some(target) = current_update_target() else {
            return;
        };
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            let Some((_, release)) = ctrl.latest_release(&target).await else {
                return;
            };
            let current = tokio::task::spawn_blocking(move || current_artifact_sha256(&target))
                .await
                .ok()
                .flatten();
            if current.is_some_and(|sha| sha != release.sha256) {
                ctrl.show_update("available");
            }
        });
    }

    pub(super) fn install_update(self: &Arc<Self>) {
        let Some(target) = current_update_target() else {
            return;
        };
        if self.update_in_progress.swap(true, Ordering::AcqRel) {
            return;
        }
        let ctrl = Arc::clone(self);
        self.show_update("downloading");
        self.rt.spawn(async move {
            let _busy = UpdateBusyGuard(&ctrl.update_in_progress);
            match ctrl.download_update(&target).await {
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

    async fn download_update(self: &Arc<Self>, target: &UpdateTarget) -> Result<(), String> {
        let (base, release) = self
            .latest_release(target)
            .await
            .ok_or("serveur injoignable")?;
        validate_release_size(release.size)?;
        let dl_path = release
            .download_url
            .as_deref()
            .filter(|u| u.starts_with('/'))
            .unwrap_or_else(|| target.fallback_download_path());
        let mut res = http()?
            .get(format!("{base}{dl_path}"))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| e.to_string())?;
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(4);
        let target_owned = target.clone();
        let release_owned = release.clone();

        let writer = tokio::task::spawn_blocking(move || {
            write_and_verify_part(&target_owned, &release_owned, rx)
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
            return Err(err);
        }
        write_res
    }

    pub(super) fn restart_app(self: &Arc<Self>) {
        let Some(target) = current_update_target() else {
            return;
        };
        self.flush_store();
        match restart_target(&target) {
            Ok(()) => {
                let _ = slint::quit_event_loop();
            }
            Err(err) => self.show_toast(format!("Redémarrage impossible : {err}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::updater::{sha256_hex, MAX_UPDATE_BYTES};
    use sha2::{Digest, Sha256};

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
        assert!(validate_release_size(MAX_UPDATE_BYTES + 1).is_err());
        assert!(validate_release_size(1024).is_ok());

        let dir = std::env::temp_dir().join(format!("watchr-update-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let target = UpdateTarget::LinuxAppImage(dir.join("app.AppImage"));

        let bad_release = ClientRelease::new("deadbeef".into(), 3);
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        tx.send(b"abc".to_vec()).unwrap();
        drop(tx);
        assert!(write_and_verify_part(&target, &bad_release, rx).is_err());

        let valid_release = ClientRelease::new(
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
            3,
        );
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        tx.send(b"abcd".to_vec()).unwrap();
        drop(tx);
        assert!(write_and_verify_part(&target, &valid_release, rx).is_err());

        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        tx.send(b"abc".to_vec()).unwrap();
        drop(tx);
        assert!(write_and_verify_part(&target, &valid_release, rx).is_ok());
        assert!(dir.join("app.AppImage").exists());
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
