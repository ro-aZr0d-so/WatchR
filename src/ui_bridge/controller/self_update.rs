//! Self-update of the AppImage from the user's own watchr-server: the server
//! publishes one build, a client whose file hash differs offers to replace itself.

use super::AppController;
use crate::core::store::scrub_secrets_from_text;
use crate::core::watchr_server::normalize_base_url;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use watchr_shared::ClientRelease;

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

/// The hash comes from the same server as the binary, so it only proves
/// integrity over an authenticated channel: HTTPS, or a Tailscale address
/// (100.64.0.0/10), whose WireGuard tunnel authenticates the peer.
/// shortcut: no release signature, a compromised server can still push a build; add ed25519 signing if the server is ever shared beyond friends.
fn update_channel_trusted(base: &str) -> bool {
    let Ok(url) = url::Url::parse(base) else {
        return false;
    };
    match (url.scheme(), url.host()) {
        ("https", Some(_)) => true,
        ("http", Some(url::Host::Ipv4(ip))) => {
            let [a, b, ..] = ip.octets();
            a == 100 && (64..128).contains(&b)
        }
        _ => false,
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
        let ctrl = Arc::clone(self);
        self.show_update("downloading");
        self.rt.spawn(async move {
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

    /// Streams to `<AppImage>.part`, checks the hash, then swaps the file in place.
    async fn download_update(self: &Arc<Self>, target: &Path) -> Result<(), String> {
        let (base, release) = self.latest_release().await.ok_or("serveur injoignable")?;
        let mut res = http()?
            .get(format!("{base}/download/WatchR.AppImage"))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| e.to_string())?;
        let part = target.with_extension("part");
        let mut file = std::fs::File::create(&part).map_err(|e| e.to_string())?;
        let mut hasher = Sha256::new();
        let mut written: u64 = 0;
        let result: Result<(), String> = async {
            while let Some(chunk) = res.chunk().await.map_err(|e| e.to_string())? {
                written += chunk.len() as u64;
                if written > release.size {
                    return Err("fichier plus gros qu'annoncé".into());
                }
                hasher.update(&chunk);
                file.write_all(&chunk).map_err(|e| e.to_string())?;
            }
            file.sync_all().map_err(|e| e.to_string())?;
            if sha256_hex(&hasher.finalize()) != release.sha256 {
                return Err("fichier corrompu (empreinte différente)".into());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755))
                    .map_err(|e| e.to_string())?;
            }
            // rename keeps the running AppImage mapped: its old inode stays valid until exit.
            std::fs::rename(&part, target).map_err(|e| e.to_string())
        }
        .await;
        if result.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        result
    }

    pub(super) fn restart_app(self: &Arc<Self>) {
        let Some(path) = running_appimage() else {
            return;
        };
        match std::process::Command::new(&path).spawn() {
            Ok(_) => {
                let _ = slint::quit_event_loop();
            }
            Err(err) => self.show_toast(format!("Redémarrage impossible : {err}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_only_over_authenticated_channels() {
        assert!(update_channel_trusted("https://pc.tail1234.ts.net"));
        assert!(update_channel_trusted("http://100.101.102.103:8080"));
        assert!(!update_channel_trusted("http://192.168.1.10:8080"));
        assert!(!update_channel_trusted("http://pc.tail1234.ts.net"));
        assert!(!update_channel_trusted("http://100.200.1.1"));
    }

    #[test]
    fn sha256_matches_known_vector() {
        assert_eq!(
            sha256_hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
