use crate::player::types::{
    clamp_sub_scale, next_aspect_mode, resolve_chapter_seek_target, MpvActionResult, MpvBinaryInfo,
    MpvChapter, MpvOpenRequest, MpvPlaybackState, PlayerEvent, PlayerEventCallback, RedrawCallback,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(target_os = "android")]
use std::sync::{OnceLock, Weak};

#[cfg(target_os = "android")]
struct AndroidJni {
    vm: jni::JavaVM,
    activity: jni::objects::GlobalRef,
}

#[cfg(target_os = "android")]
static ANDROID_JNI: OnceLock<AndroidJni> = OnceLock::new();
#[cfg(target_os = "android")]
static ACTIVE_BACKEND: OnceLock<Mutex<Option<Weak<AndroidMediaBackend>>>> = OnceLock::new();

#[cfg(target_os = "android")]
pub fn init_jni(vm_ptr: *mut std::ffi::c_void, activity_ptr: *mut std::ffi::c_void) {
    if vm_ptr.is_null() || activity_ptr.is_null() {
        return;
    }
    let Ok(vm) = (unsafe { jni::JavaVM::from_raw(vm_ptr.cast()) }) else {
        tracing::error!(target: "watchr::android", "Impossible de récupérer JavaVM depuis AndroidApp");
        return;
    };
    let Ok(env) = vm.attach_current_thread() else {
        tracing::error!(target: "watchr::android", "Impossible d'attacher le thread courant à JavaVM");
        return;
    };
    let activity = unsafe { jni::objects::JObject::from_raw(activity_ptr.cast()) };
    let Ok(global_activity) = env.new_global_ref(activity) else {
        tracing::error!(target: "watchr::android", "Impossible de créer GlobalRef sur MainActivity");
        return;
    };
    let _ = ANDROID_JNI.set(AndroidJni {
        vm,
        activity: global_activity,
    });
}

