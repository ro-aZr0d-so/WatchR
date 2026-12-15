use crate::player::libmpv_ffi::{
    libmpv_install_hint, LibMpv, MpvEventEndFile, MpvEventProperty, MpvHandle, MpvRenderContext,
    MpvRenderUpdateFn, MPV_END_FILE_REASON_EOF, MPV_END_FILE_REASON_ERROR,
    MPV_END_FILE_REASON_STOP, MPV_EVENT_END_FILE, MPV_EVENT_FILE_LOADED, MPV_EVENT_NONE,
    MPV_EVENT_PLAYBACK_RESTART, MPV_EVENT_PROPERTY_CHANGE, MPV_EVENT_SHUTDOWN,
    MPV_EVENT_START_FILE, MPV_EVENT_VIDEO_RECONFIG, MPV_FORMAT_DOUBLE, MPV_FORMAT_FLAG,
    MPV_FORMAT_INT64, MPV_FORMAT_STRING,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use url::Url;

#[derive(Debug, Clone)]
pub enum PlayerEvent {
    State(MpvPlaybackState),
    Closed(MpvPlaybackState),
}

pub type PlayerEventCallback = Arc<dyn Fn(PlayerEvent) + Send + Sync>;
pub type RedrawCallback = Arc<dyn Fn() + Send + Sync>;

const BROWSER_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

pub const SUB_SCALE_MIN: f64 = 0.5;
pub const SUB_SCALE_MAX: f64 = 2.5;

pub fn clamp_sub_scale(scale: f64) -> f64 {
    if scale.is_finite() {
        scale.clamp(SUB_SCALE_MIN, SUB_SCALE_MAX)
    } else {
        1.0
    }
}

pub fn is_subtitles_disabled(slang: Option<&str>) -> bool {
    matches!(
        slang.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("" | "no" | "off")
    )
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MpvBinaryInfo {
    pub available: bool,
    pub binary_path: Option<String>,
    pub platform: String,
    pub install_hint: String,
    pub engine: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MpvTrackInfo {
    pub id: i64,
    #[serde(rename = "type")]
    pub track_type: String,
    pub title: Option<String>,
    pub lang: Option<String>,
    pub codec: Option<String>,
    pub channels: Option<String>,
    pub selected: bool,
    pub external: bool,
    pub default_track: bool,
    pub forced: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MpvExternalSubtitle {
    pub url: String,
    pub title: Option<String>,
    pub lang: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MpvOpenRequest {
    pub url: String,
    pub title: String,
    pub start_time: Option<f64>,
    pub headers: Option<HashMap<String, String>>,
    pub subtitles: Option<Vec<MpvExternalSubtitle>>,
    pub external_window: Option<bool>,
    pub alang: Option<String>,
    pub slang: Option<String>,
    pub sub_scale: Option<f64>,
    pub hwdec: Option<String>,
    pub tone_mapping: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MpvPlaybackState {
    pub status: String,
    pub title: String,
    pub video_ready: bool,
    pub time_pos: f64,
    pub duration: f64,
    pub paused: bool,
    pub buffering: bool,
    pub cache_percent: Option<i64>,
    pub volume: i64,
    pub muted: bool,
    pub speed: f64,
    pub sub_delay: f64,
    pub audio_delay: f64,
    pub sub_scale: f64,
    pub sub_pos: i64,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub video_width: Option<i64>,
    pub video_height: Option<i64>,
    pub video_fps: Option<f64>,
    pub hwdec_current: Option<String>,
    pub audio_tracks: Vec<MpvTrackInfo>,
    pub subtitle_tracks: Vec<MpvTrackInfo>,
    pub active_audio_id: Option<i64>,
    pub active_subtitle_id: Option<i64>,
    pub eof_reached: bool,
    pub error: Option<String>,
    pub install_hint: Option<String>,
}

impl Default for MpvPlaybackState {
    fn default() -> Self {
        Self {
            status: "idle".into(),
            title: String::new(),
            video_ready: false,
            time_pos: 0.0,
            duration: 0.0,
            paused: false,
            buffering: false,
            cache_percent: None,
            volume: 100,
            muted: false,
            speed: 1.0,
            sub_delay: 0.0,
            audio_delay: 0.0,
            sub_scale: 1.0,
            sub_pos: 100,
            video_codec: None,
            audio_codec: None,
            video_width: None,
            video_height: None,
            video_fps: None,
            hwdec_current: None,
            audio_tracks: Vec::new(),
            subtitle_tracks: Vec::new(),
            active_audio_id: None,
            active_subtitle_id: None,
            eof_reached: false,
            error: None,
            install_hint: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MpvActionResult {
    pub ok: bool,
    pub error: Option<String>,
    pub install_hint: Option<String>,
    pub state: Option<MpvPlaybackState>,
}

struct HandlePtr(*mut MpvHandle);
unsafe impl Send for HandlePtr {}
unsafe impl Sync for HandlePtr {}

struct RenderCtxPtr(*mut MpvRenderContext);
unsafe impl Send for RenderCtxPtr {}
unsafe impl Sync for RenderCtxPtr {}

pub struct EmbeddedMpvPlayer {
    lib: Option<Arc<LibMpv>>,
    load_error: Option<String>,
    gl_error: Mutex<Option<String>>,
    win32_hwnd: Mutex<Option<isize>>,
    handle: Mutex<Option<HandlePtr>>,
    render_ctx: Mutex<Option<RenderCtxPtr>>,
    state: Arc<Mutex<MpvPlaybackState>>,
    pending_subtitles: Arc<Mutex<Vec<MpvExternalSubtitle>>>,
    subtitles_attached: Arc<AtomicBool>,
    playback_generation: Arc<AtomicU64>,
    active_playback: Arc<AtomicBool>,
    shutting_down: Arc<AtomicBool>,
    event_thread_started: AtomicBool,
    event_thread: Mutex<Option<JoinHandle<()>>>,
    on_event: Mutex<Option<PlayerEventCallback>>,
    on_redraw: Mutex<Option<RedrawCallback>>,
}

impl EmbeddedMpvPlayer {
    pub fn new() -> Arc<Self> {
        let (lib, load_error) = match LibMpv::load() {
            Ok(loaded) => (Some(Arc::new(loaded)), None),
            Err(err) => (None, Some(err)),
        };

        Arc::new(Self {
            lib,
            load_error,
            gl_error: Mutex::new(None),
            win32_hwnd: Mutex::new(None),
            handle: Mutex::new(None),
            render_ctx: Mutex::new(None),
            state: Arc::new(Mutex::new(MpvPlaybackState::default())),
            pending_subtitles: Arc::new(Mutex::new(Vec::new())),
            subtitles_attached: Arc::new(AtomicBool::new(false)),
            playback_generation: Arc::new(AtomicU64::new(0)),
            active_playback: Arc::new(AtomicBool::new(false)),
            shutting_down: Arc::new(AtomicBool::new(false)),
            event_thread_started: AtomicBool::new(false),
            event_thread: Mutex::new(None),
            on_event: Mutex::new(None),
            on_redraw: Mutex::new(None),
        })
    }

    pub fn set_event_callback(&self, cb: PlayerEventCallback) {
        if let Ok(mut guard) = self.on_event.lock() {
            *guard = Some(cb);
        }
    }

    pub fn set_redraw_callback(&self, cb: RedrawCallback) {
        if let Ok(mut guard) = self.on_redraw.lock() {
            *guard = Some(cb);
        }
    }

    #[allow(dead_code)]
    pub fn set_win32_hwnd(&self, hwnd: isize) {
        if let Ok(mut guard) = self.win32_hwnd.lock() {
            *guard = Some(hwnd);
        }
    }

    #[allow(dead_code)]
    pub fn report_gl_error(&self, err: String) {
        if let Ok(mut guard) = self.gl_error.lock() {
            *guard = Some(err);
        }
    }

    #[allow(dead_code)]
    pub fn has_active_playback(&self) -> bool {
        self.active_playback.load(Ordering::Acquire)
    }

    pub fn check_info(&self) -> MpvBinaryInfo {
        MpvBinaryInfo {
            available: self.lib.is_some(),
            binary_path: self.lib.as_ref().map(|l| l.loaded_path.clone()),
            platform: std::env::consts::OS.to_string(),
            install_hint: libmpv_install_hint(),
            engine: "libmpv-embedded".to_string(),
        }
    }

    pub fn get_state(&self) -> MpvPlaybackState {
        self.state.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// Initializes the in-process libmpv instance once (idle=yes, vo=libmpv on Linux, vo=gpu on Windows).
    /// NEVER spawns any external window.
    pub fn ensure_initialized(self: &Arc<Self>, win32_hwnd: Option<isize>) -> Result<(), String> {
        let lib = self.lib.as_ref().ok_or_else(|| {
            self.load_error
                .clone()
                .unwrap_or_else(|| "libmpv introuvable sur ce système.".into())
        })?;

        if let Some(hwnd) = win32_hwnd {
            self.set_win32_hwnd(hwnd);
        }
        let effective_hwnd = win32_hwnd.or_else(|| self.win32_hwnd.lock().ok().and_then(|g| *g));

        let mut h_guard = self.handle.lock().map_err(|_| "Verrou libmpv corrompu")?;
        if h_guard.is_some() {
            return Ok(());
        }

        let raw = lib.create()?;

        // Core embedded single-window configuration (hardware decoding + full codecs, zero external window)
        let _ = effective_hwnd;
        lib.set_option_string(raw, "vo", "libmpv")?;
        let _ = lib.set_option_string(raw, "video-timing-offset", "0");

        let _ = lib.set_option_string(raw, "idle", "yes");
        let _ = lib.set_option_string(raw, "keep-open", "no");
        let _ = lib.set_option_string(raw, "hwdec", "auto-safe");
        let _ = lib.set_option_string(raw, "alang", "fre,fra,fr,eng,en");
        let _ = lib.set_option_string(raw, "slang", "fre,fra,fr,eng,en");
        let _ = lib.set_option_string(raw, "tone-mapping", "bt.2446a");
        let _ = lib.set_option_string(raw, "hdr-compute-peak", "yes");
        let _ = lib.set_option_string(raw, "osc", "no");
        let _ = lib.set_option_string(raw, "osd-level", "0");
        let _ = lib.set_option_string(raw, "input-default-bindings", "no");
        let _ = lib.set_option_string(raw, "input-vo-keyboard", "no");
        let _ = lib.set_option_string(raw, "cache", "yes");
        let _ = lib.set_option_string(raw, "demuxer-max-bytes", "256M");
        let _ = lib.set_option_string(raw, "demuxer-max-back-bytes", "64M");
        let _ = lib.set_option_string(raw, "demuxer-readahead-secs", "30");
        let _ = lib.set_option_string(raw, "network-timeout", "30");
        let _ = lib.set_option_string(
            raw,
            "stream-lavf-o",
            "reconnect=1,reconnect_streamed=1,reconnect_delay_max=5,reconnect_on_network_error=1",
        );
        let _ = lib.set_option_string(raw, "user-agent", BROWSER_USER_AGENT);
        let _ = lib.set_option_string(raw, "audio-channels", "auto-safe");
        let _ = lib.set_option_string(raw, "sub-auto", "no");
        let _ = lib.set_option_string(raw, "sub-font-size", "44");

        lib.initialize(raw)?;

        // Observe playback properties for the React HUD.
        // aid/sid use MPV_FORMAT_STRING so "no" (subtitles disabled) is received cleanly.
        lib.observe_property(raw, 1, "time-pos", MPV_FORMAT_DOUBLE);
        lib.observe_property(raw, 2, "duration", MPV_FORMAT_DOUBLE);
        lib.observe_property(raw, 3, "pause", MPV_FORMAT_FLAG);
        lib.observe_property(raw, 4, "volume", MPV_FORMAT_DOUBLE);
        lib.observe_property(raw, 5, "mute", MPV_FORMAT_FLAG);
        lib.observe_property(raw, 6, "track-list/count", MPV_FORMAT_INT64);
        lib.observe_property(raw, 7, "aid", MPV_FORMAT_STRING);
        lib.observe_property(raw, 8, "sid", MPV_FORMAT_STRING);
        lib.observe_property(raw, 9, "eof-reached", MPV_FORMAT_FLAG);
        lib.observe_property(raw, 10, "paused-for-cache", MPV_FORMAT_FLAG);
        lib.observe_property(raw, 11, "cache-buffering-state", MPV_FORMAT_INT64);
        lib.observe_property(raw, 12, "core-idle", MPV_FORMAT_FLAG);
        lib.observe_property(raw, 13, "video-params/w", MPV_FORMAT_INT64);
        lib.observe_property(raw, 14, "speed", MPV_FORMAT_DOUBLE);
        lib.observe_property(raw, 15, "sub-delay", MPV_FORMAT_DOUBLE);
        lib.observe_property(raw, 16, "sub-scale", MPV_FORMAT_DOUBLE);

        *h_guard = Some(HandlePtr(raw));
        drop(h_guard);

        self.spawn_event_loop();
        Ok(())
    }

    /// Initializes the OpenGL render context on the active GL thread (GTK GLArea realize).
    #[allow(dead_code)]
    pub unsafe fn init_opengl_context(
        self: &Arc<Self>,
        get_proc_address: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
        update_cb: MpvRenderUpdateFn,
        wl_display: *mut c_void,
        x11_display: *mut c_void,
    ) -> Result<(), String> {
        self.ensure_initialized(None)?;
        let lib = self.lib.as_ref().ok_or("libmpv non chargé")?;
        let raw_handle = self
            .handle
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|p| p.0))
            .ok_or("Handle libmpv non initialisé")?;

        let mut r_guard = self.render_ctx.lock().map_err(|_| "Verrou render_ctx")?;
        if let Some(old) = r_guard.take() {
            lib.free_render_context(old.0);
        }

        let ctx = lib.create_opengl_render_context(
            raw_handle,
            get_proc_address,
            wl_display,
            x11_display,
        )?;
        lib.set_render_update_callback(ctx, Some(update_cb), std::ptr::null_mut());
        *r_guard = Some(RenderCtxPtr(ctx));
        if let Ok(mut err_guard) = self.gl_error.lock() {
            *err_guard = None;
        }
        Ok(())
    }

    /// Renders the current libmpv frame directly into the bound OpenGL FBO inside GtkGLArea.
    #[allow(dead_code)]
    pub unsafe fn render_opengl(
        &self,
        fbo: c_int,
        width: c_int,
        height: c_int,
        skip_rendering: bool,
    ) {
        let Some(lib) = self.lib.as_ref() else {
            return;
        };
        if let Ok(guard) = self.render_ctx.lock() {
            if let Some(ptr) = guard.as_ref() {
                lib.render_opengl_fbo(ptr.0, fbo, width, height, skip_rendering);
            }
        }
    }

    /// Frees the libmpv OpenGL render context.
    ///
    /// # Safety
    /// MUST only be called while the OpenGL context that created `render_ctx` is current
    /// (i.e. inside Slint's `RenderingTeardown` or when replacing a context during `RenderingSetup`).
    pub unsafe fn destroy_opengl_context(&self) {
        let Some(lib) = self.lib.as_ref() else {
            return;
        };
        if let Ok(mut guard) = self.render_ctx.lock() {
            if let Some(ptr) = guard.take() {
                lib.free_render_context(ptr.0);
            }
        }
    }

    fn emit_state_now(&self) {
        let snapshot = self.get_state();
        if let Ok(guard) = self.on_event.lock() {
            if let Some(cb) = guard.as_ref() {
                cb(PlayerEvent::State(snapshot));
            }
        }
    }

    fn emit_closed_now(&self) {
        let snapshot = self.get_state();
        if let Ok(guard) = self.on_event.lock() {
            if let Some(cb) = guard.as_ref() {
                cb(PlayerEvent::Closed(snapshot));
            }
        }
    }

    fn spawn_event_loop(self: &Arc<Self>) {
        if self.event_thread_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let player = Arc::clone(self);
        let join_handle = std::thread::spawn(move || {
            let mut last_time_emit = Instant::now();
            loop {
                if player.shutting_down.load(Ordering::Acquire) {
                    break;
                }
                let Some(lib) = player.lib.as_ref() else {
                    break;
                };
                let raw_handle = player
                    .handle
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|p| p.0));
                let Some(handle) = raw_handle else {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                };

                let ev_ptr = lib.wait_event(handle, 0.2);
                if ev_ptr.is_null() {
                    continue;
                }
                let ev = unsafe { &*ev_ptr };
                if ev.event_id == MPV_EVENT_NONE {
                    continue;
                }
                if ev.event_id == MPV_EVENT_SHUTDOWN {
                    break;
                }

                let mut should_emit = false;
                let mut should_emit_closed = false;
                let mut attach_subs = false;

                match ev.event_id {
                    MPV_EVENT_START_FILE => {
                        player.active_playback.store(true, Ordering::Release);
                        if let Ok(mut s) = player.state.lock() {
                            s.video_ready = false;
                            s.buffering = true;
                            s.eof_reached = false;
                            s.duration = 0.0;
                            s.error = None;
                            s.audio_tracks.clear();
                            s.subtitle_tracks.clear();
                            s.active_audio_id = None;
                            s.active_subtitle_id = None;
                            s.status = "starting".into();
                        }
                        should_emit = true;
                    }
                    MPV_EVENT_FILE_LOADED => {
                        let (audio_tracks, subtitle_tracks, aid, sid) =
                            read_track_list(lib, handle);
                        let v_codec = lib.get_property_string(handle, "video-codec");
                        let a_codec = lib.get_property_string(handle, "audio-codec-name");
                        let v_w = lib
                            .get_property_string(handle, "video-params/w")
                            .and_then(|v| v.parse::<i64>().ok());
                        let v_h = lib
                            .get_property_string(handle, "video-params/h")
                            .and_then(|v| v.parse::<i64>().ok());
                        let v_fps = lib
                            .get_property_string(handle, "container-fps")
                            .and_then(|v| v.parse::<f64>().ok());
                        let hw = lib.get_property_string(handle, "hwdec-current");
                        tracing::info!(
                            target: "watchr::player",
                            codec = ?v_codec,
                            width = ?v_w,
                            height = ?v_h,
                            hwdec = ?hw,
                            audio_tracks = audio_tracks.len(),
                            subtitle_tracks = subtitle_tracks.len(),
                            "Fichier chargé dans libmpv"
                        );
                        if let Ok(mut s) = player.state.lock() {
                            s.video_ready = true;
                            s.buffering = false;
                            s.audio_tracks = audio_tracks;
                            s.subtitle_tracks = subtitle_tracks;
                            s.active_audio_id = aid;
                            s.active_subtitle_id = sid;
                            s.video_codec = v_codec;
                            s.audio_codec = a_codec;
                            s.video_width = v_w;
                            s.video_height = v_h;
                            s.video_fps = v_fps;
                            s.hwdec_current = hw;
                            s.status = compute_status(&s);
                        }
                        attach_subs = true;
                        should_emit = true;
                    }
                    MPV_EVENT_PLAYBACK_RESTART | MPV_EVENT_VIDEO_RECONFIG => {
                        let v_w = lib
                            .get_property_string(handle, "video-params/w")
                            .and_then(|v| v.parse::<i64>().ok());
                        let v_h = lib
                            .get_property_string(handle, "video-params/h")
                            .and_then(|v| v.parse::<i64>().ok());
                        let hw = lib.get_property_string(handle, "hwdec-current");
                        if let Ok(mut s) = player.state.lock() {
                            if v_w.is_some() {
                                s.video_width = v_w;
                            }
                            if v_h.is_some() {
                                s.video_height = v_h;
                            }
                            if hw.is_some() {
                                s.hwdec_current = hw;
                            }
                            if !s.video_ready && player.active_playback.load(Ordering::Acquire) {
                                s.video_ready = true;
                                s.buffering = false;
                                s.status = compute_status(&s);
                                should_emit = true;
                            }
                        }
                    }
                    MPV_EVENT_END_FILE => {
                        let mut reason = MPV_END_FILE_REASON_EOF;
                        let mut err_code = 0;
                        if !ev.data.is_null() {
                            let eef = unsafe { &*(ev.data as *const MpvEventEndFile) };
                            reason = eef.reason;
                            err_code = eef.error;
                        }
                        // Ignore STOP events triggered when user clicks stop or switches source
                        if reason != MPV_END_FILE_REASON_STOP {
                            if let Ok(mut s) = player.state.lock() {
                                s.buffering = false;
                                if reason == MPV_END_FILE_REASON_EOF
                                    && player.active_playback.load(Ordering::Acquire)
                                {
                                    s.eof_reached = true;
                                    s.status = "ended".into();
                                    should_emit_closed = true;
                                    should_emit = true;
                                } else if reason == MPV_END_FILE_REASON_ERROR {
                                    player.active_playback.store(false, Ordering::Release);
                                    let detail = lib.error_string(err_code);
                                    tracing::error!(
                                        target: "watchr::player",
                                        code = err_code,
                                        detail = %detail,
                                        "Fin de lecture sur erreur libmpv"
                                    );
                                    s.error = Some(format!(
                                        "Erreur de lecture libmpv ({detail}) — le flux est peut-être expiré ou refusé. Essayez une autre source."
                                    ));
                                    s.status = "error".into();
                                    should_emit = true;
                                }
                            }
                        }
                    }
                    MPV_EVENT_PROPERTY_CHANGE if !ev.data.is_null() => {
                        let prop = unsafe { &*(ev.data as *const MpvEventProperty) };
                        if !prop.name.is_null() {
                            let name = unsafe { CStr::from_ptr(prop.name).to_string_lossy() };
                            match name.as_ref() {
                                    "time-pos"
                                        if prop.format == MPV_FORMAT_DOUBLE
                                            && !prop.data.is_null() =>
                                    {
                                        let val = unsafe { *(prop.data as *const f64) };
                                        if val.is_finite() {
                                            if let Ok(mut s) = player.state.lock() {
                                                s.time_pos = val.max(0.0);
                                                if val > 0.05
                                                    && !s.video_ready
                                                    && player.active_playback.load(Ordering::Acquire)
                                                {
                                                    s.video_ready = true;
                                                    s.buffering = false;
                                                    s.status = compute_status(&s);
                                                    should_emit = true;
                                                }
                                            }
                                            if last_time_emit.elapsed()
                                                >= Duration::from_millis(250)
                                            {
                                                last_time_emit = Instant::now();
                                                should_emit = true;
                                            }
                                        }
                                    }
                                    "duration"
                                        if prop.format == MPV_FORMAT_DOUBLE
                                            && !prop.data.is_null() =>
                                    {
                                        let val = unsafe { *(prop.data as *const f64) };
                                        if val.is_finite() && val > 0.0 {
                                            if let Ok(mut s) = player.state.lock() {
                                                s.duration = val;
                                            }
                                            should_emit = true;
                                        }
                                    }
                                    "pause"
                                        if prop.format == MPV_FORMAT_FLAG
                                            && !prop.data.is_null() =>
                                    {
                                        let val = unsafe { *(prop.data as *const c_int) } != 0;
                                        if let Ok(mut s) = player.state.lock() {
                                            s.paused = val;
                                            s.status = compute_status(&s);
                                        }
                                        should_emit = true;
                                    }
                                    "volume"
                                        if prop.format == MPV_FORMAT_DOUBLE
                                            && !prop.data.is_null() =>
                                    {
                                        let val = unsafe { *(prop.data as *const f64) };
                                        if val.is_finite() {
                                            if let Ok(mut s) = player.state.lock() {
                                                s.volume = val.round().clamp(0.0, 130.0) as i64;
                                            }
                                            should_emit = true;
                                        }
                                    }
                                    "mute"
                                        if prop.format == MPV_FORMAT_FLAG
                                            && !prop.data.is_null() =>
                                    {
                                        let val = unsafe { *(prop.data as *const c_int) } != 0;
                                        if let Ok(mut s) = player.state.lock() {
                                            s.muted = val;
                                        }
                                        should_emit = true;
                                    }
                                    "track-list/count" => {
                                        let (audio_tracks, subtitle_tracks, aid, sid) =
                                            read_track_list(lib, handle);
                                        if let Ok(mut s) = player.state.lock() {
                                            s.audio_tracks = audio_tracks;
                                            s.subtitle_tracks = subtitle_tracks;
                                            s.active_audio_id = aid;
                                            s.active_subtitle_id = sid;
                                        }
                                        should_emit = true;
                                    }
                                    "aid" => {
                                        let parsed_id = parse_observed_track_id(prop);
                                        if let Ok(mut s) = player.state.lock() {
                                            s.active_audio_id = parsed_id;
                                            for t in &mut s.audio_tracks {
                                                t.selected = parsed_id == Some(t.id);
                                            }
                                        }
                                        should_emit = true;
                                    }
                                    "sid" => {
                                        let parsed_id = parse_observed_track_id(prop);
                                        if let Ok(mut s) = player.state.lock() {
                                            s.active_subtitle_id = parsed_id;
                                            for t in &mut s.subtitle_tracks {
                                                t.selected = parsed_id == Some(t.id);
                                            }
                                        }
                                        should_emit = true;
                                    }
                                    "eof-reached"
                                        if prop.format == MPV_FORMAT_FLAG
                                            && !prop.data.is_null() =>
                                    {
                                        let val = unsafe { *(prop.data as *const c_int) } != 0;
                                        if let Ok(mut s) = player.state.lock() {
                                            if player.active_playback.load(Ordering::Acquire) {
                                                s.eof_reached = val;
                                                s.status = compute_status(&s);
                                            }
                                        }
                                        should_emit = true;
                                    }
                                    "paused-for-cache"
                                        if prop.format == MPV_FORMAT_FLAG
                                            && !prop.data.is_null() =>
                                    {
                                        let val = unsafe { *(prop.data as *const c_int) } != 0;
                                        if let Ok(mut s) = player.state.lock() {
                                            s.buffering = val;
                                            s.status = compute_status(&s);
                                        }
                                        should_emit = true;
                                    }
                                    "cache-buffering-state" => {
                                        let pct = if prop.format == MPV_FORMAT_INT64
                                            && !prop.data.is_null()
                                        {
                                            Some(unsafe { *(prop.data as *const i64) })
                                        } else {
                                            None
                                        };
                                        if let Ok(mut s) = player.state.lock() {
                                            s.cache_percent = pct;
                                        }
                                        should_emit = true;
                                    }
                                    "core-idle"
                                        if prop.format == MPV_FORMAT_FLAG
                                            && !prop.data.is_null() =>
                                    {
                                        let is_idle = unsafe { *(prop.data as *const c_int) } != 0;
                                        if !is_idle
                                            && player.active_playback.load(Ordering::Acquire)
                                        {
                                            if let Ok(mut s) = player.state.lock() {
                                                if !s.video_ready {
                                                    s.video_ready = true;
                                                    s.buffering = false;
                                                    s.status = compute_status(&s);
                                                    should_emit = true;
                                                }
                                            }
                                        }
                                    }
                                    "video-params/w"
                                        if prop.format == MPV_FORMAT_INT64
                                            && !prop.data.is_null() =>
                                    {
                                        let w = unsafe { *(prop.data as *const i64) };
                                        if w > 0 && player.active_playback.load(Ordering::Acquire) {
                                            if let Ok(mut s) = player.state.lock() {
                                                if !s.video_ready {
                                                    s.video_ready = true;
                                                    s.buffering = false;
                                                    s.status = compute_status(&s);
                                                    should_emit = true;
                                                }
                                            }
                                        }
                                    }
                                    "speed"
                                        if prop.format == MPV_FORMAT_DOUBLE
                                            && !prop.data.is_null() =>
                                    {
                                        let val = unsafe { *(prop.data as *const f64) };
                                        if val.is_finite() && val > 0.0 {
                                            if let Ok(mut s) = player.state.lock() {
                                                s.speed = (val * 100.0).round() / 100.0;
                                            }
                                            should_emit = true;
                                        }
                                    }
                                    "sub-delay"
                                        if prop.format == MPV_FORMAT_DOUBLE
                                            && !prop.data.is_null() =>
                                    {
                                        let val = unsafe { *(prop.data as *const f64) };
                                        if val.is_finite() {
                                            if let Ok(mut s) = player.state.lock() {
                                                s.sub_delay = (val * 100.0).round() / 100.0;
                                            }
                                            should_emit = true;
                                        }
                                    }
                                    "sub-scale"
                                        if prop.format == MPV_FORMAT_DOUBLE
                                            && !prop.data.is_null() =>
                                    {
                                        let val = unsafe { *(prop.data as *const f64) };
                                        if val.is_finite() {
                                            if let Ok(mut s) = player.state.lock() {
                                                s.sub_scale =
                                                    (clamp_sub_scale(val) * 100.0).round() / 100.0;
                                            }
                                            should_emit = true;
                                        }
                                    }
                                    _ => {}
                                }
                        }
                    }
                    _ => {}
                }

                // Attach queued external subtitles asynchronously after FILE_LOADED so slow URLs never stall events
                if attach_subs && !player.subtitles_attached.swap(true, Ordering::AcqRel) {
                    let queued = player
                        .pending_subtitles
                        .lock()
                        .map(|g| g.clone())
                        .unwrap_or_default();
                    for sub in queued.iter().take(6) {
                        let label = format_subtitle_label(sub.lang.as_deref(), sub.title.as_deref());
                        let lang = sub
                            .lang
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        if let Some(l) = lang {
                            let _ = lib.command_async(
                                handle,
                                0,
                                &["sub-add", &sub.url, "auto", &label, l],
                            );
                        } else {
                            let _ = lib.command_async(
                                handle,
                                0,
                                &["sub-add", &sub.url, "auto", &label],
                            );
                        }
                    }
                }

                if should_emit {
                    player.emit_state_now();
                }
                if should_emit_closed {
                    player.emit_closed_now();
                }
            }
        });

        if let Ok(mut guard) = self.event_thread.lock() {
            *guard = Some(join_handle);
        }
    }

    pub fn open(self: &Arc<Self>, req: MpvOpenRequest, api_base: &str) -> MpvActionResult {
        let safe_url = match validate_stream_url(&req.url, api_base) {
            Ok(u) => u,
            Err(e) => {
                return MpvActionResult {
                    ok: false,
                    error: Some(e),
                    install_hint: None,
                    state: None,
                };
            }
        };

        // Manual-only external player launch (explicit user click on "Lecteur externe")
        if req.external_window.unwrap_or(false) {
            let _ = self.stop();
            return spawn_external_player(&safe_url, &req, api_base);
        }

        // Surface any earlier Linux OpenGL initialization failure instead of playing blind audio
        if let Ok(gl_err_guard) = self.gl_error.lock() {
            if let Some(ref gl_err) = *gl_err_guard {
                let err = gl_err.clone();
                if let Ok(mut s) = self.state.lock() {
                    *s = MpvPlaybackState {
                        status: "error".into(),
                        title: req.title.clone(),
                        error: Some(err.clone()),
                        ..Default::default()
                    };
                }
                self.emit_state_now();
                return MpvActionResult {
                    ok: false,
                    error: Some(err),
                    install_hint: None,
                    state: Some(self.get_state()),
                };
            }
        }

        if let Err(err) = self.ensure_initialized(None) {
            let hint = libmpv_install_hint();
            if let Ok(mut s) = self.state.lock() {
                *s = MpvPlaybackState {
                    status: "error".into(),
                    title: req.title.clone(),
                    error: Some(err.clone()),
                    install_hint: Some(hint.clone()),
                    ..Default::default()
                };
            }
            self.emit_state_now();
            return MpvActionResult {
                ok: false,
                error: Some(err),
                install_hint: Some(hint),
                state: Some(self.get_state()),
            };
        }

        let Some(lib) = self.lib.as_ref() else {
            return MpvActionResult {
                ok: false,
                error: Some("libmpv non disponible.".into()),
                install_hint: Some(libmpv_install_hint()),
                state: None,
            };
        };

        let raw_handle = self
            .handle
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|p| p.0));
        let Some(handle) = raw_handle else {
            return MpvActionResult {
                ok: false,
                error: Some("Instance libmpv non initialisée.".into()),
                install_hint: None,
                state: None,
            };
        };

        // Reset custom headers cleanly using mpv change-list (never comma-joins header values)
        let _ = lib.set_property_string(handle, "user-agent", BROWSER_USER_AGENT);
        let _ = lib.set_property_string(handle, "referrer", "");
        let alang = req.alang.as_deref().unwrap_or("fre,fra,fr,eng,en");
        let subs_disabled = is_subtitles_disabled(req.slang.as_deref());
        let slang = if subs_disabled {
            ""
        } else {
            req.slang.as_deref().unwrap_or("fre,fra,fr,eng,en")
        };
        let hwdec = req.hwdec.as_deref().unwrap_or("auto-safe");
        let sub_scale = clamp_sub_scale(req.sub_scale.unwrap_or(1.0));
        let sub_scale_str = format!("{sub_scale:.2}");
        let _ = lib.set_property_string(handle, "alang", alang);
        let _ = lib.set_property_string(handle, "slang", slang);
        let _ = lib.set_property_string(handle, "sid", if subs_disabled { "no" } else { "auto" });
        let _ = lib.set_property_string(handle, "sub-scale", &sub_scale_str);
        let _ = lib.set_property_string(handle, "hwdec", hwdec);
        let _ = lib.set_property_string(
            handle,
            "tone-mapping",
            if req.tone_mapping.unwrap_or(true) {
                "bt.2446a"
            } else {
                "clip"
            },
        );
        let _ = lib.set_property_string(handle, "speed", "1.0");
        let _ = lib.set_property_string(handle, "sub-delay", "0");
        let _ = lib.set_property_string(handle, "audio-delay", "0");
        if lib
            .command(handle, &["change-list", "http-header-fields", "clr", ""])
            .is_err()
        {
            let _ = lib.set_property_string(handle, "http-header-fields", "");
        }

        if let Some(headers) = &req.headers {
            for (k, v) in headers {
                let key = k.trim();
                let val = v.replace(['\r', '\n'], " ").trim().to_string();
                if key.is_empty() || val.is_empty() {
                    continue;
                }
                let lower = key.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "host" | "content-length" | "transfer-encoding" | "connection"
                ) {
                    continue;
                }
                if lower == "user-agent" {
                    let _ = lib.set_property_string(handle, "user-agent", &val);
                } else if lower == "referer" || lower == "referrer" {
                    let _ = lib.set_property_string(handle, "referrer", &val);
                } else {
                    let entry = format!("{key}: {val}");
                    let _ = lib.command(
                        handle,
                        &["change-list", "http-header-fields", "append", &entry],
                    );
                }
            }
        }

        // Queue external subtitles to attach asynchronously right after FILE_LOADED
        self.subtitles_attached.store(false, Ordering::Release);
        let mut subtitle_count = 0usize;
        if let Ok(mut pending) = self.pending_subtitles.lock() {
            pending.clear();
            if let Some(subs) = req.subtitles {
                for sub in subs {
                    if let Ok(valid_sub) = validate_stream_url(&sub.url, api_base) {
                        pending.push(MpvExternalSubtitle {
                            url: valid_sub,
                            title: sub.title,
                            lang: sub.lang,
                        });
                    }
                }
            }
            subtitle_count = pending.len();
        }

        let start_secs = req.start_time.unwrap_or(0.0);
        if start_secs.is_finite() && start_secs > 2.0 {
            let _ = lib.set_property_string(
                handle,
                "start",
                &format!("{}", start_secs.floor() as i64),
            );
        } else {
            let _ = lib.set_property_string(handle, "start", "none");
        }
        let _ = lib.set_property_string(handle, "pause", "no");

        self.playback_generation.fetch_add(1, Ordering::AcqRel);
        self.active_playback.store(true, Ordering::Release);

        if let Ok(mut s) = self.state.lock() {
            *s = MpvPlaybackState {
                status: "starting".into(),
                title: req.title.clone(),
                video_ready: false,
                time_pos: start_secs.max(0.0),
                duration: 0.0,
                buffering: true,
                volume: s.volume,
                muted: s.muted,
                sub_scale,
                ..Default::default()
            };
        }
        self.emit_state_now();

        let header_keys: Vec<String> = req
            .headers
            .as_ref()
            .map(|h| h.keys().cloned().collect())
            .unwrap_or_default();
        let host_label = Url::parse(&safe_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_else(|| "unknown".into());
        tracing::info!(
            target: "watchr::player",
            host = %host_label,
            start_secs,
            headers = ?header_keys,
            subtitles = subtitle_count,
            "Ouverture du flux dans libmpv"
        );

        if let Err(err) = lib.command(handle, &["loadfile", &safe_url, "replace"]) {
            self.active_playback.store(false, Ordering::Release);
            let safe_err = crate::core::store::scrub_secrets_from_text(&err, &safe_url);
            tracing::error!(
                target: "watchr::player",
                host = %host_label,
                error = %safe_err,
                "Commande loadfile refusée par libmpv"
            );
            if let Ok(mut s) = self.state.lock() {
                s.status = "error".into();
                s.buffering = false;
                s.error = Some(safe_err.clone());
            }
            self.emit_state_now();
            return MpvActionResult {
                ok: false,
                error: Some(safe_err),
                install_hint: None,
                state: Some(self.get_state()),
            };
        }

        MpvActionResult {
            ok: true,
            error: None,
            install_hint: None,
            state: Some(self.get_state()),
        }
    }

    fn with_handle<F>(&self, f: F) -> MpvActionResult
    where
        F: FnOnce(&LibMpv, *mut MpvHandle) -> Result<(), String>,
    {
        let Some(lib) = self.lib.as_ref() else {
            return MpvActionResult {
                ok: false,
                error: Some("libmpv non disponible.".into()),
                install_hint: Some(libmpv_install_hint()),
                state: None,
            };
        };
        let raw_handle = self
            .handle
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|p| p.0));
        let Some(handle) = raw_handle else {
            return MpvActionResult {
                ok: false,
                error: Some("Lecteur libmpv non initialisé.".into()),
                install_hint: None,
                state: None,
            };
        };
        match f(lib, handle) {
            Ok(()) => MpvActionResult {
                ok: true,
                error: None,
                install_hint: None,
                state: None,
            },
            Err(err) => MpvActionResult {
                ok: false,
                error: Some(err),
                install_hint: None,
                state: None,
            },
        }
    }

    pub fn toggle_pause(&self) -> MpvActionResult {
        self.with_handle(|lib, h| lib.command(h, &["cycle", "pause"]))
    }

    #[allow(dead_code)]
    pub fn set_paused(&self, paused: bool) -> MpvActionResult {
        self.with_handle(|lib, h| {
            lib.set_property_string(h, "pause", if paused { "yes" } else { "no" })
        })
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
        let target_mode = if mode == "relative" {
            "relative"
        } else {
            "absolute"
        };
        let secs_str = format!("{seconds:.2}");
        self.with_handle(|lib, h| lib.command(h, &["seek", &secs_str, target_mode]))
    }

    pub fn set_volume(&self, volume: f64) -> MpvActionResult {
        let clamped = volume.clamp(0.0, 130.0).round() as i64;
        let val = clamped.to_string();
        self.with_handle(|lib, h| lib.set_property_string(h, "volume", &val))
    }

    pub fn set_muted(&self, muted: bool) -> MpvActionResult {
        self.with_handle(|lib, h| {
            lib.set_property_string(h, "mute", if muted { "yes" } else { "no" })
        })
    }

    pub fn set_audio_track(&self, track_id: i64) -> MpvActionResult {
        let val = track_id.to_string();
        self.with_handle(|lib, h| lib.set_property_string(h, "aid", &val))
    }

    pub fn set_subtitle_track(&self, track_id: serde_json::Value) -> MpvActionResult {
        let val = match track_id {
            serde_json::Value::String(s) if s == "no" => "no".to_string(),
            serde_json::Value::Number(n) => n.to_string(),
            _ => "no".to_string(),
        };
        self.with_handle(|lib, h| lib.set_property_string(h, "sid", &val))
    }

    pub fn set_speed(&self, speed: f64) -> MpvActionResult {
        let clamped = if speed.is_finite() {
            speed.clamp(0.5, 2.0)
        } else {
            1.0
        };
        let val = format!("{clamped:.2}");
        let res = self.with_handle(|lib, h| lib.set_property_string(h, "speed", &val));
        if res.ok {
            if let Ok(mut s) = self.state.lock() {
                s.speed = clamped;
            }
            self.emit_state_now();
        }
        res
    }

    #[allow(dead_code)]
    pub fn set_sub_delay(&self, delay_secs: f64) -> MpvActionResult {
        let clamped = if delay_secs.is_finite() {
            delay_secs.clamp(-60.0, 60.0)
        } else {
            0.0
        };
        let val = format!("{clamped:.2}");
        let res = self.with_handle(|lib, h| lib.set_property_string(h, "sub-delay", &val));
        if res.ok {
            if let Ok(mut s) = self.state.lock() {
                s.sub_delay = clamped;
            }
            self.emit_state_now();
        }
        res
    }

    #[allow(dead_code)]
    pub fn set_audio_delay(&self, delay_secs: f64) -> MpvActionResult {
        let clamped = if delay_secs.is_finite() {
            delay_secs.clamp(-10.0, 10.0)
        } else {
            0.0
        };
        let val = format!("{clamped:.2}");
        let res = self.with_handle(|lib, h| lib.set_property_string(h, "audio-delay", &val));
        if res.ok {
            if let Ok(mut s) = self.state.lock() {
                s.audio_delay = clamped;
            }
            self.emit_state_now();
        }
        res
    }

    #[allow(dead_code)]
    pub fn set_sub_scale(&self, scale: f64) -> MpvActionResult {
        let clamped = clamp_sub_scale(scale);
        let val = format!("{clamped:.2}");
        let res = self.with_handle(|lib, h| lib.set_property_string(h, "sub-scale", &val));
        if res.ok {
            if let Ok(mut s) = self.state.lock() {
                s.sub_scale = clamped;
            }
            self.emit_state_now();
        }
        res
    }

    #[allow(dead_code)]
    pub fn set_sub_pos(&self, pos: i64) -> MpvActionResult {
        let clamped = pos.clamp(0, 100);
        let val = clamped.to_string();
        let res = self.with_handle(|lib, h| lib.set_property_string(h, "sub-pos", &val));
        if res.ok {
            if let Ok(mut s) = self.state.lock() {
                s.sub_pos = clamped;
            }
            self.emit_state_now();
        }
        res
    }

    #[allow(dead_code)]
    pub fn add_external_subtitle(
        &self,
        raw_url: &str,
        title: Option<&str>,
        lang: Option<&str>,
        select: bool,
        api_base: &str,
    ) -> MpvActionResult {
        let safe_url = match validate_stream_url(raw_url, api_base) {
            Ok(u) => u,
            Err(e) => {
                return MpvActionResult {
                    ok: false,
                    error: Some(e),
                    install_hint: None,
                    state: None,
                };
            }
        };
        let label = format_subtitle_label(lang, title);
        let flags = if select { "select" } else { "auto" };
        let clean_lang = lang.map(str::trim).filter(|s| !s.is_empty());
        let mut res = self.with_handle(|lib, h| {
            if let Some(l) = clean_lang {
                lib.command_async(h, 0, &["sub-add", &safe_url, flags, &label, l])
            } else {
                lib.command_async(h, 0, &["sub-add", &safe_url, flags, &label])
            }
        });
        if let Some(err) = res.error.take() {
            res.error = Some(crate::core::store::scrub_secrets_from_text(&err, &safe_url));
        }
        res
    }

    #[allow(dead_code)]
    pub fn open_m3u_playlist(
        &self,
        raw_url: &str,
        title: &str,
        api_base: &str,
    ) -> MpvActionResult {
        let safe_url = match validate_stream_url(raw_url, api_base) {
            Ok(u) => u,
            Err(e) => {
                return MpvActionResult {
                    ok: false,
                    error: Some(e),
                    install_hint: None,
                    state: None,
                };
            }
        };
        let _ = self.stop();
        let clean_title: String = title
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
            .take(60)
            .collect();
        let display_title = if clean_title.trim().is_empty() {
            "WatchR".to_string()
        } else {
            clean_title.trim().to_string()
        };
        let path = std::env::temp_dir().join("watchr-stream.m3u");
        let content = format!("#EXTM3U\n#EXTINF:-1,{display_title}\n{safe_url}\n");
        if let Err(err) = std::fs::write(&path, content) {
            return MpvActionResult {
                ok: false,
                error: Some(format!("Impossible d'écrire la playlist .m3u : {err}")),
                install_hint: None,
                state: None,
            };
        }

        let path_str = path.to_string_lossy().into_owned();
        let mut cmd = if cfg!(target_os = "windows") {
            let mut c = Command::new("cmd");
            c.args(["/C", "start", "", &path_str]);
            c
        } else if cfg!(target_os = "macos") {
            let mut c = Command::new("open");
            c.arg(&path);
            c
        } else {
            let mut c = Command::new("xdg-open");
            c.arg(&path);
            c
        };

        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        match cmd.spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                MpvActionResult {
                    ok: true,
                    error: None,
                    install_hint: None,
                    state: None,
                }
            }
            Err(err) => MpvActionResult {
                ok: false,
                error: Some(format!(
                    "Impossible d'ouvrir la playlist .m3u ({}) : {err}",
                    path.display()
                )),
                install_hint: None,
                state: None,
            },
        }
    }

    pub fn stop(&self) -> MpvActionResult {
        self.playback_generation.fetch_add(1, Ordering::AcqRel);
        self.active_playback.store(false, Ordering::Release);
        self.subtitles_attached.store(false, Ordering::Release);
        if let Ok(mut pending) = self.pending_subtitles.lock() {
            pending.clear();
        }
        let res = self.with_handle(|lib, h| lib.command(h, &["stop"]));
        if let Ok(mut s) = self.state.lock() {
            s.status = "idle".into();
            s.video_ready = false;
            s.buffering = false;
            s.eof_reached = false;
            s.time_pos = 0.0;
            s.duration = 0.0;
            s.cache_percent = None;
            s.error = None;
            s.audio_tracks.clear();
            s.subtitle_tracks.clear();
            s.active_audio_id = None;
            s.active_subtitle_id = None;
        }
        if let Ok(guard) = self.on_redraw.lock() {
            if let Some(cb) = guard.as_ref() {
                cb();
            }
        }
        self.emit_state_now();
        res
    }

    pub fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
        self.active_playback.store(false, Ordering::Release);

        // 1. Wake up mpv_wait_event so the event thread exits immediately
        if let Some(lib) = self.lib.as_ref() {
            if let Ok(guard) = self.handle.lock() {
                if let Some(ref h) = *guard {
                    lib.wakeup(h.0);
                }
            }
        }

        // 2. Join the event thread BEFORE destroying mpv_handle (eliminates UAF/SIGSEGV on exit)
        if let Ok(mut thread_guard) = self.event_thread.lock() {
            if let Some(join_handle) = thread_guard.take() {
                if join_handle.thread().id() != std::thread::current().id() {
                    let _ = join_handle.join();
                }
            }
        }

        // 3. Verify the GL render context was already freed inside RenderingTeardown.
        // Calling mpv_render_context_free outside an active GL context is UB; calling
        // mpv_terminate_destroy while a render context is still alive would deadlock.
        if let Some(lib) = self.lib.as_ref() {
            if let Ok(guard) = self.render_ctx.lock() {
                if let Some(ptr) = guard.as_ref() {
                    unsafe {
                        lib.set_render_update_callback(ptr.0, None, std::ptr::null_mut());
                    }
                    tracing::warn!(
                        target: "watchr::player",
                        "Contexte OpenGL libmpv encore actif hors RenderingTeardown ; libération différée pour éviter un UB"
                    );
                    return;
                }
            }
        }

        // 4. Finally destroy the mpv core handle
        if let Some(lib) = self.lib.as_ref() {
            if let Ok(mut guard) = self.handle.lock() {
                if let Some(h) = guard.take() {
                    lib.terminate_destroy(h.0);
                }
            }
        }
    }
}

