use libloading::Library;
use std::ffi::{c_char, c_double, c_int, c_void, CStr, CString};
use std::path::PathBuf;
use std::ptr;

/// Must run single-threaded at process startup before spawning Tokio/Slint threads.
pub fn ensure_c_numeric_locale() {
    #[cfg(unix)]
    unsafe {
        libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr());
    }
}

pub fn is_c_numeric_locale() -> bool {
    #[cfg(unix)]
    unsafe {
        let cur = libc::setlocale(libc::LC_NUMERIC, ptr::null());
        !cur.is_null() && matches!(CStr::from_ptr(cur).to_str().ok(), Some("C" | "POSIX"))
    }
    #[cfg(not(unix))]
    {
        true
    }
}

// Exact libmpv v2 C ABI constants verified against mpv/client.h & mpv/render.h & mpv/render_gl.h
pub const MPV_FORMAT_STRING: c_int = 1;
pub const MPV_FORMAT_FLAG: c_int = 3;
pub const MPV_FORMAT_INT64: c_int = 4;
pub const MPV_FORMAT_DOUBLE: c_int = 5;

pub const MPV_EVENT_NONE: c_int = 0;
pub const MPV_EVENT_SHUTDOWN: c_int = 1;
pub const MPV_EVENT_START_FILE: c_int = 6;
pub const MPV_EVENT_END_FILE: c_int = 7;
pub const MPV_EVENT_FILE_LOADED: c_int = 8;
pub const MPV_EVENT_VIDEO_RECONFIG: c_int = 17;
pub const MPV_EVENT_PLAYBACK_RESTART: c_int = 21;
pub const MPV_EVENT_PROPERTY_CHANGE: c_int = 22;

pub const MPV_END_FILE_REASON_EOF: c_int = 0;
pub const MPV_END_FILE_REASON_STOP: c_int = 2;
pub const MPV_END_FILE_REASON_ERROR: c_int = 4;

pub const MPV_RENDER_PARAM_INVALID: c_int = 0;
pub const MPV_RENDER_PARAM_API_TYPE: c_int = 1;
pub const MPV_RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
pub const MPV_RENDER_PARAM_OPENGL_FBO: c_int = 3;
pub const MPV_RENDER_PARAM_FLIP_Y: c_int = 4;
pub const MPV_RENDER_PARAM_X11_DISPLAY: c_int = 8;
pub const MPV_RENDER_PARAM_WL_DISPLAY: c_int = 9;
pub const MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;
pub const MPV_RENDER_PARAM_SKIP_RENDERING: c_int = 13;

pub const MPV_RENDER_API_TYPE_OPENGL: &[u8] = b"opengl\0";

#[repr(C)]
pub struct MpvHandle {
    _private: [u8; 0],
}

#[repr(C)]
pub struct MpvRenderContext {
    _private: [u8; 0],
}

