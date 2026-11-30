//! Fast native Rust TUI cockpit for Modesty.
//!
//! Layout: top status bar, left conversation pane (72%), right telemetry
//! sidebar (28%), bottom input box (3 lines), approval modal overlay.

use std::sync::Arc;
use std::time::Duration;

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
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap},
    Frame, Terminal,
};

use modesty_core::{BasaltStatus, ModestyRuntime, StreamEvent};
use modesty_effects::PendingApproval;
use modesty_rsi::RsiStore;

// ---------------------------------------------------------------------------
// State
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
}

#[derive(Default)]
struct AppState {
    messages: Vec<Message>,
    input: String,
    scroll: usize,
    max_scroll: usize,
    thinking_visible: bool,
    pending: Option<PendingApproval>,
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
    should_quit: bool,
}

impl AppState {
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
                self.live_status = Some("✦ streaming…".to_string());
                let m = self.ensure_assistant();
                m.text.push_str(text);
            }
            StreamEvent::ReasoningDelta { text } => {
                self.live_status = Some("◈ thinking / probing…".to_string());
                let m = self.ensure_assistant();
                let t = m.thinking.get_or_insert_with(String::new);
                t.push_str(text);
            }
            StreamEvent::TirHop { tool, latency_ms, .. } => {
                self.live_status = Some(format!("⚡ TIR {} ({:.1}ms)", tool, latency_ms));
                let line = format!("⚡ {} ({:.1}ms)", tool, latency_ms);
                let m = self.ensure_assistant();
                m.tir.push(line.clone());
                self.tir_hops.push(line);
                if self.tir_hops.len() > 20 {
                    self.tir_hops.remove(0);
                }
            }
            StreamEvent::KvRollback { tokens_reclaimed, .. } => {
                let line = format!("↩ KV rollback (-{} tok)", tokens_reclaimed);
                let m = self.ensure_assistant();
                m.tir.push(line.clone());
                self.rollbacks += 1;
                self.kv_used = self.kv_used.saturating_sub(*tokens_reclaimed);
            }
            StreamEvent::KvFold { tokens_saved, .. } => {
                let line = format!("⤓ KV fold (-{} tok)", tokens_saved);
                let m = self.ensure_assistant();
                m.tir.push(line.clone());
                self.folds += 1;
                self.kv_used = self.kv_used.saturating_sub(*tokens_saved);
            }
            StreamEvent::ToolCallProgress { tool, bytes } => {
                self.live_status = Some(format!(
                    "✎ drafting {} ({:.1} KB)…",
                    tool,
                    *bytes as f64 / 1024.0
                ));
            }
            StreamEvent::ToolCallPending { approval } => {
                let m = self.ensure_assistant();
                m.tir.push(format!("🔧 pending: {} ({})", approval.request.kind_name(), approval.summary));
                self.pending = Some(approval.clone());
            }
            StreamEvent::ToolExecuted { tool, outcome } => {
                let m = self.ensure_assistant();
                m.effect = Some(format!("[{}:{}] {}", tool, outcome.status, outcome.output));
            }
            StreamEvent::Done { trace } => {
                self.live_status = None;
                self.last_tok_s = trace.decode_tok_s;
                if trace.prompt_tokens + trace.completion_tokens > 0 {
                    self.kv_used = trace.prompt_tokens + trace.completion_tokens;
                }
            }
            StreamEvent::Error { message } => {
                self.live_status = None;
                self.push_system(format!("⚠ Error: {}", message));
            }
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
    let sid = match initial_session_id {
        Some(id) if !id.is_empty() => id,
        _ => runtime.create_session().await,
    };
    // Terminal setup (always restored).
    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut state = AppState {
        session_id: Some(sid),
        basalt: Some(runtime.basalt.fetch_status().await),
        auto_approve: runtime.effects.is_auto_approve(),
        ..Default::default()
    };

    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();

    // Spawn keyboard + mouse reader thread.
    let (ui_tx, mut ui_rx) = tokio::sync::mpsc::channel::<CtEvent>(128);
    std::thread::spawn(move || loop {
        if let Ok(ev) = event::read() {
            match ev {
                CtEvent::Key(_) | CtEvent::Mouse(_) | CtEvent::Resize(_, _) => {
                    if ui_tx.blocking_send(ev).is_err() {
                        break;
                    }
                }
                _ => {}
            }
        }
    });

    // Basalt polling interval.
    let mut basalt_tick = tokio::time::interval(Duration::from_secs(4));
    basalt_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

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
            _ = basalt_tick.tick() => {
                state.basalt = Some(runtime.basalt.fetch_status().await);
            }
        }
    };

    // Teardown
    let _ = disable_raw_mode();
    let _ = execute!(
        terminal.backend_mut(),
        DisableMouseCapture,
        LeaveAlternateScreen
    );
    let _ = terminal.show_cursor();

    result
}

