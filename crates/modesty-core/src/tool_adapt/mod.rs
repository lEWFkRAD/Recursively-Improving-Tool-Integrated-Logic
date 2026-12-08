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

pub mod alias;
pub mod content_gate;
pub mod profile;
pub mod schema;
pub mod text_calls;

pub use alias::{normalize_tool_call, render_list_dir};
pub use content_gate::ContentGate;
pub use profile::{
    apply_thought_signature_sentinel, detect_model_family, is_tir_capable_local_model,
    map_gemini_reasoning_effort, strip_extra_content_for_replay, thought_signature_of, ModelFamily,
    ModelProfile, ProviderKind, THOUGHT_SIGNATURE_SENTINEL,
};
pub use schema::{
    adapt_messages_for_profile, adapt_system_prompt_for_profile, adapt_tools_for_profile,
    list_dir_tool_spec, normalize_arguments_string, normalize_tool_calls_array,
    sanitize_tool_spec_schema, tool_calls_to_openai_value,
};
pub use text_calls::extract_text_tool_calls;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModestyRuntime;
    use crate::{ChatMessage, ThinkingLevel, ToolCall};
    use serde_json::{json, Value};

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
