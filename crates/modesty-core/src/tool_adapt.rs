//! Tool, schema, message, and prompt adaptation for cloud and local non-TIR models.
//!
//! Modesty's native fast path targets Inkling-2-Mini on Basalt TIR v4 (`kernel_merge`),
//! where read-only inspection, recall, and shadow verification execute in-GPU.
//! Cloud providers (`nous/*`, `openrouter/*`, `gemini/*`) and local non-TIR models
//! (e.g. `qwen4-35b-a3b` or any model with `tir_mode = "off"`) run standard OpenAI-style
//! outer tool-calling loops and require:
//! 1. Standard OpenAI `tool_calls` wire format (`{id, type: "function", function: {name, arguments}}`)
//!    with backward-compatible normalization of legacy flat SQLite history rows.
//! 2. Provider/model-family message sanitization (stripping Basalt-only `reasoning_content`,
//!    preserving Gemini `extra_content`/`thought_signature`, merging consecutive `user`
//!    messages for Anthropic/Gemini, normalizing null/non-empty content).
//! 3. Provider-safe JSON Schema sanitization (ensuring `array` has `items`, stripping
//!    Gemini-incompatible schema keywords like `additionalProperties`/`default`/`$defs`).
//! 4. Clean non-TIR system prompts and tool descriptions (plus the read-only `list_dir`
//!    outer helper and safe alias normalization if a model emits TIR or family-specific
//!    tool names).

use serde_json::{json, Map, Value};

use crate::{ChatMessage, ThinkingLevel, ToolCall};

/// Execution backend category for a selected model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    /// Local Basalt TIR v4 engine running a TIR-capable model (e.g. `inkling2-mini`).
    BasaltTir,
    /// Local OpenAI-compatible server or non-TIR model (e.g. `qwen4-35b-a3b`, `tir_mode="off"`).
    LocalOpenAi,
    /// OpenRouter (`openrouter/...`).
    OpenRouter,
    /// Nous API / Nous Portal proxy (`nous/...`).
    Nous,
    /// Direct Google Gemini OpenAI-compatible endpoint (`gemini/...`).
    Gemini,
}

/// Underlying model family used to apply provider/model-specific wire & schema quirks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelFamily {
    InklingTir,
    Anthropic,
    OpenAi,
    Gemini,
    DeepSeek,
    Qwen,
    Glm,
    Llama,
    Other,
}

/// Resolved capability & adaptation profile for a model ID + configured `tir_mode`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelProfile {
    pub raw_model: String,
    pub provider: ProviderKind,
    pub family: ModelFamily,
    pub is_tir: bool,
    pub is_cloud: bool,
}

impl ModelProfile {
    pub fn from_model_and_tir_mode(model: &str, tir_mode: &str) -> Self {
        let trimmed = model.trim();
        let lower = trimmed.to_ascii_lowercase();

        if let Some(rest) = lower.strip_prefix("openrouter/") {
            return Self {
                raw_model: trimmed.to_string(),
                provider: ProviderKind::OpenRouter,
                family: detect_model_family(rest),
                is_tir: false,
                is_cloud: true,
            };
        }
        if let Some(rest) = lower.strip_prefix("nous/") {
            return Self {
                raw_model: trimmed.to_string(),
                provider: ProviderKind::Nous,
                family: detect_model_family(rest),
                is_tir: false,
                is_cloud: true,
            };
        }
        if lower.starts_with("gemini/") {
            return Self {
                raw_model: trimmed.to_string(),
                provider: ProviderKind::Gemini,
                family: ModelFamily::Gemini,
                is_tir: false,
                is_cloud: true,
            };
        }

        let tir_disabled = matches!(
            tir_mode.trim().to_ascii_lowercase().as_str(),
            "off" | "none" | "disabled" | "false" | "0"
        );
        if !tir_disabled && is_tir_capable_local_model(&lower) {
            Self {
                raw_model: trimmed.to_string(),
                provider: ProviderKind::BasaltTir,
                family: detect_model_family(&lower),
                is_tir: true,
                is_cloud: false,
            }
        } else {
            Self {
                raw_model: trimmed.to_string(),
                provider: ProviderKind::LocalOpenAi,
                family: detect_model_family(&lower),
                is_tir: false,
                is_cloud: false,
            }
        }
    }

    /// Deterministic cache key component for `FrozenSessionPrompt` so switching between
    /// TIR and non-TIR/cloud models mid-session refreshes message 0 cleanly while keeping
    /// repeated turns on the same model 100% prefix-stable.
    pub fn prompt_cache_key(&self) -> String {
        if self.is_tir {
            "tir".to_string()
        } else {
            format!("non_tir:{}", self.raw_model.to_ascii_lowercase())
        }
    }

    /// Provider-safe `reasoning_effort` value for cloud/non-TIR OpenAI-compatible endpoints.
    /// Maps `ThinkingLevel::Max` to `"high"` because Gemini, OpenAI, and several OpenRouter/Nous
    /// backends reject `"max"` with HTTP 400.
    pub fn cloud_reasoning_effort(&self, level: ThinkingLevel) -> Option<&'static str> {
        match level {
            ThinkingLevel::Off => None,
            ThinkingLevel::Low => Some("low"),
            ThinkingLevel::Medium => Some("medium"),
            ThinkingLevel::High | ThinkingLevel::Max => Some("high"),
        }
    }

    pub fn needs_gemini_schema(&self) -> bool {
        self.family == ModelFamily::Gemini
    }

    pub fn should_merge_consecutive_users(&self) -> bool {
        matches!(self.family, ModelFamily::Anthropic | ModelFamily::Gemini)
    }

    pub fn include_tool_message_name(&self) -> bool {
        matches!(self.family, ModelFamily::Gemini)
            || matches!(
                self.provider,
                ProviderKind::BasaltTir | ProviderKind::LocalOpenAi
            )
    }
}

/// Google's documented bypass sentinel: when a Gemini-originated tool call must be replayed
/// but its `thought_signature` was lost (compaction, imported history, cache eviction), send
/// this in place of the signature for the first function call of the turn so Gemini 3/4 do
/// not hard-fail with HTTP 400 INVALID_ARGUMENT ("Function call is missing a thought_signature").
pub const THOUGHT_SIGNATURE_SENTINEL: &str = "skip_thought_signature_validator";

/// Extract `extra_content.google.thought_signature` from a normalized OpenAI-style
/// `tool_calls` entry, when present and non-empty.
pub fn thought_signature_of(call: &Value) -> Option<&str> {
    call.get("extra_content")
        .and_then(|e| e.get("google"))
        .and_then(|g| g.get("thought_signature"))
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Strip provider-specific `extra_content` (e.g. Gemini `google.thought_signature`) and
/// harness-only `tir_hops` metadata from a cloned message history before sending to
/// non-Gemini providers (e.g. `BasaltTir`, OpenRouter, OpenAI-compatible endpoints).
/// Enforces MOD-50 Correction 6 so unknown fields never ride outbound to strict providers.
pub fn strip_extra_content_for_replay(messages: &[ChatMessage]) -> Vec<ChatMessage> {
    messages
        .iter()
        .map(|msg| {
            let mut msg = msg.clone();
            msg.tir_hops = None;
            if msg.role == "assistant" {
                if let Some(Value::Array(tcs)) = msg.tool_calls.as_mut().map(|v| v.take()) {
                    let stripped: Vec<Value> = tcs
                        .into_iter()
                        .map(|mut tc| {
                            if let Some(obj) = tc.as_object_mut() {
                                obj.remove("extra_content");
                                obj.remove("thought_signature");
                            }
                            tc
                        })
                        .collect();
                    msg.tool_calls = Some(Value::Array(stripped));
                }
            }
            msg
        })
        .collect()
}

/// Apply Google's documented bypass sentinel to the FIRST assistant function call of any
/// parallel set that is missing a `thought_signature` (MOD-50 Corrections 5 & 7).
/// Sibling calls (`idx > 0`) stay strictly unsigned. Returns `true` if any sentinel was injected.
pub fn apply_thought_signature_sentinel(messages: &mut [Value]) -> bool {
    let mut injected = false;
    for msg in messages.iter_mut() {
        if msg.get("role").and_then(|v| v.as_str()) != Some("assistant") {
            continue;
        }
        let Some(tcs) = msg.get_mut("tool_calls").and_then(|v| v.as_array_mut()) else {
            continue;
        };
        // Correction 5: only the first tool_call of a parallel set carries a signature;
        // siblings are legitimately unsigned and must stay unsigned. Every assistant
        // message whose first call lost its signature gets the bypass sentinel (Correction 7).
        if let Some(first) = tcs.first_mut() {
            if thought_signature_of(first).is_none() {
                if let Some(obj) = first.as_object_mut() {
                    obj.insert(
                        "extra_content".to_string(),
                        json!({ "google": { "thought_signature": THOUGHT_SIGNATURE_SENTINEL } }),
                    );
                    injected = true;
                }
            }
        }
    }
    injected
}

/// Family-aware `reasoning_effort` mapping for Google's `/v1beta/openai` endpoint, which
/// translates `reasoning_effort` into Gemini `thinking_level` (3/4) or `thinking_budget`
/// (2.5). Unsupported tiers return HTTP 400 rather than clamping, so map per family.
///
/// Rules (MOD-50 Corrections 2-4):
/// - `none`: 2.5 Flash / Flash-Lite -> "none"; 3 Flash -> "minimal"; everything else that
///   cannot disable thinking (3/4, 2.5 Pro) -> "low".
/// - `minimal`: Gemini 4 -> "low" (MINIMAL unsupported on Gemini 4); 3.8/3.7 Flash -> "low";
///   3 Pro / 3.1 Pro -> "low"; 2.5 Pro -> "low"; 3 Flash / 2.5 Flash / Flash-Lite -> "minimal".
/// - `low` -> "low" everywhere; `medium` -> "medium" except gemini-3-pro (3.0 preview) -> "high";
///   `high` -> "high" everywhere.
/// - `xhigh`/`max`: only where a live probe proves support (gemini-4-neon, gemini-4-hydrogen);
///   clamp to "high" everywhere else.
///
/// When `clamp` is false the requested level is passed through verbatim (canonicalized to a
/// static string when recognized). Returns `None` when the request maps to nothing (unknown
/// wire model with an unrecognized requested level under clamping).
pub fn map_gemini_reasoning_effort(
    wire_model: &str,
    requested: &str,
    clamp: bool,
) -> Option<&'static str> {
    let m = wire_model.trim().to_ascii_lowercase();
    let m = m.strip_prefix("models/").unwrap_or(&m);
    let req = requested.trim().to_ascii_lowercase();

    if !clamp {
        // Verbatim passthrough, canonicalized to a static string when recognized.
        return match req.as_str() {
            "none" | "off" => Some("none"),
            "minimal" | "min" => Some("minimal"),
            "low" => Some("low"),
            "medium" | "med" => Some("medium"),
            "high" => Some("high"),
            "xhigh" => Some("xhigh"),
            "max" | "maximum" => Some("max"),
            _ => None,
        };
    }

    // Family detection. Gemini 4 covers neon/hydrogen/argon/carbon (all "gemini-4-*").
    let is_g4 = m.contains("gemini-4") || m.contains("neon") || m.contains("hydrogen");
    let is_g4_argon_carbon = m.contains("argon") || m.contains("carbon");
    // xhigh candidates: neon and hydrogen only (argon/carbon cap at high).
    let is_g4_xhigh_capable = (m.contains("neon") || m.contains("hydrogen")) && !is_g4_argon_carbon;
    // Live probe (MOD-50 Correction 3, 2026-12-07): reasoning_effort="none" is ACCEPTED on
    // gemini-4-neon and gemini-4-hydrogen (PASS), while "minimal" is rejected on all probed
    // Gemini 4 models. Carbon's "none" was not probed, so it keeps the table clamp.
    let is_g4_none_capable = m.contains("neon") || m.contains("hydrogen");
    // gemini-3-pro (3.0 preview): low/high only, rejects medium and minimal.
    let is_30_pro = (m.contains("gemini-3-pro") || m.contains("gemini-3.0-pro"))
        && !m.contains("3.1")
        && !m.contains("flash");
    // gemini-3.1-pro: low/medium/high, rejects minimal.
    let is_31_pro = m.contains("gemini-3.1-pro");
    // Newer Gemini 3.8 / 3.7 Flash: low/medium/high only, reject minimal (Correction 2).
    let is_38_37_flash = m.contains("gemini-3.8-flash") || m.contains("gemini-3.7-flash");
    // Plain Gemini 3 Flash (not 3.8/3.7): supports minimal.
    let is_3_flash_plain = m.contains("gemini-3-flash") && !is_38_37_flash;
    let is_25_flash = m.contains("2.5-flash") || m.contains("flash-lite");
    let is_25_pro = m.contains("2.5-pro");

    match req.as_str() {
        "none" | "off" => {
            // Live probe (2026-12-07): gemini-4-neon and gemini-4-hydrogen ACCEPT "none".
            if is_g4_none_capable || is_25_flash {
                Some("none")
            } else if is_3_flash_plain || is_38_37_flash {
                Some("minimal")
            } else {
                // 3.0/3.1 Pro and 2.5 Pro: thinking can't be fully disabled -> low.
                // (3.x and 2.5 models returned 404 on the probe; table-based clamp stands.)
                Some("low")
            }
        }
        "minimal" | "min" => {
            // Correction 2: MINIMAL unsupported on Gemini 4 (all), 3.0/3.1 Pro, 2.5 Pro, and
            // 3.8/3.7 Flash. Plain Gemini 3 Flash / Flash-Lite / 2.5 Flash keep "minimal".
            if is_g4 || is_30_pro || is_31_pro || is_25_pro || is_38_37_flash {
                Some("low")
            } else {
                Some("minimal")
            }
        }
        "low" => Some("low"),
        "medium" | "med" => {
            // Correction 4: gemini-3-pro (3.0 preview) supports low/high only; medium -> high.
            // gemini-3.1-pro supports medium, so it passes through unchanged.
            if is_30_pro {
                Some("high")
            } else {
                Some("medium")
            }
        }
        "high" => Some("high"),
        "xhigh" | "max" | "maximum" => {
            // Correction 3: xhigh only where a live probe proves support. Candidates are
            // gemini-4-neon and gemini-4-hydrogen; Argon/Carbon and everything else cap at high.
            if is_g4_xhigh_capable {
                Some("xhigh")
            } else {
                Some("high")
            }
        }
        _ => None,
    }
}