async fn handle_key(
    state: &mut AppState,
    key: KeyEvent,
    runtime: &Arc<ModestyRuntime>,
    ev_tx: &tokio::sync::mpsc::UnboundedSender<StreamEvent>,
) {
    // Approval modal takes priority.
    if state.pending.is_some() {
        if key.code == KeyCode::Char('y') || key.code == KeyCode::Char('Y') {
            if let Some(p) = state.pending.take() {
                state.push_system(format!("✓ Approval {} granted — continuing…", short_id(&p.id)));
                let rt = runtime.clone();
                let tx = ev_tx.clone();
                tokio::spawn(async move {
                    if let Err(e) = rt.decide_and_continue(&p.id, true, tx.clone()).await {
                        let _ = tx.send(StreamEvent::Error {
                            message: e.to_string(),
                        });
                    }
                });
            }
        } else if key.code == KeyCode::Char('n') || key.code == KeyCode::Char('N') {
            if let Some(p) = state.pending.take() {
                state.push_system(format!("✗ Approval {} denied — continuing…", short_id(&p.id)));
                let rt = runtime.clone();
                let tx = ev_tx.clone();
                tokio::spawn(async move {
                    if let Err(e) = rt.decide_and_continue(&p.id, false, tx.clone()).await {
                        let _ = tx.send(StreamEvent::Error {
                            message: e.to_string(),
                        });
                    }
                });
            }
        }
        return;
    }

    if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
        state.should_quit = true;
        return;
    }
    if key.code == KeyCode::Char('u') && key.modifiers.contains(KeyModifiers::CONTROL) {
        state.scroll = state.scroll.saturating_add(10).min(state.max_scroll);
        return;
    }
    if key.code == KeyCode::Char('d') && key.modifiers.contains(KeyModifiers::CONTROL) {
        state.scroll = state.scroll.saturating_sub(10);
        return;
    }
    if key.code == KeyCode::Char('a') && key.modifiers.contains(KeyModifiers::CONTROL) {
        let next = !runtime.effects.is_auto_approve();
        runtime.effects.set_auto_approve(next);
        state.auto_approve = next;
        state.push_system(format!(
            "⚡ Auto-approval {}",
            if next { "ON (hard-deny safety rules still enforced)" } else { "OFF" }
        ));
        return;
    }

    match key.code {
        KeyCode::Enter => {
            let input = state.input.trim().to_string();
            if input.is_empty() {
                return;
            }
            state.input.clear();
            state.scroll = 0;
            if input.starts_with('/') {
                handle_command(state, &input, runtime).await;
            } else {
                state.push_user(&input);
                state.live_status = Some("⚡ connecting to Basalt TIR…".to_string());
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
                tokio::spawn(async move {
                    if let Err(e) = rt.run_turn(&sid, &input, tx.clone()).await {
                        let _ = tx.send(StreamEvent::Error {
                            message: e.to_string(),
                        });
                    }
                });
            }
        }
        KeyCode::Backspace => {
            state.input.pop();
        }
        KeyCode::Left | KeyCode::Right => {}
        KeyCode::Tab => {
            state.thinking_visible = !state.thinking_visible;
        }
        KeyCode::Up => {
            state.scroll = state.scroll.saturating_add(1).min(state.max_scroll);
        }
        KeyCode::Down => {
            state.scroll = state.scroll.saturating_sub(1);
        }
        KeyCode::PageUp => {
            state.scroll = state.scroll.saturating_add(10).min(state.max_scroll);
        }
        KeyCode::PageDown => {
            state.scroll = state.scroll.saturating_sub(10);
        }
        KeyCode::Home => {
            state.scroll = state.max_scroll;
        }
        KeyCode::End => {
            state.scroll = 0;
        }
        KeyCode::Char(c) => {
            state.input.push(c);
        }
        _ => {}
    }
}

