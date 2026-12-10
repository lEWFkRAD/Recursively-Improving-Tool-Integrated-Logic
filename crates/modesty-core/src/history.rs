use std::collections::{HashMap, VecDeque};

use serde_json::Value;

use crate::config::ThinkingLevel;
use crate::events::TodoItem;
use crate::store::ChatMessage;

pub(crate) fn extract_tool_call_descriptors(tool_calls: &Value) -> Vec<(String, Option<String>)> {
    let Some(arr) = tool_calls.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let id = item
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("synthetic_call_{idx}"));
        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .or_else(|| item.pointer("/function/name").and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        out.push((id, name));
    }
    out
}

/// Sanitize loaded conversation history so every `assistant` message with `tool_calls`
/// is immediately followed by matching `role == "tool"` messages for every call ID, and
/// any stray orphan `role == "tool"` messages (e.g. from a late timeout or interrupted turn)
/// are dropped. Returns the number of repairs made (inserted closures + dropped orphans).
pub fn sanitize_tool_call_history(history: &mut Vec<ChatMessage>) -> usize {
    if history.is_empty() {
        return 0;
    }
    let old = std::mem::take(history);
    let mut clean: Vec<ChatMessage> = Vec::with_capacity(old.len() + 4);
    let mut repairs = 0usize;
    let mut i = 0usize;

    while i < old.len() {
        let msg = &old[i];
        if msg.role == "tool" {
            // Orphan tool message not immediately following an assistant tool_calls block.
            repairs += 1;
            i += 1;
            continue;
        }
        if msg.role == "assistant" {
            let calls = msg
                .tool_calls
                .as_ref()
                .map(extract_tool_call_descriptors)
                .unwrap_or_default();
            if !calls.is_empty() {
                clean.push(msg.clone());
                i += 1;

                // Collect the immediately following contiguous run of `tool` messages,
                // deduplicating, dropping orphans, and canonicalizing into exact `calls` order
                // so strict providers (Gemini, Anthropic, OpenAI) never reject out-of-order replay.
                let expected_ids: std::collections::HashSet<&str> =
                    calls.iter().map(|(id, _)| id.as_str()).collect();
                let mut matched_by_id: HashMap<String, ChatMessage> =
                    HashMap::with_capacity(calls.len());
                let mut unidentified: VecDeque<ChatMessage> = VecDeque::new();
                let mut observed_id_order: Vec<String> = Vec::with_capacity(calls.len());

                while i < old.len() && old[i].role == "tool" {
                    let tmsg = &old[i];
                    match tmsg.tool_call_id.as_deref() {
                        Some(cid) if !cid.is_empty() => {
                            if expected_ids.contains(cid) && !matched_by_id.contains_key(cid) {
                                observed_id_order.push(cid.to_string());
                                matched_by_id.insert(cid.to_string(), tmsg.clone());
                            } else {
                                // Duplicate or mismatched orphan tool message
                                repairs += 1;
                            }
                        }
                        _ => {
                            if matched_by_id.len() + unidentified.len() < calls.len() {
                                unidentified.push_back(tmsg.clone());
                            } else {
                                repairs += 1;
                            }
                        }
                    }
                    i += 1;
                }

                // Detect whether identified responses arrived out of call order.
                let expected_order_for_observed: Vec<&str> = calls
                    .iter()
                    .map(|(id, _)| id.as_str())
                    .filter(|id| matched_by_id.contains_key(*id))
                    .collect();
                if observed_id_order
                    .iter()
                    .map(String::as_str)
                    .ne(expected_order_for_observed)
                {
                    repairs += 1;
                }

                // Emit matched responses and closures strictly in emitted `calls` order.
                for (tc_id, tc_name) in calls {
                    if let Some(m) = matched_by_id.remove(&tc_id) {
                        clean.push(m);
                    } else if let Some(m) = unidentified.pop_front() {
                        clean.push(m);
                    } else {
                        clean.push(ChatMessage {
                            role: "tool".to_string(),
                            content: "[tool call interrupted before completing]".to_string(),
                            reasoning_content: None,
                            tool_call_id: Some(tc_id),
                            name: tc_name,
                            tool_calls: None,
                            images: None,
                            tir_hops: None,
                        });
                        repairs += 1;
                    }
                }
                continue;
            }
        }
        clean.push(msg.clone());
        i += 1;
    }

    *history = clean;
    repairs
}

/// Harness-side "Outer KV-Fold": keeps the active user turn completely verbatim
/// (preserving reasoning_content, images, and active tool outputs for Basalt KV prefix cache),
/// strips older reasoning/images from completed turns, and keeps the last 3 user turns' tool
/// outputs unfolded so immediate follow-ups never lose data or churn KV cache. Only tool outputs
/// older than the last 3 user turns and larger than 6 KB are folded.
pub fn fold_completed_turns_history(history: &mut [ChatMessage]) {
    let _ = fold_completed_turns_history_with_todos(history, &[]);
}

/// Same as `fold_completed_turns_history`, returning `true` if any prior tool message was folded
/// and compactly re-anchoring active session checklist items onto the last folded marker only
/// when compaction actually occurs (leaving the top system prompt 100% immutable for KV cache).
pub fn fold_completed_turns_history_with_todos(
    history: &mut [ChatMessage],
    todos: &[TodoItem],
) -> bool {
    fold_completed_turns_history_with_stats(history, todos).0 > 0
}

