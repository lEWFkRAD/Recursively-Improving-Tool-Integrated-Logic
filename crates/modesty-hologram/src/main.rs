//! Modesty Ultra-Lightweight Native Rust 3D Obsidian Mouse Hologram
//! - Zero-bloat `libc`-only binary (~150 KB, ~12 MB RAM, 100x less CPU->GPU bandwidth!)
//! - 15-bone GPU-skinned HD sculpted model with high-visibility contrast disc & tip gems
//! - Adaptive 60 / 30 / 15 / 0 FPS pacing
//! - Built-in Click-to-Talk & Background Job Dispatch holographic HUD (live SSE chat + /api/subagents/spawn)

mod brain;
mod gateway;
mod gl_renderer;
mod hud;
mod mesh;
mod props;
mod sdl3;

use brain::{compute_bone_matrices, m4_transform_pt, CharacterBrain, Emote, EnvTelemetry, Toy, WorkMode};
use gateway::{
    approve_pending_async, dispatch_job_async, load_gateway_config, send_chat_async, spawn_poller,
    ChatStreamState, GatewaySnapshot,
};
use gl_renderer::GlRenderer;
use hud::{HudClickAction, HudMode, HudState};
use mesh::{E_COUNT, T_COUNT, VERTICES, V_COUNT};
use props::{build_scene_extras, GeometrySink, MAX_EXTRA_LINES, MAX_PROP_TRIS};
use sdl3::*;
use std::collections::VecDeque;
use std::ffi::{c_void, CStr, CString};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

struct CliArgs {
    size: i32,
    mode: String,
    toy: Option<String>,
    emote: Option<String>,
    roam: bool,
    no_quirks: bool,
    url: Option<String>,
    token: Option<String>,
    headless_bench: Option<usize>,
    open_hud: bool,
}

fn parse_size(s: &str) -> i32 {
    match s.trim().to_ascii_lowercase().as_str() {
        "compact" => 240,
        "standard" => 320,
        "hero" => 400,
        other => other.parse::<i32>().unwrap_or(320).clamp(160, 560),
    }
}

fn active_mode_name(demo: Option<WorkMode>) -> &'static str {
    match demo {
        Some(m) => m.as_str(),
        None => "auto",
    }
}

fn parse_cli() -> CliArgs {
    let mut out = CliArgs {
        size: 320,
        mode: "auto".into(),
        toy: None,
        emote: None,
        roam: true,
        no_quirks: false,
        url: None,
        token: None,
        headless_bench: None,
        open_hud: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--size" => if let Some(v) = it.next() { out.size = parse_size(&v); },
            "--mode" => if let Some(v) = it.next() { out.mode = v; },
            "--toy" => out.toy = it.next(),
            "--emote" => out.emote = it.next(),
            "--roam" => out.roam = true,
            "--stay" | "--no-roam" => out.roam = false,
            "--no-quirks" => out.no_quirks = true,
            "--talk" | "--hud" => out.open_hud = true,
            "--url" => out.url = it.next(),
            "--token" => out.token = it.next(),
            "--headless-bench" => {
                let n = it.next().and_then(|v| v.parse::<usize>().ok()).unwrap_or(3000);
                out.headless_bench = Some(n);
            }
            "-h" | "--help" => {
                println!(
                    "modesty-hologram (Native Rust Free-Roaming 60 FPS Obsidian Mouse)\n\
                     Usage: modesty-hologram [OPTIONS]\n\
                       --size <compact|standard|hero|PX>  Mouse stage size (default: standard=320)\n\
                       --mode <auto|idle|coding|...>      Activity mode (default: auto)\n\
                       --toy <cheese|yarn|laser|...>      Start with a 3D toy\n\
                       --emote <wave|celebrate|...>       Start with an emote\n\
                       --talk                             Start with Talk/Job HUD open\n\
                       --roam                             Free-roam across desktop (default)\n\
                       --stay                             Stay anchored in one spot\n\
                       --no-quirks                        Disable autonomous idle quirks\n\
                       --url <URL> --token <TOKEN>        Modesty gateway override\n\
                       --headless-bench <N>               Benchmark N frames headlessly"
                );
                std::process::exit(0);
            }
            _ => {}
        }
    }
    out
}

#[derive(Clone, Debug)]
enum TrayCmd {
    ToggleVisible,
    ToggleTalkHud,
    ToggleRoam,
    ToggleQuirks,
    SetSize(i32),
    SetMode(Option<WorkMode>),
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

    let tooltip = CString::new("Modesty Obsidian Mouse (Rust 60fps)").ok()?;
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

    add_item(root, "Talk / Give Job (HUD)", SDL_TRAYENTRY_BUTTON, Some(TrayCmd::ToggleTalkHud));
    add_item(root, "Show / Hide Mouse", SDL_TRAYENTRY_BUTTON, Some(TrayCmd::ToggleVisible));
    add_item(
        root,
        "Free-Roam Desktop",
        SDL_TRAYENTRY_CHECKBOX | if roam { SDL_TRAYENTRY_CHECKED } else { 0 },
        Some(TrayCmd::ToggleRoam),
    );
    add_item(
        root,
        "Autonomous Idle Quirks",
        SDL_TRAYENTRY_CHECKBOX | if quirks { SDL_TRAYENTRY_CHECKED } else { 0 },
        Some(TrayCmd::ToggleQuirks),
    );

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

    let emote_entry = add_item(root, "Emotes & Quirks", SDL_TRAYENTRY_SUBMENU, None);
    if !emote_entry.is_null() {
        let sub = unsafe { create_sub(emote_entry) };
        if !sub.is_null() {
            for em in Emote::ALL {
                add_item(sub, em.label(), SDL_TRAYENTRY_BUTTON, Some(TrayCmd::TriggerEmote(em)));
            }
        }
    }

    let mode_entry = add_item(root, "Activity Mode", SDL_TRAYENTRY_SUBMENU, None);
    if !mode_entry.is_null() {
        let sub = unsafe { create_sub(mode_entry) };
        if !sub.is_null() {
            add_item(sub, "Auto (Live Modesty Gateway)", SDL_TRAYENTRY_BUTTON, Some(TrayCmd::SetMode(None)));
            for (lbl, wm) in [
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
            ] {
                add_item(sub, lbl, SDL_TRAYENTRY_BUTTON, Some(TrayCmd::SetMode(Some(wm))));
            }
        }
    }

    let size_entry = add_item(root, "Size", SDL_TRAYENTRY_SUBMENU, None);
    if !size_entry.is_null() {
        let sub = unsafe { create_sub(size_entry) };
        if !sub.is_null() {
            add_item(sub, "Compact (240 px)", SDL_TRAYENTRY_BUTTON, Some(TrayCmd::SetSize(240)));
            add_item(sub, "Standard (320 px)", SDL_TRAYENTRY_BUTTON, Some(TrayCmd::SetSize(320)));
            add_item(sub, "Hero (400 px)", SDL_TRAYENTRY_BUTTON, Some(TrayCmd::SetSize(400)));
        }
    }

    add_item(root, "Quit Desktop Mouse", SDL_TRAYENTRY_BUTTON, Some(TrayCmd::Quit));
    Some(TrayHandle { tray, _actions: actions })
}

