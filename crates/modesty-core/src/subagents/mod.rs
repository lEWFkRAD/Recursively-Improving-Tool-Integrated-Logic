pub(crate) mod tools;
pub(crate) mod worker;

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{broadcast, mpsc::UnboundedSender, watch, Mutex};
use uuid::Uuid;

use modesty_effects::EffectEngine;
use modesty_plugins::PluginRegistry;
use modesty_secrets::SecretRedactor;

use crate::checkpoints::{CheckpointManager, MAX_COMPLETED_RECORDS};
use crate::config::{ModestyConfig, ThinkingLevel};
use crate::events::StreamEvent;
use crate::history::sanitize_tool_call_history;
use crate::llm::BasaltClient;
use crate::memory::HindsightClient;
use crate::personas::persona_by_name;
use crate::scopes::ScopeDefinition;
use crate::store::{ChatMessage, SessionStore};
use worker::scrub_with_rwlock;

pub(crate) use tools::{read_file_lines_bounded, run_search_files_cross_platform};
pub(crate) use worker::run_subagent_worker;

// ---------------------------------------------------------------------------
// Module 2: Native Subagent Delegation (`subagent` across Basalt GPU slots)
// ---------------------------------------------------------------------------

pub const SUBAGENT_MAX_CONCURRENT: usize = 8;
pub const SUBAGENT_MAX_DEPTH: u8 = 1;
pub(crate) const SUBAGENT_MAX_EVENTS: usize = 200;
pub(crate) const SUBAGENT_DEFAULT_EXEC_TIMEOUT_SECS: u64 = 600;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentInfo {
    pub id: String,
    #[serde(default)]
    pub parent_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub role: String,
    pub persona: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub thinking_level: String,
    pub read_only: bool,
    pub status: String,
    #[serde(default)]
    pub step: usize,
    #[serde(default)]
    pub max_steps: usize,
    pub elapsed_ms: u64,
    pub tir_hops: usize,
    #[serde(default)]
    pub tool_calls: usize,
    #[serde(default)]
    pub last_activity: String,
    #[serde(default)]
    pub prompt: String,
    pub prompt_preview: String,
    pub summary: String,
    #[serde(default)]
    pub steering_count: usize,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentTraceEvent {
    pub seq: u64,
    pub ts: String,
    pub kind: String,
    pub label: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentDetail {
    pub info: SubagentInfo,
    pub events: Vec<SubagentTraceEvent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<ChatMessage>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub live_reasoning: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub live_content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SubagentSummaryCounts {
    pub total: usize,
    pub running: usize,
    pub paused: usize,
    pub done: usize,
    pub error: usize,
    pub max_concurrent: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SubagentLiveEvent {
    Status {
        info: SubagentInfo,
    },
    Trace {
        trace: SubagentTraceEvent,
        info: SubagentInfo,
    },
    Delta {
        id: String,
        kind: String, // "content" | "reasoning"
        text: String,
    },
    Done {
        info: SubagentInfo,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentControl {
    Run,
    Pause,
    StopGracefully,
}

#[derive(Debug, Clone)]
pub struct SubagentSteeringMsg {
    pub sender: String,
    pub text: String,
    pub interrupt: bool,
}

#[derive(Debug, Clone)]
pub struct SubagentSpawnRequest {
    pub parent_session_id: String,
    pub role: String,
    pub persona: String,
    pub prompt: String,
    pub context: Option<String>,
    pub read_only: Option<bool>,
    pub max_steps: usize,
    pub execution_timeout_secs: u64,
    pub model: Option<String>,
    pub thinking_level: Option<ThinkingLevel>,
    pub allowed_tools: Option<Vec<String>>,
    pub cwd: Option<String>,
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
/// - Always strips parent-only / unsupported tools (`subagent`, `ask_user`, `self_rebuild`,
///   `bg_task`, `job`, `memory_update`, `hindsight_retain`, `plan_set`, `plan_step`,
///   `goal_update`, `session_stats`, `file_attach`).
/// - When `read_only == true`, only keeps read-only inspection/search/recall/skill tools.
pub fn filter_tools_for_subagent(tools: &[Value], read_only: bool) -> Vec<Value> {
    filter_tools_for_subagent_with_allowlist(tools, read_only, None)
}

pub fn filter_tools_for_subagent_with_allowlist(
    tools: &[Value],
    read_only: bool,
    allowed_tools: Option<&[String]>,
) -> Vec<Value> {
    let allow_set: Option<std::collections::HashSet<String>> = allowed_tools
        .filter(|list| !list.is_empty())
        .map(|list| list.iter().map(|s| s.trim().to_ascii_lowercase()).collect());

    tools
        .iter()
        .filter(|spec| {
            let name = spec
                .pointer("/function/name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let supported = if read_only {
                matches!(
                    name,
                    "read_file"
                        | "search_files"
                        | "list_dir"
                        | "web_search"
                        | "web_fetch"
                        | "hindsight_recall"
                        | "hindsight_reflect"
                        | "load_skill"
                )
            } else {
                matches!(
                    name,
                    "read_file"
                        | "search_files"
                        | "list_dir"
                        | "write_file"
                        | "edit_file"
                        | "apply_verified_diff"
                        | "terminal"
                        | "web_search"
                        | "web_fetch"
                        | "hindsight_recall"
                        | "hindsight_reflect"
                        | "load_skill"
                        | "mcp_plugin"
                ) || name.starts_with("mcp__")
            };
            if !supported {
                return false;
            }
            if let Some(ref set) = allow_set {
                set.contains(&name.to_ascii_lowercase())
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
    let clean_role = if role.trim().is_empty() {
        "specialist"
    } else {
        role.trim()
    };
    format!(
        "You are a focused {clean_role} subagent delegated a single subtask on Basalt TIR v4. \
         Inspect primary sources directly, stay within scope, and return a concise, concrete report with exact file paths and evidence."
    )
}

pub(crate) struct SubagentWorkerCtx {
    pub(crate) basalt: BasaltClient,
    pub(crate) effects: Arc<EffectEngine>,
    pub(crate) plugins: Arc<Mutex<PluginRegistry>>,
    pub(crate) hindsight: HindsightClient,
    pub(crate) redactor: Arc<std::sync::RwLock<SecretRedactor>>,
    pub(crate) config: ModestyConfig,
    pub(crate) data_dir: PathBuf,
    pub(crate) active_model: String,
    pub(crate) active_thinking: ThinkingLevel,
    pub(crate) active_scope: Option<ScopeDefinition>,
    pub(crate) parent_session_id: String,
    pub(crate) force_auto: bool,
    pub(crate) tools: Vec<Value>,
    pub(crate) allowed_tools: Option<Vec<String>>,
    pub(crate) checkpoints: Option<CheckpointManager>,
}

pub(crate) struct SubagentHandle {
    pub(crate) info: SubagentInfo,
    pub(crate) started: Instant,
    pub(crate) finished_seq: Option<u64>,
    pub(crate) notified: bool,
    pub(crate) watch_tx: watch::Sender<Option<SubagentInfo>>,
    pub(crate) watch_rx: watch::Receiver<Option<SubagentInfo>>,
    pub(crate) abort_handle: Option<tokio::task::AbortHandle>,
    pub(crate) steer_tx: Option<UnboundedSender<SubagentSteeringMsg>>,
    pub(crate) interrupt_tx: Option<watch::Sender<u64>>,
    pub(crate) control_tx: Option<watch::Sender<SubagentControl>>,
    pub(crate) live_tx: broadcast::Sender<SubagentLiveEvent>,
    pub(crate) events: VecDeque<SubagentTraceEvent>,
    pub(crate) event_seq: u64,
    pub(crate) messages: Vec<ChatMessage>,
    pub(crate) live_reasoning: String,
    pub(crate) live_content: String,
}

pub(crate) fn subagent_is_active_status(status: &str) -> bool {
    matches!(status, "running" | "paused")
}

pub(crate) struct SubagentSlotGuard {
    pub(crate) id: String,
    pub(crate) started: Instant,
    pub(crate) entries: Arc<std::sync::Mutex<HashMap<String, SubagentHandle>>>,
    pub(crate) seq: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) sessions: Option<Arc<SessionStore>>,
    pub(crate) parent_tx: Option<UnboundedSender<StreamEvent>>,
    pub(crate) completed: bool,
}

impl SubagentSlotGuard {
    pub(crate) fn finish(
        mut self,
        status: String,
        tir_hops: usize,
        tool_calls: usize,
        summary: String,
        messages: Vec<ChatMessage>,
    ) {
        self.completed = true;
        let elapsed_ms = self.started.elapsed().as_millis() as u64;
        let now = Utc::now().to_rfc3339();
        let seq_n = self.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (final_info, events_snap, msgs_snap, should_notify, watch_tx, live_tx) = {
            let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            let mut notify = false;
            let mut wtx = None;
            let mut ltx = None;
            let mut evs = Vec::new();
            let mut msnap = messages.clone();
            let info = if let Some(h) = g.get_mut(&self.id) {
                h.info.status = status.clone();
                h.info.elapsed_ms = elapsed_ms;
                h.info.tir_hops = tir_hops;
                h.info.tool_calls = tool_calls;
                h.info.summary = summary.clone();
                h.info.last_activity = match status.as_str() {
                    "done" => "completed".to_string(),
                    "stopped" => "stopped gracefully".to_string(),
                    "timeout" => "timed out".to_string(),
                    "killed" => "killed".to_string(),
                    other => other.to_string(),
                };
                h.info.updated_at = now.clone();
                h.finished_seq = Some(seq_n);
                h.abort_handle = None;
                h.steer_tx = None;
                h.interrupt_tx = None;
                h.control_tx = None;
                if !messages.is_empty() {
                    h.messages = messages;
                }
                msnap = h.messages.clone();
                SubagentManager::push_event_locked(
                    h,
                    if status == "error" || status == "failed" {
                        "error"
                    } else if status == "killed" {
                        "killed"
                    } else {
                        "done"
                    },
                    format!("Finished ({status})"),
                    summary.chars().take(240).collect(),
                    Some(status == "done" || status == "stopped"),
                    elapsed_ms,
                );
                evs = h.events.iter().cloned().collect();
                if !h.notified {
                    h.notified = true;
                    notify = true;
                }
                wtx = Some(h.watch_tx.clone());
                ltx = Some(h.live_tx.clone());
                h.info.clone()
            } else {
                SubagentInfo {
                    id: self.id.clone(),
                    parent_session_id: String::new(),
                    scope: None,
                    role: "specialist".to_string(),
                    persona: "specialist".to_string(),
                    model: String::new(),
                    thinking_level: String::new(),
                    read_only: true,
                    status: status.clone(),
                    step: 0,
                    max_steps: 0,
                    elapsed_ms,
                    tir_hops,
                    tool_calls,
                    last_activity: status.clone(),
                    prompt: String::new(),
                    prompt_preview: String::new(),
                    summary: summary.clone(),
                    steering_count: 0,
                    created_at: now.clone(),
                    updated_at: now,
                }
            };
            SubagentManager::evict_completed_locked(&mut g);
            (info, evs, msnap, notify, wtx, ltx)
        };

        if let Some(wtx) = watch_tx {
            let _ = wtx.send(Some(final_info.clone()));
        }
        if let Some(ltx) = live_tx {
            let _ = ltx.send(SubagentLiveEvent::Done {
                info: final_info.clone(),
            });
        }
        if should_notify {
            if let Some(ref tx) = self.parent_tx {
                let _ = tx.send(StreamEvent::SubagentDone {
                    id: final_info.id.clone(),
                    role: final_info.role.clone(),
                    status: final_info.status.clone(),
                    elapsed_ms: final_info.elapsed_ms,
                    tir_hops: final_info.tir_hops,
                    summary: final_info.summary.clone(),
                });
            }
        }
        if let Some(ref store) = self.sessions {
            let store = Arc::clone(store);
            let info_persist = final_info;
            tokio::spawn(async move {
                let _ = store
                    .save_subagent_run(&info_persist, &events_snap, &msgs_snap)
                    .await;
            });
        }
    }
}

impl Drop for SubagentSlotGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        let status = if std::thread::panicking() {
            "failed".to_string()
        } else {
            "cancelled".to_string()
        };
        let summary = if std::thread::panicking() {
            "Subagent task panicked and slot was automatically released.".to_string()
        } else {
            "Subagent task was cancelled/dropped and slot was automatically released.".to_string()
        };
        let elapsed_ms = self.started.elapsed().as_millis() as u64;
        let now = Utc::now().to_rfc3339();
        let seq_n = self.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (final_info, events_snap, msgs_snap, should_notify, watch_tx, live_tx) = {
            let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            let mut notify = false;
            let mut wtx = None;
            let mut ltx = None;
            let mut evs = Vec::new();
            let mut msnap = Vec::new();
            let info = if let Some(h) = g.get_mut(&self.id) {
                if subagent_is_active_status(&h.info.status) {
                    h.info.status = status.clone();
                    h.info.elapsed_ms = elapsed_ms;
                    h.info.last_activity = status.clone();
                    h.info.updated_at = now.clone();
                    if h.info.summary.is_empty() {
                        h.info.summary = summary.clone();
                    }
                    h.finished_seq = Some(seq_n);
                    SubagentManager::push_event_locked(
                        h,
                        if status == "failed" {
                            "error"
                        } else {
                            "killed"
                        },
                        format!("Terminated ({status})"),
                        h.info.summary.chars().take(200).collect(),
                        Some(false),
                        elapsed_ms,
                    );
                }
                h.abort_handle = None;
                h.steer_tx = None;
                h.interrupt_tx = None;
                h.control_tx = None;
                evs = h.events.iter().cloned().collect();
                msnap = h.messages.clone();
                if !h.notified {
                    h.notified = true;
                    notify = true;
                }
                wtx = Some(h.watch_tx.clone());
                ltx = Some(h.live_tx.clone());
                h.info.clone()
            } else {
                SubagentInfo {
                    id: self.id.clone(),
                    parent_session_id: String::new(),
                    scope: None,
                    role: "specialist".to_string(),
                    persona: "specialist".to_string(),
                    model: String::new(),
                    thinking_level: String::new(),
                    read_only: true,
                    status: status.clone(),
                    step: 0,
                    max_steps: 0,
                    elapsed_ms,
                    tir_hops: 0,
                    tool_calls: 0,
                    last_activity: status.clone(),
                    prompt: String::new(),
                    prompt_preview: String::new(),
                    summary: summary.clone(),
                    steering_count: 0,
                    created_at: now.clone(),
                    updated_at: now,
                }
            };
            SubagentManager::evict_completed_locked(&mut g);
            (info, evs, msnap, notify, wtx, ltx)
        };
        if let Some(wtx) = watch_tx {
            let _ = wtx.send(Some(final_info.clone()));
        }
        if let Some(ltx) = live_tx {
            let _ = ltx.send(SubagentLiveEvent::Done {
                info: final_info.clone(),
            });
        }
        if should_notify {
            if let Some(ref tx) = self.parent_tx {
                let _ = tx.send(StreamEvent::SubagentDone {
                    id: final_info.id.clone(),
                    role: final_info.role.clone(),
                    status: final_info.status.clone(),
                    elapsed_ms: final_info.elapsed_ms,
                    tir_hops: final_info.tir_hops,
                    summary: final_info.summary.clone(),
                });
            }
        }
        if let Some(ref store) = self.sessions {
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                let store = Arc::clone(store);
                rt.spawn(async move {
                    let _ = store
                        .save_subagent_run(&final_info, &events_snap, &msgs_snap)
                        .await;
                });
            }
        }
    }
}

pub struct SubagentManager {
    pub max_concurrent: usize,
    pub max_depth: u8,
    entries: Arc<std::sync::Mutex<HashMap<String, SubagentHandle>>>,
    seq: Arc<std::sync::atomic::AtomicU64>,
    sessions: Option<Arc<SessionStore>>,
}

impl Drop for SubagentManager {
    fn drop(&mut self) {
        if let Ok(mut g) = self.entries.lock() {
            for h in g.values_mut() {
                if let Some(abort) = h.abort_handle.take() {
                    abort.abort();
                }
            }
        }
    }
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
            entries: Arc::new(std::sync::Mutex::new(HashMap::new())),
            seq: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            sessions: None,
        }
    }

    pub fn with_sessions(
        max_concurrent: usize,
        max_depth: u8,
        sessions: Arc<SessionStore>,
    ) -> Self {
        Self {
            max_concurrent: max_concurrent.max(1),
            max_depth,
            entries: Arc::new(std::sync::Mutex::new(HashMap::new())),
            seq: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            sessions: Some(sessions),
        }
    }

    pub(crate) fn push_event_locked(
        h: &mut SubagentHandle,
        kind: &str,
        label: String,
        detail: String,
        ok: Option<bool>,
        elapsed_ms: u64,
    ) -> SubagentTraceEvent {
        h.event_seq += 1;
        let ev = SubagentTraceEvent {
            seq: h.event_seq,
            ts: Utc::now().to_rfc3339(),
            kind: kind.to_string(),
            label,
            detail,
            ok,
            elapsed_ms,
        };
        if h.events.len() >= SUBAGENT_MAX_EVENTS {
            h.events.pop_front();
        }
        h.events.push_back(ev.clone());
        ev
    }

    pub(crate) fn evict_completed_locked(map: &mut HashMap<String, SubagentHandle>) {
        let mut completed: Vec<(u64, String)> = map
            .iter()
            .filter_map(|(id, h)| {
                if !subagent_is_active_status(&h.info.status) {
                    Some((h.finished_seq.unwrap_or(0), id.clone()))
                } else {
                    None
                }
            })
            .collect();
        if completed.len() <= MAX_COMPLETED_RECORDS {
            return;
        }
        completed.sort_by_key(|(seq, _)| *seq);
        let to_remove = completed.len() - MAX_COMPLETED_RECORDS;
        for (_, id) in completed.into_iter().take(to_remove) {
            map.remove(&id);
        }
    }

    pub async fn active_count(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|h| subagent_is_active_status(&h.info.status))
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

    /// Record a live progress update for an active subagent, broadcast to live
    /// subscribers, and emit `StreamEvent::SubagentProgress` to the parent stream.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_progress(
        entries: &Arc<std::sync::Mutex<HashMap<String, SubagentHandle>>>,
        parent_tx: Option<&UnboundedSender<StreamEvent>>,
        id: &str,
        kind: &str,
        label: String,
        detail: String,
        ok: Option<bool>,
        step: Option<usize>,
        tir_hops: Option<usize>,
        tool_calls: Option<usize>,
        status_override: Option<&str>,
    ) {
        let (info_opt, trace_opt, live_tx_opt) = {
            let mut g = entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(h) = g.get_mut(id) {
                let elapsed_ms = h.started.elapsed().as_millis() as u64;
                h.info.elapsed_ms = elapsed_ms;
                h.info.updated_at = Utc::now().to_rfc3339();
                if let Some(st) = step {
                    h.info.step = st;
                }
                if let Some(hops) = tir_hops {
                    h.info.tir_hops = hops;
                }
                if let Some(tc) = tool_calls {
                    h.info.tool_calls = tc;
                }
                if let Some(s) = status_override {
                    h.info.status = s.to_string();
                }
                if kind == "step" {
                    h.live_reasoning.clear();
                    h.live_content.clear();
                }
                h.info.last_activity = label.chars().take(140).collect();
                let ev = Self::push_event_locked(h, kind, label, detail, ok, elapsed_ms);
                (Some(h.info.clone()), Some(ev), Some(h.live_tx.clone()))
            } else {
                (None, None, None)
            }
        };

        if let (Some(info), Some(trace), Some(live_tx)) = (info_opt, trace_opt, live_tx_opt) {
            let _ = live_tx.send(SubagentLiveEvent::Trace {
                trace,
                info: info.clone(),
            });
            if let Some(tx) = parent_tx {
                let _ = tx.send(StreamEvent::SubagentProgress {
                    id: info.id,
                    role: info.role,
                    status: info.status,
                    step: info.step,
                    max_steps: info.max_steps,
                    tir_hops: info.tir_hops,
                    tool_calls: info.tool_calls,
                    elapsed_ms: info.elapsed_ms,
                    activity: info.last_activity,
                    kind: Some(kind.to_string()),
                });
            }
        }
    }

    pub(crate) fn emit_delta(
        entries: &Arc<std::sync::Mutex<HashMap<String, SubagentHandle>>>,
        id: &str,
        kind: &str,
        text: String,
    ) {
        if text.is_empty() {
            return;
        }
        const MAX_LIVE_BUF: usize = 8192;
        let live_tx = {
            let mut g = entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(h) = g.get_mut(id) {
                let target = if kind == "reasoning" {
                    &mut h.live_reasoning
                } else {
                    &mut h.live_content
                };
                target.push_str(&text);
                if target.len() > MAX_LIVE_BUF {
                    let drop_n = target.len() - MAX_LIVE_BUF;
                    let start = target.ceil_char_boundary(drop_n);
                    target.drain(..start);
                }
                h.info.elapsed_ms = h.started.elapsed().as_millis() as u64;
                Some(h.live_tx.clone())
            } else {
                None
            }
        };
        if let Some(tx) = live_tx {
            let _ = tx.send(SubagentLiveEvent::Delta {
                id: id.to_string(),
                kind: kind.to_string(),
                text,
            });
        }
    }

    pub(crate) fn sync_messages(
        entries: &Arc<std::sync::Mutex<HashMap<String, SubagentHandle>>>,
        sessions: &Option<Arc<SessionStore>>,
        id: &str,
        messages: &[ChatMessage],
        summary_preview: Option<&str>,
    ) {
        let snapshot = {
            let mut g = entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(h) = g.get_mut(id) {
                h.messages = messages.to_vec();
                if let Some(sp) = summary_preview {
                    if !sp.trim().is_empty() {
                        h.info.summary = sp.to_string();
                    }
                }
                h.info.elapsed_ms = h.started.elapsed().as_millis() as u64;
                h.info.updated_at = Utc::now().to_rfc3339();
                Some((
                    h.info.clone(),
                    h.events.iter().cloned().collect::<Vec<_>>(),
                    h.messages.clone(),
                ))
            } else {
                None
            }
        };
        if let (Some(store), Some((info, evs, msgs))) = (sessions.as_ref(), snapshot) {
            let store = Arc::clone(store);
            tokio::spawn(async move {
                let _ = store.save_subagent_run(&info, &evs, &msgs).await;
            });
        }
    }

    /// Atomically reserve a concurrency slot under the lock, spawn `work`, and release
    /// via `SubagentSlotGuard` on normal completion, error, cancellation, or panic.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_future<F>(
        &self,
        current_depth: u8,
        role: String,
        persona: String,
        prompt_preview: String,
        read_only: bool,
        parent_tx: UnboundedSender<StreamEvent>,
        work: F,
    ) -> Result<(SubagentInfo, watch::Receiver<Option<SubagentInfo>>)>
    where
        F: FnOnce(
                String,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = (String, usize, String)> + Send>,
            > + Send
            + 'static,
    {
        self.spawn_future_scoped(
            current_depth,
            String::new(),
            None,
            role,
            persona,
            String::new(),
            String::new(),
            prompt_preview.clone(),
            prompt_preview,
            read_only,
            8,
            Some(parent_tx),
            move |id, _steer_rx, _int_rx, _ctrl_rx| {
                Box::pin(async move {
                    let (st, hops, sum) = work(id).await;
                    (st, hops, 0, sum, Vec::new())
                })
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_future_scoped<F>(
        &self,
        current_depth: u8,
        parent_session_id: String,
        scope: Option<String>,
        role: String,
        persona: String,
        model: String,
        thinking_level: String,
        prompt: String,
        prompt_preview: String,
        read_only: bool,
        max_steps: usize,
        parent_tx: Option<UnboundedSender<StreamEvent>>,
        work: F,
    ) -> Result<(SubagentInfo, watch::Receiver<Option<SubagentInfo>>)>
    where
        F: FnOnce(
                String,
                tokio::sync::mpsc::UnboundedReceiver<SubagentSteeringMsg>,
                watch::Receiver<u64>,
                watch::Receiver<SubagentControl>,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<
                            Output = (String, usize, usize, String, Vec<ChatMessage>),
                        > + Send,
                >,
            > + Send
            + 'static,
    {
        self.validate_depth(current_depth)?;

        let id = format!("sub-{}", &Uuid::new_v4().to_string()[..8]);
        let now = Utc::now().to_rfc3339();
        let initial_info = SubagentInfo {
            id: id.clone(),
            parent_session_id,
            scope,
            role: role.clone(),
            persona: persona.clone(),
            model,
            thinking_level,
            read_only,
            status: "running".to_string(),
            step: 0,
            max_steps,
            elapsed_ms: 0,
            tir_hops: 0,
            tool_calls: 0,
            last_activity: "starting…".to_string(),
            prompt,
            prompt_preview: prompt_preview.clone(),
            summary: String::new(),
            steering_count: 0,
            created_at: now.clone(),
            updated_at: now,
        };

        let (watch_tx, watch_rx) = watch::channel::<Option<SubagentInfo>>(None);
        let (steer_tx, steer_rx) = tokio::sync::mpsc::unbounded_channel::<SubagentSteeringMsg>();
        let (interrupt_tx, interrupt_rx) = watch::channel::<u64>(0);
        let (control_tx, control_rx) = watch::channel::<SubagentControl>(SubagentControl::Run);
        let (live_tx, _) = broadcast::channel::<SubagentLiveEvent>(128);
        let started = Instant::now();

        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let running = guard
            .values()
            .filter(|h| subagent_is_active_status(&h.info.status))
            .count();
        if running >= self.max_concurrent {
            anyhow::bail!(
                "subagent concurrency limit ({}) reached; wait for or kill an active subagent first",
                self.max_concurrent
            );
        }

        let start_event_tx = parent_tx.clone();
        let slot_guard = SubagentSlotGuard {
            id: id.clone(),
            started,
            entries: Arc::clone(&self.entries),
            seq: Arc::clone(&self.seq),
            sessions: self.sessions.clone(),
            parent_tx,
            completed: false,
        };
        let id_task = id.clone();
        let join = tokio::spawn(async move {
            let slot_guard = slot_guard;
            let (status, tir_hops, tool_calls, summary, messages) =
                work(id_task, steer_rx, interrupt_rx, control_rx).await;
            slot_guard.finish(status, tir_hops, tool_calls, summary, messages);
        });

        let mut handle = SubagentHandle {
            info: initial_info.clone(),
            started,
            finished_seq: None,
            notified: false,
            watch_tx,
            watch_rx: watch_rx.clone(),
            abort_handle: Some(join.abort_handle()),
            steer_tx: Some(steer_tx),
            interrupt_tx: Some(interrupt_tx),
            control_tx: Some(control_tx),
            live_tx,
            events: VecDeque::new(),
            event_seq: 0,
            messages: Vec::new(),
            live_reasoning: String::new(),
            live_content: String::new(),
        };
        Self::push_event_locked(
            &mut handle,
            "start",
            format!("Spawned {} ({})", role, persona),
            prompt_preview.clone(),
            Some(true),
            0,
        );
        let init_events: Vec<SubagentTraceEvent> = handle.events.iter().cloned().collect();
        guard.insert(id.clone(), handle);
        Self::evict_completed_locked(&mut guard);
        drop(guard);

        // Emit SubagentStart AFTER handle is inserted so immediate clicks on the UI
        // never race with GET /api/subagents/:id/stream.
        if let Some(ref tx) = start_event_tx {
            let _ = tx.send(StreamEvent::SubagentStart {
                id,
                role,
                persona,
                prompt_preview,
            });
        }

        if let Some(ref store) = self.sessions {
            let store = Arc::clone(store);
            let info_persist = initial_info.clone();
            tokio::spawn(async move {
                let _ = store
                    .save_subagent_run(&info_persist, &init_events, &[])
                    .await;
            });
        }

        Ok((initial_info, watch_rx))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn spawn(
        &self,
        current_depth: u8,
        role: String,
        persona: String,
        prompt: String,
        read_only: bool,
        max_steps: usize,
        execution_timeout_secs: u64,
        ctx: SubagentWorkerCtx,
        parent_tx: Option<UnboundedSender<StreamEvent>>,
    ) -> Result<(SubagentInfo, watch::Receiver<Option<SubagentInfo>>)> {
        let scrubbed_prompt = scrub_with_rwlock(&ctx.redactor, &prompt);
        let prompt_preview: String = scrubbed_prompt.chars().take(160).collect();
        let role_task = role.clone();
        let persona_task = persona.clone();
        let parent_session_id = ctx.parent_session_id.clone();
        let scope = ctx.active_scope.as_ref().map(|s| s.name.clone());
        let model = ctx.active_model.clone();
        let thinking_level = ctx.active_thinking.as_str().to_string();
        let entries = Arc::clone(&self.entries);
        let sessions = self.sessions.clone();
        let parent_tx_worker = parent_tx.clone();
        let max_steps_clamped = max_steps.clamp(1, 40);
        let exec_timeout = execution_timeout_secs.clamp(15, 1800);

        self.spawn_future_scoped(
            current_depth,
            parent_session_id,
            scope,
            role,
            persona,
            model,
            thinking_level,
            scrubbed_prompt,
            prompt_preview,
            read_only,
            max_steps_clamped,
            parent_tx,
            move |id_task, steer_rx, interrupt_rx, control_rx| {
                Box::pin(async move {
                    run_subagent_worker(
                        &id_task,
                        &role_task,
                        &persona_task,
                        &prompt,
                        None,
                        read_only,
                        max_steps_clamped,
                        0,
                        0,
                        0,
                        exec_timeout,
                        ctx,
                        entries,
                        sessions,
                        parent_tx_worker,
                        steer_rx,
                        interrupt_rx,
                        control_rx,
                    )
                    .await
                })
            },
        )
    }

    /// Steer a running/paused subagent OR resume a completed subagent with a follow-up message.
    /// Returns `(resumed, updated_info, optional_watch_rx)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn steer_or_resume(
        &self,
        id: &str,
        session_filter: Option<&str>,
        sender: &str,
        message: &str,
        interrupt: bool,
        extra_steps: Option<usize>,
        resume_ctx: Option<SubagentWorkerCtx>,
        parent_tx: Option<UnboundedSender<StreamEvent>>,
    ) -> Result<(
        bool,
        SubagentInfo,
        Option<watch::Receiver<Option<SubagentInfo>>>,
    )> {
        let msg_clean = message.trim();
        if msg_clean.is_empty() {
            anyhow::bail!("steering message must not be empty");
        }

        // First check live in-memory map for an active subagent.
        enum Action {
            SteeredActive(SubagentInfo, watch::Receiver<Option<SubagentInfo>>),
            ResumeFrom(SubagentInfo, Vec<ChatMessage>),
        }

        let mem_action: Option<Action> = {
            let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(h) = g.get_mut(id) {
                if let Some(sf) = session_filter {
                    if !h.info.parent_session_id.is_empty() && h.info.parent_session_id != sf {
                        anyhow::bail!("subagent not found in this session: {id}");
                    }
                }
                if subagent_is_active_status(&h.info.status) {
                    if let Some(ref stx) = h.steer_tx {
                        let _ = stx.send(SubagentSteeringMsg {
                            sender: sender.to_string(),
                            text: msg_clean.to_string(),
                            interrupt,
                        });
                        if interrupt {
                            if let Some(ref itx) = h.interrupt_tx {
                                let next = *itx.borrow() + 1;
                                let _ = itx.send(next);
                            }
                        }
                        // Auto-resume if paused when steered
                        if h.info.status == "paused" {
                            if let Some(ref ctrl) = h.control_tx {
                                let _ = ctrl.send(SubagentControl::Run);
                            }
                            h.info.status = "running".to_string();
                        }
                        h.info.steering_count += 1;
                        let elapsed_ms = h.started.elapsed().as_millis() as u64;
                        h.info.elapsed_ms = elapsed_ms;
                        h.info.updated_at = Utc::now().to_rfc3339();
                        let preview: String = msg_clean.chars().take(120).collect();
                        h.info.last_activity = format!("steered ({sender}): {preview}");
                        let ev = Self::push_event_locked(
                            h,
                            "steer",
                            format!(
                                "Steered by {sender}{}",
                                if interrupt { " [interrupt]" } else { "" }
                            ),
                            msg_clean.to_string(),
                            Some(true),
                            elapsed_ms,
                        );
                        let _ = h.live_tx.send(SubagentLiveEvent::Trace {
                            trace: ev,
                            info: h.info.clone(),
                        });
                        if let Some(ref tx) = parent_tx {
                            let _ = tx.send(StreamEvent::SubagentProgress {
                                id: h.info.id.clone(),
                                role: h.info.role.clone(),
                                status: h.info.status.clone(),
                                step: h.info.step,
                                max_steps: h.info.max_steps,
                                tir_hops: h.info.tir_hops,
                                tool_calls: h.info.tool_calls,
                                elapsed_ms,
                                activity: h.info.last_activity.clone(),
                                kind: Some("steer".to_string()),
                            });
                        }
                        Some(Action::SteeredActive(h.info.clone(), h.watch_rx.clone()))
                    } else {
                        Some(Action::ResumeFrom(h.info.clone(), h.messages.clone()))
                    }
                } else {
                    Some(Action::ResumeFrom(h.info.clone(), h.messages.clone()))
                }
            } else {
                None
            }
        };

        let action = match mem_action {
            Some(a) => a,
            None => {
                if let Some(ref store) = self.sessions {
                    if let Ok(Some(persisted)) = store.load_subagent_run(id).await {
                        if let Some(sf) = session_filter {
                            if !persisted.info.parent_session_id.is_empty()
                                && persisted.info.parent_session_id != sf
                            {
                                anyhow::bail!("subagent not found in this session: {id}");
                            }
                        }
                        Action::ResumeFrom(persisted.info, persisted.messages)
                    } else {
                        anyhow::bail!("subagent not found: {id}");
                    }
                } else {
                    anyhow::bail!("subagent not found: {id}");
                }
            }
        };

        match action {
            Action::SteeredActive(info, wrx) => Ok((false, info, Some(wrx))),
            Action::ResumeFrom(prev_info, prev_messages) => {
                let ctx = resume_ctx.ok_or_else(|| {
                    anyhow::anyhow!(
                        "subagent {id} has finished ({}) and no runtime context was provided to resume it",
                        prev_info.status
                    )
                })?;
                let scrubbed_msg = scrub_with_rwlock(&ctx.redactor, msg_clean);
                let add_steps = extra_steps.unwrap_or(6).clamp(1, 20);
                let (watch_tx, watch_rx) = watch::channel::<Option<SubagentInfo>>(None);
                let (steer_tx, steer_rx) =
                    tokio::sync::mpsc::unbounded_channel::<SubagentSteeringMsg>();
                let (interrupt_tx, interrupt_rx) = watch::channel::<u64>(0);
                let (control_tx, control_rx) =
                    watch::channel::<SubagentControl>(SubagentControl::Run);
                let started = Instant::now();
                let now = Utc::now().to_rfc3339();

                let resume_tuple = {
                    let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                    // Guard against TOCTOU double-resume if another caller resumed this subagent
                    // while we were loading persisted state from SQLite.
                    if let Some(existing) = g.get(id) {
                        if subagent_is_active_status(&existing.info.status) {
                            anyhow::bail!(
                                "subagent {id} is already active ({})",
                                existing.info.status
                            );
                        }
                    }
                    let running = g
                        .values()
                        .filter(|h| subagent_is_active_status(&h.info.status))
                        .count();
                    if running >= self.max_concurrent {
                        anyhow::bail!(
                            "subagent concurrency limit ({}) reached; wait for or kill an active subagent first",
                            self.max_concurrent
                        );
                    }
                    let h = g.entry(id.to_string()).or_insert_with(|| {
                        let (ltx, _) = broadcast::channel(128);
                        SubagentHandle {
                            info: prev_info.clone(),
                            started,
                            finished_seq: None,
                            notified: false,
                            watch_tx: watch_tx.clone(),
                            watch_rx: watch_rx.clone(),
                            abort_handle: None,
                            steer_tx: None,
                            interrupt_tx: None,
                            control_tx: None,
                            live_tx: ltx,
                            events: VecDeque::new(),
                            event_seq: 0,
                            messages: prev_messages.clone(),
                            live_reasoning: String::new(),
                            live_content: String::new(),
                        }
                    });
                    h.started = started;
                    h.finished_seq = None;
                    h.notified = false;
                    h.live_reasoning.clear();
                    h.live_content.clear();
                    h.watch_tx = watch_tx;
                    h.watch_rx = watch_rx.clone();
                    h.steer_tx = Some(steer_tx);
                    h.interrupt_tx = Some(interrupt_tx);
                    h.control_tx = Some(control_tx);
                    h.info.status = "running".to_string();
                    let prior_steps = h.info.step;
                    let prior_tir_hops = h.info.tir_hops;
                    let prior_tool_calls = h.info.tool_calls;
                    let new_max_steps = prior_steps.saturating_add(add_steps);
                    h.info.max_steps = new_max_steps;
                    h.info.steering_count += 1;
                    h.info.updated_at = now;
                    let preview: String = scrubbed_msg.chars().take(120).collect();
                    h.info.last_activity = format!("resumed ({sender}): {preview}");
                    let ev = Self::push_event_locked(
                        h,
                        "steer",
                        format!("Resumed with follow-up from {sender}"),
                        scrubbed_msg.clone(),
                        Some(true),
                        0,
                    );
                    let _ = h.live_tx.send(SubagentLiveEvent::Trace {
                        trace: ev,
                        info: h.info.clone(),
                    });
                    (
                        h.info.clone(),
                        h.live_tx.clone(),
                        prior_steps,
                        prior_tir_hops,
                        prior_tool_calls,
                    )
                };

                let (
                    updated_info,
                    live_tx_for_event,
                    prior_steps,
                    prior_tir_hops,
                    prior_tool_calls,
                ) = resume_tuple;

                let _ = live_tx_for_event.send(SubagentLiveEvent::Status {
                    info: updated_info.clone(),
                });
                if let Some(ref tx) = parent_tx {
                    let _ = tx.send(StreamEvent::SubagentProgress {
                        id: updated_info.id.clone(),
                        role: updated_info.role.clone(),
                        status: "running".to_string(),
                        step: prior_steps,
                        max_steps: updated_info.max_steps,
                        tir_hops: prior_tir_hops,
                        tool_calls: prior_tool_calls,
                        elapsed_ms: 0,
                        activity: updated_info.last_activity.clone(),
                        kind: Some("resume".to_string()),
                    });
                }

                // Prepare preserved transcript with follow-up directive appended.
                // Sanitize first so an interrupted mid-tool subagent never resumes with
                // dangling assistant.tool_calls (which causes HTTP 400).
                let mut seed_msgs = prev_messages;
                if !seed_msgs.is_empty() {
                    sanitize_tool_call_history(&mut seed_msgs);
                    seed_msgs.push(ChatMessage {
                        role: "user".to_string(),
                        content: format!("[Follow-up from {sender}]: {scrubbed_msg}"),
                        reasoning_content: None,
                        tool_call_id: None,
                        name: None,
                        tool_calls: None,
                        images: None,
                        tir_hops: None,
                    });
                }

                let slot_guard = SubagentSlotGuard {
                    id: id.to_string(),
                    started,
                    entries: Arc::clone(&self.entries),
                    seq: Arc::clone(&self.seq),
                    sessions: self.sessions.clone(),
                    parent_tx: parent_tx.clone(),
                    completed: false,
                };
                let id_task = id.to_string();
                let role_task = updated_info.role.clone();
                let persona_task = updated_info.persona.clone();
                let prompt_task = if seed_msgs.is_empty() {
                    format!(
                        "{}\n\n[Previous summary]:\n{}\n\n[Follow-up from {}]: {}",
                        updated_info.prompt, updated_info.summary, sender, scrubbed_msg
                    )
                } else {
                    updated_info.prompt.clone()
                };
                let read_only = updated_info.read_only;
                let entries = Arc::clone(&self.entries);
                let sessions = self.sessions.clone();

                let join = tokio::spawn(async move {
                    let slot_guard = slot_guard;
                    let (status, tir_hops, tool_calls, summary, messages) = run_subagent_worker(
                        &id_task,
                        &role_task,
                        &persona_task,
                        &prompt_task,
                        if seed_msgs.is_empty() {
                            None
                        } else {
                            Some(seed_msgs)
                        },
                        read_only,
                        add_steps,
                        prior_steps,
                        prior_tir_hops,
                        prior_tool_calls,
                        SUBAGENT_DEFAULT_EXEC_TIMEOUT_SECS,
                        ctx,
                        entries,
                        sessions,
                        parent_tx,
                        steer_rx,
                        interrupt_rx,
                        control_rx,
                    )
                    .await;
                    slot_guard.finish(status, tir_hops, tool_calls, summary, messages);
                });

                {
                    let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(h) = g.get_mut(id) {
                        h.abort_handle = Some(join.abort_handle());
                    }
                }

                Ok((true, updated_info, Some(watch_rx)))
            }
        }
    }

    /// Control a running or paused subagent: `"pause"`, `"resume"`, `"stop"` (graceful), `"kill"` (abort).
    pub async fn control(
        &self,
        id: &str,
        session_filter: Option<&str>,
        action: &str,
        parent_tx: Option<&UnboundedSender<StreamEvent>>,
    ) -> Result<SubagentInfo> {
        match action.trim().to_ascii_lowercase().as_str() {
            "kill" => self.kill_scoped(id, session_filter, parent_tx).await,
            "pause" => {
                let (info, live_tx) = {
                    let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                    let h = g
                        .get_mut(id)
                        .ok_or_else(|| anyhow::anyhow!("subagent not found: {id}"))?;
                    if let Some(sf) = session_filter {
                        if !h.info.parent_session_id.is_empty() && h.info.parent_session_id != sf {
                            anyhow::bail!("subagent not found in this session: {id}");
                        }
                    }
                    if !subagent_is_active_status(&h.info.status) {
                        anyhow::bail!("subagent {id} is not active (status={})", h.info.status);
                    }
                    if let Some(ref ctrl) = h.control_tx {
                        let _ = ctrl.send(SubagentControl::Pause);
                    }
                    h.info.status = "paused".to_string();
                    let elapsed_ms = h.started.elapsed().as_millis() as u64;
                    h.info.elapsed_ms = elapsed_ms;
                    h.info.last_activity = "paused — waiting to resume or steer".to_string();
                    h.info.updated_at = Utc::now().to_rfc3339();
                    let ev = Self::push_event_locked(
                        h,
                        "pause",
                        "Paused".to_string(),
                        "Execution paused between steps".to_string(),
                        Some(true),
                        elapsed_ms,
                    );
                    let _ = h.live_tx.send(SubagentLiveEvent::Trace {
                        trace: ev,
                        info: h.info.clone(),
                    });
                    (h.info.clone(), h.live_tx.clone())
                };
                let _ = live_tx.send(SubagentLiveEvent::Status { info: info.clone() });
                if let Some(tx) = parent_tx {
                    let _ = tx.send(StreamEvent::SubagentProgress {
                        id: info.id.clone(),
                        role: info.role.clone(),
                        status: "paused".to_string(),
                        step: info.step,
                        max_steps: info.max_steps,
                        tir_hops: info.tir_hops,
                        tool_calls: info.tool_calls,
                        elapsed_ms: info.elapsed_ms,
                        activity: info.last_activity.clone(),
                        kind: Some("pause".to_string()),
                    });
                }
                Ok(info)
            }
            "resume" | "run" => {
                let (info, live_tx) = {
                    let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                    let h = g
                        .get_mut(id)
                        .ok_or_else(|| anyhow::anyhow!("subagent not found: {id}"))?;
                    if let Some(sf) = session_filter {
                        if !h.info.parent_session_id.is_empty() && h.info.parent_session_id != sf {
                            anyhow::bail!("subagent not found in this session: {id}");
                        }
                    }
                    if !subagent_is_active_status(&h.info.status) {
                        anyhow::bail!(
                            "subagent {id} is not paused (status={}); use steer/message to continue a finished subagent",
                            h.info.status
                        );
                    }
                    if let Some(ref ctrl) = h.control_tx {
                        let _ = ctrl.send(SubagentControl::Run);
                    }
                    h.info.status = "running".to_string();
                    let elapsed_ms = h.started.elapsed().as_millis() as u64;
                    h.info.elapsed_ms = elapsed_ms;
                    h.info.last_activity = "resumed".to_string();
                    h.info.updated_at = Utc::now().to_rfc3339();
                    let ev = Self::push_event_locked(
                        h,
                        "resume",
                        "Resumed".to_string(),
                        "Execution resumed".to_string(),
                        Some(true),
                        elapsed_ms,
                    );
                    let _ = h.live_tx.send(SubagentLiveEvent::Trace {
                        trace: ev,
                        info: h.info.clone(),
                    });
                    (h.info.clone(), h.live_tx.clone())
                };
                let _ = live_tx.send(SubagentLiveEvent::Status { info: info.clone() });
                if let Some(tx) = parent_tx {
                    let _ = tx.send(StreamEvent::SubagentProgress {
                        id: info.id.clone(),
                        role: info.role.clone(),
                        status: "running".to_string(),
                        step: info.step,
                        max_steps: info.max_steps,
                        tir_hops: info.tir_hops,
                        tool_calls: info.tool_calls,
                        elapsed_ms: info.elapsed_ms,
                        activity: info.last_activity.clone(),
                        kind: Some("resume".to_string()),
                    });
                }
                Ok(info)
            }
            "stop" => {
                let (info, live_tx) = {
                    let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                    let h = g
                        .get_mut(id)
                        .ok_or_else(|| anyhow::anyhow!("subagent not found: {id}"))?;
                    if let Some(sf) = session_filter {
                        if !h.info.parent_session_id.is_empty() && h.info.parent_session_id != sf {
                            anyhow::bail!("subagent not found in this session: {id}");
                        }
                    }
                    if !subagent_is_active_status(&h.info.status) {
                        return Ok(h.info.clone());
                    }
                    if let Some(ref ctrl) = h.control_tx {
                        let _ = ctrl.send(SubagentControl::StopGracefully);
                    }
                    let elapsed_ms = h.started.elapsed().as_millis() as u64;
                    h.info.elapsed_ms = elapsed_ms;
                    h.info.last_activity = "stopping gracefully…".to_string();
                    h.info.updated_at = Utc::now().to_rfc3339();
                    let ev = Self::push_event_locked(
                        h,
                        "stop",
                        "Graceful stop requested".to_string(),
                        "Wrapping up current findings".to_string(),
                        Some(true),
                        elapsed_ms,
                    );
                    let _ = h.live_tx.send(SubagentLiveEvent::Trace {
                        trace: ev,
                        info: h.info.clone(),
                    });
                    (h.info.clone(), h.live_tx.clone())
                };
                let _ = live_tx.send(SubagentLiveEvent::Status { info: info.clone() });
                Ok(info)
            }
            other => anyhow::bail!(
                "unknown subagent control action '{other}' (expected pause, resume, stop, kill)"
            ),
        }
    }

    pub async fn list(&self) -> Vec<SubagentInfo> {
        self.list_filtered(None).await
    }

    pub async fn list_filtered(&self, session_id: Option<&str>) -> Vec<SubagentInfo> {
        let mut by_id: HashMap<String, SubagentInfo> = HashMap::new();
        {
            let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            for h in g.values() {
                if let Some(sid) = session_id {
                    if !h.info.parent_session_id.is_empty() && h.info.parent_session_id != sid {
                        continue;
                    }
                    if h.info.parent_session_id.is_empty() && !sid.is_empty() {
                        continue;
                    }
                }
                let mut info = h.info.clone();
                if subagent_is_active_status(&info.status) {
                    info.elapsed_ms = h.started.elapsed().as_millis() as u64;
                }
                by_id.insert(info.id.clone(), info);
            }
        }
        if let Some(ref store) = self.sessions {
            if let Ok(persisted) = store.list_subagent_runs(session_id, 64).await {
                for info in persisted {
                    by_id.entry(info.id.clone()).or_insert(info);
                }
            }
        }
        let mut out: Vec<SubagentInfo> = by_id.into_values().collect();
        out.sort_by(|a, b| {
            let a_active = subagent_is_active_status(&a.status);
            let b_active = subagent_is_active_status(&b.status);
            b_active
                .cmp(&a_active)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        out
    }

    pub async fn summary_counts(&self, session_id: Option<&str>) -> SubagentSummaryCounts {
        let items = self.list_filtered(session_id).await;
        let mut counts = SubagentSummaryCounts {
            total: items.len(),
            max_concurrent: self.max_concurrent,
            ..Default::default()
        };
        for item in &items {
            match item.status.as_str() {
                "running" => counts.running += 1,
                "paused" => counts.paused += 1,
                "done" | "stopped" => counts.done += 1,
                _ => counts.error += 1,
            }
        }
        counts
    }

    pub async fn detail(
        &self,
        id: &str,
        session_filter: Option<&str>,
        events_limit: usize,
        include_messages: bool,
    ) -> Result<SubagentDetail> {
        let limit = events_limit.clamp(1, SUBAGENT_MAX_EVENTS);
        {
            let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(h) = g.get(id) {
                if let Some(sf) = session_filter {
                    if !h.info.parent_session_id.is_empty() && h.info.parent_session_id != sf {
                        anyhow::bail!("subagent not found in this session: {id}");
                    }
                }
                let mut info = h.info.clone();
                if subagent_is_active_status(&info.status) {
                    info.elapsed_ms = h.started.elapsed().as_millis() as u64;
                }
                let skip = h.events.len().saturating_sub(limit);
                let events = h.events.iter().skip(skip).cloned().collect();
                let messages = if include_messages {
                    h.messages.clone()
                } else {
                    Vec::new()
                };
                return Ok(SubagentDetail {
                    info,
                    events,
                    messages,
                    live_reasoning: h.live_reasoning.clone(),
                    live_content: h.live_content.clone(),
                });
            }
        }
        if let Some(ref store) = self.sessions {
            if let Some(mut persisted) = store.load_subagent_run(id).await? {
                if let Some(sf) = session_filter {
                    if !persisted.info.parent_session_id.is_empty()
                        && persisted.info.parent_session_id != sf
                    {
                        anyhow::bail!("subagent not found in this session: {id}");
                    }
                }
                if persisted.events.len() > limit {
                    let start = persisted.events.len() - limit;
                    persisted.events = persisted.events.split_off(start);
                }
                if !include_messages {
                    persisted.messages.clear();
                }
                return Ok(persisted);
            }
        }
        anyhow::bail!("subagent not found: {id}")
    }

    pub async fn subscribe(
        &self,
        id: &str,
    ) -> Result<(
        SubagentDetail,
        Option<broadcast::Receiver<SubagentLiveEvent>>,
    )> {
        {
            let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(h) = g.get(id) {
                let mut info = h.info.clone();
                let rx = if subagent_is_active_status(&info.status) {
                    info.elapsed_ms = h.started.elapsed().as_millis() as u64;
                    Some(h.live_tx.subscribe())
                } else {
                    Some(h.live_tx.subscribe())
                };
                let detail = SubagentDetail {
                    info,
                    events: h.events.iter().cloned().collect(),
                    messages: h.messages.clone(),
                    live_reasoning: h.live_reasoning.clone(),
                    live_content: h.live_content.clone(),
                };
                return Ok((detail, rx));
            }
        }
        let detail = self.detail(id, None, 120, true).await?;
        Ok((detail, None))
    }

    pub async fn wait(&self, ids: Option<Vec<String>>, timeout_secs: u64) -> Vec<SubagentInfo> {
        self.wait_scoped(None, ids, timeout_secs).await
    }

    pub async fn wait_scoped(
        &self,
        session_id: Option<&str>,
        ids: Option<Vec<String>>,
        timeout_secs: u64,
    ) -> Vec<SubagentInfo> {
        let targets: Vec<(String, watch::Receiver<Option<SubagentInfo>>)> = {
            let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            match ids {
                Some(ref req_ids) if !req_ids.is_empty() => req_ids
                    .iter()
                    .filter_map(|id| {
                        g.get(id).and_then(|h| {
                            if let Some(sid) = session_id {
                                if !h.info.parent_session_id.is_empty()
                                    && h.info.parent_session_id != sid
                                {
                                    return None;
                                }
                            }
                            Some((id.clone(), h.watch_rx.clone()))
                        })
                    })
                    .collect(),
                _ => g
                    .iter()
                    .filter(|(_, h)| {
                        subagent_is_active_status(&h.info.status)
                            && session_id
                                .map(|sid| {
                                    h.info.parent_session_id.is_empty()
                                        || h.info.parent_session_id == sid
                                })
                                .unwrap_or(true)
                    })
                    .map(|(id, h)| (id.clone(), h.watch_rx.clone()))
                    .collect(),
            }
        };

        // Shared deadline across all awaited subagents (never reset sequentially per agent).
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(timeout_secs.clamp(5, 600));
        let mut results = Vec::with_capacity(targets.len());
        for (id, mut rx) in targets {
            let done = tokio::time::timeout_at(deadline, async {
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
            } else if let Some(h) = self
                .entries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&id)
            {
                let mut info = h.info.clone();
                if subagent_is_active_status(&info.status) {
                    info.elapsed_ms = h.started.elapsed().as_millis() as u64;
                }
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
        self.kill_scoped(id, None, parent_tx).await
    }

    pub async fn kill_scoped(
        &self,
        id: &str,
        session_filter: Option<&str>,
        parent_tx: Option<&UnboundedSender<StreamEvent>>,
    ) -> Result<SubagentInfo> {
        let seq_n = self.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let now = Utc::now().to_rfc3339();
        let (info, events_snap, msgs_snap, should_notify, watch_tx, live_tx) = {
            let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            let h = g
                .get_mut(id)
                .ok_or_else(|| anyhow::anyhow!("subagent not found: {id}"))?;
            if let Some(sf) = session_filter {
                if !h.info.parent_session_id.is_empty() && h.info.parent_session_id != sf {
                    anyhow::bail!("subagent not found in this session: {id}");
                }
            }
            if let Some(abort) = h.abort_handle.take() {
                abort.abort();
            }
            h.steer_tx = None;
            h.interrupt_tx = None;
            h.control_tx = None;
            if subagent_is_active_status(&h.info.status) {
                h.info.status = "killed".to_string();
                h.info.elapsed_ms = h.started.elapsed().as_millis() as u64;
                h.info.last_activity = "killed".to_string();
                h.info.updated_at = now;
                h.finished_seq = Some(seq_n);
                if h.info.summary.is_empty() {
                    h.info.summary = "Killed before completion.".to_string();
                }
                Self::push_event_locked(
                    h,
                    "killed",
                    "Killed".to_string(),
                    h.info.summary.clone(),
                    Some(false),
                    h.info.elapsed_ms,
                );
            }
            let notify = if !h.notified {
                h.notified = true;
                true
            } else {
                false
            };
            let info = h.info.clone();
            let evs: Vec<SubagentTraceEvent> = h.events.iter().cloned().collect();
            let msgs = h.messages.clone();
            let wtx = h.watch_tx.clone();
            let ltx = h.live_tx.clone();
            Self::evict_completed_locked(&mut g);
            (info, evs, msgs, notify, wtx, ltx)
        };
        let _ = watch_tx.send(Some(info.clone()));
        let _ = live_tx.send(SubagentLiveEvent::Done { info: info.clone() });
        if should_notify {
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
        }
        if let Some(ref store) = self.sessions {
            let store = Arc::clone(store);
            let info_persist = info.clone();
            tokio::spawn(async move {
                let _ = store
                    .save_subagent_run(&info_persist, &events_snap, &msgs_snap)
                    .await;
            });
        }
        Ok(info)
    }

    pub async fn kill_all_for_session(
        &self,
        session_id: &str,
        parent_tx: Option<&UnboundedSender<StreamEvent>>,
    ) -> Vec<SubagentInfo> {
        let active_ids: Vec<String> = {
            let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            g.values()
                .filter(|h| {
                    subagent_is_active_status(&h.info.status)
                        && (session_id.is_empty() || h.info.parent_session_id == session_id)
                })
                .map(|h| h.info.id.clone())
                .collect()
        };
        let mut killed = Vec::new();
        for id in active_ids {
            if let Ok(info) = self.kill_scoped(&id, None, parent_tx).await {
                killed.push(info);
            }
        }
        killed
    }
}
