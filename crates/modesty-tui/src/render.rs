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
// Rendering
// ---------------------------------------------------------------------------

pub(crate) fn scope_accent_color(scope: Option<&ScopeDefinition>, pal: Palette) -> Color {
    match scope.map(|s| s.accent_hint.as_str()) {
        Some("gold") => Color::Rgb(234, 189, 88),
        Some("slate") => Color::Rgb(138, 188, 230),
        Some("sage") => pal.ok,
        Some("amber") => pal.accent,
        _ => pal.muted,
    }
}

pub(crate) fn render(f: &mut Frame, state: &mut AppState) {
    let area = f.area();
    if area.width == 0 || area.height == 0 {
        return;
    }
    // Paint the theme base first (Brand: Charcoal N-01; legacy themes use
    // Color::Reset and keep the terminal's own background).
    let pal = state.palette();
    if pal.bg != Color::Reset {
        f.render_widget(Block::default().style(Style::default().bg(pal.bg)), area);
    }
    let input_text_w = input_text_width(area.width);
    let input_wrapped_rows = if state.input.is_empty() {
        1u16
    } else {
        wrap_input_layout(&state.input, input_text_w, 0)
            .lines
            .len()
            .clamp(1, 5) as u16
    };
    let input_height = (input_wrapped_rows + 2).min(7).min(area.height);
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
    if seal_broken && area.height >= 3 {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Min(0));
    if show_ghost {
        constraints.push(Constraint::Length(2));
    }
    if show_todos {
        constraints.push(Constraint::Length(1));
    }
    if area.height >= 2 {
        constraints.push(Constraint::Length(input_height));
    }
    if melange_rows > 0 {
        constraints.push(Constraint::Length(melange_rows));
    }

    let rows = Layout::vertical(constraints).split(area);
    let mut idx = 0usize;

    render_top_bar(f, rows[idx], state);
    idx += 1;

    if seal_broken && area.height >= 3 {
        render_broken_seal_banner(f, rows[idx], pal);
        idx += 1;
    }

    let conv_area = rows[idx];
    idx += 1;

    let show_sidebar = state.sidebar_visible && area.width >= 88;
    if show_sidebar {
        let cols =
            Layout::horizontal([Constraint::Min(56), Constraint::Length(27)]).split(conv_area);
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

    if area.height >= 2 && idx < rows.len() {
        render_input(f, rows[idx], state);
        idx += 1;
    }

    if melange_rows > 0 && idx < rows.len() {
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

    if let Some(mut modal) = state.modal.take() {
        render_modal(f, area, &mut modal, state);
        state.modal = Some(modal);
    }
    if let Some(p) = state.pending() {
        render_approval_modal(
            f,
            area,
            p,
            state.pending_queue.len(),
            state.is_approval_armed(),
            state.pending_auto_confirm,
            pal,
        );
    }
}

pub(crate) fn render_broken_seal_banner(f: &mut Frame, area: Rect, pal: Palette) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let line = Line::from(vec![
        Span::styled(
            "  ⚠ SEAL BROKEN: ",
            Style::default()
                .fg(pal.accent_fg)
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

pub(crate) fn render_top_bar(f: &mut Frame, area: Rect, state: &AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pal = state.palette();
    let anim = state.anim_secs();
    let gpu_txt = match &state.basalt {
        Some(b)
            if b.reachable
                && b.telemetry
                && b.vram_used_mib.is_finite()
                && b.vram_total_mib > 0.0
                && b.temp_c.is_finite() =>
        {
            format!("{:.1}GiB · {:.0}°C", b.vram_used_mib / 1024.0, b.temp_c)
        }
        // Telemetry served but no GPU memory reported (CPU-only engine).
        Some(b) if b.reachable && b.telemetry => "no GPU".to_string(),
        // Reachable but the backend serves no /status (remote front end): the
        // numbers are unknown, not zero.
        Some(b) if b.reachable => "remote".to_string(),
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
    let no_export = state.active_scope.as_ref().is_some_and(|s| s.no_rsi_export);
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

    // 3. Accessible Sentinel Status Indicators (WCAG 1.4.1: distinct shapes + domain letters, not color-only)
    let (code_alert, ledger_alert, fleet_alert) = state.sentinel_domain_alerts();
    let open_count = state.open_sentinels.len();
    left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
    left_spans.push(Span::styled("Sentinels: ", Style::default().fg(pal.dim)));
    for (i, (alert, dom)) in [(code_alert, "C"), (ledger_alert, "L"), (fleet_alert, "F")]
        .into_iter()
        .enumerate()
    {
        if i > 0 {
            left_spans.push(Span::raw(" "));
        }
        let (shape, col) = if alert {
            ("▲", pal.warn)
        } else {
            ("✓", pal.ok)
        };
        left_spans.push(Span::styled(
            format!("{shape}{dom}"),
            Style::default().fg(col),
        ));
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
    let cur_w: usize = left_spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();

    // Secondary telemetry (model, thinking, auto, approval) when room permits
    let think_label = format!("think:{}", state.thinking_level);
    let model_seg_w = 3
        + UnicodeWidthStr::width(state.active_model.as_str())
        + 3
        + UnicodeWidthStr::width(think_label.as_str());
    if cur_w + model_seg_w + 4 <= total_w {
        left_spans.extend([
            Span::styled(" · ", Style::default().fg(pal.border)),
            Span::styled(state.active_model.clone(), Style::default().fg(pal.muted)),
            Span::styled(" · ", Style::default().fg(pal.border)),
            Span::styled(think_label, Style::default().fg(think_color)),
        ]);
    }
    if state.auto_approve {
        left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
        left_spans.push(Span::styled("auto", Style::default().fg(pal.warn)));
    }
    if state.pending().is_some() {
        left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
        left_spans.push(Span::styled(
            "approval required",
            Style::default().fg(pal.err).add_modifier(Modifier::BOLD),
        ));
    }

    let right_text = if state.last_tok_s > 0.0 && state.last_tok_s.is_finite() {
        format!("{:.0} tok/s · {gpu_txt} · #{sid} ", state.last_tok_s)
    } else {
        format!("{gpu_txt} · #{sid} ")
    };
    let left_width: usize = left_spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();
    let right_width = UnicodeWidthStr::width(right_text.as_str());

    if left_width + right_width + 2 <= total_w {
        let gap = total_w - left_width - right_width;
        left_spans.push(Span::raw(" ".repeat(gap)));
        left_spans.push(Span::styled(right_text, Style::default().fg(pal.dim)));
    }

    f.render_widget(Paragraph::new(Line::from(left_spans)), area);
}

pub(crate) fn render_ghost_race(f: &mut Frame, area: Rect, state: &AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let Some(race) = &state.ghost_race else {
        return;
    };
    let pal = state.palette();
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
    let tail_w = display_width(&status_tail);
    let max_preview = usable.saturating_sub(24 + tail_w);
    let title = if race.prompt_preview.is_empty() || max_preview < 6 {
        "─ Ghost Race (K=4) ".to_string()
    } else {
        let preview = truncate_to_width(&race.prompt_preview, max_preview);
        format!("─ Ghost Race (K=4) · {preview} ")
    };
    let used = display_width(&title) + tail_w;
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

pub(crate) fn format_todo_summary(items: &[TodoItem]) -> Option<(usize, usize, String)> {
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

pub(crate) fn render_todo_strip(f: &mut Frame, area: Rect, state: &AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let Some((done, total, active)) = format_todo_summary(&state.active_todos) else {
        return;
    };
    let pal = state.palette();
    let pad_x: usize = if area.width >= 20 { 2 } else { 1 };
    let usable = (area.width as usize).saturating_sub(pad_x * 2);
    if usable < 6 {
        return;
    }

    let count_label = format!("✓ {done}/{total} tasks");
    let sep = " · ";
    let prefix_w = display_width(&count_label) + display_width(sep);
    let max_active_w = usable.saturating_sub(prefix_w);

    let active_display = if max_active_w == 0 {
        String::new()
    } else {
        let cleaned = sanitize_single_line(&active);
        truncate_to_width(&cleaned, max_active_w)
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

pub(crate) fn render_melange_ribbon(f: &mut Frame, area: Rect, state: &AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pal = state.palette();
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
        let fill = usable.saturating_sub(display_width(title) + display_width(focus_tag));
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

/// Computes visual rows occupied by `line` when word-wrapped to `width`,
/// using Unicode display width (handles width-2 CJK/emoji, combining marks, tabs).
pub(crate) fn wrapped_line_rows(line: &Line<'_>, width: usize) -> usize {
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
        let w = display_width(chunk);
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
            // Break overlong word grapheme-by-grapheme so width-2 glyphs never split across rows.
            for g in chunk.graphemes(true) {
                let gw = display_width(g).min(width);
                if gw == 0 {
                    continue;
                }
                if col > 0 && col + gw > width {
                    rows += 1;
                    col = 0;
                }
                col += gw;
                if col >= width {
                    col = width;
                }
            }
        }
    }
    rows
}

pub(crate) fn render_conversation(f: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pal = state.palette();
    let pad_x: u16 = if area.width >= 20 {
        2
    } else if area.width >= 3 {
        1
    } else {
        0
    };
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
                Span::styled(
                    "▲ ",
                    Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "(",
                    Style::default()
                        .fg(pal.secondary)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "▪",
                    Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    " ▾ ",
                    Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "▪",
                    Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    ")",
                    Style::default()
                        .fg(pal.secondary)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "  MODESTY",
                    Style::default().fg(pal.muted).add_modifier(Modifier::BOLD),
                ),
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

        // Silky prismatic cyan → violet → magenta travelling shimmer across wordmark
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
    let row_counts: Vec<usize> = lines
        .iter()
        .map(|l| wrapped_line_rows(l, inner_width))
        .collect();
    let visual_rows: usize = row_counts.iter().sum();
    let max_scroll = visual_rows.saturating_sub(inner_height);
    state.max_scroll = max_scroll;
    if state.scroll > max_scroll {
        state.scroll = max_scroll;
    }
    let top_visual_row = max_scroll.saturating_sub(state.scroll);

    // Slice to the visible viewport before constructing Paragraph — eliminates the u16::MAX (65,535-row) ceiling
    // and keeps long conversation layout O(viewport).
    let mut prefix_rows = 0usize;
    let mut first_idx = 0usize;
    for (i, &rc) in row_counts.iter().enumerate() {
        if prefix_rows + rc > top_visual_row {
            first_idx = i;
            break;
        }
        prefix_rows += rc;
        first_idx = i + 1;
    }
    let sub_offset = top_visual_row.saturating_sub(prefix_rows);
    let needed_rows = sub_offset.saturating_add(inner_height).saturating_add(2);
    let mut accum = 0usize;
    let mut end_idx = first_idx;
    while end_idx < lines.len() && accum < needed_rows {
        accum += row_counts[end_idx];
        end_idx += 1;
    }
    let visible_lines: Vec<Line<'static>> = if first_idx < end_idx {
        lines[first_idx..end_idx].to_vec()
    } else {
        Vec::new()
    };

    let para = Paragraph::new(visible_lines)
        .wrap(Wrap { trim: false })
        .scroll((sub_offset.min(u16::MAX as usize) as u16, 0));
    f.render_widget(para, inner);
}

pub(crate) fn bar_meter(pct: u32, width: usize) -> String {
    let clamped = pct.min(100) as usize;
    let filled = (clamped * width + 50) / 100;
    let empty = width.saturating_sub(filled);
    format!("{}{}", "━".repeat(filled), "─".repeat(empty))
}

pub(crate) fn led_bar_line(pct: u32, width: usize, active: Color, off: Color) -> Line<'static> {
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

pub(crate) fn render_sidebar(f: &mut Frame, area: Rect, state: &AppState) {
    if area.width < 4 || area.height < 2 {
        return;
    }
    let pal = state.palette();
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
        Some(b)
            if b.reachable
                && b.telemetry
                && b.vram_used_mib.is_finite()
                && b.vram_total_mib.is_finite()
                && b.vram_total_mib > 0.0 =>
        {
            let ratio = (b.vram_used_mib / b.vram_total_mib) * 100.0;
            let pct = if ratio.is_finite() {
                ratio.round().clamp(0.0, 100.0) as u32
            } else {
                0
            };
            (
                pct,
                format!(
                    "{:.1}/{:.0}GiB",
                    b.vram_used_mib / 1024.0,
                    b.vram_total_mib / 1024.0
                ),
            )
        }
        Some(b) if b.reachable && b.telemetry => (0, "no GPU".to_string()),
        Some(b) if b.reachable => (0, "remote".to_string()),
        _ => (0, "offline".to_string()),
    };

    let kv_total = if state.kv_total > 0 {
        state.kv_total
    } else {
        state.basalt.as_ref().map(|b| b.ctx).unwrap_or(0)
    };
    let kv_pct = state
        .kv_used
        .saturating_mul(100)
        .saturating_add(kv_total / 2)
        .checked_div(kv_total)
        .unwrap_or(0)
        .min(100) as u32;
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
            if is_instrument {
                "TELEMETRY"
            } else {
                "telemetry"
            },
            if is_instrument {
                Style::default().fg(pal.dim).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC)
            },
        ))),
        ListItem::from(Line::from("")),
        ListItem::from(Line::from(vec![
            Span::styled(
                if is_instrument { "VRAM  " } else { "vram  " },
                Style::default().fg(pal.dim),
            ),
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
            Span::styled(
                if is_instrument { "KV    " } else { "kv    " },
                Style::default().fg(pal.dim),
            ),
            Span::styled(
                format!("{}% · {}", kv_pct, state.kv_used),
                Style::default().fg(pal.muted),
            ),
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
            Span::styled(
                if is_instrument { "FLOW  " } else { "flow  " },
                Style::default().fg(pal.dim),
            ),
            Span::styled(
                format!("{:.0} t/s", state.last_tok_s),
                Style::default().fg(pal.ok),
            ),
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
                let clean_act: String = sanitize_single_line(&sa.last_activity)
                    .chars()
                    .take(22)
                    .collect();
                items.push(ListItem::from(Line::from(Span::styled(
                    format!("    {clean_act}"),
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

pub(crate) fn render_reactive_hairline(f: &mut Frame, area: Rect, state: &AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pal = state.palette();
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

pub(crate) fn input_text_width(area_width: u16) -> u16 {
    let pad_x: u16 = if area_width >= 20 { 2 } else { 1 };
    let prompt_w: u16 = 2; // "› "
    area_width.saturating_sub(pad_x * 2 + prompt_w).max(1)
}

pub(crate) fn render_input(f: &mut Frame, area: Rect, state: &mut AppState) {
    if area.height == 0 || area.width < 4 {
        return;
    }
    let pal = state.palette();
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
        input_text_width(area.width),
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

    let byte_idx = state.input.floor_char_boundary(state.cursor_byte_idx());
    let layout = wrap_input_layout(&state.input, text_area.width, byte_idx);
    let total_rows = layout.lines.len() as u16;
    let visible_rows = text_area.height.max(1);
    let max_scroll = total_rows.saturating_sub(visible_rows);
    let mut scroll = state.input_scroll.min(max_scroll);
    if layout.cursor_row < scroll {
        scroll = layout.cursor_row;
    } else if layout.cursor_row >= scroll.saturating_add(visible_rows) {
        scroll = layout
            .cursor_row
            .saturating_sub(visible_rows.saturating_sub(1));
    }
    state.input_scroll = scroll.min(max_scroll);

    let display = if state.input.is_empty() {
        Paragraph::new(Span::styled(
            "ask anything…",
            Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
        ))
    } else {
        let styled_lines: Vec<Line<'static>> = layout
            .lines
            .into_iter()
            .skip(state.input_scroll as usize)
            .take(visible_rows as usize)
            .map(|line_text| {
                if state.pasted_chunks.is_empty() {
                    Line::from(Span::styled(line_text, Style::default().fg(pal.text)))
                } else {
                    style_input_line_with_badges(&line_text, &state.pasted_chunks, pal)
                }
            })
            .collect();
        Paragraph::new(styled_lines)
    };
    f.render_widget(display, text_area);

    // Subtle overflow indicator on the right edge of the last row when content extends past the viewport.
    let hidden_above = state.input_scroll;
    let hidden_below = total_rows.saturating_sub(state.input_scroll.saturating_add(visible_rows));
    if (hidden_above > 0 || hidden_below > 0) && area.width >= 16 {
        let badge = match (hidden_above > 0, hidden_below > 0) {
            (true, true) => format!(" ↑{hidden_above} ↓{hidden_below} "),
            (true, false) => format!(" ↑{hidden_above} "),
            (false, true) => format!(" +{hidden_below}↓ "),
            (false, false) => String::new(),
        };
        let bw = display_width(&badge) as u16;
        if bw > 0 && bw < area.width {
            let badge_rect = Rect::new(
                area.x.saturating_add(area.width.saturating_sub(bw)),
                area.y.saturating_add(area.height.saturating_sub(1)),
                bw,
                1,
            );
            f.render_widget(
                Paragraph::new(Span::styled(
                    badge,
                    Style::default().fg(pal.accent).bg(pal.code_bg),
                )),
                badge_rect,
            );
        }
    }

    if state.modal.is_none()
        && state.pending().is_none()
        && !(state.melange.open && state.melange.focused)
        && text_area.width > 0
        && text_area.height > 0
    {
        let vis_row = layout.cursor_row.saturating_sub(state.input_scroll);
        let cx = text_area
            .x
            .saturating_add(layout.cursor_col.min(text_area.width.saturating_sub(1)));
        let cy = text_area
            .y
            .saturating_add(vis_row.min(text_area.height.saturating_sub(1)));
        f.set_cursor_position((cx, cy));
    }
}

fn style_input_line_with_badges(
    line_text: &str,
    chunks: &[PastedChunk],
    pal: Palette,
) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut rest = line_text;
    while !rest.is_empty() {
        let next_match = chunks
            .iter()
            .filter_map(|c| rest.find(&c.placeholder).map(|pos| (pos, c.placeholder.len())))
            .min_by_key(|(pos, _)| *pos);
        match next_match {
            Some((pos, len)) => {
                if pos > 0 {
                    spans.push(Span::styled(
                        rest[..pos].to_string(),
                        Style::default().fg(pal.text),
                    ));
                }
                spans.push(Span::styled(
                    rest[pos..pos + len].to_string(),
                    Style::default()
                        .fg(pal.accent)
                        .bg(pal.code_bg)
                        .add_modifier(Modifier::BOLD),
                ));
                rest = &rest[pos + len..];
            }
            None => {
                spans.push(Span::styled(
                    rest.to_string(),
                    Style::default().fg(pal.text),
                ));
                break;
            }
        }
    }
    Line::from(spans)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WrappedInputLayout {
    pub(crate) lines: Vec<String>,
    pub(crate) cursor_row: u16,
    pub(crate) cursor_col: u16,
}

/// Single source of truth for composer word-wrapping AND cursor placement.
/// Both the rendered lines and `(cursor_row, cursor_col)` come from the exact
/// same break decisions, so the terminal cursor can never diverge from the text.
pub(crate) fn wrap_input_layout(
    input: &str,
    area_width: u16,
    cursor_byte: usize,
) -> WrappedInputLayout {
    let max_w = (area_width as usize).max(1);
    let target_byte = input.floor_char_boundary(cursor_byte.min(input.len()));

    let mut lines: Vec<String> = Vec::new();
    let mut cur_line = String::new();
    let mut cur_w: usize = 0;

    let mut cursor_pos: Option<(u16, u16)> = if target_byte == 0 {
        Some((0, 0))
    } else {
        None
    };

    let mut line_start: usize = 0;
    for raw_line in input.split('\n') {
        let mut idx = 0usize;
        let bytes = raw_line.as_bytes();
        while idx < raw_line.len() {
            // Segment into either a whitespace run or a non-whitespace word.
            let is_ws = raw_line[idx..].chars().next().is_some_and(char::is_whitespace);
            let mut seg_end = idx;
            for (rel, ch) in raw_line[idx..].char_indices() {
                if ch.is_whitespace() != is_ws {
                    break;
                }
                seg_end = idx + rel + ch.len_utf8();
            }
            let seg = &raw_line[idx..seg_end];
            let seg_abs_start = line_start + idx;

            if !is_ws {
                let word_w = display_width(seg);
                // Word-boundary wrap: move whole word onto next visual row if it fits
                // cleanly there (avoiding mid-word breaks when a shorter line precedes it).
                if cur_w > 0 && word_w <= max_w && cur_w + word_w > max_w {
                    lines.push(std::mem::take(&mut cur_line));
                    cur_w = 0;
                }
            }

            // Emit graphemes inside the segment, tracking exact cursor byte offset.
            for (g_rel, g) in seg.grapheme_indices(true) {
                let g_start = seg_abs_start + g_rel;
                let g_end = g_start + g.len();
                let gw = display_width(g).min(max_w);

                if cur_w > 0 && gw > 0 && cur_w + gw > max_w {
                    lines.push(std::mem::take(&mut cur_line));
                    cur_w = 0;
                }

                if cursor_pos.is_none() && target_byte == g_start {
                    cursor_pos = Some((lines.len() as u16, cur_w as u16));
                }

                cur_line.push_str(g);
                cur_w += gw;

                if cursor_pos.is_none() && target_byte > g_start && target_byte <= g_end {
                    if cur_w >= max_w {
                        // Cursor sits right after filling the row: next typed char starts next row.
                        cursor_pos = Some(((lines.len() + 1) as u16, 0));
                    } else {
                        cursor_pos = Some((lines.len() as u16, cur_w as u16));
                    }
                }
            }

            idx = seg_end;
        }

        let line_end_abs = line_start + raw_line.len();
        if cursor_pos.is_none() && target_byte == line_end_abs {
            if cur_w >= max_w {
                cursor_pos = Some(((lines.len() + 1) as u16, 0));
            } else {
                cursor_pos = Some((lines.len() as u16, cur_w as u16));
            }
        }

        // Push completed line (or empty line for blank newline).
        lines.push(std::mem::take(&mut cur_line));
        cur_w = 0;

        // Advance past '\n' if another line follows.
        let next_start = line_end_abs + 1;
        if next_start <= input.len() {
            if cursor_pos.is_none() && target_byte == next_start {
                cursor_pos = Some((lines.len() as u16, 0));
            }
            line_start = next_start;
        } else {
            let _ = bytes;
            line_start = line_end_abs;
        }
    }

    if lines.is_empty() {
        lines.push(String::new());
    }

    let (cursor_row, cursor_col) = cursor_pos.unwrap_or_else(|| {
        let last_row = lines.len().saturating_sub(1);
        let last_w = display_width(&lines[last_row]);
        if last_w >= max_w {
            ((last_row + 1) as u16, 0)
        } else {
            (last_row as u16, last_w as u16)
        }
    });

    // If cursor is on an empty virtual next row after an exact-width line, ensure that row exists
    // so viewport scrolling includes the cursor row cleanly.
    if (cursor_row as usize) >= lines.len() {
        lines.push(String::new());
    }

    WrappedInputLayout {
        lines,
        cursor_row,
        cursor_col,
    }
}

/// Computes visual `(row, col)` cursor position within a wrapped text area using Unicode display width.
/// Uses the same word-boundary wrapper as `render_input`.
#[cfg(test)]
pub(crate) fn compute_cursor_offset(before: &str, area_width: u16) -> (u16, u16) {
    let layout = wrap_input_layout(before, area_width, before.len());
    (layout.cursor_row, layout.cursor_col)
}

pub(crate) fn render_slash_hints(f: &mut Frame, conv_area: Rect, state: &AppState) {
    let pal = state.palette();
    let prefix = state.input.to_ascii_lowercase();
    let matches: Vec<(&str, &str)> = SLASH_COMMANDS
        .iter()
        .copied()
        .filter(|(c, _)| c.starts_with(&prefix))
        .take(7)
        .collect();
    if matches.is_empty() || conv_area.height < 5 || conv_area.width < 6 {
        return;
    }
    let h = (matches.len() as u16 + 2)
        .min(conv_area.height.saturating_sub(1))
        .min(conv_area.height);
    let w = 54u16.min(conv_area.width.saturating_sub(2)).max(1);
    let rect = Rect::new(
        conv_area.x.saturating_add(1),
        conv_area
            .y
            .saturating_add(conv_area.height.saturating_sub(h)),
        w,
        h,
    )
    .intersection(conv_area);
    if rect.width < 4 || rect.height < 3 {
        return;
    }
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

/// Computes a centered modal `Rect` strictly contained inside `area`, using `u32`
/// arithmetic to prevent `u16` multiplication overflow on ultra-wide terminals
/// (width >= 713) and strictly clamping `<= area.width` / `<= area.height` so
/// `ratatui::Clear` can NEVER panic out-of-bounds on tiny terminals.
pub(crate) fn centered_modal_rect(
    area: Rect,
    pct_w: u32,
    min_w: u16,
    max_w: u16,
    desired_h: u16,
    min_h: u16,
    max_h: u16,
) -> Option<Rect> {
    if area.width < 4 || area.height < 3 {
        return None;
    }
    let avail_w = area.width.saturating_sub(2).max(1);
    let target_w = ((area.width as u32).saturating_mul(pct_w) / 100).min(u16::MAX as u32) as u16;
    let lo_w = min_w.min(max_w);
    let w = target_w
        .clamp(lo_w, max_w)
        .min(avail_w)
        .min(area.width)
        .max(1);

    let avail_h = area.height.saturating_sub(2).max(1);
    let lo_h = min_h.min(max_h);
    let h = desired_h
        .clamp(lo_h, max_h)
        .min(avail_h)
        .min(area.height)
        .max(1);

    let x = area.x.saturating_add(area.width.saturating_sub(w) / 2);
    let y = area.y.saturating_add(area.height.saturating_sub(h) / 2);
    let rect = Rect::new(x, y, w, h).intersection(area);
    if rect.width == 0 || rect.height == 0 {
        return None;
    }
    Some(rect)
}

pub(crate) fn pct_of_dim(dim: u16, pct: u32) -> u16 {
    ((dim as u32).saturating_mul(pct) / 100).min(u16::MAX as u32) as u16
}

pub(crate) fn render_modal(f: &mut Frame, area: Rect, modal: &mut ActiveModal, state: &AppState) {
    let pal = state.palette();
    match modal {
        ActiveModal::ModelPicker { .. } | ActiveModal::SessionPicker { .. } => {
            render_picker_modal(f, area, modal, state);
        }
        ActiveModal::ScopePicker { scopes, selected } => {
            render_scope_modal(f, area, scopes, *selected, state);
        }
        ActiveModal::SentinelDrawer { cases, selected } => {
            render_sentinel_drawer(f, area, cases, *selected, pal);
        }
        ActiveModal::MorningDesk { snapshot, scroll } => {
            render_morning_desk_modal(f, area, snapshot, scroll, pal);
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
                pal,
            );
        }
        ActiveModal::Sites {
            snapshot,
            selected,
            logs_preview,
            logs_scroll,
        } => {
            render_sites_modal(
                f,
                area,
                snapshot,
                *selected,
                logs_preview.as_ref(),
                logs_scroll,
                pal,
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
                output_scroll,
                state.bg_confirm_kill.as_deref(),
                pal,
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
                detail.as_deref(),
                *tab,
                scroll,
                input_mode,
                input_buf,
                pal,
            );
        }
    }
}

pub(crate) fn render_picker_modal(
    f: &mut Frame,
    area: Rect,
    modal: &ActiveModal,
    state: &AppState,
) {
    let pal = state.palette();
    let (title, items): (&str, Vec<ListItem>) = match modal {
        ActiveModal::ModelPicker { models, selected } => {
            let max_visible = 15usize;
            let start = selected
                .saturating_sub(max_visible.saturating_sub(1))
                .min(models.len().saturating_sub(max_visible));
            let list = models
                .iter()
                .enumerate()
                .skip(start)
                .take(max_visible)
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
                        "New session".to_string()
                    } else {
                        sanitize_single_line(s.title.trim())
                    };
                    ListItem::from(Line::from(Span::styled(
                        format!(
                            "  {} · {} ({} msgs)",
                            short_id(&s.id),
                            title,
                            s.message_count
                        ),
                        style,
                    )))
                })
                .collect();
            (" Switch Session (↑/↓ Enter · Esc close) ", list)
        }
        _ => return,
    };

    let desired_h = (items.len().min(u16::MAX as usize - 2) as u16).saturating_add(2);
    let Some(rect) = centered_modal_rect(area, 60, 42, 72, desired_h, 4, 18) else {
        return;
    };
    f.render_widget(Clear, rect);

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.accent));
    f.render_widget(List::new(items).block(block), rect);
}

pub(crate) fn render_scope_modal(
    f: &mut Frame,
    area: Rect,
    scopes: &[ScopeDefinition],
    selected: usize,
    state: &AppState,
) {
    let pal = state.palette();
    let desired_h = (scopes.len().min(u16::MAX as usize - 10) as u16).saturating_add(10);
    let Some(rect) = centered_modal_rect(area, 72, 46, 84, desired_h, 11, 22) else {
        return;
    };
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

    let max_visible = (chunks[0].height as usize).max(1);
    let start = selected
        .saturating_sub(max_visible.saturating_sub(1))
        .min(scopes.len().saturating_sub(max_visible));
    let items: Vec<ListItem> = scopes
        .iter()
        .enumerate()
        .skip(start)
        .take(max_visible)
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

pub(crate) fn render_sentinel_drawer(
    f: &mut Frame,
    area: Rect,
    cases: &[SentinelCase],
    selected: usize,
    pal: Palette,
) {
    let Some(rect) = centered_modal_rect(area, 78, 48, 96, pct_of_dim(area.height, 78), 12, 28)
    else {
        return;
    };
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

        let max_visible = (body[0].height as usize).max(1);
        let start = selected
            .saturating_sub(max_visible.saturating_sub(1))
            .min(cases.len().saturating_sub(max_visible));
        let list_items: Vec<ListItem> = cases
            .iter()
            .enumerate()
            .skip(start)
            .take(max_visible)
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

pub(crate) fn format_staged_pack_gates(pack: &Value) -> String {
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

pub(crate) fn render_morning_desk_modal(
    f: &mut Frame,
    area: Rect,
    snapshot: &MorningDeskSnapshot,
    scroll: &mut usize,
    pal: Palette,
) {
    let Some(rect) = centered_modal_rect(area, 78, 48, 96, pct_of_dim(area.height, 80), 12, 30)
    else {
        return;
    };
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
        Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
    )));
    if let Some(latest) = snapshot.dream_entries.first() {
        for l in sanitize_terminal_text(latest).lines().take(4) {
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
        let pack_name = sanitize_single_line(
            pack.get("pack")
                .or_else(|| pack.get("pack_name"))
                .or_else(|| pack.get("candidate_pack"))
                .and_then(|v| v.as_str())
                .unwrap_or("staged candidate"),
        );
        let gate_summary = sanitize_single_line(&format_staged_pack_gates(pack));
        lines.push(Line::from(vec![
            Span::styled("   Staged Pack: ", Style::default().fg(pal.dim)),
            Span::styled(
                pack_name,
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
            format!(
                "({} pending / {} total)",
                pending_proposals.len(),
                snapshot.proposals.len()
            ),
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
                Span::styled(
                    format!("   • [{}] ", sanitize_single_line(&p.layer)),
                    Style::default().fg(pal.tir),
                ),
                Span::styled(
                    sanitize_single_line(&p.title),
                    Style::default().fg(pal.text),
                ),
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
        let preview: String = sanitize_single_line(&item.prompt_preview)
            .chars()
            .take(58)
            .collect();
        lines.push(Line::from(vec![
            Span::styled(
                format!("   {mark} [{}] ", sanitize_single_line(&item.domain)),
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
                    format!("   {}", sanitize_single_line(reason)),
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

    let inner_w = (inner.width as usize).max(1);
    let total_rows: usize = lines.iter().map(|l| wrapped_line_rows(l, inner_w)).sum();
    let max_scroll = total_rows.saturating_sub(inner.height as usize);
    *scroll = (*scroll).min(max_scroll);
    let scroll_y = (*scroll).min(u16::MAX as usize) as u16;
    let para = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((scroll_y, 0));
    f.render_widget(para, inner);
}

pub(crate) fn render_approval_modal(
    f: &mut Frame,
    area: Rect,
    p: &PendingApproval,
    queue_len: usize,
    armed: bool,
    auto_confirm: bool,
    pal: Palette,
) {
    let Some(rect) = centered_modal_rect(area, 66, 44, 84, 12, 6, 14) else {
        return;
    };
    f.render_widget(Clear, rect);

    let title = if queue_len > 1 {
        format!(" ⚠ Approval Required (1 of {queue_len} queued) ")
    } else {
        " ⚠ Approval Required ".to_string()
    };
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.warn));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let risk_str = format!("{:?}", p.risk);
    let action_line = if !armed {
        Line::from(Span::styled(
            "Reviewing action… (keys arming)",
            Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
        ))
    } else if auto_confirm {
        Line::from(vec![
            Span::styled(
                "Confirm YOLO? Press [a] again for Approve + Auto-Exec",
                Style::default().fg(pal.warn).add_modifier(Modifier::BOLD),
            ),
            Span::raw("   "),
            Span::styled("[y] Once", Style::default().fg(pal.ok)),
            Span::raw("   "),
            Span::styled("[n/Esc] Deny", Style::default().fg(pal.err)),
        ])
    } else {
        Line::from(vec![
            Span::styled(
                "[y] Approve",
                Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
            ),
            Span::raw("   "),
            Span::styled(
                "[a×2] Approve + Auto",
                Style::default().fg(pal.warn).add_modifier(Modifier::BOLD),
            ),
            Span::raw("   "),
            Span::styled(
                "[n/Esc] Deny",
                Style::default().fg(pal.err).add_modifier(Modifier::BOLD),
            ),
        ])
    };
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
        Line::from(Span::styled(
            sanitize_terminal_text(&p.summary),
            Style::default().fg(pal.text),
        )),
        Line::from(""),
        action_line,
    ];
    let para = Paragraph::new(lines).wrap(Wrap { trim: false });
    f.render_widget(para, inner);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_ask_user_modal(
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
    let desired_h = (options.len().min(u16::MAX as usize - 10) as u16).saturating_add(10);
    let Some(rect) = centered_modal_rect(area, 72, 46, 86, desired_h, 10, 24) else {
        return;
    };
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
            if is_checked {
                "[✓]"
            } else {
                "[ ]"
            }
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
    let mut custom_spans = vec![Span::styled(
        format!(" {custom_pointer}Custom: "),
        Style::default()
            .fg(if on_custom { pal.accent } else { pal.dim })
            .add_modifier(if on_custom {
                Modifier::BOLD
            } else {
                Modifier::empty()
            }),
    )];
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_bg_tasks_modal(
    f: &mut Frame,
    area: Rect,
    tasks: &[BackgroundTaskInfo],
    selected: usize,
    output_preview: Option<&BackgroundTaskOutput>,
    output_scroll: &mut usize,
    confirm_kill_id: Option<&str>,
    pal: Palette,
) {
    let Some(rect) = centered_modal_rect(area, 80, 48, 98, pct_of_dim(area.height, 80), 12, 30)
    else {
        return;
    };
    f.render_widget(Clear, rect);

    let running_count = tasks.iter().filter(|t| t.running).count();
    let title = if let Some(cid) = confirm_kill_id {
        format!(
            " Background Tasks · Press x/K again to KILL {} (any other key cancels) ",
            short_id(cid)
        )
    } else {
        format!(
            " Background Tasks · {} running / {} total (j/k/↑/↓ select · Enter tail · x/K kill · r refresh · Esc close) ",
            running_count,
            tasks.len()
        )
    };
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if running_count > 0 {
            pal.accent
        } else {
            pal.muted
        }));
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

    let max_visible = (chunks[0].height as usize).max(1);
    let start = selected
        .saturating_sub(max_visible.saturating_sub(1))
        .min(tasks.len().saturating_sub(max_visible));
    let list_items: Vec<ListItem> = tasks
        .iter()
        .enumerate()
        .skip(start)
        .take(max_visible)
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
            let pid_str = t.pid.map(|p| format!(" pid:{p}")).unwrap_or_default();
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
            Span::styled(
                " Output ",
                Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(short_id(&out.id), Style::default().fg(pal.text)),
            Span::styled(
                format!(
                    " [{} · {:.1}s]  (PgUp/PgDn scroll · x/K kill)",
                    out.status, out.elapsed_s
                ),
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
        let out_w = (chunks[2].width as usize).max(1);
        let total_rows: usize = lines.iter().map(|l| wrapped_line_rows(l, out_w)).sum();
        let max_scroll = total_rows.saturating_sub(chunks[2].height as usize);
        *output_scroll = (*output_scroll).min(max_scroll);
        let scroll_y = (*output_scroll).min(u16::MAX as usize) as u16;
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
                Span::styled(
                    sanitize_single_line(&t.command),
                    Style::default().fg(pal.text),
                ),
            ]),
            Line::from(vec![
                Span::styled(" CWD:     ", Style::default().fg(pal.dim)),
                Span::styled(sanitize_single_line(&t.cwd), Style::default().fg(pal.muted)),
            ]),
            Line::from(vec![
                Span::styled(" Log:     ", Style::default().fg(pal.dim)),
                Span::styled(
                    sanitize_single_line(&t.log_path),
                    Style::default().fg(pal.muted),
                ),
            ]),
            Line::from(""),
            Line::from(Span::styled(
                " Press Enter to view tail output · x/K to kill · r to refresh · Esc to close",
                Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
            )),
        ];
        f.render_widget(Paragraph::new(detail).wrap(Wrap { trim: false }), chunks[2]);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_subagents_modal(
    f: &mut Frame,
    area: Rect,
    items: &[SubagentInfo],
    selected: usize,
    scope_all: bool,
    detail: Option<&SubagentDetail>,
    tab: u8,
    scroll: &mut usize,
    input_mode: &SubagentModalInput,
    input_buf: &str,
    pal: Palette,
) {
    let Some(modal_area) =
        centered_modal_rect(area, 92, 68, 128, pct_of_dim(area.height, 86), 18, 42)
    else {
        return;
    };

    f.render_widget(Clear, modal_area);

    let active_n = items
        .iter()
        .filter(|s| s.status == "running" || s.status == "paused")
        .count();
    let scope_label = if scope_all {
        "All Sessions"
    } else {
        "This Session"
    };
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
    let cols =
        Layout::horizontal([Constraint::Percentage(34), Constraint::Percentage(66)]).split(rows[0]);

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
        let max_visible = ((list_inner.height as usize) / 2).max(1);
        let start = selected
            .saturating_sub(max_visible.saturating_sub(1))
            .min(items.len().saturating_sub(max_visible));
        let list_items: Vec<ListItem> = items
            .iter()
            .enumerate()
            .skip(start)
            .take(max_visible)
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
                let act: String = sanitize_single_line(&s.last_activity)
                    .chars()
                    .take(28)
                    .collect();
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
                    sanitize_terminal_text(&sel.summary)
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
                        for l in sanitize_terminal_text(&msg.content).lines().take(24) {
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
        let view_h = right_rows[2].height.saturating_sub(1) as usize;
        let view_w = (right_rows[2].width as usize).max(1);
        let total_rows: usize = body.iter().map(|l| wrapped_line_rows(l, view_w)).sum();
        let max_scroll = total_rows.saturating_sub(view_h);
        *scroll = (*scroll).min(max_scroll);
        f.render_widget(
            Paragraph::new(body)
                .block(content_block)
                .wrap(Wrap { trim: false })
                .scroll(((*scroll).min(u16::MAX as usize) as u16, 0)),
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
                Span::styled(
                    " s/Enter",
                    Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
                ),
                Span::styled(" steer/follow-up  ", Style::default().fg(pal.dim)),
                Span::styled(
                    "i",
                    Style::default().fg(pal.warn).add_modifier(Modifier::BOLD),
                ),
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


pub(crate) fn render_sites_modal(
    f: &mut Frame,
    area: Rect,
    snapshot: &modesty_core::SitesSnapshot,
    selected: usize,
    logs_preview: Option<&modesty_core::SiteLogsResult>,
    logs_scroll: &mut usize,
    pal: Palette,
) {
    let Some(rect) = centered_modal_rect(area, 86, 52, 110, pct_of_dim(area.height, 82), 14, 34)
    else {
        return;
    };
    f.render_widget(Clear, rect);

    let live_count = snapshot.sites.iter().filter(|s| s.serving).count();
    let host_label = snapshot
        .tailscale
        .dns_name
        .as_deref()
        .unwrap_or("tailscale offline");
    let title = format!(
        " Tailscale Sites · {} · {} live / {} total (j/k select · s start/stop · R restart · Enter logs/URL · r refresh · Esc close) ",
        host_label,
        live_count,
        snapshot.sites.len()
    );
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if snapshot.tailscale.online {
            pal.accent
        } else {
            pal.muted
        }));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    if snapshot.sites.is_empty() {
        let empty = vec![
            Line::from(""),
            Line::from(Span::styled(
                "  No Tailscale-hosted sites discovered or configured yet.",
                Style::default().fg(pal.text),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "  Ask Modesty to build & host a site on Tailscale, or run:",
                Style::default().fg(pal.muted),
            )),
            Line::from(Span::styled(
                "    modesty sites create my-site --dir ./dist",
                Style::default().fg(pal.accent),
            )),
        ];
        f.render_widget(Paragraph::new(empty).wrap(Wrap { trim: false }), inner);
        return;
    }

    let chunks = Layout::default()
        .direction(ratatui::layout::Direction::Vertical)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .split(inner);

    let rows: Vec<Line> = snapshot
        .sites
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let is_sel = i == selected;
            let dot = if s.serving { "●" } else { "○" };
            let exp = match s.exposure {
                modesty_core::SiteExposure::Funnel => "FUNNEL",
                modesty_core::SiteExposure::Tailnet => "tailnet",
            };
            let src = match s.source {
                modesty_core::SiteSource::Managed => "managed",
                modesty_core::SiteSource::Pinned => "pinned",
                modesty_core::SiteSource::Discovered => "discovered",
            };
            let proc_tag = s
                .process
                .as_ref()
                .map(|p| format!(" [proc:{:?}]", p.state))
                .unwrap_or_default();
            let prefix = if is_sel { "▸ " } else { "  " };
            let style = if is_sel {
                Style::default()
                    .fg(pal.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(pal.text)
            };
            Line::from(vec![
                Span::styled(format!("{prefix}{dot} "), style),
                Span::styled(format!("{:<18} ", s.name), style),
                Span::styled(
                    format!("[{src} · {} · {exp}]{proc_tag} ", s.kind.as_str()),
                    Style::default().fg(pal.muted),
                ),
                Span::styled(s.url.clone(), Style::default().fg(pal.accent)),
            ])
        })
        .collect();
    f.render_widget(Paragraph::new(rows), chunks[0]);

    let detail_block = Block::default()
        .title(" Site Details / Logs ")
        .borders(Borders::TOP)
        .border_style(Style::default().fg(pal.muted));
    let detail_inner = detail_block.inner(chunks[1]);
    f.render_widget(detail_block, chunks[1]);

    if let Some(logs) = logs_preview {
        let mut lines: Vec<Line> = vec![Line::from(Span::styled(
            format!("Logs for {} ({} lines · PgUp/PgDn scroll):", logs.id, logs.total_lines),
            Style::default().fg(pal.accent),
        ))];
        for l in logs.lines.iter().skip(*logs_scroll) {
            lines.push(Line::from(Span::styled(l.clone(), Style::default().fg(pal.text))));
        }
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), detail_inner);
    } else if let Some(s) = snapshot.sites.get(selected) {
        let mut info = vec![
            Line::from(vec![
                Span::styled("URL:     ", Style::default().fg(pal.muted)),
                Span::styled(s.url.clone(), Style::default().fg(pal.accent)),
            ]),
            Line::from(vec![
                Span::styled("Slug:    ", Style::default().fg(pal.muted)),
                Span::styled(s.id.clone(), Style::default().fg(pal.text)),
            ]),
        ];
        if !s.description.is_empty() {
            info.push(Line::from(vec![
                Span::styled("Note:    ", Style::default().fg(pal.muted)),
                Span::styled(s.description.clone(), Style::default().fg(pal.text)),
            ]));
        }
        if let Some(ref d) = s.source_dir {
            info.push(Line::from(vec![
                Span::styled("Dir:     ", Style::default().fg(pal.muted)),
                Span::styled(d.clone(), Style::default().fg(pal.text)),
            ]));
        }
        if let Some(ref u) = s.upstream_url {
            info.push(Line::from(vec![
                Span::styled("Proxy:   ", Style::default().fg(pal.muted)),
                Span::styled(u.clone(), Style::default().fg(pal.text)),
            ]));
        }
        if let Some(ref c) = s.command {
            info.push(Line::from(vec![
                Span::styled("Command: ", Style::default().fg(pal.muted)),
                Span::styled(c.clone(), Style::default().fg(pal.text)),
            ]));
        }
        f.render_widget(Paragraph::new(info).wrap(Wrap { trim: false }), detail_inner);
    }
}