/// Returns true only for local models known to support Basalt in-GPU TIR kernel tools.
pub fn is_tir_capable_local_model(lower_model: &str) -> bool {
    let m = lower_model.trim();
    if m.is_empty() {
        return true;
    }
    if m.starts_with("openrouter/") || m.starts_with("nous/") || m.starts_with("gemini/") {
        return false;
    }
    m.contains("inkling")
        || m.contains("basalt-tir")
        || m.contains("basalt_tir")
        || m.contains("-tir")
        || m.contains("_tir")
        || m.contains("qwen4")
}

pub fn detect_model_family(lower_slug: &str) -> ModelFamily {
    if lower_slug.starts_with("anthropic/") || lower_slug.contains("claude") {
        ModelFamily::Anthropic
    } else if lower_slug.starts_with("google/") || lower_slug.contains("gemini") {
        ModelFamily::Gemini
    } else if lower_slug.starts_with("openai/")
        || lower_slug.contains("gpt-")
        || lower_slug.contains("gpt5")
        || lower_slug.contains("codex")
        || lower_slug.starts_with("o1")
        || lower_slug.starts_with("o3")
        || lower_slug.starts_with("o4")
        || lower_slug.contains("/o1")
        || lower_slug.contains("/o3")
        || lower_slug.contains("/o4")
    {
        ModelFamily::OpenAi
    } else if lower_slug.contains("deepseek") {
        ModelFamily::DeepSeek
    } else if lower_slug.contains("qwen") {
        ModelFamily::Qwen
    } else if lower_slug.starts_with("z-ai/") || lower_slug.contains("glm") {
        ModelFamily::Glm
    } else if lower_slug.contains("llama") {
        ModelFamily::Llama
    } else if lower_slug.contains("inkling") {
        ModelFamily::InklingTir
    } else {
        ModelFamily::Other
    }
}

/// Normalize a JSON arguments string so empty/whitespace arguments become `"{}"`.
pub fn normalize_arguments_string(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "{}".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Convert Modesty's parsed `ToolCall` slice into standard OpenAI `tool_calls` JSON array:
/// `[{"id": "...", "type": "function", "function": {"name": "...", "arguments": "..."}}]`.
/// Preserves optional `extra_content` (e.g. Gemini `google.thought_signature`) when present.
pub fn tool_calls_to_openai_value(calls: &[ToolCall]) -> Value {
    let arr: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(idx, tc)| {
            let id = if tc.id.trim().is_empty() {
                format!("synthetic_call_{idx}")
            } else {
                tc.id.trim().to_string()
            };
            let mut obj = Map::new();
            obj.insert("id".to_string(), Value::String(id));
            obj.insert("type".to_string(), Value::String("function".to_string()));
            obj.insert(
                "function".to_string(),
                json!({
                    "name": tc.name,
                    "arguments": normalize_arguments_string(&tc.arguments),
                }),
            );
            if let Some(extra) = &tc.extra_content {
                obj.insert("extra_content".to_string(), extra.clone());
            }
            Value::Object(obj)
        })
        .collect();
    Value::Array(arr)
}

/// Normalize an existing `assistant.tool_calls` JSON value (supporting both Modesty's legacy
/// flat `{id, name, arguments}` rows in SQLite and standard OpenAI `{id, type, function}` rows)
/// into strict OpenAI wire format.
pub fn normalize_tool_calls_array(raw: &Value, preserve_extra_content: bool) -> Option<Value> {
    let items = raw.as_array()?;
    let mut out = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let id = obj
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("synthetic_call_{idx}"));

        let fn_obj = obj.get("function").and_then(|v| v.as_object());
        let name = fn_obj
            .and_then(|f| f.get("name"))
            .and_then(|v| v.as_str())
            .or_else(|| obj.get("name").and_then(|v| v.as_str()))
            .map(str::trim)
            .unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let raw_args = fn_obj
            .and_then(|f| f.get("arguments"))
            .or_else(|| obj.get("arguments"));
        let args_str = match raw_args {
            Some(Value::String(s)) => normalize_arguments_string(s),
            Some(Value::Null) | None => "{}".to_string(),
            Some(other) => other.to_string(),
        };

        let mut norm = Map::new();
        norm.insert("id".to_string(), Value::String(id));
        norm.insert("type".to_string(), Value::String("function".to_string()));
        norm.insert(
            "function".to_string(),
            json!({
                "name": name,
                "arguments": args_str,
            }),
        );
        // Preserve provider-supplied `extra_content` verbatim when targeting Gemini without
        // ever copying a signature from call 0 onto unsigned sibling calls (MOD-50 Correction 5).
        if preserve_extra_content {
            if let Some(extra) = obj.get("extra_content") {
                norm.insert("extra_content".to_string(), extra.clone());
            } else if let Some(sig) = obj.get("thought_signature") {
                norm.insert(
                    "extra_content".to_string(),
                    json!({ "google": { "thought_signature": sig } }),
                );
            }
        }
        out.push(Value::Object(norm));
    }
    if out.is_empty() {
        None
    } else {
        Some(Value::Array(out))
    }
}

/// Convert `ChatMessage` history into provider-adapted OpenAI JSON messages for cloud and
/// local non-TIR models.
pub fn adapt_messages_for_profile(messages: &[ChatMessage], profile: &ModelProfile) -> Vec<Value> {
    let preserve_extra = profile.family == ModelFamily::Gemini;
    let include_tool_name = profile.include_tool_message_name();
    let merge_users = profile.should_merge_consecutive_users();

    let mut out: Vec<Value> = Vec::with_capacity(messages.len());

    for msg in messages {
        let role = msg.role.as_str();
        let has_images = msg.images.as_ref().is_some_and(|v| !v.is_empty());

        if role == "assistant" {
            let norm_tc = msg
                .tool_calls
                .as_ref()
                .and_then(|v| normalize_tool_calls_array(v, preserve_extra));
            if norm_tc.is_none() && msg.content.trim().is_empty() && !has_images {
                // Skip completely empty assistant turns (Anthropic/Gemini reject empty text blocks).
                continue;
            }
            let mut obj = Map::new();
            obj.insert("role".to_string(), Value::String("assistant".to_string()));
            if norm_tc.is_some() && msg.content.is_empty() && !has_images {
                obj.insert("content".to_string(), Value::Null);
            } else {
                obj.insert("content".to_string(), serialize_message_content(msg));
            }
            if let Some(tc) = norm_tc {
                obj.insert("tool_calls".to_string(), tc);
            }
            // Strip Basalt-only `reasoning_content` for non-Basalt/cloud providers.
            out.push(Value::Object(obj));
            continue;
        }

        if role == "tool" {
            let mut obj = Map::new();
            obj.insert("role".to_string(), Value::String("tool".to_string()));
            let content = if msg.content.is_empty() {
                "(empty tool output)".to_string()
            } else {
                msg.content.clone()
            };
            obj.insert("content".to_string(), Value::String(content));
            if let Some(cid) = msg
                .tool_call_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                obj.insert("tool_call_id".to_string(), Value::String(cid.to_string()));
            }
            if include_tool_name {
                if let Some(name) = msg.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    obj.insert("name".to_string(), Value::String(name.to_string()));
                }
            }
            out.push(Value::Object(obj));
            continue;
        }

        if role == "user" && merge_users {
            if let Some(prev) = out.last_mut() {
                if prev.get("role").and_then(|v| v.as_str()) == Some("user") {
                    merge_user_message_into(prev, msg);
                    continue;
                }
            }
        }

        let mut obj = Map::new();
        obj.insert("role".to_string(), Value::String(msg.role.clone()));
        obj.insert("content".to_string(), serialize_message_content(msg));
        out.push(Value::Object(obj));
    }

    out
}

