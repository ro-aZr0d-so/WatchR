//! Desktop client distribution: friends download the AppImage here, and
//! clients compare its hash with their own to update themselves.

use std::path::Path;
use std::sync::Mutex;
use std::time::SystemTime;

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::Request;
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use tower_http::services::ServeFile;
use watchr_shared::ClientRelease;

use crate::AppState;
use crate::error::{AppError, AppResult};

/// (modified time, size, sha256): hashing ~100 MB once per published build.
static CACHE: Mutex<Option<(SystemTime, u64, String)>> = Mutex::new(None);

pub async fn latest(State(state): State<AppState>) -> AppResult<Json<ClientRelease>> {
    let path = state
        .cfg
        .client_appimage
        .clone()
        .ok_or(AppError::NotFound)?;
    let release = tokio::task::spawn_blocking(move || release_of(&path))
        .await
        .map_err(|_| AppError::NotFound)?
        .ok_or(AppError::NotFound)?;
    Ok(Json(release))
}

pub async fn download(State(state): State<AppState>, req: Request<Body>) -> Response {
    match state.cfg.client_appimage.clone() {
        Some(path) => match ServeFile::new(path).oneshot(req).await {
            Ok(res) => res.into_response(),
            Err(_) => AppError::NotFound.into_response(),
        },
        None => AppError::NotFound.into_response(),
    }
}

fn release_of(path: &Path) -> Option<ClientRelease> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let size = meta.len();
    {
        let cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((m, s, sha)) = cache.as_ref()
            && *m == modified
            && *s == size
        {
            return Some(ClientRelease {
                sha256: sha.clone(),
                size,
            });
        }
    }
    let sha256 = sha256_file(path)?;
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *cache = Some((modified, size, sha256.clone()));
    Some(ClientRelease { sha256, size })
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
}
