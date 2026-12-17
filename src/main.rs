slint::include_modules!();

mod core;
mod desktop;
mod player;
mod ui_bridge;

use crate::core::store::{default_legacy_app_data_dir, LocalStandaloneStore};
use crate::player::engine::EmbeddedMpvPlayer;
use crate::player::gl_renderer;
use crate::ui_bridge::controller::{parse_cli_deep_links, AppController};
use std::sync::{Arc, Mutex};
use tracing_subscriber::EnvFilter;

fn main() {
    crate::player::libmpv_ffi::ensure_c_numeric_locale();

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let fallback_dir = default_legacy_app_data_dir();

    let store = Arc::new(Mutex::new(LocalStandaloneStore::open_xdg(&fallback_dir)));
    apply_interface_zoom(&store);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Impossible de démarrer le runtime Tokio");

    let player = EmbeddedMpvPlayer::new();

    let ui = MainWindow::new().expect("Impossible de créer la fenêtre WatchR");
    // Wayland/KDE picks the taskbar icon from the app id matching watchr.desktop;
    // needs the platform MainWindow::new() initialised, and must precede show().
    if let Err(err) = slint::set_xdg_app_id("watchr") {
        tracing::warn!("App id Wayland non défini : {err}");
    }
    if let Err(err) =
        gl_renderer::attach_mpv_renderer(ui.window(), ui.as_weak(), Arc::clone(&player))
    {
        tracing::error!("Renderer OpenGL Slint non disponible : {err}");
        player.report_gl_error(err);
    }

    let deep_links = parse_cli_deep_links(std::env::args().skip(1));
    let controller = AppController::init(
        Arc::clone(&store),
        Arc::clone(&player),
        rt.handle().clone(),
        &ui,
    );
    for link in deep_links {
        controller.handle_deep_link(link);
    }

    if let Err(err) = ui.run() {
        tracing::error!("Erreur boucle UI Slint : {err}");
    }

    // Drop the Slint window before shutting down libmpv so FemtoVG runs RenderingTeardown
    // with an active GL context and frees mpv_render_context safely.
    drop(ui);
    player.shutdown();
    controller.flush_store();
}

/// Slint reads SLINT_SCALE_FACTOR when the window is created; set it before any
/// thread is spawned. An explicit env value from the user wins.
fn apply_interface_zoom(store: &Mutex<LocalStandaloneStore>) {
    if std::env::var_os("SLINT_SCALE_FACTOR").is_some() {
        return;
    }
    let zoom = store
        .lock()
        .map(|s| s.typed_settings().interface_zoom)
        .unwrap_or(100);
    if zoom != 100 && (50..=200).contains(&zoom) {
        std::env::set_var("SLINT_SCALE_FACTOR", format!("{}", zoom as f32 / 100.0));
    }
}
