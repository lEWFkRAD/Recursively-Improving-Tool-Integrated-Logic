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

use std::io::{IsTerminal, Write as _};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::time::Duration;

use anyhow::Result;
use crossterm::{
    cursor,
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event as CtEvent, MouseEventKind,
    },
    execute,
    terminal::{
        disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen, SetTitle,
    },
};
use ratatui::{backend::CrosstermBackend, Terminal};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use modesty_core::{BasaltStatus, ModestyRuntime, SentinelCase, SpeculateEvent, StreamEvent};

pub(crate) static TERMINAL_ACTIVE: AtomicBool = AtomicBool::new(false);
pub(crate) static PANIC_HOOK_INSTALLED: Once = Once::new();

/// Returns `true` while the Modesty TUI owns the terminal alternate screen.
/// Used by `modesty-cli`'s `StderrLogger` to avoid corrupting the TUI frame.
pub fn is_tui_active() -> bool {
    TERMINAL_ACTIVE.load(Ordering::SeqCst)
}

/// Idempotent terminal teardown safe to call from Drop, panic hooks, and signal exits.
pub(crate) fn restore_terminal() {
    if !TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    let _ = disable_raw_mode();
    let mut out = std::io::stdout();
    // Pop saved terminal title (xterm CSI 23;0t) instead of clobbering with "Terminal".
    let _ = out.write_all(b"\x1b[23;0t");
    let _ = execute!(
        out,
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen,
        cursor::Show
    );
    let _ = out.flush();
}

pub(crate) fn install_panic_restore_hook() {
    PANIC_HOOK_INSTALLED.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal();
            prev(info);
        }));
    });
}

/// Honor NO_COLOR per https://no-color.org/ (active only when present and non-empty).
pub(crate) fn no_color_enabled() -> bool {
    std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
}