fn parse_observed_track_id(prop: &MpvEventProperty) -> Option<i64> {
    if prop.data.is_null() {
        return None;
    }
    if prop.format == MPV_FORMAT_STRING {
        let str_ptr = unsafe { *(prop.data as *const *const c_char) };
        if str_ptr.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(str_ptr).to_string_lossy() };
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("no") || trimmed.is_empty() {
            return None;
        }
        return trimmed.parse::<i64>().ok();
    }
    if prop.format == MPV_FORMAT_INT64 {
        let id = unsafe { *(prop.data as *const i64) };
        return if id > 0 { Some(id) } else { None };
    }
    None
}

fn format_subtitle_label(lang: Option<&str>, title: Option<&str>) -> String {
    match (
        lang.map(str::trim).filter(|s| !s.is_empty()),
        title.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(l), Some(t)) => {
            if t.to_ascii_lowercase().contains(&l.to_ascii_lowercase()) {
                t.to_string()
            } else {
                format!("{} · {}", l.to_uppercase(), t)
            }
        }
        (_, Some(t)) => t.to_string(),
        (Some(l), _) => l.to_uppercase(),
        _ => "Externe".to_string(),
    }
}

fn compute_status(s: &MpvPlaybackState) -> String {
    if s.error.is_some() {
        return "error".into();
    }
    if s.eof_reached {
        return "ended".into();
    }
    if s.buffering {
        return "buffering".into();
    }
    if s.paused {
        return "paused".into();
    }
    if s.video_ready {
        return "playing".into();
    }
    "starting".into()
}

