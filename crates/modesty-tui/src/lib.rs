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
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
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
    Fireside,
    Obsidian,
    Matcha,
    Twilight,
}

#[derive(Debug, Clone, Copy)]
struct Palette {
    accent: Color,
    accent_fg: Color,
    text: Color,
    muted: Color,
    dim: Color,
    border: Color,
    border_focus: Color,
    bar_bg: Color,
    user_tag: Color,
    asst_tag: Color,
    code_fg: Color,
    code_bg: Color,
    ok: Color,
    warn: Color,
    err: Color,
    tir: Color,
    banner: [Color; 6],
}

impl TuiTheme {
    fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "fireside" | "warm" => Some(Self::Fireside),
            "obsidian" | "grok" | "mono" | "dark" => Some(Self::Obsidian),
            "matcha" | "sage" | "green" => Some(Self::Matcha),
            "twilight" | "lavender" | "dusk" => Some(Self::Twilight),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Fireside => "fireside",
            Self::Obsidian => "obsidian",
            Self::Matcha => "matcha",
            Self::Twilight => "twilight",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Fireside => Self::Obsidian,
            Self::Obsidian => Self::Matcha,
            Self::Matcha => Self::Twilight,
            Self::Twilight => Self::Fireside,
        }
    }

    fn palette(self) -> Palette {
        match self {
            Self::Fireside => Palette {
                accent: Color::Rgb(224, 155, 82),
                accent_fg: Color::Rgb(25, 20, 17),
                text: Color::Rgb(239, 230, 221),
                muted: Color::Rgb(176, 165, 155),
                dim: Color::Rgb(118, 108, 100),
                border: Color::Rgb(68, 59, 53),
                border_focus: Color::Rgb(224, 155, 82),
                bar_bg: Color::Rgb(30, 25, 22),
                user_tag: Color::Rgb(124, 196, 150),
                asst_tag: Color::Rgb(224, 155, 82),
                code_fg: Color::Rgb(226, 184, 107),
                code_bg: Color::Rgb(36, 31, 28),
                ok: Color::Rgb(124, 196, 150),
                warn: Color::Rgb(234, 179, 103),
                err: Color::Rgb(232, 107, 102),
                tir: Color::Rgb(138, 188, 230),
                banner: [
                    Color::Rgb(248, 211, 138),
                    Color::Rgb(238, 184, 106),
                    Color::Rgb(224, 155, 82),
                    Color::Rgb(204, 126, 70),
                    Color::Rgb(172, 100, 62),
                    Color::Rgb(122, 82, 64),
                ],
            },
            Self::Obsidian => Palette {
                accent: Color::Rgb(244, 244, 245),
                accent_fg: Color::Rgb(10, 11, 13),
                text: Color::Rgb(242, 242, 245),
                muted: Color::Rgb(161, 161, 170),
                dim: Color::Rgb(113, 113, 122),
                border: Color::Rgb(54, 56, 64),
                border_focus: Color::Rgb(228, 228, 231),
                bar_bg: Color::Rgb(22, 23, 27),
                user_tag: Color::Rgb(74, 222, 128),
                asst_tag: Color::Rgb(244, 244, 245),
                code_fg: Color::Rgb(147, 197, 253),
                code_bg: Color::Rgb(28, 30, 36),
                ok: Color::Rgb(74, 222, 128),
                warn: Color::Rgb(251, 191, 36),
                err: Color::Rgb(248, 113, 113),
                tir: Color::Rgb(147, 197, 253),
                banner: [
                    Color::Rgb(250, 250, 252),
                    Color::Rgb(224, 224, 230),
                    Color::Rgb(192, 194, 204),
                    Color::Rgb(156, 158, 170),
                    Color::Rgb(118, 120, 132),
                    Color::Rgb(84, 86, 98),
                ],
            },
            Self::Matcha => Palette {
                accent: Color::Rgb(140, 194, 155),
                accent_fg: Color::Rgb(18, 23, 20),
                text: Color::Rgb(230, 239, 233),
                muted: Color::Rgb(164, 182, 171),
                dim: Color::Rgb(108, 124, 115),
                border: Color::Rgb(53, 66, 59),
                border_focus: Color::Rgb(140, 194, 155),
                bar_bg: Color::Rgb(24, 31, 27),
                user_tag: Color::Rgb(140, 194, 155),
                asst_tag: Color::Rgb(223, 192, 116),
                code_fg: Color::Rgb(180, 222, 191),
                code_bg: Color::Rgb(28, 36, 32),
                ok: Color::Rgb(140, 194, 155),
                warn: Color::Rgb(223, 192, 116),
                err: Color::Rgb(230, 116, 116),
                tir: Color::Rgb(138, 201, 198),
                banner: [
                    Color::Rgb(198, 236, 206),
                    Color::Rgb(166, 214, 179),
                    Color::Rgb(140, 194, 155),
                    Color::Rgb(112, 166, 132),
                    Color::Rgb(86, 134, 108),
                    Color::Rgb(66, 102, 84),
                ],
            },
            Self::Twilight => Palette {
                accent: Color::Rgb(166, 153, 237),
                accent_fg: Color::Rgb(19, 18, 28),
                text: Color::Rgb(236, 234, 246),
                muted: Color::Rgb(171, 168, 192),
                dim: Color::Rgb(116, 113, 138),
                border: Color::Rgb(58, 56, 78),
                border_focus: Color::Rgb(166, 153, 237),
                bar_bg: Color::Rgb(26, 25, 38),
                user_tag: Color::Rgb(137, 212, 188),
                asst_tag: Color::Rgb(166, 153, 237),
                code_fg: Color::Rgb(196, 181, 253),
                code_bg: Color::Rgb(32, 31, 46),
                ok: Color::Rgb(137, 212, 188),
                warn: Color::Rgb(230, 190, 120),
                err: Color::Rgb(235, 114, 126),
                tir: Color::Rgb(147, 197, 253),
                banner: [
                    Color::Rgb(218, 208, 255),
                    Color::Rgb(192, 180, 248),
                    Color::Rgb(166, 153, 237),
                    Color::Rgb(138, 126, 212),
                    Color::Rgb(110, 100, 178),
                    Color::Rgb(82, 76, 138),
                ],
            },
        }
    }
}

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