pub(crate) const MAX_CONSECUTIVE_EMPTY_RETRIES: u32 = 2;
pub(crate) const MAX_TOTAL_EMPTY_RETRIES_PER_TURN: u32 = 6;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EmptyRetryDirective {
    pub(crate) strip_prior_reasoning: bool,
    pub(crate) thinking_override: Option<ThinkingLevel>,
    pub(crate) temperature_override: Option<f32>,
    pub(crate) disable_tir: bool,
    pub(crate) nudge: String,
}

pub(crate) fn round_temp_2dp(v: f32) -> f32 {
    (v * 100.0).round() / 100.0
}

/// Build an escalating per-attempt retry plan after an empty (or reasoning-only) completion so
/// consecutive retries never replay the identical prompt, prior reasoning, effort, and sampling.
pub(crate) fn build_empty_retry_directive(
    pass: u32,
    had_reasoning: bool,
    after_tool_result: bool,
    base_thinking: ThinkingLevel,
    base_temp: Option<f32>,
    is_qwen: bool,
    is_tir: bool,
) -> EmptyRetryDirective {
    let cur_temp = base_temp.unwrap_or(if is_qwen { 0.7 } else { 0.6 });
    if pass <= 1 {
        let thinking_override = if had_reasoning {
            match base_thinking {
                ThinkingLevel::Max => Some(ThinkingLevel::Medium),
                ThinkingLevel::High | ThinkingLevel::Medium => Some(ThinkingLevel::Low),
                ThinkingLevel::Low | ThinkingLevel::Off => None,
            }
        } else {
            None
        };
        let next_temp = if base_temp == Some(0.0) {
            0.2
        } else if cur_temp >= 0.9 {
            (cur_temp - 0.15).max(0.2)
        } else {
            (cur_temp + 0.1).min(1.0)
        };
        let nudge = if had_reasoning && after_tool_result {
            if is_tir {
                "[Harness note: your previous step ended after thinking without producing a visible reply or an outer tool call following the tool result above. Accept the tool output as-is, adjust your plan briefly, and either call a different outer tool now or write a concise reply directly.]".to_string()
            } else {
                "[Harness note: your previous step ended after thinking without producing a visible reply or a tool call following the tool result above. Accept the tool output as-is, adjust your plan briefly, and either call a different tool now or write a concise reply directly.]".to_string()
            }
        } else if had_reasoning {
            if is_tir {
                "[Harness note: your previous step ended after thinking without producing a visible reply or an outer tool call (e.g. a reasoning cycle or cutoff). Do not repeat stalled inline reads; either call a standard outer tool (such as terminal, read_file, or write_file) now, or output your final answer directly.]".to_string()
            } else {
                "[Harness note: your previous step ended after thinking without producing a visible reply or a tool call (e.g. a reasoning cycle or cutoff). Call a declared tool (such as terminal, read_file, or write_file) now, or output your final answer directly.]".to_string()
            }
        } else {
            "[Harness note: your previous step returned an empty response with no tool call. Proceed directly: call a tool if you still need data, or output your final answer now.]".to_string()
        };
        EmptyRetryDirective {
            strip_prior_reasoning: had_reasoning,
            thinking_override,
            temperature_override: Some(round_temp_2dp(next_temp)),
            disable_tir: false,
            nudge,
        }
    } else {
        let thinking_override = if had_reasoning {
            Some(ThinkingLevel::Off)
        } else {
            match base_thinking {
                ThinkingLevel::Max | ThinkingLevel::High | ThinkingLevel::Medium => {
                    Some(ThinkingLevel::Low)
                }
                ThinkingLevel::Low | ThinkingLevel::Off => None,
            }
        };
        let next_temp = if cur_temp >= 0.5 {
            (cur_temp - 0.25).clamp(0.2, 0.9)
        } else {
            (cur_temp + 0.35).clamp(0.2, 0.9)
        };
        let nudge = if after_tool_result {
            "Continue from the last tool result above and respond directly now with either your next tool call or a brief visible update on what failed and what to do next.".to_string()
        } else {
            "Continue and respond directly now with your visible reply or next tool call."
                .to_string()
        };
        EmptyRetryDirective {
            strip_prior_reasoning: true,
            thinking_override,
            temperature_override: Some(round_temp_2dp(next_temp)),
            disable_tir: is_tir,
            nudge,
        }
    }
}

/// Shared empty-completion retry tracker used by both main turns (`run_rounds`) and subagent workers.
#[derive(Debug, Default, Clone)]
pub(crate) struct EmptyRetryTracker {
    pub(crate) consecutive: u32,
    pub(crate) total: u32,
}