#[repr(C)]
pub struct MpvEvent {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct MpvEventProperty {
    pub name: *const c_char,
    pub format: c_int,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct MpvEventEndFile {
    pub reason: c_int,
    pub error: c_int,
    pub playlist_entry_id: i64,
    pub playlist_insert_id: i64,
    pub playlist_insert_num_entries: c_int,
}

#[repr(C)]
pub struct MpvRenderParam {
    pub param_type: c_int,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct MpvOpenGlInitParams {
    pub get_proc_address:
        unsafe extern "C" fn(ctx: *mut c_void, name: *const c_char) -> *mut c_void,
    pub get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
pub struct MpvOpenGlFbo {
    pub fbo: c_int,
    pub w: c_int,
    pub h: c_int,
    pub internal_format: c_int,
}

pub type MpvRenderUpdateFn = unsafe extern "C" fn(cb_ctx: *mut c_void);

type FnMpvClientApiVersion = unsafe extern "C" fn() -> libc::c_ulong;
type FnMpvCreate = unsafe extern "C" fn() -> *mut MpvHandle;
type FnMpvInitialize = unsafe extern "C" fn(ctx: *mut MpvHandle) -> c_int;
type FnMpvTerminateDestroy = unsafe extern "C" fn(ctx: *mut MpvHandle);
type FnMpvSetOptionString =
    unsafe extern "C" fn(ctx: *mut MpvHandle, name: *const c_char, data: *const c_char) -> c_int;
type FnMpvSetPropertyString =
    unsafe extern "C" fn(ctx: *mut MpvHandle, name: *const c_char, data: *const c_char) -> c_int;
type FnMpvGetPropertyString =
    unsafe extern "C" fn(ctx: *mut MpvHandle, name: *const c_char) -> *mut c_char;
type FnMpvCommand = unsafe extern "C" fn(ctx: *mut MpvHandle, args: *const *const c_char) -> c_int;
type FnMpvCommandAsync = unsafe extern "C" fn(
    ctx: *mut MpvHandle,
    reply_userdata: u64,
    args: *const *const c_char,
) -> c_int;
type FnMpvObserveProperty = unsafe extern "C" fn(
    ctx: *mut MpvHandle,
    reply_userdata: u64,
    name: *const c_char,
    format: c_int,
) -> c_int;
type FnMpvWaitEvent = unsafe extern "C" fn(ctx: *mut MpvHandle, timeout: c_double) -> *mut MpvEvent;
type FnMpvWakeup = unsafe extern "C" fn(ctx: *mut MpvHandle);
type FnMpvFree = unsafe extern "C" fn(data: *mut c_void);
type FnMpvErrorString = unsafe extern "C" fn(error: c_int) -> *const c_char;
type FnMpvRenderContextCreate = unsafe extern "C" fn(
    res: *mut *mut MpvRenderContext,
    mpv: *mut MpvHandle,
    params: *mut MpvRenderParam,
) -> c_int;
type FnMpvRenderContextSetUpdateCallback = unsafe extern "C" fn(
    ctx: *mut MpvRenderContext,
    callback: Option<MpvRenderUpdateFn>,
    callback_ctx: *mut c_void,
);
type FnMpvRenderContextRender =
    unsafe extern "C" fn(ctx: *mut MpvRenderContext, params: *mut MpvRenderParam) -> c_int;
type FnMpvRenderContextReportSwap = unsafe extern "C" fn(ctx: *mut MpvRenderContext);
type FnMpvRenderContextFree = unsafe extern "C" fn(ctx: *mut MpvRenderContext);

pub struct LibMpv {
    _lib: Library,
    pub loaded_path: String,
    mpv_create: FnMpvCreate,
    mpv_initialize: FnMpvInitialize,
    mpv_terminate_destroy: FnMpvTerminateDestroy,
    mpv_set_option_string: FnMpvSetOptionString,
    mpv_set_property_string: FnMpvSetPropertyString,
    mpv_get_property_string: FnMpvGetPropertyString,
    mpv_command: FnMpvCommand,
    mpv_command_async: FnMpvCommandAsync,
    mpv_observe_property: FnMpvObserveProperty,
    mpv_wait_event: FnMpvWaitEvent,
    mpv_wakeup: FnMpvWakeup,
    mpv_free: FnMpvFree,
    mpv_error_string: FnMpvErrorString,
    mpv_render_context_create: FnMpvRenderContextCreate,
    mpv_render_context_set_update_callback: FnMpvRenderContextSetUpdateCallback,
    mpv_render_context_render: FnMpvRenderContextRender,
    mpv_render_context_report_swap: FnMpvRenderContextReportSwap,
    mpv_render_context_free: FnMpvRenderContextFree,
}

unsafe impl Send for LibMpv {}
unsafe impl Sync for LibMpv {}

pub fn libmpv_install_hint() -> String {
    #[cfg(target_os = "linux")]
    {
        [
            "libmpv (libmpv.so.2) est requis pour le lecteur vidéo natif intégré dans WatchR.",
            "Installez-le selon votre distribution :",
            "• CachyOS / Arch / Manjaro : sudo pacman -S mpv",
            "• Debian / Ubuntu / Mint : sudo apt update && sudo apt install -y libmpv2 mpv",
            "• Fedora : sudo dnf install -y mpv-libs mpv",
        ]
        .join("\n")
    }
    #[cfg(target_os = "windows")]
    {
        [
            "libmpv-2.dll est introuvable.",
            "Placez libmpv-2.dll dans le dossier de WatchR ou installez mpv : winget install --id=Shinchiro.mpv",
        ]
        .join("\n")
    }
    #[cfg(target_os = "macos")]
    {
        "libmpv est introuvable sur macOS. Installez-le avec : brew install mpv".to_string()
    }
}

fn candidate_library_paths() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(custom) = std::env::var("WATCHR_LIBMPV_PATH") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            #[cfg(target_os = "windows")]
            {
                for name in ["libmpv-2.dll", "mpv-2.dll", "lib\\libmpv-2.dll"] {
                    let p: PathBuf = dir.join(name);
                    if p.exists() {
                        out.push(p.to_string_lossy().to_string());
                    }
                }
            }
            #[cfg(target_os = "linux")]
            {
                for name in ["libmpv.so.2", "lib/libmpv.so.2", "../lib/libmpv.so.2"] {
                    let p: PathBuf = dir.join(name);
                    if p.exists() {
                        out.push(p.to_string_lossy().to_string());
                    }
                }
            }
            #[cfg(target_os = "macos")]
            {
                for name in [
                    "../Frameworks/libmpv.2.dylib",
                    "libmpv.2.dylib",
                    "../lib/libmpv.2.dylib",
                ] {
                    let p: PathBuf = dir.join(name);
                    if p.exists() {
                        out.push(p.to_string_lossy().to_string());
                    }
                }
            }
        }
    }

