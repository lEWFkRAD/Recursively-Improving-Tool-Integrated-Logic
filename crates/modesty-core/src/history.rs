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
            "[Harness note: your previous step ended after thinking without producing a visible reply or an outer tool call following the tool result above. Accept the tool output as-is, adjust your plan briefly, and either call a different outer tool now or write a concise reply directly.]".to_string()
        } else if had_reasoning {
            "[Harness note: your previous step ended after thinking without producing a visible reply or an outer tool call (e.g. a reasoning cycle or cutoff). Do not repeat stalled inline reads; either call a standard outer tool (such as terminal, read_file, or write_file) now, or output your final answer directly.]".to_string()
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

/// Compact earlier tool outputs and long messages in-place while preserving the system prompt
/// (index 0) and the last `keep_tail` messages verbatim. Returns approximate characters saved.
pub(crate) fn compact_intra_turn_messages(msgs: &mut [ChatMessage], keep_tail: usize) -> usize {
    let cutoff = msgs.len().saturating_sub(keep_tail);
    let mut saved_chars = 0usize;
    for msg in msgs.iter_mut().take(cutoff).skip(1) {
        if let Some(r) = msg.reasoning_content.take() {
            saved_chars += r.len();
        }
        if msg.role == "tool" && msg.content.len() > 800 {
            let old_len = msg.content.len();
            let head_end = msg.content.floor_char_boundary(360.min(old_len));
            let tail_start = msg.content.ceil_char_boundary(old_len.saturating_sub(240));
            let head = &msg.content[..head_end];
            let tail = &msg.content[tail_start..];
            let compacted = format!(
                "{head}\n... [compacted {old_len} chars from earlier round to stay within context window] ...\n{tail}"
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
                "{head}\n... [compacted {old_len} chars from earlier message to stay within context window] ...\n{tail}"
            );
            saved_chars += old_len.saturating_sub(compacted.len());
            msg.content = compacted;
        }
    }
    saved_chars
}

/// Emergency context-overflow compaction shared between main turns and subagents:
/// first trims earlier messages in-place, and if the history still exceeds `drop_threshold_tokens`
/// drops the oldest non-system messages while preserving the last 4 messages verbatim.
pub(crate) fn compact_messages_on_overflow(
    msgs: &mut Vec<ChatMessage>,
    drop_threshold_tokens: usize,
) -> usize {
    let mut saved = compact_intra_turn_messages(msgs, 4);
    if estimate_messages_tokens(msgs) > drop_threshold_tokens && msgs.len() > 6 {
        let drop_end = msgs.len().saturating_sub(4);
        if drop_end > 1 {
            let dropped_chars: usize = msgs[1..drop_end].iter().map(|m| m.content.len()).sum();
            let dropped_count = drop_end - 1;
            msgs.drain(1..drop_end);
            msgs.insert(
                1,
                ChatMessage {
                    role: "user".to_string(),
                    content: format!(
                        "[Harness: context overflow — dropped {dropped_count} oldest messages (~{} est. tokens) to fit the context window. Recent messages are preserved verbatim; earlier detail was in those dropped messages.]",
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
            saved += dropped_chars;
        }
    }
    saved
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

/// Detect degenerate consecutive text repetition inside a live SSE stream (`content` or `reasoning`).
/// Returns `Some(trim_to_byte_len)` keeping at most 1 copy of the repeating unit when a block of
/// 16..=400 bytes (with >= 12 non-whitespace bytes) repeats >= 4 consecutive times, OR when a short
/// unit (1..=15 bytes) repeats consecutively across >= 64 bytes.
pub(crate) fn detect_stream_repetition_loop(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let n = bytes.len();
    if n < 128 {
        return None;
    }
    let window_start = n.saturating_sub(2400);
    let tail = &bytes[window_start..];
    let tn = tail.len();

    // 1. Short-unit repetition (1..=15 bytes) spanning >= 64 bytes (e.g. "aaaa...", "the the the...")
    for p in 1..=15usize {
        let reps = 64usize.div_ceil(p).max(8);
        let span = p * reps;
        if tn < span {
            continue;
        }
        let unit = &tail[tn - p..];
        if unit.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        if (1..reps).all(|k| &tail[tn - (k + 1) * p..tn - k * p] == unit) {
            let mut keep = n - span + p;
            while keep < n && !text.is_char_boundary(keep) {
                keep += 1;
            }
            return Some(keep);
        }
    }

    // 2. Sentence/paragraph repetition (16..=400 bytes) repeated 4 consecutive times
    let max_p = 400usize.min(tn / 4);
    for p in 16..=max_p {
        let span = p * 4;
        let unit = &tail[tn - p..];
        let non_ws = unit.iter().filter(|b| !b.is_ascii_whitespace()).count();
        if non_ws < 12 {
            continue;
        }
        if &tail[tn - 2 * p..tn - p] == unit
            && &tail[tn - 3 * p..tn - 2 * p] == unit
            && &tail[tn - 4 * p..tn - 3 * p] == unit
        {
            let mut keep = n - span + p;
            while keep < n && !text.is_char_boundary(keep) {
                keep += 1;
            }
            return Some(keep);
        }
    }
    None
}

/// Sanitize a raw LLM-generated session title: strip any leaked `<think>` block, keep only the
/// first non-empty line, drop common prefixes (`Title:`), quotes/markdown, and trailing punctuation,
/// and bound length cleanly on a word boundary.
pub fn clean_generated_session_title(raw: &str) -> Option<String> {
    let mut text = raw.trim();
    if let Some(end_think) = text.rfind("</think>") {
        text = text[end_think + "</think>".len()..].trim();
    }
    let first_line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut s = first_line.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '*' | '_' | '#'));
    s = s.trim();
    for prefix in [
        "Title:", "title:", "Session:", "Thread:", "Subject:", "- ", "• ",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
        }
    }
    s = s.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '*' | '_'));
    s = s.trim_end_matches(['.', ':', ';', '!', ',']);
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() < 2 {
        return None;
    }
    const MAX_CHARS: usize = 56;
    if collapsed.chars().count() <= MAX_CHARS {
        return Some(collapsed);
    }
    let mut clipped = String::with_capacity(MAX_CHARS);
    for word in collapsed.split_whitespace() {
        let add = if clipped.is_empty() {
            word.chars().count()
        } else {
            word.chars().count() + 1
        };
        if clipped.chars().count() + add > MAX_CHARS {
            break;
        }
        if !clipped.is_empty() {
            clipped.push(' ');
        }
        clipped.push_str(word);
    }
    if clipped.chars().count() < 2 {
        Some(collapsed.chars().take(MAX_CHARS).collect())
    } else {
        Some(clipped)
    }
}