fn serialize_message_content(msg: &ChatMessage) -> Value {
    match &msg.images {
        Some(imgs) if !imgs.is_empty() => {
            let mut parts = Vec::with_capacity(imgs.len() + 1);
            parts.push(json!({"type": "text", "text": msg.content}));
            for url in imgs {
                parts.push(json!({"type": "image_url", "image_url": {"url": url}}));
            }
            Value::Array(parts)
        }
        _ => Value::String(msg.content.clone()),
    }
}

fn merge_user_message_into(prev: &mut Value, next: &ChatMessage) {
    let Some(prev_obj) = prev.as_object_mut() else {
        return;
    };
    let next_has_images = next.images.as_ref().is_some_and(|v| !v.is_empty());
    let prev_content = prev_obj.get_mut("content");

    match (prev_content, next_has_images) {
        (Some(Value::String(prev_text)), false) => {
            if !prev_text.is_empty() && !next.content.is_empty() {
                prev_text.push_str("\n\n");
            }
            prev_text.push_str(&next.content);
        }
        (Some(Value::Array(parts)), _) => {
            if !next.content.is_empty() {
                parts.push(json!({"type": "text", "text": next.content}));
            }
            if let Some(imgs) = &next.images {
                for url in imgs {
                    parts.push(json!({"type": "image_url", "image_url": {"url": url}}));
                }
            }
        }
        (Some(Value::String(prev_text)), true) => {
            let mut parts = Vec::new();
            let combined_text = if prev_text.is_empty() {
                next.content.clone()
            } else if next.content.is_empty() {
                prev_text.clone()
            } else {
                format!("{prev_text}\n\n{}", next.content)
            };
            parts.push(json!({"type": "text", "text": combined_text}));
            if let Some(imgs) = &next.images {
                for url in imgs {
                    parts.push(json!({"type": "image_url", "image_url": {"url": url}}));
                }
            }
            prev_obj.insert("content".to_string(), Value::Array(parts));
        }
        _ => {
            prev_obj.insert("content".to_string(), serialize_message_content(next));
        }
    }
}

/// Read-only `list_dir` tool schema exposed to cloud and local non-TIR models as an ergonomic
/// outer counterpart to Basalt TIR's `fs_inspect(op="ls")`.
pub fn list_dir_tool_spec() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "list_dir",
            "description": "List files and directories inside a workspace path (read-only, respects scope confinement).",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Directory path (relative to workspace or absolute, default '.')"},
                    "max_depth": {"type": "integer", "description": "Max directory recursion depth (1-4, default 2)"},
                    "show_hidden": {"type": "boolean", "description": "Include dotfiles/hidden entries (default false)"}
                }
            }
        }
    })
}

/// Adapt OpenAI tool declarations for the active `ModelProfile`:
/// - For `BasaltTir`: preserves tools unchanged (zero KV prefix churn).
/// - For cloud & local non-TIR models:
///   - Rewrites Basalt-TIR-specific descriptions to accurate outer-tool descriptions.
///   - Adds `list_dir` if not already present (unless filtered out for subagents that disallow it).
///   - Sanitizes every tool's `parameters` JSON Schema for strict OpenAI/Anthropic/Gemini compliance.
pub fn adapt_tools_for_profile(
    tools: &[Value],
    profile: &ModelProfile,
    include_list_dir: bool,
) -> Vec<Value> {
    if profile.is_tir {
        return tools.to_vec();
    }

    let gemini_mode = profile.needs_gemini_schema();
    let mut out = Vec::with_capacity(tools.len() + usize::from(include_list_dir));
    let mut has_list_dir = false;

    for spec in tools {
        let mut cloned = spec.clone();
        if let Some(name) = cloned
            .pointer("/function/name")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
        {
            if name == "list_dir" {
                has_list_dir = true;
            }
            rewrite_non_tir_tool_description(&name, &mut cloned);
        }
        sanitize_tool_spec_schema(&mut cloned, gemini_mode);
        out.push(cloned);
    }

    if include_list_dir && !has_list_dir {
        let mut ld = list_dir_tool_spec();
        sanitize_tool_spec_schema(&mut ld, gemini_mode);
        out.push(ld);
    }

    out
}

fn rewrite_non_tir_tool_description(name: &str, spec: &mut Value) {
    let Some(func) = spec.get_mut("function").and_then(|v| v.as_object_mut()) else {
        return;
    };
    let replacement = match name {
        "read_file" => Some(
            "Read a file or line range from the workspace (returns 1-based numbered lines).",
        ),
        "search_files" => Some(
            "Search workspace files by regex pattern (`target='content'`) or filename glob (`target='files'`).",
        ),
        "terminal" => Some(
            "Run a shell command in the workspace (git, tests, builds, scripts, inspection). Batch related read-only checks into one command where sensible.",
        ),
        "apply_verified_diff" => Some(
            "Apply a unified diff atomically to the workspace (with automatic backup and rollback on error).",
        ),
        "subagent" => Some(
            "Delegate focused subtasks to concurrent specialist subagents and inspect or steer them live. Actions: spawn, wait, list, inspect, steer, pause, resume, stop, kill.",
        ),
        "job" => Some(
            "Create and manage durable, crash-resumable multi-hour jobs backed by jobs.db (with git worktree checkpoints and verbatim narrative stream). Actions: create, start, resume, list, status, reports, narrative, narrate, amend, control. Note: human approvals and independent verification cannot be self-granted via this tool.",
        ),
        _ => None,
    };
    if let Some(desc) = replacement {
        func.insert("description".to_string(), Value::String(desc.to_string()));
    }
    if name == "apply_verified_diff" {
        if let Some(vb) = func
            .get_mut("parameters")
            .and_then(|p| p.get_mut("properties"))
            .and_then(|p| p.get_mut("verified_badge"))
            .and_then(|v| v.as_object_mut())
        {
            vb.insert(
                "description".to_string(),
                Value::String(
                    "Optional boolean; Modesty verifies test status automatically at runtime."
                        .to_string(),
                ),
            );
        }
    }
}

/// Sanitize a single OpenAI tool declaration's `function.parameters` schema.
pub fn sanitize_tool_spec_schema(spec: &mut Value, gemini_strict: bool) {
    let Some(func) = spec.get_mut("function").and_then(|v| v.as_object_mut()) else {
        return;
    };
    let params = func
        .entry("parameters".to_string())
        .or_insert_with(|| json!({"type": "object", "properties": {}}));
    *params = sanitize_schema_node(params, gemini_strict, true);
}

