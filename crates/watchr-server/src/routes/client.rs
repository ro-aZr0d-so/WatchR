//! Client distribution: desktop & mobile builds download from here, and
//! clients compare hashes/signatures with their own to update themselves.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::Request;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use tower_http::services::ServeFile;
use watchr_shared::ClientRelease;

use crate::AppState;
use crate::error::{AppError, AppResult};

#[derive(Clone)]
struct CachedRelease {
    modified: SystemTime,
    size: u64,
    sha256: String,
    version: Option<String>,
    signature: Option<String>,
}

static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedRelease>>> = OnceLock::new();
static HASH_LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();

#[derive(Debug, Default, Deserialize)]
pub struct LatestQuery {
    pub os: Option<String>,
    pub arch: Option<String>,
    pub channel: Option<String>,
}

fn cache_map() -> &'static Mutex<HashMap<PathBuf, CachedRelease>> {
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn hash_lock_for(path: &Path) -> Arc<tokio::sync::Mutex<()>> {
    let locks = HASH_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = locks.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(map.entry(path.to_path_buf()).or_default())
}

fn normalize_os(raw: Option<&str>) -> AppResult<&'static str> {
    match raw.unwrap_or("linux").trim().to_ascii_lowercase().as_str() {
        "linux" => Ok("linux"),
        "windows" => Ok("windows"),
        "macos" => Ok("macos"),
        "android" => Ok("android"),
        _ => Err(AppError::BadRequest("unsupported os")),
    }
}

fn normalize_arch(raw: Option<&str>) -> AppResult<&'static str> {
    match raw.unwrap_or("x86_64").trim().to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" => Ok("x86_64"),
        "aarch64" | "arm64" => Ok("aarch64"),
        _ => Err(AppError::BadRequest("unsupported arch")),
    }
}

fn normalize_channel(raw: Option<&str>) -> AppResult<&'static str> {
    match raw.unwrap_or("stable").trim().to_ascii_lowercase().as_str() {
        "stable" => Ok("stable"),
        "beta" => Ok("beta"),
        _ => Err(AppError::BadRequest("unsupported channel")),
    }
}

fn candidate_filenames(os: &str, arch: &str) -> &'static [&'static str] {
    match (os, arch) {
        ("linux", "x86_64") => &[
            "watchr-linux-x86_64.AppImage",
            "WatchR-rust-x86_64.AppImage",
        ],
        ("linux", "aarch64") => &[
            "watchr-linux-aarch64.AppImage",
            "WatchR-rust-aarch64.AppImage",
        ],
        ("windows", "x86_64") => &[
            "watchr-windows-x86_64.zip",
            "WatchR-rust-windows-x86_64.zip",
        ],
        ("windows", "aarch64") => &["watchr-windows-aarch64.zip"],
        ("macos", "aarch64") => &["watchr-macos-aarch64.zip", "WatchR-macos-arm64.zip"],
        ("macos", "x86_64") => &["watchr-macos-x86_64.zip", "WatchR-macos-x86_64.zip"],
        ("android", "aarch64") => &["watchr-android-aarch64.apk", "watchr-android-arm64.apk"],
        ("android", "x86_64") => &["watchr-android-x86_64.apk"],
        _ => &[],
    }
}

fn resolve_release_target(
    state: &AppState,
    os: &str,
    arch: &str,
    channel: &str,
) -> Option<(PathBuf, String)> {
    if os == "linux"
        && arch == "x86_64"
        && channel == "stable"
        && let Some(path) = state.cfg.client_appimage.as_ref()
        && path.is_file()
    {
        return Some((path.clone(), "/download/WatchR.AppImage".to_string()));
    }

    let base_dir = state.cfg.client_releases_dir.as_ref()?;
    let search_dir = if channel == "beta" {
        base_dir.join("beta")
    } else {
        base_dir.to_path_buf()
    };
    for name in candidate_filenames(os, arch) {
        let candidate = search_dir.join(name);
        if candidate.is_file() {
            let dl = if channel == "beta" {
                format!("/download/beta/{os}/{arch}/{name}")
            } else {
                format!("/download/{os}/{arch}/{name}")
            };
            return Some((candidate, dl));
        }
    }
    None
}

pub async fn latest(
    State(state): State<AppState>,
    Query(query): Query<LatestQuery>,
) -> AppResult<Json<ClientRelease>> {
    let os = normalize_os(query.os.as_deref())?;
    let arch = normalize_arch(query.arch.as_deref())?;
    let channel = normalize_channel(query.channel.as_deref())?;

    let (path, download_url) =
        resolve_release_target(&state, os, arch, channel).ok_or(AppError::NotFound)?;
    let mut release = release_of_singleflight(&path)
        .await
        .ok_or(AppError::NotFound)?;
    release.download_url = Some(download_url);
    Ok(Json(release))
}

