//! Modesty core runtime — Basalt-native agent harness.
//!
//! Basalt TIR v4 (`kernel_merge`), SSE streaming, TIR event parsing,
//! SQLite+FTS5 session store, and after-effects / plugins / RSI orchestration.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use chrono::Utc;
use futures_util::StreamExt;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{broadcast, mpsc::UnboundedSender, oneshot, watch, Mutex, RwLock};
use uuid::Uuid;

use modesty_effects::{
    sha256_hex, AuditLog, EffectDecision, EffectEngine, EffectOutcome, EffectPolicy,
    EffectRequest, HookEvent, PendingApproval, SearchApiKeys,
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
    /// Optional allow-list of MCP plugin names active in this scope (empty = all plugins pass).
    #[serde(default)]
    pub enabled_plugins: Vec<String>,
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
                enabled_plugins: vec![],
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
                enabled_plugins: vec![],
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
                enabled_plugins: vec![],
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
                enabled_plugins: vec![],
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
                enabled_plugins: vec![],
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TodoItem {
    pub id: String,
    pub content: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskUserResponse {
    #[serde(default)]
    pub answer: String,
    #[serde(default)]
    pub selected: Vec<String>,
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
    TodoUpdated { items: Vec<TodoItem> },
    AskUser {
        id: String,
        question: String,
        options: Vec<String>,
        multi_select: bool,
    },
    SubagentStart {
        id: String,
        role: String,
        persona: String,
        prompt_preview: String,
    },
    SubagentDone {
        id: String,
        role: String,
        status: String,
        elapsed_ms: u64,
        tir_hops: usize,
        summary: String,
    },
    CheckpointCreated {
        session_id: String,
        turn_id: String,
        tree_hash: String,
        label: String,
    },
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
            CREATE INDEX IF NOT EXISTS idx_sentinel_status ON sentinel_cases(status, updated_at DESC);
            CREATE TABLE IF NOT EXISTS session_todos (
                session_id TEXT PRIMARY KEY,
                items_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );",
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

    pub async fn session_exists(&self, session_id: &str) -> Result<bool> {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare_cached("SELECT 1 FROM sessions WHERE id = ?1")?;
        match stmt.query_row(params![trimmed], |r| r.get::<_, i64>(0)) {
            Ok(_) => Ok(true),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn get_session_title(&self, session_id: &str) -> Result<Option<String>> {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare_cached("SELECT title FROM sessions WHERE id = ?1")?;
        match stmt.query_row(params![trimmed], |r| r.get::<_, Option<String>>(0)) {
            Ok(t) => Ok(t.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn get_session_message_count(&self, session_id: &str) -> Result<usize> {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return Ok(0);
        }
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare_cached("SELECT COUNT(*) FROM messages WHERE session_id = ?1")?;
        let n: i64 = stmt.query_row(params![trimmed], |r| r.get(0))?;
        Ok(n.max(0) as usize)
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
        let _ = conn.execute("DELETE FROM session_todos WHERE session_id = ?1", params![session_id]);
        conn.execute("DELETE FROM messages WHERE session_id = ?1", params![session_id])?;
        let n = conn.execute("DELETE FROM sessions WHERE id = ?1", params![session_id])?;
        Ok(n > 0)
    }

    pub async fn save_session_todos(&self, session_id: &str, items: &[TodoItem]) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let items_json = serde_json::to_string(items)?;
        let conn = self.conn.lock().await;
        conn.execute(
            "INSERT INTO session_todos(session_id, items_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(session_id) DO UPDATE SET items_json = excluded.items_json, updated_at = excluded.updated_at",
            params![session_id, items_json, now],
        )?;
        Ok(())
    }

    pub async fn get_session_todos(&self, session_id: &str) -> Result<Vec<TodoItem>> {
        let conn = self.conn.lock().await;
        let res = conn.query_row(
            "SELECT items_json FROM session_todos WHERE session_id = ?1",
            params![session_id],
            |r| r.get::<_, String>(0),
        );
        match res {
            Ok(raw) => Ok(serde_json::from_str::<Vec<TodoItem>>(&raw).unwrap_or_default()),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn clear_session_todos(&self, session_id: &str) -> Result<()> {
        let conn = self.conn.lock().await;
        conn.execute("DELETE FROM session_todos WHERE session_id = ?1", params![session_id])?;
        Ok(())
    }
}

/// Harness-side "Outer KV-Fold": keeps the active user turn (from the last user message onward)
/// completely verbatim (preserving reasoning_content + active tool outputs for Basalt KV prefix cache),
/// while stripping older reasoning and folding stale >2KB tool outputs from completed prior turns.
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
    const FOLD_THRESHOLD_BYTES: usize = 2048;
    let Some(last_user_idx) = history.iter().rposition(|m| m.role == "user") else {
        return false;
    };
    let mut last_folded_idx: Option<usize> = None;
    for (idx, msg) in history[..last_user_idx].iter_mut().enumerate() {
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
            last_folded_idx = Some(idx);
        }
    }
    if let Some(idx) = last_folded_idx {
        if !todos.is_empty() {
            let mut summary = String::from("\n[checklist re-anchor:");
            for item in todos.iter().take(12) {
                let mark = match item.status.as_str() {
                    "done" => "x",
                    "active" => "~",
                    "skipped" => "-",
                    _ => " ",
                };
                summary.push_str(&format!(" [{mark}]{}.{}", item.id, item.content));
            }
            summary.push(']');
            history[idx].content.push_str(&summary);
        }
        true
    } else {
        false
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

    /// Cheaply clone the HTTP client + endpoints for concurrent subagent workers.
    pub fn clone_handle(&self) -> Self {
        Self {
            config: self.config.clone(),
            http: self.http.clone(),
            status_url: self.status_url.clone(),
            models_url: self.models_url.clone(),
            chat_url: self.chat_url.clone(),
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

// ---------------------------------------------------------------------------
// Module 4: Per-Repo Rules & Progressive Skills
// ---------------------------------------------------------------------------

const MAX_REPO_RULES_BYTES: usize = 16 * 1024;

/// Walk upward from `cwd` to git root (stopping at `$HOME`), loading the first
/// `MODESTY.md`, `AGENTS.md`, or `.modesty/rules.md` found (capped at 16 KB).
/// Purely deterministic per `cwd` so Basalt's KV prefix cache remains intact.
pub fn load_repo_rules(cwd: &Path) -> Option<(PathBuf, String)> {
    let home = dirs::home_dir().map(|h| std::fs::canonicalize(&h).unwrap_or(h));
    let start = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut cur: Option<&Path> = Some(start.as_path());
    while let Some(dir) = cur {
        let candidates = [
            dir.join("MODESTY.md"),
            dir.join("AGENTS.md"),
            dir.join(".modesty").join("rules.md"),
        ];
        for cand in candidates {
            if cand.is_file() {
                if let Ok(raw) = std::fs::read_to_string(&cand) {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() {
                        let content = if trimmed.len() > MAX_REPO_RULES_BYTES {
                            let end = trimmed.floor_char_boundary(MAX_REPO_RULES_BYTES);
                            format!("{}\n[... truncated at 16 KB ...]", &trimmed[..end])
                        } else {
                            trimmed.to_string()
                        };
                        return Some((cand, content));
                    }
                }
            }
        }
        if dir.join(".git").exists() {
            break;
        }
        if let Some(ref h) = home {
            if dir == h.as_path() {
                break;
            }
        }
        cur = dir.parent();
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub dir: PathBuf,
    pub body: String,
    pub helper_files: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SkillRegistry {
    skills: BTreeMap<String, SkillEntry>,
}

fn strip_yaml_quotes(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

pub fn parse_skill_frontmatter(raw: &str, fallback_name: &str) -> (String, String, String) {
    let normalized = raw.replace("\r\n", "\n");
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut body = normalized.as_str();

    if let Some(after_open) = normalized.strip_prefix("---\n") {
        if let Some(close_pos) = after_open.find("\n---") {
            let fm = &after_open[..close_pos];
            let rest = &after_open[close_pos + 4..];
            body = rest.strip_prefix('\n').unwrap_or(rest);
            for line in fm.lines() {
                let l = line.trim();
                if l.is_empty() || l.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = l.split_once(':') {
                    let key = k.trim().to_ascii_lowercase();
                    let val = strip_yaml_quotes(v);
                    if !val.is_empty() {
                        match key.as_str() {
                            "name" => name = Some(val),
                            "description" => description = Some(val),
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    let final_name = name.unwrap_or_else(|| fallback_name.to_string());
    let final_desc = description.unwrap_or_else(|| {
        body.lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| l.chars().take(140).collect::<String>())
            .unwrap_or_else(|| format!("Skill {final_name}"))
    });
    (final_name, final_desc, body.trim().to_string())
}

fn collect_skill_helper_files(skill_dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(base: &Path, cur: &Path, depth: usize, out: &mut Vec<String>) {
        if depth > 2 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(cur) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                walk(base, &p, depth + 1, out);
            } else if p.is_file() {
                if let Ok(rel) = p.strip_prefix(base) {
                    let rel_s = rel.to_string_lossy().to_string();
                    if rel_s != "SKILL.md" {
                        out.push(rel_s);
                    }
                }
            }
        }
    }
    walk(skill_dir, skill_dir, 0, &mut out);
    out.sort();
    out
}

impl SkillRegistry {
    /// Scan `<data_dir>/skills/*/SKILL.md` and `<cwd>/.modesty/skills/*/SKILL.md`.
    /// Repo-local skills override global skills of the same name.
    pub fn scan(data_dir: &Path, cwd: &Path) -> Self {
        let mut reg = Self::default();
        reg.scan_dir(&data_dir.join("skills"));
        reg.scan_dir(&cwd.join(".modesty").join("skills"));
        reg
    }

    fn scan_dir(&mut self, root: &Path) {
        let Ok(entries) = std::fs::read_dir(root) else {
            return;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            let skill_md = dir.join("SKILL.md");
            if !skill_md.is_file() {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&skill_md) else {
                continue;
            };
            let fallback_name = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "skill".to_string());
            let (name, description, body) = parse_skill_frontmatter(&raw, &fallback_name);
            let key = name.trim().to_ascii_lowercase();
            let helper_files = collect_skill_helper_files(&dir);
            self.skills.insert(
                key,
                SkillEntry {
                    name,
                    description,
                    path: skill_md,
                    dir,
                    body,
                    helper_files,
                },
            );
        }
    }

    /// Deterministic sorted 1-line catalog (`- <name>: <description>`).
    pub fn render_catalog(&self) -> String {
        let mut lines = Vec::with_capacity(self.skills.len());
        for entry in self.skills.values() {
            let desc = entry.description.replace('\n', " ");
            lines.push(format!("- {}: {}", entry.name, desc.trim()));
        }
        lines.join("\n")
    }

    pub fn get(&self, name: &str) -> Option<&SkillEntry> {
        let key = name.trim().to_ascii_lowercase();
        self.skills.get(&key)
    }

    pub fn list(&self) -> Vec<&SkillEntry> {
        self.skills.values().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Module 8: Smart Output Offloading (> 6 KB or > 120 lines)
// ---------------------------------------------------------------------------

const OFFLOAD_MAX_BYTES: usize = 6144;
const OFFLOAD_MAX_LINES: usize = 120;
const OFFLOAD_HEAD_LINES: usize = 45;
const OFFLOAD_TAIL_LINES: usize = 20;
const SCRATCH_RETENTION_SECS: u64 = 7 * 24 * 60 * 60;

fn sanitize_filename_token(raw: &str, max_len: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_len));
    for c in raw.chars() {
        if out.len() >= max_len {
            break;
        }
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "x".to_string()
    } else {
        out
    }
}

fn set_mode_0600(#[allow(unused_variables)] path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}

/// Offload oversized tool output (> 6144 bytes or > 120 lines) to `<data_dir>/scratch/` (`0o600`),
/// pruning scratch files older than 7 days, and returning a compact head+tail preview pointing to disk.
pub fn offload_large_tool_output(
    data_dir: &Path,
    session_id: &str,
    tool_name: &str,
    scrubbed_output: &str,
) -> String {
    let total_bytes = scrubbed_output.len();
    let lines: Vec<&str> = scrubbed_output.lines().collect();
    let total_lines = lines.len();
    if total_bytes <= OFFLOAD_MAX_BYTES && total_lines <= OFFLOAD_MAX_LINES {
        return scrubbed_output.to_string();
    }

    let scratch_dir = data_dir.join("scratch");
    let _ = std::fs::create_dir_all(&scratch_dir);

    // Best-effort prune of scratch files older than 7 days
    let now = SystemTime::now();
    if let Ok(entries) = std::fs::read_dir(&scratch_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if let Ok(mtime) = meta.modified() {
                    if let Ok(age) = now.duration_since(mtime) {
                        if age.as_secs() > SCRATCH_RETENTION_SECS {
                            let _ = std::fs::remove_file(&p);
                        }
                    }
                }
            }
        }
    }

    let sess8 = sanitize_filename_token(session_id, 8);
    let tool_tok = sanitize_filename_token(tool_name, 24);
    let short_uuid = &Uuid::new_v4().to_string()[..8];
    let file_path = scratch_dir.join(format!("{sess8}_{tool_tok}_{short_uuid}.txt"));
    if std::fs::write(&file_path, scrubbed_output).is_ok() {
        set_mode_0600(&file_path);
    }

    let kb = total_bytes as f64 / 1024.0;
    if total_lines > OFFLOAD_HEAD_LINES + OFFLOAD_TAIL_LINES {
        let omitted = total_lines - OFFLOAD_HEAD_LINES - OFFLOAD_TAIL_LINES;
        let head = lines[..OFFLOAD_HEAD_LINES]
            .iter()
            .map(|l| {
                if l.len() > 400 {
                    let e = l.floor_char_boundary(400);
                    format!("{}...", &l[..e])
                } else {
                    (*l).to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let tail = lines[total_lines - OFFLOAD_TAIL_LINES..]
            .iter()
            .map(|l| {
                if l.len() > 400 {
                    let e = l.floor_char_boundary(400);
                    format!("{}...", &l[..e])
                } else {
                    (*l).to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "{head}\n[... {omitted} lines / {kb:.1} KB offloaded to {} — use read_file or search_files to inspect specific lines ...]\n{tail}",
            file_path.display()
        )
    } else {
        // Few very long lines (e.g. minified JSON > 6 KB)
        let head_end = scrubbed_output.floor_char_boundary(2800.min(total_bytes));
        let tail_start = scrubbed_output.ceil_char_boundary(total_bytes.saturating_sub(1000));
        let head = &scrubbed_output[..head_end];
        let tail = &scrubbed_output[tail_start..];
        format!(
            "{head}\n[... {total_lines} lines / {kb:.1} KB offloaded to {} — use read_file or search_files to inspect specific lines ...]\n{tail}",
            file_path.display()
        )
    }
}

// ---------------------------------------------------------------------------
// Module 6: Git Tree Checkpoints (Zero-Disruption Temp Index)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointInfo {
    pub session_id: String,
    pub turn_id: String,
    pub ref_name: String,
    pub tree_hash: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointRestoreResult {
    pub ok: bool,
    pub session_id: String,
    pub turn_id: String,
    pub tree_hash: String,
    pub backup_ref: Option<String>,
    pub message: String,
}

struct TempPathGuard(PathBuf);
impl Drop for TempPathGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[derive(Debug, Clone)]
pub struct CheckpointManager {
    repo_dir: PathBuf,
}

impl CheckpointManager {
    pub fn new(repo_dir: PathBuf) -> Self {
        Self { repo_dir }
    }

    pub fn sanitize_ref_component(raw: &str) -> String {
        let s: String = raw
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let trimmed = s.trim_matches('_');
        if trimmed.is_empty() {
            "default".to_string()
        } else {
            trimmed.chars().take(64).collect()
        }
    }

    pub fn git_root(&self) -> Option<PathBuf> {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&self.repo_dir)
            .args(["rev-parse", "--show-toplevel"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if s.is_empty() {
            None
        } else {
            Some(PathBuf::from(s))
        }
    }

    /// Snapshot current working tree (tracked + untracked) into a git tree object via a temporary
    /// `GIT_INDEX_FILE` without touching the user's real `.git/index`, and store ref under
    /// `refs/modesty/checkpoints/<session_sanitized>/<turn_id>`.
    pub fn create_checkpoint(
        &self,
        session_id: &str,
        turn_id: &str,
        label: &str,
    ) -> Result<Option<CheckpointInfo>> {
        let Some(root) = self.git_root() else {
            return Ok(None);
        };
        let sess = Self::sanitize_ref_component(session_id);
        let turn = Self::sanitize_ref_component(turn_id);
        let ref_name = format!("refs/modesty/checkpoints/{sess}/{turn}");

        let tmp_index = std::env::temp_dir().join(format!("modesty-git-idx-{}.tmp", Uuid::new_v4()));
        let _guard = TempPathGuard(tmp_index.clone());

        // Seed temp index from HEAD if repo already has a commit
        let has_head = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["rev-parse", "--verify", "HEAD"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if has_head {
            let rt = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .env("GIT_INDEX_FILE", &tmp_index)
                .args(["read-tree", "HEAD"])
                .output()
                .context("git read-tree HEAD failed")?;
            if !rt.status.success() {
                anyhow::bail!(
                    "git read-tree HEAD failed: {}",
                    String::from_utf8_lossy(&rt.stderr).trim()
                );
            }
        }

        let add = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .env("GIT_INDEX_FILE", &tmp_index)
            .args(["add", "-A"])
            .output()
            .context("git add -A failed")?;
        if !add.status.success() {
            anyhow::bail!(
                "git add -A failed: {}",
                String::from_utf8_lossy(&add.stderr).trim()
            );
        }

        let wt = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .env("GIT_INDEX_FILE", &tmp_index)
            .args(["write-tree"])
            .output()
            .context("git write-tree failed")?;
        if !wt.status.success() {
            anyhow::bail!(
                "git write-tree failed: {}",
                String::from_utf8_lossy(&wt.stderr).trim()
            );
        }
        let tree_hash = String::from_utf8_lossy(&wt.stdout).trim().to_string();
        if tree_hash.is_empty() {
            anyhow::bail!("git write-tree returned empty hash");
        }

        let upd = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["update-ref", &ref_name, &tree_hash])
            .output()
            .context("git update-ref failed")?;
        if !upd.status.success() {
            anyhow::bail!(
                "git update-ref failed: {}",
                String::from_utf8_lossy(&upd.stderr).trim()
            );
        }

        Ok(Some(CheckpointInfo {
            session_id: session_id.to_string(),
            turn_id: turn,
            ref_name,
            tree_hash,
            label: label.to_string(),
        }))
    }

    pub fn list_checkpoints(&self, session_id: &str) -> Result<Vec<CheckpointInfo>> {
        let Some(root) = self.git_root() else {
            return Ok(Vec::new());
        };
        let sess = Self::sanitize_ref_component(session_id);
        let prefix = format!("refs/modesty/checkpoints/{sess}/");
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args([
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                &prefix,
            ])
            .output()
            .context("git for-each-ref failed")?;
        if !out.status.success() {
            return Ok(Vec::new());
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut items = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut parts = trimmed.split_whitespace();
            let Some(ref_name) = parts.next() else {
                continue;
            };
            let Some(tree_hash) = parts.next() else {
                continue;
            };
            let turn_id = ref_name
                .strip_prefix(&prefix)
                .unwrap_or(ref_name)
                .to_string();
            items.push(CheckpointInfo {
                session_id: session_id.to_string(),
                turn_id: turn_id.clone(),
                ref_name: ref_name.to_string(),
                tree_hash: tree_hash.to_string(),
                label: format!("Checkpoint {turn_id}"),
            });
        }
        items.reverse();
        Ok(items)
    }

    /// Restore the working tree to a previously saved checkpoint tree hash.
    /// Always saves a safety backup ref of the current working tree first, and restores
    /// using a temporary `GIT_INDEX_FILE` so the user's real `.git/index` stays intact.
    pub fn restore_checkpoint(
        &self,
        session_id: &str,
        turn_id: &str,
    ) -> Result<CheckpointRestoreResult> {
        let root = self
            .git_root()
            .ok_or_else(|| anyhow::anyhow!("workspace is not a git repository"))?;
        let sess = Self::sanitize_ref_component(session_id);
        let turn = Self::sanitize_ref_component(turn_id);
        let ref_name = format!("refs/modesty/checkpoints/{sess}/{turn}");

        let rev = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["rev-parse", "--verify", &ref_name])
            .output()
            .context("git rev-parse checkpoint failed")?;
        if !rev.status.success() {
            anyhow::bail!("checkpoint not found: {ref_name}");
        }
        let target_tree = String::from_utf8_lossy(&rev.stdout).trim().to_string();

        // Save safety backup of current working tree before restoring
        let backup_turn = format!(
            "pre-restore-{}-{}",
            Utc::now().format("%Y%m%d%H%M%S"),
            &Uuid::new_v4().to_string()[..6]
        );
        let backup_cp = self.create_checkpoint(session_id, &backup_turn, "safety backup")?;
        let backup_ref = backup_cp.as_ref().map(|c| c.ref_name.clone());
        let backup_tree = backup_cp.as_ref().map(|c| c.tree_hash.clone());

        // Restore working tree via temp GIT_INDEX_FILE:
        // Load backup_tree (current worktree state) into temp index, then `read-tree --reset -u target_tree`
        // so modified/deleted files are restored AND files created after checkpoint are cleanly removed.
        let tmp_index =
            std::env::temp_dir().join(format!("modesty-git-restore-{}.tmp", Uuid::new_v4()));
        let _guard = TempPathGuard(tmp_index.clone());
        if let Some(ref bt) = backup_tree {
            let seed = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .env("GIT_INDEX_FILE", &tmp_index)
                .args(["read-tree", bt])
                .output()
                .context("git read-tree backup failed")?;
            if !seed.status.success() {
                anyhow::bail!(
                    "git read-tree backup failed: {}",
                    String::from_utf8_lossy(&seed.stderr).trim()
                );
            }
        }
        let apply = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .env("GIT_INDEX_FILE", &tmp_index)
            .args(["read-tree", "--reset", "-u", &target_tree])
            .output()
            .context("git read-tree --reset -u failed")?;
        if !apply.status.success() {
            anyhow::bail!(
                "git restore checkpoint failed: {}",
                String::from_utf8_lossy(&apply.stderr).trim()
            );
        }

        let short_tree = &target_tree[..target_tree.len().min(10)];
        let message = format!(
            "Restored checkpoint '{turn}' (tree {short_tree}){}",
            backup_ref
                .as_deref()
                .map(|r| format!("; safety backup saved at {r}"))
                .unwrap_or_default()
        );
        Ok(CheckpointRestoreResult {
            ok: true,
            session_id: session_id.to_string(),
            turn_id: turn,
            tree_hash: target_tree,
            backup_ref,
            message,
        })
    }
}

// ---------------------------------------------------------------------------
// Module 3: Persistent Background Process Manager (`bg_task`)
// ---------------------------------------------------------------------------

const BG_RING_CAPACITY_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackgroundTaskInfo {
    pub id: String,
    pub label: String,
    pub command: String,
    pub cwd: String,
    pub status: String,
    pub running: bool,
    pub pid: Option<u32>,
    pub exit_code: Option<i32>,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub elapsed_secs: f64,
    pub log_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackgroundTaskOutput {
    pub id: String,
    pub status: String,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub elapsed_s: f64,
    pub output: String,
    pub log_path: String,
}

struct BgTaskMutable {
    status: String,
    running: bool,
    pid: Option<u32>,
    exit_code: Option<i32>,
    finished_at: Option<String>,
    finished_elapsed_secs: Option<f64>,
    ring: VecDeque<u8>,
}

struct BgTaskEntry {
    id: String,
    label: String,
    command: String,
    cwd: String,
    started_at: String,
    started_instant: Instant,
    log_path: PathBuf,
    state: std::sync::Mutex<BgTaskMutable>,
    stdin: Arc<Mutex<Option<tokio::process::ChildStdin>>>,
    kill_tx: std::sync::Mutex<Option<oneshot::Sender<()>>>,
}

impl BgTaskEntry {
    fn snapshot(&self) -> BackgroundTaskInfo {
        let g = self.state.lock().unwrap();
        let elapsed_secs = g
            .finished_elapsed_secs
            .unwrap_or_else(|| self.started_instant.elapsed().as_secs_f64());
        BackgroundTaskInfo {
            id: self.id.clone(),
            label: self.label.clone(),
            command: self.command.clone(),
            cwd: self.cwd.clone(),
            status: g.status.clone(),
            running: g.running,
            pid: g.pid,
            exit_code: g.exit_code,
            started_at: self.started_at.clone(),
            finished_at: g.finished_at.clone(),
            elapsed_secs,
            log_path: self.log_path.to_string_lossy().to_string(),
        }
    }

    fn append_output(&self, chunk: &[u8], redactor: &Arc<std::sync::RwLock<SecretRedactor>>) {
        let raw = String::from_utf8_lossy(chunk);
        let scrubbed = if let Ok(r) = redactor.read() {
            r.scrub(&raw)
        } else {
            raw.into_owned()
        };
        let bytes = scrubbed.as_bytes();
        {
            let mut g = self.state.lock().unwrap();
            let overflow = g
                .ring
                .len()
                .saturating_add(bytes.len())
                .saturating_sub(BG_RING_CAPACITY_BYTES);
            if overflow > 0 {
                let to_drop = overflow.min(g.ring.len());
                g.ring.drain(..to_drop);
            }
            if bytes.len() >= BG_RING_CAPACITY_BYTES {
                g.ring.clear();
                g.ring
                    .extend(&bytes[bytes.len() - BG_RING_CAPACITY_BYTES..]);
            } else {
                g.ring.extend(bytes);
            }
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
        {
            use std::io::Write;
            let _ = f.write_all(bytes);
        }
    }
}

pub struct BackgroundTaskManager {
    tasks_dir: PathBuf,
    tasks: Arc<Mutex<HashMap<String, Arc<BgTaskEntry>>>>,
}

impl BackgroundTaskManager {
    pub fn new(tasks_dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&tasks_dir);
        Self {
            tasks_dir,
            tasks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn spawn_task(
        &self,
        command: &str,
        cwd: &Path,
        label: Option<&str>,
        redactor: Arc<std::sync::RwLock<SecretRedactor>>,
    ) -> Result<BackgroundTaskInfo> {
        let _ = std::fs::create_dir_all(&self.tasks_dir);
        let id = format!("bg-{}", &Uuid::new_v4().to_string()[..8]);
        let log_path = self.tasks_dir.join(format!("{id}.log"));
        let _ = std::fs::write(&log_path, b"");
        set_mode_0600(&log_path);

        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-c")
            .arg(command)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn background command: {command}"))?;
        let pid = child.id();
        let child_stdin = child.stdin.take();
        let child_stdout = child.stdout.take();
        let child_stderr = child.stderr.take();

        let clean_label = label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| command.chars().take(60).collect());

        let (kill_tx, kill_rx) = oneshot::channel::<()>();
        let entry = Arc::new(BgTaskEntry {
            id: id.clone(),
            label: clean_label,
            command: command.to_string(),
            cwd: cwd.to_string_lossy().to_string(),
            started_at: Utc::now().to_rfc3339(),
            started_instant: Instant::now(),
            log_path,
            state: std::sync::Mutex::new(BgTaskMutable {
                status: "running".to_string(),
                running: true,
                pid,
                exit_code: None,
                finished_at: None,
                finished_elapsed_secs: None,
                ring: VecDeque::with_capacity(4096),
            }),
            stdin: Arc::new(Mutex::new(child_stdin)),
            kill_tx: std::sync::Mutex::new(Some(kill_tx)),
        });

        // Spawn stdout reader
        if let Some(mut out) = child_stdout {
            let e_clone = Arc::clone(&entry);
            let r_clone = Arc::clone(&redactor);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = out.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    e_clone.append_output(&buf[..n], &r_clone);
                }
            });
        }

        // Spawn stderr reader
        if let Some(mut err) = child_stderr {
            let e_clone = Arc::clone(&entry);
            let r_clone = Arc::clone(&redactor);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = err.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    e_clone.append_output(&buf[..n], &r_clone);
                }
            });
        }

        // Spawn lifecycle watcher (holds Child with kill_on_drop(true) until exit or SIGTERM->SIGKILL)
        let e_watch = Arc::clone(&entry);
        tokio::spawn(async move {
            tokio::select! {
                wait_res = child.wait() => {
                    let code = wait_res.ok().and_then(|s| s.code());
                    let mut g = e_watch.state.lock().unwrap();
                    g.running = false;
                    g.exit_code = code;
                    g.status = if code == Some(0) { "exited".to_string() } else { "failed".to_string() };
                    g.finished_at = Some(Utc::now().to_rfc3339());
                    g.finished_elapsed_secs = Some(e_watch.started_instant.elapsed().as_secs_f64());
                }
                _ = kill_rx => {
                    if let Some(p) = child.id() {
                        let _ = tokio::process::Command::new("kill")
                            .args(["-TERM", &p.to_string()])
                            .status()
                            .await;
                    }
                    let exited_gracefully = tokio::time::timeout(
                        Duration::from_millis(750),
                        child.wait(),
                    )
                    .await
                    .is_ok();
                    if !exited_gracefully {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                    }
                    let mut g = e_watch.state.lock().unwrap();
                    g.running = false;
                    g.status = "killed".to_string();
                    g.finished_at = Some(Utc::now().to_rfc3339());
                    g.finished_elapsed_secs = Some(e_watch.started_instant.elapsed().as_secs_f64());
                }
            }
            // Drop stdin pipe once process terminates
            *e_watch.stdin.lock().await = None;
        });

        let info = entry.snapshot();
        self.tasks.lock().await.insert(id, entry);
        Ok(info)
    }

    pub async fn list_tasks(&self) -> Vec<BackgroundTaskInfo> {
        let guard = self.tasks.lock().await;
        let mut items: Vec<BackgroundTaskInfo> = guard.values().map(|e| e.snapshot()).collect();
        items.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        items
    }

    pub async fn read_output(&self, id: &str, tail_lines: usize) -> Result<BackgroundTaskOutput> {
        let entry = self
            .tasks
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("background task not found: {id}"))?;
        let info = entry.snapshot();
        let raw_text = {
            let g = entry.state.lock().unwrap();
            let bytes: Vec<u8> = g.ring.iter().copied().collect();
            String::from_utf8_lossy(&bytes).into_owned()
        };
        let tail = tail_lines.clamp(1, 2000);
        let lines: Vec<&str> = raw_text.lines().collect();
        let output = if lines.len() > tail {
            lines[lines.len() - tail..].join("\n")
        } else {
            raw_text
        };
        Ok(BackgroundTaskOutput {
            id: info.id,
            status: info.status,
            running: info.running,
            exit_code: info.exit_code,
            elapsed_s: info.elapsed_secs,
            output,
            log_path: info.log_path,
        })
    }

    pub async fn send_input(&self, id: &str, input: &str) -> Result<String> {
        let entry = self
            .tasks
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("background task not found: {id}"))?;
        let mut stdin_guard = entry.stdin.lock().await;
        let stdin = stdin_guard
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("stdin is closed for task {id}"))?;
        stdin.write_all(input.as_bytes()).await?;
        stdin.flush().await?;
        Ok(format!("Sent {} bytes to task {id}.", input.len()))
    }

    pub async fn kill_task(&self, id: &str) -> Result<BackgroundTaskInfo> {
        let entry = self
            .tasks
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("background task not found: {id}"))?;
        let tx = entry.kill_tx.lock().unwrap().take();
        if let Some(tx) = tx {
            let _ = tx.send(());
            // Give the watcher a brief moment to complete SIGTERM/SIGKILL and update state
            for _ in 0..25 {
                if !entry.snapshot().running {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        }
        Ok(entry.snapshot())
    }
}

// ---------------------------------------------------------------------------
// Module 2: Native Subagent Delegation (`subagent` across Basalt GPU slots)
// ---------------------------------------------------------------------------

pub const SUBAGENT_MAX_CONCURRENT: usize = 4;
pub const SUBAGENT_MAX_DEPTH: u8 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentInfo {
    pub id: String,
    pub role: String,
    pub persona: String,
    pub read_only: bool,
    pub status: String,
    pub elapsed_ms: u64,
    pub tir_hops: usize,
    pub summary: String,
    pub prompt_preview: String,
}

/// Determine whether a subagent should be restricted to read-only tools.
pub fn subagent_is_read_only(explicit: Option<bool>, role: &str, persona: &str) -> bool {
    if let Some(v) = explicit {
        return v;
    }
    let r = role.trim().to_ascii_lowercase();
    let p = persona.trim().to_ascii_lowercase();
    matches!(
        r.as_str(),
        "research" | "researcher" | "reviewer" | "security-reviewer" | "audit"
    ) || matches!(
        p.as_str(),
        "research" | "researcher" | "reviewer" | "security-reviewer" | "audit"
    )
}

/// Filter parent tool schemas for a subagent:
/// - Always strips `subagent`, `ask_user`, and `self_rebuild` (depth guard & non-interactive safety).
/// - When `read_only == true`, only keeps read-only inspection/search/recall/skill tools.
pub fn filter_tools_for_subagent(tools: &[Value], read_only: bool) -> Vec<Value> {
    tools
        .iter()
        .filter(|spec| {
            let name = spec
                .pointer("/function/name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if matches!(name, "subagent" | "ask_user" | "self_rebuild") {
                return false;
            }
            if read_only {
                matches!(
                    name,
                    "read_file"
                        | "search_files"
                        | "web_search"
                        | "web_fetch"
                        | "hindsight_recall"
                        | "hindsight_reflect"
                        | "load_skill"
                )
            } else {
                true
            }
        })
        .cloned()
        .collect()
}

pub fn resolve_subagent_persona_prompt(role: &str, persona: &str) -> String {
    let persona_lower = persona.trim().to_ascii_lowercase();
    let lookup = match persona_lower.as_str() {
        "research" => "researcher",
        "reviewer" => "security-reviewer",
        other => other,
    };
    if let Some(p) = persona_by_name(lookup) {
        return p.system_prompt.to_string();
    }
    let role_lower = role.trim().to_ascii_lowercase();
    let role_lookup = match role_lower.as_str() {
        "research" => "researcher",
        "reviewer" => "security-reviewer",
        other => other,
    };
    if let Some(p) = persona_by_name(role_lookup) {
        return p.system_prompt.to_string();
    }
    let clean_role = if role.trim().is_empty() { "specialist" } else { role.trim() };
    format!(
        "You are a focused {clean_role} subagent delegated a single subtask on Basalt TIR v4. \
         Inspect primary sources directly, stay within scope, and return a concise, concrete report with exact file paths and evidence."
    )
}

struct SubagentWorkerCtx {
    basalt: BasaltClient,
    effects: Arc<EffectEngine>,
    plugins: Arc<Mutex<PluginRegistry>>,
    hindsight: HindsightClient,
    redactor: Arc<std::sync::RwLock<SecretRedactor>>,
    config: ModestyConfig,
    data_dir: PathBuf,
    active_model: String,
    active_thinking: ThinkingLevel,
    active_scope: Option<ScopeDefinition>,
    parent_session_id: String,
    force_auto: bool,
    tools: Vec<Value>,
}

struct SubagentHandle {
    info: SubagentInfo,
    started: Instant,
    watch_rx: watch::Receiver<Option<SubagentInfo>>,
    abort_handle: tokio::task::AbortHandle,
}

pub struct SubagentManager {
    pub max_concurrent: usize,
    pub max_depth: u8,
    entries: Arc<Mutex<HashMap<String, SubagentHandle>>>,
}

impl Default for SubagentManager {
    fn default() -> Self {
        Self::new(SUBAGENT_MAX_CONCURRENT, SUBAGENT_MAX_DEPTH)
    }
}

impl SubagentManager {
    pub fn new(max_concurrent: usize, max_depth: u8) -> Self {
        Self {
            max_concurrent: max_concurrent.max(1),
            max_depth,
            entries: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn active_count(&self) -> usize {
        self.entries
            .lock()
            .await
            .values()
            .filter(|h| h.info.status == "running")
            .count()
    }

    pub fn validate_depth(&self, current_depth: u8) -> Result<()> {
        if current_depth >= self.max_depth {
            anyhow::bail!(
                "subagent max depth ({}) reached; nested subagents are disabled",
                self.max_depth
            );
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn spawn(
        &self,
        current_depth: u8,
        role: String,
        persona: String,
        prompt: String,
        read_only: bool,
        max_steps: usize,
        ctx: SubagentWorkerCtx,
        parent_tx: UnboundedSender<StreamEvent>,
    ) -> Result<(SubagentInfo, watch::Receiver<Option<SubagentInfo>>)> {
        self.validate_depth(current_depth)?;
        {
            let guard = self.entries.lock().await;
            let running = guard.values().filter(|h| h.info.status == "running").count();
            if running >= self.max_concurrent {
                anyhow::bail!(
                    "subagent concurrency limit ({}) reached; wait for or kill an active subagent first",
                    self.max_concurrent
                );
            }
        }

        let id = format!("sub-{}", &Uuid::new_v4().to_string()[..8]);
        let prompt_preview: String = prompt.chars().take(160).collect();
        let initial_info = SubagentInfo {
            id: id.clone(),
            role: role.clone(),
            persona: persona.clone(),
            read_only,
            status: "running".to_string(),
            elapsed_ms: 0,
            tir_hops: 0,
            summary: String::new(),
            prompt_preview: prompt_preview.clone(),
        };

        let _ = parent_tx.send(StreamEvent::SubagentStart {
            id: id.clone(),
            role: role.clone(),
            persona: persona.clone(),
            prompt_preview: prompt_preview.clone(),
        });

        let (watch_tx, watch_rx) = watch::channel::<Option<SubagentInfo>>(None);
        let entries_arc = Arc::clone(&self.entries);
        let id_task = id.clone();
        let role_task = role.clone();
        let persona_task = persona.clone();
        let preview_task = prompt_preview.clone();
        let started = Instant::now();

        let join = tokio::spawn(async move {
            let (status, tir_hops, summary) =
                run_subagent_worker(&id_task, &role_task, &persona_task, &prompt, read_only, max_steps, ctx)
                    .await;
            let elapsed_ms = started.elapsed().as_millis() as u64;
            let final_info = SubagentInfo {
                id: id_task.clone(),
                role: role_task.clone(),
                persona: persona_task.clone(),
                read_only,
                status: status.clone(),
                elapsed_ms,
                tir_hops,
                summary: summary.clone(),
                prompt_preview: preview_task,
            };
            {
                let mut g = entries_arc.lock().await;
                if let Some(h) = g.get_mut(&id_task) {
                    h.info = final_info.clone();
                }
            }
            let _ = watch_tx.send(Some(final_info));
            let _ = parent_tx.send(StreamEvent::SubagentDone {
                id: id_task,
                role: role_task,
                status,
                elapsed_ms,
                tir_hops,
                summary,
            });
        });

        let handle = SubagentHandle {
            info: initial_info.clone(),
            started,
            watch_rx: watch_rx.clone(),
            abort_handle: join.abort_handle(),
        };
        self.entries.lock().await.insert(id, handle);
        Ok((initial_info, watch_rx))
    }

    pub async fn list(&self) -> Vec<SubagentInfo> {
        let g = self.entries.lock().await;
        let mut out: Vec<SubagentInfo> = g
            .values()
            .map(|h| {
                let mut info = h.info.clone();
                if info.status == "running" {
                    info.elapsed_ms = h.started.elapsed().as_millis() as u64;
                }
                info
            })
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub async fn wait(&self, ids: Option<Vec<String>>, timeout_secs: u64) -> Vec<SubagentInfo> {
        let targets: Vec<(String, watch::Receiver<Option<SubagentInfo>>)> = {
            let g = self.entries.lock().await;
            match ids {
                Some(ref req_ids) if !req_ids.is_empty() => req_ids
                    .iter()
                    .filter_map(|id| g.get(id).map(|h| (id.clone(), h.watch_rx.clone())))
                    .collect(),
                _ => g
                    .iter()
                    .filter(|(_, h)| h.info.status == "running")
                    .map(|(id, h)| (id.clone(), h.watch_rx.clone()))
                    .collect(),
            }
        };

        let deadline = Duration::from_secs(timeout_secs.clamp(5, 600));
        let mut results = Vec::with_capacity(targets.len());
        for (id, mut rx) in targets {
            let done = tokio::time::timeout(deadline, async {
                loop {
                    if let Some(info) = rx.borrow().clone() {
                        return Some(info);
                    }
                    if rx.changed().await.is_err() {
                        return None;
                    }
                }
            })
            .await
            .ok()
            .flatten();

            if let Some(info) = done {
                results.push(info);
            } else if let Some(h) = self.entries.lock().await.get(&id) {
                let mut info = h.info.clone();
                info.elapsed_ms = h.started.elapsed().as_millis() as u64;
                results.push(info);
            }
        }
        results
    }

    pub async fn kill(
        &self,
        id: &str,
        parent_tx: Option<&UnboundedSender<StreamEvent>>,
    ) -> Result<SubagentInfo> {
        let mut g = self.entries.lock().await;
        let h = g
            .get_mut(id)
            .ok_or_else(|| anyhow::anyhow!("subagent not found: {id}"))?;
        h.abort_handle.abort();
        h.info.status = "killed".to_string();
        h.info.elapsed_ms = h.started.elapsed().as_millis() as u64;
        if h.info.summary.is_empty() {
            h.info.summary = "Killed by parent agent.".to_string();
        }
        let info = h.info.clone();
        if let Some(tx) = parent_tx {
            let _ = tx.send(StreamEvent::SubagentDone {
                id: info.id.clone(),
                role: info.role.clone(),
                status: info.status.clone(),
                elapsed_ms: info.elapsed_ms,
                tir_hops: info.tir_hops,
                summary: info.summary.clone(),
            });
        }
        Ok(info)
    }
}

async fn run_subagent_worker(
    id: &str,
    role: &str,
    persona: &str,
    prompt: &str,
    read_only: bool,
    max_steps: usize,
    ctx: SubagentWorkerCtx,
) -> (String, usize, String) {
    let mut sys_sections = vec![resolve_subagent_persona_prompt(role, persona)];
    if let Some((path, rules)) = load_repo_rules(Path::new(&ctx.config.cwd)) {
        let fname = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "MODESTY.md".to_string());
        sys_sections.push(format!("## Repository Rules (`{fname}`)\n{rules}"));
    }
    if let Some(ref sc) = ctx.active_scope {
        let mut note = format!(
            "## Inherited Scope: `{}` ({})\n- Hindsight bank: `{}`\n- RSI export: {}",
            sc.name,
            sc.label,
            sc.hindsight_bank,
            if sc.no_rsi_export {
                "LOCKED (no_rsi_export=true)"
            } else {
                "enabled"
            }
        );
        if !sc.allowed_roots.is_empty() {
            note.push_str(&format!("\n- Allowed roots: {}", sc.allowed_roots.join(", ")));
        }
        if !sc.denied_subpaths.is_empty() {
            note.push_str(&format!(
                "\n- Denied subpaths: {}",
                sc.denied_subpaths.join(", ")
            ));
        }
        sys_sections.push(note);
    }
    if read_only {
        sys_sections.push(
            "## Mode\nRead-only subagent: inspect, analyze, and report findings without mutating files."
                .to_string(),
        );
    }

    let mut messages = vec![
        ChatMessage {
            role: "system".to_string(),
            content: sys_sections.join("\n\n"),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
        },
        ChatMessage {
            role: "user".to_string(),
            content: prompt.to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
        },
    ];

    let sub_tools = filter_tools_for_subagent(&ctx.tools, read_only);
    let scope_name = ctx.active_scope.as_ref().map(|s| s.name.clone());
    let opts = BasaltRequestOptions {
        scope: scope_name.clone(),
        session_header: Some(format!("sub_{id}")),
        temperature: None,
    };

    let steps = max_steps.clamp(1, 20);
    let mut total_tir_hops = 0usize;
    let mut final_content = String::new();

    for _step in 0..steps {
        let (sub_tx, _sub_rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
        let comp = match ctx
            .basalt
            .stream_chat_with_options(
                &ctx.active_model,
                ctx.active_thinking,
                &messages,
                &sub_tools,
                &opts,
                sub_tx,
            )
            .await
        {
            Ok(c) => c,
            Err(e) => {
                return (
                    "error".to_string(),
                    total_tir_hops,
                    format!("subagent request failed: {e}"),
                );
            }
        };

        total_tir_hops += comp.tir_hops.len();
        if !comp.content.trim().is_empty() {
            final_content = comp.content.clone();
        }
        messages.push(ChatMessage {
            role: "assistant".to_string(),
            content: comp.content.clone(),
            reasoning_content: if comp.reasoning.is_empty() {
                None
            } else {
                Some(comp.reasoning.clone())
            },
            tool_call_id: None,
            name: None,
            tool_calls: if comp.tool_calls.is_empty() {
                None
            } else {
                Some(json!(comp.tool_calls))
            },
            images: None,
        });

        if comp.tool_calls.is_empty() {
            break;
        }

        for tc in comp.tool_calls {
            let allowed = sub_tools
                .iter()
                .any(|s| s.pointer("/function/name").and_then(|v| v.as_str()) == Some(tc.name.as_str()));
            let tool_out = if !allowed {
                format!("DENIED: tool '{}' is not permitted in this subagent.", tc.name)
            } else {
                execute_subagent_tool(&ctx, &tc, scope_name.as_deref()).await
            };
            let scrubbed = if let Ok(r) = ctx.redactor.read() {
                r.scrub(&tool_out)
            } else {
                tool_out
            };
            let compact =
                offload_large_tool_output(&ctx.data_dir, &ctx.parent_session_id, &tc.name, &scrubbed);
            messages.push(ChatMessage {
                role: "tool".to_string(),
                content: compact,
                reasoning_content: None,
                tool_call_id: Some(tc.id),
                name: Some(tc.name),
                tool_calls: None,
                images: None,
            });
        }
    }

    let summary = if final_content.trim().is_empty() {
        "Subagent finished without a text summary.".to_string()
    } else {
        final_content
    };
    ("done".to_string(), total_tir_hops, summary)
}

async fn execute_subagent_tool(
    ctx: &SubagentWorkerCtx,
    tc: &ToolCall,
    scope_name: Option<&str>,
) -> String {
    let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
    let target_path = args
        .get("path")
        .or_else(|| args.get("repo_dir"))
        .and_then(|v| v.as_str());
    let pre = ctx
        .effects
        .run_hooks(
            HookEvent::PreToolUse,
            &ctx.parent_session_id,
            &tc.name,
            target_path,
            scope_name,
            args.clone(),
        )
        .await;
    if pre.blocked {
        return format!("Blocked by PreToolUse hook: {}", pre.feedback);
    }

    match tc.name.as_str() {
        "read_file" => {
            let raw_path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let full_path = if Path::new(raw_path).is_absolute() {
                PathBuf::from(raw_path)
            } else {
                PathBuf::from(&ctx.config.cwd).join(raw_path)
            };
            let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(1).max(1) as usize;
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(200).clamp(1, 500) as usize;
            match tokio::task::spawn_blocking(move || std::fs::read_to_string(&full_path))
                .await
                .unwrap_or_else(|e| Err(std::io::Error::other(e)))
            {
                Ok(content) => {
                    let mut out_buf = String::new();
                    for (i, l) in content.lines().enumerate().skip(offset - 1).take(limit) {
                        if !out_buf.is_empty() {
                            out_buf.push('\n');
                        }
                        use std::fmt::Write;
                        let _ = write!(&mut out_buf, "{:>4}| {}", i + 1, l);
                    }
                    out_buf
                }
                Err(e) => format!("read_file error: {e}"),
            }
        }
        "search_files" => {
            let pattern = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
            let base_raw = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            let full_path = if Path::new(base_raw).is_absolute() {
                PathBuf::from(base_raw)
            } else {
                PathBuf::from(&ctx.config.cwd).join(base_raw)
            };
            let target = args.get("target").and_then(|v| v.as_str()).unwrap_or("content");
            let glob_arg = args.get("glob").and_then(|v| v.as_str());
            let mut cmd = if target == "files" || (pattern.is_empty() && glob_arg.is_some()) {
                let g = glob_arg.unwrap_or(if pattern.is_empty() { "*" } else { pattern });
                let mut c = tokio::process::Command::new("find");
                c.arg(&full_path).arg("-maxdepth").arg("5").arg("-name").arg(g);
                c
            } else {
                // ripgrep, not grep -rn: it skips binary file contents and walks
                // in parallel. The 25s timeout + kill_on_drop below mean a search
                // over a huge tree can never stall a turn again.
                let mut c = tokio::process::Command::new("rg");
                c.arg("-n")
                    .arg("--no-heading")
                    .arg("--hidden")
                    .arg("--max-columns")
                    .arg("400")
                    .arg("-g")
                    .arg("!**/target/**")
                    .arg("-g")
                    .arg("!**/.cache/**");
                if args.get("ignore_case").and_then(|v| v.as_bool()).unwrap_or(false) {
                    c.arg("-i");
                }
                if let Some(g) = glob_arg {
                    c.arg("-g").arg(g);
                }
                c.arg("-e").arg(pattern).arg(&full_path);
                c
            };
            cmd.kill_on_drop(true);
            let out = match tokio::time::timeout(std::time::Duration::from_secs(25), cmd.output()).await {
                Ok(r) => r,
                Err(_) => Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "search_files timed out after 25s - narrow the path or add a glob filter",
                )),
            };
            match out {
                Ok(o) => String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .take(120)
                    .collect::<Vec<_>>()
                    .join("\n"),
                Err(e) => format!("search_files error: {e}"),
            }
        }
        "load_skill" => {
            let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let reg = SkillRegistry::scan(&ctx.data_dir, Path::new(&ctx.config.cwd));
            format_loaded_skill(&reg, name).1
        }
        "hindsight_recall" => {
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let budget = args.get("budget").and_then(|v| v.as_str()).unwrap_or("mid");
            let hs = match ctx.active_scope.as_ref() {
                Some(sc) if !sc.hindsight_bank.trim().is_empty() => {
                    ctx.hindsight.with_bank(&sc.hindsight_bank)
                }
                _ => ctx.hindsight.clone(),
            };
            hs.recall(query, budget, 1200)
                .await
                .unwrap_or_else(|e| format!("hindsight_recall error: {e}"))
        }
        "hindsight_reflect" => {
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let budget = args.get("budget").and_then(|v| v.as_str()).unwrap_or("mid");
            let hs = match ctx.active_scope.as_ref() {
                Some(sc) if !sc.hindsight_bank.trim().is_empty() => {
                    ctx.hindsight.with_bank(&sc.hindsight_bank)
                }
                _ => ctx.hindsight.clone(),
            };
            hs.reflect(query, budget)
                .await
                .unwrap_or_else(|e| format!("hindsight_reflect error: {e}"))
        }
        _ => {
            let eff = tool_call_to_effect_with_cwd(&ctx.config.cwd, tc);
            let decision = match ctx.effects.evaluate(&eff) {
                EffectDecision::Confirm if ctx.force_auto => EffectDecision::Auto,
                other => other,
            };
            match decision {
                EffectDecision::Auto => {
                    let mut outcome = if let EffectRequest::PluginTool {
                        ref plugin,
                        ref tool,
                        ref args,
                    } = eff
                    {
                        let effective_args = ModestyRuntime::inject_kindle_page_origin(
                            plugin,
                            tool,
                            args,
                            &ctx.parent_session_id,
                            None,
                        );
                        let mut reg = ctx.plugins.lock().await;
                        match reg.call_tool(plugin, tool, effective_args).await {
                            Ok(o) => EffectOutcome {
                                ok: true,
                                status: "ok".to_string(),
                                output: o,
                                audit_id: Uuid::new_v4().to_string(),
                            },
                            Err(e) => EffectOutcome {
                                ok: false,
                                status: "error".to_string(),
                                output: e.to_string(),
                                audit_id: Uuid::new_v4().to_string(),
                            },
                        }
                    } else {
                        ctx.effects
                            .execute(&ctx.parent_session_id, &eff, "subagent_auto")
                            .await
                    };
                    if matches!(
                        tc.name.as_str(),
                        "write_file" | "edit_file" | "apply_verified_diff" | "terminal" | "exec"
                    ) {
                        let post = ctx
                            .effects
                            .run_hooks(
                                HookEvent::PostToolUse,
                                &ctx.parent_session_id,
                                &tc.name,
                                target_path,
                                scope_name,
                                json!({"args": args, "ok": outcome.ok, "status": outcome.status}),
                            )
                            .await;
                        if !post.feedback.trim().is_empty() {
                            outcome.output.push_str("\n\n[PostToolUse hook feedback]\n");
                            outcome.output.push_str(post.feedback.trim());
                        }
                    }
                    outcome.output
                }
                EffectDecision::Confirm => format!(
                    "CONFIRM REQUIRED: '{}' requires user approval; return to parent agent to request confirmation.",
                    tc.name
                ),
                EffectDecision::Deny => {
                    let out = ctx
                        .effects
                        .record_denied(&ctx.parent_session_id, &eff, "denied in subagent");
                    format!("DENIED: {}", out.output)
                }
            }
        }
    }
}

fn format_loaded_skill(reg: &SkillRegistry, name: &str) -> (bool, String) {
    if let Some(entry) = reg.get(name) {
        let mut out = format!(
            "# Skill: {}\nPath: {}\n\n{}",
            entry.name,
            entry.path.display(),
            entry.body
        );
        if !entry.helper_files.is_empty() {
            out.push_str("\n\n## Helper Files\n");
            for rel in &entry.helper_files {
                let full = entry.dir.join(rel);
                out.push_str(&format!("- {} ({})\n", rel, full.display()));
            }
        }
        (true, out)
    } else {
        let available: Vec<&str> = reg.list().into_iter().map(|s| s.name.as_str()).collect();
        if available.is_empty() {
            (false, format!("Skill '{name}' not found (no skills installed)."))
        } else {
            (
                false,
                format!(
                    "Skill '{name}' not found. Available skills: {}",
                    available.join(", ")
                ),
            )
        }
    }
}

fn plan_steps_to_todos(steps: &[PlanStep]) -> Vec<TodoItem> {
    steps
        .iter()
        .enumerate()
        .map(|(i, s)| TodoItem {
            id: (i + 1).to_string(),
            content: s.text.clone(),
            status: s.status.clone(),
        })
        .collect()
}

fn tool_call_to_effect_with_cwd(default_cwd: &str, tc: &ToolCall) -> EffectRequest {
    let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
    match tc.name.as_str() {
        "apply_verified_diff" => {
            let repo_dir = args
                .get("repo_dir")
                .or_else(|| args.get("path"))
                .and_then(|v| v.as_str())
                .unwrap_or(default_cwd)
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
        "web_search" => EffectRequest::WebSearchEx {
            query: args
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            count: args.get("count").and_then(|v| v.as_u64()).unwrap_or(5) as u32,
            domain: args
                .get("domain")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            recency: args
                .get("recency")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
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
    pub bg_tasks: Arc<BackgroundTaskManager>,
    pub subagents: Arc<SubagentManager>,
    pub checkpoints: CheckpointManager,
    pending_asks: Arc<Mutex<HashMap<String, oneshot::Sender<AskUserResponse>>>>,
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
        // Module 1: Populate search API keys from vault + env MODESTY_SEARXNG_URL
        effects.set_search_keys(extract_search_keys_from_vault(&vault));
        // Module 5: Register workspace directory for repo-level hooks
        effects.set_hooks_repo_dir(Some(PathBuf::from(&config.cwd)));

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
        let bg_tasks = Arc::new(BackgroundTaskManager::new(data_dir.join("tasks")));
        let subagents = Arc::new(SubagentManager::default());
        let checkpoints = CheckpointManager::new(PathBuf::from(&config.cwd));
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
            bg_tasks,
            subagents,
            checkpoints,
            pending_asks: Arc::new(Mutex::new(HashMap::new())),
            vault_mtime: Mutex::new(initial_vault_mtime),
        });
        Ok(runtime)
    }

    pub async fn list_bg_tasks(&self) -> Vec<BackgroundTaskInfo> {
        self.bg_tasks.list_tasks().await
    }

    pub async fn read_bg_task_output(&self, id: &str, tail: usize) -> Result<BackgroundTaskOutput> {
        self.bg_tasks.read_output(id, tail).await
    }

    pub async fn send_bg_task_input(&self, id: &str, input: &str) -> Result<String> {
        self.bg_tasks.send_input(id, input).await
    }

    pub async fn kill_bg_task(&self, id: &str) -> Result<BackgroundTaskInfo> {
        let info = self.bg_tasks.kill_task(id).await?;
        self.effects.record_custom_audit(
            "bg_task",
            "bg_task_kill",
            &format!("Killed background task {} ({})", info.id, info.command),
            "killed",
            true,
            &format!("status={}", info.status),
        );
        Ok(info)
    }

    pub fn list_checkpoints(&self, session_id: &str) -> Result<Vec<CheckpointInfo>> {
        self.checkpoints.list_checkpoints(session_id)
    }

    pub fn restore_checkpoint(
        &self,
        session_id: &str,
        turn_id: &str,
    ) -> Result<CheckpointRestoreResult> {
        let res = self.checkpoints.restore_checkpoint(session_id, turn_id)?;
        self.effects.record_custom_audit(
            session_id,
            "checkpoint_restore",
            &format!(
                "Restored checkpoint '{}' (tree {})",
                res.turn_id,
                &res.tree_hash[..res.tree_hash.len().min(10)]
            ),
            "restored",
            res.ok,
            &res.message,
        );
        Ok(res)
    }

    pub async fn get_session_todos(&self, session_id: &str) -> Result<Vec<TodoItem>> {
        self.sessions.get_session_todos(session_id).await
    }

    pub async fn resolve_ask_user(
        &self,
        id: &str,
        answer: String,
        selected: Vec<String>,
    ) -> bool {
        let tx = self.pending_asks.lock().await.remove(id);
        match tx {
            Some(sender) => sender.send(AskUserResponse { answer, selected }).is_ok(),
            None => false,
        }
    }

    pub async fn wait_ask_user(
        &self,
        question: String,
        options: Vec<String>,
        multi_select: bool,
        timeout: Duration,
        stream_tx: &UnboundedSender<StreamEvent>,
    ) -> EffectOutcome {
        let id = Uuid::new_v4().to_string();
        let (resp_tx, resp_rx) = oneshot::channel::<AskUserResponse>();
        self.pending_asks.lock().await.insert(id.clone(), resp_tx);
        let _ = stream_tx.send(StreamEvent::AskUser {
            id: id.clone(),
            question: question.clone(),
            options,
            multi_select,
        });
        match tokio::time::timeout(timeout, resp_rx).await {
            Ok(Ok(resp)) => {
                let mut parts = Vec::new();
                if !resp.answer.trim().is_empty() {
                    parts.push(resp.answer.trim().to_string());
                }
                if !resp.selected.is_empty() {
                    let sel = resp.selected.join(", ");
                    if parts.is_empty() || parts[0] != sel {
                        parts.push(format!("selected: [{sel}]"));
                    }
                }
                let reply = if parts.is_empty() {
                    "(empty answer)".to_string()
                } else {
                    parts.join(" | ")
                };
                EffectOutcome {
                    ok: true,
                    status: "ok".to_string(),
                    output: format!("User answered '{question}': {reply}"),
                    audit_id: Uuid::new_v4().to_string(),
                }
            }
            Ok(Err(_)) => {
                self.pending_asks.lock().await.remove(&id);
                EffectOutcome {
                    ok: false,
                    status: "cancelled".to_string(),
                    output: "ask_user cancelled before user replied.".to_string(),
                    audit_id: Uuid::new_v4().to_string(),
                }
            }
            Err(_) => {
                self.pending_asks.lock().await.remove(&id);
                EffectOutcome {
                    ok: false,
                    status: "timeout".to_string(),
                    output: "ask_user timed out waiting for user response.".to_string(),
                    audit_id: Uuid::new_v4().to_string(),
                }
            }
        }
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
        let (fresh, search_keys) = {
            let v = self.vault.read().await;
            (v.redactor(), extract_search_keys_from_vault(&v))
        };
        if let Ok(mut guard) = self.redactor.write() {
            *guard = fresh;
        }
        self.effects.set_search_keys(search_keys);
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
        // Module 4: Deterministic per-repo rules (MODESTY.md / AGENTS.md / .modesty/rules.md, capped at 16 KB)
        if let Some((rule_path, rules)) = load_repo_rules(Path::new(&self.config.cwd)) {
            let rule_label = rule_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "MODESTY.md".to_string());
            sections.push(format!("## Repository Rules (`{rule_label}`)\n{rules}"));
        }
        // Module 4: Deterministic sorted 1-line skill catalog (full body loaded on demand via load_skill)
        let skill_reg = SkillRegistry::scan(&self.data_dir_path(), Path::new(&self.config.cwd));
        if !skill_reg.is_empty() {
            sections.push(format!(
                "## Available Skills (call `load_skill` to read full instructions)\n{}",
                skill_reg.render_catalog()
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
            let search_keys = extract_search_keys_from_vault(&fresh);
            {
                let mut guard = self.vault.write().await;
                *guard = fresh;
            }
            if let Ok(mut rg) = self.redactor.write() {
                *rg = fresh_redactor;
            }
            self.effects.set_search_keys(search_keys);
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
                                "count": {"type": "integer", "description": "Max results to return (1-10, default 5)"},
                                "domain": {"type": "string", "description": "Optional domain restriction (e.g. docs.rs, github.com)"},
                                "recency": {"type": "string", "enum": ["day", "week", "month", "year"], "description": "Optional recency filter"}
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
                json!({
                    "type": "function",
                    "function": {
                        "name": "subagent",
                        "description": "Delegate focused subtasks to concurrent specialist subagents across Basalt GPU slots. Actions: spawn, wait, list, kill.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "action": {"type": "string", "enum": ["spawn", "wait", "list", "kill"]},
                                "role": {"type": "string", "description": "Short specialist role label (e.g. research, reviewer, coder)"},
                                "persona": {"type": "string", "description": "Persona name (coder, researcher, security-reviewer, accountant)"},
                                "prompt": {"type": "string", "description": "Self-contained subtask prompt (for action=spawn)"},
                                "read_only": {"type": "boolean", "description": "Restrict to read-only tools (default true for research/reviewer)"},
                                "wait": {"type": "boolean", "description": "Wait for completion before returning (default true)"},
                                "max_steps": {"type": "integer", "description": "Max tool rounds (1-20, default 8)"},
                                "ids": {"type": "array", "items": {"type": "string"}, "description": "Subagent IDs (for action=wait)"},
                                "timeout_secs": {"type": "integer", "description": "Wait timeout in seconds (default 180)"},
                                "id": {"type": "string", "description": "Subagent ID (for action=kill)"}
                            },
                            "required": ["action"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "bg_task",
                        "description": "Run and manage persistent background shell processes (dev servers, watchers, long builds). Actions: run, list, output, send, kill.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "action": {"type": "string", "enum": ["run", "list", "output", "send", "kill"]},
                                "command": {"type": "string", "description": "Shell command (for action=run)"},
                                "cwd": {"type": "string", "description": "Optional working directory (for action=run)"},
                                "label": {"type": "string", "description": "Optional short label (for action=run)"},
                                "id": {"type": "string", "description": "Task ID (for output, send, kill)"},
                                "tail_lines": {"type": "integer", "description": "Number of tail lines (for output, default 80)"},
                                "input": {"type": "string", "description": "Text written to stdin (for action=send)"}
                            },
                            "required": ["action"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "load_skill",
                        "description": "Load the full SKILL.md instructions and helper script list for a skill from the Available Skills catalog.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "name": {"type": "string", "description": "Skill name from the catalog"}
                            },
                            "required": ["name"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "ask_user",
                        "description": "Ask the user a structured clarifying question and pause until they answer. Use only when genuine ambiguity blocks progress.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "question": {"type": "string", "description": "Clear concise question for the user"},
                                "options": {"type": "array", "items": {"type": "string"}, "description": "Suggested choices"},
                                "multi_select": {"type": "boolean", "description": "Allow selecting multiple choices (default false)"}
                            },
                            "required": ["question"]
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
        self.all_tool_specs_for_scope(None).await
    }

    /// Return built-in tool specs plus MCP plugin tool specs filtered by `scope.enabled_plugins`.
    /// When `enabled_plugins` is empty (or contains `"*"` / `"all"`), all installed plugins pass.
    pub async fn all_tool_specs_for_scope(&self, scope: Option<&ScopeDefinition>) -> Vec<Value> {
        let mut specs = Self::builtin_tool_specs();
        let plugin_specs = {
            let plugins = self.plugins.lock().await;
            plugins.openai_tool_specs()
        };
        specs.extend(Self::filter_plugin_specs_for_scope(plugin_specs, scope));
        specs
    }

    fn filter_plugin_specs_for_scope(
        plugin_specs: Vec<Value>,
        scope: Option<&ScopeDefinition>,
    ) -> Vec<Value> {
        let Some(sc) = scope else {
            return plugin_specs;
        };
        if sc.enabled_plugins.is_empty()
            || sc
                .enabled_plugins
                .iter()
                .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("all"))
        {
            return plugin_specs;
        }
        plugin_specs
            .into_iter()
            .filter(|spec| {
                let name = spec
                    .pointer("/function/name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let plugin_name = name
                    .strip_prefix("mcp__")
                    .and_then(|rest| rest.split("__").next())
                    .unwrap_or(name);
                sc.enabled_plugins
                    .iter()
                    .any(|allowed| allowed.trim().eq_ignore_ascii_case(plugin_name))
            })
            .collect()
    }

    async fn all_tool_specs_cow_for_scope(
        &self,
        scope: Option<&ScopeDefinition>,
    ) -> Cow<'static, [Value]> {
        let plugin_specs = {
            let plugins = self.plugins.lock().await;
            plugins.openai_tool_specs()
        };
        let filtered = Self::filter_plugin_specs_for_scope(plugin_specs, scope);
        if filtered.is_empty() {
            Cow::Borrowed(Self::builtin_tool_specs_ref())
        } else {
            let mut specs = Self::builtin_tool_specs_ref().to_vec();
            specs.extend(filtered);
            Cow::Owned(specs)
        }
    }

    pub fn inject_kindle_page_origin(
        plugin: &str,
        tool: &str,
        args: &Value,
        session_id: &str,
        session_title: Option<&str>,
    ) -> Value {
        let is_kindle_publish = matches!(
            tool,
            "kindle_page_publish"
                | "kindle_page_patch"
                | "kindle_webpage_publish"
                | "live_page_publish"
                | "live_page_patch"
                | "live_page_publish_url"
        ) || (plugin.eq_ignore_ascii_case("kindle-pages")
            && (tool.contains("publish") || tool.contains("patch")));
        if !is_kindle_publish {
            return args.clone();
        }
        let mut out = args.clone();
        if let Some(obj) = out.as_object_mut() {
            let has_source = obj
                .get("source")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty());
            if !has_source {
                obj.insert("source".to_string(), Value::String("modesty".to_string()));
            }
            let has_sid = obj
                .get("session_id")
                .or_else(|| obj.get("sessionId"))
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty());
            if !has_sid && !session_id.trim().is_empty() {
                obj.insert(
                    "session_id".to_string(),
                    Value::String(session_id.trim().to_string()),
                );
            }
            let has_title = obj
                .get("session_title")
                .or_else(|| obj.get("sessionTitle"))
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty());
            if !has_title {
                if let Some(title) = session_title.map(str::trim).filter(|s| !s.is_empty()) {
                    obj.insert(
                        "session_title".to_string(),
                        Value::String(title.to_string()),
                    );
                }
            }
        }
        out
    }

    fn tool_call_to_effect(&self, tc: &ToolCall) -> EffectRequest {
        tool_call_to_effect_with_cwd(&self.config.cwd, tc)
    }

    async fn execute_effect_with_plugins(
        &self,
        session_id: &str,
        req: &EffectRequest,
        decision_label: &str,
    ) -> EffectOutcome {
        if let EffectRequest::PluginTool { plugin, tool, args } = req {
            let session_title = self
                .sessions
                .get_session_title(session_id)
                .await
                .ok()
                .flatten();
            let effective_args = Self::inject_kindle_page_origin(
                plugin,
                tool,
                args,
                session_id,
                session_title.as_deref(),
            );
            let mut reg = self.plugins.lock().await;
            match reg.call_tool(plugin, tool, effective_args).await {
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
        let active_scope = self.resolve_scope(Some(session_id)).await;
        let scope_name = active_scope.as_ref().map(|s| s.name.clone());
        let tools = self.all_tool_specs_cow_for_scope(active_scope.as_ref()).await;
        let active_model = self.active_model().await;
        let active_thinking = self.active_thinking_level().await;
        let basalt_opts = BasaltRequestOptions {
            scope: scope_name.clone(),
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
        let session_todos = self
            .sessions
            .get_session_todos(session_id)
            .await
            .unwrap_or_default();
        let _ = fold_completed_turns_history_with_todos(&mut history, &session_todos);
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

        let data_dir = self.data_dir_path();
        let turn_id = format!(
            "{}-{}",
            Utc::now().format("%Y%m%d%H%M%S"),
            &Uuid::new_v4().to_string()[..6]
        );
        let turn_checkpoint_created = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let checkpoint_lock = Arc::new(Mutex::new(()));
        let turn_label: String = prompt_label.chars().take(80).collect();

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
                let scope_name_ref = scope_name.as_deref();
                let tx_ref = &tx;
                let tools_slice = tools.as_ref();
                let model_ref = active_model.as_str();
                let cp_flag = Arc::clone(&turn_checkpoint_created);
                let cp_lock = Arc::clone(&checkpoint_lock);
                let turn_id_ref = turn_id.as_str();
                let turn_label_ref = turn_label.as_str();
                async move {
                    let args: Value =
                        serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
                    let target_path = args
                        .get("path")
                        .or_else(|| args.get("repo_dir"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());

                    // Module 5: PreToolUse lifecycle hooks
                    let pre_hook = self
                        .effects
                        .run_hooks(
                            HookEvent::PreToolUse,
                            session_id,
                            &tc.name,
                            target_path.as_deref(),
                            scope_name_ref,
                            args.clone(),
                        )
                        .await;
                    if pre_hook.blocked {
                        let reason = if pre_hook.feedback.trim().is_empty() {
                            "Blocked by PreToolUse hook.".to_string()
                        } else {
                            format!("Blocked by PreToolUse hook: {}", pre_hook.feedback.trim())
                        };
                        return ToolExecResult::Executed {
                            tc,
                            outcome: EffectOutcome {
                                ok: false,
                                status: "blocked".to_string(),
                                output: reason,
                                audit_id: Uuid::new_v4().to_string(),
                            },
                            verified_diff: false,
                        };
                    }

                    // Module 2: Native subagent delegation
                    if tc.name == "subagent" {
                        let outcome = self
                            .execute_subagent_tool_call(
                                session_id,
                                &args,
                                scope_ref.cloned(),
                                model_ref,
                                active_thinking,
                                force_auto,
                                tools_slice,
                                tx_ref,
                            )
                            .await;
                        return ToolExecResult::Executed {
                            tc,
                            outcome,
                            verified_diff: false,
                        };
                    }

                    // Module 3: Persistent background process manager
                    if tc.name == "bg_task" {
                        let outcome = self
                            .execute_bg_task_tool(session_id, &args, force_auto)
                            .await;
                        return ToolExecResult::Executed {
                            tc,
                            outcome,
                            verified_diff: false,
                        };
                    }

                    // Built-in memory, skills, checklist, and ask_user tools
                    if let Some(outcome) = self
                        .try_execute_memory_tool(session_id, &tc, scope_ref, tx_ref)
                        .await
                    {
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
                            // Module 6: Snapshot git working tree before first file mutation in this turn
                            let is_file_mutation = matches!(
                                eff,
                                EffectRequest::WriteFile { .. }
                                    | EffectRequest::EditFile { .. }
                                    | EffectRequest::ApplyVerifiedDiff { .. }
                            );
                            if is_file_mutation
                                && !cp_flag.load(std::sync::atomic::Ordering::SeqCst)
                            {
                                let _guard = cp_lock.lock().await;
                                if !cp_flag.load(std::sync::atomic::Ordering::SeqCst) {
                                    let mgr = self.checkpoints.clone();
                                    let sid_cp = session_id.to_string();
                                    let tid_cp = turn_id_ref.to_string();
                                    let lbl_cp = turn_label_ref.to_string();
                                    if let Ok(Ok(Some(cp))) = tokio::task::spawn_blocking(move || {
                                        mgr.create_checkpoint(&sid_cp, &tid_cp, &lbl_cp)
                                    })
                                    .await
                                    {
                                        let _ = tx_ref.send(StreamEvent::CheckpointCreated {
                                            session_id: cp.session_id,
                                            turn_id: cp.turn_id,
                                            tree_hash: cp.tree_hash,
                                            label: cp.label,
                                        });
                                    }
                                    cp_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                                }
                            }

                            let mut outcome = self
                                .execute_effect_with_plugins(session_id, &eff, "auto")
                                .await;

                            // Module 5: PostToolUse hooks after mutating tools
                            if matches!(
                                tc.name.as_str(),
                                "write_file"
                                    | "edit_file"
                                    | "apply_verified_diff"
                                    | "terminal"
                                    | "exec"
                            ) {
                                let post_hook = self
                                    .effects
                                    .run_hooks(
                                        HookEvent::PostToolUse,
                                        session_id,
                                        &tc.name,
                                        target_path.as_deref(),
                                        scope_name_ref,
                                        json!({
                                            "args": args,
                                            "ok": outcome.ok,
                                            "status": outcome.status,
                                        }),
                                    )
                                    .await;
                                if !post_hook.feedback.trim().is_empty() {
                                    outcome.output.push_str("\n\n[PostToolUse hook feedback]\n");
                                    outcome.output.push_str(post_hook.feedback.trim());
                                }
                            }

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
                        mut outcome,
                        verified_diff,
                    } => {
                        if verified_diff {
                            verified_diff_applied = true;
                        }
                        // Module 8: Smart output offloading (> 6 KB or > 120 lines)
                        outcome.output = offload_large_tool_output(
                            &data_dir,
                            session_id,
                            &tc.name,
                            &outcome.output,
                        );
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
        // Module 5: Stop lifecycle hook on turn completion
        let _ = self
            .effects
            .run_hooks(
                HookEvent::Stop,
                session_id,
                "turn_stop",
                None,
                scope_name.as_deref(),
                json!({
                    "prompt_preview": trace.prompt_preview,
                    "client_tool_calls": trace.client_tool_calls,
                    "verified_diff_applied": trace.verified_diff_applied,
                }),
            )
            .await;
        let _ = tx.send(StreamEvent::Done { trace: trace.clone() });
        Ok(trace)
    }

    async fn execute_bg_task_tool(
        &self,
        session_id: &str,
        args: &Value,
        force_auto: bool,
    ) -> EffectOutcome {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        match action.as_str() {
            "run" => {
                let command = args
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if command.is_empty() {
                    return EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "bg_task run requires a non-empty command.".to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    };
                }
                let cwd_str = args
                    .get("cwd")
                    .or_else(|| args.get("workdir"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| ModestyConfig::expand_path(s))
                    .unwrap_or_else(|| PathBuf::from(&self.config.cwd));
                let label = args.get("label").and_then(|v| v.as_str());

                // Policy gate: evaluate EffectRequest::ExecCommand before spawning
                let eff = EffectRequest::ExecCommand {
                    command: command.to_string(),
                    cwd: Some(cwd_str.to_string_lossy().to_string()),
                    timeout_secs: None,
                };
                let decision = match self.effects.evaluate(&eff) {
                    EffectDecision::Confirm if force_auto => EffectDecision::Auto,
                    other => other,
                };
                match decision {
                    EffectDecision::Deny => {
                        return self.effects.record_denied(
                            session_id,
                            &eff,
                            "bg_task command denied by Modesty effect policy",
                        );
                    }
                    EffectDecision::Confirm => {
                        let audit_id = self.effects.record_custom_audit(
                            session_id,
                            "bg_task_run",
                            &format!("Blocked bg_task (Confirm policy): {command}"),
                            "confirm_required",
                            false,
                            "exec_command policy is Confirm; auto-approve required for bg_task",
                        );
                        return EffectOutcome {
                            ok: false,
                            status: "confirm_required".to_string(),
                            output: "bg_task run blocked: exec_command policy is Confirm. Enable auto-approve or run a foreground command via terminal for interactive approval.".to_string(),
                            audit_id,
                        };
                    }
                    EffectDecision::Auto => {}
                }

                match self
                    .bg_tasks
                    .spawn_task(command, &cwd_str, label, Arc::clone(&self.redactor))
                    .await
                {
                    Ok(info) => {
                        let audit_id = self.effects.record_custom_audit(
                            session_id,
                            "bg_task_run",
                            &format!("Spawned bg_task {} (pid={:?}): {}", info.id, info.pid, command),
                            "auto",
                            true,
                            &format!("log={}", info.log_path),
                        );
                        EffectOutcome {
                            ok: true,
                            status: "ok".to_string(),
                            output: format!(
                                "Started background task {} (pid={:?}, label='{}', log={}).\nUse bg_task(action=\"output\", id=\"{}\") to inspect logs or bg_task(action=\"kill\", id=\"{}\") to stop it.",
                                info.id, info.pid, info.label, info.log_path, info.id, info.id
                            ),
                            audit_id,
                        }
                    }
                    Err(e) => EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: format!("bg_task run failed: {e}"),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                }
            }
            "list" => {
                let tasks = self.bg_tasks.list_tasks().await;
                let output = if tasks.is_empty() {
                    "No background tasks.".to_string()
                } else {
                    tasks
                        .iter()
                        .map(|t| {
                            format!(
                                "- {} [{}] ({:.1}s, pid={:?}, exit={:?}) {} — log: {}",
                                t.id, t.status, t.elapsed_secs, t.pid, t.exit_code, t.label, t.log_path
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                EffectOutcome {
                    ok: true,
                    status: "ok".to_string(),
                    output,
                    audit_id: Uuid::new_v4().to_string(),
                }
            }
            "output" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let tail = args
                    .get("tail_lines")
                    .or_else(|| args.get("tail"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(80) as usize;
                match self.bg_tasks.read_output(id, tail).await {
                    Ok(out) => EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: format!(
                            "[task {} status={} running={} exit={:?} elapsed={:.1}s]\n{}",
                            out.id, out.status, out.running, out.exit_code, out.elapsed_s, out.output
                        ),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                    Err(e) => EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                }
            }
            "send" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let input = args.get("input").and_then(|v| v.as_str()).unwrap_or("");
                match self.bg_tasks.send_input(id, input).await {
                    Ok(msg) => EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: msg,
                        audit_id: Uuid::new_v4().to_string(),
                    },
                    Err(e) => EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                }
            }
            "kill" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                match self.kill_bg_task(id).await {
                    Ok(info) => EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: format!("Killed background task {} (status={}).", info.id, info.status),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                    Err(e) => EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                }
            }
            _ => EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: "bg_task action must be one of: run, list, output, send, kill.".to_string(),
                audit_id: Uuid::new_v4().to_string(),
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_subagent_tool_call(
        &self,
        session_id: &str,
        args: &Value,
        active_scope: Option<ScopeDefinition>,
        active_model: &str,
        active_thinking: ThinkingLevel,
        force_auto: bool,
        parent_tools: &[Value],
        tx: &UnboundedSender<StreamEvent>,
    ) -> EffectOutcome {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        match action.as_str() {
            "spawn" => {
                let prompt = args
                    .get("prompt")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if prompt.is_empty() {
                    return EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "subagent spawn requires a non-empty prompt.".to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    };
                }
                let role = args
                    .get("role")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("specialist")
                    .to_string();
                let persona = args
                    .get("persona")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&role)
                    .to_string();
                let explicit_ro = args.get("read_only").and_then(|v| v.as_bool());
                let read_only = subagent_is_read_only(explicit_ro, &role, &persona);
                let should_wait = args.get("wait").and_then(|v| v.as_bool()).unwrap_or(true);
                let max_steps = args
                    .get("max_steps")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(8) as usize;
                let timeout_secs = args
                    .get("timeout_secs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(180);

                let ctx = SubagentWorkerCtx {
                    basalt: self.basalt.clone_handle(),
                    effects: Arc::clone(&self.effects),
                    plugins: Arc::clone(&self.plugins),
                    hindsight: self.hindsight.clone(),
                    redactor: Arc::clone(&self.redactor),
                    config: self.config.clone(),
                    data_dir: self.data_dir_path(),
                    active_model: active_model.to_string(),
                    active_thinking,
                    active_scope,
                    parent_session_id: session_id.to_string(),
                    force_auto,
                    tools: parent_tools.to_vec(),
                };

                match self
                    .subagents
                    .spawn(0, role, persona, prompt, read_only, max_steps, ctx, tx.clone())
                    .await
                {
                    Ok((info, mut watch_rx)) => {
                        if !should_wait {
                            return EffectOutcome {
                                ok: true,
                                status: "ok".to_string(),
                                output: format!(
                                    "Spawned subagent {} (role={}, persona={}, read_only={}). Call subagent(action=\"wait\", ids=[\"{}\"]) to collect its result.",
                                    info.id, info.role, info.persona, info.read_only, info.id
                                ),
                                audit_id: Uuid::new_v4().to_string(),
                            };
                        }
                        let deadline = Duration::from_secs(timeout_secs.clamp(5, 600));
                        let done = tokio::time::timeout(deadline, async {
                            loop {
                                if let Some(fin) = watch_rx.borrow().clone() {
                                    return Some(fin);
                                }
                                if watch_rx.changed().await.is_err() {
                                    return None;
                                }
                            }
                        })
                        .await
                        .ok()
                        .flatten();
                        match done {
                            Some(fin) => EffectOutcome {
                                ok: fin.status == "done",
                                status: fin.status.clone(),
                                output: format!(
                                    "[subagent {} ({}) status={} tir_hops={} elapsed={}ms]\n{}",
                                    fin.id, fin.role, fin.status, fin.tir_hops, fin.elapsed_ms, fin.summary
                                ),
                                audit_id: Uuid::new_v4().to_string(),
                            },
                            None => EffectOutcome {
                                ok: false,
                                status: "timeout".to_string(),
                                output: format!(
                                    "Subagent {} did not complete within {}s (still running in background).",
                                    info.id, timeout_secs
                                ),
                                audit_id: Uuid::new_v4().to_string(),
                            },
                        }
                    }
                    Err(e) => EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                }
            }
            "wait" => {
                let ids: Option<Vec<String>> = args
                    .get("ids")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect()
                    });
                let timeout_secs = args
                    .get("timeout_secs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(180);
                let items = self.subagents.wait(ids, timeout_secs).await;
                let output = if items.is_empty() {
                    "No matching subagents to wait for.".to_string()
                } else {
                    items
                        .iter()
                        .map(|fin| {
                            format!(
                                "[subagent {} ({}) status={} tir_hops={} elapsed={}ms]\n{}",
                                fin.id, fin.role, fin.status, fin.tir_hops, fin.elapsed_ms, fin.summary
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n\n")
                };
                EffectOutcome {
                    ok: true,
                    status: "ok".to_string(),
                    output,
                    audit_id: Uuid::new_v4().to_string(),
                }
            }
            "list" => {
                let items = self.subagents.list().await;
                let output = if items.is_empty() {
                    "No subagents.".to_string()
                } else {
                    items
                        .iter()
                        .map(|s| {
                            format!(
                                "- {} ({}/{}) status={} read_only={} tir_hops={} elapsed={}ms",
                                s.id, s.role, s.persona, s.status, s.read_only, s.tir_hops, s.elapsed_ms
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                EffectOutcome {
                    ok: true,
                    status: "ok".to_string(),
                    output,
                    audit_id: Uuid::new_v4().to_string(),
                }
            }
            "kill" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                match self.subagents.kill(id, Some(tx)).await {
                    Ok(info) => EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: format!("Killed subagent {} ({}).", info.id, info.role),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                    Err(e) => EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                }
            }
            _ => EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: "subagent action must be one of: spawn, wait, list, kill.".to_string(),
                audit_id: Uuid::new_v4().to_string(),
            },
        }
    }

    async fn try_execute_memory_tool(
        &self,
        session_id: &str,
        tc: &ToolCall,
        scope: Option<&ScopeDefinition>,
        tx: &UnboundedSender<StreamEvent>,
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
                | "load_skill"
                | "ask_user"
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
                let mut cmd = if target == "files" || (pattern.is_empty() && glob_arg.is_some()) {
                    let g = glob_arg.unwrap_or(if pattern.is_empty() { "*" } else { pattern });
                    let mut c = tokio::process::Command::new("find");
                    c.arg(&full_path).arg("-maxdepth").arg("5").arg("-name").arg(g);
                    c
                } else {
                    // ripgrep + 25s timeout with kill_on_drop (see the other
                    // search_files dispatch): a search can no longer stall a turn.
                    let mut c = tokio::process::Command::new("rg");
                    c.arg("-n")
                        .arg("--no-heading")
                        .arg("--hidden")
                        .arg("--max-columns")
                        .arg("400")
                        .arg("-g")
                        .arg("!**/target/**")
                        .arg("-g")
                        .arg("!**/.cache/**");
                    if args.get("ignore_case").and_then(|v| v.as_bool()).unwrap_or(false) {
                        c.arg("-i");
                    }
                    if let Some(g) = glob_arg {
                        c.arg("-g").arg(g);
                    }
                    c.arg("-e").arg(pattern).arg(&full_path);
                    c
                };
                cmd.kill_on_drop(true);
                let out = match tokio::time::timeout(std::time::Duration::from_secs(25), cmd.output()).await {
                    Ok(r) => r,
                    Err(_) => Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "search_files timed out after 25s - narrow the path or add a glob filter",
                    )),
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
                        Ok(()) => {
                            let todos = plan_steps_to_todos(&plan.steps);
                            let _ = self.sessions.save_session_todos(session_id, &todos).await;
                            let _ = tx.send(StreamEvent::TodoUpdated { items: todos });
                            Some(EffectOutcome {
                                ok: true,
                                status: "ok".to_string(),
                                output: format!(
                                    "Plan saved ({count} steps):\n{}",
                                    Self::render_plan_checklist(&plan)
                                ),
                                audit_id: Uuid::new_v4().to_string(),
                            })
                        }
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
                            let todos = plan_steps_to_todos(&plan.steps);
                            let _ = self.sessions.save_session_todos(session_id, &todos).await;
                            let _ = tx.send(StreamEvent::TodoUpdated { items: todos });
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
            "load_skill" => {
                let name = args
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if name.is_empty() {
                    Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "load_skill requires a non-empty skill name.".to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    })
                } else {
                    let reg =
                        SkillRegistry::scan(&self.data_dir_path(), Path::new(&self.config.cwd));
                    let (ok, output) = format_loaded_skill(&reg, name);
                    Some(EffectOutcome {
                        ok,
                        status: if ok { "ok" } else { "error" }.to_string(),
                        output: self.scrub(&output),
                        audit_id: Uuid::new_v4().to_string(),
                    })
                }
            }
            "ask_user" => {
                let question = args
                    .get("question")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if question.is_empty() {
                    Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "ask_user requires a non-empty question.".to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    })
                } else {
                    let options: Vec<String> = args
                        .get("options")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                                .collect()
                        })
                        .unwrap_or_default();
                    let multi_select = args
                        .get("multi_select")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    Some(
                        self.wait_ask_user(
                            question,
                            options,
                            multi_select,
                            Duration::from_secs(600),
                            tx,
                        )
                        .await,
                    )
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
        let mut created_checkpoint: Option<CheckpointInfo> = None;
        let mut outcome = if approve {
            // Module 6: Snapshot git working tree before approved file mutations
            if matches!(
                pending.request,
                EffectRequest::WriteFile { .. }
                    | EffectRequest::EditFile { .. }
                    | EffectRequest::ApplyVerifiedDiff { .. }
            ) {
                let mgr = self.checkpoints.clone();
                let sid_cp = pending.session_id.clone();
                let tid_cp = format!(
                    "approved-{}-{}",
                    Utc::now().format("%Y%m%d%H%M%S"),
                    &Uuid::new_v4().to_string()[..6]
                );
                let lbl_cp = pending.summary.clone();
                if let Ok(Ok(Some(cp))) = tokio::task::spawn_blocking(move || {
                    mgr.create_checkpoint(&sid_cp, &tid_cp, &lbl_cp)
                })
                .await
                {
                    created_checkpoint = Some(cp);
                }
            }
            let mut out = self
                .execute_effect_with_plugins(&pending.session_id, &pending.request, "approved")
                .await;
            // Module 5: PostToolUse hooks on approved mutating tools
            let target_path = match &pending.request {
                EffectRequest::WriteFile { path, .. } | EffectRequest::EditFile { path, .. } => {
                    Some(path.as_str())
                }
                EffectRequest::ApplyVerifiedDiff { repo_dir, .. } => Some(repo_dir.as_str()),
                _ => None,
            };
            if matches!(
                pending.request,
                EffectRequest::WriteFile { .. }
                    | EffectRequest::EditFile { .. }
                    | EffectRequest::ApplyVerifiedDiff { .. }
                    | EffectRequest::ExecCommand { .. }
            ) {
                let scope_name = self.active_scope_name(Some(&pending.session_id)).await;
                let post = self
                    .effects
                    .run_hooks(
                        HookEvent::PostToolUse,
                        &pending.session_id,
                        &tool,
                        target_path,
                        scope_name.as_deref(),
                        json!({"approved": true, "ok": out.ok, "status": out.status}),
                    )
                    .await;
                if !post.feedback.trim().is_empty() {
                    out.output.push_str("\n\n[PostToolUse hook feedback]\n");
                    out.output.push_str(post.feedback.trim());
                }
            }
            out
        } else {
            self.effects
                .record_denied(&pending.session_id, &pending.request, "denied by user")
        };
        if approve {
            outcome.output = offload_large_tool_output(
                &self.data_dir_path(),
                &pending.session_id,
                &tool,
                &outcome.output,
            );
        }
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
        if let Some(cp) = created_checkpoint {
            let _ = tx.send(StreamEvent::CheckpointCreated {
                session_id: cp.session_id,
                turn_id: cp.turn_id,
                tree_hash: cp.tree_hash,
                label: cp.label,
            });
        }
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
        assert_eq!(tools.len(), 21);
        assert!(tools.iter().any(|t| t["function"]["name"] == "terminal"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "read_file"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "search_files"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "self_rebuild"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "edit_file"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "memory_update"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "hindsight_recall"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "hindsight_retain"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "file_attach"));
        let ws = tools
            .iter()
            .find(|t| t["function"]["name"] == "web_search")
            .unwrap();
        assert!(ws["function"]["parameters"]["properties"]["domain"].is_object());
        assert!(ws["function"]["parameters"]["properties"]["recency"].is_object());
        assert!(tools.iter().any(|t| t["function"]["name"] == "web_fetch"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "plan_set"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "plan_step"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "goal_update"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "hindsight_reflect"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "subagent"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "bg_task"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "load_skill"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "ask_user"));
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

    #[test]
    fn offload_large_tool_output_writes_scratch_and_keeps_small_inline() {
        let tmp = tempfile::tempdir().unwrap();
        let small = "line 1\nline 2\nline 3";
        let unchanged = offload_large_tool_output(tmp.path(), "sess-12345678", "terminal", small);
        assert_eq!(unchanged, small);

        // Build > 120 lines and > 6 KB
        let big: String = (1..=200)
            .map(|i| format!("row-{i:03}: {}", "payload_data_".repeat(4)))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(big.len() > 6144);

        let offloaded = offload_large_tool_output(tmp.path(), "sess-12345678", "terminal", &big);
        assert!(offloaded.contains("row-001:"));
        assert!(offloaded.contains("row-045:"));
        assert!(!offloaded.contains("row-100:"));
        assert!(offloaded.contains("row-200:"));
        assert!(offloaded.contains("offloaded to"));
        assert!(offloaded.contains("use read_file or search_files"));

        let scratch_files: Vec<PathBuf> = std::fs::read_dir(tmp.path().join("scratch"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        assert_eq!(scratch_files.len(), 1);
        let disk_body = std::fs::read_to_string(&scratch_files[0]).unwrap();
        assert_eq!(disk_body, big);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&scratch_files[0])
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn skill_registry_frontmatter_and_repo_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let repo = tmp.path().join("repo");
        let sub = repo.join("crates").join("app");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(repo.join("MODESTY.md"), "# Repo Rules\nAlways run cargo test.\n").unwrap();

        // Walk upward from nested dir to git root
        let (found_path, rules) = load_repo_rules(&sub).expect("should find MODESTY.md");
        assert_eq!(found_path.file_name().unwrap(), "MODESTY.md");
        assert!(rules.contains("Always run cargo test."));

        // Global skill + repo skill override + helper script
        let global_s1 = data_dir.join("skills").join("zeta");
        std::fs::create_dir_all(&global_s1).unwrap();
        std::fs::write(
            global_s1.join("SKILL.md"),
            "---\nname: zeta-check\ndescription: \"Global zeta check\"\n---\nRun zeta checks carefully.\n",
        )
        .unwrap();

        let repo_s1 = repo.join(".modesty").join("skills").join("alpha");
        std::fs::create_dir_all(repo_s1.join("scripts")).unwrap();
        std::fs::write(
            repo_s1.join("SKILL.md"),
            "---\nname: alpha-lint\ndescription: 'Lint workspace'\n---\nStep 1: run lint.sh\n",
        )
        .unwrap();
        std::fs::write(repo_s1.join("scripts").join("lint.sh"), "#!/bin/sh\necho ok\n").unwrap();

        let reg = SkillRegistry::scan(&data_dir, &repo);
        assert_eq!(reg.list().len(), 2);
        let cat = reg.render_catalog();
        assert_eq!(
            cat,
            "- alpha-lint: Lint workspace\n- zeta-check: Global zeta check"
        );
        let alpha = reg.get("ALPHA-LINT").unwrap();
        assert!(alpha.body.contains("Step 1: run lint.sh"));
        assert_eq!(alpha.helper_files, vec!["scripts/lint.sh".to_string()]);
    }

    #[tokio::test]
    async fn background_task_manager_spawn_output_send_and_kill() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = BackgroundTaskManager::new(tmp.path().join("tasks"));
        let redactor = Arc::new(std::sync::RwLock::new(SecretRedactor::default_patterns()));

        // Short-lived process that emits output and exits 0
        let info = mgr
            .spawn_task(
                "echo hello_bg_1; echo hello_bg_2",
                tmp.path(),
                Some("echo test"),
                Arc::clone(&redactor),
            )
            .await
            .unwrap();
        assert!(info.id.starts_with("bg-"));
        for _ in 0..40 {
            let out = mgr.read_output(&info.id, 50).await.unwrap();
            if !out.running && out.output.contains("hello_bg_2") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let out = mgr.read_output(&info.id, 50).await.unwrap();
        assert!(out.output.contains("hello_bg_1"));
        assert!(out.output.contains("hello_bg_2"));
        assert!(!out.running);
        assert_eq!(out.exit_code, Some(0));
        assert!(Path::new(&out.log_path).is_file());

        // Long-running process that we kill cleanly
        let sleeper = mgr
            .spawn_task("sleep 30", tmp.path(), Some("sleeper"), redactor)
            .await
            .unwrap();
        assert!(sleeper.running);
        let listed = mgr.list_tasks().await;
        assert_eq!(listed.len(), 2);

        let killed = mgr.kill_task(&sleeper.id).await.unwrap();
        assert!(!killed.running);
        assert_eq!(killed.status, "killed");
    }

    #[tokio::test]
    async fn checkpoint_manager_write_tree_and_restore_temp_git_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();

        let git = |args: &[&str]| {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap();
            assert!(st.success(), "git {:?} failed", args);
        };
        git(&["init"]);
        git(&["config", "user.email", "test@modesty.local"]);
        git(&["config", "user.name", "Modesty Test"]);
        std::fs::write(repo.join("keep.txt"), "original v1\n").unwrap();
        std::fs::write(repo.join("remove_later.txt"), "will be deleted\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "initial"]);

        let mut cfg = ModestyConfig::default();
        cfg.data_dir = data_dir.to_string_lossy().to_string();
        cfg.cwd = repo.to_string_lossy().to_string();
        let vault = SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();

        // Create checkpoint before mutations
        let cp = rt
            .checkpoints
            .create_checkpoint("sess-alpha", "turn-1", "before edit")
            .unwrap()
            .expect("checkpoint should be created in git repo");
        assert!(!cp.tree_hash.is_empty());
        assert_eq!(cp.ref_name, "refs/modesty/checkpoints/sess-alpha/turn-1");

        // Mutate repo: modify keep.txt, delete remove_later.txt, create extra.txt
        std::fs::write(repo.join("keep.txt"), "mutated v2\n").unwrap();
        std::fs::remove_file(repo.join("remove_later.txt")).unwrap();
        std::fs::write(repo.join("extra.txt"), "created during turn\n").unwrap();

        let listed = rt.list_checkpoints("sess-alpha").unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].turn_id, "turn-1");

        // Restore checkpoint via ModestyRuntime (also records audit entry + safety backup ref)
        let restored = rt.restore_checkpoint("sess-alpha", "turn-1").unwrap();
        assert!(restored.ok);
        assert!(restored.backup_ref.is_some());
        assert_eq!(
            std::fs::read_to_string(repo.join("keep.txt")).unwrap(),
            "original v1\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("remove_later.txt")).unwrap(),
            "will be deleted\n"
        );
        assert!(!repo.join("extra.txt").exists());

        let audit_report = rt.effects.audit_verify().unwrap();
        assert!(audit_report.ok);
        assert_eq!(audit_report.verified, 1);
    }

    #[tokio::test]
    async fn ask_user_oneshot_pause_and_resume() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = ModestyConfig::default();
        cfg.data_dir = tmp.path().to_string_lossy().to_string();
        let vault = SecretVault::open_or_create_auto(tmp.path(), None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
        let rt_wait = Arc::clone(&rt);
        let waiter = tokio::spawn(async move {
            rt_wait
                .wait_ask_user(
                    "Deploy target?".to_string(),
                    vec!["staging".to_string(), "prod".to_string()],
                    false,
                    Duration::from_secs(5),
                    &tx,
                )
                .await
        });

        let ask_id = match rx.recv().await.expect("expected AskUser event") {
            StreamEvent::AskUser {
                id,
                question,
                options,
                multi_select,
            } => {
                assert_eq!(question, "Deploy target?");
                assert_eq!(options, vec!["staging", "prod"]);
                assert!(!multi_select);
                id
            }
            other => panic!("expected AskUser, got {:?}", other),
        };

        assert!(!rt.resolve_ask_user("nonexistent", "x".into(), vec![]).await);
        assert!(
            rt.resolve_ask_user(&ask_id, "staging".into(), vec!["staging".into()])
                .await
        );

        let outcome = waiter.await.unwrap();
        assert!(outcome.ok);
        assert!(outcome.output.contains("staging"));
    }

    #[test]
    fn subagent_read_only_filter_and_depth_guard() {
        let all = ModestyRuntime::builtin_tool_specs();
        let ro = filter_tools_for_subagent(&all, true);
        let ro_names: Vec<&str> = ro
            .iter()
            .filter_map(|t| t.pointer("/function/name").and_then(|v| v.as_str()))
            .collect();
        assert!(ro_names.contains(&"read_file"));
        assert!(ro_names.contains(&"search_files"));
        assert!(ro_names.contains(&"web_search"));
        assert!(ro_names.contains(&"load_skill"));
        assert!(!ro_names.contains(&"write_file"));
        assert!(!ro_names.contains(&"edit_file"));
        assert!(!ro_names.contains(&"terminal"));
        assert!(!ro_names.contains(&"subagent"));
        assert!(!ro_names.contains(&"ask_user"));

        let rw = filter_tools_for_subagent(&all, false);
        let rw_names: Vec<&str> = rw
            .iter()
            .filter_map(|t| t.pointer("/function/name").and_then(|v| v.as_str()))
            .collect();
        assert!(rw_names.contains(&"edit_file"));
        assert!(!rw_names.contains(&"subagent"));
        assert!(!rw_names.contains(&"ask_user"));
        assert!(!rw_names.contains(&"self_rebuild"));

        assert!(subagent_is_read_only(None, "research", ""));
        assert!(subagent_is_read_only(None, "reviewer", ""));
        assert!(!subagent_is_read_only(None, "coder", "coder"));
        assert!(subagent_is_read_only(Some(true), "coder", "coder"));

        let mgr = SubagentManager::default();
        assert!(mgr.validate_depth(0).is_ok());
        assert!(mgr.validate_depth(1).is_err());
    }

    #[tokio::test]
    async fn session_todos_persistence_plan_tools_and_prompt_determinism() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = ModestyConfig::default();
        cfg.data_dir = tmp.path().to_string_lossy().to_string();
        cfg.cwd = tmp.path().to_string_lossy().to_string();
        let mut vault = SecretVault::open_or_create_auto(tmp.path(), None).unwrap();
        vault.set("search", "brave", "brv-test-key-123").unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();

        // Vault search keys populated on init
        assert_eq!(rt.effects.search_keys().brave.as_deref(), Some("brv-test-key-123"));

        let sid = rt.create_session().await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();

        let tc_set = ToolCall {
            id: "c1".into(),
            name: "plan_set".into(),
            arguments: json!({"steps": ["Inspect crate", "Write tests"]}).to_string(),
        };
        let out1 = rt
            .try_execute_memory_tool(&sid, &tc_set, None, &tx)
            .await
            .unwrap();
        assert!(out1.ok);

        match rx.try_recv().unwrap() {
            StreamEvent::TodoUpdated { items } => {
                assert_eq!(items.len(), 2);
                assert_eq!(items[0].content, "Inspect crate");
                assert_eq!(items[0].status, "pending");
            }
            other => panic!("expected TodoUpdated, got {:?}", other),
        }

        let tc_step = ToolCall {
            id: "c2".into(),
            name: "plan_step".into(),
            arguments: json!({"step": 1, "status": "done"}).to_string(),
        };
        let out2 = rt
            .try_execute_memory_tool(&sid, &tc_step, None, &tx)
            .await
            .unwrap();
        assert!(out2.ok);

        let persisted = rt.get_session_todos(&sid).await.unwrap();
        assert_eq!(persisted.len(), 2);
        assert_eq!(persisted[0].status, "done");
        assert_eq!(persisted[1].status, "pending");

        // System prompt must remain 100% deterministic (never contains live checklist or timestamps)
        let p1 = rt.compose_system_prompt_for_scope(None).await;
        let p2 = rt.compose_system_prompt_for_scope(None).await;
        assert_eq!(p1, p2);
        assert!(!p1.contains("Inspect crate"));
    }

    #[tokio::test]
    async fn kindle_page_origin_injection_and_session_helpers() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&tmp.path().join("sessions.db")).unwrap();
        let sid = store.create_session("New chat").await.unwrap();
        assert!(store.session_exists(&sid).await.unwrap());
        assert!(!store.session_exists("non-existent-id").await.unwrap());
        assert_eq!(store.get_session_message_count(&sid).await.unwrap(), 0);

        store.rename_session(&sid, "Pot Roast Notes").await.unwrap();
        assert_eq!(
            store.get_session_title(&sid).await.unwrap().as_deref(),
            Some("Pot Roast Notes")
        );

        let injected = ModestyRuntime::inject_kindle_page_origin(
            "kindle-pages",
            "kindle_page_publish",
            &json!({"html": "<h1>Hi</h1>"}),
            &sid,
            Some("Pot Roast Notes"),
        );
        assert_eq!(injected["source"], "modesty");
        assert_eq!(injected["session_id"], sid);
        assert_eq!(injected["session_title"], "Pot Roast Notes");

        // Unrelated tools are left untouched
        let other = ModestyRuntime::inject_kindle_page_origin(
            "fs",
            "read",
            &json!({"path": "/tmp/a"}),
            &sid,
            Some("Pot Roast Notes"),
        );
        assert!(other.get("session_id").is_none());
    }
}
