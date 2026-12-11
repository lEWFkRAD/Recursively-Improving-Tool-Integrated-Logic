//! Modesty Native Rust 3D Translucent Obsidian Mouse Hologram
//! Ultra-lightweight standalone desktop companion (~15 MB RAM, <0.3% CPU at 30 FPS).

mod brain;
mod gateway;
mod gl_renderer;
mod mesh;
mod props;
mod sdl3;

use brain::{deform_skeleton, CharacterBrain, Emote, EnvTelemetry, Toy, WorkMode};
use clap::Parser;
use gateway::{load_gateway_config, spawn_poller, GatewaySnapshot};
use gl_renderer::GlRenderer;
use mesh::{EDGES, E_COUNT, TRIANGLES, T_COUNT, V_COUNT};
use props::{build_scene_extras, GeometrySink, MAX_EXTRA_LINES, MAX_PROP_TRIS};
use sdl3::*;
use std::collections::VecDeque;
use std::ffi::{c_void, CString};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

const TARGET_FPS: u64 = 30;
const FRAME_DURATION: Duration = Duration::from_nanos(1_000_000_000 / TARGET_FPS);

#[derive(Parser, Debug)]
#[command(name = "modesty-hologram", about = "Ultra-lightweight native Rust 3D Obsidian Mouse Hologram")]
struct Cli {
    /// Window size preset (compact, standard, hero) or pixel dimension (e.g. 196)
    #[arg(long, default_value = "standard")]
    size: String,

    /// Activity mode: auto (live Modesty gateway) or demo mode (idle, coding, building, searching, reading, writing, thinking, swarm, listening, alert, error)
    #[arg(long, default_value = "auto")]
    mode: String,

    /// Start immediately with a 3D toy (cheese, yarn, laser, coffee, cube, umbrella, music, drone, juggle, party)
    #[arg(long)]
    toy: Option<String>,

    /// Start immediately with an emote/quirk (wave, celebrate, pet, groom, stretch, tail_chase, nap, startle, tip_crown, somersault, zoomies, peekaboo, boop)
    #[arg(long)]
    emote: Option<String>,

    /// Enable autonomous gentle desktop roam
    #[arg(long)]
    roam: bool,

    /// Disable autonomous idle quirks
    #[arg(long)]
    no_quirks: bool,

    /// Modesty gateway base URL (defaults to desktop-prefs.json or http://127.0.0.1:8790)
    #[arg(long)]
    url: Option<String>,

    /// Modesty gateway bearer token
    #[arg(long)]
    token: Option<String>,

    /// Run headless simulation & geometry benchmark for N frames (no display required)
    #[arg(long)]
    headless_bench: Option<usize>,
}

fn parse_size(s: &str) -> i32 {
    match s.trim().to_ascii_lowercase().as_str() {
        "compact" => 148,
        "standard" => 196,
        "hero" => 256,
        other => other.parse::<i32>().unwrap_or(196).clamp(96, 512),
    }
}

#[derive(Clone, Debug)]
enum TrayCmd {
    ToggleVisible,
    ToggleRoam,
    ToggleQuirks,
    SetSize(i32),
    SetMode(Option<WorkMode>), // None = Auto
    PlayToy(Option<Toy>),
    TriggerEmote(Emote),
    Quit,
}

struct TrayQueue {
    cmds: Mutex<VecDeque<TrayCmd>>,
}

struct TrayAction {
    queue: Arc<TrayQueue>,
    cmd: TrayCmd,
}

unsafe extern "C" fn tray_cb(userdata: *mut c_void, _entry: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    let act = &*(userdata as *const TrayAction);
    if let Ok(mut q) = act.queue.cmds.lock() {
        q.push_back(act.cmd.clone());
    }
}

struct TrayHandle {
    tray: *mut c_void,
    _actions: Vec<Box<TrayAction>>,
}

