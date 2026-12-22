use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use ring::signature::{UnparsedPublicKey, ED25519};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use watchr_shared::ClientRelease;

pub const MAX_UPDATE_BYTES: u64 = 512 * 1024 * 1024;

/// Optional compile-time Ed25519 public key (base64, 32 raw bytes) for offline release signing.
const EMBEDDED_UPDATE_PUBKEY_B64: Option<&str> = option_env!("WATCHR_UPDATE_PUBKEY");
/// When set to `"1"` at compile time, unsigned releases are refused even if no pubkey was embedded.
const REQUIRE_SIGNED_UPDATES: bool = match option_env!("WATCHR_REQUIRE_SIGNED_UPDATES") {
    Some(val) => matches!(val.as_bytes(), b"1"),
    None => false,
};

/// Parses a `vX.Y.Z` / `X.Y.Z` version (ignoring pre-release/build suffixes).
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw
        .trim()
        .strip_prefix('v')
        .or_else(|| raw.trim().strip_prefix('V'))
        .unwrap_or_else(|| raw.trim());
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// True when both versions parse as semver and `candidate < current`.
pub fn is_version_downgrade(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand < cur,
        _ => false,
    }
}

#[derive(Debug, Clone)]
pub enum UpdateTarget {
    LinuxAppImage(PathBuf),
    #[allow(dead_code)]
    WindowsPortable(PathBuf),
    #[allow(dead_code)]
    MacOsAppBundle(PathBuf),
    #[allow(dead_code)]
    AndroidApk(PathBuf),
}

impl UpdateTarget {
    pub fn os(&self) -> &'static str {
        match self {
            Self::LinuxAppImage(_) => "linux",
            Self::WindowsPortable(_) => "windows",
            Self::MacOsAppBundle(_) => "macos",
            Self::AndroidApk(_) => "android",
        }
    }

    pub fn arch(&self) -> &'static str {
        super::platform_arch()
    }

    pub fn fallback_download_path(&self) -> &'static str {
        match self {
            Self::LinuxAppImage(_) => "/download/WatchR.AppImage",
            Self::WindowsPortable(_) => "/download/windows/x86_64/watchr-windows-x86_64.zip",
            Self::MacOsAppBundle(_) => "/download/macos/aarch64/watchr-macos-aarch64.zip",
            Self::AndroidApk(_) => "/download/android/aarch64/watchr-android-aarch64.apk",
        }
    }
}

pub fn current_update_target() -> Option<UpdateTarget> {
    #[cfg(target_os = "linux")]
    {
        super::linux::running_appimage().map(UpdateTarget::LinuxAppImage)
    }
    #[cfg(target_os = "windows")]
    {
        super::windows::running_portable_exe().map(UpdateTarget::WindowsPortable)
    }
    #[cfg(target_os = "macos")]
    {
        super::macos::running_app_bundle().map(UpdateTarget::MacOsAppBundle)
    }
    #[cfg(target_os = "android")]
    {
        None
    }
}

pub fn current_artifact_sha256(target: &UpdateTarget) -> Option<String> {
    match target {
        UpdateTarget::LinuxAppImage(p)
        | UpdateTarget::WindowsPortable(p)
        | UpdateTarget::AndroidApk(p) => sha256_file(p),
        UpdateTarget::MacOsAppBundle(app_dir) => {
            let exe = app_dir.join("Contents/MacOS/watchr-rust");
            sha256_file(&exe)
        }
    }
}