fn run_headless_bench(frames: usize) {
    let mut brain = CharacterBrain::new(42);
    let mut tri_buf = Vec::with_capacity(MAX_PROP_TRIS * 3 * 10);
    let mut line_buf = Vec::with_capacity(MAX_EXTRA_LINES * 2 * 5);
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
    let mut dyn_tris: usize = 0;
    let mut dyn_lines: usize = 0;

    for f in 0..frames {
        let t = f as f32 / 60.0;
        let mode = modes[(f / 60) % modes.len()];
        if f % 90 == 10 {
            brain.play_toy(Toy::ALL[(f / 90) % Toy::ALL.len()], t, Some(1.5));
        } else if f % 120 == 55 {
            brain.trigger_emote(Emote::ALL[(f / 120) % Emote::ALL.len()], t);
        }
        env.gpu_temp_c = Some(62.0 + (t * 0.5).sin().abs() * 18.0);

        let pose = brain.update(t, 1.0 / 60.0, mode, (t * 0.7).sin(), (t * 0.5).cos(), &env);
        let bones = compute_bone_matrices(&pose);
        let nose = m4_transform_pt(&bones[1], VERTICES[83].pos);
        let cr = m4_transform_pt(&bones[1], VERTICES[76].pos);
        let cl = m4_transform_pt(&bones[1], VERTICES[80].pos);

        tri_buf.clear();
        line_buf.clear();
        let mut sink = GeometrySink {
            tri_buf: &mut tri_buf,
            tri_count: 0,
            max_tris: MAX_PROP_TRIS,
            line_buf: &mut line_buf,
            line_count: 0,
            max_lines: MAX_EXTRA_LINES,
        };
        build_scene_extras(&mut sink, [nose, cr, cl], &pose, t, if mode.is_task_active() { 1.0 } else { 0.0 }, brain.pulse);
        dyn_tris += sink.tri_count;
        dyn_lines += sink.line_count;
    }

    let elapsed = start.elapsed();
    let us_per_frame = elapsed.as_secs_f64() * 1e6 / frames.max(1) as f64;
    let avg_dyn_tris = dyn_tris / frames.max(1);
    let avg_dyn_lines = dyn_lines / frames.max(1);
    let bone_bytes = 15 * 64; // 960 bytes
    println!(
        "modesty-hologram GPU-skinned bench: {} frames in {:.2} ms ({:.2} us/frame, ~{:.3}% of 16.6ms 60fps budget) | static HD mesh: {}v/{}t/{}e (0 B/frame upload!) + {} B bones + avg {} dyn tris, {} dyn lines",
        frames,
        elapsed.as_secs_f64() * 1e3,
        us_per_frame,
        (us_per_frame / 16_666.7) * 100.0,
        V_COUNT,
        T_COUNT,
        E_COUNT,
        bone_bytes,
        avg_dyn_tris,
        avg_dyn_lines,
    );
}

#[derive(Clone, Copy, Debug)]
enum RoamPhase {
    Scurry { tx: f32, ty: f32, max_speed: f32 },
    Pause { until_t: f32 },
    Crouch { tx: f32, ty: f32, start_t: f32, dur: f32 },
    Pounce { sx: f32, sy: f32, tx: f32, ty: f32, start_t: f32, dur: f32, arc_h: f32 },
    BallRoll { angle: f32, speed: f32 },
    Dart { tx: f32, ty: f32 },
}

#[derive(Clone, Copy, Debug)]
struct RoamStepOut {
    cx: f32,
    cy: f32,
    vx: f32,
    vy: f32,
    crouch: f32,
    jump_arc: f32,
    dodged: bool,
    landed: bool,
}

/// Autonomous desktop-wide living creature AI:
/// baseboard patrols, curious cursor stalking, crouch-wiggle & parabolic pounce leaps,
/// screen-edge peeks, zoomies laps, and playful fast-cursor dodges!
/// Coordinates `(x, y)` are the mouse's CENTER in overlay-local pixels (`0..bounds_w, 0..bounds_h`).
struct RoamAi {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    phase: RoamPhase,
    rng: u32,
    last_dodge_t: f32,
}

impl RoamAi {
    fn new(cx: f32, cy: f32, seed: u32) -> Self {
        Self {
            x: cx,
            y: cy,
            vx: 0.0,
            vy: 0.0,
            phase: RoamPhase::Pause { until_t: 1.2 },
            rng: seed.max(1),
            last_dodge_t: -10.0,
        }
    }

    fn next_f01(&mut self) -> f32 {
        let mut s = self.rng;
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        self.rng = s;
        (s & 0x00FF_FFFF) as f32 / 16_777_216.0
    }

    fn sync_pos(&mut self, cx: f32, cy: f32, pause_until: f32) {
        self.x = cx;
        self.y = cy;
        self.vx = 0.0;
        self.vy = 0.0;
        self.phase = RoamPhase::Pause { until_t: pause_until };
    }

