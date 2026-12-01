//! Fast, modern native Rust TUI cockpit for Modesty.
//!
//! Features:
//! - Sleek rounded true-color themes (Fireside, Obsidian, Matcha, Twilight)
//! - Interactive Model Picker (`Ctrl+M`), Thinking Level cycler (`Ctrl+T`),
//!   Session Switcher (`Ctrl+S`), and Collapsible Telemetry Sidebar (`Ctrl+B`)
//! - Full cursor-aware multiline input editor with history & slash hints
//! - Rich terminal Markdown (headings, code blocks, inline code, bold, lists, quotes)
//! - Live Braille spinner, collapsible Reasoning drawer (`Tab`), inline TIR/KV badges
//! - Instant stream cancellation (`Esc`) and `y`/`a`/`n` Approval modal

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event as CtEvent, KeyCode, KeyEvent,
        KeyModifiers, MouseEventKind,
    },
    execute,
    terminal::{
        disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen, SetTitle,
    },
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, Paragraph, Wrap},
    Frame, Terminal,
};
use tokio::task::JoinHandle;

use modesty_core::{
    BasaltStatus, ModestyConfig, ModestyRuntime, ModelInfo, SessionSummary, StreamEvent,
    ThinkingLevel,
};
use modesty_effects::PendingApproval;
use modesty_rsi::RsiStore;

// ---------------------------------------------------------------------------
// Themes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum TuiTheme {
    #[default]
    Synthwave,
    Fireside,
    Obsidian,
    Matcha,
    Twilight,
}

#[derive(Debug, Clone, Copy)]
struct Palette {
    accent: Color,
    secondary: Color,
    accent_fg: Color,
    text: Color,
    muted: Color,
    dim: Color,
    border: Color,
    user_tag: Color,
    asst_tag: Color,
    code_fg: Color,
    code_bg: Color,
    ok: Color,
    warn: Color,
    err: Color,
    tir: Color,
}

impl TuiTheme {
    fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "synthwave" | "synth" | "neon" | "outrun" | "cyber" => Some(Self::Synthwave),
            "fireside" | "warm" => Some(Self::Fireside),
            "obsidian" | "grok" | "mono" | "dark" => Some(Self::Obsidian),
            "matcha" | "sage" | "green" => Some(Self::Matcha),
            "twilight" | "lavender" | "dusk" => Some(Self::Twilight),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Synthwave => "synthwave",
            Self::Fireside => "fireside",
            Self::Obsidian => "obsidian",
            Self::Matcha => "matcha",
            Self::Twilight => "twilight",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Synthwave => Self::Twilight,
            Self::Twilight => Self::Fireside,
            Self::Fireside => Self::Matcha,
            Self::Matcha => Self::Obsidian,
            Self::Obsidian => Self::Synthwave,
        }
    }

    fn palette(self) -> Palette {
        match self {
            Self::Synthwave => Palette {
                accent: Color::Rgb(56, 242, 255),     // electric neon cyan
                secondary: Color::Rgb(255, 62, 165),  // hot laser magenta
                accent_fg: Color::Rgb(14, 10, 26),
                text: Color::Rgb(238, 240, 252),      // starlight pearl
                muted: Color::Rgb(164, 158, 206),     // twilight lilac
                dim: Color::Rgb(104, 94, 150),        // deep violet mist
                border: Color::Rgb(56, 44, 96),       // midnight synth grid
                user_tag: Color::Rgb(56, 242, 255),
                asst_tag: Color::Rgb(255, 62, 165),
                code_fg: Color::Rgb(126, 249, 255),
                code_bg: Color::Rgb(22, 16, 44),
                ok: Color::Rgb(66, 245, 185),         // hyper mint
                warn: Color::Rgb(255, 198, 92),       // sunset gold
                err: Color::Rgb(255, 76, 124),        // laser crimson
                tir: Color::Rgb(178, 120, 255),       // ultraviolet glow
            },
            Self::Fireside => Palette {
                accent: Color::Rgb(224, 155, 82),
                secondary: Color::Rgb(235, 118, 92),
                accent_fg: Color::Rgb(25, 20, 17),
                text: Color::Rgb(239, 230, 221),
                muted: Color::Rgb(176, 165, 155),
                dim: Color::Rgb(118, 108, 100),
                border: Color::Rgb(68, 59, 53),
                user_tag: Color::Rgb(124, 196, 150),
                asst_tag: Color::Rgb(224, 155, 82),
                code_fg: Color::Rgb(226, 184, 107),
                code_bg: Color::Rgb(36, 31, 28),
                ok: Color::Rgb(124, 196, 150),
                warn: Color::Rgb(234, 179, 103),
                err: Color::Rgb(232, 107, 102),
                tir: Color::Rgb(138, 188, 230),
            },
            Self::Obsidian => Palette {
                accent: Color::Rgb(244, 244, 245),
                secondary: Color::Rgb(147, 197, 253),
                accent_fg: Color::Rgb(10, 11, 13),
                text: Color::Rgb(242, 242, 245),
                muted: Color::Rgb(161, 161, 170),
                dim: Color::Rgb(113, 113, 122),
                border: Color::Rgb(54, 56, 64),
                user_tag: Color::Rgb(74, 222, 128),
                asst_tag: Color::Rgb(244, 244, 245),
                code_fg: Color::Rgb(147, 197, 253),
                code_bg: Color::Rgb(28, 30, 36),
                ok: Color::Rgb(74, 222, 128),
                warn: Color::Rgb(251, 191, 36),
                err: Color::Rgb(248, 113, 113),
                tir: Color::Rgb(147, 197, 253),
            },
            Self::Matcha => Palette {
                accent: Color::Rgb(140, 194, 155),
                secondary: Color::Rgb(223, 192, 116),
                accent_fg: Color::Rgb(18, 23, 20),
                text: Color::Rgb(230, 239, 233),
                muted: Color::Rgb(164, 182, 171),
                dim: Color::Rgb(108, 124, 115),
                border: Color::Rgb(53, 66, 59),
                user_tag: Color::Rgb(140, 194, 155),
                asst_tag: Color::Rgb(223, 192, 116),
                code_fg: Color::Rgb(180, 222, 191),
                code_bg: Color::Rgb(28, 36, 32),
                ok: Color::Rgb(140, 194, 155),
                warn: Color::Rgb(223, 192, 116),
                err: Color::Rgb(230, 116, 116),
                tir: Color::Rgb(138, 201, 198),
            },
            Self::Twilight => Palette {
                accent: Color::Rgb(166, 153, 237),
                secondary: Color::Rgb(236, 130, 196),
                accent_fg: Color::Rgb(19, 18, 28),
                text: Color::Rgb(236, 234, 246),
                muted: Color::Rgb(171, 168, 192),
                dim: Color::Rgb(116, 113, 138),
                border: Color::Rgb(58, 56, 78),
                user_tag: Color::Rgb(137, 212, 188),
                asst_tag: Color::Rgb(166, 153, 237),
                code_fg: Color::Rgb(196, 181, 253),
                code_bg: Color::Rgb(32, 31, 46),
                ok: Color::Rgb(137, 212, 188),
                warn: Color::Rgb(230, 190, 120),
                err: Color::Rgb(235, 114, 126),
                tir: Color::Rgb(147, 197, 253),
            },
        }
    }
}

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const ORB_FRAMES: &[&str] = &["◇", "◈", "◆", "✦", "◆", "◈"];
const INK_CURSORS: &[&str] = &["▍", "▎", "▏", "▎"];

fn rgb_of(c: Color) -> Option<(u8, u8, u8)> {
    match c {
        Color::Rgb(r, g, b) => Some((r, g, b)),
        _ => None,
    }
}

fn lerp_rgb(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    match (rgb_of(a), rgb_of(b)) {
        (Some((r1, g1, b1)), Some((r2, g2, b2))) => {
            let r = (r1 as f32 + (r2 as f32 - r1 as f32) * t).round() as u8;
            let g = (g1 as f32 + (g2 as f32 - g1 as f32) * t).round() as u8;
            let bl = (b1 as f32 + (b2 as f32 - b1 as f32) * t).round() as u8;
            Color::Rgb(r, g, bl)
        }
        _ => {
            if t < 0.5 { a } else { b }
        }
    }
}

fn brighten_rgb(c: Color, amount: f32) -> Color {
    lerp_rgb(c, Color::Rgb(255, 252, 245), amount)
}

#[allow(dead_code)]
const EMBLEM_ART: &[&str] = &[
    "              ·  · ✦ ·  ·              ",
    "          ╱═─  |\\  ▲  /|  ─═╲          ",
    "  ╭═╦═╮  ╭───╮ ╰═══════╯ ╭───╮  ╭═╦═╮  ",
    "   ║░║  ╭╯   ╰───────────╯   ╰╮  ║░║   ",
    "   ║░║  ╰──╮  ◉         ◉  ╭──╯  ║░║   ",
    "   ║░║     │       ▾       │     ║░║   ",
    "   ║░║   « ╰───────────────╯ »   ║░║   ",
    "  ╔╩═╩╗   ╰──══  · ✦ ·  ══──╯   ╔╩═╩╗  ",
    "══╩═══╩═══╗╔═══════════════╗╔═══╩═══╩══",
];

/// Render the artistic Greco-neon mouse + crown sanctuary emblem with true RGB glow.
fn render_mouse_emblem_lines(pulse: f32) -> Vec<Line<'static>> {
    let gold = brighten_rgb(Color::Rgb(255, 210, 90), pulse * 0.24);
    let gold_dim = brighten_rgb(Color::Rgb(204, 168, 92), pulse * 0.14);
    let marble = Color::Rgb(176, 170, 188);
    let marble_dim = Color::Rgb(118, 114, 132);
    let laurel = brighten_rgb(Color::Rgb(152, 206, 150), pulse * 0.14);
    let cyan = brighten_rgb(Color::Rgb(58, 243, 255), pulse * 0.22);
    let eye = brighten_rgb(Color::Rgb(215, 253, 255), pulse * 0.18);
    let nose = brighten_rgb(Color::Rgb(255, 58, 158), pulse * 0.25);

    let s_gold = Style::default().fg(gold).add_modifier(Modifier::BOLD);
    let s_gold_dim = Style::default().fg(gold_dim);
    let s_marble = Style::default().fg(marble);
    let s_marble_dim = Style::default().fg(marble_dim);
    let s_laurel = Style::default().fg(laurel).add_modifier(Modifier::BOLD);
    let s_cyan = Style::default().fg(cyan).add_modifier(Modifier::BOLD);
    let s_eye = Style::default().fg(eye).add_modifier(Modifier::BOLD);
    let s_nose = Style::default().fg(nose).add_modifier(Modifier::BOLD);

    vec![
        Line::from(vec![
            Span::raw("              "),
            Span::styled("·  · ", s_gold_dim),
            Span::styled("✦", s_gold),
            Span::styled(" ·  ·", s_gold_dim),
            Span::raw("              "),
        ]),
        Line::from(vec![
            Span::raw("          "),
            Span::styled("╱═─", s_marble),
            Span::raw("  "),
            Span::styled("|\\  ▲  /|", s_gold),
            Span::raw("  "),
            Span::styled("─═╲", s_marble),
            Span::raw("          "),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("╭═╦═╮", s_gold_dim),
            Span::raw("  "),
            Span::styled("╭───╮ ", s_cyan),
            Span::styled("╰═══════╯", s_gold),
            Span::styled(" ╭───╮", s_cyan),
            Span::raw("  "),
            Span::styled("╭═╦═╮", s_gold_dim),
            Span::raw("  "),
        ]),
        Line::from(vec![
            Span::raw("   "),
            Span::styled("║", s_marble),
            Span::styled("░", s_marble_dim),
            Span::styled("║", s_marble),
            Span::raw("  "),
            Span::styled("╭╯   ╰───────────╯   ╰╮", s_cyan),
            Span::raw("  "),
            Span::styled("║", s_marble),
            Span::styled("░", s_marble_dim),
            Span::styled("║", s_marble),
            Span::raw("   "),
        ]),
        Line::from(vec![
            Span::raw("   "),
            Span::styled("║", s_marble),
            Span::styled("░", s_marble_dim),
            Span::styled("║", s_marble),
            Span::raw("  "),
            Span::styled("╰──╮  ", s_cyan),
            Span::styled("◉", s_eye),
            Span::raw("         "),
            Span::styled("◉", s_eye),
            Span::styled("  ╭──╯", s_cyan),
            Span::raw("  "),
            Span::styled("║", s_marble),
            Span::styled("░", s_marble_dim),
            Span::styled("║", s_marble),
            Span::raw("   "),
        ]),
        Line::from(vec![
            Span::raw("   "),
            Span::styled("║", s_marble),
            Span::styled("░", s_marble_dim),
            Span::styled("║", s_marble),
            Span::raw("  "),
            Span::styled("   │       ", s_cyan),
            Span::styled("▾", s_nose),
            Span::styled("       │   ", s_cyan),
            Span::raw("  "),
            Span::styled("║", s_marble),
            Span::styled("░", s_marble_dim),
            Span::styled("║", s_marble),
            Span::raw("   "),
        ]),
        Line::from(vec![
            Span::raw("   "),
            Span::styled("║", s_marble),
            Span::styled("░", s_marble_dim),
            Span::styled("║", s_marble),
            Span::raw("   "),
            Span::styled("« ", s_laurel),
            Span::styled("╰───────────────╯", s_cyan),
            Span::styled(" »", s_laurel),
            Span::raw("   "),
            Span::styled("║", s_marble),
            Span::styled("░", s_marble_dim),
            Span::styled("║", s_marble),
            Span::raw("   "),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("╔╩═╩╗", s_marble),
            Span::raw("   "),
            Span::styled("╰──══  ", s_laurel),
            Span::styled("· ", s_gold_dim),
            Span::styled("✦", s_gold),
            Span::styled(" ·", s_gold_dim),
            Span::styled("  ══──╯", s_laurel),
            Span::raw("   "),
            Span::styled("╔╩═╩╗", s_marble),
            Span::raw("  "),
        ]),
        Line::from(vec![
            Span::styled("══╩═══╩═══", s_marble),
            Span::styled("╗╔", s_gold_dim),
            Span::styled("═══════════════", s_marble),
            Span::styled("╗╔", s_gold_dim),
            Span::styled("═══╩═══╩══", s_marble),
        ]),
    ]
}

