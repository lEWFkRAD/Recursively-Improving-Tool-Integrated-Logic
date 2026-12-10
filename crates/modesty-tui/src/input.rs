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
// Input & Command Handling
// ---------------------------------------------------------------------------

pub(crate) async fn handle_key(
    state: &mut AppState,
    key: KeyEvent,
    runtime: &Arc<ModestyRuntime>,
    ev_tx: &tokio::sync::mpsc::UnboundedSender<StreamEvent>,
    spec_tx: &tokio::sync::mpsc::UnboundedSender<SpeculateEvent>,
) {
    // Ignore KeyEventKind::Release (prevents double-typing/double-toggles on Windows & Kitty).
    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
        return;
    }

    // 0. Always honor Ctrl+Q and Ctrl+C even when modals or approval dialogs are open.
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('q') | KeyCode::Char('Q') => {
                if let Some(ActiveModal::AskUser { id, .. }) = state.modal.take() {
                    let _ = runtime
                        .resolve_ask_user(&id, String::new(), Vec::new())
                        .await;
                }
                state.should_quit = true;
                return;
            }
            KeyCode::Char('c') | KeyCode::Char('C') => {
                if let Some(ActiveModal::AskUser { id, .. }) = state.modal.take() {
                    let _ = runtime
                        .resolve_ask_user(&id, String::new(), Vec::new())
                        .await;
                    state.cancel_active_turn(Some(runtime));
                    return;
                }
                if state.is_streaming() || state.pending().is_some() {
                    state.cancel_active_turn(Some(runtime));
                } else {
                    state.should_quit = true;
                }
                return;
            }
            _ => {}
        }
    }

    // 1. Approval modal takes top priority (with 350ms arming delay & safe confirmation).
    if state.pending().is_some() {
        if !state.is_approval_armed() {
            return;
        }
        // Never spawn overlapping `decide_and_continue` tasks on the same session.
        if state.active_turn.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                if let Some(p) = state.pop_pending() {
                    state.push_system(format!("✓ Approved {} — continuing…", short_id(&p.id)));
                    state.turn_active = true;
                    state.live_status = Some("executing".to_string());
                    state.live_status_expires = None;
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
                // Require 2nd press to confirm global Auto-Exec (YOLO) escalation.
                if !state.pending_auto_confirm {
                    state.pending_auto_confirm = true;
                    return;
                }
                runtime.effects.set_auto_approve(true);
                state.auto_approve = true;
                if let Some(p) = state.pop_pending() {
                    state.push_system(format!(
                        "⚡ Approved {} + Auto-Exec ON — continuing…",
                        short_id(&p.id)
                    ));
                    state.turn_active = true;
                    state.live_status = Some("executing".to_string());
                    state.live_status_expires = None;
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
                if let Some(p) = state.pop_pending() {
                    state.push_system(format!("✗ Denied {} — notifying model…", short_id(&p.id)));
                    state.turn_active = true;
                    state.live_status = Some("continuing".to_string());
                    state.live_status_expires = None;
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
            _ => {
                state.pending_auto_confirm = false;
            }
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
                                state.upsert_sentinel_case(scrub_sentinel_case(
                                    runtime,
                                    updated.clone(),
                                ));
                                state.audit_report = audit_verify_async(runtime).await;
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
                        let fresh: Vec<SentinelCase> = runtime
                            .list_sentinel_cases(Some("open"))
                            .await
                            .unwrap_or_else(|_| state.open_sentinels.clone())
                            .into_iter()
                            .map(|c| scrub_sentinel_case(runtime, c))
                            .collect();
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
                                state.upsert_sentinel_case(scrub_sentinel_case(runtime, updated));
                                state.audit_report = audit_verify_async(runtime).await;
                                state.push_system(format!(
                                    "· Sentinel dismissed '{}'",
                                    target.title
                                ));
                            }
                            Err(e) => {
                                state.push_system(format!(
                                    "⚠ Sentinel dismiss failed for '{}': {e}",
                                    target.title
                                ));
                            }
                        }
                        let fresh: Vec<SentinelCase> = runtime
                            .list_sentinel_cases(Some("open"))
                            .await
                            .unwrap_or_else(|_| state.open_sentinels.clone())
                            .into_iter()
                            .map(|c| scrub_sentinel_case(runtime, c))
                            .collect();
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
                    let rt = runtime.clone();
                    if let Ok(fresh) =
                        tokio::task::spawn_blocking(move || rt.morning_desk_snapshot()).await
                    {
                        *snapshot = fresh;
                    }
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
            } => match key.code {
                KeyCode::Esc => {
                    let ask_id = id.clone();
                    let _ = runtime
                        .resolve_ask_user(&ask_id, String::new(), Vec::new())
                        .await;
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
                    } else if *cursor >= options.len()
                        || options.is_empty()
                        || !custom_input.is_empty()
                    {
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
                    let resolved = runtime.resolve_ask_user(&ask_id, answer, selected).await;
                    state.live_status = Some("continuing".to_string());
                    let m = state.ensure_assistant();
                    if resolved {
                        m.push_tir(format!("✓ Answered: {}", sanitize_single_line(&display)));
                    } else {
                        m.push_tir(format!(
                            "⚠ Answer timed out before submit: {}",
                            sanitize_single_line(&display)
                        ));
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
            },
            ActiveModal::Sites {
                snapshot,
                selected,
                logs_preview,
                logs_scroll,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    return;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    *selected = selected.saturating_sub(1);
                    *logs_scroll = 0;
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if *selected + 1 < snapshot.sites.len() {
                        *selected += 1;
                        *logs_scroll = 0;
                    }
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::PageUp => {
                    *logs_scroll = logs_scroll.saturating_sub(6);
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::PageDown => {
                    *logs_scroll = logs_scroll.saturating_add(6);
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::Char('r') => {
                    *snapshot = runtime.sites.list_snapshot().await;
                    if !snapshot.sites.is_empty() && *selected >= snapshot.sites.len() {
                        *selected = snapshot.sites.len() - 1;
                    }
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::Enter | KeyCode::Char('l') => {
                    if let Some(target) = snapshot.sites.get(*selected).cloned() {
                        if target.has_command {
                            match runtime.sites.site_logs(&target.id, 60).await {
                                Ok(res) => {
                                    *logs_preview = Some(res);
                                    *logs_scroll = 0;
                                }
                                Err(e) => {
                                    state.push_system(format!("⚠ Site logs error for {}: {e}", target.id));
                                }
                            }
                        } else {
                            state.push_system(format!("🌐 {} — {}", target.name, target.url));
                        }
                    }
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::Char('s') => {
                    if let Some(target) = snapshot.sites.get(*selected).cloned() {
                        if target.managed {
                            let res = if target.serving {
                                runtime.sites.stop_site(&target.id).await
                            } else {
                                let policy = runtime.effects.policy();
                                runtime.sites.start_site(&target.id, &policy).await
                            };
                            match res {
                                Ok(v) => {
                                    let verb = if v.serving { "Started" } else { "Stopped" };
                                    state.push_system(format!("🌐 {verb} {} ({})", v.name, v.url));
                                }
                                Err(e) => state.push_system(format!("⚠ Site toggle failed: {e}")),
                            }
                            *snapshot = runtime.sites.list_snapshot().await;
                        }
                    }
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::Char('R') => {
                    if let Some(target) = snapshot.sites.get(*selected).cloned() {
                        if target.managed {
                            let policy = runtime.effects.policy();
                            match runtime.sites.restart_site(&target.id, &policy).await {
                                Ok(v) => state.push_system(format!("↻ Restarted {} ({})", v.name, v.url)),
                                Err(e) => state.push_system(format!("⚠ Site restart failed: {e}")),
                            }
                            *snapshot = runtime.sites.list_snapshot().await;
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
            ActiveModal::BackgroundTasks {
                tasks,
                selected,
                output_preview,
                output_scroll,
            } => match key.code {
                KeyCode::Esc => {
                    state.bg_confirm_kill = None;
                    return;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    *selected = selected.saturating_sub(1);
                    *output_scroll = 0;
                    state.bg_confirm_kill = None;
                    state.modal = Some(modal);
                    return;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if *selected + 1 < tasks.len() {
                        *selected += 1;
                        *output_scroll = 0;
                    }
                    state.bg_confirm_kill = None;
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
                    state.bg_confirm_kill = None;
                    if let Some(target) = tasks.get(*selected).cloned() {
                        match runtime.read_bg_task_output(&target.id, 40).await {
                            Ok(mut out) => {
                                out.output = runtime.scrub(&out.output);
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
                KeyCode::Char('x') | KeyCode::Char('X') | KeyCode::Char('K') => {
                    if let Some(target) = tasks.get(*selected).cloned() {
                        if state.bg_confirm_kill.as_deref() != Some(target.id.as_str()) {
                            state.bg_confirm_kill = Some(target.id.clone());
                            state.modal = Some(modal);
                            return;
                        }
                        state.bg_confirm_kill = None;
                        match runtime.kill_bg_task(&target.id).await {
                            Ok(info) => {
                                state.push_system(format!(
                                    "✗ Killed background task {} ({}) [{}]",
                                    short_id(&info.id),
                                    info.label,
                                    info.status
                                ));
                                state.audit_report = audit_verify_async(runtime).await;
                                if output_preview.as_ref().is_some_and(|o| o.id == target.id) {
                                    *output_preview =
                                        runtime.read_bg_task_output(&target.id, 40).await.ok().map(
                                            |mut o| {
                                                o.output = runtime.scrub(&o.output);
                                                o
                                            },
                                        );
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
                    state.bg_confirm_kill = None;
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
                                *output_preview =
                                    runtime.read_bg_task_output(&target.id, 40).await.ok().map(
                                        |mut o| {
                                            o.output = runtime.scrub(&o.output);
                                            o
                                        },
                                    );
                            }
                        }
                    }
                    state.modal = Some(modal);
                    return;
                }
                _ => {
                    state.bg_confirm_kill = None;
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
                            let mode_taken =
                                std::mem::replace(input_mode, SubagentModalInput::None);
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
                                                        .ok()
                                                        .map(Box::new);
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
                                                    .ok()
                                                    .map(Box::new);
                                                state.session_subagents = runtime
                                                    .list_subagents(state.session_id.as_deref())
                                                    .await;
                                            }
                                            Err(e) => {
                                                state.push_system(format!("⚠ Spawn failed: {e}"));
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
                                *detail = runtime
                                    .inspect_subagent(&sel.id, 120, true)
                                    .await
                                    .ok()
                                    .map(Box::new);
                            }
                        }
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if *selected + 1 < items.len() {
                            *selected += 1;
                            *scroll = 0;
                            if let Some(sel) = items.get(*selected) {
                                *detail = runtime
                                    .inspect_subagent(&sel.id, 120, true)
                                    .await
                                    .ok()
                                    .map(Box::new);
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
                            *detail = runtime
                                .inspect_subagent(&target.id, 120, true)
                                .await
                                .ok()
                                .map(Box::new);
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
                            *detail = runtime
                                .inspect_subagent(&target.id, 120, true)
                                .await
                                .ok()
                                .map(Box::new);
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
                                    *detail = runtime
                                        .inspect_subagent(&sel.id, 120, true)
                                        .await
                                        .ok()
                                        .map(Box::new);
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
                            runtime
                                .inspect_subagent(&sel.id, 120, true)
                                .await
                                .ok()
                                .map(Box::new)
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
                                *detail = runtime
                                    .inspect_subagent(&sel.id, 120, true)
                                    .await
                                    .ok()
                                    .map(Box::new);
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
                    ActiveModal::ScopePicker { scopes, selected }
                        if *selected + 1 < scopes.len() =>
                    {
                        *selected += 1;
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
                    state.cancel_active_turn(Some(runtime));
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
            KeyCode::Char('S') | KeyCode::Char('s')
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
                open_morning_desk(state, runtime).await;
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
                state.reset_turn_state_for_session_change();
                let id = runtime.create_session().await;
                state.session_id = Some(id.clone());
                state.active_scope = runtime.resolve_scope(Some(&id)).await.unwrap_or_default();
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
                state.cancel_active_turn(Some(runtime));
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
            let input = state.expand_input().trim().to_string();
            if input.is_empty() {
                return;
            }
            let hist_entry = runtime.scrub(&input);
            if state.history.last().is_none_or(|last| last != &hist_entry) {
                state.history.push(hist_entry);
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
                launch_chat_turn(state, &input, runtime, ev_tx).await;
            }
        }
        KeyCode::Backspace => state.backspace(),
        KeyCode::Delete => state.delete_char(),
        KeyCode::Left => {
            state.cursor = state.cursor.saturating_sub(1);
        }
        KeyCode::Right => {
            let max = state.grapheme_len();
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
                state.cursor = state.grapheme_len();
            } else {
                state.scroll = 0;
            }
        }
        KeyCode::Char(c) => state.insert_char(c),
        _ => {}
    }
}

pub(crate) async fn handle_melange_key(state: &mut AppState, key: KeyEvent) {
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

pub(crate) async fn apply_scope_selection(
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

pub(crate) async fn launch_chat_turn(
    state: &mut AppState,
    input: &str,
    runtime: &Arc<ModestyRuntime>,
    ev_tx: &tokio::sync::mpsc::UnboundedSender<StreamEvent>,
) {
    if state.is_streaming() {
        state.set_toast_status(
            "busy — press Esc to cancel active turn",
            Duration::from_secs(4),
        );
        state.set_input(input.to_string());
        return;
    }
    state.ghost_race = None;
    state.push_user(runtime.scrub(input));
    state.send_pulse_at = Some(Instant::now());
    state.turn_active = true;
    state.live_status = Some("connecting".to_string());
    state.live_status_expires = None;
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
    let prompt_owned = input.to_string();
    state.active_turn = Some(tokio::spawn(async move {
        if let Err(e) = rt.run_turn(&sid, &prompt_owned, tx.clone()).await {
            let _ = tx.send(StreamEvent::Error {
                message: e.to_string(),
            });
        }
    }));
}

pub(crate) async fn launch_speculate_turn(
    state: &mut AppState,
    prompt: &str,
    runtime: &Arc<ModestyRuntime>,
    ev_tx: &tokio::sync::mpsc::UnboundedSender<StreamEvent>,
    spec_tx: &tokio::sync::mpsc::UnboundedSender<SpeculateEvent>,
) {
    if state.is_streaming() {
        state.set_toast_status(
            "busy — press Esc to cancel active turn",
            Duration::from_secs(4),
        );
        state.set_input(prompt.to_string());
        return;
    }
    state.push_user(runtime.scrub(prompt));
    state.send_pulse_at = Some(Instant::now());
    state.turn_active = true;
    state.live_status = Some("speculating K=4".to_string());
    state.live_status_expires = None;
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

pub(crate) fn format_audit_verify_report(report: &AuditVerifyReport) -> String {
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

pub(crate) async fn open_model_picker(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    let models = runtime.list_models().await;
    let selected = models
        .iter()
        .position(|m| m.id == state.active_model)
        .unwrap_or(0);
    state.modal = Some(ActiveModal::ModelPicker { models, selected });
}

pub(crate) async fn open_session_picker(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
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

pub(crate) fn open_scope_picker(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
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

pub(crate) async fn open_sentinel_drawer(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    let cases: Vec<SentinelCase> = runtime
        .list_sentinel_cases(Some("open"))
        .await
        .unwrap_or_else(|_| state.open_sentinels.clone())
        .into_iter()
        .map(|c| scrub_sentinel_case(runtime, c))
        .collect();
    state.open_sentinels = cases.clone();
    state.modal = Some(ActiveModal::SentinelDrawer { cases, selected: 0 });
}

pub(crate) async fn open_morning_desk(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    let rt = runtime.clone();
    if let Ok(snapshot) = tokio::task::spawn_blocking(move || rt.morning_desk_snapshot()).await {
        state.modal = Some(ActiveModal::MorningDesk {
            snapshot,
            scroll: 0,
        });
    }
}

pub(crate) async fn open_sites_modal(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    let snapshot = runtime.sites.list_snapshot().await;
    state.modal = Some(ActiveModal::Sites {
        snapshot,
        selected: 0,
        logs_preview: None,
        logs_scroll: 0,
    });
}

pub(crate) async fn open_bg_tasks_modal(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    let tasks = runtime.list_bg_tasks().await;
    state.modal = Some(ActiveModal::BackgroundTasks {
        tasks,
        selected: 0,
        output_preview: None,
        output_scroll: 0,
    });
}

pub(crate) async fn open_subagents_modal(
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
        runtime
            .inspect_subagent(&first.id, 120, true)
            .await
            .ok()
            .map(Box::new)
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

pub(crate) fn build_ask_user_submission(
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
            .filter(|&(i, _)| checked.get(i).copied().unwrap_or(false))
            .map(|(_, opt)| opt.clone())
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
    } else if cursor >= options.len() || options.is_empty() || !custom.is_empty() {
        (custom.to_string(), Vec::new())
    } else if let Some(opt) = options.get(cursor) {
        (opt.clone(), vec![opt.clone()])
    } else {
        (String::new(), Vec::new())
    }
}

pub(crate) async fn handle_undo_command(
    state: &mut AppState,
    arg: Option<&str>,
    runtime: &Arc<ModestyRuntime>,
) {
    let Some(sid) = state.session_id.clone() else {
        state.push_system("No active session.");
        return;
    };
    let rt_list = runtime.clone();
    let sid_list = sid.clone();
    let checkpoints =
        match tokio::task::spawn_blocking(move || rt_list.list_checkpoints(&sid_list)).await {
            Ok(Ok(list)) => list,
            Ok(Err(e)) => {
                state.push_system(format!("⚠ /undo failed to list checkpoints: {e}"));
                return;
            }
            Err(e) => {
                state.push_system(format!("⚠ /undo task failed: {e}"));
                return;
            }
        };
    if checkpoints.is_empty() {
        state.push_system("No workspace checkpoints recorded for this session yet.");
        return;
    }

    let trimmed = arg.map(|s| s.trim()).filter(|s| !s.is_empty());
    if matches!(trimmed, Some("list") | Some("ls")) {
        let mut out = format!(
            "── Checkpoints for #{} ({}) ──",
            short_id(&sid),
            checkpoints.len()
        );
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

    let rt_restore = runtime.clone();
    let sid_restore = sid.clone();
    let turn_restore = target_turn_id.clone();
    match tokio::task::spawn_blocking(move || {
        rt_restore.restore_checkpoint(&sid_restore, &turn_restore)
    })
    .await
    {
        Ok(Ok(res)) => {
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
            state.audit_report = audit_verify_async(runtime).await;
            state.push_system(msg);
        }
        Ok(Err(e)) => {
            state.push_system(format!(
                "⚠ /undo restore failed for '{target_turn_id}': {e}"
            ));
        }
        Err(e) => {
            state.push_system(format!("⚠ /undo restore task failed: {e}"));
        }
    }
}

/// Returns true if a slash command should be forwarded directly to `ModestyRuntime::run_turn`.
pub(crate) fn is_runtime_forwarded_command(head: &str) -> bool {
    matches!(head, "/goal" | "/goals" | "/plan")
}

pub(crate) async fn handle_command(
    state: &mut AppState,
    cmd: &str,
    runtime: &Arc<ModestyRuntime>,
    ev_tx: &tokio::sync::mpsc::UnboundedSender<StreamEvent>,
    spec_tx: &tokio::sync::mpsc::UnboundedSender<SpeculateEvent>,
) {
    let parts: Vec<&str> = cmd.splitn(2, ' ').collect();
    let head = parts[0].to_lowercase();
    if is_runtime_forwarded_command(head.as_str()) {
        launch_chat_turn(state, cmd, runtime, ev_tx).await;
        return;
    }
    match head.as_str() {
        "/quit" | "/exit" => state.should_quit = true,
        "/clear" => {
            state.messages.clear();
            state.ghost_race = None;
            state.scroll = 0;
        }
        "/new" => {
            state.reset_turn_state_for_session_change();
            let id = runtime.create_session().await;
            state.session_id = Some(id.clone());
            state.active_scope = runtime.resolve_scope(Some(&id)).await.unwrap_or_default();
            state.messages.clear();
            state.scroll = 0;
            state.push_system(format!("── New session {} ──", short_id(&id)));
        }
        "/tasks" | "/bg" => open_bg_tasks_modal(state, runtime).await,
        "/sites" => open_sites_modal(state, runtime).await,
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
                    match runtime
                        .spawn_subagent_direct(req, Some(ev_tx.clone()))
                        .await
                    {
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
                    .steer_subagent(
                        &resolved_id,
                        "human",
                        msg,
                        interrupt,
                        None,
                        Some(ev_tx.clone()),
                    )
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
        "/undo" => handle_undo_command(state, parts.get(1).copied(), runtime).await,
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
        "/morning" | "/desk" => open_morning_desk(state, runtime).await,
        "/melange" | "/replay" => {
            state.melange.open = !state.melange.open;
            state.melange.focused = state.melange.open;
            if state.melange.open {
                melange_refresh_state(state).await;
            } else {
                state.melange.playing = false;
            }
        }
        "/verify" => {
            let rt = runtime.clone();
            match tokio::task::spawn_blocking(move || rt.effects.audit_verify()).await {
                Ok(Ok(report)) => {
                    let msg = format_audit_verify_report(&report);
                    state.audit_report = Some(report);
                    state.push_system(msg);
                }
                Ok(Err(e)) => state.push_system(format!("⚠ /verify error: {e}")),
                Err(e) => state.push_system(format!("⚠ /verify task error: {e}")),
            }
        }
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
        "/harness" | "/freehand" => {
            let reply = runtime
                .slash_command_pre_async(
                    state.session_id.as_deref().unwrap_or(""),
                    &format!("/harness {}", parts.get(1).copied().unwrap_or("")),
                )
                .await
                .unwrap_or_else(|| "Usage: /harness <standard|minimal|auto>".to_string());
            state.push_system(reply);
        }
        "/theme" => {
            let next = match parts.get(1).and_then(|s| TuiTheme::parse(s)) {
                Some(t) => t,
                None => state.theme.next(),
            };
            state.theme = next;
            state.push_system(format!("◐ Theme switched to {}", next.as_str()));
        }
        "/rsi" => {
            let rt = runtime.clone();
            match tokio::task::spawn_blocking(move || rt.rsi.scorecard(500)).await {
                Ok(Ok(card)) => state.push_system(RsiStore::format_scorecard(&card)),
                Ok(Err(e)) => state.push_system(format!("/rsi error: {e}")),
                Err(e) => state.push_system(format!("/rsi task error: {e}")),
            }
        }
        "/good" | "/bad" => {
            if let Some(sid) = state.session_id.clone() {
                let fb = if head == "/good" { "good" } else { "bad" };
                let rt = runtime.clone();
                let fb_owned = fb.to_string();
                match tokio::task::spawn_blocking(move || {
                    rt.rsi.set_latest_feedback(&sid, &fb_owned)
                })
                .await
                {
                    Ok(Ok(Some(tid))) => state
                        .push_system(format!("✓ Feedback '{fb}' recorded ({})", short_id(&tid))),
                    Ok(Ok(None)) => state.push_system("No recent turn in this session to label"),
                    Ok(Err(e)) => state.push_system(format!("{head} failed: {e}")),
                    Err(e) => state.push_system(format!("{head} task failed: {e}")),
                }
            } else {
                state.push_system("No active session");
            }
        }
        "/audit" => {
            let show_recent = parts
                .get(1)
                .is_none_or(|a| !a.trim().eq_ignore_ascii_case("verify"));
            let rt = runtime.clone();
            let (verify_res, recent_res) = tokio::task::spawn_blocking(move || {
                let v = rt.effects.audit_verify();
                let r = if show_recent {
                    Some(rt.effects.audit_recent(10))
                } else {
                    None
                };
                (v, r)
            })
            .await
            .unwrap_or_else(|e| (Err(anyhow::anyhow!(e)), None));
            let mut text = match verify_res {
                Ok(report) => {
                    let s = format_audit_verify_report(&report);
                    state.audit_report = Some(report);
                    s
                }
                Err(e) => format!("⚠ Audit verify error: {e}"),
            };
            if let Some(rec) = recent_res {
                match rec {
                    Ok(records) if !records.is_empty() => {
                        text.push_str("\n── Audit (last 10) ──");
                        for r in records {
                            text.push_str(&format!(
                                "\n• [{}] {} ({}) {}",
                                r.decision,
                                r.kind,
                                if r.ok { "ok" } else { "err" },
                                sanitize_single_line(&r.summary)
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
        "/peers" => {
            let arg = parts.get(1).map(|s| s.trim()).unwrap_or("");
            let peer_cmd = arg
                .strip_prefix("send ")
                .map(|rest| (false, rest))
                .or_else(|| (arg == "send").then_some((false, "")))
                .or_else(|| arg.strip_prefix("draft ").map(|rest| (true, rest)))
                .or_else(|| (arg == "draft").then_some((true, "")));
            if let Some((draft_only, rest)) = peer_cmd {
                let rest = rest.trim_start();
                let mut split = rest.splitn(2, char::is_whitespace);
                let peer_id = split.next().unwrap_or("").trim();
                let body = split.next().unwrap_or("").trim();
                if peer_id.is_empty() || body.is_empty() {
                    state.push_system(if draft_only {
                        "Usage: /peers draft <peer_id> <message>"
                    } else {
                        "Usage: /peers send <peer_id> <message>"
                    });
                } else {
                    match modesty_core::peers::peer_message(
                        runtime, peer_id, body, None, None, None, draft_only,
                    )
                    .await
                    {
                        Ok(v) => {
                            let queued = v
                                .get("queued_draft")
                                .and_then(|b| b.as_bool())
                                .unwrap_or(false);
                            state.push_system(if queued {
                                format!(
                                    "Peer draft queued ({})",
                                    v.get("msg_id").and_then(|s| s.as_str()).unwrap_or("?")
                                )
                            } else {
                                format!(
                                    "Peer message sent ({})",
                                    v.get("msg_id").and_then(|s| s.as_str()).unwrap_or("?")
                                )
                            });
                        }
                        Err(e) => state.push_system(format!(
                            "peer {} failed: {e}",
                            if draft_only { "draft" } else { "send" }
                        )),
                    }
                }
            } else {
                match modesty_core::peers::peer_list(runtime).await {
                    Ok(v) => {
                        let count = v.get("count").and_then(|n| n.as_u64()).unwrap_or(0);
                        if count == 0 {
                            state.push_system(
                                "No active peer contacts. Configure a relay via POST /api/peers/config and pair with /api/peers/card.",
                            );
                        } else {
                            let mut text = format!("── Peer agents ({count}) ──");
                            if let Some(arr) = v.get("contacts").and_then(|c| c.as_array()) {
                                for c in arr {
                                    text.push_str(&format!(
                                        "\n• {} [{}] — {} (hops ≤ {}, last seen {})",
                                        c.get("display_name")
                                            .and_then(|s| s.as_str())
                                            .unwrap_or("?"),
                                        c.get("peer_id").and_then(|s| s.as_str()).unwrap_or("?"),
                                        c.get("trust_tier").and_then(|s| s.as_str()).unwrap_or("?"),
                                        c.get("max_auto_hops")
                                            .and_then(|n| n.as_u64())
                                            .unwrap_or(0),
                                        c.get("last_seen_at")
                                            .and_then(|n| n.as_i64())
                                            .map(|ts| ts.to_string())
                                            .unwrap_or_else(|| "never".to_string()),
                                    ));
                                }
                            }
                            text.push_str(
                                "\nSend: /peers send <peer_id> <message>  |  Force draft: /peers draft <peer_id> <message>",
                            );
                            state.push_system(text);
                        }
                    }
                    Err(e) => state.push_system(format!("peer list failed: {e}")),
                }
            }
        }
        "/motion" | "/fx" => {
            state.motion_enabled = !state.motion_enabled;
            if !state.motion_enabled {
                for m in &mut state.messages {
                    if m.role == Some(Role::Assistant) {
                        let total = m.total_chars();
                        m.revealed_chars = total;
                        m.revealed_pos = total as f32;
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
                if state.thinking_visible {
                    "expanded"
                } else {
                    "collapsed"
                }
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

pub(crate) fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}