async fn handle_command(state: &mut AppState, cmd: &str, runtime: &Arc<ModestyRuntime>) {
    let parts: Vec<&str> = cmd.splitn(2, ' ').collect();
    let head = parts[0].to_lowercase();
    match head.as_str() {
        "/quit" => state.should_quit = true,
        "/new" => {
            let id = runtime.create_session().await;
            state.session_id = Some(id.clone());
            state.push_system(format!("── New session {} ──", short_id(&id)));
        }
        "/rsi" => {
            match runtime.rsi.scorecard(500) {
                Ok(card) => {
                    let text = RsiStore::format_scorecard(&card);
                    state.push_system(text);
                }
                Err(e) => state.push_system(format!("/rsi error: {}", e)),
            }
        }
        "/good" | "/bad" => {
            if let Some(sid) = state.session_id.clone() {
                let fb = if head == "/good" { "good" } else { "bad" };
                match runtime.rsi.set_latest_feedback(&sid, fb) {
                    Ok(Some(tid)) => state.push_system(format!("✓ Feedback '{}' recorded ({})", fb, short_id(&tid))),
                    Ok(None) => state.push_system("No recent turn in this session to label"),
                    Err(e) => state.push_system(format!("/{} failed: {}", head, e)),
                }
            } else {
                state.push_system("No active session");
            }
        }
        "/audit" => {
            match runtime.effects.audit_recent(10) {
                Ok(records) => {
                    let mut text = String::from("── Audit (last 10) ──");
                    for r in records {
                        text.push_str(&format!("\n• [{}] {} ({}) {}", r.decision, r.kind, if r.ok { "ok" } else { "err" }, r.summary));
                    }
                    state.push_system(text);
                }
                Err(e) => state.push_system(format!("/audit error: {}", e)),
            }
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
        "/thinking" => {
            state.thinking_visible = !state.thinking_visible;
            state.push_system(format!(
                "Thinking {}",
                if state.thinking_visible { "on" } else { "off" }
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
        _ => state.push_system(format!("Unknown command: {}", head)),
    }
}

fn short_id(id: &str) -> String {
    if id.len() > 8 {
        id[..8].to_string()
    } else {
        id.to_string()
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn render(f: &mut Frame, state: &mut AppState) {
    let area = f.area();
    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(5),
        Constraint::Length(3),
    ])
    .split(area);

    render_top_bar(f, rows[0], state);
    let cols = Layout::horizontal([
        Constraint::Percentage(72),
        Constraint::Percentage(28),
    ])
    .split(rows[1]);
    render_conversation(f, cols[0], state);
    render_sidebar(f, cols[1], state);
    render_input(f, rows[2], state);

    if let Some(p) = &state.pending {
        render_approval_modal(f, area, p);
    }
}

fn render_top_bar(f: &mut Frame, area: Rect, state: &AppState) {
    let (model_txt, basalt_txt) = match &state.basalt {
        Some(b) if b.reachable => (
            if b.model.is_empty() { "inkling2-mini".to_string() } else { b.model.clone() },
            format!(
                "{:.1}/{:.1} GiB · {:.0}°C",
                b.vram_used_mib / 1024.0,
                b.vram_total_mib / 1024.0,
                b.temp_c
            ),
        ),
        _ => ("inkling2-mini".to_string(), "offline".to_string()),
    };
    let sid = state
        .session_id
        .as_deref()
        .map(short_id)
        .unwrap_or_else(|| "—".to_string());
    let pending = if state.pending.is_some() { "⚠ 1" } else { "0" };
    let auto_span = if state.auto_approve {
        Span::styled(
            " AUTO-EXEC ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(" MANUAL ", Style::default().fg(Color::DarkGray))
    };
    let line = Line::from(vec![
        Span::styled(" MODESTY ", Style::default().fg(Color::Black).bg(Color::Green).add_modifier(Modifier::BOLD)),
        Span::raw(" "),
        auto_span,
        Span::raw("  model: "),
        Span::styled(model_txt, Style::default().fg(Color::Cyan)),
        Span::raw("  |  GPU "),
        Span::styled(basalt_txt, Style::default().fg(Color::Yellow)),
        Span::raw("  |  session "),
        Span::styled(sid, Style::default().fg(Color::Magenta)),
        Span::raw("  |  approvals "),
        Span::styled(pending, Style::default().fg(Color::Red)),
        Span::raw(format!("  |  TIR {} hops / {} rb / {} folds", state.tir_hops.len(), state.rollbacks, state.folds)),
    ]);
    let p = Paragraph::new(line).style(Style::default().bg(Color::DarkGray));
    f.render_widget(p, area);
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
                        Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
                    ),
                    "      ",
                    &m.text,
                    Style::default(),
                );
            }
            Some(Role::Assistant) => {
                if state.thinking_visible {
                    if let Some(t) = &m.thinking {
                        if !t.is_empty() {
                            push_multiline(
                                &mut lines,
                                Span::styled(
                                    "  [thinking] ",
                                    Style::default()
                                        .fg(Color::DarkGray)
                                        .add_modifier(Modifier::ITALIC),
                                ),
                                "  ",
                                t,
                                Style::default()
                                    .fg(Color::DarkGray)
                                    .add_modifier(Modifier::ITALIC),
                            );
                        }
                    }
                }
                for t in &m.tir {
                    push_multiline(
                        &mut lines,
                        Span::styled("  ", Style::default().fg(Color::Cyan)),
                        "  ",
                        t,
                        Style::default().fg(Color::Cyan),
                    );
                }
                if !m.text.is_empty() {
                    push_multiline(
                        &mut lines,
                        Span::styled(
                            "Assistant ▸ ",
                            Style::default().fg(Color::Blue).add_modifier(Modifier::BOLD),
                        ),
                        "  ",
                        &m.text,
                        Style::default(),
                    );
                }
                if let Some(eff) = &m.effect {
                    push_multiline(
                        &mut lines,
                        Span::styled("  ┌─ Effect: ", Style::default().fg(Color::Yellow)),
                        "  │ ",
                        eff,
                        Style::default().fg(Color::Yellow),
                    );
                }
            }
            Some(Role::System) => {
                push_multiline(
                    &mut lines,
                    Span::styled("  ", Style::default().fg(Color::DarkGray)),
                    "  ",
                    &m.text,
                    Style::default().fg(Color::DarkGray),
                );
            }
            None => {}
        }
    }
    lines
}

