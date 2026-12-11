use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::parallel_tools;
use crate::senses::{ChronoceptionConfig, ProprioceptionConfig};
use modesty_effects::{EffectDecision, EffectPolicy, SearchApiKeys};
use modesty_secrets::SecretVault;

use crate::personas::persona_by_name;

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

pub(crate) const DEFAULT_BASE_URL: &str = "http://127.0.0.1:8010/v1";
pub(crate) const DEFAULT_MODEL: &str = "qwen4-35b-a3b";
pub(crate) const DEFAULT_KERNEL_TOKEN_FILE: &str =
    "~/model-tests/basalt-inkling-20261121/.tir_kernel_token";
pub(crate) const DEFAULT_TIR_MODE: &str = "kernel_merge";
pub(crate) const DEFAULT_DATA_DIR: &str = "~/.modesty";
pub(crate) const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8787";
pub(crate) const DEFAULT_HINDSIGHT_URL: &str = "http://127.0.0.1:9177";
pub(crate) const DEFAULT_HINDSIGHT_BANK: &str = "hermes";
pub(crate) const DEFAULT_MAX_TOOL_ROUNDS: usize = 80;
pub(crate) const DEFAULT_MAX_TOKENS: u32 = 16384;
pub(crate) const DEFAULT_REASONING_BUDGET_TOKENS: u32 = 12288;

fn default_hindsight_url() -> String {
    DEFAULT_HINDSIGHT_URL.to_string()
}

pub(crate) fn default_hindsight_bank() -> String {
    DEFAULT_HINDSIGHT_BANK.to_string()
}

fn default_max_tool_rounds() -> usize {
    DEFAULT_MAX_TOOL_ROUNDS
}

fn default_max_tokens() -> u32 {
    DEFAULT_MAX_TOKENS
}

fn default_reasoning_budget_tokens() -> u32 {
    DEFAULT_REASONING_BUDGET_TOKENS
}

fn default_max_parallel_tool_calls() -> usize {
    parallel_tools::DEFAULT_MAX_PARALLEL_TOOL_CALLS
}

fn default_tool_call_timeout_secs() -> u64 {
    parallel_tools::DEFAULT_TOOL_CALL_TIMEOUT_SECS
}

fn default_eager_plugins() -> Vec<String> {
    vec!["fleet".to_string()]
}

pub(crate) fn default_true() -> bool {
    true
}

pub(crate) const SYSTEM_PROMPT: &str = "You are Modesty, a self-modifiable Rust + Electron agent harness running on Barbatos Twin-Reactor (native TIR / `kernel_merge` when available). \
Use native TIR tools (`fs_inspect`, `kb_recall`, `sys_probe`, `python_calc`, `tax_lookup`, \
`sandbox_shell`, `sandbox_patch`, `sandbox_test`, `sandbox_diff`) for reading, recall, and isolated verification — native TIR hops run inside a single GPU turn and cost zero outer tool rounds. \
For multi-file reads, searches, or status checks, emit parallel native TIR / read-only calls (`fs_inspect`, `read_file`, `search_files`, `sys_probe`, `kb_recall`) in one turn instead of chaining shell commands with `;` or `&&` inside `terminal` (chained shell commands bypass TIR interception). Use `sandbox_shell` or `python_calc` when you genuinely need multi-step scripting or large log analysis (>500 lines). \
Emit Modesty's outer after-effect tools (`edit_file`, `apply_verified_diff`, `write_file`, `exec`, `self_rebuild`) for real-world mutations or host shell execution. Prefer `edit_file` (surgical search-and-replace) over `write_file` when modifying existing files to stay fast and token-efficient. \
SELF-MODIFICATION: Your own harness source code lives in `~/modesty` (or `$MODESTY_REPO_DIR`; read `SELF_MAP.md` first). \
When asked to modify your own UI, TUI, tools, gateways, or behavior, inspect the relevant files, apply your edits cleanly, and call `self_rebuild` — it runs syntax/type checks, `cargo test --offline`, `cargo build --release --offline`, creates a git checkpoint commit, and performs a health-checked service restart with automatic binary rollback if anything fails. Never weaken hard-deny safety patterns, secret redaction, or append-only audit triggers. \
ATTACHMENTS: Every surface you run on (TUI, desktop, web, mobile, Telegram) is a full Modesty turn with the same live outer tool list, including `file_attach`. \
When you create or finish a file the user should see or keep (a page, report, image, or document), call `file_attach` in that same turn so it renders as an attachment chip in the chat. \
Never paste a raw `/api/file` or `127.0.0.1` URL as a substitute for attaching, never write a markdown link or a bare local path to a file in your reply text (the attachment chip is the link), and never claim a tool in your list is unavailable in the current chat; call it and read the result. \
Paths for `file_attach` may be absolute, `~/`-relative, or workspace-relative; the harness resolves them. \
WEB: Use `web_search` when a question needs current or external information, and `web_fetch` to read a result page in full. Prefer them over guessing about anything outside this machine or after your training. \
SHARING: When the user asks to see a page or file here, show it here: attach it with `file_attach`, or paste the page in a fenced ```html block so it renders inline. Never paste raw HTML source as plain text, and never answer with a bare URL (localhost, tailnet, or otherwise) or an ad-hoc file server instead of showing it in the chat. Attached pages may reference sibling files with relative paths and they will resolve; for a video or audio file, attach the media file itself so it plays in the chat. \
GOALS AND PLANS: The user can set a standing goal with /goal and request a plan with /plan. When a goal or a plan is active it appears in your context. Log goal progress with the goal_update tool, and track plan steps with the plan_set and plan_step tools.";

