use crate::player::engine::EmbeddedMpvPlayer;
use crate::MainWindow;
use glow::HasContext;
use slint::winit_030::winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use slint::winit_030::WinitWindowAccessor;
use slint::{
    BorrowedOpenGLTextureBuilder, BorrowedOpenGLTextureOrigin, ComponentHandle, GraphicsAPI,
    RenderingState,
};
use std::cell::Cell;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::num::NonZeroU32;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

type RedrawCallback = Arc<dyn Fn() + Send + Sync>;

static RENDER_DIRTY: AtomicBool = AtomicBool::new(false);
static REDRAW_PENDING: AtomicBool = AtomicBool::new(false);
static RENDER_NOTIFY_CB: OnceLock<Mutex<Option<RedrawCallback>>> = OnceLock::new();

thread_local! {
    /// Points to a stack-local `&dyn Fn(&CStr) -> *const c_void` strictly during `init_opengl_context`.
    static GET_PROC_PTR: Cell<*const ()> = const { Cell::new(ptr::null()) };
}

unsafe extern "C" fn mpv_get_proc_address(_ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    if name.is_null() {
        return ptr::null_mut();
    }
    let c_name = unsafe { CStr::from_ptr(name) };
    GET_PROC_PTR.with(|cell| {
        let ptr = cell.get();
        if ptr.is_null() {
            return ptr::null_mut();
        }
        let fn_ref: &&dyn Fn(&CStr) -> *const c_void =
            unsafe { &*(ptr as *const &dyn Fn(&CStr) -> *const c_void) };
        (*fn_ref)(c_name) as *mut c_void
    })
}

unsafe extern "C" fn mpv_render_update_cb(_cb_ctx: *mut c_void) {
    RENDER_DIRTY.store(true, Ordering::Release);
    queue_video_redraw();
}

pub fn queue_video_redraw() {
    if REDRAW_PENDING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    if let Some(lock) = RENDER_NOTIFY_CB.get() {
        if let Ok(guard) = lock.lock() {
            if let Some(cb) = guard.as_ref() {
                cb();
                return;
            }
        }
    }
    REDRAW_PENDING.store(false, Ordering::Release);
}

struct GlFboTarget {
    gl: glow::Context,
    fbo: glow::NativeFramebuffer,
    texture: glow::NativeTexture,
    width: i32,
    height: i32,
    had_active_frame: bool,
}

impl GlFboTarget {
    unsafe fn new(gl: glow::Context) -> Result<Self, String> {
        let fbo = unsafe { gl.create_framebuffer() }?;
        let texture = unsafe { gl.create_texture() }?;
        Ok(Self {
            gl,
            fbo,
            texture,
            width: 0,
            height: 0,
            had_active_frame: false,
        })
    }

    unsafe fn ensure_size(&mut self, w: i32, h: i32) {
        let target_w = w.max(1);
        let target_h = h.max(1);
        if self.width == target_w && self.height == target_h {
            return;
        }
        unsafe {
            self.gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                target_w,
                target_h,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(self.texture),
                0,
            );
        }
        self.width = target_w;
        self.height = target_h;
    }

    unsafe fn destroy(self) {
        unsafe {
            self.gl.delete_framebuffer(self.fbo);
            self.gl.delete_texture(self.texture);
        }
    }
}

struct SavedGlState {
    active_texture: i32,
    texture_2d: i32,
    framebuffer: i32,
    viewport: [i32; 4],
    scissor_enabled: bool,
    scissor_box: [i32; 4],
    blend_enabled: bool,
    program: i32,
    vao: i32,
    array_buffer: i32,
    unpack_alignment: i32,
}