fn read_track_list(
    lib: &LibMpv,
    handle: *mut MpvHandle,
) -> (Vec<MpvTrackInfo>, Vec<MpvTrackInfo>, Option<i64>, Option<i64>) {
    let mut audio_tracks = Vec::new();
    let mut subtitle_tracks = Vec::new();
    let mut active_audio_id = None;
    let mut active_subtitle_id = None;

    let count = lib
        .get_property_string(handle, "track-list/count")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);

    for i in 0..count {
        let Some(track_type) = lib.get_property_string(handle, &format!("track-list/{i}/type"))
        else {
            continue;
        };
        if track_type != "audio" && track_type != "sub" {
            continue;
        }
        let Some(id) = lib
            .get_property_string(handle, &format!("track-list/{i}/id"))
            .and_then(|s| s.parse::<i64>().ok())
        else {
            continue;
        };
        let title = lib
            .get_property_string(handle, &format!("track-list/{i}/title"))
            .filter(|v| !v.trim().is_empty());
        let lang = lib
            .get_property_string(handle, &format!("track-list/{i}/lang"))
            .filter(|v| !v.trim().is_empty());
        let codec = lib
            .get_property_string(handle, &format!("track-list/{i}/codec"))
            .filter(|v| !v.trim().is_empty())
            .map(|c| c.to_uppercase());
        let channels = lib
            .get_property_string(handle, &format!("track-list/{i}/demux-channels"))
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                lib.get_property_string(handle, &format!("track-list/{i}/demux-channel-count"))
                    .and_then(|s| s.parse::<i64>().ok())
                    .map(|n| {
                        if n == 2 {
                            "Stereo".to_string()
                        } else {
                            format!("{n}ch")
                        }
                    })
            });
        let selected = lib
            .get_property_string(handle, &format!("track-list/{i}/selected"))
            .as_deref()
            == Some("yes");
        let external = lib
            .get_property_string(handle, &format!("track-list/{i}/external"))
            .as_deref()
            == Some("yes");
        let default_track = lib
            .get_property_string(handle, &format!("track-list/{i}/default"))
            .as_deref()
            == Some("yes");
        let forced = lib
            .get_property_string(handle, &format!("track-list/{i}/forced"))
            .as_deref()
            == Some("yes");

        if selected {
            if track_type == "audio" {
                active_audio_id = Some(id);
            } else {
                active_subtitle_id = Some(id);
            }
        }

        let info = MpvTrackInfo {
            id,
            track_type: track_type.clone(),
            title,
            lang,
            codec,
            channels,
            selected,
            external,
            default_track,
            forced,
        };
        if track_type == "audio" {
            audio_tracks.push(info);
        } else {
            subtitle_tracks.push(info);
        }
    }

    (
        audio_tracks,
        subtitle_tracks,
        active_audio_id,
        active_subtitle_id,
    )
}