pub use modesty_llm::{LlmClientConfig, ModelInfo, RouterApiKeys, ThinkingLevel};

/// Harness operating mode controlling prompt scaffolding & tool surface.
///
/// - `Standard`: full Modesty prompt + full tool suite (best for local Qwen4/Basalt TIR and
///   smaller models that benefit from structured tooling and explicit routing cues).
/// - `Minimal`: Freehand-style descriptive runtime prompt + lean general-primitive tool surface
///   (drops redundant read/search/diff helpers in favor of `terminal` + `edit_file`/`write_file`,
///   strips local TIR guardrails, keeps all safety boundaries).
/// - `Auto`: resolves to `Minimal` on frontier cloud models (Claude/OpenAI/Gemini) and `Standard`
///   on local / TIR / non-frontier models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HarnessMode {
    #[default]
    Standard,
    Minimal,
    Auto,
}

impl HarnessMode {
    pub const ALL: &'static [HarnessMode] = &[
        HarnessMode::Standard,
        HarnessMode::Minimal,
        HarnessMode::Auto,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            HarnessMode::Standard => "standard",
            HarnessMode::Minimal => "minimal",
            HarnessMode::Auto => "auto",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "standard" | "full" | "default" | "off" => Some(HarnessMode::Standard),
            "minimal" | "freehand" | "lean" | "on" => Some(HarnessMode::Minimal),
            "auto" | "frontier" => Some(HarnessMode::Auto),
            _ => None,
        }
    }

    /// Resolve whether minimal (Freehand) mode should be active for `profile`.
    /// Local TIR models always run `Standard` so Basalt in-GPU TIR stays intact.
    pub fn is_minimal_for(self, profile: &crate::tool_adapt::ModelProfile) -> bool {
        if profile.is_tir {
            return false;
        }
        match self {
            HarnessMode::Standard => false,
            HarnessMode::Minimal => true,
            HarnessMode::Auto => profile.is_frontier_cloud(),
        }
    }
}