impl EmptyRetryTracker {
    pub(crate) fn reset_consecutive(&mut self) {
        self.consecutive = 0;
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn next_directive(
        &mut self,
        has_more_rounds: bool,
        had_reasoning: bool,
        after_tool_result: bool,
        active_model: &str,
        base_thinking: ThinkingLevel,
        base_temp: Option<f32>,
        is_tir: bool,
    ) -> Option<EmptyRetryDirective> {
        if !has_more_rounds
            || self.consecutive >= MAX_CONSECUTIVE_EMPTY_RETRIES
            || self.total >= MAX_TOTAL_EMPTY_RETRIES_PER_TURN
        {
            return None;
        }
        self.consecutive += 1;
        self.total += 1;
        let is_qwen = active_model.to_ascii_lowercase().contains("qwen");
        Some(build_empty_retry_directive(
            self.consecutive,
            had_reasoning,
            after_tool_result,
            base_thinking,
            base_temp,
            is_qwen,
            is_tir,
        ))
    }
}

/// Rough token estimate (~4 chars/token) across message content, reasoning, and tool calls.
pub(crate) fn estimate_messages_tokens(msgs: &[ChatMessage]) -> usize {
    msgs.iter()
        .map(|m| {
            (m.content.len()
                + m.reasoning_content.as_deref().map_or(0, str::len)
                + m.tool_calls.as_ref().map_or(0, |v| v.to_string().len()))
                / 4
        })
        .sum()
}

const TOOL_CALL_ARG_COMPACT_THRESHOLD: usize = 1024;
const TOOL_CALL_ARG_HEAD_BYTES: usize = 360;
const TOOL_CALL_ARG_TAIL_BYTES: usize = 240;

fn compact_long_arg_string(s: &str) -> Option<String> {
    if s.len() <= TOOL_CALL_ARG_COMPACT_THRESHOLD {
        return None;
    }
    let old_len = s.len();
    let head_end = s.floor_char_boundary(TOOL_CALL_ARG_HEAD_BYTES.min(old_len));
    let tail_start = s.ceil_char_boundary(old_len.saturating_sub(TOOL_CALL_ARG_TAIL_BYTES));
    let head = &s[..head_end];
    let tail = &s[tail_start..];
    let compacted = format!(
        "{head}\n... [compacted {old_len} chars from earlier tool call argument] ...\n{tail}"
    );
    (compacted.len() < old_len).then_some(compacted)
}

fn compact_json_arg_values(val: &mut Value) -> bool {
    match val {
        Value::String(s) => {
            if let Some(compacted) = compact_long_arg_string(s) {
                *s = compacted;
                true
            } else {
                false
            }
        }
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                if compact_json_arg_values(item) {
                    changed = true;
                }
            }
            changed
        }
        Value::Object(map) => {
            let mut changed = false;
            for v in map.values_mut() {
                if compact_json_arg_values(v) {
                    changed = true;
                }
            }
            changed
        }
        _ => false,
    }
}

/// Compact oversized string payloads inside `tool_calls` arguments (e.g. `write_file` file bodies
/// or large `edit_file`/heredoc arguments) while keeping tool IDs, names, small metadata fields
/// (like `path`), and valid JSON structure intact. Returns characters saved.
fn compact_tool_calls_value(tool_calls: &mut Value) -> usize {
    let Some(arr) = tool_calls.as_array_mut() else {
        return 0;
    };
    let mut saved_chars = 0usize;
    for call in arr.iter_mut() {
        let has_fn_args = call
            .get("function")
            .and_then(|f| f.get("arguments"))
            .is_some();
        let args_slot = if has_fn_args {
            call.get_mut("function")
                .and_then(|f| f.get_mut("arguments"))
        } else {
            call.get_mut("arguments")
        };
        let Some(args_val) = args_slot else {
            continue;
        };
        match args_val {
            Value::String(raw) if raw.len() > TOOL_CALL_ARG_COMPACT_THRESHOLD => {
                let old_len = raw.len();
                if let Ok(mut parsed) = serde_json::from_str::<Value>(raw) {
                    if compact_json_arg_values(&mut parsed) {
                        if let Ok(re_encoded) = serde_json::to_string(&parsed) {
                            if re_encoded.len() < old_len {
                                saved_chars += old_len - re_encoded.len();
                                *raw = re_encoded;
                            }
                        }
                    }
                } else if let Some(compacted) = compact_long_arg_string(raw) {
                    saved_chars += old_len.saturating_sub(compacted.len());
                    *raw = compacted;
                }
            }
            Value::Object(_) | Value::Array(_) => {
                let before_len = args_val.to_string().len();
                if before_len > TOOL_CALL_ARG_COMPACT_THRESHOLD && compact_json_arg_values(args_val)
                {
                    let after_len = args_val.to_string().len();
                    saved_chars += before_len.saturating_sub(after_len);
                }
            }
            _ => {}
        }
    }
    saved_chars
}

/// Compact earlier tool outputs, oversized tool-call arguments, and long messages in-place while
/// preserving the system prompt (index 0) and the last `keep_tail` messages verbatim. Returns
/// approximate characters saved.
pub(crate) fn compact_intra_turn_messages(msgs: &mut [ChatMessage], keep_tail: usize) -> usize {
    let cutoff = msgs.len().saturating_sub(keep_tail);
    let mut saved_chars = 0usize;
    for msg in msgs.iter_mut().take(cutoff).skip(1) {
        if let Some(r) = msg.reasoning_content.take() {
            saved_chars += r.len();
        }
        if let Some(tc) = msg.tool_calls.as_mut() {
            saved_chars += compact_tool_calls_value(tc);
        }
        if msg.role == "tool" && msg.content.len() > 800 {
            let old_len = msg.content.len();
            let head_end = msg.content.floor_char_boundary(360.min(old_len));
            let tail_start = msg.content.ceil_char_boundary(old_len.saturating_sub(240));
            let head = &msg.content[..head_end];
            let tail = &msg.content[tail_start..];
            let compacted = format!(
                "{head}\n... [compacted {old_len} chars from earlier round to stay within context window; use read_session to inspect verbatim] ...\n{tail}"
            );
            saved_chars += old_len.saturating_sub(compacted.len());
            msg.content = compacted;
        }
        // Long conversation messages (not just tool output) are what actually fill a multi-hour
        // session. Trim those too, keeping head + tail so decisions and conclusions survive.
        if msg.role != "tool" && msg.content.len() > 2400 {
            let old_len = msg.content.len();
            let head_end = msg.content.floor_char_boundary(800.min(old_len));
            let tail_start = msg.content.ceil_char_boundary(old_len.saturating_sub(400));
            let head = &msg.content[..head_end];
            let tail = &msg.content[tail_start..];
            let compacted = format!(
                "{head}\n... [compacted {old_len} chars from earlier message to stay within context window; use read_session to inspect verbatim] ...\n{tail}"
            );
            saved_chars += old_len.saturating_sub(compacted.len());
            msg.content = compacted;
        }
    }
    saved_chars
}