#[allow(dead_code)]
const BANNER_ART: [&str; 6] = [
    "███╗  ███╗ █████╗ ██████╗ ███████╗ ███████╗ ████████╗ ██╗  ██╗",
    "████╗████║██╔══██╗██╔══██╗██╔════╝ ██╔════╝ ╚══██╔══╝ ╚██╗██╔╝",
    "██╔███╔██║██║  ██║██║  ██║█████╗   ███████╗    ██║     ╚███╔╝ ",
    "██║╚█╔╝██║██║  ██║██║  ██║██╔══╝   ╚════██║    ██║      ╚██╔╝ ",
    "██║ ╚╝ ██║╚█████╔╝██████╔╝███████╗ ███████║    ██║       ██║  ",
    "╚═╝    ╚═╝ ╚════╝ ╚═════╝ ╚══════╝ ╚══════╝    ╚═╝       ╚═╝  ",
];

const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("/model", "Open model picker or switch (/model <id>)"),
    ("/think", "Set thinking level (off|low|medium|high|max)"),
    ("/sessions", "Open session switcher modal"),
    ("/theme", "Switch theme (synthwave|twilight|fireside|matcha|obsidian)"),
    ("/motion", "Toggle liquid-ink & reactive hairline motion"),
    ("/auto", "Toggle auto-approval mode (hard-deny always active)"),
    ("/new", "Start a new conversation session"),
    ("/thinking", "Toggle expanded reasoning & effect trace"),
    ("/rsi", "Show Active RSI telemetry scorecard"),
    ("/good", "Mark last turn as good for RSI"),
    ("/bad", "Mark last turn as needs improvement for RSI"),
    ("/audit", "Show recent append-only audit entries"),
    ("/plugins", "List active MCP plugin tools"),
    ("/clear", "Clear screen messages in current view"),
    ("/help", "Show all keyboard shortcuts & commands"),
    ("/quit", "Exit Modesty TUI"),
];

// ---------------------------------------------------------------------------
// State & Modals
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    User,
    Assistant,
    System,
}

struct EffectEntry {
    tool: String,
    status: String,
    ok: bool,
    output: String,
}

#[derive(Default)]
struct Message {
    role: Option<Role>,
    text: String,
    thinking: Option<String>,
    tir: Vec<String>,
    effects: Vec<EffectEntry>,
    footer: Option<String>,
    created_at: Option<Instant>,
    revealed_chars: usize,
    revealed_pos: f32,
    reveal_vel: f32,
    last_delta_at: Option<Instant>,
}

enum ActiveModal {
    ModelPicker {
        models: Vec<ModelInfo>,
        selected: usize,
    },
    SessionPicker {
        sessions: Vec<SessionSummary>,
        selected: usize,
    },
}

struct AppState {
    messages: Vec<Message>,
    input: String,
    /// Character index (not byte index) of the cursor inside `input`.
    cursor: usize,
    history: Vec<String>,
    history_idx: Option<usize>,
    scroll: usize,
    max_scroll: usize,
    thinking_visible: bool,
    sidebar_visible: bool,
    motion_enabled: bool,
    smooth_reveal: bool,
    theme: TuiTheme,
    active_model: String,
    thinking_level: ThinkingLevel,
    pending: Option<PendingApproval>,
    modal: Option<ActiveModal>,
    basalt: Option<BasaltStatus>,
    tir_hops: Vec<String>,
    rollbacks: u32,
    folds: u32,
    kv_used: u64,
    kv_total: u64,
    last_tok_s: f64,
    session_id: Option<String>,
    auto_approve: bool,
    live_status: Option<String>,
    turn_started: Option<Instant>,
    spinner_tick: usize,
    frame_tick: u64,
    started_at: Instant,
    last_frame_at: Instant,
    last_key_at: Option<Instant>,
    last_key_col: usize,
    send_pulse_at: Option<Instant>,
    done_flash_at: Option<Instant>,
    active_turn: Option<JoinHandle<()>>,
    should_quit: bool,
}

impl Default for AppState {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            messages: Vec::new(),
            input: String::new(),
            cursor: 0,
            history: Vec::new(),
            history_idx: None,
            scroll: 0,
            max_scroll: 0,
            thinking_visible: false,
            sidebar_visible: false,
            motion_enabled: true,
            smooth_reveal: false,
            theme: TuiTheme::Synthwave,
            active_model: "inkling2-mini".to_string(),
            thinking_level: ThinkingLevel::High,
            pending: None,
            modal: None,
            basalt: None,
            tir_hops: Vec::new(),
            rollbacks: 0,
            folds: 0,
            kv_used: 0,
            kv_total: 0,
            last_tok_s: 0.0,
            session_id: None,
            auto_approve: false,
            live_status: None,
            turn_started: None,
            spinner_tick: 0,
            frame_tick: 0,
            started_at: now,
            last_frame_at: now,
            last_key_at: None,
            last_key_col: 0,
            send_pulse_at: None,
            done_flash_at: None,
            active_turn: None,
            should_quit: false,
        }
    }
}

impl AppState {
    fn is_streaming(&self) -> bool {
        self.live_status.is_some()
    }

    fn anim_secs(&self) -> f32 {
        self.started_at.elapsed().as_secs_f32()
    }

    fn note_keystroke(&mut self) {
        let byte_idx = self.cursor_byte_idx();
        let col = self.input[..byte_idx]
            .rsplit('\n')
            .next()
            .map(|line| line.chars().count())
            .unwrap_or(0);
        self.last_key_at = Some(Instant::now());
        self.last_key_col = col;
    }

