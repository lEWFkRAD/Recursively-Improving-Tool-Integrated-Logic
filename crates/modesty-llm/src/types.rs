//! Core LLM wire DTOs, provider credentials, thinking levels, and client configuration.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use modesty_rsi::TirHopRecord;

pub const DEFAULT_REASONING_BUDGET_TOKENS: u32 = 12288;

/// Thinking / reasoning effort level sent to Basalt TIR v4 and OpenAI-compatible backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingLevel {
    Off,
    Low,
    Medium,
    #[default]
    High,
    Max,
}

impl ThinkingLevel {
    pub const ALL: &'static [ThinkingLevel] = &[
        ThinkingLevel::Off,
        ThinkingLevel::Low,
        ThinkingLevel::Medium,
        ThinkingLevel::High,
        ThinkingLevel::Max,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ThinkingLevel::Off => "off",
            ThinkingLevel::Low => "low",
            ThinkingLevel::Medium => "medium",
            ThinkingLevel::High => "high",
            ThinkingLevel::Max => "max",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "false" | "disabled" | "0" => Some(ThinkingLevel::Off),
            "low" | "minimal" | "min" | "1" => Some(ThinkingLevel::Low),
            "medium" | "med" | "mid" | "2" => Some(ThinkingLevel::Medium),
            "high" | "default" | "auto" | "3" => Some(ThinkingLevel::High),
            "max" | "xhigh" | "maximum" | "4" => Some(ThinkingLevel::Max),
            _ => None,
        }
    }

    /// Standard OpenAI / Basalt `reasoning_effort` string.
    pub fn reasoning_effort(self) -> &'static str {
        match self {
            ThinkingLevel::Off => "none",
            ThinkingLevel::Low => "low",
            ThinkingLevel::Medium => "medium",
            ThinkingLevel::High => "high",
            ThinkingLevel::Max => "max",
        }
    }

    /// llama.cpp / Basalt `reasoning_budget` flag (`0` = off, `-1` = unbounded for `max`).
    pub fn reasoning_budget_flag(self) -> Option<i32> {
        match self {
            ThinkingLevel::Off => Some(0),
            ThinkingLevel::Max => Some(-1),
            _ => None,
        }
    }

    /// Per-turn reasoning token cap (`None` when thinking is off or unbounded `max`).
    pub fn budget_tokens(self, configured_cap: u32) -> Option<u32> {
        match self {
            ThinkingLevel::Off => None,
            ThinkingLevel::Low => Some(1024),
            ThinkingLevel::Medium => Some(8192),
            ThinkingLevel::High => {
                if configured_cap > 0 {
                    Some(configured_cap)
                } else {
                    Some(DEFAULT_REASONING_BUDGET_TOKENS)
                }
            }
            ThinkingLevel::Max => None,
        }
    }
}

impl std::fmt::Display for ThinkingLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub owned_by: String,
    pub max_model_len: Option<u64>,
    pub loaded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// API keys for external OpenAI-compatible inference routers behind the Modesty
/// gateway (loaded from encrypted `vault.enc` under scope `"routers"` or env).
#[derive(Debug, Clone, Default)]
pub struct RouterApiKeys {
    pub openrouter: Option<String>,
    pub nous: Option<String>,
    pub nous_proxy_url: Option<String>,
    pub gemini: Option<String>,
}

impl RouterApiKeys {
    pub fn has_nous(&self) -> bool {
        self.nous.is_some() || self.nous_proxy_url.is_some()
    }

    pub fn nous_endpoint_and_token(&self) -> Option<(String, String)> {
        if let Some(key) = self.nous.as_deref() {
            return Some((
                "https://inference-api.nousresearch.com/v1".to_string(),
                key.to_string(),
            ));
        }
        if let Some(proxy) = self.nous_proxy_url.as_deref() {
            return Some((
                proxy.trim_end_matches('/').to_string(),
                "modesty-local-proxy".to_string(),
            ));
        }
        None
    }
}

/// Subset of runtime configuration required by [`crate::BasaltClient`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmClientConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub kernel_token_file: Option<String>,
    pub tir_mode: String,
    pub cwd: String,
    pub max_tokens: u32,
    pub reasoning_budget_tokens: u32,
    pub thinking_level: ThinkingLevel,
    pub clamp_unsupported_thinking: bool,
}

