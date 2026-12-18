//! Client release endpoint tests: Linux AppImage compatibility & multi-OS query params.

mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use common::*;
use http_body_util::BodyExt;
use tower::ServiceExt;
use watchr_server::{AppState, Config, app, db};

async fn download_bytes(app: &Router, uri: &str) -> (StatusCode, Vec<u8>) {
    let req = Request::builder()
        .method(Method::GET)
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, bytes)
}

#[tokio::test]
async fn serves_legacy_linux_appimage_and_multi_os_releases() {
    let dir = std::env::temp_dir().join(format!("watchr-releases-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let appimage = dir.join("WatchR-rust-x86_64.AppImage");
    std::fs::write(&appimage, b"linux-appimage-bytes").unwrap();
    std::fs::write(
        dir.join("WatchR-rust-x86_64.AppImage.sig"),
        "ed25519-sig-linux\n",
    )
    .unwrap();

    let win_zip = dir.join("watchr-windows-x86_64.zip");
    std::fs::write(&win_zip, b"windows-zip-bytes").unwrap();
    std::fs::write(dir.join("watchr-windows-x86_64.zip.version"), "0.2.0\n").unwrap();

    let pool = db::connect_in_memory().await.unwrap();
    let secret = "s".repeat(32);
    let cfg = Config::from_lookup(|key| match key {
        "WATCHR_JWT_SECRET" => Some(secret.clone()),
        "WATCHR_CLIENT_APPIMAGE" => Some(appimage.to_string_lossy().into_owned()),
        "WATCHR_CLIENT_RELEASES_DIR" => Some(dir.to_string_lossy().into_owned()),
        _ => None,
    })
    .unwrap();
    let app = app(AppState::new(pool, cfg).unwrap());

    let (status, linux) = call(&app, Method::GET, "/api/client/latest", None, None).await;
    assert_eq!(status, StatusCode::OK, "{linux}");
    assert_eq!(linux["size"], 20);
    assert_eq!(linux["download_url"], "/download/WatchR.AppImage");
    assert_eq!(linux["signature"], "ed25519-sig-linux");

    let (status, win) = call(
        &app,
        Method::GET,
        "/api/client/latest?os=windows&arch=x86_64",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{win}");
    assert_eq!(win["size"], 17);
    assert_eq!(win["version"], "0.2.0");
    assert_eq!(
        win["download_url"],
        "/download/windows/x86_64/watchr-windows-x86_64.zip"
    );

    let (dl_status, dl_bytes) = download_bytes(&app, win["download_url"].as_str().unwrap()).await;
    assert_eq!(dl_status, StatusCode::OK);
    assert_eq!(dl_bytes, b"windows-zip-bytes");

    let (bad_status, _) = call(&app, Method::GET, "/api/client/latest?os=dos", None, None).await;
    assert_eq!(bad_status, StatusCode::BAD_REQUEST);

    let _ = std::fs::remove_dir_all(&dir);
}
