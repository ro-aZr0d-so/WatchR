//! Self-update from either the user's own `watchr-server` or public GitHub
//! Releases when running standalone (no server configured).

use super::AppController;
use crate::core::store::scrub_secrets_from_text;
use crate::core::watchr_server::normalize_base_url;
use crate::platform::updater::{
    current_artifact_sha256, current_update_target, has_embedded_update_pubkey,
    is_version_downgrade, restart_target, validate_release_size, verify_configured_signature,
    write_and_verify_part, UpdateTarget,
};
use serde::Deserialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use watchr_shared::ClientRelease;

const DEFAULT_GITHUB_REPO: &str = "ro-aZr0d-so/WatchR";

#[derive(Debug, Clone, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubAsset {
    name: String,
    size: u64,
    browser_download_url: String,
}

fn github_repo() -> &'static str {
    option_env!("WATCHR_GITHUB_REPO")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_GITHUB_REPO)
}

fn github_asset_candidates(target: &UpdateTarget) -> &'static [&'static str] {
    match (target, target.arch()) {
        (UpdateTarget::LinuxAppImage(_), "x86_64") => &[
            "WatchR-rust-x86_64.AppImage",
            "watchr-linux-x86_64.AppImage",
        ],
        (UpdateTarget::LinuxAppImage(_), "aarch64") => &[
            "WatchR-rust-aarch64.AppImage",
            "watchr-linux-aarch64.AppImage",
        ],
        (UpdateTarget::WindowsPortable(_), "x86_64") => &[
            "watchr-windows-x86_64.zip",
            "WatchR-rust-windows-x86_64.zip",
        ],
        (UpdateTarget::MacOsAppBundle(_), "aarch64") => {
            &["watchr-macos-aarch64.zip", "WatchR-macos-arm64.zip"]
        }
        (UpdateTarget::MacOsAppBundle(_), "x86_64") => {
            &["watchr-macos-x86_64.zip", "WatchR-macos-x86_64.zip"]
        }
        (UpdateTarget::AndroidApk(_), "aarch64") => &["watchr-android-aarch64.apk"],
        _ => &[],
    }
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn reject_downgrade(release: &ClientRelease) -> bool {
    let current = env!("CARGO_PKG_VERSION");
    release
        .version
        .as_deref()
        .is_some_and(|cand| is_version_downgrade(current, cand))
}

/// Parses either a single-asset `<file>.sha256` or a multi-line `SHA256SUMS.txt`.
fn parse_sha256_for_asset(text: &str, filename: &str) -> Option<String> {
    let mut single_line_candidate = None;
    let mut non_empty_lines = 0usize;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        non_empty_lines += 1;
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        if !is_valid_sha256_hex(hash) {
            continue;
        }
        match parts.next() {
            Some(name) => {
                let clean = name
                    .trim_start_matches('*')
                    .rsplit('/')
                    .next()
                    .unwrap_or(name);
                if clean == filename {
                    return Some(hash.to_ascii_lowercase());
                }
            }
            None => single_line_candidate = Some(hash.to_ascii_lowercase()),
        }
    }
    if non_empty_lines == 1 {
        single_line_candidate
    } else {
        None
    }
}

