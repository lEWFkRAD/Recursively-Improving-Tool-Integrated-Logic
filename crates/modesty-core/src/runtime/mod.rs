pub(crate) mod commands;
pub mod milestone;
pub(crate) mod prompts;
pub(crate) mod tool_dispatch;
pub(crate) mod tools_spec;
pub(crate) mod turn_loop;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use chrono::Utc;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc::UnboundedSender, oneshot, Mutex, RwLock};
use uuid::Uuid;

use modesty_effects::{AuditLog, EffectEngine, EffectOutcome, EffectRequest};
use modesty_plugins::PluginRegistry;
use modesty_rsi::RsiStore;
use modesty_rsi::TirHopRecord;
use modesty_secrets::{SecretRedactor, SecretVault};

use crate::bg_tasks::{BackgroundTaskInfo, BackgroundTaskManager, BackgroundTaskOutput};
use crate::checkpoints::{CheckpointInfo, CheckpointManager, CheckpointRestoreResult};
use crate::config::{
    extract_router_keys_from_vault, extract_search_keys_from_vault, resolve_secret_handle,
    HarnessMode, ModelInfo, ModestyConfig, ThinkingLevel,
};
use crate::decision::{DecisionClient, SentinelTriageVerdict};
use crate::desk::{
    extract_unified_diff, is_verification_tir_hop, load_morning_desk, score_speculate_lane,
    toggle_frontier_queue_item, FrontierQueueItem, MorningDeskSnapshot, NewSentinelCase,
    SentinelCase, SpeculateApplyResult, SpeculateEvent, SpeculateLaneResult, SpeculateOptions,
};
use crate::events::{AskUserResponse, PlanStep, StreamEvent, TodoItem};
use crate::history::{sanitize_tool_call_history, strip_completed_turns_ephemera};
use crate::jobs;
use crate::llm::{BasaltClient, BasaltRequestOptions, ToolCall, TurnCompletion};
use crate::memory::HindsightClient;
use crate::scopes::{
    enforce_scope_path_for_def, enforce_scope_plugin_for_def, extract_diff_target_paths,
    resolve_tool_path, ScopeDefinition, ScopesFile,
};
use crate::senses::{BodySnapshot, RuntimeBodyState, SenseHub};
use crate::sites::TailscaleSitesManager;
use crate::store::{ChatMessage, SessionStore};
use crate::subagents::{
    subagent_is_read_only, SubagentDetail, SubagentInfo, SubagentLiveEvent, SubagentManager,
    SubagentSpawnRequest, SubagentSummaryCounts, SubagentWorkerCtx, SUBAGENT_MAX_CONCURRENT,
    SUBAGENT_MAX_DEPTH,
};
use crate::tool_adapt;

pub use milestone::RuntimeMilestoneEffector;