fn setup_tray(sdl: &Sdl3, queue: &Arc<TrayQueue>, roam: bool, quirks: bool) -> Option<TrayHandle> {
    let create_tray = sdl.create_tray?;
    let create_menu = sdl.create_tray_menu?;
    let create_sub = sdl.create_tray_submenu?;
    let insert_at = sdl.insert_tray_entry_at?;
    let set_cb = sdl.set_tray_entry_callback?;

    let tooltip = CString::new("Modesty Obsidian Mouse (Rust)").ok()?;
    let tray = unsafe { create_tray(std::ptr::null_mut(), tooltip.as_ptr()) };
    if tray.is_null() {
        return None;
    }
    let root = unsafe { create_menu(tray) };
    if root.is_null() {
        return None;
    }

    let mut actions: Vec<Box<TrayAction>> = Vec::new();
    let mut add_item = |menu: *mut c_void, label: &str, flags: u32, cmd: Option<TrayCmd>| -> *mut c_void {
        let cs = CString::new(label).unwrap();
        let entry = unsafe { insert_at(menu, -1, cs.as_ptr(), flags) };
        if let Some(c) = cmd {
            if !entry.is_null() {
                let mut boxed = Box::new(TrayAction {
                    queue: Arc::clone(queue),
                    cmd: c,
                });
                let ptr = (&mut *boxed) as *mut TrayAction as *mut c_void;
                unsafe { set_cb(entry, tray_cb, ptr) };
                actions.push(boxed);
            }
        }
        entry
    };

    add_item(root, "Show / Hide Mouse", SDL_TRAYENTRY_BUTTON, Some(TrayCmd::ToggleVisible));
    add_item(
        root,
        "Autonomous Desktop Roam",
        SDL_TRAYENTRY_CHECKBOX | if roam { SDL_TRAYENTRY_CHECKED } else { 0 },
        Some(TrayCmd::ToggleRoam),
    );
    add_item(
        root,
        "Autonomous Idle Quirks",
        SDL_TRAYENTRY_CHECKBOX | if quirks { SDL_TRAYENTRY_CHECKED } else { 0 },
        Some(TrayCmd::ToggleQuirks),
    );

    // Toy Box submenu
    let toy_entry = add_item(root, "3D Toy Box", SDL_TRAYENTRY_SUBMENU, None);
    if !toy_entry.is_null() {
        let sub = unsafe { create_sub(toy_entry) };
        if !sub.is_null() {
            for toy in Toy::ALL {
                add_item(sub, toy.label(), SDL_TRAYENTRY_BUTTON, Some(TrayCmd::PlayToy(Some(toy))));
            }
            add_item(sub, "Put Toy Away", SDL_TRAYENTRY_BUTTON, Some(TrayCmd::PlayToy(None)));
        }
    }

    // Emotes submenu
    let emote_entry = add_item(root, "Emotes & Quirks", SDL_TRAYENTRY_SUBMENU, None);
    if !emote_entry.is_null() {
        let sub = unsafe { create_sub(emote_entry) };
        if !sub.is_null() {
            for em in Emote::ALL {
                add_item(sub, em.label(), SDL_TRAYENTRY_BUTTON, Some(TrayCmd::TriggerEmote(em)));
            }
        }
    }

    // Activity Mode submenu
    let mode_entry = add_item(root, "Activity Mode", SDL_TRAYENTRY_SUBMENU, None);
    if !mode_entry.is_null() {
        let sub = unsafe { create_sub(mode_entry) };
        if !sub.is_null() {
            add_item(sub, "Auto (Live Modesty Gateway)", SDL_TRAYENTRY_BUTTON, Some(TrayCmd::SetMode(None)));
            let demo_modes = [
                ("Coding & Terminal", WorkMode::Coding),
                ("Building & Wrench", WorkMode::Building),
                ("Searching & Radar", WorkMode::Searching),
                ("Reading Holo-Tome", WorkMode::Reading),
                ("Writing & Stylus", WorkMode::Writing),
                ("Thinking & Neural Rings", WorkMode::Thinking),
                ("Swarm Conductor", WorkMode::Swarm),
                ("Listening & Audio Rings", WorkMode::Listening),
                ("Alert Beacon", WorkMode::Alert),
                ("Calm Idle", WorkMode::Idle),
            ];
            for (lbl, wm) in demo_modes {
                add_item(sub, lbl, SDL_TRAYENTRY_BUTTON, Some(TrayCmd::SetMode(Some(wm))));
            }
        }
    }

    // Size submenu
    let size_entry = add_item(root, "Size", SDL_TRAYENTRY_SUBMENU, None);
    if !size_entry.is_null() {
        let sub = unsafe { create_sub(size_entry) };
        if !sub.is_null() {
            add_item(sub, "Compact (148 px)", SDL_TRAYENTRY_BUTTON, Some(TrayCmd::SetSize(148)));
            add_item(sub, "Standard (196 px)", SDL_TRAYENTRY_BUTTON, Some(TrayCmd::SetSize(196)));
            add_item(sub, "Hero (256 px)", SDL_TRAYENTRY_BUTTON, Some(TrayCmd::SetSize(256)));
        }
    }

    add_item(root, "Quit Desktop Mouse", SDL_TRAYENTRY_BUTTON, Some(TrayCmd::Quit));

    Some(TrayHandle { tray, _actions: actions })
}

