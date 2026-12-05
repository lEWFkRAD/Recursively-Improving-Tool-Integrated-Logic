//! Fast, modern native Rust TUI cockpit for Modesty.
//!
//! Features:
//! - Sleek rounded true-color themes; default is the Variation 6 brand theme
//!   (Charcoal N-01 / Steel Gray S-02 / Off-White W-03 / Coral Orange C-04 /
//!   LED Teal T-05), with legacy themes (Fireside, Obsidian, Matcha, Twilight,
//!   Instrument, Synthwave) still available via `/theme`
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
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;

use modesty_core::{
    BackgroundTaskInfo, BackgroundTaskOutput, BasaltStatus, ModestyConfig, ModestyRuntime,
    ModelInfo, MorningDeskSnapshot, ScopeDefinition, SentinelCase, SessionSummary, SpeculateEvent,
    SpeculateLaneResult, StreamEvent, SubagentDetail, SubagentInfo, SubagentSpawnRequest,
    ThinkingLevel, TodoItem, SUBAGENT_MAX_CONCURRENT,
};
use modesty_effects::{AuditVerifyReport, PendingApproval};
use modesty_rsi::RsiStore;

// ---------------------------------------------------------------------------
// Themes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum TuiTheme {
    /// Variation 6 brand theme (default since the 2026-12-04 rebrand).
    #[default]
    Brand,
    Instrument,
    Synthwave,
    Fireside,
    Obsidian,
    Matcha,
    Twilight,
}

// Variation 6 brand palette, sampled from Jeff's brand sheet swatches
// (bottom-right of the sheet; notes.md records the sheet hexes as close
// visual matches, not lab-measured vector values):
const BRAND_CHARCOAL: Color = Color::Rgb(65, 61, 58); // Charcoal N-01  #413D3A
const BRAND_CHARCOAL_BG: Color = Color::Rgb(34, 32, 30); // N-01 darkened: terminal base
const BRAND_STEEL: Color = Color::Rgb(131, 130, 126); // Steel Gray S-02 #83827E
const BRAND_OFF_WHITE: Color = Color::Rgb(221, 217, 205); // Off-White W-03 #DDD9CD
const BRAND_CORAL: Color = Color::Rgb(254, 104, 80); // Coral Orange C-04 #FE6850
const BRAND_TEAL: Color = Color::Rgb(64, 180, 174); // LED Teal T-05     #40B4AE

#[derive(Debug, Clone, Copy)]
struct Palette {
    /// Terminal base/background. `Color::Reset` (all legacy themes) leaves the
    /// terminal's own background alone; Brand paints Charcoal N-01.
    bg: Color,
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
            "brand" | "variation-6" | "variation6" | "v6" | "modesty" => Some(Self::Brand),
            "instrument" | "te" | "braun" | "teenage" | "orange" => Some(Self::Instrument),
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
            Self::Brand => "brand",
            Self::Instrument => "instrument",
            Self::Synthwave => "synthwave",
            Self::Fireside => "fireside",
            Self::Obsidian => "obsidian",
            Self::Matcha => "matcha",
            Self::Twilight => "twilight",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Brand => Self::Instrument,
            Self::Instrument => Self::Synthwave,
            Self::Synthwave => Self::Twilight,
            Self::Twilight => Self::Fireside,
            Self::Fireside => Self::Matcha,
            Self::Matcha => Self::Obsidian,
            Self::Obsidian => Self::Brand,
        }
    }

    fn palette(self) -> Palette {
        match self {
            // Variation 6: charcoal base, Off-White text, Coral + LED Teal
            // as the accent pair. Truecolor (ratatui Color::Rgb / crossterm
            // 24-bit); terminals without truecolor downsample to their
            // nearest 256/ANSI colour, and every legacy theme stays one
            // `/theme` command away as a fallback.
            Self::Brand => Palette {
                bg: BRAND_CHARCOAL_BG,
                accent: BRAND_CORAL,       // Coral Orange C-04
                secondary: BRAND_TEAL,     // LED Teal T-05
                accent_fg: BRAND_CHARCOAL_BG, // dark ink on coral/teal fills
                text: BRAND_OFF_WHITE,     // Off-White W-03
                muted: BRAND_STEEL,        // Steel Gray S-02
                dim: Color::Rgb(105, 103, 99), // S-02 darkened
                border: BRAND_CHARCOAL,    // Charcoal N-01 seam
                user_tag: BRAND_TEAL,
                asst_tag: BRAND_CORAL,
                code_fg: BRAND_TEAL,
                code_bg: BRAND_CHARCOAL_BG,
                ok: BRAND_TEAL,
                warn: Color::Rgb(240, 180, 84), // coral-amber derivative (semantic only)
                err: Color::Rgb(224, 72, 52),   // C-04 deepened (semantic only)
                tir: BRAND_TEAL,           // TIR = the LED lane
            },
            Self::Instrument => Palette {
                bg: Color::Reset,
                accent: Color::Rgb(240, 84, 40),      // TE Signal Orange (#F05428)
                secondary: Color::Rgb(236, 234, 227), // Bead-Blasted Stone (#ECEAE3)
                accent_fg: Color::Rgb(20, 20, 18),    // Matte Charcoal Ink
                text: Color::Rgb(242, 240, 234),      // Warm Stone White
                muted: Color::Rgb(168, 165, 156),     // Machined Graphite
                dim: Color::Rgb(112, 109, 101),       // Silkscreen Gray
                border: Color::Rgb(74, 72, 66),       // Anodized Seam
                user_tag: Color::Rgb(240, 84, 40),    // Signal Orange
                asst_tag: Color::Rgb(236, 234, 227),  // Warm Stone
                code_fg: Color::Rgb(242, 152, 92),    // Warm Amber-Orange
                code_bg: Color::Rgb(28, 28, 26),      // Matte Charcoal Keycap
                ok: Color::Rgb(27, 158, 104),         // Encoder Mint (#1B9E68)
                warn: Color::Rgb(212, 150, 26),       // Encoder Ochre (#D4961A)
                err: Color::Rgb(212, 53, 44),         // Signal Red (#D4352C)
                tir: Color::Rgb(64, 134, 245),        // Encoder Cobalt (#4086F5)
            },
            Self::Synthwave => Palette {
                bg: Color::Reset,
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
                bg: Color::Reset,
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
                bg: Color::Reset,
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
                bg: Color::Reset,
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
                bg: Color::Reset,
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

/// Variation 6 crowned mouse-head emblem, terminal form: coral crown,
/// Off-White faceted head outline, LED Teal eyes (the sheet's glowing eyes),
/// and the sheet's PRIV GATEWAY label language under the wordmark.
fn render_brand_emblem_lines(pulse: f32) -> Vec<Line<'static>> {
    let coral = brighten_rgb(BRAND_CORAL, pulse * 0.16);
    let white = BRAND_OFF_WHITE;
    let dim = Color::Rgb(105, 103, 99);
    let teal = brighten_rgb(BRAND_TEAL, pulse * 0.14);

    let s_coral = Style::default().fg(coral).add_modifier(Modifier::BOLD);
    let s_white = Style::default().fg(white).add_modifier(Modifier::BOLD);
    let s_dim = Style::default().fg(dim);
    let s_teal = Style::default().fg(teal).add_modifier(Modifier::BOLD);

    vec![
        Line::from(vec![
            Span::raw("         "),
            Span::styled("\u{25b2}  \u{25b2}  \u{25b2}", s_coral),
            Span::raw("         "),
        ]),
        Line::from(vec![
            Span::raw("      "),
            Span::styled("\u{256d}\u{2500}\u{2500}\u{256e} ", s_white),
            Span::styled("\u{2501}\u{2501}\u{2501}\u{2501}\u{2501}", s_coral),
            Span::styled(" \u{256d}\u{2500}\u{2500}\u{256e}", s_white),
            Span::raw("      "),
        ]),
        Line::from(vec![
            Span::raw("     "),
            Span::styled("\u{256d}\u{256f}  \u{2570}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{256f}  \u{2570}\u{256e}", s_white),
            Span::raw("     "),
        ]),
        Line::from(vec![
            Span::raw("     "),
            Span::styled("\u{2570}\u{2500}\u{256e}  ", s_white),
            Span::styled("\u{25cf}", s_teal),
            Span::raw("     "),
            Span::styled("\u{25cf}", s_teal),
            Span::styled("  \u{256d}\u{2500}\u{256f}", s_white),
            Span::raw("     "),
        ]),
        Line::from(vec![
            Span::raw("       "),
            Span::styled("\u{2502}    ", s_white),
            Span::styled("\u{25be}", s_coral),
            Span::styled("    \u{2502}", s_white),
            Span::raw("       "),
        ]),
        Line::from(vec![
            Span::raw("       "),
            Span::styled("\u{2570}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{256f}", s_white),
            Span::raw("       "),
        ]),
        Line::from(vec![
            Span::styled("   \u{2500}\u{2500} ", s_dim),
            Span::styled("MODESTY", s_white),
            Span::styled(" \u{b7} ", s_dim),
            Span::styled("PRIV GATEWAY", s_teal),
            Span::styled(" \u{2500}\u{2500}   ", s_dim),
        ]),
    ]
}

/// Sleek minimalist Teenage Engineering / Braun geometric crowned-mouse emblem.
fn render_instrument_emblem_lines(pulse: f32) -> Vec<Line<'static>> {
    let orange = brighten_rgb(Color::Rgb(240, 84, 40), pulse * 0.16);
    let stone = Color::Rgb(236, 234, 227);
    let dim = Color::Rgb(112, 109, 101);
    let cobalt = Color::Rgb(64, 134, 245);

    let s_orange = Style::default().fg(orange).add_modifier(Modifier::BOLD);
    let s_stone = Style::default().fg(stone).add_modifier(Modifier::BOLD);
    let s_dim = Style::default().fg(dim);
    let s_cobalt = Style::default().fg(cobalt);

    vec![
        Line::from(vec![
            Span::raw("         "),
            Span::styled("▲  ▲  ▲", s_orange),
            Span::raw("         "),
        ]),
        Line::from(vec![
            Span::raw("      "),
            Span::styled("╭──╮ ", s_stone),
            Span::styled("━━━━━", s_orange),
            Span::styled(" ╭──╮", s_stone),
            Span::raw("      "),
        ]),
        Line::from(vec![
            Span::raw("     "),
            Span::styled("╭╯  ╰───────╯  ╰╮", s_stone),
            Span::raw("     "),
        ]),
        Line::from(vec![
            Span::raw("     "),
            Span::styled("╰─╮  ", s_stone),
            Span::styled("▪", s_stone),
            Span::raw("     "),
            Span::styled("▪", s_stone),
            Span::styled("  ╭─╯", s_stone),
            Span::raw("     "),
        ]),
        Line::from(vec![
            Span::raw("       "),
            Span::styled("│    ", s_stone),
            Span::styled("▾", s_orange),
            Span::styled("    │", s_stone),
            Span::raw("       "),
        ]),
        Line::from(vec![
            Span::raw("       "),
            Span::styled("╰─────────╯", s_stone),
            Span::raw("       "),
        ]),
        Line::from(vec![
            Span::styled("   ── ", s_dim),
            Span::styled("MODESTY", s_stone),
            Span::styled(" · ", s_dim),
            Span::styled("INSTRUMENT", s_cobalt),
            Span::styled(" ──   ", s_dim),
        ]),
    ]
}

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
    ("/scope", "Switch security compartment scope (or Ctrl+G)"),
    ("/speculate", "Run K=4 speculative Ghost Race (/speculate <prompt>)"),
    ("/sentinels", "Open Sentinel Pulse drawer (or Ctrl+E)"),
    ("/morning", "Open Morning Desk dream & triage brief (or Ctrl+D)"),
    ("/melange", "Toggle Melange Recording ribbon (or Ctrl+R)"),
    ("/verify", "Verify SHA-256 audit log chain integrity"),
    ("/audit", "Verify SHA-256 chain & show recent audit entries"),
    ("/sessions", "Open session switcher modal"),
    ("/theme", "Switch theme (brand|instrument|synthwave|twilight|fireside|matcha|obsidian)"),
    ("/motion", "Toggle liquid-ink & reactive hairline motion"),
    ("/auto", "Toggle auto-approval mode (hard-deny always active)"),
    ("/new", "Start a new conversation session"),
    ("/goal", "Set or show the standing goal (/goal <text>, /goal done)"),
    ("/plan", "Plan a task (/plan <task>, /plan go, /plan step)"),
    ("/tasks", "Open Background Tasks modal (tail output or kill)"),
    ("/agents", "Open Subagent Fleet cockpit — track, inspect & steer (or Ctrl+F)"),
    ("/spawn", "Spawn a specialist subagent (/spawn <role> <prompt>)"),
    ("/steer", "Steer or follow up with a subagent (/steer <id|role> [!now] <msg>)"),
    ("/undo", "Restore latest workspace checkpoint (/undo [list|<turn_id>])"),
    ("/thinking", "Toggle expanded reasoning & effect trace"),
    ("/rsi", "Show Active RSI telemetry scorecard"),
    ("/good", "Mark last turn as good for RSI"),
    ("/bad", "Mark last turn as needs improvement for RSI"),
    ("/plugins", "List active MCP plugin tools"),
    ("/clear", "Clear screen messages in current view"),
    ("/help", "Show all keyboard shortcuts & commands"),
    ("/quit", "Exit Modesty TUI"),
];

const MELANGE_OFFLINE_REASON: &str =
    "Melange (:8798) offline — start python3 -m living_replay.service.melange_service";
const SEAL_BROKEN_BANNER: &str =
    "This recording does not check out. A step is missing or was changed after the fact. You can watch it, but do not trust it.";
const SENTINEL_SAFETY_FOOTER: &str =
    "Sentinels never edit files or restart services without your Approve key.";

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

#[derive(Debug, Clone, PartialEq, Eq)]
struct SubagentChip {
    id: String,
    role: String,
    persona: String,
    prompt_preview: String,
    running: bool,
    status: String,
    step: usize,
    max_steps: usize,
    tool_calls: usize,
    activity: String,
    elapsed_ms: u64,
    tir_hops: usize,
    summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LatestCheckpoint {
    session_id: String,
    turn_id: String,
    tree_hash: String,
    label: String,
}

#[derive(Default)]
struct Message {
    role: Option<Role>,
    text: String,
    thinking: Option<String>,
    tir: Vec<String>,
    subagents: Vec<SubagentChip>,
    effects: Vec<EffectEntry>,
    footer: Option<String>,
    created_at: Option<Instant>,
    revealed_chars: usize,
    revealed_pos: f32,
    reveal_vel: f32,
    last_delta_at: Option<Instant>,
}

#[derive(Debug, Clone)]
struct GhostLaneState {
    lane: usize,
    short_label: String,
    status: String,
    verified_pass: bool,
    tir_hops: usize,
    tir_errors: usize,
    decode_tok_s: f64,
    elapsed_ms: u64,
    reason: String,
}

#[derive(Debug, Clone)]
struct GhostRaceState {
    active: bool,
    prompt_preview: String,
    lanes: Vec<GhostLaneState>,
    winner_lane: Option<usize>,
    elapsed_ms: Option<u64>,
}

impl GhostRaceState {
    fn new_running(prompt: &str) -> Self {
        let preview: String = prompt.trim().chars().take(48).collect();
        let lanes = ["A", "B", "C", "D"]
            .iter()
            .enumerate()
            .map(|(i, s)| GhostLaneState {
                lane: i,
                short_label: (*s).to_string(),
                status: "running".to_string(),
                verified_pass: false,
                tir_hops: 0,
                tir_errors: 0,
                decode_tok_s: 0.0,
                elapsed_ms: 0,
                reason: String::new(),
            })
            .collect();
        Self {
            active: true,
            prompt_preview: preview,
            lanes,
            winner_lane: None,
            elapsed_ms: None,
        }
    }

    fn lane_short_name(lane: usize, label: &str) -> String {
        if let Some(ch) = label.strip_prefix("Ghost ").and_then(|s| s.chars().next()) {
            ch.to_string()
        } else {
            match lane {
                0 => "A".to_string(),
                1 => "B".to_string(),
                2 => "C".to_string(),
                3 => "D".to_string(),
                n => format!("{}", n + 1),
            }
        }
    }

