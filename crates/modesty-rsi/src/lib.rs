//! Zero-PII RSI trajectory store, interactive feedback, scorecard vs pre-TIR baseline,
//! JSONL exporter, and closed-loop `run_rsi_v7_tir_kernel.py` trainer orchestrator.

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TirHopRecord {
    pub tool: String,
    pub summary: String,
    pub ok: bool,
    pub latency_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnTrace {
    pub id: String,
    pub ts: String,
    pub session_id: String,
    pub model: String,
    pub prompt_preview: String,
    pub response_preview: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub decode_tok_s: f64,
    pub tir_hops: Vec<TirHopRecord>,
    pub kv_rollbacks: u32,
    pub kv_tokens_reclaimed: u64,
    pub kv_folds: u32,
    pub kv_tokens_saved: u64,
    pub client_tool_calls: u32,
    pub verified_diff_applied: bool,
    pub user_feedback: Option<String>,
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
    pub mean_client_tools_per_turn: f64,
    pub p90_client_tools_per_turn: usize,
    pub pct_bursts_5plus: f64,
    pub median_decode_tok_s: f64,
    pub verified_diffs_applied: usize,
    pub feedback_good: usize,
    pub feedback_bad: usize,
    pub top_tir_tools: Vec<(String, usize)>,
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
            script_path: PathBuf::from(home)
                .join("recursive-self-improving-loopers/scripts/run_rsi_v7_tir_kernel.py"),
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

fn scrub_trace(trace: &TurnTrace, redactor: &modesty_secrets::SecretRedactor) -> TurnTrace {
    let mut t = trace.clone();
    t.prompt_preview = redactor.scrub(&t.prompt_preview);
    t.response_preview = redactor.scrub(&t.response_preview);
    for hop in &mut t.tir_hops {
        hop.summary = redactor.scrub(&hop.summary);
    }
    t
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
            "CREATE TABLE IF NOT EXISTS turns (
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
            CREATE INDEX IF NOT EXISTS idx_turns_session ON turns(session_id, ts);",
        )?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn record_turn(
        &self,
        trace: &TurnTrace,
        redactor: &modesty_secrets::SecretRedactor,
    ) -> Result<()> {
        let t = scrub_trace(trace, redactor);
        let hops_json = serde_json::to_string(&t.tir_hops)?;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO turns (id, ts, session_id, model, prompt_preview, response_preview,
                prompt_tokens, completion_tokens, decode_tok_s, tir_hops, kv_rollbacks, kv_tokens_reclaimed,
                kv_folds, kv_tokens_saved, client_tool_calls, verified_diff_applied, feedback)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
            params![
                t.id, t.ts, t.session_id, t.model, t.prompt_preview, t.response_preview,
                t.prompt_tokens as i64, t.completion_tokens as i64, t.decode_tok_s, hops_json,
                t.kv_rollbacks as i64, t.kv_tokens_reclaimed as i64, t.kv_folds as i64,
                t.kv_tokens_saved as i64, t.client_tool_calls as i64,
                t.verified_diff_applied as i64, t.user_feedback
            ],
        )?;
        Ok(())
    }

    pub fn set_feedback(&self, trace_id: &str, feedback: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "UPDATE turns SET feedback = ?1 WHERE id = ?2",
            params![feedback, trace_id],
        )?;
        Ok(n > 0)
    }

    pub fn set_latest_feedback(
        &self,
        session_id: &str,
        feedback: &str,
    ) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        let row: Option<String> = conn
            .query_row(
                "SELECT id FROM turns WHERE session_id = ?1 ORDER BY ts DESC, rowid DESC LIMIT 1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = row {
            conn.execute("UPDATE turns SET feedback = ?1 WHERE id = ?2", params![feedback, id])?;
            Ok(Some(id))
        } else {
            Ok(None)
        }
    }

    fn load_traces(&self, limit: usize) -> Result<Vec<TurnTrace>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, ts, session_id, model, prompt_preview, response_preview, prompt_tokens,
                    completion_tokens, decode_tok_s, tir_hops, kv_rollbacks, kv_tokens_reclaimed,
                    kv_folds, kv_tokens_saved, client_tool_calls, verified_diff_applied, feedback
             FROM turns ORDER BY ts DESC, rowid DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            let hops_raw: String = r.get(9)?;
            let hops: Vec<TirHopRecord> = serde_json::from_str(&hops_raw).unwrap_or_default();
            let verified: i64 = r.get(15)?;
            Ok(TurnTrace {
                id: r.get(0)?,
                ts: r.get(1)?,
                session_id: r.get(2)?,
                model: r.get(3)?,
                prompt_preview: r.get(4)?,
                response_preview: r.get(5)?,
                prompt_tokens: r.get::<_, i64>(6)? as u64,
                completion_tokens: r.get::<_, i64>(7)? as u64,
                decode_tok_s: r.get(8)?,
                tir_hops: hops,
                kv_rollbacks: r.get::<_, i64>(10)? as u32,
                kv_tokens_reclaimed: r.get::<_, i64>(11)? as u64,
                kv_folds: r.get::<_, i64>(12)? as u32,
                kv_tokens_saved: r.get::<_, i64>(13)? as u64,
                client_tool_calls: r.get::<_, i64>(14)? as u32,
                verified_diff_applied: verified != 0,
                user_feedback: r.get(16)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn recent(&self, limit: usize) -> Result<Vec<TurnTrace>> {
        self.load_traces(limit)
    }

    pub fn scorecard(&self, last_n: usize) -> Result<RsiScorecard> {
        let traces = self.load_traces(last_n)?;
        let mut sc = RsiScorecard {
            total_turns: traces.len(),
            ..Default::default()
        };
        let mut tools: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut tools_per_turn: Vec<usize> = Vec::new();
        let mut decodes: Vec<f64> = Vec::new();
        for t in &traces {
            sc.total_tir_hops += t.tir_hops.len();
            for h in &t.tir_hops {
                if h.ok {
                    sc.tir_ok_hops += 1;
                } else {
                    sc.tir_err_hops += 1;
                }
                *tools.entry(h.tool.clone()).or_insert(0) += 1;
            }
            sc.total_kv_rollbacks += t.kv_rollbacks as u64;
            sc.total_kv_tokens_reclaimed += t.kv_tokens_reclaimed;
            sc.total_kv_folds += t.kv_folds as u64;
            sc.total_kv_tokens_saved += t.kv_tokens_saved;
            sc.verified_diffs_applied += t.verified_diff_applied as usize;
            match t.user_feedback.as_deref() {
                Some("good") => sc.feedback_good += 1,
                Some("bad") => sc.feedback_bad += 1,
                _ => {}
            }
            tools_per_turn.push(t.client_tool_calls as usize);
            decodes.push(t.decode_tok_s);
        }
        if !traces.is_empty() {
            sc.mean_client_tools_per_turn =
                tools_per_turn.iter().sum::<usize>() as f64 / traces.len() as f64;
            let mut sorted = tools_per_turn.clone();
            sorted.sort_unstable();
            let idx = ((0.9 * sorted.len() as f64).ceil() as usize).saturating_sub(1);
            sc.p90_client_tools_per_turn = sorted[idx.min(sorted.len() - 1)];
            let bursts = tools_per_turn.iter().filter(|&&n| n >= 5).count();
            sc.pct_bursts_5plus = bursts as f64 / traces.len() as f64 * 100.0;
            decodes.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            sc.median_decode_tok_s = decodes[decodes.len() / 2];
        }
        let mut top: Vec<(String, usize)> = tools.into_iter().collect();
        top.sort_by(|a, b| b.1.cmp(&a.1));
        sc.top_tir_tools = top.into_iter().take(5).collect();
        Ok(sc)
    }

    pub fn export_jsonl(&self, out_path: impl AsRef<Path>, limit: usize) -> Result<usize> {
        let traces = self.load_traces(limit)?;
        let mut s = String::new();
        for t in &traces {
            s.push_str(&serde_json::to_string(t)?);
            s.push('\n');
        }
        std::fs::write(out_path, s)?;
        Ok(traces.len())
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
    out.push_str(&format!("  TIR hops: {} (ok {} / err {})\n", sc.total_tir_hops, sc.tir_ok_hops, sc.tir_err_hops));
    out.push_str(&format!("  KV: {} rollbacks, {} tokens reclaimed, {} folds, {} tokens saved\n",
        sc.total_kv_rollbacks, sc.total_kv_tokens_reclaimed, sc.total_kv_folds, sc.total_kv_tokens_saved));
    out.push_str(&format!("  Client tools/turn: mean {:.2} (pre-TIR {:.1}), p90 {} (pre-TIR {}), bursts>=5: {:.1}% (pre-TIR {:.1}%)\n",
        sc.mean_client_tools_per_turn, PRE_TIR_MEAN_TOOLS, sc.p90_client_tools_per_turn,
        PRE_TIR_P90_TOOLS, sc.pct_bursts_5plus, PRE_TIR_PCT_BURSTS_5PLUS));
    out.push_str(&format!("  Median decode: {:.1} tok/s\n", sc.median_decode_tok_s));
    out.push_str(&format!("  Verified diffs: {} | feedback good {} / bad {}\n",
        sc.verified_diffs_applied, sc.feedback_good, sc.feedback_bad));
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
    let report_path = cfg.out_dir.join("rsi_v7_tir_kernel_train_report.json");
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
    if report_path.exists() {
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
            prompt_tokens: 10,
            completion_tokens: 20,
            decode_tok_s: 42.0,
            tir_hops: vec![TirHopRecord {
                tool: "grep".to_string(),
                summary: "found".to_string(),
                ok: true,
                latency_ms: 1.0,
            }],
            kv_rollbacks: 1,
            kv_tokens_reclaimed: 5,
            kv_folds: 1,
            kv_tokens_saved: 7,
            client_tool_calls: tools,
            verified_diff_applied: true,
            user_feedback: None,
        }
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
}