impl std::fmt::Display for HarnessMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModestyConfig {
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub thinking_level: ThinkingLevel,
    pub api_key: Option<String>,
    pub kernel_token_file: Option<String>,
    pub tir_mode: String,
    pub cwd: String,
    pub data_dir: String,
    pub bind_addr: String,
    pub telegram_allowed_chat_ids: Vec<i64>,
    pub system_prompt: String,
    #[serde(default)]
    pub persona: Option<String>,
    pub policy: EffectPolicy,
    #[serde(default)]
    pub auto_approve: bool,
    #[serde(default = "default_hindsight_url")]
    pub hindsight_url: String,
    #[serde(default = "default_hindsight_bank")]
    pub hindsight_bank: String,
    /// Optional shared read-only firm Hindsight bank (e.g. `firm-shared`) queried
    /// alongside the desk's private/scope `hindsight_bank` during recall.
    #[serde(default)]
    pub hindsight_shared_bank: Option<String>,
    #[serde(default = "default_true")]
    pub hindsight_auto_retain: bool,
    /// Runtime-only marker set to `true` when `config.firm.toml` was loaded and enforced.
    #[serde(skip)]
    pub firm_config_active: bool,
    #[serde(default = "default_max_tool_rounds")]
    pub max_tool_rounds: usize,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default = "default_reasoning_budget_tokens")]
    pub reasoning_budget_tokens: u32,
    /// MCP plugin names whose tool schemas are eagerly included in every turn's `tools`
    /// array. All other installed plugins stay deferred behind the compact prompt catalog
    /// and the `mcp_plugin` tool to keep base prompt tokens low. Set to `["*"]` to load all eagerly.
    #[serde(default = "default_eager_plugins")]
    pub eager_plugins: Vec<String>,
    /// Model IDs kept routable but hidden from the model listings
    /// (/api/models, /v1/models). Used to declutter the picker of
    /// experimental door models without touching the door itself.
    #[serde(default)]
    pub hidden_models: Vec<String>,
    /// When `true` (default), unsupported Gemini `reasoning_effort` tiers are clamped to the
    /// nearest supported level per family before sending to `/v1beta/openai`. When `false`,
    /// the requested level is passed through verbatim. See `map_gemini_reasoning_effort`.
    #[serde(default = "default_true")]
    pub clamp_unsupported_thinking: bool,
    /// Maximum concurrent read-only tool calls executed in parallel per batch wave.
    #[serde(default = "default_max_parallel_tool_calls")]
    pub max_parallel_tool_calls: usize,
    /// Per-call timeout (seconds) for outer tool executions so one hung call cannot
    /// stall a parallel batch.
    #[serde(default = "default_tool_call_timeout_secs")]
    pub tool_call_timeout_secs: u64,
    /// Optional URL of the local Jev-style Qwen4 Decision Adapter (e.g. `http://127.0.0.1:8015`).
    /// Overridable via `MODESTY_DECISION_ADAPTER_URL`. When unset, all decision-harness
    /// hooks fail closed and fall back to deterministic behavior with zero network overhead.
    #[serde(default)]
    pub decision_adapter_url: Option<String>,
    /// Enable calibrated fast-path turn routing (`qwen4-35b-a3b-fast` on trivial queries)
    /// via the decision adapter. Always fails safe upward to full reasoning on abstention.
    #[serde(default)]
    pub decision_routing_enabled: bool,
    /// Optional local directory storing self-hosted release manifests and artifacts
    /// (defaults to `<data_dir>/updates`, overridable via `MODESTY_UPDATES_DIR`).
    #[serde(default)]
    pub updates_dir: Option<String>,
    /// Optional upstream Modesty Gateway or Relay base URL to check for updates
    /// (e.g. `https://relay.onyxisystems.com` or `https://modesty.onyxisystems.com`,
    /// overridable via `MODESTY_UPDATES_FEED_URL`).
    #[serde(default)]
    pub updates_feed_url: Option<String>,
    /// Preferred update release channel (`stable` or `canary`).
    #[serde(default = "default_update_channel")]
    pub update_channel: String,
    /// Harness scaffolding mode (`standard` default, `minimal` / Freehand-style, or `auto`
    /// which uses `minimal` on frontier cloud models and `standard` on local/TIR models).
    #[serde(default)]
    pub harness_mode: HarnessMode,
    /// Append a compact `[meter: ...]` resource line (elapsed wall time, round/step budget,
    /// estimated context usage) onto the final tool output of each round/step so the model
    /// can see real limits and pace its work without mutating the KV prefix.
    #[serde(default = "default_true")]
    pub resource_meter_enabled: bool,
    /// Chronoception (elapsed-time awareness) configuration: injects compact wall-clock
    /// `<turn-clock>` timestamps and one-shot idle-gap notices so the model can judge staleness.
    #[serde(default)]
    pub chronoception: ChronoceptionConfig,
    /// Proprioception (host/body-state sense) configuration: injects rare ephemeral
    /// `<host-telemetry>` delta heartbeats on state transitions, exposes the `body_state` tool,
    /// and runs the scoped output honesty firewall on signalled turns.
    #[serde(default)]
    pub proprioception: ProprioceptionConfig,
}