pub async fn download(State(state): State<AppState>, req: Request<Body>) -> Response {
    match state.cfg.client_appimage.clone() {
        Some(path) if path.is_file() => serve_file(&path, req).await,
        _ => AppError::NotFound.into_response(),
    }
}

pub async fn download_artifact(
    State(state): State<AppState>,
    AxumPath((os, arch, filename)): AxumPath<(String, String, String)>,
    req: Request<Body>,
) -> Response {
    serve_channel_artifact(&state, "stable", &os, &arch, &filename, req).await
}

pub async fn download_beta_artifact(
    State(state): State<AppState>,
    AxumPath((os, arch, filename)): AxumPath<(String, String, String)>,
    req: Request<Body>,
) -> Response {
    serve_channel_artifact(&state, "beta", &os, &arch, &filename, req).await
}

async fn serve_channel_artifact(
    state: &AppState,
    channel: &str,
    os_raw: &str,
    arch_raw: &str,
    filename: &str,
    req: Request<Body>,
) -> Response {
    let Ok(os) = normalize_os(Some(os_raw)) else {
        return AppError::NotFound.into_response();
    };
    let Ok(arch) = normalize_arch(Some(arch_raw)) else {
        return AppError::NotFound.into_response();
    };
    if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
        return AppError::NotFound.into_response();
    }
    if !candidate_filenames(os, arch).contains(&filename) {
        return AppError::NotFound.into_response();
    }
    let Some(base_dir) = state.cfg.client_releases_dir.as_ref() else {
        return AppError::NotFound.into_response();
    };
    let dir = if channel == "beta" {
        base_dir.join("beta")
    } else {
        base_dir.to_path_buf()
    };
    let path = dir.join(filename);
    if !path.is_file() {
        return AppError::NotFound.into_response();
    }
    serve_file(&path, req).await
}

async fn serve_file(path: &Path, req: Request<Body>) -> Response {
    match ServeFile::new(path).oneshot(req).await {
        Ok(res) => res.into_response(),
        Err(_) => AppError::NotFound.into_response(),
    }
}

fn read_sidecar(path: &Path, ext: &str, max_len: usize) -> Option<String> {
    let mut sidecar = path.as_os_str().to_os_string();
    sidecar.push(ext);
    let raw = std::fs::read_to_string(PathBuf::from(sidecar)).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_len {
        return None;
    }
    Some(trimmed.to_string())
}

async fn release_of_singleflight(path: &Path) -> Option<ClientRelease> {
    let lock = hash_lock_for(path);
    let _guard = lock.lock().await;
    let path_buf = path.to_path_buf();
    tokio::task::spawn_blocking(move || release_of(&path_buf))
        .await
        .ok()
        .flatten()
}

fn release_of(path: &Path) -> Option<ClientRelease> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let size = meta.len();
    {
        let cache = cache_map().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cache.get(path)
            && entry.modified == modified
            && entry.size == size
        {
            return Some(ClientRelease {
                sha256: entry.sha256.clone(),
                size,
                version: entry.version.clone(),
                download_url: None,
                signature: entry.signature.clone(),
            });
        }
    }
    let sha256 = sha256_file(path)?;
    let signature = read_sidecar(path, ".sig", 512);
    let version = read_sidecar(path, ".version", 64);
    let mut cache = cache_map().lock().unwrap_or_else(|e| e.into_inner());
    cache.insert(
        path.to_path_buf(),
        CachedRelease {
            modified,
            size,
            sha256: sha256.clone(),
            version: version.clone(),
            signature: signature.clone(),
        },
    );
    Some(ClientRelease {
        sha256,
        size,
        version,
        download_url: None,
        signature,
    })
}

pub fn sha256_file(path: &Path) -> Option<String> {
    use std::io::Read;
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
    Some(
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_a_file_like_sha256sum() {
        let path = std::env::temp_dir().join(format!("watchr-client-{}", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        let sha = sha256_file(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            sha.as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
    }

    #[test]
    fn normalizes_supported_os_arch_and_channel() {
        assert_eq!(normalize_os(None).unwrap(), "linux");
        assert_eq!(normalize_os(Some("Windows")).unwrap(), "windows");
        assert_eq!(normalize_os(Some("macOS")).unwrap(), "macos");
        assert_eq!(normalize_os(Some("android")).unwrap(), "android");
        assert!(normalize_os(Some("plan9")).is_err());

        assert_eq!(normalize_arch(Some("amd64")).unwrap(), "x86_64");
        assert_eq!(normalize_arch(Some("arm64")).unwrap(), "aarch64");
        assert!(normalize_arch(Some("mips")).is_err());

        assert_eq!(normalize_channel(None).unwrap(), "stable");
        assert_eq!(normalize_channel(Some("beta")).unwrap(), "beta");
        assert!(normalize_channel(Some("nightly")).is_err());
    }
}
