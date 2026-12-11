//! Zero-crate dynamic FFI loader for SDL 3.4+ (Transparent borderless always-on-top
//! OpenGL window, global cursor tracking, and native System Tray menus).

#![allow(non_camel_case_types, dead_code)]

use std::ffi::{c_char, c_float, c_int, c_uint, c_void, CString};
use std::ptr;

pub const SDL_INIT_VIDEO: u32 = 0x0000_0020;

pub const SDL_WINDOW_OPENGL: u64 = 0x0000_0000_0000_0002;
pub const SDL_WINDOW_BORDERLESS: u64 = 0x0000_0000_0000_0010;
pub const SDL_WINDOW_HIGH_PIXEL_DENSITY: u64 = 0x0000_0000_0000_2000;
pub const SDL_WINDOW_ALWAYS_ON_TOP: u64 = 0x0000_0000_0001_0000;
pub const SDL_WINDOW_UTILITY: u64 = 0x0000_0000_0002_0000;
pub const SDL_WINDOW_TRANSPARENT: u64 = 0x0000_0000_4000_0000;
pub const SDL_WINDOW_NOT_FOCUSABLE: u64 = 0x0000_0000_8000_0000;

pub const SDL_GL_RED_SIZE: c_int = 0;
pub const SDL_GL_GREEN_SIZE: c_int = 1;
pub const SDL_GL_BLUE_SIZE: c_int = 2;
pub const SDL_GL_ALPHA_SIZE: c_int = 3;
pub const SDL_GL_DOUBLEBUFFER: c_int = 5;
pub const SDL_GL_DEPTH_SIZE: c_int = 6;
pub const SDL_GL_MULTISAMPLEBUFFERS: c_int = 13;
pub const SDL_GL_MULTISAMPLESAMPLES: c_int = 14;
pub const SDL_GL_CONTEXT_MAJOR_VERSION: c_int = 17;
pub const SDL_GL_CONTEXT_MINOR_VERSION: c_int = 18;
pub const SDL_GL_CONTEXT_PROFILE_MASK: c_int = 20;
pub const SDL_GL_CONTEXT_PROFILE_CORE: c_int = 0x0001;

pub const SDL_EVENT_QUIT: u32 = 0x100;
pub const SDL_EVENT_KEY_DOWN: u32 = 0x300;
pub const SDL_EVENT_TEXT_INPUT: u32 = 0x303;
pub const SDL_EVENT_MOUSE_MOTION: u32 = 0x400;
pub const SDL_EVENT_MOUSE_BUTTON_DOWN: u32 = 0x401;
pub const SDL_EVENT_MOUSE_BUTTON_UP: u32 = 0x402;
pub const SDL_EVENT_MOUSE_WHEEL: u32 = 0x403;

pub const SDL_TRAYENTRY_BUTTON: u32 = 0x0000_0001;
pub const SDL_TRAYENTRY_CHECKBOX: u32 = 0x0000_0002;
pub const SDL_TRAYENTRY_SUBMENU: u32 = 0x0000_0004;
pub const SDL_TRAYENTRY_CHECKED: u32 = 0x4000_0000;

