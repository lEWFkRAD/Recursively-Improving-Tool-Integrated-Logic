use serde_json::{json, Map, Value};

use super::profile::{ModelFamily, ModelProfile};
use crate::{ChatMessage, ToolCall};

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
            // Merge consecutive text-only assistant turns for strict-alternation families
            // (Anthropic / Gemini) so interrupted/replayed histories never trigger HTTP 400.
            if merge_users && norm_tc.is_none() && !has_images {
                if let Some(prev) = out.last_mut() {
                    let prev_is_plain_assistant = prev.get("role").and_then(|v| v.as_str())
                        == Some("assistant")
                        && prev.get("tool_calls").is_none()
                        && prev.get("content").is_some_and(Value::is_string);
                    if prev_is_plain_assistant {
                        if let Some(prev_text) =
                            prev.get_mut("content").and_then(|v| v.as_str().map(str::to_string))
                        {
                            let merged = if prev_text.is_empty() {
                                msg.content.clone()
                            } else if msg.content.is_empty() {
                                prev_text
                            } else {
                                format!("{prev_text}\n\n{}", msg.content)
                            };
                            prev["content"] = Value::String(merged);
                            continue;
                        }
                    }
                }
            }
            let mut obj = Map::new();
            obj.insert("role".to_string(), Value::String("assistant".to_string()));
            if norm_tc.is_some() && msg.content.trim().is_empty() && !has_images {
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
            // Anthropic rejects empty `{type: "text", text: ""}` content blocks with HTTP 400.
            if !msg.content.trim().is_empty() {
                parts.push(json!({"type": "text", "text": msg.content}));
            }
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

/// Returns true if a tool should be kept in Freehand / minimal harness mode.
///
/// Minimal mode keeps clean general primitives + Modesty's real safety/delivery/integration
/// boundaries while collapsing redundant read/search/diff helpers (`read_file`, `search_files`,
/// `list_dir`, `apply_verified_diff`, `session_stats`) that a frontier model handles directly
/// through `terminal` and its visible turn meter.
pub fn is_minimal_mode_allowed_tool(name: &str) -> bool {
    if name.starts_with("mcp__") {
        return true;
    }
    matches!(
        name,
        "terminal"
            | "edit_file"
            | "write_file"
            | "bg_task"
            | "subagent"
            | "job"
            | "file_attach"
            | "ask_user"
            | "web_search"
            | "web_fetch"
            | "self_rebuild"
            | "memory_update"
            | "hindsight_recall"
            | "hindsight_retain"
            | "hindsight_reflect"
            | "load_skill"
            | "mcp_plugin"
            | "plan_set"
            | "plan_step"
            | "goal_update"
            | "search_session"
            | "read_session"
            | "body_state"
            | "peer_list"
            | "peer_message"
    )
}

/// Adapt tools for Freehand / minimal harness mode on non-TIR models:
/// - Omits `list_dir` and filters out redundant overlapping read/search/diff tools (`read_file`,
///   `search_files`, `apply_verified_diff`, `session_stats`).
/// - Applies non-TIR descriptions and provider schema sanitization to all remaining tools.
pub fn adapt_tools_for_profile_minimal(tools: &[Value], profile: &ModelProfile) -> Vec<Value> {
    if profile.is_tir {
        return tools.to_vec();
    }
    let adapted = adapt_tools_for_profile(tools, profile, false);
    adapted
        .into_iter()
        .filter(|spec| {
            spec.pointer("/function/name")
                .and_then(|v| v.as_str())
                .is_none_or(is_minimal_mode_allowed_tool)
        })
        .collect()
}

/// Short, purely descriptive Freehand-style runtime prompt lead for frontier cloud models.
/// Avoids local TIR rules, prescriptive step-by-step workflows, and effort boosters while keeping
/// Modesty's real environment description and safety/delivery contracts clear.
pub fn minimal_frontier_system_lead(profile: &ModelProfile) -> String {
    let model_label = if profile.raw_model.trim().is_empty() {
        "a frontier model"
    } else {
        profile.raw_model.trim()
    };
    format!(
        "You are Modesty, a self-modifiable Rust + Electron agent harness running on `{model_label}` in minimal (Freehand) mode.\n\
Runtime:\n\
- Use `terminal` (with optional `timeout_secs` up to 1800s) for inspecting files, searching, git, tests, and builds; use `edit_file` / `write_file` for clean file edits, and `bg_task` for detached long-running processes.\n\
- Tool outputs include a compact `[meter: ...]` line with elapsed wall time, round/step budget, and estimated context occupancy so you can pace your work directly.\n\
- Deliver user-facing files/pages via `file_attach` (never paste raw `/api/file` or localhost links). Use `web_search`/`web_fetch` for external facts.\n\
- Your own harness source is in `~/modesty` (`SELF_MAP.md`); apply verified self-changes with `self_rebuild`. Never weaken hard-deny safety patterns, secret redaction, or audit triggers.\n\
- Optional capabilities: `subagent` (parallel subtasks when worthwhile), `job` (multi-hour durable runs), `mcp_plugin` / `mcp__*` (fleet, browser, and deferred plugins), `load_skill`, `memory_update` / `hindsight_*`, and `/goal`/`/plan` tools when active."
    )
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
        "session_stats" => Some(
            "Inspect verified telemetry from rsi.db for this session (default) or recent sessions: outer harness tool counts, KV cache hit rates, context occupancy (context_tokens / peak_prompt_tokens), and decode tok/s. Always call this when asked about tool usage counts, context usage, or speed telemetry instead of guessing from memory.",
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

    if out.get("type").and_then(|v| v.as_str()) == Some("array") && !out.contains_key("items") {
        out.insert("items".to_string(), json!({"type": "object"}));
    }

    // Gemini rejects `object` parameters with an empty or missing `properties` map when a tool
    // declares an object field without sub-properties (e.g. generic `arguments: {"type": "object"}`).
    // Keep `properties` valid on root and preserve non-empty nested objects; for Gemini, coerce
    // schema-less nested `object` nodes (`type: "object"` with no `properties`) to `string` only
    // when they aren't root? No — keep `type: "object"` (which Gemini OpenAI-compat accepts on
    // `mcp_plugin.arguments` / `job.steps`), and ensure nested `object` never carries invalid keys.
    if gemini_strict {
        if let Some(Value::Array(vals)) = out.get_mut("enum") {
            // Gemini requires enum values to be strings.
            let mut stringified = Vec::with_capacity(vals.len());
            for v in vals.iter() {
                match v {
                    Value::String(s) => stringified.push(Value::String(s.clone())),
                    Value::Number(n) => stringified.push(Value::String(n.to_string())),
                    Value::Bool(b) => stringified.push(Value::String(b.to_string())),
                    _ => {}
                }
            }
            if stringified.is_empty() {
                out.remove("enum");
            } else {
                *vals = stringified;
                out.insert("type".to_string(), Value::String("string".to_string()));
            }
        }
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