fn render_conversation(f: &mut Frame, area: Rect, state: &mut AppState) {
    let lines = build_conversation_lines(state);

    let inner_width = area.width.saturating_sub(2).max(1) as usize;
    let inner_height = area.height.saturating_sub(2) as usize;
    let visual_rows: usize = lines
        .iter()
        .map(|l| {
            let w = l.width();
            if w == 0 {
                1
            } else {
                w.div_ceil(inner_width)
            }
        })
        .sum();
    let max_scroll = visual_rows.saturating_sub(inner_height);
    state.max_scroll = max_scroll;
    if state.scroll > max_scroll {
        state.scroll = max_scroll;
    }
    let scroll_y = max_scroll.saturating_sub(state.scroll).min(u16::MAX as usize) as u16;

    let title = match (&state.live_status, state.scroll > 0) {
        (Some(st), true) => format!(" Conversation · {} [↑{}] ", st, state.scroll),
        (Some(st), false) => format!(" Conversation · {} ", st),
        (None, true) => format!(" Conversation [↑{} · End=bottom] ", state.scroll),
        (None, false) => " Conversation ".to_string(),
    };
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));

    let para = Paragraph::new(lines)
        .block(block)
        .wrap(Wrap { trim: false })
        .scroll((scroll_y, 0));
    f.render_widget(para, area);
}