/// Strip ANSI CSI/OSC/DCS/2-byte escape sequences and C0/C1 control characters
/// from untrusted text (LLM output, tool output, sentinel diffs, Melange responses),
/// preserving `\n` and printable ASCII/Unicode.
pub fn sanitize_terminal_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => match chars.peek().copied() {
                // CSI: ESC [ ... final byte 0x40..=0x7E
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC (ESC ]) or DCS/SOS/PM/APC (ESC P/X/^/_) terminated by BEL or ST (ESC \)
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                // 2-byte ESC sequence (e.g. ESC c, ESC ( B, etc.)
                Some(next) if ('\x20'..='\x7e').contains(&next) => {
                    chars.next();
                    // Consume intermediate bytes (0x20..=0x2F) plus final byte
                    if ('\x20'..='\x2f').contains(&next) {
                        for c in chars.by_ref() {
                            if !('\x20'..='\x2f').contains(&c) {
                                break;
                            }
                        }
                    }
                }
                _ => {}
            },
            // 8-bit C1 CSI (0x9B)
            '\u{009b}' => {
                for c in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&c) {
                        break;
                    }
                }
            }
            // 8-bit C1 OSC / DCS / SOS / PM / APC
            '\u{009d}' | '\u{0090}' | '\u{0098}' | '\u{009e}' | '\u{009f}' => {
                while let Some(c) = chars.next() {
                    if c == '\x07' || c == '\u{009c}' {
                        break;
                    }
                    if c == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            '\n' => out.push('\n'),
            '\t' => out.push_str("  "),
            '\r' => {}
            c if (c as u32) < 0x20 || c == '\x7f' || (0x80..=0x9f).contains(&(c as u32)) => {}
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn sanitize_single_line(raw: &str) -> String {
    sanitize_terminal_text(raw).replace('\n', " ")
}

pub(crate) fn display_width(s: &str) -> usize {
    let mut w = 0usize;
    for ch in s.chars() {
        if ch == '\t' {
            w += 4;
        } else {
            w += UnicodeWidthChar::width(ch).unwrap_or(0);
        }
    }
    w
}

pub(crate) fn truncate_to_width(s: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if display_width(s) <= max_width {
        return s.to_string();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let target = max_width - 1;
    let mut out = String::new();
    let mut used = 0usize;
    for g in s.graphemes(true) {
        let gw = UnicodeWidthStr::width(g);
        if used + gw > target {
            break;
        }
        out.push_str(g);
        used += gw;
    }
    out.push('…');
    out
}

mod input;
mod markdown;
mod melange;
mod render;
mod state;
mod themes;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub(crate) use input::*;
#[allow(unused_imports)]
pub(crate) use markdown::*;
#[allow(unused_imports)]
pub(crate) use melange::*;
#[allow(unused_imports)]
pub(crate) use render::*;
#[allow(unused_imports)]
pub(crate) use state::*;
#[allow(unused_imports)]
pub(crate) use themes::*;

// ---------------------------------------------------------------------------
// Public entry
// ---------------------------------------------------------------------------

pub async fn run_tui(
    runtime: Arc<ModestyRuntime>,
    initial_session_id: Option<String>,
) -> Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        anyhow::bail!(
            "Modesty TUI requires an interactive TTY (stdin and stdout must be terminals). Use `modesty ask` for non-interactive prompts."
        );
    }

    let (sid, is_existing) = match initial_session_id {
        Some(id) if !id.is_empty() => (id, true),
        _ => (runtime.create_session().await, false),
    };

    struct TerminalRestoreGuard;
    impl Drop for TerminalRestoreGuard {
        fn drop(&mut self) {
            restore_terminal();
        }
    }

    // Install panic hook and guard BEFORE entering raw mode so even partial setup
    // failures or panics under `panic = "abort"` always restore the terminal once.
    install_panic_restore_hook();
    TERMINAL_ACTIVE.store(true, Ordering::SeqCst);
    let _restore_guard = TerminalRestoreGuard;

    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    // Push current title onto xterm stack before overriding.
    let _ = stdout.write_all(b"\x1b[22;0t");
    let safe_title = sanitize_single_line(&format!("Modesty · #{}", short_id(&sid)));
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste,
        SetTitle(safe_title)
    )?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let active_scope = runtime.resolve_scope(Some(&sid)).await.unwrap_or_default();
    let audit_report = audit_verify_async(&runtime).await;
    let open_sentinels: Vec<SentinelCase> = runtime
        .list_sentinel_cases(Some("open"))
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|c| scrub_sentinel_case(&runtime, c))
        .collect();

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
        no_color: no_color_enabled(),
        ..Default::default()
    };
    if is_existing {
        load_session_into_state(&mut state, &runtime, &sid).await;
    }

    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let (spec_tx, mut spec_rx) = tokio::sync::mpsc::unbounded_channel::<SpeculateEvent>();
    let mut sentinel_rx = runtime.sentinel_tx.subscribe();

    // Spawn keyboard + mouse + paste reader thread (exits cleanly on EOF/error).
    let (ui_tx, mut ui_rx) = tokio::sync::mpsc::channel::<CtEvent>(128);
    std::thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if matches!(
                ev,
                CtEvent::Key(_) | CtEvent::Mouse(_) | CtEvent::Resize(_, _) | CtEvent::Paste(_)
            ) && ui_tx.blocking_send(ev).is_err()
            {
                break;
            }
        }
    });

    // Signal listener for clean shutdown on SIGTERM / SIGHUP / Ctrl+C OS signal.
    let (sig_tx, mut sig_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut sigterm = signal(SignalKind::terminate()).ok();
            let mut sighup = signal(SignalKind::hangup()).ok();
            tokio::select! {
                _ = async {
                    if let Some(s) = sigterm.as_mut() {
                        s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
                _ = async {
                    if let Some(s) = sighup.as_mut() {
                        s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        let _ = sig_tx.send(());
    });

    let mut basalt_tick = tokio::time::interval(Duration::from_secs(4));
    basalt_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // Run full SHA-256 audit chain verification every 30s (off the UI thread) rather than every 4s.
    let mut audit_tick = tokio::time::interval(Duration::from_secs(30));
    audit_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut subagent_tick = tokio::time::interval(Duration::from_millis(1200));
    subagent_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut fast_tick = tokio::time::interval(Duration::from_millis(16));
    fast_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // Gentle ~9 Hz welcome-screen shimmer; completely paused when messages are present & idle.
    let mut idle_tick = tokio::time::interval(Duration::from_millis(110));
    idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut melange_play_tick = tokio::time::interval(Duration::from_millis(650));
    melange_play_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut last_title_sid: Option<String> = state.session_id.clone();
    // Background non-blocking Basalt status poll channel so slow/offline Basalt never freezes TUI input.
    let (basalt_tx, mut basalt_rx) = tokio::sync::mpsc::channel::<BasaltStatus>(2);
    let basalt_poll_in_flight = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    let result = loop {
        state.clear_expired_toast();
        if state.session_id != last_title_sid {
            let title = match state.session_id.as_deref() {
                Some(id) => sanitize_single_line(&format!("Modesty · #{}", short_id(id))),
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
            _ = &mut sig_rx => {
                break Ok(());
            }
            maybe_ev = ui_rx.recv() => {
                let Some(ct_ev) = maybe_ev else {
                    break Ok(());
                };
                match ct_ev {
                    CtEvent::Key(key) => {
                        handle_key(&mut state, key, &runtime, &ev_tx, &spec_tx).await;
                        if state.should_quit {
                            break Ok(());
                        }
                    }
                    CtEvent::Paste(text) => {
                        handle_paste(&mut state, &text);
                    }
                    CtEvent::Mouse(m) => {
                        if state.pending().is_some() {
                            // Swallow mouse scroll while an approval modal is active.
                        } else if let Some(modal) = &mut state.modal {
                            match (modal, m.kind) {
                                (ActiveModal::MorningDesk { scroll, .. }, MouseEventKind::ScrollUp)
                                | (ActiveModal::Subagents { scroll, .. }, MouseEventKind::ScrollUp)
                                | (ActiveModal::BackgroundTasks { output_scroll: scroll, .. }, MouseEventKind::ScrollUp) => {
                                    *scroll = scroll.saturating_sub(3);
                                }
                                (ActiveModal::MorningDesk { scroll, .. }, MouseEventKind::ScrollDown)
                                | (ActiveModal::Subagents { scroll, .. }, MouseEventKind::ScrollDown)
                                | (ActiveModal::BackgroundTasks { output_scroll: scroll, .. }, MouseEventKind::ScrollDown) => {
                                    *scroll = scroll.saturating_add(3);
                                }
                                _ => {}
                            }
                        } else {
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
                    }
                    CtEvent::Resize(_, _) => {}
                    _ => {}
                }
            }
            Some(ev) = ev_rx.recv() => {
                let scrubbed = scrub_stream_event(&runtime, ev);
                state.apply_event(&scrubbed);
                // Batch-drain bursty 350+ tok/s stream events before redrawing
                for _ in 0..64 {
                    match ev_rx.try_recv() {
                        Ok(more) => {
                            let scrubbed_more = scrub_stream_event(&runtime, more);
                            state.apply_event(&scrubbed_more);
                        }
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
            res = sentinel_rx.recv() => {
                match res {
                    Ok(case) => state.upsert_sentinel_case(scrub_sentinel_case(&runtime, case)),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {}
                }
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
            Some(bs) = basalt_rx.recv() => {
                state.basalt = Some(bs);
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
                    state.session_subagents = runtime
                        .list_subagents(sid)
                        .await
                        .into_iter()
                        .map(|mut s| {
                            s.last_activity = sanitize_single_line(&runtime.scrub(&s.last_activity));
                            s.summary = sanitize_terminal_text(&runtime.scrub(&s.summary));
                            s
                        })
                        .collect();
                    if let Some(ActiveModal::Subagents {
                        ref mut items,
                        ref mut selected,
                        scope_all,
                        ref mut detail,
                        ..
                    }) = state.modal
                    {
                        let prev_selected_id = items.get(*selected).map(|s| s.id.clone());
                        let filter = if scope_all { None } else { sid };
                        *items = runtime
                            .list_subagents(filter)
                            .await
                            .into_iter()
                            .map(|mut s| {
                                s.last_activity = sanitize_single_line(&runtime.scrub(&s.last_activity));
                                s.summary = sanitize_terminal_text(&runtime.scrub(&s.summary));
                                s
                            })
                            .collect();
                        if items.is_empty() {
                            *selected = 0;
                            *detail = None;
                        } else {
                            if let Some(ref pid) = prev_selected_id {
                                if let Some(pos) = items.iter().position(|s| &s.id == pid) {
                                    *selected = pos;
                                }
                            }
                            if *selected >= items.len() {
                                *selected = items.len() - 1;
                            }
                            if let Some(sel) = items.get(*selected) {
                                *detail = runtime
                                    .inspect_subagent(&sel.id, 120, true)
                                    .await
                                    .ok()
                                    .map(|mut d| {
                                        d.info.last_activity = sanitize_single_line(&runtime.scrub(&d.info.last_activity));
                                        d.info.summary = sanitize_terminal_text(&runtime.scrub(&d.info.summary));
                                        for m in &mut d.messages {
                                            m.content = sanitize_terminal_text(&runtime.scrub(&m.content));
                                        }
                                        Box::new(d)
                                    });
                            }
                        }
                    }
                }
            }
            _ = basalt_tick.tick() => {
                if !basalt_poll_in_flight.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    let rt_b = runtime.clone();
                    let btx = basalt_tx.clone();
                    let flag = basalt_poll_in_flight.clone();
                    tokio::spawn(async move {
                        let st = rt_b.basalt.fetch_status().await;
                        let _ = btx.try_send(st);
                        flag.store(false, std::sync::atomic::Ordering::SeqCst);
                    });
                }
                state.session_subagents = runtime
                    .list_subagents(state.session_id.as_deref())
                    .await
                    .into_iter()
                    .map(|mut s| {
                        s.last_activity = sanitize_single_line(&runtime.scrub(&s.last_activity));
                        s.summary = sanitize_terminal_text(&runtime.scrub(&s.summary));
                        s
                    })
                    .collect();
            }
            _ = audit_tick.tick() => {
                state.audit_report = audit_verify_async(&runtime).await;
            }
        }
    };

    state.cancel_active_turn(Some(&runtime));
    drop(terminal);
    drop(_restore_guard);

    result
}