impl Default for LlmClientConfig {
    fn default() -> Self {
        Self {
            base_url: "http://127.0.0.1:8010/v1".to_string(),
            model: "qwen4-35b-a3b".to_string(),
            api_key: None,
            kernel_token_file: None,
            tir_mode: "kernel_merge".to_string(),
            cwd: ".".to_string(),
            max_tokens: 16384,
            reasoning_budget_tokens: DEFAULT_REASONING_BUDGET_TOKENS,
            thinking_level: ThinkingLevel::default(),
            clamp_unsupported_thinking: true,
        }
    }
}

/// Read a trimmed non-empty token string from a `~`-expandable path.
pub fn load_token_file(raw: Option<&str>) -> Option<String> {
    let path = modesty_effects::expand_path(raw?);
    let text = std::fs::read_to_string(path).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

impl LlmClientConfig {
    pub fn load_kernel_token(&self) -> Option<String> {
        load_token_file(self.kernel_token_file.as_deref())
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Value>,
    /// Optional image data URLs (e.g. `data:image/jpeg;base64,...`) attached to this message.
    /// Serialized as OpenAI-style content parts when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<String>>,
    /// Structured TIR hops (including parallel batch metadata) executed during this assistant turn.
    /// Persisted in `sessions.db` for faithful reload and UI rendering; stripped before provider replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tir_hops: Option<Vec<TirHopRecord>>,
}

impl Serialize for ChatMessage {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("role", &self.role)?;
        match &self.images {
            Some(imgs) if !imgs.is_empty() => {
                let mut parts = Vec::with_capacity(imgs.len() + 1);
                parts.push(json!({"type": "text", "text": self.content}));
                for url in imgs {
                    parts.push(json!({"type": "image_url", "image_url": {"url": url}}));
                }
                map.serialize_entry("content", &parts)?;
            }
            _ => map.serialize_entry("content", &self.content)?,
        }
        if let Some(r) = &self.reasoning_content {
            map.serialize_entry("reasoning_content", r)?;
        }
        if let Some(t) = &self.tool_call_id {
            map.serialize_entry("tool_call_id", t)?;
        }
        if let Some(n) = &self.name {
            map.serialize_entry("name", n)?;
        }
        if let Some(tc) = &self.tool_calls {
            map.serialize_entry("tool_calls", tc)?;
        }
        if let Some(hops) = &self.tir_hops {
            if !hops.is_empty() {
                map.serialize_entry("tir_hops", hops)?;
            }
        }
        map.end()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
    /// Optional provider-specific opaque metadata attached to a tool call (for example
    /// Gemini's `extra_content.google.thought_signature`), preserved on round-trips for
    /// Gemini-family models and stripped for providers that reject unknown keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_content: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnCompletion {
    pub content: String,
    pub reasoning: String,
    pub tool_calls: Vec<ToolCall>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_prompt_tokens: u64,
    pub reasoning_tokens: u64,
    pub decode_tok_s: f64,
    #[serde(default)]
    pub decode_elapsed_s: f64,
    pub tir_hops: Vec<TirHopRecord>,
    pub kv_rollbacks: u32,
    pub kv_tokens_reclaimed: u64,
    pub kv_folds: u32,
    pub kv_tokens_saved: u64,
    pub kiln_loop_passes: u64,
    pub kiln_overlay_id: Option<u32>,
    pub kiln_loop_mode: Option<String>,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

// ---------------------------------------------------------------------------
// Basalt / Kiln client
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct BasaltRequestOptions {
    pub scope: Option<String>,
    pub session_header: Option<String>,
    pub temperature: Option<f32>,
    /// Optional Kiln overlay tag (`X-Kiln-Overlay`), pinning a job to its
    /// creation overlay across zero-restart RSI promotions.
    pub kiln_overlay: Option<String>,
    /// Optional Kiln loop schedule (`X-Kiln-Loop-Mode`: `exact` | `contrastive` | `pass1` | `pass2`).
    pub kiln_loop_mode: Option<String>,
    /// Optional Kiln scheduling priority (`X-Kiln-Priority`: `background`).
    pub kiln_priority: Option<String>,
    /// Optional Kiln TIR policy clamp (`X-Kiln-Tir-Policy`: `readonly`).
    pub kiln_tir_policy: Option<String>,
    /// Optional per-request max_tokens override (e.g. short background session titling).
    pub max_tokens_override: Option<u32>,
    /// Explicitly disable Basalt native TIR for this request (`X-Basalt-Tir: off`).
    pub disable_tir: bool,
}