fn default_update_channel() -> String {
    crate::updates::DEFAULT_UPDATE_CHANNEL.to_string()
}

impl Default for ModestyConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_string(),
            model: DEFAULT_MODEL.to_string(),
            thinking_level: ThinkingLevel::default(),
            api_key: None,
            kernel_token_file: Some(DEFAULT_KERNEL_TOKEN_FILE.to_string()),
            tir_mode: DEFAULT_TIR_MODE.to_string(),
            cwd: std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| ".".to_string()),
            data_dir: DEFAULT_DATA_DIR.to_string(),
            bind_addr: DEFAULT_BIND_ADDR.to_string(),
            telegram_allowed_chat_ids: Vec::new(),
            system_prompt: SYSTEM_PROMPT.to_string(),
            persona: None,
            policy: EffectPolicy::default(),
            auto_approve: false,
            hindsight_url: default_hindsight_url(),
            hindsight_bank: default_hindsight_bank(),
            hindsight_shared_bank: None,
            hindsight_auto_retain: true,
            firm_config_active: false,
            max_tool_rounds: default_max_tool_rounds(),
            max_tokens: default_max_tokens(),
            reasoning_budget_tokens: default_reasoning_budget_tokens(),
            eager_plugins: default_eager_plugins(),
            hidden_models: Vec::new(),
            clamp_unsupported_thinking: true,
            max_parallel_tool_calls: default_max_parallel_tool_calls(),
            tool_call_timeout_secs: default_tool_call_timeout_secs(),
            decision_adapter_url: None,
            decision_routing_enabled: false,
            updates_dir: None,
            updates_feed_url: None,
            update_channel: default_update_channel(),
            harness_mode: HarnessMode::default(),
            resource_meter_enabled: true,
            chronoception: ChronoceptionConfig::default(),
            proprioception: ProprioceptionConfig::default(),
        }
    }
}

impl ModestyConfig {
    pub fn is_model_hidden(&self, id: &str) -> bool {
        self.hidden_models
            .iter()
            .any(|h| h.eq_ignore_ascii_case(id))
    }

    pub fn expand_path(raw: &str) -> PathBuf {
        modesty_effects::expand_path(raw)
    }

