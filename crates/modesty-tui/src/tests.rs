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
use modesty_rsi::{RsiStore, TurnTrace};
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
        batch_id: None,
        batch_index: None,
        call_id: None,
        execution_mode: None,
        batch_wall_ms: None,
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
fn done_event_uses_context_tokens_over_cumulative_turn_sum() {
    let mut s = AppState::default();
    s.apply_event(&StreamEvent::Done {
        trace: TurnTrace {
            prompt_tokens: 988_661,
            completion_tokens: 19_922,
            context_tokens: 48_500,
            ..Default::default()
        },
    });
    assert_eq!(
        s.kv_used, 48_500,
        "KV meter must reflect final-round live context occupancy, not cumulative multi-round sum"
    );

    // Fallback when older server/trace does not populate context_tokens (0)
    s.apply_event(&StreamEvent::Done {
        trace: TurnTrace {
            prompt_tokens: 21_000,
            completion_tokens: 500,
            context_tokens: 0,
            ..Default::default()
        },
    });
    assert_eq!(s.kv_used, 21_500);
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
    assert!(s.pending().is_some());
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
            output:
                "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\nline 9\nline 10"
                    .into(),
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
    assert!(
        eff_idx < reply_idx,
        "effect summary should appear above reply"
    );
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
        "Liquid ink flows softly into settled typography."
            .chars()
            .count()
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
        batch_id: None,
        batch_index: None,
        call_id: None,
        execution_mode: None,
        batch_wall_ms: None,
    });
    state.apply_event(&StreamEvent::ContentDelta {
        text: "## Overview\nUse `kernel_merge` for **fast** hops.\n```rust\nlet x = 1;\n```".into(),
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
            origin: None,
        })
        .collect();
    state.modal = Some(ActiveModal::SessionPicker {
        sessions,
        selected: 20,
    });
    wide.draw(|f| render(f, &mut state)).unwrap();

    state.modal = None;
    state.enqueue_pending(PendingApproval {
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
fn gpu_status_labels_distinguish_offline_remote_and_telemetry() {
    use ratatui::backend::TestBackend;

    let render_with = |basalt: Option<modesty_core::BasaltStatus>| {
        let mut state = AppState {
            sidebar_visible: true,
            basalt,
            ..Default::default()
        };
        let mut term = Terminal::new(TestBackend::new(140, 30)).unwrap();
        term.draw(|f| render(f, &mut state)).unwrap();
        buffer_text(&term)
    };

    // Backend unreachable: both places say offline.
    let down = render_with(Some(modesty_core::BasaltStatus::default()));
    assert!(down.contains("offline"), "got:\n{down}");
    assert!(!down.contains("remote"), "got:\n{down}");

    // Reachable but no /status route: unknown, not zero.
    let remote = render_with(Some(modesty_core::BasaltStatus {
        reachable: true,
        loaded: true,
        telemetry: false,
        ..Default::default()
    }));
    assert!(remote.contains("remote"), "got:\n{remote}");
    assert!(!remote.contains("0.0GiB"), "got:\n{remote}");
    assert!(!remote.contains("offline"), "got:\n{remote}");

    // Real telemetry: numbers shown.
    let live = render_with(Some(modesty_core::BasaltStatus {
        reachable: true,
        loaded: true,
        telemetry: true,
        vram_used_mib: 12.4 * 1024.0,
        vram_total_mib: 24.0 * 1024.0,
        temp_c: 62.0,
        ..Default::default()
    }));
    assert!(live.contains("12.4GiB · 62°C"), "got:\n{live}");
    assert!(live.contains("12.4/24GiB"), "got:\n{live}");
    assert!(!live.contains("remote"), "got:\n{live}");

    // Telemetry served but zero VRAM (CPU-only engine): top bar and rail
    // agree, and neither shows fake zeros nor claims the backend is remote.
    let cpu = render_with(Some(modesty_core::BasaltStatus {
        reachable: true,
        loaded: true,
        telemetry: true,
        ..Default::default()
    }));
    assert!(cpu.matches("no GPU").count() >= 2, "got:\n{cpu}");
    assert!(!cpu.contains("0.0GiB"), "got:\n{cpu}");
    assert!(!cpu.contains("remote"), "got:\n{cpu}");
    assert!(!cpu.contains("offline"), "got:\n{cpu}");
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
    assert!(txt.contains("Sentinels: ▲C ✓L ✓F (1)"), "got:\n{txt}");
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

    let last = state
        .messages
        .last()
        .expect("winner promoted to transcript");
    assert_eq!(last.role, Some(Role::Assistant));
    assert!(last.text.contains("Applied clean parser fix."));
    assert!(last
        .footer
        .as_deref()
        .unwrap_or("")
        .contains("★ Ghost A won"));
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
    assert!(
        online_txt.contains("[<<] [> play] [>>]"),
        "got:\n{online_txt}"
    );
    assert!(online_txt.contains("step 25/153"), "got:\n{online_txt}");
    assert!(
        online_txt.contains("Original | checked | full recording"),
        "got:\n{online_txt}"
    );
    assert!(
        online_txt.contains('╏') && online_txt.contains('●'),
        "got:\n{online_txt}"
    );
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
    handle_melange_key(
        &mut state,
        KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
    )
    .await;
    assert!(state.melange.playing);
    assert!(state.input.is_empty());

    // `i` opens inline Try Differently prompt without mutating chat input
    handle_melange_key(
        &mut state,
        KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
    )
    .await;
    assert_eq!(
        state.melange.prompt_mode,
        Some(MelangePromptMode::TryDifferently)
    );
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
            diff: Some(
                "--- a/2026.beancount\n+++ b/2026.beancount\n@@ -1 +1 @@\n-10.00\n+10.04".into(),
            ),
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
    assert!(
        sent_txt.contains("2026.beancount imbalance"),
        "got:\n{sent_txt}"
    );
    assert!(sent_txt.contains("Reproduced in bwrap"), "got:\n{sent_txt}");
    assert!(
        sent_txt.contains(SENTINEL_SAFETY_FOOTER),
        "got:\n{sent_txt}"
    );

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
    assert!(
        desk_txt.contains("Fix TIR escaped quote parser"),
        "got:\n{desk_txt}"
    );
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
    assert!(
        done_txt.contains("✓ 2/2 tasks · all done"),
        "got:\n{done_txt}"
    );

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

    assert_eq!(
        state.live_status.as_deref(),
        Some("waiting for your answer")
    );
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
        running_lines
            .iter()
            .any(|l| l.contains("⚡ research · running…")),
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
        done_lines
            .iter()
            .any(|l| l.contains("✓ research · 4 hops · 1.2s")),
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
        state.live_status.as_deref().unwrap_or("").contains("3/8"),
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
        detail: Some(Box::new(SubagentDetail {
            info,
            events: vec![],
            messages: vec![],
            live_reasoning: String::new(),
            live_content: String::new(),
        })),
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
    let mut state = AppState {
        modal: Some(ActiveModal::BackgroundTasks {
            tasks: Vec::new(),
            selected: 0,
            output_preview: None,
            output_scroll: 0,
        }),
        ..Default::default()
    };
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
    assert!(
        txt.contains("Background Tasks · 1 running / 1 total"),
        "got:\n{txt}"
    );
    assert!(txt.contains("cargo-watch"), "got:\n{txt}");
    assert!(txt.contains("test result: ok. 18 passed"), "got:\n{txt}");
}

#[test]
fn modals_and_layout_do_not_panic_on_tiny_and_huge_terminals() {
    use modesty_core::ScopesFile;
    use ratatui::backend::TestBackend;

    let sample_approval = || PendingApproval {
        id: "ap-tiny".into(),
        created_at: "2026-12-05T00:00:00Z".into(),
        session_id: "sess-1".into(),
        request: EffectRequest::WriteFile {
            path: "x.txt".into(),
            content: "hi".into(),
        },
        summary: "write x.txt".into(),
        risk: RiskTier::Medium,
        tool_call_id: None,
        tool_name: None,
    };

    let make_modals = || -> Vec<ActiveModal> {
        vec![
            ActiveModal::ModelPicker {
                models: vec![ModelInfo {
                    id: "inkling2-mini".into(),
                    owned_by: "basalt".into(),
                    max_model_len: Some(131072),
                    loaded: true,
                    provider: Some("local".into()),
                    note: None,
                }],
                selected: 0,
            },
            ActiveModal::SessionPicker {
                sessions: vec![SessionSummary {
                    id: "sess-1".into(),
                    title: "Test".into(),
                    updated_at: "2026-12-05T00:00:00Z".into(),
                    message_count: 3,
                    scope: None,
                    origin: None,
                }],
                selected: 0,
            },
            ActiveModal::ScopePicker {
                scopes: ScopesFile::builtin_defaults().list(),
                selected: 0,
            },
            ActiveModal::SentinelDrawer {
                cases: vec![],
                selected: 0,
            },
            ActiveModal::MorningDesk {
                snapshot: MorningDeskSnapshot {
                    dream_journal: String::new(),
                    dream_entries: vec![],
                    staged_pack: None,
                    proposals: vec![],
                    frontier_queue: vec![],
                    drafter_queue: None,
                    data_dir: "/tmp".into(),
                },
                scroll: 999,
            },
            ActiveModal::AskUser {
                id: "ask-1".into(),
                question: "Proceed?".into(),
                options: vec!["Yes".into(), "No".into()],
                multi_select: false,
                cursor: 0,
                checked: vec![false, false],
                custom_input: String::new(),
            },
            ActiveModal::BackgroundTasks {
                tasks: vec![],
                selected: 0,
                output_preview: None,
                output_scroll: 999,
            },
            ActiveModal::Subagents {
                items: vec![],
                selected: 0,
                scope_all: false,
                detail: None,
                tab: 0,
                scroll: 999,
                input_mode: SubagentModalInput::None,
                input_buf: String::new(),
            },
        ]
    };

    for (w, h) in [(0u16, 0u16), (3, 2), (5, 3), (10, 5), (1000, 800)] {
        // Check centered_modal_rect invariants directly (no u16 overflow, always in-bounds)
        let area = Rect::new(0, 0, w, h);
        if let Some(r) = centered_modal_rect(area, 92, 68, 128, pct_of_dim(h, 86), 18, 42) {
            assert_eq!(
                r.intersection(area),
                r,
                "modal rect out of bounds for {w}x{h}"
            );
        } else {
            assert!(w < 4 || h < 3, "unexpected None for {w}x{h}");
        }

        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        for modal in make_modals() {
            let mut state = AppState {
                modal: Some(modal),
                sidebar_visible: true,
                ..Default::default()
            };
            state.set_input("/m".into());
            term.draw(|f| render(f, &mut state)).unwrap();
        }

        // Approval modal on tiny & huge terminals
        let mut state = AppState::default();
        state.enqueue_pending(sample_approval());
        term.draw(|f| render(f, &mut state)).unwrap();
    }
}

#[test]
fn is_streaming_not_poisoned_by_subagent_done_or_toast() {
    let mut s = AppState::default();
    assert!(!s.is_streaming());

    s.apply_event(&StreamEvent::SubagentStart {
        id: "sub-1".into(),
        role: "research".into(),
        persona: "research".into(),
        prompt_preview: "scan".into(),
    });
    assert!(
        !s.is_streaming(),
        "SubagentStart must not lock input as streaming"
    );

    s.apply_event(&StreamEvent::SubagentDone {
        id: "sub-1".into(),
        role: "research".into(),
        status: "ok".into(),
        elapsed_ms: 500,
        tir_hops: 2,
        summary: "done".into(),
    });
    assert!(s.live_status.is_some());
    assert!(
        !s.is_streaming(),
        "SubagentDone must NOT permanently poison is_streaming()"
    );
    assert!(
        !s.needs_fast_tick(),
        "SubagentDone must not peg 62.5Hz redraws"
    );

    s.set_toast_status("Melange step 2/10 · edit", Duration::from_secs(5));
    assert!(
        !s.is_streaming(),
        "Melange toast must NOT poison is_streaming()"
    );
}

#[tokio::test]
async fn release_key_events_are_ignored_in_handle_key() {
    let tmp = std::env::temp_dir().join(format!("modesty-tui-test-rel-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);
    let cfg = ModestyConfig {
        data_dir: tmp.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&tmp, None).unwrap();
    let runtime = ModestyRuntime::init_with_passphrase(cfg, vault, None).unwrap();
    let (ev_tx, _ev_rx) = tokio::sync::mpsc::unbounded_channel();
    let (spec_tx, _spec_rx) = tokio::sync::mpsc::unbounded_channel();

    let mut state = AppState::default();
    let press = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
    let mut release = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
    release.kind = KeyEventKind::Release;

    handle_key(&mut state, press, &runtime, &ev_tx, &spec_tx).await;
    handle_key(&mut state, release, &runtime, &ev_tx, &spec_tx).await;
    assert_eq!(state.input, "a", "KeyEventKind::Release must be ignored");

    // Also test /goal is forwarded (not rejected as Unknown command)
    handle_command(
        &mut state,
        "/goal ship audit fixes",
        &runtime,
        &ev_tx,
        &spec_tx,
    )
    .await;
    state.cancel_active_turn(Some(&runtime));
    assert!(
        !state
            .messages
            .iter()
            .any(|m| m.text.contains("Unknown command")),
        "/goal should be forwarded, not rejected as unknown"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn unicode_cjk_emoji_width_and_grapheme_cursor_editing() {
    let mut s = AppState::default();
    // Insert CJK + ZWJ family emoji + combining acute accent
    s.insert_str("日本語👨‍👩‍👧‍👦e\u{0301}!");
    assert_eq!(s.grapheme_len(), 6); // 日, 本, 語, 👨‍👩‍👧‍👦, é, !
    assert_eq!(s.cursor, 6);

    // Single backspace deletes `!`
    s.backspace();
    assert_eq!(s.input, "日本語👨‍👩‍👧‍👦e\u{0301}");
    // Single backspace deletes entire combining cluster `e\u{0301}`
    s.backspace();
    assert_eq!(s.input, "日本語👨‍👩‍👧‍👦");
    // Single backspace deletes entire ZWJ family emoji in one step
    s.backspace();
    assert_eq!(s.input, "日本語");
    assert_eq!(s.cursor, 3);

    // Cursor position accounts for width-2 CJK glyphs (3 CJK chars = 6 cells)
    assert_eq!(compute_cursor_offset("日本語", 10), (0, 6));
    // Width-2 CJK glyph at col 4 of width-5 area cannot split; wraps cleanly to row 1 col 2
    assert_eq!(compute_cursor_offset("日本語", 5), (1, 2));

    // wrapped_line_rows handles width-2 CJK long words accurately
    let line = Line::from("日本語漢字"); // 5 CJK chars = 10 cells
    assert_eq!(wrapped_line_rows(&line, 5), 3); // 2 chars (4 cells) + 2 chars (4 cells) + 1 char (2 cells)
}

#[test]
fn runtime_forwarded_commands_include_goal_and_plan() {
    assert!(is_runtime_forwarded_command("/goal"));
    assert!(is_runtime_forwarded_command("/goals"));
    assert!(is_runtime_forwarded_command("/plan"));
    assert!(!is_runtime_forwarded_command("/unknown"));
}

#[test]
fn approval_queue_fifo_and_arming_delay() {
    let mk = |id: &str| PendingApproval {
        id: id.into(),
        created_at: "2026-12-05T00:00:00Z".into(),
        session_id: "s1".into(),
        request: EffectRequest::WriteFile {
            path: format!("{id}.txt"),
            content: "x".into(),
        },
        summary: format!("write {id}.txt"),
        risk: RiskTier::Medium,
        tool_call_id: None,
        tool_name: None,
    };

    let mut s = AppState::default();
    s.enqueue_pending(mk("first"));
    s.enqueue_pending(mk("second"));
    assert_eq!(s.pending_queue.len(), 2);
    assert_eq!(s.pending().unwrap().id, "first");
    // Immediately after opening, approval keys are NOT armed yet (350ms guard)
    assert!(!s.is_approval_armed());

    // Simulate elapsed > 350ms
    s.pending_opened_at = Some(Instant::now() - Duration::from_millis(400));
    assert!(s.is_approval_armed());

    // Popping first advances to second in FIFO order and re-arms delay
    let popped = s.pop_pending().unwrap();
    assert_eq!(popped.id, "first");
    assert_eq!(s.pending().unwrap().id, "second");
    assert!(!s.is_approval_armed());
}

#[test]
fn ansi_escape_and_control_sanitization() {
    let hostile = "\x1b[31mRED\x1b[0m \x1b]0;pwned title\x07\x1b]52;c;ZGF0YQ==\x1b\\\x00\x08hello\nworld\u{009b}2J";
    let clean = sanitize_terminal_text(hostile);
    assert_eq!(clean, "RED hello\nworld");
    assert!(!clean.contains('\x1b'));
    assert!(!clean.contains('\x07'));
    assert!(!clean.contains('\x00'));

    let line = sanitize_effect_line("\x1b[2J\x1b[Hok\tval\nnext");
    assert_eq!(line, "ok  val next");

    // Melange path encoding rejects CRLF and percent-encodes slashes/spaces
    assert!(encode_path_segment("bad\r\nHost: evil").is_err());
    assert_eq!(encode_path_segment("a/b c").unwrap(), "a%2Fb%20c");
}

#[test]
fn wcag_aa_contrast_and_linear_lerp_nan_safety() {
    // Brand theme on #22201E
    let brand = TuiTheme::Brand.palette();
    assert_ne!(
        brand.code_bg, brand.bg,
        "Brand code_bg must have distinct elevation"
    );
    for (name, fg) in [
        ("text", brand.text),
        ("muted", brand.muted),
        ("dim", brand.dim),
        ("accent", brand.accent),
        ("secondary", brand.secondary),
        ("ok", brand.ok),
        ("warn", brand.warn),
        ("err", brand.err),
        ("tir", brand.tir),
    ] {
        let cr = wcag_contrast_ratio(fg, brand.bg);
        assert!(cr >= 4.5, "Brand.{name} failed WCAG AA on bg: {cr:.2}:1");
    }
    assert!(
        wcag_contrast_ratio(brand.border, brand.bg) >= 3.0,
        "Brand.border must pass WCAG 3.0:1 UI contrast"
    );
    assert!(
        wcag_contrast_ratio(brand.code_fg, brand.code_bg) >= 4.5,
        "Brand.code_fg on code_bg must pass WCAG 4.5:1"
    );
    assert!(
        wcag_contrast_ratio(brand.accent_fg, brand.err) >= 4.5,
        "Seal banner accent_fg on err must pass WCAG 4.5:1"
    );

    // All 6 legacy themes against standard dark terminal #121214
    let dark_bg = Color::Rgb(18, 18, 20);
    for theme in [
        TuiTheme::Instrument,
        TuiTheme::Synthwave,
        TuiTheme::Fireside,
        TuiTheme::Obsidian,
        TuiTheme::Matcha,
        TuiTheme::Twilight,
    ] {
        let p = theme.palette();
        for (name, fg) in [
            ("text", p.text),
            ("muted", p.muted),
            ("dim", p.dim),
            ("err", p.err),
            ("ok", p.ok),
            ("warn", p.warn),
        ] {
            let cr = wcag_contrast_ratio(fg, dark_bg);
            assert!(cr >= 4.5, "{theme:?}.{name} failed WCAG AA: {cr:.2}:1");
        }
        assert!(
            wcag_contrast_ratio(p.border, dark_bg) >= 3.0,
            "{theme:?}.border failed WCAG 3.0:1"
        );
        assert!(
            wcag_contrast_ratio(p.accent_fg, p.err) >= 4.5,
            "{theme:?} seal banner failed WCAG 4.5:1"
        );
    }

    // lerp_rgb NaN guard + linear sRGB midpoint
    let a = Color::Rgb(254, 104, 80);
    let b = Color::Rgb(64, 180, 174);
    assert_eq!(lerp_rgb(a, b, f32::NAN), a);
    assert_eq!(lerp_rgb(a, b, f32::INFINITY), a);
    let mid = lerp_rgb(Color::Rgb(0, 0, 0), Color::Rgb(255, 255, 255), 0.5);
    // Linear sRGB 50% gray is ~188, NOT 128!
    assert_eq!(mid, Color::Rgb(188, 188, 188));
}

#[test]
fn huge_conversation_viewport_slices_past_u16_max() {
    use ratatui::backend::TestBackend;

    let mut state = AppState::default();
    // Create > 70,000 lines via 200 messages * 360 lines each
    let big = "line\n".repeat(360);
    for _ in 0..200 {
        state.push_system(big.clone());
    }
    let mut term = Terminal::new(TestBackend::new(80, 20)).unwrap();
    term.draw(|f| render(f, &mut state)).unwrap();
    assert!(state.max_scroll > u16::MAX as usize);
    state.scroll = state.max_scroll;
    term.draw(|f| render(f, &mut state)).unwrap();
}

#[test]
fn tui_groups_parallel_tir_batch_into_single_activity_entry() {
    let mut state = AppState::default();
    for (idx, (tool, ms, ok)) in [
        ("fs_inspect", 1.1, true),
        ("read_file", 0.4, true),
        ("read_file", 0.3, false),
    ]
    .into_iter()
    .enumerate()
    {
        state.apply_event(&StreamEvent::TirHop {
            tool: tool.into(),
            summary: format!("call {idx}"),
            output_preview: "ok".into(),
            latency_ms: ms,
            ok,
            batch_id: Some("b1".into()),
            batch_index: Some(idx),
            call_id: Some(format!("b1-{idx}")),
            execution_mode: Some("parallel".into()),
            batch_wall_ms: Some(1.2),
        });
    }
    // Must collapse into ONE grouped batch entry, not 3 sequential entries.
    assert_eq!(state.tir_hops.len(), 1);
    let line = &state.tir_hops[0];
    assert!(line.contains("batch[b1]"), "got: {line}");
    assert!(line.contains("3 calls"), "got: {line}");
    assert!(line.contains("fs_inspect/par"), "got: {line}");
    assert!(line.contains("wall 1.2ms"), "got: {line}");

    let assistant = state
        .messages
        .iter()
        .find(|m| m.role == Some(Role::Assistant))
        .expect("assistant message");
    assert_eq!(assistant.tir.len(), 1);
    assert_eq!(assistant.tir[0], *line);
}

#[test]
fn wrapped_input_cursor_matches_rendered_word_wrap_exactly() {
    use ratatui::backend::TestBackend;

    // Issue #44 exact repro: 60-col terminal (text_area.width = 54), 50 'a' + space + 10 'b'.
    let mut state = AppState::default();
    let sample = format!("{} {}", "a".repeat(50), "b".repeat(10));
    state.insert_str(&sample);

    let mut term = Terminal::new(TestBackend::new(60, 18)).unwrap();
    term.draw(|f| render(f, &mut state)).unwrap();
    let cursor_pos = term.get_cursor_position().unwrap();

    // text_area.x = pad_x(2) + prompt_w(2) = 4, text_area.width = 54.
    // Row 0: 50 'a' + ' ' (51 cols); Row 1: 10 'b' (cols 4..14) -> cursor must sit at col 14!
    let buf = term.backend().buffer();
    let row_b_y = cursor_pos.y;
    let rendered_row_b: String = (4..14)
        .map(|x| buf[(x, row_b_y)].symbol().to_string())
        .collect();
    assert_eq!(rendered_row_b, "bbbbbbbbbb");
    assert_eq!(
        cursor_pos.x, 14,
        "cursor must sit immediately after 10th 'b' at screen col 14, not mid-word"
    );

    // Moving cursor left by 3 graphemes must land directly on the 8th 'b' (col 11).
    state.cursor -= 3;
    term.draw(|f| render(f, &mut state)).unwrap();
    let cursor_pos = term.get_cursor_position().unwrap();
    assert_eq!(cursor_pos.x, 11);
    assert_eq!(cursor_pos.y, row_b_y);

    // Tall manually-entered multiline input (8 lines) scrolls the viewport so cursor stays on line 8.
    let mut tall = AppState::default();
    for i in 1..=8 {
        if i > 1 {
            tall.insert_char('\n');
        }
        tall.insert_str(&format!("line {i}"));
    }
    term.draw(|f| render(f, &mut tall)).unwrap();
    let cursor_pos = term.get_cursor_position().unwrap();
    let buf = term.backend().buffer();
    let cursor_row_text: String = (4..10)
        .map(|x| buf[(x, cursor_pos.y)].symbol().to_string())
        .collect();
    assert_eq!(cursor_row_text, "line 8");
    assert_eq!(cursor_pos.x, 10);
    assert!(tall.input_scroll > 0, "tall composer must scroll to keep cursor visible");
}

#[test]
fn multiline_paste_condenses_into_atomic_placeholder_and_expands_on_send() {
    let mut state = AppState::default();
    state.insert_str("review this: ");

    // Issue #43 repro: 8-line bracketed paste
    let pasted = (1..=8)
        .map(|i| format!("line {i} of the paste content here"))
        .collect::<Vec<_>>()
        .join("\n");
    handle_paste(&mut state, &pasted);

    // Composer displays a single condensed placeholder token, keeping height compact (1 line).
    assert_eq!(state.input, "review this: [Pasted #1: 8 lines]");
    assert_eq!(state.pasted_chunks.len(), 1);
    assert_eq!(state.input.split('\n').count(), 1);

    // Sending expands the placeholder back to the full pasted payload without loss.
    let expanded = state.expand_input();
    assert_eq!(expanded, format!("review this: {pasted}"));

    // A single backspace right after the placeholder deletes the whole token atomically.
    state.backspace();
    assert_eq!(state.input, "review this: ");
    assert!(state.pasted_chunks.is_empty());

    // Short 2-line paste stays inline without condensation.
    handle_paste(&mut state, "short a\nshort b");
    assert_eq!(state.input, "review this: short a\nshort b");
    assert!(state.pasted_chunks.is_empty());
}