pub fn validate_release_size(size: u64) -> Result<(), String> {
    if size == 0 || size > MAX_UPDATE_BYTES {
        return Err("taille de mise à jour invalide".into());
    }
    Ok(())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha256_file(path: &Path) -> Option<String> {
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

/// Verifies an Ed25519 signature over the lowercase hex SHA-256 string (or raw digest bytes).
/// If `pubkey_b64` is `None`, verification is skipped (private tailnet trust-on-HTTPS mode).
pub fn verify_release_signature(
    pubkey_b64: Option<&str>,
    sha256_hex_str: &str,
    sig_b64: Option<&str>,
) -> Result<(), String> {
    let Some(pk_b64) = pubkey_b64.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let sig_str = sig_b64
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "signature Ed25519 manquante dans la release".to_string())?;
    let pk_bytes = STANDARD
        .decode(pk_b64)
        .map_err(|_| "clé publique de mise à jour invalide".to_string())?;
    let sig_bytes = STANDARD
        .decode(sig_str)
        .map_err(|_| "signature de mise à jour malformée".to_string())?;
    let key = UnparsedPublicKey::new(&ED25519, &pk_bytes);
    key.verify(sha256_hex_str.as_bytes(), &sig_bytes)
        .map_err(|_| "signature Ed25519 invalide".to_string())
}

pub fn verify_configured_signature(release: &ClientRelease) -> Result<(), String> {
    if REQUIRE_SIGNED_UPDATES
        && EMBEDDED_UPDATE_PUBKEY_B64
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
    {
        return Err("clé publique de mise à jour requise mais absente".into());
    }
    verify_release_signature(
        EMBEDDED_UPDATE_PUBKEY_B64,
        &release.sha256,
        release.signature.as_deref(),
    )
}

pub fn has_embedded_update_pubkey() -> bool {
    EMBEDDED_UPDATE_PUBKEY_B64
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
}

pub fn write_and_verify_part(
    target: &UpdateTarget,
    release: &ClientRelease,
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
) -> Result<(), String> {
    verify_configured_signature(release)?;
    match target {
        UpdateTarget::LinuxAppImage(path) => {
            let part = path.with_extension(format!("part.{}", std::process::id()));
            write_part_verified(&part, release.size, &release.sha256, rx, || {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755))
                        .map_err(|e| e.to_string())?;
                }
                std::fs::rename(&part, path).map_err(|e| e.to_string())
            })
        }
        UpdateTarget::WindowsPortable(exe_path) => {
            #[cfg(target_os = "windows")]
            {
                super::windows::apply_portable_update(exe_path, release, rx)
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = (exe_path, rx);
                Err("Mise à jour Windows non disponible sur cet OS".into())
            }
        }
        UpdateTarget::MacOsAppBundle(app_dir) => {
            #[cfg(target_os = "macos")]
            {
                super::macos::apply_app_bundle_update(app_dir, release, rx)
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (app_dir, rx);
                Err("Mise à jour macOS non disponible sur cet OS".into())
            }
        }
        UpdateTarget::AndroidApk(_) => Err("Mise à jour automatique APK non implémentée".into()),
    }
}

pub(crate) fn write_part_verified(
    part: &Path,
    expected_size: u64,
    expected_sha: &str,
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
    commit: impl FnOnce() -> Result<(), String>,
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
        commit()
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(part);
    }
    res
}

pub fn restart_target(target: &UpdateTarget) -> Result<(), String> {
    match target {
        UpdateTarget::LinuxAppImage(path) | UpdateTarget::WindowsPortable(path) => {
            std::process::Command::new(path)
                .spawn()
                .map(|_| ())
                .map_err(|e| e.to_string())
        }
        UpdateTarget::MacOsAppBundle(app_dir) => std::process::Command::new("open")
            .args(["-n"])
            .arg(app_dir)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string()),
        UpdateTarget::AndroidApk(_) => Err("Redémarrage Android non supporté".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    #[test]
    fn semver_parsing_and_downgrade_detection() {
        assert_eq!(parse_semver("v0.1.3"), Some((0, 1, 3)));
        assert_eq!(parse_semver("1.2.4-rc.1+build"), Some((1, 2, 4)));
        assert_eq!(parse_semver("invalid"), None);
        assert_eq!(parse_semver("1.2.3.4"), None);
        assert!(is_version_downgrade("0.2.0", "v0.1.9"));
        assert!(!is_version_downgrade("0.2.0", "0.2.0"));
        assert!(!is_version_downgrade("0.2.0", "0.2.1"));
        assert!(!is_version_downgrade("0.2.0", "nightly"));
    }

    #[test]
    fn ed25519_signature_verification_checks_valid_and_invalid_sigs() {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pub_b64 = STANDARD.encode(pair.public_key().as_ref());

        let sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let sig = pair.sign(sha.as_bytes());
        let sig_b64 = STANDARD.encode(sig.as_ref());

        assert!(verify_release_signature(Some(&pub_b64), sha, Some(&sig_b64)).is_ok());
        assert!(verify_release_signature(Some(&pub_b64), sha, None).is_err());
        assert!(verify_release_signature(Some(&pub_b64), "deadbeef", Some(&sig_b64)).is_err());
        assert!(verify_release_signature(None, sha, None).is_ok());
    }
}