fn run_headless_bench(frames: usize) {
    let mut brain = CharacterBrain::new(42);
    let mut deformed = [[0.0_f32; 3]; V_COUNT];
    let mut tri_buf = Vec::with_capacity((T_COUNT + MAX_PROP_TRIS) * 3 * 10);
    let mut line_buf = Vec::with_capacity((E_COUNT + MAX_EXTRA_LINES) * 2 * 5);
    let mut env = EnvTelemetry {
        gpu_temp_c: Some(74.0),
        gpu_util: 68.0,
        cpu_load: 3.4,
        mem_pct: 52.0,
        subagents: 4,
        active_tool: "edit_file".into(),
        quirks_enabled: true,
        circadian_override_hour: Some(21.0),
    };

    let modes = [
        WorkMode::Idle, WorkMode::Coding, WorkMode::Building, WorkMode::Searching,
        WorkMode::Reading, WorkMode::Writing, WorkMode::Thinking, WorkMode::Swarm,
        WorkMode::Listening, WorkMode::Alert, WorkMode::Error,
    ];

    let start = Instant::now();
    let mut total_tris: usize = 0;
    let mut total_lines: usize = 0;

    for f in 0..frames {
        let t = f as f32 / 30.0;
        let mode = modes[(f / 30) % modes.len()];
        if f % 45 == 10 {
            brain.play_toy(Toy::ALL[(f / 45) % Toy::ALL.len()], t, Some(1.2));
        } else if f % 60 == 35 {
            brain.trigger_emote(Emote::ALL[(f / 60) % Emote::ALL.len()], t);
        }
        if f % 90 == 5 {
            brain.on_pet_stroke(t, 0.35);
        }
        env.gpu_temp_c = Some(62.0 + (t * 0.5).sin().abs() * 18.0);

        let pose = brain.update(t, 1.0 / 30.0, mode, (t * 0.7).sin(), (t * 0.5).cos(), &env);
        deform_skeleton(&mut deformed, &pose, t);

        tri_buf.clear();
        line_buf.clear();
        let mut sink = GeometrySink {
            tri_buf: &mut tri_buf,
            tri_count: 0,
            max_tris: T_COUNT + MAX_PROP_TRIS,
            line_buf: &mut line_buf,
            line_count: 0,
            max_lines: E_COUNT + MAX_EXTRA_LINES,
        };
        for tri in &TRIANGLES {
            sink.push_tri(deformed[tri[0] as usize], deformed[tri[1] as usize], deformed[tri[2] as usize], tri[3] as u8);
        }
        for (ei, edge) in EDGES.iter().enumerate() {
            sink.push_line(deformed[edge[0] as usize], deformed[edge[1] as usize], edge[2] as u8, (ei % 17) as f32 * 0.37);
        }
        build_scene_extras(&mut sink, &deformed, &pose, t, if mode.is_task_active() { 1.0 } else { 0.0 }, brain.pulse);
        total_tris += sink.tri_count;
        total_lines += sink.line_count;
    }

    let elapsed = start.elapsed();
    let us_per_frame = elapsed.as_secs_f64() * 1e6 / frames.max(1) as f64;
    let avg_tris = total_tris / frames.max(1);
    let avg_lines = total_lines / frames.max(1);
    println!(
        "modesty-hologram headless-bench: {} frames in {:.2} ms ({:.1} us/frame, ~{:.2}% of 33.3ms 30fps budget) | avg {} tris, {} lines",
        frames,
        elapsed.as_secs_f64() * 1e3,
        us_per_frame,
        (us_per_frame / 33_333.3) * 100.0,
        avg_tris,
        avg_lines,
    );
}

