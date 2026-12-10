//! Modesty core runtime — Basalt-native agent harness.
//!
//! Basalt TIR v4 (`kernel_merge`), SSE streaming, TIR event parsing,
//! SQLite+FTS5 session store, and after-effects / plugins / RSI orchestration.

pub mod bg_tasks;
pub mod checkpoints;
pub mod config;
pub mod decision;
pub mod desk;
pub mod updates;
pub use modesty_llm::events;
pub mod history;
pub use modesty_jobs as jobs;
pub use modesty_llm as llm;
pub mod melange;
pub mod memory;
pub mod parallel_tools;
pub mod peers;
pub mod personas;
pub mod runtime;
pub mod scopes;
pub mod senses;
pub mod sites;
pub mod store;
pub mod subagents;
pub use modesty_llm::tool_adapt;
pub mod tools_builtin;

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "harness_tests.rs"]
mod harness_iteration_tests;

pub use bg_tasks::{BackgroundTaskInfo, BackgroundTaskManager, BackgroundTaskOutput};
pub use checkpoints::{CheckpointInfo, CheckpointManager, CheckpointRestoreResult};
pub use config::{
    extract_router_keys_from_vault, extract_search_keys_from_vault, resolve_secret_handle,
    HarnessMode, ModelInfo, ModestyConfig, RouterApiKeys, ThinkingLevel,
};
pub use decision::{
    DecisionCandidate, DecisionClient, DecisionOutcome, DecisionPriority, DecisionRecord,
    SentinelTriageVerdict, TurnRouteVerdict,
};
pub use desk::{
    extract_unified_diff, load_morning_desk, score_speculate_lane, toggle_frontier_queue_item,
    FrontierQueueItem, MorningDeskSnapshot, NewSentinelCase, ProposalItem, SentinelCase,
    SpeculateApplyResult, SpeculateEvent, SpeculateLaneResult, SpeculateOptions,
};
pub use events::{
    AskUserResponse, BasaltStatus, GoalLogEntry, GoalState, PlanState, PlanStep, StreamEvent,
    TirEventParser, TodoItem,
};
pub use history::{
    clean_generated_session_title, extract_live_html_draft, fold_completed_turns_history,
    fold_completed_turns_history_with_stats, fold_completed_turns_history_with_todos,
    sanitize_tool_call_history, strip_completed_turns_ephemera,
};
pub use llm::{
    is_context_overflow_error, is_context_overflow_text, BasaltClient, BasaltRequestOptions,
    BoxFuture, LlmClientConfig, LlmError, LlmTransport, ToolCall, TurnCompletion,
};
pub use memory::{
    load_repo_rules, offload_large_tool_output, parse_skill_frontmatter, HindsightClient,
    HindsightStatus, MemorySnapshot, SkillEntry, SkillRegistry,
};
pub use parallel_tools::{
    BatchCallDescriptor, BatchConflict, BatchExecutionReport, CallSlotOutcome, ToolBatchWave,
    ToolMutability,
};
pub use personas::{persona_by_name, persona_names, Persona};
pub use runtime::{annotate_plugin_tool_read_only, ModestyRuntime, RuntimeMilestoneEffector};
pub(crate) use scopes::resolve_tool_path;
pub use scopes::{
    enforce_scope_path_for_def, enforce_scope_plugin_for_def, extract_diff_target_paths,
    is_verification_command, resolve_path_for_scope, should_record_rsi_for_scope, ScopeDefinition,
    ScopesFile,
};
pub use senses::{
    scrub_leaked_self_narration, BodySnapshot, ChronoceptionConfig, ChronoceptionEngine,
    DashboardRollup, DiskReading, GpuReading, HeartbeatMode, LoadReading, MemoryReading,
    NativeHardwareSnapshot, NetworkReading, ProprioceptionConfig, ProprioceptionEngine,
    RuntimeBodyState, SenseHub, TurnSensePrologue,
};
pub use sites::{
    AdoptSiteRequest, CreateSiteRequest, LiveServeRoute, RouteMode, SiteExposure, SiteKind,
    SiteLogsResult, SiteProcessState, SiteProcessStatus, SiteRecord, SiteSource, SiteView,
    SitesSnapshot, TailscaleHostStatus, TailscaleSitesManager, UpdateSiteRequest,
};
pub use store::{normalize_session_origin, ChatMessage, SessionStore, SessionSummary};
pub use subagents::{
    filter_tools_for_subagent, filter_tools_for_subagent_with_allowlist,
    resolve_subagent_persona_prompt, subagent_is_read_only, SubagentControl, SubagentDetail,
    SubagentInfo, SubagentLiveEvent, SubagentManager, SubagentSpawnRequest, SubagentSteeringMsg,
    SubagentSummaryCounts, SubagentTraceEvent, SUBAGENT_MAX_CONCURRENT, SUBAGENT_MAX_DEPTH,
};
pub use tool_adapt::{ModelFamily, ModelProfile, ProviderKind};
pub use tools_builtin::{BuiltinToolExecutor, ToolExecutionContext};

pub use updates::{
    current_desktop_platform, current_server_platform, evaluate_update_check,
    find_matching_release, is_newer_version, load_manifest, normalize_channel, normalize_platform,
    platform_candidates, publish_release, resolve_registered_artifact, save_manifest, sha256_bytes,
    sha256_file, validate_segment, verify_sha256_file, LatestReleaseInfo, PublishReleaseInput,
    ReleaseArtifact, UpdateCheckRequest, UpdateCheckResponse, UpdatesManifest,
    DEFAULT_UPDATE_CHANNEL, UPDATES_SCHEMA_VERSION,
};
