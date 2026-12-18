//! Live interface zoom: Slint's scale factor = system scale × user zoom. Applied without a
//! restart, and kept when the window moves to a monitor with another system scale.

use crate::MainWindow;
use slint::platform::WindowEvent;
#[cfg(not(target_os = "android"))]
use slint::winit_030::{winit, EventResult};
use slint::ComponentHandle;
use std::cell::Cell;

pub const MIN_ZOOM: i64 = 75;
pub const MAX_ZOOM: i64 = 200;
pub const STEP: i64 = 25;

thread_local! {
    static ZOOM: Cell<f32> = const { Cell::new(1.0) };
    /// Set when `apply` ran before winit created the window; the next window event applies it.
    static PENDING: Cell<bool> = const { Cell::new(false) };
}

/// Snaps a stored or stepped zoom to the offered 25 % steps.
pub fn clamp_zoom(zoom: i64) -> i64 {
    let snapped = ((zoom - MIN_ZOOM) as f64 / STEP as f64).round() as i64 * STEP + MIN_ZOOM;
    snapped.clamp(MIN_ZOOM, MAX_ZOOM)
}

/// An explicit `SLINT_SCALE_FACTOR` from the user wins over the in-app zoom.
fn env_override() -> bool {
    std::env::var_os("SLINT_SCALE_FACTOR").is_some()
}

/// Part of the window's winit event filter (Slint keeps a single filter per window): keeps the
/// zoom across system scale changes (monitor change, desktop setting) and applies a zoom
/// requested before the window existed.
#[cfg(not(target_os = "android"))]
pub fn on_window_event(window: &slint::Window, event: &winit::event::WindowEvent) -> EventResult {
    if env_override() {
        return EventResult::Propagate;
    }
    if let winit::event::WindowEvent::ScaleFactorChanged { scale_factor, .. } = event {
        PENDING.with(|p| p.set(false));
        set_scale(window, *scale_factor as f32 * ZOOM.with(Cell::get));
        return EventResult::PreventDefault;
    }
    if PENDING.with(|p| p.replace(false)) {
        apply_current(window);
    }
    EventResult::Propagate
}

/// Applies `zoom` (percent) now. Call on the UI thread once the window exists.
pub fn apply(ui: &MainWindow, zoom: i64) {
    if env_override() {
        return;
    }
    ZOOM.with(|z| z.set(clamp_zoom(zoom) as f32 / 100.0));
    tracing::debug!(target: "watchr::zoom", zoom, "Zoom demandé");
    if !apply_current(ui.window()) {
        PENDING.with(|p| p.set(true));
    }
}

fn apply_current(window: &slint::Window) -> bool {
    let Some(system) = crate::platform::window::scale_factor(window) else {
        return false;
    };
    set_scale(window, system * ZOOM.with(Cell::get));
    true
}

fn set_scale(window: &slint::Window, scale_factor: f32) {
    tracing::debug!(target: "watchr::zoom", from = window.scale_factor(), to = scale_factor, "Échelle de l'interface");
    if (window.scale_factor() - scale_factor).abs() < f32::EPSILON {
        return;
    }
    window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
    // The physical size is unchanged: re-layout at the new logical size.
    let size = window.size().to_logical(scale_factor);
    window.dispatch_event(WindowEvent::Resized { size });
    window.request_redraw();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_snaps_to_steps_within_bounds() {
        assert_eq!(clamp_zoom(100), 100);
        assert_eq!(clamp_zoom(110), 100);
        assert_eq!(clamp_zoom(115), 125);
        assert_eq!(clamp_zoom(10), MIN_ZOOM);
        assert_eq!(clamp_zoom(500), MAX_ZOOM);
    }
}