/// Emergency context-overflow compaction shared between main turns and subagents:
/// first trims earlier messages in-place, and if the history still exceeds `drop_threshold_tokens`
/// (or if `saved == 0` so in-place trimming freed nothing on an actual provider overflow)
/// drops the oldest non-system messages aligned to a clean `user` boundary so retries never send
/// orphaned `role: "tool"` messages.
pub(crate) fn compact_messages_on_overflow(
    msgs: &mut Vec<ChatMessage>,
    drop_threshold_tokens: usize,
) -> usize {
    let mut saved = compact_intra_turn_messages(msgs, 4);
    let needs_drop =
        msgs.len() > 6 && (estimate_messages_tokens(msgs) > drop_threshold_tokens || saved == 0);
    if needs_drop {
        let mut drop_end = msgs.len().saturating_sub(4);
        // Align `drop_end` forward to a non-tool boundary (preferring a `user` message) so we
        // never slice right between an assistant(tool_calls) and its following role="tool" replies.
        if drop_end < msgs.len() && msgs[drop_end].role == "tool" {
            if let Some(next_user) = msgs[drop_end..].iter().position(|m| m.role == "user") {
                drop_end += next_user;
            } else {
                // Walk backward to include the owning assistant(tool_calls) message.
                while drop_end > 1 && msgs[drop_end].role == "tool" {
                    drop_end -= 1;
                }
            }
        }
        if drop_end > 1 && drop_end < msgs.len() {
            let dropped_chars: usize = msgs[1..drop_end].iter().map(|m| m.content.len()).sum();
            let dropped_count = drop_end - 1;
            // Build a compact Turn Map (Session Tier 1) of dropped user turns so the model can
            // retrieve any earlier turn verbatim via `search_session` / `read_session`.
            let mut turn_map_lines: Vec<String> = Vec::new();
            let mut turn_num = 0usize;
            for m in &msgs[1..drop_end] {
                if m.role == "user" {
                    turn_num += 1;
                    if turn_map_lines.len() < 25 {
                        let preview: String = m
                            .content
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(90)
                            .collect();
                        if !preview.is_empty() {
                            turn_map_lines.push(format!("  T{turn_num}: {preview}"));
                        }
                    }
                }
            }
            let turn_map_block = if turn_map_lines.is_empty() {
                String::new()
            } else {
                let extra = if turn_num > turn_map_lines.len() {
                    format!(
                        "\n  ... ({} additional dropped turns; call read_session() for full Turn Map)",
                        turn_num - turn_map_lines.len()
                    )
                } else {
                    String::new()
                };
                format!("\nDropped Turn Map:\n{}{extra}", turn_map_lines.join("\n"))
            };
            msgs.drain(1..drop_end);
            msgs.insert(
                1,
                ChatMessage {
                    role: "user".to_string(),
                    content: format!(
                        "[Harness: context overflow — dropped {dropped_count} oldest messages (~{} est. tokens) to fit the context window. Recent messages are preserved verbatim; full history remains in sessions.db — use search_session(query) or read_session(start_turn, end_turn) to retrieve any earlier turn verbatim.{turn_map_block}]",
                        dropped_chars / 4
                    ),
                    reasoning_content: None,
                    tool_call_id: None,
                    name: None,
                    tool_calls: None,
                    images: None,
                    tir_hops: None,
                },
            );
            // Defensive pass: guarantee zero orphaned `role: "tool"` messages survive into retry.
            let _ = sanitize_tool_call_history(msgs);
            saved += dropped_chars.max(dropped_count);
        }
    }
    saved
}

/// Prefix-cache-safe completed-turn cleanup: strips prior turns' `reasoning_content`
/// and inline `images` (which inference chat templates already omit for completed turns),
/// while leaving all prior `tool` and `assistant`/`user` message content byte-for-byte
/// immutable so Barbatos/Qwen4 `conv_snap` prefix caches stay hot across turns.
/// Returns estimated tokens saved from stripped reasoning blocks.
pub fn strip_completed_turns_ephemera(history: &mut [ChatMessage]) -> u64 {
    let Some(last_user_idx) = history.iter().rposition(|m| m.role == "user") else {
        return 0;
    };
    let mut bytes_saved: u64 = 0;
    for msg in history[..last_user_idx].iter_mut() {
        if let Some(rc) = msg.reasoning_content.take() {
            if !rc.is_empty() {
                bytes_saved = bytes_saved.saturating_add(rc.len() as u64);
            }
        }
        if let Some(imgs) = msg.images.take() {
            if !imgs.is_empty() && msg.content.trim().is_empty() {
                msg.content = "[attached image omitted from prior turn]".to_string();
            }
        }
    }
    bytes_saved / 4
}