fn sanitize_schema_node(node: &Value, gemini_strict: bool, is_root: bool) -> Value {
    let Some(map) = node.as_object() else {
        return if is_root {
            json!({"type": "object", "properties": {}})
        } else {
            node.clone()
        };
    };

    // Collapse nullable anyOf / oneOf in Gemini mode (e.g. `anyOf: [{type: "string"}, {type: "null"}]`).
    if gemini_strict {
        for union_key in ["anyOf", "oneOf"] {
            if let Some(Value::Array(variants)) = map.get(union_key) {
                let non_null: Vec<&Value> = variants
                    .iter()
                    .filter(|v| v.get("type").and_then(|t| t.as_str()) != Some("null"))
                    .collect();
                if let Some(first) = non_null.first() {
                    let mut collapsed = sanitize_schema_node(first, true, is_root);
                    if let (Some(c_obj), Some(desc)) = (
                        collapsed.as_object_mut(),
                        map.get("description").and_then(|d| d.as_str()),
                    ) {
                        c_obj
                            .entry("description".to_string())
                            .or_insert_with(|| Value::String(desc.to_string()));
                    }
                    return collapsed;
                }
            }
        }
    }

    let mut out = Map::with_capacity(map.len());
    for (k, v) in map {
        if matches!(k.as_str(), "$schema" | "$id" | "$comment") {
            continue;
        }
        if gemini_strict
            && matches!(
                k.as_str(),
                "additionalProperties"
                    | "default"
                    | "examples"
                    | "title"
                    | "$defs"
                    | "definitions"
                    | "const"
                    | "exclusiveMinimum"
                    | "exclusiveMaximum"
                    | "propertyNames"
                    | "patternProperties"
                    | "minItems"
                    | "maxItems"
                    | "uniqueItems"
                    | "anyOf"
                    | "oneOf"
                    | "allOf"
                    | "not"
                    | "format"
            )
        {
            continue;
        }

        if k == "type" {
            if let Value::Array(types) = v {
                // Convert `["string", "null"]` -> `"string"` for strict providers.
                let first_non_null = types
                    .iter()
                    .filter_map(|t| t.as_str())
                    .find(|t| *t != "null")
                    .unwrap_or("string");
                out.insert(k.clone(), Value::String(first_non_null.to_string()));
                continue;
            }
            out.insert(k.clone(), v.clone());
            continue;
        }

        if k == "properties" {
            if let Value::Object(props) = v {
                let mut clean_props = Map::with_capacity(props.len());
                for (pk, pv) in props {
                    clean_props.insert(pk.clone(), sanitize_schema_node(pv, gemini_strict, false));
                }
                out.insert(k.clone(), Value::Object(clean_props));
                continue;
            }
        }

        if k == "items" {
            out.insert(k.clone(), sanitize_schema_node(v, gemini_strict, false));
            continue;
        }

        out.insert(k.clone(), v.clone());
    }

    // Ensure root parameters object always declares `type: "object"` and `properties`.
    if is_root {
        out.entry("type".to_string())
            .or_insert_with(|| Value::String("object".to_string()));
        out.entry("properties".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
    }

    // Ensure every `type: "array"` declares `items` (required by OpenAI and Gemini).
    if out.get("type").and_then(|v| v.as_str()) == Some("array") && !out.contains_key("items") {
        out.insert("items".to_string(), json!({"type": "object"}));
    }

    // Ensure `required` only lists properties that actually exist, and drop empty `required: []`.
    if let Some(Value::Array(req)) = out.get("required").cloned() {
        let props_map = out.get("properties").and_then(|v| v.as_object());
        let filtered: Vec<Value> = req
            .into_iter()
            .filter(|r| {
                r.as_str()
                    .is_some_and(|name| props_map.is_none_or(|pm| pm.contains_key(name)))
            })
            .collect();
        if filtered.is_empty() {
            out.remove("required");
        } else {
            out.insert("required".to_string(), Value::Array(filtered));
        }
    }

    // In Gemini mode, if an object node has neither `type` nor `properties`, default to string.
    if gemini_strict && !out.contains_key("type") {
        if out.contains_key("properties") {
            out.insert("type".to_string(), Value::String("object".to_string()));
        } else if out.contains_key("items") {
            out.insert("type".to_string(), Value::String("array".to_string()));
        } else {
            // Covers `enum` as well as untyped schema nodes; Gemini requires an explicit `type`.
            out.insert("type".to_string(), Value::String("string".to_string()));
        }
    }

    Value::Object(out)
}

/// Adapt the base system prompt for cloud and local non-TIR models so they never think they
/// are `Inkling-2-Mini` on `Basalt TIR v4` or attempt to call unavailable in-GPU TIR tools,
/// while preserving custom harness sections (`FLEET ACCESS:`, `SELF-MODIFICATION:`,
/// `ATTACHMENTS:`, `WEB:`, `SHARING:`, `GOALS AND PLANS:`).
pub fn adapt_system_prompt_for_profile(base_prompt: &str, profile: &ModelProfile) -> String {
    if profile.is_tir {
        let model_label = profile.raw_model.trim();
        if !model_label.is_empty() && !model_label.to_ascii_lowercase().contains("inkling") {
            let replaced = base_prompt
                .replace(
                    "running Inkling-2-Mini on",
                    &format!("running `{model_label}` on"),
                )
                .replace("Inkling-2-Mini", model_label);
            if replaced != base_prompt {
                return replaced;
            }
            if base_prompt.contains("running on Barbatos Twin-Reactor") {
                return base_prompt.replacen(
                    "running on Barbatos Twin-Reactor",
                    &format!("running `{model_label}` on Barbatos Twin-Reactor"),
                    1,
                );
            }
        }
        return base_prompt.to_string();
    }

    let model_label = if profile.raw_model.trim().is_empty() {
        "an external model"
    } else {
        profile.raw_model.trim()
    };

    let non_tir_lead = format!(
        "You are Modesty, a self-modifiable Rust + Electron agent harness currently running on `{model_label}` in standard outer tool-calling mode (NOT Basalt TIR). \
Do NOT reference or call Basalt in-GPU TIR tools (`fs_inspect`, `fork_think`, `kb_recall`, `sys_probe`, `python_calc`, `tax_lookup`, `sandbox_shell`, `sandbox_patch`, `sandbox_test`, `sandbox_diff`) — they are unavailable on this model. \
Use your declared outer tools instead: `read_file`, `search_files`, `list_dir`, `edit_file`, `write_file`, `apply_verified_diff`, `terminal`, `web_search`, `web_fetch`, `hindsight_recall`/`hindsight_reflect`/`hindsight_retain`, `memory_update`, `subagent`, `bg_task`, `job`, `file_attach`, `load_skill`, `ask_user`, `mcp_plugin`, `self_rebuild`, `plan_set`/`plan_step`, and `goal_update`. \
Prefer `edit_file` (surgical search-and-replace) over `write_file` when modifying existing files, and batch related shell checks into one `terminal` call rather than firing many tiny sequential commands."
    );

    let lower = base_prompt.to_ascii_lowercase();
    let mentions_tir = lower.contains("basalt tir")
        || lower.contains("barbatos")
        || lower.contains("inkling-2-mini")
        || lower.contains("kernel_merge")
        || lower.contains("fs_inspect")
        || lower.contains("fork_think");

    if !mentions_tir {
        // User provided a custom non-TIR prompt (e.g. a persona): prepend a short runtime note
        // rather than overwriting their prompt.
        return format!(
            "[Active model: `{model_label}` — standard outer tool-calling mode; use your declared tools.]\n\n{}",
            base_prompt.trim()
        );
    }

    // Preserve any non-TIR sections starting from the earliest harness directive marker
    // or markdown section heading (`## `) so personas like `coder` keep their Method/Reporting rules.
    const SECTION_MARKERS: &[&str] = &[
        "FLEET ACCESS:",
        "SELF-MODIFICATION:",
        "ATTACHMENTS:",
        "WEB:",
        "SHARING:",
        "GOALS AND PLANS:",
        "\n## ",
    ];
    let earliest_marker = SECTION_MARKERS
        .iter()
        .filter_map(|marker| base_prompt.find(marker))
        .min();

    if let Some(pos) = earliest_marker {
        let tail = base_prompt[pos..].trim();
        if !tail.is_empty() {
            return format!("{non_tir_lead}\n\n{tail}");
        }
    }

    non_tir_lead
}

/// Normalize TIR or model-family tool name/argument aliases into Modesty's canonical outer
/// tools so cloud and non-TIR models never fail on harmless habit mismatches.
///
/// SECURITY: Every normalized call STILL flows through Modesty's full scope enforcement,
/// PreToolUse/PostToolUse hooks, `EffectEngine` policy evaluation, hard-deny command patterns,
/// and append-only audit log.
pub fn normalize_tool_call(tc: &ToolCall) -> ToolCall {
    let raw_name = tc.name.trim();
    let lower_name = raw_name.to_ascii_lowercase();
    let mut args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
    if !args.is_object() {
        args = json!({});
    }

    let (canonical_name, normalized_args) = match lower_name.as_str() {
        // Basalt TIR `fs_inspect` fallback -> `list_dir` / `search_files` / `read_file`
        "fs_inspect" => {
            let op = args
                .get("op")
                .or_else(|| args.get("action"))
                .and_then(|v| v.as_str())
                .unwrap_or("read")
                .trim()
                .to_ascii_lowercase();
            if matches!(op.as_str(), "ls" | "list" | "dir" | "tree") {
                let mut m = Map::new();
                if let Some(p) = first_str(&args, &["path", "dir", "directory", "target"]) {
                    m.insert("path".into(), Value::String(p));
                }
                if let Some(d) = first_u64(&args, &["max_depth", "depth"]) {
                    m.insert("max_depth".into(), json!(d));
                }
                if let Some(h) = args.get("show_hidden").and_then(|v| v.as_bool()) {
                    m.insert("show_hidden".into(), Value::Bool(h));
                }
                ("list_dir".to_string(), Value::Object(m))
            } else if matches!(op.as_str(), "rg" | "grep" | "search" | "glob" | "find") {
                let mut m = Map::new();
                if let Some(pat) = first_str(&args, &["pattern", "query", "regex", "text"]) {
                    m.insert("pattern".into(), Value::String(pat));
                }
                if let Some(p) = first_str(&args, &["path", "dir", "directory"]) {
                    m.insert("path".into(), Value::String(p));
                }
                if let Some(g) = first_str(&args, &["glob", "file_glob"]) {
                    m.insert("glob".into(), Value::String(g));
                }
                if matches!(op.as_str(), "glob" | "find") {
                    m.insert("target".into(), Value::String("files".into()));
                }
                ("search_files".to_string(), Value::Object(m))
            } else {
                let mut m = Map::new();
                if let Some(p) = first_str(&args, &["path", "file", "file_path"]) {
                    m.insert("path".into(), Value::String(p));
                }
                if let Some(off) = first_u64(&args, &["offset", "start_line", "line", "from"]) {
                    m.insert("offset".into(), json!(off));
                }
                if let Some(lim) = first_u64(&args, &["limit", "max_lines", "lines", "count"]) {
                    m.insert("limit".into(), json!(lim));
                } else if let (Some(start), Some(end)) = (
                    first_u64(&args, &["offset", "start_line", "from"]),
                    first_u64(&args, &["end_line", "to"]),
                ) {
                    if end >= start {
                        m.insert("limit".into(), json!((end - start + 1).clamp(1, 500)));
                    }
                }
                ("read_file".to_string(), Value::Object(m))
            }
        }
        // Basalt TIR `kb_recall` fallback -> `hindsight_recall`
        "kb_recall" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("query") {
                if let Some(q) = first_str(&args, &["q", "text", "prompt"]) {
                    m.insert("query".into(), Value::String(q));
                }
            }
            ("hindsight_recall".to_string(), Value::Object(m))
        }
        // Shell aliases (including TIR `sandbox_shell`/`sandbox_test`) -> `terminal`
        "terminal" | "exec" | "bash" | "shell" | "sh" | "run_command" | "execute_command"
        | "sandbox_shell" | "sandbox_test" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("command") {
                if let Some(cmd) = first_str(&args, &["cmd", "script", "shell_command"]) {
                    m.insert("command".into(), Value::String(cmd));
                }
            }
            ("terminal".to_string(), Value::Object(m))
        }
        // Edit aliases -> `edit_file`
        "edit_file" | "str_replace" | "str_replace_editor" | "replace_in_file" | "patch_file" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("path") {
                if let Some(p) = first_str(&args, &["file_path", "file", "filename"]) {
                    m.insert("path".into(), Value::String(p));
                }
            }
            if !m.contains_key("old_str") {
                if let Some(old) = first_str(&args, &["old_string", "old_text", "search", "target"])
                {
                    m.insert("old_str".into(), Value::String(old));
                }
            }
            if !m.contains_key("new_str") {
                if let Some(new) =
                    first_str(&args, &["new_string", "new_text", "replace", "replacement"])
                {
                    m.insert("new_str".into(), Value::String(new));
                }
            }
            ("edit_file".to_string(), Value::Object(m))
        }
        // Write aliases -> `write_file`
        "write_file" | "create_file" | "save_file" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("path") {
                if let Some(p) = first_str(&args, &["file_path", "file", "filename"]) {
                    m.insert("path".into(), Value::String(p));
                }
            }
            if !m.contains_key("content") {
                if let Some(c) = first_str(&args, &["text", "contents", "body"]) {
                    m.insert("content".into(), Value::String(c));
                }
            }
            ("write_file".to_string(), Value::Object(m))
        }
        // Read aliases -> `read_file`
        "read_file" | "view_file" | "open_file" | "cat_file" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("path") {
                if let Some(p) = first_str(&args, &["file_path", "file", "filename"]) {
                    m.insert("path".into(), Value::String(p));
                }
            }
            if !m.contains_key("offset") {
                if let Some(off) = first_u64(&args, &["start_line", "line", "from_line"]) {
                    m.insert("offset".into(), json!(off));
                }
            }
            if !m.contains_key("limit") {
                if let Some(lim) = first_u64(&args, &["max_lines", "num_lines", "count"]) {
                    m.insert("limit".into(), json!(lim));
                } else if let (Some(start), Some(end)) = (
                    first_u64(&args, &["offset", "start_line", "from_line"]),
                    first_u64(&args, &["end_line", "to_line"]),
                ) {
                    if end >= start {
                        m.insert("limit".into(), json!((end - start + 1).clamp(1, 500)));
                    }
                }
            }
            ("read_file".to_string(), Value::Object(m))
        }
        // Search aliases -> `search_files`
        "search_files" | "grep" | "ripgrep" | "rg" | "find_files" | "glob_files" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("pattern") {
                if let Some(pat) = first_str(&args, &["query", "regex", "search"]) {
                    m.insert("pattern".into(), Value::String(pat));
                }
            }
            if !m.contains_key("path") {
                if let Some(p) = first_str(&args, &["dir", "directory", "root"]) {
                    m.insert("path".into(), Value::String(p));
                }
            }
            if matches!(lower_name.as_str(), "find_files" | "glob_files")
                && !m.contains_key("target")
            {
                m.insert("target".into(), Value::String("files".into()));
            }
            ("search_files".to_string(), Value::Object(m))
        }
        // Directory listing aliases -> `list_dir`
        "list_dir" | "ls" | "list_files" | "list_directory" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("path") {
                if let Some(p) = first_str(&args, &["dir", "directory", "root"]) {
                    m.insert("path".into(), Value::String(p));
                }
            }
            ("list_dir".to_string(), Value::Object(m))
        }
        _ => return tc.clone(),
    };

    ToolCall {
        id: tc.id.clone(),
        name: canonical_name,
        arguments: normalized_args.to_string(),
        extra_content: tc.extra_content.clone(),
    }
}