    // Only libmpv API v2 libraries (v1 has an incompatible 3-field MpvOpenGlInitParams ABI)
    #[cfg(target_os = "linux")]
    {
        out.extend([
            "libmpv.so.2".to_string(),
            "/usr/lib/libmpv.so.2".to_string(),
            "/usr/lib64/libmpv.so.2".to_string(),
            "/usr/lib/x86_64-linux-gnu/libmpv.so.2".to_string(),
            "/usr/lib/aarch64-linux-gnu/libmpv.so.2".to_string(),
        ]);
    }
    #[cfg(target_os = "windows")]
    {
        out.extend(["libmpv-2.dll".to_string(), "mpv-2.dll".to_string()]);
    }
    #[cfg(target_os = "macos")]
    {
        out.extend([
            "/opt/homebrew/lib/libmpv.2.dylib".to_string(),
            "/usr/local/lib/libmpv.2.dylib".to_string(),
            "libmpv.2.dylib".to_string(),
        ]);
    }

    out
}

impl LibMpv {
    unsafe fn resolve_symbols(lib: Library, loaded_path: String) -> Result<Self, String> {
        let mpv_client_api_version = *lib
            .get::<FnMpvClientApiVersion>(b"mpv_client_api_version\0")
            .map_err(|e| e.to_string())?;
        let api_version = unsafe { mpv_client_api_version() };
        if !is_supported_api_version(api_version) {
            return Err(format!(
                "ABI libmpv incompatible (version {:#x}, >= 0x20000 requise)",
                api_version
            ));
        }

        let mpv_create = *lib
            .get::<FnMpvCreate>(b"mpv_create\0")
            .map_err(|e| e.to_string())?;
        let mpv_initialize = *lib
            .get::<FnMpvInitialize>(b"mpv_initialize\0")
            .map_err(|e| e.to_string())?;
        let mpv_terminate_destroy = *lib
            .get::<FnMpvTerminateDestroy>(b"mpv_terminate_destroy\0")
            .map_err(|e| e.to_string())?;
        let mpv_set_option_string = *lib
            .get::<FnMpvSetOptionString>(b"mpv_set_option_string\0")
            .map_err(|e| e.to_string())?;
        let mpv_set_property_string = *lib
            .get::<FnMpvSetPropertyString>(b"mpv_set_property_string\0")
            .map_err(|e| e.to_string())?;
        let mpv_get_property_string = *lib
            .get::<FnMpvGetPropertyString>(b"mpv_get_property_string\0")
            .map_err(|e| e.to_string())?;
        let mpv_command = *lib
            .get::<FnMpvCommand>(b"mpv_command\0")
            .map_err(|e| e.to_string())?;
        let mpv_command_async = *lib
            .get::<FnMpvCommandAsync>(b"mpv_command_async\0")
            .map_err(|e| e.to_string())?;
        let mpv_observe_property = *lib
            .get::<FnMpvObserveProperty>(b"mpv_observe_property\0")
            .map_err(|e| e.to_string())?;
        let mpv_wait_event = *lib
            .get::<FnMpvWaitEvent>(b"mpv_wait_event\0")
            .map_err(|e| e.to_string())?;
        let mpv_wakeup = *lib
            .get::<FnMpvWakeup>(b"mpv_wakeup\0")
            .map_err(|e| e.to_string())?;
        let mpv_free = *lib
            .get::<FnMpvFree>(b"mpv_free\0")
            .map_err(|e| e.to_string())?;
        let mpv_error_string = *lib
            .get::<FnMpvErrorString>(b"mpv_error_string\0")
            .map_err(|e| e.to_string())?;
        let mpv_render_context_create = *lib
            .get::<FnMpvRenderContextCreate>(b"mpv_render_context_create\0")
            .map_err(|e| e.to_string())?;
        let mpv_render_context_set_update_callback = *lib
            .get::<FnMpvRenderContextSetUpdateCallback>(b"mpv_render_context_set_update_callback\0")
            .map_err(|e| e.to_string())?;
        let mpv_render_context_render = *lib
            .get::<FnMpvRenderContextRender>(b"mpv_render_context_render\0")
            .map_err(|e| e.to_string())?;
        let mpv_render_context_report_swap = *lib
            .get::<FnMpvRenderContextReportSwap>(b"mpv_render_context_report_swap\0")
            .map_err(|e| e.to_string())?;
        let mpv_render_context_free = *lib
            .get::<FnMpvRenderContextFree>(b"mpv_render_context_free\0")
            .map_err(|e| e.to_string())?;

        Ok(Self {
            _lib: lib,
            loaded_path,
            mpv_create,
            mpv_initialize,
            mpv_terminate_destroy,
            mpv_set_option_string,
            mpv_set_property_string,
            mpv_get_property_string,
            mpv_command,
            mpv_command_async,
            mpv_observe_property,
            mpv_wait_event,
            mpv_wakeup,
            mpv_free,
            mpv_error_string,
            mpv_render_context_create,
            mpv_render_context_set_update_callback,
            mpv_render_context_render,
            mpv_render_context_report_swap,
            mpv_render_context_free,
        })
    }