fn select_github_release_assets<'a>(
    assets: &'a [GitHubAsset],
    target: &UpdateTarget,
) -> Option<(
    &'a GitHubAsset,
    Option<&'a GitHubAsset>,
    Option<&'a GitHubAsset>,
)> {
    let binary = github_asset_candidates(target)
        .iter()
        .find_map(|cand| assets.iter().find(|a| a.name == *cand))?;
    let sha_name = format!("{}.sha256", binary.name);
    let sha_asset = assets
        .iter()
        .find(|a| a.name == sha_name)
        .or_else(|| assets.iter().find(|a| a.name == "SHA256SUMS.txt"));
    let sig_name = format!("{}.sig", binary.name);
    let sig_asset = assets.iter().find(|a| a.name == sig_name);
    Some((binary, sha_asset, sig_asset))
}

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
        if self.server_session().is_connected() {
            if let Some(found) = self.latest_server_release(target).await {
                return Some(found);
            }
        }
        self.latest_github_release(target).await
    }

    async fn latest_server_release(
        &self,
        target: &UpdateTarget,
    ) -> Option<(String, ClientRelease)> {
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
        if reject_downgrade(&release) {
            tracing::warn!(
                target: "watchr::update",
                version = ?release.version,
                "Mise à jour serveur refusée (downgrade)"
            );
            return None;
        }
        if let Err(err) = verify_configured_signature(&release) {
            tracing::warn!(target: "watchr::update", error = %err, "Signature de mise à jour refusée");
            return None;
        }
        Some((base, release))
    }

    async fn latest_github_release(
        &self,
        target: &UpdateTarget,
    ) -> Option<(String, ClientRelease)> {
        let client = http().ok()?;
        let api_url = format!(
            "https://api.github.com/repos/{}/releases/latest",
            github_repo()
        );
        let gh_rel: GitHubRelease = client
            .get(&api_url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .json()
            .await
            .ok()?;
        let (binary, sha_asset, sig_asset) = select_github_release_assets(&gh_rel.assets, target)?;
        if !update_channel_trusted(&binary.browser_download_url) {
            return None;
        }
        let sha_asset = sha_asset?;
        if !update_channel_trusted(&sha_asset.browser_download_url) {
            return None;
        }
        let sha_text = client
            .get(&sha_asset.browser_download_url)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .text()
            .await
            .ok()?;
        let sha256 = parse_sha256_for_asset(&sha_text, &binary.name)?;
        let signature = match sig_asset {
            Some(sig) if update_channel_trusted(&sig.browser_download_url) => client
                .get(&sig.browser_download_url)
                .send()
                .await
                .ok()?
                .error_for_status()
                .ok()?
                .text()
                .await
                .ok()
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty()),
            _ => None,
        };
        let release = ClientRelease {
            sha256,
            size: binary.size,
            version: Some(gh_rel.tag_name),
            download_url: Some(binary.browser_download_url.clone()),
            signature,
        };
        if reject_downgrade(&release) {
            tracing::warn!(
                target: "watchr::update",
                version = ?release.version,
                "Mise à jour GitHub Release refusée (downgrade)"
            );
            return None;
        }
        if !has_embedded_update_pubkey() {
            tracing::warn!(
                target: "watchr::update",
                "Clé publique WATCHR_UPDATE_PUBKEY absente : vérification par HTTPS/SHA-256 uniquement"
            );
        }
        if let Err(err) = verify_configured_signature(&release) {
            tracing::warn!(target: "watchr::update", error = %err, "Signature GitHub Release refusée");
            return None;
        }
        Some((String::new(), release))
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
            if let Some(ver) = release.version.as_deref() {
                if is_version_downgrade(ver, env!("CARGO_PKG_VERSION")) {
                    ctrl.show_update("available");
                }
                return;
            }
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
            .ok_or("serveur ou GitHub Releases injoignable")?;
        validate_release_size(release.size)?;
        let full_url = match release.download_url.as_deref() {
            Some(u) if u.starts_with("https://") => u.to_string(),
            Some(u) if u.starts_with('/') => format!("{base}{u}"),
            _ => format!("{base}{}", target.fallback_download_path()),
        };
        if !update_channel_trusted(&full_url) {
            return Err("canal de téléchargement non sécurisé (HTTPS requis)".into());
        }
        let mut res = http()?
            .get(&full_url)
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

    #[test]
    fn parses_single_and_multiline_sha256sums() {
        let h1 = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let h2 = "2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d";
        assert_eq!(
            parse_sha256_for_asset(
                &format!("{h1}  WatchR-rust-x86_64.AppImage\n"),
                "WatchR-rust-x86_64.AppImage"
            ),
            Some(h1.into())
        );
        assert_eq!(
            parse_sha256_for_asset(h1, "WatchR-rust-x86_64.AppImage"),
            Some(h1.into())
        );
        let sums = format!("{h1}  WatchR-rust-x86_64.AppImage\n{h2} *watchr-windows-x86_64.zip\n");
        assert_eq!(
            parse_sha256_for_asset(&sums, "watchr-windows-x86_64.zip"),
            Some(h2.into())
        );
        assert_eq!(parse_sha256_for_asset(&sums, "missing.dmg"), None);
    }

    #[test]
    fn selects_github_release_assets_for_target() {
        let assets = vec![
            GitHubAsset {
                name: "WatchR-rust-x86_64.AppImage".into(),
                size: 100,
                browser_download_url:
                    "https://github.com/a/b/releases/download/v1/WatchR-rust-x86_64.AppImage".into(),
            },
            GitHubAsset {
                name: "WatchR-rust-x86_64.AppImage.sig".into(),
                size: 88,
                browser_download_url:
                    "https://github.com/a/b/releases/download/v1/WatchR-rust-x86_64.AppImage.sig"
                        .into(),
            },
            GitHubAsset {
                name: "SHA256SUMS.txt".into(),
                size: 200,
                browser_download_url: "https://github.com/a/b/releases/download/v1/SHA256SUMS.txt"
                    .into(),
            },
        ];
        let target = UpdateTarget::LinuxAppImage("/tmp/WatchR.AppImage".into());
        let (bin, sha, sig) = select_github_release_assets(&assets, &target).unwrap();
        assert_eq!(bin.name, "WatchR-rust-x86_64.AppImage");
        assert_eq!(sha.unwrap().name, "SHA256SUMS.txt");
        assert_eq!(sig.unwrap().name, "WatchR-rust-x86_64.AppImage.sig");
    }
}
