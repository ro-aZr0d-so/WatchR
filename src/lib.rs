slint::include_modules!();

mod core;
mod desktop;
mod platform;
mod player;
mod ui_bridge;

use crate::core::store::{default_legacy_app_data_dir, LocalStandaloneStore};
use crate::player::engine::EmbeddedMpvPlayer;
use crate::ui_bridge::controller::{parse_cli_deep_links, AppController};
use std::sync::{Arc, Mutex};
use tracing_subscriber::EnvFilter;

/// Logs go to stdout and to a file the user can attach to a bug report.
#[cfg(not(target_os = "android"))]
fn init_desktop_logging() {
    use tracing_subscriber::fmt::writer::MakeWriterExt;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    match crate::platform::paths::open_log_file(&crate::platform::paths::log_dir()) {
        Ok(file) => builder
            .with_ansi(false)
            .with_writer(std::io::stdout.and(Mutex::new(file)))
            .init(),
        Err(err) => {
            builder.init();
            tracing::warn!("Fichier de logs indisponible : {err}");
        }
    }
}

#[cfg(not(target_os = "android"))]
pub fn run_desktop() {
    crate::player::libmpv_ffi::ensure_c_numeric_locale();
    crate::platform::startup_cleanup();
    init_desktop_logging();

    let fallback_dir = default_legacy_app_data_dir();
    let store = Arc::new(Mutex::new(LocalStandaloneStore::open_xdg(&fallback_dir)));

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Impossible de démarrer le runtime Tokio");

    let player = EmbeddedMpvPlayer::new();

    let ui = MainWindow::new().expect("Impossible de créer la fenêtre WatchR");
    if let Err(err) = slint::set_xdg_app_id("watchr") {
        tracing::warn!("App id Wayland non défini : {err}");
    }
    if let Err(err) = crate::player::gl_renderer::attach_mpv_renderer(
        ui.window(),
        ui.as_weak(),
        Arc::clone(&player),
    ) {
        tracing::error!("Renderer OpenGL Slint non disponible : {err}");
        player.report_gl_error(err);
    }

    let zoom = store
        .lock()
        .map(|s| s.typed_settings().interface_zoom)
        .unwrap_or(100);
    ui_bridge::zoom::apply(&ui, zoom);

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

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: slint::android::AndroidApp) {
    let internal_data = app.internal_data_path();
    let is_tv = std::env::var_os("WATCHR_TV_MODE").is_some_and(|v| v == "1" || v == "true");
    crate::platform::android::init_from_android_app(internal_data, is_tv);
    crate::player::android_media::init_jni(app.vm_as_ptr(), app.activity_as_ptr());

    if let Err(err) = slint::android::init(app) {
        tracing::error!("Initialisation Slint Android impossible : {err}");
        return;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let fallback_dir = default_legacy_app_data_dir();
    let store = Arc::new(Mutex::new(LocalStandaloneStore::open_xdg(&fallback_dir)));
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Impossible de démarrer le runtime Tokio");
    let player = EmbeddedMpvPlayer::new();

    let ui = MainWindow::new().expect("Impossible de créer la fenêtre WatchR Android");
    let controller = AppController::init(
        Arc::clone(&store),
        Arc::clone(&player),
        rt.handle().clone(),
        &ui,
    );
    if let Err(err) = ui.run() {
        tracing::error!("Erreur boucle UI Slint Android : {err}");
    }
    drop(ui);
    player.shutdown();
    controller.flush_store();
}
