pub mod helpers;
pub mod types;

#[cfg(not(target_os = "android"))]
pub mod engine;
#[cfg(not(target_os = "android"))]
pub mod gl_renderer;
#[cfg(not(target_os = "android"))]
pub mod libmpv_ffi;

#[cfg(any(target_os = "android", test))]
pub mod android_media;
#[cfg(target_os = "android")]
pub mod engine {
    pub use super::android_media::AndroidMediaBackend as EmbeddedMpvPlayer;
    pub use super::types::*;
}

use types::{
    MpvActionResult, MpvBinaryInfo, MpvOpenRequest, MpvPlaybackState, PlayerEventCallback,
    RedrawCallback,
};

/// Platform video backend abstraction implemented by `EmbeddedMpvPlayer` on desktop
/// and `AndroidMediaBackend` on Android/Android TV.
#[allow(dead_code)]
pub trait VideoBackend: Send + Sync {
    fn check_info(&self) -> MpvBinaryInfo;
    fn get_state(&self) -> MpvPlaybackState;
    fn has_active_playback(&self) -> bool;
    fn set_event_callback(&self, cb: PlayerEventCallback);
    fn set_redraw_callback(&self, cb: RedrawCallback);
    fn open(self: &std::sync::Arc<Self>, req: MpvOpenRequest, api_base: &str) -> MpvActionResult;
    fn toggle_pause(&self) -> MpvActionResult;
    fn seek(&self, seconds: f64, mode: &str) -> MpvActionResult;
    fn set_volume(&self, volume: f64) -> MpvActionResult;
    fn set_paused(&self, paused: bool) -> MpvActionResult;
    fn set_muted(&self, muted: bool) -> MpvActionResult;
    fn set_audio_track(&self, track_id: i64) -> MpvActionResult;
    fn set_subtitle_track(&self, track_id: serde_json::Value) -> MpvActionResult;
    fn set_speed(&self, speed: f64) -> MpvActionResult;
    fn set_sub_delay(&self, delay_secs: f64) -> MpvActionResult;
    fn set_sub_scale(&self, scale: f64) -> MpvActionResult;
    fn set_audio_delay(&self, delay_secs: f64) -> MpvActionResult;
    fn set_sub_pos(&self, pos: i64) -> MpvActionResult;
    fn cycle_aspect_ratio(&self) -> (String, MpvActionResult);
    fn toggle_night_audio(&self) -> (bool, MpvActionResult);
    fn take_screenshot(&self) -> Result<String, String>;
    fn seek_chapter(&self, delta: i32) -> (Option<f64>, MpvActionResult);
    fn merge_fallback_intro_chapter(&self, start_sec: f64, end_sec: f64);
    fn add_external_subtitle(&self, path: &str) -> MpvActionResult;
    fn stop(&self) -> MpvActionResult;
    fn shutdown(&self);
}