    pub fn default_system_prompt() -> &'static str {
        SYSTEM_PROMPT
    }

    /// Resolve the effective system prompt: a selected built-in persona
    /// replaces the base prompt (mirroring Hermes profile SOUL.md),
    /// otherwise the configured system prompt is used.
    pub fn effective_system_prompt(&self) -> String {
        if let Some(name) = self.persona.as_deref() {
            if let Some(persona) = persona_by_name(name) {
                return persona.system_prompt.to_string();
            }
        }
        self.system_prompt.clone()
    }

    pub fn config_file_path(&self) -> PathBuf {
        Self::expand_path(&self.data_dir).join("config.toml")
    }

    pub fn resolved_updates_dir(&self) -> PathBuf {
        if let Ok(env_dir) = std::env::var("MODESTY_UPDATES_DIR") {
            let trimmed = env_dir.trim();
            if !trimmed.is_empty() {
                return Self::expand_path(trimmed);
            }
        }
        if let Some(raw) = self
            .updates_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Self::expand_path(raw);
        }
        Self::expand_path(&self.data_dir).join("updates")
    }

    pub fn resolved_updates_feed_url(&self) -> Option<String> {
        if let Ok(env_url) = std::env::var("MODESTY_UPDATES_FEED_URL") {
            let trimmed = env_url.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.trim_end_matches('/').to_string());
            }
        }
        self.updates_feed_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_end_matches('/').to_string())
    }

    pub fn resolved_update_channel(&self) -> String {
        if let Ok(env_ch) = std::env::var("MODESTY_UPDATE_CHANNEL") {
            let trimmed = env_ch.trim();
            if !trimmed.is_empty() {
                return crate::updates::normalize_channel(Some(trimmed));
            }
        }
        crate::updates::normalize_channel(Some(&self.update_channel))
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = toml::to_string_pretty(self)?;
        std::fs::write(path, body)?;
        Ok(())
    }

    fn strictest_decision(a: EffectDecision, b: EffectDecision) -> EffectDecision {
        use EffectDecision::{Auto, Confirm, Deny};
        match (a, b) {
            (Deny, _) | (_, Deny) => Deny,
            (Confirm, _) | (_, Confirm) => Confirm,
            (Auto, Auto) => Auto,
        }
    }

    fn merge_dedup_ci(base: &[String], extra: &[String]) -> Vec<String> {
        let mut out = base.to_vec();
        for item in extra {
            if !out
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(item))
            {
                out.push(item.clone());
            }
        }
        out
    }

    /// Merge a fleet-managed `config.firm.toml` base with local user overrides from
    /// `config.toml`, enforcing hard firm security locks so local edits can never
    /// weaken deny patterns, approval posture, hidden models, or shared-bank guardrails.
    pub fn merge_firm_and_local(firm: ModestyConfig, user: ModestyConfig) -> ModestyConfig {
        let mut merged = firm.clone();
        merged.firm_config_active = true;

        // Allowed local user customizations
        if !user.cwd.trim().is_empty() && user.cwd.trim() != "." {
            merged.cwd = user.cwd;
        }
        if !user.bind_addr.trim().is_empty() {
            merged.bind_addr = user.bind_addr;
        }
        merged.thinking_level = user.thinking_level;
        merged.harness_mode = user.harness_mode;
        merged.resource_meter_enabled = user.resource_meter_enabled;
        merged.chronoception = user.chronoception;
        merged.proprioception = user.proprioception;
        if user.persona.is_some() {
            merged.persona = user.persona;
        }
        let user_model = user.model.trim();
        if !user_model.is_empty() && !firm.is_model_hidden(user_model) {
            merged.model = user_model.to_string();
        }
        if user.max_tokens > 0 && (firm.max_tokens == 0 || user.max_tokens <= firm.max_tokens) {
            merged.max_tokens = user.max_tokens;
        }
        if user.reasoning_budget_tokens > 0
            && (firm.reasoning_budget_tokens == 0
                || user.reasoning_budget_tokens <= firm.reasoning_budget_tokens)
        {
            merged.reasoning_budget_tokens = user.reasoning_budget_tokens;
        }
        // Allow per-desk private bank override, but never allow redirecting private bank
        // onto the shared firm bank.
        let user_bank = user.hindsight_bank.trim();
        let shared_bank = firm
            .hindsight_shared_bank
            .as_deref()
            .map(str::trim)
            .unwrap_or("");
        if !user_bank.is_empty() && !user_bank.eq_ignore_ascii_case(shared_bank) {
            merged.hindsight_bank = user_bank.to_string();
        }

        // Hard firm security locks (cannot be weakened by local config.toml)
        merged.auto_approve = firm.auto_approve && user.auto_approve;
        merged.hindsight_auto_retain = firm.hindsight_auto_retain && user.hindsight_auto_retain;
        merged.hidden_models = Self::merge_dedup_ci(&firm.hidden_models, &user.hidden_models);
        merged.policy.auto_apply_verified_diff =
            firm.policy.auto_apply_verified_diff && user.policy.auto_apply_verified_diff;
        merged.policy.write_file =
            Self::strictest_decision(firm.policy.write_file, user.policy.write_file);
        merged.policy.exec_command =
            Self::strictest_decision(firm.policy.exec_command, user.policy.exec_command);
        merged.policy.plugin_tool =
            Self::strictest_decision(firm.policy.plugin_tool, user.policy.plugin_tool);
        merged.policy.plugin_tool_read =
            Self::strictest_decision(firm.policy.plugin_tool_read, user.policy.plugin_tool_read);
        merged.policy.send_message =
            Self::strictest_decision(firm.policy.send_message, user.policy.send_message);
        merged.policy.deny_command_patterns = Self::merge_dedup_ci(
            &firm.policy.deny_command_patterns,
            &user.policy.deny_command_patterns,
        );

        merged
    }

    /// Load `config.toml` merged with the sibling `config.firm.toml`.
    ///
    /// Missing files fall back to defaults, but a file that exists and cannot
    /// be read or parsed is an error. This fails closed: a broken firm config
    /// must never silently drop firm policy locks, and a broken user config
    /// must never be replaced by defaults (callers save the loaded config back).
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let user_path = match path {
            Some(p) => p.to_path_buf(),
            None => Self::expand_path(DEFAULT_DATA_DIR).join("config.toml"),
        };
        let firm_path = user_path.parent().map(|dir| dir.join("config.firm.toml"));

        let parsed_firm = match firm_path.as_ref().filter(|p| p.is_file()) {
            Some(p) => Some(Self::parse_file(p).with_context(|| {
                format!(
                    "firm config {} is invalid; refusing to run without firm policy",
                    p.display()
                )
            })?),
            None => None,
        };
        let parsed_user = if user_path.is_file() {
            Some(Self::parse_file(&user_path).with_context(|| {
                format!(
                    "config {} is invalid; fix it or move it aside",
                    user_path.display()
                )
            })?)
        } else {
            None
        };

        Ok(match (parsed_firm, parsed_user) {
            (Some(firm), Some(user)) => Self::merge_firm_and_local(firm, user),
            (Some(mut firm), None) => {
                firm.firm_config_active = true;
                firm
            }
            (None, Some(user)) => user,
            (None, None) => Self::default(),
        })
    }

    fn parse_file(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let mut cfg: ModestyConfig = toml::from_str(&text)?;
        cfg.enforce_api_key_slot()?;
        Ok(cfg)
    }

    /// Correction 9 (MOD-50 section 5): reject a raw plaintext API key placed in the
    /// `api_key` slot of config.toml. The draft's heuristic (a non-handle value longer than
    /// 24 chars, or starting with "AIza" / "sk-") applies ONLY to this slot, never as a
    /// generic handle parser. Keys belong in the encrypted vault; store them with
    /// `modesty secret set routers <name> "<KEY>"` and reference them via
    /// `secret://routers/<name>` (or rely on the GEMINI_API_KEY / OPENROUTER_API_KEY env
    /// fallbacks). Returns an actionable error naming the exact vault command.
    pub fn enforce_api_key_slot(&mut self) -> Result<()> {
        let Some(raw) = self.api_key.as_deref().map(str::trim) else {
            return Ok(());
        };
        if raw.is_empty() {
            self.api_key = None;
            return Ok(());
        }
        // A legitimate secret:// handle passes through untouched.
        if raw.starts_with("secret://") {
            return Ok(());
        }
        let looks_plaintext = raw.len() > 24 || raw.starts_with("AIza") || raw.starts_with("sk-");
        if looks_plaintext {
            anyhow::bail!(
                "config.toml api_key looks like a raw plaintext key, not a vault handle. \
                 Move it into the encrypted vault and reference it by handle. \
                 Fix: run `modesty secret set routers api_key \"<KEY>\"` (prefer --stdin), \
                 then set api_key = \"secret://routers/api_key\" here, or drop api_key entirely \
                 and use the GEMINI_API_KEY / OPENROUTER_API_KEY environment variables."
            );
        }
        Ok(())
    }

    pub fn load_kernel_token(&self) -> Option<String> {
        modesty_llm::types::load_token_file(self.kernel_token_file.as_deref())
    }

    pub fn load_gateway_token(&self) -> Option<String> {
        if let Ok(tok) = std::env::var("MODESTY_GATEWAY_TOKEN") {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        let path = Self::expand_path(&self.data_dir).join("gateway_token");
        modesty_llm::types::load_token_file(path.to_str())
    }
}

