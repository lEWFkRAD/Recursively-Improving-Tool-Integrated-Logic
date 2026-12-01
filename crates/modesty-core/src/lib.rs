//! Modesty core runtime — Basalt-native agent harness.
//!
//! Basalt TIR v4 (`kernel_merge`), SSE streaming, TIR event parsing,
//! SQLite+FTS5 session store, and after-effects / plugins / RSI orchestration.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use chrono::Utc;
use futures_util::StreamExt;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{mpsc::UnboundedSender, Mutex, RwLock};
use uuid::Uuid;

use modesty_effects::{
    AuditLog, EffectDecision, EffectEngine, EffectOutcome, EffectPolicy, EffectRequest,
    PendingApproval,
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
When asked to modify your own UI, TUI, tools, gateways, or behavior, inspect the relevant files, apply your edits cleanly, and call `self_rebuild` — it runs syntax/type checks, `cargo test --offline`, `cargo build --release --offline`, creates a git checkpoint commit, and performs a health-checked service restart with automatic binary rollback if anything fails. Never weaken hard-deny safety patterns, secret redaction, or append-only audit triggers.";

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
            END;",
        )?;
        let _ = conn.execute("ALTER TABLE messages ADD COLUMN reasoning_content TEXT", []);
        let _ = conn.execute("ALTER TABLE messages ADD COLUMN images TEXT", []);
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
            "SELECT s.id, s.title, s.updated_at, COUNT(m.id)
             FROM sessions s LEFT JOIN messages m ON m.session_id = s.id
             GROUP BY s.id ORDER BY s.updated_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(SessionSummary {
                id: r.get(0)?,
                title: r.get(1)?,
                updated_at: r.get(2)?,
                message_count: r.get::<_, i64>(3)? as usize,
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
            "SELECT DISTINCT s.id, s.title, s.updated_at, COUNT(m.id)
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
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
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
        let payload = ChatCompletionPayload {
            model,
            messages,
            tools,
            stream: true,
            stream_options: StreamOptionsPayload {
                include_usage: true,
            },
            max_tokens: (self.config.max_tokens > 0).then_some(self.config.max_tokens),
            reasoning_effort: Some(thinking_level.reasoning_effort()),
            reasoning_budget: thinking_level.reasoning_budget_flag(),
            reasoning_budget_tokens: thinking_level
                .budget_tokens(self.config.reasoning_budget_tokens),
        };

        let t_start = Instant::now();
        let resp = self
            .http
            .post(&self.chat_url)
            .json(&payload)
            .send()
            .await
            .context("basalt request failed")?;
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
        let initial_vault_mtime = std::fs::metadata(data_dir.join("vault.enc"))
            .ok()
            .and_then(|m| m.modified().ok());
        let runtime = Arc::new(Self {
            basalt: BasaltClient::new(&config),
            hindsight,
            live_system_prompt: RwLock::new(initial_prompt),
            live_model: RwLock::new(initial_model),
            live_thinking_level: RwLock::new(initial_thinking),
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
        sections.push(format!(
            "## Memory & Device Integrations\n\
             - Hindsight long-term memory is active on `{}` (bank `{}`): use Basalt native `kb_recall` or `hindsight_recall` / `hindsight_reflect` to look up past facts, and `hindsight_retain` or `memory_update` to save durable facts.\n\
             - Any configured `mcp__*` plugin tools are exposed directly as outer tools.",
            self.hindsight.base_url, self.hindsight.bank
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

    pub async fn run_turn(
        &self,
        session_id: &str,
        user_text: &str,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        let user_msg = ChatMessage {
            role: "user".to_string(),
            content: user_text.to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None, images: None,
        };
        self.sessions.append_message(session_id, &user_msg).await?;
        self.run_rounds(session_id, user_text, false, tx, None).await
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
        let tools = self.all_tool_specs_cow().await;
        let active_model = self.active_model().await;
        let active_thinking = self.active_thinking_level().await;
        // Freeze the system prompt once per user turn so mid-turn file/memory edits
        // never mutate the prefix and invalidate Basalt's GPU KV prefix cache.
        let frozen_sys_prompt = self.compose_system_prompt().await;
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
                .stream_chat_with(&active_model, active_thinking, &messages, &tools, tx.clone())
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
                async move {
                    if let Some(outcome) = self.try_execute_memory_tool(&tc).await {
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
                .stream_chat_with(&active_model, active_thinking, &messages, &[], tx.clone())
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
        self.rsi.record_turn(&trace, &redactor_snap)?;
        // Non-blocking async retain of completed turn to Hindsight (scrubbed of secrets).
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
            let hs = self.hindsight.clone();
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

    async fn try_execute_memory_tool(&self, tc: &ToolCall) -> Option<EffectOutcome> {
        // Fast bail-out for non-memory tools without parsing JSON arguments twice
        if !matches!(
            tc.name.as_str(),
            "read_file"
                | "search_files"
                | "memory_update"
                | "hindsight_recall"
                | "hindsight_retain"
                | "hindsight_reflect"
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
                match self.hindsight.recall(query, budget, 1200).await {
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
                match self.hindsight.retain(&clean, ctx, None).await {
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
                match self.hindsight.reflect(query, budget).await {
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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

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
        assert_eq!(tools.len(), 11);
        assert!(tools.iter().any(|t| t["function"]["name"] == "terminal"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "read_file"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "search_files"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "self_rebuild"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "edit_file"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "memory_update"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "hindsight_recall"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "hindsight_retain"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "hindsight_reflect"));
    }
}