    fn needs_fast_tick(&self) -> bool {
        if !self.motion_enabled {
            return self.is_streaming();
        }
        if self.is_streaming() {
            return true;
        }
        let now = Instant::now();
        if let Some(t) = self.last_key_at {
            if now.duration_since(t) < Duration::from_millis(440) {
                return true;
            }
        }
        if let Some(t) = self.send_pulse_at {
            if now.duration_since(t) < Duration::from_millis(520) {
                return true;
            }
        }
        if let Some(t) = self.done_flash_at {
            if now.duration_since(t) < Duration::from_millis(680) {
                return true;
            }
        }
        if let Some(last) = self.messages.last() {
            if last.role == Some(Role::Assistant) {
                if last.revealed_chars < last.text.chars().count() {
                    return true;
                }
                if let Some(t) = last.last_delta_at {
                    if now.duration_since(t) < Duration::from_millis(980) {
                        return true;
                    }
                }
            }
            if last.role == Some(Role::User) {
                if let Some(t) = last.created_at {
                    if now.duration_since(t) < Duration::from_millis(520) {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn advance_animation(&mut self) {
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_frame_at)
            .as_secs_f32()
            .clamp(0.014, 0.05);
        self.last_frame_at = now;
        self.frame_tick = self.frame_tick.wrapping_add(1);
        if self.frame_tick % 4 == 0 {
            self.spinner_tick = (self.spinner_tick + 1) % SPINNER_FRAMES.len();
        }
        if let Some(last) = self.messages.last_mut() {
            if last.role == Some(Role::Assistant) {
                let total = last.text.chars().count();
                if last.revealed_chars < total {
                    if !self.motion_enabled || !self.smooth_reveal {
                        last.revealed_chars = total;
                        last.revealed_pos = total as f32;
                        last.reveal_vel = 0.0;
                    } else {
                        let backlog = (total as f32 - last.revealed_pos).max(0.0);
                        let target_vel = (backlog * 11.5).max(54.0);
                        let blend = 1.0 - (-dt * 14.0).exp();
                        last.reveal_vel += (target_vel - last.reveal_vel) * blend;
                        last.revealed_pos = (last.revealed_pos + last.reveal_vel * dt).min(total as f32);
                        let next_chars = (last.revealed_pos.floor() as usize)
                            .max(last.revealed_chars + 1)
                            .min(total);
                        last.revealed_chars = next_chars;
                        last.revealed_pos = last.revealed_pos.max(next_chars as f32);
                        last.last_delta_at = Some(now);
                    }
                } else {
                    last.reveal_vel *= 0.7;
                }
            }
        }
    }

    fn cursor_byte_idx(&self) -> usize {
        self.input
            .char_indices()
            .nth(self.cursor)
            .map(|(i, _)| i)
            .unwrap_or(self.input.len())
    }

    fn insert_char(&mut self, ch: char) {
        let idx = self.cursor_byte_idx();
        self.input.insert(idx, ch);
        self.cursor += 1;
        self.history_idx = None;
        self.note_keystroke();
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let end = self.cursor_byte_idx();
        self.cursor -= 1;
        let start = self.cursor_byte_idx();
        self.input.replace_range(start..end, "");
        self.history_idx = None;
        self.note_keystroke();
    }

    fn delete_char(&mut self) {
        let len = self.input.chars().count();
        if self.cursor >= len {
            return;
        }
        let start = self.cursor_byte_idx();
        if let Some(ch) = self.input[start..].chars().next() {
            self.input.replace_range(start..start + ch.len_utf8(), "");
        }
        self.history_idx = None;
        self.note_keystroke();
    }

    fn delete_word_back(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let chars: Vec<char> = self.input.chars().collect();
        let mut new_cur = self.cursor;
        while new_cur > 0 && chars[new_cur - 1].is_whitespace() {
            new_cur -= 1;
        }
        while new_cur > 0 && !chars[new_cur - 1].is_whitespace() {
            new_cur -= 1;
        }
        let end = self.cursor_byte_idx();
        self.cursor = new_cur;
        let start = self.cursor_byte_idx();
        self.input.replace_range(start..end, "");
        self.history_idx = None;
    }

    fn clear_input(&mut self) {
        self.input.clear();
        self.cursor = 0;
        self.history_idx = None;
    }

    fn set_input(&mut self, s: String) {
        self.cursor = s.chars().count();
        self.input = s;
    }

    fn push_system(&mut self, text: impl Into<String>) {
        self.messages.push(Message {
            role: Some(Role::System),
            text: text.into(),
            ..Default::default()
        });
    }

    fn push_user(&mut self, text: impl Into<String>) {
        self.messages.push(Message {
            role: Some(Role::User),
            text: text.into(),
            created_at: Some(Instant::now()),
            ..Default::default()
        });
    }

    fn ensure_assistant(&mut self) -> &mut Message {
        let is_assistant = self
            .messages
            .last()
            .is_some_and(|m| m.role == Some(Role::Assistant));
        if !is_assistant {
            self.messages.push(Message {
                role: Some(Role::Assistant),
                ..Default::default()
            });
        }
        self.messages.last_mut().unwrap()
    }

    fn apply_event(&mut self, ev: &StreamEvent) {
        match ev {
            StreamEvent::ContentDelta { text } => {
                self.live_status = Some("streaming".to_string());
                let instant_reveal = !self.smooth_reveal || !self.motion_enabled;
                let m = self.ensure_assistant();
                m.text.push_str(text);
                if instant_reveal {
                    m.revealed_chars = m.text.chars().count();
                }
                m.last_delta_at = Some(Instant::now());
            }
            StreamEvent::ReasoningDelta { text } => {
                self.live_status = Some("thinking".to_string());
                let m = self.ensure_assistant();
                let t = m.thinking.get_or_insert_with(String::new);
                t.push_str(text);
            }
            StreamEvent::TirHop {
                tool,
                latency_ms,
                ok,
                ..
            } => {
                let mark = if *ok { "⚡" } else { "⚠" };
                self.live_status = Some(format!("{mark} {tool} ({latency_ms:.1}ms)"));
                let line = format!("{mark} {tool} ({latency_ms:.1}ms)");
                let m = self.ensure_assistant();
                m.tir.push(line.clone());
                self.tir_hops.push(line);
                if self.tir_hops.len() > 24 {
                    self.tir_hops.remove(0);
                }
            }
            StreamEvent::KvRollback {
                tokens_reclaimed, ..
            } => {
                let line = format!("↩ KV rollback (-{tokens_reclaimed} tok)");
                let m = self.ensure_assistant();
                m.tir.push(line);
                self.rollbacks += 1;
                self.kv_used = self.kv_used.saturating_sub(*tokens_reclaimed);
            }
            StreamEvent::KvFold { tokens_saved, .. } => {
                let line = format!("⤓ KV fold (-{tokens_saved} tok)");
                let m = self.ensure_assistant();
                m.tir.push(line);
                self.folds += 1;
                self.kv_used = self.kv_used.saturating_sub(*tokens_saved);
            }
            StreamEvent::ToolCallProgress { tool, bytes } => {
                self.live_status = Some(format!(
                    "drafting {tool} ({:.1} KB)",
                    *bytes as f64 / 1024.0
                ));
            }
            StreamEvent::ToolCallPending { approval } => {
                self.live_status = Some("awaiting approval".to_string());
                let m = self.ensure_assistant();
                m.tir.push(format!(
                    "🔧 pending: {} ({})",
                    approval.request.kind_name(),
                    approval.summary
                ));
                self.pending = Some(approval.clone());
            }
            StreamEvent::ToolExecuted { tool, outcome } => {
                let mark = if outcome.ok { "✓" } else { "⚠" };
                self.live_status = Some(format!("{mark} {tool} ({})", outcome.status));
                let m = self.ensure_assistant();
                let capped: String = outcome.output.chars().take(4000).collect();
                m.effects.push(EffectEntry {
                    tool: tool.clone(),
                    status: outcome.status.clone(),
                    ok: outcome.ok,
                    output: capped,
                });
            }
            StreamEvent::Done { trace } => {
                let elapsed = self
                    .turn_started
                    .take()
                    .map(|t| format!("{:.1}s", t.elapsed().as_secs_f64()))
                    .unwrap_or_default();
                self.live_status = None;
                self.active_turn = None;
                self.done_flash_at = Some(Instant::now());
                self.last_tok_s = trace.decode_tok_s;
                if trace.prompt_tokens + trace.completion_tokens > 0 {
                    self.kv_used = trace.prompt_tokens + trace.completion_tokens;
                }
                let instant_reveal = !self.smooth_reveal || !self.motion_enabled;
                if let Some(last) = self
                    .messages
                    .last_mut()
                    .filter(|m| m.role == Some(Role::Assistant))
                {
                    if instant_reveal {
                        last.revealed_chars = last.text.chars().count();
                    }
                    let mut parts = Vec::new();
                    parts.push(format!("{} TIR", trace.tir_hops.len()));
                    if trace.decode_tok_s > 0.0 {
                        parts.push(format!("{:.0} tok/s", trace.decode_tok_s));
                    }
                    if trace.cached_prompt_tokens > 0 && trace.prompt_tokens > 0 {
                        let hit = (trace.cached_prompt_tokens as f64 / trace.prompt_tokens as f64
                            * 100.0)
                            .min(100.0);
                        parts.push(format!("{hit:.0}% KV hit"));
                    }
                    if !elapsed.is_empty() {
                        parts.push(elapsed);
                    }
                    last.footer = Some(parts.join(" · "));
                }
            }
            StreamEvent::Error { message } => {
                self.live_status = None;
                self.turn_started = None;
                self.active_turn = None;
                self.push_system(format!("⚠ Error: {message}"));
            }
        }
    }

    fn cancel_active_turn(&mut self) {
        if let Some(h) = self.active_turn.take() {
            h.abort();
        }
        if self.live_status.is_some() {
            self.live_status = None;
            self.turn_started = None;
            self.push_system("■ Generation cancelled");
        }
    }
}

fn cycle_thinking(cur: ThinkingLevel) -> ThinkingLevel {
    match cur {
        ThinkingLevel::Off => ThinkingLevel::Low,
        ThinkingLevel::Low => ThinkingLevel::Medium,
        ThinkingLevel::Medium => ThinkingLevel::High,
        ThinkingLevel::High => ThinkingLevel::Max,
        ThinkingLevel::Max => ThinkingLevel::Off,
    }
}

async fn load_session_into_state(
    state: &mut AppState,
    runtime: &Arc<ModestyRuntime>,
    session_id: &str,
) {
    state.session_id = Some(session_id.to_string());
    state.messages.clear();
    state.scroll = 0;
    if let Ok(msgs) = runtime.sessions.get_messages(session_id).await {
        for m in msgs {
            match m.role.as_str() {
                "user" => {
                    state.messages.push(Message {
                        role: Some(Role::User),
                        text: m.content,
                        created_at: None,
                        ..Default::default()
                    });
                }
                "assistant" => {
                    if m.content.trim().is_empty()
                        && m.reasoning_content.as_deref().unwrap_or("").trim().is_empty()
                    {
                        continue;
                    }
                    let revealed_chars = m.content.chars().count();
                    state.messages.push(Message {
                        role: Some(Role::Assistant),
                        text: m.content,
                        thinking: m.reasoning_content,
                        revealed_chars,
                        ..Default::default()
                    });
                }
                _ => {}
            }
        }
    }
}

async fn persist_model_thinking(runtime: &Arc<ModestyRuntime>) {
    let mut cfg = ModestyConfig::load_or_default(Some(&runtime.config.config_file_path()));
    cfg.model = runtime.active_model().await;
    cfg.thinking_level = runtime.active_thinking_level().await;
    let _ = cfg.save_to(&runtime.config.config_file_path());
}

// ---------------------------------------------------------------------------
// Public entry
// ---------------------------------------------------------------------------

pub async fn run_tui(
    runtime: Arc<ModestyRuntime>,
    initial_session_id: Option<String>,
) -> Result<()> {
    let (sid, is_existing) = match initial_session_id {
        Some(id) if !id.is_empty() => (id, true),
        _ => (runtime.create_session().await, false),
    };

    struct TerminalRestoreGuard;
    impl Drop for TerminalRestoreGuard {
        fn drop(&mut self) {
            let _ = disable_raw_mode();
            let mut out = std::io::stdout();
            let _ = execute!(
                out,
                SetTitle("Terminal"),
                DisableMouseCapture,
                LeaveAlternateScreen
            );
        }
    }

    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        SetTitle(format!("Modesty · #{}", short_id(&sid)))
    )?;
    let _restore_guard = TerminalRestoreGuard;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut state = AppState {
        session_id: Some(sid.clone()),
        basalt: Some(runtime.basalt.fetch_status().await),
        auto_approve: runtime.effects.is_auto_approve(),
        active_model: runtime.active_model().await,
        thinking_level: runtime.active_thinking_level().await,
        smooth_reveal: true,
        ..Default::default()
    };
    if is_existing {
        load_session_into_state(&mut state, &runtime, &sid).await;
    }

    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();

    // Spawn keyboard + mouse reader thread.
    let (ui_tx, mut ui_rx) = tokio::sync::mpsc::channel::<CtEvent>(128);
    std::thread::spawn(move || loop {
        if let Ok(ev) = event::read() {
            if matches!(ev, CtEvent::Key(_) | CtEvent::Mouse(_) | CtEvent::Resize(_, _))
                && ui_tx.blocking_send(ev).is_err()
            {
                break;
            }
        }
    });

    let mut basalt_tick = tokio::time::interval(Duration::from_secs(4));
    basalt_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut fast_tick = tokio::time::interval(Duration::from_millis(16));
    fast_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut idle_tick = tokio::time::interval(Duration::from_millis(45));
    idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut last_title_sid: Option<String> = state.session_id.clone();

    let result = loop {
        if state.session_id != last_title_sid {
            let title = match state.session_id.as_deref() {
                Some(id) => format!("Modesty · #{}", short_id(id)),
                None => "Modesty".to_string(),
            };
            let _ = execute!(terminal.backend_mut(), SetTitle(title));
            last_title_sid = state.session_id.clone();
        }
        if let Err(e) = terminal.draw(|f| render(f, &mut state)) {
            break Err(anyhow::anyhow!(e));
        }

        let fast_active = state.needs_fast_tick();
        let welcome_breathe = state.motion_enabled && state.messages.is_empty() && !fast_active;

        tokio::select! {
            Some(ct_ev) = ui_rx.recv() => {
                match ct_ev {
                    CtEvent::Key(key) => {
                        handle_key(&mut state, key, &runtime, &ev_tx).await;
                        if state.should_quit {
                            break Ok(());
                        }
                    }
                    CtEvent::Mouse(m) => {
                        match m.kind {
                            MouseEventKind::ScrollUp => {
                                state.scroll = state.scroll.saturating_add(3).min(state.max_scroll);
                            }
                            MouseEventKind::ScrollDown => {
                                state.scroll = state.scroll.saturating_sub(3);
                            }
                            _ => {}
                        }
                    }
                    CtEvent::Resize(_, _) => {}
                    _ => {}
                }
            }
            Some(ev) = ev_rx.recv() => {
                state.apply_event(&ev);
                // Batch-drain bursty 350+ tok/s stream events before redrawing
                for _ in 0..64 {
                    match ev_rx.try_recv() {
                        Ok(more) => state.apply_event(&more),
                        Err(_) => break,
                    }
                }
            }
            _ = fast_tick.tick(), if fast_active => {
                state.advance_animation();
            }
            _ = idle_tick.tick(), if welcome_breathe => {
                state.frame_tick = state.frame_tick.wrapping_add(1);
            }
            _ = basalt_tick.tick() => {
                state.basalt = Some(runtime.basalt.fetch_status().await);
            }
        }
    };

    state.cancel_active_turn();
    let _ = disable_raw_mode();
    let _ = execute!(
        terminal.backend_mut(),
        DisableMouseCapture,
        LeaveAlternateScreen
    );
    let _ = terminal.show_cursor();

    result
}

// ---------------------------------------------------------------------------
// Input & Command Handling
// ---------------------------------------------------------------------------

async fn handle_key(
    state: &mut AppState,
    key: KeyEvent,
    runtime: &Arc<ModestyRuntime>,
    ev_tx: &tokio::sync::mpsc::UnboundedSender<StreamEvent>,
) {
    // 1. Approval modal takes top priority.
    if state.pending.is_some() {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                if let Some(p) = state.pending.take() {
                    state.push_system(format!("✓ Approved {} — continuing…", short_id(&p.id)));
                    state.live_status = Some("executing".to_string());
                    state.turn_started = Some(Instant::now());
                    let rt = runtime.clone();
                    let tx = ev_tx.clone();
                    state.active_turn = Some(tokio::spawn(async move {
                        if let Err(e) = rt.decide_and_continue(&p.id, true, tx.clone()).await {
                            let _ = tx.send(StreamEvent::Error {
                                message: e.to_string(),
                            });
                        }
                    }));
                }
            }
            KeyCode::Char('a') | KeyCode::Char('A') => {
                runtime.effects.set_auto_approve(true);
                state.auto_approve = true;
                if let Some(p) = state.pending.take() {
                    state.push_system(format!(
                        "⚡ Approved {} + Auto-Exec ON — continuing…",
                        short_id(&p.id)
                    ));
                    state.live_status = Some("executing".to_string());
                    state.turn_started = Some(Instant::now());
                    let rt = runtime.clone();
                    let tx = ev_tx.clone();
                    state.active_turn = Some(tokio::spawn(async move {
                        if let Err(e) = rt.decide_and_continue(&p.id, true, tx.clone()).await {
                            let _ = tx.send(StreamEvent::Error {
                                message: e.to_string(),
                            });
                        }
                    }));
                }
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                if let Some(p) = state.pending.take() {
                    state.push_system(format!("✗ Denied {} — notifying model…", short_id(&p.id)));
                    state.live_status = Some("continuing".to_string());
                    state.turn_started = Some(Instant::now());
                    let rt = runtime.clone();
                    let tx = ev_tx.clone();
                    state.active_turn = Some(tokio::spawn(async move {
                        if let Err(e) = rt.decide_and_continue(&p.id, false, tx.clone()).await {
                            let _ = tx.send(StreamEvent::Error {
                                message: e.to_string(),
                            });
                        }
                    }));
                }
            }
            _ => {}
        }
        return;
    }

    // 2. Interactive picker modals (Model Picker / Session Switcher).
    if let Some(mut modal) = state.modal.take() {
        match key.code {
            KeyCode::Esc => return,
            KeyCode::Up | KeyCode::Char('k') => {
                match &mut modal {
                    ActiveModal::ModelPicker { selected, .. }
                    | ActiveModal::SessionPicker { selected, .. } => {
                        *selected = selected.saturating_sub(1);
                    }
                }
                state.modal = Some(modal);
                return;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                match &mut modal {
                    ActiveModal::ModelPicker { models, selected } => {
                        if *selected + 1 < models.len() {
                            *selected += 1;
                        }
                    }
                    ActiveModal::SessionPicker { sessions, selected } => {
                        if *selected + 1 < sessions.len() {
                            *selected += 1;
                        }
                    }
                }
                state.modal = Some(modal);
                return;
            }
            KeyCode::Enter => {
                match modal {
                    ActiveModal::ModelPicker { models, selected } => {
                        if let Some(m) = models.get(selected) {
                            runtime.set_model(&m.id).await;
                            state.active_model = m.id.clone();
                            persist_model_thinking(runtime).await;
                            state.push_system(format!("✦ Switched model to {}", m.id));
                        }
                    }
                    ActiveModal::SessionPicker { sessions, selected } => {
                        if let Some(s) = sessions.get(selected) {
                            load_session_into_state(state, runtime, &s.id).await;
                            state.push_system(format!(
                                "── Loaded session {} ({}) ──",
                                short_id(&s.id),
                                s.title
                            ));
                        }
                    }
                }
                return;
            }
            _ => {
                state.modal = Some(modal);
                return;
            }
        }
    }

    // 3. Global Ctrl shortcuts.
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('c') => {
                if state.is_streaming() {
                    state.cancel_active_turn();
                } else {
                    state.should_quit = true;
                }
                return;
            }
            KeyCode::Char('q') => {
                state.should_quit = true;
                return;
            }
            KeyCode::Char('m') => {
                open_model_picker(state, runtime).await;
                return;
            }
            KeyCode::Char('t') => {
                let next = cycle_thinking(state.thinking_level);
                runtime.set_thinking_level(next).await;
                state.thinking_level = next;
                persist_model_thinking(runtime).await;
                state.push_system(format!("◈ Thinking level → {}", next));
                return;
            }
            KeyCode::Char('s') => {
                open_session_picker(state, runtime).await;
                return;
            }
            KeyCode::Char('b') => {
                state.sidebar_visible = !state.sidebar_visible;
                return;
            }
            KeyCode::Char('n') => {
                let id = runtime.create_session().await;
                state.session_id = Some(id.clone());
                state.messages.clear();
                state.scroll = 0;
                state.push_system(format!("── New session {} ──", short_id(&id)));
                return;
            }
            KeyCode::Char('a') => {
                let next = !runtime.effects.is_auto_approve();
                runtime.effects.set_auto_approve(next);
                state.auto_approve = next;
                state.push_system(format!(
                    "⚡ Auto-approval {}",
                    if next {
                        "ON (hard-deny safety rules still enforced)"
                    } else {
                        "OFF"
                    }
                ));
                return;
            }
            KeyCode::Char('u') => {
                state.scroll = state.scroll.saturating_add(10).min(state.max_scroll);
                return;
            }
            KeyCode::Char('d') => {
                state.scroll = state.scroll.saturating_sub(10);
                return;
            }
            KeyCode::Char('w') => {
                state.delete_word_back();
                return;
            }
            KeyCode::Char('l') => {
                state.messages.clear();
                state.scroll = 0;
                return;
            }
            KeyCode::Char('e') => {
                state.cursor = state.input.chars().count();
                return;
            }
            KeyCode::Char('j') => {
                state.insert_char('\n');
                return;
            }
            _ => {}
        }
    }

    // 4. Standard keys & editing.
    match key.code {
        KeyCode::Esc => {
            if state.is_streaming() {
                state.cancel_active_turn();
            } else if !state.input.is_empty() {
                state.clear_input();
            }
        }
        KeyCode::Enter
            if key.modifiers.contains(KeyModifiers::SHIFT)
                || key.modifiers.contains(KeyModifiers::ALT) =>
        {
            state.insert_char('\n');
        }
        KeyCode::Enter => {
            let input = state.input.trim().to_string();
            if input.is_empty() {
                return;
            }
            if state.history.last().is_none_or(|last| last != &input) {
                state.history.push(input.clone());
                if state.history.len() > 100 {
                    state.history.remove(0);
                }
            }
            state.clear_input();
            state.scroll = 0;
            if input.starts_with('/') {
                handle_command(state, &input, runtime).await;
            } else {
                if state.is_streaming() {
                    state.live_status = Some("busy — press Esc to cancel active turn".to_string());
                    state.input = input;
                    state.cursor = state.input.chars().count();
                    return;
                }
                state.push_user(&input);
                state.send_pulse_at = Some(Instant::now());
                state.live_status = Some("connecting".to_string());
                state.turn_started = Some(Instant::now());
                let sid = match state.session_id.clone() {
                    Some(id) => id,
                    None => {
                        let id = runtime.create_session().await;
                        state.session_id = Some(id.clone());
                        id
                    }
                };
                let rt = runtime.clone();
                let tx = ev_tx.clone();
                state.active_turn = Some(tokio::spawn(async move {
                    if let Err(e) = rt.run_turn(&sid, &input, tx.clone()).await {
                        let _ = tx.send(StreamEvent::Error {
                            message: e.to_string(),
                        });
                    }
                }));
            }
        }
        KeyCode::Backspace => state.backspace(),
        KeyCode::Delete => state.delete_char(),
        KeyCode::Left => {
            state.cursor = state.cursor.saturating_sub(1);
        }
        KeyCode::Right => {
            let max = state.input.chars().count();
            if state.cursor < max {
                state.cursor += 1;
            }
        }
        KeyCode::Tab => {
            // If typing a slash command prefix, auto-complete it; otherwise toggle thinking trace!
            if state.input.starts_with('/') && !state.input.contains(' ') {
                let prefix = state.input.to_ascii_lowercase();
                if let Some((cmd, _)) = SLASH_COMMANDS.iter().find(|(c, _)| c.starts_with(&prefix))
                {
                    state.set_input((*cmd).to_string());
                    return;
                }
            }
            state.thinking_visible = !state.thinking_visible;
        }
        KeyCode::Up if key.modifiers.contains(KeyModifiers::ALT) => {
            if !state.history.is_empty() {
                let next_idx = match state.history_idx {
                    None => state.history.len().saturating_sub(1),
                    Some(i) => i.saturating_sub(1),
                };
                state.history_idx = Some(next_idx);
                let prev = state.history[next_idx].clone();
                state.set_input(prev);
            }
        }
        KeyCode::Down if key.modifiers.contains(KeyModifiers::ALT) => {
            if let Some(i) = state.history_idx {
                if i + 1 < state.history.len() {
                    state.history_idx = Some(i + 1);
                    let next = state.history[i + 1].clone();
                    state.set_input(next);
                } else {
                    state.clear_input();
                }
            }
        }
        KeyCode::Up => {
            if (state.input.is_empty() || state.history_idx.is_some())
                && !state.history.is_empty()
                && state.scroll == 0
            {
                let next_idx = match state.history_idx {
                    None => state.history.len() - 1,
                    Some(i) => i.saturating_sub(1),
                };
                state.history_idx = Some(next_idx);
                let prev = state.history[next_idx].clone();
                state.set_input(prev);
            } else {
                state.scroll = state.scroll.saturating_add(1).min(state.max_scroll);
            }
        }
        KeyCode::Down => {
            if let Some(i) = state.history_idx {
                if i + 1 < state.history.len() {
                    state.history_idx = Some(i + 1);
                    let next = state.history[i + 1].clone();
                    state.set_input(next);
                } else {
                    state.clear_input();
                }
            } else {
                state.scroll = state.scroll.saturating_sub(1);
            }
        }
        KeyCode::PageUp => {
            state.scroll = state.scroll.saturating_add(10).min(state.max_scroll);
        }
        KeyCode::PageDown => {
            state.scroll = state.scroll.saturating_sub(10);
        }
        KeyCode::Home => {
            if !state.input.is_empty() {
                state.cursor = 0;
            } else {
                state.scroll = state.max_scroll;
            }
        }
        KeyCode::End => {
            if !state.input.is_empty() {
                state.cursor = state.input.chars().count();
            } else {
                state.scroll = 0;
            }
        }
        KeyCode::Char(c) => state.insert_char(c),
        _ => {}
    }
}