    pub fn load() -> Result<Self, String> {
        let mut last_err = String::new();
        for candidate in candidate_library_paths() {
            match unsafe { Library::new(&candidate) } {
                Ok(lib) => match unsafe { Self::resolve_symbols(lib, candidate.clone()) } {
                    Ok(loaded) => return Ok(loaded),
                    Err(sym_err) => {
                        last_err = format!("{candidate}: {sym_err}");
                        continue;
                    }
                },
                Err(err) => {
                    last_err = format!("{candidate}: {err}");
                }
            }
        }
        Err(format!("Impossible de charger libmpv v2 ({last_err})"))
    }

    pub fn create(&self) -> Result<*mut MpvHandle, String> {
        if !is_c_numeric_locale() {
            tracing::warn!("LC_NUMERIC n'est pas à \"C\" lors de mpv_create()");
        }
        let handle = unsafe { (self.mpv_create)() };
        if handle.is_null() {
            return Err("mpv_create() a retourné NULL (vérifiez LC_NUMERIC=C et libmpv).".into());
        }
        Ok(handle)
    }

    pub fn initialize(&self, handle: *mut MpvHandle) -> Result<(), String> {
        let code = unsafe { (self.mpv_initialize)(handle) };
        if code < 0 {
            return Err(format!(
                "mpv_initialize échoué : {}",
                self.error_string(code)
            ));
        }
        Ok(())
    }

    pub fn terminate_destroy(&self, handle: *mut MpvHandle) {
        if !handle.is_null() {
            unsafe { (self.mpv_terminate_destroy)(handle) };
        }
    }

    pub fn set_option_string(
        &self,
        handle: *mut MpvHandle,
        name: &str,
        value: &str,
    ) -> Result<(), String> {
        let c_name = CString::new(name).map_err(|_| "Nom d'option invalide")?;
        let c_val = CString::new(value).map_err(|_| "Valeur d'option invalide")?;
        let code = unsafe { (self.mpv_set_option_string)(handle, c_name.as_ptr(), c_val.as_ptr()) };
        if code < 0 {
            return Err(format!(
                "mpv_set_option_string({name}) échoué : {}",
                self.error_string(code)
            ));
        }
        Ok(())
    }

