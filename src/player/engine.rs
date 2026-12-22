use crate::player::helpers::{
    buffer_profile_limits, sanitize_http_header, sanitize_sub_color, spawn_external_player,
    validate_local_subtitle_path, validate_remote_http_url, validate_stream_url,
    validated_offline_subtitle_paths,
};
use crate::player::libmpv_ffi::{
    libmpv_install_hint, LibMpv, MpvEventEndFile, MpvEventProperty, MpvHandle, MpvRenderContext,
    MpvRenderUpdateFn, MPV_END_FILE_REASON_EOF, MPV_END_FILE_REASON_ERROR,
    MPV_END_FILE_REASON_STOP, MPV_EVENT_END_FILE, MPV_EVENT_FILE_LOADED, MPV_EVENT_NONE,
    MPV_EVENT_PLAYBACK_RESTART, MPV_EVENT_PROPERTY_CHANGE, MPV_EVENT_SHUTDOWN,
    MPV_EVENT_START_FILE, MPV_EVENT_VIDEO_RECONFIG, MPV_FORMAT_DOUBLE, MPV_FORMAT_FLAG,
    MPV_FORMAT_INT64, MPV_FORMAT_STRING,
};
pub use crate::player::types::*;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use url::Url;

const BROWSER_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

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
    handle: RwLock<Option<HandlePtr>>,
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
            handle: RwLock::new(None),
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

    pub fn report_gl_error(&self, err: String) {
        if let Ok(mut guard) = self.gl_error.lock() {
            *guard = Some(err);
        }
    }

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

    /// Initializes the in-process libmpv instance once (idle=yes, vo=libmpv).
    /// NEVER spawns any external window.
    pub fn ensure_initialized(self: &Arc<Self>) -> Result<(), String> {
        let lib = self.lib.as_ref().ok_or_else(|| {
            self.load_error
                .clone()
                .unwrap_or_else(|| "libmpv introuvable sur ce système.".into())
        })?;

        let mut h_guard = self.handle.write().map_err(|_| "Verrou libmpv corrompu")?;
        if h_guard.is_some() {
            return Ok(());
        }

        let raw = lib.create()?;

        // Core embedded single-window configuration (hardware decoding + full codecs, zero external window)
        if let Err(err) = lib.set_option_string(raw, "vo", "libmpv") {
            lib.terminate_destroy(raw);
            return Err(err);
        }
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
        let _ = lib.set_option_string(raw, "demuxer-max-bytes", "1024M");
        let _ = lib.set_option_string(raw, "demuxer-max-back-bytes", "128M");
        let _ = lib.set_option_string(raw, "demuxer-readahead-secs", "600");
        let _ = lib.set_option_string(raw, "cache-pause", "yes");
        let _ = lib.set_option_string(raw, "cache-pause-initial", "no");
        let _ = lib.set_option_string(raw, "cache-pause-wait", "3");
        let _ = lib.set_option_string(raw, "network-timeout", "60");
        let _ = lib.set_option_string(
            raw,
            "stream-lavf-o",
            // Brackets quote the comma list: unquoted, mpv rejects the whole option and reconnection is lost.
            "reconnect=1,reconnect_streamed=1,reconnect_delay_max=15,reconnect_on_network_error=1,reconnect_on_http_error=[429,500,502,503,504]",
        );
        let _ = lib.set_option_string(raw, "user-agent", BROWSER_USER_AGENT);
        let _ = lib.set_option_string(raw, "audio-channels", "auto-safe");
        let _ = lib.set_option_string(raw, "sub-auto", "no");
        let _ = lib.set_option_string(raw, "sub-font-size", "44");

        if let Err(err) = lib.initialize(raw) {
            lib.terminate_destroy(raw);
            return Err(err);
        }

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
        lib.observe_property(raw, 17, "chapter-list/count", MPV_FORMAT_INT64);
        lib.observe_property(raw, 18, "demuxer-cache-time", MPV_FORMAT_DOUBLE);
        lib.observe_property(raw, 19, "audio-delay", MPV_FORMAT_DOUBLE);
        lib.observe_property(raw, 20, "sub-pos", MPV_FORMAT_INT64);
        lib.observe_property(raw, 21, "frame-drop-count", MPV_FORMAT_INT64);

        *h_guard = Some(HandlePtr(raw));
        drop(h_guard);

        self.spawn_event_loop();
        Ok(())
    }

    /// Initializes the OpenGL render context on the active GL thread.
    pub unsafe fn init_opengl_context(
        self: &Arc<Self>,
        get_proc_address: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
        update_cb: MpvRenderUpdateFn,
        wl_display: *mut c_void,
        x11_display: *mut c_void,
    ) -> Result<(), String> {
        self.ensure_initialized()?;
        let lib = self.lib.as_ref().ok_or("libmpv non chargé")?;
        let h_guard = self.handle.read().map_err(|_| "Verrou libmpv corrompu")?;
        let raw_handle = h_guard
            .as_ref()
            .map(|p| p.0)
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

    /// Renders the current libmpv frame directly into the bound OpenGL FBO.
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
                    .read()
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
                            s.chapters.clear();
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
                        let v_bitrate_kbps = lib
                            .get_property_string(handle, "video-bitrate")
                            .and_then(|v| v.parse::<f64>().ok())
                            .filter(|v| v.is_finite() && *v > 0.0)
                            .map(|v| (v / 1000.0).round() as i64);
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
                            s.video_bitrate_kbps = v_bitrate_kbps;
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
                                    if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() =>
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
                                        if last_time_emit.elapsed() >= Duration::from_millis(250) {
                                            last_time_emit = Instant::now();
                                            should_emit = true;
                                        }
                                    }
                                }
                                "duration"
                                    if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() =>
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
                                    if prop.format == MPV_FORMAT_FLAG && !prop.data.is_null() =>
                                {
                                    let val = unsafe { *(prop.data as *const c_int) } != 0;
                                    if let Ok(mut s) = player.state.lock() {
                                        s.paused = val;
                                        s.status = compute_status(&s);
                                    }
                                    should_emit = true;
                                }
                                "volume"
                                    if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() =>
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
                                    if prop.format == MPV_FORMAT_FLAG && !prop.data.is_null() =>
                                {
                                    let val = unsafe { *(prop.data as *const c_int) } != 0;
                                    if let Ok(mut s) = player.state.lock() {
                                        s.muted = val;
                                    }
                                    should_emit = true;
                                }
                                "chapter-list/count" => {
                                    let chapters = read_chapter_list(lib, handle);
                                    if let Ok(mut s) = player.state.lock() {
                                        s.chapters = chapters;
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
                                    if prop.format == MPV_FORMAT_FLAG && !prop.data.is_null() =>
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
                                    if prop.format == MPV_FORMAT_FLAG && !prop.data.is_null() =>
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
                                "demuxer-cache-time" => {
                                    let next = if prop.format == MPV_FORMAT_DOUBLE
                                        && !prop.data.is_null()
                                    {
                                        let val = unsafe { *(prop.data as *const f64) };
                                        if val.is_finite() && val >= 0.0 {
                                            val
                                        } else {
                                            0.0
                                        }
                                    } else {
                                        0.0
                                    };
                                    if let Ok(mut s) = player.state.lock() {
                                        if (next - s.buffered_time).abs() >= 1.0
                                            || (next == 0.0 && s.buffered_time != 0.0)
                                        {
                                            s.buffered_time = next;
                                            should_emit = true;
                                        }
                                    }
                                }
                                "core-idle"
                                    if prop.format == MPV_FORMAT_FLAG && !prop.data.is_null() =>
                                {
                                    let is_idle = unsafe { *(prop.data as *const c_int) } != 0;
                                    if !is_idle && player.active_playback.load(Ordering::Acquire) {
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
                                    if prop.format == MPV_FORMAT_INT64 && !prop.data.is_null() =>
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
                                    if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() =>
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
                                    if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() =>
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
                                    if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() =>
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
                                "audio-delay"
                                    if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() =>
                                {
                                    let val = unsafe { *(prop.data as *const f64) };
                                    if val.is_finite() {
                                        if let Ok(mut s) = player.state.lock() {
                                            s.audio_delay = (val * 100.0).round() / 100.0;
                                        }
                                        should_emit = true;
                                    }
                                }
                                "sub-pos"
                                    if prop.format == MPV_FORMAT_INT64 && !prop.data.is_null() =>
                                {
                                    let val = unsafe { *(prop.data as *const i64) }.clamp(50, 100);
                                    if let Ok(mut s) = player.state.lock() {
                                        s.sub_pos = val;
                                    }
                                    should_emit = true;
                                }
                                "frame-drop-count"
                                    if prop.format == MPV_FORMAT_INT64 && !prop.data.is_null() =>
                                {
                                    let val = unsafe { *(prop.data as *const i64) }.max(0);
                                    if let Ok(mut s) = player.state.lock() {
                                        if s.dropped_frames != val {
                                            s.dropped_frames = val;
                                            should_emit = true;
                                        }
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
                        let label =
                            format_subtitle_label(sub.lang.as_deref(), sub.title.as_deref());
                        let lang = sub.lang.as_deref().map(str::trim).filter(|s| !s.is_empty());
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

        if let Err(err) = self.ensure_initialized() {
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

        let h_guard = self.handle.read().ok();
        let Some(handle) = h_guard.as_ref().and_then(|g| g.as_ref().map(|p| p.0)) else {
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
        let sub_color = sanitize_sub_color(req.sub_color.as_deref());
        let sub_pos = req.sub_pos.unwrap_or(95).clamp(80, 100);
        let sub_pos_str = sub_pos.to_string();
        let (buf_bytes, buf_secs) = buffer_profile_limits(req.buffer_profile.as_deref());
        let _ = lib.set_property_string(handle, "demuxer-max-bytes", buf_bytes);
        let _ = lib.set_property_string(handle, "demuxer-readahead-secs", buf_secs);
        let _ = lib.set_property_string(handle, "alang", alang);
        let _ = lib.set_property_string(handle, "slang", slang);
        let _ = lib.set_property_string(handle, "sid", if subs_disabled { "no" } else { "auto" });
        let _ = lib.set_property_string(handle, "sub-scale", &sub_scale_str);
        let _ = lib.set_property_string(handle, "sub-color", sub_color);
        let _ = lib.set_property_string(handle, "sub-pos", &sub_pos_str);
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
        let _ = lib.set_property_string(handle, "video-aspect-override", "-1");
        let _ = lib.set_property_string(handle, "panscan", "0");
        let _ = lib.set_property_string(handle, "af", "");
        if lib
            .command(handle, &["change-list", "http-header-fields", "clr", ""])
            .is_err()
        {
            let _ = lib.set_property_string(handle, "http-header-fields", "");
        }

        if let Some(headers) = &req.headers {
            for (k, v) in headers {
                let Some((key, val)) = sanitize_http_header(k, v) else {
                    continue;
                };
                let lower = key.to_ascii_lowercase();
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
                    if let Ok(valid_sub) = validate_remote_http_url(&sub.url, api_base) {
                        pending.push(MpvExternalSubtitle {
                            url: valid_sub,
                            title: sub.title,
                            lang: sub.lang,
                        });
                    }
                }
            }
            for local_sub in validated_offline_subtitle_paths(
                &crate::core::offline::default_offline_data_dir(),
                &req.local_subtitles,
            ) {
                pending.push(MpvExternalSubtitle {
                    url: local_sub.to_string_lossy().into_owned(),
                    title: Some("Hors-ligne".into()),
                    lang: None,
                });
            }
            subtitle_count = pending.len();
        }

        let start_secs = req.start_time.unwrap_or(0.0);
        if start_secs.is_finite() && start_secs > 2.0 {
            let _ =
                lib.set_property_string(handle, "start", &format!("{}", start_secs.floor() as i64));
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
                sub_pos,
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
        let h_guard = self.handle.read().ok();
        let Some(handle) = h_guard.as_ref().and_then(|g| g.as_ref().map(|p| p.0)) else {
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

    pub fn set_paused(&self, paused: bool) -> MpvActionResult {
        self.with_handle(|lib, h| {
            lib.set_property_string(h, "pause", if paused { "yes" } else { "no" })
        })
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
                s.audio_delay = (clamped * 100.0).round() / 100.0;
            }
            self.emit_state_now();
        }
        res
    }

    pub fn set_sub_pos(&self, pos: i64) -> MpvActionResult {
        let clamped = pos.clamp(50, 100);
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

    pub fn cycle_aspect_ratio(&self) -> (String, MpvActionResult) {
        let current = self.get_state().aspect_mode;
        let (next, override_val, panscan) = next_aspect_mode(&current);
        let res = self.with_handle(|lib, h| {
            lib.set_property_string(h, "video-aspect-override", override_val)?;
            lib.set_property_string(h, "panscan", panscan)
        });
        if res.ok {
            if let Ok(mut s) = self.state.lock() {
                s.aspect_mode = next.to_string();
            }
            self.emit_state_now();
        }
        (next.to_string(), res)
    }

    pub fn toggle_night_audio(&self) -> (bool, MpvActionResult) {
        let next = !self.get_state().night_audio;
        let filter = if next {
            "lavfi=[loudnorm=I=-16:TP=-1.5:LRA=11]"
        } else {
            ""
        };
        let res = self.with_handle(|lib, h| lib.set_property_string(h, "af", filter));
        if res.ok {
            if let Ok(mut s) = self.state.lock() {
                s.night_audio = next;
            }
            self.emit_state_now();
        }
        (next, res)
    }

    pub fn take_screenshot(&self) -> Result<String, String> {
        let dir = crate::core::offline::default_offline_data_dir().join("screenshots");
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Création dossier captures impossible : {e}"))?;
        let filename = format!(
            "watchr-{}.png",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        );
        let target = dir.join(filename);
        let path_str = target.to_string_lossy().into_owned();
        let res = self
            .with_handle(|lib, h| lib.command(h, &["screenshot-to-file", &path_str, "subtitles"]));
        if res.ok {
            Ok(path_str)
        } else {
            Err(res
                .error
                .unwrap_or_else(|| "Capture d'écran impossible.".into()))
        }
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

    pub fn add_external_subtitle(&self, raw_path: &str) -> MpvActionResult {
        let path = match validate_local_subtitle_path(raw_path) {
            Ok(p) => p,
            Err(err) => {
                return MpvActionResult {
                    ok: false,
                    error: Some(err),
                    install_hint: None,
                    state: None,
                };
            }
        };
        let path_str = path.to_string_lossy().into_owned();
        let res = self.with_handle(|lib, h| lib.command(h, &["sub-add", &path_str, "select"]));
        if res.ok {
            self.emit_state_now();
        }
        res
    }

    /// Injects a fallback IntroDB intro segment only when the stream has no intro/recap chapter yet.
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
            self.emit_state_now();
        }
    }

    pub fn stop(&self) -> MpvActionResult {
        self.playback_generation.fetch_add(1, Ordering::AcqRel);
        self.active_playback.store(false, Ordering::Release);
        self.subtitles_attached.store(false, Ordering::Release);
        if let Ok(mut pending) = self.pending_subtitles.lock() {
            pending.clear();
        }
        let res = self.with_handle(|lib, h| {
            let _ = lib.set_property_string(h, "video-aspect-override", "-1");
            let _ = lib.set_property_string(h, "panscan", "0");
            let _ = lib.set_property_string(h, "af", "");
            lib.command(h, &["stop"])
        });
        if let Ok(mut s) = self.state.lock() {
            s.status = "idle".into();
            s.video_ready = false;
            s.buffering = false;
            s.eof_reached = false;
            s.time_pos = 0.0;
            s.duration = 0.0;
            s.cache_percent = None;
            s.buffered_time = 0.0;
            s.error = None;
            s.dropped_frames = 0;
            s.video_bitrate_kbps = None;
            s.aspect_mode = "auto".into();
            s.night_audio = false;
            s.audio_tracks.clear();
            s.subtitle_tracks.clear();
            s.active_audio_id = None;
            s.active_subtitle_id = None;
            s.chapters.clear();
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
            if let Ok(guard) = self.handle.read() {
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
            if let Ok(mut guard) = self.handle.write() {
                if let Some(h) = guard.take() {
                    lib.terminate_destroy(h.0);
                }
            }
        }
    }
}

impl crate::player::VideoBackend for EmbeddedMpvPlayer {
    fn check_info(&self) -> MpvBinaryInfo {
        EmbeddedMpvPlayer::check_info(self)
    }
    fn get_state(&self) -> MpvPlaybackState {
        EmbeddedMpvPlayer::get_state(self)
    }
    fn has_active_playback(&self) -> bool {
        EmbeddedMpvPlayer::has_active_playback(self)
    }
    fn set_event_callback(&self, cb: PlayerEventCallback) {
        EmbeddedMpvPlayer::set_event_callback(self, cb);
    }
    fn set_redraw_callback(&self, cb: RedrawCallback) {
        EmbeddedMpvPlayer::set_redraw_callback(self, cb);
    }
    fn open(self: &Arc<Self>, req: MpvOpenRequest, api_base: &str) -> MpvActionResult {
        EmbeddedMpvPlayer::open(self, req, api_base)
    }
    fn toggle_pause(&self) -> MpvActionResult {
        EmbeddedMpvPlayer::toggle_pause(self)
    }
    fn seek(&self, seconds: f64, mode: &str) -> MpvActionResult {
        EmbeddedMpvPlayer::seek(self, seconds, mode)
    }
    fn set_volume(&self, volume: f64) -> MpvActionResult {
        EmbeddedMpvPlayer::set_volume(self, volume)
    }
    fn set_paused(&self, paused: bool) -> MpvActionResult {
        EmbeddedMpvPlayer::set_paused(self, paused)
    }
    fn set_muted(&self, muted: bool) -> MpvActionResult {
        EmbeddedMpvPlayer::set_muted(self, muted)
    }
    fn set_audio_track(&self, track_id: i64) -> MpvActionResult {
        EmbeddedMpvPlayer::set_audio_track(self, track_id)
    }
    fn set_subtitle_track(&self, track_id: serde_json::Value) -> MpvActionResult {
        EmbeddedMpvPlayer::set_subtitle_track(self, track_id)
    }
    fn set_speed(&self, speed: f64) -> MpvActionResult {
        EmbeddedMpvPlayer::set_speed(self, speed)
    }
    fn set_sub_delay(&self, delay_secs: f64) -> MpvActionResult {
        EmbeddedMpvPlayer::set_sub_delay(self, delay_secs)
    }
    fn set_sub_scale(&self, scale: f64) -> MpvActionResult {
        EmbeddedMpvPlayer::set_sub_scale(self, scale)
    }
    fn add_external_subtitle(&self, path: &str) -> MpvActionResult {
        EmbeddedMpvPlayer::add_external_subtitle(self, path)
    }
    fn stop(&self) -> MpvActionResult {
        EmbeddedMpvPlayer::stop(self)
    }
    fn shutdown(&self) {
        EmbeddedMpvPlayer::shutdown(self);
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

fn next_aspect_mode(current: &str) -> (&'static str, &'static str, &'static str) {
    match current {
        "auto" => ("16:9", "16:9", "0"),
        "16:9" => ("21:9", "-1", "1.0"),
        "21:9" => ("4:3", "4:3", "0"),
        _ => ("auto", "-1", "0"),
    }
}

fn resolve_chapter_seek_target(chapters: &[MpvChapter], time_pos: f64, delta: i32) -> Option<f64> {
    if chapters.is_empty() || delta == 0 {
        return None;
    }
    let current_idx = chapters.iter().rposition(|c| c.time <= time_pos + 0.25);
    if delta > 0 {
        let next_idx = match current_idx {
            Some(i) => i + 1,
            None => 0,
        };
        chapters.get(next_idx).map(|c| c.time.max(0.0))
    } else {
        let idx = current_idx?;
        if time_pos - chapters[idx].time > 3.0 {
            Some(chapters[idx].time.max(0.0))
        } else if idx > 0 {
            Some(chapters[idx - 1].time.max(0.0))
        } else {
            Some(0.0)
        }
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

fn read_chapter_list(lib: &LibMpv, handle: *mut MpvHandle) -> Vec<MpvChapter> {
    let count = lib
        .get_property_string(handle, "chapter-list/count")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    (0..count)
        .filter_map(|i| {
            let time = lib
                .get_property_string(handle, &format!("chapter-list/{i}/time"))?
                .parse::<f64>()
                .ok()
                .filter(|t| t.is_finite())?;
            let title = lib
                .get_property_string(handle, &format!("chapter-list/{i}/title"))
                .unwrap_or_default();
            Some(MpvChapter { time, title })
        })
        .collect()
}

fn read_track_list(
    lib: &LibMpv,
    handle: *mut MpvHandle,
) -> (
    Vec<MpvTrackInfo>,
    Vec<MpvTrackInfo>,
    Option<i64>,
    Option<i64>,
) {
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

    #[test]
    fn aspect_ratio_cycles_through_all_modes() {
        assert_eq!(next_aspect_mode("auto"), ("16:9", "16:9", "0"));
        assert_eq!(next_aspect_mode("16:9"), ("21:9", "-1", "1.0"));
        assert_eq!(next_aspect_mode("21:9"), ("4:3", "4:3", "0"));
        assert_eq!(next_aspect_mode("4:3"), ("auto", "-1", "0"));
    }

    #[test]
    fn resolve_chapter_seek_target_moves_forward_and_back() {
        let chapters = vec![
            MpvChapter {
                time: 0.0,
                title: "Intro".into(),
            },
            MpvChapter {
                time: 90.0,
                title: "Part 1".into(),
            },
            MpvChapter {
                time: 600.0,
                title: "Part 2".into(),
            },
        ];
        assert_eq!(resolve_chapter_seek_target(&chapters, 10.0, 1), Some(90.0));
        assert_eq!(resolve_chapter_seek_target(&chapters, 95.0, 1), Some(600.0));
        assert_eq!(resolve_chapter_seek_target(&chapters, 610.0, 1), None);
        assert_eq!(resolve_chapter_seek_target(&chapters, 92.0, -1), Some(0.0));
        assert_eq!(
            resolve_chapter_seek_target(&chapters, 100.0, -1),
            Some(90.0)
        );
        assert_eq!(resolve_chapter_seek_target(&[], 10.0, 1), None);
    }
}