#[cfg(target_os = "android")]
fn launch_android_player(
    url: &str,
    title: &str,
    start_ms: i64,
    buffer_profile: &str,
    headers_json: &str,
    subtitles_json: &str,
) {
    let Some(jni_state) = ANDROID_JNI.get() else {
        tracing::warn!(target: "watchr::android", "Pont JNI non initialisé, lancement PlayerActivity ignoré");
        return;
    };
    let Ok(mut env) = jni_state.vm.attach_current_thread() else {
        tracing::error!(target: "watchr::android", "Échec attach_current_thread pour launchPlayer");
        return;
    };
    let Ok(j_url) = env.new_string(url) else {
        tracing::error!(target: "watchr::android", "Échec allocation JString url");
        return;
    };
    let Ok(j_title) = env.new_string(title) else {
        tracing::error!(target: "watchr::android", "Échec allocation JString title");
        return;
    };
    let Ok(j_profile) = env.new_string(buffer_profile) else {
        return;
    };
    let Ok(j_headers) = env.new_string(headers_json) else {
        return;
    };
    let Ok(j_subs) = env.new_string(subtitles_json) else {
        return;
    };
    if let Err(err) = env.call_method(
        jni_state.activity.as_obj(),
        "launchPlayer",
        "(Ljava/lang/String;Ljava/lang/String;JLjava/lang/String;Ljava/lang/String;Ljava/lang/String;)V",
        &[
            jni::objects::JValue::Object(&j_url),
            jni::objects::JValue::Object(&j_title),
            jni::objects::JValue::Long(start_ms),
            jni::objects::JValue::Object(&j_profile),
            jni::objects::JValue::Object(&j_headers),
            jni::objects::JValue::Object(&j_subs),
        ],
    ) {
        tracing::error!(target: "watchr::android", error = %err, "Échec appel JNI MainActivity.launchPlayer");
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_fr_watchr_app_PlayerActivity_nativeOnPlayerState(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    position_secs: f64,
    duration_secs: f64,
    buffered_secs: f64,
    paused: jni::sys::jboolean,
    buffering: jni::sys::jboolean,
) {
    let Some(cell) = ACTIVE_BACKEND.get() else {
        return;
    };
    let backend = cell
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(Weak::upgrade));
    if let Some(b) = backend {
        b.update_from_native_player(
            position_secs,
            duration_secs,
            buffered_secs,
            paused != 0,
            buffering != 0,
        );
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_fr_watchr_app_PlayerActivity_nativeOnPlayerClosed(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
) {
    let Some(cell) = ACTIVE_BACKEND.get() else {
        return;
    };
    let backend = cell
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(Weak::upgrade));
    if let Some(b) = backend {
        b.stop();
    }
}

/// Android Media3 / ExoPlayer backend implementing `VideoBackend`.
/// Synchronizes playback state with Kotlin `PlayerActivity` (ExoPlayer) via `state` and `on_event`,
/// keeping Watch Party sync, progress saving and Trakt scrobbling working identically to desktop.
#[allow(dead_code)]
pub struct AndroidMediaBackend {
    state: Arc<Mutex<MpvPlaybackState>>,
    active_playback: AtomicBool,
    on_event: Mutex<Option<PlayerEventCallback>>,
}

#[allow(dead_code)]
impl AndroidMediaBackend {
    pub fn new() -> Arc<Self> {
        let backend = Arc::new(Self {
            state: Arc::new(Mutex::new(MpvPlaybackState::default())),
            active_playback: AtomicBool::new(false),
            on_event: Mutex::new(None),
        });
        #[cfg(target_os = "android")]
        {
            let cell = ACTIVE_BACKEND.get_or_init(|| Mutex::new(None));
            if let Ok(mut g) = cell.lock() {
                *g = Some(Arc::downgrade(&backend));
            }
        }
        backend
    }

    fn emit_state(&self) {
        let snapshot = self.get_state();
        if let Ok(g) = self.on_event.lock() {
            if let Some(cb) = g.as_ref() {
                cb(PlayerEvent::State(snapshot));
            }
        }
    }

    fn emit_closed(&self) {
        let snapshot = self.get_state();
        if let Ok(g) = self.on_event.lock() {
            if let Some(cb) = g.as_ref() {
                cb(PlayerEvent::Closed(snapshot));
            }
        }
    }

    pub fn update_from_native_player(
        &self,
        position_secs: f64,
        duration_secs: f64,
        buffered_secs: f64,
        paused: bool,
        buffering: bool,
    ) {
        if let Ok(mut s) = self.state.lock() {
            s.video_ready = true;
            s.time_pos = if position_secs.is_finite() {
                position_secs.max(0.0)
            } else {
                0.0
            };
            s.duration = if duration_secs.is_finite() {
                duration_secs.max(0.0)
            } else {
                0.0
            };
            s.buffered_time = if buffered_secs.is_finite() {
                buffered_secs.max(0.0)
            } else {
                0.0
            };
            s.paused = paused;
            s.buffering = buffering;
            s.status = if buffering {
                "buffering"
            } else if paused {
                "paused"
            } else {
                "playing"
            }
            .into();
        }
        self.emit_state();
    }

    pub fn check_info(&self) -> MpvBinaryInfo {
        MpvBinaryInfo {
            available: true,
            binary_path: None,
            platform: "android".into(),
            install_hint: "Lecteur Android Media3 / ExoPlayer intégré.".into(),
            engine: "android-media3".into(),
        }
    }

    pub fn get_state(&self) -> MpvPlaybackState {
        self.state.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn has_active_playback(&self) -> bool {
        self.active_playback.load(Ordering::Acquire)
    }

    pub fn set_event_callback(&self, cb: PlayerEventCallback) {
        if let Ok(mut g) = self.on_event.lock() {
            *g = Some(cb);
        }
    }

    pub fn set_redraw_callback(&self, _cb: RedrawCallback) {}

    pub fn open(self: &Arc<Self>, req: MpvOpenRequest, api_base: &str) -> MpvActionResult {
        let safe_url = match crate::player::helpers::validate_stream_url(&req.url, api_base) {
            Ok(u) => u,
            Err(err) => {
                return MpvActionResult {
                    ok: false,
                    error: Some(err),
                    install_hint: None,
                    state: None,
                };
            }
        };
        let host_label = url::Url::parse(&safe_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_else(|| "offline".into());
        let mut clean_headers = std::collections::HashMap::new();
        if let Some(headers) = &req.headers {
            for (k, v) in headers {
                if let Some((ck, cv)) = crate::player::helpers::sanitize_http_header(k, v) {
                    clean_headers.insert(ck, cv);
                }
            }
        }
        let mut clean_subs = Vec::new();
        if let Some(subs) = &req.subtitles {
            for sub in subs.iter().take(6) {
                if let Ok(u) = crate::player::helpers::validate_remote_http_url(&sub.url, api_base)
                {
                    clean_subs.push(serde_json::json!({
                        "url": u,
                        "lang": sub.lang,
                        "title": sub.title,
                    }));
                }
            }
        }
        let offline_dir = crate::core::offline::default_offline_data_dir();
        for local_sub in crate::player::helpers::validated_offline_subtitle_paths(
            &offline_dir,
            &req.local_subtitles,
        )
        .into_iter()
        .take(3)
        {
            clean_subs.push(serde_json::json!({
                "url": local_sub.to_string_lossy(),
                "lang": "",
                "title": "Hors-ligne",
            }));
        }
        let _headers_json = serde_json::to_string(&clean_headers).unwrap_or_else(|_| "{}".into());
        let _subs_json = serde_json::to_string(&clean_subs).unwrap_or_else(|_| "[]".into());
        let _buffer_profile = req.buffer_profile.as_deref().unwrap_or("travel");

        self.active_playback.store(true, Ordering::Release);
        if let Ok(mut s) = self.state.lock() {
            s.title = req.title.clone();
            s.time_pos = req.start_time.unwrap_or(0.0).max(0.0);
            s.buffered_time = 0.0;
            s.paused = false;
            s.buffering = true;
            s.video_ready = true;
            s.status = "starting".into();
            s.error = None;
        }
        tracing::info!(
            target: "watchr::android",
            host = %host_label,
            title = %req.title,
            headers = clean_headers.len(),
            subtitles = clean_subs.len(),
            "Ouverture flux sur Android Media3"
        );
        #[cfg(target_os = "android")]
        {
            let start_ms = (req.start_time.unwrap_or(0.0).max(0.0) * 1000.0).round() as i64;
            launch_android_player(
                &safe_url,
                &req.title,
                start_ms,
                _buffer_profile,
                &_headers_json,
                &_subs_json,
            );
        }
        self.emit_state();
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: Some(self.get_state()),
        }
    }

    pub fn toggle_pause(&self) -> MpvActionResult {
        if let Ok(mut s) = self.state.lock() {
            s.paused = !s.paused;
            s.status = if s.paused { "paused" } else { "playing" }.into();
        }
        self.emit_state();
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: Some(self.get_state()),
        }
    }

    pub fn seek(&self, seconds: f64, mode: &str) -> MpvActionResult {
        if !seconds.is_finite() {
            return MpvActionResult {
                ok: false,
                error: Some("Position invalide.".into()),
                install_hint: None,
                state: None,
            };
        }
        if let Ok(mut s) = self.state.lock() {
            let next = if mode == "relative" {
                s.time_pos + seconds
            } else {
                seconds
            };
            s.time_pos = next.max(0.0);
        }
        self.emit_state();
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: Some(self.get_state()),
        }
    }

    pub fn set_volume(&self, volume: f64) -> MpvActionResult {
        if let Ok(mut s) = self.state.lock() {
            s.volume = volume.clamp(0.0, 100.0).round() as i64;
        }
        self.emit_state();
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    pub fn set_paused(&self, paused: bool) -> MpvActionResult {
        if let Ok(mut s) = self.state.lock() {
            s.paused = paused;
            s.status = if paused { "paused" } else { "playing" }.into();
        }
        self.emit_state();
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    pub fn set_muted(&self, muted: bool) -> MpvActionResult {
        if let Ok(mut s) = self.state.lock() {
            s.muted = muted;
        }
        self.emit_state();
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    pub fn set_audio_track(&self, track_id: i64) -> MpvActionResult {
        if let Ok(mut s) = self.state.lock() {
            s.active_audio_id = Some(track_id);
        }
        self.emit_state();
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    pub fn set_subtitle_track(&self, track_id: serde_json::Value) -> MpvActionResult {
        if let Ok(mut s) = self.state.lock() {
            s.active_subtitle_id = track_id.as_i64();
        }
        self.emit_state();
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    pub fn set_speed(&self, speed: f64) -> MpvActionResult {
        let clamped = if speed.is_finite() {
            speed.clamp(0.5, 2.0)
        } else {
            1.0
        };
        if let Ok(mut s) = self.state.lock() {
            s.speed = clamped;
        }
        self.emit_state();
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    pub fn set_sub_delay(&self, delay_secs: f64) -> MpvActionResult {
        if let Ok(mut s) = self.state.lock() {
            s.sub_delay = if delay_secs.is_finite() {
                delay_secs.clamp(-60.0, 60.0)
            } else {
                0.0
            };
        }
        self.emit_state();
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    pub fn set_sub_scale(&self, scale: f64) -> MpvActionResult {
        if let Ok(mut s) = self.state.lock() {
            s.sub_scale = clamp_sub_scale(scale);
        }
        self.emit_state();
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    pub fn set_audio_delay(&self, delay_secs: f64) -> MpvActionResult {
        let clamped = if delay_secs.is_finite() {
            delay_secs.clamp(-10.0, 10.0)
        } else {
            0.0
        };
        if let Ok(mut s) = self.state.lock() {
            s.audio_delay = (clamped * 100.0).round() / 100.0;
        }
        self.emit_state();
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    pub fn set_sub_pos(&self, pos: i64) -> MpvActionResult {
        let clamped = pos.clamp(50, 100);
        if let Ok(mut s) = self.state.lock() {
            s.sub_pos = clamped;
        }
        self.emit_state();
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    pub fn cycle_aspect_ratio(&self) -> (String, MpvActionResult) {
        let current = self.get_state().aspect_mode;
        let (next, _, _) = next_aspect_mode(&current);
        if let Ok(mut s) = self.state.lock() {
            s.aspect_mode = next.to_string();
        }
        self.emit_state();
        (
            next.to_string(),
            MpvActionResult {
                ok: true,
                error: None,
                install_hint: None,
                state: None,
            },
        )
    }

    pub fn toggle_night_audio(&self) -> (bool, MpvActionResult) {
        let next = if let Ok(mut s) = self.state.lock() {
            s.night_audio = !s.night_audio;
            s.night_audio
        } else {
            false
        };
        self.emit_state();
        (
            next,
            MpvActionResult {
                ok: true,
                error: None,
                install_hint: None,
                state: None,
            },
        )
    }

    pub fn take_screenshot(&self) -> Result<String, String> {
        Err("Capture d'écran non disponible sur Android.".into())
    }

    pub fn seek_chapter(&self, delta: i32) -> (Option<f64>, MpvActionResult) {
        let state = self.get_state();
        let Some(target) = resolve_chapter_seek_target(&state.chapters, state.time_pos, delta)
        else {
            return (
                None,
                MpvActionResult {
                    ok: false,
                    error: Some("Aucun chapitre cible.".into()),
                    install_hint: None,
                    state: None,
                },
            );
        };
        let res = self.seek(target, "absolute");
        (res.ok.then_some(target), res)
    }

    pub fn merge_fallback_intro_chapter(&self, start_sec: f64, end_sec: f64) {
        if !start_sec.is_finite() || !end_sec.is_finite() || start_sec < 0.0 || end_sec <= start_sec
        {
            return;
        }
        let changed = if let Ok(mut s) = self.state.lock() {
            let has_intro = s.chapters.iter().any(|c| {
                let t = c.title.to_ascii_lowercase();
                t.contains("intro")
                    || t.contains("opening")
                    || t.contains("recap")
                    || t.contains("récap")
            });
            if has_intro {
                false
            } else {
                s.chapters.push(MpvChapter {
                    time: start_sec,
                    title: "Intro".into(),
                });
                s.chapters.push(MpvChapter {
                    time: end_sec,
                    title: "Episode".into(),
                });
                s.chapters.sort_by(|a, b| a.time.total_cmp(&b.time));
                true
            }
        } else {
            false
        };
        if changed {
            self.emit_state();
        }
    }

    pub fn add_external_subtitle(&self, _path: &str) -> MpvActionResult {
        MpvActionResult {
            ok: false,
            error: Some("Sous-titres locaux non disponibles sur ce lecteur.".into()),
            install_hint: None,
            state: None,
        }
    }

    pub fn stop(&self) -> MpvActionResult {
        self.active_playback.store(false, Ordering::Release);
        if let Ok(mut s) = self.state.lock() {
            s.status = "idle".into();
            s.video_ready = false;
            s.buffering = false;
            s.time_pos = 0.0;
            s.buffered_time = 0.0;
            s.dropped_frames = 0;
            s.video_bitrate_kbps = None;
            s.aspect_mode = "auto".into();
            s.night_audio = false;
            s.chapters.clear();
        }
        self.emit_closed();
        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: None,
        }
    }

    pub fn shutdown(&self) {
        self.active_playback.store(false, Ordering::Release);
    }
}

impl crate::player::VideoBackend for AndroidMediaBackend {
    fn check_info(&self) -> MpvBinaryInfo {
        AndroidMediaBackend::check_info(self)
    }
    fn get_state(&self) -> MpvPlaybackState {
        AndroidMediaBackend::get_state(self)
    }
    fn has_active_playback(&self) -> bool {
        AndroidMediaBackend::has_active_playback(self)
    }
    fn set_event_callback(&self, cb: PlayerEventCallback) {
        AndroidMediaBackend::set_event_callback(self, cb);
    }
    fn set_redraw_callback(&self, cb: RedrawCallback) {
        AndroidMediaBackend::set_redraw_callback(self, cb);
    }
    fn open(self: &Arc<Self>, req: MpvOpenRequest, api_base: &str) -> MpvActionResult {
        AndroidMediaBackend::open(self, req, api_base)
    }
    fn toggle_pause(&self) -> MpvActionResult {
        AndroidMediaBackend::toggle_pause(self)
    }
    fn seek(&self, seconds: f64, mode: &str) -> MpvActionResult {
        AndroidMediaBackend::seek(self, seconds, mode)
    }
    fn set_volume(&self, volume: f64) -> MpvActionResult {
        AndroidMediaBackend::set_volume(self, volume)
    }
    fn set_paused(&self, paused: bool) -> MpvActionResult {
        AndroidMediaBackend::set_paused(self, paused)
    }
    fn set_muted(&self, muted: bool) -> MpvActionResult {
        AndroidMediaBackend::set_muted(self, muted)
    }
    fn set_audio_track(&self, track_id: i64) -> MpvActionResult {
        AndroidMediaBackend::set_audio_track(self, track_id)
    }
    fn set_subtitle_track(&self, track_id: serde_json::Value) -> MpvActionResult {
        AndroidMediaBackend::set_subtitle_track(self, track_id)
    }
    fn set_speed(&self, speed: f64) -> MpvActionResult {
        AndroidMediaBackend::set_speed(self, speed)
    }
    fn set_sub_delay(&self, delay_secs: f64) -> MpvActionResult {
        AndroidMediaBackend::set_sub_delay(self, delay_secs)
    }
    fn set_sub_scale(&self, scale: f64) -> MpvActionResult {
        AndroidMediaBackend::set_sub_scale(self, scale)
    }
    fn set_audio_delay(&self, delay_secs: f64) -> MpvActionResult {
        AndroidMediaBackend::set_audio_delay(self, delay_secs)
    }
    fn set_sub_pos(&self, pos: i64) -> MpvActionResult {
        AndroidMediaBackend::set_sub_pos(self, pos)
    }
    fn cycle_aspect_ratio(&self) -> (String, MpvActionResult) {
        AndroidMediaBackend::cycle_aspect_ratio(self)
    }
    fn toggle_night_audio(&self) -> (bool, MpvActionResult) {
        AndroidMediaBackend::toggle_night_audio(self)
    }
    fn take_screenshot(&self) -> Result<String, String> {
        AndroidMediaBackend::take_screenshot(self)
    }
    fn seek_chapter(&self, delta: i32) -> (Option<f64>, MpvActionResult) {
        AndroidMediaBackend::seek_chapter(self, delta)
    }
    fn merge_fallback_intro_chapter(&self, start_sec: f64, end_sec: f64) {
        AndroidMediaBackend::merge_fallback_intro_chapter(self, start_sec, end_sec);
    }
    fn add_external_subtitle(&self, path: &str) -> MpvActionResult {
        AndroidMediaBackend::add_external_subtitle(self, path)
    }
    fn stop(&self) -> MpvActionResult {
        AndroidMediaBackend::stop(self)
    }
    fn shutdown(&self) {
        AndroidMediaBackend::shutdown(self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::VideoBackend;

    fn assert_video_backend<T: VideoBackend>(_backend: &T) {}

    #[test]
    fn android_backend_implements_video_backend_and_audio_sub_controls() {
        let backend = AndroidMediaBackend::new();
        assert_video_backend(backend.as_ref());

        assert!(backend.set_audio_delay(12.345).ok);
        assert_eq!(backend.get_state().audio_delay, 10.0);
        assert!(backend.set_audio_delay(-1.236).ok);
        assert_eq!(backend.get_state().audio_delay, -1.24);
        assert!(backend.set_audio_delay(f64::NAN).ok);
        assert_eq!(backend.get_state().audio_delay, 0.0);

        assert!(backend.set_sub_pos(120).ok);
        assert_eq!(backend.get_state().sub_pos, 100);
        assert!(backend.set_sub_pos(20).ok);
        assert_eq!(backend.get_state().sub_pos, 50);
        assert!(backend.set_sub_pos(82).ok);
        assert_eq!(backend.get_state().sub_pos, 82);

        let (m1, r1) = backend.cycle_aspect_ratio();
        assert!(r1.ok);
        assert_eq!(m1, "16:9");
        let (m2, _) = backend.cycle_aspect_ratio();
        assert_eq!(m2, "21:9");
        let (m3, _) = backend.cycle_aspect_ratio();
        assert_eq!(m3, "4:3");
        let (m4, _) = backend.cycle_aspect_ratio();
        assert_eq!(m4, "auto");

        let (n1, nr1) = backend.toggle_night_audio();
        assert!(nr1.ok && n1);
        assert!(backend.get_state().night_audio);
        let (n2, nr2) = backend.toggle_night_audio();
        assert!(nr2.ok && !n2);
        assert!(!backend.get_state().night_audio);

        assert!(backend.take_screenshot().is_err());
    }

    #[test]
    fn android_backend_handles_fallback_intro_and_chapter_seek() {
        let backend = AndroidMediaBackend::new();

        // Invalid ranges are ignored.
        backend.merge_fallback_intro_chapter(-1.0, 30.0);
        backend.merge_fallback_intro_chapter(40.0, 40.0);
        backend.merge_fallback_intro_chapter(f64::NAN, 30.0);
        assert!(backend.get_state().chapters.is_empty());

        // Seeking without chapters fails cleanly.
        let (target, res) = backend.seek_chapter(1);
        assert!(target.is_none());
        assert!(!res.ok);

        backend.merge_fallback_intro_chapter(10.0, 95.0);
        assert_eq!(backend.get_state().chapters.len(), 2);
        // Existing intro prevents duplicate insertion.
        backend.merge_fallback_intro_chapter(20.0, 120.0);
        assert_eq!(backend.get_state().chapters.len(), 2);

        let (target, res) = backend.seek_chapter(1);
        assert!(res.ok);
        assert_eq!(target, Some(10.0));
        assert_eq!(backend.get_state().time_pos, 10.0);

        let (target, res) = backend.seek_chapter(1);
        assert!(res.ok);
        assert_eq!(target, Some(95.0));
        assert_eq!(backend.get_state().time_pos, 95.0);

        let (target, res) = backend.seek_chapter(-1);
        assert!(res.ok);
        assert_eq!(target, Some(10.0));

        // Stop resets chapters, aspect ratio and night audio.
        let _ = backend.cycle_aspect_ratio();
        let _ = backend.toggle_night_audio();
        assert!(backend.stop().ok);
        let st = backend.get_state();
        assert!(st.chapters.is_empty());
        assert_eq!(st.aspect_mode, "auto");
        assert!(!st.night_audio);
    }
}
