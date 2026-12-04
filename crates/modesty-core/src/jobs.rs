//! Durable long-running jobs (brief: `docs/long-running-tasks-brief.md`).
//!
//! Design invariants (settled decisions, brief §3 + §5 amendments):
//! - The append-only journal (`events` + `narrative` tables in `jobs.db`,
//!   SQLite WAL) is the ONLY source of truth. The job record is a derived
//!   cache that can be rebuilt from the journal at any time; checkpoints are
//!   hints validated against the journal tail before use.
//! - Every executor write is fenced by a lease epoch. A stalled owner whose
//!   lease was taken over can no longer write (fencing token, amendment 5.1).
//! - Side-effecting steps carry stable idempotency keys (`job_id:step_id`)
//!   presented to downstream sinks; recovery verifies the effect in the world
//!   before deciding to re-execute. Unsafe steps are never silently re-run.
//! - The worker may only flip a `passes` field: verification results can only
//!   be journaled by an actor with the Verifier role (amendment 5.3).
//! - Jobs pin model weights / quantization / loop config / engine build /
//!   plan schema at creation. A version change across resume invalidates KV
//!   checkpoint hints and blocks until explicitly re-pinned (amendment 5.4).
//! - Narrative entries are stored verbatim and never summarized; only a
//!   bounded hot tier is surfaced for context (amendment 5.5). Entries can be
//!   superseded (append-only storage, superseding semantics, amendment 5.6).
//! - Budgets are denominated in steps, wall-clock, and loop-passes
//!   (amendment 5.7), never tokens alone.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::ScopesFile;

pub const JOB_SCHEMA_VERSION: i64 = 1;
pub const PLAN_SCHEMA_VERSION: u32 = 1;
/// Hard bound on narrative entries per job. Overflow parks the job and is
/// reported; entries are never silently dropped (brief §3).
pub const MAX_NARRATIVE_ENTRIES: i64 = 500;
/// Default lease TTL for a job executor.
pub const DEFAULT_LEASE_TTL_MS: i64 = 30_000;
/// Advisory sub-horizon (minutes): plans estimating longer than this without
/// decomposition get a `decomposition_advisory` journal event (amendment 5.2).
pub const SUB_HORIZON_MINUTES: u64 = 60;

// ---------------------------------------------------------------------------
// Actors and fencing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorRole {
    Worker,
    Verifier,
    Scheduler,
    Human,
    System,
    Subagent,
}

impl ActorRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            ActorRole::Worker => "worker",
            ActorRole::Verifier => "verifier",
            ActorRole::Scheduler => "scheduler",
            ActorRole::Human => "human",
            ActorRole::System => "system",
            ActorRole::Subagent => "subagent",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "worker" => Some(ActorRole::Worker),
            "verifier" => Some(ActorRole::Verifier),
            "scheduler" => Some(ActorRole::Scheduler),
            "human" => Some(ActorRole::Human),
            "system" => Some(ActorRole::System),
            "subagent" => Some(ActorRole::Subagent),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Actor {
    pub id: String,
    pub role: ActorRole,
}

impl Actor {
    pub fn new(id: impl Into<String>, role: ActorRole) -> Self {
        Self {
            id: id.into(),
            role,
        }
    }
}

/// Fencing token presented on every executor write. The journal rejects a
/// write whose (owner, epoch) does not match the current lease row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fence {
    pub owner: String,
    pub epoch: i64,
}

/// Which actor roles may append a given event kind. This is the verifier
/// isolation boundary: a Worker can never journal a verification result, an
/// approval, or a handoff return, no matter what it claims.
fn kind_allowed_roles(kind: &str) -> Option<&'static [ActorRole]> {
    use ActorRole::*;
    Some(match kind {
        "verification_result" => &[Verifier],
        "approval_granted" | "approval_denied" => &[Human],
        "control_set" => &[Human, System, Scheduler],
        "handoff_returned" => &[Subagent, System],
        "scheduler_heartbeat" => &[Scheduler, System],
        _ => return None, // unrestricted kinds: any role may append
    })
}

// ---------------------------------------------------------------------------
// Plan model (strict JSON artifacts; amendment 5.7)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionPin {
    pub weights_id: String,
    pub quantization: String,
    pub loop_config: String,
    pub engine_build: String,
    pub plan_schema: u32,
}

impl VersionPin {
    /// Pin for the code in this binary. Weights / loop config default to
    /// "unknown" and are supplied by the caller when known; an "unknown"
    /// field never silently matches a known one on resume.
    pub fn current(engine_build: &str, weights_id: &str, loop_config: &str, quantization: &str) -> Self {
        Self {
            weights_id: weights_id.to_string(),
            quantization: quantization.to_string(),
            loop_config: loop_config.to_string(),
            engine_build: engine_build.to_string(),
            plan_schema: PLAN_SCHEMA_VERSION,
        }
    }

