#[allow(unused_imports)]
use crate::*;
#[allow(unused_imports)]
use anyhow::Result;
#[allow(unused_imports)]
use crossterm::{
    cursor,
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event as CtEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind,
    },
    execute,
    terminal::{
        disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen, SetTitle,
    },
};
#[allow(unused_imports)]
use modesty_core::{
    BackgroundTaskInfo, BackgroundTaskOutput, BasaltStatus, ModelInfo, ModestyConfig,
    ModestyRuntime, MorningDeskSnapshot, ScopeDefinition, SentinelCase, SessionSummary,
    SpeculateEvent, SpeculateLaneResult, StreamEvent, SubagentDetail, SubagentInfo,
    SubagentSpawnRequest, ThinkingLevel, TodoItem, SUBAGENT_MAX_CONCURRENT,
};
#[allow(unused_imports)]
use modesty_effects::{AuditVerifyReport, PendingApproval};
#[allow(unused_imports)]
use modesty_rsi::RsiStore;
#[allow(unused_imports)]
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
#[allow(unused_imports)]
use ratatui::{
    backend::CrosstermBackend,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, Paragraph, Wrap},
    Frame, Terminal,
};
#[allow(unused_imports)]
use serde_json::Value;
#[allow(unused_imports)]
use std::collections::VecDeque;
#[allow(unused_imports)]
use std::io::{IsTerminal, Write as _};
#[allow(unused_imports)]
use std::sync::atomic::{AtomicBool, Ordering};
#[allow(unused_imports)]
use std::sync::{Arc, Once};
#[allow(unused_imports)]
use std::time::{Duration, Instant};
#[allow(unused_imports)]
use tokio::task::JoinHandle;
#[allow(unused_imports)]
use unicode_segmentation::UnicodeSegmentation;
#[allow(unused_imports)]
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

// ---------------------------------------------------------------------------
// Themes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TuiTheme {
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
// and lifted where needed to meet WCAG 2.1 AA (>=4.5:1 text, >=3.0:1 UI):
pub(crate) const BRAND_CHARCOAL: Color = Color::Rgb(112, 108, 103); // Charcoal N-01 seam (>=3.0:1 on bg)
pub(crate) const BRAND_CHARCOAL_BG: Color = Color::Rgb(34, 32, 30); // N-01 darkened: terminal base #22201E
pub(crate) const BRAND_CODE_BG: Color = Color::Rgb(46, 43, 40); // Elevated code surface
pub(crate) const BRAND_STEEL: Color = Color::Rgb(158, 156, 150); // Steel Gray S-02 AA-lifted (~6.0:1 on bg)
pub(crate) const BRAND_OFF_WHITE: Color = Color::Rgb(221, 217, 205); // Off-White W-03 #DDD9CD
pub(crate) const BRAND_CORAL: Color = Color::Rgb(254, 104, 80); // Coral Orange C-04 #FE6850
pub(crate) const BRAND_TEAL: Color = Color::Rgb(64, 180, 174); // LED Teal T-05     #40B4AE

#[derive(Debug, Clone, Copy)]
pub(crate) struct Palette {
    /// Terminal base/background. `Color::Reset` (all legacy themes) leaves the
    /// terminal's own background alone; Brand paints Charcoal N-01.
    pub(crate) bg: Color,
    pub(crate) accent: Color,
    pub(crate) secondary: Color,
    pub(crate) accent_fg: Color,
    pub(crate) text: Color,
    pub(crate) muted: Color,
    pub(crate) dim: Color,
    pub(crate) border: Color,
    pub(crate) user_tag: Color,
    pub(crate) asst_tag: Color,
    pub(crate) code_fg: Color,
    pub(crate) code_bg: Color,
    pub(crate) ok: Color,
    pub(crate) warn: Color,
    pub(crate) err: Color,
    pub(crate) tir: Color,
}

