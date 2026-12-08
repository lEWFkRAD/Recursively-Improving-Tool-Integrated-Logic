//! Shared OpenAI-compatible request body builder with per-provider quirk hooks.

use serde_json::{json, Value};

use crate::config::{ModestyConfig, ThinkingLevel};
use crate::store::ChatMessage;
use crate::tool_adapt::{self, ModelFamily, ModelProfile, ProviderKind};

use super::BasaltRequestOptions;

/// Resolve the wire model identifier (stripping provider routing prefixes when present).
pub(crate) fn wire_model_name(trimmed_model: &str, provider: ProviderKind) -> &str {
    match provider {
        ProviderKind::OpenRouter => trimmed_model
            .strip_prefix("openrouter/")
            .or_else(|| trimmed_model.strip_prefix("OPENROUTER/"))
            .unwrap_or(&trimmed_model[11.min(trimmed_model.len())..]),
        ProviderKind::Nous => trimmed_model
            .strip_prefix("nous/")
            .or_else(|| trimmed_model.strip_prefix("NOUS/"))
            .unwrap_or(&trimmed_model[5.min(trimmed_model.len())..]),
        ProviderKind::Gemini => trimmed_model
            .strip_prefix("gemini/")
            .or_else(|| trimmed_model.strip_prefix("GEMINI/"))
            .unwrap_or(&trimmed_model[7.min(trimmed_model.len())..]),
        ProviderKind::LocalOpenAi | ProviderKind::BasaltTir => trimmed_model,
    }
}

/// Build an OpenAI-compatible streaming chat completion JSON body for `OpenRouter`,
/// `Nous`, `Gemini`, or `LocalOpenAi`, applying provider-specific reasoning, sampling,
/// and thought-signature quirks in one place.
pub(crate) fn build_openai_body(
    config: &ModestyConfig,
    trimmed_model: &str,
    profile: &ModelProfile,
    thinking_level: ThinkingLevel,
    messages: &[ChatMessage],
    tools: &[Value],
    opts: &BasaltRequestOptions,
) -> Value {
    let wire_model = wire_model_name(trimmed_model, profile.provider);
    let mut adapted_messages = tool_adapt::adapt_messages_for_profile(messages, profile);

    // Provider quirk: Gemini (direct or via OpenRouter) requires thought_signature on
    // replayed function calls; inject Google's documented bypass sentinel if missing.
    let needs_gemini_sentinel = profile.provider == ProviderKind::Gemini
        || (profile.provider == ProviderKind::OpenRouter && profile.family == ModelFamily::Gemini);
    if needs_gemini_sentinel && tool_adapt::apply_thought_signature_sentinel(&mut adapted_messages)
    {
        tracing::warn!(
            model = %wire_model,
            provider = ?profile.provider,
            "injected Gemini thought_signature bypass sentinel on replay"
        );
    }

    let adapted_tools = tool_adapt::adapt_tools_for_profile(tools, profile, false);
    let mut body = json!({
        "model": wire_model,
        "messages": adapted_messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    if !adapted_tools.is_empty() {
        body["tools"] = json!(adapted_tools);
    }

    let eff_max_tokens = opts
        .max_tokens_override
        .or_else(|| (config.max_tokens > 0).then_some(config.max_tokens));
    if let Some(mt) = eff_max_tokens {
        body["max_tokens"] = json!(mt);
    }

    match profile.provider {
        ProviderKind::OpenRouter | ProviderKind::Nous => {
            if let Some(t) = opts.temperature {
                body["temperature"] = json!(t);
            }
            if let Some(effort) = profile.cloud_reasoning_effort(thinking_level) {
                body["reasoning"] = json!({ "effort": effort });
            }
        }
        ProviderKind::Gemini => {
            if let Some(t) = opts.temperature {
                body["temperature"] = json!(t);
            }
            if let Some(effort) = tool_adapt::map_gemini_reasoning_effort(
                wire_model,
                thinking_level.reasoning_effort(),
                config.clamp_unsupported_thinking,
            ) {
                body["reasoning_effort"] = json!(effort);
            }
        }
        ProviderKind::LocalOpenAi | ProviderKind::BasaltTir => {
            let is_qwen_model = trimmed_model.to_ascii_lowercase().contains("qwen");
            let eff_temp = opts.temperature.or_else(|| is_qwen_model.then_some(0.7));
            if let Some(t) = eff_temp {
                body["temperature"] = json!(t);
            }
            if is_qwen_model {
                body["top_p"] = json!(0.95);
                body["top_k"] = json!(20);
                body["min_p"] = json!(0.0);
                if eff_temp.unwrap_or(0.0) > 0.0 {
                    body["presence_penalty"] = json!(1.0);
                }
            }
            if let Some(effort) = profile.cloud_reasoning_effort(thinking_level) {
                body["reasoning_effort"] = json!(effort);
            }
        }
    }

    body
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_user_msg() -> ChatMessage {
        ChatMessage {
            role: "user".to_string(),
            content: "hello".to_string(),
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: None,
            name: None,
            images: None,
            tir_hops: None,
        }
    }

    #[test]
    fn shared_builder_applies_provider_specific_quirks() {
        let cfg = ModestyConfig::default();
        let msgs = [sample_user_msg()];
        let opts = BasaltRequestOptions::default();

        // OpenRouter uses `reasoning: { effort }` and strips prefix.
        let or_profile = ModelProfile::from_model_and_tir_mode("openrouter/openai/gpt-5.4", "off");
        let or_body = build_openai_body(
            &cfg,
            "openrouter/openai/gpt-5.4",
            &or_profile,
            ThinkingLevel::High,
            &msgs,
            &[],
            &opts,
        );
        assert_eq!(or_body["model"], "openai/gpt-5.4");
        assert_eq!(or_body["reasoning"]["effort"], "high");
        assert!(or_body.get("top_k").is_none());

        // LocalOpenAi Qwen applies Qwen sampling knobs.
        let qwen_profile = ModelProfile::from_model_and_tir_mode("qwen4-35b-a3b", "off");
        let qwen_body = build_openai_body(
            &cfg,
            "qwen4-35b-a3b",
            &qwen_profile,
            ThinkingLevel::Medium,
            &msgs,
            &[],
            &opts,
        );
        assert_eq!(qwen_body["model"], "qwen4-35b-a3b");
        assert_eq!(qwen_body["top_k"], 20);
        assert_eq!(qwen_body["presence_penalty"], 1.0);
        assert_eq!(qwen_body["reasoning_effort"], "medium");

        // Gemini omits Qwen sampling knobs and maps reasoning_effort cleanly.
        let gem_profile = ModelProfile::from_model_and_tir_mode("gemini/gemini-2.5-pro", "off");
        let gem_body = build_openai_body(
            &cfg,
            "gemini/gemini-2.5-pro",
            &gem_profile,
            ThinkingLevel::Medium,
            &msgs,
            &[],
            &opts,
        );
        assert_eq!(gem_body["model"], "gemini-2.5-pro");
        assert_eq!(gem_body["reasoning_effort"], "medium");
        assert!(gem_body.get("top_k").is_none());
        assert!(gem_body.get("temperature").is_none());
    }
}