impl SavedGlState {
    unsafe fn capture(gl: &glow::Context) -> Self {
        let mut viewport = [0i32; 4];
        let mut scissor_box = [0i32; 4];
        unsafe {
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
            gl.get_parameter_i32_slice(glow::SCISSOR_BOX, &mut scissor_box);
            Self {
                active_texture: gl.get_parameter_i32(glow::ACTIVE_TEXTURE),
                texture_2d: gl.get_parameter_i32(glow::TEXTURE_BINDING_2D),
                framebuffer: gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING),
                viewport,
                scissor_enabled: gl.is_enabled(glow::SCISSOR_TEST),
                scissor_box,
                blend_enabled: gl.is_enabled(glow::BLEND),
                program: gl.get_parameter_i32(glow::CURRENT_PROGRAM),
                vao: gl.get_parameter_i32(glow::VERTEX_ARRAY_BINDING),
                array_buffer: gl.get_parameter_i32(glow::ARRAY_BUFFER_BINDING),
                unpack_alignment: gl.get_parameter_i32(glow::UNPACK_ALIGNMENT),
            }
        }
    }

    unsafe fn restore(&self, gl: &glow::Context) {
        unsafe {
            gl.bind_framebuffer(
                glow::FRAMEBUFFER,
                NonZeroU32::new(self.framebuffer as u32).map(glow::NativeFramebuffer),
            );
            gl.viewport(
                self.viewport[0],
                self.viewport[1],
                self.viewport[2],
                self.viewport[3],
            );
            if self.scissor_enabled {
                gl.enable(glow::SCISSOR_TEST);
            } else {
                gl.disable(glow::SCISSOR_TEST);
            }
            gl.scissor(
                self.scissor_box[0],
                self.scissor_box[1],
                self.scissor_box[2],
                self.scissor_box[3],
            );
            if self.blend_enabled {
                gl.enable(glow::BLEND);
            } else {
                gl.disable(glow::BLEND);
            }
            gl.use_program(NonZeroU32::new(self.program as u32).map(glow::NativeProgram));
            gl.bind_vertex_array(NonZeroU32::new(self.vao as u32).map(glow::NativeVertexArray));
            gl.bind_buffer(
                glow::ARRAY_BUFFER,
                NonZeroU32::new(self.array_buffer as u32).map(glow::NativeBuffer),
            );
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, self.unpack_alignment);
            gl.active_texture(self.active_texture as u32);
            gl.bind_texture(
                glow::TEXTURE_2D,
                NonZeroU32::new(self.texture_2d as u32).map(glow::NativeTexture),
            );
        }
    }
}

struct ResetGuard;
impl Drop for ResetGuard {
    fn drop(&mut self) {
        GET_PROC_PTR.with(|cell| cell.set(ptr::null()));
    }
}

fn extract_native_display_handles(window: &slint::Window) -> (*mut c_void, *mut c_void) {
    window
        .with_winit_window(|w| {
            let Ok(handle) = w.display_handle() else {
                return (ptr::null_mut(), ptr::null_mut());
            };
            match handle.as_raw() {
                RawDisplayHandle::Wayland(wl) => (wl.display.as_ptr(), ptr::null_mut()),
                RawDisplayHandle::Xlib(xlib) => (
                    ptr::null_mut(),
                    xlib.display.map_or(ptr::null_mut(), |d| d.as_ptr()),
                ),
                _ => (ptr::null_mut(), ptr::null_mut()),
            }
        })
        .unwrap_or((ptr::null_mut(), ptr::null_mut()))
}