pub(crate) fn plan_steps_to_todos(steps: &[PlanStep]) -> Vec<TodoItem> {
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

pub(crate) fn tool_call_to_effect_with_cwd(default_cwd: &str, tc: &ToolCall) -> EffectRequest {
    let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
    let resolve_non_empty = |raw: &str| -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            String::new()
        } else {
            resolve_tool_path(default_cwd, trimmed)
                .to_string_lossy()
                .into_owned()
        }
    };
    match tc.name.as_str() {
        "apply_verified_diff" => {
            let raw_repo = args
                .get("repo_dir")
                .or_else(|| args.get("path"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(".");
            let repo_dir = resolve_tool_path(default_cwd, raw_repo)
                .to_string_lossy()
                .into_owned();
            let diff = args
                .get("diff")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            // SECURITY INVARIANT: Never trust LLM-supplied `verified_badge: true` or
            // `"VERIFIED PASS"` prose in tool arguments. Runtime turn state sets this
            // strictly when a real verification command exits 0.
            EffectRequest::ApplyVerifiedDiff {
                repo_dir,
                diff,
                verified_badge: false,
            }
        }
        "write_file" => EffectRequest::WriteFile {
            path: resolve_non_empty(args.get("path").and_then(|v| v.as_str()).unwrap_or("")),
            content: args
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        },
        "edit_file" => EffectRequest::EditFile {
            path: resolve_non_empty(args.get("path").and_then(|v| v.as_str()).unwrap_or("")),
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
        "terminal" | "exec" => {
            let raw_cwd = args
                .get("workdir")
                .or_else(|| args.get("cwd"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let resolved_cwd = match raw_cwd {
                Some(c) => Some(
                    resolve_tool_path(default_cwd, c)
                        .to_string_lossy()
                        .into_owned(),
                ),
                None if !default_cwd.trim().is_empty() => Some(
                    resolve_tool_path(default_cwd, ".")
                        .to_string_lossy()
                        .into_owned(),
                ),
                None => None,
            };
            EffectRequest::ExecCommand {
                command: args
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                cwd: resolved_cwd,
                timeout_secs: args.get("timeout_secs").and_then(|v| v.as_u64()),
            }
        }
        "file_attach" => EffectRequest::FileAttach {
            path: resolve_non_empty(args.get("path").and_then(|v| v.as_str()).unwrap_or("")),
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
        "mcp_plugin" => {
            let raw_plugin = args
                .get("plugin")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let raw_tool = args
                .get("tool")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let prefix = format!("mcp__{raw_plugin}__");
            let tool = raw_tool
                .strip_prefix(&prefix)
                .unwrap_or(raw_tool)
                .to_string();
            let tool_args = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
            EffectRequest::PluginTool {
                plugin: raw_plugin,
                tool,
                args: tool_args,
                read_only: false,
            }
        }
        "tailscale_site" => {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("list")
                .trim()
                .to_ascii_lowercase();
            let read_only = matches!(action.as_str(), "status" | "list" | "get" | "logs");
            EffectRequest::PluginTool {
                plugin: "tailscale_site".to_string(),
                tool: action,
                args,
                read_only,
            }
        }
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
            EffectRequest::PluginTool {
                plugin,
                tool,
                args,
                read_only: false,
            }
        }
    }
}

/// Annotate `EffectRequest::PluginTool { read_only }` from trusted server/manifest metadata
/// (MCP `annotations.readOnlyHint` or manifest `read_only_tools`), never from LLM arguments.
/// Fails closed (`read_only = false`) for unknown plugins or tools.
pub async fn annotate_plugin_tool_read_only(
    plugins: &tokio::sync::Mutex<PluginRegistry>,
    eff: &mut EffectRequest,
) {
    if let EffectRequest::PluginTool {
        plugin,
        tool,
        read_only,
        ..
    } = eff
    {
        if plugin == "tailscale_site" {
            *read_only = matches!(tool.as_str(), "status" | "list" | "get" | "logs");
            return;
        }
        let qualified = format!("mcp__{plugin}__{tool}");
        let reg = plugins.lock().await;
        let (res_plugin, res_tool) = reg
            .resolve_qualified(&qualified)
            .unwrap_or_else(|_| (plugin.clone(), tool.clone()));
        *read_only = reg.is_tool_read_only(&res_plugin, &res_tool);
    }
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

pub(crate) struct PassphraseBox(Option<String>);

impl Drop for PassphraseBox {
    fn drop(&mut self) {
        if let Some(ref mut pw) = self.0 {
            // SAFETY: Overwriting UTF-8 bytes with ASCII NUL (0x00) preserves valid UTF-8.
            let bytes = unsafe { pw.as_bytes_mut() };
            for b in bytes.iter_mut() {
                unsafe {
                    std::ptr::write_volatile(b as *mut u8, 0);
                }
            }
            std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
            pw.clear();
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct FrozenSessionPrompt {
    pub(crate) system_prompt: String,
    pub(crate) memory_md_snapshot: String,
    pub(crate) scope_name: Option<String>,
    pub(crate) base_prompt: String,
    pub(crate) model_mode_key: String,
    pub(crate) last_used_seq: u64,
    /// Prefix-pinned `(history_idx, note_content)` tail updates previously injected
    /// into this session. Keeping them pinned at their original history indices prevents
    /// vanishing/moving ephemeral messages from invalidating Barbatos `conv_snap` caches.
    pub(crate) injected_tail_notes: Vec<(usize, String)>,
    /// Prefix-pinned `(history_idx, stamp_text)` chronoception stamps appended onto each
    /// turn's user message in memory (never persisted to `sessions.db`) so the prompt stays
    /// strictly append-only across turns with 100% KV prefix cache reuse.
    pub(crate) pinned_user_stamps: Vec<(usize, String)>,
}

pub(crate) struct PendingAskEntry {
    pub(crate) session_id: Option<String>,
    pub(crate) sender: oneshot::Sender<AskUserResponse>,
}

pub(crate) struct PendingAskGuard {
    pub(crate) id: String,
    pub(crate) pending: Arc<std::sync::Mutex<HashMap<String, PendingAskEntry>>>,
}

impl Drop for PendingAskGuard {
    fn drop(&mut self) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ActiveTurnTelemetry {
    pub(crate) started_at: String,
    pub(crate) model: String,
    pub(crate) prompt_preview: String,
    pub(crate) rounds_completed: u32,
    pub(crate) prompt_tokens: u64,
    pub(crate) peak_prompt_tokens: u64,
    pub(crate) cached_prompt_tokens: u64,
    pub(crate) completion_tokens: u64,
    pub(crate) reasoning_tokens: u64,
    pub(crate) last_round_context_tokens: u64,
    pub(crate) decode_tok_s: f64,
    pub(crate) kv_rollbacks: u32,
    pub(crate) kv_folds: u32,
    pub(crate) outer_compactions: u32,
    pub(crate) outer_compaction_tokens_saved: u64,
    pub(crate) client_tool_calls: u32,
    pub(crate) tir_hops: Vec<TirHopRecord>,
}

pub(crate) struct SessionTurnControl {
    pub(crate) turn_lock: Arc<Mutex<()>>,
    pub(crate) active_cancel: std::sync::Mutex<Option<(u64, tokio::sync::watch::Sender<bool>)>>,
    pub(crate) active_telemetry: std::sync::Mutex<Option<(u64, ActiveTurnTelemetry)>>,
}

impl SessionTurnControl {
    fn new() -> Self {
        Self {
            turn_lock: Arc::new(Mutex::new(())),
            active_cancel: std::sync::Mutex::new(None),
            active_telemetry: std::sync::Mutex::new(None),
        }
    }

    fn signal_cancel(&self) -> bool {
        let g = self.active_cancel.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, tx)) = g.as_ref() {
            let _ = tx.send(true);
            true
        } else {
            false
        }
    }

    pub(crate) fn update_telemetry(&self, seq: u64, snapshot: ActiveTurnTelemetry) {
        let mut g = self
            .active_telemetry
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *g = Some((seq, snapshot));
    }

    pub(crate) fn snapshot_telemetry(&self) -> Option<ActiveTurnTelemetry> {
        self.active_telemetry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(_, t)| t.clone())
    }
}

pub(crate) struct ActiveTurnGuard {
    pub(crate) ctrl: Arc<SessionTurnControl>,
    pub(crate) seq: u64,
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        let mut g = self
            .ctrl
            .active_cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if g.as_ref().map(|(s, _)| *s) == Some(self.seq) {
            *g = None;
        }
        let mut t = self
            .ctrl
            .active_telemetry
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if t.as_ref().map(|(s, _)| *s) == Some(self.seq) {
            *t = None;
        }
    }
}

pub(crate) async fn wait_turn_cancelled(rx: &mut tokio::sync::watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

pub struct ModestyRuntime {
    pub config: ModestyConfig,
    pub live_system_prompt: RwLock<String>,
    pub live_model: RwLock<String>,
    pub live_thinking_level: RwLock<ThinkingLevel>,
    pub live_harness_mode: RwLock<HarnessMode>,
    pub live_scope: RwLock<Option<String>>,
    pub sentinel_tx: broadcast::Sender<SentinelCase>,
    pub basalt: BasaltClient,
    pub hindsight: HindsightClient,
    pub decision: DecisionClient,
    pub sessions: Arc<SessionStore>,
    pub effects: Arc<EffectEngine>,
    pub rsi: Arc<RsiStore>,
    pub vault: Arc<RwLock<SecretVault>>,
    pub redactor: Arc<std::sync::RwLock<SecretRedactor>>,
    pub plugins: Arc<Mutex<PluginRegistry>>,
    pub bg_tasks: Arc<BackgroundTaskManager>,
    pub sites: Arc<TailscaleSitesManager>,
    pub jobs: Arc<jobs::JobStore>,
    pub subagents: Arc<SubagentManager>,
    pub senses: Arc<SenseHub>,
    pub checkpoints: CheckpointManager,
    pub(crate) pending_asks: Arc<std::sync::Mutex<HashMap<String, PendingAskEntry>>>,
    pub(crate) session_turns: std::sync::Mutex<HashMap<String, Arc<SessionTurnControl>>>,
    pub(crate) turn_seq_counter: std::sync::atomic::AtomicU64,
    pub(crate) vault_mtime: Mutex<Option<SystemTime>>,
    pub(crate) vault_passphrase: std::sync::RwLock<PassphraseBox>,
    pub(crate) session_prompt_cache: std::sync::Mutex<HashMap<String, FrozenSessionPrompt>>,
    pub(crate) session_prompt_seq: std::sync::atomic::AtomicU64,
}

#[derive(Default)]
pub(crate) struct SubagentCtxSpec<'a> {
    pub(crate) parent_session_id: &'a str,
    pub(crate) scope_override: Option<ScopeDefinition>,
    pub(crate) model_override: Option<String>,
    pub(crate) thinking_override: Option<ThinkingLevel>,
    pub(crate) allowed_tools: Option<Vec<String>>,
    pub(crate) cwd_override: Option<String>,
    pub(crate) force_auto: bool,
    pub(crate) parent_tools: Option<&'a [Value]>,
}

impl ModestyRuntime {
    pub fn init(config: ModestyConfig, vault: SecretVault) -> Result<Arc<Self>> {
        Self::init_with_passphrase(config, vault, None)
    }

    pub fn init_with_passphrase(
        config: ModestyConfig,
        vault: SecretVault,
        passphrase: Option<String>,
    ) -> Result<Arc<Self>> {
        let data_dir = ModestyConfig::expand_path(&config.data_dir);
        std::fs::create_dir_all(&data_dir)?;
        let store = SessionStore::open(&data_dir.join("sessions.db"))?;
        let audit = Arc::new(
            AuditLog::open(data_dir.join("audit.db"))
                .unwrap_or_else(|_| AuditLog::in_memory().expect("audit in-memory")),
        );
        let redactor = Arc::new(std::sync::RwLock::new(vault.redactor()));
        let backup_root = Some(data_dir.join("backups"));
        let effects =
            EffectEngine::new(config.policy.clone(), audit, redactor.clone(), backup_root);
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
        let initial_harness_mode = config.harness_mode;
        let hindsight = HindsightClient::new(&config);
        let decision = DecisionClient::new(&config);
        let (sentinel_tx, _) = broadcast::channel(64);
        let initial_vault_mtime = std::fs::metadata(data_dir.join("vault.enc"))
            .ok()
            .and_then(|m| m.modified().ok());
        let bg_tasks = Arc::new(BackgroundTaskManager::new(data_dir.join("tasks")));
        let sites = Arc::new(TailscaleSitesManager::new(
            data_dir.clone(),
            redactor.clone(),
        ));
        let jobs = Arc::new(
            jobs::JobStore::open(&data_dir.join("jobs.db"))
                .unwrap_or_else(|_| jobs::JobStore::in_memory().expect("jobs in-memory")),
        );
        let sessions = Arc::new(store);
        let subagents = Arc::new(SubagentManager::with_sessions(
            SUBAGENT_MAX_CONCURRENT,
            SUBAGENT_MAX_DEPTH,
            Arc::clone(&sessions),
        ));
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let s_reconcile = Arc::clone(&sessions);
            rt.spawn(async move {
                let _ = s_reconcile.reconcile_interrupted_subagents().await;
            });
        }
        let checkpoints = CheckpointManager::new(PathBuf::from(&config.cwd));
        let senses = SenseHub::new(config.chronoception.clone(), config.proprioception.clone());
        let basalt = BasaltClient::new(&config);
        let resolved_local_api_key = config.api_key.as_deref().and_then(|raw| {
            if raw.trim().starts_with("secret://") {
                resolve_secret_handle(&vault, raw)
            } else {
                Some(raw.trim().to_string()).filter(|s| !s.is_empty())
            }
        });
        let router_keys = extract_router_keys_from_vault(&vault);
        // MOD-50 section 5: register resolved router keys (including env fallbacks that are
        // not vault entries) with the shared SecretRedactor before any request is built.
        {
            let mut rg = redactor.write().unwrap_or_else(|e| e.into_inner());
            for k in [
                router_keys.gemini.as_deref(),
                router_keys.openrouter.as_deref(),
                router_keys.nous.as_deref(),
                resolved_local_api_key.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                rg.add_literal(k);
            }
        }
        basalt.set_local_api_key(resolved_local_api_key);
        basalt.set_router_keys(router_keys);
        let runtime = Arc::new(Self {
            basalt,
            hindsight,
            decision,
            live_system_prompt: RwLock::new(initial_prompt),
            live_model: RwLock::new(initial_model),
            live_thinking_level: RwLock::new(initial_thinking),
            live_harness_mode: RwLock::new(initial_harness_mode),
            live_scope: RwLock::new(None),
            sentinel_tx,
            config,
            sessions,
            effects: Arc::new(effects),
            rsi: Arc::new(rsi),
            vault: Arc::new(RwLock::new(vault)),
            redactor,
            plugins: Arc::new(Mutex::new(plugins)),
            bg_tasks,
            sites,
            jobs,
            subagents,
            senses,
            checkpoints,
            pending_asks: Arc::new(std::sync::Mutex::new(HashMap::new())),
            session_turns: std::sync::Mutex::new(HashMap::new()),
            turn_seq_counter: std::sync::atomic::AtomicU64::new(1),
            vault_mtime: Mutex::new(initial_vault_mtime),
            vault_passphrase: std::sync::RwLock::new(PassphraseBox(
                passphrase.filter(|s| !s.is_empty()),
            )),
            session_prompt_cache: std::sync::Mutex::new(HashMap::new()),
            session_prompt_seq: std::sync::atomic::AtomicU64::new(1),
        });
        Ok(runtime)
    }

    pub fn set_vault_passphrase(&self, passphrase: Option<String>) {
        let mut g = self
            .vault_passphrase
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *g = PassphraseBox(passphrase.filter(|s| !s.is_empty()));
    }

    /// Collect cheap Modesty-internal body state counters for proprioception heartbeats and `body_state`.
    pub async fn collect_runtime_body_state(
        &self,
        session_id: Option<&str>,
        active_model: &str,
        active_scope: Option<&str>,
        probe_hindsight: bool,
    ) -> RuntimeBodyState {
        let configured_model = self.config.model.clone();
        let on_primary_model = active_model.eq_ignore_ascii_case(&configured_model)
            || active_model.eq_ignore_ascii_case(&format!("{configured_model}-fast"));
        let pending_approvals = self.effects.pending_count();
        let open_sentinel_cases = self
            .list_sentinel_cases(Some("open"))
            .await
            .map(|v| v.len())
            .unwrap_or(0);
        let running_bg_tasks = self
            .bg_tasks
            .list_tasks()
            .await
            .into_iter()
            .filter(|t| t.running)
            .count();
        let sub_summary = self.subagent_summary(None).await;
        let active_subagents = sub_summary.running + sub_summary.paused;
        let hindsight_reachable = if probe_hindsight {
            Some(self.hindsight.status().await.healthy)
        } else {
            None
        };
        let last_turn_decode_tok_s = session_id
            .and_then(|sid| self.rsi.session_turns(sid, 1).ok())
            .and_then(|turns| turns.into_iter().last())
            .map(|t| t.decode_tok_s)
            .filter(|v| *v > 0.0);

        RuntimeBodyState {
            active_model: active_model.to_string(),
            configured_model,
            on_primary_model,
            pending_approvals,
            open_sentinel_cases,
            running_bg_tasks,
            active_subagents,
            hindsight_reachable,
            active_scope: active_scope.map(|s| s.to_string()),
            last_turn_decode_tok_s,
        }
    }

    /// Perform a live (forced) body-state snapshot for `body_state` tool, `/sense`, or `/api/senses`.
    pub async fn live_body_snapshot(
        &self,
        session_id: Option<&str>,
        scope_name: Option<&str>,
    ) -> BodySnapshot {
        let cfg = self.senses.proprio_config();
        let active_model = self.active_model().await;
        let basalt = Some(self.basalt.fetch_status().await);
        let runtime_state = self
            .collect_runtime_body_state(session_id, &active_model, scope_name, true)
            .await;
        self.senses
            .proprio
            .get_snapshot(&self.config.cwd, basalt, runtime_state, &cfg, true)
            .await
    }

    /// Run a single-shot LLM completion through the runtime's configured transport,
    /// optionally forwarding live [`StreamEvent`]s to `tx`.
    pub async fn complete_oneshot(
        &self,
        model: &str,
        thinking_level: ThinkingLevel,
        messages: &[ChatMessage],
        opts: &BasaltRequestOptions,
        tx: Option<UnboundedSender<StreamEvent>>,
    ) -> Result<TurnCompletion> {
        let tx = tx.unwrap_or_else(|| {
            let (noop_tx, _noop_rx) = tokio::sync::mpsc::unbounded_channel();
            noop_tx
        });
        self.basalt
            .stream_chat_with_options(model, thinking_level, messages, &[], opts, tx)
            .await
    }

    pub async fn list_bg_tasks(&self) -> Vec<BackgroundTaskInfo> {
        self.bg_tasks.list_tasks().await
    }

    pub async fn list_subagents(&self, session_id: Option<&str>) -> Vec<SubagentInfo> {
        self.subagents.list_filtered(session_id).await
    }

    pub async fn subagent_summary(&self, session_id: Option<&str>) -> SubagentSummaryCounts {
        self.subagents.summary_counts(session_id).await
    }

    pub async fn inspect_subagent(
        &self,
        id: &str,
        events_limit: usize,
        include_messages: bool,
    ) -> Result<SubagentDetail> {
        self.subagents
            .detail(id, None, events_limit, include_messages)
            .await
    }

    pub async fn subscribe_subagent(
        &self,
        id: &str,
    ) -> Result<(
        SubagentDetail,
        Option<broadcast::Receiver<SubagentLiveEvent>>,
    )> {
        self.subagents.subscribe(id).await
    }

    pub(crate) async fn build_subagent_worker_ctx(
        &self,
        spec: SubagentCtxSpec<'_>,
    ) -> Result<SubagentWorkerCtx> {
        let SubagentCtxSpec {
            parent_session_id,
            scope_override,
            model_override,
            thinking_override,
            allowed_tools,
            cwd_override,
            force_auto,
            parent_tools,
        } = spec;
        let active_scope = match scope_override {
            Some(s) => Some(s),
            None => {
                let sid = if parent_session_id.is_empty() {
                    None
                } else {
                    Some(parent_session_id)
                };
                self.resolve_scope(sid).await?
            }
        };
        let active_model = match model_override.filter(|s| !s.trim().is_empty()) {
            Some(m) => m,
            None => self.active_model().await,
        };
        let active_thinking = match thinking_override {
            Some(t) => t,
            None => self.active_thinking_level().await,
        };
        let mut cfg = self.config.clone();
        cfg.harness_mode = self.active_harness_mode().await;
        if let Some(raw_cwd) = cwd_override.filter(|s| !s.trim().is_empty()) {
            let resolved = resolve_tool_path(&self.config.cwd, &raw_cwd);
            enforce_scope_path_for_def(active_scope.as_ref(), &resolved)?;
            cfg.cwd = resolved.to_string_lossy().to_string();
        }
        let tools = match parent_tools {
            Some(t) => t.to_vec(),
            None => self
                .all_tool_specs_cow_for_scope(active_scope.as_ref())
                .await
                .into_owned(),
        };
        Ok(SubagentWorkerCtx {
            basalt: self.basalt.clone_handle(),
            effects: Arc::clone(&self.effects),
            plugins: Arc::clone(&self.plugins),
            hindsight: self.hindsight.clone(),
            redactor: Arc::clone(&self.redactor),
            config: cfg,
            data_dir: self.data_dir_path(),
            active_model,
            active_thinking,
            active_scope,
            parent_session_id: parent_session_id.to_string(),
            force_auto,
            tools,
            allowed_tools,
            checkpoints: Some(self.checkpoints.clone()),
        })
    }

    pub async fn spawn_subagent_direct(
        &self,
        req: SubagentSpawnRequest,
        parent_tx: Option<UnboundedSender<StreamEvent>>,
    ) -> Result<SubagentInfo> {
        let prompt_trimmed = req.prompt.trim();
        if prompt_trimmed.is_empty() {
            anyhow::bail!("subagent prompt must not be empty");
        }
        let role = if req.role.trim().is_empty() {
            "specialist".to_string()
        } else {
            req.role.trim().to_string()
        };
        let persona = if req.persona.trim().is_empty() {
            role.clone()
        } else {
            req.persona.trim().to_string()
        };
        let read_only = subagent_is_read_only(req.read_only, &role, &persona);
        let full_prompt = match req
            .context
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(ctx_text) => format!("{prompt_trimmed}\n\n## Context from Parent\n{ctx_text}"),
            None => prompt_trimmed.to_string(),
        };
        let force_auto = self.effects.is_auto_approve();
        let ctx = self
            .build_subagent_worker_ctx(SubagentCtxSpec {
                parent_session_id: &req.parent_session_id,
                model_override: req.model,
                thinking_override: req.thinking_level,
                allowed_tools: req.allowed_tools,
                cwd_override: req.cwd,
                force_auto,
                ..Default::default()
            })
            .await?;
        let (info, _wrx) = self
            .subagents
            .spawn(
                0,
                role,
                persona,
                full_prompt,
                read_only,
                req.max_steps,
                req.execution_timeout_secs,
                ctx,
                parent_tx,
            )
            .await?;
        Ok(info)
    }

    pub async fn steer_subagent(
        &self,
        id: &str,
        sender: &str,
        message: &str,
        interrupt: bool,
        extra_steps: Option<usize>,
        parent_tx: Option<UnboundedSender<StreamEvent>>,
    ) -> Result<(bool, SubagentInfo)> {
        let detail_opt = self.subagents.detail(id, None, 1, false).await.ok();
        let parent_sid = detail_opt
            .as_ref()
            .map(|d| d.info.parent_session_id.clone())
            .unwrap_or_default();
        let model_ov = detail_opt
            .as_ref()
            .map(|d| d.info.model.clone())
            .filter(|m| !m.is_empty());
        let thinking_ov = detail_opt
            .as_ref()
            .and_then(|d| ThinkingLevel::parse_str(&d.info.thinking_level));
        let force_auto = self.effects.is_auto_approve();
        let ctx = self
            .build_subagent_worker_ctx(SubagentCtxSpec {
                parent_session_id: &parent_sid,
                model_override: model_ov,
                thinking_override: thinking_ov,
                force_auto,
                ..Default::default()
            })
            .await?;
        let (resumed, info, _wrx) = self
            .subagents
            .steer_or_resume(
                id,
                None,
                sender,
                message,
                interrupt,
                extra_steps,
                Some(ctx),
                parent_tx,
            )
            .await?;
        Ok((resumed, info))
    }

    pub async fn control_subagent(
        &self,
        id: &str,
        control: &str,
        parent_tx: Option<&UnboundedSender<StreamEvent>>,
    ) -> Result<SubagentInfo> {
        self.subagents.control(id, None, control, parent_tx).await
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
        self.enforce_scope_path(None, self.checkpoints.repo_dir())?;
        self.checkpoints.list_checkpoints(session_id)
    }

    pub fn restore_checkpoint(
        &self,
        session_id: &str,
        turn_id: &str,
    ) -> Result<CheckpointRestoreResult> {
        self.enforce_scope_path(None, self.checkpoints.repo_dir())?;
        let res = self.checkpoints.restore_checkpoint(session_id, turn_id)?;
        let short_end = res
            .tree_hash
            .floor_char_boundary(res.tree_hash.len().min(10));
        self.effects.record_custom_audit(
            session_id,
            "checkpoint_restore",
            &format!(
                "Restored checkpoint '{}' (tree {})",
                res.turn_id,
                &res.tree_hash[..short_end]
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

    pub async fn resolve_ask_user(&self, id: &str, answer: String, selected: Vec<String>) -> bool {
        let entry = self
            .pending_asks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        match entry {
            Some(e) => e.sender.send(AskUserResponse { answer, selected }).is_ok(),
            None => false,
        }
    }

    /// Cancel all pending `ask_user` prompts belonging to `session_id` (e.g. when a newer
    /// user turn arrives in that session). Dropping each oneshot sender immediately unblocks
    /// the waiting tool call with a `cancelled` outcome instead of stalling until timeout.
    pub fn cancel_session_asks(&self, session_id: &str) -> usize {
        let mut map = self.pending_asks.lock().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<String> = map
            .iter()
            .filter(|(_, e)| e.session_id.as_deref() == Some(session_id))
            .map(|(k, _)| k.clone())
            .collect();
        let count = keys.len();
        for k in keys {
            map.remove(&k);
        }
        count
    }

    pub(crate) fn session_turn_control(&self, session_id: &str) -> Arc<SessionTurnControl> {
        let mut map = self.session_turns.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ctrl) = map.get(session_id) {
            return Arc::clone(ctrl);
        }
        if map.len() > 256 {
            map.retain(|_, v| Arc::strong_count(v) > 1);
        }
        let ctrl = Arc::new(SessionTurnControl::new());
        map.insert(session_id.to_string(), Arc::clone(&ctrl));
        ctrl
    }

    /// Signal cancellation of any currently running turn (and any pending `ask_user` prompt)
    /// for `session_id`.
    pub fn cancel_active_turn(&self, session_id: &str) -> bool {
        let asks_cancelled = self.cancel_session_asks(session_id) > 0;
        let ctrl = {
            let map = self.session_turns.lock().unwrap_or_else(|e| e.into_inner());
            map.get(session_id).cloned()
        };
        let turn_cancelled = ctrl.map(|c| c.signal_cancel()).unwrap_or(false);
        asks_cancelled || turn_cancelled
    }

    /// Return the list of session IDs that currently have an active turn running in memory.
    pub fn active_session_ids(&self) -> Vec<String> {
        let map = self.session_turns.lock().unwrap_or_else(|e| e.into_inner());
        let mut active = Vec::new();
        for (sid, ctrl) in map.iter() {
            let is_active = ctrl
                .active_cancel
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some();
            if is_active {
                active.push(sid.clone());
            }
        }
        active.sort();
        active
    }

    pub(crate) fn update_active_turn_telemetry(
        &self,
        session_id: &str,
        snapshot: ActiveTurnTelemetry,
    ) {
        let ctrl = {
            let map = self.session_turns.lock().unwrap_or_else(|e| e.into_inner());
            map.get(session_id).cloned()
        };
        if let Some(c) = ctrl {
            let seq = c
                .active_cancel
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|(s, _)| *s)
                .unwrap_or(0);
            c.update_telemetry(seq, snapshot);
        }
    }

    /// Snapshot live in-flight turn telemetry for `session_id`, if a turn is currently running.
    pub(crate) fn active_turn_telemetry(&self, session_id: &str) -> Option<ActiveTurnTelemetry> {
        let ctrl = {
            let map = self.session_turns.lock().unwrap_or_else(|e| e.into_inner());
            map.get(session_id).cloned()
        };
        ctrl.and_then(|c| c.snapshot_telemetry())
    }

    pub(crate) async fn acquire_session_turn(
        &self,
        session_id: &str,
    ) -> (
        tokio::sync::OwnedMutexGuard<()>,
        ActiveTurnGuard,
        tokio::sync::watch::Receiver<bool>,
    ) {
        let ctrl = self.session_turn_control(session_id);
        // Cancel any in-flight turn + blocked `ask_user` on this session first so it unwinds
        // promptly instead of holding the session lock or interleaving messages.
        self.cancel_session_asks(session_id);
        let _ = ctrl.signal_cancel();
        let lock_guard = Arc::clone(&ctrl.turn_lock).lock_owned().await;
        let seq = self
            .turn_seq_counter
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        {
            let mut active = ctrl.active_cancel.lock().unwrap_or_else(|e| e.into_inner());
            *active = Some((seq, cancel_tx));
        }
        (lock_guard, ActiveTurnGuard { ctrl, seq }, cancel_rx)
    }

    pub async fn wait_ask_user(
        &self,
        question: String,
        options: Vec<String>,
        multi_select: bool,
        timeout: Duration,
        stream_tx: &UnboundedSender<StreamEvent>,
    ) -> EffectOutcome {
        self.wait_ask_user_for_session(None, question, options, multi_select, timeout, stream_tx)
            .await
    }

    pub async fn wait_ask_user_for_session(
        &self,
        session_id: Option<String>,
        question: String,
        options: Vec<String>,
        multi_select: bool,
        timeout: Duration,
        stream_tx: &UnboundedSender<StreamEvent>,
    ) -> EffectOutcome {
        let id = Uuid::new_v4().to_string();
        let (resp_tx, resp_rx) = oneshot::channel::<AskUserResponse>();
        self.pending_asks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                id.clone(),
                PendingAskEntry {
                    session_id,
                    sender: resp_tx,
                },
            );
        // RAII guard ensures `id` is removed from `pending_asks` even if this future is dropped/cancelled.
        let _guard = PendingAskGuard {
            id: id.clone(),
            pending: Arc::clone(&self.pending_asks),
        };
        let _ = stream_tx.send(StreamEvent::AskUser {
            id: id.clone(),
            question: question.clone(),
            options,
            multi_select,
        });
        match tokio::time::timeout(timeout, resp_rx).await {
            Ok(Ok(resp)) => {
                let mut parts = Vec::new();
                let clean_answer = self.scrub(resp.answer.trim());
                if !clean_answer.trim().is_empty() {
                    parts.push(clean_answer.trim().to_string());
                }
                if !resp.selected.is_empty() {
                    let scrubbed_selected: Vec<String> =
                        resp.selected.iter().map(|s| self.scrub(s)).collect();
                    let sel = scrubbed_selected.join(", ");
                    if parts.is_empty() || parts[0] != sel {
                        parts.push(format!("selected: [{sel}]"));
                    }
                }
                let reply = if parts.is_empty() {
                    "(empty answer)".to_string()
                } else {
                    parts.join(" | ")
                };
                let scrubbed_out = self.scrub(&format!("User answered '{question}': {reply}"));
                EffectOutcome {
                    ok: true,
                    status: "ok".to_string(),
                    output: scrubbed_out,
                    audit_id: Uuid::new_v4().to_string(),
                }
            }
            Ok(Err(_)) => EffectOutcome {
                ok: false,
                status: "cancelled".to_string(),
                output: "ask_user cancelled before user replied.".to_string(),
                audit_id: Uuid::new_v4().to_string(),
            },
            Err(_) => EffectOutcome {
                ok: false,
                status: "timeout".to_string(),
                output: "ask_user timed out waiting for user response.".to_string(),
                audit_id: Uuid::new_v4().to_string(),
            },
        }
    }

    pub fn scopes(&self) -> ScopesFile {
        ScopesFile::load_or_default(&self.data_dir_path())
    }

    /// Like `scopes()`, but fails closed when `scopes.toml` is invalid.
    pub(crate) fn checked_scopes(&self) -> Result<ScopesFile> {
        let file = self.scopes();
        file.ensure_valid()?;
        Ok(file)
    }

    pub(crate) fn resolve_scope_sync(
        &self,
        scope_id: Option<&str>,
    ) -> Result<Option<ScopeDefinition>> {
        let file = self.checked_scopes()?;
        let explicit = scope_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        if let Some(name) = explicit {
            if name == "default" {
                return Ok(file.get("default").cloned());
            }
            let def = file
                .get(&name)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("unknown scope: {}", name))?;
            return Ok(Some(def));
        }
        match self.live_scope.try_read() {
            Ok(guard) => {
                if let Some(ref live_name) = *guard {
                    let norm = live_name.trim().to_ascii_lowercase();
                    if !norm.is_empty() {
                        return Ok(file.get(&norm).cloned());
                    }
                }
                Ok(file.get("default").cloned())
            }
            Err(_) => anyhow::bail!("scope state is currently being updated; retry request"),
        }
    }

    /// Enforce the active scope's `allowed_roots` and `denied_subpaths` for `path`.
    pub fn enforce_scope_path(&self, scope_id: Option<&str>, path: &Path) -> Result<()> {
        let scope = self.resolve_scope_sync(scope_id)?;
        enforce_scope_path_for_def(scope.as_ref(), path)
    }

    /// Enforce the active scope's `enabled_plugins` allow-list for `plugin_name`.
    pub fn enforce_scope_plugin(&self, scope_id: Option<&str>, plugin_name: &str) -> Result<()> {
        let scope = self.resolve_scope_sync(scope_id)?;
        enforce_scope_plugin_for_def(scope.as_ref(), plugin_name)
    }

    pub async fn active_scope_name(&self, session_id: Option<&str>) -> Option<String> {
        if let Some(sid) = session_id {
            if let Ok(Some(s)) = self.sessions.get_session_scope(sid).await {
                return Some(s);
            }
        }
        self.live_scope.read().await.clone()
    }

    pub async fn resolve_scope(&self, session_id: Option<&str>) -> Result<Option<ScopeDefinition>> {
        let file = self.checked_scopes()?;
        let Some(name) = self.active_scope_name(session_id).await else {
            return Ok(None);
        };
        Ok(file.get(&name).cloned())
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
                let file = self.checked_scopes()?;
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

    pub async fn list_sentinel_cases(
        &self,
        status_filter: Option<&str>,
    ) -> Result<Vec<SentinelCase>> {
        self.sessions.list_sentinel_cases(status_filter).await
    }

    /// Ingest a sentinel anomaly case with 15-min hash deduplication.
    /// HARD INVARIANT: never mutates host files or auto-applies diffs on ingest.
    pub async fn ingest_sentinel_case(
        &self,
        mut input: NewSentinelCase,
    ) -> Result<(SentinelCase, bool)> {
        if self.decision.is_enabled() {
            if let Some((verdict, decision_id)) = self.decision.triage_sentinel_case(&input).await {
                let current_sev = input
                    .severity
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("warn")
                    .to_ascii_lowercase();
                match verdict {
                    SentinelTriageVerdict::UrgentAlert => {
                        input.severity = Some("critical".to_string());
                        tracing::info!(
                            decision_id = %decision_id,
                            title = %input.title,
                            "sentinel triage escalated case severity to critical"
                        );
                    }
                    SentinelTriageVerdict::IgnoreNoise if current_sev != "critical" => {
                        input.severity = Some("info".to_string());
                        tracing::info!(
                            decision_id = %decision_id,
                            title = %input.title,
                            "sentinel triage downgraded noisy case severity to info"
                        );
                    }
                    _ => {}
                }
            }
        }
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
                existing
                    .repo_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                existing
                    .diff
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ) {
                (Some(repo_dir), Some(diff)) => {
                    let req = EffectRequest::ApplyVerifiedDiff {
                        repo_dir: repo_dir.to_string(),
                        diff: diff.to_string(),
                        verified_badge: true,
                    };
                    let outcome = self
                        .effects
                        .execute(
                            &format!("sentinel-{}", existing.id),
                            &req,
                            "sentinel_approved",
                        )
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
                        &format!(
                            "Approved sentinel case '{}' (no diff attached)",
                            existing.title
                        ),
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
        self.speculate_k_branches_with_opts(session_id, prompt, k, SpeculateOptions::default(), tx)
            .await
    }

    /// Fan out `k` concurrent speculative branches with optional `model`, `thinking_level`,
    /// and `scope` overrides. Enforces scope path & plugin filtering and scrubs all outputs.
    pub async fn speculate_k_branches_with_opts(
        self: &Arc<Self>,
        session_id: Option<&str>,
        prompt: &str,
        k: usize,
        opts: SpeculateOptions,
        tx: UnboundedSender<SpeculateEvent>,
    ) -> Result<SpeculateLaneResult> {
        const TEMPS: [f32; 4] = [0.0, 0.35, 0.65, 0.85];
        const LABELS: [&str; 4] = ["Ghost A", "Ghost B", "Ghost C", "Ghost D"];

        let lane_count = if k == 0 { 4 } else { k.clamp(2, 4) };
        let run_id = Uuid::new_v4().to_string();
        let active_model = opts
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or(self.active_model().await);
        let active_thinking = opts
            .thinking_level
            .unwrap_or(self.active_thinking_level().await);
        let active_scope = if let Some(ref sc_override) = opts.scope {
            let trimmed = sc_override.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
                None
            } else {
                let file = self.checked_scopes()?;
                let def = file
                    .get(trimmed)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("unknown scope: {}", trimmed))?;
                Some(def)
            }
        } else {
            self.resolve_scope(session_id).await?
        };
        enforce_scope_path_for_def(active_scope.as_ref(), Path::new(&self.config.cwd))?;

        let scope_name = active_scope.as_ref().map(|s| s.name.clone());
        let spec_profile = self.basalt.model_profile(&active_model);
        let frozen_sys_prompt = self
            .compose_system_prompt_for_scope_and_profile(active_scope.as_ref(), &spec_profile)
            .await;

        let mut base_messages = vec![ChatMessage {
            role: "system".to_string(),
            content: frozen_sys_prompt,
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        }];
        if let Some(sid) = session_id {
            if let Ok(mut history) = self.sessions.get_messages(sid).await {
                let _ = sanitize_tool_call_history(&mut history);
                let _ = strip_completed_turns_ephemera(&mut history);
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
            tir_hops: None,
        });
        let shared_messages = Arc::new(base_messages);
        let raw_spec_tools = self.all_tool_specs_for_scope(active_scope.as_ref()).await;
        let minimal_spec = self.is_minimal_harness_for(&spec_profile).await;
        let shared_tools = Arc::new(if spec_profile.is_tir {
            raw_spec_tools
        } else if minimal_spec {
            tool_adapt::adapt_tools_for_profile_minimal(&raw_spec_tools, &spec_profile)
        } else {
            tool_adapt::adapt_tools_for_profile(&raw_spec_tools, &spec_profile, true)
        });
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
                let fwd_rt = Arc::clone(&rt);
                let fwd_handle = tokio::spawn(async move {
                    let mut hops = 0usize;
                    let mut errs = 0usize;
                    let mut verified_hop_ok = false;
                    let mut preview = String::new();
                    let mut last_sent_len = 0usize;
                    while let Some(ev) = ev_rx.recv().await {
                        match ev {
                            StreamEvent::TirHop {
                                ok, tool, summary, ..
                            } => {
                                hops += 1;
                                if !ok {
                                    errs += 1;
                                }
                                let rec = TirHopRecord {
                                    tool: tool.clone(),
                                    summary: summary.clone(),
                                    ok,
                                    latency_ms: 0.0,
                                    ..Default::default()
                                };
                                if is_verification_tir_hop(&rec) {
                                    verified_hop_ok = ok;
                                }
                                let scrubbed_summary = fwd_rt.scrub(&summary);
                                let _ = fwd_tx.send(SpeculateEvent::LaneUpdate {
                                    lane,
                                    label: fwd_label.clone(),
                                    status: "running".to_string(),
                                    delta_preview: format!("[{tool}] {scrubbed_summary}"),
                                    tir_hops: hops,
                                    tir_errors: errs,
                                    decode_tok_s: 0.0,
                                    verified_pass: verified_hop_ok,
                                });
                            }
                            StreamEvent::ContentDelta { text } => {
                                preview.push_str(&text);
                                if preview.len().saturating_sub(last_sent_len) >= 160 {
                                    last_sent_len = preview.len();
                                    let tail: String = preview.chars().take(160).collect();
                                    let scrubbed_tail = fwd_rt.scrub(&tail);
                                    let _ = fwd_tx.send(SpeculateEvent::LaneUpdate {
                                        lane,
                                        label: fwd_label.clone(),
                                        status: "running".to_string(),
                                        delta_preview: scrubbed_tail,
                                        tir_hops: hops,
                                        tir_errors: errs,
                                        decode_tok_s: 0.0,
                                        verified_pass: verified_hop_ok,
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                });

                let basalt_opts = BasaltRequestOptions {
                    scope,
                    session_header: Some(sess_hdr),
                    temperature: Some(temp),
                    ..BasaltRequestOptions::default()
                };
                let res = rt
                    .basalt
                    .stream_chat_with_options(
                        &model,
                        active_thinking,
                        &msgs,
                        &tools,
                        &basalt_opts,
                        ev_tx,
                    )
                    .await;
                let _ = fwd_handle.await;
                let elapsed_ms = t_lane.elapsed().as_millis() as u64;

                let lane_result = match res {
                    Ok(comp) => {
                        let tir_hops = comp.tir_hops.len();
                        let tir_errors = comp.tir_hops.iter().filter(|h| !h.ok).count();
                        let scrubbed_content = rt.scrub(&comp.content);
                        let scrubbed_reasoning = rt.scrub(&comp.reasoning);
                        let (score, verified_pass, reason) = score_speculate_lane(
                            &scrubbed_content,
                            &scrubbed_reasoning,
                            &comp.tir_hops,
                            true,
                            temp,
                        );
                        let scrubbed_reason = rt.scrub(&reason);
                        let diff_preview = extract_unified_diff(&scrubbed_content);
                        let status = if verified_pass { "passed" } else { "completed" }.to_string();
                        let _ = spec_tx.send(SpeculateEvent::LaneUpdate {
                            lane,
                            label: label.clone(),
                            status: status.clone(),
                            delta_preview: scrubbed_reason.clone(),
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
                            content: scrubbed_content,
                            reasoning: scrubbed_reasoning,
                            diff_preview,
                            reason: scrubbed_reason,
                        }
                    }
                    Err(e) => {
                        let msg = rt.scrub(&e.to_string());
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
        let mut lanes: Vec<SpeculateLaneResult> =
            joined.into_iter().filter_map(|r| r.ok()).collect();
        lanes.sort_by_key(|l| l.lane);

        if lanes.is_empty() {
            anyhow::bail!("speculative tournament produced no lane results");
        }

        let mut winner_idx = lanes
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| {
                a.score
                    .partial_cmp(&b.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(i, _)| i)
            .unwrap_or(0);

        // Consumer 3: When >= 2 non-error lanes share the top verification tier and sit
        // within a close heuristic band (<= 0.15), consult the calibrated decision adapter
        // to break the tie. On abstention or adapter unavailability, keep the heuristic winner.
        if self.decision.is_enabled() && lanes.len() >= 2 {
            let best_score = lanes[winner_idx].score;
            let best_verified = lanes[winner_idx].verified_pass;
            let tied_indices: Vec<usize> = lanes
                .iter()
                .enumerate()
                .filter(|(_, l)| {
                    l.status != "error"
                        && l.verified_pass == best_verified
                        && (best_score - l.score).abs() <= 0.15
                })
                .map(|(i, _)| i)
                .collect();
            if tied_indices.len() >= 2 {
                let tied_refs: Vec<&SpeculateLaneResult> =
                    tied_indices.iter().map(|&i| &lanes[i]).collect();
                if let Some((picked_pos, decision_id)) =
                    self.decision.break_speculate_tie(prompt, &tied_refs).await
                {
                    if let Some(&picked_idx) = tied_indices.get(picked_pos) {
                        winner_idx = picked_idx;
                        lanes[winner_idx].reason = format!(
                            "{} (decision-harness tie-break: {})",
                            lanes[winner_idx].reason, decision_id
                        );
                    }
                }
            }
        }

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

    /// Apply a speculative branch's unified diff through `EffectEngine` with full scope path
    /// enforcement (including every diff target file), a pre-apply git checkpoint, and
    /// SHA-256 hash-chained audit logging.
    pub async fn apply_speculate_branch(
        &self,
        session_id: Option<&str>,
        repo_dir: Option<&str>,
        diff: &str,
        scope_id: Option<&str>,
        verified_pass: bool,
    ) -> Result<SpeculateApplyResult> {
        let trimmed_diff = diff.trim();
        if trimmed_diff.is_empty() {
            anyhow::bail!("speculative branch diff is empty");
        }
        let extracted =
            extract_unified_diff(trimmed_diff).unwrap_or_else(|| trimmed_diff.to_string());
        let target_files = extract_diff_target_paths(&extracted);
        if target_files.is_empty() {
            anyhow::bail!(
                "speculative branch diff does not contain valid unified diff file headers"
            );
        }

        let target_repo = repo_dir
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|r| resolve_tool_path(&self.config.cwd, r))
            .unwrap_or_else(|| resolve_tool_path(&self.config.cwd, "."));
        let active_scope = if scope_id.is_some() {
            self.resolve_scope_sync(scope_id)?
        } else {
            self.resolve_scope(session_id).await?
        };

        let audit_sid = session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("speculate");

        if let Err(e) = enforce_scope_path_for_def(active_scope.as_ref(), &target_repo) {
            let _ = self.effects.record_custom_audit(
                audit_sid,
                "speculate_apply",
                &format!("Blocked speculative apply on {}", target_repo.display()),
                "scope_denied",
                false,
                &e.to_string(),
            );
            return Err(e);
        }
        for rel in &target_files {
            let full = if rel.is_absolute() {
                rel.clone()
            } else {
                target_repo.join(rel)
            };
            if let Err(e) = enforce_scope_path_for_def(active_scope.as_ref(), &full) {
                let _ = self.effects.record_custom_audit(
                    audit_sid,
                    "speculate_apply",
                    &format!("Blocked speculative apply touching {}", full.display()),
                    "scope_denied",
                    false,
                    &e.to_string(),
                );
                return Err(e);
            }
        }

        let cp_mgr = CheckpointManager::new(target_repo.clone());
        let cp_sid = audit_sid.to_string();
        let cp_turn = format!(
            "speculate-{}-{}",
            Utc::now().format("%Y%m%d%H%M%S"),
            &Uuid::new_v4().to_string()[..6]
        );
        let checkpoint_ref = tokio::task::spawn_blocking(move || {
            cp_mgr.create_checkpoint(&cp_sid, &cp_turn, "pre-speculate-apply")
        })
        .await
        .ok()
        .and_then(|r| r.ok())
        .flatten()
        .map(|c| c.ref_name);

        let repo_str = target_repo.to_string_lossy().to_string();
        let req = EffectRequest::ApplyVerifiedDiff {
            repo_dir: repo_str.clone(),
            diff: extracted,
            verified_badge: verified_pass,
        };
        let outcome = self
            .effects
            .execute(audit_sid, &req, "speculate_apply")
            .await;

        Ok(SpeculateApplyResult {
            ok: outcome.ok,
            status: outcome.status,
            output: self.scrub(&outcome.output),
            audit_id: outcome.audit_id,
            repo_dir: repo_str,
            files_touched: target_files
                .into_iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect(),
            checkpoint_ref,
        })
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

    pub async fn active_harness_mode(&self) -> HarnessMode {
        *self.live_harness_mode.read().await
    }

    pub async fn set_harness_mode(&self, mode: HarnessMode) {
        *self.live_harness_mode.write().await = mode;
    }

    pub async fn is_minimal_harness_for(&self, profile: &tool_adapt::ModelProfile) -> bool {
        self.active_harness_mode().await.is_minimal_for(profile)
    }

    pub(crate) fn model_favorites_path(&self) -> PathBuf {
        ModestyConfig::expand_path(&self.config.data_dir).join("model_favorites.json")
    }

    pub fn favorite_models(&self) -> Vec<String> {
        let path = self.model_favorites_path();
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Vec::new();
        };
        serde_json::from_str::<Vec<String>>(&raw)
            .unwrap_or_default()
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }

    pub fn save_favorite_models(&self, favs: &[String]) -> Result<Vec<String>> {
        let mut dedup: Vec<String> = Vec::new();
        for f in favs {
            let t = f.trim();
            if !t.is_empty() && !dedup.iter().any(|x| x.eq_ignore_ascii_case(t)) {
                dedup.push(t.to_string());
            }
        }
        let path = self.model_favorites_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension(format!("json.tmp.{}", Uuid::new_v4()));
        std::fs::write(&tmp, serde_json::to_string_pretty(&dedup)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(dedup)
    }

    pub fn toggle_favorite_model(
        &self,
        model_id: &str,
        force_state: Option<bool>,
    ) -> Result<(bool, Vec<String>)> {
        let target = model_id.trim();
        if target.is_empty() {
            anyhow::bail!("model id cannot be empty");
        }
        let mut favs = self.favorite_models();
        let existing_idx = favs.iter().position(|x| x.eq_ignore_ascii_case(target));
        let now_fav = match force_state {
            Some(true) => {
                if existing_idx.is_none() {
                    favs.insert(0, target.to_string());
                }
                true
            }
            Some(false) => {
                if let Some(idx) = existing_idx {
                    favs.remove(idx);
                }
                false
            }
            None => {
                if let Some(idx) = existing_idx {
                    favs.remove(idx);
                    false
                } else {
                    favs.insert(0, target.to_string());
                    true
                }
            }
        };
        let saved = self.save_favorite_models(&favs)?;
        Ok((now_fav, saved))
    }

    pub async fn list_models(&self) -> Vec<ModelInfo> {
        let cur = self.active_model().await;
        let mut models = self.basalt.fetch_models(&cur).await;
        models.retain(|m| !self.config.is_model_hidden(&m.id));
        // Ensure any starred favorite model is always present in the list
        for fav in self.favorite_models() {
            if self.config.is_model_hidden(&fav) {
                continue;
            }
            if !models.iter().any(|m| m.id.eq_ignore_ascii_case(&fav)) {
                let lower = fav.to_ascii_lowercase();
                let (provider, owned_by, note) = if lower.starts_with("nous/") {
                    ("nous", "nous", "★ Favorite · Nous Portal")
                } else if lower.starts_with("openrouter/") {
                    ("openrouter", "openrouter", "★ Favorite · OpenRouter")
                } else if lower.starts_with("gemini/") {
                    ("gemini", "gemini", "★ Favorite · Google Gemini")
                } else {
                    ("local", "basalt", "★ Favorite · Local GPU")
                };
                models.push(ModelInfo {
                    id: fav,
                    owned_by: owned_by.to_string(),
                    max_model_len: None,
                    loaded: true,
                    provider: Some(provider.to_string()),
                    note: Some(note.to_string()),
                });
            }
        }
        models
    }

    pub async fn list_catalog_models(&self, query: Option<&str>) -> Vec<ModelInfo> {
        let cur = self.active_model().await;
        let mut models = self.basalt.fetch_catalog_models(&cur, query).await;
        models.retain(|m| !self.config.is_model_hidden(&m.id));
        if query.map(str::trim).unwrap_or("").is_empty() {
            for fav in self.favorite_models() {
                if self.config.is_model_hidden(&fav) {
                    continue;
                }
                if !models.iter().any(|m| m.id.eq_ignore_ascii_case(&fav)) {
                    let lower = fav.to_ascii_lowercase();
                    let provider = if lower.starts_with("nous/") {
                        "nous"
                    } else if lower.starts_with("openrouter/") {
                        "openrouter"
                    } else if lower.starts_with("gemini/") {
                        "gemini"
                    } else {
                        "local"
                    };
                    models.push(ModelInfo {
                        id: fav,
                        owned_by: provider.to_string(),
                        max_model_len: None,
                        loaded: true,
                        provider: Some(provider.to_string()),
                        note: Some("★ Favorite".to_string()),
                    });
                }
            }
        }
        models
    }

    pub fn scrub(&self, text: &str) -> String {
        self.redactor
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .scrub(text)
    }

    pub async fn sync_redactor(&self) {
        let (fresh, search_keys, router_keys) = {
            let v = self.vault.read().await;
            (
                v.redactor(),
                extract_search_keys_from_vault(&v),
                extract_router_keys_from_vault(&v),
            )
        };
        if let Ok(mut guard) = self.redactor.write() {
            *guard = fresh;
            // MOD-50 section 5: keep env-resolved router keys registered with the redactor.
            for k in [
                router_keys.gemini.as_deref(),
                router_keys.openrouter.as_deref(),
                router_keys.nous.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                guard.add_literal(k);
            }
        }
        self.effects.set_search_keys(search_keys);
        self.basalt.set_router_keys(router_keys);
        let mtime = std::fs::metadata(self.data_dir_path().join("vault.enc"))
            .ok()
            .and_then(|m| m.modified().ok());
        *self.vault_mtime.lock().await = mtime;
    }

    pub fn data_dir_path(&self) -> PathBuf {
        ModestyConfig::expand_path(&self.config.data_dir)
    }

    pub async fn create_session(&self) -> String {
        self.create_session_with_origin(None).await
    }

    pub async fn create_session_with_origin(&self, origin: Option<&str>) -> String {
        self.sessions
            .create_session_with_origin("New session", origin)
            .await
            .unwrap_or_else(|_| Uuid::new_v4().to_string())
    }

    pub(crate) fn vault_uses_passphrase_mode(
        &self,
        vault_path: &Path,
        current_vault_debug: &str,
    ) -> bool {
        if current_vault_debug.contains("kdf: \"argon2id\"")
            || current_vault_debug.contains("kdf: \"memory\"")
        {
            return true;
        }
        if let Ok(raw) = std::fs::read_to_string(vault_path) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(kdf) = v.get("kdf").and_then(|k| k.as_str()) {
                    return kdf != "keyfile";
                }
            }
        }
        false
    }

    pub async fn reload_vault_from_disk(&self) {
        let dir = ModestyConfig::expand_path(&self.config.data_dir);
        let vault_path = dir.join("vault.enc");
        let current_mtime = std::fs::metadata(&vault_path)
            .ok()
            .and_then(|m| m.modified().ok());
        {
            let cached = self.vault_mtime.lock().await;
            if current_mtime.is_some() && *cached == current_mtime {
                return;
            }
        }
        // Preserve passphrase-unlocked mode instead of attempting to reopen with `master.key`
        // (which would create a spurious keyfile or fail/clobber an unlocked passphrase vault).
        let current_debug = {
            let guard = self.vault.read().await;
            format!("{:?}", *guard)
        };
        let stored_pw = self
            .vault_passphrase
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .clone()
            .or_else(|| {
                std::env::var("MODESTY_VAULT_PASSPHRASE")
                    .ok()
                    .filter(|s| !s.is_empty())
            });
        let is_passphrase_mode =
            stored_pw.is_some() || self.vault_uses_passphrase_mode(&vault_path, &current_debug);
        if is_passphrase_mode && stored_pw.is_none() {
            // Unlocked via passphrase without retained passphrase: keep current in-memory vault intact.
            *self.vault_mtime.lock().await = current_mtime;
            return;
        }

        let reopened = if let Some(ref pw) = stored_pw {
            SecretVault::open_or_create_auto(&dir, Some(pw.as_str()))
        } else {
            SecretVault::open_or_create_auto(&dir, None)
        };

        if let Ok(fresh) = reopened {
            let mut fresh_redactor = fresh.redactor();
            let search_keys = extract_search_keys_from_vault(&fresh);
            let router_keys = extract_router_keys_from_vault(&fresh);
            let resolved_local_api_key = self.config.api_key.as_deref().and_then(|raw| {
                if raw.trim().starts_with("secret://") {
                    resolve_secret_handle(&fresh, raw)
                } else {
                    Some(raw.trim().to_string()).filter(|s| !s.is_empty())
                }
            });
            for k in [
                router_keys.gemini.as_deref(),
                router_keys.openrouter.as_deref(),
                router_keys.nous.as_deref(),
                resolved_local_api_key.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                fresh_redactor.add_literal(k);
            }
            {
                let mut guard = self.vault.write().await;
                *guard = fresh;
            }
            {
                let mut rg = self.redactor.write().unwrap_or_else(|e| e.into_inner());
                *rg = fresh_redactor;
            }
            self.effects.set_search_keys(search_keys);
            self.basalt.set_local_api_key(resolved_local_api_key);
            self.basalt.set_router_keys(router_keys);
            *self.vault_mtime.lock().await = current_mtime;
        }
    }

    pub fn plugins_dir(&self) -> PathBuf {
        ModestyConfig::expand_path(&self.config.data_dir).join("plugins")
    }

    pub fn connectors_scripts_dir(&self) -> PathBuf {
        if let Ok(repo) = std::env::var("MODESTY_REPO_DIR") {
            let candidate = PathBuf::from(repo).join("scripts").join("connectors");
            if candidate.is_dir() {
                return candidate;
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            for ancestor in exe.ancestors().skip(1).take(4) {
                let candidate = ancestor.join("scripts").join("connectors");
                if candidate.is_dir() {
                    return candidate;
                }
            }
        }
        dirs::home_dir()
            .map(|h| h.join("modesty").join("scripts").join("connectors"))
            .unwrap_or_else(|| PathBuf::from("scripts/connectors"))
    }

    /// Upsert a plugin manifest in memory and immediately connect (or disconnect if disabled)
    /// without holding `plugins` or `vault` locks across MCP handshakes.
    pub async fn upsert_and_connect_plugin(
        &self,
        manifest: modesty_plugins::PluginManifest,
    ) -> Result<usize, String> {
        let name = manifest.name.clone();
        let enabled = manifest.enabled;
        let old_client = {
            let mut reg = self.plugins.lock().await;
            let old = reg.disconnect_plugin(&name);
            reg.register_manifest(manifest.clone());
            if !enabled {
                reg.clear_error(&name);
            }
            old
        };
        if let Some(c) = old_client {
            c.lock().await.shutdown().await;
        }
        if !enabled {
            return Ok(0);
        }

        self.reload_vault_from_disk().await;
        let prepared = {
            let vault_guard = self.vault.read().await;
            PluginRegistry::prepare_manifest_env_or_headers(&manifest, &vault_guard)
        };
        let (m, resolved) = match prepared {
            Ok(pair) => pair,
            Err(err) => {
                let mut reg = self.plugins.lock().await;
                reg.record_error(&name, &err);
                return Err(err);
            }
        };

        let (_, res) = PluginRegistry::connect_prepared(m, resolved).await;
        match res {
            Ok((client, tools)) => {
                let mut reg = self.plugins.lock().await;
                let count = reg.register_connected(name, client, tools);
                Ok(count)
            }
            Err(err) => {
                let mut reg = self.plugins.lock().await;
                reg.record_error(&name, &err);
                Err(err)
            }
        }
    }

    /// Disconnect (and optionally remove) a plugin cleanly, dropping the registry lock
    /// before shutting down the child process.
    pub async fn disconnect_plugin_live(&self, name: &str, remove_manifest: bool) -> bool {
        let old_client = {
            let mut reg = self.plugins.lock().await;
            if remove_manifest {
                reg.remove_plugin(name)
            } else {
                reg.clear_error(name);
                reg.disconnect_plugin(name)
            }
        };
        if let Some(c) = old_client {
            c.lock().await.shutdown().await;
            true
        } else {
            false
        }
    }

    /// Test a plugin manifest (handshake + tools/list) without mutating the live registry.
    pub async fn test_plugin_manifest(
        &self,
        manifest: &modesty_plugins::PluginManifest,
    ) -> Result<Vec<modesty_plugins::PluginToolDef>, String> {
        self.reload_vault_from_disk().await;
        let (m, resolved) = {
            let vault_guard = self.vault.read().await;
            PluginRegistry::prepare_manifest_env_or_headers(manifest, &vault_guard)?
        };
        PluginRegistry::test_manifest_connection(&m, &resolved).await
    }

    /// Reload all manifests from `<data_dir>/plugins` and reconnect enabled plugins concurrently.
    pub async fn reload_all_plugins_from_disk(&self) -> Vec<(String, Result<usize, String>)> {
        let plugins_dir = self.plugins_dir();
        let manifests = PluginRegistry::load_manifests_from_dir(&plugins_dir).unwrap_or_default();

        // Detach existing clients so we can shut them down outside the lock.
        let old_clients = {
            let mut reg = self.plugins.lock().await;
            let names: Vec<String> = reg.list_manifests().into_iter().map(|m| m.name).collect();
            let mut detached = Vec::new();
            for n in names {
                if let Some(c) = reg.remove_plugin(&n) {
                    detached.push(c);
                }
            }
            reg.replace_manifests(manifests);
            detached
        };
        for c in old_clients {
            c.lock().await.shutdown().await;
        }

        self.reload_vault_from_disk().await;
        let (ready, mut results) = {
            let reg = self.plugins.lock().await;
            let vault_guard = self.vault.read().await;
            reg.prepare_enabled_connections(&vault_guard)
        };
        {
            let mut reg = self.plugins.lock().await;
            for (name, res) in &results {
                if let Err(err) = res {
                    if err != "disabled" {
                        reg.record_error(name, err);
                    }
                }
            }
        }
        let mut join_set = tokio::task::JoinSet::new();
        for (m, resolved) in ready {
            join_set.spawn(PluginRegistry::connect_prepared(m, resolved));
        }
        while let Some(joined) = join_set.join_next().await {
            if let Ok((name, res)) = joined {
                let mut reg = self.plugins.lock().await;
                match res {
                    Ok((client, tools)) => {
                        let count = reg.register_connected(name.clone(), client, tools);
                        results.push((name, Ok(count)));
                    }
                    Err(err) => {
                        reg.record_error(&name, &err);
                        results.push((name, Err(err)));
                    }
                }
            }
        }
        results
    }
}

pub(crate) fn extract_file_attach_path(tc: &ToolCall) -> Option<(String, Option<String>)> {
    let args: serde_json::Value = serde_json::from_str(&tc.arguments).ok()?;
    let path = args.get("path").and_then(|v| v.as_str())?.to_string();
    if path.is_empty() {
        return None;
    }
    let label = args
        .get("label")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    Some((path, label))
}