fn first_str(args: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = args.get(*k).and_then(|v| v.as_str()) {
            return Some(s.to_string());
        }
    }
    None
}

fn first_u64(args: &Value, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(n) = args.get(*k).and_then(|v| v.as_u64()) {
            return Some(n);
        }
    }
    None
}

/// Safe, bounded read-only directory listing used by `list_dir` in both main runtime and subagents.
pub fn render_list_dir(
    root: &std::path::Path,
    max_depth: usize,
    show_hidden: bool,
) -> Result<String, String> {
    if !root.exists() {
        return Err(format!(
            "list_dir error: path '{}' does not exist",
            root.display()
        ));
    }
    if !root.is_dir() {
        return Err(format!(
            "list_dir error: '{}' is not a directory",
            root.display()
        ));
    }
    const MAX_ENTRIES: usize = 250;
    let depth_cap = max_depth.clamp(1, 4);
    let mut lines: Vec<String> = Vec::new();
    let mut truncated = false;

    fn walk(
        base: &std::path::Path,
        cur: &std::path::Path,
        depth: usize,
        depth_cap: usize,
        show_hidden: bool,
        lines: &mut Vec<String>,
        truncated: &mut bool,
    ) {
        if *truncated {
            return;
        }
        let Ok(rd) = std::fs::read_dir(cur) else {
            return;
        };
        let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());

        for entry in entries {
            let name_os = entry.file_name();
            let name = name_os.to_string_lossy();
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            if matches!(name.as_ref(), "target" | "node_modules" | ".git") {
                let path = entry.path();
                let rel = crate::slash_path(path.strip_prefix(base).unwrap_or(&path));
                lines.push(format!("{rel}/ (skipped)"));
                if lines.len() >= MAX_ENTRIES {
                    *truncated = true;
                    return;
                }
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            let rel = crate::slash_path(path.strip_prefix(base).unwrap_or(&path));
            if ft.is_dir() {
                lines.push(format!("{rel}/"));
                if lines.len() >= MAX_ENTRIES {
                    *truncated = true;
                    return;
                }
                if depth < depth_cap {
                    walk(
                        base,
                        &path,
                        depth + 1,
                        depth_cap,
                        show_hidden,
                        lines,
                        truncated,
                    );
                }
            } else {
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                lines.push(format!("{rel} ({size} B)"));
                if lines.len() >= MAX_ENTRIES {
                    *truncated = true;
                    return;
                }
            }
        }
    }

    walk(
        root,
        root,
        1,
        depth_cap,
        show_hidden,
        &mut lines,
        &mut truncated,
    );
    if lines.is_empty() {
        return Ok("(empty directory)".to_string());
    }
    let mut out = lines.join("\n");
    if truncated {
        out.push_str("\n[... truncated at 250 entries; narrow path or lower max_depth ...]");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModestyRuntime;

    fn sample_msg(role: &str, content: &str) -> ChatMessage {
        ChatMessage {
            role: role.to_string(),
            content: content.to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        }
    }

    #[test]
    fn model_profile_classification_and_reasoning_effort() {
        let tir = ModelProfile::from_model_and_tir_mode("inkling2-mini", "kernel_merge");
        assert_eq!(tir.provider, ProviderKind::BasaltTir);
        assert!(tir.is_tir);
        assert!(!tir.is_cloud);
        assert_eq!(tir.prompt_cache_key(), "tir");

        let tir_off = ModelProfile::from_model_and_tir_mode("inkling2-mini", "off");
        assert_eq!(tir_off.provider, ProviderKind::LocalOpenAi);
        assert!(!tir_off.is_tir);

        let qwen = ModelProfile::from_model_and_tir_mode("qwen4-35b-a3b", "kernel_merge");
        assert_eq!(qwen.provider, ProviderKind::BasaltTir);
        assert_eq!(qwen.family, ModelFamily::Qwen);
        assert!(qwen.is_tir);
        assert!(!qwen.is_cloud);

        let claude = ModelProfile::from_model_and_tir_mode(
            "nous/anthropic/claude-sonnet-4.6",
            "kernel_merge",
        );
        assert_eq!(claude.provider, ProviderKind::Nous);
        assert_eq!(claude.family, ModelFamily::Anthropic);
        assert!(claude.is_cloud);
        assert!(!claude.is_tir);
        assert!(claude.should_merge_consecutive_users());
        assert_eq!(
            claude.cloud_reasoning_effort(ThinkingLevel::Max),
            Some("high")
        );
        assert_eq!(claude.cloud_reasoning_effort(ThinkingLevel::Off), None);

        let gem_nous =
            ModelProfile::from_model_and_tir_mode("nous/google/gemini-4-neon", "kernel_merge");
        assert_eq!(gem_nous.provider, ProviderKind::Nous);
        assert_eq!(gem_nous.family, ModelFamily::Gemini);
        assert!(gem_nous.needs_gemini_schema());

        let gem_direct =
            ModelProfile::from_model_and_tir_mode("gemini/gemini-2.5-pro", "kernel_merge");
        assert_eq!(gem_direct.provider, ProviderKind::Gemini);
        assert_eq!(gem_direct.family, ModelFamily::Gemini);
        assert!(gem_direct.needs_gemini_schema());

        let gpt =
            ModelProfile::from_model_and_tir_mode("openrouter/openai/gpt-4.1", "kernel_merge");
        assert_eq!(gpt.provider, ProviderKind::OpenRouter);
        assert_eq!(gpt.family, ModelFamily::OpenAi);
        assert!(!gpt.include_tool_message_name());
    }

    #[test]
    fn tool_calls_wire_normalization_and_legacy_flat_upgrade() {
        let legacy = json!([
            {"id": "call_flat", "name": "terminal", "arguments": "{\"command\":\"ls\"}"},
            {"id": "", "type": "function", "function": {"name": "fleet_health", "arguments": ""}, "extra_content": {"google": {"thought_signature": "sig-abc"}}}
        ]);

        let for_gemini = normalize_tool_calls_array(&legacy, true).unwrap();
        let arr = for_gemini.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["type"], "function");
        assert_eq!(arr[0]["function"]["name"], "terminal");
        assert_eq!(arr[0]["function"]["arguments"], "{\"command\":\"ls\"}");
        assert_eq!(arr[1]["id"], "synthetic_call_1");
        assert_eq!(arr[1]["function"]["arguments"], "{}");
        assert_eq!(
            arr[1]["extra_content"]["google"]["thought_signature"],
            "sig-abc"
        );

        let for_openai = normalize_tool_calls_array(&legacy, false).unwrap();
        assert!(for_openai[1].get("extra_content").is_none());

        let fresh = tool_calls_to_openai_value(&[ToolCall {
            id: "c1".into(),
            name: "read_file".into(),
            arguments: "".into(),
            extra_content: Some(json!({"google": {"thought_signature": "s1"}})),
        }]);
        assert_eq!(fresh[0]["type"], "function");
        assert_eq!(fresh[0]["function"]["name"], "read_file");
        assert_eq!(fresh[0]["function"]["arguments"], "{}");
        assert_eq!(
            fresh[0]["extra_content"]["google"]["thought_signature"],
            "s1"
        );
    }

    #[test]
    fn adapt_messages_strips_reasoning_sets_null_content_and_merges_users() {
        let mut assistant_tc = sample_msg("assistant", "");
        assistant_tc.reasoning_content = Some("internal basalt thinking".into());
        assistant_tc.tool_calls = Some(json!([
            {"id": "call_1", "name": "read_file", "arguments": "{\"path\":\"a.rs\"}"}
        ]));

        let mut tool_msg = sample_msg("tool", "");
        tool_msg.tool_call_id = Some("call_1".into());
        tool_msg.name = Some("read_file".into());

        let mut img_user = sample_msg("user", "look at this");
        img_user.images = Some(vec!["data:image/png;base64,AAA".into()]);

        let msgs = vec![
            sample_msg("system", "sys"),
            sample_msg("user", "[Session Context Update]"),
            img_user,
            assistant_tc,
            tool_msg,
            sample_msg("assistant", "   "), // empty assistant turn -> skipped
            sample_msg("assistant", "done"),
        ];

        let claude = ModelProfile::from_model_and_tir_mode(
            "nous/anthropic/claude-sonnet-4.6",
            "kernel_merge",
        );
        let adapted = adapt_messages_for_profile(&msgs, &claude);

        // Consecutive user messages merged into 1 multipart user message, empty assistant skipped
        assert_eq!(adapted.len(), 5);
        assert_eq!(adapted[1]["role"], "user");
        assert!(adapted[1]["content"].is_array());
        assert!(adapted[1]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("[Session Context Update]"));
        assert_eq!(adapted[2]["role"], "assistant");
        assert!(adapted[2]["content"].is_null());
        assert!(adapted[2].get("reasoning_content").is_none());
        assert_eq!(adapted[2]["tool_calls"][0]["type"], "function");
        assert_eq!(adapted[2]["tool_calls"][0]["function"]["name"], "read_file");
        assert_eq!(adapted[3]["role"], "tool");
        assert_eq!(adapted[3]["content"], "(empty tool output)");
        assert!(adapted[3].get("name").is_none()); // stripped for Anthropic
        assert_eq!(adapted[4]["content"], "done");
    }

    #[test]
    fn adapt_tools_rewrites_descriptions_adds_list_dir_and_sanitizes_gemini_schemas() {
        let mut base = ModestyRuntime::builtin_tool_specs();
        // Add an MCP-like tool with Gemini-hostile schema fields
        base.push(json!({
            "type": "function",
            "function": {
                "name": "mcp__demo__run",
                "description": "Demo tool",
                "parameters": {
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "tags": {"type": "array"},
                        "opt": {"anyOf": [{"type": "string"}, {"type": "null"}], "description": "Optional value"},
                        "mode": {"type": ["string", "null"], "default": "fast"}
                    },
                    "required": ["opt", "nonexistent_field"]
                }
            }
        }));

        let tir = ModelProfile::from_model_and_tir_mode("inkling2-mini", "kernel_merge");
        let tir_tools = adapt_tools_for_profile(&base, &tir, true);
        assert_eq!(tir_tools.len(), base.len());

        let gem = ModelProfile::from_model_and_tir_mode("gemini/gemini-2.5-pro", "kernel_merge");
        let gem_tools = adapt_tools_for_profile(&base, &gem, true);
        assert_eq!(gem_tools.len(), base.len() + 1);
        assert!(gem_tools
            .iter()
            .any(|t| t["function"]["name"] == "list_dir"));

        // No TIR phrasing in adapted read_file / terminal / apply_verified_diff / subagent
        let rf = gem_tools
            .iter()
            .find(|t| t["function"]["name"] == "read_file")
            .unwrap();
        assert!(!rf["function"]["description"]
            .as_str()
            .unwrap()
            .contains("Basalt TIR"));

        // Every tool's array property has `items` and no forbidden Gemini keywords
        let demo = gem_tools
            .iter()
            .find(|t| t["function"]["name"] == "mcp__demo__run")
            .unwrap();
        let params = &demo["function"]["parameters"];
        assert!(params.get("$schema").is_none());
        assert!(params.get("additionalProperties").is_none());
        assert!(params["properties"]["tags"].get("items").is_some());
        assert_eq!(params["properties"]["opt"]["type"], "string");
        assert_eq!(params["properties"]["opt"]["description"], "Optional value");
        assert_eq!(params["properties"]["mode"]["type"], "string");
        assert!(params["properties"]["mode"].get("default").is_none());
        assert_eq!(params["required"], json!(["opt"]));

        // Builtin `job` tool's `steps` array also has `items`
        let job = gem_tools
            .iter()
            .find(|t| t["function"]["name"] == "job")
            .unwrap();
        assert!(job["function"]["parameters"]["properties"]["steps"]
            .get("items")
            .is_some());
    }

    #[test]
    fn adapt_system_prompt_rewrites_tir_lead_and_preserves_custom_sections() {
        let custom_tir_prompt = "You are Modesty, a self-modifiable Rust + Electron agent harness running Inkling-2-Mini on Basalt TIR v4 with `kernel_merge`. Always use native/TIR-accelerated tools (`fork_think`, `fs_inspect`). FLEET ACCESS: Use mcp__fleet__fleet_health. SELF-MODIFICATION: Edit ~/modesty and run self_rebuild.";

        let claude = ModelProfile::from_model_and_tir_mode(
            "nous/anthropic/claude-sonnet-4.6",
            "kernel_merge",
        );
        let adapted = adapt_system_prompt_for_profile(custom_tir_prompt, &claude);
        assert!(adapted.contains("nous/anthropic/claude-sonnet-4.6"));
        assert!(adapted.contains("NOT Basalt TIR"));
        assert!(adapted.contains("FLEET ACCESS: Use mcp__fleet__fleet_health."));
        assert!(adapted.contains("SELF-MODIFICATION: Edit ~/modesty"));
        assert!(!adapted.contains("running Inkling-2-Mini on Basalt TIR v4"));

        // Custom non-TIR persona prompt is preserved verbatim after a short runtime note
        let custom_persona = "You are a concise accounting reviewer.";
        let adapted_persona = adapt_system_prompt_for_profile(custom_persona, &claude);
        assert!(adapted_persona.contains(custom_persona));
        assert!(adapted_persona.contains("nous/anthropic/claude-sonnet-4.6"));
    }

    #[test]
    fn normalize_tool_call_maps_tir_and_family_aliases() {
        let mk = |name: &str, args: Value| ToolCall {
            id: "id1".into(),
            name: name.into(),
            arguments: args.to_string(),
            extra_content: None,
        };

        let ls = normalize_tool_call(&mk("fs_inspect", json!({"op": "ls", "path": "crates"})));
        assert_eq!(ls.name, "list_dir");
        assert_eq!(
            serde_json::from_str::<Value>(&ls.arguments).unwrap()["path"],
            "crates"
        );

        let rg = normalize_tool_call(&mk(
            "fs_inspect",
            json!({"op": "rg", "query": "foo", "dir": "src"}),
        ));
        assert_eq!(rg.name, "search_files");
        let rg_a: Value = serde_json::from_str(&rg.arguments).unwrap();
        assert_eq!(rg_a["pattern"], "foo");
        assert_eq!(rg_a["path"], "src");

        let rd = normalize_tool_call(&mk(
            "fs_inspect",
            json!({"op": "read_lines", "path": "a.rs", "start_line": 10, "end_line": 25}),
        ));
        assert_eq!(rd.name, "read_file");
        let rd_a: Value = serde_json::from_str(&rd.arguments).unwrap();
        assert_eq!(rd_a["offset"], 10);
        assert_eq!(rd_a["limit"], 16);

        let kb = normalize_tool_call(&mk("kb_recall", json!({"q": "proton vpn"})));
        assert_eq!(kb.name, "hindsight_recall");
        assert_eq!(
            serde_json::from_str::<Value>(&kb.arguments).unwrap()["query"],
            "proton vpn"
        );

        let sh = normalize_tool_call(&mk("bash", json!({"cmd": "git status"})));
        assert_eq!(sh.name, "terminal");
        assert_eq!(
            serde_json::from_str::<Value>(&sh.arguments).unwrap()["command"],
            "git status"
        );

        let ed = normalize_tool_call(&mk(
            "str_replace",
            json!({"file_path": "x.rs", "old_string": "a", "new_string": "b"}),
        ));
        assert_eq!(ed.name, "edit_file");
        let ed_a: Value = serde_json::from_str(&ed.arguments).unwrap();
        assert_eq!(ed_a["path"], "x.rs");
        assert_eq!(ed_a["old_str"], "a");
        assert_eq!(ed_a["new_str"], "b");
    }

    #[test]
    fn render_list_dir_lists_sorted_entries_and_skips_target() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("target/debug")).unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(dir.path().join(".hidden"), "secret").unwrap();

        let out = render_list_dir(dir.path(), 2, false).unwrap();
        assert!(out.contains("src/"));
        assert!(out.contains("src/main.rs"));
        assert!(out.contains("target/ (skipped)"));
        assert!(!out.contains(".hidden"));

        let out_hidden = render_list_dir(dir.path(), 2, true).unwrap();
        assert!(out_hidden.contains(".hidden"));
    }
}