    fn pick_next_action(
        &mut self,
        t: f32,
        bounds_w: f32,
        bounds_h: f32,
        margin: f32,
        cursor_lx: f32,
        cursor_ly: f32,
        zoomies: bool,
    ) -> RoamPhase {
        let min_x = margin;
        let max_x = (bounds_w - margin).max(margin + 1.0);
        let min_y = margin;
        let max_y = (bounds_h - margin).max(margin + 1.0);
        let span_x = (max_x - min_x).max(1.0);
        let span_y = (max_y - min_y).max(1.0);

        if zoomies {
            let tx = if self.x < min_x + span_x * 0.5 {
                max_x - self.next_f01() * (span_x * 0.22)
            } else {
                min_x + self.next_f01() * (span_x * 0.22)
            };
            let ty = min_y + self.next_f01() * span_y;
            return RoamPhase::Scurry {
                tx: tx.clamp(min_x, max_x),
                ty: ty.clamp(min_y, max_y),
                max_speed: 440.0 + self.next_f01() * 80.0,
            };
        }

        let roll = self.next_f01();
        if roll < 0.20 {
            // 20%: Playful Crouch-Wiggle & Parabolic POUNCE leap across the desktop!
            let ang = self.next_f01() * std::f32::consts::TAU;
            let dist = 230.0 + self.next_f01() * 210.0;
            let mut tx = (self.x + ang.cos() * dist).clamp(min_x, max_x);
            let mut ty = (self.y + ang.sin() * dist * 0.65).clamp(min_y, max_y);
            if (tx - self.x).hypot(ty - self.y) < 130.0 {
                tx = if self.x < min_x + span_x * 0.5 { (self.x + 280.0).min(max_x) } else { (self.x - 280.0).max(min_x) };
                ty = (self.y - 60.0 + self.next_f01() * 120.0).clamp(min_y, max_y);
            }
            return RoamPhase::Crouch { tx, ty, start_t: t, dur: 0.46 };
        }

        let (raw_x, raw_y, speed) = if roll < 0.56 {
            // 36%: Lively bottom taskbar / baseboard patrol (classic little mouse!)
            let mut tx = min_x + self.next_f01() * span_x;
            if (tx - self.x).abs() < 240.0 {
                tx = if self.x < min_x + span_x * 0.5 {
                    (self.x + 340.0 + self.next_f01() * 440.0).min(max_x)
                } else {
                    (self.x - 340.0 - self.next_f01() * 440.0).max(min_x)
                };
            }
            let ty = max_y - self.next_f01() * 38.0;
            (tx, ty, 190.0 + self.next_f01() * 95.0)
        } else if roll < 0.80 {
            // 24%: Curious stalk/peek near user's cursor (stops ~190-270px away so it never blocks clicks!)
            let ang = self.next_f01() * std::f32::consts::TAU;
            let dist = 190.0 + self.next_f01() * 85.0;
            (cursor_lx + ang.cos() * dist, cursor_ly + ang.sin() * dist, 175.0 + self.next_f01() * 75.0)
        } else if roll < 0.92 {
            // 12%: Screen edges & cozy corners
            let edge = (self.next_f01() * 3.0) as u32;
            let (ex, ey) = match edge {
                0 => (min_x + self.next_f01() * 34.0, min_y + self.next_f01() * span_y),
                1 => (max_x - self.next_f01() * 34.0, min_y + self.next_f01() * span_y),
                _ => (min_x + self.next_f01() * span_x, min_y + self.next_f01() * 44.0),
            };
            (ex, ey, 165.0 + self.next_f01() * 80.0)
        } else {
            // 8%: Adventurous cross-screen dash!
            (min_x + self.next_f01() * span_x, min_y + self.next_f01() * span_y, 260.0 + self.next_f01() * 90.0)
        };

        RoamPhase::Scurry {
            tx: raw_x.clamp(min_x, max_x),
            ty: raw_y.clamp(min_y, max_y),
            max_speed: speed,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn step(
        &mut self,
        t: f32,
        dt: f32,
        bounds_w: f32,
        bounds_h: f32,
        margin: f32,
        cursor_lx: f32,
        cursor_ly: f32,
        cursor_speed: f32,
        hovered: bool,
        zoomies: bool,
        hamster_ball: bool,
        paused: bool,
    ) -> RoamStepOut {
        let min_x = margin;
        let max_x = (bounds_w - margin).max(margin + 1.0);
        let min_y = margin;
        let max_y = (bounds_h - margin).max(margin + 1.0);

        if paused {
            let damp = (1.0 - 11.0 * dt).max(0.0);
            self.vx *= damp;
            self.vy *= damp;
            if self.vx.hypot(self.vy) < 4.0 {
                self.vx = 0.0;
                self.vy = 0.0;
            }
            return RoamStepOut { cx: self.x, cy: self.y, vx: self.vx, vy: self.vy, crouch: 0.0, jump_arc: 0.0, dodged: false, landed: false };
        }

        let mut dodged = false;
        let mut landed = false;
        let mut crouch = 0.0_f32;
        let mut jump_arc = 0.0_f32;

        if hovered {
            if cursor_speed > 1800.0 && t - self.last_dodge_t > 5.0 {
                // Playful dodge leap when cursor whips super fast into the mouse!
                self.last_dodge_t = t;
                let side = if self.x >= cursor_lx { 1.0 } else { -1.0 };
                let tx = (self.x + side * (240.0 + self.next_f01() * 140.0)).clamp(min_x, max_x);
                let ty = (self.y + (self.next_f01() - 0.5) * 160.0).clamp(min_y, max_y);
                self.phase = RoamPhase::Dart { tx, ty };
                dodged = true;
            } else if !matches!(self.phase, RoamPhase::Dart { .. } | RoamPhase::Pounce { .. }) {
                // Polite gentle stop when user hovers over the mouse so it's effortless to click or pet!
                let damp = (1.0 - 15.0 * dt).max(0.0);
                self.vx *= damp;
                self.vy *= damp;
                if self.vx.hypot(self.vy) < 4.0 {
                    self.vx = 0.0;
                    self.vy = 0.0;
                }
                return RoamStepOut { cx: self.x, cy: self.y, vx: self.vx, vy: self.vy, crouch: 0.0, jump_arc: 0.0, dodged: false, landed: false };
            }
        }

        // Rolling Hamster Ball physics: bounces smoothly off screen edges across the entire desktop!
        if hamster_ball {
            if !matches!(self.phase, RoamPhase::BallRoll { .. }) {
                let ang = self.next_f01() * std::f32::consts::TAU;
                self.phase = RoamPhase::BallRoll { angle: ang, speed: 300.0 + self.next_f01() * 80.0 };
            }
        } else if matches!(self.phase, RoamPhase::BallRoll { .. }) {
            self.phase = RoamPhase::Pause { until_t: t + 1.0 };
        }

        if zoomies && !hamster_ball {
            let needs_sprint = match self.phase {
                RoamPhase::Scurry { max_speed, .. } => max_speed < 360.0,
                RoamPhase::Pause { .. } | RoamPhase::Crouch { .. } => true,
                RoamPhase::Dart { .. } | RoamPhase::Pounce { .. } | RoamPhase::BallRoll { .. } => false,
            };
            if needs_sprint {
                self.phase = self.pick_next_action(t, bounds_w, bounds_h, margin, cursor_lx, cursor_ly, true);
            }
        }

        let mut render_y = self.y;
        match self.phase {
            RoamPhase::BallRoll { mut angle, speed } => {
                // Gentle playful steering curve like a real hamster rolling a ball around a room!
                angle += (t * 1.15).sin() * 0.55 * dt;
                let tvx = angle.cos() * speed;
                let tvy = angle.sin() * speed;
                let k = (4.5 * dt).min(1.0);
                self.vx += (tvx - self.vx) * k;
                self.vy += (tvy - self.vy) * k;
                self.x += self.vx * dt;
                self.y += self.vy * dt;
                // Ricochet / bounce off screen edges with sparkle burst!
                if self.x <= min_x {
                    self.x = min_x;
                    self.vx = self.vx.abs().max(120.0);
                    angle = self.vy.atan2(self.vx);
                    landed = true;
                } else if self.x >= max_x {
                    self.x = max_x;
                    self.vx = -self.vx.abs().max(120.0);
                    angle = self.vy.atan2(self.vx);
                    landed = true;
                }
                if self.y <= min_y {
                    self.y = min_y;
                    self.vy = self.vy.abs().max(100.0);
                    angle = self.vy.atan2(self.vx);
                    landed = true;
                } else if self.y >= max_y {
                    self.y = max_y;
                    self.vy = -self.vy.abs().max(100.0);
                    angle = self.vy.atan2(self.vx);
                    landed = true;
                }
                self.phase = RoamPhase::BallRoll { angle, speed };
                render_y = self.y;
            }
            RoamPhase::Pause { until_t } => {
                let damp = (1.0 - 10.0 * dt).max(0.0);
                self.vx *= damp;
                self.vy *= damp;
                if self.vx.hypot(self.vy) < 3.0 {
                    self.vx = 0.0;
                    self.vy = 0.0;
                }
                if t >= until_t {
                    self.phase = self.pick_next_action(t, bounds_w, bounds_h, margin, cursor_lx, cursor_ly, zoomies);
                }
            }
            RoamPhase::Crouch { tx, ty, start_t, dur } => {
                self.vx *= (1.0 - 12.0 * dt).max(0.0);
                self.vy *= (1.0 - 12.0 * dt).max(0.0);
                let u = ((t - start_t) / dur).clamp(0.0, 1.0);
                crouch = (u * std::f32::consts::PI * 0.85).sin().clamp(0.35, 1.0);
                if u >= 1.0 {
                    let dist = (tx - self.x).hypot(ty - self.y);
                    let jump_dur = (dist / 520.0).clamp(0.45, 0.82);
                    let arc_h = (75.0 + dist * 0.22).min(140.0);
                    self.phase = RoamPhase::Pounce {
                        sx: self.x,
                        sy: self.y,
                        tx,
                        ty,
                        start_t: t,
                        dur: jump_dur,
                        arc_h,
                    };
                }
            }
            RoamPhase::Pounce { sx, sy, tx, ty, start_t, dur, arc_h } => {
                let u = ((t - start_t) / dur).clamp(0.0, 1.0);
                let ease = u * u * (3.0 - 2.0 * u);
                let next_x = sx + (tx - sx) * ease;
                let next_y = sy + (ty - sy) * ease;
                self.vx = (next_x - self.x) / dt.max(0.005);
                self.vy = (next_y - self.y) / dt.max(0.005);
                self.x = next_x.clamp(min_x, max_x);
                self.y = next_y.clamp(min_y, max_y);
                let arc = (u * std::f32::consts::PI).sin();
                jump_arc = arc;
                render_y = (self.y - arc * arc_h).clamp(min_y * 0.5, max_y);
                if u >= 1.0 {
                    self.vx = 0.0;
                    self.vy = 0.0;
                    landed = true;
                    let wait = 1.6 + self.next_f01() * 2.6;
                    self.phase = RoamPhase::Pause { until_t: t + wait };
                }
            }
            RoamPhase::Scurry { tx, ty, max_speed } => {
                let dx = tx - self.x;
                let dy = ty - self.y;
                let dist = dx.hypot(dy);
                if dist < 12.0 {
                    let wait = if zoomies { 0.18 } else { 1.6 + self.next_f01() * 3.0 };
                    self.phase = RoamPhase::Pause { until_t: t + wait };
                } else {
                    let ramp = (dist / 100.0).clamp(0.20, 1.0);
                    let target_vx = (dx / dist) * max_speed * ramp;
                    let target_vy = (dy / dist) * max_speed * ramp;
                    let accel = if zoomies { 9.5 } else { 5.8 };
                    let k = (accel * dt).min(1.0);
                    self.vx += (target_vx - self.vx) * k;
                    self.vy += (target_vy - self.vy) * k;
                    self.x = (self.x + self.vx * dt).clamp(min_x, max_x);
                    self.y = (self.y + self.vy * dt).clamp(min_y, max_y);
                    render_y = self.y;
                }
            }
            RoamPhase::Dart { tx, ty } => {
                let dx = tx - self.x;
                let dy = ty - self.y;
                let dist = dx.hypot(dy);
                if dist < 14.0 {
                    landed = true;
                    self.phase = RoamPhase::Pause { until_t: t + 1.2 };
                } else {
                    let target_vx = (dx / dist) * 440.0;
                    let target_vy = (dy / dist) * 440.0;
                    let k = (11.5 * dt).min(1.0);
                    self.vx += (target_vx - self.vx) * k;
                    self.vy += (target_vy - self.vy) * k;
                    self.x = (self.x + self.vx * dt).clamp(min_x, max_x);
                    self.y = (self.y + self.vy * dt).clamp(min_y, max_y);
                    render_y = self.y;
                }
            }
        }

        RoamStepOut {
            cx: self.x,
            cy: render_y,
            vx: self.vx,
            vy: self.vy,
            crouch,
            jump_arc,
            dodged,
            landed,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct TrailSpark {
    active: bool,
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    life: f32,
    max_life: f32,
    size: f32,
    color: [f32; 3],
}

const MAX_TRAIL_SPARKS: usize = 64;

struct DesktopTrail {
    sparks: [TrailSpark; MAX_TRAIL_SPARKS],
    cursor: usize,
    last_spawn_t: f32,
}

impl DesktopTrail {
    fn new() -> Self {
        Self {
            sparks: [TrailSpark::default(); MAX_TRAIL_SPARKS],
            cursor: 0,
            last_spawn_t: -1.0,
        }
    }

    fn spawn(&mut self, x: f32, y: f32, vx: f32, vy: f32, size: f32, max_life: f32, color: [f32; 3]) {
        self.sparks[self.cursor] = TrailSpark {
            active: true,
            x,
            y,
            vx,
            vy,
            life: 0.0,
            max_life,
            size,
            color,
        };
        self.cursor = (self.cursor + 1) % MAX_TRAIL_SPARKS;
    }

    fn burst(&mut self, cx: f32, cy: f32, count: usize, color: [f32; 3]) {
        for i in 0..count {
            let a = (i as f32 / count.max(1) as f32) * std::f32::consts::TAU;
            let spd = 38.0 + (i % 3) as f32 * 22.0;
            self.spawn(cx, cy, a.cos() * spd, a.sin() * spd - 16.0, 2.8, 0.65, color);
        }
    }

    fn update_and_draw(&mut self, dt: f32, hud: &mut HudState) {
        for s in &mut self.sparks {
            if !s.active {
                continue;
            }
            s.life += dt;
            if s.life >= s.max_life {
                s.active = false;
                continue;
            }
            s.x += s.vx * dt;
            s.y += s.vy * dt;
            s.vx *= (1.0 - 2.2 * dt).max(0.0);
            s.vy *= (1.0 - 2.2 * dt).max(0.0);
            let u = (s.life / s.max_life).clamp(0.0, 1.0);
            let alpha = (1.0 - u) * (1.0 - u) * 0.85;
            let r = s.size * (0.55 + 0.55 * (1.0 - u));
            hud.push_trail_spark(s.x, s.y, r, [s.color[0], s.color[1], s.color[2], alpha]);
        }
    }
}

fn mouse_hitbox_rect(cx: f32, cy: f32, stage_size: i32, bounds_w: i32, bounds_h: i32) -> (i16, i16, u16, u16) {
    let hw = (stage_size as f32 * 0.52).max(110.0);
    let hh = (stage_size as f32 * 0.62).max(130.0);
    let x = (cx - hw * 0.5).clamp(0.0, (bounds_w as f32 - 16.0).max(0.0));
    let y = (cy - hh * 0.5).clamp(0.0, (bounds_h as f32 - 16.0).max(0.0));
    let w = hw.min((bounds_w as f32 - x).max(16.0));
    let h = hh.min((bounds_h as f32 - y).max(16.0));
    (x.round() as i16, y.round() as i16, w.round() as u16, h.round() as u16)
}

fn apply_window_layout(
    sdl: &Sdl3,
    window: *mut c_void,
    usable: SDL_Rect,
    mouse_size: i32,
    hud_open: bool,
) -> (i32, i32) {
    let target_w = if hud_open { mouse_size.max(360) } else { mouse_size };
    let target_h = if hud_open { mouse_size + 154 } else { mouse_size };
    unsafe {
        let (mut wx, mut wy) = (0_i32, 0_i32);
        (sdl.get_window_position)(window, &mut wx, &mut wy);
        (sdl.set_window_size)(window, target_w, target_h);
        let cx = wx.clamp(usable.x, usable.x + (usable.w - target_w).max(0));
        let cy = wy.clamp(usable.y, usable.y + (usable.h - target_h).max(0));
        if cx != wx || cy != wy {
            (sdl.set_window_position)(window, cx, cy);
        }
    }
    (target_w, target_h)
}

fn main() {
    let cli = parse_cli();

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
        // Guarantee per-pixel alpha compositing on Linux X11 (NVIDIA GLX + GNOME Mutter)!
        let hint_bypass = CString::new("SDL_VIDEO_X11_NET_WM_BYPASS_COMPOSITOR").unwrap();
        let val_zero = CString::new("0").unwrap();
        (sdl.set_hint)(hint_bypass.as_ptr(), val_zero.as_ptr());

        if let Some(vid) = pick_x11_argb_glx_visual_id() {
            let hint_vis = CString::new("SDL_VIDEO_X11_WINDOW_VISUALID").unwrap();
            let val_vis = CString::new(format!("{vid}")).unwrap();
            (sdl.set_hint)(hint_vis.as_ptr(), val_vis.as_ptr());
        }

        if !(sdl.init)(SDL_INIT_VIDEO) {
            eprintln!("SDL_Init failed: {}", sdl.last_error());
            std::process::exit(1);
        }
        (sdl.gl_set_attribute)(SDL_GL_RED_SIZE, 8);
        (sdl.gl_set_attribute)(SDL_GL_GREEN_SIZE, 8);
        (sdl.gl_set_attribute)(SDL_GL_BLUE_SIZE, 8);
        (sdl.gl_set_attribute)(SDL_GL_ALPHA_SIZE, 8);
        (sdl.gl_set_attribute)(SDL_GL_DEPTH_SIZE, 24);
        (sdl.gl_set_attribute)(SDL_GL_DOUBLEBUFFER, 1);
        (sdl.gl_set_attribute)(SDL_GL_CONTEXT_MAJOR_VERSION, 3);
        (sdl.gl_set_attribute)(SDL_GL_CONTEXT_MINOR_VERSION, 3);
        (sdl.gl_set_attribute)(SDL_GL_CONTEXT_PROFILE_MASK, SDL_GL_CONTEXT_PROFILE_CORE);
    }

    let mut usable = SDL_Rect { x: 0, y: 0, w: 1920, h: 1080 };
    unsafe {
        let disp = (sdl.get_primary_display)();
        let _ = (sdl.get_display_usable_bounds)(disp, &mut usable);
    }

    let mut mouse_size = cli.size;
    let mut hud = HudState::new();
    hud.open = cli.open_hud;

    let want_full_overlay = !std::env::var("DISPLAY").unwrap_or_default().is_empty();
    let init_w = if want_full_overlay {
        usable.w.max(640)
    } else if hud.open {
        mouse_size.max(360)
    } else {
        mouse_size
    };
    let init_h = if want_full_overlay {
        usable.h.max(480)
    } else if hud.open {
        mouse_size + 154
    } else {
        mouse_size
    };

    let title = CString::new("Modesty Obsidian Mouse").unwrap();
    let mut flags = SDL_WINDOW_OPENGL
        | SDL_WINDOW_BORDERLESS
        | SDL_WINDOW_ALWAYS_ON_TOP
        | SDL_WINDOW_UTILITY
        | SDL_WINDOW_TRANSPARENT
        | SDL_WINDOW_HIGH_PIXEL_DENSITY;
    if !hud.open {
        flags |= SDL_WINDOW_NOT_FOCUSABLE;
    }

    let window = unsafe { (sdl.create_window)(title.as_ptr(), init_w, init_h, flags) };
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

    // Enable TRUE zero-window full-desktop click-through overlay on X11 via XShape `ShapeInput`!
    let x11_overlay = if want_full_overlay {
        X11OverlayHelper::from_sdl_window(&sdl, window)
    } else {
        None
    };
    let overlay_mode = x11_overlay.is_some();

    let (mut win_w, mut win_h) = (init_w, init_h);
    unsafe {
        if overlay_mode {
            (sdl.set_window_position)(window, usable.x, usable.y);
            (sdl.set_window_always_on_top)(window, true);
            if let Some(ov) = &x11_overlay {
                ov.configure_desktop_overlay();
            }
        } else {
            let (nw, nh) = apply_window_layout(&sdl, window, usable, mouse_size, hud.open);
            win_w = nw;
            win_h = nh;
            let init_x = usable.x + usable.w - win_w - 28;
            let init_y = usable.y + usable.h - win_h - 28;
            (sdl.set_window_position)(window, init_x, init_y);
            (sdl.set_window_always_on_top)(window, true);
        }
        if hud.open {
            if let Some(st) = sdl.start_text_input {
                st(window);
            }
        }
    }

    let (api_url, api_token) = load_gateway_config(cli.url, cli.token);
    let gw_shared = Arc::new(Mutex::new(GatewaySnapshot::default()));
    let chat_shared = Arc::new(Mutex::new(ChatStreamState::default()));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let _poller = spawn_poller(api_url.clone(), api_token.clone(), Arc::clone(&gw_shared), Arc::clone(&stop_flag));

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

    let mut dragging = false;
    let mut moved_during_drag = false;
    let mut drag_start_gx = 0.0_f32;
    let mut drag_start_gy = 0.0_f32;
    let mut drag_origin_x = 0.0_f32;
    let mut drag_origin_y = 0.0_f32;
    let mut last_gx = 0.0_f32;
    let mut last_gy = 0.0_f32;
    let mut smooth_lx = 0.0_f32;
    let mut smooth_ly = 0.0_f32;

    let mut pet_last_x: Option<f32> = None;
    let mut pet_last_dir = 0.0_f32;
    let mut pet_strokes = 0u32;
    let mut pet_last_t = 0.0_f32;
    let mut toy_cycle_idx = 0usize;

    let mut prev_cursor_gx = 0.0_f32;
    let mut prev_cursor_gy = 0.0_f32;
    let mut has_prev_cursor = false;

    let (init_cx, init_cy) = if overlay_mode {
        (
            (win_w as f32 - mouse_size as f32 * 0.55 - 40.0).max(mouse_size as f32 * 0.5),
            (win_h as f32 - mouse_size as f32 * 0.52 - 18.0).max(mouse_size as f32 * 0.5),
        )
    } else {
        let (mut wx, mut wy) = (0_i32, 0_i32);
        unsafe { (sdl.get_window_position)(window, &mut wx, &mut wy) };
        (
            (wx - usable.x) as f32 + win_w as f32 * 0.5,
            (wy - usable.y) as f32 + win_h as f32 * 0.5,
        )
    };
    let mut roam_ai = RoamAi::new(init_cx, init_cy, 0xC0FF_EE42);
    let mut mouse_cx = init_cx;
    let mut mouse_cy = init_cy;
    let mut ball_roll_z = 0.0_f32;
    let mut ball_pitch_x = 0.0_f32;
    let mut desktop_trail = DesktopTrail::new();
    let mut last_shape_state: (i16, i16, u16, u16, bool, bool) = (-9999, -9999, 0, 0, false, false);
    let mut last_tooltip = String::new();

    if let Some(ov) = &x11_overlay {
        let hb = mouse_hitbox_rect(mouse_cx, mouse_cy, mouse_size, win_w, win_h);
        ov.set_input_rects(&[hb]);
        last_shape_state = (hb.0, hb.1, hb.2, hb.3, hud.open, false);
    }

    let set_hud_open = |open: bool, hud: &mut HudState, win_w: &mut i32, win_h: &mut i32, mouse_size: i32| {
        if hud.open == open {
            return;
        }
        hud.open = open;
        if !overlay_mode {
            let (nw, nh) = apply_window_layout(&sdl, window, usable, mouse_size, open);
            *win_w = nw;
            *win_h = nh;
        }
        unsafe {
            if let Some(set_foc) = sdl.set_window_focusable {
                set_foc(window, open);
            }
            if open {
                if let Some(raise) = sdl.raise_window { raise(window); }
                if let Some(st) = sdl.start_text_input { st(window); }
            } else if let Some(sp) = sdl.stop_text_input {
                sp(window);
            }
        }
    };

    while running {
        let frame_start = Instant::now();
        let t = frame_start.duration_since(start_instant).as_secs_f32();
        let dt = frame_start.duration_since(last_frame).as_secs_f32().clamp(0.005, 0.066);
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
                    TrayCmd::ToggleTalkHud => {
                        let next = !hud.open;
                        set_hud_open(next, &mut hud, &mut win_w, &mut win_h, mouse_size);
                        brain.trigger_pulse(0.85);
                    }
                    TrayCmd::ToggleRoam => {
                        roam_enabled = !roam_enabled;
                        if roam_enabled {
                            roam_ai.sync_pos(mouse_cx, mouse_cy, t + 0.4);
                        } else {
                            brain.set_locomotion(0.0, 0.0);
                        }
                    }
                    TrayCmd::ToggleQuirks => quirks_enabled = !quirks_enabled,
                    TrayCmd::SetSize(sz) => {
                        mouse_size = sz;
                        if !overlay_mode {
                            let (nw, nh) = apply_window_layout(&sdl, window, usable, mouse_size, hud.open);
                            win_w = nw;
                            win_h = nh;
                        }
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
                SDL_EVENT_TEXT_INPUT => {
                    if hud.open {
                        let ptr = unsafe { ev.text.text };
                        if !ptr.is_null() {
                            if let Ok(s) = unsafe { CStr::from_ptr(ptr) }.to_str() {
                                if hud.input.len() < 400 {
                                    hud.input.push_str(s);
                                    brain.notify_user_activity(t);
                                }
                            }
                        }
                    }
                }
                SDL_EVENT_KEY_DOWN => {
                    let key = unsafe { ev.key.key };
                    if hud.open {
                        match key {
                            27 => set_hud_open(false, &mut hud, &mut win_w, &mut win_h, mouse_size), // Esc closes HUD
                            8 => { hud.input.pop(); } // Backspace
                            9 => { // Tab toggles CHAT <-> JOB
                                hud.mode = if hud.mode == HudMode::Chat { HudMode::Job } else { HudMode::Chat };
                                brain.trigger_pulse(0.6);
                            }
                            13 => { // Enter sends message or dispatches job!
                                let msg = hud.input.trim().to_string();
                                hud.input.clear();
                                if !msg.is_empty() {
                                    if let Some(rest) = msg.strip_prefix("/toy ") {
                                        if let Some(toy) = Toy::from_str(rest) {
                                            brain.play_toy(toy, t, None);
                                            hud.status = format!("TOY: {}", toy.label().to_ascii_uppercase());
                                            hud.reply = format!("Summoned {}!", toy.label());
                                        }
                                    } else if let Some(rest) = msg.strip_prefix("/emote ") {
                                        if let Some(em) = Emote::from_str(rest) {
                                            brain.trigger_emote(em, t);
                                            hud.status = format!("EMOTE: {}", em.label().to_ascii_uppercase());
                                        }
                                    } else if msg == "/clear" {
                                        brain.clear_toy();
                                        hud.reply.clear();
                                    } else if msg == "/roam" {
                                        roam_enabled = !roam_enabled;
                                        if roam_enabled {
                                            roam_ai.sync_pos(mouse_cx, mouse_cy, t + 0.4);
                                        } else {
                                            brain.set_locomotion(0.0, 0.0);
                                        }
                                        hud.status = if roam_enabled { "ROAM: ON".into() } else { "ROAM: OFF".into() };
                                        hud.reply = if roam_enabled { "Free-roaming across desktop!".into() } else { "Staying put!".into() };
                                    } else if msg == "/status" {
                                        let gtemp = gw_shared.lock().ok().and_then(|g| g.env.gpu_temp_c).map(|v| format!("{}C", v.round() as i32)).unwrap_or_else(|| "N/A".into());
                                        let online = gw_shared.lock().map(|g| g.online).unwrap_or(false);
                                        hud.status = if online { "GATEWAY ONLINE".into() } else { "STANDALONE".into() };
                                        hud.reply = format!("Mode: {} | GPU: {} | Approvals: {} | Roam: {}", active_mode_name(demo_mode), gtemp, hud.pending_approvals, if roam_enabled { "ON" } else { "OFF" });
                                    } else if msg == "/help" {
                                        hud.status = "COMMANDS".into();
                                        hud.reply = "Type to chat, TAB for JOB mode, /job <task>, /toy <name>, /emote <name>, /status, /roam, /clear".into();
                                    } else if let Some(job_prompt) = msg.strip_prefix("/job ") {
                                        brain.trigger_pulse(1.0);
                                        dispatch_job_async(api_url.clone(), api_token.clone(), job_prompt.trim().to_string(), Arc::clone(&chat_shared));
                                    } else if hud.mode == HudMode::Job {
                                        brain.trigger_pulse(1.0);
                                        dispatch_job_async(api_url.clone(), api_token.clone(), msg, Arc::clone(&chat_shared));
                                    } else {
                                        brain.trigger_pulse(0.9);
                                        send_chat_async(api_url.clone(), api_token.clone(), msg, Arc::clone(&chat_shared));
                                    }
                                }
                            }
                            _ => {}
                        }
                    } else {
                        match key {
                            27 => running = false,
                            13 | 47 => set_hud_open(true, &mut hud, &mut win_w, &mut win_h, mouse_size), // Enter or '/' opens Talk HUD!
                            32 => brain.trigger_emote(Emote::Celebrate, t),
                            49..=57 => {
                                let idx = (key - 49) as usize;
                                if idx < Toy::ALL.len() {
                                    brain.play_toy(Toy::ALL[idx], t, None);
                                }
                            }
                            48 => brain.play_toy(Toy::ALL[9], t, None),
                            99 => brain.clear_toy(),
                            114 => {
                                roam_enabled = !roam_enabled;
                                if roam_enabled {
                                    roam_ai.sync_pos(mouse_cx, mouse_cy, t + 0.4);
                                } else {
                                    brain.set_locomotion(0.0, 0.0);
                                }
                            }
                            113 => quirks_enabled = !quirks_enabled,
                            _ => {}
                        }
                    }
                }
                SDL_EVENT_MOUSE_BUTTON_DOWN => {
                    let b = unsafe { ev.button };
                    brain.notify_user_activity(t);
                    if b.button == 1 {
                        // First check HUD pill clicks!
                        match hud.hit_test(b.x, b.y) {
                            HudClickAction::Close => {
                                set_hud_open(false, &mut hud, &mut win_w, &mut win_h, mouse_size);
                                continue;
                            }
                            HudClickAction::SelectChat => {
                                hud.mode = HudMode::Chat;
                                brain.trigger_pulse(0.6);
                                continue;
                            }
                            HudClickAction::SelectJob => {
                                hud.mode = HudMode::Job;
                                brain.trigger_pulse(0.7);
                                continue;
                            }
                            HudClickAction::CycleToy => {
                                let toy = Toy::ALL[toy_cycle_idx % Toy::ALL.len()];
                                toy_cycle_idx = toy_cycle_idx.wrapping_add(1);
                                brain.play_toy(toy, t, None);
                                hud.status = format!("TOY: {}", toy.label().to_ascii_uppercase());
                                continue;
                            }
                            HudClickAction::Approve => {
                                approve_pending_async(api_url.clone(), api_token.clone(), Arc::clone(&chat_shared));
                                brain.trigger_emote(Emote::Celebrate, t);
                                continue;
                            }
                            HudClickAction::FocusInput => {
                                if let Some(st) = sdl.start_text_input {
                                    unsafe { st(window) };
                                }
                                continue;
                            }
                            HudClickAction::None => {}
                        }

                        // Otherwise start mouse drag / click
                        dragging = true;
                        moved_during_drag = false;
                        let (mut gx, mut gy) = (0.0_f32, 0.0_f32);
                        unsafe { (sdl.get_global_mouse_state)(&mut gx, &mut gy) };
                        if overlay_mode {
                            drag_origin_x = mouse_cx;
                            drag_origin_y = mouse_cy;
                        } else {
                            let (mut wx, mut wy) = (0_i32, 0_i32);
                            unsafe { (sdl.get_window_position)(window, &mut wx, &mut wy) };
                            drag_origin_x = wx as f32;
                            drag_origin_y = wy as f32;
                        }
                        drag_start_gx = gx;
                        drag_start_gy = gy;
                        last_gx = gx;
                        last_gy = gy;
                    } else if b.button == 2 {
                        brain.on_click(t, true);
                    } else if b.button == 3 {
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
                            // Clicking the mouse greets you AND opens the Talk/Job HUD!
                            brain.on_click(t, false);
                            if !hud.open {
                                set_hud_open(true, &mut hud, &mut win_w, &mut win_h, mouse_size);
                            }
                        } else {
                            brain.on_land_bounce();
                            if overlay_mode {
                                desktop_trail.burst(mouse_cx, mouse_cy + mouse_size as f32 * 0.25, 10, [0.28, 0.96, 1.0]);
                                roam_ai.sync_pos(mouse_cx, mouse_cy, t + 2.2);
                            } else {
                                let (mut cx, mut cy) = (0_i32, 0_i32);
                                unsafe { (sdl.get_window_position)(window, &mut cx, &mut cy) };
                                roam_ai.sync_pos(
                                    (cx - usable.x) as f32 + win_w as f32 * 0.5,
                                    (cy - usable.y) as f32 + win_h as f32 * 0.5,
                                    t + 2.2,
                                );
                            }
                        }
                    }
                }
                SDL_EVENT_MOUSE_MOTION => {
                    let m = unsafe { ev.motion };
                    let over_head = if overlay_mode {
                        (m.x - mouse_cx).abs() < mouse_size as f32 * 0.30
                            && m.y > mouse_cy - mouse_size as f32 * 0.38
                            && m.y < mouse_cy + mouse_size as f32 * 0.08
                    } else {
                        m.y < (mouse_size as f32) * 0.62
                    };
                    if !dragging && over_head {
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
                                        if overlay_mode {
                                            desktop_trail.spawn(
                                                mouse_cx + (dx * 0.4).clamp(-26.0, 26.0),
                                                mouse_cy - mouse_size as f32 * 0.22,
                                                dx * 1.4,
                                                -42.0,
                                                2.8,
                                                0.85,
                                                [1.0, 0.78, 0.36],
                                            );
                                        }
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

        // 3. Global cursor look-at + hover check + smooth drag
        let (mut gx, mut gy) = (0.0_f32, 0.0_f32);
        let (mut wx, mut wy) = (usable.x, usable.y);
        unsafe {
            (sdl.get_global_mouse_state)(&mut gx, &mut gy);
            (sdl.get_window_position)(window, &mut wx, &mut wy);
        }
        let cursor_lx = gx - wx as f32;
        let cursor_ly = gy - wy as f32;

        let cursor_speed = if has_prev_cursor {
            (gx - prev_cursor_gx).hypot(gy - prev_cursor_gy) / dt.max(0.005)
        } else {
            0.0
        };
        prev_cursor_gx = gx;
        prev_cursor_gy = gy;
        has_prev_cursor = true;

        let stage_margin = mouse_size as f32 * 0.44;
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
                if overlay_mode {
                    mouse_cx = (drag_origin_x + dx).clamp(stage_margin, (win_w as f32 - stage_margin).max(stage_margin));
                    mouse_cy = (drag_origin_y + dy).clamp(stage_margin, (win_h as f32 - stage_margin).max(stage_margin));
                } else {
                    let nx = (drag_origin_x + dx).round() as i32;
                    let ny = (drag_origin_y + dy).round() as i32;
                    let cx = nx.clamp(usable.x, usable.x + (usable.w - win_w).max(0));
                    let cy = ny.clamp(usable.y, usable.y + (usable.h - win_h).max(0));
                    unsafe { (sdl.set_window_position)(window, cx, cy) };
                    wx = cx;
                    wy = cy;
                    mouse_cx = (wx - usable.x) as f32 + win_w as f32 * 0.5;
                    mouse_cy = (wy - usable.y) as f32 + win_h as f32 * 0.5;
                }
            }
            last_gx = gx;
            last_gy = gy;
        }

        let hovered = if overlay_mode {
            let hb = mouse_hitbox_rect(mouse_cx, mouse_cy, mouse_size, win_w, win_h);
            let in_mouse = cursor_lx >= hb.0 as f32
                && cursor_lx <= (hb.0 as f32 + hb.2 as f32)
                && cursor_ly >= hb.1 as f32
                && cursor_ly <= (hb.1 as f32 + hb.3 as f32);
            let in_hud = hud.open
                && cursor_lx >= hud.panel_rect[0]
                && cursor_lx <= hud.panel_rect[0] + hud.panel_rect[2]
                && cursor_ly >= hud.panel_rect[1]
                && cursor_ly <= hud.panel_rect[1] + hud.panel_rect[3];
            in_mouse || in_hud
        } else {
            gx >= wx as f32 && gx <= (wx + win_w) as f32 && gy >= wy as f32 && gy <= (wy + win_h) as f32
        };

        let world_mouse_x = if overlay_mode { wx as f32 + mouse_cx } else { wx as f32 + win_w as f32 * 0.5 };
        let world_mouse_y = if overlay_mode { wy as f32 + mouse_cy } else { wy as f32 + mouse_size as f32 * 0.48 };
        let target_lx = ((gx - world_mouse_x) / 560.0).clamp(-1.0, 1.0);
        let target_ly = ((gy - world_mouse_y) / 420.0).clamp(-1.0, 1.0);
        smooth_lx += (target_lx - smooth_lx) * 0.18;
        smooth_ly += (target_ly - smooth_ly) * 0.18;

        // 4. Sync Gateway + Live Chat Stream State
        let (live_mode, mut env, gw_label, pending_approvals, gw_celebrated) = {
            if let Ok(mut g) = gw_shared.lock() {
                let fin = g.just_finished_busy;
                g.just_finished_busy = false;
                (g.mode, g.env.clone(), g.label.clone(), g.pending_approvals, fin)
            } else {
                (WorkMode::Idle, EnvTelemetry::default(), "STANDALONE".into(), 0, false)
            }
        };
        env.quirks_enabled = quirks_enabled;
        hud.pending_approvals = pending_approvals;

        let mut chat_mode_override = None;
        let mut chat_celebrated = false;
        if let Ok(mut cs) = chat_shared.lock() {
            chat_mode_override = cs.live_mode;
            if !cs.status_line.is_empty() {
                hud.status = cs.status_line.clone();
            }
            if !cs.reply_text.is_empty() {
                hud.reply = cs.reply_text.clone();
            }
            if cs.finished_pulse {
                cs.finished_pulse = false;
                chat_celebrated = true;
            }
        }

        let active_mode = demo_mode.or(chat_mode_override).unwrap_or(live_mode);
        if (gw_celebrated && demo_mode.is_none()) || chat_celebrated {
            brain.trigger_emote(Emote::Celebrate, t);
        }

        // 5. Desktop-wide living creature AI (scurries, stalks cursor, crouches & pounces, zoomies & rolling hamster ball!)
        let zoomies = brain.is_zoomies();
        let hamster_ball = brain.is_hamster_ball();
        let roam_paused = !roam_enabled
            || dragging
            || hud.open
            || !visible
            || brain.is_napping()
            || (!zoomies && !hamster_ball && brain.has_active_toy_or_emote())
            || active_mode.is_task_active();

        let (bounds_w, bounds_h) = if overlay_mode {
            (win_w as f32, win_h as f32)
        } else {
            (usable.w as f32, usable.h as f32)
        };
        let roam_cursor_x = if overlay_mode { cursor_lx } else { gx - usable.x as f32 };
        let roam_cursor_y = if overlay_mode { cursor_ly } else { gy - usable.y as f32 };

        if roam_enabled && !dragging && !hud.open && visible {
            let step_out = roam_ai.step(
                t,
                dt,
                bounds_w,
                bounds_h,
                stage_margin,
                roam_cursor_x,
                roam_cursor_y,
                cursor_speed,
                hovered,
                zoomies,
                hamster_ball,
                roam_paused,
            );
            mouse_cx = step_out.cx;
            mouse_cy = step_out.cy;
            brain.set_roam_motion(step_out.vx, step_out.vy, step_out.crouch, step_out.jump_arc);
            if hamster_ball {
                // Roll 3D hamster ball 1:1 with desktop travel distance!
                let ball_px_r = (mouse_size as f32 * 0.30).max(55.0);
                ball_roll_z -= (step_out.vx * dt) / ball_px_r;
                ball_pitch_x += (step_out.vy * dt) / ball_px_r;
                brain.set_ball_spin(ball_roll_z, ball_pitch_x);
            }
            if step_out.dodged {
                brain.trigger_pulse(0.95);
                if overlay_mode {
                    desktop_trail.burst(mouse_cx, mouse_cy + mouse_size as f32 * 0.22, 10, [1.0, 0.42, 0.36]);
                }
            }
            if step_out.landed {
                brain.on_land_bounce();
                if overlay_mode {
                    desktop_trail.burst(mouse_cx, mouse_cy + mouse_size as f32 * 0.28, 12, [0.30, 1.0, 0.80]);
                }
            }

            // Spawn luminous world-space holographic pawprint / stardust trail behind him across the desktop!
            let spd = step_out.vx.hypot(step_out.vy);
            if overlay_mode && (spd > 42.0 || step_out.jump_arc > 0.05) {
                let interval = if zoomies || hamster_ball || step_out.jump_arc > 0.05 { 0.032 } else { 0.068 };
                if t - desktop_trail.last_spawn_t >= interval {
                    desktop_trail.last_spawn_t = t;
                    let col = if zoomies {
                        [1.0, 0.78, 0.28]
                    } else if hamster_ball {
                        [0.26, 1.0, 0.78]
                    } else if step_out.jump_arc > 0.05 {
                        [0.72, 0.48, 1.0]
                    } else {
                        [0.26, 0.96, 1.0]
                    };
                    let jitter = ((t * 37.0).sin()) * 9.0;
                    desktop_trail.spawn(
                        mouse_cx + jitter,
                        mouse_cy + mouse_size as f32 * 0.26,
                        -step_out.vx * 0.12,
                        -step_out.vy * 0.12 - 10.0,
                        if zoomies || hamster_ball { 3.1 } else { 2.3 },
                        if zoomies || hamster_ball { 0.92 } else { 0.72 },
                        col,
                    );
                }
            }

            if !overlay_mode {
                let nx = (usable.x as f32 + mouse_cx - win_w as f32 * 0.5).round() as i32;
                let ny = (usable.y as f32 + mouse_cy - win_h as f32 * 0.5).round() as i32;
                let cx = nx.clamp(usable.x, usable.x + (usable.w - win_w).max(0));
                let cy = ny.clamp(usable.y, usable.y + (usable.h - win_h).max(0));
                if cx != wx || cy != wy {
                    unsafe { (sdl.set_window_position)(window, cx, cy) };
                }
            }
        } else {
            brain.set_locomotion(0.0, 0.0);
            if dragging || hud.open {
                roam_ai.sync_pos(mouse_cx, mouse_cy, t + 1.8);
            }
        }

        // 6. Step character brain + GPU-skinned render + desktop trails + floating 2D HUD
        let target_fps = if !visible {
            4 // ultra-low idle poll while hidden
        } else {
            brain.target_fps(active_mode, hovered, hud.open)
        };

        if visible {
            brain.update(t, dt, active_mode, smooth_lx, smooth_ly, &env);
            let (mut pw, mut ph) = (win_w, win_h);
            unsafe { (sdl.get_window_size_in_pixels)(window, &mut pw, &mut ph) };
            let scale_x = pw as f32 / win_w.max(1) as f32;
            let scale_y = ph as f32 / win_h.max(1) as f32;

            let live_lbl = if !brain.activity_label.is_empty() {
                brain.activity_label.as_str()
            } else if active_mode != WorkMode::Idle {
                gw_label.as_str()
            } else {
                ""
            };

            hud.verts.clear();
            if overlay_mode {
                desktop_trail.update_and_draw(dt, &mut hud);
                hud.build_anchored(
                    win_w as f32,
                    win_h as f32,
                    mouse_cx,
                    mouse_cy,
                    mouse_size as f32 * 0.34,
                    t,
                    hovered,
                    live_lbl,
                );
            } else {
                hud.build(win_w as f32, win_h as f32, mouse_size as f32, t, hovered, live_lbl);
            }

            // Update X11 click-through ShapeInput mask so 99% of desktop passes clicks straight through!
            if let Some(ov) = &x11_overlay {
                if dragging {
                    if !last_shape_state.5 {
                        ov.set_input_rects(&[(0, 0, win_w.max(1) as u16, win_h.max(1) as u16)]);
                        last_shape_state.5 = true;
                    }
                } else {
                    let hb = mouse_hitbox_rect(mouse_cx, mouse_cy, mouse_size, win_w, win_h);
                    let moved_enough = (hb.0 - last_shape_state.0).abs() >= 4
                        || (hb.1 - last_shape_state.1).abs() >= 4
                        || (hb.2 as i32 - last_shape_state.2 as i32).abs() >= 4
                        || (hb.3 as i32 - last_shape_state.3 as i32).abs() >= 4
                        || hud.open != last_shape_state.4
                        || last_shape_state.5;
                    if moved_enough {
                        if hud.open && hud.panel_rect[2] > 10.0 {
                            let pr = (
                                hud.panel_rect[0].round().max(0.0) as i16,
                                hud.panel_rect[1].round().max(0.0) as i16,
                                hud.panel_rect[2].round().max(1.0) as u16,
                                hud.panel_rect[3].round().max(1.0) as u16,
                            );
                            ov.set_input_rects(&[hb, pr]);
                        } else {
                            ov.set_input_rects(&[hb]);
                        }
                        last_shape_state = (hb.0, hb.1, hb.2, hb.3, hud.open, false);
                    }
                }
            }

            // Scale 2D trails & HUD logical coordinates to framebuffer pixel coordinates if HiDPI
            if (scale_x - 1.0).abs() > 0.01 || (scale_y - 1.0).abs() > 0.01 {
                for v in hud.verts.chunks_exact_mut(6) {
                    v[0] *= scale_x;
                    v[1] *= scale_y;
                }
            }

            let m_px_w = (mouse_size as f32 * scale_x).round() as i32;
            let m_px_h = (mouse_size as f32 * scale_y).round() as i32;
            let (mvx, mvy) = if overlay_mode {
                let vx = ((mouse_cx - mouse_size as f32 * 0.5) * scale_x).round() as i32;
                let vy = (ph as f32 - (mouse_cy + mouse_size as f32 * 0.5) * scale_y).round() as i32;
                (vx, vy)
            } else {
                ((pw - m_px_w) / 2, ph - m_px_h)
            };
            renderer.render(pw, ph, [mvx, mvy, m_px_w, m_px_h], t, active_mode, &brain, &hud.verts);
            unsafe { (sdl.gl_swap_window)(window) };

            if let (Some(th), Some(set_tip)) = (&tray_handle, sdl.set_tray_tooltip) {
                let tip = if !live_lbl.is_empty() {
                    format!("Obsidian Mouse · {live_lbl}")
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

        // Adaptive Frame Pacing (60 FPS active -> 30 FPS calm -> 15 FPS nap -> 4 Hz hidden!)
        let frame_budget = Duration::from_nanos(1_000_000_000 / target_fps.max(1));
        let spent = frame_start.elapsed();
        if spent < frame_budget {
            std::thread::sleep(frame_budget - spent);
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
    use crate::gateway::{json_escape, json_get_bool, json_get_f64, json_get_str};

    #[test]
    fn hd_mesh_and_gpu_skinning_invariants() {
        assert!(V_COUNT >= 310, "HD sculpted mesh should include crown gems, chest core, nose gem, tail finial");
        assert!(T_COUNT >= 550);
        assert!(E_COUNT >= 580);
        let mut brain = CharacterBrain::new(7);
        let env = EnvTelemetry { quirks_enabled: true, ..Default::default() };
        let pose = brain.update(1.0, 1.0 / 60.0, WorkMode::Coding, 0.2, -0.1, &env);
        let bones = compute_bone_matrices(&pose);
        for m in &bones {
            assert!(m.iter().all(|v| v.is_finite()));
        }
    }

    #[test]
    fn adaptive_fps_scales_by_activity() {
        let mut brain = CharacterBrain::new(11);
        let env = EnvTelemetry { quirks_enabled: false, ..Default::default() };
        assert_eq!(brain.target_fps(WorkMode::Idle, false, false), 30);
        assert_eq!(brain.target_fps(WorkMode::Idle, true, false), 60);
        assert_eq!(brain.target_fps(WorkMode::Coding, false, false), 60);
        brain.trigger_emote(Emote::Nap, 0.0);
        brain.update(0.1, 1.0 / 30.0, WorkMode::Idle, 0.0, 0.0, &env);
        assert_eq!(brain.target_fps(WorkMode::Idle, false, false), 15);
    }

    #[test]
    fn zero_dep_json_helpers_and_hud_build() {
        let sample = r#"{"pending_approvals":2,"busy":true,"active_tool":"edit_file","temp_c":74.5}"#;
        assert_eq!(json_get_f64(sample, "pending_approvals"), Some(2.0));
        assert_eq!(json_get_f64(sample, "temp_c"), Some(74.5));
        assert_eq!(json_get_bool(sample, "busy"), Some(true));
        assert_eq!(json_get_str(sample, "active_tool").as_deref(), Some("edit_file"));
        assert_eq!(json_escape("a\"b\nc"), "a\\\"b\\nc");

        let mut hud = HudState::new();
        hud.open = true;
        hud.pending_approvals = 1;
        hud.input = "fix tests".into();
        hud.build(344.0, 358.0, 210.0, 1.0, true, "CODING");
        assert!(hud.verts.len() > 600, "HUD should generate glass panel, pills, and bitmap text quads");
    }

    #[test]
    fn all_toys_emotes_and_modes_generate_valid_props() {
        let mut brain = CharacterBrain::new(19);
        let mut tri_buf = Vec::with_capacity(MAX_PROP_TRIS * 3 * 10);
        let mut line_buf = Vec::with_capacity(MAX_EXTRA_LINES * 2 * 5);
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
            t += 1.0 / 60.0;
            let pose = brain.update(t, 1.0 / 60.0, WorkMode::Idle, 0.3, -0.2, &env);
            let bones = compute_bone_matrices(&pose);
            let anchors = [
                m4_transform_pt(&bones[1], VERTICES[83].pos),
                m4_transform_pt(&bones[1], VERTICES[76].pos),
                m4_transform_pt(&bones[1], VERTICES[80].pos),
            ];
            tri_buf.clear();
            line_buf.clear();
            let mut sink = GeometrySink {
                tri_buf: &mut tri_buf,
                tri_count: 0,
                max_tris: MAX_PROP_TRIS,
                line_buf: &mut line_buf,
                line_count: 0,
                max_lines: MAX_EXTRA_LINES,
            };
            build_scene_extras(&mut sink, anchors, &pose, t, 0.0, brain.pulse);
            assert!(sink.line_count > 70);
        }
    }

    #[test]
    fn desktop_roam_ai_navigates_within_bounds_and_drives_gait() {
        let mut roam = RoamAi::new(1600.0, 920.0, 1337);
        let mut brain = CharacterBrain::new(1337);
        let env = EnvTelemetry { quirks_enabled: false, ..Default::default() };
        let mut moved = false;
        let mut saw_walking_fps = false;
        let margin = 140.0;
        for step in 0..360 {
            let t = step as f32 / 60.0;
            let out = roam.step(t, 1.0 / 60.0, 2560.0, 1440.0, margin, 1280.0, 720.0, 0.0, false, false, false, false);
            assert!(out.cx >= margin - 1.0 && out.cx <= 2560.0 - margin + 1.0, "x out of bounds: {}", out.cx);
            assert!(out.cy >= 0.0 && out.cy <= 1440.0, "y out of bounds: {}", out.cy);
            if (out.cx - 1600.0).abs() > 25.0 || (out.cy - 920.0).abs() > 25.0 {
                moved = true;
            }
            brain.set_roam_motion(out.vx, out.vy, out.crouch, out.jump_arc);
            let pose = brain.update(t, 1.0 / 60.0, WorkMode::Idle, 0.0, 0.0, &env);
            assert!(pose.body_yaw.is_finite());
            if out.vx.hypot(out.vy) > 15.0 && brain.target_fps(WorkMode::Idle, false, false) == 60 {
                saw_walking_fps = true;
            }
        }
        assert!(moved, "mouse should roam across full desktop after initial pause");
        assert!(saw_walking_fps, "roaming gait should ramp to 60 FPS");

        // Verify Hamster Ball rolling + edge ricochet physics!
        let mut ball_roam = RoamAi::new(2400.0, 720.0, 4242);
        let mut bounced = false;
        for step in 0..240 {
            let t = step as f32 / 60.0;
            let out = ball_roam.step(t, 1.0 / 60.0, 2560.0, 1440.0, margin, 1280.0, 720.0, 0.0, false, false, true, false);
            assert!(out.cx >= margin - 1.0 && out.cx <= 2560.0 - margin + 1.0);
            assert!(out.cy >= margin - 1.0 && out.cy <= 1440.0 - margin + 1.0);
            if out.landed {
                bounced = true;
            }
        }
        assert!(bounced || (ball_roam.x - 2400.0).hypot(ball_roam.y - 720.0) > 120.0);
    }
}
