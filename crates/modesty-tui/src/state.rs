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
    BackgroundTaskInfo, BackgroundTaskOutput, SiteLogsResult, SitesSnapshot, BasaltStatus, ModelInfo, ModestyConfig,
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
// State & Modals
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    User,
    Assistant,
    System,
}

pub(crate) struct EffectEntry {
    pub(crate) tool: String,
    pub(crate) status: String,
    pub(crate) ok: bool,
    pub(crate) output: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SubagentChip {
    pub(crate) id: String,
    pub(crate) role: String,
    pub(crate) persona: String,
    pub(crate) prompt_preview: String,
    pub(crate) running: bool,
    pub(crate) status: String,
    pub(crate) step: usize,
    pub(crate) max_steps: usize,
    pub(crate) tool_calls: usize,
    pub(crate) activity: String,
    pub(crate) elapsed_ms: u64,
    pub(crate) tir_hops: usize,
    pub(crate) summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LatestCheckpoint {
    pub(crate) session_id: String,
    pub(crate) turn_id: String,
    pub(crate) tree_hash: String,
    pub(crate) label: String,
}

pub(crate) const MAX_MESSAGES: usize = 500;
pub(crate) const MAX_THINKING_BYTES: usize = 64 * 1024;
pub(crate) const MAX_EFFECTS_PER_MSG: usize = 64;
pub(crate) const MAX_TIR_PER_MSG: usize = 128;
pub(crate) const APPROVAL_ARM_DELAY: Duration = Duration::from_millis(350);

#[derive(Default)]
pub(crate) struct Message {
    pub(crate) role: Option<Role>,
    pub(crate) text: String,
    /// Cached `text.chars().count()` to avoid O(T^2) recounting per delta/frame.
    pub(crate) char_count: usize,
    pub(crate) thinking: Option<String>,
    pub(crate) tir: Vec<String>,
    pub(crate) subagents: Vec<SubagentChip>,
    pub(crate) effects: Vec<EffectEntry>,
    pub(crate) footer: Option<String>,
    pub(crate) created_at: Option<Instant>,
    pub(crate) revealed_chars: usize,
    pub(crate) revealed_pos: f32,
    pub(crate) reveal_vel: f32,
    pub(crate) last_delta_at: Option<Instant>,
}

impl Message {
    pub(crate) fn append_text(&mut self, chunk: &str) {
        self.text.push_str(chunk);
        self.char_count += chunk.chars().count();
    }

    pub(crate) fn total_chars(&self) -> usize {
        if self.char_count == 0 && !self.text.is_empty() {
            self.text.chars().count()
        } else {
            self.char_count
        }
    }

    pub(crate) fn push_tir(&mut self, line: String) {
        self.tir.push(line);
        if self.tir.len() > MAX_TIR_PER_MSG {
            let excess = self.tir.len() - MAX_TIR_PER_MSG;
            self.tir.drain(0..excess);
        }
    }

    pub(crate) fn push_tir_batch_hop(
        &mut self,
        batch_id: &str,
        tool: &str,
        latency_ms: f64,
        ok: bool,
        execution_mode: Option<&str>,
        batch_wall_ms: Option<f64>,
    ) -> String {
        let prefix = format!("⚡ batch[{batch_id}] (");
        let mark = if ok { "✓" } else { "⚠" };
        let clean_tool = sanitize_single_line(tool);
        let mode_suffix = match execution_mode {
            Some("parallel") => "/par",
            Some("serialized") => "/ser",
            _ => "",
        };
        let entry = format!("{mark}{clean_tool}{mode_suffix} {latency_ms:.1}ms");
        if let Some(existing) = self.tir.iter_mut().rev().find(|l| l.starts_with(&prefix)) {
            if let Some(body) = existing.strip_prefix(&prefix) {
                let inner = body.trim_end_matches(')');
                let (count, items_part) = if let Some((head, rest)) = inner.split_once(": ") {
                    let prev_n = head
                        .split_whitespace()
                        .next()
                        .and_then(|n| n.parse::<usize>().ok())
                        .unwrap_or(1);
                    let prev_items = rest.split(" | wall ").next().unwrap_or(rest);
                    (prev_n + 1, format!("{prev_items}, {entry}"))
                } else {
                    (2, format!("{inner}, {entry}"))
                };
                let wall_suffix = batch_wall_ms
                    .map(|w| format!(" | wall {w:.1}ms"))
                    .unwrap_or_default();
                let updated = format!("{prefix}{count} calls: {items_part}{wall_suffix})");
                *existing = updated.clone();
                return updated;
            }
        }
        let wall_suffix = batch_wall_ms
            .map(|w| format!(" | wall {w:.1}ms"))
            .unwrap_or_default();
        let line = format!("{prefix}1 call: {entry}{wall_suffix})");
        self.push_tir(line.clone());
        line
    }

    pub(crate) fn push_effect(&mut self, entry: EffectEntry) {
        self.effects.push(entry);
        if self.effects.len() > MAX_EFFECTS_PER_MSG {
            let excess = self.effects.len() - MAX_EFFECTS_PER_MSG;
            self.effects.drain(0..excess);
        }
    }

    pub(crate) fn append_thinking(&mut self, chunk: &str) {
        let t = self.thinking.get_or_insert_with(String::new);
        if t.len() < MAX_THINKING_BYTES {
            let remaining = MAX_THINKING_BYTES - t.len();
            if chunk.len() <= remaining {
                t.push_str(chunk);
            } else {
                let end = chunk.floor_char_boundary(remaining);
                t.push_str(&chunk[..end]);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct GhostLaneState {
    pub(crate) lane: usize,
    pub(crate) short_label: String,
    pub(crate) status: String,
    pub(crate) verified_pass: bool,
    pub(crate) tir_hops: usize,
    pub(crate) tir_errors: usize,
    pub(crate) decode_tok_s: f64,
    pub(crate) elapsed_ms: u64,
    pub(crate) reason: String,
}

#[derive(Debug, Clone)]
pub(crate) struct GhostRaceState {
    pub(crate) active: bool,
    pub(crate) prompt_preview: String,
    pub(crate) lanes: Vec<GhostLaneState>,
    pub(crate) winner_lane: Option<usize>,
    pub(crate) elapsed_ms: Option<u64>,
}

impl GhostRaceState {
    pub(crate) fn new_running(prompt: &str) -> Self {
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

    pub(crate) fn lane_short_name(lane: usize, label: &str) -> String {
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

    pub(crate) fn ensure_lane_mut(&mut self, lane: usize, label: &str) -> &mut GhostLaneState {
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
pub(crate) enum MelangePromptMode {
    TryDifferently,
    Note,
}

#[derive(Debug, Clone)]
pub(crate) struct MelangeState {
    pub(crate) open: bool,
    pub(crate) focused: bool,
    pub(crate) online: bool,
    pub(crate) offline_reason: String,
    pub(crate) store_id: Option<String>,
    pub(crate) raw_branch: String,
    pub(crate) branch_label: String,
    pub(crate) step: usize,
    pub(crate) total_steps: usize,
    pub(crate) fork_step: Option<usize>,
    pub(crate) playing: bool,
    pub(crate) seal_checked: Option<bool>,
    pub(crate) fidelity_label: String,
    pub(crate) note_steps: Vec<usize>,
    pub(crate) prompt_mode: Option<MelangePromptMode>,
    pub(crate) prompt_input: String,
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
    pub(crate) fn render_scrubber(&self, width: usize) -> String {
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
            } else if i < cur_pos {
                // Show elapsed progress up to cur_pos even when forked; distinguish pre-fork with `═`.
                if fork_pos.is_some_and(|fp| i < fp) {
                    out.push('═');
                } else {
                    out.push('━');
                }
            } else {
                out.push('─');
            }
        }
        out
    }
}

pub(crate) enum ActiveModal {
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
    Sites {
        snapshot: SitesSnapshot,
        selected: usize,
        logs_preview: Option<SiteLogsResult>,
        logs_scroll: usize,
    },
    Subagents {
        items: Vec<SubagentInfo>,
        selected: usize,
        scope_all: bool,
        detail: Option<Box<SubagentDetail>>,
        tab: u8, // 0 = Live Trace, 1 = Summary, 2 = Transcript
        scroll: usize,
        input_mode: SubagentModalInput,
        input_buf: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SubagentModalInput {
    None,
    Steer { interrupt: bool },
    SpawnRole,
    SpawnPrompt { role: String },
}

pub(crate) struct PastedChunk {
    pub(crate) placeholder: String,
    pub(crate) content: String,
}

/// Thresholds above which bracketed paste in the chat composer is condensed into
/// an atomic `[Pasted #N: X lines]` placeholder (keeping the full content for send).
pub(crate) const PASTE_CONDENSE_MIN_LINES: usize = 3;
pub(crate) const PASTE_CONDENSE_MIN_CHARS: usize = 240;

pub(crate) struct AppState {
    pub(crate) messages: Vec<Message>,
    pub(crate) input: String,
    /// Grapheme-cluster index (not byte index) of the cursor inside `input`.
    pub(crate) cursor: usize,
    /// Condensed multi-line/large paste payloads referenced by placeholder tokens in `input`.
    pub(crate) pasted_chunks: Vec<PastedChunk>,
    pub(crate) next_paste_id: u32,
    /// Vertical scroll offset (in wrapped visual rows) of the composer viewport.
    pub(crate) input_scroll: u16,
    pub(crate) history: Vec<String>,
    pub(crate) history_idx: Option<usize>,
    pub(crate) scroll: usize,
    pub(crate) max_scroll: usize,
    pub(crate) thinking_visible: bool,
    pub(crate) sidebar_visible: bool,
    pub(crate) motion_enabled: bool,
    pub(crate) smooth_reveal: bool,
    pub(crate) no_color: bool,
    pub(crate) theme: TuiTheme,
    pub(crate) active_model: String,
    pub(crate) thinking_level: ThinkingLevel,
    pub(crate) active_scope: Option<ScopeDefinition>,
    pub(crate) audit_report: Option<AuditVerifyReport>,
    pub(crate) open_sentinels: Vec<SentinelCase>,
    pub(crate) speculate_mode: bool,
    pub(crate) ghost_race: Option<GhostRaceState>,
    pub(crate) melange: MelangeState,
    pub(crate) active_todos: Vec<TodoItem>,
    pub(crate) session_subagents: Vec<SubagentInfo>,
    pub(crate) latest_checkpoint: Option<LatestCheckpoint>,
    pub(crate) pending_queue: VecDeque<PendingApproval>,
    pub(crate) pending_opened_at: Option<Instant>,
    pub(crate) pending_auto_confirm: bool,
    pub(crate) bg_confirm_kill: Option<String>,
    pub(crate) modal: Option<ActiveModal>,
    pub(crate) basalt: Option<BasaltStatus>,
    pub(crate) tir_hops: Vec<String>,
    pub(crate) rollbacks: u32,
    pub(crate) folds: u32,
    pub(crate) kv_used: u64,
    pub(crate) kv_total: u64,
    pub(crate) last_tok_s: f64,
    pub(crate) session_id: Option<String>,
    pub(crate) auto_approve: bool,
    /// True only while an active chat / speculate / approval-continuation turn is running.
    pub(crate) turn_active: bool,
    /// Transient status line (may be set by subagents or Melange without poisoning `is_streaming()`).
    pub(crate) live_status: Option<String>,
    pub(crate) live_status_expires: Option<Instant>,
    pub(crate) turn_started: Option<Instant>,
    pub(crate) spinner_tick: usize,
    pub(crate) frame_tick: u64,
    pub(crate) started_at: Instant,
    pub(crate) last_frame_at: Instant,
    pub(crate) last_key_at: Option<Instant>,
    pub(crate) last_key_col: usize,
    pub(crate) send_pulse_at: Option<Instant>,
    pub(crate) done_flash_at: Option<Instant>,
    pub(crate) active_turn: Option<JoinHandle<()>>,
    pub(crate) should_quit: bool,
}

impl Default for AppState {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            messages: Vec::new(),
            input: String::new(),
            cursor: 0,
            pasted_chunks: Vec::new(),
            next_paste_id: 1,
            input_scroll: 0,
            history: Vec::new(),
            history_idx: None,
            scroll: 0,
            max_scroll: 0,
            thinking_visible: false,
            sidebar_visible: false,
            motion_enabled: true,
            smooth_reveal: false,
            no_color: false,
            theme: TuiTheme::Brand,
            active_model: "qwen4-35b-a3b".to_string(),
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
            pending_queue: VecDeque::new(),
            pending_opened_at: None,
            pending_auto_confirm: false,
            bg_confirm_kill: None,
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
            turn_active: false,
            live_status: None,
            live_status_expires: None,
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
    pub(crate) fn palette(&self) -> Palette {
        if self.no_color {
            Palette::monochrome()
        } else {
            self.theme.palette()
        }
    }

    pub(crate) fn is_streaming(&self) -> bool {
        self.turn_active || self.active_turn.as_ref().is_some_and(|h| !h.is_finished())
    }

    pub(crate) fn set_toast_status(&mut self, msg: impl Into<String>, ttl: Duration) {
        self.live_status = Some(sanitize_single_line(&msg.into()));
        self.live_status_expires = Some(Instant::now() + ttl);
    }

    pub(crate) fn clear_expired_toast(&mut self) {
        if !self.is_streaming() {
            if let Some(exp) = self.live_status_expires {
                if Instant::now() >= exp {
                    self.live_status = None;
                    self.live_status_expires = None;
                }
            }
        }
    }

    pub(crate) fn pending(&self) -> Option<&PendingApproval> {
        self.pending_queue.front()
    }

    pub(crate) fn enqueue_pending(&mut self, approval: PendingApproval) {
        if self.pending_queue.is_empty() {
            self.pending_opened_at = Some(Instant::now());
            self.pending_auto_confirm = false;
        }
        self.pending_queue.push_back(approval);
    }

    pub(crate) fn pop_pending(&mut self) -> Option<PendingApproval> {
        let front = self.pending_queue.pop_front();
        self.pending_auto_confirm = false;
        if self.pending_queue.is_empty() {
            self.pending_opened_at = None;
        } else {
            self.pending_opened_at = Some(Instant::now());
        }
        front
    }

    pub(crate) fn is_approval_armed(&self) -> bool {
        self.pending_opened_at
            .is_none_or(|opened| opened.elapsed() >= APPROVAL_ARM_DELAY)
    }

    pub(crate) fn anim_secs(&self) -> f32 {
        self.started_at.elapsed().as_secs_f32()
    }

    pub(crate) fn note_keystroke(&mut self) {
        let byte_idx = self.input.floor_char_boundary(self.cursor_byte_idx());
        let col = self.input[..byte_idx]
            .rsplit('\n')
            .next()
            .map(display_width)
            .unwrap_or(0);
        self.last_key_at = Some(Instant::now());
        self.last_key_col = col;
    }

    pub(crate) fn needs_fast_tick(&self) -> bool {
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
                if last.revealed_chars < last.total_chars() {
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

    pub(crate) fn advance_animation(&mut self) {
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_frame_at)
            .as_secs_f32()
            .clamp(0.014, 0.05);
        self.last_frame_at = now;
        self.frame_tick = self.frame_tick.wrapping_add(1);
        if self.frame_tick.is_multiple_of(4) {
            self.spinner_tick = (self.spinner_tick + 1) % SPINNER_FRAMES.len();
        }
        if let Some(last) = self.messages.last_mut() {
            if last.role == Some(Role::Assistant) {
                let total = last.total_chars();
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
                        last.revealed_pos =
                            (last.revealed_pos + last.reveal_vel * dt).min(total as f32);
                        let next_chars = (last.revealed_pos.floor() as usize)
                            .max(last.revealed_chars + 1)
                            .min(total);
                        last.revealed_chars = next_chars;
                        last.revealed_pos = last.revealed_pos.max(next_chars as f32);
                        last.last_delta_at = Some(now);
                    }
                } else {
                    last.reveal_vel *= (-dt / 0.045).exp();
                    if last.reveal_vel < 0.01 {
                        last.reveal_vel = 0.0;
                    }
                }
            }
        }
    }

    pub(crate) fn grapheme_len(&self) -> usize {
        self.input.graphemes(true).count()
    }

    pub(crate) fn cursor_byte_idx(&self) -> usize {
        self.input
            .grapheme_indices(true)
            .nth(self.cursor)
            .map(|(i, _)| i)
            .unwrap_or(self.input.len())
    }

    pub(crate) fn insert_char(&mut self, ch: char) {
        let idx = self.cursor_byte_idx();
        self.input.insert(idx, ch);
        let new_byte_end = idx + ch.len_utf8();
        self.cursor = self.input[..new_byte_end].graphemes(true).count();
        self.history_idx = None;
        self.note_keystroke();
    }

    pub(crate) fn insert_str(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        let idx = self.cursor_byte_idx();
        self.input.insert_str(idx, s);
        let new_byte_end = idx + s.len();
        self.cursor = self.input[..new_byte_end].graphemes(true).count();
        self.history_idx = None;
        self.note_keystroke();
    }

    pub(crate) fn insert_pasted(&mut self, clean: &str) {
        if clean.is_empty() {
            return;
        }
        let line_count = clean.split('\n').count();
        let char_count = clean.chars().count();
        if line_count >= PASTE_CONDENSE_MIN_LINES || char_count >= PASTE_CONDENSE_MIN_CHARS {
            let id = self.next_paste_id;
            self.next_paste_id = self.next_paste_id.saturating_add(1);
            let placeholder = if line_count > 1 {
                format!("[Pasted #{id}: {line_count} lines]")
            } else {
                format!("[Pasted #{id}: {char_count} chars]")
            };
            self.pasted_chunks.push(PastedChunk {
                placeholder: placeholder.clone(),
                content: clean.to_string(),
            });
            self.insert_str(&placeholder);
        } else {
            self.insert_str(clean);
        }
    }

    /// Expands any `[Pasted #N: ...]` placeholders in `self.input` into their full payloads.
    pub(crate) fn expand_input(&self) -> String {
        if self.pasted_chunks.is_empty() {
            return self.input.clone();
        }
        let mut out = self.input.clone();
        for chunk in &self.pasted_chunks {
            if let Some(pos) = out.find(&chunk.placeholder) {
                out.replace_range(pos..pos + chunk.placeholder.len(), &chunk.content);
            }
        }
        out
    }

    /// Drop any stored paste payloads whose placeholders are no longer present in `self.input`.
    pub(crate) fn prune_orphan_pastes(&mut self) {
        if !self.pasted_chunks.is_empty() {
            self.pasted_chunks
                .retain(|c| self.input.contains(&c.placeholder));
        }
    }

    pub(crate) fn backspace(&mut self) {
        let len = self.grapheme_len();
        if self.cursor > len {
            self.cursor = len;
        }
        if self.cursor == 0 {
            return;
        }
        let end = self.cursor_byte_idx();
        // If cursor sits immediately after a paste placeholder, delete the entire token atomically.
        if let Some(idx) = self.pasted_chunks.iter().position(|c| {
            end >= c.placeholder.len()
                && self.input.is_char_boundary(end - c.placeholder.len())
                && self.input[end - c.placeholder.len()..end] == c.placeholder
        }) {
            let token_len = self.pasted_chunks[idx].placeholder.len();
            let start = end - token_len;
            self.input.replace_range(start..end, "");
            self.cursor = self.input[..start].graphemes(true).count();
            self.pasted_chunks.remove(idx);
            self.history_idx = None;
            self.note_keystroke();
            return;
        }
        self.cursor -= 1;
        let start = self.cursor_byte_idx();
        self.input.replace_range(start..end, "");
        self.prune_orphan_pastes();
        self.history_idx = None;
        self.note_keystroke();
    }

    pub(crate) fn delete_char(&mut self) {
        let len = self.grapheme_len();
        if self.cursor >= len {
            return;
        }
        let start = self.cursor_byte_idx();
        // If cursor sits at the start of a paste placeholder, delete the entire token atomically.
        if let Some(idx) = self
            .pasted_chunks
            .iter()
            .position(|c| self.input[start..].starts_with(&c.placeholder))
        {
            let token_len = self.pasted_chunks[idx].placeholder.len();
            self.input.replace_range(start..start + token_len, "");
            self.pasted_chunks.remove(idx);
            self.history_idx = None;
            self.note_keystroke();
            return;
        }
        let end = self
            .input
            .grapheme_indices(true)
            .nth(self.cursor + 1)
            .map(|(i, _)| i)
            .unwrap_or(self.input.len());
        self.input.replace_range(start..end, "");
        self.prune_orphan_pastes();
        self.history_idx = None;
        self.note_keystroke();
    }

    pub(crate) fn delete_word_back(&mut self) {
        let len = self.grapheme_len();
        if self.cursor > len {
            self.cursor = len;
        }
        if self.cursor == 0 {
            return;
        }
        let graphemes: Vec<&str> = self.input.graphemes(true).collect();
        let is_ws = |g: &str| g.chars().all(char::is_whitespace);
        let mut new_cur = self.cursor;
        while new_cur > 0 && is_ws(graphemes[new_cur - 1]) {
            new_cur -= 1;
        }
        while new_cur > 0 && !is_ws(graphemes[new_cur - 1]) {
            new_cur -= 1;
        }
        let end = self.cursor_byte_idx();
        self.cursor = new_cur;
        let start = self.cursor_byte_idx();
        self.input.replace_range(start..end, "");
        self.prune_orphan_pastes();
        self.history_idx = None;
    }

    pub(crate) fn clear_input(&mut self) {
        self.input.clear();
        self.cursor = 0;
        self.input_scroll = 0;
        self.pasted_chunks.clear();
        self.history_idx = None;
    }

    pub(crate) fn set_input(&mut self, s: String) {
        self.cursor = s.graphemes(true).count();
        self.input = s;
        self.input_scroll = 0;
        self.pasted_chunks.clear();
    }

    pub(crate) fn enforce_message_cap(&mut self) {
        if self.messages.len() > MAX_MESSAGES {
            let excess = self.messages.len() - MAX_MESSAGES;
            self.messages.drain(0..excess);
        }
    }

    pub(crate) fn push_system(&mut self, text: impl Into<String>) {
        let clean = sanitize_terminal_text(&text.into());
        let char_count = clean.chars().count();
        self.messages.push(Message {
            role: Some(Role::System),
            text: clean,
            char_count,
            ..Default::default()
        });
        self.enforce_message_cap();
    }

    pub(crate) fn push_user(&mut self, text: impl Into<String>) {
        let clean = sanitize_terminal_text(&text.into());
        let char_count = clean.chars().count();
        self.messages.push(Message {
            role: Some(Role::User),
            text: clean,
            char_count,
            created_at: Some(Instant::now()),
            ..Default::default()
        });
        self.enforce_message_cap();
    }

    pub(crate) fn ensure_assistant(&mut self) -> &mut Message {
        let is_assistant = self
            .messages
            .last()
            .is_some_and(|m| m.role == Some(Role::Assistant));
        if !is_assistant {
            self.messages.push(Message {
                role: Some(Role::Assistant),
                ..Default::default()
            });
            self.enforce_message_cap();
        }
        let idx = self.messages.len() - 1;
        &mut self.messages[idx]
    }

    pub(crate) fn fmt_size(&self, n: u64) -> String {
        if n < 1024 {
            format!("{n} B")
        } else if n < 1024 * 1024 {
            format!("{:.1} KiB", n as f64 / 1024.0)
        } else {
            format!("{:.1} MiB", n as f64 / (1024.0 * 1024.0))
        }
    }

    pub(crate) fn apply_event(&mut self, ev: &StreamEvent) {
        match ev {
            StreamEvent::ContentDelta { text } => {
                self.turn_active = true;
                self.live_status = Some("streaming".to_string());
                self.live_status_expires = None;
                let instant_reveal = !self.smooth_reveal || !self.motion_enabled;
                let clean = sanitize_terminal_text(text);
                let m = self.ensure_assistant();
                m.append_text(&clean);
                if instant_reveal {
                    let total = m.total_chars();
                    m.revealed_chars = total;
                    m.revealed_pos = total as f32;
                }
                m.last_delta_at = Some(Instant::now());
            }
            StreamEvent::ReasoningDelta { text } => {
                self.turn_active = true;
                self.live_status = Some("thinking".to_string());
                self.live_status_expires = None;
                let clean = sanitize_terminal_text(text);
                let m = self.ensure_assistant();
                m.append_thinking(&clean);
            }
            StreamEvent::TirHop {
                tool,
                latency_ms,
                ok,
                batch_id,
                execution_mode,
                batch_wall_ms,
                ..
            } => {
                self.turn_active = true;
                let line = if let Some(bid) = batch_id.as_deref().filter(|s| !s.is_empty()) {
                    let clean_bid = sanitize_single_line(bid);
                    let m = self.ensure_assistant();
                    let grouped = m.push_tir_batch_hop(
                        &clean_bid,
                        tool,
                        *latency_ms,
                        *ok,
                        execution_mode.as_deref(),
                        *batch_wall_ms,
                    );
                    let prefix = format!("⚡ batch[{clean_bid}] (");
                    if let Some(slot) = self
                        .tir_hops
                        .iter_mut()
                        .rev()
                        .find(|l| l.starts_with(&prefix))
                    {
                        *slot = grouped.clone();
                    } else {
                        self.tir_hops.push(grouped.clone());
                        if self.tir_hops.len() > 24 {
                            self.tir_hops.remove(0);
                        }
                    }
                    grouped
                } else {
                    let mark = if *ok { "⚡" } else { "⚠" };
                    let clean_tool = sanitize_single_line(tool);
                    let line = format!("{mark} {clean_tool} ({latency_ms:.1}ms)");
                    let m = self.ensure_assistant();
                    m.push_tir(line.clone());
                    self.tir_hops.push(line.clone());
                    if self.tir_hops.len() > 24 {
                        self.tir_hops.remove(0);
                    }
                    line
                };
                self.live_status = Some(line);
                self.live_status_expires = None;
            }
            StreamEvent::KvRollback {
                tokens_reclaimed, ..
            } => {
                let line = format!("↩ KV rollback (-{tokens_reclaimed} tok)");
                let m = self.ensure_assistant();
                m.push_tir(line);
                self.rollbacks += 1;
                self.kv_used = self.kv_used.saturating_sub(*tokens_reclaimed);
            }
            StreamEvent::KvFold { tokens_saved, .. } => {
                let line = format!("⤓ KV fold (-{tokens_saved} tok)");
                let m = self.ensure_assistant();
                m.push_tir(line);
                self.folds += 1;
                self.kv_used = self.kv_used.saturating_sub(*tokens_saved);
            }
            StreamEvent::ToolCallProgress { tool, bytes, .. } => {
                self.turn_active = true;
                let clean_tool = sanitize_single_line(tool);
                self.live_status = Some(format!(
                    "drafting {clean_tool} ({:.1} KiB)",
                    *bytes as f64 / 1024.0
                ));
                self.live_status_expires = None;
            }
            StreamEvent::ToolCallPending { approval } => {
                self.turn_active = true;
                self.live_status = Some("awaiting approval".to_string());
                self.live_status_expires = None;
                let mut clean_approval = approval.clone();
                clean_approval.summary = sanitize_terminal_text(&clean_approval.summary);
                let m = self.ensure_assistant();
                m.push_tir(format!(
                    "🔧 pending: {} ({})",
                    clean_approval.request.kind_name(),
                    sanitize_single_line(&clean_approval.summary)
                ));
                self.enqueue_pending(clean_approval);
            }
            StreamEvent::ToolExecuted { tool, outcome } => {
                self.turn_active = true;
                let mark = if outcome.ok { "✓" } else { "⚠" };
                let clean_tool = sanitize_single_line(tool);
                let clean_status = sanitize_single_line(&outcome.status);
                self.live_status = Some(format!("{mark} {clean_tool} ({clean_status})"));
                self.live_status_expires = None;
                let m = self.ensure_assistant();
                let capped: String = sanitize_terminal_text(&outcome.output)
                    .chars()
                    .take(4000)
                    .collect();
                m.push_effect(EffectEntry {
                    tool: clean_tool,
                    status: clean_status,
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
                self.turn_active = false;
                self.live_status = None;
                self.live_status_expires = None;
                self.active_turn = None;
                self.done_flash_at = Some(Instant::now());
                self.last_tok_s = trace.decode_tok_s;
                let ctx_tokens = if trace.context_tokens > 0 {
                    trace.context_tokens
                } else {
                    trace.prompt_tokens.saturating_add(trace.completion_tokens)
                };
                if ctx_tokens > 0 {
                    self.kv_used = ctx_tokens;
                }
                let instant_reveal = !self.smooth_reveal || !self.motion_enabled;
                if let Some(last) = self
                    .messages
                    .last_mut()
                    .filter(|m| m.role == Some(Role::Assistant))
                {
                    if instant_reveal {
                        let total = last.total_chars();
                        last.revealed_chars = total;
                        last.revealed_pos = total as f32;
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
            StreamEvent::FileAttached {
                name, size, label, ..
            } => {
                let l = sanitize_single_line(label.as_deref().unwrap_or(name));
                let line = format!("📎 {} ({})", l, self.fmt_size(*size));
                let m = self.ensure_assistant();
                m.push_tir(line.clone());
                if self.is_streaming() {
                    self.live_status = Some(line);
                } else {
                    self.set_toast_status(line, Duration::from_secs(6));
                }
            }
            StreamEvent::TodoUpdated { items } => {
                self.active_todos = items
                    .iter()
                    .map(|it| TodoItem {
                        id: it.id.clone(),
                        content: sanitize_single_line(&it.content),
                        status: sanitize_single_line(&it.status),
                    })
                    .collect();
            }
            StreamEvent::AskUser {
                id,
                question,
                options,
                multi_select,
            } => {
                self.turn_active = true;
                self.live_status = Some("waiting for your answer".to_string());
                self.live_status_expires = None;
                let clean_q = sanitize_terminal_text(question);
                let clean_opts: Vec<String> =
                    options.iter().map(|o| sanitize_single_line(o)).collect();
                let m = self.ensure_assistant();
                m.push_tir(format!("❓ {}", sanitize_single_line(&clean_q)));
                let checked = vec![false; clean_opts.len()];
                self.modal = Some(ActiveModal::AskUser {
                    id: id.clone(),
                    question: clean_q,
                    options: clean_opts,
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
                let clean_role = sanitize_single_line(role);
                let clean_persona = sanitize_single_line(persona);
                let clean_preview = sanitize_single_line(prompt_preview);
                // Transient toast — NEVER sets `turn_active` so user prompt & Ctrl+C stay responsive.
                self.set_toast_status(
                    format!("⚡ {clean_role} · running…"),
                    Duration::from_secs(8),
                );
                let m = self.ensure_assistant();
                if let Some(existing) = m.subagents.iter_mut().find(|c| c.id == *id) {
                    existing.role = clean_role;
                    existing.persona = clean_persona;
                    existing.prompt_preview = clean_preview;
                    existing.running = true;
                    existing.status = "running".to_string();
                    existing.activity = "running…".to_string();
                } else {
                    m.subagents.push(SubagentChip {
                        id: id.clone(),
                        role: clean_role,
                        persona: clean_persona,
                        prompt_preview: clean_preview,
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
                let clean_role = sanitize_single_line(role);
                let clean_status = sanitize_single_line(status);
                let clean_act = sanitize_single_line(activity);
                let is_active = clean_status == "running" || clean_status == "paused";
                let updated = SubagentChip {
                    id: id.clone(),
                    role: clean_role.clone(),
                    persona: String::new(),
                    prompt_preview: String::new(),
                    running: is_active,
                    status: clean_status.clone(),
                    step: *step,
                    max_steps: *max_steps,
                    tool_calls: *tool_calls,
                    activity: clean_act.clone(),
                    elapsed_ms: *elapsed_ms,
                    tir_hops: *tir_hops,
                    summary: String::new(),
                };
                self.set_toast_status(format_subagent_chip(&updated), Duration::from_secs(8));
                let mut found = false;
                for msg in self.messages.iter_mut().rev() {
                    if let Some(existing) = msg.subagents.iter_mut().find(|c| c.id == *id) {
                        existing.role = clean_role;
                        existing.running = is_active;
                        existing.status = clean_status;
                        existing.step = *step;
                        existing.max_steps = *max_steps;
                        existing.tir_hops = *tir_hops;
                        existing.tool_calls = *tool_calls;
                        existing.elapsed_ms = *elapsed_ms;
                        existing.activity = clean_act;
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
                let clean_role = sanitize_single_line(role);
                let clean_status = sanitize_single_line(status);
                let clean_summary = sanitize_terminal_text(summary);
                let updated_chip = SubagentChip {
                    id: id.clone(),
                    role: clean_role.clone(),
                    persona: String::new(),
                    prompt_preview: String::new(),
                    running: false,
                    status: clean_status.clone(),
                    step: 0,
                    max_steps: 0,
                    tool_calls: 0,
                    activity: clean_status.clone(),
                    elapsed_ms: *elapsed_ms,
                    tir_hops: *tir_hops,
                    summary: clean_summary.clone(),
                };
                // Toast notification only — does NOT set `turn_active`, preventing permanent input lockup.
                self.set_toast_status(format_subagent_chip(&updated_chip), Duration::from_secs(6));
                let mut found = false;
                for msg in self.messages.iter_mut().rev() {
                    if let Some(existing) = msg.subagents.iter_mut().find(|c| c.id == *id) {
                        existing.role = clean_role;
                        existing.running = false;
                        existing.status = clean_status.clone();
                        existing.elapsed_ms = *elapsed_ms;
                        existing.tir_hops = *tir_hops;
                        existing.activity = clean_status;
                        existing.summary = clean_summary;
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
                let clean_label = sanitize_single_line(label);
                self.latest_checkpoint = Some(LatestCheckpoint {
                    session_id: session_id.clone(),
                    turn_id: turn_id.clone(),
                    tree_hash: tree_hash.clone(),
                    label: clean_label.clone(),
                });
                let short_hash: String = tree_hash.chars().take(8).collect();
                let hint = if clean_label.trim().is_empty() {
                    format!("⟲ checkpoint {short_hash} · /undo restores checkpoint")
                } else {
                    format!("⟲ checkpoint {short_hash} ({clean_label}) · /undo restores checkpoint")
                };
                let m = self.ensure_assistant();
                m.push_tir(hint);
            }
            StreamEvent::Error { message } => {
                self.turn_active = false;
                self.live_status = None;
                self.live_status_expires = None;
                self.turn_started = None;
                self.active_turn = None;
                self.push_system(format!("⚠ Error: {}", sanitize_terminal_text(message)));
            }
        }
    }

    pub(crate) fn apply_speculate_event(&mut self, ev: &SpeculateEvent) {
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
                entry.status = sanitize_single_line(status);
                entry.verified_pass = *verified_pass;
                entry.tir_hops = *tir_hops;
                entry.tir_errors = *tir_errors;
                if *decode_tok_s > 0.0 {
                    entry.decode_tok_s = *decode_tok_s;
                }
                if !delta_preview.trim().is_empty() {
                    entry.reason = sanitize_single_line(delta_preview);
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
                        status: sanitize_single_line(&l.status),
                        verified_pass: l.verified_pass,
                        tir_hops: l.tir_hops,
                        tir_errors: l.tir_errors,
                        decode_tok_s: l.decode_tok_s,
                        elapsed_ms: l.elapsed_ms,
                        reason: sanitize_single_line(&l.reason),
                    })
                    .collect();
                race.lanes.sort_by_key(|l| l.lane);

                self.turn_active = false;
                self.live_status = None;
                self.live_status_expires = None;
                self.turn_started = None;
                self.active_turn = None;
                self.done_flash_at = Some(Instant::now());
                if winner.decode_tok_s > 0.0 {
                    self.last_tok_s = winner.decode_tok_s;
                }

                // Promote the winning branch cleanly into the transcript.
                if !winner.content.trim().is_empty() || !winner.reasoning.trim().is_empty() {
                    let clean_content = sanitize_terminal_text(&winner.content);
                    let clean_reasoning = sanitize_terminal_text(&winner.reasoning);
                    let revealed = clean_content.chars().count();
                    let mut parts = vec![format!("★ {} won", sanitize_single_line(&winner.label))];
                    if !winner.reason.is_empty() {
                        parts.push(sanitize_single_line(&winner.reason));
                    }
                    if winner.decode_tok_s > 0.0 {
                        parts.push(format!("{:.0} tok/s", winner.decode_tok_s));
                    }
                    parts.push(format!("{:.1}s", *elapsed_ms as f64 / 1000.0));
                    self.messages.push(Message {
                        role: Some(Role::Assistant),
                        text: clean_content,
                        char_count: revealed,
                        thinking: if clean_reasoning.trim().is_empty() {
                            None
                        } else {
                            Some(clean_reasoning)
                        },
                        footer: Some(parts.join(" · ")),
                        revealed_chars: revealed,
                        revealed_pos: revealed as f32,
                        last_delta_at: Some(Instant::now()),
                        ..Default::default()
                    });
                    self.enforce_message_cap();
                } else {
                    self.push_system(format!(
                        "⚠ Speculative K=4 completed without content ({}: {})",
                        sanitize_single_line(&winner.label),
                        sanitize_single_line(&winner.reason)
                    ));
                }
            }
        }
    }

    pub(crate) fn upsert_sentinel_case(&mut self, mut case: SentinelCase) {
        case.title = sanitize_single_line(&case.title);
        case.summary = sanitize_terminal_text(&case.summary);
        case.proof = sanitize_single_line(&case.proof);
        if let Some(d) = case.diff.as_mut() {
            *d = sanitize_terminal_text(d);
        }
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

    /// Returns `(code_alert, ledger_alert, fleet_alert)` for the 3 compact Sentinel indicators.
    pub(crate) fn sentinel_domain_alerts(&self) -> (bool, bool, bool) {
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

    pub(crate) fn cancel_active_turn(&mut self, runtime: Option<&ModestyRuntime>) {
        let was_active = self.is_streaming() || !self.pending_queue.is_empty();
        if let (Some(rt), Some(sid)) = (runtime, self.session_id.as_deref()) {
            let _ = rt.cancel_active_turn(sid);
        }
        if let Some(h) = self.active_turn.take() {
            h.abort();
        }
        if matches!(self.modal, Some(ActiveModal::AskUser { .. })) {
            self.modal = None;
        }
        if let Some(race) = &mut self.ghost_race {
            race.active = false;
        }
        self.pending_queue.clear();
        self.pending_opened_at = None;
        self.pending_auto_confirm = false;
        self.turn_active = false;
        self.live_status = None;
        self.live_status_expires = None;
        self.turn_started = None;
        if was_active {
            self.push_system("■ Generation cancelled");
        }
    }

    pub(crate) fn reset_turn_state_for_session_change(&mut self) {
        if let Some(h) = self.active_turn.take() {
            h.abort();
        }
        self.turn_active = false;
        self.live_status = None;
        self.live_status_expires = None;
        self.turn_started = None;
        self.ghost_race = None;
        self.pending_queue.clear();
        self.pending_opened_at = None;
        self.pending_auto_confirm = false;
        self.bg_confirm_kill = None;
        self.tir_hops.clear();
        self.kv_used = 0;
        self.rollbacks = 0;
        self.folds = 0;
        self.session_subagents.clear();
        self.active_todos.clear();
        self.latest_checkpoint = None;
    }
}

pub(crate) fn cycle_thinking(cur: ThinkingLevel) -> ThinkingLevel {
    match cur {
        ThinkingLevel::Off => ThinkingLevel::Low,
        ThinkingLevel::Low => ThinkingLevel::Medium,
        ThinkingLevel::Medium => ThinkingLevel::High,
        ThinkingLevel::High => ThinkingLevel::Max,
        ThinkingLevel::Max => ThinkingLevel::Off,
    }
}

pub(crate) fn scrub_sentinel_case(
    runtime: &ModestyRuntime,
    mut case: SentinelCase,
) -> SentinelCase {
    case.title = sanitize_single_line(&runtime.scrub(&case.title));
    case.summary = sanitize_terminal_text(&runtime.scrub(&case.summary));
    case.proof = sanitize_single_line(&runtime.scrub(&case.proof));
    if let Some(d) = case.diff.as_mut() {
        *d = sanitize_terminal_text(&runtime.scrub(d));
    }
    case
}

pub(crate) fn scrub_stream_event(runtime: &ModestyRuntime, ev: StreamEvent) -> StreamEvent {
    match ev {
        StreamEvent::ToolCallPending { mut approval } => {
            approval.summary = runtime.scrub(&approval.summary);
            StreamEvent::ToolCallPending { approval }
        }
        other => other,
    }
}

pub(crate) async fn audit_verify_async(runtime: &Arc<ModestyRuntime>) -> Option<AuditVerifyReport> {
    let rt = runtime.clone();
    tokio::task::spawn_blocking(move || rt.effects.audit_verify().ok())
        .await
        .ok()
        .flatten()
}

pub(crate) async fn load_session_into_state(
    state: &mut AppState,
    runtime: &Arc<ModestyRuntime>,
    session_id: &str,
) {
    state.reset_turn_state_for_session_change();
    state.session_id = Some(session_id.to_string());
    state.active_scope = runtime
        .resolve_scope(Some(session_id))
        .await
        .unwrap_or_default();
    state.active_todos = runtime
        .get_session_todos(session_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|mut t| {
            t.content = sanitize_single_line(&runtime.scrub(&t.content));
            t
        })
        .collect();
    state.session_subagents = runtime
        .list_subagents(Some(session_id))
        .await
        .into_iter()
        .map(|mut s| {
            s.last_activity = sanitize_single_line(&runtime.scrub(&s.last_activity));
            s.summary = sanitize_terminal_text(&runtime.scrub(&s.summary));
            s
        })
        .collect();
    let rt_cp = runtime.clone();
    let sid_cp = session_id.to_string();
    state.latest_checkpoint = tokio::task::spawn_blocking(move || {
        rt_cp.list_checkpoints(&sid_cp).ok().and_then(|cps| {
            cps.iter()
                .find(|c| !c.turn_id.starts_with("pre-restore-"))
                .or_else(|| cps.first())
                .cloned()
        })
    })
    .await
    .ok()
    .flatten()
    .map(|c| LatestCheckpoint {
        session_id: c.session_id,
        turn_id: c.turn_id,
        tree_hash: c.tree_hash,
        label: sanitize_single_line(&c.label),
    });
    state.messages.clear();
    state.scroll = 0;
    if let Ok(msgs) = runtime.sessions.get_messages(session_id).await {
        for m in msgs {
            match m.role.as_str() {
                "user" => {
                    let clean = sanitize_terminal_text(&m.content);
                    let char_count = clean.chars().count();
                    state.messages.push(Message {
                        role: Some(Role::User),
                        text: clean,
                        char_count,
                        created_at: None,
                        ..Default::default()
                    });
                }
                "assistant" => {
                    if m.content.trim().is_empty()
                        && m.reasoning_content
                            .as_deref()
                            .unwrap_or("")
                            .trim()
                            .is_empty()
                    {
                        continue;
                    }
                    let clean = sanitize_terminal_text(&m.content);
                    let revealed_chars = clean.chars().count();
                    let thinking = m.reasoning_content.map(|r| sanitize_terminal_text(&r));
                    let mut msg = Message {
                        role: Some(Role::Assistant),
                        text: clean,
                        char_count: revealed_chars,
                        thinking,
                        revealed_chars,
                        revealed_pos: revealed_chars as f32,
                        ..Default::default()
                    };
                    if let Some(hops) = m.tir_hops {
                        for hop in hops {
                            if let Some(bid) = hop.batch_id.as_deref().filter(|s| !s.is_empty()) {
                                let clean_bid = sanitize_single_line(bid);
                                msg.push_tir_batch_hop(
                                    &clean_bid,
                                    &hop.tool,
                                    hop.latency_ms,
                                    hop.ok,
                                    hop.execution_mode.as_deref(),
                                    hop.batch_wall_ms,
                                );
                            } else {
                                let mark = if hop.ok { "⚡" } else { "⚠" };
                                let clean_tool = sanitize_single_line(&hop.tool);
                                msg.push_tir(format!(
                                    "{mark} {clean_tool} ({:.1}ms)",
                                    hop.latency_ms
                                ));
                            }
                        }
                    }
                    state.messages.push(msg);
                }
                _ => {}
            }
        }
        state.enforce_message_cap();
    }
}

pub(crate) async fn persist_model_thinking(runtime: &Arc<ModestyRuntime>) {
    let model = runtime.active_model().await;
    let thinking_level = runtime.active_thinking_level().await;
    let cfg_path = runtime.config.config_file_path();
    let _ = tokio::task::spawn_blocking(move || {
        // Never overwrite an unreadable config with defaults.
        let Ok(mut cfg) = ModestyConfig::load(Some(&cfg_path)) else {
            return;
        };
        cfg.model = model;
        cfg.thinking_level = thinking_level;
        let _ = cfg.save_to(&cfg_path);
    })
    .await;
}