impl Palette {
    /// Monochrome fallback honored when `NO_COLOR` is set and non-empty.
    pub(crate) fn monochrome() -> Self {
        Self {
            bg: Color::Reset,
            accent: Color::Reset,
            secondary: Color::Reset,
            accent_fg: Color::Reset,
            text: Color::Reset,
            muted: Color::Reset,
            dim: Color::Reset,
            border: Color::Reset,
            user_tag: Color::Reset,
            asst_tag: Color::Reset,
            code_fg: Color::Reset,
            code_bg: Color::Reset,
            ok: Color::Reset,
            warn: Color::Reset,
            err: Color::Reset,
            tir: Color::Reset,
        }
    }
}

impl TuiTheme {
    pub(crate) fn parse(s: &str) -> Option<Self> {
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

    pub(crate) fn as_str(self) -> &'static str {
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

    pub(crate) fn next(self) -> Self {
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

    pub(crate) fn palette(self) -> Palette {
        match self {
            // Variation 6: charcoal base, Off-White text, Coral + LED Teal
            // as the accent pair. All foreground tokens meet WCAG 2.1 AA
            // (>=4.5:1 on bg, >=3.0:1 for borders).
            Self::Brand => Palette {
                bg: BRAND_CHARCOAL_BG,
                accent: BRAND_CORAL,            // Coral Orange C-04
                secondary: BRAND_TEAL,          // LED Teal T-05
                accent_fg: BRAND_CHARCOAL_BG,   // dark ink on coral/teal/err fills
                text: BRAND_OFF_WHITE,          // Off-White W-03
                muted: BRAND_STEEL,             // Steel Gray S-02 (AA-lifted ~6.0:1)
                dim: Color::Rgb(142, 140, 134), // AA-compliant secondary label (~4.9:1)
                border: BRAND_CHARCOAL,         // Charcoal N-01 seam (>=3.0:1)
                user_tag: BRAND_TEAL,
                asst_tag: BRAND_CORAL,
                code_fg: BRAND_TEAL,
                code_bg: BRAND_CODE_BG, // Elevated surface distinct from bg
                ok: BRAND_TEAL,
                warn: Color::Rgb(240, 180, 84), // coral-amber derivative
                err: Color::Rgb(245, 108, 92),  // AA-compliant coral-red (~5.5:1)
                tir: BRAND_TEAL,                // TIR = the LED lane
            },
            Self::Instrument => Palette {
                bg: Color::Reset,
                accent: Color::Rgb(240, 84, 40), // TE Signal Orange (#F05428)
                secondary: Color::Rgb(236, 234, 227), // Bead-Blasted Stone (#ECEAE3)
                accent_fg: Color::Rgb(20, 20, 18), // Matte Charcoal Ink
                text: Color::Rgb(242, 240, 234), // Warm Stone White
                muted: Color::Rgb(168, 165, 156), // Machined Graphite
                dim: Color::Rgb(136, 133, 125),  // Silkscreen Gray (AA >=4.5:1)
                border: Color::Rgb(102, 100, 94), // Anodized Seam (AA >=3.0:1)
                user_tag: Color::Rgb(240, 84, 40), // Signal Orange
                asst_tag: Color::Rgb(236, 234, 227), // Warm Stone
                code_fg: Color::Rgb(242, 152, 92), // Warm Amber-Orange
                code_bg: Color::Rgb(28, 28, 26), // Matte Charcoal Keycap
                ok: Color::Rgb(52, 188, 128),    // Encoder Mint
                warn: Color::Rgb(226, 168, 48),  // Encoder Ochre
                err: Color::Rgb(245, 98, 86),    // Signal Red (AA >=4.5:1)
                tir: Color::Rgb(92, 156, 250),   // Encoder Cobalt
            },
            Self::Synthwave => Palette {
                bg: Color::Reset,
                accent: Color::Rgb(56, 242, 255), // electric neon cyan
                secondary: Color::Rgb(255, 84, 176), // hot laser magenta
                accent_fg: Color::Rgb(14, 10, 26),
                text: Color::Rgb(238, 240, 252),  // starlight pearl
                muted: Color::Rgb(168, 162, 210), // twilight lilac
                dim: Color::Rgb(142, 132, 188),   // deep violet mist (AA >=4.5:1)
                border: Color::Rgb(102, 90, 148), // midnight synth grid (AA >=3.0:1)
                user_tag: Color::Rgb(56, 242, 255),
                asst_tag: Color::Rgb(255, 84, 176),
                code_fg: Color::Rgb(126, 249, 255),
                code_bg: Color::Rgb(22, 16, 44),
                ok: Color::Rgb(66, 245, 185),   // hyper mint
                warn: Color::Rgb(255, 198, 92), // sunset gold
                err: Color::Rgb(255, 104, 144), // laser crimson (AA >=4.5:1)
                tir: Color::Rgb(178, 120, 255), // ultraviolet glow
            },
            Self::Fireside => Palette {
                bg: Color::Reset,
                accent: Color::Rgb(224, 155, 82),
                secondary: Color::Rgb(235, 118, 92),
                accent_fg: Color::Rgb(25, 20, 17),
                text: Color::Rgb(239, 230, 221),
                muted: Color::Rgb(176, 165, 155),
                dim: Color::Rgb(142, 132, 124),  // AA >=4.5:1
                border: Color::Rgb(106, 95, 88), // AA >=3.0:1
                user_tag: Color::Rgb(124, 196, 150),
                asst_tag: Color::Rgb(224, 155, 82),
                code_fg: Color::Rgb(226, 184, 107),
                code_bg: Color::Rgb(36, 31, 28),
                ok: Color::Rgb(124, 196, 150),
                warn: Color::Rgb(234, 179, 103),
                err: Color::Rgb(244, 118, 112), // AA >=4.5:1
                tir: Color::Rgb(138, 188, 230),
            },
            Self::Obsidian => Palette {
                bg: Color::Reset,
                accent: Color::Rgb(244, 244, 245),
                secondary: Color::Rgb(147, 197, 253),
                accent_fg: Color::Rgb(10, 11, 13),
                text: Color::Rgb(242, 242, 245),
                muted: Color::Rgb(161, 161, 170),
                dim: Color::Rgb(136, 136, 146),   // AA >=4.5:1
                border: Color::Rgb(98, 101, 112), // AA >=3.0:1
                user_tag: Color::Rgb(74, 222, 128),
                asst_tag: Color::Rgb(244, 244, 245),
                code_fg: Color::Rgb(147, 197, 253),
                code_bg: Color::Rgb(28, 30, 36),
                ok: Color::Rgb(74, 222, 128),
                warn: Color::Rgb(251, 191, 36),
                err: Color::Rgb(248, 113, 113), // AA >=4.5:1
                tir: Color::Rgb(147, 197, 253),
            },
            Self::Matcha => Palette {
                bg: Color::Reset,
                accent: Color::Rgb(140, 194, 155),
                secondary: Color::Rgb(223, 192, 116),
                accent_fg: Color::Rgb(18, 23, 20),
                text: Color::Rgb(230, 239, 233),
                muted: Color::Rgb(164, 182, 171),
                dim: Color::Rgb(132, 148, 139),  // AA >=4.5:1
                border: Color::Rgb(92, 108, 99), // AA >=3.0:1
                user_tag: Color::Rgb(140, 194, 155),
                asst_tag: Color::Rgb(223, 192, 116),
                code_fg: Color::Rgb(180, 222, 191),
                code_bg: Color::Rgb(28, 36, 32),
                ok: Color::Rgb(140, 194, 155),
                warn: Color::Rgb(223, 192, 116),
                err: Color::Rgb(242, 122, 122), // AA >=4.5:1
                tir: Color::Rgb(138, 201, 198),
            },
            Self::Twilight => Palette {
                bg: Color::Reset,
                accent: Color::Rgb(166, 153, 237),
                secondary: Color::Rgb(236, 130, 196),
                accent_fg: Color::Rgb(19, 18, 28),
                text: Color::Rgb(236, 234, 246),
                muted: Color::Rgb(171, 168, 192),
                dim: Color::Rgb(140, 136, 164),   // AA >=4.5:1
                border: Color::Rgb(100, 97, 126), // AA >=3.0:1
                user_tag: Color::Rgb(137, 212, 188),
                asst_tag: Color::Rgb(166, 153, 237),
                code_fg: Color::Rgb(196, 181, 253),
                code_bg: Color::Rgb(32, 31, 46),
                ok: Color::Rgb(137, 212, 188),
                warn: Color::Rgb(230, 190, 120),
                err: Color::Rgb(244, 120, 134), // AA >=4.5:1
                tir: Color::Rgb(147, 197, 253),
            },
        }
    }
}

pub(crate) const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
pub(crate) const ORB_FRAMES: &[&str] = &["◇", "◈", "◆", "✦", "◆", "◈"];
pub(crate) const INK_CURSORS: &[&str] = &["▍", "▎", "▏", "▎"];

pub(crate) fn rgb_of(c: Color) -> Option<(u8, u8, u8)> {
    match c {
        Color::Rgb(r, g, b) => Some((r, g, b)),
        _ => None,
    }
}

pub(crate) fn srgb_to_linear(c: u8) -> f32 {
    let s = c as f32 / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

pub(crate) fn linear_to_srgb(l: f32) -> u8 {
    let l = if l.is_finite() {
        l.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let s = if l <= 0.0031308 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Interpolate two RGB colors in linearized sRGB space (gamma-correct, NaN-safe).
pub(crate) fn lerp_rgb(a: Color, b: Color, t: f32) -> Color {
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    match (rgb_of(a), rgb_of(b)) {
        (Some((r1, g1, b1)), Some((r2, g2, b2))) => {
            let lr = srgb_to_linear(r1) + (srgb_to_linear(r2) - srgb_to_linear(r1)) * t;
            let lg = srgb_to_linear(g1) + (srgb_to_linear(g2) - srgb_to_linear(g1)) * t;
            let lb = srgb_to_linear(b1) + (srgb_to_linear(b2) - srgb_to_linear(b1)) * t;
            Color::Rgb(linear_to_srgb(lr), linear_to_srgb(lg), linear_to_srgb(lb))
        }
        _ => {
            if t < 0.5 {
                a
            } else {
                b
            }
        }
    }
}

pub(crate) fn brighten_rgb(c: Color, amount: f32) -> Color {
    lerp_rgb(c, Color::Rgb(255, 252, 245), amount)
}

#[cfg(test)]
pub(crate) fn relative_luminance_rgb(r: u8, g: u8, b: u8) -> f64 {
    let lin = |c: u8| {
        let s = c as f64 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

#[cfg(test)]
pub(crate) fn wcag_contrast_ratio(fg: Color, bg: Color) -> f64 {
    let (r1, g1, b1) = rgb_of(fg).expect("fg must be Color::Rgb");
    let (r2, g2, b2) = rgb_of(bg).expect("bg must be Color::Rgb");
    let l1 = relative_luminance_rgb(r1, g1, b1);
    let l2 = relative_luminance_rgb(r2, g2, b2);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

#[allow(dead_code)]
pub(crate) const EMBLEM_ART: &[&str] = &[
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
pub(crate) fn render_brand_emblem_lines(pulse: f32) -> Vec<Line<'static>> {
    let coral = brighten_rgb(BRAND_CORAL, pulse * 0.16);
    let white = BRAND_OFF_WHITE;
    let dim = Color::Rgb(142, 140, 134);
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
pub(crate) fn render_instrument_emblem_lines(pulse: f32) -> Vec<Line<'static>> {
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
pub(crate) fn render_mouse_emblem_lines(pulse: f32) -> Vec<Line<'static>> {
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
pub(crate) const BANNER_ART: [&str; 6] = [
    "███╗  ███╗ █████╗ ██████╗ ███████╗ ███████╗ ████████╗ ██╗  ██╗",
    "████╗████║██╔══██╗██╔══██╗██╔════╝ ██╔════╝ ╚══██╔══╝ ╚██╗██╔╝",
    "██╔███╔██║██║  ██║██║  ██║█████╗   ███████╗    ██║     ╚███╔╝ ",
    "██║╚█╔╝██║██║  ██║██║  ██║██╔══╝   ╚════██║    ██║      ╚██╔╝ ",
    "██║ ╚╝ ██║╚█████╔╝██████╔╝███████╗ ███████║    ██║       ██║  ",
    "╚═╝    ╚═╝ ╚════╝ ╚═════╝ ╚══════╝ ╚══════╝    ╚═╝       ╚═╝  ",
];

pub(crate) const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("/model", "Open model picker or switch (/model <id>)"),
    ("/think", "Set thinking level (off|low|medium|high|max)"),
    ("/harness", "Set harness mode (standard|minimal|auto)"),
    ("/scope", "Switch security compartment scope (or Ctrl+G)"),
    (
        "/speculate",
        "Run K=4 speculative Ghost Race (/speculate <prompt>)",
    ),
    ("/sentinels", "Open Sentinel Pulse drawer (or Ctrl+E)"),
    (
        "/morning",
        "Open Morning Desk dream & triage brief (or Ctrl+D)",
    ),
    ("/melange", "Toggle Melange Recording ribbon (or Ctrl+R)"),
    ("/verify", "Verify SHA-256 audit log chain integrity"),
    ("/audit", "Verify SHA-256 chain & show recent audit entries"),
    ("/sessions", "Open session switcher modal"),
    (
        "/theme",
        "Switch theme (brand|instrument|synthwave|twilight|fireside|matcha|obsidian)",
    ),
    ("/motion", "Toggle liquid-ink & reactive hairline motion"),
    (
        "/auto",
        "Toggle auto-approval mode (hard-deny always active)",
    ),
    ("/new", "Start a new conversation session"),
    (
        "/goal",
        "Set or show the standing goal (/goal <text>, /goal done)",
    ),
    ("/plan", "Plan a task (/plan <task>, /plan go, /plan step)"),
    (
        "/tasks",
        "Open Background Tasks modal (tail output or kill)",
    ),
    (
        "/agents",
        "Open Subagent Fleet cockpit — track, inspect & steer (or Ctrl+F)",
    ),
    (
        "/spawn",
        "Spawn a specialist subagent (/spawn <role> <prompt>)",
    ),
    (
        "/steer",
        "Steer or follow up with a subagent (/steer <id|role> [!now] <msg>)",
    ),
    (
        "/undo",
        "Restore latest workspace checkpoint (/undo [list|<turn_id>])",
    ),
    ("/thinking", "Toggle expanded reasoning & effect trace"),
    ("/rsi", "Show Active RSI telemetry scorecard"),
    ("/good", "Mark last turn as good for RSI"),
    ("/bad", "Mark last turn as needs improvement for RSI"),
    ("/sites", "Open Tailscale Hosted Sites cockpit (list, start/stop, logs)"),
    ("/plugins", "List active MCP plugin tools"),
    (
        "/peers",
        "Show peer contacts (/peers send <peer_id> <msg>, /peers draft <peer_id> <msg>)",
    ),
    ("/clear", "Clear screen messages in current view"),
    ("/help", "Show all keyboard shortcuts & commands"),
    ("/quit", "Exit Modesty TUI"),
];

pub(crate) const MELANGE_OFFLINE_REASON: &str =
    "Melange (:8798) offline — start python3 -m living_replay.service.melange_service";
pub(crate) const SEAL_BROKEN_BANNER: &str =
    "This recording does not check out. A step is missing or was changed after the fact. You can watch it, but do not trust it.";
pub(crate) const SENTINEL_SAFETY_FOOTER: &str =
    "Sentinels never edit files or restart services without your Approve key.";