async fn open_model_picker(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    let models = runtime.list_models().await;
    let selected = models
        .iter()
        .position(|m| m.id == state.active_model)
        .unwrap_or(0);
    state.modal = Some(ActiveModal::ModelPicker { models, selected });
}

async fn open_session_picker(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    let sessions = runtime.sessions.list_sessions().await.unwrap_or_default();
    if sessions.is_empty() {
        state.push_system("No saved sessions yet.");
        return;
    }
    let selected = state
        .session_id
        .as_deref()
        .and_then(|cur| sessions.iter().position(|s| s.id == cur))
        .unwrap_or(0);
    state.modal = Some(ActiveModal::SessionPicker { sessions, selected });
}

async fn handle_command(state: &mut AppState, cmd: &str, runtime: &Arc<ModestyRuntime>) {
    let parts: Vec<&str> = cmd.splitn(2, ' ').collect();
    let head = parts[0].to_lowercase();
    match head.as_str() {
        "/quit" | "/exit" => state.should_quit = true,
        "/clear" => {
            state.messages.clear();
            state.scroll = 0;
        }
        "/new" => {
            let id = runtime.create_session().await;
            state.session_id = Some(id.clone());
            state.messages.clear();
            state.scroll = 0;
            state.push_system(format!("── New session {} ──", short_id(&id)));
        }
        "/sessions" => open_session_picker(state, runtime).await,
        "/model" => {
            if let Some(arg) = parts.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                runtime.set_model(arg).await;
                state.active_model = arg.to_string();
                persist_model_thinking(runtime).await;
                state.push_system(format!("✦ Switched model to {}", arg));
            } else {
                open_model_picker(state, runtime).await;
            }
        }
        "/think" => {
            if let Some(arg) = parts.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                if let Some(lvl) = ThinkingLevel::parse_str(arg) {
                    runtime.set_thinking_level(lvl).await;
                    state.thinking_level = lvl;
                    persist_model_thinking(runtime).await;
                    state.push_system(format!("◈ Thinking level → {}", lvl));
                } else {
                    state.push_system("Usage: /think <off|low|medium|high|max>");
                }
            } else {
                let next = cycle_thinking(state.thinking_level);
                runtime.set_thinking_level(next).await;
                state.thinking_level = next;
                persist_model_thinking(runtime).await;
                state.push_system(format!("◈ Thinking level → {}", next));
            }
        }
        "/theme" => {
            let next = match parts.get(1).and_then(|s| TuiTheme::parse(s)) {
                Some(t) => t,
                None => state.theme.next(),
            };
            state.theme = next;
            state.push_system(format!("◐ Theme switched to {}", next.as_str()));
        }
        "/rsi" => match runtime.rsi.scorecard(500) {
            Ok(card) => state.push_system(RsiStore::format_scorecard(&card)),
            Err(e) => state.push_system(format!("/rsi error: {e}")),
        },
        "/good" | "/bad" => {
            if let Some(sid) = state.session_id.clone() {
                let fb = if head == "/good" { "good" } else { "bad" };
                match runtime.rsi.set_latest_feedback(&sid, fb) {
                    Ok(Some(tid)) => {
                        state.push_system(format!("✓ Feedback '{fb}' recorded ({})", short_id(&tid)))
                    }
                    Ok(None) => state.push_system("No recent turn in this session to label"),
                    Err(e) => state.push_system(format!("{head} failed: {e}")),
                }
            } else {
                state.push_system("No active session");
            }
        }
        "/audit" => match runtime.effects.audit_recent(10) {
            Ok(records) => {
                let mut text = String::from("── Audit (last 10) ──");
                for r in records {
                    text.push_str(&format!(
                        "\n• [{}] {} ({}) {}",
                        r.decision,
                        r.kind,
                        if r.ok { "ok" } else { "err" },
                        r.summary
                    ));
                }
                state.push_system(text);
            }
            Err(e) => state.push_system(format!("/audit error: {e}")),
        },
        "/plugins" => {
            let tools = runtime.plugins.lock().await.list_tools();
            if tools.is_empty() {
                state.push_system("No active MCP tools");
            } else {
                let mut text = String::from("── Active MCP tools ──");
                for t in tools {
                    text.push_str(&format!("\n• {} — {}", t.qualified_name, t.description));
                }
                state.push_system(text);
            }
        }
        "/motion" | "/fx" => {
            state.motion_enabled = !state.motion_enabled;
            if !state.motion_enabled {
                for m in &mut state.messages {
                    if m.role == Some(Role::Assistant) {
                        m.revealed_chars = m.text.chars().count();
                    }
                }
            }
            state.push_system(format!(
                "Motion & liquid-ink flow {}",
                if state.motion_enabled { "ON" } else { "OFF" }
            ));
        }
        "/thinking" => {
            state.thinking_visible = !state.thinking_visible;
            state.push_system(format!(
                "Trace (thinking & effects) {}",
                if state.thinking_visible { "expanded" } else { "collapsed" }
            ));
        }
        "/auto" | "/yolo" => {
            let next = match parts.get(1).map(|s| s.trim().to_lowercase()).as_deref() {
                Some("on") | Some("true") | Some("1") => true,
                Some("off") | Some("false") | Some("0") => false,
                _ => !runtime.effects.is_auto_approve(),
            };
            runtime.effects.set_auto_approve(next);
            state.auto_approve = next;
            state.push_system(format!(
                "⚡ Auto-approval {} (hard-deny safety rules always active)",
                if next { "ON" } else { "OFF" }
            ));
        }
        "/help" => {
            let mut text = String::from(
                "── Shortcuts ──\n\
                 • Ctrl+M model picker · Ctrl+T cycle thinking · Ctrl+S sessions\n\
                 • Ctrl+B toggle sidebar · Ctrl+A auto-approve · Ctrl+N new chat\n\
                 • Tab expand/collapse trace & effects (or autocomplete /) · Esc cancel\n\
                 • Shift+Enter / Ctrl+J newline · Alt+↑/↓ input history · PgUp/PgDn scroll\n\
                 \n── Commands ──",
            );
            for (c, desc) in SLASH_COMMANDS {
                text.push_str(&format!("\n• {:<10} {}", c, desc));
            }
            state.push_system(text);
        }
        _ => state.push_system(format!("Unknown command: {head} (try /help)")),
    }
}

fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

// ---------------------------------------------------------------------------
// Terminal Markdown Renderer
// ---------------------------------------------------------------------------

fn render_inline_md(s: &str, pal: Palette) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;

    let flush = |cur: &mut String, spans: &mut Vec<Span<'static>>| {
        if !cur.is_empty() {
            spans.push(Span::styled(
                std::mem::take(cur),
                Style::default().fg(pal.text),
            ));
        }
    };

    while i < chars.len() {
        // Inline `code`
        if chars[i] == '`' {
            if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == '`') {
                flush(&mut cur, &mut spans);
                let inner: String = chars[i + 1..i + 1 + rel_end].iter().collect();
                spans.push(Span::styled(
                    format!(" {inner} "),
                    Style::default().fg(pal.code_fg).bg(pal.code_bg),
                ));
                i += rel_end + 2;
                continue;
            }
        }
        // **bold**
        if i + 1 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' {
            let rest = &chars[i + 2..];
            if let Some(pos) = rest.windows(2).position(|w| w == ['*', '*']) {
                flush(&mut cur, &mut spans);
                let inner: String = rest[..pos].iter().collect();
                spans.push(Span::styled(
                    inner,
                    Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
                ));
                i += pos + 4;
                continue;
            }
        }
        cur.push(chars[i]);
        i += 1;
    }
    flush(&mut cur, &mut spans);
    spans
}

fn push_markdown_lines(
    lines: &mut Vec<Line<'static>>,
    first_prefix: Span<'static>,
    cont_indent: &'static str,
    text: &str,
    pal: Palette,
) {
    let normalized = text.replace("\r\n", "\n");
    let mut in_code = false;
    let mut is_first = true;

    for raw_line in normalized.split('\n') {
        let trimmed = raw_line.trim();
        if let Some(fence_lang) = trimmed.strip_prefix("```") {
            if !in_code {
                in_code = true;
                let lang = fence_lang.trim();
                let header = if lang.is_empty() {
                    "┌─ code".to_string()
                } else {
                    format!("┌─ {lang}")
                };
                if is_first {
                    lines.push(Line::from(vec![
                        first_prefix.clone(),
                        Span::styled(header, Style::default().fg(pal.dim)),
                    ]));
                    is_first = false;
                } else {
                    lines.push(Line::from(vec![
                        Span::raw(cont_indent),
                        Span::styled(header, Style::default().fg(pal.dim)),
                    ]));
                }
            } else {
                in_code = false;
                lines.push(Line::from(vec![
                    Span::raw(cont_indent),
                    Span::styled("└─", Style::default().fg(pal.dim)),
                ]));
            }
            continue;
        }

        if in_code {
            lines.push(Line::from(vec![
                Span::raw(cont_indent),
                Span::styled("│ ", Style::default().fg(pal.dim)),
                Span::styled(
                    raw_line.to_string(),
                    Style::default().fg(pal.code_fg).bg(pal.code_bg),
                ),
            ]));
            is_first = false;
            continue;
        }

        if raw_line.is_empty() {
            if is_first {
                lines.push(Line::from(vec![first_prefix.clone()]));
                is_first = false;
            } else {
                lines.push(Line::from(""));
            }
            continue;
        }

        let prefix = if is_first {
            is_first = false;
            first_prefix.clone()
        } else {
            Span::raw(cont_indent)
        };

        // Headings (sleek accent → secondary neon gradient)
        if let Some(h) = trimmed
            .strip_prefix("### ")
            .or_else(|| trimmed.strip_prefix("## "))
            .or_else(|| trimmed.strip_prefix("# "))
        {
            let mut spans = vec![prefix];
            let chars: Vec<char> = h.chars().collect();
            let denom = chars.len().saturating_sub(1).max(1) as f32;
            for (i, ch) in chars.into_iter().enumerate() {
                let fg = lerp_rgb(pal.accent, pal.secondary, (i as f32) / denom);
                spans.push(Span::styled(
                    ch.to_string(),
                    Style::default().fg(fg).add_modifier(Modifier::BOLD),
                ));
            }
            lines.push(Line::from(spans));
            continue;
        }

        // Blockquotes
        if let Some(q) = trimmed.strip_prefix("> ") {
            let mut spans = vec![
                prefix,
                Span::styled("▎ ", Style::default().fg(pal.accent)),
            ];
            spans.push(Span::styled(
                q.to_string(),
                Style::default()
                    .fg(pal.muted)
                    .add_modifier(Modifier::ITALIC),
            ));
            lines.push(Line::from(spans));
            continue;
        }

        // Horizontal rules
        if trimmed == "---" || trimmed == "***" {
            lines.push(Line::from(vec![
                prefix,
                Span::styled("────────────────────────", Style::default().fg(pal.border)),
            ]));
            continue;
        }

        let mut spans = vec![prefix];
        spans.extend(render_inline_md(raw_line, pal));
        lines.push(Line::from(spans));
    }
}

