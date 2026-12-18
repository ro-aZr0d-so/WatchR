use crate::player::engine::{
    MpvActionResult, MpvBinaryInfo, MpvOpenRequest, MpvPlaybackState, PlayerEventCallback,
    RedrawCallback,
};
use std::sync::{Arc, Mutex};

/// Android Media3 / ExoPlayer backend (populated in Lot 3).
#[allow(dead_code)]
pub struct AndroidMediaBackend {
    state: Arc<Mutex<MpvPlaybackState>>,
    on_event: Mutex<Option<PlayerEventCallback>>,
}

#[allow(dead_code)]
impl AndroidMediaBackend {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(Mutex::new(MpvPlaybackState::default())),
            on_event: Mutex::new(None),
        })
    }
}

impl crate::player::VideoBackend for AndroidMediaBackend {
    fn check_info(&self) -> MpvBinaryInfo {
        MpvBinaryInfo {
            available: true,
            binary_path: None,
            platform: "android".into(),
            install_hint: "Lecteur Android Media3 / ExoPlayer intégré.".into(),
            engine: "android-media3".into(),
        }
    }

    fn get_state(&self) -> MpvPlaybackState {
        self.state.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn has_active_playback(&self) -> bool {
        false
    }

    fn set_event_callback(&self, cb: PlayerEventCallback) {
        if let Ok(mut g) = self.on_event.lock() {
            *g = Some(cb);
        }
    }

    fn set_redraw_callback(&self, _cb: RedrawCallback) {}

    fn open(self: &Arc<Self>, _req: MpvOpenRequest, _api_base: &str) -> MpvActionResult {
        MpvActionResult {
            ok: false,
            error: Some("Pont Media3 Android en attente d'initialisation".into()),
            install_hint: None,
            state: None,
        }
    }

    fn toggle_pause(&self) -> MpvActionResult {
        MpvActionResult {
            ok: false,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    fn seek(&self, _seconds: f64, _mode: &str) -> MpvActionResult {
        MpvActionResult {
            ok: false,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    fn set_volume(&self, _volume: f64) -> MpvActionResult {
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    fn set_paused(&self, _paused: bool) -> MpvActionResult {
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    fn set_muted(&self, _muted: bool) -> MpvActionResult {
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    fn set_audio_track(&self, _track_id: i64) -> MpvActionResult {
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    fn set_subtitle_track(&self, _track_id: serde_json::Value) -> MpvActionResult {
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    fn set_speed(&self, _speed: f64) -> MpvActionResult {
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    fn set_sub_delay(&self, _delay_secs: f64) -> MpvActionResult {
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    fn set_sub_scale(&self, _scale: f64) -> MpvActionResult {
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    fn stop(&self) -> MpvActionResult {
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    fn shutdown(&self) {}
}
