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
// Melange HTTP/HTTPS Client (delegates to modesty_core::melange)
// ---------------------------------------------------------------------------

pub(crate) const PATH_SEG_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

pub(crate) fn encode_path_segment(seg: &str) -> Result<String, String> {
    if seg.contains('\r') || seg.contains('\n') || seg.contains('\0') {
        return Err("Invalid control character in Melange path segment".to_string());
    }
    Ok(utf8_percent_encode(seg, PATH_SEG_ENCODE_SET).to_string())
}

#[cfg(test)]
pub(crate) fn decode_chunked_body(raw: &[u8]) -> Vec<u8> {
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
        pos = match pos.checked_add(rel_crlf + 2) {
            Some(p) => p,
            None => break,
        };
        let end = match pos.checked_add(chunk_len) {
            Some(e) if chunk_len > 0 && e <= raw.len() => e,
            _ => break,
        };
        out.extend_from_slice(&raw[pos..end]);
        pos = end;
        if raw.get(pos..pos + 2) == Some(b"\r\n") {
            pos += 2;
        }
    }
    out
}

#[cfg(test)]
pub(crate) fn parse_http_response(raw: &[u8]) -> Option<(u16, String)> {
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

pub(crate) async fn melange_http_request(
    method: &str,
    path: &str,
    json_body: Option<&Value>,
) -> Result<(u16, Value), String> {
    modesty_core::melange::melange_http_request(method, path, json_body, MELANGE_OFFLINE_REASON)
        .await
}

pub(crate) fn fidelity_plain_label(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "native" | "full" | "full recording" => "full recording".to_string(),
        "structure" | "outline" | "outline recording" => "outline recording".to_string(),
        "screen-only" | "screen_only" | "video" | "video-only" | "video-only recording" => {
            "video-only recording".to_string()
        }
        other if !other.is_empty() => sanitize_single_line(other),
        _ => "full recording".to_string(),
    }
}