fn push_multiline<'a>(
    lines: &mut Vec<Line<'a>>,
    prefix: Span<'a>,
    continuation_indent: &'a str,
    text: &str,
    style: Style,
) {
    let normalized = text.replace("\r\n", "\n");
    let mut parts = normalized.split('\n');
    if let Some(first) = parts.next() {
        lines.push(Line::from(vec![
            prefix,
            Span::styled(first.to_string(), style),
        ]));
    }
    for rest in parts {
        if rest.is_empty() {
            lines.push(Line::from(""));
        } else {
            lines.push(Line::from(vec![
                Span::raw(continuation_indent),
                Span::styled(rest.to_string(), style),
            ]));
        }
    }
}

const MAX_EFFECT_PREVIEW_LINES: usize = 8;
const MAX_EFFECT_LINE_CHARS: usize = 160;

fn summarize_effect_tools(effects: &[EffectEntry]) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for e in effects {
        if let Some((_, n)) = counts.iter_mut().find(|(name, _)| *name == e.tool.as_str()) {
            *n += 1;
        } else {
            counts.push((e.tool.as_str(), 1));
        }
    }
    counts
        .into_iter()
        .map(|(name, n)| {
            if n > 1 {
                format!("{name} ×{n}")
            } else {
                name.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn sanitize_effect_line(raw: &str) -> String {
    let cleaned = raw.replace('\r', "").replace('\t', "  ");
    let mut chars = cleaned.chars();
    let preview: String = chars.by_ref().take(MAX_EFFECT_LINE_CHARS).collect();
    if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}

fn push_effect_lines(
    lines: &mut Vec<Line<'static>>,
    effects: &[EffectEntry],
    expanded: bool,
    pal: Palette,
) {
    if effects.is_empty() {
        return;
    }

    if !expanded {
        let failed = effects.iter().filter(|e| !e.ok).count();
        let style = if failed > 0 {
            Style::default().fg(pal.err)
        } else {
            Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC)
        };
        let label = if effects.len() == 1 {
            let e = &effects[0];
            let line_count = e.output.lines().count();
            let size = match line_count {
                0 => "empty".to_string(),
                1 => "1 line".to_string(),
                n => format!("{n} lines"),
            };
            format!(
                "  ▸ Effect: {} [{}] ({size} · Tab to expand)",
                e.tool, e.status
            )
        } else {
            let summary = summarize_effect_tools(effects);
            if failed > 0 {
                format!(
                    "  ▸ Effects ({}, {failed} failed): {summary} · Tab to expand",
                    effects.len()
                )
            } else {
                format!(
                    "  ▸ Effects ({}): {summary} · Tab to expand",
                    effects.len()
                )
            }
        };
        lines.push(Line::from(vec![Span::styled(label, style)]));
        return;
    }

    for e in effects {
        let header_style = if e.ok {
            Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC)
        } else {
            Style::default().fg(pal.err)
        };
        let body_style = if e.ok {
            Style::default().fg(pal.muted)
        } else {
            Style::default().fg(pal.err)
        };
        let raw_lines: Vec<&str> = e.output.lines().collect();
        let size = match raw_lines.len() {
            0 => "empty".to_string(),
            1 => "1 line".to_string(),
            n => format!("{n} lines"),
        };
        lines.push(Line::from(vec![Span::styled(
            format!(
                "  ▾ Effect: {} [{}] ({size} · Tab to collapse)",
                e.tool, e.status
            ),
            header_style,
        )]));
        for raw in raw_lines.iter().take(MAX_EFFECT_PREVIEW_LINES) {
            lines.push(Line::from(vec![
                Span::styled("  │ ", Style::default().fg(pal.border)),
                Span::styled(sanitize_effect_line(raw), body_style),
            ]));
        }
        if raw_lines.len() > MAX_EFFECT_PREVIEW_LINES {
            let more = raw_lines.len() - MAX_EFFECT_PREVIEW_LINES;
            lines.push(Line::from(vec![
                Span::styled("  │ ", Style::default().fg(pal.border)),
                Span::styled(
                    format!("… (+{more} more lines)"),
                    Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
                ),
            ]));
        }
    }
}

fn slice_prefix_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => &s[..byte_idx],
        None => s,
    }
}

fn gradient_spans(text: &str, a: Color, b: Color, c: Color, style: Style) -> Vec<Span<'static>> {
    let chars: Vec<char> = text.chars().collect();
    let denom = chars.len().saturating_sub(1).max(1) as f32;
    chars
        .into_iter()
        .enumerate()
        .map(|(i, ch)| {
            let t = (i as f32) / denom;
            let fg = if t < 0.5 {
                lerp_rgb(a, b, t * 2.0)
            } else {
                lerp_rgb(b, c, (t - 0.5) * 2.0)
            };
            Span::styled(ch.to_string(), style.fg(fg))
        })
        .collect()
}

fn push_user_laser_lines(
    lines: &mut Vec<Line<'static>>,
    text: &str,
    pal: Palette,
    sweep_progress: Option<f32>,
) {
    let normalized = text.replace("\r\n", "\n");
    let Some(p) = sweep_progress else {
        push_multiline(
            lines,
            Span::styled("▎ ", Style::default().fg(pal.user_tag)),
            "  ",
            &normalized,
            Style::default().fg(pal.text),
        );
        return;
    };

    let spark = brighten_rgb(pal.accent, 0.65);
    let fade = (1.0 - p).powf(0.85);
    for (row_idx, raw_line) in normalized.split('\n').enumerate() {
        let mut spans: Vec<Span<'static>> = Vec::new();
        if row_idx == 0 {
            let bar_fg = lerp_rgb(pal.user_tag, pal.secondary, fade * 0.6);
            spans.push(Span::styled("▎ ", Style::default().fg(bar_fg)));
        } else {
            spans.push(Span::raw("  "));
        }
        let chars: Vec<char> = raw_line.chars().collect();
        let line_len = chars.len().max(1) as f32;
        let head = p * (line_len + 10.0) - 2.0;
        for (i, ch) in chars.into_iter().enumerate() {
            let behind = head - (i as f32);
            let fg = if (-2.0..=12.0).contains(&behind) {
                let g = if behind < 0.0 {
                    (1.0 + behind / 2.0).max(0.0)
                } else {
                    (1.0 - behind / 12.0).powf(1.4)
                } * fade;
                let prism = if behind < 3.0 {
                    spark
                } else if behind < 7.5 {
                    pal.accent
                } else {
                    pal.secondary
                };
                lerp_rgb(pal.text, prism, g)
            } else {
                pal.text
            };
            spans.push(Span::styled(ch.to_string(), Style::default().fg(fg)));
        }
        lines.push(Line::from(spans));
    }
}

fn thought_whisper_line(thinking: &str, pal: Palette, anim_secs: f32) -> Line<'static> {
    let orb_idx = ((anim_secs * 5.0) as usize) % ORB_FRAMES.len();
    let orb = ORB_FRAMES[orb_idx];
    let phase = ((anim_secs * 3.2).sin() + 1.0) * 0.5;
    let orb_color = lerp_rgb(pal.tir, pal.accent, phase);

    let snippet_raw = thinking
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or(thinking)
        .trim()
        .replace('\t', " ");
    let chars: Vec<char> = snippet_raw.chars().collect();
    let max_len = 64usize;
    let slice: &[char] = if chars.len() > max_len {
        &chars[chars.len() - max_len..]
    } else {
        &chars[..]
    };

    let mut spans = vec![
        Span::styled(format!("  {orb} "), Style::default().fg(orb_color)),
    ];
    if chars.len() > max_len {
        spans.push(Span::styled(
            "…",
            Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
        ));
    }
    let n = slice.len().max(1);
    let fade_in = n.min(14);
    for (i, ch) in slice.iter().enumerate() {
        let t = (i as f32) / (n.saturating_sub(1).max(1) as f32);
        let grad = lerp_rgb(pal.tir, pal.accent, t * 0.55);
        let base = lerp_rgb(pal.muted, grad, 0.35);
        let fg = if i < fade_in {
            lerp_rgb(pal.border, base, (i + 1) as f32 / (fade_in as f32))
        } else {
            base
        };
        spans.push(Span::styled(
            ch.to_string(),
            Style::default().fg(fg).add_modifier(Modifier::ITALIC),
        ));
    }
    Line::from(spans)
}

