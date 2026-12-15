slint::include_modules!();

mod core;
mod player;
mod ui_bridge;

use crate::core::store::LocalStandaloneStore;
use crate::player::engine::EmbeddedMpvPlayer;
use crate::player::gl_renderer;
use crate::ui_bridge::controller::AppController;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tracing_subscriber::EnvFilter;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Impossible de démarrer le runtime Tokio");

    let fallback_dir = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(".local/share/watchr");

    let store = Arc::new(Mutex::new(LocalStandaloneStore::open_xdg(&fallback_dir)));
    let player = EmbeddedMpvPlayer::new();

    let ui = MainWindow::new().expect("Impossible de créer la fenêtre WatchR");
    // Wayland/KDE picks the taskbar icon from the app id matching watchr.desktop;
    // needs the platform MainWindow::new() initialised, and must precede show().
    if let Err(err) = slint::set_xdg_app_id("watchr") {
        tracing::warn!("App id Wayland non défini : {err}");
    }
    if let Err(err) = gl_renderer::attach_mpv_renderer(ui.window(), ui.as_weak(), Arc::clone(&player))
    {
        tracing::error!("Renderer OpenGL Slint non disponible : {err}");
        player.report_gl_error(err);
    }

    let _controller = AppController::init(Arc::clone(&store), Arc::clone(&player), rt.handle().clone(), &ui);

    if let Err(err) = ui.run() {
        tracing::error!("Erreur boucle UI Slint : {err}");
    }

    player.shutdown();
}