/// Same as `fold_completed_turns_history_with_todos`, returning `(folded_messages, est_tokens_saved)`
/// so outer harness KV folding is accurately reflected in RSI telemetry.
pub fn fold_completed_turns_history_with_stats(
    history: &mut [ChatMessage],
    todos: &[TodoItem],
) -> (u32, u64) {
    const FOLD_THRESHOLD_BYTES: usize = 6144;
    const KEEP_RECENT_USER_TURNS: usize = 3;
    const FOLD_HEAD_BYTES: usize = 480;
    const FOLD_TAIL_BYTES: usize = 280;

    let user_positions: Vec<usize> = history
        .iter()
        .enumerate()
        .filter_map(|(i, m)| (m.role == "user").then_some(i))
        .collect();
    let Some(&last_user_idx) = user_positions.last() else {
        return (0, 0);
    };
    // Keep tool outputs for the active turn plus the 2 preceding completed turns verbatim.
    let tool_fold_cutoff_idx = if user_positions.len() > KEEP_RECENT_USER_TURNS {
        user_positions[user_positions.len() - KEEP_RECENT_USER_TURNS]
    } else {
        0
    };

    let mut folded_count: u32 = 0;
    let mut bytes_saved: u64 = 0;
    let _ = todos; // Never mutate old prefix messages with live mutable todos (preserves KV prefix cache).
    for (idx, msg) in history[..last_user_idx].iter_mut().enumerate() {
        if let Some(rc) = msg.reasoning_content.take() {
            if !rc.is_empty() {
                bytes_saved = bytes_saved.saturating_add(rc.len() as u64);
            }
        }
        if let Some(imgs) = msg.images.take() {
            if !imgs.is_empty() && msg.content.trim().is_empty() {
                msg.content = "[attached image omitted from prior turn]".to_string();
            }
        }
        if idx < tool_fold_cutoff_idx
            && msg.role == "tool"
            && msg.content.len() > FOLD_THRESHOLD_BYTES
        {
            let orig_len = msg.content.len();
            let line_count = msg.content.lines().count();
            let tool_name = msg.name.as_deref().unwrap_or("tool");
            let head_end = msg.content.floor_char_boundary(FOLD_HEAD_BYTES);
            let tail_start = msg
                .content
                .ceil_char_boundary(orig_len.saturating_sub(FOLD_TAIL_BYTES));
            let head = &msg.content[..head_end];
            let tail = &msg.content[tail_start..];
            msg.content = format!(
                "[folded prior tool output ({tool_name}): {orig_len} bytes, {line_count} lines]\n{head}\n...\n{tail}"
            );
            bytes_saved =
                bytes_saved.saturating_add(orig_len.saturating_sub(msg.content.len()) as u64);
            folded_count += 1;
        }
    }
    (folded_count, bytes_saved / 4)
}

/// Canonicalize a JSON value with recursively sorted object keys so identical tool
/// arguments hash to the exact same string regardless of key order or whitespace.
pub(crate) fn canonical_json_string(val: &Value) -> String {
    match val {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = String::from("{");
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = serde_json::to_string(k).map(|s| out.push_str(&s));
                out.push(':');
                out.push_str(&canonical_json_string(&map[*k]));
            }
            out.push('}');
            out
        }
        Value::Array(arr) => {
            let mut out = String::from("[");
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&canonical_json_string(item));
            }
            out.push(']');
            out
        }
        other => other.to_string(),
    }
}

pub(crate) fn is_polling_tool_call(tool_name: &str, args: &Value) -> bool {
    if matches!(
        tool_name,
        "mcp__fleet__fleet_message_status" | "bg_task" | "job" | "subagent"
    ) {
        if tool_name == "mcp__fleet__fleet_message_status" {
            return true;
        }
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        return matches!(
            action.as_str(),
            "wait" | "inspect" | "poll" | "logs" | "status" | "list"
        );
    }
    false
}

/// Per-turn tool-call doom-loop circuit breaker.
///
/// Catches identical `(tool, canonical_args)` repetition streaks and identical
/// consecutive tool-error streaks, short-circuits redundant executions, suppresses
/// repeatedly-stuck tools from the schema sent on subsequent rounds, and forces a
/// clean wrap-up reply if a model refuses to break out of a loop.
#[derive(Debug, Default)]
pub(crate) struct ToolLoopGuard {
    last_call_sig: Option<String>,
    consecutive_same_call: usize,
    total_call_counts: HashMap<String, usize>,
    recent_sigs: std::collections::VecDeque<String>,
    per_tool_error_streaks: HashMap<String, (String, usize)>,
    recent_preambles: std::collections::VecDeque<String>,
    tool_trip_counts: HashMap<String, usize>,
    pub(crate) suppressed_tools: std::collections::HashSet<String>,
    total_trips: usize,
}

impl ToolLoopGuard {
    const CONSECUTIVE_CALL_LIMIT: usize = 3;
    const TOTAL_SAME_CALL_LIMIT: usize = 3;
    const POLLING_CONSECUTIVE_LIMIT: usize = 12;
    const CONSECUTIVE_ERROR_LIMIT: usize = 3;
    const MAX_TOTAL_TRIPS: usize = 4;
    const RECENT_SIG_WINDOW: usize = 20;