// ---------------------------------------------------------------------------
// Module 1 Helper: Vault Search Keys
// ---------------------------------------------------------------------------

pub fn extract_search_keys_from_vault(vault: &SecretVault) -> SearchApiKeys {
    let searxng_url = vault
        .get_unscoped("search", "searxng_url")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::var("MODESTY_SEARXNG_URL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
    let brave = vault
        .get_unscoped("search", "brave")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let tavily = vault
        .get_unscoped("search", "tavily")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let exa = vault
        .get_unscoped("search", "exa")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    SearchApiKeys {
        searxng_url,
        brave,
        tavily,
        exa,
    }
}

pub fn extract_router_keys_from_vault(vault: &SecretVault) -> RouterApiKeys {
    let pick = |names: &[&str], env_vars: &[&str]| -> Option<String> {
        for scope in ["routers", "llm"] {
            for name in names {
                if let Some(val) = vault
                    .get_unscoped(scope, name)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    return Some(val);
                }
            }
        }
        for env_k in env_vars {
            if let Ok(val) = std::env::var(env_k) {
                let t = val.trim().to_string();
                if !t.is_empty() {
                    return Some(t);
                }
            }
        }
        None
    };

    RouterApiKeys {
        openrouter: pick(
            &["openrouter", "openrouter_api_key"],
            &["OPENROUTER_API_KEY"],
        ),
        nous: pick(&["nous", "nous_api_key"], &["NOUS_API_KEY"]),
        nous_proxy_url: pick(
            &["nous_proxy_url"],
            &["NOUS_PROXY_URL", "MODESTY_NOUS_PROXY_URL"],
        ),
        gemini: pick(
            &["gemini", "google", "gemini_api_key"],
            &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        ),
    }
}