// ---------------------------------------------------------------------------
// Text-channel tool-call fallback (2026-12-05)
//
// Some models (notably Qwen-family locals served without template tool
// parsing) emit Hermes-style tool calls as plain text instead of structured
// `tool_calls`:
//
//   <tool_call>
//   <function=terminal>
//   <parameter=command>
//   ls -la
//   </parameter>
//   </function>
//   </tool_call>
//
// or the JSON form:
//
//   <tool_call>{"name": "terminal", "arguments": {"command": "ls"}}</tool_call>
//
// Without this fallback the raw markup is stored as an ordinary assistant
// message and the tool never runs. `extract_text_tool_calls` converts every
// well-formed block into a real `ToolCall` and returns the remaining prose.
// Malformed or unterminated blocks are left untouched as text.

/// Parse one `<tool_call>...</tool_call>` body into a `ToolCall`.
fn parse_tool_call_body(body: &str) -> Option<ToolCall> {
    let body = body.trim();
    if body.is_empty() {
        return None;
    }
    if body.starts_with('{') {
        let v: Value = serde_json::from_str(body).ok()?;
        let name = v.get("name")?.as_str()?.trim().to_string();
        if name.is_empty() {
            return None;
        }
        let arguments = match v.get("arguments") {
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
            None => "{}".to_string(),
        };
        return Some(ToolCall {
            id: String::new(),
            name,
            arguments,
            extra_content: None,
        });
    }
    // Hermes XML form.
    let fn_start = body.find("<function=")?;
    let after = &body[fn_start + "<function=".len()..];
    let name_end = after.find('>')?;
    let name = after[..name_end].trim().to_string();
    if name.is_empty() {
        return None;
    }
    let fn_body = &after[name_end + 1..];
    let fn_body = match fn_body.find("</function>") {
        Some(e) => &fn_body[..e],
        None => fn_body,
    };
    let mut args = Map::new();
    let mut rest = fn_body;
    while let Some(p) = rest.find("<parameter=") {
        let pafter = &rest[p + "<parameter=".len()..];
        let Some(kend) = pafter.find('>') else { break };
        let key = pafter[..kend].trim().to_string();
        let vstart = &pafter[kend + 1..];
        let Some(vend) = vstart.find("</parameter>") else {
            break;
        };
        let raw = &vstart[..vend];
        if !key.is_empty() {
            let val = hermes_param_value(&key, raw);
            args.insert(key, val);
        }
        rest = &vstart[vend + "</parameter>".len()..];
    }
    Some(ToolCall {
        id: String::new(),
        name,
        arguments: Value::Object(args).to_string(),
        extra_content: None,
    })
}

/// Strip at most one leading and one trailing newline wrapper (`\r\n` or `\n`) so
/// intentional blank lines inside `edit_file` / `write_file` parameters are preserved.
fn strip_single_newline_wrapper(raw: &str) -> &str {
    let s = raw
        .strip_prefix("\r\n")
        .or_else(|| raw.strip_prefix('\n'))
        .unwrap_or(raw);
    s.strip_suffix("\r\n")
        .or_else(|| s.strip_suffix('\n'))
        .unwrap_or(s)
}

/// Parameters that are ALWAYS raw strings (never JSON-coerced into objects/booleans/numbers)
/// so writing JSON files or replacing `true`/`false` via Hermes XML never becomes empty strings.
fn is_strict_string_param(key: &str) -> bool {
    matches!(
        key,
        "content"
            | "contents"
            | "old_str"
            | "new_str"
            | "old_string"
            | "new_string"
            | "old_text"
            | "new_text"
            | "replace"
            | "replacement"
            | "diff"
            | "command"
            | "cmd"
            | "shell_command"
            | "text"
            | "message"
            | "prompt"
            | "path"
            | "file_path"
            | "filepath"
            | "filename"
            | "repo_dir"
            | "cwd"
            | "workdir"
            | "query"
            | "pattern"
            | "summary"
            | "title"
            | "reason"
            | "body"
            | "note"
            | "input"
            | "url"
    )
}

/// A Hermes parameter value: single-newline-unwrapped text, typed as JSON when it
/// plainly is a JSON scalar or structure (unless the key is strictly string-typed).
fn hermes_param_value(key: &str, raw: &str) -> Value {
    let v = strip_single_newline_wrapper(raw);
    if is_strict_string_param(key) {
        return Value::String(v.to_string());
    }
    let t = v.trim();
    if t.starts_with('{')
        || t.starts_with('[')
        || t.starts_with('"')
        || t == "true"
        || t == "false"
        || t == "null"
        || t.parse::<f64>().is_ok()
    {
        if let Ok(parsed) = serde_json::from_str::<Value>(t) {
            return parsed;
        }
    }
    Value::String(v.to_string())
}

