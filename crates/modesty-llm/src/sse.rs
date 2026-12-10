use std::borrow::Cow;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::types::{ChatMessage, ToolCall};

#[derive(Serialize)]
pub(crate) struct StreamOptionsPayload {
    pub(crate) include_usage: bool,
}

fn slice_is_empty<T>(s: &[T]) -> bool {
    s.is_empty()
}

#[derive(Serialize)]
pub(crate) struct ChatCompletionPayload<'a> {
    pub(crate) model: &'a str,
    pub(crate) messages: &'a [ChatMessage],
    #[serde(skip_serializing_if = "slice_is_empty")]
    pub(crate) tools: &'a [Value],
    pub(crate) stream: bool,
    pub(crate) stream_options: StreamOptionsPayload,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) top_k: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) min_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) presence_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reasoning_effort: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reasoning_budget: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reasoning_budget_tokens: Option<u32>,
}

#[derive(Deserialize)]
pub(crate) struct SsePromptTokenDetails {
    pub(crate) cached_tokens: Option<u64>,
}

#[derive(Deserialize)]
pub(crate) struct SseCompletionTokenDetails {
    pub(crate) reasoning_tokens: Option<u64>,
}

#[derive(Deserialize)]
pub(crate) struct SseUsage {
    pub(crate) prompt_tokens: Option<u64>,
    pub(crate) completion_tokens: Option<u64>,
    pub(crate) cached_prompt_tokens: Option<u64>,
    /// Anthropic-style prompt cache read count surfaced by some OpenRouter/Nous gateways.
    #[serde(default)]
    pub(crate) cache_read_input_tokens: Option<u64>,
    pub(crate) reasoning_tokens: Option<u64>,
    /// Total tokens across the request. Used as a fallback when Gemini omits itemized
    /// `completion_tokens_details.reasoning_tokens` (MOD-50 section 7).
    #[serde(default)]
    pub(crate) total_tokens: Option<u64>,
    pub(crate) prompt_tokens_details: Option<SsePromptTokenDetails>,
    pub(crate) completion_tokens_details: Option<SseCompletionTokenDetails>,
    pub(crate) kiln_loop_passes: Option<u64>,
    pub(crate) kiln_overlay_id: Option<u32>,
    pub(crate) kiln_loop_mode: Option<String>,
}

#[derive(Deserialize)]
pub struct SseFunctionDelta<'a> {
    #[serde(borrow, default)]
    pub name: Option<Cow<'a, str>>,
    #[serde(default)]
    pub arguments: Option<Value>,
}

#[derive(Deserialize)]
pub struct SseToolCallDelta<'a> {
    pub index: Option<usize>,
    #[serde(borrow, default)]
    pub id: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    pub function: Option<SseFunctionDelta<'a>>,
    #[serde(default)]
    pub extra_content: Option<Value>,
    #[serde(default)]
    pub thought_signature: Option<Value>,
}

#[derive(Deserialize)]
pub(crate) struct SseDelta<'a> {
    #[serde(borrow, default)]
    pub(crate) reasoning_content: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    pub(crate) reasoning: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    pub(crate) content: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    pub(crate) tool_calls: Option<Vec<SseToolCallDelta<'a>>>,
}

#[derive(Deserialize)]
pub(crate) struct SseChoice<'a> {
    #[serde(borrow, default)]
    pub(crate) delta: Option<SseDelta<'a>>,
    #[serde(borrow, default)]
    pub(crate) finish_reason: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
pub(crate) struct SseChunk<'a> {
    #[serde(default)]
    pub(crate) usage: Option<SseUsage>,
    #[serde(borrow, default)]
    pub(crate) choices: Option<Vec<SseChoice<'a>>>,
    /// Inline mid-stream provider error envelope delivered over HTTP 200 SSE
    /// (e.g. OpenRouter / Nous / Gemini `data: {"error": {"code": 502, "message": "..."}}`).
    #[serde(default)]
    pub(crate) error: Option<Value>,
}