    pub(crate) fn is_mutating_sig(sig: &str) -> bool {
        sig.starts_with("edit_file::")
            || sig.starts_with("write_file::")
            || sig.starts_with("apply_verified_diff::")
    }

    /// Detect repeating multi-tool cycles of period 2..=4 (e.g. `A,B,C,A,B,C`) in `recent_sigs`.
    pub(crate) fn detect_recent_cycle(&self) -> Option<usize> {
        let n = self.recent_sigs.len();
        for p in 2..=4 {
            if n < 2 * p {
                continue;
            }
            let mut matched = true;
            for i in 0..p {
                if self.recent_sigs[n - p + i] != self.recent_sigs[n - 2 * p + i] {
                    matched = false;
                    break;
                }
            }
            if matched {
                return Some(p);
            }
        }
        None
    }

    /// Check whether this tool call should be short-circuited BEFORE execution.
    /// Returns `Some(synthetic_message)` when blocked.
    pub(crate) fn check_before_exec(&mut self, tool_name: &str, args: &Value) -> Option<String> {
        let canon_args = canonical_json_string(args);
        let sig = format!("{tool_name}::{canon_args}");
        let polling = is_polling_tool_call(tool_name, args);

        if self.last_call_sig.as_deref() == Some(sig.as_str()) {
            self.consecutive_same_call += 1;
        } else {
            self.last_call_sig = Some(sig.clone());
            self.consecutive_same_call = 1;
        }
        if self.recent_sigs.len() >= Self::RECENT_SIG_WINDOW {
            self.recent_sigs.pop_front();
        }
        self.recent_sigs.push_back(sig.clone());

        let total = self.total_call_counts.entry(sig).or_insert(0);
        *total += 1;
        let total_hits = *total;

        let already_suppressed = self.suppressed_tools.contains(tool_name);
        let consec_limit = if polling {
            Self::POLLING_CONSECUTIVE_LIMIT
        } else {
            Self::CONSECUTIVE_CALL_LIMIT
        };
        let total_limit = if polling {
            Self::POLLING_CONSECUTIVE_LIMIT + 4
        } else {
            Self::TOTAL_SAME_CALL_LIMIT
        };
        let cycle_period = if polling {
            None
        } else {
            self.detect_recent_cycle()
        };

        let tripped = already_suppressed
            || self.consecutive_same_call >= consec_limit
            || total_hits >= total_limit
            || cycle_period.is_some();

        if !tripped {
            return None;
        }

        self.total_trips += 1;
        let trips_for_tool = self
            .tool_trip_counts
            .entry(tool_name.to_string())
            .or_insert(0);
        *trips_for_tool += 1;
        if *trips_for_tool >= 2 {
            self.suppressed_tools.insert(tool_name.to_string());
        }

        if let Some(p) = cycle_period {
            return Some(format!(
                "[HARNESS LOOP GUARD: Blocked repeating {p}-step tool call cycle involving `{tool_name}`. \
                 STOP repeating the same command sequence — it will not produce new information. \
                 Switch to a different approach or answer the user directly with what you have.]"
            ));
        }

        Some(format!(
            "[HARNESS LOOP GUARD: Blocked repeated call #{total_hits} to `{tool_name}` with identical arguments. \
             STOP calling `{tool_name}` — it will not produce new information. \
             Either switch to a different tool (`read_file`, `search_files`, `list_dir`, `terminal`, etc.) to make progress, \
             or answer the user directly with what you have.]"
        ))
    }

    /// Record a malformed or truncated tool-call JSON argument error so repeated broken
    /// calls cannot bypass the loop guard and spin for all `max_tool_rounds`.
    pub(crate) fn record_malformed_call(&mut self, tool_name: &str) {
        self.total_trips += 1;
        let trips_for_tool = self
            .tool_trip_counts
            .entry(tool_name.to_string())
            .or_insert(0);
        *trips_for_tool += 1;
        if *trips_for_tool >= 3 {
            self.suppressed_tools.insert(tool_name.to_string());
        }
    }

    /// Detect when the model repeats the exact same assistant preamble text across
    /// consecutive tool rounds (e.g. Qwen4 repeating a 175-char intro on every turn).
    pub(crate) fn note_assistant_preamble(&mut self, content: &str) -> bool {
        let norm: String = content
            .trim()
            .chars()
            .take(200)
            .collect::<String>()
            .to_ascii_lowercase();
        if norm.len() < 40 {
            return false;
        }
        let prev_matches = self.recent_preambles.iter().filter(|p| *p == &norm).count();
        if self.recent_preambles.len() >= 8 {
            self.recent_preambles.pop_front();
        }
        self.recent_preambles.push_back(norm);
        if prev_matches >= 2 {
            self.total_trips += 1;
            return true;
        }
        false
    }

