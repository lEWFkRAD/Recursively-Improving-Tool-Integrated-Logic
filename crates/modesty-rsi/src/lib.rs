//! Zero-PII RSI trajectory store, implicit outcome capture, interactive feedback,
//! scorecard vs pre-TIR baseline, full-trajectory JSONL exporter, and closed-loop
//! Barbatos/Qwen4 trainer orchestrator.

use anyhow::{Context, Result};
#[cfg(test)]
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const PRE_TIR_MEAN_TOOLS: f64 = 9.9;
pub const PRE_TIR_P90_TOOLS: usize = 21;
pub const PRE_TIR_PCT_BURSTS_5PLUS: f64 = 49.3;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TirHopRecord {
    pub tool: String,
    pub summary: String,
    pub ok: bool,
    pub latency_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_wall_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_preview: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TurnTrace {
    pub id: String,
    pub ts: String,
    pub session_id: String,
    pub model: String,
    pub prompt_preview: String,
    pub response_preview: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// Actual live context occupancy (final LLM round's prompt_tokens + completion_tokens)
    /// rather than cumulative tokens summed across all tool rounds of the turn.
    #[serde(default)]
    pub context_tokens: u64,
    /// Peak single-round prompt tokens observed during this turn (distinguishes true
    /// prefill context depth from `prompt_tokens`, which sums across all tool rounds).
    #[serde(default)]
    pub peak_prompt_tokens: u64,
    #[serde(default)]
    pub cached_prompt_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    pub decode_tok_s: f64,
    pub tir_hops: Vec<TirHopRecord>,
    pub kv_rollbacks: u32,
    pub kv_tokens_reclaimed: u64,
    pub kv_folds: u32,
    pub kv_tokens_saved: u64,
    #[serde(default)]
    pub outer_kv_tokens_saved: u64,
    pub client_tool_calls: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tir_bypass_candidates: Option<u32>,
    pub verified_diff_applied: bool,
    pub user_feedback: Option<String>,
    #[serde(default)]
    pub anomaly_tags: Vec<String>,
    /// Implicit turn outcome: "success" | "recovered" | "failed" | "cancelled" | "corrected" | ""
    #[serde(default)]
    pub outcome_status: String,
    #[serde(default)]
    pub tool_error_count: u32,
    #[serde(default)]
    pub tool_recovery_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_cmd_passed: Option<bool>,
    #[serde(default)]
    pub user_corrected_next: bool,
    #[serde(default)]
    pub turn_wall_ms: u64,
}

/// Scrubbed full-trajectory message entry exported when joining `rsi.db` with `sessions.db`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportedMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

/// Full zero-PII trajectory row for offline eval synthesis and Qwen4 RLVR training.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FullTrajectoryRecord {
    pub trace: TurnTrace,
    pub has_full_trajectory: bool,
    pub messages: Vec<ExportedMessage>,
}

/// Deterministic zero-LLM heuristic detecting when a follow-up user message corrects,
/// rejects, or asks to revert/retry the immediately preceding assistant turn.
pub fn detect_user_correction(prompt: &str) -> bool {
    let trimmed = prompt.trim();
    if trimmed.is_empty() || trimmed.len() > 600 || trimmed.starts_with('/') {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    // Strong leading-phrase correction markers (must appear near the start of the reply).
    const LEADING_MARKERS: &[&str] = &[
        "no,",
        "no ",
        "nope",
        "wrong",
        "that's wrong",
        "thats wrong",
        "that is wrong",
        "not what i",
        "you broke",
        "still broken",
        "still failing",
        "still doesn't work",
        "still doesnt work",
        "didn't work",
        "didnt work",
        "doesn't work",
        "doesnt work",
        "undo that",
        "revert that",
        "rollback",
        "roll back",
        "don't do that",
        "dont do that",
        "stop, ",
        "wait, no",
        "wait no",
        "actually, no",
        "actually no",
    ];
    for pat in LEADING_MARKERS {
        if lower.starts_with(pat) {
            // Avoid matching "no problem" / "no worries" / "no thanks" / "no need".
            if *pat == "no "
                && (lower.starts_with("no problem")
                    || lower.starts_with("no worries")
                    || lower.starts_with("no thanks")
                    || lower.starts_with("no need")
                    || lower.starts_with("no rush"))
            {
                return false;
            }
            return true;
        }
    }
    const CONTAINED_MARKERS: &[&str] = &[
        "that's wrong",
        "thats wrong",
        "wrong file",
        "wrong path",
        "wrong repo",
        "you broke ",
        "still broken",
        "still failing",
        "didn't fix",
        "didnt fix",
        "not what i asked",
        "please revert",
        "undo your",
    ];
    CONTAINED_MARKERS.iter().any(|m| lower.contains(m))
}

/// Minimum completion tokens required before `low_decode_tps` fires, preventing tiny
/// tool-call or wrap-up replies from triggering false throughput alerts.
pub const MIN_DECODE_TPS_COMPLETION_TOKENS: u64 = 100;

/// Returns `true` if an outer harness tool name has a native TIR or read-only TIR-interceptable
/// counterpart (as opposed to browser/fleet MCP, edits, plans, or external side-effect tools).
pub fn is_tir_bypass_candidate_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "terminal"
            | "read_file"
            | "search_files"
            | "execute_code"
            | "fs_inspect"
            | "sys_probe"
            | "kb_recall"
            | "hindsight_recall"
            | "session_search"
            | "skills_list"
            | "skill_view"
            | "python_calc"
            | "sandbox_shell"
            | "sandbox_test"
            | "sandbox_patch"
            | "sandbox_diff"
    )
}

pub fn is_non_tir_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    if lower.starts_with("openrouter/")
        || lower.starts_with("nous/")
        || lower.starts_with("gemini/")
        || matches!(
            lower.as_str(),
            "slash-command" | "dual-motor" | "barbatos" | "cosd-collab"
        )
    {
        return true;
    }
    if lower.contains("qwen4") {
        return false;
    }
    lower.contains("qwen")
        || lower.contains("llama")
        || lower.contains("glm")
        || lower.contains("deepseek")
        || lower.contains("gemma")
        || lower.contains("mistral")
        || lower.contains("claude")
        || lower.contains("gpt-")
        || lower.contains("gemini")
}

/// Per-model decode throughput floor below which `low_decode_tps` fires.
pub fn low_decode_tps_threshold(model: &str) -> f64 {
    let lower = model.trim().to_ascii_lowercase();
    if lower.contains("qwen4") {
        80.0
    } else {
        120.0
    }
}

/// Automatically tag high-value diagnostic / regression turns for active closed-loop RSI.
pub fn classify_anomalies(trace: &TurnTrace) -> Vec<String> {
    let mut tags = Vec::new();
    let non_tir = is_non_tir_model(&trace.model);
    let bypass_count = trace
        .tir_bypass_candidates
        .unwrap_or(trace.client_tool_calls);
    if !non_tir && trace.tir_hops.is_empty() && bypass_count >= 8 {
        tags.push("tir_bypass_burst".to_string());
    }
    let tir_errors = trace.tir_hops.iter().filter(|h| !h.ok).count();
    if tir_errors >= 2 {
        tags.push("tir_error_retry".to_string());
    }
    let tps_floor = low_decode_tps_threshold(&trace.model);
    if !non_tir
        && trace.completion_tokens >= MIN_DECODE_TPS_COMPLETION_TOKENS
        && trace.decode_tok_s > 0.0
        && trace.decode_tok_s < tps_floor
    {
        tags.push("low_decode_tps".to_string());
    }
    if trace.kv_rollbacks >= 2 {
        tags.push("kv_rollback_spike".to_string());
    }
    tags
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RsiScorecard {
    pub total_turns: usize,
    pub total_tir_hops: usize,
    pub tir_ok_hops: usize,
    pub tir_err_hops: usize,
    pub total_kv_rollbacks: u64,
    pub total_kv_tokens_reclaimed: u64,
    pub total_kv_folds: u64,
    pub total_kv_tokens_saved: u64,
    #[serde(default)]
    pub total_outer_kv_tokens_saved: u64,
    #[serde(default)]
    pub kv_tokens_saved_per_tir_hop: f64,
    #[serde(default)]
    pub kv_savings_pct: f64,
    pub mean_client_tools_per_turn: f64,
    pub p90_client_tools_per_turn: usize,
    pub pct_bursts_5plus: f64,
    pub median_decode_tok_s: f64,
    pub verified_diffs_applied: usize,
    pub feedback_good: usize,
    pub feedback_bad: usize,
    #[serde(default)]
    pub outcome_success: usize,
    #[serde(default)]
    pub outcome_recovered: usize,
    #[serde(default)]
    pub outcome_failed: usize,
    #[serde(default)]
    pub outcome_corrected: usize,
    pub top_tir_tools: Vec<(String, usize)>,
    pub tir_efficiency_pct: f64,
    pub total_cached_prompt_tokens: u64,
    pub kv_cache_hit_pct: f64,
    pub anomalous_turns: usize,
    pub anomaly_counts: Vec<(String, usize)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RsiTrainConfig {
    pub script_path: PathBuf,
    pub python_bin: PathBuf,
    pub out_dir: PathBuf,
    pub extra_args: Vec<String>,
}

impl Default for RsiTrainConfig {
    fn default() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        Self {
            script_path: PathBuf::from(home).join("basalt-tir-rsi/rsi/run_rsi_v9_qwen4.py"),
            python_bin: PathBuf::from("python3"),
            out_dir: PathBuf::from("./rsi_out"),
            extra_args: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RsiTrainResult {
    pub dry_run: bool,
    pub exit_code: i32,
    pub command: String,
    pub report_path: PathBuf,
    pub winner_json: Option<serde_json::Value>,
    pub summary: String,
}

pub struct RsiStore {
    conn: Mutex<Connection>,
}

/// Scrub common PII patterns (SSNs, emails, `/home/<user>/` or `/Users/<user>/` paths)
/// on top of `SecretRedactor`'s API-key / credential scrubbing.
fn scrub_pii_and_secrets(text: &str, redactor: &modesty_secrets::SecretRedactor) -> String {
    let base = redactor.scrub(text);
    let mut out = String::with_capacity(base.len());
    let bytes = base.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        // 1. SSN pattern: DDD-DD-DDDD bounded by non-digits
        if i + 11 <= len
            && bytes[i].is_ascii_digit()
            && bytes[i + 1].is_ascii_digit()
            && bytes[i + 2].is_ascii_digit()
            && bytes[i + 3] == b'-'
            && bytes[i + 4].is_ascii_digit()
            && bytes[i + 5].is_ascii_digit()
            && bytes[i + 6] == b'-'
            && bytes[i + 7].is_ascii_digit()
            && bytes[i + 8].is_ascii_digit()
            && bytes[i + 9].is_ascii_digit()
            && bytes[i + 10].is_ascii_digit()
            && (i == 0 || !bytes[i - 1].is_ascii_digit())
            && (i + 11 == len || !bytes[i + 11].is_ascii_digit())
        {
            out.push_str("[PII-SSN]");
            i += 11;
            continue;
        }
        // 2. Home directory username: /home/<user>/, /Users/<user>/, or C:\Users\<user> / C:/Users/<user>
        if (bytes[i..].starts_with(b"/home/") || bytes[i..].starts_with(b"/Users/"))
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
        {
            let prefix_len = if bytes[i..].starts_with(b"/home/") {
                6
            } else {
                7
            };
            let mut j = i + prefix_len;
            while j < len
                && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'-' | b'_' | b'.'))
            {
                j += 1;
            }
            if j > i + prefix_len {
                out.push_str(&base[i..i + prefix_len]);
                out.push_str("<user>");
                i = j;
                continue;
            }
        }
        // 2b. Windows user home directory: C:\Users\<user> or C:/Users/<user>
        if i + 9 <= len
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && matches!(bytes[i + 2], b'\\' | b'/')
            && bytes[i + 3..i + 8].eq_ignore_ascii_case(b"users")
            && matches!(bytes[i + 8], b'\\' | b'/')
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
        {
            let prefix_len = 9;
            let mut j = i + prefix_len;
            while j < len
                && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'-' | b'_' | b'.'))
            {
                j += 1;
            }
            if j > i + prefix_len {
                out.push_str(&base[i..i + prefix_len]);
                out.push_str("<user>");
                i = j;
                continue;
            }
        }
        // 3. Email addresses: local@domain.tld
        if bytes[i].is_ascii_alphanumeric()
            && (i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric()
                    || matches!(bytes[i - 1], b'.' | b'_' | b'%' | b'+' | b'-')))
        {
            let mut j = i;
            while j < len
                && (bytes[j].is_ascii_alphanumeric()
                    || matches!(bytes[j], b'.' | b'_' | b'%' | b'+' | b'-'))
            {
                j += 1;
            }
            if j > i && j < len && bytes[j] == b'@' {
                let dom_start = j + 1;
                let mut k = dom_start;
                let mut saw_dot = false;
                while k < len
                    && (bytes[k].is_ascii_alphanumeric() || matches!(bytes[k], b'.' | b'-'))
                {
                    if bytes[k] == b'.' {
                        saw_dot = true;
                    }
                    k += 1;
                }
                if saw_dot && k > dom_start + 3 && bytes[k - 1].is_ascii_alphabetic() {
                    out.push_str("[PII-EMAIL]");
                    i = k;
                    continue;
                }
            }
        }
        if let Some(ch) = base[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn scrub_trace(trace: &TurnTrace, redactor: &modesty_secrets::SecretRedactor) -> TurnTrace {
    let mut t = trace.clone();
    t.prompt_preview = scrub_pii_and_secrets(&t.prompt_preview, redactor);
    t.response_preview = scrub_pii_and_secrets(&t.response_preview, redactor);
    if let Some(fb) = t.user_feedback.as_deref() {
        t.user_feedback = Some(scrub_pii_and_secrets(fb, redactor));
    }
    for hop in &mut t.tir_hops {
        hop.tool = scrub_pii_and_secrets(&hop.tool, redactor);
        hop.summary = scrub_pii_and_secrets(&hop.summary, redactor);
        if let Some(prev) = hop.output_preview.as_deref() {
            hop.output_preview = Some(scrub_pii_and_secrets(prev, redactor));
        }
    }
    t
}

fn escape_like_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            c => out.push(c),
        }
    }
    out
}

