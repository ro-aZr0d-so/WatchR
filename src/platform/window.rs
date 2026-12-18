#[cfg(not(target_os = "android"))]
use slint::winit_030::{winit, EventResult, WinitWindowAccessor};

#[cfg(not(target_os = "android"))]
pub fn is_fullscreen(window: &slint::Window) -> bool {
    window
        .with_winit_window(|w| w.fullscreen().is_some())
        .unwrap_or_else(|| window.is_fullscreen())
}

#[cfg(target_os = "android")]
pub fn is_fullscreen(window: &slint::Window) -> bool {
    window.is_fullscreen()
}

#[cfg(not(target_os = "android"))]
pub fn scale_factor(window: &slint::Window) -> Option<f32> {
    window.with_winit_window(|w| w.scale_factor() as f32)
}

#[cfg(target_os = "android")]
pub fn scale_factor(window: &slint::Window) -> Option<f32> {
    Some(window.scale_factor())
}

#[cfg(not(target_os = "android"))]
pub fn set_cursor_visible(window: &slint::Window, visible: bool) {
    window.with_winit_window(|w| w.set_cursor_visible(visible));
}

#[cfg(target_os = "android")]
pub fn set_cursor_visible(_window: &slint::Window, _visible: bool) {}

#[cfg(not(target_os = "android"))]
pub fn set_borderless_fullscreen(window: &slint::Window, enabled: bool) {
    if enabled {
        window.set_maximized(false);
    }
    window.set_fullscreen(enabled);
    window.with_winit_window(|w| {
        let target = if enabled {
            Some(winit::window::Fullscreen::Borderless(w.current_monitor()))
        } else {
            None
        };
        w.set_fullscreen(target);
        w.request_redraw();
    });
    window.request_redraw();
}

#[cfg(target_os = "android")]
pub fn set_borderless_fullscreen(window: &slint::Window, enabled: bool) {
    window.set_fullscreen(enabled);
    window.request_redraw();
}

#[cfg(not(target_os = "android"))]
pub fn install_event_filter<F>(window: &slint::Window, on_resize: F)
where
    F: Fn(&slint::Window) + 'static,
{
    window.on_winit_window_event(move |win, event| {
        if let EventResult::PreventDefault = crate::ui_bridge::zoom::on_window_event(win, event) {
            return EventResult::PreventDefault;
        }
        if matches!(event, winit::event::WindowEvent::Resized(_)) {
            on_resize(win);
        }
        EventResult::Propagate
    });
}

#[cfg(target_os = "android")]
pub fn install_event_filter<F>(_window: &slint::Window, _on_resize: F)
where
    F: Fn(&slint::Window) + 'static,
{
}