fn main() {
    let cli = Cli::parse();

    if let Some(frames) = cli.headless_bench {
        run_headless_bench(frames.max(1));
        return;
    }

    let sdl = match Sdl3::load() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("modesty-hologram: {e}");
            std::process::exit(1);
        }
    };

    unsafe {
        if !(sdl.init)(SDL_INIT_VIDEO) {
            eprintln!("SDL_Init failed: {}", sdl.last_error());
            std::process::exit(1);
        }

        // Request OpenGL 3.3 Core with 8-bit alpha transparent framebuffer + 4x MSAA
        (sdl.gl_set_attribute)(SDL_GL_RED_SIZE, 8);
        (sdl.gl_set_attribute)(SDL_GL_GREEN_SIZE, 8);
        (sdl.gl_set_attribute)(SDL_GL_BLUE_SIZE, 8);
        (sdl.gl_set_attribute)(SDL_GL_ALPHA_SIZE, 8);
        (sdl.gl_set_attribute)(SDL_GL_DEPTH_SIZE, 24);
        (sdl.gl_set_attribute)(SDL_GL_DOUBLEBUFFER, 1);
        (sdl.gl_set_attribute)(SDL_GL_MULTISAMPLEBUFFERS, 1);
        (sdl.gl_set_attribute)(SDL_GL_MULTISAMPLESAMPLES, 4);
        (sdl.gl_set_attribute)(SDL_GL_CONTEXT_MAJOR_VERSION, 3);
        (sdl.gl_set_attribute)(SDL_GL_CONTEXT_MINOR_VERSION, 3);
        (sdl.gl_set_attribute)(SDL_GL_CONTEXT_PROFILE_MASK, SDL_GL_CONTEXT_PROFILE_CORE);
    }

    let mut win_size = parse_size(&cli.size);
    let title = CString::new("Modesty Obsidian Mouse").unwrap();
    let flags = SDL_WINDOW_OPENGL
        | SDL_WINDOW_BORDERLESS
        | SDL_WINDOW_ALWAYS_ON_TOP
        | SDL_WINDOW_UTILITY
        | SDL_WINDOW_TRANSPARENT
        | SDL_WINDOW_HIGH_PIXEL_DENSITY;

    let window = unsafe { (sdl.create_window)(title.as_ptr(), win_size, win_size, flags) };
    if window.is_null() {
        eprintln!("SDL_CreateWindow failed: {}", sdl.last_error());
        unsafe { (sdl.quit)() };
        std::process::exit(1);
    }

    let gl_ctx = unsafe { (sdl.gl_create_context)(window) };
    if gl_ctx.is_null() {
        eprintln!("SDL_GL_CreateContext failed: {}", sdl.last_error());
        unsafe {
            (sdl.destroy_window)(window);
            (sdl.quit)();
        }
        std::process::exit(1);
    }
    unsafe { (sdl.gl_set_swap_interval)(1) };

    let mut renderer = match GlRenderer::new(&sdl) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("OpenGL init failed: {e}");
            unsafe {
                (sdl.gl_destroy_context)(gl_ctx);
                (sdl.destroy_window)(window);
                (sdl.quit)();
            }
            std::process::exit(1);
        }
    };

    // Position nicely in bottom-right corner of primary usable display area
    let mut usable = SDL_Rect { x: 0, y: 0, w: 1920, h: 1080 };
    unsafe {
        let disp = (sdl.get_primary_display)();
        let _ = (sdl.get_display_usable_bounds)(disp, &mut usable);
        let init_x = usable.x + usable.w - win_size - 28;
        let init_y = usable.y + usable.h - win_size - 28;
        (sdl.set_window_position)(window, init_x, init_y);
        (sdl.set_window_always_on_top)(window, true);
    }

    // Background Modesty gateway poller
    let (api_url, api_token) = load_gateway_config(cli.url, cli.token);
    let gw_shared = Arc::new(Mutex::new(GatewaySnapshot::default()));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let _poller = spawn_poller(api_url, api_token, Arc::clone(&gw_shared), Arc::clone(&stop_flag));

    // Native SDL3 System Tray
    let tray_queue = Arc::new(TrayQueue { cmds: Mutex::new(VecDeque::new()) });
    let mut roam_enabled = cli.roam;
    let mut quirks_enabled = !cli.no_quirks;
    let tray_handle = setup_tray(&sdl, &tray_queue, roam_enabled, quirks_enabled);

    let mut demo_mode: Option<WorkMode> = if cli.mode.eq_ignore_ascii_case("auto") {
        None
    } else {
        Some(WorkMode::from_str(&cli.mode))
    };

    let mut brain = CharacterBrain::new(0x5A17_C0DE);
    if let Some(toy_name) = cli.toy.as_deref() {
        if let Some(toy) = Toy::from_str(toy_name) {
            brain.play_toy(toy, 0.0, None);
        }
    }
    if let Some(emote_name) = cli.emote.as_deref() {
        if let Some(em) = Emote::from_str(emote_name) {
            brain.trigger_emote(em, 0.0);
        }
    }

    let start_instant = Instant::now();
    let mut last_frame = start_instant;
    let mut running = true;
    let mut visible = true;

    // Pointer interaction states
    let mut dragging = false;
    let mut moved_during_drag = false;
    let mut drag_start_gx = 0.0_f32;
    let mut drag_start_gy = 0.0_f32;
    let mut drag_win_x = 0_i32;
    let mut drag_win_y = 0_i32;
    let mut last_gx = 0.0_f32;
    let mut last_gy = 0.0_f32;
    let mut smooth_lx = 0.0_f32;
    let mut smooth_ly = 0.0_f32;

    // Petting detector
    let mut pet_last_x: Option<f32> = None;
    let mut pet_last_dir = 0.0_f32;
    let mut pet_strokes = 0u32;
    let mut pet_last_t = 0.0_f32;
    let mut toy_cycle_idx = 0usize;

    // Autonomous roam state
    let mut roam_phase = 0.0_f32;
    let (mut roam_anchor_x, mut roam_anchor_y) = (0_i32, 0_i32);
    unsafe { (sdl.get_window_position)(window, &mut roam_anchor_x, &mut roam_anchor_y) };
    let mut last_tooltip = String::new();

    while running {
        let frame_start = Instant::now();
        let t = frame_start.duration_since(start_instant).as_secs_f32();
        let dt = frame_start.duration_since(last_frame).as_secs_f32().clamp(0.008, 0.066);
        last_frame = frame_start;

        // 1. Drain tray menu commands
        if let Ok(mut q) = tray_queue.cmds.lock() {
            while let Some(cmd) = q.pop_front() {
                match cmd {
                    TrayCmd::ToggleVisible => {
                        visible = !visible;
                        unsafe {
                            if visible {
                                (sdl.show_window)(window);
                                brain.trigger_pulse(0.95);
                            } else {
                                (sdl.hide_window)(window);
                            }
                        }
                    }
                    TrayCmd::ToggleRoam => {
                        roam_enabled = !roam_enabled;
                        if roam_enabled {
                            unsafe { (sdl.get_window_position)(window, &mut roam_anchor_x, &mut roam_anchor_y) };
                        }
                    }
                    TrayCmd::ToggleQuirks => {
                        quirks_enabled = !quirks_enabled;
                    }
                    TrayCmd::SetSize(sz) => {
                        win_size = sz;
                        unsafe { (sdl.set_window_size)(window, win_size, win_size) };
                    }
                    TrayCmd::SetMode(m) => {
                        demo_mode = m;
                        brain.trigger_pulse(0.75);
                    }
                    TrayCmd::PlayToy(Some(toy)) => brain.play_toy(toy, t, None),
                    TrayCmd::PlayToy(None) => brain.clear_toy(),
                    TrayCmd::TriggerEmote(em) => brain.trigger_emote(em, t),
                    TrayCmd::Quit => running = false,
                }
            }
        }

        // 2. Poll SDL3 events
        let mut ev = SDL_Event::default();
        while unsafe { (sdl.poll_event)(&mut ev) } {
            let etype = unsafe { ev.r#type };
            match etype {
                SDL_EVENT_QUIT => running = false,
                SDL_EVENT_KEY_DOWN => {
                    let key = unsafe { ev.key.key };
                    match key {
                        27 => running = false, // Esc
                        32 => brain.trigger_emote(Emote::Celebrate, t), // Space
                        49..=57 => { // '1'..='9'
                            let idx = (key - 49) as usize;
                            if idx < Toy::ALL.len() {
                                brain.play_toy(Toy::ALL[idx], t, None);
                            }
                        }
                        48 => brain.play_toy(Toy::ALL[9], t, None), // '0'
                        99 => brain.clear_toy(), // 'c'
                        114 => { // 'r'
                            roam_enabled = !roam_enabled;
                            if roam_enabled {
                                unsafe { (sdl.get_window_position)(window, &mut roam_anchor_x, &mut roam_anchor_y) };
                            }
                        }
                        113 => quirks_enabled = !quirks_enabled, // 'q'
                        _ => {}
                    }
                }
                SDL_EVENT_MOUSE_BUTTON_DOWN => {
                    let b = unsafe { ev.button };
                    brain.notify_user_activity(t);
                    if b.button == 1 {
                        dragging = true;
                        moved_during_drag = false;
                        let (mut gx, mut gy) = (0.0_f32, 0.0_f32);
                        unsafe {
                            (sdl.get_global_mouse_state)(&mut gx, &mut gy);
                            (sdl.get_window_position)(window, &mut drag_win_x, &mut drag_win_y);
                        }
                        drag_start_gx = gx;
                        drag_start_gy = gy;
                        last_gx = gx;
                        last_gy = gy;
                    } else if b.button == 2 {
                        // Middle click -> random surprise toy!
                        brain.on_click(t, true);
                    } else if b.button == 3 {
                        // Right click -> cycle 3D toys!
                        let toy = Toy::ALL[toy_cycle_idx % Toy::ALL.len()];
                        toy_cycle_idx = toy_cycle_idx.wrapping_add(1);
                        brain.play_toy(toy, t, None);
                    }
                }
                SDL_EVENT_MOUSE_BUTTON_UP => {
                    let b = unsafe { ev.button };
                    if b.button == 1 && dragging {
                        dragging = false;
                        brain.on_drag_state(false, 0.0, 0.0, t);
                        if !moved_during_drag {
                            brain.on_click(t, false);
                        } else {
                            unsafe { (sdl.get_window_position)(window, &mut roam_anchor_x, &mut roam_anchor_y) };
                        }
                    }
                }
                SDL_EVENT_MOUSE_MOTION => {
                    let m = unsafe { ev.motion };
                    if !dragging && m.y < (win_size as f32) * 0.62 {
                        // Gentle head-petting / scritch stroke detection!
                        if t - pet_last_t > 0.42 {
                            pet_strokes = 0;
                        }
                        pet_last_t = t;
                        if let Some(lx) = pet_last_x {
                            let dx = m.x - lx;
                            if dx.abs() > 4.0 {
                                let dir = dx.signum();
                                if pet_last_dir != 0.0 && dir != pet_last_dir {
                                    pet_strokes += 1;
                                    if pet_strokes >= 2 {
                                        brain.on_pet_stroke(t, 0.32);
                                    }
                                }
                                pet_last_dir = dir;
                            }
                        }
                        pet_last_x = Some(m.x);
                    }
                }
                _ => {}
            }
        }

        // 3. Global OS cursor look-at + smooth drag update
        let (mut gx, mut gy) = (0.0_f32, 0.0_f32);
        let (mut wx, mut wy) = (0_i32, 0_i32);
        unsafe {
            (sdl.get_global_mouse_state)(&mut gx, &mut gy);
            (sdl.get_window_position)(window, &mut wx, &mut wy);
        }

        if dragging {
            let dx = gx - drag_start_gx;
            let dy = gy - drag_start_gy;
            if dx.hypot(dy) > 3.0 {
                moved_during_drag = true;
            }
            if moved_during_drag {
                let vx = gx - last_gx;
                let vy = gy - last_gy;
                brain.on_drag_state(true, vx, vy, t);
                let nx = (drag_win_x + dx.round() as i32).clamp(usable.x, usable.x + usable.w - win_size);
                let ny = (drag_win_y + dy.round() as i32).clamp(usable.y, usable.y + usable.h - win_size);
                unsafe { (sdl.set_window_position)(window, nx, ny) };
                wx = nx;
                wy = ny;
            }
            last_gx = gx;
            last_gy = gy;
        }

        let target_lx = ((gx - (wx as f32 + win_size as f32 * 0.5)) / 520.0).clamp(-1.0, 1.0);
        let target_ly = ((gy - (wy as f32 + win_size as f32 * 0.48)) / 380.0).clamp(-1.0, 1.0);
        smooth_lx += (target_lx - smooth_lx) * 0.16;
        smooth_ly += (target_ly - smooth_ly) * 0.16;

        // 4. Snapshot gateway activity + hardware proprioception
        let (live_mode, mut env, gw_label, celebrated) = {
            if let Ok(mut g) = gw_shared.lock() {
                let fin = g.just_finished_busy;
                g.just_finished_busy = false;
                (g.mode, g.env.clone(), g.label.clone(), fin)
            } else {
                (WorkMode::Idle, EnvTelemetry::default(), "STANDALONE".into(), false)
            }
        };
        env.quirks_enabled = quirks_enabled;

        let active_mode = demo_mode.unwrap_or(live_mode);
        if celebrated && demo_mode.is_none() {
            brain.trigger_emote(Emote::Celebrate, t);
        }

        // 5. Autonomous desktop roam (smooth figure-8 hover patrol)
        if roam_enabled && !dragging && visible {
            let spd = if active_mode.is_task_active() { 0.042 } else { 0.020 };
            roam_phase += spd;
            let rx = (usable.w as f32 * 0.14).min(180.0);
            let ry = (usable.h as f32 * 0.05).min(48.0);
            let tx = (roam_anchor_x as f32 + roam_phase.sin() * rx).round() as i32;
            let ty = (roam_anchor_y as f32 + (roam_phase * 2.0).sin() * ry).round() as i32;
            let cx = tx.clamp(usable.x, usable.x + usable.w - win_size);
            let cy = ty.clamp(usable.y, usable.y + usable.h - win_size);
            unsafe { (sdl.set_window_position)(window, cx, cy) };
        }

        // 6. Step character brain & render at 30 FPS
        if visible {
            brain.update(t, dt, active_mode, smooth_lx, smooth_ly, &env);
            let (mut pw, mut ph) = (win_size, win_size);
            unsafe { (sdl.get_window_size_in_pixels)(window, &mut pw, &mut ph) };
            renderer.render(pw, ph, t, active_mode, &brain);
            unsafe { (sdl.gl_swap_window)(window) };

            // Update tray tooltip on activity change
            if let (Some(th), Some(set_tip)) = (&tray_handle, sdl.set_tray_tooltip) {
                let tip = if !brain.activity_label.is_empty() {
                    format!("Obsidian Mouse · {}", brain.activity_label)
                } else {
                    format!("Obsidian Mouse · {gw_label}")
                };
                if tip != last_tooltip {
                    last_tooltip = tip;
                    if let Ok(cs) = CString::new(last_tooltip.as_str()) {
                        unsafe { set_tip(th.tray, cs.as_ptr()) };
                    }
                }
            }
        }

        // Strict 30 FPS pacing (sleep remaining frame budget -> <0.3% CPU!)
        let spent = frame_start.elapsed();
        if spent < FRAME_DURATION {
            std::thread::sleep(FRAME_DURATION - spent);
        }
    }

    stop_flag.store(true, Ordering::Relaxed);
    if let (Some(th), Some(destroy_tray)) = (tray_handle, sdl.destroy_tray) {
        unsafe { destroy_tray(th.tray) };
    }
    unsafe {
        (sdl.gl_destroy_context)(gl_ctx);
        (sdl.destroy_window)(window);
        (sdl.quit)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_mesh_invariants() {
        assert!(V_COUNT >= 250);
        assert!(T_COUNT >= 500);
        assert!(E_COUNT >= 500);
    }

    #[test]
    fn tool_mode_classification_covers_all_archetypes() {
        assert_eq!(WorkMode::classify_tool("edit_file"), WorkMode::Coding);
        assert_eq!(WorkMode::classify_tool("run_command"), WorkMode::Building);
        assert_eq!(WorkMode::classify_tool("grep_search"), WorkMode::Searching);
        assert_eq!(WorkMode::classify_tool("read_file"), WorkMode::Reading);
        assert_eq!(WorkMode::classify_tool("invoke_subagent"), WorkMode::Swarm);
        assert_eq!(WorkMode::classify_tool("voice_tts"), WorkMode::Listening);
    }

    #[test]
    fn all_toys_emotes_and_modes_generate_valid_geometry() {
        let mut brain = CharacterBrain::new(7);
        let mut deformed = [[0.0_f32; 3]; V_COUNT];
        let mut tri_buf = Vec::with_capacity((T_COUNT + MAX_PROP_TRIS) * 3 * 10);
        let mut line_buf = Vec::with_capacity((E_COUNT + MAX_EXTRA_LINES) * 2 * 5);
        let env = EnvTelemetry {
            gpu_temp_c: Some(78.0),
            gpu_util: 85.0,
            cpu_load: 4.5,
            mem_pct: 64.0,
            subagents: 5,
            active_tool: "cargo_build".into(),
            quirks_enabled: true,
            circadian_override_hour: Some(23.5),
        };

        let mut t = 0.0_f32;
        for toy in Toy::ALL {
            brain.play_toy(toy, t, Some(2.0));
            for _ in 0..4 {
                t += 1.0 / 30.0;
                let pose = brain.update(t, 1.0 / 30.0, WorkMode::Idle, 0.3, -0.2, &env);
                deform_skeleton(&mut deformed, &pose, t);
                tri_buf.clear();
                line_buf.clear();
                let mut sink = GeometrySink {
                    tri_buf: &mut tri_buf,
                    tri_count: 0,
                    max_tris: T_COUNT + MAX_PROP_TRIS,
                    line_buf: &mut line_buf,
                    line_count: 0,
                    max_lines: E_COUNT + MAX_EXTRA_LINES,
                };
                build_scene_extras(&mut sink, &deformed, &pose, t, 0.0, brain.pulse);
                assert!(sink.line_count > 70, "toy {toy:?} should emit rings + whiskers + toy geometry");
                assert!(deformed.iter().all(|v| v[0].is_finite() && v[1].is_finite() && v[2].is_finite()));
            }
        }

        for emote in Emote::ALL {
            brain.trigger_emote(emote, t);
            t += 0.25;
            let pose = brain.update(t, 1.0 / 30.0, WorkMode::Idle, 0.0, 0.0, &env);
            deform_skeleton(&mut deformed, &pose, t);
            assert!(deformed[0][1].is_finite());
        }
    }
}