fn validate_stream_url(raw: &str, api_base: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL de flux vidéo vide.".into());
    }
    let resolved = if trimmed.starts_with('/') && !api_base.is_empty() {
        format!("{}{}", api_base.trim_end_matches('/'), trimmed)
    } else {
        trimmed.to_string()
    };
    let parsed = Url::parse(&resolved).map_err(|_| "URL de flux vidéo invalide.".to_string())?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(format!("Protocole refusé : {}", parsed.scheme()));
    }
    Ok(parsed.to_string())
}

fn spawn_external_player(url: &str, req: &MpvOpenRequest, api_base: &str) -> MpvActionResult {
    let clean_title = req.title.replace(['\r', '\n'], " ");
    let mut cmd = Command::new(if cfg!(target_os = "windows") {
        "mpv.exe"
    } else {
        "mpv"
    });
    cmd.arg("--force-window=immediate")
        .arg(format!("--force-media-title={clean_title}"))
        .arg(format!("--title=WatchR — {clean_title}"));

    if let Some(secs) = req.start_time {
        if secs.is_finite() && secs > 2.0 {
            cmd.arg(format!("--start={}", secs.floor() as i64));
        }
    }

    if let Some(headers) = &req.headers {
        for (k, v) in headers {
            let key = k.trim();
            let val = v.replace(['\r', '\n'], " ").trim().to_string();
            if key.is_empty() || val.is_empty() {
                continue;
            }
            let lower = key.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "host" | "content-length" | "transfer-encoding" | "connection"
            ) {
                continue;
            }
            if lower == "user-agent" {
                cmd.arg(format!("--user-agent={val}"));
            } else if lower == "referer" || lower == "referrer" {
                cmd.arg(format!("--referrer={val}"));
            } else {
                cmd.arg(format!("--http-header-fields-add={key}: {val}"));
            }
        }
    }

    if let Some(subs) = &req.subtitles {
        for sub in subs.iter().take(4) {
            if let Ok(valid_sub) = validate_stream_url(&sub.url, api_base) {
                cmd.arg(format!("--sub-file={valid_sub}"));
            }
        }
    }

    if is_subtitles_disabled(req.slang.as_deref()) {
        cmd.arg("--sid=no");
    }
    if let Some(scale) = req.sub_scale {
        cmd.arg(format!("--sub-scale={:.2}", clamp_sub_scale(scale)));
    }

    cmd.arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    match cmd.spawn() {
        Ok(mut child) => {
            // Reap the external process in a detached thread to avoid zombie (<defunct>) processes on Linux
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            MpvActionResult {
                ok: true,
                error: None,
                install_hint: None,
                state: None,
            }
        }
        Err(err) => MpvActionResult {
            ok: false,
            error: Some(format!("Impossible de lancer mpv externe : {err}")),
            install_hint: Some(libmpv_install_hint()),
            state: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_sub_scale_handles_bounds_and_non_finite() {
        assert_eq!(clamp_sub_scale(0.1), SUB_SCALE_MIN);
        assert_eq!(clamp_sub_scale(1.35), 1.35);
        assert_eq!(clamp_sub_scale(4.0), SUB_SCALE_MAX);
        assert_eq!(clamp_sub_scale(f64::NAN), 1.0);
        assert_eq!(clamp_sub_scale(f64::INFINITY), 1.0);
    }

    #[test]
    fn is_subtitles_disabled_recognizes_off_no_and_empty() {
        assert!(is_subtitles_disabled(Some("off")));
        assert!(is_subtitles_disabled(Some(" OFF ")));
        assert!(is_subtitles_disabled(Some("no")));
        assert!(is_subtitles_disabled(Some("")));
        assert!(!is_subtitles_disabled(Some("fre,fra,fr,eng,en")));
        assert!(!is_subtitles_disabled(None));
    }
}
