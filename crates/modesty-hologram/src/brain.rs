//! AAA 15-bone spring-damped character brain, task reactivity, autonomous quirks,
//! interactive 3D toys, emotes, user/environment telemetry & 96-slot particle pool.

use std::f32::consts::PI;

pub const MAX_PARTICLES: usize = 96;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WorkMode {
    Idle,
    Coding,
    Building,
    Searching,
    Reading,
    Writing,
    Thinking,
    Swarm,
    Listening,
    Alert,
    Error,
}

impl WorkMode {
    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "coding" | "working" => Self::Coding,
            "building" | "shell" => Self::Building,
            "searching" | "debugging" => Self::Searching,
            "reading" | "research" => Self::Reading,
            "writing" | "streaming" => Self::Writing,
            "thinking" | "busy" => Self::Thinking,
            "swarm" | "subagents" => Self::Swarm,
            "listening" | "voice" => Self::Listening,
            "alert" | "approval" => Self::Alert,
            "error" | "oops" => Self::Error,
            _ => Self::Idle,
        }
    }

    pub fn classify_tool(tool: &str) -> Self {
        let s = tool.to_ascii_lowercase();
        if s.is_empty() {
            return Self::Coding;
        }
        if s.contains("subagent") || s.contains("swarm") || s.contains("delegate") || s.contains("spawn") {
            return Self::Swarm;
        }
        if s.contains("shell")
            || s.contains("bash")
            || s.contains("run_command")
            || s.contains("cargo")
            || s.contains("npm")
            || s.contains("build")
            || s.contains("test")
            || s.contains("deploy")
            || s.contains("git")
        {
            return Self::Building;
        }
        if s.contains("grep")
            || s.contains("search")
            || s.contains("find")
            || s.contains("glob")
            || s.contains("browser")
            || s.contains("debug")
        {
            return Self::Searching;
        }
        if s.contains("read_file")
            || s.contains("list_dir")
            || s.contains("fetch")
            || s.contains("doc")
            || s.contains("body_state")
            || s.contains("senses")
        {
            return Self::Reading;
        }
        if s.contains("voice") || s.contains("tts") || s.contains("stt") || s.contains("audio") {
            return Self::Listening;
        }
        Self::Coding
    }

    pub fn is_task_active(self) -> bool {
        !matches!(self, Self::Idle | Self::Alert | Self::Error)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Coding => "coding",
            Self::Building => "building",
            Self::Searching => "searching",
            Self::Reading => "reading",
            Self::Writing => "writing",
            Self::Thinking => "thinking",
            Self::Swarm => "swarm",
            Self::Listening => "listening",
            Self::Alert => "alert",
            Self::Error => "error",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Toy {
    Cheese,
    Yarn,
    Laser,
    Coffee,
    Cube,
    Umbrella,
    Music,
    Drone,
    Juggle,
    Party,
    Wheel,
    HamsterBall,
}

impl Toy {
    pub const ALL: [Toy; 12] = [
        Toy::Cheese,
        Toy::Yarn,
        Toy::Laser,
        Toy::Coffee,
        Toy::Cube,
        Toy::Umbrella,
        Toy::Music,
        Toy::Drone,
        Toy::Juggle,
        Toy::Party,
        Toy::Wheel,
        Toy::HamsterBall,
    ];

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "cheese" => Some(Self::Cheese),
            "yarn" => Some(Self::Yarn),
            "laser" => Some(Self::Laser),
            "coffee" => Some(Self::Coffee),
            "cube" | "tesseract" => Some(Self::Cube),
            "umbrella" | "rain" => Some(Self::Umbrella),
            "music" | "dj" | "synth" => Some(Self::Music),
            "drone" | "glider" => Some(Self::Drone),
            "juggle" => Some(Self::Juggle),
            "party" | "fireworks" => Some(Self::Party),
            "wheel" | "run" | "exercise" => Some(Self::Wheel),
            "ball" | "hamster" | "hamsterball" | "hamster-ball" | "roll" => Some(Self::HamsterBall),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cheese => "Holo-Cheese Wedge",
            Self::Yarn => "Plasma Yarn Orb",
            Self::Laser => "Laser Pointer Chase",
            Self::Coffee => "Cyber-Espresso (Zoomies)",
            Self::Cube => "4D Tesseract Cube",
            Self::Umbrella => "Cyber-Rain Parasol",
            Self::Music => "Mini DJ Synth",
            Self::Drone => "Holo-Drone Glider",
            Self::Juggle => "Crown Juggle",
            Self::Party => "Fireworks Party",
            Self::Wheel => "Holo-Wheel Sprint",
            Self::HamsterBall => "Hamster Ball Roll",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Emote {
    Wave,
    Celebrate,
    Pet,
    Groom,
    Stretch,
    TailChase,
    Nap,
    Startle,
    TipCrown,
    Somersault,
    Zoomies,
    Peekaboo,
    Boop,
}

impl Emote {
    pub const ALL: [Emote; 13] = [
        Emote::Wave,
        Emote::Celebrate,
        Emote::Pet,
        Emote::Groom,
        Emote::Stretch,
        Emote::TailChase,
        Emote::Nap,
        Emote::Startle,
        Emote::TipCrown,
        Emote::Somersault,
        Emote::Zoomies,
        Emote::Peekaboo,
        Emote::Boop,
    ];

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "wave" => Some(Self::Wave),
            "celebrate" | "victory" => Some(Self::Celebrate),
            "pet" => Some(Self::Pet),
            "groom" => Some(Self::Groom),
            "stretch" | "yawn" => Some(Self::Stretch),
            "tail_chase" | "tail" => Some(Self::TailChase),
            "nap" | "sleep" => Some(Self::Nap),
            "startle" | "glitch" => Some(Self::Startle),
            "tip_crown" | "crown" => Some(Self::TipCrown),
            "somersault" | "roll" => Some(Self::Somersault),
            "zoomies" => Some(Self::Zoomies),
            "peekaboo" => Some(Self::Peekaboo),
            "boop" => Some(Self::Boop),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Wave => "Wave Hello",
            Self::Celebrate => "Backflip & Celebrate",
            Self::Pet => "Pet / Head Scritch",
            Self::Groom => "Groom Whiskers",
            Self::Stretch => "Stretch & Yawn",
            Self::TailChase => "Chase Tail",
            Self::Nap => "Cozy Nap",
            Self::Startle => "Startle Glitch",
            Self::TipCrown => "Tip Crown",
            Self::Somersault => "Barrel Roll",
            Self::Zoomies => "Zoomies!",
            Self::Peekaboo => "Peek-a-Boo",
            Self::Boop => "Boop Nose",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PropKind {
    None,
    CodeConsole,
    WrenchGear,
    MagnifyingRadar,
    HoloTome,
    QuillRibbon,
    NeuralGyro,
    SwarmDrones,
    AudioRings,
    WarningBeacon,
    DizzyStars,
    Toy(Toy),
}

#[derive(Clone, Debug, Default)]
pub struct EnvTelemetry {
    pub gpu_temp_c: Option<f32>,
    pub gpu_util: f32,
    pub cpu_load: f32,
    pub mem_pct: f32,
    pub subagents: u32,
    pub active_tool: String,
    pub quirks_enabled: bool,
    pub circadian_override_hour: Option<f32>,
}

#[derive(Copy, Clone, Debug)]
pub struct CircadianProfile {
    pub period: &'static str,
    pub warmth: f32,
    pub night: f32,
    pub energy: f32,
}

pub fn circadian_profile(override_hour: Option<f32>) -> CircadianProfile {
    let h = override_hour.unwrap_or_else(|| {
        #[cfg(unix)]
        unsafe {
            let mut now: libc::time_t = 0;
            libc::time(&mut now);
            let mut tm: libc::tm = std::mem::zeroed();
            if !libc::localtime_r(&now, &mut tm).is_null() {
                return tm.tm_hour as f32 + (tm.tm_min as f32) / 60.0;
            }
        }
        14.0
    });
    if (5.0..11.0).contains(&h) {
        CircadianProfile { period: "morning", warmth: 0.22, night: 0.05, energy: 1.05 }
    } else if (11.0..17.5).contains(&h) {
        CircadianProfile { period: "afternoon", warmth: 0.12, night: 0.0, energy: 1.0 }
    } else if (17.5..22.0).contains(&h) {
        CircadianProfile { period: "evening", warmth: 0.45, night: 0.24, energy: 0.92 }
    } else {
        CircadianProfile { period: "night", warmth: 0.08, night: 0.72, energy: 0.76 }
    }
}

#[derive(Copy, Clone, Default)]
pub struct Spring {
    pub v: f32,
    pub vel: f32,
}

impl Spring {
    pub fn new(v: f32) -> Self {
        Self { v, vel: 0.0 }
    }
    #[inline]
    pub fn step(&mut self, target: f32, stiffness: f32, damping: f32, dt: f32) -> f32 {
        let f = (target - self.v) * stiffness - self.vel * damping;
        self.vel += f * dt;
        self.v += self.vel * dt;
        self.v
    }
}

#[derive(Copy, Clone)]
pub struct Particle {
    pub active: bool,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub life: f32,
    pub max_life: f32,
    pub mat: u8,
    pub size: f32,
    pub drag: f32,
    pub gravity: f32,
    pub spiral: f32,
}

impl Default for Particle {
    fn default() -> Self {
        Self {
            active: false,
            pos: [0.0; 3],
            vel: [0.0; 3],
            life: 0.0,
            max_life: 1.0,
            mat: 0,
            size: 5.0,
            drag: 0.96,
            gravity: 0.0,
            spiral: 0.0,
        }
    }
}

#[derive(Copy, Clone)]
pub struct Pose {
    pub body_yaw: f32,
    pub body_pitch: f32,
    pub body_roll: f32,
    pub body_x: f32,
    pub hover_y: f32,
    pub squash_y: f32,

    pub head_yaw: f32,
    pub head_pitch: f32,
    pub head_roll: f32,

    pub ear_l: f32,
    pub ear_r: f32,
    pub ear_yaw_l: f32,
    pub ear_yaw_r: f32,

    pub crown_lift: f32,
    pub crown_yaw: f32,
    pub crown_pitch: f32,
    pub crown_roll: f32,
    pub crown_x: f32,
    pub crown_z: f32,

    pub paw_l: [f32; 3],
    pub paw_l_pitch: f32,
    pub paw_l_roll: f32,
    pub paw_r: [f32; 3],
    pub paw_r_pitch: f32,
    pub paw_r_roll: f32,

    pub foot_l_pitch: f32,
    pub foot_r_pitch: f32,
    pub foot_l_y: f32,
    pub foot_r_y: f32,

    pub eye_open_l: f32,
    pub eye_open_r: f32,
    pub eye_happy: f32,
    pub eye_focus: f32,
    pub eye_gaze: [f32; 2],

    pub tail_phase: f32,
    pub tail_curl: f32,
    pub tail_wag_amp: f32,
    pub tail_lag: [f32; 2],

    pub sniff: f32,
    pub breath: f32,
    pub warm_glow: f32,
    pub night_glow: f32,
    pub happy_glow: f32,
    pub glitch: f32,
    pub eye_mood: [f32; 3],

    pub prop: PropKind,
    pub prop_t: f32,
    pub prop_intensity: f32,
    pub subagent_count: u32,
    pub laser_pos: [f32; 2],
    pub ball_spin: [f32; 2],
}

impl Default for Pose {
    fn default() -> Self {
        Self {
            body_yaw: 0.0,
            body_pitch: 0.06,
            body_roll: 0.0,
            body_x: 0.0,
            hover_y: 0.0,
            squash_y: 1.0,
            head_yaw: 0.0,
            head_pitch: 0.0,
            head_roll: 0.0,
            ear_l: 0.0,
            ear_r: 0.0,
            ear_yaw_l: 0.0,
            ear_yaw_r: 0.0,
            crown_lift: 0.014,
            crown_yaw: 0.0,
            crown_pitch: 0.0,
            crown_roll: 0.0,
            crown_x: 0.0,
            crown_z: 0.0,
            paw_l: [0.0; 3],
            paw_l_pitch: 0.0,
            paw_l_roll: 0.0,
            paw_r: [0.0; 3],
            paw_r_pitch: 0.0,
            paw_r_roll: 0.0,
            foot_l_pitch: 0.0,
            foot_r_pitch: 0.0,
            foot_l_y: 0.0,
            foot_r_y: 0.0,
            eye_open_l: 1.0,
            eye_open_r: 1.0,
            eye_happy: 0.0,
            eye_focus: 0.0,
            eye_gaze: [0.0; 2],
            tail_phase: 0.0,
            tail_curl: 0.0,
            tail_wag_amp: 1.0,
            tail_lag: [0.0; 2],
            sniff: 0.0,
            breath: 0.0,
            warm_glow: 0.0,
            night_glow: 0.0,
            happy_glow: 0.0,
            glitch: 0.0,
            eye_mood: [0.26, 0.93, 1.0],
            prop: PropKind::None,
            prop_t: 0.0,
            prop_intensity: 0.0,
            subagent_count: 3,
            laser_pos: [0.0, 0.55],
            ball_spin: [0.0, 0.0],
        }
    }
}

#[derive(Copy, Clone)]
struct ActiveToy {
    toy: Toy,
    start_t: f32,
    duration: f32,
}

#[derive(Copy, Clone)]
struct ActiveEmote {
    emote: Emote,
    start_t: f32,
    duration: f32,
}

/// Fast deterministic xorshift32 PRNG (zero extra crate dependency!)
struct Rng(u32);
impl Rng {
    fn new(seed: u32) -> Self {
        Self(if seed == 0 { 0x9e37_79b9 } else { seed })
    }
    #[inline]
    fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }
    #[inline]
    fn f01(&mut self) -> f32 {
        (self.next_u32() & 0x00ff_ffff) as f32 / 16_777_216.0
    }
}

pub struct CharacterBrain {
    rng: Rng,
    // Springs
    sp_body_yaw: Spring,
    sp_body_pitch: Spring,
    sp_body_roll: Spring,
    sp_body_x: Spring,
    sp_hover_y: Spring,
    sp_squash_y: Spring,

    sp_head_yaw: Spring,
    sp_head_pitch: Spring,
    sp_head_roll: Spring,

    sp_ear_l: Spring,
    sp_ear_r: Spring,
    sp_ear_yaw_l: Spring,
    sp_ear_yaw_r: Spring,

    sp_crown_lift: Spring,
    sp_crown_yaw: Spring,
    sp_crown_pitch: Spring,
    sp_crown_roll: Spring,
    sp_crown_x: Spring,
    sp_crown_z: Spring,

    sp_paw_l: [Spring; 3],
    sp_paw_l_pitch: Spring,
    sp_paw_l_roll: Spring,
    sp_paw_r: [Spring; 3],
    sp_paw_r_pitch: Spring,
    sp_paw_r_roll: Spring,

    sp_foot_l_pitch: Spring,
    sp_foot_r_pitch: Spring,
    sp_foot_l_y: Spring,
    sp_foot_r_y: Spring,

    sp_eye_open_l: Spring,
    sp_eye_open_r: Spring,
    sp_eye_happy: Spring,
    sp_eye_focus: Spring,
    sp_eye_gaze_x: Spring,
    sp_eye_gaze_y: Spring,

    sp_tail_curl: Spring,
    sp_tail_wag: Spring,
    sp_tail_lag_x: Spring,
    sp_tail_lag_y: Spring,

    sp_sniff: Spring,
    sp_warm: Spring,
    sp_night: Spring,
    sp_happy: Spring,
    sp_glitch: Spring,

    // Timers & state
    next_blink_at: f32,
    blink_timer: f32,
    double_blink: bool,
    next_saccade_at: f32,
    saccade: [f32; 2],

    active_toy: Option<ActiveToy>,
    active_emote: Option<ActiveEmote>,
    next_quirk_at: f32,
    last_quirk_id: u8,
    napping: bool,

    pub pet_level: f32,
    pet_decay_timer: f32,
    pub is_dragging: bool,
    drag_vel: [f32; 2],
    walk_vel: [f32; 2],
    walk_phase: f32,
    roam_crouch: f32,
    roam_jump: f32,
    ball_spin: [f32; 2],
    click_combo: u8,
    last_click_t: f32,
    prev_look: [f32; 2],
    startle_cooldown: f32,
    caffeine_until: f32,
    last_user_act_t: f32,
    last_particle_t: f32,
    tail_phase: f32,
    pub pulse: f32,
    pub activity_label: String,
    pub pose: Pose,
    pub particles: [Particle; MAX_PARTICLES],
    particle_cursor: usize,
}

impl CharacterBrain {
    pub fn new(seed: u32) -> Self {
        Self {
            rng: Rng::new(seed),
            sp_body_yaw: Spring::new(0.0),
            sp_body_pitch: Spring::new(0.06),
            sp_body_roll: Spring::new(0.0),
            sp_body_x: Spring::new(0.0),
            sp_hover_y: Spring::new(0.0),
            sp_squash_y: Spring::new(1.0),
            sp_head_yaw: Spring::new(0.0),
            sp_head_pitch: Spring::new(0.0),
            sp_head_roll: Spring::new(0.0),
            sp_ear_l: Spring::new(0.0),
            sp_ear_r: Spring::new(0.0),
            sp_ear_yaw_l: Spring::new(0.0),
            sp_ear_yaw_r: Spring::new(0.0),
            sp_crown_lift: Spring::new(0.014),
            sp_crown_yaw: Spring::new(0.0),
            sp_crown_pitch: Spring::new(0.0),
            sp_crown_roll: Spring::new(0.0),
            sp_crown_x: Spring::new(0.0),
            sp_crown_z: Spring::new(0.0),
            sp_paw_l: [Spring::new(0.0); 3],
            sp_paw_l_pitch: Spring::new(0.0),
            sp_paw_l_roll: Spring::new(0.0),
            sp_paw_r: [Spring::new(0.0); 3],
            sp_paw_r_pitch: Spring::new(0.0),
            sp_paw_r_roll: Spring::new(0.0),
            sp_foot_l_pitch: Spring::new(0.0),
            sp_foot_r_pitch: Spring::new(0.0),
            sp_foot_l_y: Spring::new(0.0),
            sp_foot_r_y: Spring::new(0.0),
            sp_eye_open_l: Spring::new(1.0),
            sp_eye_open_r: Spring::new(1.0),
            sp_eye_happy: Spring::new(0.0),
            sp_eye_focus: Spring::new(0.0),
            sp_eye_gaze_x: Spring::new(0.0),
            sp_eye_gaze_y: Spring::new(0.0),
            sp_tail_curl: Spring::new(0.0),
            sp_tail_wag: Spring::new(1.0),
            sp_tail_lag_x: Spring::new(0.0),
            sp_tail_lag_y: Spring::new(0.0),
            sp_sniff: Spring::new(0.0),
            sp_warm: Spring::new(0.0),
            sp_night: Spring::new(0.0),
            sp_happy: Spring::new(0.0),
            sp_glitch: Spring::new(0.0),
            next_blink_at: 2.6,
            blink_timer: 0.0,
            double_blink: false,
            next_saccade_at: 1.4,
            saccade: [0.0; 2],
            active_toy: None,
            active_emote: None,
            next_quirk_at: 7.5,
            last_quirk_id: 255,
            napping: false,
            pet_level: 0.0,
            pet_decay_timer: 0.0,
            is_dragging: false,
            drag_vel: [0.0; 2],
            walk_vel: [0.0; 2],
            walk_phase: 0.0,
            roam_crouch: 0.0,
            roam_jump: 0.0,
            ball_spin: [0.0; 2],
            click_combo: 0,
            last_click_t: -10.0,
            prev_look: [0.0; 2],
            startle_cooldown: 0.0,
            caffeine_until: -10.0,
            last_user_act_t: 0.0,
            last_particle_t: 0.0,
            tail_phase: 0.0,
            pulse: 0.0,
            activity_label: String::new(),
            pose: Pose::default(),
            particles: [Particle::default(); MAX_PARTICLES],
            particle_cursor: 0,
        }
    }

    pub fn spawn_particle(
        &mut self,
        pos: [f32; 3],
        vel: [f32; 3],
        mat: u8,
        size: f32,
        max_life: f32,
        gravity: f32,
        spiral: f32,
        drag: f32,
    ) {
        let p = &mut self.particles[self.particle_cursor];
        self.particle_cursor = (self.particle_cursor + 1) % MAX_PARTICLES;
        p.active = true;
        p.pos = pos;
        p.vel = vel;
        p.life = 0.0;
        p.max_life = max_life;
        p.mat = mat;
        p.size = size;
        p.gravity = gravity;
        p.spiral = spiral;
        p.drag = drag;
    }

    pub fn burst_particles(
        &mut self,
        count: usize,
        center: [f32; 3],
        speed: f32,
        mats: &[u8],
        size: f32,
        life: f32,
        gravity: f32,
    ) {
        for i in 0..count {
            let a = self.rng.f01() * PI * 2.0;
            let elev = (self.rng.f01() - 0.2) * PI * 0.7;
            let sp = speed * (0.45 + self.rng.f01() * 0.85);
            let vel = [
                a.cos() * elev.cos() * sp,
                elev.sin() * sp + 0.35,
                a.sin() * elev.cos() * sp,
            ];
            let mat = mats[i % mats.len()];
            let sz = size * (0.75 + self.rng.f01() * 0.55);
            let lf = life * (0.7 + self.rng.f01() * 0.6);
            self.spawn_particle(center, vel, mat, sz, lf, gravity, 0.0, 0.95);
        }
    }

    pub fn trigger_pulse(&mut self, strength: f32) {
        self.pulse = self.pulse.max(strength);
        self.sp_crown_lift.vel += 0.9 * strength;
        self.sp_squash_y.vel += 1.1 * strength;
    }

    pub fn clear_toy(&mut self) {
        self.active_toy = None;
    }

    pub fn play_toy(&mut self, toy: Toy, t: f32, duration_opt: Option<f32>) {
        self.napping = false;
        self.active_emote = None;
        let duration = duration_opt.unwrap_or(match toy {
            Toy::Party => 7.5,
            Toy::Coffee => 9.5,
            Toy::Wheel => 13.0,
            Toy::HamsterBall => 18.0,
            _ => 13.0,
        });
        self.active_toy = Some(ActiveToy { toy, start_t: t, duration });
        self.sp_squash_y.vel += 1.4;
        self.sp_crown_lift.vel += 0.9;
        match toy {
            Toy::Party => self.burst_particles(28, [0.0, 0.95, 0.08], 1.35, &[0, 2, 4, 5, 6], 7.8, 1.5, -0.85),
            Toy::Cheese => self.burst_particles(10, [0.0, 0.05, 0.48], 0.55, &[4], 6.4, 0.9, -0.3),
            Toy::Cube => self.burst_particles(12, [0.0, 0.0, 0.52], 0.65, &[5, 0], 6.0, 1.0, 0.15),
            Toy::Laser => self.burst_particles(8, [0.25, -0.68, 0.45], 0.6, &[2, 4], 5.6, 0.6, 0.0),
            Toy::Wheel => self.burst_particles(14, [0.0, -0.55, 0.0], 0.85, &[4, 0, 6], 5.8, 0.85, -0.25),
            Toy::HamsterBall => self.burst_particles(18, [0.0, 0.10, 0.0], 1.05, &[0, 6, 4], 6.0, 1.0, 0.05),
            _ => {}
        }
    }

    pub fn trigger_emote(&mut self, emote: Emote, t: f32) {
        self.napping = emote == Emote::Nap;
        if emote != Emote::Nap {
            self.active_toy = None;
        }
        let duration = match emote {
            Emote::Wave => 2.8,
            Emote::Celebrate => 3.4,
            Emote::Pet => 2.6,
            Emote::Groom => 3.6,
            Emote::Stretch => 3.2,
            Emote::TailChase => 3.8,
            Emote::Nap => 24.0,
            Emote::Startle => 1.5,
            Emote::TipCrown => 2.4,
            Emote::Somersault => 1.85,
            Emote::Zoomies => 3.6,
            Emote::Peekaboo => 3.0,
            Emote::Boop => 1.6,
        };
        self.active_emote = Some(ActiveEmote { emote, start_t: t, duration });
        match emote {
            Emote::Celebrate => {
                self.sp_hover_y.vel += 1.6;
                self.sp_squash_y.vel += 2.2;
                self.sp_crown_lift.vel += 1.8;
                self.burst_particles(26, [0.0, 0.92, 0.1], 1.35, &[0, 2, 4, 5, 6], 7.4, 1.45, -0.85);
            }
            Emote::Startle => {
                self.sp_hover_y.vel += 1.25;
                self.sp_crown_lift.vel += 2.6;
                self.sp_squash_y.vel += 1.8;
                self.sp_glitch.v = 1.0;
                self.burst_particles(10, [0.0, 0.55, 0.2], 0.9, &[2, 0], 5.8, 0.65, 0.0);
            }
            Emote::Boop => {
                self.sp_head_pitch.vel -= 2.4;
                self.sp_squash_y.vel -= 1.6;
                self.sp_sniff.v = 1.0;
                self.burst_particles(8, [0.0, 0.25, 0.62], 0.55, &[4, 2], 5.5, 0.75, 0.1);
            }
            Emote::Somersault => {
                self.sp_hover_y.vel += 1.4;
                self.burst_particles(14, [0.0, 0.1, 0.0], 0.85, &[0, 5], 6.0, 0.9, 0.1);
            }
            Emote::Zoomies => {
                self.caffeine_until = self.caffeine_until.max(t + 4.0);
                self.burst_particles(16, [0.0, -0.2, 0.0], 1.1, &[0, 4, 6], 6.4, 0.9, 0.2);
            }
            Emote::Pet => {
                self.pet_level = (self.pet_level + 0.75).min(1.0);
                self.pet_decay_timer = 2.0;
                self.burst_particles(10, [0.0, 0.78, 0.18], 0.45, &[2, 4], 6.6, 1.15, 0.25);
            }
            _ => {}
        }
    }

    pub fn on_click(&mut self, t: f32, shift_random_toy: bool) {
        self.last_user_act_t = t;
        self.napping = false;
        self.trigger_pulse(0.85);
        if shift_random_toy {
            let idx = (self.rng.next_u32() as usize) % Toy::ALL.len();
            self.play_toy(Toy::ALL[idx], t, None);
            return;
        }
        if t - self.last_click_t < 0.75 {
            self.click_combo = self.click_combo.saturating_add(1);
        } else {
            self.click_combo = 1;
        }
        self.last_click_t = t;
        if self.click_combo >= 3 {
            self.click_combo = 0;
            let em = if self.rng.f01() < 0.5 { Emote::Celebrate } else { Emote::Zoomies };
            self.trigger_emote(em, t);
        } else if self.click_combo == 2 {
            self.trigger_emote(Emote::Somersault, t);
        } else {
            const SINGLES: [Emote; 4] = [Emote::Wave, Emote::TipCrown, Emote::Boop, Emote::Peekaboo];
            let em = SINGLES[(self.rng.next_u32() as usize) % SINGLES.len()];
            self.trigger_emote(em, t);
        }
    }

    pub fn on_pet_stroke(&mut self, t: f32, intensity: f32) {
        self.last_user_act_t = t;
        self.napping = false;
        self.pet_level = (self.pet_level + intensity).clamp(0.0, 1.0);
        self.pet_decay_timer = 1.65;
        if t - self.last_particle_t > 0.14 {
            self.last_particle_t = t;
            let ox = (self.rng.f01() - 0.5) * 0.42;
            let mat = if self.rng.f01() < 0.55 { 2 } else { 4 };
            let oy = 0.72 + self.rng.f01() * 0.2;
            let vy = 0.55 + self.rng.f01() * 0.25;
            self.spawn_particle(
                [ox, oy, 0.18],
                [ox * 0.4, vy, 0.1],
                mat,
                6.8,
                1.15,
                0.12,
                1.8,
                0.97,
            );
        }
    }

    pub fn on_drag_state(&mut self, dragging: bool, vx: f32, vy: f32, t: f32) {
        if dragging {
            self.last_user_act_t = t;
            self.napping = false;
            self.is_dragging = true;
            self.drag_vel[0] = lerp(self.drag_vel[0], vx, 0.45).clamp(-35.0, 35.0);
            self.drag_vel[1] = lerp(self.drag_vel[1], vy, 0.45).clamp(-35.0, 35.0);
        } else if self.is_dragging {
            self.is_dragging = false;
            self.sp_squash_y.vel -= 2.8;
            self.sp_hover_y.vel -= 0.9;
            self.sp_crown_lift.vel += 1.25;
            self.drag_vel[0] *= 0.2;
            self.drag_vel[1] *= 0.2;
            self.burst_particles(8, [0.0, -0.68, 0.1], 0.55, &[0], 5.2, 0.65, 0.05);
        }
    }

    pub fn notify_user_activity(&mut self, t: f32) {
        self.last_user_act_t = t;
    }

    /// Feed real desktop roaming velocity (pixels/sec), pounce crouch [0..1], and jump arc [0..1]
    /// so the 3D mouse turns, scurries, crouches with a butt-wiggle, leaps, and trails sparks!
    pub fn set_locomotion(&mut self, vx_px_s: f32, vy_px_s: f32) {
        self.walk_vel = [vx_px_s, vy_px_s];
        self.roam_crouch = 0.0;
        self.roam_jump = 0.0;
    }

    pub fn set_roam_motion(&mut self, vx_px_s: f32, vy_px_s: f32, crouch: f32, jump_arc: f32) {
        self.walk_vel = [vx_px_s, vy_px_s];
        self.roam_crouch = crouch.clamp(0.0, 1.0);
        self.roam_jump = jump_arc.clamp(0.0, 1.0);
    }

    pub fn on_land_bounce(&mut self) {
        self.sp_squash_y.vel -= 2.6;
        self.sp_hover_y.vel -= 0.7;
        self.sp_crown_lift.vel += 1.4;
        self.burst_particles(10, [0.0, -0.66, 0.08], 0.65, &[0, 4, 6], 5.4, 0.72, -0.3);
    }

    pub fn is_napping(&self) -> bool {
        self.napping
    }

    pub fn has_active_toy_or_emote(&self) -> bool {
        self.active_toy.is_some() || self.active_emote.is_some()
    }

    pub fn is_zoomies(&self) -> bool {
        matches!(self.active_emote, Some(ActiveEmote { emote: Emote::Zoomies, .. }))
    }

    pub fn is_hamster_ball(&self) -> bool {
        matches!(self.active_toy, Some(ActiveToy { toy: Toy::HamsterBall, .. }))
    }

    pub fn set_ball_spin(&mut self, roll_z: f32, pitch_x: f32) {
        self.ball_spin = [roll_z, pitch_x];
    }

    /// Adaptive frame-rate hint: 60 FPS when active/roaming/interacting, 30 FPS calm idle, 15 FPS nap.
    pub fn target_fps(&self, mode: WorkMode, hovered: bool, hud_open: bool) -> u64 {
        let walking = self.walk_vel[0].hypot(self.walk_vel[1]) > 8.0 || self.roam_crouch > 0.05 || self.roam_jump > 0.02;
        if self.napping && !hovered && !hud_open && !walking && mode == WorkMode::Idle {
            return 15;
        }
        if hovered
            || hud_open
            || walking
            || self.is_dragging
            || self.pet_level > 0.04
            || self.pulse > 0.05
            || self.active_toy.is_some()
            || self.active_emote.is_some()
            || mode != WorkMode::Idle
        {
            return 60;
        }
        30
    }

    fn pick_autonomous_quirk(&mut self, t: f32, circ: CircadianProfile) {
        let afk_sec = t - self.last_user_act_t;
        if afk_sec > 48.0 || (circ.period == "night" && afk_sec > 26.0 && self.rng.f01() < 0.45) {
            if !self.napping {
                self.trigger_emote(Emote::Nap, t);
                self.last_quirk_id = 99;
                self.next_quirk_at = t + 22.0;
                return;
            }
        }
        // Encoded choices: 0..11 => Toy (10=Wheel, 11=HamsterBall), 12..24 => Emote
        let pool: &[u8] = match circ.period {
            "morning" => &[10, 11, 3, 16, 15, 0, 20, 4],
            "evening" => &[11, 10, 6, 15, 0, 8, 20, 7, 16],
            "night" => &[16, 15, 10, 4, 5, 18, 7],
            _ => &[10, 11, 0, 1, 4, 7, 15, 17, 20, 21, 8, 2],
        };
        let mut pick = pool[(self.rng.next_u32() as usize) % pool.len()];
        if pick == self.last_quirk_id {
            pick = pool[((self.rng.next_u32() as usize) + 1) % pool.len()];
        }
        self.last_quirk_id = pick;
        let dur = if pick == 11 { 15.0 + self.rng.f01() * 5.0 } else { 8.5 + self.rng.f01() * 4.5 };
        if (pick as usize) < Toy::ALL.len() {
            self.play_toy(Toy::ALL[pick as usize], t, Some(dur));
        } else {
            let eidx = (pick as usize) - Toy::ALL.len();
            if eidx < Emote::ALL.len() {
                self.trigger_emote(Emote::ALL[eidx], t);
            }
        }
        self.next_quirk_at = t + 11.5 + self.rng.f01() * 9.0;
    }

    pub fn update(
        &mut self,
        t: f32,
        dt: f32,
        mode: WorkMode,
        look_x: f32,
        look_y: f32,
        env: &EnvTelemetry,
    ) -> Pose {
        let safe_dt = dt.clamp(0.008, 0.066);
        let circ = circadian_profile(env.circadian_override_hour);

        if self.pulse > 0.001 {
            self.pulse = (self.pulse - safe_dt * 1.45).max(0.0);
        }

        let is_task_active = mode.is_task_active();
        let is_idle = mode == WorkMode::Idle;

        if !is_idle && self.napping {
            self.napping = false;
            self.active_emote = None;
            self.sp_hover_y.vel += 0.9;
            self.sp_crown_lift.vel += 0.8;
        }

        // Cursor velocity startle
        if !self.is_dragging {
            let dl = ((look_x - self.prev_look[0]).hypot(look_y - self.prev_look[1])) / safe_dt;
            if dl > 14.5 && t > self.startle_cooldown && is_idle && self.active_emote.is_none() {
                self.startle_cooldown = t + 4.5;
                self.trigger_emote(Emote::Startle, t);
            }
        }
        self.prev_look = [look_x, look_y];

        // Decay pet & drag velocity
        if self.pet_decay_timer > 0.0 {
            self.pet_decay_timer = (self.pet_decay_timer - safe_dt).max(0.0);
        } else {
            self.pet_level = (self.pet_level - safe_dt * 0.55).max(0.0);
        }
        if !self.is_dragging {
            let decay = 0.06_f32.powf(safe_dt);
            self.drag_vel[0] *= decay;
            self.drag_vel[1] *= decay;
        }

        // Expire finished toys / emotes
        if let Some(at) = self.active_toy {
            if t - at.start_t >= at.duration {
                if at.toy == Toy::Coffee {
                    self.caffeine_until = t + 4.5;
                    self.trigger_emote(Emote::Zoomies, t);
                }
                self.active_toy = None;
            }
        }
        if let Some(ae) = self.active_emote {
            if t - ae.start_t >= ae.duration {
                if ae.emote == Emote::Nap {
                    self.napping = false;
                }
                self.active_emote = None;
            }
        }

        // Autonomous idle quirk scheduler
        if is_idle
            && env.quirks_enabled
            && !self.is_dragging
            && self.active_toy.is_none()
            && self.active_emote.is_none()
            && self.pet_level < 0.1
        {
            if t >= self.next_quirk_at {
                self.pick_autonomous_quirk(t, circ);
            }
        } else if !is_idle {
            self.next_quirk_at = self.next_quirk_at.max(t + 6.5);
        }

        // Blinking & double-blinks
        let mut blink_closed = 0.0_f32;
        if self.blink_timer > 0.0 {
            self.blink_timer = (self.blink_timer - safe_dt).max(0.0);
            blink_closed = ((self.blink_timer / 0.16) * PI).sin();
            if self.blink_timer == 0.0 && self.double_blink {
                self.double_blink = false;
                self.blink_timer = 0.14;
            }
        } else if t >= self.next_blink_at {
            self.blink_timer = 0.16;
            self.double_blink = self.rng.f01() < 0.22;
            self.next_blink_at = t + 2.4 + self.rng.f01() * 3.8;
        }

        // Eye micro-saccades
        if t >= self.next_saccade_at {
            self.saccade[0] = (self.rng.f01() - 0.5) * 0.018;
            self.saccade[1] = (self.rng.f01() - 0.5) * 0.012;
            self.next_saccade_at = t + 0.8 + self.rng.f01() * 1.9;
        }

        // Hardware proprioception
        let gpu_temp = env.gpu_temp_c.unwrap_or(0.0);
        let is_hot_gpu = gpu_temp >= 72.0;
        let heat_factor = ((gpu_temp - 65.0) / 22.0).clamp(0.0, 1.0);
        let load_factor = ((env.gpu_util / 100.0) * 0.7 + (env.cpu_load / 12.0) * 0.3).clamp(0.0, 1.0);
        let is_caffeinated = t < self.caffeine_until;

        // Target pose channels
        let energy = circ.energy * (if is_caffeinated { 1.55 } else { 1.0 }) * (1.0 + load_factor * 0.25);
        let breath_rate = match mode {
            WorkMode::Coding | WorkMode::Building => 4.4,
            _ if is_task_active => 3.2,
            _ if self.napping => 0.95,
            _ if is_hot_gpu => 5.2,
            _ => 1.85,
        };
        let breath = (t * breath_rate * if is_caffeinated { 1.4 } else { 1.0 }).sin();

        let (orbit_spd, orbit_amp) = match mode {
            WorkMode::Coding => (1.05, 0.22),
            WorkMode::Thinking => (0.85, 0.52),
            _ => (0.42, 0.34),
        };
        let mut t_body_yaw = (t * orbit_spd).sin() * orbit_amp + look_x * 0.34;
        let mut t_body_pitch = (if matches!(mode, WorkMode::Coding | WorkMode::Building) { 0.14 } else { 0.06 })
            + (t * if mode == WorkMode::Coding { 3.2 } else { 0.65 }).sin() * 0.03
            - look_y * 0.14;
        let mut t_body_roll = (t * if mode == WorkMode::Coding { 3.4 } else { 0.54 }).sin()
            * (if mode == WorkMode::Coding { 0.045 } else { 0.024 });
        let mut t_body_x = 0.0_f32;
        let mut t_hover_y = (t * if is_task_active { 2.5 } else { 1.25 }).sin() * 0.036 + self.pulse * 0.085;
        let mut t_squash_y = 1.0_f32;

        let mut t_head_yaw = look_x * 0.36 + (t * if is_task_active { 2.1 } else { 0.78 }).sin() * 0.08;
        let mut t_head_pitch = -look_y * 0.22 + (t * 1.15).sin() * 0.038;
        let mut t_head_roll = (t * 0.68 + 0.8).sin() * 0.055;

        let tw_l = (t * 0.87 + 0.4).sin().max(0.0).powi(18);
        let tw_r = (t * 0.73 + 2.9).sin().max(0.0).powi(20);
        let mut t_ear_l = tw_l * 0.20;
        let mut t_ear_r = tw_r * 0.20;
        let mut t_ear_yaw_l = -look_x * 0.12;
        let mut t_ear_yaw_r = -look_x * 0.12;

        let mut t_crown_lift = 0.014
            + (t * if is_task_active { 4.2 } else { 2.3 }).sin() * (if is_task_active { 0.016 } else { 0.008 })
            + self.pulse * 0.06;
        let mut t_crown_yaw = 0.0_f32;
        let mut t_crown_pitch = 0.0_f32;
        let mut t_crown_roll = 0.0_f32;
        let mut t_crown_x = 0.0_f32;
        let mut t_crown_z = 0.0_f32;

        let mut t_paw_l = [0.0_f32; 3];
        let mut t_paw_l_pitch = 0.0_f32;
        let t_paw_l_roll = 0.0_f32;
        let mut t_paw_r = [0.0_f32; 3];
        let mut t_paw_r_pitch = 0.0_f32;
        let mut t_paw_r_roll = 0.0_f32;

        let mut t_foot_l_pitch = 0.0_f32;
        let mut t_foot_r_pitch = 0.0_f32;
        let mut t_foot_l_y = 0.0_f32;
        let mut t_foot_r_y = 0.0_f32;

        let mut t_eye_open_l = 1.0 - blink_closed * 0.92;
        let mut t_eye_open_r = 1.0 - blink_closed * 0.92;
        let mut t_eye_happy = 0.0_f32;
        let mut t_eye_focus = 0.0_f32;
        let mut t_eye_gaze_x = look_x * 0.013 + self.saccade[0];
        let mut t_eye_gaze_y = -look_y * 0.009 + self.saccade[1];

        let mut t_tail_speed = (if is_task_active { 4.8 } else { 2.2 }) * energy;
        let mut t_tail_curl = 0.0_f32;
        let mut t_tail_wag = 1.0_f32;

        let auto_sniff = (t * 0.48 + 1.1).sin().max(0.0).powi(28) * (t * 22.0).sin().abs();
        let mut t_sniff = auto_sniff;

        let mut t_warm = circ.warmth * 0.45 + heat_factor * 0.75;
        let mut t_night = circ.night * 0.7;
        let mut t_happy = self.pet_level * 0.85;
        let mut t_glitch = 0.0_f32;
        let mut eye_mood = [0.26_f32, 0.93, 1.0];

        let mut prop = PropKind::None;
        let mut prop_t = t;
        let mut prop_intensity = 1.0_f32;
        let mut label = String::new();

        // ── 1. Task-Reactive Choreography ──
        match mode {
            WorkMode::Coding => {
                prop = PropKind::CodeConsole;
                label = if env.active_tool.is_empty() {
                    "CODING".into()
                } else {
                    format!("CODING · {}", env.active_tool.to_ascii_uppercase())
                };
                t_hover_y += (t * 7.4).sin().abs() * 0.026;
                t_head_yaw = look_x * 0.14 + (t * 4.8).sin() * 0.21 + (t * 9.6).sin() * 0.05;
                t_head_pitch = 0.15 + (t * 7.0).sin() * 0.055;
                t_eye_focus = 0.65;
                t_eye_gaze_x = (t * 4.8).sin() * 0.016;
                t_ear_l = -0.12 + (t * 10.5).sin() * 0.055;
                t_ear_r = -0.12 + (t * 10.5).cos() * 0.055;
                t_crown_lift += 0.02;
                let tap_l = (t * 16.5).sin().max(0.0);
                let tap_r = (t * 16.5 + PI).sin().max(0.0);
                t_paw_l = [(t * 8.2).sin() * 0.032, -0.02 + tap_l * 0.055, 0.095 + tap_l * 0.04];
                t_paw_l_pitch = -0.28 - tap_l * 0.38;
                t_paw_r = [(t * 8.2).cos() * 0.032, -0.02 + tap_r * 0.055, 0.095 + tap_r * 0.04];
                t_paw_r_pitch = -0.28 - tap_r * 0.38;
                t_foot_l_pitch = (t * 8.2).sin().max(0.0) * 0.14;
                t_tail_speed = 6.8;
                t_tail_wag = 1.38;
                if t - self.last_particle_t > 0.11 {
                    self.last_particle_t = t;
                    let side = if (t * 16.5).sin() > 0.0 { -0.15 } else { 0.15 };
                    let mat = if self.rng.f01() < 0.22 { 6 } else { 0 };
                    let vy = 0.42 + self.rng.f01() * 0.25;
                    self.spawn_particle(
                        [side, -0.18, 0.56],
                        [side * 0.45, vy, 0.12],
                        mat,
                        4.6,
                        0.65,
                        -0.15,
                        0.0,
                        0.94,
                    );
                }
            }
            WorkMode::Building => {
                prop = PropKind::WrenchGear;
                label = "FORGING & BUILDING".into();
                let swing = (t * 9.5).sin();
                t_body_pitch = 0.12 + swing * 0.05;
                t_hover_y += swing.abs() * 0.03;
                t_head_yaw = -0.12 + swing * 0.12;
                t_head_pitch = 0.12 + swing * 0.06;
                t_eye_focus = 0.72;
                t_ear_l = -0.14 + swing.abs() * 0.08;
                t_ear_r = -0.10 - swing.abs() * 0.05;
                t_paw_r = [0.06, 0.08 + swing * 0.11, 0.12];
                t_paw_r_pitch = -0.45 + swing * 0.55;
                t_paw_l = [-0.05, 0.02, 0.11];
                t_paw_l_pitch = -0.22;
                t_warm = t_warm.max(0.55);
                eye_mood = [1.0, 0.78, 0.34];
                t_tail_speed = 6.2;
                if swing > 0.85 && t - self.last_particle_t > 0.12 {
                    self.last_particle_t = t;
                    self.burst_particles(4, [0.08, -0.12, 0.56], 0.75, &[4, 2, 0], 4.8, 0.65, -1.1);
                }
            }
            WorkMode::Searching => {
                prop = PropKind::MagnifyingRadar;
                label = "SEARCHING & SCANNING".into();
                let sweep = (t * 2.4).sin();
                t_body_yaw = sweep * 0.45 + look_x * 0.2;
                t_body_pitch = 0.18;
                t_head_yaw = sweep * 0.28;
                t_head_pitch = 0.14 + (t * 3.8).cos() * 0.05;
                t_head_roll = sweep * 0.14;
                t_eye_open_l *= 0.68;
                t_eye_focus = 0.75;
                t_eye_gaze_x = sweep * 0.018;
                t_ear_l = -0.18;
                t_ear_r = 0.08;
                t_sniff = (t * 14.0).sin().abs() * 0.55;
                t_paw_r = [0.04 + sweep * 0.08, 0.14, 0.15];
                t_paw_r_pitch = -0.58;
                t_paw_l = [-0.05, -0.04, 0.03];
                t_tail_curl = 0.65;
                eye_mood = [0.32, 1.0, 0.78];
            }
            WorkMode::Reading => {
                prop = PropKind::HoloTome;
                label = "READING DATA".into();
                let scan = (t * 3.6).sin();
                t_body_pitch = 0.11;
                t_head_yaw = scan * 0.18;
                t_head_pitch = 0.20 + (t * 1.4).sin() * 0.04;
                t_head_roll = (t * 0.9).sin() * 0.06;
                t_eye_gaze_x = scan * 0.018;
                t_eye_gaze_y = -0.008;
                t_paw_l = [-0.04, 0.02, 0.12];
                t_paw_l_pitch = -0.32;
                t_paw_r = [0.04, 0.02 + (t * 1.6).sin().max(0.0).powi(10) * 0.08, 0.12];
                t_paw_r_pitch = -0.32;
                t_tail_speed = 2.4;
                t_tail_curl = 0.35;
            }
            WorkMode::Writing => {
                prop = PropKind::QuillRibbon;
                label = "WRITING".into();
                let sx = (t * 6.2).sin();
                let sy = (t * 9.3).cos();
                t_hover_y += (t * 4.8).sin().abs() * 0.02;
                t_head_yaw = sx * 0.14 + look_x * 0.2;
                t_head_pitch = 0.08 + sy * 0.04;
                t_head_roll = sx * 0.07;
                t_paw_r = [0.04 + sx * 0.10, 0.06 + sy * 0.06, 0.14];
                t_paw_r_pitch = -0.42;
                t_paw_l = [-0.04, -0.02, 0.06];
                t_paw_l_pitch = -0.15;
                t_tail_speed = 4.2;
                if t - self.last_particle_t > 0.13 {
                    self.last_particle_t = t;
                    self.spawn_particle([0.16 + sx * 0.14, -0.08 + sy * 0.06, 0.58], [-0.22, 0.18, 0.05], 0, 4.4, 0.85, 0.02, 0.8, 0.96);
                }
            }
            WorkMode::Thinking => {
                prop = PropKind::NeuralGyro;
                label = "THINKING".into();
                t_hover_y += 0.085 + (t * 2.2).sin() * 0.032;
                t_head_pitch = -0.10 + (t * 2.4).sin() * 0.05;
                t_head_roll = (t * 1.45).sin() * 0.13;
                t_ear_l = -0.08 + (t * 3.8).sin() * 0.06;
                t_ear_r = -0.08 - (t * 3.8).sin() * 0.06;
                t_crown_lift += 0.048 + (t * 3.2).sin() * 0.015;
                t_crown_yaw = t * 1.4;
                t_paw_r = [-0.06, 0.22 + (t * 5.2).sin() * 0.02, 0.11];
                t_paw_r_pitch = -0.78;
                t_paw_l = [-0.04, -0.02, 0.04];
                t_tail_curl = 0.78;
                t_night = t_night.max(0.55);
                eye_mood = [0.52, 0.78, 1.0];
                if t - self.last_particle_t > 0.22 {
                    self.last_particle_t = t;
                    let a = self.rng.f01() * PI * 2.0;
                    self.spawn_particle([a.cos() * 0.35, 0.82, a.sin() * 0.35], [0.0, 0.38, 0.0], 5, 5.2, 1.15, 0.06, 2.2, 0.98);
                }
            }
            WorkMode::Swarm => {
                prop = PropKind::SwarmDrones;
                label = if env.subagents > 0 {
                    format!("CONDUCTING · {} AGENTS", env.subagents)
                } else {
                    "SWARM CONDUCTOR".into()
                };
                let beat = (t * 5.2).sin();
                let beat2 = (t * 5.2).cos();
                t_hover_y += 0.06 + beat.abs() * 0.028;
                t_head_yaw = beat * 0.22;
                t_head_roll = beat2 * 0.09;
                t_crown_lift += 0.036;
                t_crown_yaw = -t * 1.6;
                t_paw_r = [0.08 + beat * 0.14, 0.16 + beat2 * 0.10, 0.14];
                t_paw_r_pitch = -0.62;
                t_paw_l = [-0.08 - beat2 * 0.10, 0.10 + beat * 0.08, 0.10];
                t_paw_l_pitch = -0.45;
                t_tail_speed = 5.8;
                eye_mood = [0.36, 0.98, 0.86];
            }
            WorkMode::Listening => {
                prop = PropKind::AudioRings;
                label = "LISTENING".into();
                t_head_roll = 0.16 + (t * 2.8).sin() * 0.05;
                t_head_pitch = -0.05;
                t_ear_l = -0.22 + (t * 9.0).sin() * 0.06;
                t_ear_r = -0.22 + (t * 9.0).cos() * 0.06;
                t_ear_yaw_l = 0.24;
                t_ear_yaw_r = -0.24;
                t_paw_r = [0.08, 0.28, 0.04];
                t_paw_r_pitch = -0.72;
                t_eye_open_l = (t_eye_open_l * 1.12).min(1.18);
                t_eye_open_r = (t_eye_open_r * 1.12).min(1.18);
            }
            WorkMode::Alert => {
                prop = PropKind::WarningBeacon;
                label = "APPROVAL NEEDED".into();
                let hop = (t * 6.8).sin().abs();
                t_hover_y += hop * 0.085;
                t_squash_y = 0.92 + hop * 0.16;
                t_head_yaw = look_x * 0.18 + (t * 12.0).sin() * 0.06;
                t_head_roll = (t * 14.0).sin() * 0.07;
                t_ear_l = -0.22 + (t * 18.0).sin() * 0.11;
                t_ear_r = -0.22 - (t * 18.0).sin() * 0.11;
                t_crown_lift += 0.03 + hop * 0.04;
                t_paw_l[1] = 0.16 + hop * 0.08;
                t_paw_l_pitch = -0.72;
                t_paw_r[1] = 0.16 + hop * 0.08;
                t_paw_r_pitch = -0.72;
                t_eye_open_l = 1.24;
                t_eye_open_r = 1.24;
                eye_mood = [1.0, 0.42, 0.35];
                t_tail_speed = 9.0;
            }
            WorkMode::Error => {
                prop = PropKind::DizzyStars;
                label = "RECOVERING".into();
                t_glitch = 0.65 * (t * 18.0).sin().abs();
                t_head_roll = (t * 11.0).sin() * 0.22;
                t_head_yaw = (t * 9.0).cos() * 0.18;
                t_crown_lift += 0.11 + (t * 8.0).sin().abs() * 0.06;
                t_crown_roll = (t * 12.0).sin() * 0.38;
                t_ear_l = 0.34;
                t_ear_r = 0.28;
                t_eye_open_l = 0.45;
                t_eye_open_r = 1.15;
                eye_mood = [1.0, 0.45, 0.38];
            }
            WorkMode::Idle => {
                if is_hot_gpu {
                    label = format!("GPU WARM {}°C", gpu_temp.round() as i32);
                    t_paw_r = [0.12 + (t * 11.0).sin() * 0.08, 0.18, 0.12];
                    t_paw_r_pitch = -0.58 + (t * 11.0).sin() * 0.25;
                    t_ear_l = 0.14;
                    t_ear_r = 0.14;
                    if t - self.last_particle_t > 0.22 {
                        self.last_particle_t = t;
                        let rx = (self.rng.f01() - 0.5) * 0.6;
                        let rz = (self.rng.f01() - 0.5) * 0.4;
                        self.spawn_particle([rx, -0.55, rz], [0.0, 0.62, 0.0], 4, 4.8, 1.1, 0.15, 1.2, 0.98);
                    }
                }
            }
        }

        // ── 2. Interactive 3D Toys ──
        if let Some(at) = self.active_toy {
            let tt = t - at.start_t;
            let fade = (tt / 0.35).min(1.0) * ((at.duration - tt) / 0.4).min(1.0);
            prop = PropKind::Toy(at.toy);
            prop_t = tt;
            prop_intensity = fade.clamp(0.0, 1.0);

            match at.toy {
                Toy::Cheese => {
                    label = "NIBBLING HOLO-CHEESE".into();
                    let nib = (tt * 17.5).sin();
                    t_body_yaw = (tt * 1.4).sin() * 0.18 + look_x * 0.16;
                    t_body_pitch = 0.10;
                    t_head_pitch = 0.14 + nib * 0.055;
                    t_sniff = nib.abs() * 0.95;
                    t_eye_happy = 0.78;
                    t_happy = t_happy.max(0.55);
                    t_ear_l = -0.10 + nib * 0.06;
                    t_ear_r = -0.10 - nib * 0.06;
                    t_paw_l = [0.08, 0.14 + nib * 0.02, 0.16];
                    t_paw_l_pitch = -0.56;
                    t_paw_r = [-0.08, 0.14 - nib * 0.02, 0.16];
                    t_paw_r_pitch = -0.56;
                    t_tail_speed = 7.4;
                    t_tail_wag = 1.45;
                    eye_mood = [1.0, 0.86, 0.42];
                    if t - self.last_particle_t > 0.18 {
                        self.last_particle_t = t;
                        let ox = (self.rng.f01() - 0.5) * 0.14;
                        let vx = (self.rng.f01() - 0.5) * 0.45;
                        self.spawn_particle([ox, 0.12, 0.58], [vx, 0.15, 0.22], 4, 4.4, 0.75, -0.95, 0.0, 0.96);
                    }
                }
                Toy::Yarn => {
                    label = "PLAYING PLASMA YARN".into();
                    let bounce = (tt * 4.4).sin().abs();
                    let side = (tt * 2.2).sin();
                    t_body_yaw = side * 0.42;
                    t_head_yaw = side * 0.35;
                    t_head_pitch = 0.18 - bounce * 0.24;
                    t_eye_gaze_x = side * 0.018;
                    t_eye_gaze_y = (bounce - 0.4) * 0.014;
                    t_hover_y += bounce * 0.04;
                    let c4 = (tt * 4.4).cos().max(0.0).powi(4);
                    let bat_l = (-side).max(0.0) * c4;
                    let bat_r = side.max(0.0) * c4;
                    t_paw_l = [0.0, 0.06 + bat_l * 0.16, 0.12 + bat_l * 0.12];
                    t_paw_l_pitch = -0.35 - bat_l * 0.65;
                    t_paw_r = [0.0, 0.06 + bat_r * 0.16, 0.12 + bat_r * 0.12];
                    t_paw_r_pitch = -0.35 - bat_r * 0.65;
                    t_tail_speed = 7.8;
                    t_tail_wag = 1.5;
                    t_happy = t_happy.max(0.4);
                }
                Toy::Laser => {
                    label = "CHASING LASER DOT".into();
                    let lx = (tt * 3.1).sin() * 0.48 + (tt * 7.3).cos() * 0.14;
                    let lz = 0.52 + (tt * 2.5).cos() * 0.22;
                    self.pose.laser_pos = [lx, lz];
                    let pc = (tt * 0.95) % 1.0;
                    let crouch = if pc < 0.65 { smoothstep(0.15, 0.6, pc) } else { 0.0 };
                    let lunge = if (0.65..0.85).contains(&pc) { (((pc - 0.65) / 0.2) * PI).sin() } else { 0.0 };
                    t_body_yaw = (lx * 1.15).clamp(-0.75, 0.75);
                    t_body_pitch = 0.22 + crouch * 0.16 + lunge * 0.18;
                    t_body_roll = crouch * (tt * 24.0).sin() * 0.08;
                    t_hover_y = -crouch * 0.08 + lunge * 0.16;
                    t_squash_y = 1.0 - crouch * 0.12 + lunge * 0.18;
                    t_head_yaw = (lx * 0.7).clamp(-0.45, 0.45);
                    t_head_pitch = 0.26 - lunge * 0.12;
                    t_eye_open_l = 1.28;
                    t_eye_open_r = 1.28;
                    t_eye_gaze_x = (lx * 0.03).clamp(-0.02, 0.02);
                    t_eye_gaze_y = -0.012;
                    t_ear_l = -0.22;
                    t_ear_r = -0.22;
                    t_paw_l = [0.0, lunge * 0.18, 0.14 + lunge * 0.14];
                    t_paw_l_pitch = -0.55 - lunge * 0.45;
                    t_paw_r = [0.0, lunge * 0.18, 0.14 + lunge * 0.14];
                    t_paw_r_pitch = -0.55 - lunge * 0.45;
                    t_tail_speed = 10.5;
                    t_tail_wag = 0.65 + crouch * 1.1;
                    eye_mood = [1.0, 0.52, 0.45];
                    if lunge > 0.7 && t - self.last_particle_t > 0.18 {
                        self.last_particle_t = t;
                        self.burst_particles(6, [lx, -0.72, lz], 0.65, &[2, 4], 4.8, 0.55, 0.1);
                    }
                }
                Toy::Coffee => {
                    let sp = (tt % 3.2) / 3.2;
                    let sipping = (0.25..0.72).contains(&sp);
                    let buzz = tt > 5.0;
                    label = if buzz { "ESPRESSO CHARGED!".into() } else { "SIPPING CYBER-ESPRESSO".into() };
                    t_body_pitch = if sipping { -0.04 } else { 0.06 };
                    t_head_pitch = if sipping { -0.14 } else if buzz { (tt * 28.0).sin() * 0.04 } else { 0.04 };
                    t_head_roll = if buzz { (tt * 22.0).sin() * 0.06 } else { 0.05 };
                    t_eye_open_l = if sipping { 0.35 } else if buzz { 1.30 } else { 1.05 };
                    t_eye_open_r = t_eye_open_l;
                    t_eye_happy = if sipping { 0.75 } else { 0.0 };
                    t_paw_r = [-0.04, if sipping { 0.22 } else { 0.08 }, 0.15];
                    t_paw_r_pitch = if sipping { -0.78 } else { -0.42 };
                    t_warm = t_warm.max(0.68);
                    t_tail_speed = if buzz { 14.0 } else { 4.2 };
                    if buzz {
                        t_hover_y += (tt * 16.0).sin().abs() * 0.045;
                        t_ear_l = -0.22 + (tt * 26.0).sin() * 0.12;
                        t_ear_r = -0.22 - (tt * 26.0).sin() * 0.12;
                    }
                    if t - self.last_particle_t > 0.16 {
                        self.last_particle_t = t;
                        let vx = (self.rng.f01() - 0.5) * 0.12;
                        self.spawn_particle([0.14, if sipping { 0.18 } else { 0.02 }, 0.54], [vx, 0.45, 0.04], 4, 5.4, 1.1, 0.08, 2.2, 0.98);
                    }
                }
                Toy::Cube => {
                    label = "4D TESSERACT FIDGET".into();
                    t_hover_y += 0.055 + (tt * 2.6).sin() * 0.028;
                    t_head_pitch = 0.08;
                    t_head_roll = (tt * 1.8).sin() * 0.10;
                    t_paw_l = [-0.04, 0.09 + (tt * 3.2).sin() * 0.03, 0.15];
                    t_paw_l_pitch = -0.48;
                    t_paw_r = [0.04, 0.09 - (tt * 3.2).sin() * 0.03, 0.15];
                    t_paw_r_pitch = -0.48;
                    t_crown_lift += 0.032;
                    t_crown_yaw = tt * 1.8;
                    t_night = t_night.max(0.6);
                    eye_mood = [0.66, 0.58, 1.0];
                }
                Toy::Umbrella => {
                    label = "CYBER-RAIN SHIELD".into();
                    t_body_roll = (tt * 1.6).sin() * 0.05;
                    t_head_pitch = -0.08 + (tt * 2.1).sin() * 0.04;
                    t_paw_r = [0.06, 0.24, 0.09];
                    t_paw_r_pitch = -0.78;
                    t_crown_lift += 0.01;
                    t_night = t_night.max(0.48);
                    if t - self.last_particle_t > 0.08 {
                        self.last_particle_t = t;
                        let rx = (self.rng.f01() - 0.5) * 1.25;
                        let rz = (self.rng.f01() - 0.5) * 0.9;
                        let vx = (self.rng.f01() - 0.5) * 0.35;
                        let vz = (self.rng.f01() - 0.5) * 0.35;
                        self.spawn_particle([rx, -0.76, rz], [vx, 0.28, vz], 0, 3.8, 0.42, -0.9, 0.0, 0.94);
                    }
                }
                Toy::Music => {
                    label = "DJ SYNTH GROOVE".into();
                    let beat = (tt * 8.4).sin();
                    let half = (tt * 4.2).sin();
                    t_hover_y += beat.abs() * 0.045;
                    t_squash_y = 0.95 + beat.abs() * 0.10;
                    t_body_roll = half * 0.11;
                    t_head_pitch = 0.08 + beat.max(0.0) * 0.16;
                    t_head_roll = half * 0.14;
                    t_ear_l = -0.10 + beat * 0.12;
                    t_ear_r = -0.10 - beat * 0.12;
                    t_crown_lift += 0.02 + beat.max(0.0) * 0.04;
                    t_paw_l = [-0.04 + (tt * 12.6).sin() * 0.05, 0.02, 0.14];
                    t_paw_l_pitch = -0.38;
                    t_paw_r = [0.04 + (tt * 8.4).cos() * 0.05, 0.02 + beat.max(0.0) * 0.08, 0.14];
                    t_paw_r_pitch = -0.38;
                    t_foot_l_pitch = beat.max(0.0) * 0.22;
                    t_foot_r_pitch = (-beat).max(0.0) * 0.22;
                    t_eye_happy = 0.55;
                    t_tail_speed = 8.4;
                    t_tail_wag = 1.4;
                    eye_mood = [0.88, 0.48, 1.0];
                }
                Toy::Drone => {
                    label = "TRACKING HOLO-DRONE".into();
                    let dx = (tt * 2.2).sin() * 0.72;
                    let dy = 0.55 + (tt * 4.4).sin() * 0.22;
                    t_head_yaw = (dx * 0.75).clamp(-0.58, 0.58);
                    t_head_pitch = (-(dy - 0.35) * 0.55).clamp(-0.38, 0.25);
                    t_head_roll = dx * 0.18;
                    t_eye_gaze_x = (dx * 0.024).clamp(-0.02, 0.02);
                    t_eye_gaze_y = ((dy - 0.35) * 0.02).clamp(-0.014, 0.016);
                    t_ear_l = -0.16 + dx * 0.12;
                    t_ear_r = -0.16 - dx * 0.12;
                    t_tail_speed = 5.4;
                    if t - self.last_particle_t > 0.10 {
                        self.last_particle_t = t;
                        let dz = (tt * 2.2).cos() * 0.58;
                        self.spawn_particle([dx, dy, dz], [-(tt * 2.2).cos() * 0.25, 0.0, (tt * 2.2).sin() * 0.25], 6, 4.2, 0.55, 0.0, 0.0, 0.94);
                    }
                }
                Toy::Juggle => {
                    label = "CROWN JUGGLING".into();
                    let jp = tt * 4.8;
                    t_crown_x = jp.sin() * 0.38;
                    t_crown_lift = 0.22 + jp.cos().abs() * 0.24;
                    t_crown_z = 0.18;
                    t_crown_yaw = tt * 5.2;
                    t_crown_roll = jp.sin() * 0.65;
                    t_head_pitch = -0.20;
                    t_head_yaw = jp.sin() * 0.24;
                    t_eye_gaze_y = 0.014;
                    t_paw_l = [0.0, 0.10 + jp.sin().max(0.0) * 0.12, 0.14];
                    t_paw_l_pitch = -0.52;
                    t_paw_r = [0.0, 0.10 + (-jp.sin()).max(0.0) * 0.12, 0.14];
                    t_paw_r_pitch = -0.52;
                    t_eye_happy = 0.65;
                    t_happy = t_happy.max(0.5);
                }
                Toy::Party => {
                    label = "HOLO FIREWORKS PARTY!".into();
                    let jump = (tt * 7.2).sin().abs();
                    t_hover_y += jump * 0.12;
                    t_squash_y = 0.90 + jump * 0.20;
                    t_body_yaw = tt * 2.8;
                    t_crown_lift += 0.06 + jump * 0.06;
                    t_crown_yaw = -tt * 6.5;
                    t_paw_l[1] = 0.24 + jump * 0.08;
                    t_paw_l_pitch = -0.92;
                    t_paw_r[1] = 0.24 + jump * 0.08;
                    t_paw_r_pitch = -0.92;
                    t_eye_happy = 0.92;
                    t_happy = 1.0;
                    t_tail_speed = 12.0;
                    t_tail_wag = 1.75;
                    eye_mood = [1.0, 0.90, 0.45];
                    if t - self.last_particle_t > 0.14 {
                        self.last_particle_t = t;
                        self.burst_particles(5, [0.0, 0.98, 0.08], 1.15, &[0, 2, 4, 5, 6], 6.8, 1.25, -0.78);
                    }
                }
                Toy::Wheel => {
                    // Full turbo sprint inside the glowing 3D exercise wheel!
                    let ramp_in = (tt / 1.4).clamp(0.25, 1.0);
                    let ramp_out = ((at.duration - tt) / 1.4).clamp(0.15, 1.0);
                    let surge = 0.85 + 0.25 * (tt * 1.9).sin();
                    let spd = ramp_in * ramp_out * surge;
                    label = if spd > 0.85 { "TURBO WHEEL SPRINT!".into() } else { "RUNNING ON HOLO-WHEEL".into() };
                    let phase = tt * (14.0 + spd * 11.0);
                    let stride = phase.sin();
                    let hop = stride.abs();
                    t_body_yaw = 1.16; // Side profile inside the wheel!
                    t_body_pitch = 0.22 + spd * 0.16;
                    t_body_roll = stride * 0.065 * spd;
                    t_hover_y = -0.10 + hop * 0.075 * spd;
                    t_squash_y = 0.92 + hop * 0.14 * spd;
                    t_head_yaw = 0.12 + look_x * 0.14;
                    t_head_pitch = -0.08 + hop * 0.05;
                    t_ear_l = 0.18 * spd + stride * 0.07; // ears streamlined in the wind!
                    t_ear_r = 0.18 * spd - stride * 0.07;
                    t_crown_lift += 0.02 + hop * 0.03 * spd;
                    t_eye_happy = 0.58 * spd;
                    t_eye_focus = 0.45 * spd;
                    t_sniff = (phase * 1.3).sin().abs() * 0.4;
                    t_foot_l_pitch = stride * 0.72 * spd;
                    t_foot_r_pitch = -stride * 0.72 * spd;
                    t_foot_l_y = stride.max(0.0) * 0.08 * spd;
                    t_foot_r_y = (-stride).max(0.0) * 0.08 * spd;
                    t_paw_l = [0.0, (-stride).max(0.0) * 0.11 * spd, 0.12 + (-stride) * 0.09 * spd];
                    t_paw_l_pitch = -0.38 - (-stride) * 0.55 * spd;
                    t_paw_r = [0.0, stride.max(0.0) * 0.11 * spd, 0.12 + stride * 0.09 * spd];
                    t_paw_r_pitch = -0.38 - stride * 0.55 * spd;
                    t_tail_speed = 9.0 + spd * 6.0;
                    t_tail_wag = 1.35 + spd * 0.45;
                    t_happy = t_happy.max(0.62 * spd);
                    eye_mood = [1.0, 0.84, 0.34];
                    if t - self.last_particle_t > 0.075 {
                        self.last_particle_t = t;
                        let mat = if self.rng.f01() < 0.55 { 4 } else { 0 };
                        let vz = (self.rng.f01() - 0.5) * 0.25;
                        self.spawn_particle([-0.24, -0.76, 0.0], [-1.15 * spd, 0.42, vz], mat, 4.8, 0.52, -0.45, 0.0, 0.94);
                    }
                }
                Toy::HamsterBall => {
                    // Rolling all around the desktop inside a glowing crystal 3D hamster ball!
                    let walk_spd = self.walk_vel[0].hypot(self.walk_vel[1]);
                    let w = (walk_spd / 220.0).clamp(0.32, 1.55);
                    label = "ROLLING IN HAMSTER BALL!".into();
                    let dir_x = if walk_spd > 8.0 {
                        (self.walk_vel[0] / walk_spd).clamp(-1.0, 1.0)
                    } else {
                        (tt * 0.8).sin()
                    };
                    self.walk_phase += safe_dt * (12.0 + w * 11.0);
                    let stride = self.walk_phase.sin();
                    let hop = stride.abs();
                    t_body_yaw = dir_x * 1.08;
                    t_body_pitch = 0.18 + w * 0.12;
                    t_body_roll = -dir_x * 0.10 * w + stride * 0.05 * w;
                    t_hover_y = -0.14 + hop * 0.06 * w;
                    t_squash_y = 0.94 + hop * 0.11 * w;
                    t_head_yaw = dir_x * 0.20 + look_x * 0.15;
                    t_head_pitch = -0.08;
                    t_ear_l = -0.14 + stride * 0.08;
                    t_ear_r = -0.14 - stride * 0.08;
                    t_eye_happy = 0.72;
                    t_foot_l_pitch = stride * 0.64 * w;
                    t_foot_r_pitch = -stride * 0.64 * w;
                    t_foot_l_y = stride.max(0.0) * 0.07 * w;
                    t_foot_r_y = (-stride).max(0.0) * 0.07 * w;
                    t_paw_l = [0.0, (-stride).max(0.0) * 0.10 * w, 0.13 + (-stride) * 0.08 * w];
                    t_paw_l_pitch = -0.35 - (-stride) * 0.48 * w;
                    t_paw_r = [0.0, stride.max(0.0) * 0.10 * w, 0.13 + stride * 0.08 * w];
                    t_paw_r_pitch = -0.35 - stride * 0.48 * w;
                    t_tail_speed = 8.5 + w * 4.5;
                    t_tail_wag = 1.45;
                    t_happy = t_happy.max(0.75);
                    eye_mood = [0.34, 1.0, 0.84];
                    if t - self.last_particle_t > 0.09 {
                        self.last_particle_t = t;
                        let mat = if self.rng.f01() < 0.5 { 6 } else { 0 };
                        self.spawn_particle([-dir_x * 0.35, -0.82, 0.0], [-dir_x * 0.65, 0.25, 0.0], mat, 4.6, 0.55, -0.25, 0.0, 0.94);
                    }
                }
            }
        }

        // ── 3. Choreographed Emotes & Quirks ──
        if let Some(ae) = self.active_emote {
            let et = t - ae.start_t;
            let u = (et / ae.duration).clamp(0.0, 1.0);
            let env_s = (u * PI).sin();
            match ae.emote {
                Emote::Wave => {
                    label = "SAYING HELLO!".into();
                    let w = (et * 13.5).sin() * env_s;
                    t_body_roll = -0.08 * env_s;
                    t_head_roll = 0.14 * env_s;
                    t_paw_r = [0.12 + w * 0.07, 0.30, 0.10];
                    t_paw_r_pitch = -0.95;
                    t_paw_r_roll = w * 0.45;
                    t_eye_happy = 0.72 * env_s;
                    t_eye_open_l = 1.0 - 0.85 * smoothstep(0.18, 0.32, u) * (1.0 - smoothstep(0.55, 0.72, u));
                    t_tail_speed = 7.5;
                }
                Emote::Celebrate => {
                    label = "VICTORY CELEBRATION!".into();
                    let hop = (u * PI * 3.0).sin().abs();
                    let flip = if (0.25..0.75).contains(&u) { smoothstep(0.25, 0.75, u) * PI * 2.0 } else { 0.0 };
                    t_hover_y += hop * 0.18;
                    t_squash_y = 0.88 + hop * 0.24;
                    t_body_pitch = -flip;
                    t_crown_lift += 0.08 + hop * 0.08;
                    t_crown_yaw = et * 7.0;
                    t_paw_l[1] = 0.26;
                    t_paw_l_pitch = -0.98;
                    t_paw_r[1] = 0.26;
                    t_paw_r_pitch = -0.98;
                    t_foot_l_pitch = hop * 0.35;
                    t_foot_r_pitch = hop * 0.35;
                    t_eye_happy = 0.95;
                    t_happy = 1.0;
                    t_tail_speed = 13.0;
                    t_tail_wag = 1.8;
                    eye_mood = [1.0, 0.92, 0.48];
                    if t - self.last_particle_t > 0.16 {
                        self.last_particle_t = t;
                        self.burst_particles(4, [0.0, 0.95, 0.08], 1.05, &[0, 2, 4, 5, 6], 6.4, 1.1, -0.8);
                    }
                }
                Emote::Groom => {
                    label = "GROOMING WHISKERS".into();
                    let rub = (et * 14.5).sin();
                    t_head_pitch = 0.16 + rub * 0.05;
                    t_head_roll = (et * 4.5).sin() * 0.14;
                    t_eye_open_l = 0.22;
                    t_eye_open_r = 0.22;
                    t_sniff = rub.abs() * 0.75;
                    t_paw_l = [0.10, 0.26 + rub * 0.05, 0.14];
                    t_paw_l_pitch = -0.85;
                    t_paw_r = [-0.10, 0.26 - rub * 0.05, 0.14];
                    t_paw_r_pitch = -0.85;
                    t_ear_l = 0.18 + rub * 0.08;
                    t_ear_r = 0.18 - rub * 0.08;
                    t_tail_curl = 0.45;
                }
                Emote::Stretch => {
                    label = "BIG STRETCH & YAWN".into();
                    t_squash_y = 1.0 + env_s * 0.14;
                    t_hover_y += env_s * 0.06;
                    t_body_pitch = -env_s * 0.24;
                    t_head_pitch = -env_s * 0.28;
                    t_paw_l = [0.0, env_s * 0.32, env_s * 0.08];
                    t_paw_l_pitch = -env_s * 1.1;
                    t_paw_r = [0.0, env_s * 0.32, env_s * 0.08];
                    t_paw_r_pitch = -env_s * 1.1;
                    t_ear_l = env_s * 0.32;
                    t_ear_r = env_s * 0.32;
                    t_eye_open_l = 1.0 - env_s * 0.78;
                    t_eye_open_r = 1.0 - env_s * 0.78;
                    t_tail_curl = -env_s * 0.45;
                }
                Emote::TailChase => {
                    label = "CHASING TAIL!".into();
                    t_body_yaw = et * 7.8;
                    t_body_roll = 0.16;
                    t_head_yaw = 0.58;
                    t_head_pitch = 0.22;
                    t_hover_y += (et * 10.0).sin().abs() * 0.06;
                    t_tail_speed = 12.0;
                    t_tail_wag = 1.65;
                    t_eye_open_l = 1.18;
                    t_eye_open_r = 1.18;
                    t_happy = t_happy.max(0.55);
                }
                Emote::Nap => {
                    label = "COZY NAP · ZZZ".into();
                    t_hover_y = -0.12 + (t * 0.95).sin() * 0.016;
                    t_squash_y = 0.93 + breath * 0.025;
                    t_body_pitch = 0.14;
                    t_body_yaw = 0.18;
                    t_head_pitch = 0.24 + breath * 0.025;
                    t_head_roll = 0.20;
                    t_ear_l = 0.32;
                    t_ear_r = 0.28;
                    t_crown_lift = 0.004;
                    t_crown_roll = 0.12;
                    t_eye_open_l = 0.10;
                    t_eye_open_r = 0.10;
                    t_tail_speed = 0.65;
                    t_tail_curl = 1.0;
                    t_tail_wag = 0.22;
                    t_foot_l_pitch = 0.28;
                    t_foot_r_pitch = 0.28;
                    t_night = t_night.max(0.65);
                    eye_mood = [0.48, 0.68, 0.96];
                    if t - self.last_particle_t > 0.55 {
                        self.last_particle_t = t;
                        self.spawn_particle([0.16, 0.62, 0.22], [0.08, 0.34, 0.05], 5, 5.8, 1.8, 0.04, 1.4, 0.99);
                    }
                }
                Emote::Startle => {
                    label = "WHOA!".into();
                    t_hover_y += env_s * 0.16;
                    t_squash_y = 1.0 + env_s * 0.14;
                    t_crown_lift += env_s * 0.22;
                    t_crown_roll = (et * 26.0).sin() * 0.42 * env_s;
                    t_ear_l = -0.28 * env_s;
                    t_ear_r = -0.28 * env_s;
                    t_paw_l[1] = 0.20 * env_s;
                    t_paw_r[1] = 0.20 * env_s;
                    t_eye_open_l = 1.32;
                    t_eye_open_r = 1.32;
                    t_glitch = env_s * 0.55;
                }
                Emote::TipCrown => {
                    label = "CROWN TIP".into();
                    t_body_pitch = 0.18 * env_s;
                    t_head_pitch = 0.14 * env_s;
                    t_crown_lift += 0.09 * env_s;
                    t_crown_pitch = 0.38 * env_s;
                    t_crown_roll = -0.28 * env_s;
                    t_crown_z = 0.08 * env_s;
                    t_paw_r = [-0.02, 0.36 * env_s, 0.10];
                    t_paw_r_pitch = -0.95 * env_s;
                    t_eye_happy = 0.65 * env_s;
                }
                Emote::Somersault => {
                    label = "BARREL ROLL!".into();
                    t_hover_y += env_s * 0.18;
                    t_body_roll = smoothstep(0.08, 0.92, u) * PI * 2.0;
                    t_crown_lift += env_s * 0.07;
                    t_eye_happy = 0.85 * env_s;
                    t_happy = t_happy.max(env_s * 0.75);
                    if t - self.last_particle_t > 0.09 {
                        self.last_particle_t = t;
                        let vx = (self.rng.f01() - 0.5) * 0.5;
                        let vy = (self.rng.f01() - 0.5) * 0.5;
                        self.spawn_particle([0.0, 0.1, 0.0], [vx, vy, 0.0], 0, 5.2, 0.65, 0.0, 0.0, 0.94);
                    }
                }
                Emote::Zoomies => {
                    label = "ZOOMIES!!".into();
                    t_body_x = (et * 9.5).sin() * 0.18;
                    t_body_yaw = (et * 9.5).cos() * 0.85;
                    t_hover_y += (et * 14.0).sin().abs() * 0.10;
                    t_ear_l = -0.24 + (et * 24.0).sin() * 0.12;
                    t_ear_r = -0.24 - (et * 24.0).sin() * 0.12;
                    t_eye_open_l = 1.25;
                    t_eye_open_r = 1.25;
                    t_tail_speed = 16.0;
                    t_tail_wag = 1.85;
                    t_happy = 0.85;
                    if t - self.last_particle_t > 0.08 {
                        self.last_particle_t = t;
                        self.spawn_particle([-t_body_x, -0.35, -0.2], [-(et * 9.5).cos() * 0.6, 0.25, -0.2], 6, 4.8, 0.55, 0.0, 0.0, 0.93);
                    }
                }
                Emote::Peekaboo => {
                    label = "PEEK-A-BOO!".into();
                    let hide = if u < 0.58 { smoothstep(0.05, 0.2, u) } else { 1.0 - smoothstep(0.58, 0.70, u) };
                    let pop = smoothstep(0.58, 0.72, u) * (1.0 - smoothstep(0.84, 1.0, u));
                    t_paw_l = [0.10 * hide - 0.08 * pop, 0.30 * hide + 0.22 * pop, 0.14 * hide];
                    t_paw_l_pitch = -0.95 * hide - 0.65 * pop;
                    t_paw_r = [-0.10 * hide + 0.08 * pop, 0.30 * hide + 0.22 * pop, 0.14 * hide];
                    t_paw_r_pitch = -0.95 * hide - 0.65 * pop;
                    t_hover_y += pop * 0.12;
                    t_eye_open_l = 1.0 - hide * 0.8 + pop * 0.25;
                    t_eye_open_r = t_eye_open_l;
                    t_eye_happy = pop * 0.85;
                }
                Emote::Boop => {
                    label = "*BOOP!*".into();
                    t_head_pitch = -0.22 * env_s;
                    t_sniff = (et * 26.0).sin().abs() * env_s;
                    t_eye_happy = 0.85 * env_s;
                    t_ear_l = 0.22 * env_s;
                    t_ear_r = 0.22 * env_s;
                    t_happy = t_happy.max(env_s * 0.7);
                }
                Emote::Pet => {}
            }
        }

        // ── 4. Petting / Head-Scritch Blend ──
        if self.pet_level > 0.04 {
            let p = self.pet_level;
            label = if p > 0.55 { "PETTED · PURRING".into() } else { "HAPPY SCRITCHES".into() };
            t_head_roll = lerp(t_head_roll, (t * 6.5).sin() * 0.16 + look_x * 0.18, p);
            t_head_pitch = lerp(t_head_pitch, -0.14, p * 0.8);
            t_ear_l = lerp(t_ear_l, 0.26, p);
            t_ear_r = lerp(t_ear_r, 0.26, p);
            t_eye_happy = t_eye_happy.max(p * 0.95);
            t_hover_y += (t * 28.0).sin() * 0.005 * p;
            t_tail_speed = lerp(t_tail_speed, 10.5, p);
            t_tail_wag = lerp(t_tail_wag, 1.65, p);
            t_happy = t_happy.max(p);
            eye_mood[0] = lerp(eye_mood[0], 1.0, p * 0.55);
            eye_mood[1] = lerp(eye_mood[1], 0.82, p * 0.3);
            eye_mood[2] = lerp(eye_mood[2], 0.58, p * 0.55);
        }

        // ── 4.5. Free-Roaming Desktop Scurry, Pounce Crouch & Arc Leap ──
        let walk_spd_px = self.walk_vel[0].hypot(self.walk_vel[1]);
        if !self.is_dragging && (self.active_emote.is_none() || self.is_zoomies()) && self.active_toy.is_none() {
            if self.roam_crouch > 0.05 {
                // Playful predator pounce crouch + rump wiggle!
                let c = self.roam_crouch;
                let wig = (t * 28.0).sin();
                t_squash_y = lerp(t_squash_y, 0.79, c);
                t_hover_y = lerp(t_hover_y, -0.09, c);
                t_body_pitch = lerp(t_body_pitch, 0.28, c);
                t_body_roll += wig * 0.11 * c;
                t_ear_l = lerp(t_ear_l, -0.22, c);
                t_ear_r = lerp(t_ear_r, -0.22, c);
                t_eye_focus = t_eye_focus.max(0.75 * c);
                t_paw_l = [0.0, -0.06 * c, 0.14 * c];
                t_paw_r = [0.0, -0.06 * c, 0.14 * c];
                t_paw_l_pitch = -0.35 * c;
                t_paw_r_pitch = -0.35 * c;
                t_tail_speed = 11.0;
                t_tail_wag = 1.65;
            } else if self.roam_jump > 0.02 {
                // Springy parabolic leap through the air!
                let j = self.roam_jump;
                let dir_x = if walk_spd_px > 5.0 { (self.walk_vel[0] / walk_spd_px).clamp(-1.0, 1.0) } else { 0.0 };
                t_body_yaw = dir_x * 1.05;
                t_body_pitch = -0.24 + (1.0 - j) * 0.44;
                t_body_roll = -dir_x * 0.12;
                t_hover_y = j * 0.28;
                t_squash_y = 1.06 + j * 0.14;
                t_crown_lift += j * 0.08;
                t_ear_l = 0.24 * j;
                t_ear_r = 0.24 * j;
                t_paw_l = [0.0, 0.14 * j, 0.22 * j];
                t_paw_r = [0.0, 0.14 * j, 0.22 * j];
                t_paw_l_pitch = -0.72 * j;
                t_paw_r_pitch = -0.72 * j;
                t_foot_l_pitch = 0.58 * j;
                t_foot_r_pitch = 0.58 * j;
                t_tail_speed = 8.5;
                t_tail_wag = 1.3;
                if t - self.last_particle_t > 0.055 {
                    self.last_particle_t = t;
                    let mat = if self.rng.f01() < 0.45 { 4 } else { 0 };
                    self.spawn_particle([-dir_x * 0.25, -0.42, 0.0], [-dir_x * 0.65, -0.15, 0.0], mat, 5.2, 0.55, -0.15, 0.0, 0.92);
                }
            } else if walk_spd_px > 6.0 {
                let w = (walk_spd_px / 230.0).clamp(0.0, 1.55);
                self.walk_phase += safe_dt * (13.0 + w * 12.0);
                let stride = self.walk_phase.sin();
                let hop = stride.abs();
                // Turn 3D body clearly toward travel direction so he genuinely runs across the screen!
                let dir_x = (self.walk_vel[0] / walk_spd_px).clamp(-1.0, 1.0);
                t_body_yaw = dir_x * 1.04;
                t_body_pitch = 0.16 + w * 0.12 + (self.walk_vel[1] / 340.0).clamp(-0.20, 0.20);
                t_body_roll = -dir_x * 0.09 * w + stride * 0.065 * w;
                t_hover_y = hop * 0.085 * w;
                t_squash_y = 0.93 + hop * 0.14 * w;
                // Head looks eagerly forward in travel direction with curious bounce
                t_head_yaw = dir_x * 0.26 + look_x * 0.14;
                t_head_pitch = -0.07 + hop * 0.05;
                t_ear_l = -0.15 + stride * 0.09 * w;
                t_ear_r = -0.15 - stride * 0.09 * w;
                t_sniff = (self.walk_phase * 1.4).sin().abs() * 0.48 * w;
                // Alternating scamper gait on hind feet & front paws!
                t_foot_l_pitch = stride * 0.58 * w;
                t_foot_r_pitch = -stride * 0.58 * w;
                t_foot_l_y = stride.max(0.0) * 0.065 * w;
                t_foot_r_y = (-stride).max(0.0) * 0.065 * w;
                t_paw_l = [0.0, (-stride).max(0.0) * 0.09 * w, 0.10 + (-stride) * 0.07 * w];
                t_paw_l_pitch = -0.32 - (-stride) * 0.46 * w;
                t_paw_r = [0.0, stride.max(0.0) * 0.09 * w, 0.10 + stride * 0.07 * w];
                t_paw_r_pitch = -0.32 - stride * 0.46 * w;
                // Streaming energetic tail + subtle cyan footstep sparks!
                t_tail_speed = 7.0 + w * 5.5;
                t_tail_wag = 1.30 + w * 0.40;
                if t - self.last_particle_t > 0.10 {
                    self.last_particle_t = t;
                    let mat = if self.rng.f01() < 0.28 { 6 } else { 0 };
                    self.spawn_particle([-dir_x * 0.24, -0.66, 0.0], [-dir_x * 0.50, 0.24, 0.0], mat, 4.4, 0.48, -0.32, 0.0, 0.94);
                }
            }
        }

        // ── 5. Drag-Dangle Physics ──
        if self.is_dragging {
            label = "WHEEE!".into();
            t_body_roll = (-self.drag_vel[0] * 0.028).clamp(-0.58, 0.58);
            t_body_pitch = (self.drag_vel[1] * 0.022).clamp(-0.35, 0.45);
            t_squash_y = 1.08;
            t_foot_l_pitch = (t * 19.0).sin() * 0.48;
            t_foot_r_pitch = (t * 19.0 + PI).sin() * 0.48;
            t_foot_l_y = (t * 19.0).sin().abs() * 0.05;
            t_foot_r_y = (t * 19.0).cos().abs() * 0.05;
            t_paw_l[1] = 0.18;
            t_paw_l_pitch = -0.65 + (t * 14.0).sin() * 0.2;
            t_paw_r[1] = 0.18;
            t_paw_r_pitch = -0.65 - (t * 14.0).sin() * 0.2;
            t_crown_lift += 0.06;
            t_eye_open_l = 1.24;
            t_eye_open_r = 1.24;
        }

        // ── 6. Step All Springs ──
        let p = &mut self.pose;
        p.body_yaw = self.sp_body_yaw.step(t_body_yaw, 55.0, 11.0, safe_dt);
        p.body_pitch = self.sp_body_pitch.step(t_body_pitch, 68.0, 12.0, safe_dt);
        p.body_roll = self.sp_body_roll.step(t_body_roll, 65.0, 11.0, safe_dt);
        p.body_x = self.sp_body_x.step(t_body_x, 70.0, 12.0, safe_dt);
        p.hover_y = self.sp_hover_y.step(t_hover_y, 64.0, 10.0, safe_dt);
        p.squash_y = self.sp_squash_y.step(t_squash_y, 95.0, 11.0, safe_dt).clamp(0.78, 1.28);

        p.head_yaw = self.sp_head_yaw.step(t_head_yaw, 72.0, 12.0, safe_dt);
        p.head_pitch = self.sp_head_pitch.step(t_head_pitch, 72.0, 12.0, safe_dt);
        p.head_roll = self.sp_head_roll.step(t_head_roll, 68.0, 12.0, safe_dt);

        p.ear_l = self.sp_ear_l.step(t_ear_l, 120.0, 14.0, safe_dt);
        p.ear_r = self.sp_ear_r.step(t_ear_r, 120.0, 14.0, safe_dt);
        p.ear_yaw_l = self.sp_ear_yaw_l.step(t_ear_yaw_l, 85.0, 13.0, safe_dt);
        p.ear_yaw_r = self.sp_ear_yaw_r.step(t_ear_yaw_r, 85.0, 13.0, safe_dt);

        p.crown_lift = self.sp_crown_lift.step(t_crown_lift, 78.0, 10.0, safe_dt);
        p.crown_yaw = self.sp_crown_yaw.step(t_crown_yaw, 65.0, 11.0, safe_dt);
        p.crown_pitch = self.sp_crown_pitch.step(t_crown_pitch, 75.0, 10.0, safe_dt);
        p.crown_roll = self.sp_crown_roll.step(t_crown_roll, 75.0, 10.0, safe_dt);
        p.crown_x = self.sp_crown_x.step(t_crown_x, 82.0, 11.0, safe_dt);
        p.crown_z = self.sp_crown_z.step(t_crown_z, 82.0, 11.0, safe_dt);

        for i in 0..3 {
            p.paw_l[i] = self.sp_paw_l[i].step(t_paw_l[i], 110.0, 14.0, safe_dt);
            p.paw_r[i] = self.sp_paw_r[i].step(t_paw_r[i], 110.0, 14.0, safe_dt);
        }
        p.paw_l_pitch = self.sp_paw_l_pitch.step(t_paw_l_pitch, 120.0, 14.0, safe_dt);
        p.paw_l_roll = self.sp_paw_l_roll.step(t_paw_l_roll, 120.0, 14.0, safe_dt);
        p.paw_r_pitch = self.sp_paw_r_pitch.step(t_paw_r_pitch, 120.0, 14.0, safe_dt);
        p.paw_r_roll = self.sp_paw_r_roll.step(t_paw_r_roll, 120.0, 14.0, safe_dt);

        p.foot_l_pitch = self.sp_foot_l_pitch.step(t_foot_l_pitch, 110.0, 14.0, safe_dt);
        p.foot_r_pitch = self.sp_foot_r_pitch.step(t_foot_r_pitch, 110.0, 14.0, safe_dt);
        p.foot_l_y = self.sp_foot_l_y.step(t_foot_l_y, 110.0, 14.0, safe_dt);
        p.foot_r_y = self.sp_foot_r_y.step(t_foot_r_y, 110.0, 14.0, safe_dt);

        p.eye_open_l = self.sp_eye_open_l.step(t_eye_open_l, 180.0, 20.0, safe_dt).clamp(0.06, 1.38);
        p.eye_open_r = self.sp_eye_open_r.step(t_eye_open_r, 180.0, 20.0, safe_dt).clamp(0.06, 1.38);
        p.eye_happy = self.sp_eye_happy.step(t_eye_happy, 90.0, 14.0, safe_dt).clamp(0.0, 1.0);
        p.eye_focus = self.sp_eye_focus.step(t_eye_focus, 85.0, 14.0, safe_dt).clamp(0.0, 1.0);
        p.eye_gaze[0] = self.sp_eye_gaze_x.step(t_eye_gaze_x, 110.0, 15.0, safe_dt);
        p.eye_gaze[1] = self.sp_eye_gaze_y.step(t_eye_gaze_y, 110.0, 15.0, safe_dt);

        self.tail_phase += safe_dt * t_tail_speed;
        p.tail_phase = self.tail_phase;
        p.tail_curl = self.sp_tail_curl.step(t_tail_curl, 45.0, 10.0, safe_dt);
        p.tail_wag_amp = self.sp_tail_wag.step(t_tail_wag, 55.0, 11.0, safe_dt);
        p.tail_lag[0] = self.sp_tail_lag_x.step((-self.drag_vel[0] * 0.012 - self.sp_body_yaw.vel * 0.04).clamp(-0.35, 0.35), 40.0, 8.0, safe_dt);
        p.tail_lag[1] = self.sp_tail_lag_y.step((self.drag_vel[1] * 0.010 - self.sp_hover_y.vel * 0.08).clamp(-0.25, 0.25), 40.0, 8.0, safe_dt);

        p.sniff = self.sp_sniff.step(t_sniff, 160.0, 16.0, safe_dt).clamp(0.0, 1.2);
        p.breath = breath;
        p.warm_glow = self.sp_warm.step(t_warm, 28.0, 10.0, safe_dt).clamp(0.0, 1.0);
        p.night_glow = self.sp_night.step(t_night, 24.0, 10.0, safe_dt).clamp(0.0, 1.0);
        p.happy_glow = self.sp_happy.step(t_happy, 45.0, 11.0, safe_dt).clamp(0.0, 1.0);
        p.glitch = self.sp_glitch.step(t_glitch, 120.0, 14.0, safe_dt).clamp(0.0, 1.0);

        p.eye_mood = eye_mood;
        p.prop = prop;
        p.prop_t = prop_t;
        p.prop_intensity = prop_intensity;
        p.subagent_count = env.subagents.clamp(2, 6);
        p.ball_spin = self.ball_spin;
        self.activity_label = label;

        // ── 7. Step 3D Particle Pool ──
        for pt in &mut self.particles {
            if !pt.active {
                continue;
            }
            pt.life += safe_dt;
            if pt.life >= pt.max_life {
                pt.active = false;
                continue;
            }
            pt.vel[1] += pt.gravity * safe_dt;
            if pt.spiral != 0.0 {
                let (sa, ca) = (pt.spiral * safe_dt).sin_cos();
                let nx = pt.vel[0] * ca - pt.vel[2] * sa;
                let nz = pt.vel[0] * sa + pt.vel[2] * ca;
                pt.vel[0] = nx;
                pt.vel[2] = nz;
            }
            let damp = pt.drag.powf(safe_dt * 30.0);
            pt.vel[0] *= damp;
            pt.vel[1] *= damp;
            pt.vel[2] *= damp;
            pt.pos[0] += pt.vel[0] * safe_dt;
            pt.pos[1] += pt.vel[1] * safe_dt;
            pt.pos[2] += pt.vel[2] * safe_dt;
        }

        self.pose
    }
}

#[inline]
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
pub fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Multiply two column-major 4x4 matrices (`a * b`).
#[inline]
pub fn m4_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut out = [0.0_f32; 16];
    for c in 0..4 {
        let (b0, b1, b2, b3) = (b[c * 4], b[c * 4 + 1], b[c * 4 + 2], b[c * 4 + 3]);
        out[c * 4]     = a[0] * b0 + a[4] * b1 + a[8]  * b2 + a[12] * b3;
        out[c * 4 + 1] = a[1] * b0 + a[5] * b1 + a[9]  * b2 + a[13] * b3;
        out[c * 4 + 2] = a[2] * b0 + a[6] * b1 + a[10] * b2 + a[14] * b3;
        out[c * 4 + 3] = a[3] * b0 + a[7] * b1 + a[11] * b2 + a[15] * b3;
    }
    out
}

#[inline]
pub fn m4_translate(tx: f32, ty: f32, tz: f32) -> [f32; 16] {
    [
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        tx,  ty,  tz,  1.0,
    ]
}

#[inline]
pub fn m4_scale(sx: f32, sy: f32, sz: f32) -> [f32; 16] {
    [
        sx,  0.0, 0.0, 0.0,
        0.0, sy,  0.0, 0.0,
        0.0, 0.0, sz,  0.0,
        0.0, 0.0, 0.0, 1.0,
    ]
}

/// Column-major 4x4 rotation around pivot: `T(p) * Rz(roll) * Ry(yaw) * Rx(pitch) * T(-p)`
#[inline]
fn m4_rot_around(pivot: [f32; 3], yaw: f32, pitch: f32, roll: f32) -> [f32; 16] {
    let (sp, cp) = pitch.sin_cos();
    let (sy, cy) = yaw.sin_cos();
    let (sr, cr) = roll.sin_cos();

    // Matches `rot_around` order: pitch (X) -> yaw (Y) -> roll (Z)
    let r00 = cr * cy;
    let r01 = cr * sy * sp - sr * cp;
    let r02 = cr * sy * cp + sr * sp;
    let r10 = sr * cy;
    let r11 = sr * sy * sp + cr * cp;
    let r12 = sr * sy * cp - cr * sp;
    let r20 = -sy;
    let r21 = cy * sp;
    let r22 = cy * cp;

    let [px, py, pz] = pivot;
    let tx = px - (r00 * px + r01 * py + r02 * pz);
    let ty = py - (r10 * px + r11 * py + r12 * pz);
    let tz = pz - (r20 * px + r21 * py + r22 * pz);

    [
        r00, r10, r20, 0.0,
        r01, r11, r21, 0.0,
        r02, r12, r22, 0.0,
        tx,  ty,  tz,  1.0,
    ]
}

#[inline]
pub fn m4_transform_pt(m: &[f32; 16], p: [f32; 3]) -> [f32; 3] {
    [
        m[0] * p[0] + m[4] * p[1] + m[8]  * p[2] + m[12],
        m[1] * p[0] + m[5] * p[1] + m[9]  * p[2] + m[13],
        m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14],
    ]
}