    /// Record tool execution result so identical consecutive errors also trip the breaker
    /// (even if arguments varied slightly or unrelated read tools ran in between).
    pub(crate) fn record_after_exec(
        &mut self,
        tool_name: &str,
        ok: bool,
        output: &str,
    ) -> Option<String> {
        if ok {
            // Reset repeat counters for verification/read commands after successful file edits
            // so iterative edit->test cycles (5+ cargo test runs) are never falsely blocked,
            // while keeping edit-call signatures so A->B->A edit oscillations are still caught.
            if matches!(
                tool_name,
                "edit_file" | "write_file" | "apply_verified_diff"
            ) {
                self.total_call_counts
                    .retain(|sig, _| Self::is_mutating_sig(sig));
                self.recent_sigs.retain(|sig| Self::is_mutating_sig(sig));
                // Re-enable previously suppressed non-mutating verification tools (e.g. `terminal`
                // after 3 failed `cargo test` runs) once a real file edit has changed workspace state.
                self.suppressed_tools.retain(|name| {
                    matches!(
                        name.as_str(),
                        "edit_file" | "write_file" | "apply_verified_diff"
                    )
                });
                self.per_tool_error_streaks.retain(|name, _| {
                    matches!(
                        name.as_str(),
                        "edit_file" | "write_file" | "apply_verified_diff"
                    )
                });
                self.consecutive_same_call = 0;
                self.last_call_sig = None;
            }
            self.per_tool_error_streaks.remove(tool_name);
            return None;
        }
        let err_norm: String = output
            .trim()
            .chars()
            .take(140)
            .collect::<String>()
            .to_ascii_lowercase();
        let err_sig = format!("{tool_name}::{err_norm}");
        let streak = match self.per_tool_error_streaks.get_mut(tool_name) {
            Some((prev_sig, count)) if prev_sig == &err_sig => {
                *count += 1;
                *count
            }
            _ => {
                self.per_tool_error_streaks
                    .insert(tool_name.to_string(), (err_sig, 1));
                1
            }
        };

        if streak >= Self::CONSECUTIVE_ERROR_LIMIT {
            self.total_trips += 1;
            let trips_for_tool = self
                .tool_trip_counts
                .entry(tool_name.to_string())
                .or_insert(0);
            *trips_for_tool += 1;
            self.suppressed_tools.insert(tool_name.to_string());
            return Some(format!(
                "\n\n[HARNESS LOOP GUARD: `{tool_name}` has failed with the same error {} times in a row and is now disabled for the rest of this turn. \
                 Switch to a different tool or respond directly to the user.]",
                streak
            ));
        }
        None
    }

    pub(crate) fn should_force_wrap_up(&self) -> bool {
        self.total_trips >= Self::MAX_TOTAL_TRIPS
    }

    pub(crate) fn filter_tools(&self, base_tools: &[Value]) -> Option<Vec<Value>> {
        if self.suppressed_tools.is_empty() {
            return None;
        }
        Some(
            base_tools
                .iter()
                .filter(|t| {
                    t.pointer("/function/name")
                        .and_then(|v| v.as_str())
                        .map(|n| !self.suppressed_tools.contains(n))
                        .unwrap_or(true)
                })
                .cloned()
                .collect(),
        )
    }
}

pub use modesty_llm::stream_helpers::{
    clean_generated_session_title, decode_partial_json_string, detect_stream_repetition_loop,
    extract_live_html_draft,
};

#[cfg(test)]
mod compaction_tests {
    use super::*;
    use serde_json::json;

    fn mk_msg(role: &str, content: &str, tool_calls: Option<Value>) -> ChatMessage {
        ChatMessage {
            role: role.to_string(),
            content: content.to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls,
            images: None,
            tir_hops: None,
        }
    }

    #[test]
    fn compact_intra_turn_trims_oversized_tool_call_arguments_preserving_valid_json_and_tail() {
        let big_body = format!("HEADER_START_{}_FOOTER_END", "x".repeat(12_000));
        let recent_body = format!("RECENT_START_{}_RECENT_END", "y".repeat(6_000));

        let old_tc = json!([{
            "id": "call_old_write",
            "type": "function",
            "function": {
                "name": "write_file",
                "arguments": serde_json::to_string(&json!({
                    "path": "/tmp/report.html",
                    "content": big_body,
                })).unwrap()
            }
        }]);
        let recent_tc = json!([{
            "id": "call_recent_write",
            "type": "function",
            "function": {
                "name": "write_file",
                "arguments": serde_json::to_string(&json!({
                    "path": "/tmp/recent.md",
                    "content": recent_body,
                })).unwrap()
            }
        }]);

        let mut msgs = vec![
            mk_msg("system", "system prompt", None),
            mk_msg("user", "write the report", None),
            mk_msg("assistant", "", Some(old_tc)),
            mk_msg("tool", "wrote /tmp/report.html", None),
            mk_msg("assistant", "done", None),
            mk_msg("user", "now write recent", None),
            mk_msg("assistant", "", Some(recent_tc)),
            mk_msg("tool", "wrote /tmp/recent.md", None),
        ];

        let before_tokens = estimate_messages_tokens(&msgs);
        let saved = compact_intra_turn_messages(&mut msgs, 3);
        let after_tokens = estimate_messages_tokens(&msgs);

        assert!(
            saved > 10_000,
            "expected >10KB saved from old write_file args, got {saved}"
        );
        assert!(after_tokens < before_tokens);

        // Old write_file call keeps id, name, path, and valid JSON arguments, with compacted content.
        let compacted_args_raw = msgs[2]
            .tool_calls
            .as_ref()
            .unwrap()
            .pointer("/0/function/arguments")
            .and_then(|v| v.as_str())
            .unwrap();
        let parsed: Value = serde_json::from_str(compacted_args_raw)
            .expect("compacted tool_calls arguments must remain valid JSON");
        assert_eq!(parsed["path"], "/tmp/report.html");
        let c = parsed["content"].as_str().unwrap();
        assert!(c.starts_with("HEADER_START_"));
        assert!(c.ends_with("_FOOTER_END"));
        assert!(c.contains("compacted"));
        assert!(c.len() < 1_000);

        // Tail message (within keep_tail = 3) must remain verbatim.
        let recent_args_raw = msgs[6]
            .tool_calls
            .as_ref()
            .unwrap()
            .pointer("/0/function/arguments")
            .and_then(|v| v.as_str())
            .unwrap();
        let recent_parsed: Value = serde_json::from_str(recent_args_raw).unwrap();
        assert_eq!(
            recent_parsed["content"].as_str().unwrap().len(),
            recent_body.len()
        );
    }