fn apply_ink_trail(
    msg_lines: &mut [Line<'static>],
    glow_strength: f32,
    pal: Palette,
    show_cursor: bool,
    anim_secs: f32,
) {
    const TRAIL_LEN: usize = 34;
    let spark = brighten_rgb(pal.accent, 0.72);
    let glow = glow_strength.clamp(0.0, 1.0);

    if glow > 0.015 {
        let mut remaining = TRAIL_LEN;
        let mut dist_from_tip = 0usize;

        for line in msg_lines.iter_mut().rev() {
            if remaining == 0 {
                break;
            }
            let line_chars: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
            if line_chars == 0 {
                continue;
            }
            let take_on_line = remaining.min(line_chars);
            let skip_prefix = line_chars - take_on_line;

            let mut new_spans: Vec<Span<'static>> =
                Vec::with_capacity(line.spans.len() + take_on_line);
            let mut pos = 0usize;
            for span in line.spans.drain(..) {
                let sc = span.content.chars().count();
                if pos + sc <= skip_prefix {
                    new_spans.push(span);
                    pos += sc;
                    continue;
                }
                let base_style = span.style;
                let base_fg = base_style.fg.unwrap_or(pal.text);
                let mut untouched = String::new();
                for ch in span.content.chars() {
                    if pos < skip_prefix {
                        untouched.push(ch);
                    } else {
                        if !untouched.is_empty() {
                            new_spans.push(Span::styled(std::mem::take(&mut untouched), base_style));
                        }
                        let d = dist_from_tip + (line_chars - 1 - pos);
                        let p = (d as f32) / (TRAIL_LEN as f32);
                        let heat = (1.0 - p).clamp(0.0, 1.0).powf(1.42) * glow;
                        // 3-stop Synthwave prism: white-hot → cyan → hot magenta → ultraviolet
                        let prism = if p < 0.16 {
                            lerp_rgb(spark, pal.accent, p / 0.16)
                        } else if p < 0.52 {
                            lerp_rgb(pal.accent, pal.secondary, (p - 0.16) / 0.36)
                        } else {
                            lerp_rgb(pal.secondary, pal.tir, (p - 0.52) / 0.48)
                        };
                        let fg = lerp_rgb(base_fg, prism, heat);
                        new_spans.push(Span::styled(ch.to_string(), base_style.fg(fg)));
                    }
                    pos += 1;
                }
                if !untouched.is_empty() {
                    new_spans.push(Span::styled(untouched, base_style));
                }
            }
            line.spans = new_spans;
            dist_from_tip += take_on_line;
            remaining = remaining.saturating_sub(take_on_line);
        }
    }

    if show_cursor {
        if let Some(last_line) = msg_lines.last_mut() {
            let idx = ((anim_secs * 7.5) as usize) % INK_CURSORS.len();
            let glyph = INK_CURSORS[idx];
            let pulse = ((anim_secs * 5.5).sin() + 1.0) * 0.5;
            let cursor_fg = lerp_rgb(pal.accent, pal.secondary, pulse * 0.65);
            let cursor_fg = lerp_rgb(cursor_fg, spark, 0.35);
            last_line.spans.push(Span::styled(
                glyph,
                Style::default().fg(cursor_fg),
            ));
        }
    }
}

fn build_conversation_lines(state: &AppState) -> Vec<Line<'static>> {
    let pal = state.theme.palette();
    let mut lines: Vec<Line<'static>> = Vec::new();
    let msg_count = state.messages.len();
    let now = Instant::now();
    let anim_secs = state.anim_secs();

    for (idx, m) in state.messages.iter().enumerate() {
        let is_last = idx + 1 == msg_count;
        if idx > 0 {
            lines.push(Line::from(""));
        }
        match m.role {
            Some(Role::User) => {
                let sweep = if state.motion_enabled {
                    m.created_at.and_then(|t| {
                        let ms = now.duration_since(t).as_secs_f32() * 1000.0;
                        if ms < 460.0 {
                            Some(ms / 460.0)
                        } else {
                            None
                        }
                    })
                } else {
                    None
                };
                push_user_laser_lines(&mut lines, &m.text, pal, sweep);
            }
            Some(Role::Assistant) => {
                let total_chars = m.text.chars().count();
                let visible_chars = if is_last && state.motion_enabled && state.smooth_reveal {
                    m.revealed_chars.min(total_chars)
                } else {
                    total_chars
                };
                let visible_text = slice_prefix_chars(&m.text, visible_chars);

                if let Some(t) = &m.thinking {
                    if !t.is_empty() {
                        if state.thinking_visible {
                            lines.push(Line::from(vec![Span::styled(
                                format!("  ▾ Reasoning ({} chars · Tab to collapse)", t.len()),
                                Style::default()
                                    .fg(pal.dim)
                                    .add_modifier(Modifier::ITALIC),
                            )]));
                            push_multiline(
                                &mut lines,
                                Span::styled("  │ ", Style::default().fg(pal.border)),
                                "  │ ",
                                t,
                                Style::default()
                                    .fg(pal.muted)
                                    .add_modifier(Modifier::ITALIC),
                            );
                        } else if is_last
                            && state.is_streaming()
                            && visible_text.is_empty()
                            && state.motion_enabled
                        {
                            lines.push(thought_whisper_line(t, pal, anim_secs));
                        } else {
                            lines.push(Line::from(vec![Span::styled(
                                format!("  ▸ Thought ({} chars · Tab to expand)", t.len()),
                                Style::default()
                                    .fg(pal.dim)
                                    .add_modifier(Modifier::ITALIC),
                            )]));
                        }
                    }
                }
                for t in &m.tir {
                    push_multiline(
                        &mut lines,
                        Span::styled("  ", Style::default().fg(pal.tir)),
                        "  ",
                        t,
                        Style::default().fg(pal.tir),
                    );
                }
                push_effect_lines(&mut lines, &m.effects, state.thinking_visible, pal);
                if !visible_text.is_empty() {
                    let start_idx = lines.len();
                    let mark_pulse = ((anim_secs * 4.5).sin() + 1.0) * 0.5;
                    let (mark, mark_fg) = if is_last && state.is_streaming() && state.motion_enabled {
                        (
                            if mark_pulse > 0.5 { "✦ " } else { "✧ " },
                            lerp_rgb(pal.secondary, pal.accent, mark_pulse),
                        )
                    } else {
                        ("✦ ", pal.asst_tag)
                    };
                    push_markdown_lines(
                        &mut lines,
                        Span::styled(
                            mark,
                            Style::default()
                                .fg(mark_fg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        "  ",
                        visible_text,
                        pal,
                    );
                    if is_last && state.motion_enabled {
                        let still_revealing = visible_chars < total_chars;
                        let streaming_here = state.is_streaming() || still_revealing;
                        let glow = if streaming_here {
                            1.0
                        } else if let Some(t) = m.last_delta_at {
                            let ms = now.duration_since(t).as_secs_f32() * 1000.0;
                            (1.0 - ms / 900.0).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        if glow > 0.015 || streaming_here {
                            apply_ink_trail(
                                &mut lines[start_idx..],
                                glow,
                                pal,
                                streaming_here,
                                anim_secs,
                            );
                        }
                    }
                }
                if let Some(foot) = &m.footer {
                    if visible_chars >= total_chars {
                        lines.push(Line::from(vec![Span::styled(
                            format!("  · {foot}"),
                            Style::default().fg(pal.dim),
                        )]));
                    }
                }
            }
            Some(Role::System) => {
                push_multiline(
                    &mut lines,
                    Span::styled("  · ", Style::default().fg(pal.dim)),
                    "    ",
                    &m.text,
                    Style::default().fg(pal.muted),
                );
            }
            None => {}
        }
    }
    lines
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn render(f: &mut Frame, state: &mut AppState) {
    let area = f.area();
    let input_lines = state.input.split('\n').count().clamp(1, 5) as u16;
    let input_height = (input_lines + 2).min(7);

    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(5),
        Constraint::Length(input_height),
    ])
    .split(area);

    render_top_bar(f, rows[0], state);

    let show_sidebar = state.sidebar_visible && area.width >= 88;
    if show_sidebar {
        let cols = Layout::horizontal([
            Constraint::Min(56),
            Constraint::Length(27),
        ])
        .split(rows[1]);
        render_conversation(f, cols[0], state);
        render_sidebar(f, cols[1], state);
    } else {
        render_conversation(f, rows[1], state);
    }

    render_input(f, rows[2], state);

    // Slash command completion popover right above the reactive hairline
    if state.input.starts_with('/') && !state.input.contains(' ') && state.modal.is_none() {
        render_slash_hints(f, rows[1], state);
    }

    if let Some(modal) = &state.modal {
        render_picker_modal(f, area, modal, state);
    }
    if let Some(p) = &state.pending {
        render_approval_modal(f, area, p, state.theme.palette());
    }
}

fn render_top_bar(f: &mut Frame, area: Rect, state: &AppState) {
    let pal = state.theme.palette();
    let anim = state.anim_secs();
    let gpu_txt = match &state.basalt {
        Some(b) if b.reachable => format!(
            "{:.1}G · {:.0}°C",
            b.vram_used_mib / 1024.0,
            b.temp_c
        ),
        _ => "offline".to_string(),
    };
    let sid = state
        .session_id
        .as_deref()
        .map(short_id)
        .unwrap_or_else(|| "—".to_string());

    let think_color = match state.thinking_level {
        ThinkingLevel::Off => pal.dim,
        ThinkingLevel::Low => pal.ok,
        ThinkingLevel::Medium => pal.tir,
        ThinkingLevel::High => pal.accent,
        ThinkingLevel::Max => pal.secondary,
    };

    let glyph = if state.is_streaming() && state.motion_enabled {
        ORB_FRAMES[((anim * 5.0) as usize) % ORB_FRAMES.len()]
    } else {
        "✧"
    };
    let glyph_color = if state.is_streaming() && state.motion_enabled {
        let phase = ((anim * 3.6).sin() + 1.0) * 0.5;
        lerp_rgb(pal.accent, pal.secondary, phase)
    } else {
        pal.accent
    };

    let mut left_spans = vec![
        Span::raw("  "),
        Span::styled(glyph, Style::default().fg(glyph_color)),
        Span::raw(" "),
    ];
    left_spans.extend(gradient_spans(
        "modesty",
        pal.accent,
        pal.tir,
        pal.secondary,
        Style::default().add_modifier(Modifier::BOLD),
    ));
    left_spans.extend([
        Span::styled("  ·  ", Style::default().fg(pal.border)),
        Span::styled(state.active_model.clone(), Style::default().fg(pal.muted)),
        Span::styled("  ·  ", Style::default().fg(pal.border)),
        Span::styled(
            format!("think:{}", state.thinking_level),
            Style::default().fg(think_color),
        ),
    ]);
    if state.auto_approve {
        left_spans.push(Span::styled("  ·  ", Style::default().fg(pal.border)));
        left_spans.push(Span::styled("auto", Style::default().fg(pal.warn)));
    }
    if state.pending.is_some() {
        left_spans.push(Span::styled("  ·  ", Style::default().fg(pal.border)));
        left_spans.push(Span::styled(
            "approval required",
            Style::default().fg(pal.err).add_modifier(Modifier::BOLD),
        ));
    }

    let right_text = format!("{gpu_txt}  ·  #{sid}  ");
    let left_width: usize = left_spans.iter().map(|s| s.width()).sum();
    let right_width = Span::raw(&right_text).width();
    let total_w = area.width as usize;

    if left_width + right_width + 2 <= total_w {
        let gap = total_w - left_width - right_width;
        left_spans.push(Span::raw(" ".repeat(gap)));
        left_spans.push(Span::styled(right_text, Style::default().fg(pal.dim)));
    }

    f.render_widget(Paragraph::new(Line::from(left_spans)), area);
}

fn wrapped_line_rows(line: &Line<'_>, width: usize) -> usize {
    if width == 0 {
        return 1;
    }
    let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    if text.is_empty() {
        return 1;
    }
    let mut rows = 1usize;
    let mut col = 0usize;
    let mut chars = text.char_indices().peekable();
    while let Some(&(start, first)) = chars.peek() {
        let is_ws = first.is_whitespace();
        let mut end = start + first.len_utf8();
        chars.next();
        while let Some(&(idx, ch)) = chars.peek() {
            if ch.is_whitespace() != is_ws {
                break;
            }
            end = idx + ch.len_utf8();
            chars.next();
        }
        let chunk = &text[start..end];
        let w = Span::raw(chunk).width();
        if w == 0 {
            continue;
        }
        if is_ws {
            if col + w <= width {
                col += w;
            } else {
                col = width;
            }
            continue;
        }
        if col > 0 && col + w > width {
            rows += 1;
            col = 0;
        }
        if w <= width {
            col += w;
        } else {
            rows += (w - 1) / width;
            col = ((w - 1) % width) + 1;
        }
    }
    rows
}

fn render_conversation(f: &mut Frame, area: Rect, state: &mut AppState) {
    let pal = state.theme.palette();
    let pad_x: u16 = if area.width >= 20 { 2 } else { 1 };
    let pad_top: u16 = if area.height >= 8 { 1 } else { 0 };
    let inner = Rect::new(
        area.x.saturating_add(pad_x),
        area.y.saturating_add(pad_top),
        area.width.saturating_sub(pad_x * 2).max(1),
        area.height.saturating_sub(pad_top).max(1),
    );

    if state.messages.is_empty() {
        let anim = state.anim_secs();
        let spark = brighten_rgb(pal.accent, 0.65);
        let breathe = if state.motion_enabled {
            ((anim * 1.9).sin() + 1.0) * 0.5
        } else {
            0.5
        };

        let show_emblem = inner.width >= 40 && inner.height >= 18;
        let mut content: Vec<Line<'static>> = Vec::new();
        if show_emblem {
            content.extend(render_mouse_emblem_lines(breathe));
            content.push(Line::from(""));
        } else {
            content.push(Line::from(vec![
                Span::styled("═╗ ", Style::default().fg(Color::Rgb(204, 168, 92))),
                Span::styled(
                    "♛ ",
                    Style::default()
                        .fg(brighten_rgb(Color::Rgb(255, 210, 90), breathe * 0.24))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "(",
                    Style::default()
                        .fg(brighten_rgb(Color::Rgb(58, 243, 255), breathe * 0.22))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "◉",
                    Style::default()
                        .fg(Color::Rgb(215, 253, 255))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "▾",
                    Style::default()
                        .fg(Color::Rgb(255, 58, 158))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "◉",
                    Style::default()
                        .fg(Color::Rgb(215, 253, 255))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    ")",
                    Style::default()
                        .fg(brighten_rgb(Color::Rgb(58, 243, 255), breathe * 0.22))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" ╔═", Style::default().fg(Color::Rgb(204, 168, 92))),
            ]));
            content.push(Line::from(""));
        }

        // Silky 60fps prismatic cyan → violet → magenta travelling shimmer across wordmark
        let word = "m o d e s t y";
        let chars: Vec<char> = word.chars().collect();
        let n_chars = chars.len().saturating_sub(1).max(1) as f32;
        let wave_pos = if state.motion_enabled {
            (anim * 5.2) % (chars.len() as f32 + 12.0) - 6.0
        } else {
            6.0
        };
        let word_spans: Vec<Span<'static>> = chars
            .into_iter()
            .enumerate()
            .map(|(i, ch)| {
                let u = (i as f32) / n_chars;
                let base_grad = if u < 0.5 {
                    lerp_rgb(pal.accent, pal.tir, u * 2.0)
                } else {
                    lerp_rgb(pal.tir, pal.secondary, (u - 0.5) * 2.0)
                };
                let dist = ((i as f32) - wave_pos).abs();
                let glow = (-((dist * dist) / 7.5)).exp();
                let fg = lerp_rgb(base_grad, spark, glow * 0.8);
                Span::styled(
                    ch.to_string(),
                    Style::default().fg(fg).add_modifier(Modifier::BOLD),
                )
            })
            .collect();

        // Razor-minimalist single-line Synthwave horizon
        let horizon_raw = "───── · ─── ◈ ─── · ─────";
        let h_chars: Vec<char> = horizon_raw.chars().collect();
        let h_mid = (h_chars.len() as f32) * 0.5;
        let h_spans: Vec<Span<'static>> = h_chars
            .into_iter()
            .enumerate()
            .map(|(i, ch)| {
                let norm = ((i as f32 - h_mid).abs() / h_mid).clamp(0.0, 1.0);
                let shimmer = if state.motion_enabled {
                    (((anim * 2.4 - norm * 3.5).sin() + 1.0) * 0.5) * 0.45
                } else {
                    0.2
                };
                let edge_to_center = if norm < 0.35 {
                    lerp_rgb(pal.accent, pal.secondary, norm / 0.35)
                } else {
                    lerp_rgb(pal.secondary, pal.border, (norm - 0.35) / 0.65)
                };
                let fg = lerp_rgb(edge_to_center, spark, shimmer * (1.0 - norm * 0.8));
                Span::styled(ch.to_string(), Style::default().fg(fg))
            })
            .collect();

        content.extend([
            Line::from(word_spans),
            Line::from(h_spans),
            Line::from(""),
            Line::from(Span::styled(
                format!(
                    "{}  ·  think:{}  ·  {}",
                    state.active_model,
                    state.thinking_level,
                    state.theme.as_str()
                ),
                Style::default().fg(pal.dim),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "say anything, or type /",
                Style::default()
                    .fg(pal.muted)
                    .add_modifier(Modifier::ITALIC),
            )),
            Line::from(""),
            Line::from(vec![
                Span::styled("ctrl+m", Style::default().fg(pal.muted)),
                Span::styled(" model  ·  ", Style::default().fg(pal.dim)),
                Span::styled("ctrl+t", Style::default().fg(pal.muted)),
                Span::styled(" think  ·  ", Style::default().fg(pal.dim)),
                Span::styled("ctrl+b", Style::default().fg(pal.muted)),
                Span::styled(" rail  ·  ", Style::default().fg(pal.dim)),
                Span::styled("tab", Style::default().fg(pal.muted)),
                Span::styled(" trace", Style::default().fg(pal.dim)),
            ]),
        ]);

        let top_pad = inner.height.saturating_sub(content.len() as u16) / 2;
        let mut welcome = vec![Line::from(""); top_pad as usize];
        welcome.extend(content);

        let p = Paragraph::new(welcome).alignment(Alignment::Center);
        f.render_widget(p, inner);
        state.max_scroll = 0;
        state.scroll = 0;
        return;
    }

    let lines = build_conversation_lines(state);
    let inner_width = inner.width.max(1) as usize;
    let inner_height = inner.height.max(1) as usize;
    let visual_rows: usize = lines
        .iter()
        .map(|l| wrapped_line_rows(l, inner_width))
        .sum();
    let max_scroll = visual_rows.saturating_sub(inner_height);
    state.max_scroll = max_scroll;
    if state.scroll > max_scroll {
        state.scroll = max_scroll;
    }
    let scroll_y = max_scroll.saturating_sub(state.scroll).min(u16::MAX as usize) as u16;

    let para = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((scroll_y, 0));
    f.render_widget(para, inner);
}

fn bar_meter(pct: u32, width: usize) -> String {
    let clamped = pct.min(100) as usize;
    let filled = (clamped * width + 50) / 100;
    let empty = width.saturating_sub(filled);
    format!("{}{}", "━".repeat(filled), "─".repeat(empty))
}

fn render_sidebar(f: &mut Frame, area: Rect, state: &AppState) {
    let pal = state.theme.palette();
    let block = Block::default()
        .borders(Borders::LEFT)
        .border_style(Style::default().fg(pal.border));
    let raw_inner = block.inner(area);
    f.render_widget(block, area);
    let inner = Rect::new(
        raw_inner.x.saturating_add(1),
        raw_inner.y.saturating_add(1),
        raw_inner.width.saturating_sub(2).max(1),
        raw_inner.height.saturating_sub(1).max(1),
    );

    let (vram_pct, vram_label) = match &state.basalt {
        Some(b) if b.reachable && b.vram_total_mib > 0.0 => {
            let pct = ((b.vram_used_mib / b.vram_total_mib) * 100.0).clamp(0.0, 100.0) as u32;
            (
                pct,
                format!("{:.1}/{:.0}G", b.vram_used_mib / 1024.0, b.vram_total_mib / 1024.0),
            )
        }
        _ => (0, "offline".to_string()),
    };

    let kv_total = if state.kv_total > 0 {
        state.kv_total
    } else {
        state.basalt.as_ref().map(|b| b.ctx).unwrap_or(0)
    };
    let kv_pct = (state.kv_used * 100).checked_div(kv_total).unwrap_or(0) as u32;
    let bar_w = inner.width.clamp(8, 22) as usize;

    let mut items: Vec<ListItem> = vec![
        ListItem::from(Line::from(Span::styled(
            "telemetry",
            Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
        ))),
        ListItem::from(Line::from("")),
        ListItem::from(Line::from(vec![
            Span::styled("vram  ", Style::default().fg(pal.dim)),
            Span::styled(vram_label, Style::default().fg(pal.muted)),
        ])),
        ListItem::from(Line::from(Span::styled(
            bar_meter(vram_pct, bar_w),
            Style::default().fg(pal.accent),
        ))),
        ListItem::from(Line::from(vec![
            Span::styled("kv    ", Style::default().fg(pal.dim)),
            Span::styled(format!("{}% · {}", kv_pct, state.kv_used), Style::default().fg(pal.muted)),
        ])),
        ListItem::from(Line::from(Span::styled(
            bar_meter(kv_pct, bar_w),
            Style::default().fg(pal.tir),
        ))),
        ListItem::from(Line::from(vec![
            Span::styled("flow  ", Style::default().fg(pal.dim)),
            Span::styled(format!("{:.0} t/s", state.last_tok_s), Style::default().fg(pal.ok)),
            Span::styled(
                format!(" · {}rb {}f", state.rollbacks, state.folds),
                Style::default().fg(pal.dim),
            ),
        ])),
        ListItem::from(Line::from("")),
        ListItem::from(Line::from(Span::styled(
            "tir hops",
            Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
        ))),
    ];

    if state.tir_hops.is_empty() {
        items.push(ListItem::from(Line::from(Span::styled(
            "  —",
            Style::default().fg(pal.border),
        ))));
    } else {
        for h in state.tir_hops.iter().rev().take(6) {
            items.push(ListItem::from(Line::from(Span::styled(
                format!("  {h}"),
                Style::default().fg(pal.tir),
            ))));
        }
    }

    items.push(ListItem::from(Line::from("")));
    items.push(ListItem::from(Line::from(Span::styled(
        "keys",
        Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
    ))));
    for (k, d) in [
        ("^m", "model"),
        ("^t", "thinking"),
        ("^s", "sessions"),
        ("^b", "hide rail"),
        ("^a", "auto"),
        ("tab", "trace"),
        ("esc", "stop / clear"),
    ] {
        items.push(ListItem::from(Line::from(vec![
            Span::styled(format!("  {k:<5} "), Style::default().fg(pal.muted)),
            Span::styled(d, Style::default().fg(pal.dim)),
        ])));
    }

    f.render_widget(List::new(items), inner);
}

fn render_reactive_hairline(f: &mut Frame, area: Rect, state: &AppState) {
    let pal = state.theme.palette();
    let spark = brighten_rgb(pal.accent, 0.68);
    let now = Instant::now();
    let anim = state.anim_secs();

    let pad_x: usize = if area.width >= 20 { 2 } else { 1 };
    let usable = (area.width as usize).saturating_sub(pad_x * 2);
    if usable == 0 {
        return;
    }

    let hint = if let Some(st) = &state.live_status {
        let orb = ORB_FRAMES[((anim * 5.0) as usize) % ORB_FRAMES.len()];
        let elapsed = state
            .turn_started
            .map(|t| format!(" {:.1}s", t.elapsed().as_secs_f64()))
            .unwrap_or_default();
        format!("  {orb} {st}{elapsed} · esc")
    } else if state.scroll > 0 {
        format!("  ↑{} · end", state.scroll)
    } else {
        "  ↵ send · /help".to_string()
    };
    let hint_w = Span::raw(&hint).width();
    let show_hint = usable > hint_w + 10;
    let line_w = if show_hint { usable - hint_w } else { usable };

    let key_ripple = if state.motion_enabled {
        state.last_key_at.and_then(|t| {
            let ms = now.duration_since(t).as_secs_f32() * 1000.0;
            if ms < 420.0 {
                let p = ms / 420.0;
                let fade = (1.0 - p).powf(1.35);
                let center = (state.last_key_col + 2) as f32;
                let radius = 3.0 + p * 10.5;
                Some((center, radius, fade))
            } else {
                None
            }
        })
    } else {
        None
    };

    let send_comet = if state.motion_enabled {
        state.send_pulse_at.and_then(|t| {
            let ms = now.duration_since(t).as_secs_f32() * 1000.0;
            if ms < 480.0 {
                let p = ms / 480.0;
                let head = p * (line_w as f32 + 16.0) - 4.0;
                let fade = (1.0 - p).powf(0.75);
                Some((head, fade))
            } else {
                None
            }
        })
    } else {
        None
    };

    let done_breath = if state.motion_enabled {
        state.done_flash_at.and_then(|t| {
            let ms = now.duration_since(t).as_secs_f32() * 1000.0;
            if ms < 640.0 {
                Some((1.0 - ms / 640.0).powf(1.4))
            } else {
                None
            }
        })
    } else {
        None
    };

    let streaming_wave = state.is_streaming() && state.motion_enabled;
    let is_thinking_phase = state
        .live_status
        .as_deref()
        .is_some_and(|s| s.contains("think") || s.contains("⚡") || s.contains("connect"));
    let (wave_a, wave_b) = if is_thinking_phase {
        (pal.tir, pal.accent)
    } else {
        (pal.accent, pal.secondary)
    };

    let mut spans: Vec<Span<'static>> = Vec::with_capacity(line_w + 4);
    spans.push(Span::raw(" ".repeat(pad_x)));

    let denom = line_w.saturating_sub(1).max(1) as f32;
    let c1 = ((anim * 1.85).sin() * 0.5 + 0.5) * (line_w as f32);
    let c2 = ((anim * 1.25 + 2.4).cos() * 0.5 + 0.5) * (line_w as f32);
    let sigma = (line_w as f32 * 0.20).max(6.0);

    for x in 0..line_w {
        let xf = x as f32;
        let u = xf / denom;
        // Whisper-quiet idle Synthwave horizon tint along the dark hairline
        let ambient = lerp_rgb(pal.accent, pal.secondary, u);
        let mut fg = lerp_rgb(pal.border, ambient, 0.14);

        if streaming_wave {
            let d1 = xf - c1;
            let d2 = xf - c2;
            let w1 = (-((d1 * d1) / (2.0 * sigma * sigma))).exp();
            let w2 = (-((d2 * d2) / (2.0 * sigma * sigma))).exp();
            fg = lerp_rgb(fg, wave_a, w1 * 0.82);
            fg = lerp_rgb(fg, wave_b, w2 * 0.78);
            if w1 * w2 > 0.35 {
                fg = lerp_rgb(fg, spark, (w1 * w2 - 0.35) * 0.9);
            }
        }
        if let Some((center, radius, fade)) = key_ripple {
            let dist = (xf - center).abs();
            if dist < radius * 2.4 {
                let g = (-((dist * dist) / (2.0 * radius * radius))).exp() * fade;
                // Dual-chromatic cyan core + magenta halo ripple
                let target = if dist < 2.2 {
                    spark
                } else if dist < radius * 0.85 {
                    pal.accent
                } else {
                    pal.secondary
                };
                fg = lerp_rgb(fg, target, g * 0.95);
            }
        }
        if let Some((head, fade)) = send_comet {
            let behind = head - xf;
            if (-2.5..=20.0).contains(&behind) {
                let g = if behind < 0.0 {
                    (1.0 + behind / 2.5).max(0.0)
                } else {
                    (1.0 - behind / 20.0).powf(1.45)
                } * fade;
                // Twin-stage neon shockwave: white-hot → cyan → magenta → ultraviolet
                let target = if behind < 2.5 {
                    spark
                } else if behind < 7.5 {
                    pal.accent
                } else if behind < 14.0 {
                    pal.secondary
                } else {
                    pal.tir
                };
                fg = lerp_rgb(fg, target, g);
            }
        }
        if let Some(fade) = done_breath {
            let harmonic = lerp_rgb(pal.ok, pal.accent, u);
            fg = lerp_rgb(fg, harmonic, fade * 0.7);
        }

        spans.push(Span::styled("─", Style::default().fg(fg)));
    }

    if show_hint {
        let hint_fg = if state.is_streaming() {
            lerp_rgb(pal.muted, pal.accent, 0.25)
        } else {
            pal.dim
        };
        spans.push(Span::styled(hint, Style::default().fg(hint_fg)));
    }

    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_input(f: &mut Frame, area: Rect, state: &AppState) {
    if area.height == 0 || area.width < 4 {
        return;
    }
    let pal = state.theme.palette();
    let spark = brighten_rgb(pal.accent, 0.55);

    let hairline_area = Rect::new(area.x, area.y, area.width, 1);
    render_reactive_hairline(f, hairline_area, state);

    if area.height < 2 {
        return;
    }

    let pad_x: u16 = if area.width >= 20 { 2 } else { 1 };
    let prompt_w: u16 = 2; // "› "
    let text_area = Rect::new(
        area.x + pad_x + prompt_w,
        area.y + 1,
        area.width.saturating_sub(pad_x * 2 + prompt_w).max(1),
        area.height.saturating_sub(1).max(1),
    );
    let glyph_area = Rect::new(area.x + pad_x, area.y + 1, prompt_w, 1);

    let key_heat = if state.motion_enabled {
        state
            .last_key_at
            .map(|t| (1.0 - (t.elapsed().as_secs_f32() * 1000.0) / 320.0).clamp(0.0, 1.0))
            .unwrap_or(0.0)
    } else {
        0.0
    };
    let prompt_fg = if state.is_streaming() {
        pal.dim
    } else if key_heat > 0.05 {
        lerp_rgb(pal.secondary, spark, key_heat)
    } else {
        pal.accent
    };
    f.render_widget(
        Paragraph::new(Span::styled(
            "› ",
            Style::default().fg(prompt_fg).add_modifier(Modifier::BOLD),
        )),
        glyph_area,
    );

    let display = if state.input.is_empty() {
        Paragraph::new(Span::styled(
            "ask anything…",
            Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
        ))
    } else {
        Paragraph::new(state.input.as_str())
            .style(Style::default().fg(pal.text))
            .wrap(Wrap { trim: false })
    };
    f.render_widget(display, text_area);

    if state.modal.is_none()
        && state.pending.is_none()
        && text_area.width > 0
        && text_area.height > 0
    {
        let byte_idx = state.cursor_byte_idx();
        let before = &state.input[..byte_idx];
        let mut row: u16 = 0;
        let mut col: u16 = 0;
        for ch in before.chars() {
            if ch == '\n' {
                row += 1;
                col = 0;
            } else {
                col += 1;
                if col >= text_area.width {
                    row += 1;
                    col = 0;
                }
            }
        }
        let cx = text_area.x + col.min(text_area.width.saturating_sub(1));
        let cy = text_area.y + row.min(text_area.height.saturating_sub(1));
        f.set_cursor_position((cx, cy));
    }
}

fn render_slash_hints(f: &mut Frame, conv_area: Rect, state: &AppState) {
    let pal = state.theme.palette();
    let prefix = state.input.to_ascii_lowercase();
    let matches: Vec<(&str, &str)> = SLASH_COMMANDS
        .iter()
        .copied()
        .filter(|(c, _)| c.starts_with(&prefix))
        .take(7)
        .collect();
    if matches.is_empty() || conv_area.height < 5 {
        return;
    }
    let h = (matches.len() as u16 + 2).min(conv_area.height.saturating_sub(1));
    let w = 54.min(conv_area.width.saturating_sub(2));
    let rect = Rect::new(
        conv_area.x + 1,
        conv_area.y + conv_area.height.saturating_sub(h),
        w,
        h,
    );
    f.render_widget(Clear, rect);
    let block = Block::default()
        .title(" Commands (Tab to complete) ")
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.accent));
    let items: Vec<ListItem> = matches
        .into_iter()
        .map(|(c, d)| {
            ListItem::from(Line::from(vec![
                Span::styled(format!(" {c:<10} "), Style::default().fg(pal.accent)),
                Span::styled(d, Style::default().fg(pal.muted)),
            ]))
        })
        .collect();
    f.render_widget(List::new(items).block(block), rect);
}

fn render_picker_modal(f: &mut Frame, area: Rect, modal: &ActiveModal, state: &AppState) {
    let pal = state.theme.palette();
    let w = (area.width * 60 / 100).clamp(42, 72).min(area.width.saturating_sub(2));
    let (title, items): (&str, Vec<ListItem>) = match modal {
        ActiveModal::ModelPicker { models, selected } => {
            let list = models
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    let is_sel = i == *selected;
                    let is_active = m.id == state.active_model;
                    let loaded = if m.loaded { " ● loaded" } else { "" };
                    let active_tag = if is_active { " (active)" } else { "" };
                    let ctx = m
                        .max_model_len
                        .map(|c| format!(" · {}K", c / 1024))
                        .unwrap_or_default();
                    let style = if is_sel {
                        Style::default()
                            .fg(pal.accent_fg)
                            .bg(pal.accent)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(pal.text)
                    };
                    ListItem::from(Line::from(Span::styled(
                        format!("  {}{}{}{}", m.id, ctx, loaded, active_tag),
                        style,
                    )))
                })
                .collect();
            (" Select Model (↑/↓ Enter · Esc close) ", list)
        }
        ActiveModal::SessionPicker { sessions, selected } => {
            let max_visible = 15usize;
            let start = selected
                .saturating_sub(max_visible.saturating_sub(1))
                .min(sessions.len().saturating_sub(max_visible));
            let list = sessions
                .iter()
                .enumerate()
                .skip(start)
                .take(max_visible)
                .map(|(i, s)| {
                    let is_sel = i == *selected;
                    let style = if is_sel {
                        Style::default()
                            .fg(pal.accent_fg)
                            .bg(pal.accent)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(pal.text)
                    };
                    let title = if s.title.trim().is_empty() {
                        "New session"
                    } else {
                        s.title.trim()
                    };
                    ListItem::from(Line::from(Span::styled(
                        format!("  {} · {} ({} msgs)", short_id(&s.id), title, s.message_count),
                        style,
                    )))
                })
                .collect();
            (" Switch Session (↑/↓ Enter · Esc close) ", list)
        }
    };

    let h = (items.len() as u16 + 2)
        .clamp(4, 18)
        .min(area.height.saturating_sub(2));
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let rect = Rect::new(x, y, w, h);
    f.render_widget(Clear, rect);

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.accent));
    f.render_widget(List::new(items).block(block), rect);
}