/// Compute all 15 GPU skinning bone matrices in < 1 microsecond (zero vertex loops!).
/// Bone layout:
/// 0=body, 1=head, 2=earL, 3=earR, 4=crown, 5..=10=tail0..5, 11=pawL, 12=pawR, 13=footL, 14=footR.
pub fn compute_bone_matrices(pose: &Pose) -> [[f32; 16]; 15] {
    let sq_y = pose.squash_y.clamp(0.5, 1.5);
    let sq_xz = 1.0 / sq_y.sqrt();

    // Global root: translate(bodyX, hoverY, 0) * Ry(bodyYaw) * Rx(bodyPitch) * Rz(bodyRoll) * squashAround(-0.68)
    let (sy, cy) = pose.body_yaw.sin_cos();
    let (sp, cp) = pose.body_pitch.sin_cos();
    let (sr, cr) = pose.body_roll.sin_cos();

    // Matches deform_skeleton order: roll (Z) -> pitch (X) -> yaw (Y)
    let m_rz = [
        cr, sr, 0.0, 0.0,
        -sr, cr, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, 0.0, 1.0,
    ];
    let m_rx = [
        1.0, 0.0, 0.0, 0.0,
        0.0, cp, sp, 0.0,
        0.0, -sp, cp, 0.0,
        0.0, 0.0, 0.0, 1.0,
    ];
    let m_ry = [
        cy, 0.0, -sy, 0.0,
        0.0, 1.0, 0.0, 0.0,
        sy, 0.0, cy, 0.0,
        0.0, 0.0, 0.0, 1.0,
    ];
    let m_squash = m4_mul(
        &m4_translate(0.0, -0.68, 0.0),
        &m4_mul(&m4_scale(sq_xz, sq_y, sq_xz), &m4_translate(0.0, 0.68, 0.0)),
    );
    let m_root = m4_mul(
        &m4_translate(pose.body_x, pose.hover_y, 0.0),
        &m4_mul(&m_ry, &m4_mul(&m_rx, &m4_mul(&m_rz, &m_squash))),
    );

    let m_head_local = m4_rot_around([0.0, 0.14, 0.02], pose.head_yaw, pose.head_pitch, pose.head_roll);
    let m_head = m4_mul(&m_root, &m_head_local);

    let m_ear_l_local = m4_rot_around(
        [-0.26, 0.56, -0.02],
        -pose.ear_l * 0.45 + pose.ear_yaw_l,
        pose.ear_l * 0.32,
        pose.ear_l,
    );
    let m_ear_r_local = m4_rot_around(
        [0.26, 0.56, -0.02],
        pose.ear_r * 0.45 + pose.ear_yaw_r,
        pose.ear_r * 0.32,
        -pose.ear_r,
    );
    let m_crown_local = m4_mul(
        &m4_translate(pose.crown_x, pose.crown_lift, pose.crown_z),
        &m4_rot_around([0.0, 0.78, 0.09], pose.crown_yaw, pose.crown_pitch, pose.crown_roll),
    );

    let m_paw_l_local = m4_mul(
        &m4_translate(pose.paw_l[0], pose.paw_l[1], pose.paw_l[2]),
        &m4_rot_around([-0.19, -0.16, 0.23], 0.0, pose.paw_l_pitch, pose.paw_l_roll),
    );
    let m_paw_r_local = m4_mul(
        &m4_translate(pose.paw_r[0], pose.paw_r[1], pose.paw_r[2]),
        &m4_rot_around([0.19, -0.16, 0.23], 0.0, pose.paw_r_pitch, pose.paw_r_roll),
    );
    let m_foot_l_local = m4_mul(
        &m4_translate(0.0, pose.foot_l_y, 0.0),
        &m4_rot_around([-0.24, -0.62, 0.14], 0.0, pose.foot_l_pitch, 0.0),
    );
    let m_foot_r_local = m4_mul(
        &m4_translate(0.0, pose.foot_r_y, 0.0),
        &m4_rot_around([0.24, -0.62, 0.14], 0.0, pose.foot_r_pitch, 0.0),
    );

    let mut bones = [m_root; 15];
    bones[0] = m_root;
    bones[1] = m_head;
    bones[2] = m4_mul(&m_head, &m_ear_l_local);
    bones[3] = m4_mul(&m_head, &m_ear_r_local);
    bones[4] = m4_mul(&m_head, &m_crown_local);
    for seg_idx in 0..6 {
        let seg = seg_idx as f32 / 5.0;
        let sway = (pose.tail_phase - seg * 2.2).sin() * (0.042 + seg * 0.105) * pose.tail_wag_amp;
        let lift = (pose.tail_phase * 0.85 - seg * 1.9).cos() * (0.015 + seg * 0.052) * pose.tail_wag_amp;
        let curl = pose.tail_curl;
        let dx = sway * 0.65 + pose.tail_lag[0] * seg - curl * seg * seg * 0.18;
        let dy = lift + pose.tail_lag[1] * seg + if curl > 0.0 { (seg * PI).sin() * curl * 0.14 } else { curl * seg * 0.12 };
        let dz = sway * 0.45 + curl * seg * 0.16;
        bones[5 + seg_idx] = m4_mul(&m_root, &m4_translate(dx, dy, dz));
    }
    bones[11] = m4_mul(&m_root, &m_paw_l_local);
    bones[12] = m4_mul(&m_root, &m_paw_r_local);
    bones[13] = m4_mul(&m_root, &m_foot_l_local);
    bones[14] = m4_mul(&m_root, &m_foot_r_local);
    bones
}