    #[test]
    fn compact_messages_on_overflow_emits_turn_map_and_retrieval_pointer() {
        let mut msgs = vec![mk_msg("system", "sys", None)];
        for i in 1..=6 {
            msgs.push(mk_msg(
                "user",
                &format!("Turn {i} topic: decision alpha_{i} {}", "z".repeat(400)),
                None,
            ));
            msgs.push(mk_msg(
                "assistant",
                &format!("Reply {i}: confirmed {}", "q".repeat(400)),
                None,
            ));
        }
        let saved = compact_messages_on_overflow(&mut msgs, 200);
        assert!(saved > 0);
        assert_eq!(msgs.len(), 6); // system + overflow marker + last 4 verbatim
        let marker = &msgs[1].content;
        assert!(marker.contains("Dropped Turn Map:"));
        assert!(marker.contains("T1: Turn 1 topic: decision alpha_1"));
        assert!(marker.contains("search_session(query)"));
        assert!(marker.contains("read_session(start_turn, end_turn)"));
    }

    #[test]
    fn compact_messages_on_overflow_drops_below_200k_and_never_orphans_tool_messages() {
        // Simulates a 64K-context local model hitting overflow with compact short messages
        // where in-place trimming saves 0 chars and the 4-message tail starts with role="tool".
        let mut msgs = vec![mk_msg("system", "sys", None)];
        for i in 1..=3 {
            msgs.push(mk_msg("user", &format!("turn {i}"), None));
            let tc = json!([{
                "id": format!("call_{i}"),
                "type": "function",
                "function": { "name": "read_file", "arguments": "{\"path\":\"a.rs\"}" }
            }]);
            msgs.push(mk_msg("assistant", "", Some(tc)));
            msgs.push(ChatMessage {
                role: "tool".to_string(),
                content: format!("ok {i}"),
                reasoning_content: None,
                tool_call_id: Some(format!("call_{i}")),
                name: Some("read_file".to_string()),
                tool_calls: None,
                images: None,
                tir_hops: None,
            });
            msgs.push(mk_msg("assistant", &format!("done {i}"), None));
        }
        // Tail ends with: assistant(tc3), tool(call_3), assistant(done 3), user("next")
        // Actually add one more user so tail of 4 starts at tool(call_3).
        msgs.push(mk_msg("user", "next question", None));
        msgs.push(mk_msg("assistant", "thinking", None));
        let saved = compact_messages_on_overflow(&mut msgs, 200_000);
        assert!(saved > 0, "must drop oldest messages even below 200K when trim saved 0");
        // Ensure zero orphaned tool messages remain anywhere in compacted history.
        let mut active_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        for m in &msgs {
            if m.role == "assistant" {
                active_ids.clear();
                if let Some(arr) = m.tool_calls.as_ref().and_then(|v| v.as_array()) {
                    for tc in arr {
                        if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                            active_ids.insert(id.to_string());
                        }
                    }
                }
            } else if m.role == "tool" {
                let tid = m.tool_call_id.as_deref().unwrap_or("");
                assert!(
                    active_ids.contains(tid),
                    "orphan tool message survived compaction: {tid}"
                );
            } else {
                active_ids.clear();
            }
        }
    }

    #[test]
    fn loop_guard_reenables_suppressed_terminal_after_successful_edit() {
        let mut guard = ToolLoopGuard::default();
        for _ in 0..3 {
            let _ = guard.record_after_exec("terminal", false, "error[E0425]: cannot find value");
        }
        let tools = vec![
            json!({"type":"function","function":{"name":"terminal"}}),
            json!({"type":"function","function":{"name":"edit_file"}}),
        ];
        let filtered = guard.filter_tools(&tools).expect("terminal should be suppressed");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0]["function"]["name"], "edit_file");

        // After a real file edit succeeds, terminal must be unlocked for re-testing.
        assert!(guard.record_after_exec("edit_file", true, "edited a.rs").is_none());
        assert!(guard.filter_tools(&tools).is_none());
    }

    #[test]
    fn repetition_loop_guard_ignores_markdown_dividers_and_catches_real_loops() {
        let md_table = format!(
            "Here is the summary:\n\n| Col A | Col B |\n|{}|{}|\n| ok | ok |\n",
            "-".repeat(80),
            "-".repeat(80)
        );
        assert!(
            detect_stream_repetition_loop(&md_table).is_none(),
            "markdown table divider must not trip stream loop guard"
        );
        let real_loop = format!("Intro text here. {}", "error ".repeat(30));
        assert!(
            detect_stream_repetition_loop(&real_loop).is_some(),
            "real word repetition loop must still trip guard"
        );
    }
}