/// Decode a JSON string literal starting just after its opening `"`, stopping cleanly even if the
/// buffer is truncated mid-string or mid-escape (for streaming tool-call argument previews).
pub(crate) fn decode_partial_json_string(
    raw: &str,
    start_after_quote: usize,
) -> (String, usize, bool) {
    let bytes = raw.as_bytes();
    let mut out = String::new();
    let mut i = start_after_quote;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            return (out, i + 1, true);
        }
        if b == b'\\' {
            if i + 1 >= bytes.len() {
                return (out, i, false);
            }
            let esc = bytes[i + 1];
            match esc {
                b'"' => {
                    out.push('"');
                    i += 2;
                }
                b'\\' => {
                    out.push('\\');
                    i += 2;
                }
                b'/' => {
                    out.push('/');
                    i += 2;
                }
                b'n' => {
                    out.push('\n');
                    i += 2;
                }
                b'r' => {
                    out.push('\r');
                    i += 2;
                }
                b't' => {
                    out.push('\t');
                    i += 2;
                }
                b'b' => {
                    out.push('\u{0008}');
                    i += 2;
                }
                b'f' => {
                    out.push('\u{000C}');
                    i += 2;
                }
                b'u' => {
                    if i + 6 > bytes.len() {
                        return (out, i, false);
                    }
                    let hex = std::str::from_utf8(&bytes[i + 2..i + 6]).ok();
                    let code = hex.and_then(|h| u16::from_str_radix(h, 16).ok());
                    if let Some(u1) = code {
                        if (0xD800..=0xDBFF).contains(&u1) {
                            if i + 12 > bytes.len() {
                                return (out, i, false);
                            }
                            if bytes[i + 6] == b'\\' && bytes[i + 7] == b'u' {
                                if let Some(u2) = std::str::from_utf8(&bytes[i + 8..i + 12])
                                    .ok()
                                    .and_then(|h| u16::from_str_radix(h, 16).ok())
                                {
                                    if (0xDC00..=0xDFFF).contains(&u2) {
                                        let cp = 0x10000
                                            + (((u1 as u32 - 0xD800) << 10) | (u2 as u32 - 0xDC00));
                                        if let Some(ch) = char::from_u32(cp) {
                                            out.push(ch);
                                        }
                                        i += 12;
                                        continue;
                                    }
                                }
                            }
                            i += 6;
                        } else {
                            if let Some(ch) = char::from_u32(u1 as u32) {
                                out.push(ch);
                            }
                            i += 6;
                        }
                    } else {
                        i += 2;
                    }
                }
                other => {
                    // Advance across full UTF-8 char after backslash so `raw[i..]` never lands mid-codepoint.
                    if let Some(ch) = raw[i + 1..].chars().next() {
                        out.push(ch);
                        i += 1 + ch.len_utf8();
                    } else {
                        out.push(other as char);
                        i += 2;
                    }
                }
            }
            continue;
        }
        if let Some(ch) = raw[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    (out, i, false)
}