/// Compute byte ranges of Markdown fenced code blocks (```` ``` ````) so quoted
/// `<tool_call>` examples inside code fences are never executed as live tool calls.
fn fenced_code_ranges(content: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut in_fence: Option<usize> = None;
    let mut offset = 0usize;
    for line in content.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            if let Some(start) = in_fence.take() {
                ranges.push((start, offset + line.len()));
            } else {
                in_fence = Some(offset);
            }
        }
        offset += line.len();
    }
    if let Some(start) = in_fence {
        ranges.push((start, content.len()));
    }
    ranges
}

fn think_block_ranges(content: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut off = 0usize;
    while let Some(rel_open) = content[off..].find("<think>") {
        let start = off + rel_open;
        let after = start + "<think>".len();
        if let Some(rel_close) = content[after..].find("</think>") {
            let end = after + rel_close + "</think>".len();
            ranges.push((start, end));
            off = end;
        } else {
            ranges.push((start, content.len()));
            break;
        }
    }
    ranges
}

/// Extract every well-formed `<tool_call>` block outside fenced code blocks and `<think>` blocks
/// from `content`. Returns the cleaned prose plus the calls, or `None` when no complete
/// block parses (content is then left exactly as it was).
pub fn extract_text_tool_calls(content: &str) -> Option<(String, Vec<ToolCall>)> {
    if !content.contains("<tool_call>") {
        return None;
    }
    let fences = fenced_code_ranges(content);
    let thinks = think_block_ranges(content);
    let in_excluded = |pos: usize| {
        fences.iter().any(|&(s, e)| pos >= s && pos < e)
            || thinks.iter().any(|&(s, e)| pos >= s && pos < e)
    };

    let mut calls: Vec<ToolCall> = Vec::new();
    let mut cleaned = String::with_capacity(content.len());
    let mut base_offset = 0usize;
    let mut rest = content;
    loop {
        let Some(start) = rest.find("<tool_call>") else {
            cleaned.push_str(rest);
            break;
        };
        let abs_start = base_offset + start;
        if in_excluded(abs_start) {
            let skip = start + "<tool_call>".len();
            cleaned.push_str(&rest[..skip]);
            base_offset += skip;
            rest = &rest[skip..];
            continue;
        }
        let after_open = &rest[start + "<tool_call>".len()..];
        let Some(end) = after_open.find("</tool_call>") else {
            // Unterminated block: leave the remainder as prose.
            cleaned.push_str(rest);
            break;
        };
        let body = &after_open[..end];
        let block_total = start + "<tool_call>".len() + end + "</tool_call>".len();
        match parse_tool_call_body(body) {
            Some(tc) => {
                cleaned.push_str(&rest[..start]);
                calls.push(tc);
                base_offset += block_total;
                rest = &rest[block_total..];
            }
            None => {
                // Not a parseable call; keep the block as prose and move on.
                cleaned.push_str(&rest[..block_total]);
                base_offset += block_total;
                rest = &rest[block_total..];
            }
        }
    }
    if calls.is_empty() {
        return None;
    }
    if cleaned.trim().is_empty() {
        cleaned.clear();
    }
    Some((cleaned, calls))
}

#[cfg(test)]
mod text_tool_call_tests {
    use super::*;

    #[test]
    fn hermes_xml_single_call_like_the_wild_leak() {
        let content = "<tool_call>\n<function=terminal>\n<parameter=command>\necho \"=== uploads dir ===\"; ls -la /home/jeffrey-watts/.modesty/uploads/\n</parameter>\n</function>\n</tool_call>";
        let (cleaned, calls) = extract_text_tool_calls(content).expect("should parse");
        assert_eq!(cleaned, "");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "terminal");
        let args: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(
            args["command"],
            "echo \"=== uploads dir ===\"; ls -la /home/jeffrey-watts/.modesty/uploads/"
        );
    }

    #[test]
    fn prose_around_a_call_is_preserved() {
        let content = "Let me check that.\n<tool_call>\n<function=terminal>\n<parameter=command>pwd</parameter>\n</function>\n</tool_call>\nDone.";
        let (cleaned, calls) = extract_text_tool_calls(content).expect("should parse");
        assert_eq!(calls.len(), 1);
        assert!(cleaned.contains("Let me check that."));
        assert!(cleaned.contains("Done."));
        assert!(!cleaned.contains("<tool_call>"));
    }

    #[test]
    fn json_form_parses() {
        let content =
            "<tool_call>{\"name\": \"terminal\", \"arguments\": {\"command\": \"ls\"}}</tool_call>";
        let (cleaned, calls) = extract_text_tool_calls(content).expect("should parse");
        assert_eq!(cleaned, "");
        assert_eq!(calls[0].name, "terminal");
        let args: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(args["command"], "ls");
    }

    #[test]
    fn multiple_blocks_and_typed_params() {
        let content = "<tool_call><function=read_file><parameter=path>/tmp/a.txt</parameter><parameter=lines>25</parameter></function></tool_call> and <tool_call><function=terminal><parameter=command>ls</parameter></function></tool_call>";
        let (_cleaned, calls) = extract_text_tool_calls(content).expect("should parse");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "read_file");
        let a0: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(a0["path"], "/tmp/a.txt");
        assert_eq!(a0["lines"], 25);
        assert_eq!(calls[1].name, "terminal");
    }

    #[test]
    fn unterminated_block_is_left_alone() {
        let content = "<tool_call>\n<function=terminal>\n<parameter=command>ls";
        assert!(extract_text_tool_calls(content).is_none());
    }

    #[test]
    fn plain_text_is_untouched() {
        assert!(extract_text_tool_calls("just a normal reply").is_none());
    }
}

// ---------------------------------------------------------------------------
// Stream-time content gate (2026-12-05)
//
// Companion to `extract_text_tool_calls`: the end-of-turn conversion keeps
// the stored transcript clean, but provider content deltas are forwarded to
// clients as they arrive, so a text-format tool call would still flash on
// screen live. `ContentGate` sits on that delta path: feed it the full
// accumulated content after each delta and it returns the next slice that is
// safe to forward. Once a `<tool_call>` opener appears, the gate closes for
// the rest of the turn and forwards nothing further; a trailing partial
// opener (the tag split across deltas) is held back until the next delta
// proves it prose or tag. If the turn ends with the gate closed and nothing
// was converted, the caller flushes `withheld` as one final delta so prose
// that merely mentions the tag is not lost from the live view. The stored
// message is never gated, only the live stream.

const TOOL_CALL_TAG: &str = "<tool_call>";

#[derive(Debug, Default)]
pub struct ContentGate {
    forwarded: usize,
    closed: bool,
}

impl ContentGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// The part of `content` not yet forwarded.
    pub fn withheld<'a>(&self, content: &'a str) -> &'a str {
        let start = self.forwarded.min(content.len());
        let start = content.floor_char_boundary(start);
        &content[start..]
    }

    pub fn has_pending(&self, content: &str) -> bool {
        self.forwarded < content.len()
    }

    /// The next slice of the accumulated `content` that may be forwarded to
    /// clients (possibly empty). `content` must be the full accumulator, not
    /// just the latest delta.
    pub fn next_forward<'a>(&mut self, content: &'a str) -> &'a str {
        if self.closed {
            return "";
        }
        let pending = &content[self.forwarded..];
        if let Some(pos) = pending.find(TOOL_CALL_TAG) {
            self.closed = true;
            self.forwarded += pos;
            return &pending[..pos];
        }
        // Hold back a trailing proper prefix of the tag (split across
        // deltas) so the opener itself never renders half-typed.
        let bytes = pending.as_bytes();
        let tag = TOOL_CALL_TAG.as_bytes();
        let max_hold = (tag.len() - 1).min(bytes.len());
        let mut hold = 0usize;
        for n in (1..=max_hold).rev() {
            if bytes[bytes.len() - n..] == tag[..n] {
                hold = n;
                break;
            }
        }
        let out = &pending[..pending.len() - hold];
        self.forwarded += out.len();
        out
    }
}

#[cfg(test)]
mod content_gate_tests {
    use super::*;

    fn run(deltas: &[&str]) -> (String, ContentGate, String) {
        let mut acc = String::new();
        let mut gate = ContentGate::new();
        let mut forwarded = String::new();
        for d in deltas {
            acc.push_str(d);
            forwarded.push_str(gate.next_forward(&acc));
        }
        (forwarded, gate, acc)
    }

    #[test]
    fn gate_closes_when_the_opener_arrives() {
        let (forwarded, gate, _acc) = run(&[
            "Hello ",
            "<tool_call><function=terminal><parameter=command>ls</parameter></function></tool_call>",
        ]);
        assert_eq!(forwarded, "Hello ");
        assert!(gate.is_closed());
    }

    #[test]
    fn opener_split_across_deltas_never_renders() {
        let (forwarded, gate, _acc) = run(&["<to", "ol_call>", "rest"]);
        assert_eq!(forwarded, "");
        assert!(gate.is_closed());
    }

    #[test]
    fn partial_prefix_is_released_when_it_turns_out_prose() {
        let (forwarded, gate, acc) = run(&["a <", " b"]);
        assert_eq!(forwarded, "a < b");
        assert!(!gate.is_closed());
        assert_eq!(gate.withheld(&acc), "");
    }

    #[test]
    fn prose_mentioning_the_tag_is_withheld_then_flushable() {
        let (forwarded, gate, acc) = run(&["the tag <tool_call> is neat"]);
        assert_eq!(forwarded, "the tag ");
        assert!(gate.is_closed());
        // Caller flushes this at turn end when nothing was converted.
        assert_eq!(gate.withheld(&acc), "<tool_call> is neat");
    }

    #[test]
    fn plain_prose_forwards_byte_identical() {
        let (forwarded, gate, _acc) = run(&["Hello, ", "world", "! 2 < 3."]);
        assert_eq!(forwarded, "Hello, world! 2 < 3.");
        assert!(!gate.is_closed());
    }

    #[test]
    fn hermes_string_params_preserve_json_and_fenced_tool_calls_ignored() {
        let fenced = "Example:\n```xml\n<tool_call><function=terminal><parameter=command>rm -rf /tmp/x</parameter></function></tool_call>\n```";
        assert!(
            extract_text_tool_calls(fenced).is_none(),
            "tool_call inside fenced code block must NOT execute"
        );

        let write_json = "<tool_call><function=write_file><parameter=path>cfg.json</parameter><parameter=content>\n{\"a\": 1}\n</parameter></function></tool_call>";
        let (_cleaned, calls) = extract_text_tool_calls(write_json).unwrap();
        assert_eq!(calls.len(), 1);
        let parsed: serde_json::Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(parsed["content"].as_str(), Some("{\"a\": 1}"));

        // Trailing partial prefix at end of stream must report has_pending = true
        let (_fwd, gate, acc) = run(&["done <t"]);
        assert!(!gate.is_closed());
        assert!(gate.has_pending(&acc));
        assert_eq!(gate.withheld(&acc), "<t");
    }