/// Assemble a streamed OpenAI-style tool-call delta (potentially interleaved across parallel
/// calls by `index`) into `tc_acc`. Returns `(slot_index, name_just_arrived, args_len,
/// entry_name, updated_args_if_changed)`.
pub fn accumulate_tool_call_delta(
    tc_acc: &mut BTreeMap<usize, ToolCall>,
    fallback_idx: usize,
    item: SseToolCallDelta<'_>,
) -> (usize, bool, usize, String, Option<String>) {
    let idx = if let Some(explicit) = item.index {
        explicit
    } else if let Some(cid) = item.id.as_deref().filter(|s| !s.is_empty()) {
        if let Some((&existing, _)) = tc_acc.iter().find(|(_, tc)| tc.id == cid) {
            existing
        } else {
            tc_acc
                .keys()
                .next_back()
                .map(|k| k + 1)
                .unwrap_or(fallback_idx)
        }
    } else if item
        .function
        .as_ref()
        .and_then(|f| f.name.as_deref())
        .is_some_and(|n| !n.is_empty())
        && tc_acc
            .values()
            .next_back()
            .is_some_and(|tc| !tc.name.is_empty())
    {
        tc_acc
            .keys()
            .next_back()
            .map(|k| k + 1)
            .unwrap_or(fallback_idx)
    } else {
        tc_acc.keys().next_back().copied().unwrap_or(fallback_idx)
    };

    let entry = tc_acc.entry(idx).or_insert_with(|| ToolCall {
        id: String::new(),
        name: String::new(),
        arguments: String::new(),
        extra_content: None,
    });

    if let Some(id) = item.id {
        if !id.is_empty() {
            entry.id = id.into_owned();
        }
    }

    // Preserve any non-empty provider extra_content (e.g. Gemini thought_signature on idx 0)
    // without letting follow-up empty `{}` / `null` / signature-less `{"google":{}}` chunks overwrite it.
    if let Some(extra) = item.extra_content {
        let non_empty = match &extra {
            Value::Null => false,
            Value::Object(m) => !m.is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::String(s) => !s.trim().is_empty(),
            _ => true,
        };
        let existing_has_sig = entry
            .extra_content
            .as_ref()
            .and_then(|v| {
                v.get("google")
                    .and_then(|g| g.get("thought_signature"))
                    .or_else(|| v.get("thought_signature"))
                    .and_then(|s| s.as_str())
            })
            .is_some_and(|s| !s.trim().is_empty());
        let incoming_has_sig = extra
            .get("google")
            .and_then(|g| g.get("thought_signature"))
            .or_else(|| extra.get("thought_signature"))
            .and_then(|s| s.as_str())
            .is_some_and(|s| !s.trim().is_empty());
        if non_empty && (!existing_has_sig || incoming_has_sig) {
            entry.extra_content = Some(extra);
        }
    } else if let Some(sig) = item.thought_signature {
        let non_empty = match &sig {
            Value::Null => false,
            Value::String(s) => !s.trim().is_empty(),
            _ => true,
        };
        if non_empty {
            entry.extra_content = Some(json!({ "google": { "thought_signature": sig } }));
        }
    }

    let mut name_just_arrived = false;
    let mut updated_args: Option<String> = None;
    if let Some(func) = item.function {
        if let Some(name) = func.name {
            let was_empty = entry.name.is_empty();
            entry.name.push_str(&name);
            if was_empty && !entry.name.is_empty() {
                name_just_arrived = true;
            }
        }
        if let Some(args_val) = func.arguments {
            match args_val {
                Value::String(s) => entry.arguments.push_str(&s),
                Value::Null => {}
                other => entry.arguments.push_str(&other.to_string()),
            }
            updated_args = Some(entry.arguments.clone());
        }
    }

    let args_len = entry.arguments.len();
    let entry_name = entry.name.clone();
    (idx, name_just_arrived, args_len, entry_name, updated_args)
}