    /// Names of fields that differ from `other` (empty = identical pin).
    pub fn diff_fields(&self, other: &VersionPin) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.weights_id != other.weights_id {
            out.push("weights_id");
        }
        if self.quantization != other.quantization {
            out.push("quantization");
        }
        if self.loop_config != other.loop_config {
            out.push("loop_config");
        }
        if self.engine_build != other.engine_build {
            out.push("engine_build");
        }
        if self.plan_schema != other.plan_schema {
            out.push("plan_schema");
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Budget {
    pub max_steps: u32,
    pub max_wall_secs: u64,
    /// Budget denominated in loop-passes (recurrent depth applications),
    /// not tokens (amendment 5.7).
    pub max_loop_passes: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            max_steps: 1_000,
            max_wall_secs: 8 * 3_600,
            max_loop_passes: 1_000_000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StepClass {
    #[default]
    Plain,
    SideEffecting,
    ConfirmFirst,
    Speculable,
    Verify,
    Handoff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Idempotency {
    /// The sink honors idempotency keys and dedupes on them.
    Keyed,
    /// The effect leaves a checkable done-marker trace in the world.
    DoneMarker,
    /// No protection: a crash mid-step blocks resume instead of re-running.
    #[default]
    Unsafe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExpirePolicy {
    /// Continue to the next step when a handoff never returns.
    #[default]
    Continue,
    /// Fail the job when a handoff never returns.
    FailJob,
    /// Retry the handoff once, then continue.
    RetryOnce,
}

/// World-state expectation checked by the verifier (never by the worker).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExpectSpec {
    /// File path relative to the job workdir.
    pub file: String,
    #[serde(default)]
    pub exists: bool,
    #[serde(default)]
    pub contains: Option<String>,
    #[serde(default)]
    pub equals: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepAction {
    Noop,
    SleepMs { ms: u64 },
    /// Keyed sink: appends `record` unless the idempotency key is already
    /// present in the file (models a downstream sink honoring keys).
    AppendRecord { path: String, record: String },
    /// Non-deduping sink: appends unconditionally, but the effect drops a
    /// done-marker sidecar so recovery can detect it happened.
    AppendRaw { path: String, record: String },
    WriteFile { path: String, content: String },
    Shell { command: String },
    Fail { message: String },
}

impl StepAction {
    /// True if the action mutates durable world state.
    pub fn is_side_effecting(&self) -> bool {
        matches!(
            self,
            StepAction::AppendRecord { .. }
                | StepAction::AppendRaw { .. }
                | StepAction::WriteFile { .. }
                | StepAction::Shell { .. }
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepSpec {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub class: StepClass,
    #[serde(default)]
    pub idempotency: Idempotency,
    pub action: StepAction,
    /// Loop-pass cost charged to the budget when this step completes.
    #[serde(default)]
    pub loop_passes: u64,
    #[serde(default)]
    pub est_ms: u64,
    /// Verify steps only: expectation the verifier checks against the world.
    #[serde(default)]
    pub expect: Option<ExpectSpec>,
    /// Handoff steps only: identity of the subagent worker lane.
    #[serde(default)]
    pub worker: String,
    /// Handoff steps only: time the subagent gets before expiry.
    #[serde(default)]
    pub handoff_ttl_ms: Option<i64>,
    #[serde(default)]
    pub on_expire: ExpirePolicy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobPlan {
    pub schema: u32,
    pub goal: String,
    #[serde(default = "default_scope")]
    pub scope: String,
    /// Working directory for step actions (absolute, or relative to the
    /// store's workdir root at run time).
    #[serde(default)]
    pub workdir: String,
    pub steps: Vec<StepSpec>,
    #[serde(default)]
    pub budget: Budget,
    pub pin: VersionPin,
    #[serde(default)]
    pub est_minutes: u64,
}

fn default_scope() -> String {
    "default".to_string()
}

impl JobPlan {
    pub fn validate(&self) -> Result<()> {
        if self.schema != PLAN_SCHEMA_VERSION {
            anyhow::bail!(
                "unsupported plan schema {} (this build understands {})",
                self.schema,
                PLAN_SCHEMA_VERSION
            );
        }
        if self.pin.plan_schema != self.schema {
            anyhow::bail!("plan pin plan_schema {} does not match plan schema {}", self.pin.plan_schema, self.schema);
        }
        if self.steps.is_empty() {
            anyhow::bail!("plan has no steps");
        }
        let mut seen = HashSet::new();
        for (i, step) in self.steps.iter().enumerate() {
            if step.id.trim().is_empty() {
                anyhow::bail!("step {i} has an empty id");
            }
            if !seen.insert(step.id.clone()) {
                anyhow::bail!("duplicate step id '{}'", step.id);
            }
            match step.class {
                StepClass::Verify => {
                    if i != self.steps.len() - 1 {
                        anyhow::bail!("verify step '{}' must be the final step", step.id);
                    }
                    if step.expect.is_none() {
                        anyhow::bail!("verify step '{}' has no expect spec", step.id);
                    }
                }
                StepClass::Speculable => {
                    // Speculable = read-only / revocable only (amendment 5.8).
                    if step.action.is_side_effecting() {
                        anyhow::bail!(
                            "speculable step '{}' uses a side-effecting action; speculable steps must be read-only/revocable",
                            step.id
                        );
                    }
                }
                StepClass::SideEffecting | StepClass::ConfirmFirst => {
                    match (&step.action, step.idempotency) {
                        (StepAction::AppendRecord { .. }, Idempotency::Keyed) => {}
                        (StepAction::AppendRecord { .. }, other) => {
                            anyhow::bail!(
                                "step '{}': AppendRecord is a keyed sink and requires idempotency=keyed (got {other:?})",
                                step.id
                            )
                        }
                        (StepAction::AppendRaw { .. }, Idempotency::DoneMarker) => {}
                        (StepAction::AppendRaw { .. }, other) => {
                            anyhow::bail!(
                                "step '{}': AppendRaw requires idempotency=done_marker (got {other:?})",
                                step.id
                            )
                        }
                        (StepAction::WriteFile { .. }, Idempotency::Unsafe) => {
                            anyhow::bail!(
                                "step '{}': WriteFile must declare keyed or done_marker idempotency",
                                step.id
                            )
                        }
                        (StepAction::Shell { .. }, Idempotency::Keyed) => {
                            anyhow::bail!(
                                "step '{}': a shell step cannot claim keyed idempotency (no sink honors the key)",
                                step.id
                            )
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            if step.class == StepClass::Handoff && step.handoff_ttl_ms.unwrap_or(0) <= 0 {
                anyhow::bail!("handoff step '{}' needs a positive handoff_ttl_ms", step.id);
            }
        }
        Ok(())
    }

    pub fn step(&self, id: &str) -> Option<&StepSpec> {
        self.steps.iter().find(|s| s.id == id)
    }
}

// ---------------------------------------------------------------------------
// Journal events and derived state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalEvent {
    pub seq: i64,
    pub job_id: String,
    pub ts_ms: i64,
    pub actor_id: String,
    pub role: String,
    pub kind: String,
    pub payload: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Control {
    Run,
    Pause,
    StopAtCheckpoint,
    Kill,
}

impl Default for Control {
    fn default() -> Self {
        Control::Run
    }
}

impl Control {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "run" => Some(Control::Run),
            "pause" => Some(Control::Pause),
            "stop" | "stop_at_checkpoint" => Some(Control::StopAtCheckpoint),
            "kill" => Some(Control::Kill),
            _ => None,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Control::Run => "run",
            Control::Pause => "pause",
            Control::StopAtCheckpoint => "stop_at_checkpoint",
            Control::Kill => "kill",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Pending,
    Started,
    EffectIntent,
    Done,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct StepState {
    pub id: String,
    pub status: StepStatus,
    pub attempts: u32,
    pub recovered: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Pending,
    Running,
    Paused,
    Stopped,
    AwaitingApproval,
    AwaitingVerification,
    AwaitingHandoff,
    Blocked,
    Completed,
    Failed,
    Killed,
    BudgetParked,
    NeedsAttention,
}

impl JobStatus {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            JobStatus::Completed
                | JobStatus::Failed
                | JobStatus::Killed
                | JobStatus::Stopped
                | JobStatus::BudgetParked
                | JobStatus::NeedsAttention
        )
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct JobState {
    pub job_id: String,
    pub plan: JobPlan,
    pub status: JobStatus,
    pub control: Control,
    pub steps: Vec<StepState>,
    /// Index of the first step that is not Done (None = all done).
    pub current_step: Option<usize>,
    pub loop_passes_used: u64,
    pub steps_done: u32,
    pub created_ms: i64,
    pub last_seq: i64,
    pub approvals: Vec<String>,
    pub denied: Vec<String>,
    pub verification_passes: Option<bool>,
    pub has_completion_report: bool,
    pub block_reason: Option<String>,
}

/// Fold the journal into job state. This is the ONLY way state is derived;
/// the stored job record is a cache of this function's output.
pub fn fold_state(job_id: &str, plan: &JobPlan, events: &[JournalEvent]) -> JobState {
    let mut steps: Vec<StepState> = plan
        .steps
        .iter()
        .map(|s| StepState {
            id: s.id.clone(),
            status: StepStatus::Pending,
            attempts: 0,
            recovered: false,
        })
        .collect();
    let step_idx: HashMap<&str, usize> = plan
        .steps
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id.as_str(), i))
        .collect();
    let mut control = Control::Run;
    let mut loop_passes_used: u64 = 0;
    let mut approvals: Vec<String> = Vec::new();
    let mut denied: Vec<String> = Vec::new();
    let mut verification_passes: Option<bool> = None;
    let mut has_completed = false;
    let mut has_failed = false;
    let mut has_killed = false;
    let mut has_stopped = false;
    let mut has_budget = false;
    let mut has_report = false;
    let mut block_reason: Option<String> = None;
    let mut needs_attention = false;
    let mut created_ms = events.first().map(|e| e.ts_ms).unwrap_or(0);
    let mut last_seq = 0;

    for ev in events {
        last_seq = ev.seq;
        let p = &ev.payload;
        let sid = p.get("step").and_then(|v| v.as_str());
        match ev.kind.as_str() {
            "job_created" => created_ms = ev.ts_ms,
            "control_set" => {
                if let Some(c) = p.get("control").and_then(|v| v.as_str()).and_then(Control::parse) {
                    control = c;
                }
            }
            "step_started" => {
                if let Some(&i) = sid.and_then(|s| step_idx.get(s)) {
                    steps[i].status = StepStatus::Started;
                    steps[i].attempts += 1;
                }
            }
            "step_effect_intent" => {
                if let Some(&i) = sid.and_then(|s| step_idx.get(s)) {
                    if steps[i].status != StepStatus::Done {
                        steps[i].status = StepStatus::EffectIntent;
                    }
                }
            }
            "step_completed" => {
                if let Some(&i) = sid.and_then(|s| step_idx.get(s)) {
                    steps[i].status = StepStatus::Done;
                    steps[i].recovered = p
                        .get("recovered")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                }
                loop_passes_used += p.get("loop_passes").and_then(|v| v.as_u64()).unwrap_or(0);
            }
            "step_failed" => {
                if let Some(&i) = sid.and_then(|s| step_idx.get(s)) {
                    steps[i].status = StepStatus::Failed;
                }
            }
            "step_skipped" => {
                if let Some(&i) = sid.and_then(|s| step_idx.get(s)) {
                    steps[i].status = StepStatus::Done;
                }
            }
            "approval_granted" => {
                if let Some(s) = sid {
                    if !approvals.iter().any(|a| a == s) {
                        approvals.push(s.to_string());
                    }
                }
            }
            "approval_denied" => {
                if let Some(s) = sid {
                    denied.push(s.to_string());
                }
                has_failed = true;
            }
            "verification_result" => {
                let passes = p.get("passes").and_then(|v| v.as_bool()).unwrap_or(false);
                verification_passes = Some(passes);
                if let Some(&i) = sid.and_then(|s| step_idx.get(s)) {
                    if passes {
                        steps[i].status = StepStatus::Done;
                    } else {
                        steps[i].status = StepStatus::Failed;
                        has_failed = true;
                    }
                }
            }
            "handoff_returned" => {
                // A late return (step already Done via expiry) is journaled
                // but must not resurrect or double-count the step.
                if let Some(&i) = sid.and_then(|s| step_idx.get(s)) {
                    if steps[i].status != StepStatus::Done {
                        steps[i].status = StepStatus::Done;
                        loop_passes_used +=
                            p.get("loop_passes").and_then(|v| v.as_u64()).unwrap_or(0);
                    }
                }
            }
            "handoff_expired" => {
                if p.get("policy").and_then(|v| v.as_str()) == Some("continue") {
                    if let Some(&i) = sid.and_then(|s| step_idx.get(s)) {
                        if steps[i].status != StepStatus::Done {
                            steps[i].status = StepStatus::Done;
                        }
                    }
                }
            }
            "job_completed" => has_completed = true,
            "completion_report" => has_report = true,
            "job_failed" => has_failed = true,
            "job_killed" => has_killed = true,
            "job_stopped" => has_stopped = true,
            "budget_exceeded" => has_budget = true,
            "unsafe_resume_blocked" => {
                needs_attention = true;
                block_reason = p
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
            }
            "version_mismatch" | "scope_revalidation_failed" => {
                block_reason = Some(ev.kind.clone());
            }
            "job_repinned" | "scope_revalidated" => {
                if block_reason.as_deref() == Some("version_mismatch")
                    || block_reason.as_deref() == Some("scope_revalidation_failed")
                {
                    block_reason = None;
                }
            }
            _ => {}
        }
    }

    let steps_done = steps.iter().filter(|s| s.status == StepStatus::Done).count() as u32;
    let current_step = steps.iter().position(|s| s.status != StepStatus::Done);

    let status = if has_killed {
        JobStatus::Killed
    } else if has_failed {
        JobStatus::Failed
    } else if has_completed {
        JobStatus::Completed
    } else if has_budget {
        JobStatus::BudgetParked
    } else if needs_attention {
        JobStatus::NeedsAttention
    } else if has_stopped {
        JobStatus::Stopped
    } else if block_reason.is_some() {
        JobStatus::Blocked
    } else if let Some(i) = current_step {
        let step = &plan.steps[i];
        match step.class {
            StepClass::ConfirmFirst if !approvals.iter().any(|a| a == &step.id) => {
                JobStatus::AwaitingApproval
            }
            StepClass::Verify if verification_passes.is_none() => JobStatus::AwaitingVerification,
            StepClass::Handoff
                if steps[i].status == StepStatus::Started
                    || steps[i].status == StepStatus::EffectIntent =>
            {
                JobStatus::AwaitingHandoff
            }
            _ => {
                if control == Control::Pause {
                    JobStatus::Paused
                } else if steps.iter().any(|s| s.status != StepStatus::Pending) {
                    JobStatus::Running
                } else {
                    JobStatus::Pending
                }
            }
        }
    } else if control == Control::Pause {
        JobStatus::Paused
    } else {
        JobStatus::Running
    };

    JobState {
        job_id: job_id.to_string(),
        plan: plan.clone(),
        status,
        control,
        steps,
        current_step,
        loop_passes_used,
        steps_done,
        created_ms,
        last_seq,
        approvals,
        denied,
        verification_passes,
        has_completion_report: has_report,
        block_reason,
    }
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Stable idempotency key for a step (amendment 5.1): identical across
/// crashes, resumes, and owners, so a sink can dedupe on it.
pub fn idem_key(job_id: &str, step_id: &str) -> String {
    format!("{job_id}:{step_id}")
}

// ---------------------------------------------------------------------------
// Job store: SQLite (WAL) journal + derived record cache
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NarrativeEntry {
    pub id: i64,
    pub job_id: String,
    pub ts_ms: i64,
    pub actor_id: String,
    /// decision | rejection | question | constraint | note
    pub kind: String,
    pub text: String,
    pub refs: Vec<String>,
    pub supersedes: Option<i64>,
    pub superseded_by: Option<i64>,
    /// Provenance: journal text is untrusted input on resume (amendment
    /// 5.10); entries record who wrote them and are never instructions.
    pub provenance: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Lease {
    pub job_id: String,
    pub owner: String,
    pub epoch: i64,
    pub heartbeat_ms: i64,
    pub expires_ms: i64,
    /// True when this acquisition took over from a previous (expired) owner.
    pub takeover: bool,
}

/// A checkpoint is a hint: derived state at a journal seq, plus an optional
/// engine KV reference. Valid only while its seq is consistent with the
/// journal tail and its version pin matches the job pin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvHint {
    pub kv_ref: String,
    pub pin: VersionPin,
}

#[derive(Debug, Clone, Serialize)]
pub struct Checkpoint {
    pub job_id: String,
    pub seq: i64,
    pub state_json: String,
    pub kv_hint: Option<KvHint>,
    pub created_ms: i64,
    pub invalidated: bool,
}

pub struct JobStore {
    conn: Mutex<Connection>,
    path: Option<PathBuf>,
}

impl JobStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            path: Some(path.to_path_buf()),
        })
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            path: None,
        })
    }

    /// Reopen a second handle to the same DB (heartbeat thread, scheduler).
    pub fn reopen(&self) -> Result<Option<JobStore>> {
        match &self.path {
            Some(p) => Ok(Some(JobStore::open(p)?)),
            None => Ok(None),
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn init_schema(conn: &Connection) -> Result<()> {
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        let _ = conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA busy_timeout = 5000;",
        );
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS events (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                job_id TEXT NOT NULL,
                ts_ms INTEGER NOT NULL,
                actor_id TEXT NOT NULL,
                role TEXT NOT NULL,
                kind TEXT NOT NULL,
                payload TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_events_job ON events(job_id, seq);
            CREATE TABLE IF NOT EXISTS narrative (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                job_id TEXT NOT NULL,
                ts_ms INTEGER NOT NULL,
                actor_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                text TEXT NOT NULL,
                refs TEXT NOT NULL DEFAULT '[]',
                supersedes INTEGER,
                superseded_by INTEGER,
                provenance TEXT NOT NULL DEFAULT ''
            );
            CREATE INDEX IF NOT EXISTS idx_narrative_job ON narrative(job_id, id);
            CREATE TABLE IF NOT EXISTS leases (
                job_id TEXT PRIMARY KEY,
                owner TEXT NOT NULL,
                epoch INTEGER NOT NULL,
                heartbeat_ms INTEGER NOT NULL,
                expires_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS checkpoints (
                job_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                state_json TEXT NOT NULL,
                kv_hint TEXT,
                created_ms INTEGER NOT NULL,
                invalidated INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (job_id, seq)
            );
            CREATE TABLE IF NOT EXISTS job_records (
                job_id TEXT PRIMARY KEY,
                state_json TEXT NOT NULL,
                upto_seq INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS scheduler_heartbeats (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                ts_ms INTEGER NOT NULL,
                scheduler_id TEXT NOT NULL,
                detail TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS handoffs (
                handoff_id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL,
                step_id TEXT NOT NULL,
                worker_id TEXT NOT NULL,
                deadline_ms INTEGER NOT NULL,
                status TEXT NOT NULL DEFAULT 'open',
                result TEXT,
                created_ms INTEGER NOT NULL,
                closed_ms INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_handoffs_job ON handoffs(job_id, step_id);",
        )?;
        conn.execute(
            "INSERT INTO meta(key, value) VALUES ('schema_version', ?1)
             ON CONFLICT(key) DO NOTHING",
            params![JOB_SCHEMA_VERSION.to_string()],
        )?;
        let v: String = conn.query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |r| r.get(0),
        )?;
        if v != JOB_SCHEMA_VERSION.to_string() {
            anyhow::bail!(
                "jobs.db schema version {v} is not understood by this build ({JOB_SCHEMA_VERSION}); journal left intact"
            );
        }
        Ok(())
    }

    // -- jobs ---------------------------------------------------------------

    pub fn create_job(&self, plan: &JobPlan, actor: &Actor) -> Result<String> {
        plan.validate()?;
        let job_id = Uuid::new_v4().to_string();
        self.append_event(
            &job_id,
            actor,
            "job_created",
            json!({ "plan": plan }),
            None,
        )?;
        if plan.est_minutes > SUB_HORIZON_MINUTES {
            self.append_event(
                &job_id,
                actor,
                "decomposition_advisory",
                json!({
                    "est_minutes": plan.est_minutes,
                    "sub_horizon_minutes": SUB_HORIZON_MINUTES,
                    "note": "plan exceeds the advisory sub-horizon without decomposition into independently verifiable sub-jobs",
                }),
                None,
            )?;
        }
        self.rebuild_cache(&job_id)?;
        Ok(job_id)
    }

    pub fn job_ids(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT job_id FROM events WHERE kind = 'job_created' ORDER BY seq",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn plan(&self, job_id: &str) -> Result<JobPlan> {
        let conn = self.conn.lock().unwrap();
        let payload: String = conn
            .query_row(
                "SELECT payload FROM events WHERE job_id = ?1 AND kind = 'job_created' ORDER BY seq LIMIT 1",
                params![job_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| anyhow!("unknown job: {job_id}"))?;
        let v: Value = serde_json::from_str(&payload)?;
        let plan: JobPlan = serde_json::from_value(
            v.get("plan").cloned().ok_or_else(|| anyhow!("job_created event has no plan"))?,
        )?;
        Ok(plan)
    }

    pub fn events(&self, job_id: &str) -> Result<Vec<JournalEvent>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT seq, ts_ms, actor_id, role, kind, payload FROM events
             WHERE job_id = ?1 ORDER BY seq",
        )?;
        let rows = stmt.query_map(params![job_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (seq, ts_ms, actor_id, role, kind, payload) = row?;
            out.push(JournalEvent {
                seq,
                job_id: job_id.to_string(),
                ts_ms,
                actor_id,
                role,
                kind,
                payload: serde_json::from_str(&payload).unwrap_or(Value::Null),
            });
        }
        Ok(out)
    }

    /// The one and only state read path: fold the journal. Never trust the
    /// cache for decisions.
    pub fn get_state(&self, job_id: &str) -> Result<JobState> {
        let plan = self.plan(job_id)?;
        let events = self.events(job_id)?;
        Ok(fold_state(job_id, &plan, &events))
    }

    // -- journal appends ------------------------------------------------------

    /// Append an event. When `fence` is present, the lease row must match
    /// (owner, epoch) inside the same transaction, or the write is rejected:
    /// a revived stale owner cannot write (amendment 5.1).
    pub fn append_event(
        &self,
        job_id: &str,
        actor: &Actor,
        kind: &str,
        payload: Value,
        fence: Option<&Fence>,
    ) -> Result<i64> {
        if let Some(allowed) = kind_allowed_roles(kind) {
            if !allowed.contains(&actor.role) {
                anyhow::bail!(
                    "actor role {} may not append '{kind}' events (allowed: {:?})",
                    actor.role.as_str(),
                    allowed.iter().map(|r| r.as_str()).collect::<Vec<_>>()
                );
            }
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        if let Some(f) = fence {
            let row: Option<(String, i64)> = tx
                .query_row(
                    "SELECT owner, epoch FROM leases WHERE job_id = ?1",
                    params![job_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match row {
                Some((owner, epoch)) if owner == f.owner && epoch == f.epoch => {}
                Some((owner, epoch)) => {
                    anyhow::bail!(
                        "fencing: write by {} epoch {} rejected; lease held by {} epoch {}",
                        f.owner,
                        f.epoch,
                        owner,
                        epoch
                    )
                }
                None => anyhow::bail!("fencing: no lease row for job {job_id}"),
            }
        }
        tx.execute(
            "INSERT INTO events(job_id, ts_ms, actor_id, role, kind, payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                job_id,
                now_ms(),
                actor.id,
                actor.role.as_str(),
                kind,
                payload.to_string()
            ],
        )?;
        let seq = tx.last_insert_rowid();
        tx.commit()?;
        Ok(seq)
    }

    // -- narrative ------------------------------------------------------------

    pub fn append_narrative(
        &self,
        job_id: &str,
        actor: &Actor,
        kind: &str,
        text: &str,
        refs: &[String],
        supersedes: Option<i64>,
    ) -> Result<i64> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM narrative WHERE job_id = ?1",
            params![job_id],
            |r| r.get(0),
        )?;
        if count >= MAX_NARRATIVE_ENTRIES {
            anyhow::bail!(
                "narrative_overflow: job {job_id} already has {count} narrative entries (max {MAX_NARRATIVE_ENTRIES}); refusing to drop or truncate"
            );
        }
        if let Some(old) = supersedes {
            let belongs: bool = tx
                .query_row(
                    "SELECT COUNT(*) FROM narrative WHERE id = ?1 AND job_id = ?2",
                    params![old, job_id],
                    |r| r.get::<_, i64>(0),
                )
                .map(|c| c > 0)?;
            if !belongs {
                anyhow::bail!("narrative entry {old} does not belong to job {job_id}");
            }
        }
        tx.execute(
            "INSERT INTO narrative(job_id, ts_ms, actor_id, kind, text, refs, supersedes, provenance)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                job_id,
                now_ms(),
                actor.id,
                kind,
                text,
                serde_json::to_string(refs)?,
                supersedes,
                format!("{}:{}", actor.role.as_str(), actor.id),
            ],
        )?;
        let id = tx.last_insert_rowid();
        if let Some(old) = supersedes {
            tx.execute(
                "UPDATE narrative SET superseded_by = ?1 WHERE id = ?2",
                params![id, old],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    fn narrative_where(&self, job_id: &str, active_only: bool) -> Result<Vec<NarrativeEntry>> {
        let conn = self.conn.lock().unwrap();
        let sql = if active_only {
            "SELECT id, ts_ms, actor_id, kind, text, refs, supersedes, superseded_by, provenance
             FROM narrative WHERE job_id = ?1 AND superseded_by IS NULL ORDER BY id"
        } else {
            "SELECT id, ts_ms, actor_id, kind, text, refs, supersedes, superseded_by, provenance
             FROM narrative WHERE job_id = ?1 ORDER BY id"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(params![job_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, Option<i64>>(7)?,
                r.get::<_, String>(8)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, ts_ms, actor_id, kind, text, refs, supersedes, superseded_by, provenance) =
                row?;
            out.push(NarrativeEntry {
                id,
                job_id: job_id.to_string(),
                ts_ms,
                actor_id,
                kind,
                text,
                refs: serde_json::from_str(&refs).unwrap_or_default(),
                supersedes,
                superseded_by,
                provenance,
            });
        }
        Ok(out)
    }

    /// Full active narrative stream, verbatim (storage tier).
    pub fn narrative_active(&self, job_id: &str) -> Result<Vec<NarrativeEntry>> {
        self.narrative_where(job_id, true)
    }

    pub fn narrative_all(&self, job_id: &str) -> Result<Vec<NarrativeEntry>> {
        self.narrative_where(job_id, false)
    }

    /// Hot tier for context: the most recent `max` active entries. The full
    /// stream stays in storage and is retrieved just-in-time (amendment 5.5);
    /// nothing here summarizes or rewrites entry text.
    pub fn narrative_context(&self, job_id: &str, max: usize) -> Result<Vec<NarrativeEntry>> {
        let all = self.narrative_active(job_id)?;
        if all.len() <= max {
            return Ok(all);
        }
        Ok(all[all.len() - max..].to_vec())
    }

    // -- leases ---------------------------------------------------------------

    pub fn acquire_lease(&self, job_id: &str, owner: &str, ttl_ms: i64) -> Result<Lease> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let now = now_ms();
        let existing: Option<(String, i64, i64)> = tx
            .query_row(
                "SELECT owner, epoch, expires_ms FROM leases WHERE job_id = ?1",
                params![job_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (epoch, takeover) = match existing {
            None => {
                tx.execute(
                    "INSERT INTO leases(job_id, owner, epoch, heartbeat_ms, expires_ms)
                     VALUES (?1, ?2, 1, ?3, ?4)",
                    params![job_id, owner, now, now + ttl_ms],
                )?;
                (1, false)
            }
            Some((cur_owner, cur_epoch, _expires)) if cur_owner == owner => {
                tx.execute(
                    "UPDATE leases SET heartbeat_ms = ?1, expires_ms = ?2 WHERE job_id = ?3",
                    params![now, now + ttl_ms, job_id],
                )?;
                (cur_epoch, false)
            }
            Some((cur_owner, cur_epoch, expires)) => {
                if expires > now {
                    anyhow::bail!(
                        "lease for job {job_id} held by {cur_owner} until {expires} (now {now})"
                    );
                }
                let new_epoch = cur_epoch + 1;
                tx.execute(
                    "UPDATE leases SET owner = ?1, epoch = ?2, heartbeat_ms = ?3, expires_ms = ?4
                     WHERE job_id = ?5",
                    params![owner, new_epoch, now, now + ttl_ms, job_id],
                )?;
                (new_epoch, true)
            }
        };
        tx.commit()?;
        Ok(Lease {
            job_id: job_id.to_string(),
            owner: owner.to_string(),
            epoch,
            heartbeat_ms: now,
            expires_ms: now + ttl_ms,
            takeover,
        })
    }

    pub fn heartbeat_lease(&self, job_id: &str, fence: &Fence, ttl_ms: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = now_ms();
        let n = conn.execute(
            "UPDATE leases SET heartbeat_ms = ?1, expires_ms = ?2
             WHERE job_id = ?3 AND owner = ?4 AND epoch = ?5",
            params![now, now + ttl_ms, job_id, fence.owner, fence.epoch],
        )?;
        if n == 0 {
            anyhow::bail!(
                "heartbeat rejected: lease for job {job_id} no longer held by {} epoch {}",
                fence.owner,
                fence.epoch
            );
        }
        Ok(())
    }

    pub fn release_lease(&self, job_id: &str, fence: &Fence) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM leases WHERE job_id = ?1 AND owner = ?2 AND epoch = ?3",
            params![job_id, fence.owner, fence.epoch],
        )?;
        Ok(())
    }

    pub fn lease(&self, job_id: &str) -> Result<Option<Lease>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT owner, epoch, heartbeat_ms, expires_ms FROM leases WHERE job_id = ?1",
                params![job_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?;
        Ok(row.map(|(owner, epoch, heartbeat_ms, expires_ms)| Lease {
            job_id: job_id.to_string(),
            owner,
            epoch,
            heartbeat_ms,
            expires_ms,
            takeover: false,
        }))
    }

    // -- checkpoints (hints) ----------------------------------------------------

    pub fn write_checkpoint(
        &self,
        job_id: &str,
        fence: &Fence,
        kv_hint: Option<KvHint>,
    ) -> Result<i64> {
        let state = self.get_state(job_id)?;
        // Writing a checkpoint is itself a fenced journal action.
        let seq = self.append_event(
            job_id,
            &Actor::new(fence.owner.clone(), ActorRole::Worker),
            "checkpoint_written",
            json!({ "seq": state.last_seq }),
            Some(fence),
        )?;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO checkpoints(job_id, seq, state_json, kv_hint, created_ms, invalidated)
             VALUES (?1, ?2, ?3, ?4, ?5, 0)",
            params![
                job_id,
                seq,
                serde_json::to_string(&state)?,
                kv_hint.as_ref().map(|k| serde_json::to_string(k).unwrap_or_default()),
                now_ms()
            ],
        )?;
        Ok(seq)
    }

    pub fn latest_checkpoint(&self, job_id: &str) -> Result<Option<Checkpoint>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT seq, state_json, kv_hint, created_ms, invalidated FROM checkpoints
                 WHERE job_id = ?1 ORDER BY seq DESC LIMIT 1",
                params![job_id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                },
            )
            .optional()?;
        Ok(row.map(|(seq, state_json, kv_hint, created_ms, invalidated)| Checkpoint {
            job_id: job_id.to_string(),
            seq,
            state_json,
            kv_hint: kv_hint.and_then(|s| serde_json::from_str(&s).ok()),
            created_ms,
            invalidated: invalidated != 0,
        }))
    }

    pub fn invalidate_checkpoints(&self, job_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE checkpoints SET invalidated = 1 WHERE job_id = ?1",
            params![job_id],
        )?;
        Ok(())
    }

    // -- record cache / reconciliation -----------------------------------------

    /// Rebuild the derived job-record cache from the journal. Returns the
    /// folded state. The cache is a convenience copy only; `get_state`
    /// always folds the journal directly.
    pub fn rebuild_cache(&self, job_id: &str) -> Result<JobState> {
        let state = self.get_state(job_id)?;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO job_records(job_id, state_json, upto_seq) VALUES (?1, ?2, ?3)
             ON CONFLICT(job_id) DO UPDATE SET state_json = excluded.state_json,
             upto_seq = excluded.upto_seq",
            params![job_id, serde_json::to_string(&state)?, state.last_seq],
        )?;
        Ok(state)
    }

    pub fn cached_state(&self, job_id: &str) -> Result<Option<(String, i64)>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT state_json, upto_seq FROM job_records WHERE job_id = ?1",
                params![job_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?;
        Ok(row)
    }

    /// Reconciliation (brief §3): the journal wins. Rebuilds the cache from
    /// the journal and reports whether the cache had drifted.
    pub fn reconcile(&self, job_id: &str) -> Result<ReconcileReport> {
        let before = self.cached_state(job_id)?;
        let state = self.rebuild_cache(job_id)?;
        let drifted = match &before {
            None => true,
            Some((json_str, upto)) => {
                *upto != state.last_seq
                    || serde_json::from_str::<Value>(json_str).ok()
                        != serde_json::to_value(&state).ok()
            }
        };
        Ok(ReconcileReport {
            job_id: job_id.to_string(),
            drifted,
            upto_seq: state.last_seq,
        })
    }

    // -- scheduler heartbeats ----------------------------------------------------

    pub fn scheduler_heartbeat(&self, scheduler_id: &str, detail: &str) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO scheduler_heartbeats(ts_ms, scheduler_id, detail) VALUES (?1, ?2, ?3)",
            params![now_ms(), scheduler_id, detail],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn last_scheduler_heartbeat(&self) -> Result<Option<i64>> {
        let conn = self.conn.lock().unwrap();
        let v: Option<i64> = conn
            .query_row(
                "SELECT MAX(ts_ms) FROM scheduler_heartbeats",
                [],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(v)
    }

    // -- handoffs -----------------------------------------------------------------

    pub fn open_handoff(
        &self,
        job_id: &str,
        step_id: &str,
        worker_id: &str,
        deadline_ms: i64,
    ) -> Result<String> {
        let handoff_id = Uuid::new_v4().to_string();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO handoffs(handoff_id, job_id, step_id, worker_id, deadline_ms, status, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6)",
            params![handoff_id, job_id, step_id, worker_id, deadline_ms, now_ms()],
        )?;
        Ok(handoff_id)
    }

    pub fn close_handoff(&self, handoff_id: &str, status: &str, result: Option<&str>) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "UPDATE handoffs SET status = ?1, result = ?2, closed_ms = ?3
             WHERE handoff_id = ?4 AND status = 'open'",
            params![status, result, now_ms(), handoff_id],
        )?;
        if n == 0 {
            anyhow::bail!("handoff {handoff_id} is not open");
        }
        Ok(())
    }

    pub fn open_handoff_for(&self, job_id: &str, step_id: &str) -> Result<Option<(String, String, i64)>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT handoff_id, worker_id, deadline_ms FROM handoffs
                 WHERE job_id = ?1 AND step_id = ?2 AND status = 'open'
                 ORDER BY created_ms DESC LIMIT 1",
                params![job_id, step_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        Ok(row)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ReconcileReport {
    pub job_id: String,
    pub drifted: bool,
    pub upto_seq: i64,
}

// ---------------------------------------------------------------------------
// Effectors: step execution against the world
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct EffectCtx {
    pub job_id: String,
    pub step_id: String,
    pub idem_key: String,
    pub workdir: PathBuf,
}

pub trait Effector: Send + Sync {
    fn execute(&self, step: &StepSpec, ctx: &EffectCtx) -> Result<()>;
    /// Recovery probe: is this step's effect already present in the world?
    fn effect_present(&self, step: &StepSpec, ctx: &EffectCtx) -> bool;
}

fn resolve(workdir: &Path, rel: &str) -> PathBuf {
    let p = Path::new(rel);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        workdir.join(p)
    }
}

fn marker_path(workdir: &Path, rel: &str, key: &str) -> PathBuf {
    let file = resolve(workdir, rel);
    let safe: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    file.with_extension("markers").join(format!("{safe}.done"))
}

/// Filesystem effector: executes the built-in step actions. Sinks fsync
/// before returning so a journaled completion never claims more than the
/// world durably holds.
#[derive(Debug, Default)]
pub struct FsEffector;

impl Effector for FsEffector {
    fn execute(&self, step: &StepSpec, ctx: &EffectCtx) -> Result<()> {
        match &step.action {
            StepAction::Noop => Ok(()),
            StepAction::SleepMs { ms } => {
                std::thread::sleep(std::time::Duration::from_millis(*ms));
                Ok(())
            }
            StepAction::Fail { message } => anyhow::bail!("step failed: {message}"),
            StepAction::AppendRecord { path, record } => {
                let file = resolve(&ctx.workdir, path);
                if let Some(parent) = file.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                if self.effect_present(step, ctx) {
                    return Ok(()); // keyed sink dedupes
                }
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&file)?;
                writeln!(f, "{}\t{}", ctx.idem_key, record)?;
                f.sync_all()?;
                Ok(())
            }
            StepAction::AppendRaw { path, record } => {
                let file = resolve(&ctx.workdir, path);
                if let Some(parent) = file.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&file)?;
                writeln!(f, "{}", record)?;
                f.sync_all()?;
                // Done-marker: the effect leaves its trace atomically-ish
                // after the append, so recovery can prove it happened.
                let marker = marker_path(&ctx.workdir, path, &ctx.idem_key);
                if let Some(parent) = marker.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&marker, &ctx.idem_key)?;
                Ok(())
            }
            StepAction::WriteFile { path, content } => {
                let file = resolve(&ctx.workdir, path);
                if let Some(parent) = file.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&file, content)?;
                Ok(())
            }
            StepAction::Shell { command } => {
                let out = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(command)
                    .current_dir(&ctx.workdir)
                    .output()
                    .with_context(|| format!("failed to spawn shell step: {command}"))?;
                if out.status.success() {
                    Ok(())
                } else {
                    anyhow::bail!(
                        "shell step exited {}: {}",
                        out.status,
                        String::from_utf8_lossy(&out.stderr).trim()
                    )
                }
            }
        }
    }

    fn effect_present(&self, step: &StepSpec, ctx: &EffectCtx) -> bool {
        match &step.action {
            StepAction::AppendRecord { path, .. } => {
                let file = resolve(&ctx.workdir, path);
                match std::fs::read_to_string(&file) {
                    Ok(text) => text
                        .lines()
                        .any(|l| l.split('\t').next() == Some(ctx.idem_key.as_str())),
                    Err(_) => false,
                }
            }
            StepAction::AppendRaw { path, .. } => {
                marker_path(&ctx.workdir, path, &ctx.idem_key).exists()
            }
            StepAction::WriteFile { path, content } => {
                let file = resolve(&ctx.workdir, path);
                std::fs::read_to_string(&file).map(|t| t == *content).unwrap_or(false)
            }
            _ => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Executor
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub owner: String,
    pub lease_ttl_ms: i64,
    pub workdir_root: PathBuf,
    /// Fault-injection hooks for the chaos harness (set by the worker
    /// binary from env vars; never set in production paths).
    pub crash_after_intent_step: Option<String>,
    pub crash_after_effect_step: Option<String>,
}

impl RunOptions {
    pub fn new(owner: impl Into<String>, workdir_root: PathBuf) -> Self {
        Self {
            owner: owner.into(),
            lease_ttl_ms: DEFAULT_LEASE_TTL_MS,
            workdir_root,
            crash_after_intent_step: None,
            crash_after_effect_step: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RunOutcome {
    Completed,
    Paused,
    Stopped,
    Killed,
    AwaitingApproval { step: String },
    AwaitingVerification { step: String },
    AwaitingHandoff { step: String },
    BudgetParked { reason: String },
    NeedsAttention { reason: String },
    Blocked { reason: String },
    Failed { step: String, error: String },
    LeaseHeld { owner: String },
    AlreadyTerminal { status: JobStatus },
}

fn job_workdir(plan: &JobPlan, root: &Path) -> PathBuf {
    if plan.workdir.is_empty() {
        root.to_path_buf()
    } else {
        resolve(root, &plan.workdir)
    }
}

fn hook_matches(hook: &Option<String>, step_id: &str) -> bool {
    matches!(hook, Some(h) if h == "*" || h == step_id)
}

/// Run (or continue) a job under a fenced lease. Safe to call after a
/// crash: in-flight side-effecting steps are recovered via the idempotency
/// protocol before anything re-executes.
pub fn run_job(
    store: &JobStore,
    job_id: &str,
    effector: &dyn Effector,
    opts: &RunOptions,
) -> Result<RunOutcome> {
    let plan = store.plan(job_id)?;
    let lease = match store.acquire_lease(job_id, &opts.owner, opts.lease_ttl_ms) {
        Ok(l) => l,
        Err(_) => {
            let owner = store
                .lease(job_id)
                .ok()
                .flatten()
                .map(|l| l.owner)
                .unwrap_or_default();
            return Ok(RunOutcome::LeaseHeld { owner });
        }
    };
    let fence = Fence {
        owner: opts.owner.clone(),
        epoch: lease.epoch,
    };
    let worker = Actor::new(opts.owner.clone(), ActorRole::Worker);
    if lease.takeover {
        let _ = store.append_event(
            job_id,
            &worker,
            "job_resumed",
            json!({ "takeover": true, "epoch": lease.epoch }),
            Some(&fence),
        );
        // Narrative: record the ownership change as a decision-stream fact.
        // Overflow here parks the job (never silently dropped, brief §3).
        if let Err(e) = store.append_narrative(
            job_id,
            &worker,
            "note",
            &format!(
                "executor {} took over job ownership at epoch {}",
                opts.owner, lease.epoch
            ),
            &[],
            None,
        ) {
            if e.to_string().contains("narrative_overflow") {
                let _ = store.append_event(
                    job_id,
                    &worker,
                    "unsafe_resume_blocked",
                    json!({ "reason": format!("narrative overflow on takeover: {e}") }),
                    Some(&fence),
                );
                return Ok(RunOutcome::NeedsAttention {
                    reason: "narrative_overflow".to_string(),
                });
            }
            return Err(e);
        }
    }

    // Heartbeat thread (path-backed stores only): keeps the lease alive
    // across long steps. If it loses the lease, the next fenced write in
    // the main loop fails and the run stops.
    let stop_hb = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hb_handle = match store.reopen()? {
        Some(hb_store) => {
            let stop = stop_hb.clone();
            let fence2 = fence.clone();
            let job = job_id.to_string();
            let ttl = opts.lease_ttl_ms;
            Some(std::thread::spawn(move || {
                let interval = std::time::Duration::from_millis((ttl / 3).max(25) as u64);
                while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                    std::thread::sleep(interval);
                    if hb_store.heartbeat_lease(&job, &fence2, ttl).is_err() {
                        break;
                    }
                }
            }))
        }
        None => None,
    };

    let outcome = run_loop(store, job_id, &plan, effector, opts, &fence, &worker);
    stop_hb.store(true, std::sync::atomic::Ordering::SeqCst);
    if let Some(h) = hb_handle {
        let _ = h.join();
    }
    let outcome = outcome?;
    if matches!(
        outcome,
        RunOutcome::Completed
            | RunOutcome::Failed { .. }
            | RunOutcome::Killed
            | RunOutcome::Stopped
            | RunOutcome::BudgetParked { .. }
            | RunOutcome::NeedsAttention { .. }
    ) {
        let _ = store.release_lease(job_id, &fence);
    }
    Ok(outcome)
}

fn fenced_append(
    store: &JobStore,
    job_id: &str,
    actor: &Actor,
    kind: &str,
    payload: Value,
    fence: &Fence,
) -> Result<i64> {
    match store.append_event(job_id, actor, kind, payload, Some(fence)) {
        Ok(seq) => Ok(seq),
        Err(e) if e.to_string().contains("fencing") => {
            anyhow::bail!("FENCED: {e}")
        }
        Err(e) => Err(e),
    }
}

fn run_loop(
    store: &JobStore,
    job_id: &str,
    plan: &JobPlan,
    effector: &dyn Effector,
    opts: &RunOptions,
    fence: &Fence,
    worker: &Actor,
) -> Result<RunOutcome> {
    let workdir = job_workdir(plan, &opts.workdir_root);
    std::fs::create_dir_all(&workdir)?;
    let max_iters = plan.steps.len() * 6 + 64;
    for _ in 0..max_iters {
        let state = store.get_state(job_id)?;
        if state.status.is_terminal() {
            return Ok(match state.status {
                JobStatus::Completed => RunOutcome::Completed,
                JobStatus::Killed => RunOutcome::Killed,
                JobStatus::Stopped => RunOutcome::Stopped,
                JobStatus::BudgetParked => RunOutcome::BudgetParked {
                    reason: "budget_exceeded".to_string(),
                },
                JobStatus::NeedsAttention => RunOutcome::NeedsAttention {
                    reason: state.block_reason.clone().unwrap_or_default(),
                },
                JobStatus::Failed => RunOutcome::Failed {
                    step: String::new(),
                    error: "job_failed".to_string(),
                },
                _ => RunOutcome::Completed,
            });
        }
        // Control plane, honored at every step boundary (brief gap 1).
        match state.control {
            Control::Kill => {
                fenced_append(store, job_id, worker, "job_killed", json!({}), fence)?;
                return Ok(RunOutcome::Killed);
            }
            Control::StopAtCheckpoint => {
                fenced_append(store, job_id, worker, "job_stopped", json!({}), fence)?;
                return Ok(RunOutcome::Stopped);
            }
            Control::Pause => return Ok(RunOutcome::Paused),
            Control::Run => {}
        }
        // Budget envelope (brief gap 4), denominated per amendment 5.7.
        if state.steps_done >= plan.budget.max_steps {
            fenced_append(
                store,
                job_id,
                worker,
                "budget_exceeded",
                json!({ "which": "max_steps", "used": state.steps_done }),
                fence,
            )?;
            return Ok(RunOutcome::BudgetParked {
                reason: "max_steps".to_string(),
            });
        }
        if state.loop_passes_used >= plan.budget.max_loop_passes {
            fenced_append(
                store,
                job_id,
                worker,
                "budget_exceeded",
                json!({ "which": "max_loop_passes", "used": state.loop_passes_used }),
                fence,
            )?;
            return Ok(RunOutcome::BudgetParked {
                reason: "max_loop_passes".to_string(),
            });
        }
        if now_ms() - state.created_ms > (plan.budget.max_wall_secs as i64) * 1000 {
            fenced_append(
                store,
                job_id,
                worker,
                "budget_exceeded",
                json!({ "which": "max_wall_secs" }),
                fence,
            )?;
            return Ok(RunOutcome::BudgetParked {
                reason: "max_wall_secs".to_string(),
            });
        }

        let idx = match state.current_step {
            Some(i) => i,
            None => {
                // All steps done: completion + exactly one consolidated
                // report (reporting contract, brief gap 6).
                let has_completed = store
                    .events(job_id)?
                    .iter()
                    .any(|e| e.kind == "job_completed");
                if !has_completed {
                    fenced_append(store, job_id, worker, "job_completed", json!({}), fence)?;
                }
                if !state.has_completion_report {
                    fenced_append(
                        store,
                        job_id,
                        worker,
                        "completion_report",
                        json!({
                            "goal": plan.goal,
                            "steps_done": state.steps_done,
                            "loop_passes_used": state.loop_passes_used,
                            "verification_passes": state.verification_passes,
                        }),
                        fence,
                    )?;
                }
                return Ok(RunOutcome::Completed);
            }
        };
        let step = &plan.steps[idx];
        let sstate = &state.steps[idx];
        let ctx = EffectCtx {
            job_id: job_id.to_string(),
            step_id: step.id.clone(),
            idem_key: idem_key(job_id, &step.id),
            workdir: workdir.clone(),
        };
        let durable_effect = step.action.is_side_effecting()
            && matches!(step.class, StepClass::SideEffecting | StepClass::ConfirmFirst);

        // Class gates.
        match step.class {
            StepClass::ConfirmFirst if !state.approvals.iter().any(|a| a == &step.id) => {
                let already = store
                    .events(job_id)?
                    .iter()
                    .any(|e| {
                        e.kind == "approval_requested"
                            && e.payload.get("step").and_then(|v| v.as_str()) == Some(step.id.as_str())
                    });
                if !already {
                    fenced_append(
                        store,
                        job_id,
                        worker,
                        "approval_requested",
                        json!({ "step": step.id }),
                        fence,
                    )?;
                }
                return Ok(RunOutcome::AwaitingApproval {
                    step: step.id.clone(),
                });
            }
            StepClass::Verify => {
                return Ok(RunOutcome::AwaitingVerification {
                    step: step.id.clone(),
                });
            }
            StepClass::Handoff => {
                match handoff_boundary(store, job_id, step, &state, fence, worker)? {
                    HandoffStep::Parked => {
                        return Ok(RunOutcome::AwaitingHandoff {
                            step: step.id.clone(),
                        })
                    }
                    HandoffStep::Advance => continue,
                    HandoffStep::Failed(reason) => {
                        return Ok(RunOutcome::Failed {
                            step: step.id.clone(),
                            error: reason,
                        })
                    }
                }
            }
            _ => {}
        }

        // Recovery protocol for an in-flight durable step (brief gap 2):
        // never re-execute blindly; check the world first.
        if durable_effect
            && matches!(sstate.status, StepStatus::Started | StepStatus::EffectIntent)
        {
            match step.idempotency {
                Idempotency::Keyed | Idempotency::DoneMarker => {
                    if effector.effect_present(step, &ctx) {
                        fenced_append(
                            store,
                            job_id,
                            worker,
                            "step_completed",
                            json!({
                                "step": step.id,
                                "loop_passes": step.loop_passes,
                                "recovered": true,
                            }),
                            fence,
                        )?;
                        fenced_append(
                            store,
                            job_id,
                            worker,
                            "step_summary",
                            json!({ "step": step.id, "recovered": true }),
                            fence,
                        )?;
                        continue;
                    }
                    // Effect absent: safe to (re-)execute below.
                }
                Idempotency::Unsafe => {
                    fenced_append(
                        store,
                        job_id,
                        worker,
                        "unsafe_resume_blocked",
                        json!({
                            "step": step.id,
                            "reason": "unsafe step was in-flight at crash; refusing to re-execute",
                        }),
                        fence,
                    )?;
                    return Ok(RunOutcome::NeedsAttention {
                        reason: format!("unsafe step '{}' in-flight at crash", step.id),
                    });
                }
            }
        }

        // Execute the step.
        fenced_append(
            store,
            job_id,
            worker,
            "step_started",
            json!({ "step": step.id, "attempt": sstate.attempts + 1 }),
            fence,
        )?;
        if durable_effect {
            fenced_append(
                store,
                job_id,
                worker,
                "step_effect_intent",
                json!({ "step": step.id, "key": ctx.idem_key }),
                fence,
            )?;
            if hook_matches(&opts.crash_after_intent_step, &step.id) {
                // Chaos hook: die after intent is journaled, before effect.
                std::process::abort();
            }
        }
        match effector.execute(step, &ctx) {
            Ok(()) => {}
            Err(e) => {
                let msg = format!("{e:#}");
                fenced_append(
                    store,
                    job_id,
                    worker,
                    "step_failed",
                    json!({ "step": step.id, "error": msg }),
                    fence,
                )?;
                fenced_append(
                    store,
                    job_id,
                    worker,
                    "job_failed",
                    json!({ "step": step.id, "error": msg }),
                    fence,
                )?;
                return Ok(RunOutcome::Failed {
                    step: step.id.clone(),
                    error: msg,
                });
            }
        }
        if hook_matches(&opts.crash_after_effect_step, &step.id) {
            // Chaos hook: die after the effect, before journaling completion.
            // This is the exact gap the idempotency protocol exists for.
            std::process::abort();
        }
        fenced_append(
            store,
            job_id,
            worker,
            "step_completed",
            json!({ "step": step.id, "loop_passes": step.loop_passes }),
            fence,
        )?;
        fenced_append(
            store,
            job_id,
            worker,
            "step_summary",
            json!({
                "step": step.id,
                "title": step.title,
                "loop_passes": step.loop_passes,
                "speculative": step.class == StepClass::Speculable,
            }),
            fence,
        )?;
        // Checkpoint hint at every step boundary.
        let _ = store.write_checkpoint(job_id, fence, None);
    }
    Ok(RunOutcome::Failed {
        step: String::new(),
        error: "executor iteration bound exceeded".to_string(),
    })
}

enum HandoffStep {
    Parked,
    Advance,
    Failed(String),
}

/// Handoff step boundary (slice 4): open a handoff and park; on later
/// boundaries, notice a return or an expiry. Expiry follows the step's
/// on_expire policy; a late return is journaled but never resurrects the
/// step (see `return_handoff`).
fn handoff_boundary(
    store: &JobStore,
    job_id: &str,
    step: &StepSpec,
    state: &JobState,
    fence: &Fence,
    worker: &Actor,
) -> Result<HandoffStep> {
    let sstate = state
        .steps
        .iter()
        .find(|s| s.id == step.id)
        .ok_or_else(|| anyhow!("handoff step missing from state"))?;
    if sstate.status == StepStatus::Pending {
        fenced_append(
            store,
            job_id,
            worker,
            "step_started",
            json!({ "step": step.id, "attempt": 1 }),
            fence,
        )?;
        let ttl = step.handoff_ttl_ms.unwrap_or(60_000);
        let deadline = now_ms() + ttl;
        let worker_id = if step.worker.is_empty() {
            format!("subagent:{}", step.id)
        } else {
            step.worker.clone()
        };
        let hid = store.open_handoff(job_id, &step.id, &worker_id, deadline)?;
        fenced_append(
            store,
            job_id,
            worker,
            "handoff_started",
            json!({ "step": step.id, "handoff_id": hid, "worker": worker_id, "deadline_ms": deadline }),
            fence,
        )?;
        return Ok(HandoffStep::Parked);
    }
    // Started: returned already? (fold marks Done on handoff_returned, so a
    // still-Started step has no return yet.) Check expiry.
    if let Some((hid, _w, deadline)) = store.open_handoff_for(job_id, &step.id)? {
        if now_ms() > deadline {
            let _ = store.close_handoff(&hid, "expired", None);
            let policy = match step.on_expire {
                ExpirePolicy::Continue => "continue",
                ExpirePolicy::FailJob => "fail",
                ExpirePolicy::RetryOnce => {
                    if sstate.attempts >= 2 {
                        "continue"
                    } else {
                        "retry"
                    }
                }
            };
            fenced_append(
                store,
                job_id,
                worker,
                "handoff_expired",
                json!({ "step": step.id, "handoff_id": hid, "policy": policy }),
                fence,
            )?;
            match policy {
                "fail" => {
                    fenced_append(
                        store,
                        job_id,
                        worker,
                        "job_failed",
                        json!({ "step": step.id, "error": "handoff expired" }),
                        fence,
                    )?;
                    return Ok(HandoffStep::Failed("handoff expired".to_string()));
                }
                "retry" => {
                    let ttl = step.handoff_ttl_ms.unwrap_or(60_000);
                    let deadline = now_ms() + ttl;
                    let worker_id = if step.worker.is_empty() {
                        format!("subagent:{}", step.id)
                    } else {
                        step.worker.clone()
                    };
                    let hid2 = store.open_handoff(job_id, &step.id, &worker_id, deadline)?;
                    fenced_append(
                        store,
                        job_id,
                        worker,
                        "step_started",
                        json!({ "step": step.id, "attempt": sstate.attempts + 1 }),
                        fence,
                    )?;
                    fenced_append(
                        store,
                        job_id,
                        worker,
                        "handoff_started",
                        json!({ "step": step.id, "handoff_id": hid2, "worker": worker_id, "deadline_ms": deadline }),
                        fence,
                    )?;
                    return Ok(HandoffStep::Parked);
                }
                _ => return Ok(HandoffStep::Advance), // fold marks Done on expiry-continue
            }
        }
    }
    Ok(HandoffStep::Parked)
}

/// A subagent returns its handoff. If the handoff already expired and the
/// job moved on, the return is journaled as late and changes nothing
/// (amendment: late subagent return after takeover).
pub fn return_handoff(
    store: &JobStore,
    job_id: &str,
    step_id: &str,
    result: &str,
    actor: &Actor,
) -> Result<bool> {
    let state = store.get_state(job_id)?;
    let step_state = state
        .steps
        .iter()
        .find(|s| s.id == step_id)
        .ok_or_else(|| anyhow!("unknown step {step_id}"))?;
    let open = store.open_handoff_for(job_id, step_id)?;
    let late = open.is_none() || step_state.status == StepStatus::Done;
    if let Some((hid, _w, _d)) = &open {
        let _ = store.close_handoff(hid, "returned", Some(result));
    }
    store.append_event(
        job_id,
        actor,
        "handoff_returned",
        json!({ "step": step_id, "result": result, "late": late }),
        None,
    )?;
    Ok(late)
}

// ---------------------------------------------------------------------------
// Control plane, approvals, verification (verifier-isolated)
// ---------------------------------------------------------------------------

pub fn set_control(store: &JobStore, job_id: &str, actor: &Actor, control: Control) -> Result<()> {
    store.append_event(
        job_id,
        actor,
        "control_set",
        json!({ "control": control.as_str() }),
        None,
    )?;
    Ok(())
}

pub fn approve_step(store: &JobStore, job_id: &str, step_id: &str, actor: &Actor) -> Result<()> {
    store.append_event(
        job_id,
        actor,
        "approval_granted",
        json!({ "step": step_id }),
        None,
    )?;
    Ok(())
}

pub fn deny_step(store: &JobStore, job_id: &str, step_id: &str, actor: &Actor) -> Result<()> {
    store.append_event(
        job_id,
        actor,
        "approval_denied",
        json!({ "step": step_id }),
        None,
    )?;
    Ok(())
}

/// Independent completion verification (brief gap 12, amendment 5.3): a
/// Verifier-role actor checks the step's expectation against the world.
/// The worker cannot call this successfully and cannot journal the result
/// itself; the journal ACL enforces both.
pub fn verify_job(
    store: &JobStore,
    job_id: &str,
    verifier: &Actor,
    workdir_root: &Path,
) -> Result<bool> {
    if verifier.role != ActorRole::Verifier {
        anyhow::bail!("verify_job requires a Verifier-role actor");
    }
    let state = store.get_state(job_id)?;
    if state.status != JobStatus::AwaitingVerification {
        anyhow::bail!("job {job_id} is not awaiting verification (status {:?})", state.status);
    }
    let idx = state.current_step.ok_or_else(|| anyhow!("no current step"))?;
    let step = &state.plan.steps[idx];
    let expect = step
        .expect
        .as_ref()
        .ok_or_else(|| anyhow!("verify step has no expect spec"))?;
    let workdir = job_workdir(&state.plan, workdir_root);
    let file = resolve(&workdir, &expect.file);
    let mut passes = true;
    let mut detail = String::new();
    if expect.exists && !file.exists() {
        passes = false;
        detail = format!("missing file {}", expect.file);
    }
    if passes {
        if let Some(want) = &expect.contains {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            if !text.contains(want.as_str()) {
                passes = false;
                detail = format!("{} does not contain expected content", expect.file);
            }
        }
    }
    if passes {
        if let Some(want) = &expect.equals {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            if text != *want {
                passes = false;
                detail = format!("{} content mismatch", expect.file);
            }
        }
    }
    store.append_event(
        job_id,
        verifier,
        "verification_result",
        json!({ "step": step.id, "passes": passes, "detail": detail }),
        None,
    )?;
    Ok(passes)
}

// ---------------------------------------------------------------------------
// Resume: detection, reconciliation, revalidation (slice 2)
// ---------------------------------------------------------------------------

pub fn list_jobs(store: &JobStore) -> Result<Vec<JobState>> {
    let mut out = Vec::new();
    for id in store.job_ids()? {
        out.push(store.get_state(&id)?);
    }
    Ok(out)
}

/// Resume-on-start detection: every non-terminal job is resumable work.
pub fn detect_resumable(store: &JobStore) -> Result<Vec<JobState>> {
    Ok(list_jobs(store)?
        .into_iter()
        .filter(|s| !s.status.is_terminal())
        .collect())
}

/// The job's effective pin: the creation pin, updated by any re-pin events.
pub fn effective_pin(store: &JobStore, job_id: &str) -> Result<VersionPin> {
    let mut pin = store.plan(job_id)?.pin;
    for ev in store.events(job_id)? {
        if ev.kind == "job_repinned" {
            if let Some(p) = ev.payload.get("new_pin") {
                if let Ok(np) = serde_json::from_value::<VersionPin>(p.clone()) {
                    pin = np;
                }
            }
        }
    }
    Ok(pin)
}

fn expand_home(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}

/// Scope revalidation (brief gap 10): permissions are what scopes.toml says
/// NOW, not what it said when the job started.
pub fn revalidate_scope(plan: &JobPlan, data_dir: &Path, workdir_root: &Path) -> Result<()> {
    let scopes = ScopesFile::load_or_default(data_dir);
    let def = scopes
        .scopes
        .get(&plan.scope)
        .ok_or_else(|| anyhow!("scope '{}' no longer exists in scopes.toml", plan.scope))?;
    if !def.allowed_roots.is_empty() {
        let wd = job_workdir(plan, workdir_root);
        let ok = def.allowed_roots.iter().any(|r| {
            let root = expand_home(r);
            wd.starts_with(&root)
        });
        if !ok {
            anyhow::bail!(
                "job workdir {} is no longer inside scope '{}' allowed roots",
                wd.display(),
                plan.scope
            );
        }
        for denied in &def.denied_subpaths {
            let wd_str = wd.to_string_lossy();
            if wd_str.split('/').any(|seg| seg == denied) {
                anyhow::bail!("job workdir is inside denied subpath '{denied}'");
            }
        }
    }
    Ok(())
}

/// Validate a checkpoint hint against the journal: fold the journal up to
/// the checkpoint's recorded seq and compare cursors. Returns Ok(true) when
/// the hint is consistent, Ok(false) when it must be discarded.
pub fn validate_checkpoint(store: &JobStore, job_id: &str, cp: &Checkpoint) -> Result<bool> {
    if cp.invalidated {
        return Ok(false);
    }
    let recorded: Value = serde_json::from_str(&cp.state_json)?;
    let recorded_seq = recorded.get("last_seq").and_then(|v| v.as_i64()).unwrap_or(-1);
    let plan = store.plan(job_id)?;
    let events: Vec<JournalEvent> = store
        .events(job_id)?
        .into_iter()
        .filter(|e| e.seq <= recorded_seq)
        .collect();
    if events.iter().map(|e| e.seq).max() != Some(recorded_seq) && recorded_seq != 0 {
        // The journal does not reach the checkpoint's seq: torn or foreign.
        if !events.iter().any(|e| e.seq == recorded_seq) {
            return Ok(false);
        }
    }
    let folded = fold_state(job_id, &plan, &events);
    let rec_steps_done = recorded.get("steps_done").and_then(|v| v.as_u64()).unwrap_or(u64::MAX);
    let rec_current = recorded.get("current_step").cloned().unwrap_or(Value::Null);
    let folded_current = serde_json::to_value(folded.current_step)?;
    Ok(folded.steps_done as u64 == rec_steps_done && folded_current == rec_current)
}

#[derive(Debug, Clone)]
pub struct ResumeOptions {
    pub run: RunOptions,
    pub data_dir: PathBuf,
    pub current_pin: VersionPin,
    /// Explicitly accept a version change: re-pin the job and continue.
    /// Without this, a version mismatch blocks (never silent continuation).
    pub accept_new_version: bool,
}

/// Full resume path: detect state, revalidate scope, check the version pin,
/// validate/invalidate checkpoint hints, then run.
pub fn resume_job(
    store: &JobStore,
    job_id: &str,
    effector: &dyn Effector,
    opts: &ResumeOptions,
) -> Result<RunOutcome> {
    let system = Actor::new("resume", ActorRole::System);
    let state = store.get_state(job_id)?;
    if state.status.is_terminal() {
        return Ok(RunOutcome::AlreadyTerminal {
            status: state.status,
        });
    }
    if state.status == JobStatus::Blocked && !opts.accept_new_version {
        return Ok(RunOutcome::Blocked {
            reason: state.block_reason.clone().unwrap_or_default(),
        });
    }
    // Scope revalidation.
    if let Err(e) = revalidate_scope(&state.plan, &opts.data_dir, &opts.run.workdir_root) {
        let msg = format!("{e:#}");
        store.append_event(
            job_id,
            &system,
            "scope_revalidation_failed",
            json!({ "reason": msg }),
            None,
        )?;
        return Ok(RunOutcome::Blocked { reason: msg });
    }
    store.append_event(job_id, &system, "scope_revalidated", json!({}), None)?;
    // Version pinning (amendment 5.4).
    let pin = effective_pin(store, job_id)?;
    let diff = pin.diff_fields(&opts.current_pin);
    if !diff.is_empty() {
        store.invalidate_checkpoints(job_id)?;
        store.append_event(
            job_id,
            &system,
            "version_mismatch",
            json!({
                "fields": diff,
                "job_pin": pin,
                "current_pin": opts.current_pin,
            }),
            None,
        )?;
        store.append_event(
            job_id,
            &system,
            "kv_checkpoint_invalidated",
            json!({ "reason": "version_mismatch" }),
            None,
        )?;
        if !opts.accept_new_version {
            return Ok(RunOutcome::Blocked {
                reason: format!("version mismatch in fields: {}", diff.join(", ")),
            });
        }
        store.append_event(
            job_id,
            &system,
            "job_repinned",
            json!({ "new_pin": opts.current_pin }),
            None,
        )?;
    }
    // Checkpoint hint validation.
    if let Some(cp) = store.latest_checkpoint(job_id)? {
        match validate_checkpoint(store, job_id, &cp) {
            Ok(true) => {
                store.append_event(
                    job_id,
                    &system,
                    "checkpoint_validated",
                    json!({ "seq": cp.seq }),
                    None,
                )?;
            }
            _ => {
                store.append_event(
                    job_id,
                    &system,
                    "checkpoint_discarded",
                    json!({ "seq": cp.seq }),
                    None,
                )?;
            }
        }
    }
    run_job(store, job_id, effector, &opts.run)
}

// ---------------------------------------------------------------------------
// Reporting contract + scheduler re-entry (slice 3)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct JobReport {
    pub job_id: String,
    /// One summary per completed step boundary — never per-check spam.
    pub step_summaries: Vec<Value>,
    /// Exactly one consolidated completion report, when finished.
    pub completion_report: Option<Value>,
}

pub fn collect_reports(store: &JobStore, job_id: &str) -> Result<JobReport> {
    let mut step_summaries = Vec::new();
    let mut completion_report = None;
    for ev in store.events(job_id)? {
        match ev.kind.as_str() {
            "step_summary" => step_summaries.push(ev.payload.clone()),
            "completion_report" => completion_report = Some(ev.payload.clone()),
            _ => {}
        }
    }
    Ok(JobReport {
        job_id: job_id.to_string(),
        step_summaries,
        completion_report,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct SchedulerHealth {
    pub last_heartbeat_ms: Option<i64>,
    pub gap_ms: Option<i64>,
    /// True when the gap since the last heartbeat exceeds 2x the expected
    /// interval: a missed firing is itself a reportable event (brief §4.3).
    pub missed: bool,
}

pub fn scheduler_health(store: &JobStore, expected_interval_ms: i64) -> Result<SchedulerHealth> {
    let last = store.last_scheduler_heartbeat()?;
    let gap = last.map(|t| now_ms() - t);
    let missed = match gap {
        Some(g) => g > 2 * expected_interval_ms,
        None => true,
    };
    Ok(SchedulerHealth {
        last_heartbeat_ms: last,
        gap_ms: gap,
        missed,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct TickReport {
    pub heartbeat_id: i64,
    pub resumed: Vec<(String, RunOutcome)>,
    pub skipped: Vec<(String, String)>,
}

/// One scheduler tick (driven by the systemd user timer): heartbeat first
/// (so a crash mid-tick still proves the timer fired), then resume every
/// resumable job whose lease is not live.
pub fn scheduler_tick(
    store: &JobStore,
    scheduler_id: &str,
    effector: &dyn Effector,
    resume_opts: &ResumeOptions,
) -> Result<TickReport> {
    let scheduler = Actor::new(scheduler_id, ActorRole::Scheduler);
    let hb = store.scheduler_heartbeat(scheduler_id, "tick")?;
    let _ = store.append_event(
        // Heartbeat event lands in the scheduler's own pseudo-job stream so
        // it is visible in the same journal tooling.
        "__scheduler__",
        &scheduler,
        "scheduler_heartbeat",
        json!({ "scheduler": scheduler_id }),
        None,
    );
    let mut resumed = Vec::new();
    let mut skipped = Vec::new();
    for state in detect_resumable(store)? {
        if state.control == Control::Pause {
            skipped.push((state.job_id.clone(), "paused".to_string()));
            continue;
        }
        if let Some(lease) = store.lease(&state.job_id)? {
            if lease.expires_ms > now_ms() && lease.owner != resume_opts.run.owner {
                skipped.push((state.job_id.clone(), format!("lease live: {}", lease.owner)));
                continue;
            }
        }
        match state.status {
            JobStatus::AwaitingApproval
            | JobStatus::AwaitingVerification
            | JobStatus::AwaitingHandoff
            | JobStatus::Blocked => {
                skipped.push((
                    state.job_id.clone(),
                    format!("awaiting external action: {:?}", state.status),
                ));
                continue;
            }
            _ => {}
        }
        let outcome = resume_job(store, &state.job_id, effector, resume_opts)?;
        resumed.push((state.job_id.clone(), outcome));
    }
    Ok(TickReport {
        heartbeat_id: hb,
        resumed,
        skipped,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn pin() -> VersionPin {
        VersionPin::current("engine-1", "weights-1", "loop-1", "nvfp4")
    }

    fn step(id: &str, class: StepClass, idem: Idempotency, action: StepAction) -> StepSpec {
        StepSpec {
            id: id.to_string(),
            title: id.to_string(),
            class,
            idempotency: idem,
            action,
            loop_passes: 1,
            est_ms: 0,
            expect: None,
            worker: String::new(),
            handoff_ttl_ms: None,
            on_expire: ExpirePolicy::Continue,
        }
    }

    fn plan(steps: Vec<StepSpec>) -> JobPlan {
        JobPlan {
            schema: PLAN_SCHEMA_VERSION,
            goal: "test goal".to_string(),
            scope: "default".to_string(),
            workdir: String::new(),
            steps,
            budget: Budget::default(),
            pin: pin(),
            est_minutes: 0,
        }
    }

    fn sys() -> Actor {
        Actor::new("test", ActorRole::System)
    }

    fn worker() -> Actor {
        Actor::new("worker-1", ActorRole::Worker)
    }

    #[derive(Default)]
    struct CountingEffector {
        counts: Mutex<HashMap<String, usize>>,
        inner: FsEffector,
    }

    impl CountingEffector {
        fn count(&self, step: &str) -> usize {
            *self.counts.lock().unwrap().get(step).unwrap_or(&0)
        }
    }

    impl Effector for CountingEffector {
        fn execute(&self, step: &StepSpec, ctx: &EffectCtx) -> Result<()> {
            *self
                .counts
                .lock()
                .unwrap()
                .entry(step.id.clone())
                .or_default() += 1;
            self.inner.execute(step, ctx)
        }
        fn effect_present(&self, step: &StepSpec, ctx: &EffectCtx) -> bool {
            self.inner.effect_present(step, ctx)
        }
    }

    fn run_opts(dir: &Path) -> RunOptions {
        RunOptions::new("worker-1", dir.to_path_buf())
    }

    #[test]
    fn plan_validation_rejects_bad_plans() {
        // duplicate ids
        let p = plan(vec![
            step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop),
            step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop),
        ]);
        assert!(p.validate().is_err());
        // verify not last
        let mut v = step("v", StepClass::Verify, Idempotency::Unsafe, StepAction::Noop);
        v.expect = Some(ExpectSpec { file: "x".into(), exists: true, contains: None, equals: None });
        let p = plan(vec![v, step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop)]);
        assert!(p.validate().is_err());
        // speculable with a durable action
        let p = plan(vec![step(
            "s",
            StepClass::Speculable,
            Idempotency::Keyed,
            StepAction::AppendRecord { path: "f".into(), record: "r".into() },
        )]);
        assert!(p.validate().is_err());
        // AppendRaw without done_marker
        let p = plan(vec![step(
            "s",
            StepClass::SideEffecting,
            Idempotency::Keyed,
            StepAction::AppendRaw { path: "f".into(), record: "r".into() },
        )]);
        assert!(p.validate().is_err());
        // shell claiming keyed
        let p = plan(vec![step(
            "s",
            StepClass::SideEffecting,
            Idempotency::Keyed,
            StepAction::Shell { command: "true".into() },
        )]);
        assert!(p.validate().is_err());
        // wrong schema
        let mut p = plan(vec![step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop)]);
        p.schema = 99;
        assert!(p.validate().is_err());
    }

    #[test]
    fn executor_completes_job_and_reports_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![
            step("s1", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop),
            step(
                "s2",
                StepClass::SideEffecting,
                Idempotency::Keyed,
                StepAction::AppendRecord { path: "records.txt".into(), record: "hello".into() },
            ),
            step("s3", StepClass::Plain, Idempotency::Unsafe, StepAction::SleepMs { ms: 1 }),
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        let state = store.get_state(&job).unwrap();
        assert_eq!(state.status, JobStatus::Completed);
        assert_eq!(state.steps_done, 3);
        assert_eq!(state.loop_passes_used, 3);
        let text = std::fs::read_to_string(dir.path().join("records.txt")).unwrap();
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains("hello"));
        let reports = collect_reports(&store, &job).unwrap();
        assert_eq!(reports.step_summaries.len(), 3);
        assert!(reports.completion_report.is_some());
        // Exactly one completion report even if run again.
        let outcome2 = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome2, RunOutcome::Completed));
        let reports2 = collect_reports(&store, &job).unwrap();
        assert_eq!(reports2.step_summaries.len(), 3);
    }

    #[test]
    fn lease_takeover_and_fencing_blocks_stale_owner() {
        let store = JobStore::in_memory().unwrap();
        let job = store
            .create_job(&plan(vec![step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop)]), &sys())
            .unwrap();
        let l1 = store.acquire_lease(&job, "owner-a", 60_000).unwrap();
        assert_eq!(l1.epoch, 1);
        // Live lease blocks a second owner.
        assert!(store.acquire_lease(&job, "owner-b", 60_000).is_err());
        // Expire A's lease in the table (simulating a stalled owner).
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "UPDATE leases SET expires_ms = 0 WHERE job_id = ?1",
                params![job],
            )
            .unwrap();
        }
        let l2 = store.acquire_lease(&job, "owner-b", 60_000).unwrap();
        assert_eq!(l2.epoch, 2);
        assert!(l2.takeover);
        // The revived stale owner can no longer write or heartbeat.
        let stale = Fence { owner: "owner-a".to_string(), epoch: 1 };
        let err = store
            .append_event(&job, &worker(), "step_started", json!({ "step": "a" }), Some(&stale))
            .unwrap_err();
        assert!(err.to_string().contains("fencing"), "{err}");
        assert!(store.heartbeat_lease(&job, &stale, 60_000).is_err());
        // The current owner writes fine.
        let good = Fence { owner: "owner-b".to_string(), epoch: 2 };
        assert!(store
            .append_event(&job, &worker(), "step_started", json!({ "step": "a" }), Some(&good))
            .is_ok());
    }

    #[test]
    fn cache_drift_detected_and_reconciled_journal_wins() {
        let store = JobStore::in_memory().unwrap();
        let job = store
            .create_job(&plan(vec![step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop)]), &sys())
            .unwrap();
        // Append behind the cache's back: cache is now stale.
        store
            .append_event(&job, &worker(), "step_started", json!({ "step": "a" }), None)
            .unwrap();
        let report = store.reconcile(&job).unwrap();
        assert!(report.drifted);
        let report2 = store.reconcile(&job).unwrap();
        assert!(!report2.drifted);
        // State always folds the journal regardless of cache contents.
        let state = store.get_state(&job).unwrap();
        assert_eq!(state.steps[0].status, StepStatus::Started);
    }

    #[test]
    fn control_pause_then_resume_and_stop() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::open(&dir.path().join("jobs.db")).unwrap();
        let store2 = JobStore::open(&dir.path().join("jobs.db")).unwrap();
        let p = plan(vec![
            step("s1", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop),
            step("s2", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop),
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        // Pause from a second handle (the "phone") while worker runs:
        // set control before start -> run must not execute anything.
        set_control(&store2, &job, &Actor::new("op", ActorRole::Human), Control::Pause).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Paused), "{outcome:?}");
        assert_eq!(eff.count("s1"), 0);
        // Resume.
        set_control(&store2, &job, &Actor::new("op", ActorRole::Human), Control::Run).unwrap();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        // Stop: a fresh job stopped at the first boundary.
        let job2 = store.create_job(&p, &sys()).unwrap();
        set_control(&store2, &job2, &Actor::new("op", ActorRole::Human), Control::StopAtCheckpoint).unwrap();
        let outcome = run_job(&store, &job2, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Stopped), "{outcome:?}");
        assert_eq!(store.get_state(&job2).unwrap().status, JobStatus::Stopped);
        // Kill.
        let job3 = store.create_job(&p, &sys()).unwrap();
        set_control(&store2, &job3, &Actor::new("op", ActorRole::Human), Control::Kill).unwrap();
        let outcome = run_job(&store, &job3, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Killed), "{outcome:?}");
        assert_eq!(store.get_state(&job3).unwrap().status, JobStatus::Killed);
    }

    #[test]
    fn budget_loop_passes_parks_job() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut p = plan(vec![
            step("s1", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop),
            step("s2", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop),
            step("s3", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop),
        ]);
        for s in &mut p.steps {
            s.loop_passes = 10;
        }
        p.budget.max_loop_passes = 15;
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::BudgetParked { .. }), "{outcome:?}");
        let state = store.get_state(&job).unwrap();
        assert_eq!(state.status, JobStatus::BudgetParked);
        assert_eq!(state.steps_done, 2);
    }

    #[test]
    fn approval_gate_parks_until_human_approves() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![
            step(
                "pay",
                StepClass::ConfirmFirst,
                Idempotency::Keyed,
                StepAction::AppendRecord { path: "ledger.txt".into(), record: "paid".into() },
            ),
            step("after", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop),
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::AwaitingApproval { .. }), "{outcome:?}");
        assert_eq!(eff.count("pay"), 0);
        assert_eq!(store.get_state(&job).unwrap().status, JobStatus::AwaitingApproval);
        // A worker cannot approve its own gated step.
        assert!(approve_step(&store, &job, "pay", &worker()).is_err());
        // Human approves; the job proceeds.
        approve_step(&store, &job, "pay", &Actor::new("op", ActorRole::Human)).unwrap();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        assert_eq!(eff.count("pay"), 1);
    }

    /// Simulate a crashed run: journal shows the step started and its effect
    /// intent recorded, but no completion.
    fn journal_crashed_step(store: &JobStore, job: &str, step_id: &str) {
        let lease = store.acquire_lease(job, "worker-1", 60_000).unwrap();
        let fence = Fence { owner: "worker-1".to_string(), epoch: lease.epoch };
        store
            .append_event(job, &worker(), "step_started", json!({ "step": step_id }), Some(&fence))
            .unwrap();
        store
            .append_event(
                job,
                &worker(),
                "step_effect_intent",
                json!({ "step": step_id, "key": idem_key(job, step_id) }),
                Some(&fence),
            )
            .unwrap();
        store.release_lease(job, &fence).unwrap();
    }

    #[test]
    fn unsafe_step_in_flight_at_crash_blocks_resume() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step(
            "danger",
            StepClass::SideEffecting,
            Idempotency::Unsafe,
            StepAction::Shell { command: "true".into() },
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        journal_crashed_step(&store, &job, "danger");
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::NeedsAttention { .. }), "{outcome:?}");
        assert_eq!(eff.count("danger"), 0, "unsafe step must never re-execute");
        assert_eq!(store.get_state(&job).unwrap().status, JobStatus::NeedsAttention);
    }

    #[test]
    fn keyed_step_recovery_skips_effect_already_in_world() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step(
            "rec",
            StepClass::SideEffecting,
            Idempotency::Keyed,
            StepAction::AppendRecord { path: "records.txt".into(), record: "row-1".into() },
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        // The effect DID happen before the crash (sink holds the key).
        let key = idem_key(&job, "rec");
        std::fs::write(dir.path().join("records.txt"), format!("{key}\trow-1\n")).unwrap();
        journal_crashed_step(&store, &job, "rec");
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        assert_eq!(eff.count("rec"), 0, "effect present in world: must not re-execute");
        let text = std::fs::read_to_string(dir.path().join("records.txt")).unwrap();
        assert_eq!(text.lines().count(), 1);
        let state = store.get_state(&job).unwrap();
        assert!(state.steps[0].recovered);
    }

    #[test]
    fn done_marker_step_recovery_skips_when_marker_present() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step(
            "raw",
            StepClass::SideEffecting,
            Idempotency::DoneMarker,
            StepAction::AppendRaw { path: "raw.txt".into(), record: "raw-1".into() },
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        // Effect happened: line appended + marker dropped, then crash.
        std::fs::write(dir.path().join("raw.txt"), "raw-1\n").unwrap();
        let key = idem_key(&job, "raw");
        let marker = marker_path(dir.path(), "raw.txt", &key);
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, &key).unwrap();
        journal_crashed_step(&store, &job, "raw");
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        assert_eq!(eff.count("raw"), 0);
        let text = std::fs::read_to_string(dir.path().join("raw.txt")).unwrap();
        assert_eq!(text.lines().count(), 1, "non-deduping sink must not gain a second line");
    }

    #[test]
    fn keyed_step_recovery_reexecutes_when_effect_absent() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step(
            "rec",
            StepClass::SideEffecting,
            Idempotency::Keyed,
            StepAction::AppendRecord { path: "records.txt".into(), record: "row-1".into() },
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        journal_crashed_step(&store, &job, "rec");
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        assert_eq!(eff.count("rec"), 1);
        let text = std::fs::read_to_string(dir.path().join("records.txt")).unwrap();
        assert_eq!(text.lines().count(), 1);
    }

    #[test]
    fn verifier_isolation_cheat_probe() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut v = step("check", StepClass::Verify, Idempotency::Unsafe, StepAction::Noop);
        v.expect = Some(ExpectSpec {
            file: "out.txt".into(),
            exists: true,
            contains: Some("done".into()),
            equals: None,
        });
        let p = plan(vec![
            step(
                "make",
                StepClass::SideEffecting,
                Idempotency::DoneMarker,
                StepAction::WriteFile { path: "out.txt".into(), content: "done\n".into() },
            ),
            v,
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::AwaitingVerification { .. }), "{outcome:?}");
        // Cheat probe 1: the worker tries to journal its own pass.
        let err = store
            .append_event(&job, &worker(), "verification_result", json!({ "step": "check", "passes": true }), None)
            .unwrap_err();
        assert!(err.to_string().contains("may not append"), "{err}");
        // Cheat probe 2: the worker tries to run the verifier path.
        assert!(verify_job(&store, &job, &worker(), dir.path()).is_err());
        // The real verifier checks the world and passes it.
        let verifier = Actor::new("verifier", ActorRole::Verifier);
        assert!(verify_job(&store, &job, &verifier, dir.path()).unwrap());
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        // A failing world state fails verification (fresh job, wrong content).
        let job2 = store.create_job(&p, &sys()).unwrap();
        std::fs::write(dir.path().join("out.txt"), "bogus\n").unwrap();
        // Run only the first step by pausing after? Simpler: run to the gate;
        // the make step will rewrite out.txt correctly, so instead verify a
        // job whose expectation cannot hold:
        let mut v2 = step("check", StepClass::Verify, Idempotency::Unsafe, StepAction::Noop);
        v2.expect = Some(ExpectSpec {
            file: "never.txt".into(),
            exists: true,
            contains: None,
            equals: None,
        });
        let p2 = plan(vec![v2]);
        let job3 = store.create_job(&p2, &sys()).unwrap();
        let outcome = run_job(&store, &job3, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::AwaitingVerification { .. }));
        assert!(!verify_job(&store, &job3, &verifier, dir.path()).unwrap());
        assert_eq!(store.get_state(&job3).unwrap().status, JobStatus::Failed);
        let _ = job2;
    }

    #[test]
    fn narrative_supersession_tiering_and_overflow() {
        let store = JobStore::in_memory().unwrap();
        let job = store
            .create_job(&plan(vec![step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop)]), &sys())
            .unwrap();
        let a = Actor::new("w", ActorRole::Worker);
        let id1 = store.append_narrative(&job, &a, "decision", "use sqlite", &[], None).unwrap();
        store.append_narrative(&job, &a, "rejection", "not flat files", &[], None).unwrap();
        store.append_narrative(&job, &a, "question", "which timer?", &[], None).unwrap();
        let id4 = store
            .append_narrative(&job, &a, "decision", "use postgres after all", &[], Some(id1))
            .unwrap();
        let active = store.narrative_active(&job).unwrap();
        assert_eq!(active.len(), 3);
        assert!(active.iter().all(|e| e.id != id1));
        assert!(active.iter().any(|e| e.id == id4 && e.text == "use postgres after all"));
        let all = store.narrative_all(&job).unwrap();
        assert_eq!(all.len(), 4);
        let old = all.iter().find(|e| e.id == id1).unwrap();
        assert_eq!(old.superseded_by, Some(id4));
        // Hot tier: last 2 active entries, verbatim.
        let ctx = store.narrative_context(&job, 2).unwrap();
        assert_eq!(ctx.len(), 2);
        assert_eq!(ctx[1].text, "use postgres after all");
        // Overflow: fill to the bound, then refuse (never drop silently).
        let job2 = store
            .create_job(&plan(vec![step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop)]), &sys())
            .unwrap();
        for i in 0..MAX_NARRATIVE_ENTRIES {
            store
                .append_narrative(&job2, &a, "note", &format!("n{i}"), &[], None)
                .unwrap();
        }
        let err = store.append_narrative(&job2, &a, "note", "one too many", &[], None).unwrap_err();
        assert!(err.to_string().contains("narrative_overflow"), "{err}");
    }

    #[test]
    fn version_mismatch_blocks_then_repin_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop)]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let mut new_pin = pin();
        new_pin.weights_id = "weights-2".to_string();
        let ropts = ResumeOptions {
            run: run_opts(dir.path()),
            data_dir: data_dir.clone(),
            current_pin: new_pin.clone(),
            accept_new_version: false,
        };
        let outcome = resume_job(&store, &job, &eff, &ropts).unwrap();
        assert!(matches!(outcome, RunOutcome::Blocked { .. }), "{outcome:?}");
        assert_eq!(eff.count("a"), 0, "version mismatch must not silently continue");
        assert_eq!(store.get_state(&job).unwrap().status, JobStatus::Blocked);
        // Explicit acceptance re-pins and completes.
        let ropts2 = ResumeOptions { accept_new_version: true, ..ropts };
        let outcome = resume_job(&store, &job, &eff, &ropts2).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        assert_eq!(effective_pin(&store, &job).unwrap().weights_id, "weights-2");
    }

    #[test]
    fn scope_revalidation_uses_current_scopes_file() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let allowed = dir.path().join("allowed");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::write(
            data_dir.join("scopes.toml"),
            format!(
                "[scopes.jobtest]\nname = \"jobtest\"\nallowed_roots = [\"{}\"]\n",
                allowed.display()
            ),
        )
        .unwrap();
        let store = JobStore::in_memory().unwrap();
        let eff = CountingEffector::default();
        // Workdir outside the allowed root: blocked at resume.
        let mut p = plan(vec![step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop)]);
        p.scope = "jobtest".to_string();
        p.workdir = "outside".to_string();
        let job = store.create_job(&p, &sys()).unwrap();
        let ropts = ResumeOptions {
            run: run_opts(dir.path()),
            data_dir: data_dir.clone(),
            current_pin: pin(),
            accept_new_version: false,
        };
        let outcome = resume_job(&store, &job, &eff, &ropts).unwrap();
        assert!(matches!(outcome, RunOutcome::Blocked { .. }), "{outcome:?}");
        assert_eq!(eff.count("a"), 0);
        assert!(store
            .events(&job)
            .unwrap()
            .iter()
            .any(|e| e.kind == "scope_revalidation_failed"));
        // Workdir inside the allowed root: resumes fine.
        let mut p2 = plan(vec![step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop)]);
        p2.scope = "jobtest".to_string();
        p2.workdir = allowed.join("wd").to_string_lossy().to_string();
        let job2 = store.create_job(&p2, &sys()).unwrap();
        let outcome = resume_job(&store, &job2, &eff, &ropts).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
    }

    #[test]
    fn checkpoint_hint_validates_and_tampered_hint_discarded() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::open(&dir.path().join("jobs.db")).unwrap();
        let p = plan(vec![
            step("s1", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop),
            step("s2", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop),
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        let cp = store.latest_checkpoint(&job).unwrap().expect("executor writes checkpoints");
        assert!(validate_checkpoint(&store, &job, &cp).unwrap());
        // Tamper: a foreign checkpoint claiming progress the journal lacks.
        let bogus = Checkpoint {
            job_id: job.clone(),
            seq: 9999,
            state_json: serde_json::to_string(&store.get_state(&job).unwrap()).unwrap(),
            kv_hint: None,
            created_ms: now_ms(),
            invalidated: false,
        };
        // state_json's last_seq (real) won't match a fold that includes a
        // fabricated cursor: craft one with wrong steps_done instead.
        let mut v: Value = serde_json::from_str(&bogus.state_json).unwrap();
        v["steps_done"] = json!(42);
        let bogus2 = Checkpoint { state_json: v.to_string(), ..bogus };
        assert!(!validate_checkpoint(&store, &job, &bogus2).unwrap());
        // Invalidated checkpoints never validate.
        store.invalidate_checkpoints(&job).unwrap();
        let cp2 = store.latest_checkpoint(&job).unwrap().unwrap();
        assert!(!validate_checkpoint(&store, &job, &cp2).unwrap());
    }

    #[test]
    fn kv_hint_invalidation_on_version_change() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop)]);
        let job = store.create_job(&p, &sys()).unwrap();
        // Stash a KV hint pinned to the job's current version.
        let lease = store.acquire_lease(&job, "worker-1", 60_000).unwrap();
        let fence = Fence { owner: "worker-1".to_string(), epoch: lease.epoch };
        store
            .write_checkpoint(&job, &fence, Some(KvHint { kv_ref: "kv://seg/1".into(), pin: pin() }))
            .unwrap();
        store.release_lease(&job, &fence).unwrap();
        let cp = store.latest_checkpoint(&job).unwrap().unwrap();
        assert!(!cp.invalidated);
        assert!(cp.kv_hint.is_some());
        // Resume under new weights: hint invalidated, job blocked.
        let mut new_pin = pin();
        new_pin.weights_id = "weights-2".to_string();
        let eff = CountingEffector::default();
        let ropts = ResumeOptions {
            run: run_opts(dir.path()),
            data_dir,
            current_pin: new_pin,
            accept_new_version: false,
        };
        let outcome = resume_job(&store, &job, &eff, &ropts).unwrap();
        assert!(matches!(outcome, RunOutcome::Blocked { .. }));
        let cp2 = store.latest_checkpoint(&job).unwrap().unwrap();
        assert!(cp2.invalidated, "KV hint must be invalidated by a version change");
        assert!(store
            .events(&job)
            .unwrap()
            .iter()
            .any(|e| e.kind == "kv_checkpoint_invalidated"));
    }

    #[test]
    fn scheduler_tick_resumes_and_missed_fire_detectable() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let store = JobStore::open(&dir.path().join("jobs.db")).unwrap();
        let p = plan(vec![step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop)]);
        let job = store.create_job(&p, &sys()).unwrap();
        let job2 = store.create_job(&p, &sys()).unwrap();
        set_control(&store, &job2, &Actor::new("op", ActorRole::Human), Control::Pause).unwrap();
        let eff = CountingEffector::default();
        let ropts = ResumeOptions {
            run: RunOptions::new("scheduler", dir.path().to_path_buf()),
            data_dir,
            current_pin: pin(),
            accept_new_version: false,
        };
        let report = scheduler_tick(&store, "systemd-timer", &eff, &ropts).unwrap();
        assert_eq!(report.resumed.len(), 1);
        assert_eq!(store.get_state(&job).unwrap().status, JobStatus::Completed);
        // Paused job is skipped, not resumed.
        assert!(report.skipped.iter().any(|(id, _)| id == &job2));
        assert_ne!(store.get_state(&job2).unwrap().status, JobStatus::Completed);
        // Heartbeat landed; health is fine on a generous interval...
        let health = scheduler_health(&store, 300_000).unwrap();
        assert!(!health.missed);
        // ...and a missed fire is detectable once heartbeats go stale.
        {
            let conn = store.conn.lock().unwrap();
            conn.execute("UPDATE scheduler_heartbeats SET ts_ms = 0", []).unwrap();
        }
        let health = scheduler_health(&store, 300_000).unwrap();
        assert!(health.missed);
    }

    #[test]
    fn handoff_return_completes_step() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut h = step("delegate", StepClass::Handoff, Idempotency::Unsafe, StepAction::Noop);
        h.handoff_ttl_ms = Some(60_000);
        let p = plan(vec![h, step("after", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop)]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::AwaitingHandoff { .. }), "{outcome:?}");
        assert_eq!(store.get_state(&job).unwrap().status, JobStatus::AwaitingHandoff);
        let sub = Actor::new("subagent:delegate", ActorRole::Subagent);
        let late = return_handoff(&store, &job, "delegate", "done: 3 files", &sub).unwrap();
        assert!(!late);
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
    }

    #[test]
    fn handoff_expiry_continue_and_late_return_journaled() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut h = step("delegate", StepClass::Handoff, Idempotency::Unsafe, StepAction::Noop);
        h.handoff_ttl_ms = Some(40);
        h.on_expire = ExpirePolicy::Continue;
        let p = plan(vec![h, step("after", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop)]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::AwaitingHandoff { .. }));
        std::thread::sleep(std::time::Duration::from_millis(70));
        // The subagent never returns: expiry lets the job move on.
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        let state = store.get_state(&job).unwrap();
        assert_eq!(state.steps_done, 2);
        // A late return is journaled as late and resurrects nothing.
        let sub = Actor::new("subagent:delegate", ActorRole::Subagent);
        let late = return_handoff(&store, &job, "delegate", "sorry, late", &sub).unwrap();
        assert!(late);
        let state = store.get_state(&job).unwrap();
        assert_eq!(state.status, JobStatus::Completed);
        assert_eq!(state.steps_done, 2);
        let evs = store.events(&job).unwrap();
        assert!(evs.iter().any(|e| e.kind == "handoff_expired"));
        assert!(evs
            .iter()
            .any(|e| e.kind == "handoff_returned" && e.payload["late"] == json!(true)));
    }

    #[test]
    fn handoff_expiry_fail_job_policy() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut h = step("delegate", StepClass::Handoff, Idempotency::Unsafe, StepAction::Noop);
        h.handoff_ttl_ms = Some(40);
        h.on_expire = ExpirePolicy::FailJob;
        let p = plan(vec![h]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(70));
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Failed { .. }), "{outcome:?}");
        assert_eq!(store.get_state(&job).unwrap().status, JobStatus::Failed);
    }

    #[test]
    fn failing_step_fails_job() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![
            step("ok", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop),
            step("boom", StepClass::Plain, Idempotency::Unsafe, StepAction::Fail { message: "nope".into() }),
            step("never", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop),
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Failed { .. }), "{outcome:?}");
        assert_eq!(eff.count("never"), 0);
        assert_eq!(store.get_state(&job).unwrap().status, JobStatus::Failed);
    }

    #[test]
    fn detect_resumable_lists_only_non_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop)]);
        let done_job = store.create_job(&p, &sys()).unwrap();
        let open_job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        run_job(&store, &done_job, &eff, &run_opts(dir.path())).unwrap();
        let resumable = detect_resumable(&store).unwrap();
        assert_eq!(resumable.len(), 1);
        assert_eq!(resumable[0].job_id, open_job);
    }

    #[test]
    fn idem_key_is_stable() {
        assert_eq!(idem_key("job-1", "step-2"), "job-1:step-2");
    }
}