pub(crate) async fn melange_refresh_state(state: &mut AppState) {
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
    let safe_branch_disp = sanitize_single_line(&branch);
    state.melange.branch_label = if branch == "main" || branch == "original" {
        "Original".to_string()
    } else {
        format!("What-if: {safe_branch_disp}")
    };

    let (Ok(enc_sid), Ok(enc_branch)) = (encode_path_segment(&sid), encode_path_segment(&branch))
    else {
        return;
    };
    if let Ok((d_status, detail)) = melange_http_request(
        "GET",
        &format!("/api/store/{enc_sid}/branch/{enc_branch}"),
        None,
    )
    .await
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

pub(crate) async fn melange_step_to(state: &mut AppState, target_step: usize) {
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
    let (Ok(enc_sid), Ok(enc_br)) = (encode_path_segment(&sid), encode_path_segment(&br)) else {
        return;
    };
    if let Ok((status, val)) = melange_http_request(
        "GET",
        &format!("/api/store/{enc_sid}/branch/{enc_br}/step/{clamped}"),
        None,
    )
    .await
    {
        if (200..300).contains(&status) {
            let summary = sanitize_single_line(
                val.get("summary")
                    .or_else(|| val.get("label"))
                    .or_else(|| val.get("kind"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("step loaded"),
            );
            state.set_toast_status(
                format!(
                    "Melange step {}/{} · {}",
                    clamped, state.melange.total_steps, summary
                ),
                Duration::from_secs(5),
            );
        }
    }
}

pub(crate) async fn melange_submit_prompt(
    state: &mut AppState,
    mode: MelangePromptMode,
    text: String,
) {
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
    let (Ok(enc_sid), Ok(enc_br)) = (encode_path_segment(&sid), encode_path_segment(&br)) else {
        state.push_system("⚠ Invalid Melange store or branch identifier.");
        return;
    };
    let step = state.melange.step.max(1);
    match mode {
        MelangePromptMode::TryDifferently => {
            let body = serde_json::json!({
                "step": step,
                "note": trimmed,
            });
            match melange_http_request(
                "POST",
                &format!("/api/store/{enc_sid}/branch/{enc_br}/fork"),
                Some(&body),
            )
            .await
            {
                Ok((status, val)) if (200..300).contains(&status) => {
                    let new_br = val
                        .get("branch")
                        .and_then(|v| v.as_str())
                        .unwrap_or("what-if");
                    let safe_br = sanitize_single_line(new_br);
                    state.melange.raw_branch = new_br.to_string();
                    state.melange.branch_label = format!("What-if: {safe_br}");
                    state.melange.fork_step = Some(step);
                    state.push_system(format!(
                        "✦ What-if '{}' created at step {step}. Saved as the first step of the What-if. The original stays on the shelf, untouched.",
                        safe_br
                    ));
                }
                Ok((403, val)) => {
                    let reason = val
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("This recording does not support Try it differently.");
                    state.push_system(format!("🔒 {}", sanitize_single_line(reason)));
                }
                Ok((status, val)) => {
                    let msg = val
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Melange rejected request");
                    state.push_system(format!(
                        "⚠ Try it differently failed (HTTP {status}): {}",
                        sanitize_single_line(msg)
                    ));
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
                &format!("/api/store/{enc_sid}/branch/{enc_br}/note"),
                Some(&body),
            )
            .await
            {
                Ok((status, _)) if (200..300).contains(&status) => {
                    if !state.melange.note_steps.contains(&step) {
                        state.melange.note_steps.push(step);
                    }
                    state.push_system(format!(
                        "✦ Note saved at step {step}: \"{}\"",
                        sanitize_single_line(&trimmed)
                    ));
                }
                Ok((403, val)) => {
                    let reason = val
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Notes are locked on this recording.");
                    state.push_system(format!("🔒 {}", sanitize_single_line(reason)));
                }
                Ok((status, val)) => {
                    let msg = val
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Could not save note");
                    state.push_system(format!(
                        "⚠ Note failed (HTTP {status}): {}",
                        sanitize_single_line(msg)
                    ));
                }
                Err(e) => {
                    state.melange.online = false;
                    state.push_system(format!("🔒 {e}"));
                }
            }
        }
    }
}

pub(crate) async fn melange_query_where_from(state: &mut AppState) {
    if !state.melange.online {
        state.push_system(format!("🔒 {}", state.melange.offline_reason));
        return;
    }
    let Some(sid) = state.melange.store_id.clone() else {
        state.push_system("🔒 No recording loaded in Melange service.");
        return;
    };
    let br = state.melange.raw_branch.clone();
    let (Ok(enc_sid), Ok(enc_br)) = (encode_path_segment(&sid), encode_path_segment(&br)) else {
        state.push_system("⚠ Invalid Melange store or branch identifier.");
        return;
    };
    let step = state.melange.step.max(1);
    match melange_http_request(
        "GET",
        &format!("/api/store/{enc_sid}/branch/{enc_br}/wherefrom/{step}?row=0&col=0"),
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
                .map(sanitize_terminal_text)
                .unwrap_or_else(|| {
                    format!(
                        "This recording can show which step's output this is (step {step}), but did not keep which action inside the step made it."
                    )
                });
            state.push_system(format!(
                "── Where did this come from? (step {step}) ──\n{answer}"
            ));
        }
        Ok((403, val)) => {
            let reason = val
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("This recording cannot inspect where a word came from.");
            state.push_system(format!("🔒 {}", sanitize_single_line(reason)));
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

pub(crate) async fn melange_query_house_rules(state: &mut AppState) {
    if !state.melange.online {
        state.push_system(format!("🔒 {}", state.melange.offline_reason));
        return;
    }
    let Some(sid) = state.melange.store_id.clone() else {
        state.push_system("🔒 No recording loaded in Melange service.");
        return;
    };
    let br = state.melange.raw_branch.clone();
    let (Ok(enc_sid), Ok(enc_br)) = (encode_path_segment(&sid), encode_path_segment(&br)) else {
        state.push_system("⚠ Invalid Melange store or branch identifier.");
        return;
    };
    match melange_http_request(
        "GET",
        &format!("/api/store/{enc_sid}/branch/{enc_br}"),
        None,
    )
    .await
    {
        Ok((status, val)) if (200..300).contains(&status) => {
            let rules = val
                .get("house_rules")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if rules.is_empty() {
                state
                    .push_system("── House rules ──\nNo house rules are pinned on this recording.");
            } else {
                let mut out = format!("── House rules ({}) ──", rules.len());
                for r in rules {
                    let statement = sanitize_single_line(
                        r.get("statement")
                            .or_else(|| r.get("rule"))
                            .or_else(|| r.get("name"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("Unnamed rule"),
                    );
                    let st = sanitize_single_line(
                        r.get("status")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Not checked"),
                    );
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

pub(crate) fn handle_paste(state: &mut AppState, raw: &str) {
    // Never allow pasted text to approve/deny a pending approval modal!
    if state.pending().is_some() {
        return;
    }
    let clean = sanitize_terminal_text(raw);
    if clean.is_empty() {
        return;
    }
    if let Some(modal) = &mut state.modal {
        match modal {
            ActiveModal::AskUser {
                options,
                cursor,
                custom_input,
                ..
            } => {
                *cursor = options.len();
                custom_input.push_str(&clean.replace('\n', " "));
            }
            ActiveModal::Subagents {
                input_mode,
                input_buf,
                ..
            } if !matches!(input_mode, SubagentModalInput::None) => {
                input_buf.push_str(&clean.replace('\n', " "));
            }
            _ => {}
        }
        return;
    }
    if state.melange.open && state.melange.focused {
        if state.melange.prompt_mode.is_some() {
            state
                .melange
                .prompt_input
                .push_str(&clean.replace('\n', " "));
        }
        return;
    }
    state.insert_pasted(&clean);
}