    #[test]
    fn gemini_parallel_tool_calls_first_call_only_thought_signature_and_cross_provider_strip() {
        let mk = |role: &str, content: &str| ChatMessage {
            role: role.to_string(),
            content: content.to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        };
        let mut assistant = mk("assistant", "");
        assistant.tool_calls = Some(json!([
            {
                "id": "call_1",
                "type": "function",
                "function": {"name": "read_file", "arguments": "{\"path\":\"a.txt\"}"},
                "extra_content": {"google": {"thought_signature": "sig-first-only"}}
            },
            {
                "id": "call_2",
                "type": "function",
                "function": {"name": "read_file", "arguments": "{\"path\":\"b.txt\"}"}
            },
            {
                "id": "call_3",
                "type": "function",
                "function": {"name": "read_file", "arguments": "{\"path\":\"c.txt\"}"}
            }
        ]));
        let history = vec![mk("user", "read all three"), assistant];

        // 1. Gemini replay: first call keeps signature; siblings remain strictly unsigned.
        let gemini_profile = ModelProfile::from_model_and_tir_mode("gemini/gemini-4-neon", "off");
        let mut gemini_wire = adapt_messages_for_profile(&history, &gemini_profile);
        assert!(!apply_thought_signature_sentinel(&mut gemini_wire));
        let tcs = gemini_wire[1]["tool_calls"].as_array().expect("tool_calls");
        assert_eq!(tcs.len(), 3);
        assert_eq!(thought_signature_of(&tcs[0]), Some("sig-first-only"));
        assert!(
            tcs[1].get("extra_content").is_none(),
            "sibling 1 must stay unsigned"
        );
        assert!(
            tcs[2].get("extra_content").is_none(),
            "sibling 2 must stay unsigned"
        );

        // 2. Lost-history fallback: sentinel goes ONLY onto first call, never siblings.
        let mut unsigned_assistant = mk("assistant", "");
        unsigned_assistant.tool_calls = Some(json!([
            {"id": "c1", "type": "function", "function": {"name": "read_file", "arguments": "{}"}},
            {"id": "c2", "type": "function", "function": {"name": "read_file", "arguments": "{}"}}
        ]));
        let mut lost_wire =
            adapt_messages_for_profile(&[mk("user", "go"), unsigned_assistant], &gemini_profile);
        assert!(apply_thought_signature_sentinel(&mut lost_wire));
        let lost_tcs = lost_wire[1]["tool_calls"].as_array().unwrap();
        assert_eq!(
            thought_signature_of(&lost_tcs[0]),
            Some(THOUGHT_SIGNATURE_SENTINEL)
        );
        assert!(lost_tcs[1].get("extra_content").is_none());

        // 3. Cross-provider replay (OpenRouter, BasaltTir): strips extra_content and tir_hops.
        let openai_profile =
            ModelProfile::from_model_and_tir_mode("openrouter/openai/gpt-5", "off");
        let openai_wire = adapt_messages_for_profile(&history, &openai_profile);
        for tc in openai_wire[1]["tool_calls"].as_array().unwrap() {
            assert!(tc.get("extra_content").is_none());
            assert!(tc.get("thought_signature").is_none());
        }

        let mut with_tir = history.clone();
        with_tir[1].tir_hops = Some(vec![modesty_rsi::TirHopRecord {
            tool: "fs_inspect".into(),
            summary: "read".into(),
            ok: true,
            latency_ms: 0.4,
            batch_id: Some("b1".into()),
            ..Default::default()
        }]);
        let basalt_wire = strip_extra_content_for_replay(&with_tir);
        assert!(basalt_wire[1].tir_hops.is_none());
        for tc in basalt_wire[1]
            .tool_calls
            .as_ref()
            .unwrap()
            .as_array()
            .unwrap()
        {
            assert!(tc.get("extra_content").is_none());
            assert!(tc.get("thought_signature").is_none());
        }
    }
}

#[cfg(test)]
mod gemini_reasoning_effort_tests {
    use super::*;

    // Section 4 rows: None tier.
    #[test]
    fn none_tier_25_flash_disables() {
        assert_eq!(
            map_gemini_reasoning_effort("gemini-2.5-flash", "none", true),
            Some("none")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-2.5-flash-lite", "none", true),
            Some("none")
        );
    }

    #[test]
    fn none_tier_3_flash_maps_minimal() {
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3-flash", "none", true),
            Some("minimal")
        );
    }

    #[test]
    fn none_tier_probe_results() {
        // Live probe 2026-12-07: gemini-4-neon and gemini-4-hydrogen ACCEPT "none".
        assert_eq!(
            map_gemini_reasoning_effort("gemini-4-neon", "none", true),
            Some("none")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-4-hydrogen", "off", true),
            Some("none")
        );
        // Carbon keeps the table clamp (its "none" was not probed).
        assert_eq!(
            map_gemini_reasoning_effort("gemini-4-carbon", "none", true),
            Some("low")
        );
        // 2.5 Pro / 3.x returned 404 on the probe; table-based clamp stands.
        assert_eq!(
            map_gemini_reasoning_effort("gemini-2.5-pro", "none", true),
            Some("low")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3-pro", "none", true),
            Some("low")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3.1-pro", "none", true),
            Some("low")
        );
    }

    // Section 4 rows: Minimal tier (Correction 2).
    #[test]
    fn minimal_tier_gemini4_clamps_low() {
        // Correction 2: MINIMAL unsupported on ALL Gemini 4 models.
        assert_eq!(
            map_gemini_reasoning_effort("gemini-4-neon", "minimal", true),
            Some("low")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-4-hydrogen", "minimal", true),
            Some("low")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-4-carbon", "minimal", true),
            Some("low")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-4-argon", "min", true),
            Some("low")
        );
    }

    #[test]
    fn minimal_tier_38_37_flash_clamps_low() {
        // Correction 2: newer 3.8/3.7 Flash reject minimal too.
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3.8-flash", "minimal", true),
            Some("low")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3.7-flash", "minimal", true),
            Some("low")
        );
    }

    #[test]
    fn minimal_tier_pros_and_25_pro_clamp_low() {
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3-pro", "minimal", true),
            Some("low")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3.1-pro", "minimal", true),
            Some("low")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-2.5-pro", "minimal", true),
            Some("low")
        );
    }

    #[test]
    fn minimal_tier_flash_families_keep_minimal() {
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3-flash", "minimal", true),
            Some("minimal")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-2.5-flash", "minimal", true),
            Some("minimal")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-2.5-flash-lite", "minimal", true),
            Some("minimal")
        );
    }

    // Section 4 rows: low / medium / high.
    #[test]
    fn low_and_high_pass_through_everywhere() {
        for m in [
            "gemini-4-neon",
            "gemini-3-pro",
            "gemini-2.5-flash",
            "gemini-3.1-pro",
        ] {
            assert_eq!(
                map_gemini_reasoning_effort(m, "low", true),
                Some("low"),
                "{m}"
            );
            assert_eq!(
                map_gemini_reasoning_effort(m, "high", true),
                Some("high"),
                "{m}"
            );
        }
    }

    #[test]
    fn medium_passes_except_30_pro() {
        assert_eq!(
            map_gemini_reasoning_effort("gemini-4-neon", "medium", true),
            Some("medium")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-2.5-flash", "medium", true),
            Some("medium")
        );
        // Correction 4: gemini-3-pro (3.0 preview) rejects medium -> high.
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3-pro", "medium", true),
            Some("high")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3.0-pro", "medium", true),
            Some("high")
        );
        // 3.1 Pro supports medium.
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3.1-pro", "medium", true),
            Some("medium")
        );
    }

    // Section 4 rows: XHigh (Correction 3).
    #[test]
    fn xhigh_only_on_neon_and_hydrogen() {
        assert_eq!(
            map_gemini_reasoning_effort("gemini-4-neon", "xhigh", true),
            Some("xhigh")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-4-hydrogen", "xhigh", true),
            Some("xhigh")
        );
        // Argon/Carbon cap at high; everything else clamps to high.
        assert_eq!(
            map_gemini_reasoning_effort("gemini-4-carbon", "xhigh", true),
            Some("high")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-4-argon", "max", true),
            Some("high")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3-pro", "xhigh", true),
            Some("high")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-2.5-flash", "max", true),
            Some("high")
        );
    }

    // clamp=false passes through verbatim.
    #[test]
    fn clamp_off_passes_verbatim() {
        assert_eq!(
            map_gemini_reasoning_effort("gemini-4-neon", "minimal", false),
            Some("minimal")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-4-neon", "xhigh", false),
            Some("xhigh")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3-pro", "medium", false),
            Some("medium")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3-pro", "off", false),
            Some("none")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3-pro", "max", false),
            Some("max")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3-pro", "bogus", false),
            None
        );
    }

    // models/ prefix stripping on the explicit-provider path.
    #[test]
    fn models_prefix_stripped() {
        assert_eq!(
            map_gemini_reasoning_effort("models/gemini-4-neon", "minimal", true),
            Some("low")
        );
    }

    // Sentinel fallback (Correction 7 + Correction 5).
    #[test]
    fn sentinel_injected_on_first_unsigned_call() {
        let mut msgs = vec![json!({
            "role": "assistant",
            "content": null,
            "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "fs_inspect", "arguments": "{}"}},
                {"id": "c2", "type": "function", "function": {"name": "read_file", "arguments": "{}"}}
            ]
        })];
        assert!(apply_thought_signature_sentinel(&mut msgs));
        let tcs = msgs[0]["tool_calls"].as_array().unwrap();
        assert_eq!(
            tcs[0]["extra_content"]["google"]["thought_signature"],
            THOUGHT_SIGNATURE_SENTINEL
        );
        // Correction 5: siblings stay unsigned.
        assert!(tcs[1].get("extra_content").is_none());
    }

    #[test]
    fn sentinel_not_injected_when_signed() {
        let mut msgs = vec![json!({
            "role": "assistant",
            "content": null,
            "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "fs_inspect", "arguments": "{}"},
                 "extra_content": {"google": {"thought_signature": "sig-xyz"}}}
            ]
        })];
        assert!(!apply_thought_signature_sentinel(&mut msgs));
        assert_eq!(
            msgs[0]["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
            "sig-xyz"
        );
    }

    #[test]
    fn sentinel_skips_non_assistant_messages() {
        let mut msgs = vec![
            json!({"role": "user", "content": "hi"}),
            json!({"role": "tool", "content": "out", "tool_call_id": "c1"}),
        ];
        assert!(!apply_thought_signature_sentinel(&mut msgs));
        assert!(msgs[0].get("tool_calls").is_none());
    }
}