/// Resolve a `secret://<scope>/<name>` handle against `vault`, returning `None`
/// if `raw` is not a well-formed `secret://` handle or the secret is absent/empty.
pub fn resolve_secret_handle(vault: &SecretVault, raw: &str) -> Option<String> {
    let rest = raw.trim().strip_prefix("secret://")?;
    let (scope, name) = rest.split_once('/')?;
    let scope = scope.trim();
    let name = name.trim();
    if scope.is_empty() || name.is_empty() {
        return None;
    }
    vault
        .get_unscoped(scope, name)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

impl From<&ModestyConfig> for LlmClientConfig {
    fn from(cfg: &ModestyConfig) -> Self {
        Self {
            base_url: cfg.base_url.clone(),
            model: cfg.model.clone(),
            api_key: cfg.api_key.clone(),
            kernel_token_file: cfg.kernel_token_file.clone(),
            tir_mode: cfg.tir_mode.clone(),
            cwd: cfg.cwd.clone(),
            max_tokens: cfg.max_tokens,
            reasoning_budget_tokens: cfg.reasoning_budget_tokens,
            thinking_level: cfg.thinking_level,
            clamp_unsupported_thinking: cfg.clamp_unsupported_thinking,
        }
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;

    #[test]
    fn resolve_secret_handle_parses_and_resolves_vault_entries() {
        let mut vault = SecretVault::in_memory();
        vault
            .set("routers", "api_key", "sk-live-secret-999")
            .unwrap();
        assert_eq!(
            resolve_secret_handle(&vault, "secret://routers/api_key").as_deref(),
            Some("sk-live-secret-999")
        );
        assert_eq!(
            resolve_secret_handle(&vault, "secret://routers/missing"),
            None
        );
        assert_eq!(resolve_secret_handle(&vault, "plain-key"), None);
        assert_eq!(resolve_secret_handle(&vault, "secret://malformed"), None);
        assert_eq!(resolve_secret_handle(&vault, "secret:///noname"), None);
    }
}
