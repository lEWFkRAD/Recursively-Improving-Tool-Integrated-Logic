use modesty_effects::{EffectOutcome, PendingApproval};
use modesty_rsi::TurnTrace;
use serde::{Deserialize, Serialize};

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
    /// True when the backend served `/status` (GPU/ctx numbers are real).
    /// False for a reachable backend with no status route, e.g. a remote
    /// OpenAI-compatible front end: the numbers above are then unknown, not zero.
    #[serde(default)]
    pub telemetry: bool,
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
    ReasoningDelta {
        text: String,
    },
    ContentDelta {
        text: String,
    },
    TirHop {
        tool: String,
        summary: String,
        output_preview: String,
        latency_ms: f64,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        batch_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        batch_index: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        execution_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        batch_wall_ms: Option<f64>,
    },
    KvRollback {
        tokens_reclaimed: u64,
        tool: String,
    },
    KvFold {
        hops_compressed: u32,
        tokens_saved: u64,
    },
    ToolCallProgress {
        tool: String,
        bytes: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview_html: Option<String>,
    },
    ToolCallPending {
        approval: PendingApproval,
    },
    ToolExecuted {
        tool: String,
        outcome: EffectOutcome,
    },
    FileAttached {
        path: String,
        label: Option<String>,
        name: String,
        size: u64,
    },
    TodoUpdated {
        items: Vec<TodoItem>,
    },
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
    SubagentProgress {
        id: String,
        role: String,
        status: String,
        step: usize,
        max_steps: usize,
        tir_hops: usize,
        tool_calls: usize,
        elapsed_ms: u64,
        activity: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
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
    Done {
        trace: TurnTrace,
    },
    Error {
        message: String,
    },
}

// ---------------------------------------------------------------------------
// TIR event parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ActiveTirBatch {
    id: String,
    wall_ms: Option<f64>,
    next_idx: usize,
}

pub struct TirEventParser {
    buf: String,
    active_hop: Option<String>,
    active_batch: Option<ActiveTirBatch>,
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
    let end = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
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
            active_batch: None,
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
            if let Some(ev) = self.parse_hop_block(&hop) {
                events.push(ev);
            }
        }
        self.active_batch = None;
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
                if let Some(ev) = self.parse_hop_block(&block) {
                    out.push(ev);
                }
            }
            return;
        }
        if self.try_parse_batch_header(line) {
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

    fn is_valid_id_token(s: &str) -> bool {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    }

    /// Parse optional batch header:
    /// `[tir:batch:<batch_id> count=<N> parallel=<P> serialized=<S> wall=<W>ms]`
    /// Malformed headers are safely ignored and never panic.
    fn try_parse_batch_header(&mut self, line: &str) -> bool {
        let Some(after_prefix) = line.strip_prefix("[tir:batch:") else {
            return false;
        };
        let Some(close) = after_prefix.find(']') else {
            return false;
        };
        // Only treat as a standalone header if nothing meaningful follows `]`.
        if !after_prefix[close + 1..].trim().is_empty() {
            return false;
        }
        let inner = after_prefix[..close].trim();
        let mut parts = inner.split_whitespace();
        let Some(batch_id) = parts.next() else {
            return false;
        };
        if !Self::is_valid_id_token(batch_id) {
            return false;
        }
        let mut wall_ms: Option<f64> = None;
        for tok in parts {
            let Some((k, v)) = tok.split_once('=') else {
                return false;
            };
            if matches!(k, "wall" | "wall_ms") {
                let num = v.trim_end_matches("ms");
                if let Ok(parsed) = num.parse::<f64>() {
                    if parsed.is_finite() && parsed >= 0.0 {
                        wall_ms = Some(parsed);
                    }
                }
            }
        }
        self.active_batch = Some(ActiveTirBatch {
            id: batch_id.to_string(),
            wall_ms,
            next_idx: 0,
        });
        true
    }

    fn ends_with_ms(s: &str) -> bool {
        let trimmed = s.trim_end();
        trimmed.ends_with("ms)") && trimmed.rfind('(').is_some()
    }

    /// Zero-regex parser for single-hop and batched TIR markers:
    /// - Single: `[tir:<tool>] <summary> => <out> (<ms>ms)` (or `[<tool>] ...`)
    /// - Batch:  `[tir:<tool> batch=<id> idx=<I> call=<cid> mode=<parallel|serialized>] <summary> => <out> (<ms>ms)`
    fn parse_hop_block(&mut self, raw: &str) -> Option<StreamEvent> {
        let line = raw.trim();
        let after_open = line.strip_prefix('[')?;
        let close = after_open.find(']')?;
        let tag = after_open[..close].trim();
        let mut tag_parts = tag.split_whitespace();
        let raw_tool = tag_parts.next()?;
        let tool = raw_tool.strip_prefix("tir:").unwrap_or(raw_tool);
        if tool.is_empty()
            || !tool
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return None;
        }

        let mut batch_id: Option<String> = None;
        let mut batch_index: Option<usize> = None;
        let mut call_id: Option<String> = None;
        let mut execution_mode: Option<String> = None;
        let mut batch_wall_ms: Option<f64> = None;

        for attr in tag_parts {
            let (k, v) = attr.split_once('=')?;
            match k {
                "batch" | "batch_id" => {
                    if !Self::is_valid_id_token(v) {
                        return None;
                    }
                    batch_id = Some(v.to_string());
                }
                "idx" | "index" => {
                    batch_index = v.parse::<usize>().ok();
                }
                "call" | "call_id" => {
                    if !Self::is_valid_id_token(v) {
                        return None;
                    }
                    call_id = Some(v.to_string());
                }
                "mode" | "exec" => {
                    let norm = match v.to_ascii_lowercase().as_str() {
                        "parallel" | "par" => "parallel",
                        "serialized" | "serial" | "seq" | "sequential" => "serialized",
                        _ => return None,
                    };
                    execution_mode = Some(norm.to_string());
                }
                "wall" | "wall_ms" => {
                    let num = v.trim_end_matches("ms");
                    if let Ok(parsed) = num.parse::<f64>() {
                        if parsed.is_finite() && parsed >= 0.0 {
                            batch_wall_ms = Some(parsed);
                        }
                    }
                }
                _ => return None,
            }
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

        if let Some(ref bid) = batch_id {
            if let Some(ref mut active) = self.active_batch {
                if &active.id == bid {
                    if batch_wall_ms.is_none() {
                        batch_wall_ms = active.wall_ms;
                    }
                    if batch_index.is_none() {
                        batch_index = Some(active.next_idx);
                    }
                    active.next_idx = batch_index.map(|i| i + 1).unwrap_or(active.next_idx + 1);
                }
            }
        } else {
            self.active_batch = None;
        }

        let ok = !contains_ignore_ascii_case(out, "error:")
            && !starts_with_ignore_ascii_case(out, "fail")
            && !starts_with_ignore_ascii_case(out, "policy_denied:");
        let preview: String = out.chars().take(200).collect();
        Some(StreamEvent::TirHop {
            tool: tool.to_string(),
            summary: summary.to_string(),
            output_preview: preview,
            latency_ms: ms,
            ok,
            batch_id,
            batch_index,
            call_id,
            execution_mode,
            batch_wall_ms,
        })
    }

    fn parse_line(&mut self, line: &str) -> Option<StreamEvent> {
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
            self.parse_hop_block(line)
        } else {
            None
        }
    }
}