impl RsiStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path).context("open rsi store")?;
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("open in-memory rsi store")?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA busy_timeout = 5000;
             PRAGMA cache_size = -4000;
             PRAGMA wal_autocheckpoint = 1000;
             PRAGMA journal_size_limit = 8388608;
             PRAGMA wal_checkpoint(PASSIVE);",
        )
        .context("configuring rsi pragmas")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS turns (
                id TEXT PRIMARY KEY,
                ts TEXT NOT NULL,
                session_id TEXT NOT NULL,
                model TEXT NOT NULL,
                prompt_preview TEXT NOT NULL,
                response_preview TEXT NOT NULL,
                prompt_tokens INTEGER NOT NULL,
                completion_tokens INTEGER NOT NULL,
                context_tokens INTEGER NOT NULL DEFAULT 0,
                peak_prompt_tokens INTEGER NOT NULL DEFAULT 0,
                cached_prompt_tokens INTEGER NOT NULL DEFAULT 0,
                cache_tracked INTEGER NOT NULL DEFAULT 1,
                reasoning_tokens INTEGER NOT NULL DEFAULT 0,
                decode_tok_s REAL NOT NULL,
                tir_hops TEXT NOT NULL,
                kv_rollbacks INTEGER NOT NULL,
                kv_tokens_reclaimed INTEGER NOT NULL,
                kv_folds INTEGER NOT NULL,
                kv_tokens_saved INTEGER NOT NULL,
                outer_kv_tokens_saved INTEGER NOT NULL DEFAULT 0,
                client_tool_calls INTEGER NOT NULL,
                tir_bypass_candidates INTEGER NOT NULL DEFAULT -1,
                verified_diff_applied INTEGER NOT NULL,
                feedback TEXT,
                anomaly_tags TEXT NOT NULL DEFAULT '[]',
                scope TEXT NOT NULL DEFAULT '',
                exportable INTEGER NOT NULL DEFAULT 1,
                outcome_status TEXT NOT NULL DEFAULT '',
                tool_error_count INTEGER NOT NULL DEFAULT 0,
                tool_recovery_count INTEGER NOT NULL DEFAULT 0,
                verify_cmd_passed INTEGER NOT NULL DEFAULT -1,
                user_corrected_next INTEGER NOT NULL DEFAULT 0,
                turn_wall_ms INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_turns_session ON turns(session_id, ts);
            CREATE INDEX IF NOT EXISTS idx_turns_ts ON turns(ts DESC);",
        )?;
        let _ = conn.execute(
            "ALTER TABLE turns ADD COLUMN cached_prompt_tokens INTEGER NOT NULL DEFAULT 0",
            [],
        );
        if conn
            .execute(
                "ALTER TABLE turns ADD COLUMN cache_tracked INTEGER NOT NULL DEFAULT 0",
                [],
            )
            .is_ok()
        {
            let _ = conn.execute(
                "UPDATE turns SET cache_tracked = 1 \
                 WHERE cache_tracked = 0 \
                   AND rowid >= (SELECT MIN(rowid) FROM turns WHERE cached_prompt_tokens > 0)",
                [],
            );
        }
        let _ = conn.execute(
            "ALTER TABLE turns ADD COLUMN reasoning_tokens INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE turns ADD COLUMN anomaly_tags TEXT NOT NULL DEFAULT '[]'",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE turns ADD COLUMN scope TEXT NOT NULL DEFAULT ''",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE turns ADD COLUMN exportable INTEGER NOT NULL DEFAULT 1",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE turns ADD COLUMN outer_kv_tokens_saved INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE turns ADD COLUMN tir_bypass_candidates INTEGER NOT NULL DEFAULT -1",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE turns ADD COLUMN outcome_status TEXT NOT NULL DEFAULT ''",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE turns ADD COLUMN tool_error_count INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE turns ADD COLUMN tool_recovery_count INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE turns ADD COLUMN verify_cmd_passed INTEGER NOT NULL DEFAULT -1",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE turns ADD COLUMN user_corrected_next INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE turns ADD COLUMN turn_wall_ms INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE turns ADD COLUMN context_tokens INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE turns ADD COLUMN peak_prompt_tokens INTEGER NOT NULL DEFAULT 0",
            [],
        );
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn record_turn(
        &self,
        trace: &TurnTrace,
        redactor: &modesty_secrets::SecretRedactor,
    ) -> Result<()> {
        self.record_turn_scoped(trace, redactor, "", true)
    }

    pub fn record_turn_scoped(
        &self,
        trace: &TurnTrace,
        redactor: &modesty_secrets::SecretRedactor,
        scope: &str,
        exportable: bool,
    ) -> Result<()> {
        let mut t = scrub_trace(trace, redactor);
        if t.anomaly_tags.is_empty() {
            t.anomaly_tags = classify_anomalies(&t);
        }
        let hops_json = serde_json::to_string(&t.tir_hops)?;
        let tags_json = serde_json::to_string(&t.anomaly_tags)?;
        let bypass_col: i64 = t.tir_bypass_candidates.map(|v| v as i64).unwrap_or(-1);
        let verify_col: i64 = match t.verify_cmd_passed {
            Some(true) => 1,
            Some(false) => 0,
            None => -1,
        };
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare_cached(
            "INSERT INTO turns (id, ts, session_id, model, prompt_preview, response_preview,
                prompt_tokens, completion_tokens, cached_prompt_tokens, cache_tracked, reasoning_tokens, decode_tok_s,
                tir_hops, kv_rollbacks, kv_tokens_reclaimed, kv_folds, kv_tokens_saved, outer_kv_tokens_saved,
                client_tool_calls, tir_bypass_candidates, verified_diff_applied, feedback, anomaly_tags, scope, exportable,
                outcome_status, tool_error_count, tool_recovery_count, verify_cmd_passed, user_corrected_next, turn_wall_ms,
                context_tokens, peak_prompt_tokens)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,1,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31,?32)
             ON CONFLICT(id) DO UPDATE SET
                ts=excluded.ts, session_id=excluded.session_id, model=excluded.model,
                prompt_preview=excluded.prompt_preview, response_preview=excluded.response_preview,
                prompt_tokens=excluded.prompt_tokens, completion_tokens=excluded.completion_tokens,
                cached_prompt_tokens=excluded.cached_prompt_tokens, cache_tracked=excluded.cache_tracked,
                reasoning_tokens=excluded.reasoning_tokens, decode_tok_s=excluded.decode_tok_s,
                tir_hops=excluded.tir_hops, kv_rollbacks=excluded.kv_rollbacks,
                kv_tokens_reclaimed=excluded.kv_tokens_reclaimed, kv_folds=excluded.kv_folds,
                kv_tokens_saved=excluded.kv_tokens_saved,
                outer_kv_tokens_saved=excluded.outer_kv_tokens_saved,
                client_tool_calls=excluded.client_tool_calls,
                tir_bypass_candidates=excluded.tir_bypass_candidates,
                verified_diff_applied=excluded.verified_diff_applied,
                feedback=COALESCE(excluded.feedback, turns.feedback),
                anomaly_tags=excluded.anomaly_tags,
                scope=excluded.scope,
                exportable=excluded.exportable,
                outcome_status=CASE WHEN turns.user_corrected_next = 1 THEN 'corrected' ELSE excluded.outcome_status END,
                tool_error_count=excluded.tool_error_count,
                tool_recovery_count=excluded.tool_recovery_count,
                verify_cmd_passed=excluded.verify_cmd_passed,
                user_corrected_next=MAX(turns.user_corrected_next, excluded.user_corrected_next),
                turn_wall_ms=excluded.turn_wall_ms,
                context_tokens=excluded.context_tokens,
                peak_prompt_tokens=excluded.peak_prompt_tokens",
        )?;
        stmt.execute(params![
            t.id,
            t.ts,
            t.session_id,
            t.model,
            t.prompt_preview,
            t.response_preview,
            t.prompt_tokens as i64,
            t.completion_tokens as i64,
            t.cached_prompt_tokens as i64,
            t.reasoning_tokens as i64,
            if t.decode_tok_s.is_finite() {
                t.decode_tok_s
            } else {
                0.0
            },
            hops_json,
            t.kv_rollbacks as i64,
            t.kv_tokens_reclaimed as i64,
            t.kv_folds as i64,
            t.kv_tokens_saved as i64,
            t.outer_kv_tokens_saved as i64,
            t.client_tool_calls as i64,
            bypass_col,
            t.verified_diff_applied as i64,
            t.user_feedback,
            tags_json,
            scope,
            exportable as i64,
            t.outcome_status,
            t.tool_error_count as i64,
            t.tool_recovery_count as i64,
            verify_col,
            t.user_corrected_next as i64,
            t.turn_wall_ms as i64,
            t.context_tokens as i64,
            t.peak_prompt_tokens as i64
        ])?;
        Ok(())
    }

    /// Retroactively mark the latest turn in `session_id` as corrected by the user's next turn.
    pub fn mark_previous_turn_corrected(&self, session_id: &str) -> Result<Option<String>> {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let row: Option<String> = tx
            .query_row(
                "SELECT id FROM turns WHERE session_id = ?1 ORDER BY ts DESC, rowid DESC LIMIT 1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = row {
            tx.execute(
                "UPDATE turns SET user_corrected_next = 1, outcome_status = 'corrected' WHERE id = ?1",
                params![id],
            )?;
            tx.commit()?;
            Ok(Some(id))
        } else {
            tx.commit()?;
            Ok(None)
        }
    }

    pub fn set_feedback(&self, trace_id: &str, feedback: &str) -> Result<bool> {
        let fb = match feedback.trim() {
            "good" => "good",
            "bad" => "bad",
            other => anyhow::bail!("invalid feedback value '{other}'; expected 'good' or 'bad'"),
        };
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let n = conn.execute(
            "UPDATE turns SET feedback = ?1 WHERE id = ?2",
            params![fb, trace_id],
        )?;
        Ok(n > 0)
    }

    pub fn set_latest_feedback(&self, session_id: &str, feedback: &str) -> Result<Option<String>> {
        let fb = match feedback.trim() {
            "good" => "good",
            "bad" => "bad",
            other => anyhow::bail!("invalid feedback value '{other}'; expected 'good' or 'bad'"),
        };
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let row: Option<String> = tx
            .query_row(
                "SELECT id FROM turns WHERE session_id = ?1 ORDER BY ts DESC, rowid DESC LIMIT 1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = row {
            tx.execute(
                "UPDATE turns SET feedback = ?1 WHERE id = ?2",
                params![fb, id],
            )?;
            tx.commit()?;
            Ok(Some(id))
        } else {
            tx.commit()?;
            Ok(None)
        }
    }

    fn load_traces_with_cache_flag(&self, limit: usize) -> Result<Vec<(TurnTrace, bool)>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare_cached(
            "SELECT id, ts, session_id, model, prompt_preview, response_preview, prompt_tokens,
                    completion_tokens, cached_prompt_tokens, reasoning_tokens, decode_tok_s,
                    tir_hops, kv_rollbacks, kv_tokens_reclaimed, kv_folds, kv_tokens_saved,
                    client_tool_calls, verified_diff_applied, feedback, anomaly_tags, cache_tracked,
                    outer_kv_tokens_saved, tir_bypass_candidates,
                    outcome_status, tool_error_count, tool_recovery_count, verify_cmd_passed,
                    user_corrected_next, turn_wall_ms, context_tokens, peak_prompt_tokens
             FROM turns ORDER BY ts DESC, rowid DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            let hops_raw: String = r.get(11)?;
            let hops: Vec<TirHopRecord> = serde_json::from_str(&hops_raw).unwrap_or_default();
            let verified: i64 = r.get(17)?;
            let tags_raw: String = r
                .get::<_, Option<String>>(19)?
                .unwrap_or_else(|| "[]".to_string());
            let cache_tracked: bool = r.get::<_, i64>(20).unwrap_or(0) != 0;
            let outer_kv_tokens_saved = r.get::<_, i64>(21).unwrap_or(0).max(0) as u64;
            let raw_bypass: i64 = r.get::<_, i64>(22).unwrap_or(-1);
            let tir_bypass_candidates = (raw_bypass >= 0).then_some(raw_bypass as u32);
            let outcome_status: String = r
                .get::<_, Option<String>>(23)
                .unwrap_or(None)
                .unwrap_or_default();
            let tool_error_count = r.get::<_, i64>(24).unwrap_or(0).max(0) as u32;
            let tool_recovery_count = r.get::<_, i64>(25).unwrap_or(0).max(0) as u32;
            let raw_verify: i64 = r.get::<_, i64>(26).unwrap_or(-1);
            let verify_cmd_passed = match raw_verify {
                1 => Some(true),
                0 => Some(false),
                _ => None,
            };
            let user_corrected_next = r.get::<_, i64>(27).unwrap_or(0) != 0;
            let turn_wall_ms = r.get::<_, i64>(28).unwrap_or(0).max(0) as u64;
            let context_tokens = r.get::<_, i64>(29).unwrap_or(0).max(0) as u64;
            let peak_prompt_tokens = r.get::<_, i64>(30).unwrap_or(0).max(0) as u64;
            let mut anomaly_tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
            let mut trace = TurnTrace {
                id: r.get(0)?,
                ts: r.get(1)?,
                session_id: r.get(2)?,
                model: r.get(3)?,
                prompt_preview: r.get(4)?,
                response_preview: r.get(5)?,
                prompt_tokens: r.get::<_, i64>(6)?.max(0) as u64,
                completion_tokens: r.get::<_, i64>(7)?.max(0) as u64,
                context_tokens,
                peak_prompt_tokens,
                cached_prompt_tokens: r.get::<_, i64>(8)?.max(0) as u64,
                reasoning_tokens: r.get::<_, i64>(9)?.max(0) as u64,
                decode_tok_s: r.get(10)?,
                tir_hops: hops,
                kv_rollbacks: r.get::<_, i64>(12)?.max(0) as u32,
                kv_tokens_reclaimed: r.get::<_, i64>(13)?.max(0) as u64,
                kv_folds: r.get::<_, i64>(14)?.max(0) as u32,
                kv_tokens_saved: r.get::<_, i64>(15)?.max(0) as u64,
                outer_kv_tokens_saved,
                client_tool_calls: r.get::<_, i64>(16)?.max(0) as u32,
                tir_bypass_candidates,
                verified_diff_applied: verified != 0,
                user_feedback: r.get(18)?,
                anomaly_tags: Vec::new(),
                outcome_status,
                tool_error_count,
                tool_recovery_count,
                verify_cmd_passed,
                user_corrected_next,
                turn_wall_ms,
            };
            if anomaly_tags.is_empty() {
                anomaly_tags = classify_anomalies(&trace);
            }
            trace.anomaly_tags = anomaly_tags;
            Ok((trace, cache_tracked))
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    fn load_traces(&self, limit: usize) -> Result<Vec<TurnTrace>> {
        Ok(self
            .load_traces_with_cache_flag(limit)?
            .into_iter()
            .map(|(t, _)| t)
            .collect())
    }

    pub fn recent(&self, limit: usize) -> Result<Vec<TurnTrace>> {
        self.load_traces(limit)
    }

    /// Return up to `limit` turns for a session (exact `session_id`, or prefix match if no
    /// exact rows exist and `session_id` has >= 6 chars), ordered chronologically (oldest first).
    pub fn session_turns(&self, session_id: &str, limit: usize) -> Result<Vec<TurnTrace>> {
        let sid = session_id.trim();
        if sid.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<TurnTrace> {
            let hops_raw: String = r.get(11)?;
            let hops: Vec<TirHopRecord> = serde_json::from_str(&hops_raw).unwrap_or_default();
            let verified: i64 = r.get(17)?;
            let tags_raw: String = r
                .get::<_, Option<String>>(19)?
                .unwrap_or_else(|| "[]".to_string());
            let outer_kv_tokens_saved = r.get::<_, i64>(20).unwrap_or(0).max(0) as u64;
            let raw_bypass: i64 = r.get::<_, i64>(21).unwrap_or(-1);
            let tir_bypass_candidates = (raw_bypass >= 0).then_some(raw_bypass as u32);
            let outcome_status: String = r
                .get::<_, Option<String>>(22)
                .unwrap_or(None)
                .unwrap_or_default();
            let tool_error_count = r.get::<_, i64>(23).unwrap_or(0).max(0) as u32;
            let tool_recovery_count = r.get::<_, i64>(24).unwrap_or(0).max(0) as u32;
            let raw_verify: i64 = r.get::<_, i64>(25).unwrap_or(-1);
            let verify_cmd_passed = match raw_verify {
                1 => Some(true),
                0 => Some(false),
                _ => None,
            };
            let user_corrected_next = r.get::<_, i64>(26).unwrap_or(0) != 0;
            let turn_wall_ms = r.get::<_, i64>(27).unwrap_or(0).max(0) as u64;
            let context_tokens = r.get::<_, i64>(28).unwrap_or(0).max(0) as u64;
            let peak_prompt_tokens = r.get::<_, i64>(29).unwrap_or(0).max(0) as u64;
            let mut anomaly_tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
            let mut trace = TurnTrace {
                id: r.get(0)?,
                ts: r.get(1)?,
                session_id: r.get(2)?,
                model: r.get(3)?,
                prompt_preview: r.get(4)?,
                response_preview: r.get(5)?,
                prompt_tokens: r.get::<_, i64>(6)?.max(0) as u64,
                completion_tokens: r.get::<_, i64>(7)?.max(0) as u64,
                context_tokens,
                peak_prompt_tokens,
                cached_prompt_tokens: r.get::<_, i64>(8)?.max(0) as u64,
                reasoning_tokens: r.get::<_, i64>(9)?.max(0) as u64,
                decode_tok_s: r.get(10)?,
                tir_hops: hops,
                kv_rollbacks: r.get::<_, i64>(12)?.max(0) as u32,
                kv_tokens_reclaimed: r.get::<_, i64>(13)?.max(0) as u64,
                kv_folds: r.get::<_, i64>(14)?.max(0) as u32,
                kv_tokens_saved: r.get::<_, i64>(15)?.max(0) as u64,
                outer_kv_tokens_saved,
                client_tool_calls: r.get::<_, i64>(16)?.max(0) as u32,
                tir_bypass_candidates,
                verified_diff_applied: verified != 0,
                user_feedback: r.get(18)?,
                anomaly_tags: Vec::new(),
                outcome_status,
                tool_error_count,
                tool_recovery_count,
                verify_cmd_passed,
                user_corrected_next,
                turn_wall_ms,
            };
            if anomaly_tags.is_empty() {
                anomaly_tags = classify_anomalies(&trace);
            }
            trace.anomaly_tags = anomaly_tags;
            Ok(trace)
        };

        let mut stmt = conn.prepare_cached(
            "SELECT id, ts, session_id, model, prompt_preview, response_preview, prompt_tokens,
                    completion_tokens, cached_prompt_tokens, reasoning_tokens, decode_tok_s,
                    tir_hops, kv_rollbacks, kv_tokens_reclaimed, kv_folds, kv_tokens_saved,
                    client_tool_calls, verified_diff_applied, feedback, anomaly_tags,
                    outer_kv_tokens_saved, tir_bypass_candidates,
                    outcome_status, tool_error_count, tool_recovery_count, verify_cmd_passed,
                    user_corrected_next, turn_wall_ms, context_tokens, peak_prompt_tokens
             FROM turns WHERE session_id = ?1 ORDER BY ts DESC, rowid DESC LIMIT ?2",
        )?;
        let mut out: Vec<TurnTrace> = stmt
            .query_map(params![sid, limit as i64], map_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        if out.is_empty() && sid.len() >= 6 {
            let like_pat = format!("{}%", escape_like_literal(sid));
            let mut p_stmt = conn.prepare_cached(
                "SELECT id, ts, session_id, model, prompt_preview, response_preview, prompt_tokens,
                        completion_tokens, cached_prompt_tokens, reasoning_tokens, decode_tok_s,
                        tir_hops, kv_rollbacks, kv_tokens_reclaimed, kv_folds, kv_tokens_saved,
                        client_tool_calls, verified_diff_applied, feedback, anomaly_tags,
                        outer_kv_tokens_saved, tir_bypass_candidates,
                        outcome_status, tool_error_count, tool_recovery_count, verify_cmd_passed,
                        user_corrected_next, turn_wall_ms, context_tokens, peak_prompt_tokens
                 FROM turns WHERE session_id LIKE ?1 ESCAPE '\\' ORDER BY ts DESC, rowid DESC LIMIT ?2",
            )?;
            out = p_stmt
                .query_map(params![like_pat, limit as i64], map_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
        }

        out.reverse();
        Ok(out)
    }

    pub fn scorecard(&self, last_n: usize) -> Result<RsiScorecard> {
        let traces = self.load_traces_with_cache_flag(last_n)?;
        let mut sc = RsiScorecard {
            total_turns: traces.len(),
            ..Default::default()
        };
        let mut tools: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut anomaly_map: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut tools_per_turn: Vec<usize> = Vec::new();
        let mut decodes: Vec<f64> = Vec::new();
        let mut tracked_prompt_tokens = 0u64;
        let mut kv_savings_prompt_tokens = 0u64;
        let mut tir_cohort_ok_hops = 0usize;
        let mut tir_cohort_client_tools = 0usize;
        for (t, cache_tracked) in &traces {
            sc.total_tir_hops += t.tir_hops.len();
            let non_tir = is_non_tir_model(&t.model);
            for h in &t.tir_hops {
                if h.ok {
                    sc.tir_ok_hops += 1;
                    if !non_tir {
                        tir_cohort_ok_hops += 1;
                    }
                } else {
                    sc.tir_err_hops += 1;
                }
                *tools.entry(h.tool.clone()).or_insert(0) += 1;
            }
            if !non_tir {
                tir_cohort_client_tools =
                    tir_cohort_client_tools.saturating_add(t.client_tool_calls as usize);
            }
            sc.total_kv_rollbacks = sc.total_kv_rollbacks.saturating_add(t.kv_rollbacks as u64);
            sc.total_kv_tokens_reclaimed = sc
                .total_kv_tokens_reclaimed
                .saturating_add(t.kv_tokens_reclaimed);
            sc.total_kv_folds = sc.total_kv_folds.saturating_add(t.kv_folds as u64);
            // Bound per-turn KV fold savings to prompt + completion tokens so a single
            // corrupt/overflowed historical row cannot blow up the cohort metric (>100%).
            let per_turn_cap = t.prompt_tokens.saturating_add(t.completion_tokens);
            let bounded_kv_saved = if per_turn_cap > 0 {
                t.kv_tokens_saved.min(per_turn_cap)
            } else {
                0
            };
            sc.total_kv_tokens_saved = sc.total_kv_tokens_saved.saturating_add(bounded_kv_saved);
            sc.total_outer_kv_tokens_saved = sc
                .total_outer_kv_tokens_saved
                .saturating_add(t.outer_kv_tokens_saved);
            if t.prompt_tokens > 0 {
                kv_savings_prompt_tokens = kv_savings_prompt_tokens.saturating_add(t.prompt_tokens);
            }
            sc.verified_diffs_applied += t.verified_diff_applied as usize;
            if *cache_tracked && t.prompt_tokens > 0 {
                tracked_prompt_tokens = tracked_prompt_tokens.saturating_add(t.prompt_tokens);
                // Clamp per-turn cached tokens to prompt_tokens so one misreported provider row
                // cannot inflate the entire cohort's hit rate.
                let bounded_cached = t.cached_prompt_tokens.min(t.prompt_tokens);
                sc.total_cached_prompt_tokens =
                    sc.total_cached_prompt_tokens.saturating_add(bounded_cached);
            }
            if !t.anomaly_tags.is_empty() {
                sc.anomalous_turns += 1;
                for tag in &t.anomaly_tags {
                    *anomaly_map.entry(tag.clone()).or_insert(0) += 1;
                }
            }
            match t.user_feedback.as_deref() {
                Some("good") => sc.feedback_good += 1,
                Some("bad") => sc.feedback_bad += 1,
                _ => {}
            }
            if t.user_corrected_next || t.outcome_status == "corrected" {
                sc.outcome_corrected += 1;
            } else {
                match t.outcome_status.as_str() {
                    "success" => sc.outcome_success += 1,
                    "recovered" => sc.outcome_recovered += 1,
                    "failed" => sc.outcome_failed += 1,
                    _ => {}
                }
            }
            tools_per_turn.push(t.client_tool_calls as usize);
            if t.decode_tok_s.is_finite() && t.decode_tok_s > 0.0 {
                decodes.push(t.decode_tok_s);
            }
        }
        if !traces.is_empty() {
            let total_client_tools: usize = tools_per_turn.iter().sum();
            sc.mean_client_tools_per_turn = total_client_tools as f64 / traces.len() as f64;
            let tir_ops = tir_cohort_ok_hops.saturating_add(tir_cohort_client_tools);
            sc.tir_efficiency_pct = if tir_ops == 0 {
                0.0
            } else {
                tir_cohort_ok_hops as f64 / tir_ops as f64 * 100.0
            };
            sc.kv_tokens_saved_per_tir_hop = if sc.total_tir_hops == 0 {
                0.0
            } else {
                sc.total_kv_tokens_saved as f64 / sc.total_tir_hops as f64
            };
            let kv_denom = kv_savings_prompt_tokens.saturating_add(sc.total_kv_tokens_saved);
            sc.kv_savings_pct = if kv_denom == 0 {
                0.0
            } else {
                (sc.total_kv_tokens_saved as f64 / kv_denom as f64 * 100.0).min(100.0)
            };
            sc.kv_cache_hit_pct = if tracked_prompt_tokens == 0 {
                0.0
            } else {
                (sc.total_cached_prompt_tokens as f64 / tracked_prompt_tokens as f64 * 100.0)
                    .min(100.0)
            };
            let bursts = tools_per_turn.iter().filter(|&&n| n >= 5).count();
            sc.pct_bursts_5plus = bursts as f64 / traces.len() as f64 * 100.0;
            tools_per_turn.sort_unstable();
            let idx = ((0.9 * tools_per_turn.len() as f64).ceil() as usize).saturating_sub(1);
            sc.p90_client_tools_per_turn = tools_per_turn[idx.min(tools_per_turn.len() - 1)];
            if !decodes.is_empty() {
                decodes.sort_by(f64::total_cmp);
                let mid = decodes.len() / 2;
                sc.median_decode_tok_s = if decodes.len() % 2 == 1 {
                    decodes[mid]
                } else {
                    (decodes[mid - 1] + decodes[mid]) * 0.5
                };
            }
        }
        let mut top: Vec<(String, usize)> = tools.into_iter().collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        sc.top_tir_tools = top.into_iter().take(5).collect();
        let mut anom: Vec<(String, usize)> = anomaly_map.into_iter().collect();
        anom.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        sc.anomaly_counts = anom;
        Ok(sc)
    }

    /// Load prioritized exportable traces (shared by compact and full-trajectory exporters).
    fn load_exportable_traces(&self, limit: usize) -> Result<Vec<TurnTrace>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare_cached(
            "SELECT id, ts, session_id, model, prompt_preview, response_preview, prompt_tokens,
                    completion_tokens, cached_prompt_tokens, reasoning_tokens, decode_tok_s,
                    tir_hops, kv_rollbacks, kv_tokens_reclaimed, kv_folds, kv_tokens_saved,
                    client_tool_calls, verified_diff_applied, feedback, anomaly_tags,
                    outer_kv_tokens_saved, tir_bypass_candidates,
                    outcome_status, tool_error_count, tool_recovery_count, verify_cmd_passed,
                    user_corrected_next, turn_wall_ms, context_tokens, peak_prompt_tokens
             FROM turns
             WHERE exportable = 1
               AND lower(scope) NOT IN ('accounting', 'personal')
             ORDER BY
                (CASE WHEN feedback = 'bad' THEN 5 ELSE 0 END)
                + (CASE WHEN user_corrected_next = 1 OR outcome_status = 'corrected' THEN 4 ELSE 0 END)
                + (CASE WHEN outcome_status = 'failed' THEN 3 ELSE 0 END)
                + (CASE WHEN anomaly_tags IS NOT NULL AND anomaly_tags != '[]' AND anomaly_tags != '' THEN 2 ELSE 0 END)
                + (CASE WHEN verified_diff_applied = 1 OR feedback = 'good' THEN 1 ELSE 0 END) DESC,
                ts DESC,
                rowid DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            let hops_raw: String = r.get(11)?;
            let hops: Vec<TirHopRecord> = serde_json::from_str(&hops_raw).unwrap_or_default();
            let verified: i64 = r.get(17)?;
            let tags_raw: String = r
                .get::<_, Option<String>>(19)?
                .unwrap_or_else(|| "[]".to_string());
            let anomaly_tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
            let outer_kv_tokens_saved = r.get::<_, i64>(20).unwrap_or(0).max(0) as u64;
            let raw_bypass: i64 = r.get::<_, i64>(21).unwrap_or(-1);
            let tir_bypass_candidates = (raw_bypass >= 0).then_some(raw_bypass as u32);
            let outcome_status: String = r
                .get::<_, Option<String>>(22)
                .unwrap_or(None)
                .unwrap_or_default();
            let tool_error_count = r.get::<_, i64>(23).unwrap_or(0).max(0) as u32;
            let tool_recovery_count = r.get::<_, i64>(24).unwrap_or(0).max(0) as u32;
            let raw_verify: i64 = r.get::<_, i64>(25).unwrap_or(-1);
            let verify_cmd_passed = match raw_verify {
                1 => Some(true),
                0 => Some(false),
                _ => None,
            };
            let user_corrected_next = r.get::<_, i64>(26).unwrap_or(0) != 0;
            let turn_wall_ms = r.get::<_, i64>(27).unwrap_or(0).max(0) as u64;
            let context_tokens = r.get::<_, i64>(28).unwrap_or(0).max(0) as u64;
            let peak_prompt_tokens = r.get::<_, i64>(29).unwrap_or(0).max(0) as u64;
            Ok(TurnTrace {
                id: r.get(0)?,
                ts: r.get(1)?,
                session_id: r.get(2)?,
                model: r.get(3)?,
                prompt_preview: r.get(4)?,
                response_preview: r.get(5)?,
                prompt_tokens: r.get::<_, i64>(6)?.max(0) as u64,
                completion_tokens: r.get::<_, i64>(7)?.max(0) as u64,
                context_tokens,
                peak_prompt_tokens,
                cached_prompt_tokens: r.get::<_, i64>(8)?.max(0) as u64,
                reasoning_tokens: r.get::<_, i64>(9)?.max(0) as u64,
                decode_tok_s: r.get(10)?,
                tir_hops: hops,
                kv_rollbacks: r.get::<_, i64>(12)?.max(0) as u32,
                kv_tokens_reclaimed: r.get::<_, i64>(13)?.max(0) as u64,
                kv_folds: r.get::<_, i64>(14)?.max(0) as u32,
                kv_tokens_saved: r.get::<_, i64>(15)?.max(0) as u64,
                outer_kv_tokens_saved,
                client_tool_calls: r.get::<_, i64>(16)?.max(0) as u32,
                tir_bypass_candidates,
                verified_diff_applied: verified != 0,
                user_feedback: r.get(18)?,
                anomaly_tags,
                outcome_status,
                tool_error_count,
                tool_recovery_count,
                verify_cmd_passed,
                user_corrected_next,
                turn_wall_ms,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Export exportable traces to JSONL, computing priority in SQL BEFORE `LIMIT` so older
    /// negative-feedback, corrected, failed, and anomalous turns are never truncated away.
    pub fn export_jsonl(&self, out_path: impl AsRef<Path>, limit: usize) -> Result<usize> {
        let traces = self.load_exportable_traces(limit)?;
        use std::io::{BufWriter, Write};
        let out_ref = out_path.as_ref();
        let parent = out_ref
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let base = out_ref
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("rsi.jsonl");
        static EXPORT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = EXPORT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_path = parent.join(format!(".{base}.{}.{seq}.tmp", std::process::id()));
        let file = std::fs::File::create(&tmp_path)?;
        let mut writer = BufWriter::new(file);
        for t in &traces {
            serde_json::to_writer(&mut writer, t)?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
        let file = writer.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp_path, out_ref)?;
        Ok(traces.len())
    }

    /// Export full zero-PII trajectories by joining prioritized exportable `rsi.db` traces
    /// against `sessions.db` (read-only). Enforces scope isolation (`accounting`/`personal`
    /// never exported) and scrubs every message, reasoning trace, and tool call payload.
    pub fn export_full_trajectories_jsonl(
        &self,
        sessions_db_path: impl AsRef<Path>,
        out_path: impl AsRef<Path>,
        limit: usize,
        redactor: &modesty_secrets::SecretRedactor,
    ) -> Result<(usize, usize)> {
        let traces = self.load_exportable_traces(limit)?;
        let sessions_path = sessions_db_path.as_ref();
        let sess_conn = if sessions_path.exists() {
            Connection::open_with_flags(
                sessions_path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .ok()
        } else {
            None
        };

        // Cache per-session privacy check and chronologically ordered messages to avoid repeated queries.
        let mut session_allowed: std::collections::HashMap<String, bool> =
            std::collections::HashMap::new();
        let mut session_msgs: std::collections::HashMap<String, Vec<ExportedMessage>> =
            std::collections::HashMap::new();

        let mut records: Vec<FullTrajectoryRecord> = Vec::with_capacity(traces.len());
        let mut full_count = 0usize;

        for trace in traces {
            let sid = trace.session_id.clone();
            let allowed = *session_allowed.entry(sid.clone()).or_insert_with(|| {
                let Some(ref sc) = sess_conn else {
                    return true;
                };
                let scope_opt: Option<String> = sc
                    .query_row(
                        "SELECT scope FROM sessions WHERE id = ?1",
                        params![&sid],
                        |r| r.get::<_, Option<String>>(0),
                    )
                    .optional()
                    .ok()
                    .flatten()
                    .flatten();
                !matches!(
                    scope_opt
                        .as_deref()
                        .map(|s| s.trim().to_ascii_lowercase())
                        .as_deref(),
                    Some("accounting") | Some("personal")
                )
            });
            if !allowed {
                continue;
            }

            let mut turn_messages: Vec<ExportedMessage> = Vec::new();
            if let Some(ref sc) = sess_conn {
                let all_msgs = session_msgs.entry(sid.clone()).or_insert_with(|| {
                    let mut out = Vec::new();
                    if let Ok(mut stmt) = sc.prepare(
                        "SELECT role, content, reasoning_content, name, tool_call_id, tool_calls, created_at
                         FROM messages
                         WHERE session_id = ?1
                         ORDER BY id ASC",
                    ) {
                        if let Ok(rows) = stmt.query_map(params![&sid], |r| {
                            Ok(ExportedMessage {
                                role: r.get::<_, String>(0)?,
                                content: r.get::<_, String>(1).unwrap_or_default(),
                                reasoning_content: r.get::<_, Option<String>>(2).unwrap_or(None),
                                name: r.get::<_, Option<String>>(3).unwrap_or(None),
                                tool_call_id: r.get::<_, Option<String>>(4).unwrap_or(None),
                                tool_calls: r.get::<_, Option<String>>(5).unwrap_or(None),
                                created_at: r.get::<_, Option<String>>(6).unwrap_or(None),
                            })
                        }) {
                            for row in rows.flatten() {
                                out.push(row);
                            }
                        }
                    }
                    out
                });

                // Extract the slice of messages up to this turn's timestamp (bounded to last 24 msgs
                // ending at the assistant reply closest to `trace.ts`, starting from the triggering user turn).
                let cutoff_idx = all_msgs
                    .iter()
                    .rposition(|m| {
                        m.created_at
                            .as_deref()
                            .map(|c| c <= trace.ts.as_str())
                            .unwrap_or(true)
                    })
                    .map(|idx| idx + 1)
                    .unwrap_or(all_msgs.len());
                let slice = &all_msgs[..cutoff_idx];
                if !slice.is_empty() {
                    let prompt_prefix: String = trace.prompt_preview.chars().take(60).collect();
                    // Prefer matching the exact triggering user message; otherwise last user message.
                    let start_idx = slice
                        .iter()
                        .rposition(|m| {
                            m.role == "user"
                                && !prompt_prefix.is_empty()
                                && scrub_pii_and_secrets(&m.content, redactor)
                                    .starts_with(&prompt_prefix)
                        })
                        .or_else(|| slice.iter().rposition(|m| m.role == "user"))
                        .unwrap_or_else(|| slice.len().saturating_sub(12));
                    let bounded_start = start_idx.max(slice.len().saturating_sub(32));
                    for m in &slice[bounded_start..] {
                        let content = scrub_pii_and_secrets(&m.content, redactor);
                        let reasoning = m
                            .reasoning_content
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .map(|s| scrub_pii_and_secrets(s, redactor));
                        let tool_calls = m
                            .tool_calls
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .map(|s| scrub_pii_and_secrets(s, redactor));
                        // Cap extreme tool outputs to 16 KB so a single massive file dump doesn't bloat JSONL.
                        let clipped_content = if content.len() > 16_384 {
                            let mut end = 16_384;
                            while !content.is_char_boundary(end) && end > 0 {
                                end -= 1;
                            }
                            format!("{}...[truncated]", &content[..end])
                        } else {
                            content
                        };
                        turn_messages.push(ExportedMessage {
                            role: m.role.clone(),
                            content: clipped_content,
                            reasoning_content: reasoning,
                            name: m.name.clone(),
                            tool_call_id: m.tool_call_id.clone(),
                            tool_calls,
                            created_at: m.created_at.clone(),
                        });
                    }
                }
            }

            let has_full = turn_messages.iter().any(|m| m.role == "user")
                && turn_messages.iter().any(|m| m.role == "assistant");
            if has_full {
                full_count += 1;
            }
            records.push(FullTrajectoryRecord {
                trace: scrub_trace(&trace, redactor),
                has_full_trajectory: has_full,
                messages: turn_messages,
            });
        }

        use std::io::{BufWriter, Write};
        let out_ref = out_path.as_ref();
        let parent = out_ref
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let base = out_ref
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("rsi-full.jsonl");
        static FULL_EXPORT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = FULL_EXPORT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_path = parent.join(format!(".{base}.{}.{seq}.tmp", std::process::id()));
        let file = std::fs::File::create(&tmp_path)?;
        let mut writer = BufWriter::new(file);
        for rec in &records {
            serde_json::to_writer(&mut writer, rec)?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
        let file = writer.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp_path, out_ref)?;
        Ok((records.len(), full_count))
    }

    pub fn format_scorecard(sc: &RsiScorecard) -> String {
        format_scorecard(sc)
    }

    pub fn run_train(cfg: &RsiTrainConfig, dry_run: bool) -> Result<RsiTrainResult> {
        run_train(cfg, dry_run)
    }
}

pub fn format_scorecard(sc: &RsiScorecard) -> String {
    let mut out = String::new();
    out.push_str(&format!("RSI Scorecard (last {} turns)\n", sc.total_turns));
    out.push_str(&format!(
        "  TIR hops: {} (ok {} / err {}) | TIR efficiency: {:.1}%\n",
        sc.total_tir_hops, sc.tir_ok_hops, sc.tir_err_hops, sc.tir_efficiency_pct
    ));
    out.push_str(&format!(
        "  KV: {} rollbacks, {} tokens reclaimed, {} folds, {} tokens saved | Cache hit: {:.1}%\n",
        sc.total_kv_rollbacks,
        sc.total_kv_tokens_reclaimed,
        sc.total_kv_folds,
        sc.total_kv_tokens_saved,
        sc.kv_cache_hit_pct
    ));
    out.push_str(&format!("  Client tools/turn: mean {:.2} (pre-TIR {:.1}), p90 {} (pre-TIR {}), bursts>=5: {:.1}% (pre-TIR {:.1}%)\n",
        sc.mean_client_tools_per_turn, PRE_TIR_MEAN_TOOLS, sc.p90_client_tools_per_turn,
        PRE_TIR_P90_TOOLS, sc.pct_bursts_5plus, PRE_TIR_PCT_BURSTS_5PLUS));
    out.push_str(&format!(
        "  Median decode: {:.1} tok/s | Anomalous turns: {}\n",
        sc.median_decode_tok_s, sc.anomalous_turns
    ));
    out.push_str(&format!(
        "  Verified diffs: {} | feedback good {} / bad {} | outcomes ok {} / recov {} / fail {} / corr {}\n",
        sc.verified_diffs_applied,
        sc.feedback_good,
        sc.feedback_bad,
        sc.outcome_success,
        sc.outcome_recovered,
        sc.outcome_failed,
        sc.outcome_corrected
    ));
    if !sc.top_tir_tools.is_empty() {
        out.push_str("  Top TIR tools:\n");
        for (tool, n) in &sc.top_tir_tools {
            out.push_str(&format!("    {}: {}\n", tool, n));
        }
    }
    out
}

fn build_command(cfg: &RsiTrainConfig) -> String {
    let mut parts = vec![
        cfg.python_bin.to_string_lossy().to_string(),
        cfg.script_path.to_string_lossy().to_string(),
        "--out-dir".to_string(),
        cfg.out_dir.to_string_lossy().to_string(),
    ];
    parts.extend(cfg.extra_args.iter().cloned());
    parts.join(" ")
}

pub fn run_train(cfg: &RsiTrainConfig, dry_run: bool) -> Result<RsiTrainResult> {
    let command = build_command(cfg);
    let report_path = cfg.out_dir.join("rsi_v9_qwen4_train_report.json");
    if dry_run {
        return Ok(RsiTrainResult {
            dry_run: true,
            exit_code: 0,
            command,
            report_path,
            winner_json: None,
            summary: "dry run".to_string(),
        });
    }
    // Remove any stale report before running so a failed trainer never reads an old winner.
    if report_path.exists() {
        let _ = std::fs::remove_file(&report_path);
    }
    let status = std::process::Command::new(&cfg.python_bin)
        .arg(&cfg.script_path)
        .arg("--out-dir")
        .arg(&cfg.out_dir)
        .args(&cfg.extra_args)
        .status()
        .context("spawn rsi trainer")?;
    let exit_code = status.code().unwrap_or(-1);
    let mut winner_json = None;
    let mut summary = format!("trainer exited with code {}", exit_code);
    if exit_code == 0 && report_path.exists() {
        if let Ok(raw) = std::fs::read_to_string(&report_path) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                winner_json = v.get("winner").cloned();
                if let Some(s) = v.get("summary").and_then(|s| s.as_str()) {
                    summary = s.to_string();
                }
            }
        }
    }
    Ok(RsiTrainResult {
        dry_run: false,
        exit_code,
        command,
        report_path,
        winner_json,
        summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redactor() -> modesty_secrets::SecretRedactor {
        modesty_secrets::SecretRedactor::default_patterns()
    }

    fn sample_trace(id: &str, session: &str, tools: u32) -> TurnTrace {
        TurnTrace {
            id: id.to_string(),
            ts: Utc::now().to_rfc3339(),
            session_id: session.to_string(),
            model: "kling-mini".to_string(),
            prompt_preview: "hello".to_string(),
            response_preview: "world".to_string(),
            prompt_tokens: 100,
            completion_tokens: 200,
            context_tokens: 300,
            peak_prompt_tokens: 100,
            cached_prompt_tokens: 50,
            reasoning_tokens: 8,
            decode_tok_s: 42.0,
            tir_hops: vec![TirHopRecord {
                tool: "grep".to_string(),
                summary: "found".to_string(),
                ok: true,
                latency_ms: 1.0,
                ..Default::default()
            }],
            kv_rollbacks: 1,
            kv_tokens_reclaimed: 5,
            kv_folds: 1,
            kv_tokens_saved: 7,
            outer_kv_tokens_saved: 0,
            client_tool_calls: tools,
            tir_bypass_candidates: None,
            verified_diff_applied: true,
            user_feedback: None,
            anomaly_tags: Vec::new(),
            outcome_status: "success".to_string(),
            tool_error_count: 0,
            tool_recovery_count: 0,
            verify_cmd_passed: None,
            user_corrected_next: false,
            turn_wall_ms: 1200,
        }
    }

    #[test]
    fn active_rsi_tags_anomalies_and_prioritizes_export() {
        let dir = tempfile::tempdir().unwrap();
        let store = RsiStore::in_memory().unwrap();
        let r = redactor();
        let mut clean = sample_trace("clean", "s", 1);
        clean.decode_tok_s = 320.0;
        clean.ts = "2026-11-30T20:01:00Z".to_string();

        let mut bypass = sample_trace("bypass", "s", 12);
        bypass.tir_hops.clear();
        bypass.decode_tok_s = 95.0;
        bypass.ts = "2026-11-30T20:00:00Z".to_string();

        store.record_turn(&clean, &r).unwrap();
        store.record_turn(&bypass, &r).unwrap();
        let sc = store.scorecard(10).unwrap();
        assert_eq!(sc.anomalous_turns, 1);
        assert!(sc
            .anomaly_counts
            .iter()
            .any(|(k, v)| k == "tir_bypass_burst" && *v == 1));
        assert!(sc
            .anomaly_counts
            .iter()
            .any(|(k, v)| k == "low_decode_tps" && *v == 1));
        assert!((sc.kv_cache_hit_pct - 50.0).abs() < 1e-6);

        let out = dir.path().join("prio.jsonl");
        store.export_jsonl(&out, 10).unwrap();
        let first_line = std::fs::read_to_string(&out)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_string();
        let first: TurnTrace = serde_json::from_str(&first_line).unwrap();
        assert_eq!(first.id, "bypass");
    }

    #[test]
    fn cloud_and_non_tir_models_skip_tir_bypass_and_decode_tps_anomalies() {
        for model in [
            "nous/anthropic/claude-sonnet-4.6",
            "openrouter/openai/gpt-4.1",
            "gemini/gemini-2.5-pro",
            "qwen3-32b",
            "dual-motor",
            "barbatos",
            "cosd-collab",
        ] {
            let mut t = sample_trace("cloud", "s", 14);
            t.model = model.to_string();
            t.tir_hops.clear();
            t.decode_tok_s = 45.0;
            t.kv_rollbacks = 0;
            let tags = classify_anomalies(&t);
            assert!(
                tags.is_empty(),
                "expected no false TIR anomalies for {model}, got {tags:?}"
            );
        }

        // Default local qwen4-35b-a3b on Barbatos IS TIR-capable and uses an 80 tok/s floor.
        let mut q4 = sample_trace("q4", "s", 14);
        q4.model = "qwen4-35b-a3b".to_string();
        q4.tir_hops.clear();
        q4.decode_tok_s = 45.0;
        let q4_tags = classify_anomalies(&q4);
        assert!(q4_tags.iter().any(|t| t == "tir_bypass_burst"));
        assert!(q4_tags.iter().any(|t| t == "low_decode_tps"));

        // Normal qwen4 variance (95 tok/s) should NOT fire low_decode_tps, whereas inkling2-mini should.
        q4.decode_tok_s = 95.0;
        let q4_ok_tags = classify_anomalies(&q4);
        assert!(!q4_ok_tags.iter().any(|t| t == "low_decode_tps"));

        // Tiny completions (< 100 tokens) should NOT fire low_decode_tps.
        let mut short_turn = sample_trace("short", "s", 0);
        short_turn.model = "inkling2-mini".to_string();
        short_turn.completion_tokens = 42;
        short_turn.decode_tok_s = 35.0;
        assert!(!classify_anomalies(&short_turn)
            .iter()
            .any(|t| t == "low_decode_tps"));

        // Pure non-TIR outer calls (e.g. MCP/browser with tir_bypass_candidates = Some(0)) must NOT fire tir_bypass_burst.
        let mut mcp_only = sample_trace("mcp", "s", 14);
        mcp_only.model = "qwen4-35b-a3b".to_string();
        mcp_only.tir_hops.clear();
        mcp_only.tir_bypass_candidates = Some(0);
        mcp_only.decode_tok_s = 150.0;
        assert!(!classify_anomalies(&mcp_only)
            .iter()
            .any(|t| t == "tir_bypass_burst"));
    }

    #[test]
    fn scorecard_bounds_corrupt_kv_tokens_saved_outlier() {
        let store = RsiStore::in_memory().unwrap();
        let r = redactor();
        let mut corrupt = sample_trace("corrupt", "s", 2);
        corrupt.prompt_tokens = 100_000;
        corrupt.completion_tokens = 10_000;
        corrupt.kv_tokens_saved = 1_610_020_918;
        corrupt.outer_kv_tokens_saved = 4_000;
        corrupt.decode_tok_s = 250.0;
        store.record_turn(&corrupt, &r).unwrap();
        let sc = store.scorecard(10).unwrap();
        assert_eq!(sc.total_kv_tokens_saved, 110_000);
        assert_eq!(sc.total_outer_kv_tokens_saved, 4_000);
        assert!(sc.kv_savings_pct <= 100.0 && sc.kv_savings_pct > 0.0);
    }

    #[test]
    fn redaction_scrubs_previews() {
        let store = RsiStore::in_memory().unwrap();
        let mut t = sample_trace("t1", "s1", 3);
        t.prompt_preview = "token sk-test1234567890abcdef".to_string();
        store.record_turn(&t, &redactor()).unwrap();
        let recent = store.recent(1).unwrap();
        assert_eq!(recent.len(), 1);
        assert!(!recent[0].prompt_preview.contains("sk-test1234567890abcdef"));
    }

    #[test]
    fn scorecard_math() {
        let store = RsiStore::in_memory().unwrap();
        let r = redactor();
        store.record_turn(&sample_trace("a", "s", 2), &r).unwrap();
        store.record_turn(&sample_trace("b", "s", 6), &r).unwrap();
        let sc = store.scorecard(10).unwrap();
        assert_eq!(sc.total_turns, 2);
        assert_eq!(sc.total_tir_hops, 2);
        assert_eq!(sc.tir_ok_hops, 2);
        assert!((sc.mean_client_tools_per_turn - 4.0).abs() < 1e-9);
        assert_eq!(sc.p90_client_tools_per_turn, 6);
        assert!((sc.pct_bursts_5plus - 50.0).abs() < 1e-9);
    }

    #[test]
    fn latest_feedback_marks_latest_turn() {
        let store = RsiStore::in_memory().unwrap();
        let r = redactor();
        let mut t1 = sample_trace("t1", "sess", 1);
        t1.ts = "2024-01-01T00:00:00Z".to_string();
        let mut t2 = sample_trace("t2", "sess", 1);
        t2.ts = "2024-01-02T00:00:00Z".to_string();
        store.record_turn(&t1, &r).unwrap();
        store.record_turn(&t2, &r).unwrap();
        let id = store.set_latest_feedback("sess", "good").unwrap();
        assert_eq!(id.as_deref(), Some("t2"));
        let sc = store.scorecard(10).unwrap();
        assert_eq!(sc.feedback_good, 1);
    }

    #[test]
    fn export_jsonl_writes_lines() {
        let dir = tempfile::tempdir().unwrap();
        let store = RsiStore::in_memory().unwrap();
        let r = redactor();
        store.record_turn(&sample_trace("x", "s", 1), &r).unwrap();
        let out = dir.path().join("out.jsonl");
        let n = store.export_jsonl(&out, 10).unwrap();
        assert_eq!(n, 1);
        let content = std::fs::read_to_string(&out).unwrap();
        assert_eq!(content.lines().count(), 1);
    }

    #[test]
    fn scorecard_excludes_pre_migration_untracked_cache_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("legacy_rsi.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE turns (
                    id TEXT PRIMARY KEY,
                    ts TEXT NOT NULL,
                    session_id TEXT NOT NULL,
                    model TEXT NOT NULL,
                    prompt_preview TEXT NOT NULL,
                    response_preview TEXT NOT NULL,
                    prompt_tokens INTEGER NOT NULL,
                    completion_tokens INTEGER NOT NULL,
                    cached_prompt_tokens INTEGER NOT NULL DEFAULT 0,
                    reasoning_tokens INTEGER NOT NULL DEFAULT 0,
                    decode_tok_s REAL NOT NULL,
                    tir_hops TEXT NOT NULL,
                    kv_rollbacks INTEGER NOT NULL,
                    kv_tokens_reclaimed INTEGER NOT NULL,
                    kv_folds INTEGER NOT NULL,
                    kv_tokens_saved INTEGER NOT NULL,
                    client_tool_calls INTEGER NOT NULL,
                    verified_diff_applied INTEGER NOT NULL,
                    feedback TEXT,
                    anomaly_tags TEXT NOT NULL DEFAULT '[]'
                );",
            )
            .unwrap();
            // Pre-migration legacy row with 0 cached tokens across 10,000 prompt tokens.
            conn.execute(
                "INSERT INTO turns VALUES ('legacy','2026-11-30T00:00:00Z','s0','m','p','r',10000,50,0,0,200.0,'[]',0,0,0,0,1,0,NULL,'[]')",
                [],
            )
            .unwrap();
            // Post-instrumentation hit row (900 / 1000).
            conn.execute(
                "INSERT INTO turns VALUES ('hit','2026-11-30T01:00:00Z','s1','m','p','r',1000,50,900,0,250.0,'[]',0,0,0,0,1,0,NULL,'[]')",
                [],
            )
            .unwrap();
            // Post-instrumentation legitimate cold-start miss (0 / 1000).
            conn.execute(
                "INSERT INTO turns VALUES ('cold','2026-11-30T02:00:00Z','s2','m','p','r',1000,50,0,0,250.0,'[]',0,0,0,0,1,0,NULL,'[]')",
                [],
            )
            .unwrap();
        }
        let store = RsiStore::open(&db_path).unwrap();
        let sc = store.scorecard(10).unwrap();
        assert_eq!(sc.total_turns, 3);
        assert_eq!(sc.total_cached_prompt_tokens, 900);
        // 900 / (1000 + 1000) = 45.0%, excluding the 10,000-token pre-migration row.
        assert!((sc.kv_cache_hit_pct - 45.0).abs() < 1e-6);
    }

    #[test]
    fn run_train_dry_run() {
        let cfg = RsiTrainConfig {
            script_path: PathBuf::from("/tmp/script.py"),
            python_bin: PathBuf::from("python3"),
            out_dir: PathBuf::from("/tmp/out"),
            extra_args: vec!["--foo".to_string()],
        };
        let res = run_train(&cfg, true).unwrap();
        assert!(res.dry_run);
        assert!(res.command.contains("/tmp/script.py"));
        assert!(res.command.contains("--foo"));
    }

    #[test]
    fn session_turns_returns_chronological_traces_with_prefix_fallback() {
        let store = RsiStore::in_memory().unwrap();
        let red = modesty_secrets::SecretRedactor::default_patterns();
        let mk = |id: &str, ts: &str, sid: &str, hops: usize, outer: u32| TurnTrace {
            id: id.into(),
            ts: ts.into(),
            session_id: sid.into(),
            model: "inkling2-mini".into(),
            prompt_preview: format!("prompt {id}"),
            response_preview: "ok".into(),
            prompt_tokens: 1000,
            completion_tokens: 100,
            cached_prompt_tokens: 800,
            reasoning_tokens: 50,
            decode_tok_s: 250.0,
            tir_hops: (0..hops)
                .map(|i| TirHopRecord {
                    tool: "fs_inspect".into(),
                    summary: format!("hop {i}"),
                    ok: true,
                    latency_ms: 2.0,
                    ..Default::default()
                })
                .collect(),
            kv_rollbacks: 0,
            kv_tokens_reclaimed: 0,
            kv_folds: 0,
            kv_tokens_saved: 0,
            outer_kv_tokens_saved: 0,
            client_tool_calls: outer,
            tir_bypass_candidates: None,
            verified_diff_applied: false,
            user_feedback: None,
            anomaly_tags: Vec::new(),
            ..Default::default()
        };

        store
            .record_turn(
                &mk("t1", "2026-12-04T12:00:00Z", "f0a044e9-1111", 3, 2),
                &red,
            )
            .unwrap();
        store
            .record_turn(&mk("t2", "2026-12-04T12:01:00Z", "other-sess", 9, 9), &red)
            .unwrap();
        store
            .record_turn(
                &mk("t3", "2026-12-04T12:02:00Z", "f0a044e9-1111", 1, 5),
                &red,
            )
            .unwrap();

        let exact = store.session_turns("f0a044e9-1111", 10).unwrap();
        assert_eq!(exact.len(), 2);
        assert_eq!(exact[0].id, "t1");
        assert_eq!(exact[0].tir_hops.len(), 3);
        assert_eq!(exact[1].id, "t3");
        assert_eq!(exact[1].client_tool_calls, 5);

        let by_prefix = store.session_turns("f0a044e9", 10).unwrap();
        assert_eq!(by_prefix.len(), 2);
        assert_eq!(by_prefix[1].id, "t3");

        // SQL LIKE wildcards must be escaped so "%%%%%%" cannot leak all sessions
        assert!(store.session_turns("%%%%%%", 10).unwrap().is_empty());
        assert!(store.session_turns("______", 10).unwrap().is_empty());
    }

    #[test]
    fn scorecard_even_median_zero_filter_export_priority_and_pii_scrubbing() {
        let dir = tempfile::tempdir().unwrap();
        let store = RsiStore::in_memory().unwrap();
        let r = redactor();

        let synthetic_ssn = concat!("123", "-45-", "6789");
        let mut t1 = sample_trace("t1", "s1", 0);
        t1.decode_tok_s = 100.0;
        t1.ts = "2026-12-01T00:00:01Z".into();
        t1.prompt_preview = format!(
            "email alice@example.com ssn {synthetic_ssn} path /home/testuser/secret win C:\\Users\\TestUser\\tax.xlsx"
        );
        t1.user_feedback = Some("bad".into());

        let mut t2 = sample_trace("t2", "s1", 0);
        t2.decode_tok_s = 200.0;
        t2.ts = "2026-12-01T00:00:02Z".into();

        // Zero-speed slash turn must NOT drag down median_decode_tok_s
        let mut t3 = sample_trace("t3", "s1", 0);
        t3.decode_tok_s = 0.0;
        t3.ts = "2026-12-01T00:00:03Z".into();
        t3.tir_hops.clear();

        // Non-exportable accounting turn must be excluded from export_jsonl
        let mut priv_t = sample_trace("priv", "s-acct", 1);
        priv_t.ts = "2026-12-01T00:00:04Z".into();
        priv_t.user_feedback = Some("bad".into());

        store.record_turn(&t1, &r).unwrap();
        store.record_turn(&t2, &r).unwrap();
        store.record_turn(&t3, &r).unwrap();
        store
            .record_turn_scoped(&priv_t, &r, "accounting", false)
            .unwrap();

        let sc = store.scorecard(10).unwrap();
        // True even-N median of [100.0, 200.0] (ignoring t3=0.0, plus priv_t=42.0 -> [42, 100, 200] => 100.0)
        assert!((sc.median_decode_tok_s - 100.0).abs() < 1e-9);

        // Export with limit=1 must pick older bad-feedback t1 over newer clean t2/t3, and skip priv_t
        let out = dir.path().join("top1.jsonl");
        let n = store.export_jsonl(&out, 1).unwrap();
        assert_eq!(n, 1);
        let exported: TurnTrace =
            serde_json::from_str(std::fs::read_to_string(&out).unwrap().trim()).unwrap();
        assert_eq!(exported.id, "t1");
        assert!(!exported.prompt_preview.contains("alice@example.com"));
        assert!(!exported.prompt_preview.contains(synthetic_ssn));
        assert!(!exported.prompt_preview.contains("testuser"));
    }

    #[test]
    fn tir_hop_record_batch_fields_round_trip_and_backwards_compat() {
        // Legacy JSON without batch fields must still deserialize cleanly.
        let legacy: TirHopRecord = serde_json::from_str(
            r#"{"tool":"fs_inspect","summary":"ls","ok":true,"latency_ms":1.2}"#,
        )
        .unwrap();
        assert_eq!(legacy.tool, "fs_inspect");
        assert!(legacy.batch_id.is_none());
        assert!(legacy.execution_mode.is_none());

        // Batch hops persist and reload intact through RsiStore (with preview scrubbing).
        let store = RsiStore::in_memory().unwrap();
        let redactor = modesty_secrets::SecretRedactor::default_patterns();
        let mut trace = sample_trace("batch-turn", "sess-b", 0);
        trace.tir_hops = vec![
            TirHopRecord {
                tool: "fs_inspect".into(),
                summary: "ls src".into(),
                ok: true,
                latency_ms: 0.9,
                batch_id: Some("b1".into()),
                batch_index: Some(0),
                call_id: Some("b1-0".into()),
                execution_mode: Some("parallel".into()),
                batch_wall_ms: Some(1.4),
                output_preview: Some("contact alice@example.com".into()),
            },
            TirHopRecord {
                tool: "read_file".into(),
                summary: "a.rs".into(),
                ok: true,
                latency_ms: 0.4,
                batch_id: Some("b1".into()),
                batch_index: Some(1),
                call_id: Some("b1-1".into()),
                execution_mode: Some("parallel".into()),
                batch_wall_ms: Some(1.4),
                output_preview: Some("ok".into()),
            },
        ];
        store.record_turn(&trace, &redactor).unwrap();
        let reloaded = store.session_turns("sess-b", 10).unwrap();
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0].tir_hops.len(), 2);
        assert_eq!(reloaded[0].tir_hops[0].batch_id.as_deref(), Some("b1"));
        assert_eq!(reloaded[0].tir_hops[0].call_id.as_deref(), Some("b1-0"));
        assert_eq!(
            reloaded[0].tir_hops[0].execution_mode.as_deref(),
            Some("parallel")
        );
        assert_eq!(reloaded[0].tir_hops[0].batch_wall_ms, Some(1.4));
        assert!(
            !reloaded[0].tir_hops[0]
                .output_preview
                .as_deref()
                .unwrap_or("")
                .contains("alice@example.com"),
            "output_preview must be PII-scrubbed in rsi.db"
        );
    }

    #[test]
    fn detect_user_correction_flags_real_corrections_without_false_positives() {
        assert!(detect_user_correction("No, that's the wrong file"));
        assert!(detect_user_correction("wrong path, check barbatos instead"));
        assert!(detect_user_correction("That didn't fix it, still failing"));
        assert!(detect_user_correction("Please revert that change"));
        assert!(!detect_user_correction("No problem, thanks!"));
        assert!(!detect_user_correction("No worries, go ahead"));
        assert!(!detect_user_correction("/status"));
        assert!(!detect_user_correction("Can you also add unit tests?"));
    }

    #[test]
    fn implicit_outcomes_correction_and_full_trajectory_export() {
        let dir = tempfile::tempdir().unwrap();
        let store = RsiStore::in_memory().unwrap();
        let r = redactor();

        let mut t1 = sample_trace("t1", "sess-code", 2);
        t1.ts = "2026-12-07T10:00:05Z".to_string();
        t1.prompt_preview = "Fix bug for alice@example.com".to_string();
        t1.outcome_status = "recovered".to_string();
        t1.tool_error_count = 1;
        t1.tool_recovery_count = 1;
        t1.verify_cmd_passed = Some(true);
        t1.turn_wall_ms = 2400;
        store.record_turn_scoped(&t1, &r, "code", true).unwrap();

        let marked = store.mark_previous_turn_corrected("sess-code").unwrap();
        assert_eq!(marked.as_deref(), Some("t1"));

        let mut priv_t = sample_trace("t-priv", "sess-priv", 1);
        priv_t.ts = "2026-12-07T10:05:00Z".to_string();
        store
            .record_turn_scoped(&priv_t, &r, "personal", true)
            .unwrap();

        let sc = store.scorecard(10).unwrap();
        assert_eq!(sc.outcome_corrected, 1);

        // Create a matching mock sessions.db
        let sess_db = dir.path().join("sessions.db");
        {
            let conn = Connection::open(&sess_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, created_at TEXT, updated_at TEXT, scope TEXT, persona TEXT);
                 CREATE TABLE messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    session_id TEXT NOT NULL,
                    role TEXT NOT NULL,
                    content TEXT NOT NULL,
                    tool_call_id TEXT,
                    name TEXT,
                    tool_calls TEXT,
                    created_at TEXT NOT NULL,
                    reasoning_content TEXT,
                    images TEXT,
                    tir_hops TEXT
                 );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sessions VALUES ('sess-code','Code','2026-12-07T10:00:00Z','2026-12-07T10:00:05Z','code',NULL)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sessions VALUES ('sess-priv','Private','2026-12-07T10:04:00Z','2026-12-07T10:05:00Z','personal',NULL)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages (session_id, role, content, created_at) VALUES ('sess-code','user','Fix bug for alice@example.com with sk-secret1234567890abcdef','2026-12-07T10:00:01Z')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages (session_id, role, content, reasoning_content, created_at) VALUES ('sess-code','assistant','Done!','Checked /home/bob/repo','2026-12-07T10:00:04Z')",
                [],
            )
            .unwrap();
        }

        let out = dir.path().join("full.jsonl");
        let (total, full) = store
            .export_full_trajectories_jsonl(&sess_db, &out, 10, &r)
            .unwrap();
        assert_eq!(total, 1, "personal scope must be excluded");
        assert_eq!(full, 1);

        let raw = std::fs::read_to_string(&out).unwrap();
        assert!(!raw.contains("alice@example.com"));
        assert!(!raw.contains("sk-secret1234567890abcdef"));
        assert!(!raw.contains("/home/bob"));
        let rec: FullTrajectoryRecord = serde_json::from_str(raw.trim()).unwrap();
        assert!(rec.has_full_trajectory);
        assert_eq!(rec.messages.len(), 2);
        assert!(rec.trace.user_corrected_next);
        assert_eq!(rec.trace.outcome_status, "corrected");
    }

    #[test]
    fn context_and_peak_prompt_tokens_round_trip_and_migrate_legacy_db() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("legacy_rsi.db");
        {
            // Simulate a pre-migration rsi.db lacking context_tokens and peak_prompt_tokens.
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE turns (
                    id TEXT PRIMARY KEY,
                    ts TEXT NOT NULL,
                    session_id TEXT NOT NULL,
                    model TEXT NOT NULL,
                    prompt_preview TEXT NOT NULL,
                    response_preview TEXT NOT NULL,
                    prompt_tokens INTEGER NOT NULL,
                    completion_tokens INTEGER NOT NULL,
                    decode_tok_s REAL NOT NULL,
                    tir_hops TEXT NOT NULL,
                    kv_rollbacks INTEGER NOT NULL,
                    kv_tokens_reclaimed INTEGER NOT NULL,
                    kv_folds INTEGER NOT NULL,
                    kv_tokens_saved INTEGER NOT NULL,
                    client_tool_calls INTEGER NOT NULL,
                    verified_diff_applied INTEGER NOT NULL,
                    feedback TEXT
                );
                INSERT INTO turns VALUES (
                    'legacy-1','2026-12-08T17:00:00Z','sess-mig-123456','qwen4-35b-a3b-fast',
                    'old','ok',140000,700,160.0,'[]',0,0,0,0,3,0,NULL
                );",
            )
            .unwrap();
        }

        let store = RsiStore::open(&db_path).unwrap();
        let red = redactor();
        let mut fresh = sample_trace("fresh-1", "sess-mig-123456", 3);
        fresh.ts = "2026-12-09T11:30:00Z".to_string();
        fresh.prompt_tokens = 140_737;
        fresh.peak_prompt_tokens = 35_400;
        fresh.context_tokens = 36_109;
        store.record_turn(&fresh, &red).unwrap();

        let recent = store.recent(5).unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].id, "fresh-1");
        assert_eq!(recent[0].context_tokens, 36_109);
        assert_eq!(recent[0].peak_prompt_tokens, 35_400);
        assert_eq!(recent[1].id, "legacy-1");
        assert_eq!(recent[1].context_tokens, 0);
        assert_eq!(recent[1].peak_prompt_tokens, 0);

        let by_exact = store.session_turns("sess-mig-123456", 10).unwrap();
        assert_eq!(by_exact.len(), 2);
        assert_eq!(by_exact[1].context_tokens, 36_109);
        assert_eq!(by_exact[1].peak_prompt_tokens, 35_400);

        let by_prefix = store.session_turns("sess-mig", 10).unwrap();
        assert_eq!(by_prefix.len(), 2);
        assert_eq!(by_prefix[1].context_tokens, 36_109);
        assert_eq!(by_prefix[1].peak_prompt_tokens, 35_400);

        let exportable = store.load_exportable_traces(10).unwrap();
        let fresh_exp = exportable.iter().find(|t| t.id == "fresh-1").unwrap();
        assert_eq!(fresh_exp.context_tokens, 36_109);
        assert_eq!(fresh_exp.peak_prompt_tokens, 35_400);
    }
}