fn render_approval_modal(f: &mut Frame, area: Rect, p: &PendingApproval, pal: Palette) {
    let w = (area.width * 66 / 100).clamp(44, 84).min(area.width.saturating_sub(2));
    let h = 11.min(area.height.saturating_sub(2));
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let rect = Rect::new(x, y, w, h);
    f.render_widget(Clear, rect);

    let block = Block::default()
        .title(" ⚠ Approval Required ")
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.warn));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let risk_str = format!("{:?}", p.risk);
    let lines = vec![
        Line::from(vec![
            Span::styled("Risk: ", Style::default().fg(pal.dim)),
            Span::styled(
                risk_str,
                Style::default().fg(pal.err).add_modifier(Modifier::BOLD),
            ),
            Span::styled("   Kind: ", Style::default().fg(pal.dim)),
            Span::styled(p.request.kind_name(), Style::default().fg(pal.text)),
        ]),
        Line::from(""),
        Line::from(Span::styled(p.summary.clone(), Style::default().fg(pal.text))),
        Line::from(""),
        Line::from(vec![
            Span::styled("[y] Approve", Style::default().fg(pal.ok).add_modifier(Modifier::BOLD)),
            Span::raw("   "),
            Span::styled("[a] Approve + Auto", Style::default().fg(pal.warn).add_modifier(Modifier::BOLD)),
            Span::raw("   "),
            Span::styled("[n] Deny", Style::default().fg(pal.err).add_modifier(Modifier::BOLD)),
        ]),
    ];
    let para = Paragraph::new(lines).wrap(Wrap { trim: false });
    f.render_widget(para, inner);
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use modesty_effects::{EffectRequest, RiskTier};

    #[test]
    fn tir_hop_updates_state() {
        let mut s = AppState::default();
        s.apply_event(&StreamEvent::TirHop {
            tool: "fs_inspect".into(),
            summary: "ls".into(),
            output_preview: "ok".into(),
            latency_ms: 0.7,
            ok: true,
        });
        assert_eq!(s.tir_hops.len(), 1);
        assert!(s.tir_hops[0].contains("fs_inspect"));
    }

    #[test]
    fn kv_rollback_decrements_kv() {
        let mut s = AppState {
            kv_used: 1000,
            ..Default::default()
        };
        s.apply_event(&StreamEvent::KvRollback {
            tokens_reclaimed: 230,
            tool: "python_calc".into(),
        });
        assert_eq!(s.rollbacks, 1);
        assert_eq!(s.kv_used, 770);
    }

    #[test]
    fn content_delta_appends_assistant_text() {
        let mut s = AppState::default();
        s.apply_event(&StreamEvent::ContentDelta {
            text: "Hello".into(),
        });
        s.apply_event(&StreamEvent::ContentDelta {
            text: " world".into(),
        });
        let last = s.messages.last().unwrap();
        assert_eq!(last.text, "Hello world");
        assert_eq!(last.role, Some(Role::Assistant));
    }

    #[test]
    fn tool_call_pending_adds_tir_line() {
        let mut s = AppState::default();
        s.apply_event(&StreamEvent::ToolCallPending {
            approval: PendingApproval {
                id: "ap-1".into(),
                created_at: "2026-11-30T00:00:00Z".into(),
                session_id: "s1".into(),
                request: EffectRequest::WriteFile {
                    path: "a.txt".into(),
                    content: "hi".into(),
                },
                summary: "write a.txt".into(),
                risk: RiskTier::Medium,
                tool_call_id: None,
                tool_name: None,
            },
        });
        assert!(s.pending.is_some());
        let last = s.messages.last().unwrap();
        assert!(last.tir.iter().any(|l| l.contains("write_file")));
    }

    #[test]
    fn multiline_assistant_text_splits_into_separate_lines() {
        let mut s = AppState::default();
        s.push_user("hi");
        s.apply_event(&StreamEvent::ContentDelta {
            text: "Line one\n\n- Bullet A\n- Bullet B".into(),
        });
        let lines = build_conversation_lines(&s);
        assert_eq!(lines.len(), 6);
        assert!(lines[2].to_string().contains("✦ Line one"));
        assert_eq!(lines[3].to_string(), "");
        assert!(lines[4].to_string().contains("- Bullet A"));
        assert!(lines[5].to_string().contains("- Bullet B"));
    }

    #[test]
    fn cursor_editing_and_word_delete() {
        let mut s = AppState::default();
        for ch in "hello world".chars() {
            s.insert_char(ch);
        }
        assert_eq!(s.cursor, 11);
        s.cursor = 5;
        s.insert_char('!');
        assert_eq!(s.input, "hello! world");
        assert_eq!(s.cursor, 6);
        s.backspace();
        assert_eq!(s.input, "hello world");
        s.cursor = s.input.chars().count();
        s.delete_word_back();
        assert_eq!(s.input, "hello ");
    }

    #[test]
    fn thinking_level_cycle_and_markdown_code_fence() {
        assert_eq!(cycle_thinking(ThinkingLevel::Off), ThinkingLevel::Low);
        assert_eq!(cycle_thinking(ThinkingLevel::Max), ThinkingLevel::Off);

        let mut s = AppState::default();
        s.apply_event(&StreamEvent::ReasoningDelta {
            text: "checking files".into(),
        });
        s.apply_event(&StreamEvent::ContentDelta {
            text: "## Title\n```rust\nfn main() {}\n```".into(),
        });
        let lines = build_conversation_lines(&s);
        assert!(lines.iter().any(|l| l.to_string().contains("▸ Thought")));
        assert!(lines.iter().any(|l| l.to_string().contains("┌─ rust")));
        assert!(lines.iter().any(|l| l.to_string().contains("fn main()")));
    }

    #[test]
    fn effects_are_collapsed_by_default_and_rendered_above_reply() {
        let mut s = AppState::default();
        s.apply_event(&StreamEvent::ToolExecuted {
            tool: "terminal".into(),
            outcome: modesty_effects::EffectOutcome {
                ok: true,
                status: "ok".into(),
                output: "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\nline 9\nline 10".into(),
                audit_id: "aud-1".into(),
            },
        });
        s.apply_event(&StreamEvent::ContentDelta {
            text: "Final answer.".into(),
        });

        // Default (collapsed): single summary line, no raw stdout dump, placed before reply
        let collapsed = build_conversation_lines(&s);
        let texts: Vec<String> = collapsed.iter().map(|l| l.to_string()).collect();
        let eff_idx = texts
            .iter()
            .position(|l| l.contains("▸ Effect: terminal [ok] (10 lines · Tab to expand)"))
            .expect("collapsed single-line effect summary missing");
        let reply_idx = texts
            .iter()
            .position(|l| l.contains("✦ Final answer."))
            .expect("assistant reply missing");
        assert!(eff_idx < reply_idx, "effect summary should appear above reply");
        assert!(!texts.iter().any(|l| l.contains("line 1")));

        // Expanded (Tab): clean header + capped preview + overflow indicator
        s.thinking_visible = true;
        let expanded = build_conversation_lines(&s);
        let exp_texts: Vec<String> = expanded.iter().map(|l| l.to_string()).collect();
        assert!(exp_texts
            .iter()
            .any(|l| l.contains("▾ Effect: terminal [ok] (10 lines · Tab to collapse)")));
        assert!(exp_texts.iter().any(|l| l.contains("│ line 1")));
        assert!(exp_texts.iter().any(|l| l.contains("│ line 8")));
        assert!(!exp_texts.iter().any(|l| l.contains("│ line 9")));
        assert!(exp_texts.iter().any(|l| l.contains("… (+2 more lines)")));
    }

    #[test]
    fn multiple_effects_summarize_compactly_when_collapsed() {
        let mut s = AppState::default();
        for (tool, ok, status) in [
            ("terminal", true, "ok"),
            ("terminal", true, "ok"),
            ("write_file", false, "denied"),
        ] {
            s.apply_event(&StreamEvent::ToolExecuted {
                tool: tool.into(),
                outcome: modesty_effects::EffectOutcome {
                    ok,
                    status: status.into(),
                    output: "some output".into(),
                    audit_id: "aud".into(),
                },
            });
        }
        let lines = build_conversation_lines(&s);
        assert_eq!(lines.len(), 1);
        let line = lines[0].to_string();
        assert!(line.contains("▸ Effects (3, 1 failed): terminal ×2, write_file · Tab to expand"));
    }

    #[test]
    fn smooth_ink_reveal_and_ambient_thought_whisper() {
        let mut s = AppState {
            smooth_reveal: true,
            motion_enabled: true,
            ..Default::default()
        };
        s.apply_event(&StreamEvent::ReasoningDelta {
            text: "inspecting gnome workspaces via xdotool".into(),
        });
        // While thinking with no reply text yet, show the live thought whisper
        let thinking_lines = build_conversation_lines(&s);
        assert_eq!(thinking_lines.len(), 1);
        assert!(thinking_lines[0]
            .to_string()
            .contains("inspecting gnome workspaces via xdotool"));

        // Stream text: starts unrevealed and unspools progressively with advance_animation()
        s.apply_event(&StreamEvent::ContentDelta {
            text: "Liquid ink flows softly into settled typography.".into(),
        });
        assert_eq!(s.messages.last().unwrap().revealed_chars, 0);
        s.advance_animation();
        let after_one = s.messages.last().unwrap().revealed_chars;
        assert!(after_one > 0 && after_one < 48);

        // Render partial frame: should include live ink cursor at the writing tip
        let partial = build_conversation_lines(&s);
        assert!(partial
            .iter()
            .any(|l| INK_CURSORS.iter().any(|c| l.to_string().contains(c))));

        // Finish unspooling
        for _ in 0..40 {
            s.advance_animation();
        }
        assert_eq!(
            s.messages.last().unwrap().revealed_chars,
            "Liquid ink flows softly into settled typography.".chars().count()
        );
    }

    #[test]
    fn render_smoke_wide_narrow_and_modals() {
        use ratatui::backend::TestBackend;

        let mut state = AppState {
            session_id: Some("sess-12345678".into()),
            active_model: "inkling2-mini".into(),
            thinking_level: ThinkingLevel::High,
            ..Default::default()
        };

        // 1. Wide welcome screen with Greco-neon mouse ASCII emblem + full gradient banner + sidebar
        for row in EMBLEM_ART {
            assert_eq!(row.chars().count(), 39);
        }
        let emblem_lines = render_mouse_emblem_lines(0.5);
        assert_eq!(emblem_lines.len(), EMBLEM_ART.len());
        for (rendered, expected) in emblem_lines.iter().zip(EMBLEM_ART.iter()) {
            assert_eq!(rendered.to_string(), *expected);
        }
        for row in BANNER_ART {
            assert_eq!(row.chars().count(), 62);
        }
        let mut wide = Terminal::new(TestBackend::new(120, 36)).unwrap();
        wide.draw(|f| render(f, &mut state)).unwrap();
        state.sidebar_visible = true;
        wide.draw(|f| render(f, &mut state)).unwrap();
        state.sidebar_visible = false;

        // Compact terminal welcome screen fallback
        let mut tiny = Terminal::new(TestBackend::new(50, 14)).unwrap();
        tiny.draw(|f| render(f, &mut state)).unwrap();

        // 2. Narrow streaming screen + markdown + slash hints
        state.push_user("Explain TIR");
        state.apply_event(&StreamEvent::ReasoningDelta {
            text: "Checking Basalt TIR docs".into(),
        });
        state.apply_event(&StreamEvent::TirHop {
            tool: "fs_inspect".into(),
            summary: "README.md".into(),
            output_preview: "ok".into(),
            latency_ms: 0.4,
            ok: true,
        });
        state.apply_event(&StreamEvent::ContentDelta {
            text: "## Overview\nUse `kernel_merge` for **fast** hops.\n```rust\nlet x = 1;\n```"
                .into(),
        });
        state.set_input("/th".into());
        let mut narrow = Terminal::new(TestBackend::new(64, 18)).unwrap();
        narrow.draw(|f| render(f, &mut state)).unwrap();

        // 3. ModelPicker & scrolled SessionPicker & Approval modals
        state.modal = Some(ActiveModal::ModelPicker {
            models: vec![ModelInfo {
                id: "inkling2-mini".into(),
                owned_by: "basalt".into(),
                max_model_len: Some(131072),
                loaded: true,
            }],
            selected: 0,
        });
        wide.draw(|f| render(f, &mut state)).unwrap();

        let sessions: Vec<SessionSummary> = (0..22)
            .map(|i| SessionSummary {
                id: format!("sess-{i:08}"),
                title: format!("Thread {i}"),
                updated_at: "2026-12-01T00:00:00Z".into(),
                message_count: i as usize,
                scope: None,
            })
            .collect();
        state.modal = Some(ActiveModal::SessionPicker {
            sessions,
            selected: 20,
        });
        wide.draw(|f| render(f, &mut state)).unwrap();

        state.modal = None;
        state.pending = Some(PendingApproval {
            id: "ap-99".into(),
            created_at: "2026-12-01T00:00:00Z".into(),
            session_id: "sess-12345678".into(),
            request: EffectRequest::WriteFile {
                path: "notes.md".into(),
                content: "hello".into(),
            },
            summary: "write notes.md".into(),
            risk: RiskTier::Medium,
            tool_call_id: None,
            tool_name: None,
        });
        wide.draw(|f| render(f, &mut state)).unwrap();
    }
}