    pub fn set_property_string(
        &self,
        handle: *mut MpvHandle,
        name: &str,
        value: &str,
    ) -> Result<(), String> {
        let c_name = CString::new(name).map_err(|_| "Nom de propriété invalide")?;
        let c_val = CString::new(value).map_err(|_| "Valeur de propriété invalide")?;
        let code =
            unsafe { (self.mpv_set_property_string)(handle, c_name.as_ptr(), c_val.as_ptr()) };
        if code < 0 {
            return Err(format!(
                "mpv_set_property_string({name}) échoué : {}",
                self.error_string(code)
            ));
        }
        Ok(())
    }

    pub fn get_property_string(&self, handle: *mut MpvHandle, name: &str) -> Option<String> {
        let c_name = CString::new(name).ok()?;
        let ptr = unsafe { (self.mpv_get_property_string)(handle, c_name.as_ptr()) };
        if ptr.is_null() {
            return None;
        }
        let val = unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() };
        unsafe { (self.mpv_free)(ptr as *mut c_void) };
        Some(val)
    }

    pub fn command(&self, handle: *mut MpvHandle, args: &[&str]) -> Result<(), String> {
        let c_args: Vec<CString> = args
            .iter()
            .map(|a| CString::new(*a).map_err(|_| "Argument mpv invalide".to_string()))
            .collect::<Result<_, _>>()?;
        let mut ptrs: Vec<*const c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
        ptrs.push(ptr::null());
        let code = unsafe { (self.mpv_command)(handle, ptrs.as_ptr()) };
        if code < 0 {
            return Err(format!(
                "mpv_command({:?}) échoué : {}",
                args.first().unwrap_or(&""),
                self.error_string(code)
            ));
        }
        Ok(())
    }

    pub fn command_async(
        &self,
        handle: *mut MpvHandle,
        reply_userdata: u64,
        args: &[&str],
    ) -> Result<(), String> {
        let c_args: Vec<CString> = args
            .iter()
            .map(|a| CString::new(*a).map_err(|_| "Argument mpv invalide".to_string()))
            .collect::<Result<_, _>>()?;
        let mut ptrs: Vec<*const c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
        ptrs.push(ptr::null());
        let code = unsafe { (self.mpv_command_async)(handle, reply_userdata, ptrs.as_ptr()) };
        if code < 0 {
            return Err(format!(
                "mpv_command_async({:?}) échoué : {}",
                args.first().unwrap_or(&""),
                self.error_string(code)
            ));
        }
        Ok(())
    }

    pub fn observe_property(
        &self,
        handle: *mut MpvHandle,
        userdata: u64,
        name: &str,
        format: c_int,
    ) {
        if let Ok(c_name) = CString::new(name) {
            unsafe {
                (self.mpv_observe_property)(handle, userdata, c_name.as_ptr(), format);
            }
        }
    }

    pub fn wait_event(&self, handle: *mut MpvHandle, timeout_secs: f64) -> *mut MpvEvent {
        unsafe { (self.mpv_wait_event)(handle, timeout_secs) }
    }

    pub fn wakeup(&self, handle: *mut MpvHandle) {
        if !handle.is_null() {
            unsafe { (self.mpv_wakeup)(handle) };
        }
    }