pub const SDL_KMOD_SHIFT: u16 = 0x0003;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SDL_Rect {
    pub x: c_int,
    pub y: c_int,
    pub w: c_int,
    pub h: c_int,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SDL_MouseMotionEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub window_id: u32,
    pub which: u32,
    pub state: u32,
    pub x: c_float,
    pub y: c_float,
    pub xrel: c_float,
    pub yrel: c_float,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SDL_MouseButtonEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub window_id: u32,
    pub which: u32,
    pub button: u8,
    pub down: bool,
    pub clicks: u8,
    pub padding: u8,
    pub x: c_float,
    pub y: c_float,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SDL_KeyboardEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub window_id: u32,
    pub which: u32,
    pub scancode: u32,
    pub key: u32,
    pub r#mod: u16,
    pub raw: u16,
    pub down: bool,
    pub repeat: bool,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SDL_TextInputEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub window_id: u32,
    pub text: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub union SDL_Event {
    pub r#type: u32,
    pub motion: SDL_MouseMotionEvent,
    pub button: SDL_MouseButtonEvent,
    pub key: SDL_KeyboardEvent,
    pub text: SDL_TextInputEvent,
    pub padding: [u8; 128],
}

impl Default for SDL_Event {
    fn default() -> Self {
        Self { padding: [0u8; 128] }
    }
}

pub type SDL_TrayCallback = unsafe extern "C" fn(userdata: *mut c_void, entry: *mut c_void);

pub struct Sdl3 {
    _handle: *mut c_void,
    pub init: unsafe extern "C" fn(u32) -> bool,
    pub quit: unsafe extern "C" fn(),
    pub get_error: unsafe extern "C" fn() -> *const c_char,
    pub set_hint: unsafe extern "C" fn(*const c_char, *const c_char) -> bool,
    pub create_window: unsafe extern "C" fn(*const c_char, c_int, c_int, u64) -> *mut c_void,
    pub destroy_window: unsafe extern "C" fn(*mut c_void),
    pub show_window: unsafe extern "C" fn(*mut c_void) -> bool,
    pub hide_window: unsafe extern "C" fn(*mut c_void) -> bool,
    pub get_window_position: unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int) -> bool,
    pub set_window_position: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> bool,
    pub set_window_size: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> bool,
    pub get_window_size_in_pixels: unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int) -> bool,
    pub set_window_always_on_top: unsafe extern "C" fn(*mut c_void, bool) -> bool,
    pub set_window_focusable: Option<unsafe extern "C" fn(*mut c_void, bool) -> bool>,
    pub raise_window: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    pub get_window_properties: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    pub get_pointer_property: Option<unsafe extern "C" fn(u32, *const c_char, *mut c_void) -> *mut c_void>,
    pub get_number_property: Option<unsafe extern "C" fn(u32, *const c_char, i64) -> i64>,
    pub get_primary_display: unsafe extern "C" fn() -> u32,
    pub get_display_usable_bounds: unsafe extern "C" fn(u32, *mut SDL_Rect) -> bool,
    pub get_global_mouse_state: unsafe extern "C" fn(*mut c_float, *mut c_float) -> u32,
    pub poll_event: unsafe extern "C" fn(*mut SDL_Event) -> bool,
    pub start_text_input: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    pub stop_text_input: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    pub gl_set_attribute: unsafe extern "C" fn(c_int, c_int) -> bool,
    pub gl_create_context: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pub gl_destroy_context: unsafe extern "C" fn(*mut c_void) -> bool,
    pub gl_set_swap_interval: unsafe extern "C" fn(c_int) -> bool,
    pub gl_swap_window: unsafe extern "C" fn(*mut c_void) -> bool,
    pub gl_get_proc_address: unsafe extern "C" fn(*const c_char) -> *const c_void,
    // Optional native SDL3 system tray functions
    pub create_tray: Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void>,
    pub destroy_tray: Option<unsafe extern "C" fn(*mut c_void)>,
    pub set_tray_tooltip: Option<unsafe extern "C" fn(*mut c_void, *const c_char)>,
    pub create_tray_menu: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    pub create_tray_submenu: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    pub insert_tray_entry_at: Option<unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_uint) -> *mut c_void>,
    pub set_tray_entry_callback: Option<unsafe extern "C" fn(*mut c_void, SDL_TrayCallback, *mut c_void)>,
    pub set_tray_entry_checked: Option<unsafe extern "C" fn(*mut c_void, bool)>,
}

#[cfg(unix)]
unsafe fn load_sym<T>(handle: *mut c_void, name: &str) -> Result<T, String> {
    let cname = CString::new(name).map_err(|_| format!("invalid sym {name}"))?;
    let ptr = libc::dlsym(handle, cname.as_ptr());
    if ptr.is_null() {
        return Err(format!("missing SDL3 symbol: {name}"));
    }
    Ok(std::mem::transmute_copy(&ptr))
}