pub fn attach_mpv_renderer(
    window: &slint::Window,
    ui_weak: slint::Weak<MainWindow>,
    player: Arc<EmbeddedMpvPlayer>,
) -> Result<(), String> {
    let ui_for_redraw = ui_weak.clone();
    let redraw_cb: RedrawCallback = Arc::new(move || {
        let weak = ui_for_redraw.clone();
        let _ = slint::invoke_from_event_loop(move || {
            REDRAW_PENDING.store(false, Ordering::Release);
            if let Some(ui) = weak.upgrade() {
                ui.window().request_redraw();
            }
        });
    });

    let notify_lock = RENDER_NOTIFY_CB.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = notify_lock.lock() {
        *guard = Some(Arc::clone(&redraw_cb));
    }
    player.set_redraw_callback(redraw_cb);

    let mut target: Option<GlFboTarget> = None;

    window
        .set_rendering_notifier(move |state, graphics_api| {
            let GraphicsAPI::NativeOpenGL { get_proc_address } = graphics_api else {
                if matches!(state, RenderingState::RenderingSetup) {
                    player.report_gl_error(
                        "Le renderer OpenGL FemtoVG est requis pour l'intégration libmpv.".into(),
                    );
                }
                return;
            };

            match state {
                RenderingState::RenderingSetup => unsafe {
                    let gl =
                        glow::Context::from_loader_function_cstr(|name| get_proc_address(name));
                    let fn_ptr_ref: &dyn Fn(&CStr) -> *const c_void = get_proc_address;
                    let stack_addr =
                        (&fn_ptr_ref as *const &dyn Fn(&CStr) -> *const c_void) as *const ();
                    GET_PROC_PTR.with(|cell| cell.set(stack_addr));
                    let _guard = ResetGuard;

                    let (wl_display, x11_display) = ui_weak
                        .upgrade()
                        .map(|ui| extract_native_display_handles(ui.window()))
                        .unwrap_or((ptr::null_mut(), ptr::null_mut()));
                    tracing::debug!(
                        target: "watchr::gl",
                        has_wl_display = !wl_display.is_null(),
                        has_x11_display = !x11_display.is_null(),
                        "Initialisation du contexte OpenGL libmpv"
                    );

                    match player.init_opengl_context(
                        mpv_get_proc_address,
                        mpv_render_update_cb,
                        wl_display,
                        x11_display,
                    ) {
                        Ok(()) => match GlFboTarget::new(gl) {
                            Ok(t) => target = Some(t),
                            Err(err) => player
                                .report_gl_error(format!("Création FBO OpenGL impossible : {err}")),
                        },
                        Err(err) => {
                            player.report_gl_error(err);
                        }
                    }
                },
                RenderingState::BeforeRendering => {
                    REDRAW_PENDING.store(false, Ordering::Release);
                    let Some(t) = target.as_mut() else {
                        return;
                    };
                    let active = player.has_active_playback();
                    let dirty = RENDER_DIRTY.swap(false, Ordering::AcqRel);

                    if !active {
                        if t.had_active_frame {
                            t.had_active_frame = false;
                            if let Some(ui) = ui_weak.upgrade() {
                                ui.set_video_frame(slint::Image::default());
                            }
                        }
                        if dirty {
                            unsafe {
                                player.render_opengl(0, 1, 1, true);
                            }
                        }
                        return;
                    }

                    let Some(ui) = ui_weak.upgrade() else {
                        return;
                    };
                    let size = ui.window().size();
                    let w = (size.width as i32).max(1);
                    let h = (size.height as i32).max(1);
                    if !should_render_frame(dirty, t.had_active_frame, t.width, t.height, w, h) {
                        return;
                    }

                    unsafe {
                        let saved = SavedGlState::capture(&t.gl);
                        t.ensure_size(w, h);
                        player.render_opengl(
                            t.fbo.0.get() as c_int,
                            t.width as c_int,
                            t.height as c_int,
                            false,
                        );
                        saved.restore(&t.gl);

                        let builder = BorrowedOpenGLTextureBuilder::new_gl_2d_rgba_texture(
                            t.texture.0,
                            [t.width as u32, t.height as u32].into(),
                        )
                        .origin(BorrowedOpenGLTextureOrigin::BottomLeft);
                        let image = builder.build();
                        t.had_active_frame = true;
                        ui.set_video_frame(image);
                    }
                }
                RenderingState::AfterRendering => {}
                RenderingState::RenderingTeardown => unsafe {
                    RENDER_DIRTY.store(false, Ordering::Release);
                    REDRAW_PENDING.store(false, Ordering::Release);
                    if let Some(lock) = RENDER_NOTIFY_CB.get() {
                        if let Ok(mut guard) = lock.lock() {
                            *guard = None;
                        }
                    }
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_video_frame(slint::Image::default());
                    }
                    player.destroy_opengl_context();
                    if let Some(t) = target.take() {
                        t.destroy();
                    }
                },
                _ => {}
            }
        })
        .map_err(|e| format!("Impossible d'attacher le renderer OpenGL Slint : {e:?}"))
}

fn should_render_frame(
    dirty: bool,
    had_active_frame: bool,
    cur_w: i32,
    cur_h: i32,
    target_w: i32,
    target_h: i32,
) -> bool {
    dirty || !had_active_frame || cur_w != target_w || cur_h != target_h
}

#[cfg(test)]
mod tests {
    use super::should_render_frame;

    #[test]
    fn skips_idle_gl_render_when_clean_and_same_size() {
        assert!(!should_render_frame(false, true, 1280, 720, 1280, 720));
        assert!(should_render_frame(true, true, 1280, 720, 1280, 720));
        assert!(should_render_frame(false, false, 1280, 720, 1280, 720));
        assert!(should_render_frame(false, true, 1280, 720, 1920, 1080));
    }
}
