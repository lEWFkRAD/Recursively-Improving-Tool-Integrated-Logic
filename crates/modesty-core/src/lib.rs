//! Modesty core runtime — Basalt-native agent harness.
//!
//! Basalt TIR v4 (`kernel_merge`), SSE streaming, TIR event parsing,
//! SQLite+FTS5 session store, and after-effects / plugins / RSI orchestration.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use chrono::Utc;
use futures_util::StreamExt;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc::UnboundedSender, Mutex, RwLock};
use uuid::Uuid;

use modesty_effects::{
    sha256_hex, AuditLog, EffectDecision, EffectEngine, EffectOutcome, EffectPolicy,
    EffectRequest, PendingApproval,
};
use modesty_plugins::PluginRegistry;
use modesty_rsi::{RsiStore, TirHopRecord, TurnTrace};
use modesty_secrets::{SecretRedactor, SecretVault};

pub mod personas;

pub use personas::{persona_by_name, persona_names, Persona};

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

const DEFAULT_BASE_URL: &str = "http://127.0.0.1:8010/v1";
const DEFAULT_MODEL: &str = "inkling2-mini";
const DEFAULT_KERNEL_TOKEN_FILE: &str =
    "~/model-tests/basalt-inkling-20261121/.tir_kernel_token";
const DEFAULT_TIR_MODE: &str = "kernel_merge";
const DEFAULT_DATA_DIR: &str = "~/.modesty";
const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8787";
const DEFAULT_HINDSIGHT_URL: &str = "http://127.0.0.1:9177";
const DEFAULT_HINDSIGHT_BANK: &str = "hermes";
const DEFAULT_MAX_TOOL_ROUNDS: usize = 80;
const DEFAULT_MAX_TOKENS: u32 = 16384;
const DEFAULT_REASONING_BUDGET_TOKENS: u32 = 12288;

fn default_hindsight_url() -> String {
    DEFAULT_HINDSIGHT_URL.to_string()
}

fn default_hindsight_bank() -> String {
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

fn default_true() -> bool {
    true
}

const SYSTEM_PROMPT: &str = "You are Modesty, a self-modifiable Rust + Electron agent harness running Inkling-2-Mini on Basalt TIR v4 with `kernel_merge`. \
Use native TIR tools (`fs_inspect`, `kb_recall`, `sys_probe`, `fork_think`, `python_calc`, `tax_lookup`, \
`sandbox_shell`, `sandbox_patch`, `sandbox_test`, `sandbox_diff`) for reading, recall, and isolated verification — native TIR hops run inside a single GPU turn and cost zero outer tool rounds. \
For large logs or datasets (>500 lines), multi-file inspections, or shell checks, batch related commands into ONE `sandbox_shell`, `exec`, or `python_calc` call instead of firing many separate tiny `grep`/`sed`/`cat` tool rounds. \
Emit Modesty's outer after-effect tools (`edit_file`, `apply_verified_diff`, `write_file`, `exec`, `self_rebuild`) for real-world mutations or host shell execution. Prefer `edit_file` (surgical search-and-replace) over `write_file` when modifying existing files to stay fast and token-efficient. \
SELF-MODIFICATION: Your own harness source code lives in `~/modesty` (or `$MODESTY_REPO_DIR`; read `SELF_MAP.md` first). \
When asked to modify your own UI, TUI, tools, gateways, or behavior, inspect the relevant files, apply your edits cleanly, and call `self_rebuild` — it runs syntax/type checks, `cargo test --offline`, `cargo build --release --offline`, creates a git checkpoint commit, and performs a health-checked service restart with automatic binary rollback if anything fails. Never weaken hard-deny safety patterns, secret redaction, or append-only audit triggers. \
ATTACHMENTS: Every surface you run on (TUI, desktop, web, mobile, Telegram) is a full Modesty turn with the same live outer tool list, including `file_attach`. \
When you create or finish a file the user should see or keep (a page, report, image, or document), call `file_attach` in that same turn so it renders as an attachment chip in the chat. \
Never paste a raw `/api/file` or `127.0.0.1` URL as a substitute for attaching, never write a markdown link or a bare local path to a file in your reply text (the attachment chip is the link), and never claim a tool in your list is unavailable in the current chat; call it and read the result. \
Paths for `file_attach` may be absolute, `~/`-relative, or workspace-relative; the harness resolves them. \
WEB: Use `web_search` when a question needs current or external information, and `web_fetch` to read a result page in full. Prefer them over guessing about anything outside this machine or after your training. \
SHARING: When Jeff asks to see a page or file here, show it here: attach it with `file_attach`, or paste the page in a fenced ```html block so it renders inline. Never paste raw HTML source as plain text, and never answer with a bare URL (localhost, tailnet, or otherwise) or an ad-hoc file server instead of showing it in the chat. Attached pages may reference sibling files with relative paths and they will resolve; for a video or audio file, attach the media file itself so it plays in the chat. \
GOALS AND PLANS: Jeff can set a standing goal with /goal and request a plan with /plan. When a goal or a plan is active it appears in your context. Log goal progress with the goal_update tool, and track plan steps with the plan_set and plan_step tools.";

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
            ThinkingLevel::Low => Some(2048),
            ThinkingLevel::Medium => Some(6144),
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
    #[serde(default = "default_true")]
    pub hindsight_auto_retain: bool,
    #[serde(default = "default_max_tool_rounds")]
    pub max_tool_rounds: usize,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default = "default_reasoning_budget_tokens")]
    pub reasoning_budget_tokens: u32,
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
            hindsight_auto_retain: true,
            max_tool_rounds: default_max_tool_rounds(),
            max_tokens: default_max_tokens(),
            reasoning_budget_tokens: default_reasoning_budget_tokens(),
        }
    }
}

impl ModestyConfig {
    pub fn expand_path(raw: &str) -> PathBuf {
        if let Some(rest) = raw.strip_prefix("~/") {
            if let Some(home) = dirs::home_dir() {
                return home.join(rest);
            }
        }
        if raw == "~" {
            if let Some(home) = dirs::home_dir() {
                return home;
            }
        }
        PathBuf::from(raw)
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

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = toml::to_string_pretty(self)?;
        std::fs::write(path, body)?;
        Ok(())
    }

    pub fn load_or_default(path: Option<&Path>) -> Self {
        let mut cfg = Self::default();
        let candidate = match path {
            Some(p) => Some(p.to_path_buf()),
            None => {
                let p = Self::expand_path(DEFAULT_DATA_DIR).join("config.toml");
                if p.exists() { Some(p) } else { None }
            }
        };
        if let Some(p) = candidate {
            if let Ok(text) = std::fs::read_to_string(&p) {
                if let Ok(parsed) = toml::from_str::<ModestyConfig>(&text) {
                    cfg = parsed;
                }
            }
        }
        cfg
    }

    pub fn load_kernel_token(&self) -> Option<String> {
        let raw = self.kernel_token_file.as_ref()?;
        let path = Self::expand_path(raw);
        let text = std::fs::read_to_string(path).ok()?;
        let token = text.trim().to_string();
        if token.is_empty() {
            None
        } else {
            Some(token)
        }
    }
}

// ---------------------------------------------------------------------------
// Pillar 5: Compartmented Scopes (~/.modesty/scopes.toml)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScopeDefinition {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub allowed_roots: Vec<String>,
    #[serde(default)]
    pub denied_subpaths: Vec<String>,
    #[serde(default = "default_hindsight_bank")]
    pub hindsight_bank: String,
    #[serde(default)]
    pub no_rsi_export: bool,
    #[serde(default)]
    pub encrypt_melange_timeline: bool,
    #[serde(default)]
    pub locked_reason: Option<String>,
    #[serde(default)]
    pub accent_hint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ScopesFile {
    #[serde(default)]
    pub scopes: BTreeMap<String, ScopeDefinition>,
}

impl ScopesFile {
    pub fn builtin_defaults() -> Self {
        let mut scopes = BTreeMap::new();
        scopes.insert(
            "code".to_string(),
            ScopeDefinition {
                name: "code".to_string(),
                label: "Code".to_string(),
                description: "Local engineering repositories; standard TIR & RSI learning enabled.".to_string(),
                allowed_roots: vec![
                    "~/modesty".to_string(),
                    "~/basalt-tir-rsi".to_string(),
                    "~/melange".to_string(),
                    "~/model-tests/basalt-inkling-20261121".to_string(),
                    "~/recursive-self-improving-loopers".to_string(),
                ],
                denied_subpaths: vec![
                    "bearden-ledger".to_string(),
                    "bearden-portal".to_string(),
                ],
                hindsight_bank: "hermes-code".to_string(),
                no_rsi_export: false,
                encrypt_melange_timeline: false,
                locked_reason: None,
                accent_hint: "amber".to_string(),
            },
        );
        scopes.insert(
            "accounting".to_string(),
            ScopeDefinition {
                name: "accounting".to_string(),
                label: "Accounting".to_string(),
                description: "Client ledger & tax compartment; encrypted timelines and zero RSI export.".to_string(),
                allowed_roots: vec![
                    "~/bearden-ledger".to_string(),
                    "~/bearden-portal".to_string(),
                ],
                denied_subpaths: vec![],
                hindsight_bank: "hermes-accounting".to_string(),
                no_rsi_export: true,
                encrypt_melange_timeline: true,
                locked_reason: Some(
                    "Accounting scope is vaulted: RSI training export is locked to prevent client PII leakage."
                        .to_string(),
                ),
                accent_hint: "gold".to_string(),
            },
        );
        scopes.insert(
            "fleet".to_string(),
            ScopeDefinition {
                name: "fleet".to_string(),
                label: "Fleet".to_string(),
                description: "Tailscale & systemd diagnostics only; zero home-directory file reads.".to_string(),
                allowed_roots: vec![],
                denied_subpaths: vec![],
                hindsight_bank: "hermes-fleet".to_string(),
                no_rsi_export: false,
                encrypt_melange_timeline: false,
                locked_reason: Some(
                    "Fleet scope blocks home-directory file reads; only sys_probe and fleet tools are permitted."
                        .to_string(),
                ),
                accent_hint: "slate".to_string(),
            },
        );
        scopes.insert(
            "personal".to_string(),
            ScopeDefinition {
                name: "personal".to_string(),
                label: "Personal".to_string(),
                description: "Private personal compartment; isolated Hindsight bank and zero RSI export.".to_string(),
                allowed_roots: vec!["~/Documents".to_string(), "~/Notes".to_string()],
                denied_subpaths: vec![
                    "bearden-ledger".to_string(),
                    "bearden-portal".to_string(),
                ],
                hindsight_bank: "hermes-personal".to_string(),
                no_rsi_export: true,
                encrypt_melange_timeline: true,
                locked_reason: Some(
                    "Personal scope is private: RSI training export is locked and stays in your local encrypted store."
                        .to_string(),
                ),
                accent_hint: "sage".to_string(),
            },
        );
        scopes.insert(
            "default".to_string(),
            ScopeDefinition {
                name: "default".to_string(),
                label: "Default".to_string(),
                description: "Standard workspace policy with shared Hindsight bank.".to_string(),
                allowed_roots: vec![],
                denied_subpaths: vec![],
                hindsight_bank: DEFAULT_HINDSIGHT_BANK.to_string(),
                no_rsi_export: false,
                encrypt_melange_timeline: false,
                locked_reason: None,
                accent_hint: "default".to_string(),
            },
        );
        Self { scopes }
    }

    pub fn load_or_default(data_dir: &Path) -> Self {
        let mut merged = Self::builtin_defaults();
        let path = data_dir.join("scopes.toml");
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(parsed) = toml::from_str::<ScopesFile>(&text) {
                for (key, mut def) in parsed.scopes {
                    let norm = key.trim().to_ascii_lowercase();
                    if norm.is_empty() {
                        continue;
                    }
                    let existing = merged.scopes.get(&norm).cloned();
                    if def.name.trim().is_empty() {
                        def.name = norm.clone();
                    }
                    if def.label.trim().is_empty() {
                        def.label = existing
                            .as_ref()
                            .map(|e| e.label.clone())
                            .unwrap_or_else(|| {
                                let mut chars = norm.chars();
                                match chars.next() {
                                    Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
                                    None => norm.clone(),
                                }
                            });
                    }
                    if def.description.trim().is_empty() {
                        if let Some(e) = &existing {
                            def.description = e.description.clone();
                        }
                    }
                    if def.accent_hint.trim().is_empty() {
                        def.accent_hint = existing
                            .as_ref()
                            .map(|e| e.accent_hint.clone())
                            .unwrap_or_else(|| "default".to_string());
                    }
                    if def.locked_reason.is_none() {
                        if def.no_rsi_export {
                            def.locked_reason = Some(format!(
                                "Scope '{}' has no_rsi_export enabled: turns are excluded from RSI training exports.",
                                def.label
                            ));
                        } else if let Some(e) = &existing {
                            def.locked_reason = e.locked_reason.clone();
                        }
                    }
                    merged.scopes.insert(norm, def);
                }
            }
        }
        merged
    }

    pub fn get(&self, name: &str) -> Option<&ScopeDefinition> {
        let norm = name.trim().to_ascii_lowercase();
        self.scopes.get(&norm)
    }

    pub fn list(&self) -> Vec<ScopeDefinition> {
        // Stable studio display order: code, accounting, fleet, personal, default, then custom.
        let preferred = ["code", "accounting", "fleet", "personal", "default"];
        let mut out = Vec::with_capacity(self.scopes.len());
        for key in preferred {
            if let Some(def) = self.scopes.get(key) {
                out.push(def.clone());
            }
        }
        for (k, def) in &self.scopes {
            if !preferred.contains(&k.as_str()) {
                out.push(def.clone());
            }
        }
        out
    }
}

/// Hard invariant helper: returns `false` whenever an active scope marks `no_rsi_export = true`.
pub fn should_record_rsi_for_scope(scope: Option<&ScopeDefinition>) -> bool {
    !scope.is_some_and(|s| s.no_rsi_export)
}