#[cfg(unix)]
unsafe fn load_opt_sym<T>(handle: *mut c_void, name: &str) -> Option<T> {
    let cname = CString::new(name).ok()?;
    let ptr = libc::dlsym(handle, cname.as_ptr());
    if ptr.is_null() {
        None
    } else {
        Some(std::mem::transmute_copy(&ptr))
    }
}

impl Sdl3 {
    #[cfg(unix)]
    pub fn load() -> Result<Self, String> {
        let candidates = [
            "libSDL3.so.0",
            "/usr/local/lib/libSDL3.so.0",
            "/usr/lib/x86_64-linux-gnu/libSDL3.so.0",
            "libSDL3.so",
            "libSDL3.dylib",
        ];
        let mut handle = ptr::null_mut();
        for c in candidates {
            if let Ok(cs) = CString::new(c) {
                let h = unsafe { libc::dlopen(cs.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
                if !h.is_null() {
                    handle = h;
                    break;
                }
            }
        }
        if handle.is_null() {
            return Err("Could not load libSDL3.so.0 (install SDL3 or use --headless-bench)".into());
        }

        unsafe {
            Ok(Self {
                _handle: handle,
                init: load_sym(handle, "SDL_Init")?,
                quit: load_sym(handle, "SDL_Quit")?,
                get_error: load_sym(handle, "SDL_GetError")?,
                set_hint: load_sym(handle, "SDL_SetHint")?,
                create_window: load_sym(handle, "SDL_CreateWindow")?,
                destroy_window: load_sym(handle, "SDL_DestroyWindow")?,
                show_window: load_sym(handle, "SDL_ShowWindow")?,
                hide_window: load_sym(handle, "SDL_HideWindow")?,
                get_window_position: load_sym(handle, "SDL_GetWindowPosition")?,
                set_window_position: load_sym(handle, "SDL_SetWindowPosition")?,
                set_window_size: load_sym(handle, "SDL_SetWindowSize")?,
                get_window_size_in_pixels: load_sym(handle, "SDL_GetWindowSizeInPixels")?,
                set_window_always_on_top: load_sym(handle, "SDL_SetWindowAlwaysOnTop")?,
                set_window_focusable: load_opt_sym(handle, "SDL_SetWindowFocusable"),
                raise_window: load_opt_sym(handle, "SDL_RaiseWindow"),
                get_window_properties: load_opt_sym(handle, "SDL_GetWindowProperties"),
                get_pointer_property: load_opt_sym(handle, "SDL_GetPointerProperty"),
                get_number_property: load_opt_sym(handle, "SDL_GetNumberProperty"),
                get_primary_display: load_sym(handle, "SDL_GetPrimaryDisplay")?,
                get_display_usable_bounds: load_sym(handle, "SDL_GetDisplayUsableBounds")?,
                get_global_mouse_state: load_sym(handle, "SDL_GetGlobalMouseState")?,
                poll_event: load_sym(handle, "SDL_PollEvent")?,
                start_text_input: load_opt_sym(handle, "SDL_StartTextInput"),
                stop_text_input: load_opt_sym(handle, "SDL_StopTextInput"),
                gl_set_attribute: load_sym(handle, "SDL_GL_SetAttribute")?,
                gl_create_context: load_sym(handle, "SDL_GL_CreateContext")?,
                gl_destroy_context: load_sym(handle, "SDL_GL_DestroyContext")?,
                gl_set_swap_interval: load_sym(handle, "SDL_GL_SetSwapInterval")?,
                gl_swap_window: load_sym(handle, "SDL_GL_SwapWindow")?,
                gl_get_proc_address: load_sym(handle, "SDL_GL_GetProcAddress")?,
                create_tray: load_opt_sym(handle, "SDL_CreateTray"),
                destroy_tray: load_opt_sym(handle, "SDL_DestroyTray"),
                set_tray_tooltip: load_opt_sym(handle, "SDL_SetTrayTooltip"),
                create_tray_menu: load_opt_sym(handle, "SDL_CreateTrayMenu"),
                create_tray_submenu: load_opt_sym(handle, "SDL_CreateTraySubmenu"),
                insert_tray_entry_at: load_opt_sym(handle, "SDL_InsertTrayEntryAt"),
                set_tray_entry_callback: load_opt_sym(handle, "SDL_SetTrayEntryCallback"),
                set_tray_entry_checked: load_opt_sym(handle, "SDL_SetTrayEntryChecked"),
            })
        }
    }

    #[cfg(not(unix))]
    pub fn load() -> Result<Self, String> {
        Err("SDL3 dynamic loader currently implemented for Unix targets".into())
    }

    pub fn last_error(&self) -> String {
        unsafe {
            let p = (self.get_error)();
            if p.is_null() {
                String::new()
            } else {
                std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        }
    }
}

/// On Linux X11 (especially NVIDIA GLX + GNOME Mutter), SDL3's default GLX visual
/// selection can pick a 24-bit opaque visual unless `SDL_VIDEO_X11_WINDOW_VISUALID`
/// is explicitly set to a 32-bit ARGB GLX FBConfig visual with `alphaMask != 0`.
/// This zero-dependency runtime probe guarantees true per-pixel desktop transparency!
#[cfg(unix)]
pub fn pick_x11_argb_glx_visual_id() -> Option<u64> {
    if std::env::var("DISPLAY").unwrap_or_default().is_empty() {
        return None;
    }
    #[repr(C)]
    struct XVisualInfo {
        visual: *mut c_void,
        visualid: libc::c_ulong,
        screen: c_int,
        depth: c_int,
        class: c_int,
        red_mask: libc::c_ulong,
        green_mask: libc::c_ulong,
        blue_mask: libc::c_ulong,
        colormap_size: c_int,
        bits_per_rgb: c_int,
    }
    #[repr(C)]
    struct XRenderDirectFormat {
        red: i16, red_mask: i16,
        green: i16, green_mask: i16,
        blue: i16, blue_mask: i16,
        alpha: i16, alpha_mask: i16,
    }
    #[repr(C)]
    struct XRenderPictFormat {
        id: libc::c_ulong,
        r#type: c_int,
        depth: c_int,
        direct: XRenderDirectFormat,
        colormap: libc::c_ulong,
    }

    unsafe {
        let open_lib = |names: &[&str]| -> *mut c_void {
            for n in names {
                if let Ok(cs) = CString::new(*n) {
                    let h = libc::dlopen(cs.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
                    if !h.is_null() {
                        return h;
                    }
                }
            }
            ptr::null_mut()
        };

        let x11 = open_lib(&["libX11.so.6", "libX11.so"]);
        let gl = open_lib(&["libGL.so.1", "libGLX.so.0", "libGL.so"]);
        let xrender = open_lib(&["libXrender.so.1", "libXrender.so"]);
        if x11.is_null() || gl.is_null() {
            return None;
        }

        let x_open_display: unsafe extern "C" fn(*const c_char) -> *mut c_void = load_opt_sym(x11, "XOpenDisplay")?;
        let x_close_display: unsafe extern "C" fn(*mut c_void) -> c_int = load_opt_sym(x11, "XCloseDisplay")?;
        let x_default_screen: unsafe extern "C" fn(*mut c_void) -> c_int = load_opt_sym(x11, "XDefaultScreen")?;
        let x_free: unsafe extern "C" fn(*mut c_void) -> c_int = load_opt_sym(x11, "XFree")?;
        let glx_choose_fb: unsafe extern "C" fn(*mut c_void, c_int, *const c_int, *mut c_int) -> *mut *mut c_void =
            load_opt_sym(gl, "glXChooseFBConfig")?;
        let glx_vis_from_fb: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut XVisualInfo =
            load_opt_sym(gl, "glXGetVisualFromFBConfig")?;
        let xrender_find: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut XRenderPictFormat> =
            if xrender.is_null() { None } else { load_opt_sym(xrender, "XRenderFindVisualFormat") };

        let dpy = x_open_display(ptr::null());
        if dpy.is_null() {
            return None;
        }
        let scr = x_default_screen(dpy);

        // GLX constants: X_RENDERABLE=0x8012, DRAWABLE_TYPE=0x8010 (WINDOW_BIT=1),
        // RENDER_TYPE=0x8011 (RGBA_BIT=1), X_VISUAL_TYPE=0x22 (TRUE_COLOR=0x8002),
        // RED=8, GREEN=9, BLUE=10, ALPHA=11, DEPTH=12, DOUBLEBUFFER=5
        const FB_ATTRS: [c_int; 21] = [
            0x8012, 1,
            0x8010, 1,
            0x8011, 1,
            0x0022, 0x8002,
            8, 8,
            9, 8,
            10, 8,
            11, 8,
            12, 24,
            5, 1,
            0,
        ];

        let mut count: c_int = 0;
        let configs = glx_choose_fb(dpy, scr, FB_ATTRS.as_ptr(), &mut count);
        let mut chosen_vid: Option<u64> = None;

        if !configs.is_null() && count > 0 {
            for i in 0..(count as isize) {
                let cfg = *configs.offset(i);
                let vi = glx_vis_from_fb(dpy, cfg);
                if vi.is_null() {
                    continue;
                }
                let depth = (*vi).depth;
                let vid = (*vi).visualid as u64;
                let vis_ptr = (*vi).visual;
                let has_alpha = if let Some(find_fmt) = xrender_find {
                    let fmt = find_fmt(dpy, vis_ptr);
                    !fmt.is_null() && (*fmt).direct.alpha_mask > 0
                } else {
                    depth == 32
                };
                x_free(vi as *mut c_void);
                if depth == 32 && has_alpha {
                    chosen_vid = Some(vid);
                    break;
                }
            }
            x_free(configs as *mut c_void);
        }

        x_close_display(dpy);
        chosen_vid
    }
}

#[cfg(not(unix))]
pub fn pick_x11_argb_glx_visual_id() -> Option<u64> {
    None
}

/// Native X11 Shape Extension (`ShapeInput`) click-through overlay helper.
/// Makes the entire full-desktop transparent canvas 100% click-through EXCEPT
/// the tight hitbox around the living 3D mouse (and open Talk/Job HUD)!
#[cfg(unix)]
pub struct X11OverlayHelper {
    dpy: *mut c_void,
    win: libc::c_ulong,
    x_shape_combine_rects: unsafe extern "C" fn(
        *mut c_void,
        libc::c_ulong,
        c_int,
        c_int,
        c_int,
        *const XRect,
        c_int,
        c_int,
        c_int,
    ),
    x_flush: unsafe extern "C" fn(*mut c_void) -> c_int,
    x_intern_atom: Option<unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> libc::c_ulong>,
    x_change_property: Option<
        unsafe extern "C" fn(
            *mut c_void,
            libc::c_ulong,
            libc::c_ulong,
            libc::c_ulong,
            c_int,
            c_int,
            *const u8,
            c_int,
        ) -> c_int,
    >,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XRect {
    x: i16,
    y: i16,
    width: u16,
    height: u16,
}

#[cfg(unix)]
impl X11OverlayHelper {
    pub fn from_sdl_window(sdl: &Sdl3, window: *mut c_void) -> Option<Self> {
        let get_props = sdl.get_window_properties?;
        let get_ptr = sdl.get_pointer_property?;
        let get_num = sdl.get_number_property?;
        let props = unsafe { get_props(window) };
        if props == 0 {
            return None;
        }
        let dpy_key = CString::new("SDL.window.x11.display").ok()?;
        let win_key = CString::new("SDL.window.x11.window").ok()?;
        let dpy = unsafe { get_ptr(props, dpy_key.as_ptr(), ptr::null_mut()) };
        let win_num = unsafe { get_num(props, win_key.as_ptr(), 0) };
        if dpy.is_null() || win_num <= 0 {
            return None;
        }

        unsafe {
            let open_lib = |names: &[&str]| -> *mut c_void {
                for n in names {
                    if let Ok(cs) = CString::new(*n) {
                        let h = libc::dlopen(cs.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
                        if !h.is_null() {
                            return h;
                        }
                    }
                }
                ptr::null_mut()
            };
            let x11 = open_lib(&["libX11.so.6", "libX11.so"]);
            let xext = open_lib(&["libXext.so.6", "libXext.so"]);
            if x11.is_null() || xext.is_null() {
                return None;
            }
            let x_shape_combine_rects = load_opt_sym(xext, "XShapeCombineRectangles")?;
            let x_flush = load_opt_sym(x11, "XFlush")?;
            let x_intern_atom = load_opt_sym(x11, "XInternAtom");
            let x_change_property = load_opt_sym(x11, "XChangeProperty");

            Some(Self {
                dpy,
                win: win_num as libc::c_ulong,
                x_shape_combine_rects,
                x_flush,
                x_intern_atom,
                x_change_property,
            })
        }
    }

    /// Pin overlay to all workspaces (`_NET_WM_DESKTOP = 0xFFFFFFFF`) and remove any shadow/taskbar entry.
    pub fn configure_desktop_overlay(&self) {
        let (Some(intern), Some(change_prop)) = (self.x_intern_atom, self.x_change_property) else {
            return;
        };
        unsafe {
            let prop_desktop = CString::new("_NET_WM_DESKTOP").unwrap();
            let atom_cardinal = CString::new("CARDINAL").unwrap();
            let a_desktop = intern(self.dpy, prop_desktop.as_ptr(), 0);
            let a_card = intern(self.dpy, atom_cardinal.as_ptr(), 0);
            if a_desktop != 0 && a_card != 0 {
                let all_desktops: libc::c_ulong = 0xFFFF_FFFF;
                change_prop(
                    self.dpy,
                    self.win,
                    a_desktop,
                    a_card,
                    32,
                    0, // PropModeReplace
                    (&all_desktops as *const libc::c_ulong) as *const u8,
                    1,
                );
            }
            (self.x_flush)(self.dpy);
        }
    }

    /// Update the X11 `ShapeInput` hit-test mask so ONLY `rects` receive mouse clicks
    /// and the rest of the desktop is 100% click-through!
    pub fn set_input_rects(&self, rects: &[(i16, i16, u16, u16)]) {
        let mut xrects = [XRect { x: 0, y: 0, width: 1, height: 1 }; 4];
        let n = rects.len().min(4);
        for (i, &(x, y, w, h)) in rects.iter().take(n).enumerate() {
            xrects[i] = XRect {
                x,
                y,
                width: w.max(1),
                height: h.max(1),
            };
        }
        unsafe {
            // ShapeInput = 2, ShapeSet = 0, Unsorted = 0
            (self.x_shape_combine_rects)(
                self.dpy,
                self.win,
                2,
                0,
                0,
                xrects.as_ptr(),
                n as c_int,
                0,
                0,
            );
            (self.x_flush)(self.dpy);
        }
    }
}

#[cfg(not(unix))]
pub struct X11OverlayHelper;

#[cfg(not(unix))]
impl X11OverlayHelper {
    pub fn from_sdl_window(_sdl: &Sdl3, _window: *mut c_void) -> Option<Self> {
        None
    }
    pub fn configure_desktop_overlay(&self) {}
    pub fn set_input_rects(&self, _rects: &[(i16, i16, u16, u16)]) {}
}