fn render_sidebar(f: &mut Frame, area: Rect, state: &AppState) {
    let block = Block::default()
        .title(" Telemetry / TIR ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let kv_total = if state.kv_total > 0 {
        state.kv_total
    } else {
        state.basalt.as_ref().map(|b| b.ctx).unwrap_or(0)
    };
    let kv_pct = if kv_total > 0 {
        (state.kv_used * 100 / kv_total) as u32
    } else {
        0
    };

    let mut items: Vec<ListItem> = vec![
        ListItem::from(Line::from(vec![
            Span::styled("KV cache: ", Style::default().fg(Color::DarkGray)),
            Span::raw(format!("{}/{} ({}%)", state.kv_used, kv_total, kv_pct)),
        ])),
        ListItem::from(Line::from(vec![
            Span::styled("Last tok/s: ", Style::default().fg(Color::DarkGray)),
            Span::styled(format!("{:.1}", state.last_tok_s), Style::default().fg(Color::Green)),
        ])),
        ListItem::from(Line::from(vec![
            Span::styled("Rollbacks: ", Style::default().fg(Color::DarkGray)),
            Span::raw(state.rollbacks.to_string()),
        ])),
        ListItem::from(Line::from(vec![
            Span::styled("Folds: ", Style::default().fg(Color::DarkGray)),
            Span::raw(state.folds.to_string()),
        ])),
        ListItem::from(Line::from(Span::styled("── Recent TIR ──", Style::default().fg(Color::Cyan)))),
    ];
    for h in state.tir_hops.iter().rev().take(6) {
        items.push(ListItem::from(Line::from(Span::raw(format!("  {}", h)))));
    }
    items.push(ListItem::from(Line::from(Span::styled("── Commands ──", Style::default().fg(Color::Cyan)))));
    for c in ["/auto", "/new", "/rsi", "/good", "/bad", "/audit", "/plugins", "/thinking", "/quit"] {
        items.push(ListItem::from(Line::from(Span::styled(format!("  {}", c), Style::default().fg(Color::Yellow)))));
    }

    let list = List::new(items);
    f.render_widget(list, inner);
}

fn render_input(f: &mut Frame, area: Rect, state: &AppState) {
    let block = Block::default()
        .title(" Input ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Green));
    let inner = block.inner(area);
    let para = Paragraph::new(state.input.as_str())
        .block(block)
        .style(Style::default().fg(Color::White));
    f.render_widget(para, area);
    // Place cursor at end of input.
    let x = inner.x + state.input.chars().count().min(inner.width.saturating_sub(1) as usize) as u16;
    let y = inner.y;
    f.set_cursor_position((x.min(inner.x + inner.width.saturating_sub(1)), y));
}

fn render_approval_modal(f: &mut Frame, area: Rect, p: &PendingApproval) {
    let w = (area.width * 60 / 100).max(40);
    let h = 9.min(area.height.saturating_sub(2));
    let x = area.x + (area.width - w) / 2;
    let y = area.y + (area.height - h) / 2;
    let rect = Rect::new(x, y, w, h);
    f.render_widget(Clear, rect);

    let block = Block::default()
        .title(" Approval Required ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Yellow));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let risk_str = format!("{:?}", p.risk);
    let lines = vec![
        Line::from(vec![
            Span::styled("Risk tier: ", Style::default().fg(Color::DarkGray)),
            Span::styled(risk_str, Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)),
        ]),
        Line::from(vec![
            Span::styled("Kind: ", Style::default().fg(Color::DarkGray)),
            Span::raw(p.request.kind_name()),
        ]),
        Line::from(""),
        Line::from(Span::raw(p.summary.chars().take(w.saturating_sub(4) as usize).collect::<String>())),
        Line::from(""),
        Line::from(vec![
            Span::styled("[y] Approve", Style::default().fg(Color::Green)),
            Span::raw("   "),
            Span::styled("[n] Deny", Style::default().fg(Color::Red)),
        ]),
    ];
    let para = Paragraph::new(lines);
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
        let mut s = AppState { kv_used: 1000, ..Default::default() };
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
        s.apply_event(&StreamEvent::ContentDelta { text: "Hello".into() });
        s.apply_event(&StreamEvent::ContentDelta { text: " world".into() });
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
        // 1 user line + 1 blank separator + 4 assistant lines = 6
        assert_eq!(lines.len(), 6);
        assert!(lines[2].to_string().contains("Assistant ▸ Line one"));
        assert_eq!(lines[3].to_string(), "");
        assert!(lines[4].to_string().contains("- Bullet A"));
        assert!(lines[5].to_string().contains("- Bullet B"));
    }
}