const EMBLEM_ART: &[&str] = &[
    "   ╭─╮   ",
    " ╭─┤◆├─╮ ",
    "   ╰─╯   ",
];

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
    ("/theme", "Switch theme (fireside|obsidian|matcha|twilight)"),
    ("/auto", "Toggle auto-approval mode (hard-deny always active)"),
    ("/new", "Start a new conversation session"),
    ("/thinking", "Toggle expanded reasoning trace display"),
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

#[derive(Default)]
struct Message {
    role: Option<Role>,
    text: String,
    thinking: Option<String>,
    tir: Vec<String>,
    effect: Option<String>,
    footer: Option<String>,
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
    active_turn: Option<JoinHandle<()>>,
    should_quit: bool,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            messages: Vec::new(),
            input: String::new(),
            cursor: 0,
            history: Vec::new(),
            history_idx: None,
            scroll: 0,
            max_scroll: 0,
            thinking_visible: false,
            sidebar_visible: true,
            theme: TuiTheme::Fireside,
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
            active_turn: None,
            should_quit: false,
        }
    }
}

impl AppState {
    fn is_streaming(&self) -> bool {
        self.live_status.is_some()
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
                let m = self.ensure_assistant();
                m.text.push_str(text);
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
                let m = self.ensure_assistant();
                let preview: String = outcome.output.chars().take(180).collect();
                m.effect = Some(format!("[{}:{}] {}", tool, outcome.status, preview));
            }
            StreamEvent::Done { trace } => {
                let elapsed = self
                    .turn_started
                    .take()
                    .map(|t| format!("{:.1}s", t.elapsed().as_secs_f64()))
                    .unwrap_or_default();
                self.live_status = None;
                self.active_turn = None;
                self.last_tok_s = trace.decode_tok_s;
                if trace.prompt_tokens + trace.completion_tokens > 0 {
                    self.kv_used = trace.prompt_tokens + trace.completion_tokens;
                }
                if let Some(last) = self
                    .messages
                    .last_mut()
                    .filter(|m| m.role == Some(Role::Assistant))
                {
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
                "user" => state.push_user(m.content),
                "assistant" => {
                    if m.content.trim().is_empty()
                        && m.reasoning_content.as_deref().unwrap_or("").trim().is_empty()
                    {
                        continue;
                    }
                    state.messages.push(Message {
                        role: Some(Role::Assistant),
                        text: m.content,
                        thinking: m.reasoning_content,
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

    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut state = AppState {
        session_id: Some(sid.clone()),
        basalt: Some(runtime.basalt.fetch_status().await),
        auto_approve: runtime.effects.is_auto_approve(),
        active_model: runtime.active_model().await,
        thinking_level: runtime.active_thinking_level().await,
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

    let mut anim_tick = tokio::time::interval(Duration::from_millis(120));
    anim_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let result = loop {
        if let Err(e) = terminal.draw(|f| render(f, &mut state)) {
            break Err(anyhow::anyhow!(e));
        }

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
            }
            _ = anim_tick.tick(), if state.is_streaming() => {
                state.spinner_tick = (state.spinner_tick + 1) % SPINNER_FRAMES.len();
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
                state.push_user(&input);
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
        "/thinking" => {
            state.thinking_visible = !state.thinking_visible;
            state.push_system(format!(
                "Thinking trace {}",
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
                 • Tab expand/collapse thinking (or autocomplete /) · Esc cancel\n\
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

        // Headings
        if let Some(h) = trimmed
            .strip_prefix("### ")
            .or_else(|| trimmed.strip_prefix("## "))
            .or_else(|| trimmed.strip_prefix("# "))
        {
            lines.push(Line::from(vec![
                prefix,
                Span::styled(
                    h.to_string(),
                    Style::default()
                        .fg(pal.accent)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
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

fn build_conversation_lines(state: &AppState) -> Vec<Line<'static>> {
    let pal = state.theme.palette();
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (idx, m) in state.messages.iter().enumerate() {
        if idx > 0 {
            lines.push(Line::from(""));
        }
        match m.role {
            Some(Role::User) => {
                push_multiline(
                    &mut lines,
                    Span::styled(
                        "You ▸ ",
                        Style::default()
                            .fg(pal.user_tag)
                            .add_modifier(Modifier::BOLD),
                    ),
                    "      ",
                    &m.text,
                    Style::default().fg(pal.text),
                );
            }
            Some(Role::Assistant) => {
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
                if !m.text.is_empty() {
                    push_markdown_lines(
                        &mut lines,
                        Span::styled(
                            "Assistant ▸ ",
                            Style::default()
                                .fg(pal.asst_tag)
                                .add_modifier(Modifier::BOLD),
                        ),
                        "  ",
                        &m.text,
                        pal,
                    );
                }
                if let Some(eff) = &m.effect {
                    push_multiline(
                        &mut lines,
                        Span::styled("  ┌─ Effect: ", Style::default().fg(pal.warn)),
                        "  │ ",
                        eff,
                        Style::default().fg(pal.warn),
                    );
                }
                if let Some(foot) = &m.footer {
                    lines.push(Line::from(vec![Span::styled(
                        format!("  · {foot}"),
                        Style::default().fg(pal.dim),
                    )]));
                }
            }
            Some(Role::System) => {
                push_multiline(
                    &mut lines,
                    Span::styled("  ", Style::default().fg(pal.dim)),
                    "  ",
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

    let show_sidebar = state.sidebar_visible && area.width >= 96;
    if show_sidebar {
        let cols = Layout::horizontal([
            Constraint::Min(58),
            Constraint::Length(32),
        ])
        .split(rows[1]);
        render_conversation(f, cols[0], state);
        render_sidebar(f, cols[1], state);
    } else {
        render_conversation(f, rows[1], state);
    }

    render_input(f, rows[2], state);

    // Slash command completion popover right above the input box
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
    let gpu_txt = match &state.basalt {
        Some(b) if b.reachable => format!(
            "{:.1}/{:.1}G {:.0}°C",
            b.vram_used_mib / 1024.0,
            b.vram_total_mib / 1024.0,
            b.temp_c
        ),
        _ => "offline".to_string(),
    };
    let sid = state
        .session_id
        .as_deref()
        .map(short_id)
        .unwrap_or_else(|| "—".to_string());
    let auto_span = if state.auto_approve {
        Span::styled(
            " AUTO ",
            Style::default()
                .fg(pal.accent_fg)
                .bg(pal.warn)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(" CONFIRM ", Style::default().fg(pal.dim))
    };

    let think_color = match state.thinking_level {
        ThinkingLevel::Off => pal.dim,
        ThinkingLevel::Low => pal.ok,
        ThinkingLevel::Medium => pal.tir,
        ThinkingLevel::High => pal.accent,
        ThinkingLevel::Max => pal.warn,
    };

    let mut spans = vec![
        Span::styled(
            " ◆ MODESTY ",
            Style::default()
                .fg(pal.accent_fg)
                .bg(pal.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        auto_span,
        Span::styled("  ✦ ", Style::default().fg(pal.accent)),
        Span::styled(
            state.active_model.clone(),
            Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ◈ ", Style::default().fg(think_color)),
        Span::styled(
            format!("think:{}", state.thinking_level),
            Style::default().fg(think_color),
        ),
        Span::styled("  │  GPU ", Style::default().fg(pal.dim)),
        Span::styled(gpu_txt, Style::default().fg(pal.muted)),
        Span::styled("  │  #", Style::default().fg(pal.dim)),
        Span::styled(sid, Style::default().fg(pal.muted)),
    ];
    if state.pending.is_some() {
        spans.push(Span::styled(
            "  ⚠ APPROVAL ",
            Style::default()
                .fg(Color::White)
                .bg(pal.err)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let p = Paragraph::new(Line::from(spans)).style(Style::default().bg(pal.bar_bg));
    f.render_widget(p, area);
}

fn render_conversation(f: &mut Frame, area: Rect, state: &mut AppState) {
    let pal = state.theme.palette();

    let status_title = match (&state.live_status, state.scroll > 0) {
        (Some(st), _) => {
            let spin = SPINNER_FRAMES[state.spinner_tick % SPINNER_FRAMES.len()];
            let elapsed = state
                .turn_started
                .map(|t| format!(" {:.1}s", t.elapsed().as_secs_f64()))
                .unwrap_or_default();
            format!(" {spin} {st}{elapsed} · Esc cancel ")
        }
        (None, true) => format!(" Chat [↑{} · End=bottom] ", state.scroll),
        (None, false) => " Chat ".to_string(),
    };

    let block = Block::default()
        .title(status_title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if state.is_streaming() {
            pal.accent
        } else {
            pal.border
        }));

    if state.messages.is_empty() {
        let inner = block.inner(area);
        f.render_widget(block, area);

        let show_big_banner = inner.width >= 62 && inner.height >= 15;
        let show_emblem = show_big_banner && inner.height >= 19;

        let mut content: Vec<Line<'static>> = Vec::new();
        if show_emblem {
            for (i, row) in EMBLEM_ART.iter().enumerate() {
                let color = if i == 1 { pal.banner[0] } else { pal.dim };
                content.push(Line::from(Span::styled(
                    (*row).to_string(),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                )));
            }
        }
        if show_big_banner {
            for (i, row) in BANNER_ART.iter().enumerate() {
                content.push(Line::from(Span::styled(
                    (*row).to_string(),
                    Style::default()
                        .fg(pal.banner[i])
                        .add_modifier(Modifier::BOLD),
                )));
            }
        } else {
            content.push(Line::from(vec![
                Span::styled("╭─┤ ", Style::default().fg(pal.dim)),
                Span::styled(
                    "◆ M O D E S T Y",
                    Style::default()
                        .fg(pal.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" ├─╮", Style::default().fg(pal.dim)),
            ]));
        }

        content.extend([
            Line::from(""),
            Line::from(Span::styled(
                format!(
                    "✦ {}  ·  ◈ think:{}  ·  Basalt TIR v4",
                    state.active_model, state.thinking_level
                ),
                Style::default().fg(pal.muted),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "What shall we build?",
                Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(vec![
                Span::styled("Ctrl+M", Style::default().fg(pal.accent)),
                Span::styled(" model   ", Style::default().fg(pal.dim)),
                Span::styled("Ctrl+T", Style::default().fg(pal.accent)),
                Span::styled(" thinking   ", Style::default().fg(pal.dim)),
                Span::styled("Ctrl+S", Style::default().fg(pal.accent)),
                Span::styled(" sessions   ", Style::default().fg(pal.dim)),
                Span::styled("Ctrl+B", Style::default().fg(pal.accent)),
                Span::styled(" sidebar", Style::default().fg(pal.dim)),
            ]),
            Line::from(vec![
                Span::styled("Tab", Style::default().fg(pal.accent)),
                Span::styled(" trace   ", Style::default().fg(pal.dim)),
                Span::styled("Ctrl+A", Style::default().fg(pal.accent)),
                Span::styled(" auto   ", Style::default().fg(pal.dim)),
                Span::styled("/help", Style::default().fg(pal.accent)),
                Span::styled(" commands   ", Style::default().fg(pal.dim)),
                Span::styled("/theme", Style::default().fg(pal.accent)),
                Span::styled(
                    format!(" ({})", state.theme.as_str()),
                    Style::default().fg(pal.dim),
                ),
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
    let inner_width = area.width.saturating_sub(2).max(1) as usize;
    let inner_height = area.height.saturating_sub(2).max(1) as usize;
    let visual_rows: usize = lines
        .iter()
        .map(|l| {
            let w = l.width();
            if w == 0 { 1 } else { w.div_ceil(inner_width) }
        })
        .sum();
    let max_scroll = visual_rows.saturating_sub(inner_height);
    state.max_scroll = max_scroll;
    if state.scroll > max_scroll {
        state.scroll = max_scroll;
    }
    let scroll_y = max_scroll.saturating_sub(state.scroll).min(u16::MAX as usize) as u16;

    let para = Paragraph::new(lines)
        .block(block)
        .wrap(Wrap { trim: false })
        .scroll((scroll_y, 0));
    f.render_widget(para, area);
}

fn bar_meter(pct: u32, width: usize) -> String {
    let clamped = pct.min(100) as usize;
    let filled = (clamped * width + 50) / 100;
    let empty = width.saturating_sub(filled);
    format!("{}{}", "█".repeat(filled), "░".repeat(empty))
}

fn render_sidebar(f: &mut Frame, area: Rect, state: &AppState) {
    let pal = state.theme.palette();
    let block = Block::default()
        .title(" Telemetry ")
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.border));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let (vram_pct, vram_label) = match &state.basalt {
        Some(b) if b.reachable && b.vram_total_mib > 0.0 => {
            let pct = ((b.vram_used_mib / b.vram_total_mib) * 100.0).clamp(0.0, 100.0) as u32;
            (
                pct,
                format!("{:.1}/{:.1} GiB", b.vram_used_mib / 1024.0, b.vram_total_mib / 1024.0),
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
    let bar_w = inner.width.saturating_sub(2).clamp(8, 22) as usize;

    let mut items: Vec<ListItem> = vec![
        ListItem::from(Line::from(vec![
            Span::styled("VRAM ", Style::default().fg(pal.dim)),
            Span::styled(vram_label, Style::default().fg(pal.text)),
        ])),
        ListItem::from(Line::from(Span::styled(
            bar_meter(vram_pct, bar_w),
            Style::default().fg(pal.accent),
        ))),
        ListItem::from(Line::from(vec![
            Span::styled("KV   ", Style::default().fg(pal.dim)),
            Span::styled(format!("{}% ({} tok)", kv_pct, state.kv_used), Style::default().fg(pal.text)),
        ])),
        ListItem::from(Line::from(Span::styled(
            bar_meter(kv_pct, bar_w),
            Style::default().fg(pal.tir),
        ))),
        ListItem::from(Line::from(vec![
            Span::styled("Speed ", Style::default().fg(pal.dim)),
            Span::styled(format!("{:.0} tok/s", state.last_tok_s), Style::default().fg(pal.ok)),
            Span::styled(
                format!(" · {}rb {}f", state.rollbacks, state.folds),
                Style::default().fg(pal.dim),
            ),
        ])),
        ListItem::from(Line::from("")),
        ListItem::from(Line::from(Span::styled(
            "Recent TIR",
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        ))),
    ];

    if state.tir_hops.is_empty() {
        items.push(ListItem::from(Line::from(Span::styled(
            "  (waiting for hops)",
            Style::default().fg(pal.dim),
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
        "Keys",
        Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
    ))));
    for (k, d) in [
        ("Ctrl+M", "model picker"),
        ("Ctrl+T", "thinking level"),
        ("Ctrl+S", "sessions"),
        ("Ctrl+B", "toggle sidebar"),
        ("Ctrl+A", "auto-approve"),
        ("Tab", "trace / complete"),
        ("Esc", "cancel / clear"),
    ] {
        items.push(ListItem::from(Line::from(vec![
            Span::styled(format!("  {k:<7} "), Style::default().fg(pal.warn)),
            Span::styled(d, Style::default().fg(pal.muted)),
        ])));
    }

    f.render_widget(List::new(items), inner);
}

fn render_input(f: &mut Frame, area: Rect, state: &AppState) {
    let pal = state.theme.palette();
    let title = format!(" ✦ {} · think:{} ", state.active_model, state.thinking_level);
    let bottom_hint = if state.is_streaming() {
        " Esc cancel · Tab trace "
    } else {
        " Enter send · Shift+Enter newline · /help "
    };

    let block = Block::default()
        .title(title)
        .title_bottom(Line::from(bottom_hint).alignment(Alignment::Right))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.border_focus));

    let inner = block.inner(area);
    let display = if state.input.is_empty() {
        Paragraph::new("Ask Modesty anything… (or type / for commands)")
            .block(block)
            .style(Style::default().fg(pal.dim))
    } else {
        Paragraph::new(state.input.as_str())
            .block(block)
            .style(Style::default().fg(pal.text))
            .wrap(Wrap { trim: false })
    };
    f.render_widget(display, area);

    // Accurate multiline cursor placement
    if state.modal.is_none() && state.pending.is_none() && inner.width > 0 && inner.height > 0 {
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
                if col >= inner.width {
                    row += 1;
                    col = 0;
                }
            }
        }
        let cx = inner.x + col.min(inner.width.saturating_sub(1));
        let cy = inner.y + row.min(inner.height.saturating_sub(1));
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
        assert!(lines[2].to_string().contains("Assistant ▸ Line one"));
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
    fn render_smoke_wide_narrow_and_modals() {
        use ratatui::backend::TestBackend;

        let mut state = AppState {
            session_id: Some("sess-12345678".into()),
            active_model: "inkling2-mini".into(),
            thinking_level: ThinkingLevel::High,
            ..Default::default()
        };

        // 1. Wide welcome screen with full gradient ASCII banner + sidebar
        for row in BANNER_ART {
            assert_eq!(row.chars().count(), 62);
        }
        let mut wide = Terminal::new(TestBackend::new(120, 36)).unwrap();
        wide.draw(|f| render(f, &mut state)).unwrap();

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
