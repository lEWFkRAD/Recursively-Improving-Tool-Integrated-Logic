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
