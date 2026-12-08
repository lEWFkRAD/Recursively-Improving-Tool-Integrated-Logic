use std::path::{Path, PathBuf};

use crate::config::{default_true, ThinkingLevel};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use modesty_rsi::TirHopRecord;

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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SpeculateOptions {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub thinking_level: Option<ThinkingLevel>,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeculateApplyResult {
    pub ok: bool,
    pub status: String,
    pub output: String,
    pub audit_id: String,
    pub repo_dir: String,
    pub files_touched: Vec<String>,
    pub checkpoint_ref: Option<String>,
}

pub(crate) fn is_verification_tir_hop(hop: &TirHopRecord) -> bool {
    let tool = hop.tool.trim().to_ascii_lowercase();
    matches!(
        tool.as_str(),
        "sandbox_test" | "test" | "verify" | "check" | "run_tests" | "cargo_test" | "pytest"
    ) || (tool.starts_with("sandbox_")
        && (tool.contains("test") || tool.contains("verify") || tool.contains("check")))
}

/// Deterministic scorer for speculative ghost lanes.
/// Strictly requires real passing verification tool execution (`tir_hops`), never trusting
/// prose claims such as `"VERIFIED PASS"`, `"pass"`, or `"ok"` in content or reasoning.
pub fn score_speculate_lane(
    content: &str,
    _reasoning: &str,
    tir_hops: &[TirHopRecord],
    ok: bool,
    temperature: f32,
) -> (f64, bool, String) {
    if !ok {
        return (-1000.0, false, "backend request failed".to_string());
    }
    let last_verify_hop = tir_hops.iter().rev().find(|h| is_verification_tir_hop(h));
    let verified_pass = last_verify_hop.is_some_and(|h| h.ok);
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
        format!("{} TIR error(s) without verified tool pass", tir_errors)
    } else if has_diff {
        "candidate diff produced (unverified)".to_string()
    } else {
        "completed without verified tool pass".to_string()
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
    let dream_journal =
        std::fs::read_to_string(data_dir.join("dream-journal.md")).unwrap_or_default();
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
        let mut val: Value = serde_json::from_str(trimmed).with_context(|| {
            format!(
                "invalid JSON on line {} of rsi_frontier_queue.jsonl",
                idx + 1
            )
        })?;
        let row_id = val
            .get("id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("row-{idx}"));
        if updated_item.is_none() && (row_id == target_id || format!("{idx}") == target_id) {
            let cur = val
                .get("included")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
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