/// Scan top-level string fields of a partial JSON object (`{"path":"...","content":"...`)
/// without falsely matching keys nested inside string values.
fn extract_top_level_partial_json_strings(raw: &str) -> Vec<(String, String, bool)> {
    let bytes = raw.as_bytes();
    let mut fields = Vec::new();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'{' {
        return fields;
    }
    i += 1;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'}' {
            break;
        }
        if bytes[i] != b'"' {
            break;
        }
        let (key, next_i, closed) = decode_partial_json_string(raw, i + 1);
        i = next_i;
        if !closed {
            break;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b':' {
            break;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'"' {
            let (val, val_next, val_closed) = decode_partial_json_string(raw, i + 1);
            fields.push((key, val, val_closed));
            i = val_next;
            if !val_closed {
                break;
            }
        } else {
            // Skip primitive / nested value cleanly until next top-level comma or closing brace.
            let mut depth = 0i32;
            let mut in_str = false;
            let mut esc = false;
            while i < bytes.len() {
                let b = bytes[i];
                if in_str {
                    if esc {
                        esc = false;
                    } else if b == b'\\' {
                        esc = true;
                    } else if b == b'"' {
                        in_str = false;
                    }
                } else {
                    match b {
                        b'"' => in_str = true,
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            if depth == 0 {
                                break;
                            }
                            depth -= 1;
                        }
                        b',' if depth == 0 => break,
                        _ => {}
                    }
                }
                i += 1;
            }
        }
    }
    fields
}

/// Extract an incremental HTML/SVG preview while a file-writing tool call is still streaming.
pub fn extract_live_html_draft(tool: &str, raw_args: &str) -> Option<(Option<String>, String)> {
    const MAX_PREVIEW_BYTES: usize = 256 * 1024;
    if !matches!(tool, "write_file" | "create_file" | "write") {
        return None;
    }
    let fields = extract_top_level_partial_json_strings(raw_args);
    let mut path: Option<String> = None;
    let mut content: Option<String> = None;
    for (k, v, closed) in fields {
        if path.is_none()
            && closed
            && matches!(k.as_str(), "path" | "file_path" | "filename" | "file")
        {
            let t = v.trim();
            if !t.is_empty() {
                path = Some(t.to_string());
            }
        } else if content.is_none() && matches!(k.as_str(), "content" | "html" | "text") {
            content = Some(v);
        }
    }
    let html = content?;
    if html.len() < 48 || html.len() > MAX_PREVIEW_BYTES {
        return None;
    }
    let path_is_html = path
        .as_deref()
        .map(|p| {
            let low = p.to_ascii_lowercase();
            low.ends_with(".html") || low.ends_with(".htm") || low.ends_with(".svg")
        })
        .unwrap_or(false);
    let trimmed = html.trim_start();
    let head = trimmed[..trimmed.floor_char_boundary(trimmed.len().min(32))].to_ascii_lowercase();
    let content_is_html = head.starts_with("<!doctype html")
        || head.starts_with("<html")
        || head.starts_with("<svg")
        || head.starts_with("<head")
        || head.starts_with("<style")
        || head.starts_with("<body");
    if !path_is_html && !content_is_html {
        return None;
    }
    Some((path, html))
}

#[cfg(test)]
mod live_html_draft_tests {
    use super::extract_live_html_draft;

    #[test]
    fn extracts_partial_streaming_write_file_html() {
        let partial = r#"{"path":"/home/jeffrey-watts/Documents/tamales.html","content":"<!DOCTYPE html>\n<html><head><style>body{background:#111;color:#fff;}</style></head><body><h1>How Tamales"#;
        let (path, html) =
            extract_live_html_draft("write_file", partial).expect("should extract draft");
        assert_eq!(
            path.as_deref(),
            Some("/home/jeffrey-watts/Documents/tamales.html")
        );
        assert!(html.starts_with("<!DOCTYPE html>\n<html>"));
        assert!(html.ends_with("<h1>How Tamales"));
    }

    #[test]
    fn ignores_non_html_write_file() {
        let partial = r#"{"path":"/tmp/app.rs","content":"fn main() { println!(\"hello world from rust code\"); }"}"#;
        assert!(extract_live_html_draft("write_file", partial).is_none());
    }

    #[test]
    fn handles_content_before_path_and_incomplete_escape() {
        let partial = r#"{"content":"<!doctype html>\n<html><body><h1>Live Build \u0026 Preview</h1><p>Streaming\"#;
        let (path, html) =
            extract_live_html_draft("write_file", partial).expect("should extract html");
        assert_eq!(path, None);
        assert!(html.contains("Live Build & Preview"));
        assert!(html.ends_with("<p>Streaming"));
    }
}