    pub fn error_string(&self, code: c_int) -> String {
        let ptr = unsafe { (self.mpv_error_string)(code) };
        if ptr.is_null() {
            return format!("code {code}");
        }
        unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() }
    }

    pub unsafe fn create_opengl_render_context(
        &self,
        handle: *mut MpvHandle,
        get_proc_address: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
        wl_display: *mut c_void,
        x11_display: *mut c_void,
    ) -> Result<*mut MpvRenderContext, String> {
        let mut init_params = MpvOpenGlInitParams {
            get_proc_address,
            get_proc_address_ctx: ptr::null_mut(),
        };

        let mut params = Vec::with_capacity(4);
        params.push(MpvRenderParam {
            param_type: MPV_RENDER_PARAM_API_TYPE,
            data: MPV_RENDER_API_TYPE_OPENGL.as_ptr() as *mut c_void,
        });
        params.push(MpvRenderParam {
            param_type: MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
            data: (&mut init_params as *mut MpvOpenGlInitParams) as *mut c_void,
        });
        let has_native_display = !wl_display.is_null() || !x11_display.is_null();
        if !wl_display.is_null() {
            params.push(MpvRenderParam {
                param_type: MPV_RENDER_PARAM_WL_DISPLAY,
                data: wl_display,
            });
        } else if !x11_display.is_null() {
            params.push(MpvRenderParam {
                param_type: MPV_RENDER_PARAM_X11_DISPLAY,
                data: x11_display,
            });
        }
        params.push(MpvRenderParam {
            param_type: MPV_RENDER_PARAM_INVALID,
            data: ptr::null_mut(),
        });

        let mut ctx: *mut MpvRenderContext = ptr::null_mut();
        let code = (self.mpv_render_context_create)(&mut ctx, handle, params.as_mut_ptr());
        if (code < 0 || ctx.is_null()) && has_native_display {
            // Safe fallback without native Wayland/X11 HW-interop display pointer
            let mut fallback_params = [
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_API_TYPE,
                    data: MPV_RENDER_API_TYPE_OPENGL.as_ptr() as *mut c_void,
                },
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                    data: (&mut init_params as *mut MpvOpenGlInitParams) as *mut c_void,
                },
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_INVALID,
                    data: ptr::null_mut(),
                },
            ];
            ctx = ptr::null_mut();
            let retry_code =
                (self.mpv_render_context_create)(&mut ctx, handle, fallback_params.as_mut_ptr());
            if retry_code < 0 || ctx.is_null() {
                return Err(format!(
                    "mpv_render_context_create échoué : {}",
                    self.error_string(retry_code)
                ));
            }
            return Ok(ctx);
        }

        if code < 0 || ctx.is_null() {
            return Err(format!(
                "mpv_render_context_create échoué : {}",
                self.error_string(code)
            ));
        }
        Ok(ctx)
    }

    pub unsafe fn set_render_update_callback(
        &self,
        render_ctx: *mut MpvRenderContext,
        cb: Option<MpvRenderUpdateFn>,
        cb_ctx: *mut c_void,
    ) {
        if !render_ctx.is_null() {
            (self.mpv_render_context_set_update_callback)(render_ctx, cb, cb_ctx);
        }
    }

    pub unsafe fn render_opengl_fbo(
        &self,
        render_ctx: *mut MpvRenderContext,
        fbo: c_int,
        width: c_int,
        height: c_int,
        skip_rendering: bool,
    ) {
        if render_ctx.is_null() || width <= 0 || height <= 0 {
            return;
        }
        let mut gl_fbo = MpvOpenGlFbo {
            fbo,
            w: width,
            h: height,
            internal_format: 0,
        };
        let mut flip_y: c_int = 1;
        let mut block_for_target_time: c_int = 0;
        let mut skip_flag: c_int = if skip_rendering { 1 } else { 0 };
        let mut params = [
            MpvRenderParam {
                param_type: MPV_RENDER_PARAM_OPENGL_FBO,
                data: (&mut gl_fbo as *mut MpvOpenGlFbo) as *mut c_void,
            },
            MpvRenderParam {
                param_type: MPV_RENDER_PARAM_FLIP_Y,
                data: (&mut flip_y as *mut c_int) as *mut c_void,
            },
            MpvRenderParam {
                param_type: MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: (&mut block_for_target_time as *mut c_int) as *mut c_void,
            },
            MpvRenderParam {
                param_type: MPV_RENDER_PARAM_SKIP_RENDERING,
                data: (&mut skip_flag as *mut c_int) as *mut c_void,
            },
            MpvRenderParam {
                param_type: MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];
        let _ = (self.mpv_render_context_render)(render_ctx, params.as_mut_ptr());
        if !skip_rendering {
            (self.mpv_render_context_report_swap)(render_ctx);
        }
    }

    pub unsafe fn free_render_context(&self, render_ctx: *mut MpvRenderContext) {
        if !render_ctx.is_null() {
            (self.mpv_render_context_set_update_callback)(render_ctx, None, ptr::null_mut());
            (self.mpv_render_context_free)(render_ctx);
        }
    }
}

pub fn is_supported_api_version(version: libc::c_ulong) -> bool {
    version >= (2 << 16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_version_requires_v2_or_newer() {
        assert!(!is_supported_api_version(0));
        assert!(!is_supported_api_version((1 << 16) | 109));
        assert!(is_supported_api_version(2 << 16));
        assert!(is_supported_api_version((2 << 16) | 4));
    }

    #[test]
    fn ensure_c_numeric_locale_sets_c_locale() {
        ensure_c_numeric_locale();
        assert!(is_c_numeric_locale());
    }
}
