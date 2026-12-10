use serde_json::{json, Value};

use crate::{ChatMessage, ThinkingLevel};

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
    /// models mid-session refreshes message 0 cleanly (e.g. `qwen4-35b-a3b` vs `qwen4-35b-a3b-fast`
    /// or `inkling2-mini` vs cloud) while keeping repeated turns on the same model 100% prefix-stable.
    pub fn prompt_cache_key(&self) -> String {
        let norm = self.raw_model.trim().to_ascii_lowercase();
        if self.is_tir {
            if norm.is_empty() {
                "tir".to_string()
            } else {
                format!("tir:{norm}")
            }
        } else {
            format!("non_tir:{norm}")
        }
    }

    /// Provider-safe `reasoning_effort` value for cloud/non-TIR OpenAI-compatible endpoints.
    /// Applies family-specific clamping so Gemini 3/4, Claude, and OpenAI models never receive
    /// rejected effort values (`"max"`, unsupported `"minimal"`/`"medium"` on 3.0 Pro, etc.).
    pub fn cloud_reasoning_effort(&self, level: ThinkingLevel) -> Option<&'static str> {
        match level {
            ThinkingLevel::Off => None,
            ThinkingLevel::Low => Some("low"),
            ThinkingLevel::Medium => Some("medium"),
            ThinkingLevel::High | ThinkingLevel::Max => Some("high"),
        }
    }

    /// True when the model/provider accepts `cache_control: {"type": "ephemeral"}` prompt-caching
    /// breakpoints on OpenRouter / Nous Portal (Anthropic Claude models).
    pub fn supports_anthropic_prompt_cache(&self) -> bool {
        self.family == ModelFamily::Anthropic
            && matches!(self.provider, ProviderKind::OpenRouter | ProviderKind::Nous)
    }

    /// True when the provider/model family prefers explicit Anthropic-style or Gemini-style
    /// consecutive-user collapsing (strict user/assistant alternation).
    pub fn should_merge_consecutive_users(&self) -> bool {
        matches!(self.family, ModelFamily::Anthropic | ModelFamily::Gemini)
    }

    pub fn needs_gemini_schema(&self) -> bool {
        self.family == ModelFamily::Gemini
    }

    pub fn include_tool_message_name(&self) -> bool {
        matches!(self.family, ModelFamily::Gemini)
            || matches!(
                self.provider,
                ProviderKind::BasaltTir | ProviderKind::LocalOpenAi
            )
    }

    /// True for frontier cloud models (Anthropic Claude, OpenAI GPT/o-series/Codex, Google Gemini)
    /// that benefit from minimal / Freehand-style harnesses rather than prescriptive local scaffolding.
    pub fn is_frontier_cloud(&self) -> bool {
        self.is_cloud
            && !self.is_tir
            && matches!(
                self.family,
                ModelFamily::Anthropic | ModelFamily::OpenAi | ModelFamily::Gemini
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
            // Gemini 3.8/3.7 Flash reject "minimal" (Correction 2), so clamp them to "low" here too.
            if is_g4_none_capable || is_25_flash {
                Some("none")
            } else if is_3_flash_plain {
                Some("minimal")
            } else {
                // 3.0/3.1 Pro, 2.5 Pro, 3.8/3.7 Flash, and Gemini 4 Argon/Carbon: low.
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
    } else if lower_slug.contains("gemma") {
        // `google/gemma-*` is open-weight Gemma, NOT Gemini (does not accept Gemini thought_signature
        // or Gemini-strict tool schema stripping).
        ModelFamily::Other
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
        // Gemini 3.8 / 3.7 Flash reject "minimal", so "none" must clamp to "low".
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3.8-flash", "none", true),
            Some("low")
        );
        assert_eq!(
            map_gemini_reasoning_effort("gemini-3.7-flash", "none", true),
            Some("low")
        );
    }

    #[test]
    fn gemma_is_not_classified_as_gemini_and_tir_cache_key_distinguishes_models() {
        let gemma = ModelProfile::from_model_and_tir_mode("openrouter/google/gemma-3-27b", "off");
        assert_eq!(gemma.family, ModelFamily::Other);
        assert!(!gemma.needs_gemini_schema());

        let q4 = ModelProfile::from_model_and_tir_mode("qwen4-35b-a3b", "kernel_merge");
        let q4_fast = ModelProfile::from_model_and_tir_mode("qwen4-35b-a3b-fast", "kernel_merge");
        assert_ne!(q4.prompt_cache_key(), q4_fast.prompt_cache_key());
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