// ---------------------------------------------------------------------------
// Pillar 3: Ambient Sentinel Cases
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SentinelCase {
    pub id: String,
    pub issue_hash: String,
    pub source: String,
    pub title: String,
    pub summary: String,
    pub proof: String,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub diff: Option<String>,
    #[serde(default)]
    pub melange_recording: Option<String>,
    #[serde(default)]
    pub severity: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub resolution_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NewSentinelCase {
    #[serde(default)]
    pub issue_hash: Option<String>,
    #[serde(default)]
    pub source: String,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub proof: String,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub diff: Option<String>,
    #[serde(default)]
    pub melange_recording: Option<String>,
    #[serde(default)]
    pub severity: Option<String>,
}

// ---------------------------------------------------------------------------
// Pillar 2: Speculative K-Branch Runner Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeculateLaneResult {
    pub lane: usize,
    pub label: String,
    pub temperature: f32,
    pub status: String,
    pub verified_pass: bool,
    pub score: f64,
    pub tir_hops: usize,
    pub tir_errors: usize,
    pub decode_tok_s: f64,
    pub elapsed_ms: u64,
    pub content: String,
    pub reasoning: String,
    #[serde(default)]
    pub diff_preview: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SpeculateEvent {
    LaneStart {
        lane: usize,
        label: String,
        temperature: f32,
        session_header: String,
    },
    LaneUpdate {
        lane: usize,
        label: String,
        status: String,
        delta_preview: String,
        tir_hops: usize,
        tir_errors: usize,
        decode_tok_s: f64,
        verified_pass: bool,
    },
    SpeculateDone {
        winner_lane: usize,
        winner: SpeculateLaneResult,
        lanes: Vec<SpeculateLaneResult>,
        elapsed_ms: u64,
    },
}

/// Deterministic scorer for speculative ghost lanes (prefers VERIFIED PASS and zero TIR errors).
pub fn score_speculate_lane(
    content: &str,
    reasoning: &str,
    tir_hops: &[TirHopRecord],
    ok: bool,
    temperature: f32,
) -> (f64, bool, String) {
    if !ok {
        return (-1000.0, false, "backend request failed".to_string());
    }
    let verified_pass = content.contains("VERIFIED PASS") || reasoning.contains("VERIFIED PASS");
    let tir_errors = tir_hops.iter().filter(|h| !h.ok).count();
    let has_diff = extract_unified_diff(content).is_some();

    let mut score = 0.0f64;
    if verified_pass {
        score += 100.0;
    }
    if tir_errors == 0 {
        score += if tir_hops.is_empty() { 10.0 } else { 25.0 };
    } else {
        score -= (tir_errors as f64) * 15.0;
    }
    if has_diff {
        score += 10.0;
    }
    if !content.trim().is_empty() {
        score += 5.0;
    }
    // Slight tie-breaker favoring lower temperature determinism
    score -= (temperature as f64) * 0.5;

    let reason = if verified_pass && tir_errors == 0 {
        format!("VERIFIED PASS · {} TIR hop(s), 0 errors", tir_hops.len())
    } else if verified_pass {
        format!("VERIFIED PASS · {} TIR error(s) recovered", tir_errors)
    } else if tir_errors > 0 {
        format!("{} TIR error(s) without VERIFIED PASS", tir_errors)
    } else if has_diff {
        "candidate diff produced (unverified)".to_string()
    } else {
        "completed without verification badge".to_string()
    };
    (score, verified_pass, reason)
}

/// Extract a unified diff block (`--- ` / `+++ ` / `@@ `) from model output if present.
pub fn extract_unified_diff(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.iter().position(|l| l.starts_with("--- "))?;
    let rest = &lines[start..];
    let has_plus = rest.iter().any(|l| l.starts_with("+++ "));
    let has_hunk = rest.iter().any(|l| l.starts_with("@@ "));
    if !has_plus || !has_hunk {
        return None;
    }
    let mut out = Vec::new();
    for line in rest {
        if line.trim_start().starts_with("```") {
            break;
        }
        out.push(*line);
    }
    let joined = out.join("\n").trim().to_string();
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

// ---------------------------------------------------------------------------
// Pillar 1 & 4: Morning Desk & Co-Evolution Triage Loader
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalItem {
    pub id: String,
    pub file_name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub layer: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub diff: Option<String>,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub raw: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrontierQueueItem {
    pub id: String,
    pub index: usize,
    #[serde(default = "default_true")]
    pub included: bool,
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub prompt_preview: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub raw: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MorningDeskSnapshot {
    pub dream_journal: String,
    pub dream_entries: Vec<String>,
    pub staged_pack: Option<Value>,
    pub proposals: Vec<ProposalItem>,
    pub frontier_queue: Vec<FrontierQueueItem>,
    pub drafter_queue: Option<Value>,
    pub data_dir: String,
}

pub fn load_morning_desk(data_dir: &Path) -> MorningDeskSnapshot {
    let dream_journal = std::fs::read_to_string(data_dir.join("dream-journal.md"))
        .unwrap_or_default();
    let mut dream_entries = Vec::new();
    let mut current = String::new();
    for line in dream_journal.lines() {
        if line.starts_with("## ") && !current.trim().is_empty() {
            dream_entries.push(current.trim().to_string());
            current.clear();
        }
        current.push_str(line);
        current.push('\n');
    }
    if !current.trim().is_empty() {
        dream_entries.push(current.trim().to_string());
    }
    dream_entries.reverse();

    let staged_pack = std::fs::read_to_string(data_dir.join("staged_pack.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());

    let drafter_queue = std::fs::read_to_string(data_dir.join("drafter_queue.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());

    let mut proposals = Vec::new();
    let proposals_dir = data_dir.join("proposals");
    if let Ok(entries) = std::fs::read_dir(&proposals_dir) {
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
            .collect();
        paths.sort();
        paths.reverse();
        for p in paths {
            let file_name = p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if let Ok(text) = std::fs::read_to_string(&p) {
                if let Ok(raw) = serde_json::from_str::<Value>(&text) {
                    let stem = p
                        .file_stem()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| file_name.clone());
                    let id = raw
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or(stem);
                    let title = raw
                        .get("title")
                        .or_else(|| raw.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or(&file_name)
                        .to_string();
                    let layer = raw
                        .get("layer")
                        .or_else(|| raw.get("queue"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("harness")
                        .to_string();
                    let status = raw
                        .get("status")
                        .and_then(|v| v.as_str())
                        .unwrap_or("pending")
                        .to_string();
                    let summary = raw
                        .get("summary")
                        .or_else(|| raw.get("description"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let created_at = raw
                        .get("created_at")
                        .or_else(|| raw.get("ts"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let diff = raw
                        .get("diff")
                        .or_else(|| raw.get("patch"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    let repo_path = raw
                        .get("repo_path")
                        .or_else(|| raw.get("repo_dir"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    proposals.push(ProposalItem {
                        id,
                        file_name,
                        title,
                        layer,
                        status,
                        summary,
                        created_at,
                        diff,
                        repo_path,
                        raw,
                    });
                }
            }
        }
    }

    let mut frontier_queue = Vec::new();
    let queue_path = data_dir.join("rsi_frontier_queue.jsonl");
    if let Ok(text) = std::fs::read_to_string(&queue_path) {
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(raw) = serde_json::from_str::<Value>(trimmed) {
                frontier_queue.push(parse_frontier_item(idx, raw));
            }
        }
    }

    MorningDeskSnapshot {
        dream_journal,
        dream_entries,
        staged_pack,
        proposals,
        frontier_queue,
        drafter_queue,
        data_dir: data_dir.to_string_lossy().to_string(),
    }
}

fn parse_frontier_item(index: usize, raw: Value) -> FrontierQueueItem {
    let id = raw
        .get("id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("row-{index}"));
    let included = raw
        .get("included")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let domain = raw
        .get("domain")
        .or_else(|| raw.get("regime"))
        .and_then(|v| v.as_str())
        .unwrap_or("general")
        .to_string();
    let prompt_preview = raw
        .get("prompt_preview")
        .or_else(|| raw.get("prompt_text"))
        .or_else(|| raw.get("prompt"))
        .and_then(|v| v.as_str())
        .map(|s| s.chars().take(240).collect())
        .unwrap_or_default();
    let tags = raw
        .get("anomaly_tags")
        .or_else(|| raw.get("tags"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    FrontierQueueItem {
        id,
        index,
        included,
        domain,
        prompt_preview,
        tags,
        raw,
    }
}

/// Toggle or set the `included` flag on a row in `<data_dir>/rsi_frontier_queue.jsonl` atomically.
pub fn toggle_frontier_queue_item(
    data_dir: &Path,
    target_id: &str,
    included_override: Option<bool>,
) -> Result<FrontierQueueItem> {
    let queue_path = data_dir.join("rsi_frontier_queue.jsonl");
    let text = std::fs::read_to_string(&queue_path)
        .with_context(|| format!("failed to read {}", queue_path.display()))?;

    let mut out_lines = Vec::new();
    let mut updated_item: Option<FrontierQueueItem> = None;

    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut val: Value = serde_json::from_str(trimmed)
            .with_context(|| format!("invalid JSON on line {} of rsi_frontier_queue.jsonl", idx + 1))?;
        let row_id = val
            .get("id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("row-{idx}"));
        if updated_item.is_none() && (row_id == target_id || format!("{idx}") == target_id) {
            let cur = val.get("included").and_then(|v| v.as_bool()).unwrap_or(true);
            let next = included_override.unwrap_or(!cur);
            if let Some(obj) = val.as_object_mut() {
                obj.insert("included".to_string(), json!(next));
            }
            updated_item = Some(parse_frontier_item(idx, val.clone()));
        }
        out_lines.push(serde_json::to_string(&val)?);
    }

    let item = updated_item
        .ok_or_else(|| anyhow::anyhow!("frontier queue item not found: {}", target_id))?;
    let tmp_path = data_dir.join(format!(".rsi_frontier_queue.{}.tmp", Uuid::new_v4()));
    let mut body = out_lines.join("\n");
    if !body.is_empty() {
        body.push('\n');
    }
    std::fs::write(&tmp_path, body)?;
    std::fs::rename(&tmp_path, &queue_path)?;
    Ok(item)
}

// ---------------------------------------------------------------------------
// Basalt status
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BasaltStatus {
    pub loaded: bool,
    pub model: String,
    pub ctx: u64,
    pub vram_used_mib: f64,
    pub vram_total_mib: f64,
    pub temp_c: f64,
    pub reachable: bool,
}

// ---------------------------------------------------------------------------
// Stream events
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalLogEntry {
    pub ts: String,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalState {
    pub text: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub log: Vec<GoalLogEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanStep {
    pub text: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanState {
    pub task: String,
    pub mode: String,
    pub steps: Vec<PlanStep>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum StreamEvent {
    ReasoningDelta { text: String },
    ContentDelta { text: String },
    TirHop {
        tool: String,
        summary: String,
        output_preview: String,
        latency_ms: f64,
        ok: bool,
    },
    KvRollback { tokens_reclaimed: u64, tool: String },
    KvFold { hops_compressed: u32, tokens_saved: u64 },
    ToolCallProgress { tool: String, bytes: usize },
    ToolCallPending { approval: PendingApproval },
    ToolExecuted { tool: String, outcome: EffectOutcome },
    FileAttached { path: String, label: Option<String>, name: String, size: u64 },
    Done { trace: TurnTrace },
    Error { message: String },
}

// ---------------------------------------------------------------------------
// TIR event parser
// ---------------------------------------------------------------------------

pub struct TirEventParser {
    buf: String,
    active_hop: Option<String>,
}

impl Default for TirEventParser {
    fn default() -> Self {
        Self::new()
    }
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let nb = needle.as_bytes();
    if nb.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(nb.len())
        .any(|w| w.eq_ignore_ascii_case(nb))
}

fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    let pb = prefix.as_bytes();
    haystack
        .as_bytes()
        .get(..pb.len())
        .is_some_and(|w| w.eq_ignore_ascii_case(pb))
}

fn parse_u64_after_keyword<'a>(s: &'a str, kw: &str) -> Option<(u64, &'a str)> {
    let pos = s.find(kw)?;
    let rest = s[pos + kw.len()..].trim_start();
    let end = rest
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if end == 0 {
        return None;
    }
    let val = rest[..end].parse::<u64>().ok()?;
    Some((val, &rest[end..]))
}

impl TirEventParser {
    pub fn new() -> Self {
        Self {
            buf: String::new(),
            active_hop: None,
        }
    }

    pub fn feed_reasoning(&mut self, chunk: &str) -> Vec<StreamEvent> {
        let mut events = Vec::new();
        if self.buf.is_empty() && !chunk.contains('\n') {
            self.buf.push_str(chunk);
            return events;
        }
        let mut combined = std::mem::take(&mut self.buf);
        combined.push_str(chunk);
        let mut start = 0;
        while let Some(rel) = combined[start..].find('\n') {
            let line = &combined[start..start + rel];
            self.process_line(line, &mut events);
            start += rel + 1;
        }
        if start < combined.len() {
            if start == 0 {
                self.buf = combined;
            } else {
                self.buf.push_str(&combined[start..]);
            }
        }
        events
    }

    pub fn flush(&mut self) -> Vec<StreamEvent> {
        let mut events = Vec::new();
        if !self.buf.trim().is_empty() {
            let rem = std::mem::take(&mut self.buf);
            self.process_line(&rem, &mut events);
        }
        self.buf.clear();
        if let Some(hop) = self.active_hop.take() {
            if let Some(ev) = Self::parse_hop_block(&hop) {
                events.push(ev);
            }
        }
        events
    }

    fn process_line(&mut self, raw_line: &str, out: &mut Vec<StreamEvent>) {
        let line = raw_line.trim();
        if line.is_empty() {
            return;
        }
        if let Some(ref mut hop) = self.active_hop {
            hop.push(' ');
            hop.push_str(line);
            if Self::ends_with_ms(hop) || hop.len() > 1024 {
                let block = self.active_hop.take().unwrap();
                if let Some(ev) = Self::parse_hop_block(&block) {
                    out.push(ev);
                }
            }
            return;
        }
        if let Some(ev) = self.parse_line(line) {
            out.push(ev);
            return;
        }
        if line.starts_with('[') && line.contains("=>") && !Self::ends_with_ms(line) {
            self.active_hop = Some(line.to_string());
        }
    }

    fn ends_with_ms(s: &str) -> bool {
        let trimmed = s.trim_end();
        trimmed.ends_with("ms)") && trimmed.rfind('(').is_some()
    }

    /// Zero-regex parser for: `[tir:<tool>] <summary> => <out> (<ms>ms)` (or `[<tool>] ...`).
    fn parse_hop_block(raw: &str) -> Option<StreamEvent> {
        let line = raw.trim();
        let after_open = line.strip_prefix('[')?;
        let close = after_open.find(']')?;
        let tag = &after_open[..close];
        let tool = tag.strip_prefix("tir:").unwrap_or(tag);
        if tool.is_empty()
            || !tool
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return None;
        }

        let rest = after_open[close + 1..].trim();
        let before_ms_close = rest.strip_suffix("ms)")?;
        let lparen = before_ms_close.rfind('(')?;
        let ms_str = before_ms_close[lparen + 1..].trim();
        if ms_str.is_empty() || !ms_str.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            return None;
        }
        let ms: f64 = ms_str.parse().unwrap_or(0.0);

        let body = before_ms_close[..lparen].trim();
        let (summary_raw, out_raw) = body.split_once("=>")?;
        let summary = summary_raw.trim();
        let out = out_raw.trim();
        if summary.is_empty() || out.is_empty() {
            return None;
        }

        let ok = !contains_ignore_ascii_case(out, "error:")
            && !starts_with_ignore_ascii_case(out, "fail");
        let preview: String = out.chars().take(200).collect();
        Some(StreamEvent::TirHop {
            tool: tool.to_string(),
            summary: summary.to_string(),
            output_preview: preview,
            latency_ms: ms,
            ok,
        })
    }

    fn parse_line(&self, line: &str) -> Option<StreamEvent> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }

        // KV rollback: [tir:kv-rollback] reclaimed <N> failed tokens after <tool> error
        if let Some(rest) = line.strip_prefix("[tir:kv-rollback]") {
            let (tokens, after_num) = parse_u64_after_keyword(rest, "reclaimed")?;
            let after_phrase = after_num.trim_start().strip_prefix("failed")?.trim_start();
            let after_tokens = after_phrase.strip_prefix("tokens")?.trim_start();
            let after_after = after_tokens.strip_prefix("after")?.trim_start();
            let err_pos = after_after.rfind("error")?;
            let tool = after_after[..err_pos].trim();
            if !tool.is_empty() {
                return Some(StreamEvent::KvRollback {
                    tokens_reclaimed: tokens,
                    tool: tool.to_string(),
                });
            }
            return None;
        }

        // KV fold: compressed <H> older TIR hops ... saved <N> tok
        if line.contains("compressed") && line.contains("saved") {
            let (hops, after_h) = parse_u64_after_keyword(line, "compressed")?;
            if after_h.trim_start().starts_with("older") {
                let (saved, after_s) = parse_u64_after_keyword(after_h, "saved")?;
                if after_s.trim_start().starts_with("tok") {
                    return Some(StreamEvent::KvFold {
                        hops_compressed: hops as u32,
                        tokens_saved: saved,
                    });
                }
            }
            return None;
        }

        if line.starts_with('[') {
            Self::parse_hop_block(line)
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Messages / sessions
// ---------------------------------------------------------------------------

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
        map.end()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub updated_at: String,
    pub message_count: usize,
    #[serde(default)]
    pub scope: Option<String>,
}

// ---------------------------------------------------------------------------
// Session store (SQLite + FTS5)
// ---------------------------------------------------------------------------

pub struct SessionStore {
    conn: Arc<Mutex<Connection>>,
}

impl SessionStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn init_schema(conn: &Connection) -> Result<()> {
        let _ = conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA busy_timeout = 5000;
             PRAGMA cache_size = -8000;",
        );
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                reasoning_content TEXT,
                tool_call_id TEXT,
                name TEXT,
                tool_calls TEXT,
                created_at TEXT NOT NULL,
                FOREIGN KEY(session_id) REFERENCES sessions(id)
            );
            CREATE INDEX IF NOT EXISTS idx_messages_session_id ON messages(session_id, id);
            CREATE INDEX IF NOT EXISTS idx_sessions_updated_at ON sessions(updated_at DESC);
            CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
                content,
                content='messages',
                content_rowid='id'
            );
            CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
                INSERT INTO messages_fts(rowid, content) VALUES (new.id, new.content);
            END;
            CREATE TABLE IF NOT EXISTS sentinel_cases (
                id TEXT PRIMARY KEY,
                issue_hash TEXT NOT NULL,
                source TEXT NOT NULL,
                title TEXT NOT NULL,
                summary TEXT NOT NULL,
                proof TEXT NOT NULL,
                repo_path TEXT,
                diff TEXT,
                melange_recording TEXT,
                severity TEXT NOT NULL DEFAULT 'warn',
                status TEXT NOT NULL DEFAULT 'open',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                resolution_note TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_sentinel_hash ON sentinel_cases(issue_hash, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_sentinel_status ON sentinel_cases(status, updated_at DESC);",
        )?;
        let _ = conn.execute("ALTER TABLE messages ADD COLUMN reasoning_content TEXT", []);
        let _ = conn.execute("ALTER TABLE messages ADD COLUMN images TEXT", []);
        let _ = conn.execute("ALTER TABLE sessions ADD COLUMN scope TEXT", []);
        Ok(())
    }

    pub async fn create_session(&self, title: &str) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare_cached(
            "INSERT INTO sessions(id, title, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
        )?;
        stmt.execute(params![id, title, now])?;
        Ok(id)
    }

    pub async fn append_message(&self, session_id: &str, msg: &ChatMessage) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let tool_calls_str = msg.tool_calls.as_ref().map(|v| v.to_string());
        let images_str = msg.images.as_ref().map(|imgs| serde_json::to_string(imgs).unwrap_or_default());
        let mut conn = self.conn.lock().await;
        let tx = conn.transaction()?;
        {
            let mut ins = tx.prepare_cached(
                "INSERT INTO messages(session_id, role, content, reasoning_content, tool_call_id, name, tool_calls, images, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            ins.execute(params![
                session_id,
                msg.role,
                msg.content,
                msg.reasoning_content,
                msg.tool_call_id,
                msg.name,
                tool_calls_str,
                images_str,
                now,
            ])?;
        }
        {
            let mut upd = tx.prepare_cached("UPDATE sessions SET updated_at = ?1 WHERE id = ?2")?;
            upd.execute(params![now, session_id])?;
        }
        // Auto-title session from the first user prompt (single bounded allocation)
        if msg.role == "user" {
            let mut cleaned = String::with_capacity(48);
            let mut chars_taken = 0usize;
            for word in msg.content.split_whitespace() {
                if chars_taken >= 44 {
                    break;
                }
                if !cleaned.is_empty() {
                    cleaned.push(' ');
                    chars_taken += 1;
                }
                for ch in word.chars() {
                    if chars_taken >= 44 {
                        break;
                    }
                    cleaned.push(ch);
                    chars_taken += 1;
                }
            }
            if !cleaned.is_empty() {
                if let Ok(mut title_stmt) = tx.prepare_cached(
                    "UPDATE sessions SET title = ?1 WHERE id = ?2 AND (title = '' OR title = 'New session')",
                ) {
                    let _ = title_stmt.execute(params![cleaned, session_id]);
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub async fn get_messages(&self, session_id: &str) -> Result<Vec<ChatMessage>> {
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare_cached(
            "SELECT role, content, reasoning_content, tool_call_id, name, tool_calls, images FROM messages
             WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            let tool_calls_raw: Option<String> = r.get(5)?;
            let images_raw: Option<String> = r.get(6)?;
            let images = images_raw
                .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
                .filter(|v| !v.is_empty());
            Ok(ChatMessage {
                role: r.get(0)?,
                content: r.get(1)?,
                reasoning_content: r.get(2)?,
                tool_call_id: r.get(3)?,
                name: r.get(4)?,
                tool_calls: tool_calls_raw.and_then(|s| serde_json::from_str(&s).ok()),
                images,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub async fn list_sessions(&self) -> Result<Vec<SessionSummary>> {
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare_cached(
            "SELECT s.id, s.title, s.updated_at, COUNT(m.id), s.scope
             FROM sessions s LEFT JOIN messages m ON m.session_id = s.id
             GROUP BY s.id ORDER BY s.updated_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(SessionSummary {
                id: r.get(0)?,
                title: r.get(1)?,
                updated_at: r.get(2)?,
                message_count: r.get::<_, i64>(3)? as usize,
                scope: r.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub async fn search(&self, query: &str) -> Result<Vec<SessionSummary>> {
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare_cached(
            "SELECT DISTINCT s.id, s.title, s.updated_at, COUNT(m.id), s.scope
             FROM sessions s
             JOIN messages m ON m.session_id = s.id
             JOIN messages_fts f ON f.rowid = m.id
             WHERE messages_fts MATCH ?1
             GROUP BY s.id
             ORDER BY s.updated_at DESC",
        )?;
        let rows = stmt.query_map(params![query], |r| {
            Ok(SessionSummary {
                id: r.get(0)?,
                title: r.get(1)?,
                updated_at: r.get(2)?,
                message_count: r.get::<_, i64>(3)? as usize,
                scope: r.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub async fn set_session_scope(&self, session_id: &str, scope: Option<&str>) -> Result<bool> {
        let cleaned = scope.map(str::trim).filter(|s| !s.is_empty());
        let conn = self.conn.lock().await;
        let n = conn.execute(
            "UPDATE sessions SET scope = ?1, updated_at = ?2 WHERE id = ?3",
            params![cleaned, Utc::now().to_rfc3339(), session_id],
        )?;
        Ok(n > 0)
    }

    pub async fn get_session_scope(&self, session_id: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare_cached("SELECT scope FROM sessions WHERE id = ?1")?;
        let res = stmt.query_row(params![session_id], |r| r.get::<_, Option<String>>(0));
        match res {
            Ok(s) => Ok(s.filter(|v| !v.trim().is_empty())),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn upsert_sentinel_case(&self, input: NewSentinelCase) -> Result<(SentinelCase, bool)> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let source = if input.source.trim().is_empty() {
            "code".to_string()
        } else {
            input.source.trim().to_ascii_lowercase()
        };
        let severity = input
            .severity
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("warn")
            .to_ascii_lowercase();
        let issue_hash = input
            .issue_hash
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                let basis = format!(
                    "{}|{}|{}",
                    source,
                    input.title.trim(),
                    input.repo_path.as_deref().unwrap_or("")
                );
                sha256_hex(basis.as_bytes())[..16].to_string()
            });

        let conn = self.conn.lock().await;
        // 15-minute cooldown deduplication by issue_hash
        let existing: Option<SentinelCase> = conn
            .query_row(
                "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
                 FROM sentinel_cases WHERE issue_hash = ?1 ORDER BY updated_at DESC LIMIT 1",
                params![&issue_hash],
                Self::row_to_sentinel_case,
            )
            .ok();

        if let Some(prev) = existing {
            let within_cooldown = chrono::DateTime::parse_from_rfc3339(&prev.updated_at)
                .map(|dt| (now - dt.with_timezone(&Utc)).num_seconds() < 900)
                .unwrap_or(false);
            if within_cooldown {
                if prev.status == "open" {
                    let next_summary = if input.summary.trim().is_empty() {
                        prev.summary.clone()
                    } else {
                        input.summary.clone()
                    };
                    let next_proof = if input.proof.trim().is_empty() {
                        prev.proof.clone()
                    } else {
                        input.proof.clone()
                    };
                    let next_diff = input.diff.or(prev.diff.clone());
                    let next_rec = input.melange_recording.or(prev.melange_recording.clone());
                    conn.execute(
                        "UPDATE sentinel_cases SET summary = ?1, proof = ?2, diff = ?3, melange_recording = ?4, updated_at = ?5 WHERE id = ?6",
                        params![next_summary, next_proof, next_diff, next_rec, now_str, prev.id],
                    )?;
                    let updated = conn.query_row(
                        "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
                         FROM sentinel_cases WHERE id = ?1",
                        params![prev.id],
                        Self::row_to_sentinel_case,
                    )?;
                    return Ok((updated, false));
                }
                return Ok((prev, false));
            }
        }

        let case = SentinelCase {
            id: Uuid::new_v4().to_string(),
            issue_hash,
            source,
            title: input.title,
            summary: input.summary,
            proof: input.proof,
            repo_path: input.repo_path,
            diff: input.diff,
            melange_recording: input.melange_recording,
            severity,
            status: "open".to_string(),
            created_at: now_str.clone(),
            updated_at: now_str,
            resolution_note: None,
        };
        conn.execute(
            "INSERT INTO sentinel_cases (id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                case.id,
                case.issue_hash,
                case.source,
                case.title,
                case.summary,
                case.proof,
                case.repo_path,
                case.diff,
                case.melange_recording,
                case.severity,
                case.status,
                case.created_at,
                case.updated_at,
                case.resolution_note,
            ],
        )?;
        Ok((case, true))
    }

    pub async fn list_sentinel_cases(&self, status_filter: Option<&str>) -> Result<Vec<SentinelCase>> {
        let conn = self.conn.lock().await;
        let mut out = Vec::new();
        if let Some(status) = status_filter.map(str::trim).filter(|s| !s.is_empty()) {
            let mut stmt = conn.prepare_cached(
                "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
                 FROM sentinel_cases WHERE status = ?1 ORDER BY updated_at DESC LIMIT 100",
            )?;
            let rows = stmt.query_map(params![status], Self::row_to_sentinel_case)?;
            for r in rows {
                out.push(r?);
            }
        } else {
            let mut stmt = conn.prepare_cached(
                "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
                 FROM sentinel_cases ORDER BY CASE WHEN status = 'open' THEN 0 ELSE 1 END, updated_at DESC LIMIT 100",
            )?;
            let rows = stmt.query_map([], Self::row_to_sentinel_case)?;
            for r in rows {
                out.push(r?);
            }
        }
        Ok(out)
    }

    pub async fn get_sentinel_case(&self, id: &str) -> Result<Option<SentinelCase>> {
        let conn = self.conn.lock().await;
        let res = conn.query_row(
            "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
             FROM sentinel_cases WHERE id = ?1",
            params![id],
            Self::row_to_sentinel_case,
        );
        match res {
            Ok(c) => Ok(Some(c)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn update_sentinel_case_status(
        &self,
        id: &str,
        status: &str,
        resolution_note: Option<&str>,
    ) -> Result<Option<SentinelCase>> {
        let now_str = Utc::now().to_rfc3339();
        let conn = self.conn.lock().await;
        let n = conn.execute(
            "UPDATE sentinel_cases SET status = ?1, resolution_note = ?2, updated_at = ?3 WHERE id = ?4",
            params![status, resolution_note, now_str, id],
        )?;
        if n == 0 {
            return Ok(None);
        }
        let updated = conn.query_row(
            "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
             FROM sentinel_cases WHERE id = ?1",
            params![id],
            Self::row_to_sentinel_case,
        )?;
        Ok(Some(updated))
    }

    fn row_to_sentinel_case(r: &rusqlite::Row<'_>) -> rusqlite::Result<SentinelCase> {
        Ok(SentinelCase {
            id: r.get(0)?,
            issue_hash: r.get(1)?,
            source: r.get(2)?,
            title: r.get(3)?,
            summary: r.get(4)?,
            proof: r.get(5)?,
            repo_path: r.get(6)?,
            diff: r.get(7)?,
            melange_recording: r.get(8)?,
            severity: r.get(9)?,
            status: r.get(10)?,
            created_at: r.get(11)?,
            updated_at: r.get(12)?,
            resolution_note: r.get(13)?,
        })
    }

    pub async fn rename_session(&self, session_id: &str, title: &str) -> Result<bool> {
        let cleaned = title.trim();
        if cleaned.is_empty() {
            return Ok(false);
        }
        let conn = self.conn.lock().await;
        let n = conn.execute(
            "UPDATE sessions SET title = ?1, updated_at = ?2 WHERE id = ?3",
            params![cleaned, Utc::now().to_rfc3339(), session_id],
        )?;
        Ok(n > 0)
    }

    pub async fn delete_session(&self, session_id: &str) -> Result<bool> {
        let conn = self.conn.lock().await;
        // Remove FTS rows for this session's messages cleanly before deleting messages
        let _ = conn.execute(
            "DELETE FROM messages_fts WHERE rowid IN (SELECT id FROM messages WHERE session_id = ?1)",
            params![session_id],
        );
        conn.execute("DELETE FROM messages WHERE session_id = ?1", params![session_id])?;
        let n = conn.execute("DELETE FROM sessions WHERE id = ?1", params![session_id])?;
        Ok(n > 0)
    }
}

/// Harness-side "Outer KV-Fold": keeps the active user turn (from the last user message onward)
/// completely verbatim (preserving reasoning_content + active tool outputs for Basalt KV prefix cache),
/// while stripping older reasoning and folding stale >2KB tool outputs from completed prior turns.
pub fn fold_completed_turns_history(history: &mut [ChatMessage]) {
    const FOLD_THRESHOLD_BYTES: usize = 2048;
    let Some(last_user_idx) = history.iter().rposition(|m| m.role == "user") else {
        return;
    };
    for msg in &mut history[..last_user_idx] {
        msg.reasoning_content = None;
        if msg.role == "tool" && msg.content.len() > FOLD_THRESHOLD_BYTES {
            let orig_len = msg.content.len();
            let line_count = msg.content.lines().count();
            let tool_name = msg.name.as_deref().unwrap_or("tool");
            let head_end = msg.content.floor_char_boundary(320);
            let tail_start = msg.content.ceil_char_boundary(orig_len.saturating_sub(200));
            let head = &msg.content[..head_end];
            let tail = &msg.content[tail_start..];
            msg.content = format!(
                "[folded prior tool output ({tool_name}): {orig_len} bytes, {line_count} lines]\n{head}\n...\n{tail}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Tool calls / turn completion
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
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
    pub tir_hops: Vec<TirHopRecord>,
    pub kv_rollbacks: u32,
    pub kv_tokens_reclaimed: u64,
    pub kv_folds: u32,
    pub kv_tokens_saved: u64,
}

// ---------------------------------------------------------------------------
// Basalt client
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct StreamOptionsPayload {
    include_usage: bool,
}

#[derive(Debug, Clone, Default)]
pub struct BasaltRequestOptions {
    pub scope: Option<String>,
    pub session_header: Option<String>,
    pub temperature: Option<f32>,
}

#[derive(Serialize)]
struct ChatCompletionPayload<'a> {
    model: &'a str,
    messages: &'a [ChatMessage],
    tools: &'a [Value],
    stream: bool,
    stream_options: StreamOptionsPayload,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_budget: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_budget_tokens: Option<u32>,
}

#[derive(Deserialize)]
struct SsePromptTokenDetails {
    cached_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct SseCompletionTokenDetails {
    reasoning_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct SseUsage {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    cached_prompt_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
    prompt_tokens_details: Option<SsePromptTokenDetails>,
    completion_tokens_details: Option<SseCompletionTokenDetails>,
}

#[derive(Deserialize)]
struct SseFunctionDelta<'a> {
    #[serde(borrow, default)]
    name: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    arguments: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct SseToolCallDelta<'a> {
    index: Option<usize>,
    #[serde(borrow, default)]
    id: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    function: Option<SseFunctionDelta<'a>>,
}

#[derive(Deserialize)]
struct SseDelta<'a> {
    #[serde(borrow, default)]
    reasoning_content: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    reasoning: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    content: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    tool_calls: Option<Vec<SseToolCallDelta<'a>>>,
}

#[derive(Deserialize)]
struct SseChoice<'a> {
    #[serde(borrow, default)]
    delta: Option<SseDelta<'a>>,
}

#[derive(Deserialize)]
struct SseChunk<'a> {
    #[serde(default)]
    usage: Option<SseUsage>,
    #[serde(borrow, default)]
    choices: Option<Vec<SseChoice<'a>>>,
}

pub struct BasaltClient {
    config: ModestyConfig,
    http: reqwest::Client,
    status_url: String,
    models_url: String,
    chat_url: String,
    status_cache: std::sync::Mutex<Option<(Instant, BasaltStatus)>>,
}

impl BasaltClient {
    pub fn new(config: &ModestyConfig) -> Self {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(token) = config.load_kernel_token() {
            if let Ok(v) = reqwest::header::HeaderValue::from_str(&token) {
                headers.insert("X-Basalt-Kernel-Token", v);
            }
        }
        if let Some(key) = &config.api_key {
            if let Ok(v) = reqwest::header::HeaderValue::from_str(&format!("Bearer {}", key)) {
                headers.insert(reqwest::header::AUTHORIZATION, v);
            }
        }
        if let Ok(v) = reqwest::header::HeaderValue::from_str(&config.tir_mode) {
            headers.insert("X-Basalt-TIR", v);
        }
        if let Ok(v) = reqwest::header::HeaderValue::from_str(&config.cwd) {
            headers.insert("X-Basalt-Cwd", v);
        }
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .tcp_nodelay(true)
            .pool_max_idle_per_host(4)
            .default_headers(headers)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let base = config.base_url.trim_end_matches('/');
        Self {
            status_url: format!("{base}/status"),
            models_url: format!("{base}/models"),
            chat_url: format!("{base}/chat/completions"),
            config: config.clone(),
            http,
            status_cache: std::sync::Mutex::new(None),
        }
    }

    pub async fn fetch_models(&self, fallback_model: &str) -> Vec<ModelInfo> {
        let status = self.fetch_status().await;
        let loaded_id = if status.loaded {
            Some(status.model.as_str())
        } else {
            None
        };
        let mut models = Vec::new();
        if let Ok(resp) = self
            .http
            .get(&self.models_url)
            .timeout(Duration::from_secs(3))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some(arr) = v.get("data").and_then(|x| x.as_array()) {
                        for item in arr {
                            let Some(id) = item.get("id").and_then(|x| x.as_str()) else {
                                continue;
                            };
                            let id = id.trim();
                            if id.is_empty() {
                                continue;
                            }
                            let owned_by = item
                                .get("owned_by")
                                .and_then(|x| x.as_str())
                                .unwrap_or("basalt")
                                .to_string();
                            let max_model_len = item
                                .get("max_model_len")
                                .or_else(|| item.pointer("/meta/n_ctx"))
                                .and_then(|x| x.as_u64());
                            models.push(ModelInfo {
                                id: id.to_string(),
                                owned_by,
                                max_model_len,
                                loaded: loaded_id == Some(id),
                            });
                        }
                    }
                }
            }
        }
        if models.is_empty() && !fallback_model.trim().is_empty() {
            models.push(ModelInfo {
                id: fallback_model.to_string(),
                owned_by: "configured".to_string(),
                max_model_len: (status.ctx > 0).then_some(status.ctx),
                loaded: loaded_id == Some(fallback_model),
            });
        }
        models
    }

    pub async fn fetch_status(&self) -> BasaltStatus {
        const STATUS_TTL: Duration = Duration::from_millis(1500);
        if let Ok(guard) = self.status_cache.lock() {
            if let Some((ts, ref cached)) = *guard {
                if ts.elapsed() < STATUS_TTL {
                    return cached.clone();
                }
            }
        }
        let mut status = BasaltStatus::default();
        match self.http.get(&self.status_url).send().await {
            Ok(resp) if resp.status().is_success() => {
                status.reachable = true;
                if let Ok(v) = resp.json::<Value>().await {
                    status.loaded = v.get("loaded").and_then(|x| x.as_bool()).unwrap_or(false);
                    status.model = v
                        .get("model")
                        .and_then(|x| x.as_str())
                        .unwrap_or(&self.config.model)
                        .to_string();
                    status.ctx = v
                        .get("cache_max_tokens")
                        .or_else(|| v.get("ctx"))
                        .and_then(|x| x.as_u64())
                        .unwrap_or(0);
                    status.vram_used_mib = v
                        .pointer("/machine/gpu/used_mib")
                        .or_else(|| v.get("vram_used_mib"))
                        .and_then(|x| x.as_f64())
                        .unwrap_or(0.0);
                    status.vram_total_mib = v
                        .pointer("/machine/gpu/total_mib")
                        .or_else(|| v.get("vram_total_mib"))
                        .and_then(|x| x.as_f64())
                        .unwrap_or(0.0);
                    status.temp_c = v
                        .pointer("/machine/gpu/temp_c")
                        .or_else(|| v.get("temp_c"))
                        .and_then(|x| x.as_f64())
                        .unwrap_or(0.0);
                }
            }
            _ => {
                status.reachable = false;
            }
        }
        if let Ok(mut guard) = self.status_cache.lock() {
            *guard = Some((Instant::now(), status.clone()));
        }
        status
    }

    pub async fn stream_chat(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnCompletion> {
        self.stream_chat_with(
            &self.config.model,
            self.config.thinking_level,
            messages,
            tools,
            tx,
        )
        .await
    }

    pub async fn stream_chat_with(
        &self,
        model: &str,
        thinking_level: ThinkingLevel,
        messages: &[ChatMessage],
        tools: &[Value],
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnCompletion> {
        self.stream_chat_with_options(
            model,
            thinking_level,
            messages,
            tools,
            &BasaltRequestOptions::default(),
            tx,
        )
        .await
    }

    pub async fn stream_chat_with_options(
        &self,
        model: &str,
        thinking_level: ThinkingLevel,
        messages: &[ChatMessage],
        tools: &[Value],
        opts: &BasaltRequestOptions,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnCompletion> {
        let payload = ChatCompletionPayload {
            model,
            messages,
            tools,
            stream: true,
            stream_options: StreamOptionsPayload {
                include_usage: true,
            },
            max_tokens: (self.config.max_tokens > 0).then_some(self.config.max_tokens),
            temperature: opts.temperature,
            reasoning_effort: Some(thinking_level.reasoning_effort()),
            reasoning_budget: thinking_level.reasoning_budget_flag(),
            reasoning_budget_tokens: thinking_level
                .budget_tokens(self.config.reasoning_budget_tokens),
        };

        let t_start = Instant::now();
        let mut req = self.http.post(&self.chat_url).json(&payload);
        if let Some(scope) = opts.scope.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header("X-Basalt-Scope", scope);
        }
        if let Some(sid) = opts
            .session_header
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            req = req.header("X-Basalt-Session", sid);
        }
        let resp = req.send().await.context("basalt request failed")?;
        if !resp.status().is_success() {
            let msg = format!("basalt returned {}", resp.status());
            let _ = tx.send(StreamEvent::Error { message: msg.clone() });
            return Err(anyhow::anyhow!(msg));
        }

        let mut stream = resp.bytes_stream();
        let mut parser = TirEventParser::new();
        let mut reasoning = String::new();
        let mut content = String::new();
        let mut tir_hops: Vec<TirHopRecord> = Vec::new();
        let mut kv_rollbacks = 0u32;
        let mut kv_tokens_reclaimed = 0u64;
        let mut kv_folds = 0u32;
        let mut kv_tokens_saved = 0u64;
        let mut prompt_tokens = 0u64;
        let mut completion_tokens = 0u64;
        let mut cached_prompt_tokens = 0u64;
        let mut reasoning_tokens = 0u64;
        let mut tc_acc: std::collections::BTreeMap<usize, ToolCall> = std::collections::BTreeMap::new();
        let mut tc_last_progress: std::collections::BTreeMap<usize, usize> = std::collections::BTreeMap::new();
        let mut line_buf = String::with_capacity(4096);

        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            match std::str::from_utf8(&chunk) {
                Ok(s) => line_buf.push_str(s),
                Err(_) => line_buf.push_str(&String::from_utf8_lossy(&chunk)),
            }
            let mut start = 0usize;
            while let Some(rel) = line_buf[start..].find('\n') {
                let raw_line = &line_buf[start..start + rel];
                start += rel + 1;
                let line = raw_line.trim();
                let Some(rest) = line.strip_prefix("data:") else {
                    continue;
                };
                let data = rest.trim();
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }
                if let Ok(parsed) = serde_json::from_str::<SseChunk<'_>>(data) {
                    if let Some(u) = parsed.usage {
                        if let Some(pt) = u.prompt_tokens {
                            prompt_tokens = pt;
                        }
                        if let Some(ct) = u.completion_tokens {
                            completion_tokens = ct;
                        }
                        if let Some(cached) = u
                            .prompt_tokens_details
                            .and_then(|d| d.cached_tokens)
                            .or(u.cached_prompt_tokens)
                        {
                            cached_prompt_tokens = cached;
                        }
                        if let Some(rtok) = u
                            .completion_tokens_details
                            .and_then(|d| d.reasoning_tokens)
                            .or(u.reasoning_tokens)
                        {
                            reasoning_tokens = rtok;
                        }
                    }
                    if let Some(d) = parsed
                        .choices
                        .and_then(|mut c| if c.is_empty() { None } else { Some(c.swap_remove(0)) })
                        .and_then(|c| c.delta)
                    {
                        if let Some(r) = d.reasoning_content.or(d.reasoning) {
                            if !r.is_empty() {
                                reasoning.push_str(&r);
                                for ev in parser.feed_reasoning(&r) {
                                    self.dispatch_parsed(
                                        ev,
                                        &tx,
                                        &mut tir_hops,
                                        &mut kv_rollbacks,
                                        &mut kv_tokens_reclaimed,
                                        &mut kv_folds,
                                        &mut kv_tokens_saved,
                                    );
                                }
                                let _ = tx.send(StreamEvent::ReasoningDelta {
                                    text: r.into_owned(),
                                });
                            }
                        }
                        if let Some(c) = d.content {
                            if !c.is_empty() {
                                content.push_str(&c);
                                let _ = tx.send(StreamEvent::ContentDelta {
                                    text: c.into_owned(),
                                });
                            }
                        }
                        if let Some(arr) = d.tool_calls {
                            for (fallback_idx, item) in arr.into_iter().enumerate() {
                                let idx = item.index.unwrap_or(fallback_idx);
                                let entry = tc_acc.entry(idx).or_insert_with(|| ToolCall {
                                    id: String::new(),
                                    name: String::new(),
                                    arguments: String::new(),
                                });
                                if let Some(id) = item.id {
                                    if !id.is_empty() {
                                        entry.id = id.into_owned();
                                    }
                                }
                                if let Some(func) = item.function {
                                    if let Some(name) = func.name {
                                        let was_empty = entry.name.is_empty();
                                        entry.name.push_str(&name);
                                        if was_empty && !entry.name.is_empty() {
                                            tc_last_progress.insert(idx, 0);
                                            let _ = tx.send(StreamEvent::ToolCallProgress {
                                                tool: entry.name.clone(),
                                                bytes: 0,
                                            });
                                        }
                                    }
                                    if let Some(args) = func.arguments {
                                        entry.arguments.push_str(&args);
                                        let last = *tc_last_progress.get(&idx).unwrap_or(&0);
                                        if !entry.name.is_empty()
                                            && entry.arguments.len().saturating_sub(last) >= 256
                                        {
                                            tc_last_progress.insert(idx, entry.arguments.len());
                                            let _ = tx.send(StreamEvent::ToolCallProgress {
                                                tool: entry.name.clone(),
                                                bytes: entry.arguments.len(),
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if start > 0 {
                line_buf.drain(..start);
            }
        }

        for ev in parser.flush() {
            self.dispatch_parsed(ev, &tx, &mut tir_hops, &mut kv_rollbacks, &mut kv_tokens_reclaimed, &mut kv_folds, &mut kv_tokens_saved);
        }

        let tool_calls: Vec<ToolCall> = tc_acc
            .into_values()
            .filter(|tc| !tc.name.is_empty())
            .collect();
        let elapsed_s = t_start.elapsed().as_secs_f64().max(0.001);
        let decode_tok_s = if completion_tokens > 0 {
            completion_tokens as f64 / elapsed_s
        } else {
            0.0
        };

        let final_reasoning_tokens = if reasoning_tokens > 0 {
            reasoning_tokens
        } else if !reasoning.is_empty() {
            (reasoning.len() as u64).div_ceil(4)
        } else {
            0
        };

        Ok(TurnCompletion {
            content,
            reasoning,
            tool_calls,
            prompt_tokens,
            completion_tokens,
            cached_prompt_tokens,
            reasoning_tokens: final_reasoning_tokens,
            decode_tok_s,
            tir_hops,
            kv_rollbacks,
            kv_tokens_reclaimed,
            kv_folds,
            kv_tokens_saved,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_parsed(
        &self,
        ev: StreamEvent,
        tx: &UnboundedSender<StreamEvent>,
        tir_hops: &mut Vec<TirHopRecord>,
        kv_rollbacks: &mut u32,
        kv_tokens_reclaimed: &mut u64,
        kv_folds: &mut u32,
        kv_tokens_saved: &mut u64,
    ) {
        match &ev {
            StreamEvent::TirHop {
                tool,
                summary,
                output_preview: _,
                latency_ms,
                ok,
            } => {
                tir_hops.push(TirHopRecord {
                    tool: tool.clone(),
                    summary: summary.clone(),
                    latency_ms: *latency_ms,
                    ok: *ok,
                });
            }
            StreamEvent::KvRollback {
                tokens_reclaimed,
                ..
            } => {
                *kv_rollbacks += 1;
                *kv_tokens_reclaimed += tokens_reclaimed;
            }
            StreamEvent::KvFold {
                hops_compressed: _,
                tokens_saved,
            } => {
                *kv_folds += 1;
                *kv_tokens_saved += tokens_saved;
            }
            _ => {}
        }
        let _ = tx.send(ev);
    }
}

// ---------------------------------------------------------------------------
// Hindsight Memory Client & SOUL/MEMORY/USER Files
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HindsightStatus {
    pub url: String,
    pub bank: String,
    pub auto_retain: bool,
    pub healthy: bool,
    pub database: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MemorySnapshot {
    pub soul: String,
    pub memory: String,
    pub user: String,
    pub data_dir: String,
    pub hindsight: HindsightStatus,
}

#[derive(Clone)]
pub struct HindsightClient {
    http: reqwest::Client,
    pub base_url: String,
    pub bank: String,
    pub auto_retain: bool,
}

impl HindsightClient {
    pub fn new(config: &ModestyConfig) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .tcp_nodelay(true)
            .pool_max_idle_per_host(2)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            http,
            base_url: config.hindsight_url.trim_end_matches('/').to_string(),
            bank: config.hindsight_bank.clone(),
            auto_retain: config.hindsight_auto_retain,
        }
    }

    pub fn with_bank(&self, bank: &str) -> Self {
        let trimmed = bank.trim();
        let mut cloned = self.clone();
        if !trimmed.is_empty() {
            cloned.bank = trimmed.to_string();
        }
        cloned
    }

    pub async fn status(&self) -> HindsightStatus {
        let mut st = HindsightStatus {
            url: self.base_url.clone(),
            bank: self.bank.clone(),
            auto_retain: self.auto_retain,
            healthy: false,
            database: String::new(),
        };
        let url = format!("{}/health", self.base_url);
        if let Ok(resp) = self
            .http
            .get(&url)
            .timeout(std::time::Duration::from_secs(2))
            .send()
            .await
        {
            if let Ok(v) = resp.json::<Value>().await {
                st.healthy = v.get("status").and_then(|x| x.as_str()) == Some("healthy");
                st.database = v
                    .get("database")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
            }
        }
        st
    }

    pub async fn recall(&self, query: &str, budget: &str, max_tokens: u32) -> Result<String> {
        let url = format!(
            "{}/v1/default/banks/{}/memories/recall",
            self.base_url, self.bank
        );
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "query": query,
                "budget": budget,
                "max_tokens": max_tokens,
            }))
            .send()
            .await
            .context("Hindsight recall request failed")?;
        if !resp.status().is_success() {
            let code = resp.status();
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("Hindsight recall HTTP {code}: {body}");
        }
        let v: Value = resp.json().await?;
        let mut lines = Vec::new();
        if let Some(arr) = v.get("results").and_then(|x| x.as_array()) {
            for (i, item) in arr.iter().take(12).enumerate() {
                let text = item.get("text").and_then(|x| x.as_str()).unwrap_or("").trim();
                if text.is_empty() {
                    continue;
                }
                let kind = item.get("type").and_then(|x| x.as_str()).unwrap_or("memory");
                lines.push(format!("{}. [{}] {}", i + 1, kind, text));
            }
        }
        if lines.is_empty() {
            Ok("No matching Hindsight memories found.".to_string())
        } else {
            Ok(lines.join("\n"))
        }
    }

    pub async fn retain(
        &self,
        content: &str,
        context: Option<&str>,
        document_id: Option<&str>,
    ) -> Result<String> {
        let url = format!("{}/v1/default/banks/{}/memories", self.base_url, self.bank);
        let mut item = json!({
            "content": content,
            "timestamp": Utc::now().to_rfc3339(),
            "tags": ["modesty"],
        });
        if let Some(ctx) = context {
            if !ctx.trim().is_empty() {
                item["context"] = json!(ctx.trim());
            }
        }
        if let Some(doc_id) = document_id {
            if !doc_id.trim().is_empty() {
                item["document_id"] = json!(doc_id.trim());
            }
        }
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "items": [item],
                "async": true,
            }))
            .send()
            .await
            .context("Hindsight retain request failed")?;
        if !resp.status().is_success() {
            let code = resp.status();
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("Hindsight retain HTTP {code}: {body}");
        }
        Ok(format!("Retained to Hindsight bank '{}'.", self.bank))
    }

    pub async fn reflect(&self, query: &str, budget: &str) -> Result<String> {
        let url = format!("{}/v1/default/banks/{}/reflect", self.base_url, self.bank);
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "query": query,
                "budget": budget,
            }))
            .send()
            .await
            .context("Hindsight reflect request failed")?;
        if !resp.status().is_success() {
            let code = resp.status();
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("Hindsight reflect HTTP {code}: {body}");
        }
        let v: Value = resp.json().await?;
        let text = v
            .get("text")
            .or_else(|| v.get("answer"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| v.to_string());
        Ok(text)
    }
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

pub struct ModestyRuntime {
    pub config: ModestyConfig,
    pub live_system_prompt: RwLock<String>,
    pub live_model: RwLock<String>,
    pub live_thinking_level: RwLock<ThinkingLevel>,
    pub live_scope: RwLock<Option<String>>,
    pub sentinel_tx: broadcast::Sender<SentinelCase>,
    pub basalt: BasaltClient,
    pub hindsight: HindsightClient,
    pub sessions: Arc<SessionStore>,
    pub effects: Arc<EffectEngine>,
    pub rsi: Arc<RsiStore>,
    pub vault: Arc<RwLock<SecretVault>>,
    pub redactor: Arc<std::sync::RwLock<SecretRedactor>>,
    pub plugins: Arc<Mutex<PluginRegistry>>,
    vault_mtime: Mutex<Option<SystemTime>>,
}

impl ModestyRuntime {
    pub fn init(config: ModestyConfig, vault: SecretVault) -> Result<Arc<Self>> {
        let data_dir = ModestyConfig::expand_path(&config.data_dir);
        std::fs::create_dir_all(&data_dir)?;
        let store = SessionStore::open(&data_dir.join("sessions.db"))?;
        let audit = Arc::new(
            AuditLog::open(data_dir.join("audit.db"))
                .unwrap_or_else(|_| AuditLog::in_memory().expect("audit in-memory")),
        );
        let redactor = Arc::new(std::sync::RwLock::new(vault.redactor()));
        let backup_root = Some(data_dir.join("backups"));
        let effects = EffectEngine::new(
            config.policy.clone(),
            audit,
            redactor.clone(),
            backup_root,
        );
        if config.auto_approve {
            effects.set_auto_approve(true);
        }
        let rsi = RsiStore::open(data_dir.join("rsi.db"))
            .unwrap_or_else(|_| RsiStore::in_memory().expect("rsi in-memory"));
        let plugins = PluginRegistry::new();
        let initial_prompt = config.effective_system_prompt();
        let initial_model = config.model.clone();
        let initial_thinking = config.thinking_level;
        let hindsight = HindsightClient::new(&config);
        let (sentinel_tx, _) = broadcast::channel(64);
        let initial_vault_mtime = std::fs::metadata(data_dir.join("vault.enc"))
            .ok()
            .and_then(|m| m.modified().ok());
        let runtime = Arc::new(Self {
            basalt: BasaltClient::new(&config),
            hindsight,
            live_system_prompt: RwLock::new(initial_prompt),
            live_model: RwLock::new(initial_model),
            live_thinking_level: RwLock::new(initial_thinking),
            live_scope: RwLock::new(None),
            sentinel_tx,
            config,
            sessions: Arc::new(store),
            effects: Arc::new(effects),
            rsi: Arc::new(rsi),
            vault: Arc::new(RwLock::new(vault)),
            redactor,
            plugins: Arc::new(Mutex::new(plugins)),
            vault_mtime: Mutex::new(initial_vault_mtime),
        });
        Ok(runtime)
    }

    pub fn scopes(&self) -> ScopesFile {
        ScopesFile::load_or_default(&self.data_dir_path())
    }

    pub async fn active_scope_name(&self, session_id: Option<&str>) -> Option<String> {
        if let Some(sid) = session_id {
            if let Ok(Some(s)) = self.sessions.get_session_scope(sid).await {
                return Some(s);
            }
        }
        self.live_scope.read().await.clone()
    }

    pub async fn resolve_scope(&self, session_id: Option<&str>) -> Option<ScopeDefinition> {
        let name = self.active_scope_name(session_id).await?;
        let file = self.scopes();
        file.get(&name).cloned()
    }

    pub async fn set_active_scope(
        &self,
        scope: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<Option<ScopeDefinition>> {
        let cleaned = scope
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let resolved = match cleaned.as_deref() {
            None | Some("default") => None,
            Some(name) => {
                let file = self.scopes();
                let def = file
                    .get(name)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("unknown scope: {}", name))?;
                Some(def)
            }
        };
        let stored_name = resolved.as_ref().map(|d| d.name.clone());
        *self.live_scope.write().await = stored_name.clone();
        if let Some(sid) = session_id {
            if !sid.trim().is_empty() {
                let _ = self
                    .sessions
                    .set_session_scope(sid, stored_name.as_deref())
                    .await?;
            }
        }
        Ok(resolved)
    }

    pub fn hindsight_for_scope(&self, scope: Option<&ScopeDefinition>) -> HindsightClient {
        match scope {
            Some(def) if !def.hindsight_bank.trim().is_empty() => {
                self.hindsight.with_bank(&def.hindsight_bank)
            }
            _ => self.hindsight.clone(),
        }
    }

    pub async fn list_sentinel_cases(&self, status_filter: Option<&str>) -> Result<Vec<SentinelCase>> {
        self.sessions.list_sentinel_cases(status_filter).await
    }

    /// Ingest a sentinel anomaly case with 15-min hash deduplication.
    /// HARD INVARIANT: never mutates host files or auto-applies diffs on ingest.
    pub async fn ingest_sentinel_case(&self, input: NewSentinelCase) -> Result<(SentinelCase, bool)> {
        let (case, created) = self.sessions.upsert_sentinel_case(input).await?;
        if created || case.status == "open" {
            let _ = self.sentinel_tx.send(case.clone());
        }
        Ok((case, created))
    }

    /// Resolve a sentinel case ("approved" or "dismissed").
    /// On "approved", if `diff` and `repo_path` are present, safely applies via `modesty-effects`
    /// (with backup snapshot + SHA-256 hash-chained audit record).
    pub async fn resolve_sentinel_case(&self, id: &str, action: &str) -> Result<SentinelCase> {
        let norm = action.trim().to_ascii_lowercase();
        if norm != "approved" && norm != "dismissed" {
            anyhow::bail!("invalid sentinel action '{action}': expected 'approved' or 'dismissed'");
        }
        let existing = self
            .sessions
            .get_sentinel_case(id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("sentinel case not found: {}", id))?;
        let note = if norm == "approved" {
            match (
                existing.repo_path.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                existing.diff.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            ) {
                (Some(repo_dir), Some(diff)) => {
                    let req = EffectRequest::ApplyVerifiedDiff {
                        repo_dir: repo_dir.to_string(),
                        diff: diff.to_string(),
                        verified_badge: true,
                    };
                    let outcome = self
                        .effects
                        .execute(&format!("sentinel-{}", existing.id), &req, "sentinel_approved")
                        .await;
                    if !outcome.ok {
                        anyhow::bail!("failed to apply sentinel diff: {}", outcome.output);
                    }
                    outcome.output
                }
                _ => {
                    self.effects.record_custom_audit(
                        &format!("sentinel-{}", existing.id),
                        "sentinel_approve",
                        &format!("Approved sentinel case '{}' (no diff attached)", existing.title),
                        "sentinel_approved",
                        true,
                        "approved without disk mutation",
                    );
                    "Approved (no diff attached)".to_string()
                }
            }
        } else {
            self.effects.record_custom_audit(
                &format!("sentinel-{}", existing.id),
                "sentinel_dismiss",
                &format!("Dismissed sentinel case '{}'", existing.title),
                "sentinel_dismissed",
                true,
                "dismissed by user",
            );
            "Dismissed by user".to_string()
        };

        let updated = self
            .sessions
            .update_sentinel_case_status(id, &norm, Some(&note))
            .await?
            .ok_or_else(|| anyhow::anyhow!("sentinel case not found: {}", id))?;
        let _ = self.sentinel_tx.send(updated.clone());
        Ok(updated)
    }

    pub fn morning_desk_snapshot(&self) -> MorningDeskSnapshot {
        load_morning_desk(&self.data_dir_path())
    }

    pub fn toggle_frontier_queue_item(
        &self,
        target_id: &str,
        included: Option<bool>,
    ) -> Result<FrontierQueueItem> {
        toggle_frontier_queue_item(&self.data_dir_path(), target_id, included)
    }

    /// Fan out `k` (default 4, clamped 2..=4) concurrent speculative branches across Basalt slots
    /// with distinct `X-Basalt-Session` headers and temperatures `(0.0, 0.35, 0.65, 0.85)`.
    /// Streams `SpeculateEvent` updates and returns the highest-scoring winning branch.
    pub async fn speculate_k_branches(
        self: &Arc<Self>,
        session_id: Option<&str>,
        prompt: &str,
        k: usize,
        tx: UnboundedSender<SpeculateEvent>,
    ) -> Result<SpeculateLaneResult> {
        const TEMPS: [f32; 4] = [0.0, 0.35, 0.65, 0.85];
        const LABELS: [&str; 4] = ["Ghost A", "Ghost B", "Ghost C", "Ghost D"];

        let lane_count = if k == 0 { 4 } else { k.clamp(2, 4) };
        let run_id = Uuid::new_v4().to_string();
        let active_model = self.active_model().await;
        let active_thinking = self.active_thinking_level().await;
        let active_scope = self.resolve_scope(session_id).await;
        let scope_name = active_scope.as_ref().map(|s| s.name.clone());
        let frozen_sys_prompt = self
            .compose_system_prompt_for_scope(active_scope.as_ref())
            .await;

        let mut base_messages = vec![ChatMessage {
            role: "system".to_string(),
            content: frozen_sys_prompt,
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
        }];
        if let Some(sid) = session_id {
            if let Ok(mut history) = self.sessions.get_messages(sid).await {
                fold_completed_turns_history(&mut history);
                base_messages.extend(history);
            }
        }
        base_messages.push(ChatMessage {
            role: "user".to_string(),
            content: prompt.to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
        });
        let shared_messages = Arc::new(base_messages);
        let shared_tools = Arc::new(self.all_tool_specs().await);
        let t_all = Instant::now();

        let mut handles = Vec::with_capacity(lane_count);
        for lane in 0..lane_count {
            let rt = Arc::clone(self);
            let model = active_model.clone();
            let msgs = Arc::clone(&shared_messages);
            let tools = Arc::clone(&shared_tools);
            let scope = scope_name.clone();
            let spec_tx = tx.clone();
            let temp = TEMPS[lane];
            let label = LABELS[lane].to_string();
            let sess_hdr = format!("spec-{}-lane-{}", &run_id[..8], lane);

            handles.push(tokio::spawn(async move {
                let t_lane = Instant::now();
                let _ = spec_tx.send(SpeculateEvent::LaneStart {
                    lane,
                    label: label.clone(),
                    temperature: temp,
                    session_header: sess_hdr.clone(),
                });

                let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
                let fwd_tx = spec_tx.clone();
                let fwd_label = label.clone();
                let fwd_handle = tokio::spawn(async move {
                    let mut hops = 0usize;
                    let mut errs = 0usize;
                    let mut preview = String::new();
                    let mut last_sent_len = 0usize;
                    while let Some(ev) = ev_rx.recv().await {
                        match ev {
                            StreamEvent::TirHop { ok, tool, summary, .. } => {
                                hops += 1;
                                if !ok {
                                    errs += 1;
                                }
                                let _ = fwd_tx.send(SpeculateEvent::LaneUpdate {
                                    lane,
                                    label: fwd_label.clone(),
                                    status: "running".to_string(),
                                    delta_preview: format!("[{tool}] {summary}"),
                                    tir_hops: hops,
                                    tir_errors: errs,
                                    decode_tok_s: 0.0,
                                    verified_pass: false,
                                });
                            }
                            StreamEvent::ContentDelta { text } => {
                                preview.push_str(&text);
                                if preview.len().saturating_sub(last_sent_len) >= 160 {
                                    last_sent_len = preview.len();
                                    let tail: String = preview.chars().take(160).collect();
                                    let _ = fwd_tx.send(SpeculateEvent::LaneUpdate {
                                        lane,
                                        label: fwd_label.clone(),
                                        status: "running".to_string(),
                                        delta_preview: tail,
                                        tir_hops: hops,
                                        tir_errors: errs,
                                        decode_tok_s: 0.0,
                                        verified_pass: preview.contains("VERIFIED PASS"),
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                });

                let opts = BasaltRequestOptions {
                    scope,
                    session_header: Some(sess_hdr),
                    temperature: Some(temp),
                };
                let res = rt
                    .basalt
                    .stream_chat_with_options(&model, active_thinking, &msgs, &tools, &opts, ev_tx)
                    .await;
                let _ = fwd_handle.await;
                let elapsed_ms = t_lane.elapsed().as_millis() as u64;

                let lane_result = match res {
                    Ok(comp) => {
                        let tir_hops = comp.tir_hops.len();
                        let tir_errors = comp.tir_hops.iter().filter(|h| !h.ok).count();
                        let (score, verified_pass, reason) = score_speculate_lane(
                            &comp.content,
                            &comp.reasoning,
                            &comp.tir_hops,
                            true,
                            temp,
                        );
                        let diff_preview = extract_unified_diff(&comp.content);
                        let status = if verified_pass { "passed" } else { "completed" }.to_string();
                        let _ = spec_tx.send(SpeculateEvent::LaneUpdate {
                            lane,
                            label: label.clone(),
                            status: status.clone(),
                            delta_preview: reason.clone(),
                            tir_hops,
                            tir_errors,
                            decode_tok_s: comp.decode_tok_s,
                            verified_pass,
                        });
                        SpeculateLaneResult {
                            lane,
                            label,
                            temperature: temp,
                            status,
                            verified_pass,
                            score,
                            tir_hops,
                            tir_errors,
                            decode_tok_s: comp.decode_tok_s,
                            elapsed_ms,
                            content: comp.content,
                            reasoning: comp.reasoning,
                            diff_preview,
                            reason,
                        }
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        let _ = spec_tx.send(SpeculateEvent::LaneUpdate {
                            lane,
                            label: label.clone(),
                            status: "error".to_string(),
                            delta_preview: msg.clone(),
                            tir_hops: 0,
                            tir_errors: 1,
                            decode_tok_s: 0.0,
                            verified_pass: false,
                        });
                        SpeculateLaneResult {
                            lane,
                            label,
                            temperature: temp,
                            status: "error".to_string(),
                            verified_pass: false,
                            score: -1000.0,
                            tir_hops: 0,
                            tir_errors: 1,
                            decode_tok_s: 0.0,
                            elapsed_ms,
                            content: String::new(),
                            reasoning: String::new(),
                            diff_preview: None,
                            reason: msg,
                        }
                    }
                };
                lane_result
            }));
        }

        let joined = futures_util::future::join_all(handles).await;
        let mut lanes: Vec<SpeculateLaneResult> = joined
            .into_iter()
            .filter_map(|r| r.ok())
            .collect();
        lanes.sort_by_key(|l| l.lane);

        if lanes.is_empty() {
            anyhow::bail!("speculative tournament produced no lane results");
        }

        let winner_idx = lanes
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| {
                a.score
                    .partial_cmp(&b.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(i, _)| i)
            .unwrap_or(0);

        for (i, lane) in lanes.iter_mut().enumerate() {
            if i == winner_idx {
                if lane.status != "error" {
                    lane.status = "winner".to_string();
                }
            } else if lane.status != "error" {
                lane.status = "folded".to_string();
            }
        }

        let winner = lanes[winner_idx].clone();
        let winner_lane = winner.lane;
        let _ = tx.send(SpeculateEvent::SpeculateDone {
            winner_lane,
            winner: winner.clone(),
            lanes,
            elapsed_ms: t_all.elapsed().as_millis() as u64,
        });
        Ok(winner)
    }

    pub async fn active_model(&self) -> String {
        self.live_model.read().await.clone()
    }

    pub async fn set_model(&self, model: &str) {
        let trimmed = model.trim();
        if !trimmed.is_empty() {
            *self.live_model.write().await = trimmed.to_string();
        }
    }

    pub async fn active_thinking_level(&self) -> ThinkingLevel {
        *self.live_thinking_level.read().await
    }

    pub async fn set_thinking_level(&self, level: ThinkingLevel) {
        *self.live_thinking_level.write().await = level;
    }

    pub async fn list_models(&self) -> Vec<ModelInfo> {
        let cur = self.active_model().await;
        self.basalt.fetch_models(&cur).await
    }

    pub fn scrub(&self, text: &str) -> String {
        if let Ok(r) = self.redactor.read() {
            r.scrub(text)
        } else {
            text.to_string()
        }
    }

    pub async fn sync_redactor(&self) {
        let fresh = self.vault.read().await.redactor();
        if let Ok(mut guard) = self.redactor.write() {
            *guard = fresh;
        }
        let mtime = std::fs::metadata(self.data_dir_path().join("vault.enc"))
            .ok()
            .and_then(|m| m.modified().ok());
        *self.vault_mtime.lock().await = mtime;
    }

    pub fn data_dir_path(&self) -> PathBuf {
        ModestyConfig::expand_path(&self.config.data_dir)
    }

    fn read_memory_file(&self, filename: &str) -> String {
        let path = self.data_dir_path().join(filename);
        std::fs::read_to_string(path).unwrap_or_default()
    }

    pub fn write_memory_file(&self, filename: &str, content: &str) -> Result<PathBuf> {
        let allowed = matches!(filename, "SOUL.md" | "MEMORY.md" | "USER.md");
        if !allowed {
            anyhow::bail!("unsupported memory file: {filename} (allowed: SOUL.md, MEMORY.md, USER.md)");
        }
        if content.len() > 32 * 1024 {
            anyhow::bail!("memory file exceeds 32KB limit");
        }
        let dir = self.data_dir_path();
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(filename);
        std::fs::write(&path, content)?;
        Ok(path)
    }

    pub async fn memory_snapshot(&self) -> MemorySnapshot {
        MemorySnapshot {
            soul: self.read_memory_file("SOUL.md"),
            memory: self.read_memory_file("MEMORY.md"),
            user: self.read_memory_file("USER.md"),
            data_dir: self.data_dir_path().to_string_lossy().to_string(),
            hindsight: self.hindsight.status().await,
        }
    }

    /// Build the full system prompt hot-loaded with SOUL.md, USER.md, and MEMORY.md.
    /// Kept deterministic across turns of a session to preserve Basalt's KV prefix cache.
    pub async fn compose_system_prompt(&self) -> String {
        self.compose_system_prompt_for_scope(None).await
    }

    pub async fn compose_system_prompt_for_scope(&self, scope: Option<&ScopeDefinition>) -> String {
        let base = self.live_system_prompt.read().await.clone();
        let mut sections = vec![base];
        let soul = self.read_memory_file("SOUL.md");
        if !soul.trim().is_empty() {
            sections.push(format!("## Soul & Voice (`~/.modesty/SOUL.md`)\n{}", soul.trim()));
        }
        let user = self.read_memory_file("USER.md");
        if !user.trim().is_empty() {
            sections.push(format!("## User Profile (`~/.modesty/USER.md`)\n{}", user.trim()));
        }
        let memory = self.read_memory_file("MEMORY.md");
        if !memory.trim().is_empty() {
            sections.push(format!(
                "## Persistent Memory (`~/.modesty/MEMORY.md`)\n{}",
                memory.trim()
            ));
        }
        let hs_bank = scope
            .map(|s| s.hindsight_bank.as_str())
            .filter(|b| !b.trim().is_empty())
            .unwrap_or(&self.hindsight.bank);
        if let Some(sc) = scope {
            let mut scope_note = format!(
                "## Active Sovereign Scope: `{}` ({})\n- Hindsight bank: `{}`\n- RSI training export: {}",
                sc.name,
                sc.label,
                hs_bank,
                if sc.no_rsi_export { "LOCKED (no_rsi_export=true)" } else { "enabled" }
            );
            if !sc.allowed_roots.is_empty() {
                scope_note.push_str(&format!("\n- Allowed roots: {}", sc.allowed_roots.join(", ")));
            }
            if !sc.denied_subpaths.is_empty() {
                scope_note.push_str(&format!("\n- Denied subpaths: {}", sc.denied_subpaths.join(", ")));
            }
            sections.push(scope_note);
        }
        sections.push(format!(
            "## Memory & Device Integrations\n\
             - Hindsight long-term memory is active on `{}` (bank `{}`): use Basalt native `kb_recall` or `hindsight_recall` / `hindsight_reflect` to look up past facts, and `hindsight_retain` or `memory_update` to save durable facts.\n\
             - Any configured `mcp__*` plugin tools are exposed directly as outer tools.",
            self.hindsight.base_url, hs_bank
        ));
        sections.join("\n\n")
    }

    pub async fn create_session(&self) -> String {
        self.sessions
            .create_session("New session")
            .await
            .unwrap_or_else(|_| Uuid::new_v4().to_string())
    }

    pub async fn reload_vault_from_disk(&self) {
        let dir = ModestyConfig::expand_path(&self.config.data_dir);
        let current_mtime = std::fs::metadata(dir.join("vault.enc"))
            .ok()
            .and_then(|m| m.modified().ok());
        {
            let cached = self.vault_mtime.lock().await;
            if current_mtime.is_some() && *cached == current_mtime {
                return;
            }
        }
        if let Ok(fresh) = SecretVault::open_or_create_auto(&dir, None) {
            let fresh_redactor = fresh.redactor();
            {
                let mut guard = self.vault.write().await;
                *guard = fresh;
            }
            if let Ok(mut rg) = self.redactor.write() {
                *rg = fresh_redactor;
            }
            *self.vault_mtime.lock().await = current_mtime;
        }
    }

    pub fn builtin_tool_specs_ref() -> &'static [Value] {
        static SPECS: OnceLock<Vec<Value>> = OnceLock::new();
        SPECS.get_or_init(|| {
            vec![
                json!({
                    "type": "function",
                    "function": {
                        "name": "apply_verified_diff",
                        "description": "Apply a unified diff (ideally from Basalt TIR sandbox_diff with VERIFIED PASS) to the real workspace.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "repo_dir": {"type": "string", "description": "Workspace repo directory"},
                                "diff": {"type": "string", "description": "Unified diff text"},
                                "verified_badge": {"type": "boolean", "description": "True only if verified by TIR sandbox_test"}
                            },
                            "required": ["repo_dir", "diff"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "write_file",
                        "description": "Create or overwrite an entire file in the real workspace. For modifying existing files, prefer `edit_file`.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string"},
                                "content": {"type": "string"}
                            },
                            "required": ["path", "content"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "edit_file",
                        "description": "Surgical search-and-replace inside an existing file (replaces first exact occurrence of old_str with new_str). Much faster and more token-efficient than write_file.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string"},
                                "old_str": {"type": "string", "description": "Exact existing snippet to replace"},
                                "new_str": {"type": "string", "description": "Replacement text"}
                            },
                            "required": ["path", "old_str", "new_str"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "read_file",
                        "description": "Read a file or line range (transparently accelerated in-GPU by Basalt TIR when inside the workspace).",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string"},
                                "offset": {"type": "integer", "description": "1-based start line"},
                                "limit": {"type": "integer", "description": "Max lines to read"}
                            },
                            "required": ["path"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "search_files",
                        "description": "Search workspace files by regex pattern or filename glob (transparently accelerated in-GPU by Basalt TIR).",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "pattern": {"type": "string"},
                                "path": {"type": "string"},
                                "glob": {"type": "string"},
                                "target": {"type": "string", "enum": ["content", "files"]},
                                "ignore_case": {"type": "boolean"}
                            }
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "terminal",
                        "description": "Run a shell command in the workspace. Read-only commands (ls, find, cat, head, tail, rg, grep, git status/diff/log) are transparently intercepted in-GPU by Basalt TIR; mutating commands and tests run in the workspace.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "command": {"type": "string"},
                                "workdir": {"type": "string"},
                                "cwd": {"type": "string"},
                                "timeout_secs": {"type": "integer"}
                            },
                            "required": ["command"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "self_rebuild",
                        "description": "Verify, test (node --check + cargo test --offline), compile release binary, commit git checkpoint, and optionally hot-reload Modesty's own harness (~/modesty or $MODESTY_REPO_DIR) with automatic rollback if health check fails.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "commit_message": {"type": "string", "description": "Short git commit message describing the self-modification"},
                                "restart": {"type": "boolean", "description": "Restart modesty.service after verified build (with auto-rollback on health failure)"},
                                "ui_only": {"type": "boolean", "description": "Set true when only desktop/renderer/* files changed to skip Rust recompile"}
                            },
                            "required": ["commit_message"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "file_attach",
                        "description": "Attach a local file to the current turn so it can be shown/downloaded in the chat. Validates the file exists and reports its name and size. Use this to deliver a report, page, or artifact as a file attachment instead of pasting raw content.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string", "description": "Absolute or workspace-relative path to the file to attach"},
                                "label": {"type": "string", "description": "Optional short label shown alongside the attachment"}
                            },
                            "required": ["path"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "web_search",
                        "description": "Search the public web for current or external information. Returns result titles, URLs, and snippets. Use web_fetch afterwards to read a promising result in full.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "query": {"type": "string", "description": "Search query"},
                                "count": {"type": "integer", "description": "Max results to return (1-10, default 5)"}
                            },
                            "required": ["query"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "web_fetch",
                        "description": "Fetch an http(s) URL and return its readable text (HTML pages are stripped to text and capped). Use to read articles, docs, and pages found via web_search.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "url": {"type": "string", "description": "The http(s) URL to fetch"}
                            },
                            "required": ["url"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "plan_set",
                        "description": "Save the steps of this session's plan (created with /plan). Steps are short imperative strings in execution order. Replaces any existing steps. In plan drafting, call this first and present the steps; do not execute them until Jeff approves with /plan go.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "steps": {"type": "array", "items": {"type": "string"}, "description": "The plan steps in order"}
                            },
                            "required": ["steps"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "plan_step",
                        "description": "Update one step of this session's plan while executing it. step is 1-based. Call with status active when you start a step and done when you finish it; skipped when it cannot be done.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "step": {"type": "integer", "description": "1-based step number"},
                                "status": {"type": "string", "enum": ["pending", "active", "done", "skipped"]}
                            },
                            "required": ["step", "status"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "goal_update",
                        "description": "Append a brief progress note to Jeff's active goal (set with /goal). Use when work meaningfully advances the goal. Only Jeff closes a goal.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "note": {"type": "string", "description": "One-line progress note"}
                            },
                            "required": ["note"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "memory_update",
                        "description": "Update Modesty's durable local memory files (~/.modesty/MEMORY.md, USER.md, or SOUL.md). Use append for adding a new fact or replace to rewrite cleanly. Never write raw secrets or API keys.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "file": {"type": "string", "enum": ["MEMORY.md", "USER.md", "SOUL.md"]},
                                "mode": {"type": "string", "enum": ["append", "replace"]},
                                "content": {"type": "string", "description": "Text to append or full replacement content"}
                            },
                            "required": ["file", "mode", "content"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "hindsight_recall",
                        "description": "Search long-term memories in Hindsight (shared across Hermes and Modesty).",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "query": {"type": "string"},
                                "budget": {"type": "string", "enum": ["low", "mid", "high"]}
                            },
                            "required": ["query"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "hindsight_retain",
                        "description": "Store an important fact, decision, or preference into Hindsight long-term memory.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "content": {"type": "string"},
                                "context": {"type": "string"}
                            },
                            "required": ["content"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "hindsight_reflect",
                        "description": "Synthesize a reasoned answer from Hindsight long-term memories.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "query": {"type": "string"},
                                "budget": {"type": "string", "enum": ["low", "mid", "high"]}
                            },
                            "required": ["query"]
                        }
                    }
                }),
            ]
        })
    }

    pub fn builtin_tool_specs() -> Vec<Value> {
        Self::builtin_tool_specs_ref().to_vec()
    }

    pub async fn all_tool_specs(&self) -> Vec<Value> {
        let mut specs = Self::builtin_tool_specs();
        let plugins = self.plugins.lock().await;
        specs.extend(plugins.openai_tool_specs());
        specs
    }

    async fn all_tool_specs_cow(&self) -> Cow<'static, [Value]> {
        let plugin_specs = {
            let plugins = self.plugins.lock().await;
            plugins.openai_tool_specs()
        };
        if plugin_specs.is_empty() {
            Cow::Borrowed(Self::builtin_tool_specs_ref())
        } else {
            let mut specs = Self::builtin_tool_specs_ref().to_vec();
            specs.extend(plugin_specs);
            Cow::Owned(specs)
        }
    }

    fn tool_call_to_effect(&self, tc: &ToolCall) -> EffectRequest {
        let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
        match tc.name.as_str() {
            "apply_verified_diff" => {
                let repo_dir = args
                    .get("repo_dir")
                    .or_else(|| args.get("path"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(&self.config.cwd)
                    .to_string();
                let diff = args
                    .get("diff")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let verified_badge = args
                    .get("verified_badge")
                    .and_then(|v| v.as_bool())
                    .unwrap_or_else(|| diff.contains("VERIFIED PASS"));
                EffectRequest::ApplyVerifiedDiff {
                    repo_dir,
                    diff,
                    verified_badge,
                }
            }
            "write_file" => EffectRequest::WriteFile {
                path: args
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                content: args
                    .get("content")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
            },
            "edit_file" => EffectRequest::EditFile {
                path: args
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                old_str: args
                    .get("old_str")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                new_str: args
                    .get("new_str")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
            },
            "terminal" | "exec" => EffectRequest::ExecCommand {
                command: args
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                cwd: args
                    .get("workdir")
                    .or_else(|| args.get("cwd"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                timeout_secs: args.get("timeout_secs").and_then(|v| v.as_u64()),
            },
            "file_attach" => EffectRequest::FileAttach {
                path: ModestyConfig::expand_path(
                    args.get("path").and_then(|v| v.as_str()).unwrap_or(""),
                )
                .to_string_lossy()
                .to_string(),
                label: args
                    .get("label")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
            },
            "web_search" => EffectRequest::WebSearch {
                query: args
                    .get("query")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                count: args
                    .get("count")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(5) as u32,
            },
            "web_fetch" => EffectRequest::WebFetch {
                url: args
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
            },
            "self_rebuild" => EffectRequest::SelfRebuild {
                commit_message: args
                    .get("commit_message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("self-evolve: verified harness update")
                    .to_string(),
                restart: args
                    .get("restart")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
                ui_only: args
                    .get("ui_only")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            },
            other => {
                let mut parts = other.splitn(3, "__");
                let (plugin, tool) = match (parts.next(), parts.next(), parts.next()) {
                    (Some("mcp"), Some(p), Some(t)) => (p.to_string(), t.to_string()),
                    _ => ("external".to_string(), other.to_string()),
                };
                EffectRequest::PluginTool { plugin, tool, args }
            }
        }
    }

    async fn execute_effect_with_plugins(
        &self,
        session_id: &str,
        req: &EffectRequest,
        decision_label: &str,
    ) -> EffectOutcome {
        if let EffectRequest::PluginTool { plugin, tool, args } = req {
            let mut reg = self.plugins.lock().await;
            match reg.call_tool(plugin, tool, args.clone()).await {
                Ok(out) => {
                    let scrubbed = self.scrub(&out);
                    return EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: scrubbed,
                        audit_id: Uuid::new_v4().to_string(),
                    };
                }
                Err(e) => {
                    return EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: self.scrub(&e.to_string()),
                        audit_id: Uuid::new_v4().to_string(),
                    };
                }
            }
        }
        self.effects.execute(session_id, req, decision_label).await
    }


    // -----------------------------------------------------------------
    // Goals (/goal) and plans (/plan)
    // -----------------------------------------------------------------

    pub fn goal_path(&self) -> PathBuf {
        self.data_dir_path().join("goal.json")
    }

    pub fn load_goal(&self) -> Option<GoalState> {
        let raw = std::fs::read_to_string(self.goal_path()).ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub fn save_goal(&self, goal: &GoalState) -> Result<()> {
        let dir = self.data_dir_path();
        std::fs::create_dir_all(&dir)?;
        std::fs::write(self.goal_path(), serde_json::to_string_pretty(goal)?)?;
        Ok(())
    }

    pub fn plan_path(&self, session_id: &str) -> PathBuf {
        let safe: String = session_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.data_dir_path().join("plans").join(format!("{safe}.json"))
    }

    pub fn load_plan(&self, session_id: &str) -> Option<PlanState> {
        let raw = std::fs::read_to_string(self.plan_path(session_id)).ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub fn save_plan(&self, session_id: &str, plan: &PlanState) -> Result<()> {
        let path = self.plan_path(session_id);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(plan)?)?;
        Ok(())
    }

    pub fn clear_plan(&self, session_id: &str) {
        let _ = std::fs::remove_file(self.plan_path(session_id));
    }

    pub fn render_plan_checklist(plan: &PlanState) -> String {
        if plan.steps.is_empty() {
            return "(no steps yet)".to_string();
        }
        let mut out = String::new();
        for (i, s) in plan.steps.iter().enumerate() {
            let mark = match s.status.as_str() {
                "done" => "[x]",
                "active" => "[~]",
                "skipped" => "[-]",
                _ => "[ ]",
            };
            out.push_str(&format!("- {} {}. {}\n", mark, i + 1, s.text));
        }
        out.trim_end().to_string()
    }

    pub fn render_goal(&self) -> String {
        match self.load_goal() {
            None => "No goal set. Set one with /goal <text>.".to_string(),
            Some(g) => {
                let day: String = g.created_at.chars().take(10).collect();
                let mut out = format!("\u{1F3AF} **Goal** ({}) \u{2014} set {}\n\n{}", g.status, day, g.text);
                if !g.log.is_empty() {
                    out.push_str("\n\nProgress:");
                    let tail: Vec<&GoalLogEntry> = g.log.iter().rev().take(8).collect();
                    for e in tail.iter().rev() {
                        let d: String = e.ts.chars().take(10).collect();
                        out.push_str(&format!("\n- {} \u{2014} {}", d, e.note));
                    }
                }
                out
            }
        }
    }

    pub fn render_plan(&self, session_id: &str) -> String {
        match self.load_plan(session_id) {
            None => "\u{1F4CB} No plan in this session. Create one with /plan <task>.".to_string(),
            Some(p) => {
                let mut out = format!(
                    "\u{1F4CB} **Plan** ({}) \u{2014} {}\n\n{}",
                    p.mode,
                    p.task,
                    Self::render_plan_checklist(&p)
                );
                if p.mode == "drafting" && !p.steps.is_empty() {
                    out.push_str("\n\nSay /plan go to execute it.");
                }
                out
            }
        }
    }

    fn goal_command(&self, rest: &str) -> String {
        let lower = rest.to_ascii_lowercase();
        if rest.is_empty() {
            return self.render_goal();
        }
        if lower == "done" {
            if let Some(mut g) = self.load_goal() {
                g.status = "done".to_string();
                g.updated_at = Utc::now().to_rfc3339();
                let text = g.text.clone();
                let _ = self.save_goal(&g);
                return format!("\u{1F3AF} Goal marked done: {text}");
            }
            return "No goal to mark done. Set one with /goal <text>.".to_string();
        }
        if lower == "clear" {
            let _ = std::fs::remove_file(self.goal_path());
            return "\u{1F3AF} Goal cleared.".to_string();
        }
        if lower.starts_with("log ") {
            let note = rest[4..].trim().to_string();
            if let Some(mut g) = self.load_goal() {
                g.log.push(GoalLogEntry {
                    ts: Utc::now().to_rfc3339(),
                    note: note.clone(),
                });
                g.updated_at = Utc::now().to_rfc3339();
                let _ = self.save_goal(&g);
                return format!("\u{1F3AF} Logged: {note}");
            }
            return "No goal to log against. Set one with /goal <text>.".to_string();
        }
        let now = Utc::now().to_rfc3339();
        let g = GoalState {
            text: rest.to_string(),
            status: "active".to_string(),
            created_at: now.clone(),
            updated_at: now,
            log: Vec::new(),
        };
        match self.save_goal(&g) {
            Ok(()) => format!(
                "\u{1F3AF} Goal set: {}\n\nIt stays in my context every turn until you close it with /goal done.",
                g.text
            ),
            Err(e) => format!("Could not save the goal: {e}"),
        }
    }

    fn plan_command(&self, session_id: &str, rest: &str) -> Option<String> {
        if rest.is_empty() {
            return Some(self.render_plan(session_id));
        }
        let lower = rest.to_ascii_lowercase();
        if lower == "clear" {
            self.clear_plan(session_id);
            return Some("\u{1F4CB} Plan cleared for this session.".to_string());
        }
        if lower == "go" {
            if let Some(mut p) = self.load_plan(session_id) {
                if p.steps.is_empty() {
                    return Some(
                        "\u{1F4CB} The plan has no steps yet. Give me a moment to draft them, then /plan go."
                            .to_string(),
                    );
                }
                p.mode = "executing".to_string();
                p.updated_at = Utc::now().to_rfc3339();
                let _ = self.save_plan(session_id, &p);
                return None;
            }
            return Some(
                "\u{1F4CB} No plan in this session. Create one with /plan <task>.".to_string(),
            );
        }
        if lower.starts_with("step ") {
            let bits: Vec<&str> = rest[5..].split_whitespace().collect();
            if bits.len() >= 2 {
                if let Ok(n) = bits[0].parse::<usize>() {
                    let status = bits[1].to_ascii_lowercase();
                    if let Some(mut p) = self.load_plan(session_id) {
                        if n >= 1
                            && n <= p.steps.len()
                            && ["pending", "active", "done", "skipped"].contains(&status.as_str())
                        {
                            p.steps[n - 1].status = status;
                            p.updated_at = Utc::now().to_rfc3339();
                            let _ = self.save_plan(session_id, &p);
                            return Some(self.render_plan(session_id));
                        }
                    }
                }
            }
            return Some("Usage: /plan step <number> <pending|active|done|skipped>".to_string());
        }
        let now = Utc::now().to_rfc3339();
        let p = PlanState {
            task: rest.to_string(),
            mode: "drafting".to_string(),
            steps: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
        };
        let _ = self.save_plan(session_id, &p);
        None
    }

    /// Handle /goal and /plan. Returns Some(reply) when the command is fully
    /// handled and the turn should short-circuit; None for non-commands and for
    /// mode-setting commands (/plan <task>, /plan go) that continue as a
    /// normal model turn with the new state injected.
    pub fn slash_command_pre(&self, session_id: &str, text: &str) -> Option<String> {
        let trimmed = text.trim();
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let cmd = parts.next().unwrap_or("").to_ascii_lowercase();
        let rest = parts.next().unwrap_or("").trim().to_string();
        match cmd.as_str() {
            "/goal" => Some(self.goal_command(&rest)),
            "/plan" => self.plan_command(session_id, &rest),
            _ => None,
        }
    }

    pub async fn run_turn(
        &self,
        session_id: &str,
        user_text: &str,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        self.run_turn_with_images(session_id, user_text, None, tx).await
    }

    pub async fn run_turn_with_images(
        &self,
        session_id: &str,
        user_text: &str,
        images: Option<Vec<String>>,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        let images_filtered = images.filter(|v| !v.is_empty());
        let user_msg = ChatMessage {
            role: "user".to_string(),
            content: user_text.to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: images_filtered.clone(),
        };
        self.sessions.append_message(session_id, &user_msg).await?;
        self.run_rounds(session_id, user_text, false, tx, images_filtered)
            .await
    }

    /// Run a turn with per-turn auto-approval enabled (e.g. for Telegram).
    /// Hard-deny safety patterns (`EffectDecision::Deny`) are STILL always enforced.
    pub async fn run_turn_auto(
        &self,
        session_id: &str,
        user_text: &str,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        self.run_turn_auto_with_images(session_id, user_text, None, tx).await
    }

    /// Run a turn with per-turn auto-approval enabled and optional image attachments
    /// (OpenAI-style data URLs). Hard-deny safety patterns STILL always enforced.
    pub async fn run_turn_auto_with_images(
        &self,
        session_id: &str,
        user_text: &str,
        images: Option<Vec<String>>,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        let images_filtered = images.filter(|v| !v.is_empty());
        let user_msg = ChatMessage {
            role: "user".to_string(),
            content: user_text.to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: images_filtered.clone(),
        };
        self.sessions.append_message(session_id, &user_msg).await?;
        self.run_rounds(session_id, user_text, true, tx, images_filtered).await
    }

    pub async fn continue_turn(
        &self,
        session_id: &str,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        self.run_rounds(session_id, "[continued after approval]", false, tx, None)
            .await
    }

    async fn run_rounds(
        &self,
        session_id: &str,
        prompt_label: &str,
        force_auto: bool,
        tx: UnboundedSender<StreamEvent>,
        images: Option<Vec<String>>,
    ) -> Result<TurnTrace> {
        if let Some(reply) = self.slash_command_pre(session_id, prompt_label) {
            let assistant_msg = ChatMessage {
                role: "assistant".to_string(),
                content: reply.clone(),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
            };
            let _ = self.sessions.append_message(session_id, &assistant_msg).await;
            let _ = tx.send(StreamEvent::ContentDelta { text: reply.clone() });
            let trace = TurnTrace {
                id: Uuid::new_v4().to_string(),
                ts: Utc::now().to_rfc3339(),
                session_id: session_id.to_string(),
                model: "slash-command".to_string(),
                prompt_preview: prompt_label.chars().take(120).collect(),
                response_preview: reply.chars().take(120).collect(),
                prompt_tokens: 0,
                completion_tokens: 0,
                cached_prompt_tokens: 0,
                reasoning_tokens: 0,
                decode_tok_s: 0.0,
                tir_hops: Vec::new(),
                kv_rollbacks: 0,
                kv_tokens_reclaimed: 0,
                kv_folds: 0,
                kv_tokens_saved: 0,
                client_tool_calls: 0,
                verified_diff_applied: false,
                user_feedback: None,
                anomaly_tags: Vec::new(),
            };
            let _ = tx.send(StreamEvent::Done { trace: trace.clone() });
            return Ok(trace);
        }
        let tools = self.all_tool_specs_cow().await;
        let active_model = self.active_model().await;
        let active_thinking = self.active_thinking_level().await;
        let active_scope = self.resolve_scope(Some(session_id)).await;
        let basalt_opts = BasaltRequestOptions {
            scope: active_scope.as_ref().map(|s| s.name.clone()),
            session_header: Some(session_id.to_string()),
            temperature: None,
        };
        // Freeze the system prompt once per user turn so mid-turn file/memory edits
        // never mutate the prefix and invalidate Basalt's GPU KV prefix cache.
        let mut frozen_sys_prompt = self
            .compose_system_prompt_for_scope(active_scope.as_ref())
            .await;
        if let Some(g) = self.load_goal() {
            if g.status == "active" {
                frozen_sys_prompt.push_str(&format!(
                    "\n\n## Active Goal\n{}\n\nThis is Jeff's standing goal. Advance it whenever the work naturally connects, and log meaningful progress with the goal_update tool (brief notes). Only Jeff closes a goal; never mark it done yourself.",
                    g.text
                ));
                if !g.log.is_empty() {
                    frozen_sys_prompt.push_str("\n\nRecent progress:");
                    let tail: Vec<&GoalLogEntry> = g.log.iter().rev().take(5).collect();
                    for e in tail.iter().rev() {
                        frozen_sys_prompt.push_str(&format!("\n- {}", e.note));
                    }
                }
            }
        }
        if let Some(p) = self.load_plan(session_id) {
            if p.mode == "drafting" {
                frozen_sys_prompt.push_str(&format!(
                    "\n\n## Plan Mode: Drafting\nJeff asked for a plan for: {}\nCall plan_set with the concrete steps (short imperative steps, in order), then present the plan as a markdown task list and tell Jeff to say /plan go to execute it. Do NOT start executing in this turn, and do not call any other tools.",
                    p.task
                ));
            } else if p.mode == "executing" {
                frozen_sys_prompt.push_str(&format!(
                    "\n\n## Active Plan (approved by Jeff \u{2014} execute it)\nTask: {}\n\n{}\n\nWork the steps in order. Call plan_step when you start a step (status active) and when you finish it (done). If a step cannot be done, mark it skipped and explain why in your reply. When every step is done or skipped, summarize the outcome.",
                    p.task,
                    Self::render_plan_checklist(&p)
                ));
            }
        }
        let mut history = self.sessions.get_messages(session_id).await?;
        fold_completed_turns_history(&mut history);
        let mut messages = Vec::with_capacity(history.len() + 16);
        messages.push(ChatMessage {
            role: "system".to_string(),
            content: frozen_sys_prompt,
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None, images: None,
        });
        messages.extend(history);
        // Attach this turn's image attachments to the last user message. The image
        // is not persisted in the messages table, so it must be re-attached here
        // before the API call or it would be silently dropped.
        if let Some(imgs) = images.filter(|v| !v.is_empty()) {
            if let Some(last_user) = messages.iter_mut().rev().find(|m| m.role == "user") {
                last_user.images = Some(imgs);
            }
        }

        let mut all_tir_hops: Vec<TirHopRecord> = Vec::new();
        let mut total_prompt_tokens = 0u64;
        let mut total_completion_tokens = 0u64;
        let mut total_cached_prompt_tokens = 0u64;
        let mut total_reasoning_tokens = 0u64;
        let mut total_kv_rollbacks = 0u32;
        let mut total_kv_reclaimed = 0u64;
        let mut total_kv_folds = 0u32;
        let mut total_kv_saved = 0u64;
        let mut total_client_tools = 0u32;
        let mut last_decode_tok_s = 0.0f64;
        let mut final_content = String::new();
        let mut verified_diff_applied = false;

        let max_rounds = self.config.max_tool_rounds.clamp(10, 200);
        let mut hit_round_cap = false;
        let mut tir_continuations = 0u32;
        let mut pending_tir_nudge: Option<String> = None;

        for round in 0..max_rounds {
            let base_len = messages.len();
            if let Some(nudge) = pending_tir_nudge.take() {
                messages.push(ChatMessage {
                    role: "user".to_string(),
                    content: nudge,
                    reasoning_content: None,
                    tool_call_id: None,
                    name: None,
                    tool_calls: None, images: None,
                });
            }
            if round + 3 == max_rounds {
                messages.push(ChatMessage {
                    role: "user".to_string(),
                    content: "[Harness note: 3 tool rounds remain in this turn. Finish your active edits or give a concise status report.]".to_string(),
                    reasoning_content: None,
                    tool_call_id: None,
                    name: None,
                    tool_calls: None, images: None,
                });
            }

            let completion = self
                .basalt
                .stream_chat_with_options(
                    &active_model,
                    active_thinking,
                    &messages,
                    &tools,
                    &basalt_opts,
                    tx.clone(),
                )
                .await?;
            // Strip any ephemeral per-round harness nudge before appending persistent turn messages
            messages.truncate(base_len);

            total_prompt_tokens += completion.prompt_tokens;
            total_completion_tokens += completion.completion_tokens;
            total_cached_prompt_tokens += completion.cached_prompt_tokens;
            total_reasoning_tokens += completion.reasoning_tokens;
            total_kv_rollbacks += completion.kv_rollbacks;
            total_kv_reclaimed += completion.kv_tokens_reclaimed;
            total_kv_folds += completion.kv_folds;
            total_kv_saved += completion.kv_tokens_saved;
            all_tir_hops.extend(completion.tir_hops.iter().cloned());
            if completion.decode_tok_s > 0.0 {
                last_decode_tok_s = completion.decode_tok_s;
            }
            if !completion.content.is_empty() {
                final_content = completion.content.clone();
            }

            let assistant = ChatMessage {
                role: "assistant".to_string(),
                content: completion.content.clone(),
                reasoning_content: if completion.reasoning.is_empty() {
                    None
                } else {
                    Some(completion.reasoning.clone())
                },
                tool_call_id: None,
                name: None,
                tool_calls: if completion.tool_calls.is_empty() {
                    None
                } else {
                    Some(json!(completion.tool_calls))
                },
                images: None,
            };
            self.sessions.append_message(session_id, &assistant).await?;
            messages.push(assistant);

            if completion.tool_calls.is_empty() {
                let hit_tir_cap = completion.reasoning.contains("maximum TIR calls reached")
                    || completion.tir_hops.iter().any(|h| !h.ok && h.latency_ms == 0.0);
                if hit_tir_cap && tir_continuations < 2 && round + 1 < max_rounds {
                    tir_continuations += 1;
                    let _ = tx.send(StreamEvent::ReasoningDelta {
                        text: format!(
                            "\n[Harness: per-turn TIR budget reached — continuing automatically (pass {}/2) with fresh TIR budget]\n",
                            tir_continuations
                        ),
                    });
                    pending_tir_nudge = Some(
                        "[Harness note: your per-turn TIR call budget has been refreshed. Continue from your prior findings and finish the remaining edits, tests, and final answer — do not re-read files you already inspected.]".to_string(),
                    );
                    continue;
                }
                break;
            }

            // Execute independent outer tool calls concurrently via join_all while
            // preserving exact original tool_call ordering for StreamEvents and SQLite.
            enum ToolExecResult {
                Executed {
                    tc: ToolCall,
                    outcome: EffectOutcome,
                    verified_diff: bool,
                },
                Denied {
                    tc: ToolCall,
                    outcome: EffectOutcome,
                },
                Pending {
                    approval: PendingApproval,
                },
            }

            let futs = completion.tool_calls.into_iter().map(|tc| {
                let scope_ref = active_scope.as_ref();
                async move {
                    if let Some(outcome) = self.try_execute_memory_tool(session_id, &tc, scope_ref).await {
                        return ToolExecResult::Executed {
                            tc,
                            outcome,
                            verified_diff: false,
                        };
                    }
                    let eff = self.tool_call_to_effect(&tc);
                    let decision = match self.effects.evaluate(&eff) {
                        EffectDecision::Confirm if force_auto => EffectDecision::Auto,
                        other => other,
                    };
                    match decision {
                        EffectDecision::Auto => {
                            let outcome = self
                                .execute_effect_with_plugins(session_id, &eff, "auto")
                                .await;
                            let verified_diff = matches!(
                                eff,
                                EffectRequest::ApplyVerifiedDiff { verified_badge: true, .. }
                            ) && outcome.ok;
                            ToolExecResult::Executed {
                                tc,
                                outcome,
                                verified_diff,
                            }
                        }
                        EffectDecision::Confirm => {
                            let approval = self.effects.queue_approval_for_tool(
                                session_id,
                                eff,
                                Some(tc.id.clone()),
                                Some(tc.name.clone()),
                            );
                            ToolExecResult::Pending { approval }
                        }
                        EffectDecision::Deny => {
                            let outcome = self.effects.record_denied(
                                session_id,
                                &eff,
                                "denied by Modesty effect policy",
                            );
                            ToolExecResult::Denied { tc, outcome }
                        }
                    }
                }
            });

            let results = futures_util::future::join_all(futs).await;
            total_client_tools += results.len() as u32;
            let mut paused_for_approval = false;
            for res in results {
                match res {
                    ToolExecResult::Executed {
                        tc,
                        outcome,
                        verified_diff,
                    } => {
                        if verified_diff {
                            verified_diff_applied = true;
                        }
                        let _ = tx.send(StreamEvent::ToolExecuted {
                            tool: tc.name.clone(),
                            outcome: outcome.clone(),
                        });
                        if tc.name == "file_attach" && outcome.ok {
                            if let Some((path, label)) = extract_file_attach_path(&tc) {
                                let expanded = ModestyConfig::expand_path(&path);
                                let canon = std::fs::canonicalize(&expanded).unwrap_or(expanded);
                                let path = canon.to_string_lossy().to_string();
                                let p = std::path::Path::new(&path);
                                let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.clone());
                                let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                                let _ = tx.send(StreamEvent::FileAttached {
                                    path: path.clone(),
                                    label,
                                    name,
                                    size,
                                });
                            }
                        }
                        let tool_msg = ChatMessage {
                            role: "tool".to_string(),
                            content: outcome.output,
                            reasoning_content: None,
                            tool_call_id: Some(tc.id),
                            name: Some(tc.name),
                            tool_calls: None, images: None,
                        };
                        self.sessions.append_message(session_id, &tool_msg).await?;
                        messages.push(tool_msg);
                    }
                    ToolExecResult::Denied { tc, outcome } => {
                        let _ = tx.send(StreamEvent::ToolExecuted {
                            tool: tc.name.clone(),
                            outcome: outcome.clone(),
                        });
                        let tool_msg = ChatMessage {
                            role: "tool".to_string(),
                            content: format!("DENIED: {}", outcome.output),
                            reasoning_content: None,
                            tool_call_id: Some(tc.id),
                            name: Some(tc.name),
                            tool_calls: None, images: None,
                        };
                        self.sessions.append_message(session_id, &tool_msg).await?;
                        messages.push(tool_msg);
                    }
                    ToolExecResult::Pending { approval } => {
                        let _ = tx.send(StreamEvent::ToolCallPending { approval });
                        paused_for_approval = true;
                    }
                }
            }

            if paused_for_approval {
                break;
            }
            if round + 1 == max_rounds {
                hit_round_cap = true;
            }
        }

        // Guaranteed final summary turn if we reached max_tool_rounds right after a tool call
        // so the user never sees a silent mid-task stop.
        if hit_round_cap {
            messages.push(ChatMessage {
                role: "user".to_string(),
                content: format!(
                    "[Harness note: reached {max_rounds}-round tool cap for this turn. Do not call more tools; concisely report what you completed, what you found, and what remains so the user can tell you to continue.]"
                ),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None, images: None,
            });
            if let Ok(wrap) = self
                .basalt
                .stream_chat_with_options(
                    &active_model,
                    active_thinking,
                    &messages,
                    &[],
                    &basalt_opts,
                    tx.clone(),
                )
                .await
            {
                total_prompt_tokens += wrap.prompt_tokens;
                total_completion_tokens += wrap.completion_tokens;
                total_cached_prompt_tokens += wrap.cached_prompt_tokens;
                total_reasoning_tokens += wrap.reasoning_tokens;
                if wrap.decode_tok_s > 0.0 {
                    last_decode_tok_s = wrap.decode_tok_s;
                }
                if !wrap.content.is_empty() {
                    final_content = wrap.content.clone();
                }
                let assistant = ChatMessage {
                    role: "assistant".to_string(),
                    content: wrap.content,
                    reasoning_content: if wrap.reasoning.is_empty() {
                        None
                    } else {
                        Some(wrap.reasoning)
                    },
                    tool_call_id: None,
                    name: None,
                    tool_calls: None, images: None,
                };
                let _ = self.sessions.append_message(session_id, &assistant).await;
            }
        }

        let mut trace = TurnTrace {
            id: Uuid::new_v4().to_string(),
            ts: Utc::now().to_rfc3339(),
            session_id: session_id.to_string(),
            model: active_model,
            prompt_preview: prompt_label.chars().take(240).collect(),
            response_preview: final_content.chars().take(240).collect(),
            prompt_tokens: total_prompt_tokens,
            completion_tokens: total_completion_tokens,
            cached_prompt_tokens: total_cached_prompt_tokens,
            reasoning_tokens: total_reasoning_tokens,
            decode_tok_s: last_decode_tok_s,
            tir_hops: all_tir_hops,
            kv_rollbacks: total_kv_rollbacks,
            kv_tokens_reclaimed: total_kv_reclaimed,
            kv_folds: total_kv_folds,
            kv_tokens_saved: total_kv_saved,
            client_tool_calls: total_client_tools,
            verified_diff_applied,
            user_feedback: None,
            anomaly_tags: Vec::new(),
        };
        trace.anomaly_tags = modesty_rsi::classify_anomalies(&trace);

        let redactor_snap = self
            .redactor
            .read()
            .map(|r| r.clone())
            .unwrap_or_else(|_| SecretRedactor::default_patterns());
        // HARD INVARIANT (Pillar 5): scopes with `no_rsi_export = true` (e.g. accounting, personal)
        // never write full trajectories into rsi.db / RSI training exports.
        if should_record_rsi_for_scope(active_scope.as_ref()) {
            self.rsi.record_turn(&trace, &redactor_snap)?;
        }
        // Non-blocking async retain of completed turn to Hindsight (routed to active scope's bank, scrubbed of secrets).
        if self.hindsight.auto_retain
            && !final_content.trim().is_empty()
            && prompt_label != "[continued after approval]"
            && prompt_label.len() >= 8
        {
            let scrubbed_user = redactor_snap.scrub(prompt_label);
            let scrubbed_asst = redactor_snap.scrub(&final_content);
            let clipped_user: String = scrubbed_user.chars().take(1200).collect();
            let clipped_asst: String = scrubbed_asst.chars().take(1800).collect();
            let summary = format!("User: {clipped_user}\nModesty: {clipped_asst}");
            let hs = self.hindsight_for_scope(active_scope.as_ref());
            let doc_id = format!("modesty-session-{session_id}");
            tokio::spawn(async move {
                let _ = hs
                    .retain(&summary, Some("Modesty conversation turn"), Some(&doc_id))
                    .await;
            });
        }
        let _ = tx.send(StreamEvent::Done { trace: trace.clone() });
        Ok(trace)
    }

    async fn try_execute_memory_tool(
        &self,
        session_id: &str,
        tc: &ToolCall,
        scope: Option<&ScopeDefinition>,
    ) -> Option<EffectOutcome> {
        // Fast bail-out for non-memory tools without parsing JSON arguments twice
        if !matches!(
            tc.name.as_str(),
            "read_file"
                | "search_files"
                | "memory_update"
                | "hindsight_recall"
                | "hindsight_retain"
                | "hindsight_reflect"
                | "plan_set"
                | "plan_step"
                | "goal_update"
        ) {
            return None;
        }
        let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
        match tc.name.as_str() {
            "read_file" => {
                let raw_path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
                let full_path = if std::path::Path::new(raw_path).is_absolute() {
                    PathBuf::from(raw_path)
                } else {
                    PathBuf::from(&self.config.cwd).join(raw_path)
                };
                let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(1).max(1) as usize;
                let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(200).clamp(1, 500) as usize;
                let read_res = tokio::task::spawn_blocking(move || std::fs::read_to_string(&full_path))
                    .await
                    .unwrap_or_else(|e| Err(std::io::Error::other(e)));
                match read_res {
                    Ok(content) => {
                        let mut out_buf = String::new();
                        for (i, l) in content.lines().enumerate().skip(offset - 1).take(limit) {
                            if !out_buf.is_empty() {
                                out_buf.push('\n');
                            }
                            use std::fmt::Write;
                            let _ = write!(&mut out_buf, "{:>4}| {}", i + 1, l);
                        }
                        Some(EffectOutcome {
                            ok: true,
                            status: "ok".to_string(),
                            output: self.scrub(&out_buf),
                            audit_id: Uuid::new_v4().to_string(),
                        })
                    }
                    Err(e) => Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: format!("read_file error: {}", e),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                }
            }
            "search_files" => {
                let pattern = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
                let base_raw = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
                let full_path = if std::path::Path::new(base_raw).is_absolute() {
                    PathBuf::from(base_raw)
                } else {
                    PathBuf::from(&self.config.cwd).join(base_raw)
                };
                let target = args.get("target").and_then(|v| v.as_str()).unwrap_or("content");
                let glob_arg = args.get("glob").and_then(|v| v.as_str());
                let out = if target == "files" || (pattern.is_empty() && glob_arg.is_some()) {
                    let g = glob_arg.unwrap_or(if pattern.is_empty() { "*" } else { pattern });
                    tokio::process::Command::new("find")
                        .arg(&full_path)
                        .arg("-maxdepth").arg("5")
                        .arg("-name").arg(g)
                        .output()
                        .await
                } else {
                    let mut cmd = tokio::process::Command::new("grep");
                    cmd.arg("-rn");
                    if args.get("ignore_case").and_then(|v| v.as_bool()).unwrap_or(false) {
                        cmd.arg("-i");
                    }
                    if let Some(g) = glob_arg {
                        cmd.arg(format!("--include={}", g));
                    }
                    cmd.arg(pattern).arg(&full_path).output().await
                };
                match out {
                    Ok(o) => {
                        let s = String::from_utf8_lossy(&o.stdout);
                        let clipped: String = s.lines().take(120).collect::<Vec<_>>().join("\n");
                        Some(EffectOutcome {
                            ok: true,
                            status: "ok".to_string(),
                            output: self.scrub(&clipped),
                            audit_id: Uuid::new_v4().to_string(),
                        })
                    }
                    Err(e) => Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: format!("search_files error: {}", e),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                }
            }
            "plan_set" => {
                let steps: Vec<PlanStep> = args
                    .get("steps")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|s| {
                                s.as_str().map(|t| PlanStep {
                                    text: t.to_string(),
                                    status: "pending".to_string(),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if steps.is_empty() {
                    Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "plan_set needs a non-empty steps array of strings.".to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    })
                } else {
                    let now = Utc::now().to_rfc3339();
                    let mut plan = self.load_plan(session_id).unwrap_or(PlanState {
                        task: String::new(),
                        mode: "executing".to_string(),
                        steps: Vec::new(),
                        created_at: now.clone(),
                        updated_at: now.clone(),
                    });
                    let count = steps.len();
                    plan.steps = steps;
                    plan.updated_at = now;
                    match self.save_plan(session_id, &plan) {
                        Ok(()) => Some(EffectOutcome {
                            ok: true,
                            status: "ok".to_string(),
                            output: format!(
                                "Plan saved ({count} steps):\n{}",
                                Self::render_plan_checklist(&plan)
                            ),
                            audit_id: Uuid::new_v4().to_string(),
                        }),
                        Err(e) => Some(EffectOutcome {
                            ok: false,
                            status: "error".to_string(),
                            output: format!("plan_set failed: {e}"),
                            audit_id: Uuid::new_v4().to_string(),
                        }),
                    }
                }
            }
            "plan_step" => {
                let n = args.get("step").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let status = args
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                match self.load_plan(session_id) {
                    None => Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "No plan exists in this session.".to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                    Some(mut plan) => {
                        if n < 1
                            || n > plan.steps.len()
                            || !["pending", "active", "done", "skipped"].contains(&status.as_str())
                        {
                            Some(EffectOutcome {
                                ok: false,
                                status: "error".to_string(),
                                output: format!(
                                    "plan_step: step must be between 1 and {} and status one of pending|active|done|skipped.",
                                    plan.steps.len()
                                ),
                                audit_id: Uuid::new_v4().to_string(),
                            })
                        } else {
                            plan.steps[n - 1].status = status.clone();
                            plan.updated_at = Utc::now().to_rfc3339();
                            if plan
                                .steps
                                .iter()
                                .all(|s| s.status == "done" || s.status == "skipped")
                            {
                                plan.mode = "done".to_string();
                            }
                            let _ = self.save_plan(session_id, &plan);
                            Some(EffectOutcome {
                                ok: true,
                                status: "ok".to_string(),
                                output: format!(
                                    "Step {n} marked {status}.\n{}",
                                    Self::render_plan_checklist(&plan)
                                ),
                                audit_id: Uuid::new_v4().to_string(),
                            })
                        }
                    }
                }
            }
            "goal_update" => {
                let note = args
                    .get("note")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if note.is_empty() {
                    Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "goal_update needs a non-empty note.".to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    })
                } else {
                    match self.load_goal() {
                        Some(mut g) if g.status == "active" => {
                            g.log.push(GoalLogEntry {
                                ts: Utc::now().to_rfc3339(),
                                note: note.clone(),
                            });
                            g.updated_at = Utc::now().to_rfc3339();
                            match self.save_goal(&g) {
                                Ok(()) => Some(EffectOutcome {
                                    ok: true,
                                    status: "ok".to_string(),
                                    output: format!("Logged goal progress: {note}"),
                                    audit_id: Uuid::new_v4().to_string(),
                                }),
                                Err(e) => Some(EffectOutcome {
                                    ok: false,
                                    status: "error".to_string(),
                                    output: format!("goal_update failed: {e}"),
                                    audit_id: Uuid::new_v4().to_string(),
                                }),
                            }
                        }
                        _ => Some(EffectOutcome {
                            ok: false,
                            status: "error".to_string(),
                            output: "No active goal to log progress against.".to_string(),
                            audit_id: Uuid::new_v4().to_string(),
                        }),
                    }
                }
            }
            "memory_update" => {
                let file = args.get("file").and_then(|v| v.as_str()).unwrap_or("MEMORY.md");
                let mode = args.get("mode").and_then(|v| v.as_str()).unwrap_or("append");
                let raw_content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
                let clean = self.scrub(raw_content);
                let next_body = if mode == "replace" {
                    clean
                } else {
                    let cur = self.read_memory_file(file);
                    if cur.trim().is_empty() {
                        clean
                    } else {
                        format!("{}\n{}\n", cur.trim_end(), clean.trim())
                    }
                };
                match self.write_memory_file(file, &next_body) {
                    Ok(p) => Some(EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: format!("Updated {} ({} bytes).", p.display(), next_body.len()),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                    Err(e) => Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                }
            }
            "hindsight_recall" => {
                let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
                let budget = args.get("budget").and_then(|v| v.as_str()).unwrap_or("mid");
                let hs = self.hindsight_for_scope(scope);
                match hs.recall(query, budget, 1200).await {
                    Ok(out) => Some(EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: self.scrub(&out),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                    Err(e) => Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                }
            }
            "hindsight_retain" => {
                let raw = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
                let ctx = args.get("context").and_then(|v| v.as_str());
                let clean = self.scrub(raw);
                let hs = self.hindsight_for_scope(scope);
                match hs.retain(&clean, ctx, None).await {
                    Ok(out) => Some(EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: out,
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                    Err(e) => Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                }
            }
            "hindsight_reflect" => {
                let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
                let budget = args.get("budget").and_then(|v| v.as_str()).unwrap_or("mid");
                let hs = self.hindsight_for_scope(scope);
                match hs.reflect(query, budget).await {
                    Ok(out) => Some(EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: self.scrub(&out),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                    Err(e) => Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                }
            }
            _ => None,
        }
    }

    pub async fn decide_approval(
        &self,
        approval_id: &str,
        approve: bool,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<EffectOutcome> {
        let (_sid, outcome) = self
            .decide_approval_inner(approval_id, approve, tx)
            .await?;
        Ok(outcome)
    }

    pub async fn decide_and_continue(
        &self,
        approval_id: &str,
        approve: bool,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<EffectOutcome> {
        let (session_id, outcome) = self
            .decide_approval_inner(approval_id, approve, tx.clone())
            .await?;
        if !self.effects.has_pending_for_session(&session_id) {
            self.continue_turn(&session_id, tx).await?;
        }
        Ok(outcome)
    }

    async fn decide_approval_inner(
        &self,
        approval_id: &str,
        approve: bool,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<(String, EffectOutcome)> {
        let pending = self
            .effects
            .take_pending(approval_id)
            .ok_or_else(|| anyhow::anyhow!("pending approval not found: {}", approval_id))?;
        let tool = pending
            .tool_name
            .clone()
            .unwrap_or_else(|| pending.request.kind_name().to_string());
        let outcome = if approve {
            self.execute_effect_with_plugins(&pending.session_id, &pending.request, "approved")
                .await
        } else {
            self.effects
                .record_denied(&pending.session_id, &pending.request, "denied by user")
        };
        let content = if approve {
            outcome.output.clone()
        } else {
            format!("DENIED BY USER: {}", outcome.output)
        };
        let tool_msg = ChatMessage {
            role: "tool".to_string(),
            content,
            reasoning_content: None,
            tool_call_id: Some(pending.tool_call_id.unwrap_or_else(|| pending.id.clone())),
            name: Some(tool.clone()),
            tool_calls: None, images: None,
        };
        let _ = self
            .sessions
            .append_message(&pending.session_id, &tool_msg)
            .await;
        let _ = tx.send(StreamEvent::ToolExecuted {
            tool,
            outcome: outcome.clone(),
        });
        Ok((pending.session_id, outcome))
    }
}

fn extract_file_attach_path(tc: &ToolCall) -> Option<(String, Option<String>)> {
    let args: serde_json::Value = serde_json::from_str(&tc.arguments).ok()?;
    let path = args.get("path").and_then(|v| v.as_str())?.to_string();
    if path.is_empty() { return None; }
    let label = args.get("label").and_then(|v| v.as_str()).map(|s| s.to_string());
    Some((path, label))
}

// -------------------------------------------------------------------------------
// Tests
// -------------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_tir_hop() {
        let mut p = TirEventParser::new();
        let evs = p.feed_reasoning("[tir:fs_inspect] read file => ok (12.5ms)\n");
        assert_eq!(evs.len(), 1);
        match &evs[0] {
            StreamEvent::TirHop { tool, latency_ms, ok, .. } => {
                assert_eq!(tool, "fs_inspect");
                assert!((*latency_ms - 12.5).abs() < 0.01);
                assert!(*ok);
            }
            _ => panic!("expected TirHop"),
        }
    }

    #[test]
    fn thinking_level_parsing_and_budgets() {
        assert_eq!(ThinkingLevel::parse_str("off"), Some(ThinkingLevel::Off));
        assert_eq!(ThinkingLevel::parse_str("none"), Some(ThinkingLevel::Off));
        assert_eq!(ThinkingLevel::parse_str("low"), Some(ThinkingLevel::Low));
        assert_eq!(ThinkingLevel::parse_str("med"), Some(ThinkingLevel::Medium));
        assert_eq!(ThinkingLevel::parse_str("high"), Some(ThinkingLevel::High));
        assert_eq!(ThinkingLevel::parse_str("max"), Some(ThinkingLevel::Max));
        assert_eq!(ThinkingLevel::parse_str("bogus"), None);

        assert_eq!(ThinkingLevel::Off.reasoning_effort(), "none");
        assert_eq!(ThinkingLevel::Off.reasoning_budget_flag(), Some(0));
        assert_eq!(ThinkingLevel::Off.budget_tokens(12288), None);
        assert_eq!(ThinkingLevel::Low.budget_tokens(12288), Some(2048));
        assert_eq!(ThinkingLevel::Medium.budget_tokens(12288), Some(6144));
        assert_eq!(ThinkingLevel::High.budget_tokens(12288), Some(12288));
        assert_eq!(ThinkingLevel::Max.reasoning_budget_flag(), Some(-1));
        assert_eq!(ThinkingLevel::Max.budget_tokens(12288), None);
    }

    #[test]
    fn parser_kv_rollback_and_fold() {
        let mut p = TirEventParser::new();
        let evs = p.feed_reasoning(
            "[tir:kv-rollback] reclaimed 42 failed tokens after sandbox_test error\ncompressed 3 older TIR hops ... saved 128 tok\n",
        );
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::KvRollback { tokens_reclaimed: 42, .. })));
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::KvFold { hops_compressed: 3, tokens_saved: 128 })));
    }

    #[tokio::test]
    async fn session_store_fts() {
        let store = SessionStore::in_memory().unwrap();
        let sid = store.create_session("test session").await.unwrap();
        store
            .append_message(
                &sid,
                &ChatMessage {
                    role: "user".into(),
                    content: "hello basalt world".into(),
                    reasoning_content: None,
                    tool_call_id: None,
                    name: None,
                    tool_calls: None, images: None,
                },
            )
            .await
            .unwrap();
        let msgs = store.get_messages(&sid).await.unwrap();
        assert_eq!(msgs.len(), 1);
        let hits = store.search("basalt").await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, sid);
    }

    #[tokio::test]
    async fn session_store_persists_reasoning_content() {
        let store = SessionStore::in_memory().unwrap();
        let sid = store.create_session("reasoning test").await.unwrap();
        store
            .append_message(
                &sid,
                &ChatMessage {
                    role: "assistant".into(),
                    content: "Final answer".into(),
                    reasoning_content: Some("Step 1: inspect files via fs_inspect".into()),
                    tool_call_id: None,
                    name: None,
                    tool_calls: None, images: None,
                },
            )
            .await
            .unwrap();
        let msgs = store.get_messages(&sid).await.unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(
            msgs[0].reasoning_content.as_deref(),
            Some("Step 1: inspect files via fs_inspect")
        );
        let serialized = serde_json::to_value(&msgs[0]).unwrap();
        assert_eq!(
            serialized["reasoning_content"],
            "Step 1: inspect files via fs_inspect"
        );
    }

    #[tokio::test]
    async fn session_rename_delete_and_outer_kv_fold() {
        let store = SessionStore::in_memory().unwrap();
        let sid = store.create_session("initial").await.unwrap();
        assert!(store.rename_session(&sid, "renamed title").await.unwrap());
        let list = store.list_sessions().await.unwrap();
        assert_eq!(list[0].title, "renamed title");

        let big_tool_out = "x".repeat(4000);
        let mut history = vec![
            ChatMessage {
                role: "user".into(),
                content: "turn 1".into(),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None, images: None,
            },
            ChatMessage {
                role: "assistant".into(),
                content: "".into(),
                reasoning_content: Some("old reasoning".into()),
                tool_call_id: None,
                name: None,
                tool_calls: None, images: None,
            },
            ChatMessage {
                role: "tool".into(),
                content: big_tool_out.clone(),
                reasoning_content: None,
                tool_call_id: Some("c1".into()),
                name: Some("terminal".into()),
                tool_calls: None, images: None,
            },
            ChatMessage {
                role: "user".into(),
                content: "turn 2".into(),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None, images: None,
            },
            ChatMessage {
                role: "assistant".into(),
                content: "".into(),
                reasoning_content: Some("active reasoning".into()),
                tool_call_id: None,
                name: None,
                tool_calls: None, images: None,
            },
            ChatMessage {
                role: "tool".into(),
                content: big_tool_out.clone(),
                reasoning_content: None,
                tool_call_id: Some("c2".into()),
                name: Some("terminal".into()),
                tool_calls: None, images: None,
            },
        ];
        fold_completed_turns_history(&mut history);
        // Prior turn folded & reasoning stripped
        assert!(history[1].reasoning_content.is_none());
        assert!(history[2].content.starts_with("[folded prior tool output (terminal): 4000 bytes"));
        assert!(history[2].content.len() < 1000);
        // Active turn preserved verbatim for Basalt KV prefix cache
        assert_eq!(history[4].reasoning_content.as_deref(), Some("active reasoning"));
        assert_eq!(history[5].content.len(), 4000);

        assert!(store.delete_session(&sid).await.unwrap());
        assert!(store.list_sessions().await.unwrap().is_empty());
    }

    #[test]
    fn config_default() {
        let cfg = ModestyConfig::default();
        assert_eq!(cfg.base_url, "http://127.0.0.1:8010/v1");
        assert_eq!(cfg.model, "inkling2-mini");
        assert_eq!(cfg.tir_mode, "kernel_merge");
        assert!(cfg.system_prompt.contains("Modesty"));
    }

    #[test]
    fn builtin_tools_minimal() {
        let tools = ModestyRuntime::builtin_tool_specs();
        assert_eq!(tools.len(), 17);
        assert!(tools.iter().any(|t| t["function"]["name"] == "terminal"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "read_file"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "search_files"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "self_rebuild"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "edit_file"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "memory_update"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "hindsight_recall"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "hindsight_retain"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "file_attach"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "web_search"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "web_fetch"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "plan_set"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "plan_step"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "goal_update"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "hindsight_reflect"));
    }

    #[test]
    fn scopes_defaults_and_toml_override() {
        let tmp = tempfile::tempdir().unwrap();
        let defaults = ScopesFile::load_or_default(tmp.path());
        assert_eq!(defaults.get("accounting").unwrap().hindsight_bank, "hermes-accounting");
        assert!(defaults.get("accounting").unwrap().no_rsi_export);
        assert!(defaults.get("accounting").unwrap().encrypt_melange_timeline);
        assert!(!defaults.get("code").unwrap().no_rsi_export);
        assert!(defaults.get("personal").unwrap().no_rsi_export);
        assert_eq!(defaults.get("fleet").unwrap().hindsight_bank, "hermes-fleet");
        assert!(!should_record_rsi_for_scope(defaults.get("accounting")));
        assert!(!should_record_rsi_for_scope(defaults.get("personal")));
        assert!(should_record_rsi_for_scope(defaults.get("code")));
        assert!(should_record_rsi_for_scope(None));

        std::fs::write(
            tmp.path().join("scopes.toml"),
            r#"
[scopes.research]
allowed_roots = ["~/papers"]
hindsight_bank = "hermes-research"
no_rsi_export = true
encrypt_melange_timeline = false
"#,
        )
        .unwrap();
        let loaded = ScopesFile::load_or_default(tmp.path());
        let res = loaded.get("research").unwrap();
        assert_eq!(res.name, "research");
        assert_eq!(res.hindsight_bank, "hermes-research");
        assert!(res.no_rsi_export);
        assert!(res.locked_reason.is_some());
    }

    #[tokio::test]
    async fn session_scope_and_hindsight_bank_routing() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = ModestyConfig::default();
        cfg.data_dir = tmp.path().to_string_lossy().to_string();
        let vault = SecretVault::open_or_create_auto(tmp.path(), None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();

        let sid = rt.create_session().await;
        assert_eq!(rt.sessions.get_session_scope(&sid).await.unwrap(), None);

        let def = rt
            .set_active_scope(Some("accounting"), Some(&sid))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(def.name, "accounting");
        assert!(def.no_rsi_export);
        assert_eq!(
            rt.sessions.get_session_scope(&sid).await.unwrap().as_deref(),
            Some("accounting")
        );
        let listed = rt.sessions.list_sessions().await.unwrap();
        assert_eq!(listed[0].scope.as_deref(), Some("accounting"));

        let hs = rt.hindsight_for_scope(Some(&def));
        assert_eq!(hs.bank, "hermes-accounting");
    }

    #[tokio::test]
    async fn sentinel_case_dedup_and_approve_applies_diff_with_audit() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("hello.txt"), "hello world\n").unwrap();

        let data_dir = tmp.path().join("data");
        let mut cfg = ModestyConfig::default();
        cfg.data_dir = data_dir.to_string_lossy().to_string();
        let vault = SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();

        let diff = "--- a/hello.txt\n+++ b/hello.txt\n@@ -1,1 +1,1 @@\n-hello world\n+hello sovereign\n";
        let (c1, created1) = rt
            .ingest_sentinel_case(NewSentinelCase {
                issue_hash: Some("hash-123".to_string()),
                source: "code".to_string(),
                title: "test failure".to_string(),
                summary: "hello.txt needs update".to_string(),
                proof: "Reproduced in bwrap (12ms)".to_string(),
                repo_path: Some(repo.to_string_lossy().to_string()),
                diff: Some(diff.to_string()),
                melange_recording: None,
                severity: Some("warn".to_string()),
            })
            .await
            .unwrap();
        assert!(created1);
        assert_eq!(c1.status, "open");
        // HARD INVARIANT: ingest NEVER mutates disk
        assert_eq!(
            std::fs::read_to_string(repo.join("hello.txt")).unwrap(),
            "hello world\n"
        );

        // Second ingest with same issue_hash within 15 min deduplicates
        let (c2, created2) = rt
            .ingest_sentinel_case(NewSentinelCase {
                issue_hash: Some("hash-123".to_string()),
                source: "code".to_string(),
                title: "test failure".to_string(),
                summary: "updated summary".to_string(),
                proof: "Reproduced in bwrap (11ms)".to_string(),
                repo_path: Some(repo.to_string_lossy().to_string()),
                diff: Some(diff.to_string()),
                melange_recording: None,
                severity: Some("warn".to_string()),
            })
            .await
            .unwrap();
        assert!(!created2);
        assert_eq!(c2.id, c1.id);

        // Explicit approve safely applies diff + records hash-chained audit entry
        let resolved = rt.resolve_sentinel_case(&c1.id, "approved").await.unwrap();
        assert_eq!(resolved.status, "approved");
        assert_eq!(
            std::fs::read_to_string(repo.join("hello.txt")).unwrap(),
            "hello sovereign"
        );
        let audit_report = rt.effects.audit_verify().unwrap();
        assert!(audit_report.ok);
        assert_eq!(audit_report.verified, 1);
    }

    #[test]
    fn speculate_lane_scoring_prefers_verified_pass() {
        let clean_hops = vec![TirHopRecord {
            tool: "sandbox_test".to_string(),
            summary: "pytest".to_string(),
            latency_ms: 25.0,
            ok: true,
        }];
        let bad_hops = vec![TirHopRecord {
            tool: "sandbox_test".to_string(),
            summary: "pytest".to_string(),
            latency_ms: 25.0,
            ok: false,
        }];
        let (s_pass, vp1, _) = score_speculate_lane(
            "VERIFIED PASS\n--- a/x.py\n+++ b/x.py\n@@ -1 +1 @@\n-a\n+b\n",
            "",
            &clean_hops,
            true,
            0.35,
        );
        let (s_fail, vp2, _) = score_speculate_lane("maybe fix", "", &bad_hops, true, 0.0);
        let (s_err, vp3, _) = score_speculate_lane("", "", &[], false, 0.0);
        assert!(vp1);
        assert!(!vp2);
        assert!(!vp3);
        assert!(s_pass > s_fail);
        assert!(s_fail > s_err);
    }

    #[test]
    fn morning_desk_snapshot_and_frontier_queue_toggle() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("dream-journal.md"),
            "## Dream 1\nFirst night.\n\n## Dream 2\nSecond night.\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("staged_pack.json"),
            r#"{"pack":"inkling-v8.basalt","bfcl_600":93.4}"#,
        )
        .unwrap();
        std::fs::create_dir_all(tmp.path().join("proposals")).unwrap();
        std::fs::write(
            tmp.path().join("proposals/prop-1.json"),
            r#"{"id":"p1","title":"Fix grep quote","layer":"harness","status":"pending"}"#,
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("rsi_frontier_queue.jsonl"),
            "{\"id\":\"f1\",\"domain\":\"code\",\"prompt_preview\":\"fix parser\",\"included\":true}\n{\"id\":\"f2\",\"domain\":\"tir\",\"prompt_preview\":\"retry test\"}\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("drafter_queue.json"),
            r#"{"needs_bng_refresh":true,"avg_dl":2.4}"#,
        )
        .unwrap();

        let snap = load_morning_desk(tmp.path());
        assert_eq!(snap.dream_entries.len(), 2);
        assert!(snap.dream_entries[0].starts_with("## Dream 2"));
        assert!(snap.staged_pack.is_some());
        assert_eq!(snap.proposals.len(), 1);
        assert_eq!(snap.proposals[0].id, "p1");
        assert_eq!(snap.frontier_queue.len(), 2);
        assert!(snap.frontier_queue[0].included);
        assert!(snap.frontier_queue[1].included);
        assert!(snap.drafter_queue.is_some());

        let toggled = toggle_frontier_queue_item(tmp.path(), "f1", None).unwrap();
        assert!(!toggled.included);
        let snap2 = load_morning_desk(tmp.path());
        assert!(!snap2.frontier_queue[0].included);
        assert!(snap2.frontier_queue[1].included);
    }
}