    fn ensure_lane_mut(&mut self, lane: usize, label: &str) -> &mut GhostLaneState {
        if let Some(idx) = self.lanes.iter().position(|l| l.lane == lane) {
            return &mut self.lanes[idx];
        }
        self.lanes.push(GhostLaneState {
            lane,
            short_label: Self::lane_short_name(lane, label),
            status: "running".to_string(),
            verified_pass: false,
            tir_hops: 0,
            tir_errors: 0,
            decode_tok_s: 0.0,
            elapsed_ms: 0,
            reason: String::new(),
        });
        self.lanes.sort_by_key(|l| l.lane);
        let idx = self
            .lanes
            .iter()
            .position(|l| l.lane == lane)
            .unwrap_or_else(|| self.lanes.len().saturating_sub(1));
        &mut self.lanes[idx]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MelangePromptMode {
    TryDifferently,
    Note,
}

#[derive(Debug, Clone)]
struct MelangeState {
    open: bool,
    focused: bool,
    online: bool,
    offline_reason: String,
    store_id: Option<String>,
    raw_branch: String,
    branch_label: String,
    step: usize,
    total_steps: usize,
    fork_step: Option<usize>,
    playing: bool,
    seal_checked: Option<bool>,
    fidelity_label: String,
    note_steps: Vec<usize>,
    prompt_mode: Option<MelangePromptMode>,
    prompt_input: String,
}

impl Default for MelangeState {
    fn default() -> Self {
        Self {
            open: false,
            focused: false,
            online: false,
            offline_reason: MELANGE_OFFLINE_REASON.to_string(),
            store_id: None,
            raw_branch: "main".to_string(),
            branch_label: "Original".to_string(),
            step: 0,
            total_steps: 0,
            fork_step: None,
            playing: false,
            seal_checked: None,
            fidelity_label: "full recording".to_string(),
            note_steps: Vec::new(),
            prompt_mode: None,
            prompt_input: String::new(),
        }
    }
}

impl MelangeState {
    fn render_scrubber(&self, width: usize) -> String {
        let w = width.clamp(8, 28);
        if !self.online {
            return "─".repeat(w);
        }
        if self.total_steps == 0 {
            return "─".repeat(w);
        }
        let max_idx = w.saturating_sub(1);
        let cur_pos = if self.total_steps <= 1 {
            max_idx
        } else {
            ((self.step.saturating_sub(1)) * max_idx) / (self.total_steps - 1)
        }
        .min(max_idx);
        let fork_pos = self.fork_step.map(|fs| {
            if self.total_steps <= 1 {
                0
            } else {
                ((fs.saturating_sub(1)) * max_idx) / (self.total_steps - 1)
            }
            .min(max_idx)
        });
        let note_positions: Vec<usize> = self
            .note_steps
            .iter()
            .map(|&ns| {
                if self.total_steps <= 1 {
                    0
                } else {
                    ((ns.saturating_sub(1)) * max_idx) / (self.total_steps - 1)
                }
                .min(max_idx)
            })
            .collect();

        let mut out = String::with_capacity(w * 3);
        for i in 0..w {
            if i == cur_pos {
                out.push('●');
            } else if fork_pos == Some(i) {
                out.push('╏');
            } else if note_positions.contains(&i) {
                out.push('·');
            } else if let Some(fp) = fork_pos {
                if i < fp {
                    out.push('━');
                } else {
                    out.push('─');
                }
            } else if i < cur_pos {
                out.push('━');
            } else {
                out.push('─');
            }
        }
        out
    }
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
    ScopePicker {
        scopes: Vec<ScopeDefinition>,
        selected: usize,
    },
    SentinelDrawer {
        cases: Vec<SentinelCase>,
        selected: usize,
    },
    MorningDesk {
        snapshot: MorningDeskSnapshot,
        scroll: usize,
    },
    AskUser {
        id: String,
        question: String,
        options: Vec<String>,
        multi_select: bool,
        cursor: usize,
        checked: Vec<bool>,
        custom_input: String,
    },
    BackgroundTasks {
        tasks: Vec<BackgroundTaskInfo>,
        selected: usize,
        output_preview: Option<BackgroundTaskOutput>,
        output_scroll: usize,
    },
    Subagents {
        items: Vec<SubagentInfo>,
        selected: usize,
        scope_all: bool,
        detail: Option<SubagentDetail>,
        tab: u8, // 0 = Live Trace, 1 = Summary, 2 = Transcript
        scroll: usize,
        input_mode: SubagentModalInput,
        input_buf: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SubagentModalInput {
    None,
    Steer { interrupt: bool },
    SpawnRole,
    SpawnPrompt { role: String },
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
    active_scope: Option<ScopeDefinition>,
    audit_report: Option<AuditVerifyReport>,
    open_sentinels: Vec<SentinelCase>,
    speculate_mode: bool,
    ghost_race: Option<GhostRaceState>,
    melange: MelangeState,
    active_todos: Vec<TodoItem>,
    session_subagents: Vec<SubagentInfo>,
    latest_checkpoint: Option<LatestCheckpoint>,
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
            theme: TuiTheme::Brand,
            active_model: "inkling2-mini".to_string(),
            thinking_level: ThinkingLevel::High,
            active_scope: None,
            audit_report: None,
            open_sentinels: Vec::new(),
            speculate_mode: false,
            ghost_race: None,
            melange: MelangeState::default(),
            active_todos: Vec::new(),
            session_subagents: Vec::new(),
            latest_checkpoint: None,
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
        let byte_idx = self.input.floor_char_boundary(self.cursor_byte_idx());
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
        let start = self.input.floor_char_boundary(self.cursor_byte_idx());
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
        let idx = self.messages.len() - 1;
        &mut self.messages[idx]
    }

    fn fmt_size(&self, n: u64) -> String {
        if n < 1024 { format!("{n} B") }
        else if n < 1024*1024 { format!("{:.1} KB", n as f64/1024.0) }
        else { format!("{:.1} MB", n as f64/(1024.0*1024.0)) }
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
            StreamEvent::ToolCallProgress { tool, bytes, .. } => {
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
            StreamEvent::FileAttached { name, size, label, .. } => {
                let l = label.as_deref().unwrap_or(name);
                let line = format!("📎 {} ({})", l, self.fmt_size(*size));
                let m = self.ensure_assistant();
                m.tir.push(line.clone());
                self.live_status = Some(line);
            }
            StreamEvent::TodoUpdated { items } => {
                self.active_todos = items.clone();
            }
            StreamEvent::AskUser {
                id,
                question,
                options,
                multi_select,
            } => {
                self.live_status = Some("waiting for your answer".to_string());
                let m = self.ensure_assistant();
                m.tir.push(format!("❓ {question}"));
                let checked = vec![false; options.len()];
                self.modal = Some(ActiveModal::AskUser {
                    id: id.clone(),
                    question: question.clone(),
                    options: options.clone(),
                    multi_select: *multi_select,
                    cursor: 0,
                    checked,
                    custom_input: String::new(),
                });
            }
            StreamEvent::SubagentStart {
                id,
                role,
                persona,
                prompt_preview,
            } => {
                self.live_status = Some(format!("⚡ {role} · running…"));
                let m = self.ensure_assistant();
                if let Some(existing) = m.subagents.iter_mut().find(|c| c.id == *id) {
                    existing.role = role.clone();
                    existing.persona = persona.clone();
                    existing.prompt_preview = prompt_preview.clone();
                    existing.running = true;
                    existing.status = "running".to_string();
                    existing.activity = "running…".to_string();
                } else {
                    m.subagents.push(SubagentChip {
                        id: id.clone(),
                        role: role.clone(),
                        persona: persona.clone(),
                        prompt_preview: prompt_preview.clone(),
                        running: true,
                        status: "running".to_string(),
                        step: 0,
                        max_steps: 8,
                        tool_calls: 0,
                        activity: "running…".to_string(),
                        elapsed_ms: 0,
                        tir_hops: 0,
                        summary: String::new(),
                    });
                }
            }
            StreamEvent::SubagentProgress {
                id,
                role,
                status,
                step,
                max_steps,
                tir_hops,
                tool_calls,
                elapsed_ms,
                activity,
                ..
            } => {
                let is_active = status == "running" || status == "paused";
                let updated = SubagentChip {
                    id: id.clone(),
                    role: role.clone(),
                    persona: String::new(),
                    prompt_preview: String::new(),
                    running: is_active,
                    status: status.clone(),
                    step: *step,
                    max_steps: *max_steps,
                    tool_calls: *tool_calls,
                    activity: activity.clone(),
                    elapsed_ms: *elapsed_ms,
                    tir_hops: *tir_hops,
                    summary: String::new(),
                };
                self.live_status = Some(format_subagent_chip(&updated));
                let mut found = false;
                for msg in self.messages.iter_mut().rev() {
                    if let Some(existing) = msg.subagents.iter_mut().find(|c| c.id == *id) {
                        existing.role = role.clone();
                        existing.running = is_active;
                        existing.status = status.clone();
                        existing.step = *step;
                        existing.max_steps = *max_steps;
                        existing.tir_hops = *tir_hops;
                        existing.tool_calls = *tool_calls;
                        existing.elapsed_ms = *elapsed_ms;
                        existing.activity = activity.clone();
                        found = true;
                        break;
                    }
                }
                if !found {
                    let m = self.ensure_assistant();
                    m.subagents.push(updated);
                }
            }
            StreamEvent::SubagentDone {
                id,
                role,
                status,
                elapsed_ms,
                tir_hops,
                summary,
            } => {
                let updated_chip = SubagentChip {
                    id: id.clone(),
                    role: role.clone(),
                    persona: String::new(),
                    prompt_preview: String::new(),
                    running: false,
                    status: status.clone(),
                    step: 0,
                    max_steps: 0,
                    tool_calls: 0,
                    activity: status.clone(),
                    elapsed_ms: *elapsed_ms,
                    tir_hops: *tir_hops,
                    summary: summary.clone(),
                };
                self.live_status = Some(format_subagent_chip(&updated_chip));
                let mut found = false;
                for msg in self.messages.iter_mut().rev() {
                    if let Some(existing) = msg.subagents.iter_mut().find(|c| c.id == *id) {
                        existing.role = role.clone();
                        existing.running = false;
                        existing.status = status.clone();
                        existing.elapsed_ms = *elapsed_ms;
                        existing.tir_hops = *tir_hops;
                        existing.activity = status.clone();
                        existing.summary = summary.clone();
                        found = true;
                        break;
                    }
                }
                if !found {
                    let m = self.ensure_assistant();
                    m.subagents.push(updated_chip);
                }
            }
            StreamEvent::CheckpointCreated {
                session_id,
                turn_id,
                tree_hash,
                label,
            } => {
                self.latest_checkpoint = Some(LatestCheckpoint {
                    session_id: session_id.clone(),
                    turn_id: turn_id.clone(),
                    tree_hash: tree_hash.clone(),
                    label: label.clone(),
                });
                let short_hash: String = tree_hash.chars().take(8).collect();
                let hint = if label.trim().is_empty() {
                    format!("⟲ checkpoint {short_hash} · /undo restores checkpoint")
                } else {
                    format!("⟲ checkpoint {short_hash} ({label}) · /undo restores checkpoint")
                };
                let m = self.ensure_assistant();
                m.tir.push(hint);
            }
            StreamEvent::Error { message } => {
                self.live_status = None;
                self.turn_started = None;
                self.active_turn = None;
                self.push_system(format!("⚠ Error: {message}"));
            }
        }
    }

    fn apply_speculate_event(&mut self, ev: &SpeculateEvent) {
        match ev {
            SpeculateEvent::LaneStart { lane, label, .. } => {
                let race = self
                    .ghost_race
                    .get_or_insert_with(|| GhostRaceState::new_running(""));
                race.active = true;
                let entry = race.ensure_lane_mut(*lane, label);
                entry.status = "running".to_string();
                entry.short_label = GhostRaceState::lane_short_name(*lane, label);
            }
            SpeculateEvent::LaneUpdate {
                lane,
                label,
                status,
                delta_preview,
                tir_hops,
                tir_errors,
                decode_tok_s,
                verified_pass,
            } => {
                let race = self
                    .ghost_race
                    .get_or_insert_with(|| GhostRaceState::new_running(""));
                let entry = race.ensure_lane_mut(*lane, label);
                entry.status = status.clone();
                entry.verified_pass = *verified_pass;
                entry.tir_hops = *tir_hops;
                entry.tir_errors = *tir_errors;
                if *decode_tok_s > 0.0 {
                    entry.decode_tok_s = *decode_tok_s;
                }
                if !delta_preview.trim().is_empty() {
                    entry.reason = delta_preview.clone();
                }
            }
            SpeculateEvent::SpeculateDone {
                winner_lane,
                winner,
                lanes,
                elapsed_ms,
            } => {
                let race = self
                    .ghost_race
                    .get_or_insert_with(|| GhostRaceState::new_running(""));
                race.active = false;
                race.winner_lane = Some(*winner_lane);
                race.elapsed_ms = Some(*elapsed_ms);
                race.lanes = lanes
                    .iter()
                    .map(|l: &SpeculateLaneResult| GhostLaneState {
                        lane: l.lane,
                        short_label: GhostRaceState::lane_short_name(l.lane, &l.label),
                        status: l.status.clone(),
                        verified_pass: l.verified_pass,
                        tir_hops: l.tir_hops,
                        tir_errors: l.tir_errors,
                        decode_tok_s: l.decode_tok_s,
                        elapsed_ms: l.elapsed_ms,
                        reason: l.reason.clone(),
                    })
                    .collect();
                race.lanes.sort_by_key(|l| l.lane);

                self.live_status = None;
                self.turn_started = None;
                self.active_turn = None;
                self.done_flash_at = Some(Instant::now());
                if winner.decode_tok_s > 0.0 {
                    self.last_tok_s = winner.decode_tok_s;
                }

                // Promote the winning branch cleanly into the transcript.
                if !winner.content.trim().is_empty() || !winner.reasoning.trim().is_empty() {
                    let revealed = winner.content.chars().count();
                    let mut parts = vec![format!("★ {} won", winner.label)];
                    if !winner.reason.is_empty() {
                        parts.push(winner.reason.clone());
                    }
                    if winner.decode_tok_s > 0.0 {
                        parts.push(format!("{:.0} tok/s", winner.decode_tok_s));
                    }
                    parts.push(format!("{:.1}s", *elapsed_ms as f64 / 1000.0));
                    self.messages.push(Message {
                        role: Some(Role::Assistant),
                        text: winner.content.clone(),
                        thinking: if winner.reasoning.trim().is_empty() {
                            None
                        } else {
                            Some(winner.reasoning.clone())
                        },
                        footer: Some(parts.join(" · ")),
                        revealed_chars: revealed,
                        revealed_pos: revealed as f32,
                        last_delta_at: Some(Instant::now()),
                        ..Default::default()
                    });
                } else {
                    self.push_system(format!(
                        "⚠ Speculative K=4 completed without content ({}: {})",
                        winner.label, winner.reason
                    ));
                }
            }
        }
    }

    fn upsert_sentinel_case(&mut self, case: SentinelCase) {
        if case.status.eq_ignore_ascii_case("open") {
            if let Some(existing) = self.open_sentinels.iter_mut().find(|c| c.id == case.id) {
                *existing = case;
            } else {
                self.open_sentinels.insert(0, case);
            }
        } else {
            self.open_sentinels.retain(|c| c.id != case.id);
        }
        if let Some(ActiveModal::SentinelDrawer { cases, selected }) = &mut self.modal {
            *cases = self.open_sentinels.clone();
            if cases.is_empty() {
                *selected = 0;
            } else if *selected >= cases.len() {
                *selected = cases.len() - 1;
            }
        }
    }

    /// Returns `(code_alert, ledger_alert, fleet_alert)` for the 3 compact Sentinel dots.
    fn sentinel_domain_alerts(&self) -> (bool, bool, bool) {
        let mut code = false;
        let mut ledger = false;
        let mut fleet = false;
        for c in &self.open_sentinels {
            let src = c.source.to_ascii_lowercase();
            if src.contains("ledger") || src.contains("beancount") || src.contains("accounting") {
                ledger = true;
            } else if src.contains("fleet")
                || src.contains("systemd")
                || src.contains("tailscale")
                || src.contains("service")
            {
                fleet = true;
            } else {
                code = true;
            }
        }
        (code, ledger, fleet)
    }

    fn cancel_active_turn(&mut self) {
        if let Some(h) = self.active_turn.take() {
            h.abort();
        }
        if matches!(self.modal, Some(ActiveModal::AskUser { .. })) {
            self.modal = None;
        }
        if let Some(race) = &mut self.ghost_race {
            race.active = false;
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
    state.active_scope = runtime.resolve_scope(Some(session_id)).await;
    state.active_todos = runtime
        .get_session_todos(session_id)
        .await
        .unwrap_or_default();
    state.session_subagents = runtime.list_subagents(Some(session_id)).await;
    state.latest_checkpoint = runtime
        .list_checkpoints(session_id)
        .ok()
        .and_then(|cps| {
            cps.iter()
                .find(|c| !c.turn_id.starts_with("pre-restore-"))
                .or_else(|| cps.first())
                .cloned()
        })
        .map(|c| LatestCheckpoint {
            session_id: c.session_id,
            turn_id: c.turn_id,
            tree_hash: c.tree_hash,
            label: c.label,
        });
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
// Melange Localhost HTTP/1.1 Client (:8798, zero extra crate dependencies)
// ---------------------------------------------------------------------------

fn melange_host_port() -> (String, u16) {
    let raw = std::env::var("MODESTY_MELANGE_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:8798".to_string());
    let stripped = raw
        .strip_prefix("http://")
        .or_else(|| raw.strip_prefix("https://"))
        .unwrap_or(&raw);
    let authority = stripped.split('/').next().unwrap_or("127.0.0.1:8798");
    if let Some((h, p)) = authority.rsplit_once(':') {
        if let Ok(port) = p.parse::<u16>() {
            return (h.to_string(), port);
        }
    }
    (authority.to_string(), 8798)
}

fn decode_chunked_body(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let Some(rel_crlf) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_line = String::from_utf8_lossy(&raw[pos..pos + rel_crlf]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        pos += rel_crlf + 2;
        if chunk_len == 0 || pos + chunk_len > raw.len() {
            break;
        }
        out.extend_from_slice(&raw[pos..pos + chunk_len]);
        pos += chunk_len;
        if raw.get(pos..pos + 2) == Some(b"\r\n") {
            pos += 2;
        }
    }
    out
}

fn parse_http_response(raw: &[u8]) -> Option<(u16, String)> {
    let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let header_text = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = header_text.lines();
    let status_line = lines.next()?;
    let status: u16 = status_line.split_whitespace().nth(1)?.parse().ok()?;
    let mut is_chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
        }
    }
    let body_raw = &raw[header_end + 4..];
    let body_bytes = if is_chunked {
        decode_chunked_body(body_raw)
    } else {
        body_raw.to_vec()
    };
    Some((status, String::from_utf8_lossy(&body_bytes).into_owned()))
}

async fn melange_http_request(
    method: &str,
    path: &str,
    json_body: Option<&Value>,
) -> Result<(u16, Value), String> {
    let (host, port) = melange_host_port();
    let addr = format!("{host}:{port}");
    let mut stream = tokio::time::timeout(Duration::from_millis(650), TcpStream::connect(&addr))
        .await
        .map_err(|_| MELANGE_OFFLINE_REASON.to_string())?
        .map_err(|_| MELANGE_OFFLINE_REASON.to_string())?;

    let payload = json_body.map(|v| v.to_string()).unwrap_or_default();
    let req = if json_body.is_some() {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        )
    } else {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
        )
    };

    tokio::time::timeout(Duration::from_millis(650), stream.write_all(req.as_bytes()))
        .await
        .map_err(|_| MELANGE_OFFLINE_REASON.to_string())?
        .map_err(|_| MELANGE_OFFLINE_REASON.to_string())?;

    let mut buf = Vec::with_capacity(4096);
    tokio::time::timeout(Duration::from_millis(1200), stream.read_to_end(&mut buf))
        .await
        .map_err(|_| "Melange (:8798) timed out waiting for response".to_string())?
        .map_err(|_| MELANGE_OFFLINE_REASON.to_string())?;

    let (status, body_str) =
        parse_http_response(&buf).ok_or_else(|| "Malformed HTTP response from Melange".to_string())?;
    let val = serde_json::from_str::<Value>(&body_str)
        .unwrap_or_else(|_| serde_json::json!({ "raw": body_str }));
    Ok((status, val))
}

fn fidelity_plain_label(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "native" | "full" | "full recording" => "full recording".to_string(),
        "structure" | "outline" | "outline recording" => "outline recording".to_string(),
        "screen-only" | "screen_only" | "video" | "video-only" | "video-only recording" => {
            "video-only recording".to_string()
        }
        other if !other.is_empty() => other.to_string(),
        _ => "full recording".to_string(),
    }
}

async fn melange_refresh_state(state: &mut AppState) {
    let Ok((status, stores)) = melange_http_request("GET", "/api/stores", None).await else {
        state.melange.online = false;
        state.melange.playing = false;
        state.melange.offline_reason = MELANGE_OFFLINE_REASON.to_string();
        return;
    };
    if !(200..300).contains(&status) {
        state.melange.online = false;
        state.melange.playing = false;
        state.melange.offline_reason = format!("Melange (:8798) returned HTTP {status}");
        return;
    }

    state.melange.online = true;
    let arr = stores.as_array().cloned().unwrap_or_default();
    let chosen = state
        .melange
        .store_id
        .as_deref()
        .and_then(|sid| arr.iter().find(|it| it["id"].as_str() == Some(sid)))
        .or_else(|| arr.first());

    let Some(st) = chosen else {
        state.melange.store_id = None;
        state.melange.step = 0;
        state.melange.total_steps = 0;
        state.melange.seal_checked = None;
        state.melange.branch_label = "Original".to_string();
        return;
    };

    let sid = st["id"].as_str().unwrap_or("").to_string();
    let branch = st["branches"]
        .as_array()
        .and_then(|bs| bs.first())
        .and_then(|b| b["name"].as_str())
        .unwrap_or("main")
        .to_string();
    state.melange.store_id = Some(sid.clone());
    state.melange.raw_branch = branch.clone();
    state.melange.branch_label = if branch == "main" || branch == "original" {
        "Original".to_string()
    } else {
        format!("What-if: {branch}")
    };

    if let Ok((d_status, detail)) =
        melange_http_request("GET", &format!("/api/store/{sid}/branch/{branch}"), None).await
    {
        if (200..300).contains(&d_status) {
            let total = detail
                .get("steps")
                .or_else(|| detail.get("step_count"))
                .or_else(|| detail.get("length"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            state.melange.total_steps = total;
            if total == 0 {
                state.melange.step = 0;
            } else if state.melange.step == 0 || state.melange.step > total {
                state.melange.step = total;
            }
            if let Some(fid) = detail.get("fidelity").and_then(|v| v.as_str()) {
                state.melange.fidelity_label = fidelity_plain_label(fid);
            }
            state.melange.fork_step = detail
                .get("fork_step")
                .or_else(|| detail.get("split_step"))
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);
            state.melange.seal_checked = detail
                .get("seal")
                .and_then(|s| s.get("ok").or_else(|| s.get("verified")))
                .and_then(|v| v.as_bool())
                .or_else(|| detail.get("verified").and_then(|v| v.as_bool()));
            if let Some(notes) = detail.get("notes").and_then(|v| v.as_array()) {
                state.melange.note_steps = notes
                    .iter()
                    .filter_map(|n| n.get("step").and_then(|v| v.as_u64()).map(|s| s as usize))
                    .collect();
            }
        }
    }
}

async fn melange_step_to(state: &mut AppState, target_step: usize) {
    if !state.melange.online {
        state.push_system(format!("🔒 {}", state.melange.offline_reason));
        return;
    }
    if state.melange.total_steps == 0 {
        state.push_system("This recording has no steps yet.");
        return;
    }
    let clamped = target_step.clamp(1, state.melange.total_steps);
    state.melange.step = clamped;
    let Some(sid) = state.melange.store_id.clone() else {
        return;
    };
    let br = state.melange.raw_branch.clone();
    if let Ok((status, val)) = melange_http_request(
        "GET",
        &format!("/api/store/{sid}/branch/{br}/step/{clamped}"),
        None,
    )
    .await
    {
        if (200..300).contains(&status) {
            let summary = val
                .get("summary")
                .or_else(|| val.get("label"))
                .or_else(|| val.get("kind"))
                .and_then(|v| v.as_str())
                .unwrap_or("step loaded");
            state.live_status = Some(format!(
                "Melange step {}/{} · {}",
                clamped, state.melange.total_steps, summary
            ));
        }
    }
}

async fn melange_submit_prompt(state: &mut AppState, mode: MelangePromptMode, text: String) {
    let trimmed = text.trim().to_string();
    if trimmed.is_empty() {
        return;
    }
    if !state.melange.online {
        state.push_system(format!("🔒 {}", state.melange.offline_reason));
        return;
    }
    let Some(sid) = state.melange.store_id.clone() else {
        state.push_system("🔒 No recording loaded in Melange service.");
        return;
    };
    let br = state.melange.raw_branch.clone();
    let step = state.melange.step.max(1);
    match mode {
        MelangePromptMode::TryDifferently => {
            let body = serde_json::json!({
                "step": step,
                "note": trimmed,
            });
            match melange_http_request(
                "POST",
                &format!("/api/store/{sid}/branch/{br}/fork"),
                Some(&body),
            )
            .await
            {
                Ok((status, val)) if (200..300).contains(&status) => {
                    let new_br = val
                        .get("branch")
                        .and_then(|v| v.as_str())
                        .unwrap_or("what-if");
                    state.melange.raw_branch = new_br.to_string();
                    state.melange.branch_label = format!("What-if: {new_br}");
                    state.melange.fork_step = Some(step);
                    state.push_system(format!(
                        "✦ What-if '{}' created at step {step}. Saved as the first step of the What-if. The original stays on the shelf, untouched.",
                        new_br
                    ));
                }
                Ok((403, val)) => {
                    let reason = val
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("This recording does not support Try it differently.");
                    state.push_system(format!("🔒 {reason}"));
                }
                Ok((status, val)) => {
                    let msg = val
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Melange rejected request");
                    state.push_system(format!("⚠ Try it differently failed (HTTP {status}): {msg}"));
                }
                Err(e) => {
                    state.melange.online = false;
                    state.push_system(format!("🔒 {e}"));
                }
            }
        }
        MelangePromptMode::Note => {
            let body = serde_json::json!({
                "step": step,
                "text": trimmed,
            });
            match melange_http_request(
                "POST",
                &format!("/api/store/{sid}/branch/{br}/note"),
                Some(&body),
            )
            .await
            {
                Ok((status, _)) if (200..300).contains(&status) => {
                    if !state.melange.note_steps.contains(&step) {
                        state.melange.note_steps.push(step);
                    }
                    state.push_system(format!("✦ Note saved at step {step}: \"{trimmed}\""));
                }
                Ok((403, val)) => {
                    let reason = val
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Notes are locked on this recording.");
                    state.push_system(format!("🔒 {reason}"));
                }
                Ok((status, val)) => {
                    let msg = val
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Could not save note");
                    state.push_system(format!("⚠ Note failed (HTTP {status}): {msg}"));
                }
                Err(e) => {
                    state.melange.online = false;
                    state.push_system(format!("🔒 {e}"));
                }
            }
        }
    }
}

async fn melange_query_where_from(state: &mut AppState) {
    if !state.melange.online {
        state.push_system(format!("🔒 {}", state.melange.offline_reason));
        return;
    }
    let Some(sid) = state.melange.store_id.clone() else {
        state.push_system("🔒 No recording loaded in Melange service.");
        return;
    };
    let br = state.melange.raw_branch.clone();
    let step = state.melange.step.max(1);
    match melange_http_request(
        "GET",
        &format!("/api/store/{sid}/branch/{br}/wherefrom/{step}?row=0&col=0"),
        None,
    )
    .await
    {
        Ok((status, val)) if (200..300).contains(&status) => {
            let answer = val
                .get("answer")
                .or_else(|| val.get("summary"))
                .or_else(|| val.get("source"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| {
                    format!(
                        "This recording can show which step's output this is (step {step}), but did not keep which action inside the step made it."
                    )
                });
            state.push_system(format!("── Where did this come from? (step {step}) ──\n{answer}"));
        }
        Ok((403, val)) => {
            let reason = val
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("This recording cannot inspect where a word came from.");
            state.push_system(format!("🔒 {reason}"));
        }
        Ok((status, _)) => {
            state.push_system(format!(
                "⚠ Where-from lookup returned HTTP {status} for step {step}"
            ));
        }
        Err(e) => {
            state.melange.online = false;
            state.push_system(format!("🔒 {e}"));
        }
    }
}

async fn melange_query_house_rules(state: &mut AppState) {
    if !state.melange.online {
        state.push_system(format!("🔒 {}", state.melange.offline_reason));
        return;
    }
    let Some(sid) = state.melange.store_id.clone() else {
        state.push_system("🔒 No recording loaded in Melange service.");
        return;
    };
    let br = state.melange.raw_branch.clone();
    match melange_http_request("GET", &format!("/api/store/{sid}/branch/{br}"), None).await {
        Ok((status, val)) if (200..300).contains(&status) => {
            let rules = val
                .get("house_rules")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if rules.is_empty() {
                state.push_system("── House rules ──\nNo house rules are pinned on this recording.");
            } else {
                let mut out = format!("── House rules ({}) ──", rules.len());
                for r in rules {
                    let statement = r
                        .get("statement")
                        .or_else(|| r.get("rule"))
                        .or_else(|| r.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("Unnamed rule");
                    let st = r
                        .get("status")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Not checked");
                    out.push_str(&format!("\n• [{st}] {statement}"));
                }
                state.push_system(out);
            }
        }
        Ok((status, _)) => {
            state.push_system(format!("⚠ House rules check returned HTTP {status}"));
        }
        Err(e) => {
            state.melange.online = false;
            state.push_system(format!("🔒 {e}"));
        }
    }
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

    let active_scope = runtime.resolve_scope(Some(&sid)).await;
    let audit_report = runtime.effects.audit_verify().ok();
    let open_sentinels = runtime
        .list_sentinel_cases(Some("open"))
        .await
        .unwrap_or_default();

    let mut state = AppState {
        session_id: Some(sid.clone()),
        basalt: Some(runtime.basalt.fetch_status().await),
        auto_approve: runtime.effects.is_auto_approve(),
        active_model: runtime.active_model().await,
        thinking_level: runtime.active_thinking_level().await,
        active_scope,
        audit_report,
        open_sentinels,
        smooth_reveal: true,
        ..Default::default()
    };
    if is_existing {
        load_session_into_state(&mut state, &runtime, &sid).await;
    }

    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let (spec_tx, mut spec_rx) = tokio::sync::mpsc::unbounded_channel::<SpeculateEvent>();
    let mut sentinel_rx = runtime.sentinel_tx.subscribe();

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

    let mut subagent_tick = tokio::time::interval(Duration::from_millis(1200));
    subagent_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut fast_tick = tokio::time::interval(Duration::from_millis(16));
    fast_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut idle_tick = tokio::time::interval(Duration::from_millis(45));
    idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut melange_play_tick = tokio::time::interval(Duration::from_millis(650));
    melange_play_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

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
        let melange_playing = state.melange.open && state.melange.playing && state.melange.online;

        tokio::select! {
            Some(ct_ev) = ui_rx.recv() => {
                match ct_ev {
                    CtEvent::Key(key) => {
                        handle_key(&mut state, key, &runtime, &ev_tx, &spec_tx).await;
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
            Some(sev) = spec_rx.recv() => {
                state.apply_speculate_event(&sev);
                for _ in 0..16 {
                    match spec_rx.try_recv() {
                        Ok(more) => state.apply_speculate_event(&more),
                        Err(_) => break,
                    }
                }
            }
            Ok(case) = sentinel_rx.recv() => {
                state.upsert_sentinel_case(case);
            }
            _ = melange_play_tick.tick(), if melange_playing => {
                if state.melange.step < state.melange.total_steps {
                    let next = state.melange.step + 1;
                    melange_step_to(&mut state, next).await;
                } else {
                    state.melange.playing = false;
                }
            }
            _ = fast_tick.tick(), if fast_active => {
                state.advance_animation();
            }
            _ = idle_tick.tick(), if welcome_breathe => {
                state.frame_tick = state.frame_tick.wrapping_add(1);
            }
            _ = subagent_tick.tick() => {
                let modal_open = matches!(state.modal, Some(ActiveModal::Subagents { .. }));
                let any_active = state
                    .session_subagents
                    .iter()
                    .any(|s| s.status == "running" || s.status == "paused")
                    || runtime.subagents.active_count().await > 0;
                if modal_open || any_active {
                    let sid = state.session_id.as_deref();
                    state.session_subagents = runtime.list_subagents(sid).await;
                    if let Some(ActiveModal::Subagents {
                        ref mut items,
                        ref mut selected,
                        scope_all,
                        ref mut detail,
                        ..
                    }) = state.modal
                    {
                        let filter = if scope_all { None } else { sid };
                        *items = runtime.list_subagents(filter).await;
                        if items.is_empty() {
                            *selected = 0;
                            *detail = None;
                        } else {
                            if *selected >= items.len() {
                                *selected = items.len() - 1;
                            }
                            if let Some(sel) = items.get(*selected) {
                                *detail = runtime.inspect_subagent(&sel.id, 120, true).await.ok();
                            }
                        }
                    }
                }
            }
            _ = basalt_tick.tick() => {
                state.basalt = Some(runtime.basalt.fetch_status().await);
                state.audit_report = runtime.effects.audit_verify().ok();
                state.session_subagents = runtime.list_subagents(state.session_id.as_deref()).await;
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
    spec_tx: &tokio::sync::mpsc::UnboundedSender<SpeculateEvent>,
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

    // 2. Interactive modals (Model Picker / Session Switcher / Scope Switcher / Sentinel Drawer / Morning Desk).
    if let Some(mut modal) = state.modal.take() {
        match &mut modal {
            ActiveModal::SentinelDrawer { cases, selected } => match key.code {
                KeyCode::Esc => return,
                KeyCode::Up | KeyCode::Char('k') => {
                    *selected = selected.saturating_sub(1);
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if *selected + 1 < cases.len() {
                        *selected += 1;
                    }
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    if let Some(target) = cases.get(*selected).cloned() {
                        match runtime.resolve_sentinel_case(&target.id, "approved").await {
                            Ok(updated) => {
                                state.upsert_sentinel_case(updated.clone());
                                state.audit_report = runtime.effects.audit_verify().ok();
                                let note = updated
                                    .resolution_note
                                    .unwrap_or_else(|| "approved".to_string());
                                state.push_system(format!(
                                    "✓ Sentinel approved '{}': {}",
                                    target.title, note
                                ));
                            }
                            Err(e) => {
                                state.push_system(format!(
                                    "⚠ Sentinel approve failed for '{}': {e}",
                                    target.title
                                ));
                            }
                        }
                        let fresh = runtime
                            .list_sentinel_cases(Some("open"))
                            .await
                            .unwrap_or_else(|_| state.open_sentinels.clone());
                        state.open_sentinels = fresh.clone();
                        let next_sel = (*selected).min(fresh.len().saturating_sub(1));
                        state.modal = Some(ActiveModal::SentinelDrawer {
                            cases: fresh,
                            selected: next_sel,
                        });
                        return;
                    }
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::Char('d') | KeyCode::Char('D') => {
                    if let Some(target) = cases.get(*selected).cloned() {
                        match runtime.resolve_sentinel_case(&target.id, "dismissed").await {
                            Ok(updated) => {
                                state.upsert_sentinel_case(updated);
                                state.audit_report = runtime.effects.audit_verify().ok();
                                state.push_system(format!("· Sentinel dismissed '{}'", target.title));
                            }
                            Err(e) => {
                                state.push_system(format!(
                                    "⚠ Sentinel dismiss failed for '{}': {e}",
                                    target.title
                                ));
                            }
                        }
                        let fresh = runtime
                            .list_sentinel_cases(Some("open"))
                            .await
                            .unwrap_or_else(|_| state.open_sentinels.clone());
                        state.open_sentinels = fresh.clone();
                        let next_sel = (*selected).min(fresh.len().saturating_sub(1));
                        state.modal = Some(ActiveModal::SentinelDrawer {
                            cases: fresh,
                            selected: next_sel,
                        });
                        return;
                    }
                    state.modal = Some(modal);
                    return;
                }
                _ => {
                    state.modal = Some(modal);
                    return;
                }
            },
            ActiveModal::MorningDesk { snapshot, scroll } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => return,
                KeyCode::Up | KeyCode::Char('k') => {
                    *scroll = scroll.saturating_sub(1);
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    *scroll = scroll.saturating_add(1);
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::PageUp => {
                    *scroll = scroll.saturating_sub(8);
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::PageDown => {
                    *scroll = scroll.saturating_add(8);
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    *snapshot = runtime.morning_desk_snapshot();
                    *scroll = 0;
                    state.modal = Some(modal);
                    return;
                }
                _ => {
                    state.modal = Some(modal);
                    return;
                }
            },
            ActiveModal::AskUser {
                id,
                question: _,
                options,
                multi_select,
                cursor,
                checked,
                custom_input,
            } => {
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(key.code, KeyCode::Char('c'))
                {
                    let ask_id = id.clone();
                    let _ = runtime.resolve_ask_user(&ask_id, String::new(), Vec::new()).await;
                    state.cancel_active_turn();
                    return;
                }
                match key.code {
                    KeyCode::Esc => {
                        let ask_id = id.clone();
                        let _ = runtime.resolve_ask_user(&ask_id, String::new(), Vec::new()).await;
                        state.live_status = Some("continuing".to_string());
                        state.push_system("· Dismissed question");
                        return;
                    }
                    KeyCode::Up => {
                        *cursor = cursor.saturating_sub(1);
                        state.modal = Some(modal);
                        return;
                    }
                    KeyCode::Down => {
                        if *cursor < options.len() {
                            *cursor += 1;
                        }
                        state.modal = Some(modal);
                        return;
                    }
                    KeyCode::Tab => {
                        if *cursor < options.len() {
                            *cursor = options.len();
                        } else {
                            *cursor = 0;
                        }
                        state.modal = Some(modal);
                        return;
                    }
                    KeyCode::Char(' ') => {
                        if *cursor < options.len() && *multi_select {
                            if let Some(slot) = checked.get_mut(*cursor) {
                                *slot = !*slot;
                            }
                        } else if *cursor >= options.len() || options.is_empty() || !custom_input.is_empty() {
                            *cursor = options.len();
                            custom_input.push(' ');
                        }
                        state.modal = Some(modal);
                        return;
                    }
                    KeyCode::Backspace => {
                        custom_input.pop();
                        state.modal = Some(modal);
                        return;
                    }
                    KeyCode::Enter => {
                        let ask_id = id.clone();
                        let (answer, selected) = build_ask_user_submission(
                            options,
                            *multi_select,
                            *cursor,
                            checked,
                            custom_input,
                        );
                        let display = if !answer.is_empty() {
                            answer.clone()
                        } else if !selected.is_empty() {
                            selected.join(", ")
                        } else {
                            "(empty)".to_string()
                        };
                        let resolved = runtime
                            .resolve_ask_user(&ask_id, answer, selected)
                            .await;
                        state.live_status = Some("continuing".to_string());
                        let m = state.ensure_assistant();
                        if resolved {
                            m.tir.push(format!("✓ Answered: {display}"));
                        } else {
                            m.tir.push(format!("⚠ Answer timed out before submit: {display}"));
                        }
                        return;
                    }
                    KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                        *cursor = options.len();
                        custom_input.push(c);
                        state.modal = Some(modal);
                        return;
                    }
                    _ => {
                        state.modal = Some(modal);
                        return;
                    }
                }
            }
            ActiveModal::BackgroundTasks {
                tasks,
                selected,
                output_preview,
                output_scroll,
            } => match key.code {
                KeyCode::Esc => return,
                KeyCode::Up => {
                    *selected = selected.saturating_sub(1);
                    *output_scroll = 0;
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::Down => {
                    if *selected + 1 < tasks.len() {
                        *selected += 1;
                        *output_scroll = 0;
                    }
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::PageUp => {
                    *output_scroll = output_scroll.saturating_sub(6);
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::PageDown => {
                    *output_scroll = output_scroll.saturating_add(6);
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::Enter => {
                    if let Some(target) = tasks.get(*selected).cloned() {
                        match runtime.read_bg_task_output(&target.id, 40).await {
                            Ok(out) => {
                                *output_preview = Some(out);
                                *output_scroll = 0;
                            }
                            Err(e) => {
                                state.push_system(format!(
                                    "⚠ Failed to read output for {}: {e}",
                                    short_id(&target.id)
                                ));
                            }
                        }
                        *tasks = runtime.list_bg_tasks().await;
                        if !tasks.is_empty() && *selected >= tasks.len() {
                            *selected = tasks.len() - 1;
                        }
                    }
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::Char('k') | KeyCode::Char('K') => {
                    if let Some(target) = tasks.get(*selected).cloned() {
                        match runtime.kill_bg_task(&target.id).await {
                            Ok(info) => {
                                state.push_system(format!(
                                    "✗ Killed background task {} ({}) [{}]",
                                    short_id(&info.id),
                                    info.label,
                                    info.status
                                ));
                                state.audit_report = runtime.effects.audit_verify().ok();
                                if output_preview
                                    .as_ref()
                                    .is_some_and(|o| o.id == target.id)
                                {
                                    *output_preview = runtime
                                        .read_bg_task_output(&target.id, 40)
                                        .await
                                        .ok();
                                }
                            }
                            Err(e) => {
                                state.push_system(format!(
                                    "⚠ Kill failed for {}: {e}",
                                    short_id(&target.id)
                                ));
                            }
                        }
                        *tasks = runtime.list_bg_tasks().await;
                        if tasks.is_empty() {
                            *selected = 0;
                        } else if *selected >= tasks.len() {
                            *selected = tasks.len() - 1;
                        }
                    }
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    *tasks = runtime.list_bg_tasks().await;
                    if tasks.is_empty() {
                        *selected = 0;
                        *output_preview = None;
                    } else {
                        if *selected >= tasks.len() {
                            *selected = tasks.len() - 1;
                        }
                        if output_preview.is_some() {
                            if let Some(target) = tasks.get(*selected) {
                                *output_preview = runtime
                                    .read_bg_task_output(&target.id, 40)
                                    .await
                                    .ok();
                            }
                        }
                    }
                    state.modal = Some(modal);
                    return;
                }
                _ => {
                    state.modal = Some(modal);
                    return;
                }
            },
            ActiveModal::Subagents {
                items,
                selected,
                scope_all,
                detail,
                tab,
                scroll,
                input_mode,
                input_buf,
            } => {
                // Input capture mode (steer / quick spawn)
                if !matches!(input_mode, SubagentModalInput::None) {
                    match key.code {
                        KeyCode::Esc => {
                            *input_mode = SubagentModalInput::None;
                            input_buf.clear();
                        }
                        KeyCode::Backspace => {
                            input_buf.pop();
                        }
                        KeyCode::Enter => {
                            let val = std::mem::take(input_buf);
                            let trimmed = val.trim().to_string();
                            let mode_taken = std::mem::replace(input_mode, SubagentModalInput::None);
                            match mode_taken {
                                SubagentModalInput::Steer { interrupt } => {
                                    if !trimmed.is_empty() {
                                        let (force_int, clean_msg) =
                                            if let Some(rest) = trimmed.strip_prefix('!') {
                                                (true, rest.trim().to_string())
                                            } else {
                                                (interrupt, trimmed)
                                            };
                                        if let Some(target) = items.get(*selected).cloned() {
                                            match runtime
                                                .steer_subagent(
                                                    &target.id,
                                                    "human",
                                                    &clean_msg,
                                                    force_int,
                                                    None,
                                                    Some(ev_tx.clone()),
                                                )
                                                .await
                                            {
                                                Ok((resumed, info)) => {
                                                    let verb = if resumed {
                                                        "Resumed"
                                                    } else if force_int {
                                                        "Interrupted & steered"
                                                    } else {
                                                        "Steered"
                                                    };
                                                    state.push_system(format!(
                                                        "↗ {verb} {} ({})",
                                                        info.role, info.id
                                                    ));
                                                    let filter = if *scope_all {
                                                        None
                                                    } else {
                                                        state.session_id.as_deref()
                                                    };
                                                    *items = runtime.list_subagents(filter).await;
                                                    *detail = runtime
                                                        .inspect_subagent(&target.id, 120, true)
                                                        .await
                                                        .ok();
                                                    state.session_subagents = runtime
                                                        .list_subagents(state.session_id.as_deref())
                                                        .await;
                                                }
                                                Err(e) => {
                                                    state.push_system(format!(
                                                        "⚠ Steer failed: {e}"
                                                    ));
                                                }
                                            }
                                        }
                                    }
                                }
                                SubagentModalInput::SpawnRole => {
                                    let role = if trimmed.is_empty() {
                                        "research".to_string()
                                    } else {
                                        trimmed
                                    };
                                    *input_mode = SubagentModalInput::SpawnPrompt { role };
                                }
                                SubagentModalInput::SpawnPrompt { role } => {
                                    if !trimmed.is_empty() {
                                        let sid = state.session_id.clone().unwrap_or_default();
                                        let req = SubagentSpawnRequest {
                                            parent_session_id: sid,
                                            role: role.clone(),
                                            persona: role.clone(),
                                            prompt: trimmed,
                                            context: None,
                                            read_only: None,
                                            max_steps: 8,
                                            execution_timeout_secs: 300,
                                            model: None,
                                            thinking_level: None,
                                            allowed_tools: None,
                                            cwd: None,
                                        };
                                        match runtime
                                            .spawn_subagent_direct(req, Some(ev_tx.clone()))
                                            .await
                                        {
                                            Ok(info) => {
                                                state.push_system(format!(
                                                    "⚡ Spawned subagent {} ({})",
                                                    info.role, info.id
                                                ));
                                                let filter = if *scope_all {
                                                    None
                                                } else {
                                                    state.session_id.as_deref()
                                                };
                                                *items = runtime.list_subagents(filter).await;
                                                *selected = items
                                                    .iter()
                                                    .position(|i| i.id == info.id)
                                                    .unwrap_or(0);
                                                *detail = runtime
                                                    .inspect_subagent(&info.id, 120, true)
                                                    .await
                                                    .ok();
                                                state.session_subagents = runtime
                                                    .list_subagents(state.session_id.as_deref())
                                                    .await;
                                            }
                                            Err(e) => {
                                                state.push_system(format!(
                                                    "⚠ Spawn failed: {e}"
                                                ));
                                            }
                                        }
                                    }
                                }
                                SubagentModalInput::None => {}
                            }
                        }
                        KeyCode::Char(c) => {
                            input_buf.push(c);
                        }
                        _ => {}
                    }
                    state.modal = Some(modal);
                    return;
                }

                match key.code {
                    KeyCode::Esc => return,
                    KeyCode::Up | KeyCode::Char('k') => {
                        if *selected > 0 {
                            *selected -= 1;
                            *scroll = 0;
                            if let Some(sel) = items.get(*selected) {
                                *detail = runtime.inspect_subagent(&sel.id, 120, true).await.ok();
                            }
                        }
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if *selected + 1 < items.len() {
                            *selected += 1;
                            *scroll = 0;
                            if let Some(sel) = items.get(*selected) {
                                *detail = runtime.inspect_subagent(&sel.id, 120, true).await.ok();
                            }
                        }
                    }
                    KeyCode::Char('1') => {
                        *tab = 0;
                        *scroll = 0;
                    }
                    KeyCode::Char('2') => {
                        *tab = 1;
                        *scroll = 0;
                    }
                    KeyCode::Char('3') => {
                        *tab = 2;
                        *scroll = 0;
                    }
                    KeyCode::Tab => {
                        *tab = (*tab + 1) % 3;
                        *scroll = 0;
                    }
                    KeyCode::PageUp => {
                        *scroll = scroll.saturating_sub(8);
                    }
                    KeyCode::PageDown => {
                        *scroll = scroll.saturating_add(8);
                    }
                    KeyCode::Char('s') | KeyCode::Enter => {
                        if !items.is_empty() {
                            *input_mode = SubagentModalInput::Steer { interrupt: false };
                            input_buf.clear();
                        }
                    }
                    KeyCode::Char('i') | KeyCode::Char('I') => {
                        if !items.is_empty() {
                            *input_mode = SubagentModalInput::Steer { interrupt: true };
                            input_buf.clear();
                        }
                    }
                    KeyCode::Char('n') | KeyCode::Char('N') => {
                        *input_mode = SubagentModalInput::SpawnRole;
                        input_buf.clear();
                    }
                    KeyCode::Char('p') | KeyCode::Char('P') => {
                        if let Some(target) = items.get(*selected).cloned() {
                            let ctrl = if target.status == "paused" {
                                "resume"
                            } else {
                                "pause"
                            };
                            match runtime
                                .control_subagent(&target.id, ctrl, Some(ev_tx))
                                .await
                            {
                                Ok(info) => {
                                    state.push_system(format!(
                                        "◈ Subagent {} ({}) → {}",
                                        info.role, info.id, info.status
                                    ));
                                }
                                Err(e) => {
                                    state.push_system(format!("⚠ {e}"));
                                }
                            }
                            let filter = if *scope_all {
                                None
                            } else {
                                state.session_id.as_deref()
                            };
                            *items = runtime.list_subagents(filter).await;
                            *detail = runtime.inspect_subagent(&target.id, 120, true).await.ok();
                            state.session_subagents =
                                runtime.list_subagents(state.session_id.as_deref()).await;
                        }
                    }
                    KeyCode::Char('x') | KeyCode::Char('X') => {
                        if let Some(target) = items.get(*selected).cloned() {
                            match runtime
                                .control_subagent(&target.id, "stop", Some(ev_tx))
                                .await
                            {
                                Ok(info) => {
                                    state.push_system(format!(
                                        "■ Graceful stop requested for {} ({})",
                                        info.role, info.id
                                    ));
                                }
                                Err(e) => {
                                    state.push_system(format!("⚠ {e}"));
                                }
                            }
                            let filter = if *scope_all {
                                None
                            } else {
                                state.session_id.as_deref()
                            };
                            *items = runtime.list_subagents(filter).await;
                            *detail = runtime.inspect_subagent(&target.id, 120, true).await.ok();
                        }
                    }
                    KeyCode::Char('K') | KeyCode::Delete => {
                        if let Some(target) = items.get(*selected).cloned() {
                            match runtime
                                .control_subagent(&target.id, "kill", Some(ev_tx))
                                .await
                            {
                                Ok(info) => {
                                    state.push_system(format!(
                                        "✗ Killed subagent {} ({})",
                                        info.role, info.id
                                    ));
                                }
                                Err(e) => {
                                    state.push_system(format!("⚠ {e}"));
                                }
                            }
                            let filter = if *scope_all {
                                None
                            } else {
                                state.session_id.as_deref()
                            };
                            *items = runtime.list_subagents(filter).await;
                            if items.is_empty() {
                                *selected = 0;
                                *detail = None;
                            } else {
                                if *selected >= items.len() {
                                    *selected = items.len() - 1;
                                }
                                if let Some(sel) = items.get(*selected) {
                                    *detail =
                                        runtime.inspect_subagent(&sel.id, 120, true).await.ok();
                                }
                            }
                            state.session_subagents =
                                runtime.list_subagents(state.session_id.as_deref()).await;
                        }
                    }
                    KeyCode::Char('f') | KeyCode::Char('F') => {
                        *scope_all = !*scope_all;
                        *selected = 0;
                        *scroll = 0;
                        let filter = if *scope_all {
                            None
                        } else {
                            state.session_id.as_deref()
                        };
                        *items = runtime.list_subagents(filter).await;
                        *detail = if let Some(sel) = items.first() {
                            runtime.inspect_subagent(&sel.id, 120, true).await.ok()
                        } else {
                            None
                        };
                    }
                    KeyCode::Char('r') | KeyCode::Char('R') => {
                        let filter = if *scope_all {
                            None
                        } else {
                            state.session_id.as_deref()
                        };
                        *items = runtime.list_subagents(filter).await;
                        if items.is_empty() {
                            *selected = 0;
                            *detail = None;
                        } else {
                            if *selected >= items.len() {
                                *selected = items.len() - 1;
                            }
                            if let Some(sel) = items.get(*selected) {
                                *detail = runtime.inspect_subagent(&sel.id, 120, true).await.ok();
                            }
                        }
                    }
                    _ => {}
                }
                state.modal = Some(modal);
                return;
            }
            _ => {}
        }

        match key.code {
            KeyCode::Esc => return,
            KeyCode::Up | KeyCode::Char('k') => {
                match &mut modal {
                    ActiveModal::ModelPicker { selected, .. }
                    | ActiveModal::SessionPicker { selected, .. }
                    | ActiveModal::ScopePicker { selected, .. } => {
                        *selected = selected.saturating_sub(1);
                    }
                    _ => {}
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
                    ActiveModal::ScopePicker { scopes, selected } => {
                        if *selected + 1 < scopes.len() {
                            *selected += 1;
                        }
                    }
                    _ => {}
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
                    ActiveModal::ScopePicker { scopes, selected } => {
                        if let Some(sc) = scopes.get(selected) {
                            apply_scope_selection(state, runtime, &sc.name).await;
                        }
                    }
                    _ => {}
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
            KeyCode::Char('S')
            | KeyCode::Char('s')
                if matches!(key.code, KeyCode::Char('S'))
                    || key.modifiers.contains(KeyModifiers::SHIFT) =>
            {
                state.speculate_mode = !state.speculate_mode;
                state.push_system(format!(
                    "⚡ Speculative K=4 Ghost Race mode {}",
                    if state.speculate_mode {
                        "ON ([Spec ×4] — prompts dispatch 4 concurrent Basalt lanes)"
                    } else {
                        "OFF (single-lane mode)"
                    }
                ));
                return;
            }
            KeyCode::Char('s') => {
                open_session_picker(state, runtime).await;
                return;
            }
            KeyCode::Char('g') | KeyCode::Char('G') => {
                open_scope_picker(state, runtime);
                return;
            }
            KeyCode::Char('r') | KeyCode::Char('R') => {
                if state.melange.open && state.melange.focused {
                    state.melange.open = false;
                    state.melange.focused = false;
                    state.melange.playing = false;
                    state.melange.prompt_mode = None;
                    state.melange.prompt_input.clear();
                } else {
                    state.melange.open = true;
                    state.melange.focused = true;
                    melange_refresh_state(state).await;
                }
                return;
            }
            KeyCode::Char('e') | KeyCode::Char('E') => {
                open_sentinel_drawer(state, runtime).await;
                return;
            }
            KeyCode::Char('d') | KeyCode::Char('D') => {
                open_morning_desk(state, runtime);
                return;
            }
            KeyCode::Char('f') | KeyCode::Char('F') => {
                open_subagents_modal(state, runtime, false).await;
                return;
            }
            KeyCode::Char('b') => {
                state.sidebar_visible = !state.sidebar_visible;
                return;
            }
            KeyCode::Char('n') => {
                let id = runtime.create_session().await;
                state.session_id = Some(id.clone());
                state.active_scope = runtime.resolve_scope(Some(&id)).await;
                state.active_todos.clear();
                state.latest_checkpoint = None;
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
            KeyCode::Char('w') => {
                state.delete_word_back();
                return;
            }
            KeyCode::Char('l') => {
                state.messages.clear();
                state.scroll = 0;
                return;
            }
            KeyCode::Char('j') => {
                state.insert_char('\n');
                return;
            }
            _ => {}
        }
    }

    // 4. Focused Melange Recording Ribbon captures transport & action keys cleanly.
    if state.melange.open && state.melange.focused {
        handle_melange_key(state, key).await;
        return;
    }

    // 5. Standard keys & editing.
    match key.code {
        KeyCode::Esc => {
            if state.is_streaming() {
                state.cancel_active_turn();
            } else if !state.input.is_empty() {
                state.clear_input();
            } else if state.ghost_race.is_some() {
                state.ghost_race = None;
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
                handle_command(state, &input, runtime, ev_tx, spec_tx).await;
            } else if state.speculate_mode {
                launch_speculate_turn(state, &input, runtime, ev_tx, spec_tx).await;
            } else {
                if state.is_streaming() {
                    state.live_status = Some("busy — press Esc to cancel active turn".to_string());
                    state.input = input;
                    state.cursor = state.input.chars().count();
                    return;
                }
                state.ghost_race = None;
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

async fn handle_melange_key(state: &mut AppState, key: KeyEvent) {
    // Inline prompt inside Melange ribbon (for `i` Try it differently / `n` Note)
    if let Some(mode) = state.melange.prompt_mode {
        match key.code {
            KeyCode::Esc => {
                state.melange.prompt_mode = None;
                state.melange.prompt_input.clear();
            }
            KeyCode::Enter => {
                let text = std::mem::take(&mut state.melange.prompt_input);
                state.melange.prompt_mode = None;
                melange_submit_prompt(state, mode, text).await;
            }
            KeyCode::Backspace => {
                state.melange.prompt_input.pop();
            }
            KeyCode::Char(c) => {
                state.melange.prompt_input.push(c);
            }
            _ => {}
        }
        return;
    }

    match key.code {
        KeyCode::Esc => {
            state.melange.open = false;
            state.melange.focused = false;
            state.melange.playing = false;
        }
        KeyCode::Tab => {
            // Return typing focus to chat prompt while keeping ribbon visible.
            state.melange.focused = false;
        }
        KeyCode::Char(' ') => {
            if !state.melange.online {
                state.push_system(format!("🔒 {}", state.melange.offline_reason));
            } else if state.melange.total_steps == 0 {
                state.push_system("This recording has no steps yet.");
            } else {
                state.melange.playing = !state.melange.playing;
                if state.melange.playing && state.melange.step >= state.melange.total_steps {
                    state.melange.step = 1;
                }
            }
        }
        KeyCode::Left => {
            state.melange.playing = false;
            let delta = if key.modifiers.contains(KeyModifiers::SHIFT) {
                10
            } else {
                1
            };
            let target = state.melange.step.saturating_sub(delta).max(1);
            melange_step_to(state, target).await;
        }
        KeyCode::Right => {
            state.melange.playing = false;
            let delta = if key.modifiers.contains(KeyModifiers::SHIFT) {
                10
            } else {
                1
            };
            let target = state
                .melange
                .step
                .saturating_add(delta)
                .min(state.melange.total_steps.max(1));
            melange_step_to(state, target).await;
        }
        KeyCode::Char('i') | KeyCode::Char('I') => {
            if !state.melange.online {
                state.push_system(format!("🔒 {}", state.melange.offline_reason));
            } else if state.melange.seal_checked == Some(false) {
                state.push_system(format!("🔒 {SEAL_BROKEN_BANNER}"));
            } else {
                state.melange.playing = false;
                state.melange.prompt_input.clear();
                state.melange.prompt_mode = Some(MelangePromptMode::TryDifferently);
            }
        }
        KeyCode::Char('n') | KeyCode::Char('N') => {
            if !state.melange.online {
                state.push_system(format!("🔒 {}", state.melange.offline_reason));
            } else {
                state.melange.playing = false;
                state.melange.prompt_input.clear();
                state.melange.prompt_mode = Some(MelangePromptMode::Note);
            }
        }
        KeyCode::Char('w') | KeyCode::Char('W') => {
            melange_query_where_from(state).await;
        }
        KeyCode::Char('g') | KeyCode::Char('G') => {
            melange_query_house_rules(state).await;
        }
        _ => {}
    }
}

async fn apply_scope_selection(
    state: &mut AppState,
    runtime: &Arc<ModestyRuntime>,
    scope_name: &str,
) {
    let target = if scope_name.eq_ignore_ascii_case("default") {
        None
    } else {
        Some(scope_name)
    };
    match runtime
        .set_active_scope(target, state.session_id.as_deref())
        .await
    {
        Ok(resolved) => {
            state.active_scope = resolved.clone();
            match resolved {
                Some(def) => {
                    let lock_note = if def.no_rsi_export {
                        " 🔒 No-Export (RSI training export locked)"
                    } else {
                        ""
                    };
                    let mut msg = format!(
                        "✦ Switched scope → [{}]{} · bank: {}",
                        def.label, lock_note, def.hindsight_bank
                    );
                    if let Some(reason) = def.locked_reason {
                        msg.push_str(&format!("\n  {reason}"));
                    }
                    state.push_system(msg);
                }
                None => {
                    state.push_system("✦ Switched scope → [Default]");
                }
            }
        }
        Err(e) => {
            state.push_system(format!("⚠ Scope switch failed: {e}"));
        }
    }
}

async fn launch_speculate_turn(
    state: &mut AppState,
    prompt: &str,
    runtime: &Arc<ModestyRuntime>,
    ev_tx: &tokio::sync::mpsc::UnboundedSender<StreamEvent>,
    spec_tx: &tokio::sync::mpsc::UnboundedSender<SpeculateEvent>,
) {
    if state.is_streaming() {
        state.live_status = Some("busy — press Esc to cancel active turn".to_string());
        state.input = prompt.to_string();
        state.cursor = state.input.chars().count();
        return;
    }
    state.push_user(prompt);
    state.send_pulse_at = Some(Instant::now());
    state.live_status = Some("speculating K=4".to_string());
    state.turn_started = Some(Instant::now());
    state.ghost_race = Some(GhostRaceState::new_running(prompt));

    let sid = match state.session_id.clone() {
        Some(id) => id,
        None => {
            let id = runtime.create_session().await;
            state.session_id = Some(id.clone());
            id
        }
    };
    let rt = runtime.clone();
    let prompt_owned = prompt.to_string();
    let stx = spec_tx.clone();
    let etx = ev_tx.clone();
    state.active_turn = Some(tokio::spawn(async move {
        if let Err(e) = rt
            .speculate_k_branches(Some(&sid), &prompt_owned, 4, stx)
            .await
        {
            let _ = etx.send(StreamEvent::Error {
                message: format!("Speculate K=4 failed: {e}"),
            });
        }
    }));
}

fn format_audit_verify_report(report: &AuditVerifyReport) -> String {
    let short_head: String = report.head_hash.chars().take(16).collect();
    if report.ok {
        let legacy = if report.legacy_unhashed > 0 {
            format!(" ({} legacy unhashed)", report.legacy_unhashed)
        } else {
            String::new()
        };
        format!(
            "✓ Audit Seal Checked — {}/{} entries verified{} · SHA-256 head: {}",
            report.verified, report.total, legacy, short_head
        )
    } else {
        let broken = match (report.broken_rowid, report.broken_id.as_deref()) {
            (Some(row), Some(id)) => format!(" at row {row} (id {})", short_id(id)),
            (Some(row), None) => format!(" at row {row}"),
            _ => String::new(),
        };
        format!(
            "⚠ AUDIT SEAL BROKEN{broken} — {}/{} verified · head: {}\n  {}\n  {}",
            report.verified, report.total, short_head, report.message, SEAL_BROKEN_BANNER
        )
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

fn open_scope_picker(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    let scopes = runtime.scopes().list();
    let cur_name = state
        .active_scope
        .as_ref()
        .map(|s| s.name.as_str())
        .unwrap_or("default");
    let selected = scopes
        .iter()
        .position(|s| s.name.eq_ignore_ascii_case(cur_name))
        .unwrap_or(0);
    state.modal = Some(ActiveModal::ScopePicker { scopes, selected });
}

async fn open_sentinel_drawer(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    let cases = runtime
        .list_sentinel_cases(Some("open"))
        .await
        .unwrap_or_else(|_| state.open_sentinels.clone());
    state.open_sentinels = cases.clone();
    state.modal = Some(ActiveModal::SentinelDrawer { cases, selected: 0 });
}

fn open_morning_desk(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    let snapshot = runtime.morning_desk_snapshot();
    state.modal = Some(ActiveModal::MorningDesk {
        snapshot,
        scroll: 0,
    });
}

async fn open_bg_tasks_modal(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    let tasks = runtime.list_bg_tasks().await;
    state.modal = Some(ActiveModal::BackgroundTasks {
        tasks,
        selected: 0,
        output_preview: None,
        output_scroll: 0,
    });
}

async fn open_subagents_modal(
    state: &mut AppState,
    runtime: &Arc<ModestyRuntime>,
    scope_all: bool,
) {
    let filter = if scope_all {
        None
    } else {
        state.session_id.as_deref()
    };
    let mut items = runtime.list_subagents(filter).await;
    let mut effective_all = scope_all;
    if items.is_empty() && !scope_all {
        let all_items = runtime.list_subagents(None).await;
        if !all_items.is_empty() {
            items = all_items;
            effective_all = true;
        }
    }
    let detail = if let Some(first) = items.first() {
        runtime.inspect_subagent(&first.id, 120, true).await.ok()
    } else {
        None
    };
    state.modal = Some(ActiveModal::Subagents {
        items,
        selected: 0,
        scope_all: effective_all,
        detail,
        tab: 0,
        scroll: 0,
        input_mode: SubagentModalInput::None,
        input_buf: String::new(),
    });
}

fn build_ask_user_submission(
    options: &[String],
    multi_select: bool,
    cursor: usize,
    checked: &[bool],
    custom_input: &str,
) -> (String, Vec<String>) {
    let custom = custom_input.trim();
    if multi_select {
        let mut selected: Vec<String> = options
            .iter()
            .enumerate()
            .filter_map(|(i, opt)| {
                checked
                    .get(i)
                    .copied()
                    .unwrap_or(false)
                    .then(|| opt.clone())
            })
            .collect();
        if selected.is_empty() && custom.is_empty() {
            if let Some(opt) = options.get(cursor) {
                selected.push(opt.clone());
            }
        }
        let answer = if !custom.is_empty() {
            custom.to_string()
        } else {
            selected.join(", ")
        };
        (answer, selected)
    } else if cursor >= options.len() || options.is_empty() {
        (custom.to_string(), Vec::new())
    } else if !custom.is_empty() {
        (custom.to_string(), Vec::new())
    } else if let Some(opt) = options.get(cursor) {
        (opt.clone(), vec![opt.clone()])
    } else {
        (String::new(), Vec::new())
    }
}

fn handle_undo_command(state: &mut AppState, arg: Option<&str>, runtime: &Arc<ModestyRuntime>) {
    let Some(sid) = state.session_id.clone() else {
        state.push_system("No active session.");
        return;
    };
    let checkpoints = match runtime.list_checkpoints(&sid) {
        Ok(list) => list,
        Err(e) => {
            state.push_system(format!("⚠ /undo failed to list checkpoints: {e}"));
            return;
        }
    };
    if checkpoints.is_empty() {
        state.push_system("No workspace checkpoints recorded for this session yet.");
        return;
    }

    let trimmed = arg.map(|s| s.trim()).filter(|s| !s.is_empty());
    if matches!(trimmed, Some("list") | Some("ls")) {
        let mut out = format!("── Checkpoints for #{} ({}) ──", short_id(&sid), checkpoints.len());
        for cp in &checkpoints {
            let short_tree: String = cp.tree_hash.chars().take(12).collect();
            out.push_str(&format!(
                "\n• {} · tree {} · {}",
                cp.turn_id, short_tree, cp.ref_name
            ));
        }
        out.push_str("\nRun `/undo` to restore the latest checkpoint or `/undo <turn_id>`.");
        state.push_system(out);
        return;
    }

    let target_turn_id = if let Some(explicit) = trimmed {
        explicit.to_string()
    } else if let Some(latest) = state
        .latest_checkpoint
        .as_ref()
        .filter(|cp| cp.session_id == sid)
        .filter(|cp| checkpoints.iter().any(|c| c.turn_id == cp.turn_id))
    {
        latest.turn_id.clone()
    } else if let Some(cp) = checkpoints
        .iter()
        .find(|c| !c.turn_id.starts_with("pre-restore-"))
        .or_else(|| checkpoints.first())
    {
        cp.turn_id.clone()
    } else {
        state.push_system("No restorable workspace checkpoint found.");
        return;
    };

    match runtime.restore_checkpoint(&sid, &target_turn_id) {
        Ok(res) => {
            let backup = res.backup_ref.as_deref().unwrap_or("(none)");
            let short_tree: String = res.tree_hash.chars().take(12).collect();
            let mut msg = format!(
                "⟲ Restored checkpoint '{}' · tree {short_tree}\n  Backup ref: {backup}",
                res.turn_id
            );
            if checkpoints.len() > 1 {
                msg.push_str(&format!(
                    "\n  ({} checkpoints available — use `/undo list` or `/undo <turn_id>`)",
                    checkpoints.len()
                ));
            }
            state.latest_checkpoint = Some(LatestCheckpoint {
                session_id: res.session_id,
                turn_id: res.turn_id,
                tree_hash: res.tree_hash,
                label: "restored".to_string(),
            });
            state.audit_report = runtime.effects.audit_verify().ok();
            state.push_system(msg);
        }
        Err(e) => {
            state.push_system(format!("⚠ /undo restore failed for '{target_turn_id}': {e}"));
        }
    }
}

async fn handle_command(
    state: &mut AppState,
    cmd: &str,
    runtime: &Arc<ModestyRuntime>,
    ev_tx: &tokio::sync::mpsc::UnboundedSender<StreamEvent>,
    spec_tx: &tokio::sync::mpsc::UnboundedSender<SpeculateEvent>,
) {
    let parts: Vec<&str> = cmd.splitn(2, ' ').collect();
    let head = parts[0].to_lowercase();
    match head.as_str() {
        "/quit" | "/exit" => state.should_quit = true,
        "/clear" => {
            state.messages.clear();
            state.ghost_race = None;
            state.scroll = 0;
        }
        "/new" => {
            let id = runtime.create_session().await;
            state.session_id = Some(id.clone());
            state.active_scope = runtime.resolve_scope(Some(&id)).await;
            state.active_todos.clear();
            state.latest_checkpoint = None;
            state.messages.clear();
            state.ghost_race = None;
            state.scroll = 0;
            state.push_system(format!("── New session {} ──", short_id(&id)));
        }
        "/tasks" | "/bg" => open_bg_tasks_modal(state, runtime).await,
        "/agents" | "/subagents" | "/fleet" => open_subagents_modal(state, runtime, false).await,
        "/spawn" => {
            let arg = parts.get(1).map(|s| s.trim()).unwrap_or("");
            if arg.is_empty() {
                open_subagents_modal(state, runtime, false).await;
            } else {
                let mut sp = arg.splitn(2, ' ');
                let role = sp.next().unwrap_or("research").trim().to_string();
                let prompt = sp.next().unwrap_or("").trim().to_string();
                if prompt.is_empty() {
                    state.push_system("Usage: /spawn <role> <prompt> (e.g. /spawn research inspect crates/modesty-core)");
                } else {
                    let sid = state.session_id.clone().unwrap_or_default();
                    let req = SubagentSpawnRequest {
                        parent_session_id: sid,
                        role: role.clone(),
                        persona: role,
                        prompt,
                        context: None,
                        read_only: None,
                        max_steps: 8,
                        execution_timeout_secs: 300,
                        model: None,
                        thinking_level: None,
                        allowed_tools: None,
                        cwd: None,
                    };
                    match runtime.spawn_subagent_direct(req, Some(ev_tx.clone())).await {
                        Ok(info) => {
                            state.session_subagents =
                                runtime.list_subagents(state.session_id.as_deref()).await;
                            state.push_system(format!(
                                "⚡ Spawned subagent {} ({}) — press Ctrl+F to watch & steer live",
                                info.role, info.id
                            ));
                        }
                        Err(e) => state.push_system(format!("⚠ Spawn failed: {e}")),
                    }
                }
            }
        }
        "/steer" => {
            let arg = parts.get(1).map(|s| s.trim()).unwrap_or("");
            let mut sp = arg.splitn(2, ' ');
            let target_key = sp.next().unwrap_or("").trim();
            let raw_msg = sp.next().unwrap_or("").trim();
            if target_key.is_empty() || raw_msg.is_empty() {
                state.push_system(
                    "Usage: /steer <id-or-role> [!now] <instruction>  (or press Ctrl+F for interactive steering)",
                );
            } else {
                let (interrupt, msg) = if let Some(rest) = raw_msg.strip_prefix("!now ") {
                    (true, rest.trim())
                } else if let Some(rest) = raw_msg.strip_prefix('!') {
                    (true, rest.trim())
                } else {
                    (false, raw_msg)
                };
                let all = runtime.list_subagents(state.session_id.as_deref()).await;
                let resolved_id = all
                    .iter()
                    .find(|s| {
                        s.id.eq_ignore_ascii_case(target_key)
                            || s.id.starts_with(target_key)
                            || s.role.eq_ignore_ascii_case(target_key)
                    })
                    .map(|s| s.id.clone())
                    .unwrap_or_else(|| target_key.to_string());
                match runtime
                    .steer_subagent(&resolved_id, "human", msg, interrupt, None, Some(ev_tx.clone()))
                    .await
                {
                    Ok((resumed, info)) => {
                        state.session_subagents =
                            runtime.list_subagents(state.session_id.as_deref()).await;
                        let verb = if resumed {
                            "Resumed"
                        } else if interrupt {
                            "Interrupted & steered"
                        } else {
                            "Steered"
                        };
                        state.push_system(format!("↗ {verb} {} ({})", info.role, info.id));
                    }
                    Err(e) => state.push_system(format!("⚠ Steer failed: {e}")),
                }
            }
        }
        "/undo" => handle_undo_command(state, parts.get(1).copied(), runtime),
        "/sessions" => open_session_picker(state, runtime).await,
        "/scope" => {
            if let Some(arg) = parts.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                apply_scope_selection(state, runtime, arg).await;
            } else {
                open_scope_picker(state, runtime);
            }
        }
        "/speculate" => {
            if let Some(prompt) = parts.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                launch_speculate_turn(state, prompt, runtime, ev_tx, spec_tx).await;
            } else {
                state.speculate_mode = !state.speculate_mode;
                state.push_system(format!(
                    "⚡ Speculative K=4 Ghost Race mode {} (or pass /speculate <prompt>)",
                    if state.speculate_mode { "ON" } else { "OFF" }
                ));
            }
        }
        "/sentinels" | "/sentinel" => open_sentinel_drawer(state, runtime).await,
        "/morning" | "/desk" => open_morning_desk(state, runtime),
        "/melange" | "/replay" => {
            state.melange.open = !state.melange.open;
            state.melange.focused = state.melange.open;
            if state.melange.open {
                melange_refresh_state(state).await;
            } else {
                state.melange.playing = false;
            }
        }
        "/verify" => match runtime.effects.audit_verify() {
            Ok(report) => {
                let msg = format_audit_verify_report(&report);
                state.audit_report = Some(report);
                state.push_system(msg);
            }
            Err(e) => state.push_system(format!("⚠ /verify error: {e}")),
        },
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
        "/audit" => {
            let mut text = match runtime.effects.audit_verify() {
                Ok(report) => {
                    let s = format_audit_verify_report(&report);
                    state.audit_report = Some(report);
                    s
                }
                Err(e) => format!("⚠ Audit verify error: {e}"),
            };
            if parts
                .get(1)
                .is_none_or(|a| !a.trim().eq_ignore_ascii_case("verify"))
            {
                match runtime.effects.audit_recent(10) {
                    Ok(records) if !records.is_empty() => {
                        text.push_str("\n── Audit (last 10) ──");
                        for r in records {
                            text.push_str(&format!(
                                "\n• [{}] {} ({}) {}",
                                r.decision,
                                r.kind,
                                if r.ok { "ok" } else { "err" },
                                r.summary
                            ));
                        }
                    }
                    Ok(_) => {}
                    Err(e) => text.push_str(&format!("\n/audit recent error: {e}")),
                }
            }
            state.push_system(text);
        }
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
                 • Ctrl+G scope switcher · Ctrl+Shift+S Speculate K=4 · Ctrl+R Melange ribbon\n\
                 • Ctrl+E Sentinel Pulse drawer · Ctrl+D Morning Desk · Ctrl+M model picker\n\
                 • Ctrl+T cycle thinking · Ctrl+S sessions · Ctrl+B sidebar · Ctrl+A auto\n\
                 • Tab expand/collapse trace (or autocomplete /) · Esc cancel / close\n\
                 • Shift+Enter / Ctrl+J newline · Alt+↑/↓ input history · PgUp/PgDn scroll\n\
                 \n── Commands ──",
            );
            for (c, desc) in SLASH_COMMANDS {
                text.push_str(&format!("\n• {:<11} {}", c, desc));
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

fn format_subagent_chip(chip: &SubagentChip) -> String {
    if chip.running {
        let icon = if chip.status == "paused" { "⏸" } else { "⚡" };
        let step_part = if chip.max_steps > 0 && chip.step > 0 {
            format!(" · {}/{}", chip.step, chip.max_steps)
        } else {
            String::new()
        };
        let hops_part = if chip.tir_hops > 0 {
            format!(" · {}h", chip.tir_hops)
        } else {
            String::new()
        };
        let act = if chip.activity.trim().is_empty() {
            "running…".to_string()
        } else {
            chip.activity.chars().take(48).collect::<String>()
        };
        format!("{icon} {}{step_part}{hops_part} · {act}", chip.role)
    } else {
        let is_ok = chip.status.eq_ignore_ascii_case("ok")
            || chip.status.eq_ignore_ascii_case("completed")
            || chip.status.eq_ignore_ascii_case("done")
            || chip.status.eq_ignore_ascii_case("stopped");
        let mark = if is_ok { "✓" } else { "⚠" };
        let hops = if chip.tir_hops == 1 {
            "1 hop".to_string()
        } else {
            format!("{} hops", chip.tir_hops)
        };
        let secs = format!("{:.1}s", chip.elapsed_ms as f64 / 1000.0);
        format!("{mark} {} · {hops} · {secs}", chip.role)
    }
}

fn push_subagent_lines(
    lines: &mut Vec<Line<'static>>,
    subagents: &[SubagentChip],
    expanded: bool,
    pal: Palette,
) {
    for chip in subagents {
        let chip_text = format_subagent_chip(chip);
        let style = if chip.running {
            Style::default()
                .fg(pal.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            let is_ok = chip.status.eq_ignore_ascii_case("ok")
                || chip.status.eq_ignore_ascii_case("completed")
                || chip.status.eq_ignore_ascii_case("done");
            if is_ok {
                Style::default().fg(pal.ok)
            } else {
                Style::default().fg(pal.warn)
            }
        };
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(chip_text, style),
        ]));
        if expanded {
            if chip.running && !chip.prompt_preview.trim().is_empty() {
                let prefix = if chip.persona.trim().is_empty() {
                    String::new()
                } else {
                    format!("{}: ", chip.persona.trim())
                };
                lines.push(Line::from(vec![
                    Span::styled("  │ ", Style::default().fg(pal.border)),
                    Span::styled(
                        sanitize_effect_line(&format!("{prefix}{}", chip.prompt_preview.trim())),
                        Style::default().fg(pal.muted).add_modifier(Modifier::ITALIC),
                    ),
                ]));
            } else if !chip.running && !chip.summary.trim().is_empty() {
                let first_line = chip
                    .summary
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or(chip.summary.trim());
                lines.push(Line::from(vec![
                    Span::styled("  │ ", Style::default().fg(pal.border)),
                    Span::styled(
                        sanitize_effect_line(first_line),
                        Style::default().fg(pal.muted),
                    ),
                ]));
            }
        }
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
                push_subagent_lines(&mut lines, &m.subagents, state.thinking_visible, pal);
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

fn scope_accent_color(scope: Option<&ScopeDefinition>, pal: Palette) -> Color {
    match scope.map(|s| s.accent_hint.as_str()) {
        Some("gold") => Color::Rgb(234, 189, 88),
        Some("slate") => Color::Rgb(138, 188, 230),
        Some("sage") => pal.ok,
        Some("amber") => pal.accent,
        _ => pal.muted,
    }
}

fn render(f: &mut Frame, state: &mut AppState) {
    let area = f.area();
    // Paint the theme base first (Brand: Charcoal N-01; legacy themes use
    // Color::Reset and keep the terminal's own background).
    let pal = state.theme.palette();
    if pal.bg != Color::Reset {
        f.render_widget(Block::default().style(Style::default().bg(pal.bg)), area);
    }
    let input_lines = state.input.split('\n').count().clamp(1, 5) as u16;
    let input_height = (input_lines + 2).min(7);
    let seal_broken = state.audit_report.as_ref().is_some_and(|r| !r.ok);
    let show_ghost = state.ghost_race.is_some() && area.height >= 10;
    let show_todos = !state.active_todos.is_empty() && area.height >= 8;
    let melange_rows: u16 = if state.melange.open {
        if area.height >= 13 {
            3
        } else if area.height >= 9 {
            2
        } else {
            0
        }
    } else {
        0
    };

    let mut constraints = vec![Constraint::Length(1)];
    if seal_broken {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Min(4));
    if show_ghost {
        constraints.push(Constraint::Length(2));
    }
    if show_todos {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Length(input_height));
    if melange_rows > 0 {
        constraints.push(Constraint::Length(melange_rows));
    }

    let rows = Layout::vertical(constraints).split(area);
    let mut idx = 0usize;

    render_top_bar(f, rows[idx], state);
    idx += 1;

    if seal_broken {
        render_broken_seal_banner(f, rows[idx], state.theme.palette());
        idx += 1;
    }

    let conv_area = rows[idx];
    idx += 1;

    let show_sidebar = state.sidebar_visible && area.width >= 88;
    if show_sidebar {
        let cols = Layout::horizontal([
            Constraint::Min(56),
            Constraint::Length(27),
        ])
        .split(conv_area);
        render_conversation(f, cols[0], state);
        render_sidebar(f, cols[1], state);
    } else {
        render_conversation(f, conv_area, state);
    }

    if show_ghost {
        render_ghost_race(f, rows[idx], state);
        idx += 1;
    }

    if show_todos {
        render_todo_strip(f, rows[idx], state);
        idx += 1;
    }

    render_input(f, rows[idx], state);
    idx += 1;

    if melange_rows > 0 {
        render_melange_ribbon(f, rows[idx], state);
    }

    // Slash command completion popover right above the reactive hairline
    if state.input.starts_with('/')
        && !state.input.contains(' ')
        && state.modal.is_none()
        && !(state.melange.open && state.melange.focused)
    {
        render_slash_hints(f, conv_area, state);
    }

    if let Some(modal) = &state.modal {
        render_modal(f, area, modal, state);
    }
    if let Some(p) = &state.pending {
        render_approval_modal(f, area, p, state.theme.palette());
    }
}

fn render_broken_seal_banner(f: &mut Frame, area: Rect, pal: Palette) {
    let line = Line::from(vec![
        Span::styled(
            "  ⚠ SEAL BROKEN: ",
            Style::default()
                .fg(Color::Rgb(255, 255, 255))
                .bg(pal.err)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {SEAL_BROKEN_BANNER}"),
            Style::default().fg(pal.err).add_modifier(Modifier::BOLD),
        ),
    ]);
    f.render_widget(Paragraph::new(line), area);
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
        Span::raw(" "),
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

    // 1. Living Scope Frame badge
    let scope_name = state
        .active_scope
        .as_ref()
        .map(|s| {
            if !s.label.trim().is_empty() {
                s.label.as_str()
            } else {
                s.name.as_str()
            }
        })
        .unwrap_or("Default");
    let no_export = state
        .active_scope
        .as_ref()
        .is_some_and(|s| s.no_rsi_export);
    let scope_label = if no_export {
        format!("[Scope: {scope_name} 🔒 No-Export]")
    } else {
        format!("[Scope: {scope_name}]")
    };
    let scope_color = scope_accent_color(state.active_scope.as_ref(), pal);
    left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
    left_spans.push(Span::styled(
        scope_label,
        Style::default()
            .fg(scope_color)
            .add_modifier(Modifier::BOLD),
    ));

    // 2. Live Audit Seal
    left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
    match &state.audit_report {
        Some(r) if r.ok => {
            left_spans.push(Span::styled("✓ Checked", Style::default().fg(pal.ok)));
        }
        Some(_) => {
            left_spans.push(Span::styled(
                "⚠ Seal Broken",
                Style::default().fg(pal.err).add_modifier(Modifier::BOLD),
            ));
        }
        None => {
            left_spans.push(Span::styled("○ Unchecked", Style::default().fg(pal.dim)));
        }
    }

    // 3. Compact Sentinel Status Dots
    let (code_alert, ledger_alert, fleet_alert) = state.sentinel_domain_alerts();
    let open_count = state.open_sentinels.len();
    left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
    left_spans.push(Span::styled("Sentinels: ", Style::default().fg(pal.dim)));
    for alert in [code_alert, ledger_alert, fleet_alert] {
        let dot_color = if alert { pal.warn } else { pal.ok };
        left_spans.push(Span::styled("●", Style::default().fg(dot_color)));
    }
    if open_count > 0 {
        left_spans.push(Span::styled(
            format!(" ({open_count})"),
            Style::default().fg(pal.warn).add_modifier(Modifier::BOLD),
        ));
    }

    // 4. Speculate K=4 mode badge if toggled on
    if state.speculate_mode {
        left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
        left_spans.push(Span::styled(
            "[Spec ×4]",
            Style::default()
                .fg(pal.secondary)
                .add_modifier(Modifier::BOLD),
        ));
    }

    // 4b. Active Subagent Fleet badge (Ctrl+F)
    let active_subs = state
        .session_subagents
        .iter()
        .filter(|s| s.status == "running" || s.status == "paused")
        .count();
    let paused_subs = state
        .session_subagents
        .iter()
        .filter(|s| s.status == "paused")
        .count();
    if active_subs > 0 {
        left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
        let badge_txt = if paused_subs > 0 && paused_subs == active_subs {
            format!("⏸ {paused_subs} paused (^f)")
        } else {
            format!("⚡ {active_subs}/{SUBAGENT_MAX_CONCURRENT} agents (^f)")
        };
        left_spans.push(Span::styled(
            badge_txt,
            Style::default()
                .fg(if paused_subs > 0 && paused_subs == active_subs {
                    pal.warn
                } else {
                    pal.accent
                })
                .add_modifier(Modifier::BOLD),
        ));
    } else if !state.session_subagents.is_empty() {
        left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
        left_spans.push(Span::styled(
            format!("◈ {} agents (^f)", state.session_subagents.len()),
            Style::default().fg(pal.ok),
        ));
    }

    let total_w = area.width as usize;
    let cur_w: usize = left_spans.iter().map(|s| s.width()).sum();

    // Secondary telemetry (model, thinking, auto, approval) when room permits
    let model_seg_w = 3 + state.active_model.len() + 3 + 6 + state.thinking_level.to_string().len();
    if cur_w + model_seg_w + 4 <= total_w {
        left_spans.extend([
            Span::styled(" · ", Style::default().fg(pal.border)),
            Span::styled(state.active_model.clone(), Style::default().fg(pal.muted)),
            Span::styled(" · ", Style::default().fg(pal.border)),
            Span::styled(
                format!("think:{}", state.thinking_level),
                Style::default().fg(think_color),
            ),
        ]);
    }
    if state.auto_approve {
        left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
        left_spans.push(Span::styled("auto", Style::default().fg(pal.warn)));
    }
    if state.pending.is_some() {
        left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
        left_spans.push(Span::styled(
            "approval required",
            Style::default().fg(pal.err).add_modifier(Modifier::BOLD),
        ));
    }

    let right_text = if state.last_tok_s > 0.0 {
        format!("{:.0} tok/s · {gpu_txt} · #{sid} ", state.last_tok_s)
    } else {
        format!("{gpu_txt} · #{sid} ")
    };
    let left_width: usize = left_spans.iter().map(|s| s.width()).sum();
    let right_width = Span::raw(&right_text).width();

    if left_width + right_width + 2 <= total_w {
        let gap = total_w - left_width - right_width;
        left_spans.push(Span::raw(" ".repeat(gap)));
        left_spans.push(Span::styled(right_text, Style::default().fg(pal.dim)));
    }

    f.render_widget(Paragraph::new(Line::from(left_spans)), area);
}

fn render_ghost_race(f: &mut Frame, area: Rect, state: &AppState) {
    let Some(race) = &state.ghost_race else {
        return;
    };
    let pal = state.theme.palette();
    let pad_x: usize = if area.width >= 20 { 2 } else { 1 };
    let usable = (area.width as usize).saturating_sub(pad_x * 2);

    // Row 0: compact Ghost Race header
    let status_tail = if race.active {
        let spin = SPINNER_FRAMES[state.spinner_tick % SPINNER_FRAMES.len()];
        format!(" {spin} racing 4 GPU slots ")
    } else if let Some(ms) = race.elapsed_ms {
        format!(" done ({:.1}s · Esc hide) ", ms as f64 / 1000.0)
    } else {
        " done (Esc hide) ".to_string()
    };
    let max_preview = usable.saturating_sub(24 + status_tail.chars().count());
    let title = if race.prompt_preview.is_empty() || max_preview < 6 {
        "─ Ghost Race (K=4) ".to_string()
    } else {
        let preview: String = race.prompt_preview.chars().take(max_preview).collect();
        format!("─ Ghost Race (K=4) · {preview} ")
    };
    let used = title.chars().count() + status_tail.chars().count();
    let fill = usable.saturating_sub(used);
    let header_line = Line::from(vec![
        Span::raw(" ".repeat(pad_x)),
        Span::styled(
            title,
            Style::default()
                .fg(pal.secondary)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("─".repeat(fill), Style::default().fg(pal.border)),
        Span::styled(status_tail, Style::default().fg(pal.dim)),
    ]);

    // Row 1: 4 live lanes (`★ A: PASS | ✗ B: folded | ✗ C: folded | ⟳ D: running…`)
    let mut lane_spans: Vec<Span<'static>> = vec![Span::raw(" ".repeat(pad_x))];
    for (idx, lane) in race.lanes.iter().enumerate() {
        if idx > 0 {
            lane_spans.push(Span::styled(" | ", Style::default().fg(pal.border)));
        }
        let is_winner = race.winner_lane == Some(lane.lane) || lane.status == "winner";
        let (badge, style) = if is_winner || lane.verified_pass || lane.status == "passed" {
            let ms_suffix = if lane.elapsed_ms > 0 {
                format!(" ({}ms)", lane.elapsed_ms)
            } else {
                String::new()
            };
            let tag = if lane.verified_pass || is_winner {
                "PASS"
            } else {
                "WIN"
            };
            (
                format!("★ {}: {}{}", lane.short_label, tag, ms_suffix),
                Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
            )
        } else if lane.status == "folded" {
            (
                format!("✗ {}: folded", lane.short_label),
                Style::default().fg(pal.dim),
            )
        } else if lane.status == "error" {
            (
                format!("✗ {}: error", lane.short_label),
                Style::default().fg(pal.err),
            )
        } else if lane.status == "completed" {
            (
                format!("✓ {}: done", lane.short_label),
                Style::default().fg(pal.muted),
            )
        } else {
            let hops = if lane.tir_hops > 0 {
                format!(" ({} hops)", lane.tir_hops)
            } else {
                String::new()
            };
            (
                format!("⟳ {}: running…{}", lane.short_label, hops),
                Style::default().fg(pal.accent),
            )
        };
        lane_spans.push(Span::styled(badge, style));
    }

    let rows = vec![header_line, Line::from(lane_spans)];
    f.render_widget(Paragraph::new(rows), area);
}

fn format_todo_summary(items: &[TodoItem]) -> Option<(usize, usize, String)> {
    if items.is_empty() {
        return None;
    }
    let total = items.len();
    let done = items
        .iter()
        .filter(|it| {
            it.status.eq_ignore_ascii_case("completed") || it.status.eq_ignore_ascii_case("done")
        })
        .count();
    let active = items
        .iter()
        .find(|it| it.status.eq_ignore_ascii_case("in_progress"))
        .or_else(|| {
            items.iter().find(|it| {
                !it.status.eq_ignore_ascii_case("completed")
                    && !it.status.eq_ignore_ascii_case("done")
            })
        })
        .map(|it| it.content.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "all done".to_string());
    Some((done, total, active))
}

fn render_todo_strip(f: &mut Frame, area: Rect, state: &AppState) {
    let Some((done, total, active)) = format_todo_summary(&state.active_todos) else {
        return;
    };
    let pal = state.theme.palette();
    let pad_x: usize = if area.width >= 20 { 2 } else { 1 };
    let usable = (area.width as usize).saturating_sub(pad_x * 2);
    if usable < 6 {
        return;
    }

    let count_label = format!("✓ {done}/{total} tasks");
    let sep = " · ";
    let prefix_w = Span::raw(&count_label).width() + Span::raw(sep).width();
    let max_active_chars = usable.saturating_sub(prefix_w);

    let active_display = if max_active_chars == 0 {
        String::new()
    } else {
        let cleaned = active.replace('\n', " ");
        let chars: Vec<char> = cleaned.chars().collect();
        if chars.len() > max_active_chars {
            let take = max_active_chars.saturating_sub(1);
            let mut s: String = chars.into_iter().take(take).collect();
            s.push('…');
            s
        } else {
            cleaned
        }
    };

    let count_color = if done == total { pal.ok } else { pal.accent };
    let mut spans = vec![
        Span::raw(" ".repeat(pad_x)),
        Span::styled(
            count_label,
            Style::default()
                .fg(count_color)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if !active_display.is_empty() {
        spans.push(Span::styled(sep, Style::default().fg(pal.border)));
        spans.push(Span::styled(
            active_display,
            Style::default().fg(if done == total { pal.ok } else { pal.text }),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_melange_ribbon(f: &mut Frame, area: Rect, state: &AppState) {
    let pal = state.theme.palette();
    let pad_x: usize = if area.width >= 20 { 2 } else { 1 };
    let usable = (area.width as usize).saturating_sub(pad_x * 2);
    let m = &state.melange;

    let mut lines: Vec<Line<'static>> = Vec::with_capacity(area.height as usize);

    if area.height >= 3 {
        let focus_tag = if m.focused {
            " [focused · Tab prompt] "
        } else {
            " [Ctrl+R focus] "
        };
        let title = "─ Melange Recording (Ctrl+R) ";
        let fill = usable.saturating_sub(title.chars().count() + focus_tag.chars().count());
        let border_col = if m.focused { pal.accent } else { pal.border };
        lines.push(Line::from(vec![
            Span::raw(" ".repeat(pad_x)),
            Span::styled(
                title,
                Style::default()
                    .fg(if m.focused { pal.accent } else { pal.muted })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("─".repeat(fill), Style::default().fg(border_col)),
            Span::styled(focus_tag, Style::default().fg(pal.dim)),
        ]));
    }

    // Row 1: transport + step + shaded fork scrubber + branch | seal | fidelity (or honest offline)
    let play_btn = if m.playing { "[|| pause]" } else { "[> play]" };
    let row1 = if m.online {
        let scrubber = m.render_scrubber(16);
        let (seal_text, seal_style) = match m.seal_checked {
            Some(true) => ("checked", Style::default().fg(pal.ok)),
            Some(false) => (
                "SEAL BROKEN",
                Style::default().fg(pal.err).add_modifier(Modifier::BOLD),
            ),
            None => ("unchecked", Style::default().fg(pal.dim)),
        };
        Line::from(vec![
            Span::raw(" ".repeat(pad_x)),
            Span::styled("[<<] ", Style::default().fg(pal.muted)),
            Span::styled(
                play_btn,
                Style::default()
                    .fg(if m.playing { pal.ok } else { pal.accent })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" [>>]  ", Style::default().fg(pal.muted)),
            Span::styled(
                format!("step {}/{}  ", m.step, m.total_steps),
                Style::default().fg(pal.text),
            ),
            Span::styled(scrubber, Style::default().fg(pal.accent)),
            Span::raw("  "),
            Span::styled(m.branch_label.clone(), Style::default().fg(pal.text)),
            Span::styled(" | ", Style::default().fg(pal.border)),
            Span::styled(seal_text, seal_style),
            Span::styled(" | ", Style::default().fg(pal.border)),
            Span::styled(m.fidelity_label.clone(), Style::default().fg(pal.muted)),
        ])
    } else {
        Line::from(vec![
            Span::raw(" ".repeat(pad_x)),
            Span::styled("[<<] [> play] [>>]  ", Style::default().fg(pal.dim)),
            Span::styled(
                "offline",
                Style::default().fg(pal.warn).add_modifier(Modifier::BOLD),
            ),
            Span::styled("  ──────────────  ", Style::default().fg(pal.border)),
            Span::styled(m.offline_reason.clone(), Style::default().fg(pal.muted)),
        ])
    };
    lines.push(row1);

    // Row 2: plain-English key hints (or inline prompt for `i` / `n`)
    let row2 = match m.prompt_mode {
        Some(MelangePromptMode::TryDifferently) => Line::from(vec![
            Span::raw(" ".repeat(pad_x)),
            Span::styled(
                format!(
                    "Try differently at step {} (makes a What-if copy): ",
                    m.step.max(1)
                ),
                Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(m.prompt_input.clone(), Style::default().fg(pal.text)),
            Span::styled("▍", Style::default().fg(pal.accent)),
            Span::styled("  (Enter save · Esc cancel)", Style::default().fg(pal.dim)),
        ]),
        Some(MelangePromptMode::Note) => Line::from(vec![
            Span::raw(" ".repeat(pad_x)),
            Span::styled(
                format!("Note at step {}: ", m.step.max(1)),
                Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(m.prompt_input.clone(), Style::default().fg(pal.text)),
            Span::styled("▍", Style::default().fg(pal.accent)),
            Span::styled("  (Enter save · Esc cancel)", Style::default().fg(pal.dim)),
        ]),
        None => Line::from(vec![
            Span::raw(" ".repeat(pad_x)),
            Span::styled(
                "keys: space play/pause · ←/→ step · i try differently · n note · w where-from · g rules · Esc close",
                Style::default().fg(if m.focused { pal.muted } else { pal.dim }),
            ),
        ]),
    };
    lines.push(row2);

    f.render_widget(Paragraph::new(lines), area);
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
            if state.theme == TuiTheme::Brand {
                content.extend(render_brand_emblem_lines(breathe));
            } else if state.theme == TuiTheme::Instrument {
                content.extend(render_instrument_emblem_lines(breathe));
            } else {
                content.extend(render_mouse_emblem_lines(breathe));
            }
            content.push(Line::from(""));
        } else if matches!(state.theme, TuiTheme::Instrument | TuiTheme::Brand) {
            content.push(Line::from(vec![
                Span::styled("▲ ", Style::default().fg(pal.accent).add_modifier(Modifier::BOLD)),
                Span::styled("(", Style::default().fg(pal.secondary).add_modifier(Modifier::BOLD)),
                Span::styled("▪", Style::default().fg(pal.text).add_modifier(Modifier::BOLD)),
                Span::styled(" ▾ ", Style::default().fg(pal.accent).add_modifier(Modifier::BOLD)),
                Span::styled("▪", Style::default().fg(pal.text).add_modifier(Modifier::BOLD)),
                Span::styled(")", Style::default().fg(pal.secondary).add_modifier(Modifier::BOLD)),
                Span::styled("  MODESTY", Style::default().fg(pal.muted).add_modifier(Modifier::BOLD)),
            ]));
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

fn led_bar_line(pct: u32, width: usize, active: Color, off: Color) -> Line<'static> {
    let clamped = pct.min(100) as usize;
    let filled = if pct > 0 {
        ((clamped * width + 50) / 100).max(1).min(width)
    } else {
        0
    };
    let empty = width.saturating_sub(filled);
    Line::from(vec![
        Span::styled("▪".repeat(filled), Style::default().fg(active)),
        Span::styled("▫".repeat(empty), Style::default().fg(off)),
    ])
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

    let is_instrument = matches!(state.theme, TuiTheme::Instrument | TuiTheme::Brand);
    let kv_led_color = if kv_pct >= 90 {
        pal.err
    } else if kv_pct >= 75 {
        pal.warn
    } else {
        pal.tir
    };

    let mut items: Vec<ListItem> = vec![
        ListItem::from(Line::from(Span::styled(
            if is_instrument { "TELEMETRY" } else { "telemetry" },
            if is_instrument {
                Style::default().fg(pal.dim).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC)
            },
        ))),
        ListItem::from(Line::from("")),
        ListItem::from(Line::from(vec![
            Span::styled(if is_instrument { "VRAM  " } else { "vram  " }, Style::default().fg(pal.dim)),
            Span::styled(vram_label, Style::default().fg(pal.muted)),
        ])),
        ListItem::from(if is_instrument {
            led_bar_line(vram_pct, bar_w, pal.accent, pal.border)
        } else {
            Line::from(Span::styled(
                bar_meter(vram_pct, bar_w),
                Style::default().fg(pal.accent),
            ))
        }),
        ListItem::from(Line::from(vec![
            Span::styled(if is_instrument { "KV    " } else { "kv    " }, Style::default().fg(pal.dim)),
            Span::styled(format!("{}% · {}", kv_pct, state.kv_used), Style::default().fg(pal.muted)),
        ])),
        ListItem::from(if is_instrument {
            led_bar_line(kv_pct, bar_w, kv_led_color, pal.border)
        } else {
            Line::from(Span::styled(
                bar_meter(kv_pct, bar_w),
                Style::default().fg(pal.tir),
            ))
        }),
        ListItem::from(Line::from(vec![
            Span::styled(if is_instrument { "FLOW  " } else { "flow  " }, Style::default().fg(pal.dim)),
            Span::styled(format!("{:.0} t/s", state.last_tok_s), Style::default().fg(pal.ok)),
            Span::styled(
                format!(" · {}rb {}f", state.rollbacks, state.folds),
                Style::default().fg(pal.dim),
            ),
        ])),
        ListItem::from(Line::from("")),
        ListItem::from(Line::from(Span::styled(
            if is_instrument { "STEPS" } else { "tir hops" },
            if is_instrument {
                Style::default().fg(pal.dim).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC)
            },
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

    if !state.session_subagents.is_empty() {
        items.push(ListItem::from(Line::from("")));
        items.push(ListItem::from(Line::from(Span::styled(
            if is_instrument {
                "SUBAGENTS (^f)"
            } else {
                "subagents (^f)"
            },
            if is_instrument {
                Style::default().fg(pal.dim).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC)
            },
        ))));
        for sa in state.session_subagents.iter().take(5) {
            let (glyph, col) = match sa.status.as_str() {
                "running" => ("●", pal.accent),
                "paused" => ("⏸", pal.warn),
                "done" | "stopped" => ("✓", pal.ok),
                _ => ("✗", pal.err),
            };
            let step_str = if sa.max_steps > 0 {
                format!(" {}/{}", sa.step, sa.max_steps)
            } else {
                String::new()
            };
            items.push(ListItem::from(Line::from(vec![
                Span::styled(format!("  {glyph} "), Style::default().fg(col)),
                Span::styled(
                    sa.role.chars().take(12).collect::<String>(),
                    Style::default().fg(pal.text),
                ),
                Span::styled(step_str, Style::default().fg(pal.dim)),
            ])));
            if !sa.last_activity.trim().is_empty() {
                items.push(ListItem::from(Line::from(Span::styled(
                    format!(
                        "    {}",
                        sa.last_activity.chars().take(22).collect::<String>()
                    ),
                    Style::default().fg(pal.dim),
                ))));
            }
        }
    }

    if let Some(cp) = &state.latest_checkpoint {
        let short_tree: String = cp.tree_hash.chars().take(8).collect();
        let label_preview: String = cp.label.chars().take(14).collect();
        items.push(ListItem::from(Line::from("")));
        items.push(ListItem::from(Line::from(Span::styled(
            "checkpoint (/undo)",
            Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
        ))));
        items.push(ListItem::from(Line::from(vec![
            Span::styled("  ⟲ ", Style::default().fg(pal.ok)),
            Span::styled(short_tree, Style::default().fg(pal.muted)),
            if label_preview.is_empty() {
                Span::raw("")
            } else {
                Span::styled(format!(" · {label_preview}"), Style::default().fg(pal.dim))
            },
        ])));
    }

    items.push(ListItem::from(Line::from("")));
    items.push(ListItem::from(Line::from(Span::styled(
        "keys",
        Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
    ))));
    for (k, d) in [
        ("^g", "scope"),
        ("^f", "subagents"),
        ("^S", "spec ×4"),
        ("^r", "melange"),
        ("^e", "sentinels"),
        ("^d", "morning"),
        ("^m", "model"),
        ("^t", "thinking"),
        ("^s", "sessions"),
        ("^b", "hide rail"),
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

    let spec_prefix = if state.speculate_mode {
        "[Spec ×4] · "
    } else {
        ""
    };
    let hint = if let Some(st) = &state.live_status {
        let orb = ORB_FRAMES[((anim * 5.0) as usize) % ORB_FRAMES.len()];
        let elapsed = state
            .turn_started
            .map(|t| format!(" {:.1}s", t.elapsed().as_secs_f64()))
            .unwrap_or_default();
        format!("  {spec_prefix}{orb} {st}{elapsed} · esc")
    } else if state.scroll > 0 {
        format!("  {spec_prefix}↑{} · end", state.scroll)
    } else if state.latest_checkpoint.is_some() {
        format!("  {spec_prefix}↵ send · /undo · /help")
    } else {
        format!("  {spec_prefix}↵ send · /help")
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
        && !(state.melange.open && state.melange.focused)
        && text_area.width > 0
        && text_area.height > 0
    {
        let byte_idx = state.input.floor_char_boundary(state.cursor_byte_idx());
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

fn render_modal(f: &mut Frame, area: Rect, modal: &ActiveModal, state: &AppState) {
    match modal {
        ActiveModal::ModelPicker { .. } | ActiveModal::SessionPicker { .. } => {
            render_picker_modal(f, area, modal, state);
        }
        ActiveModal::ScopePicker { scopes, selected } => {
            render_scope_modal(f, area, scopes, *selected, state);
        }
        ActiveModal::SentinelDrawer { cases, selected } => {
            render_sentinel_drawer(f, area, cases, *selected, state.theme.palette());
        }
        ActiveModal::MorningDesk { snapshot, scroll } => {
            render_morning_desk_modal(f, area, snapshot, *scroll, state.theme.palette());
        }
        ActiveModal::AskUser {
            question,
            options,
            multi_select,
            cursor,
            checked,
            custom_input,
            ..
        } => {
            render_ask_user_modal(
                f,
                area,
                question,
                options,
                *multi_select,
                *cursor,
                checked,
                custom_input,
                state.theme.palette(),
            );
        }
        ActiveModal::BackgroundTasks {
            tasks,
            selected,
            output_preview,
            output_scroll,
        } => {
            render_bg_tasks_modal(
                f,
                area,
                tasks,
                *selected,
                output_preview.as_ref(),
                *output_scroll,
                state.theme.palette(),
            );
        }
        ActiveModal::Subagents {
            items,
            selected,
            scope_all,
            detail,
            tab,
            scroll,
            input_mode,
            input_buf,
        } => {
            render_subagents_modal(
                f,
                area,
                items,
                *selected,
                *scope_all,
                detail.as_ref(),
                *tab,
                *scroll,
                input_mode,
                input_buf,
                state.theme.palette(),
            );
        }
    }
}

fn render_picker_modal(f: &mut Frame, area: Rect, modal: &ActiveModal, state: &AppState) {
    let pal = state.theme.palette();
    let w = (area.width * 60 / 100)
        .clamp(42, 72)
        .min(area.width.saturating_sub(2))
        .max(1);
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
        _ => return,
    };

    let h = (items.len() as u16 + 2)
        .clamp(4, 18)
        .min(area.height.saturating_sub(2))
        .max(3);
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

fn render_scope_modal(
    f: &mut Frame,
    area: Rect,
    scopes: &[ScopeDefinition],
    selected: usize,
    state: &AppState,
) {
    let pal = state.theme.palette();
    let w = (area.width * 72 / 100)
        .clamp(46, 84)
        .min(area.width.saturating_sub(2))
        .max(10);
    let h = (scopes.len() as u16 + 10)
        .clamp(11, 22)
        .min(area.height.saturating_sub(2))
        .max(5);
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let rect = Rect::new(x, y, w, h);
    f.render_widget(Clear, rect);

    let block = Block::default()
        .title(" Switch Compartment Scope · Ctrl+G (↑/↓ Enter · Esc close) ")
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.accent));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let list_h = (scopes.len() as u16).min(inner.height.saturating_sub(5).max(1));
    let chunks = Layout::vertical([
        Constraint::Length(list_h),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .split(inner);

    let active_name = state
        .active_scope
        .as_ref()
        .map(|s| s.name.as_str())
        .unwrap_or("default");

    let items: Vec<ListItem> = scopes
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let is_sel = i == selected;
            let is_cur = s.name.eq_ignore_ascii_case(active_name);
            let lock = if s.no_rsi_export {
                " 🔒 No-Export"
            } else {
                ""
            };
            let cur_tag = if is_cur { " (active)" } else { "" };
            let style = if is_sel {
                Style::default()
                    .fg(pal.accent_fg)
                    .bg(scope_accent_color(Some(s), pal))
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(pal.text)
            };
            ListItem::from(Line::from(Span::styled(
                format!("  {:<12}{}{}", s.label, lock, cur_tag),
                style,
            )))
        })
        .collect();
    f.render_widget(List::new(items), chunks[0]);

    // Divider
    f.render_widget(
        Paragraph::new(Span::styled(
            "─".repeat(chunks[1].width as usize),
            Style::default().fg(pal.border),
        )),
        chunks[1],
    );

    // Rule Zero compartment details for selected scope
    if let Some(sc) = scopes.get(selected) {
        let roots = if sc.allowed_roots.is_empty() {
            "(none — home FS reads restricted)".to_string()
        } else {
            sc.allowed_roots.join(", ")
        };
        let rsi_str = if sc.no_rsi_export {
            "Locked (No-Export — zero training writes)"
        } else {
            "Enabled"
        };
        let mel_str = if sc.encrypt_melange_timeline {
            "Encrypted (AES-256-GCM)"
        } else {
            "Standard"
        };
        let mut detail = vec![
            Line::from(Span::styled(
                format!(" {}", sc.description),
                Style::default().fg(pal.text),
            )),
            Line::from(vec![
                Span::styled(" Bank: ", Style::default().fg(pal.dim)),
                Span::styled(sc.hindsight_bank.clone(), Style::default().fg(pal.accent)),
                Span::styled("  ·  Melange: ", Style::default().fg(pal.dim)),
                Span::styled(mel_str, Style::default().fg(pal.muted)),
            ]),
            Line::from(vec![
                Span::styled(" Roots: ", Style::default().fg(pal.dim)),
                Span::styled(roots, Style::default().fg(pal.muted)),
            ]),
            Line::from(vec![
                Span::styled(" RSI Export: ", Style::default().fg(pal.dim)),
                Span::styled(
                    rsi_str,
                    Style::default().fg(if sc.no_rsi_export { pal.warn } else { pal.ok }),
                ),
            ]),
        ];
        if let Some(reason) = &sc.locked_reason {
            detail.push(Line::from(Span::styled(
                format!(" 🔒 {reason}"),
                Style::default().fg(pal.warn),
            )));
        }
        f.render_widget(Paragraph::new(detail).wrap(Wrap { trim: false }), chunks[2]);
    }
}

fn render_sentinel_drawer(
    f: &mut Frame,
    area: Rect,
    cases: &[SentinelCase],
    selected: usize,
    pal: Palette,
) {
    let w = (area.width * 78 / 100)
        .clamp(48, 96)
        .min(area.width.saturating_sub(2))
        .max(10);
    let h = (area.height * 78 / 100)
        .clamp(12, 28)
        .min(area.height.saturating_sub(2))
        .max(6);
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let rect = Rect::new(x, y, w, h);
    f.render_widget(Clear, rect);

    let title = format!(
        " Sentinel Pulse · {} open (↑/↓ select · a Approve & Apply · d Dismiss · Esc close) ",
        cases.len()
    );
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if cases.is_empty() { pal.ok } else { pal.warn }));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let rows = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(inner);

    if cases.is_empty() {
        let quiet = vec![
            Line::from(""),
            Line::from(Span::styled(
                "  ● All quiet — no open sentinel cases.",
                Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "  Background sentinels stay silent until a failure is reproduced with proof.",
                Style::default().fg(pal.muted),
            )),
        ];
        f.render_widget(Paragraph::new(quiet).wrap(Wrap { trim: false }), rows[0]);
    } else {
        let list_h = (cases.len() as u16).clamp(1, 5).min(rows[0].height / 2 + 1);
        let body = Layout::vertical([
            Constraint::Length(list_h),
            Constraint::Length(1),
            Constraint::Min(2),
        ])
        .split(rows[0]);

        let list_items: Vec<ListItem> = cases
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let is_sel = i == selected;
                let style = if is_sel {
                    Style::default()
                        .fg(pal.accent_fg)
                        .bg(pal.warn)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(pal.text)
                };
                ListItem::from(Line::from(Span::styled(
                    format!("  [{}] {} ({})", c.source, c.title, c.severity),
                    style,
                )))
            })
            .collect();
        f.render_widget(List::new(list_items), body[0]);

        f.render_widget(
            Paragraph::new(Span::styled(
                "─".repeat(body[1].width as usize),
                Style::default().fg(pal.border),
            )),
            body[1],
        );

        if let Some(c) = cases.get(selected) {
            let mut detail: Vec<Line<'static>> = vec![
                Line::from(vec![
                    Span::styled(" Title: ", Style::default().fg(pal.dim)),
                    Span::styled(
                        c.title.clone(),
                        Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("  ·  Domain: ", Style::default().fg(pal.dim)),
                    Span::styled(c.source.clone(), Style::default().fg(pal.warn)),
                ]),
                Line::from(vec![
                    Span::styled(" Proof: ", Style::default().fg(pal.dim)),
                    Span::styled(
                        if c.proof.trim().is_empty() {
                            "No proof text attached".to_string()
                        } else {
                            format!("✓ {}", c.proof)
                        },
                        Style::default().fg(pal.ok),
                    ),
                ]),
            ];
            if !c.summary.trim().is_empty() {
                detail.push(Line::from(Span::styled(
                    format!(" {}", c.summary),
                    Style::default().fg(pal.muted),
                )));
            }
            if let Some(repo) = c.repo_path.as_deref().filter(|s| !s.trim().is_empty()) {
                detail.push(Line::from(vec![
                    Span::styled(" Repo:  ", Style::default().fg(pal.dim)),
                    Span::styled(repo.to_string(), Style::default().fg(pal.muted)),
                ]));
            }
            if let Some(diff) = c.diff.as_deref().filter(|s| !s.trim().is_empty()) {
                detail.push(Line::from(Span::styled(
                    " Diff preview:",
                    Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
                )));
                for dline in diff.lines().take(8) {
                    let st = if dline.starts_with('+') && !dline.starts_with("+++") {
                        Style::default().fg(pal.ok)
                    } else if dline.starts_with('-') && !dline.starts_with("---") {
                        Style::default().fg(pal.err)
                    } else if dline.starts_with("@@") {
                        Style::default().fg(pal.tir)
                    } else {
                        Style::default().fg(pal.muted)
                    };
                    detail.push(Line::from(Span::styled(format!("  {dline}"), st)));
                }
            }
            f.render_widget(Paragraph::new(detail).wrap(Wrap { trim: false }), body[2]);
        }
    }

    // Divider + honest safety footer
    f.render_widget(
        Paragraph::new(Span::styled(
            "─".repeat(rows[1].width as usize),
            Style::default().fg(pal.border),
        )),
        rows[1],
    );
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" 🔒 ", Style::default().fg(pal.warn)),
            Span::styled(
                SENTINEL_SAFETY_FOOTER,
                Style::default()
                    .fg(pal.muted)
                    .add_modifier(Modifier::ITALIC),
            ),
        ])),
        rows[2],
    );
}

fn format_staged_pack_gates(pack: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    let gates = pack.get("gates").unwrap_or(pack);
    for (key, label) in [
        ("tir_v41", "TIR-v4.1"),
        ("tir", "TIR"),
        ("bfcl_600", "BFCL-600"),
        ("blind192", "Blind192"),
        ("swe_bench", "SWE-bench"),
        ("draft_tok_s", "Draft tok/s"),
    ] {
        if let Some(v) = gates.get(key) {
            if let Some(f) = v.as_f64() {
                if key == "draft_tok_s" {
                    parts.push(format!("{label}: {f:.0}"));
                } else {
                    parts.push(format!("{label}: {f:.1}%"));
                }
            } else if let Some(s) = v.as_str() {
                parts.push(format!("{label}: {s}"));
            } else if let Some(b) = v.as_bool() {
                parts.push(format!("{label}: {}", if b { "PASS" } else { "FAIL" }));
            }
        }
    }
    if parts.is_empty() {
        if let Some(summary) = pack.get("summary").and_then(|v| v.as_str()) {
            return summary.to_string();
        }
        return "staged metadata present".to_string();
    }
    parts.join(" · ")
}

fn render_morning_desk_modal(
    f: &mut Frame,
    area: Rect,
    snapshot: &MorningDeskSnapshot,
    scroll: usize,
    pal: Palette,
) {
    let w = (area.width * 78 / 100)
        .clamp(48, 96)
        .min(area.width.saturating_sub(2))
        .max(10);
    let h = (area.height * 80 / 100)
        .clamp(12, 30)
        .min(area.height.saturating_sub(2))
        .max(6);
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let rect = Rect::new(x, y, w, h);
    f.render_widget(Clear, rect);

    let block = Block::default()
        .title(" Morning Desk · Ctrl+D (↑/↓ scroll · r refresh · Esc close) ")
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.accent));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let mut lines: Vec<Line<'static>> = Vec::new();

    // 1. Dream Journal / Staged Pack Gate Summary
    lines.push(Line::from(Span::styled(
        " ✦ Dream Journal & Staged Pack",
        Style::default()
            .fg(pal.accent)
            .add_modifier(Modifier::BOLD),
    )));
    if let Some(latest) = snapshot.dream_entries.first() {
        for l in latest.lines().take(4) {
            lines.push(Line::from(Span::styled(
                format!("   {l}"),
                Style::default().fg(pal.text),
            )));
        }
    } else {
        lines.push(Line::from(Span::styled(
            "   No dream journal entries yet (~/.modesty/dream-journal.md).",
            Style::default().fg(pal.dim),
        )));
    }
    if let Some(pack) = &snapshot.staged_pack {
        let pack_name = pack
            .get("pack")
            .or_else(|| pack.get("pack_name"))
            .or_else(|| pack.get("candidate_pack"))
            .and_then(|v| v.as_str())
            .unwrap_or("staged candidate");
        let gate_summary = format_staged_pack_gates(pack);
        lines.push(Line::from(vec![
            Span::styled("   Staged Pack: ", Style::default().fg(pal.dim)),
            Span::styled(
                pack_name.to_string(),
                Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" — {gate_summary}"), Style::default().fg(pal.muted)),
        ]));
    } else {
        lines.push(Line::from(Span::styled(
            "   Staged Pack: none staged (waiting for nightly sleep consolidation).",
            Style::default().fg(pal.dim),
        )));
    }

    lines.push(Line::from(""));

    // 2. Pending Harness / TIR Proposals
    let pending_proposals: Vec<_> = snapshot
        .proposals
        .iter()
        .filter(|p| p.status.is_empty() || p.status.eq_ignore_ascii_case("pending"))
        .collect();
    lines.push(Line::from(vec![
        Span::styled(
            " ✦ Pending Harness / TIR Proposals ",
            Style::default()
                .fg(pal.secondary)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("({} pending / {} total)", pending_proposals.len(), snapshot.proposals.len()),
            Style::default().fg(pal.muted),
        ),
    ]));
    if pending_proposals.is_empty() {
        lines.push(Line::from(Span::styled(
            "   None pending.",
            Style::default().fg(pal.dim),
        )));
    } else {
        for p in pending_proposals.iter().take(6) {
            lines.push(Line::from(vec![
                Span::styled(format!("   • [{}] ", p.layer), Style::default().fg(pal.tir)),
                Span::styled(p.title.clone(), Style::default().fg(pal.text)),
            ]));
        }
    }

    lines.push(Line::from(""));

    // 3. Model Learning Queue + Drafter Status (.bng + avg tok/s)
    let included_count = snapshot
        .frontier_queue
        .iter()
        .filter(|item| item.included)
        .count();
    lines.push(Line::from(vec![
        Span::styled(
            " ✦ Model Learning Queue ",
            Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                "({} included / {} queued)",
                included_count,
                snapshot.frontier_queue.len()
            ),
            Style::default().fg(pal.muted),
        ),
    ]));
    for item in snapshot.frontier_queue.iter().take(4) {
        let mark = if item.included { "✓" } else { "○" };
        let preview: String = item.prompt_preview.chars().take(58).collect();
        lines.push(Line::from(vec![
            Span::styled(
                format!("   {mark} [{}] ", item.domain),
                Style::default().fg(if item.included { pal.ok } else { pal.dim }),
            ),
            Span::styled(preview, Style::default().fg(pal.muted)),
        ]));
    }

    lines.push(Line::from(""));

    lines.push(Line::from(Span::styled(
        " ✦ Drafter & Speed (.bng status)",
        Style::default().fg(pal.tir).add_modifier(Modifier::BOLD),
    )));
    if let Some(dr) = &snapshot.drafter_queue {
        let avg_tok_s = dr
            .get("avg_tok_s")
            .and_then(|v| v.as_f64())
            .map(|n| format!("{n:.1} tok/s"))
            .unwrap_or_else(|| "—".to_string());
        let avg_dl = dr
            .get("avg_dl")
            .and_then(|v| v.as_f64())
            .map(|n| format!(" · avg dl {n:.2}"))
            .unwrap_or_default();
        let needs_refresh = dr
            .get("needs_bng_refresh")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let bng_status = if needs_refresh {
            "needs .bng refresh"
        } else {
            ".bng healthy"
        };
        lines.push(Line::from(vec![
            Span::styled("   Avg speed: ", Style::default().fg(pal.dim)),
            Span::styled(
                format!("{avg_tok_s}{avg_dl}"),
                Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
            ),
            Span::styled("  ·  Status: ", Style::default().fg(pal.dim)),
            Span::styled(
                bng_status,
                Style::default().fg(if needs_refresh { pal.warn } else { pal.ok }),
            ),
        ]));
        if let Some(reason) = dr.get("reason").and_then(|v| v.as_str()) {
            if !reason.trim().is_empty() {
                lines.push(Line::from(Span::styled(
                    format!("   {reason}"),
                    Style::default().fg(pal.muted),
                )));
            }
        }
    } else {
        lines.push(Line::from(Span::styled(
            "   No drafter telemetry yet (~/.modesty/drafter_queue.json).",
            Style::default().fg(pal.dim),
        )));
    }

    let max_scroll = lines.len().saturating_sub(inner.height as usize);
    let scroll_y = scroll.min(max_scroll) as u16;
    let para = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((scroll_y, 0));
    f.render_widget(para, inner);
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

#[allow(clippy::too_many_arguments)]
fn render_ask_user_modal(
    f: &mut Frame,
    area: Rect,
    question: &str,
    options: &[String],
    multi_select: bool,
    cursor: usize,
    checked: &[bool],
    custom_input: &str,
    pal: Palette,
) {
    let w = (area.width * 72 / 100)
        .clamp(46, 86)
        .min(area.width.saturating_sub(2))
        .max(12);
    let desired_h = (options.len() as u16 + 10)
        .clamp(10, 24)
        .min(area.height.saturating_sub(2))
        .max(6);
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(desired_h)) / 2;
    let rect = Rect::new(x, y, w, desired_h);
    f.render_widget(Clear, rect);

    let title = if multi_select {
        " ❓ Question (↑/↓ select · Space toggle · Enter submit · Esc dismiss) "
    } else {
        " ❓ Question (↑/↓ select · Enter submit · type custom · Esc dismiss) "
    };
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.accent));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let mut lines: Vec<Line<'static>> = vec![
        Line::from(Span::styled(
            format!(" {question}"),
            Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];

    for (idx, opt) in options.iter().enumerate() {
        let is_cur = idx == cursor;
        let is_checked = checked.get(idx).copied().unwrap_or(false);
        let marker = if multi_select {
            if is_checked { "[✓]" } else { "[ ]" }
        } else if is_cur {
            "●"
        } else {
            "○"
        };
        let pointer = if is_cur { "▸ " } else { "  " };
        let style = if is_cur {
            Style::default()
                .fg(pal.accent_fg)
                .bg(pal.accent)
                .add_modifier(Modifier::BOLD)
        } else if is_checked {
            Style::default().fg(pal.ok).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(pal.text)
        };
        lines.push(Line::from(Span::styled(
            format!(" {pointer}{marker} {opt}"),
            style,
        )));
    }

    if !options.is_empty() {
        lines.push(Line::from(""));
    }

    let on_custom = cursor >= options.len() || options.is_empty();
    let custom_pointer = if on_custom { "▸ " } else { "  " };
    let mut custom_spans = vec![
        Span::styled(
            format!(" {custom_pointer}Custom: "),
            Style::default()
                .fg(if on_custom { pal.accent } else { pal.dim })
                .add_modifier(if on_custom {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ),
    ];
    if custom_input.is_empty() {
        custom_spans.push(Span::styled(
            if on_custom {
                "type answer…".to_string()
            } else {
                "(optional — start typing or press Tab)".to_string()
            },
            Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
        ));
    } else {
        custom_spans.push(Span::styled(
            custom_input.to_string(),
            Style::default().fg(pal.text),
        ));
    }
    if on_custom {
        custom_spans.push(Span::styled("▍", Style::default().fg(pal.accent)));
    }
    lines.push(Line::from(custom_spans));

    lines.push(Line::from(""));
    let footer = if multi_select {
        " [↑/↓] move  ·  [Space] toggle  ·  [Enter] submit  ·  [Esc] dismiss"
    } else {
        " [↑/↓] move  ·  [Tab] custom  ·  [Enter] submit  ·  [Esc] dismiss"
    };
    lines.push(Line::from(Span::styled(
        footer,
        Style::default().fg(pal.dim),
    )));

    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_bg_tasks_modal(
    f: &mut Frame,
    area: Rect,
    tasks: &[BackgroundTaskInfo],
    selected: usize,
    output_preview: Option<&BackgroundTaskOutput>,
    output_scroll: usize,
    pal: Palette,
) {
    let w = (area.width * 80 / 100)
        .clamp(48, 98)
        .min(area.width.saturating_sub(2))
        .max(12);
    let h = (area.height * 80 / 100)
        .clamp(12, 30)
        .min(area.height.saturating_sub(2))
        .max(6);
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let rect = Rect::new(x, y, w, h);
    f.render_widget(Clear, rect);

    let running_count = tasks.iter().filter(|t| t.running).count();
    let title = format!(
        " Background Tasks · {} running / {} total (↑/↓ select · Enter tail · k kill · r refresh · Esc close) ",
        running_count,
        tasks.len()
    );
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if running_count > 0 { pal.accent } else { pal.muted }));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    if tasks.is_empty() {
        let empty = vec![
            Line::from(""),
            Line::from(Span::styled(
                "  No background tasks running or recorded yet.",
                Style::default().fg(pal.muted),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "  Background shell commands started by Modesty appear here for live tailing and termination.",
                Style::default().fg(pal.dim),
            )),
        ];
        f.render_widget(Paragraph::new(empty).wrap(Wrap { trim: false }), inner);
        return;
    }

    let list_h = (tasks.len() as u16)
        .clamp(1, 7)
        .min(inner.height.saturating_sub(4).max(1));
    let chunks = Layout::vertical([
        Constraint::Length(list_h),
        Constraint::Length(1),
        Constraint::Min(2),
    ])
    .split(inner);

    let list_items: Vec<ListItem> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let is_sel = i == selected;
            let badge = if t.running {
                "●"
            } else if t.exit_code == Some(0) {
                "✓"
            } else {
                "✗"
            };
            let cmd_preview: String = t.command.chars().take(42).collect();
            let pid_str = t
                .pid
                .map(|p| format!(" pid:{p}"))
                .unwrap_or_default();
            let row = format!(
                "  {badge} {} · {} [{} · {:.1}s{pid_str}] — {cmd_preview}",
                short_id(&t.id),
                t.label,
                t.status,
                t.elapsed_secs
            );
            let style = if is_sel {
                Style::default()
                    .fg(pal.accent_fg)
                    .bg(pal.accent)
                    .add_modifier(Modifier::BOLD)
            } else if t.running {
                Style::default().fg(pal.ok)
            } else if t.exit_code == Some(0) {
                Style::default().fg(pal.text)
            } else {
                Style::default().fg(pal.warn)
            };
            ListItem::from(Line::from(Span::styled(row, style)))
        })
        .collect();
    f.render_widget(List::new(list_items), chunks[0]);

    f.render_widget(
        Paragraph::new(Span::styled(
            "─".repeat(chunks[1].width as usize),
            Style::default().fg(pal.border),
        )),
        chunks[1],
    );

    if let Some(out) = output_preview {
        let mut lines: Vec<Line<'static>> = vec![Line::from(vec![
            Span::styled(" Output ", Style::default().fg(pal.accent).add_modifier(Modifier::BOLD)),
            Span::styled(short_id(&out.id), Style::default().fg(pal.text)),
            Span::styled(
                format!(" [{} · {:.1}s]  (PgUp/PgDn scroll · k kill)", out.status, out.elapsed_s),
                Style::default().fg(pal.dim),
            ),
        ])];
        if out.output.trim().is_empty() {
            lines.push(Line::from(Span::styled(
                "  (no output captured yet)",
                Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
            )));
        } else {
            for raw in out.output.lines() {
                lines.push(Line::from(Span::styled(
                    format!("  {}", sanitize_effect_line(raw)),
                    Style::default().fg(pal.code_fg),
                )));
            }
        }
        let max_scroll = lines.len().saturating_sub(chunks[2].height as usize);
        let scroll_y = output_scroll.min(max_scroll) as u16;
        f.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .scroll((scroll_y, 0)),
            chunks[2],
        );
    } else if let Some(t) = tasks.get(selected) {
        let detail = vec![
            Line::from(vec![
                Span::styled(" Command: ", Style::default().fg(pal.dim)),
                Span::styled(t.command.clone(), Style::default().fg(pal.text)),
            ]),
            Line::from(vec![
                Span::styled(" CWD:     ", Style::default().fg(pal.dim)),
                Span::styled(t.cwd.clone(), Style::default().fg(pal.muted)),
            ]),
            Line::from(vec![
                Span::styled(" Log:     ", Style::default().fg(pal.dim)),
                Span::styled(t.log_path.clone(), Style::default().fg(pal.muted)),
            ]),
            Line::from(""),
            Line::from(Span::styled(
                " Press Enter to view tail output · k to kill · r to refresh · Esc to close",
                Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
            )),
        ];
        f.render_widget(Paragraph::new(detail).wrap(Wrap { trim: false }), chunks[2]);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_subagents_modal(
    f: &mut Frame,
    area: Rect,
    items: &[SubagentInfo],
    selected: usize,
    scope_all: bool,
    detail: Option<&SubagentDetail>,
    tab: u8,
    scroll: usize,
    input_mode: &SubagentModalInput,
    input_buf: &str,
    pal: Palette,
) {
    let w = (area.width * 92 / 100)
        .clamp(68, 128)
        .min(area.width.saturating_sub(2))
        .max(1);
    let h = (area.height * 86 / 100)
        .clamp(18, 42)
        .min(area.height.saturating_sub(2))
        .max(1);
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let modal_area = Rect::new(x, y, w, h);

    f.render_widget(Clear, modal_area);

    let active_n = items
        .iter()
        .filter(|s| s.status == "running" || s.status == "paused")
        .count();
    let scope_label = if scope_all { "All Sessions" } else { "This Session" };
    let title = format!(
        " Subagent Fleet ({active_n}/{SUBAGENT_MAX_CONCURRENT} active · {} total · {scope_label}) ",
        items.len()
    );

    let block = Block::default()
        .title(Span::styled(
            title,
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.accent))
        .style(Style::default().bg(pal.bg));
    let inner = block.inner(modal_area);
    f.render_widget(block, modal_area);

    let footer_h = if matches!(input_mode, SubagentModalInput::None) {
        2
    } else {
        3
    };
    let rows = Layout::vertical([Constraint::Min(8), Constraint::Length(footer_h)]).split(inner);
    let cols = Layout::horizontal([Constraint::Percentage(34), Constraint::Percentage(66)])
        .split(rows[0]);

    // Left pane: subagent fleet list
    let list_block = Block::default()
        .title(Span::styled(" Agents ", Style::default().fg(pal.muted)))
        .borders(Borders::RIGHT)
        .border_style(Style::default().fg(pal.border));
    let list_inner = list_block.inner(cols[0]);
    f.render_widget(list_block, cols[0]);

    if items.is_empty() {
        let empty = Paragraph::new(vec![
            Line::from(""),
            Line::from(Span::styled(
                " No subagents yet.",
                Style::default().fg(pal.dim),
            )),
            Line::from(""),
            Line::from(Span::styled(
                " Press `n` to spawn one,",
                Style::default().fg(pal.muted),
            )),
            Line::from(Span::styled(
                " or `f` to view all sessions.",
                Style::default().fg(pal.muted),
            )),
        ]);
        f.render_widget(empty, list_inner);
    } else {
        let list_items: Vec<ListItem> = items
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let is_sel = i == selected;
                let (glyph, col) = match s.status.as_str() {
                    "running" => ("●", pal.accent),
                    "paused" => ("⏸", pal.warn),
                    "done" | "stopped" => ("✓", pal.ok),
                    _ => ("✗", pal.err),
                };
                let secs = format!("{:.1}s", s.elapsed_ms as f64 / 1000.0);
                let step_txt = if s.max_steps > 0 {
                    format!("{}/{}", s.step, s.max_steps)
                } else {
                    String::new()
                };
                let ro = if s.read_only { " RO" } else { "" };
                let row_bg = if is_sel { pal.code_bg } else { pal.bg };
                let act: String = s.last_activity.chars().take(28).collect();
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(format!(" {glyph} "), Style::default().fg(col)),
                        Span::styled(
                            s.role.clone(),
                            Style::default()
                                .fg(if is_sel { pal.accent } else { pal.text })
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(ro, Style::default().fg(pal.tir)),
                        Span::styled(format!("  {step_txt} {secs}"), Style::default().fg(pal.dim)),
                    ]),
                    Line::from(vec![
                        Span::raw("   "),
                        Span::styled(act, Style::default().fg(pal.muted)),
                    ]),
                ])
                .style(Style::default().bg(row_bg))
            })
            .collect();
        f.render_widget(List::new(list_items), list_inner);
    }

    // Right pane: header + tabs + scrollable live detail
    let right_rows = Layout::vertical([
        Constraint::Length(4),
        Constraint::Length(1),
        Constraint::Min(4),
    ])
    .split(cols[1]);

    if let Some(sel) = detail.map(|d| &d.info).or_else(|| items.get(selected)) {
        let status_col = match sel.status.as_str() {
            "running" => pal.accent,
            "paused" => pal.warn,
            "done" | "stopped" => pal.ok,
            _ => pal.err,
        };
        let secs = format!("{:.1}s", sel.elapsed_ms as f64 / 1000.0);
        let hdr = vec![
            Line::from(vec![
                Span::raw(" "),
                Span::styled(
                    sel.role.clone(),
                    Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(" ({}) ", sel.id), Style::default().fg(pal.dim)),
                Span::styled(
                    format!("[{}]", sel.status.to_uppercase()),
                    Style::default().fg(status_col).add_modifier(Modifier::BOLD),
                ),
                if sel.read_only {
                    Span::styled(" · READ-ONLY", Style::default().fg(pal.tir))
                } else {
                    Span::styled(" · WRITE", Style::default().fg(pal.warn))
                },
            ]),
            Line::from(vec![
                Span::styled(
                    format!(
                        " step {}/{} · {} TIR hops · {} tools · {} steers · {secs}",
                        sel.step, sel.max_steps, sel.tir_hops, sel.tool_calls, sel.steering_count
                    ),
                    Style::default().fg(pal.muted),
                ),
                if !sel.model.is_empty() {
                    Span::styled(format!(" · {}", sel.model), Style::default().fg(pal.dim))
                } else {
                    Span::raw("")
                },
            ]),
            Line::from(vec![
                Span::styled(" task: ", Style::default().fg(pal.dim)),
                Span::styled(
                    sanitize_effect_line(&sel.prompt_preview),
                    Style::default().fg(pal.text),
                ),
            ]),
        ];
        f.render_widget(Paragraph::new(hdr), right_rows[0]);

        // Tab strip
        let tab_style = |idx: u8| {
            if tab == idx {
                Style::default()
                    .fg(pal.accent)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                Style::default().fg(pal.dim)
            }
        };
        let tabs_line = Line::from(vec![
            Span::raw(" "),
            Span::styled("[1] Live Trace", tab_style(0)),
            Span::raw("   "),
            Span::styled("[2] Summary", tab_style(1)),
            Span::raw("   "),
            Span::styled("[3] Transcript", tab_style(2)),
        ]);
        f.render_widget(Paragraph::new(tabs_line), right_rows[1]);

        // Body lines
        let mut body: Vec<Line<'static>> = Vec::new();
        match tab {
            0 => {
                if let Some(d) = detail {
                    if d.events.is_empty() {
                        body.push(Line::from(Span::styled(
                            " Waiting for trace events…",
                            Style::default().fg(pal.dim),
                        )));
                    } else {
                        for ev in &d.events {
                            let badge_col = match ev.kind.as_str() {
                                "steer" => pal.secondary,
                                "tir_hop" => pal.tir,
                                "tool" | "tool_done" => {
                                    if ev.ok == Some(false) {
                                        pal.err
                                    } else {
                                        pal.ok
                                    }
                                }
                                "pause" | "stop" => pal.warn,
                                "error" | "killed" => pal.err,
                                "done" => pal.ok,
                                _ => pal.muted,
                            };
                            let ts_s = format!("+{:.1}s", ev.elapsed_ms as f64 / 1000.0);
                            body.push(Line::from(vec![
                                Span::styled(format!(" {ts_s:>6} "), Style::default().fg(pal.dim)),
                                Span::styled(
                                    format!("[{:<9}] ", ev.kind),
                                    Style::default().fg(badge_col),
                                ),
                                Span::styled(
                                    sanitize_effect_line(&ev.label),
                                    Style::default().fg(pal.text),
                                ),
                            ]));
                            if !ev.detail.trim().is_empty() {
                                body.push(Line::from(vec![
                                    Span::raw("                  "),
                                    Span::styled(
                                        sanitize_effect_line(&ev.detail),
                                        Style::default().fg(pal.dim),
                                    ),
                                ]));
                            }
                        }
                    }
                }
            }
            1 => {
                let text = if sel.summary.trim().is_empty() {
                    "(No summary yet — subagent is still working.)".to_string()
                } else {
                    sel.summary.clone()
                };
                for line in text.lines() {
                    body.push(Line::from(Span::styled(
                        format!(" {line}"),
                        Style::default().fg(pal.text),
                    )));
                }
            }
            _ => {
                if let Some(d) = detail {
                    for msg in &d.messages {
                        if msg.role == "system" {
                            continue;
                        }
                        let role_col = match msg.role.as_str() {
                            "user" => pal.secondary,
                            "assistant" => pal.accent,
                            "tool" => pal.tir,
                            _ => pal.dim,
                        };
                        let label = match msg.name.as_deref() {
                            Some(n) => format!("{} ({n})", msg.role),
                            None => msg.role.clone(),
                        };
                        body.push(Line::from(Span::styled(
                            format!(" ── {label} ──"),
                            Style::default().fg(role_col).add_modifier(Modifier::BOLD),
                        )));
                        for l in msg.content.lines().take(24) {
                            body.push(Line::from(Span::styled(
                                format!(" {l}"),
                                Style::default().fg(pal.text),
                            )));
                        }
                        body.push(Line::from(""));
                    }
                }
            }
        }
        let content_block = Block::default()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(pal.border));
        f.render_widget(
            Paragraph::new(body)
                .block(content_block)
                .wrap(Wrap { trim: false })
                .scroll((scroll.min(u16::MAX as usize) as u16, 0)),
            right_rows[2],
        );
    }

    // Bottom steering / key legend bar
    let footer_block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(pal.border));
    let footer_inner = footer_block.inner(rows[1]);
    f.render_widget(footer_block, rows[1]);

    match input_mode {
        SubagentModalInput::None => {
            let legend = Line::from(vec![
                Span::styled(" s/Enter", Style::default().fg(pal.accent).add_modifier(Modifier::BOLD)),
                Span::styled(" steer/follow-up  ", Style::default().fg(pal.dim)),
                Span::styled("i", Style::default().fg(pal.warn).add_modifier(Modifier::BOLD)),
                Span::styled(" interrupt&steer  ", Style::default().fg(pal.dim)),
                Span::styled("p", Style::default().fg(pal.text)),
                Span::styled(" pause/resume  ", Style::default().fg(pal.dim)),
                Span::styled("x", Style::default().fg(pal.text)),
                Span::styled(" stop  ", Style::default().fg(pal.dim)),
                Span::styled("K", Style::default().fg(pal.err)),
                Span::styled(" kill  ", Style::default().fg(pal.dim)),
                Span::styled("n", Style::default().fg(pal.ok)),
                Span::styled(" spawn  ", Style::default().fg(pal.dim)),
                Span::styled("f", Style::default().fg(pal.text)),
                Span::styled(" scope  ", Style::default().fg(pal.dim)),
                Span::styled("Esc", Style::default().fg(pal.dim)),
                Span::styled(" close", Style::default().fg(pal.dim)),
            ]);
            f.render_widget(Paragraph::new(legend), footer_inner);
        }
        SubagentModalInput::Steer { interrupt } => {
            let prompt_lbl = if *interrupt {
                " ⚡ INTERRUPT & STEER > "
            } else {
                " ↗ STEER / FOLLOW-UP > "
            };
            let line = Line::from(vec![
                Span::styled(
                    prompt_lbl,
                    Style::default()
                        .fg(if *interrupt { pal.warn } else { pal.accent })
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(input_buf.to_string(), Style::default().fg(pal.text)),
                Span::styled("█", Style::default().fg(pal.accent)),
            ]);
            let hint = Line::from(Span::styled(
                " Enter to send (prefix `!` to interrupt immediately) · Esc to cancel",
                Style::default().fg(pal.dim),
            ));
            f.render_widget(Paragraph::new(vec![line, hint]), footer_inner);
        }
        SubagentModalInput::SpawnRole => {
            let line = Line::from(vec![
                Span::styled(
                    " ⚡ SPAWN ROLE (research/coder/reviewer/accountant) > ",
                    Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
                ),
                Span::styled(input_buf.to_string(), Style::default().fg(pal.text)),
                Span::styled("█", Style::default().fg(pal.ok)),
            ]);
            let hint = Line::from(Span::styled(
                " Enter to set task prompt (default: research) · Esc to cancel",
                Style::default().fg(pal.dim),
            ));
            f.render_widget(Paragraph::new(vec![line, hint]), footer_inner);
        }
        SubagentModalInput::SpawnPrompt { role } => {
            let line = Line::from(vec![
                Span::styled(
                    format!(" ⚡ TASK FOR [{role}] > "),
                    Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
                ),
                Span::styled(input_buf.to_string(), Style::default().fg(pal.text)),
                Span::styled("█", Style::default().fg(pal.ok)),
            ]);
            let hint = Line::from(Span::styled(
                " Enter to launch specialist subagent · Esc to cancel",
                Style::default().fg(pal.dim),
            ));
            f.render_widget(Paragraph::new(vec![line, hint]), footer_inner);
        }
    }
}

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
    fn brand_theme_is_default_with_variation6_palette() {
        assert_eq!(TuiTheme::default(), TuiTheme::Brand);
        assert_eq!(TuiTheme::parse("brand"), Some(TuiTheme::Brand));
        assert_eq!(TuiTheme::parse("variation-6"), Some(TuiTheme::Brand));
        let pal = TuiTheme::Brand.palette();
        assert_eq!(pal.accent, BRAND_CORAL); // Coral Orange C-04 #FE6850
        assert_eq!(pal.secondary, BRAND_TEAL); // LED Teal T-05 #40B4AE
        assert_eq!(pal.tir, BRAND_TEAL);
        assert_eq!(pal.text, BRAND_OFF_WHITE); // Off-White W-03 #DDD9CD
        assert_eq!(pal.muted, BRAND_STEEL); // Steel Gray S-02 #83827E
        assert_eq!(pal.border, BRAND_CHARCOAL); // Charcoal N-01 #413D3A
        assert_eq!(pal.bg, BRAND_CHARCOAL_BG);
        // Legacy themes keep the terminal background (no forced paint).
        assert_eq!(TuiTheme::Instrument.palette().bg, Color::Reset);
        let lines = render_brand_emblem_lines(0.5);
        assert_eq!(lines.len(), 7);
        assert!(lines.iter().any(|l| l.to_string().contains("MODESTY")));
        assert!(lines.iter().any(|l| l.to_string().contains("PRIV GATEWAY")));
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
                provider: Some("local".into()),
                note: None,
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

    fn buffer_text(term: &Terminal<ratatui::backend::TestBackend>) -> String {
        let buf = term.backend().buffer();
        let area = buf.area;
        let mut out = String::new();
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn header_renders_living_scope_audit_seal_and_sentinels() {
        use modesty_core::ScopesFile;
        use ratatui::backend::TestBackend;

        let scopes = ScopesFile::builtin_defaults();
        let accounting = scopes.get("accounting").unwrap().clone();
        let mut state = AppState {
            session_id: Some("sess-abcdef12".into()),
            active_scope: Some(accounting),
            audit_report: Some(AuditVerifyReport {
                ok: true,
                total: 12,
                verified: 12,
                legacy_unhashed: 0,
                head_hash: "a1b2c3d4e5f6070899aabbccddeeff00".into(),
                broken_rowid: None,
                broken_id: None,
                message: "verified".into(),
            }),
            speculate_mode: true,
            ..Default::default()
        };
        state.upsert_sentinel_case(SentinelCase {
            id: "sc-1".into(),
            issue_hash: "h1".into(),
            source: "code".into(),
            title: "test_delete_file_diff failed".into(),
            summary: "regression on save".into(),
            proof: "Reproduced in bwrap (38ms)".into(),
            repo_path: Some("~/modesty".into()),
            diff: Some("--- a/lib.rs\n+++ b/lib.rs\n@@ -1 +1 @@\n-old\n+new".into()),
            melange_recording: None,
            severity: "high".into(),
            status: "open".into(),
            created_at: "2026-12-01T00:00:00Z".into(),
            updated_at: "2026-12-01T00:00:00Z".into(),
            resolution_note: None,
        });

        let mut term = Terminal::new(TestBackend::new(140, 24)).unwrap();
        term.draw(|f| render(f, &mut state)).unwrap();
        let txt = buffer_text(&term);
        assert!(txt.contains("[Scope: Accounting 🔒"), "got:\n{txt}");
        assert!(txt.contains("No-Export]"), "got:\n{txt}");
        assert!(txt.contains("✓ Checked"), "got:\n{txt}");
        assert!(txt.contains("Sentinels: ●●● (1)"), "got:\n{txt}");
        assert!(txt.contains("[Spec ×4]"), "got:\n{txt}");

        // Broken seal renders red warning and plain-English banner
        state.audit_report.as_mut().unwrap().ok = false;
        term.draw(|f| render(f, &mut state)).unwrap();
        let broken_txt = buffer_text(&term);
        assert!(broken_txt.contains("⚠ Seal Broken"), "got:\n{broken_txt}");
        assert!(
            broken_txt.contains("This recording does not check out"),
            "got:\n{broken_txt}"
        );
    }

    #[test]
    fn speculate_k4_ghost_race_updates_lanes_and_promotes_winner() {
        use ratatui::backend::TestBackend;

        let mut state = AppState {
            speculate_mode: true,
            ghost_race: Some(GhostRaceState::new_running("fix parser")),
            ..Default::default()
        };
        state.apply_speculate_event(&SpeculateEvent::LaneStart {
            lane: 0,
            label: "Ghost A".into(),
            temperature: 0.0,
            session_header: "spec-1-lane-0".into(),
        });
        state.apply_speculate_event(&SpeculateEvent::LaneUpdate {
            lane: 0,
            label: "Ghost A".into(),
            status: "passed".into(),
            delta_preview: "VERIFIED PASS".into(),
            tir_hops: 2,
            tir_errors: 0,
            decode_tok_s: 612.0,
            verified_pass: true,
        });
        state.apply_speculate_event(&SpeculateEvent::LaneUpdate {
            lane: 1,
            label: "Ghost B".into(),
            status: "folded".into(),
            delta_preview: "failed test".into(),
            tir_hops: 1,
            tir_errors: 1,
            decode_tok_s: 580.0,
            verified_pass: false,
        });
        state.apply_speculate_event(&SpeculateEvent::LaneUpdate {
            lane: 2,
            label: "Ghost C".into(),
            status: "folded".into(),
            delta_preview: "rule broken".into(),
            tir_hops: 1,
            tir_errors: 1,
            decode_tok_s: 570.0,
            verified_pass: false,
        });

        let mut term = Terminal::new(TestBackend::new(120, 24)).unwrap();
        term.draw(|f| render(f, &mut state)).unwrap();
        let mid_txt = buffer_text(&term);
        assert!(mid_txt.contains("Ghost Race (K=4)"), "got:\n{mid_txt}");
        assert!(mid_txt.contains("★ A: PASS"), "got:\n{mid_txt}");
        assert!(mid_txt.contains("✗ B: folded"), "got:\n{mid_txt}");
        assert!(mid_txt.contains("✗ C: folded"), "got:\n{mid_txt}");
        assert!(mid_txt.contains("⟳ D: running…"), "got:\n{mid_txt}");

        let winner = SpeculateLaneResult {
            lane: 0,
            label: "Ghost A".into(),
            temperature: 0.0,
            status: "winner".into(),
            verified_pass: true,
            score: 140.0,
            tir_hops: 2,
            tir_errors: 0,
            decode_tok_s: 612.0,
            elapsed_ms: 420,
            content: "Applied clean parser fix.\nVERIFIED PASS".into(),
            reasoning: "Checked edge case".into(),
            diff_preview: None,
            reason: "VERIFIED PASS · 2 TIR hop(s), 0 errors".into(),
        };
        let folded_b = SpeculateLaneResult {
            lane: 1,
            label: "Ghost B".into(),
            status: "folded".into(),
            verified_pass: false,
            score: 10.0,
            ..winner.clone()
        };
        state.apply_speculate_event(&SpeculateEvent::SpeculateDone {
            winner_lane: 0,
            winner: winner.clone(),
            lanes: vec![winner, folded_b],
            elapsed_ms: 450,
        });

        let last = state.messages.last().expect("winner promoted to transcript");
        assert_eq!(last.role, Some(Role::Assistant));
        assert!(last.text.contains("Applied clean parser fix."));
        assert!(last.footer.as_deref().unwrap_or("").contains("★ Ghost A won"));
    }

    #[test]
    fn melange_ribbon_renders_online_and_honest_offline_states() {
        use ratatui::backend::TestBackend;

        let mut state = AppState::default();
        state.melange.open = true;
        state.melange.focused = true;
        state.melange.online = false;

        let mut term = Terminal::new(TestBackend::new(132, 24)).unwrap();
        term.draw(|f| render(f, &mut state)).unwrap();
        let offline_txt = buffer_text(&term);
        assert!(offline_txt.contains("offline"), "got:\n{offline_txt}");
        assert!(
            offline_txt.contains("keys: space play/pause · ←/→ step · i try differently · n note · w where-from · g rules · Esc close"),
            "got:\n{offline_txt}"
        );

        // Online state with shaded fork scrubber
        state.melange.online = true;
        state.melange.step = 25;
        state.melange.total_steps = 153;
        state.melange.fork_step = Some(10);
        state.melange.seal_checked = Some(true);
        state.melange.branch_label = "Original".into();
        state.melange.fidelity_label = "full recording".into();

        term.draw(|f| render(f, &mut state)).unwrap();
        let online_txt = buffer_text(&term);
        assert!(online_txt.contains("[<<] [> play] [>>]"), "got:\n{online_txt}");
        assert!(online_txt.contains("step 25/153"), "got:\n{online_txt}");
        assert!(online_txt.contains("Original | checked | full recording"), "got:\n{online_txt}");
        assert!(online_txt.contains('╏') && online_txt.contains('●'), "got:\n{online_txt}");
    }

    #[tokio::test]
    async fn melange_ribbon_keys_do_not_collide_with_prompt_when_focused_or_closed() {
        let mut state = AppState::default();
        state.melange.open = true;
        state.melange.focused = true;
        state.melange.online = true;
        state.melange.step = 5;
        state.melange.total_steps = 20;

        // Space toggles play without inserting space into prompt input
        handle_melange_key(&mut state, KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)).await;
        assert!(state.melange.playing);
        assert!(state.input.is_empty());

        // `i` opens inline Try Differently prompt without mutating chat input
        handle_melange_key(&mut state, KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE)).await;
        assert_eq!(state.melange.prompt_mode, Some(MelangePromptMode::TryDifferently));
        assert!(state.input.is_empty());

        // Esc cancels inline prompt, then second Esc closes ribbon
        handle_melange_key(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)).await;
        assert_eq!(state.melange.prompt_mode, None);
        assert!(state.melange.open);
        handle_melange_key(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)).await;
        assert!(!state.melange.open);
        assert!(!state.melange.focused);
    }

    #[test]
    fn scope_sentinel_and_morning_desk_modals_render_cleanly() {
        use modesty_core::{FrontierQueueItem, ProposalItem, ScopesFile};
        use ratatui::backend::TestBackend;

        let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();

        // 1. Scope Switcher modal with Rule Zero compartment details
        let mut state = AppState::default();
        let scopes = ScopesFile::builtin_defaults().list();
        let acct_idx = scopes.iter().position(|s| s.name == "accounting").unwrap();
        state.modal = Some(ActiveModal::ScopePicker {
            scopes,
            selected: acct_idx,
        });
        term.draw(|f| render(f, &mut state)).unwrap();
        let scope_txt = buffer_text(&term);
        assert!(scope_txt.contains("Accounting"), "got:\n{scope_txt}");
        assert!(scope_txt.contains("No-Export"), "got:\n{scope_txt}");
        assert!(scope_txt.contains("AES-256-GCM"), "got:\n{scope_txt}");

        // 2. Sentinel Pulse Drawer with case proof, diff, and honest safety footer
        state.modal = Some(ActiveModal::SentinelDrawer {
            cases: vec![SentinelCase {
                id: "sc-42".into(),
                issue_hash: "h42".into(),
                source: "ledger".into(),
                title: "2026.beancount imbalance".into(),
                summary: "Expense posting off by $0.04".into(),
                proof: "Reproduced in bwrap (31ms) · Ghost Fix Verified ✓".into(),
                repo_path: Some("~/bearden-ledger".into()),
                diff: Some("--- a/2026.beancount\n+++ b/2026.beancount\n@@ -1 +1 @@\n-10.00\n+10.04".into()),
                melange_recording: None,
                severity: "medium".into(),
                status: "open".into(),
                created_at: "2026-12-01T00:00:00Z".into(),
                updated_at: "2026-12-01T00:00:00Z".into(),
                resolution_note: None,
            }],
            selected: 0,
        });
        term.draw(|f| render(f, &mut state)).unwrap();
        let sent_txt = buffer_text(&term);
        assert!(sent_txt.contains("2026.beancount imbalance"), "got:\n{sent_txt}");
        assert!(sent_txt.contains("Reproduced in bwrap"), "got:\n{sent_txt}");
        assert!(sent_txt.contains(SENTINEL_SAFETY_FOOTER), "got:\n{sent_txt}");

        // 3. Morning Desk modal
        state.modal = Some(ActiveModal::MorningDesk {
            snapshot: MorningDeskSnapshot {
                dream_journal: "## Dream 8\nConsolidated 14 verified pairs.".into(),
                dream_entries: vec!["## Dream 8\nConsolidated 14 verified pairs.".into()],
                staged_pack: Some(serde_json::json!({
                    "pack": "inkling-v8.basalt",
                    "bfcl_600": 93.4,
                    "tir_v41": 100.0
                })),
                proposals: vec![ProposalItem {
                    id: "p1".into(),
                    file_name: "p1.json".into(),
                    title: "Fix TIR escaped quote parser".into(),
                    layer: "harness".into(),
                    status: "pending".into(),
                    summary: "shadow patch passes 20/20".into(),
                    created_at: "2026-12-01T03:00:00Z".into(),
                    diff: None,
                    repo_path: None,
                    raw: Value::Null,
                }],
                frontier_queue: vec![FrontierQueueItem {
                    id: "f1".into(),
                    index: 0,
                    included: true,
                    domain: "code".into(),
                    prompt_preview: "fix rust lifetime in parser".into(),
                    tags: vec![],
                    raw: Value::Null,
                }],
                drafter_queue: Some(serde_json::json!({
                    "avg_tok_s": 642.5,
                    "avg_dl": 2.8,
                    "needs_bng_refresh": false,
                    "reason": "Healthy decode speed."
                })),
                data_dir: "/tmp".into(),
            },
            scroll: 0,
        });
        term.draw(|f| render(f, &mut state)).unwrap();
        let desk_txt = buffer_text(&term);
        assert!(desk_txt.contains("Morning Desk"), "got:\n{desk_txt}");
        assert!(desk_txt.contains("inkling-v8.basalt"), "got:\n{desk_txt}");
        assert!(desk_txt.contains("BFCL-600: 93.4%"), "got:\n{desk_txt}");
        assert!(desk_txt.contains("Fix TIR escaped quote parser"), "got:\n{desk_txt}");
        assert!(desk_txt.contains("642.5 tok/s"), "got:\n{desk_txt}");
        assert!(desk_txt.contains(".bng healthy"), "got:\n{desk_txt}");
    }

    #[test]
    fn http_response_parser_handles_plain_and_chunked() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"ok\":true}";
        let (st, body) = parse_http_response(plain).unwrap();
        assert_eq!(st, 200);
        assert_eq!(body, "{\"ok\":true}");

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"ok\":t\r\n4\r\nrue}\r\n0\r\n\r\n";
        let (st2, body2) = parse_http_response(chunked).unwrap();
        assert_eq!(st2, 200);
        assert_eq!(body2, "{\"ok\":true}");
    }

    #[test]
    fn todo_updated_renders_compact_strip_above_prompt() {
        use ratatui::backend::TestBackend;

        let mut state = AppState::default();
        assert!(format_todo_summary(&state.active_todos).is_none());

        state.apply_event(&StreamEvent::TodoUpdated {
            items: vec![
                TodoItem {
                    id: "1".into(),
                    content: "Audit core stream events".into(),
                    status: "completed".into(),
                },
                TodoItem {
                    id: "2".into(),
                    content: "Wire TUI modal handlers".into(),
                    status: "completed".into(),
                },
                TodoItem {
                    id: "3".into(),
                    content: "Verify workspace release build".into(),
                    status: "in_progress".into(),
                },
                TodoItem {
                    id: "4".into(),
                    content: "Report wave summary".into(),
                    status: "pending".into(),
                },
            ],
        });

        assert_eq!(state.active_todos.len(), 4);
        assert_eq!(
            format_todo_summary(&state.active_todos),
            Some((2, 4, "Verify workspace release build".into()))
        );

        let mut term = Terminal::new(TestBackend::new(100, 20)).unwrap();
        term.draw(|f| render(f, &mut state)).unwrap();
        let txt = buffer_text(&term);
        assert!(
            txt.contains("✓ 2/4 tasks · Verify workspace release build"),
            "got:\n{txt}"
        );

        // When all tasks are completed, strip reflects 4/4 · all done
        state.apply_event(&StreamEvent::TodoUpdated {
            items: vec![
                TodoItem {
                    id: "1".into(),
                    content: "Step 1".into(),
                    status: "completed".into(),
                },
                TodoItem {
                    id: "2".into(),
                    content: "Step 2".into(),
                    status: "done".into(),
                },
            ],
        });
        term.draw(|f| render(f, &mut state)).unwrap();
        let done_txt = buffer_text(&term);
        assert!(done_txt.contains("✓ 2/2 tasks · all done"), "got:\n{done_txt}");

        // Clearing todos hides the strip
        state.apply_event(&StreamEvent::TodoUpdated { items: Vec::new() });
        term.draw(|f| render(f, &mut state)).unwrap();
        let empty_txt = buffer_text(&term);
        assert!(!empty_txt.contains("tasks"), "got:\n{empty_txt}");
    }

    #[test]
    fn ask_user_event_opens_modal_renders_and_builds_submissions() {
        use ratatui::backend::TestBackend;

        let mut state = AppState::default();
        state.apply_event(&StreamEvent::AskUser {
            id: "ask-42".into(),
            question: "Which target environments should we deploy?".into(),
            options: vec!["staging".into(), "canary".into(), "production".into()],
            multi_select: true,
        });

        assert_eq!(state.live_status.as_deref(), Some("waiting for your answer"));
        match &mut state.modal {
            Some(ActiveModal::AskUser {
                id,
                options,
                multi_select,
                cursor,
                checked,
                custom_input,
                ..
            }) => {
                assert_eq!(id, "ask-42");
                assert!(*multi_select);
                assert_eq!(options.len(), 3);
                checked[0] = true;
                checked[2] = true;
                *cursor = 2;
                let (ans, sel) =
                    build_ask_user_submission(options, *multi_select, *cursor, checked, custom_input);
                assert_eq!(sel, vec!["staging".to_string(), "production".to_string()]);
                assert_eq!(ans, "staging, production");
            }
            _ => panic!("expected AskUser modal"),
        }

        let mut term = Terminal::new(TestBackend::new(110, 26)).unwrap();
        term.draw(|f| render(f, &mut state)).unwrap();
        let txt = buffer_text(&term);
        assert!(
            txt.contains("Which target environments should we deploy?"),
            "got:\n{txt}"
        );
        assert!(txt.contains("[✓] staging"), "got:\n{txt}");
        assert!(txt.contains("[ ] canary"), "got:\n{txt}");
        assert!(txt.contains("[✓] production"), "got:\n{txt}");
        assert!(txt.contains("Custom:"), "got:\n{txt}");

        // Single-select option vs custom answer submission
        let opts = vec!["Alpha".to_string(), "Beta".to_string()];
        assert_eq!(
            build_ask_user_submission(&opts, false, 1, &[false, false], ""),
            ("Beta".to_string(), vec!["Beta".to_string()])
        );
        assert_eq!(
            build_ask_user_submission(&opts, false, 2, &[false, false], "Gamma custom"),
            ("Gamma custom".to_string(), Vec::new())
        );
        assert_eq!(
            build_ask_user_submission(&[], false, 0, &[], "Freeform reply"),
            ("Freeform reply".to_string(), Vec::new())
        );
    }

    #[test]
    fn subagent_start_and_done_render_live_chips_in_activity_feed() {
        let mut state = AppState::default();
        state.apply_event(&StreamEvent::SubagentStart {
            id: "sub-1".into(),
            role: "research".into(),
            persona: "code-analyst".into(),
            prompt_preview: "Inspect crate dependencies".into(),
        });

        assert_eq!(state.live_status.as_deref(), Some("⚡ research · running…"));
        let running_lines: Vec<String> = build_conversation_lines(&state)
            .iter()
            .map(|l| l.to_string())
            .collect();
        assert!(
            running_lines.iter().any(|l| l.contains("⚡ research · running…")),
            "got: {running_lines:?}"
        );

        state.apply_event(&StreamEvent::SubagentDone {
            id: "sub-1".into(),
            role: "research".into(),
            status: "ok".into(),
            elapsed_ms: 1200,
            tir_hops: 4,
            summary: "Found 8 workspace crates cleanly wired.".into(),
        });

        assert_eq!(
            state.live_status.as_deref(),
            Some("✓ research · 4 hops · 1.2s")
        );
        let done_lines: Vec<String> = build_conversation_lines(&state)
            .iter()
            .map(|l| l.to_string())
            .collect();
        assert!(
            done_lines.iter().any(|l| l.contains("✓ research · 4 hops · 1.2s")),
            "got: {done_lines:?}"
        );
        assert!(
            !done_lines.iter().any(|l| l.contains("running…")),
            "running chip should transition in-place: {done_lines:?}"
        );

        // Expanded trace reveals summary underneath chip
        state.thinking_visible = true;
        let expanded: Vec<String> = build_conversation_lines(&state)
            .iter()
            .map(|l| l.to_string())
            .collect();
        assert!(
            expanded
                .iter()
                .any(|l| l.contains("Found 8 workspace crates cleanly wired.")),
            "got: {expanded:?}"
        );
    }

    #[test]
    fn subagents_modal_and_progress_render_cleanly() {
        let mut state = AppState::default();
        state.apply_event(&StreamEvent::SubagentStart {
            id: "sub-42".into(),
            role: "coder".into(),
            persona: "coder".into(),
            prompt_preview: "Add steering bar".into(),
        });
        state.apply_event(&StreamEvent::SubagentProgress {
            id: "sub-42".into(),
            role: "coder".into(),
            status: "running".into(),
            step: 3,
            max_steps: 8,
            tir_hops: 5,
            tool_calls: 2,
            elapsed_ms: 4100,
            activity: "edit_file src/lib.rs".into(),
            kind: Some("tool".into()),
        });
        assert!(
            state
                .live_status
                .as_deref()
                .unwrap_or("")
                .contains("3/8"),
            "got: {:?}",
            state.live_status
        );
        let info = SubagentInfo {
            id: "sub-42".into(),
            parent_session_id: "sess-1".into(),
            scope: Some("code".into()),
            role: "coder".into(),
            persona: "coder".into(),
            model: "inkling2-mini".into(),
            thinking_level: "high".into(),
            read_only: false,
            status: "running".into(),
            step: 3,
            max_steps: 8,
            elapsed_ms: 4100,
            tir_hops: 5,
            tool_calls: 2,
            last_activity: "edit_file src/lib.rs".into(),
            prompt: "Add steering bar".into(),
            prompt_preview: "Add steering bar".into(),
            summary: String::new(),
            steering_count: 1,
            created_at: "2026-12-04T00:00:00Z".into(),
            updated_at: "2026-12-04T00:00:04Z".into(),
        };
        state.session_subagents = vec![info.clone()];
        state.modal = Some(ActiveModal::Subagents {
            items: vec![info.clone()],
            selected: 0,
            scope_all: false,
            detail: Some(SubagentDetail {
                info,
                events: vec![],
                messages: vec![],
                live_reasoning: String::new(),
                live_content: String::new(),
            }),
            tab: 0,
            scroll: 0,
            input_mode: SubagentModalInput::Steer { interrupt: true },
            input_buf: "focus on tests".into(),
        });
        let backend = ratatui::backend::TestBackend::new(110, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render(f, &mut state)).unwrap();
        let rendered = format!("{:?}", terminal.backend().buffer());
        assert!(rendered.contains("Subagent Fleet"));
        assert!(rendered.contains("INTERRUPT & STEER"));
    }

    #[test]
    fn checkpoint_created_records_latest_and_surfaces_undo_hint() {
        use ratatui::backend::TestBackend;

        let mut state = AppState {
            session_id: Some("sess-cp1".into()),
            sidebar_visible: true,
            ..Default::default()
        };
        state.apply_event(&StreamEvent::CheckpointCreated {
            session_id: "sess-cp1".into(),
            turn_id: "turn-007".into(),
            tree_hash: "deadbeef1234567890abcdef".into(),
            label: "before edit".into(),
        });

        let cp = state
            .latest_checkpoint
            .as_ref()
            .expect("latest checkpoint recorded");
        assert_eq!(cp.session_id, "sess-cp1");
        assert_eq!(cp.turn_id, "turn-007");
        assert_eq!(cp.tree_hash, "deadbeef1234567890abcdef");

        let lines: Vec<String> = build_conversation_lines(&state)
            .iter()
            .map(|l| l.to_string())
            .collect();
        assert!(
            lines
                .iter()
                .any(|l| l.contains("deadbeef") && l.contains("/undo restores checkpoint")),
            "got: {lines:?}"
        );

        let mut term = Terminal::new(TestBackend::new(120, 24)).unwrap();
        term.draw(|f| render(f, &mut state)).unwrap();
        let txt = buffer_text(&term);
        assert!(txt.contains("/undo"), "got:\n{txt}");
        assert!(txt.contains("checkpoint (/undo)"), "got:\n{txt}");
    }

    #[test]
    fn bg_tasks_modal_renders_list_and_tail_output() {
        use ratatui::backend::TestBackend;

        let mut term = Terminal::new(TestBackend::new(120, 26)).unwrap();
        let mut state = AppState::default();

        // Empty state
        state.modal = Some(ActiveModal::BackgroundTasks {
            tasks: Vec::new(),
            selected: 0,
            output_preview: None,
            output_scroll: 0,
        });
        term.draw(|f| render(f, &mut state)).unwrap();
        let empty_txt = buffer_text(&term);
        assert!(
            empty_txt.contains("No background tasks running"),
            "got:\n{empty_txt}"
        );

        // Populated task list with tail output preview
        state.modal = Some(ActiveModal::BackgroundTasks {
            tasks: vec![BackgroundTaskInfo {
                id: "bg-abcdef12".into(),
                label: "cargo-watch".into(),
                command: "cargo test --offline".into(),
                cwd: "/home/jeffrey-watts/modesty".into(),
                status: "running".into(),
                running: true,
                pid: Some(4242),
                exit_code: None,
                started_at: "2026-12-01T00:00:00Z".into(),
                finished_at: None,
                elapsed_secs: 4.5,
                log_path: "/tmp/bg-abcdef12.log".into(),
            }],
            selected: 0,
            output_preview: Some(BackgroundTaskOutput {
                id: "bg-abcdef12".into(),
                status: "running".into(),
                running: true,
                exit_code: None,
                elapsed_s: 4.5,
                output: "running 18 tests\ntest result: ok. 18 passed".into(),
                log_path: "/tmp/bg-abcdef12.log".into(),
            }),
            output_scroll: 0,
        });
        term.draw(|f| render(f, &mut state)).unwrap();
        let txt = buffer_text(&term);
        assert!(txt.contains("Background Tasks · 1 running / 1 total"), "got:\n{txt}");
        assert!(txt.contains("cargo-watch"), "got:\n{txt}");
        assert!(txt.contains("test result: ok. 18 passed"), "got:\n{txt}");
    }
}
