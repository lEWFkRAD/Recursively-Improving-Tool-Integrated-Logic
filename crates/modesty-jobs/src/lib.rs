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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read as _, Write as _};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use modesty_effects::path_contains_component_subsequence;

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

/// Generate a process-unique lease owner id so two concurrent invocations of
/// the same CLI/scheduler binary can never share an owner string and collide
/// on the same lease epoch.
pub fn unique_owner(prefix: &str) -> String {
    let short = Uuid::new_v4().simple().to_string();
    format!("{prefix}:{}:{}", std::process::id(), &short[..8])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionPin {
    pub weights_id: String,
    pub quantization: String,
    pub loop_config: String,
    pub engine_build: String,
    pub plan_schema: u32,
    /// Inference engine identifier (e.g. `"kiln"`, `"basalt"`, `"remote"`).
    /// Empty for legacy v1 plans that did not record engine identity.
    #[serde(default)]
    pub engine: String,
    /// Content hash of the base model pack (e.g. Kiln `BASALTMF` meta/weights digest).
    #[serde(default)]
    pub model_sha256: String,
    /// Active Kiln surgical RSI overlay pin (e.g. `"0:base"` or `"3:rsi-20261203"`).
    /// Pinning this allows `X-Kiln-Overlay` routing across zero-restart promotions.
    #[serde(default)]
    pub overlay_id: String,
    /// Active loop schedule mode (e.g. `"exact"`, `"contrastive"`, `"pass2"`).
    #[serde(default)]
    pub loop_mode: String,
    /// Active KV compaction policy (e.g. `"res2"`, `"fp8"`, `"shared"`).
    #[serde(default)]
    pub kv_compaction: String,
}

impl VersionPin {
    /// Pin for the code in this binary. Weights / loop config default to
    /// "unknown" and are supplied by the caller when known; an "unknown"
    /// field never silently matches a known one on resume.
    pub fn current(
        engine_build: &str,
        weights_id: &str,
        loop_config: &str,
        quantization: &str,
    ) -> Self {
        Self {
            weights_id: weights_id.to_string(),
            quantization: quantization.to_string(),
            loop_config: loop_config.to_string(),
            engine_build: engine_build.to_string(),
            plan_schema: PLAN_SCHEMA_VERSION,
            engine: String::new(),
            model_sha256: String::new(),
            overlay_id: String::new(),
            loop_mode: String::new(),
            kv_compaction: String::new(),
        }
    }

    /// Construct a full Kiln-native version pin including overlay, loop mode,
    /// KV compaction mode, and base pack digest.
    #[allow(clippy::too_many_arguments)]
    pub fn for_kiln(
        engine_build: &str,
        weights_id: &str,
        model_sha256: &str,
        overlay_id: &str,
        loop_config: &str,
        loop_mode: &str,
        quantization: &str,
        kv_compaction: &str,
    ) -> Self {
        Self {
            weights_id: weights_id.to_string(),
            quantization: quantization.to_string(),
            loop_config: loop_config.to_string(),
            engine_build: engine_build.to_string(),
            plan_schema: PLAN_SCHEMA_VERSION,
            engine: "kiln".to_string(),
            model_sha256: model_sha256.to_string(),
            overlay_id: overlay_id.to_string(),
            loop_mode: loop_mode.to_string(),
            kv_compaction: kv_compaction.to_string(),
        }
    }

    /// Build a `VersionPin` from a live `/v1/status` JSON response emitted by
    /// Kiln, Basalt, or another compatible local inference server.
    pub fn from_status_json(engine_build: &str, status: &Value) -> Result<Self> {
        let engine = status
            .get("engine")
            .and_then(|v| v.as_str())
            .unwrap_or("basalt")
            .to_string();
        let weights_id = status
            .get("model")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("/v1/status payload missing non-empty 'model' field"))?
            .to_string();
        let kiln = status.get("kiln");
        let model_sha256 = kiln
            .and_then(|k| k.get("model_sha256"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let loop_config = kiln
            .and_then(|k| k.get("loop_config"))
            .and_then(|v| v.as_str())
            .unwrap_or("core6-18/passes3")
            .to_string();
        let quantization = kiln
            .and_then(|k| k.get("quantization"))
            .and_then(|v| v.as_str())
            .unwrap_or("nvfp4")
            .to_string();
        let loop_mode = kiln
            .and_then(|k| k.get("default_loop_mode"))
            .and_then(|v| v.as_str())
            .unwrap_or(if engine == "kiln" { "exact" } else { "" })
            .to_string();
        let kv_compaction = kiln
            .and_then(|k| k.get("kv_compaction"))
            .and_then(|v| v.as_str())
            .unwrap_or(if engine == "kiln" { "res2" } else { "" })
            .to_string();
        let overlay_id = kiln
            .and_then(|k| k.get("overlays"))
            .and_then(|v| v.as_array())
            .and_then(|arr| {
                arr.iter()
                    .find(|o| o.get("active_default").and_then(|b| b.as_bool()) == Some(true))
                    .or_else(|| arr.first())
            })
            .map(|o| {
                let id = o
                    .get("id")
                    .and_then(|v| v.as_u64())
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "0".to_string());
                let tag = o.get("tag").and_then(|v| v.as_str()).unwrap_or("base");
                format!("{id}:{tag}")
            })
            .unwrap_or_default();

        Ok(Self {
            weights_id,
            quantization,
            loop_config,
            engine_build: engine_build.to_string(),
            plan_schema: PLAN_SCHEMA_VERSION,
            engine,
            model_sha256,
            overlay_id,
            loop_mode,
            kv_compaction,
        })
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
        if self.engine != other.engine {
            out.push("engine");
        }
        if self.model_sha256 != other.model_sha256 {
            out.push("model_sha256");
        }
        if self.overlay_id != other.overlay_id {
            out.push("overlay_id");
        }
        if self.loop_mode != other.loop_mode {
            out.push("loop_mode");
        }
        if self.kv_compaction != other.kv_compaction {
            out.push("kv_compaction");
        }
        out
    }
}

const MAX_SYNC_HTTP_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;

/// Reject CR/LF/NUL characters that could inject extra HTTP headers or split requests.
fn validate_http_token(label: &str, value: &str, allow_spaces: bool) -> Result<()> {
    let invalid = value
        .chars()
        .any(|c| c == '\r' || c == '\n' || c == '\0' || (!allow_spaces && c.is_ascii_whitespace()));
    if invalid {
        anyhow::bail!("invalid whitespace/CRLF in HTTP {label}");
    }
    Ok(())
}

/// Shared synchronous HTTP/1.1 helper for local Kiln/Basalt control calls without spinning up a
/// Tokio runtime. Enforces CRLF injection guards on host/path/headers and a bounded response cap.
fn sync_http_request(
    base_url: &str,
    method: &str,
    path_builder: impl FnOnce(&str) -> String,
    extra_headers: &[(&str, &str)],
    body: Option<&str>,
    timeout: Duration,
) -> Result<(String, String)> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let rest = trimmed
        .strip_prefix("http://")
        .ok_or_else(|| anyhow!("only http:// endpoints are supported (got '{trimmed}')"))?;
    let (host_port, base_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let req_path = path_builder(base_path);
    validate_http_token("method", method, false)?;
    validate_http_token("host", host_port, false)?;
    validate_http_token("path", &req_path, false)?;
    for (k, v) in extra_headers {
        validate_http_token("header name", k, false)?;
        validate_http_token("header value", v, true)?;
    }

    let addr = host_port
        .to_socket_addrs()
        .with_context(|| format!("failed to resolve endpoint host '{host_port}'"))?
        .next()
        .ok_or_else(|| anyhow!("no socket address resolved for '{host_port}'"))?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .with_context(|| format!("failed to connect to endpoint {addr}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let mut req = format!(
        "{method} {req_path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\nAccept: application/json\r\n"
    );
    if let Some(b) = body {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            b.len()
        ));
    }
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    if let Some(b) = body {
        req.push_str(b);
    }
    stream.write_all(req.as_bytes())?;

    let mut buf = Vec::new();
    stream
        .take(MAX_SYNC_HTTP_RESPONSE_BYTES)
        .read_to_end(&mut buf)?;
    let header_end = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed HTTP response from {req_path}"))?;
    let head = String::from_utf8_lossy(&buf[..header_end]);
    let body_bytes = &buf[header_end + 4..];
    let status_line = head.lines().next().unwrap_or("").to_string();
    let body_text = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        decode_chunked_body_bytes(body_bytes)
    } else {
        String::from_utf8_lossy(body_bytes).trim().to_string()
    };
    Ok((status_line, body_text))
}

/// Synchronously probe a local Kiln/Basalt `/v1/status` endpoint (pure std
/// socket, short timeout — safe on the synchronous `modesty jobs` path without
/// spinning up a Tokio runtime).
pub fn probe_status_pin(base_or_status_url: &str, engine_build: &str) -> Result<VersionPin> {
    let (status_line, body_trimmed) = sync_http_request(
        base_or_status_url,
        "GET",
        |base_path| {
            if base_path.ends_with("/status") {
                base_path.to_string()
            } else if base_path.ends_with("/v1") {
                format!("{base_path}/status")
            } else {
                format!("{base_path}/v1/status")
            }
        },
        &[],
        None,
        Duration::from_millis(500),
    )?;
    if !status_line.contains(" 200 ") {
        anyhow::bail!("status endpoint returned non-200: {status_line}");
    }
    let parsed: Value = serde_json::from_str(&body_trimmed)
        .with_context(|| "invalid JSON from status endpoint".to_string())?;
    VersionPin::from_status_json(engine_build, &parsed)
}

fn decode_chunked_body_bytes(raw: &[u8]) -> String {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let Some(rel) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_line = String::from_utf8_lossy(&raw[pos..pos + rel]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        pos = match pos.checked_add(rel + 2) {
            Some(p) => p,
            None => break,
        };
        if size == 0 {
            break;
        }
        let end = match pos.checked_add(size) {
            Some(e) if e <= raw.len() => e,
            _ => {
                out.extend_from_slice(&raw[pos..]);
                break;
            }
        };
        out.extend_from_slice(&raw[pos..end]);
        pos = end;
        if raw[pos..].starts_with(b"\r\n") {
            pos += 2;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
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
    /// Agentic milestone: drives Modesty's turn loop (with Kiln priority /
    /// overlay / loop-mode headers and optional git worktree commit/rollback).
    AgentMilestone,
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
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExpectSpec {
    /// File path relative to the job workdir (optional when verifying via command/git).
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub exists: bool,
    #[serde(default)]
    pub contains: Option<String>,
    #[serde(default)]
    pub equals: Option<String>,
    /// Forward-execution verification command run by the Verifier in workdir
    /// (must exit 0 to pass).
    #[serde(default)]
    pub command: Option<String>,
    /// Protected repo-relative paths/prefixes (e.g. `["tests/"]`) that the
    /// worker must NOT have modified since `base_git_sha`.
    #[serde(default)]
    pub immutable_paths: Vec<String>,
    /// Git commit SHA recorded at job start for `immutable_paths` diff checks.
    #[serde(default)]
    pub base_git_sha: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepAction {
    Noop,
    SleepMs {
        ms: u64,
    },
    /// Keyed sink: appends `record` unless the idempotency key is already
    /// present in the file (models a downstream sink honoring keys).
    AppendRecord {
        path: String,
        record: String,
    },
    /// Non-deduping sink: appends unconditionally, but the effect drops a
    /// done-marker sidecar so recovery can detect it happened.
    AppendRaw {
        path: String,
        record: String,
    },
    WriteFile {
        path: String,
        content: String,
    },
    Shell {
        command: String,
    },
    Fail {
        message: String,
    },
    /// Agentic milestone executed by `ModestyRuntime`'s turn loop with Kiln
    /// background priority, pinned overlay, and optional post-milestone verify
    /// command + git worktree commit/rollback.
    AgentMilestone {
        prompt: String,
        #[serde(default = "default_milestone_turns")]
        max_turns: u32,
        #[serde(default)]
        loop_mode: Option<String>,
        #[serde(default)]
        readonly_tir: bool,
        #[serde(default)]
        verify_cmd: Option<String>,
    },
}

fn default_milestone_turns() -> u32 {
    8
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
                | StepAction::AgentMilestone {
                    readonly_tir: false,
                    ..
                }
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
    /// Optional git repository root for isolated per-job `git worktree`
    /// checkpoints & saga rollback.
    #[serde(default)]
    pub git_repo: Option<String>,
    /// Optional git base ref/SHA from which the job worktree was branched.
    #[serde(default)]
    pub git_base_ref: Option<String>,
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
            anyhow::bail!(
                "plan pin plan_schema {} does not match plan schema {}",
                self.pin.plan_schema,
                self.schema
            );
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
                    let Some(exp) = &step.expect else {
                        anyhow::bail!("verify step '{}' has no expect spec", step.id);
                    };
                    if exp.file.trim().is_empty()
                        && exp
                            .command
                            .as_deref()
                            .map(str::trim)
                            .unwrap_or("")
                            .is_empty()
                        && exp.immutable_paths.is_empty()
                    {
                        anyhow::bail!(
                            "verify step '{}' expect spec must specify file, command, or immutable_paths",
                            step.id
                        );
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

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Control {
    #[default]
    Run,
    Pause,
    StopAtCheckpoint,
    Kill,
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
    /// Cumulative active step-execution wall time in milliseconds (excludes
    /// parked wait time such as overnight human approvals or pauses).
    pub active_wall_ms: i64,
    /// Timestamp when the currently in-flight step started, if any.
    pub in_flight_since_ms: Option<i64>,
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
    // Apply any append-only `plan_amended` events in journal order to derive
    // the effective step list (original outer steps & final verifier remain
    // immutable).
    let mut effective_plan = plan.clone();
    for ev in events {
        if ev.kind == "plan_amended" {
            if let (Some(after_id), Some(new_val)) = (
                ev.payload.get("insert_after").and_then(|v| v.as_str()),
                ev.payload.get("steps"),
            ) {
                if let Ok(new_steps) = serde_json::from_value::<Vec<StepSpec>>(new_val.clone()) {
                    if let Some(pos) = effective_plan.steps.iter().position(|s| s.id == after_id) {
                        let insert_at = pos + 1;
                        let mut existing: HashSet<String> =
                            effective_plan.steps.iter().map(|s| s.id.clone()).collect();
                        let mut offset = 0usize;
                        for ns in new_steps {
                            if ns.class != StepClass::Verify && existing.insert(ns.id.clone()) {
                                effective_plan.steps.insert(insert_at + offset, ns);
                                offset += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    let mut steps: Vec<StepState> = effective_plan
        .steps
        .iter()
        .map(|s| StepState {
            id: s.id.clone(),
            status: StepStatus::Pending,
            attempts: 0,
            recovered: false,
        })
        .collect();
    let step_idx: HashMap<String, usize> = effective_plan
        .steps
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id.clone(), i))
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
    let mut active_wall_ms: i64 = 0;
    let mut active_span_start: Option<i64> = None;
    let mut last_seq = 0;

    for ev in events {
        last_seq = ev.seq;
        let p = &ev.payload;
        let sid = p.get("step").and_then(|v| v.as_str());
        let close_active_span = |start: &mut Option<i64>, total: &mut i64, ts: i64| {
            if let Some(s) = start.take() {
                *total += (ts - s).max(0);
            }
        };
        match ev.kind.as_str() {
            "job_created" => created_ms = ev.ts_ms,
            "control_set" => {
                if let Some(c) = p
                    .get("control")
                    .and_then(|v| v.as_str())
                    .and_then(Control::parse)
                {
                    control = c;
                    if control != Control::Run {
                        close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
                    }
                }
            }
            "step_started" => {
                if active_span_start.is_none() {
                    active_span_start = Some(ev.ts_ms);
                }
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
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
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
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
                if let Some(&i) = sid.and_then(|s| step_idx.get(s)) {
                    steps[i].status = StepStatus::Failed;
                }
            }
            "approval_requested" | "handoff_started" => {
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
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
            "job_completed" => {
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
                has_completed = true;
            }
            "completion_report" => has_report = true,
            "job_failed" => {
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
                has_failed = true;
            }
            "job_killed" => {
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
                has_killed = true;
            }
            "job_stopped" => {
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
                has_stopped = true;
            }
            "budget_exceeded" => {
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
                has_budget = true;
            }
            "unsafe_resume_blocked" => {
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
                needs_attention = true;
                block_reason = p
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
            }
            "version_mismatch" | "scope_revalidation_failed" => {
                block_reason = Some(ev.kind.clone());
            }
            "job_repinned" if matches!(block_reason.as_deref(), Some("version_mismatch")) => {
                block_reason = None;
            }
            "scope_revalidated"
                if matches!(block_reason.as_deref(), Some("scope_revalidation_failed")) =>
            {
                block_reason = None;
            }
            _ => {}
        }
    }

    let steps_done = steps
        .iter()
        .filter(|s| s.status == StepStatus::Done)
        .count() as u32;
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
        let step = &effective_plan.steps[i];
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
        plan: effective_plan,
        status,
        control,
        steps,
        current_step,
        loop_passes_used,
        steps_done,
        created_ms,
        active_wall_ms,
        in_flight_since_ms: active_span_start,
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
             PRAGMA busy_timeout = 5000;
             PRAGMA wal_autocheckpoint = 1000;
             PRAGMA journal_size_limit = 8388608;
             PRAGMA wal_checkpoint(PASSIVE);",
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
        self.append_event(&job_id, actor, "job_created", json!({ "plan": plan }), None)?;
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
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
            v.get("plan")
                .cloned()
                .ok_or_else(|| anyhow!("job_created event has no plan"))?,
        )?;
        Ok(plan)
    }

    pub fn events(&self, job_id: &str) -> Result<Vec<JournalEvent>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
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
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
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
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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

    /// Prefix-cache-friendly hot tier (for Kiln's RadixPrefixTree + CoW):
    /// places all active `pinned_kinds` (e.g. `["constraint", "decision"]`)
    /// in a stable prefix, then appends a block-aligned window of the remaining
    /// active entries. Advancing the start offset only on `block_size`
    /// boundaries avoids shifting token 0 on every append (which would
    /// invalidate 100% of KV prefix cache every turn).
    pub fn narrative_context_stable(
        &self,
        job_id: &str,
        pinned_kinds: &[&str],
        block_size: usize,
    ) -> Result<Vec<NarrativeEntry>> {
        let all = self.narrative_active(job_id)?;
        let mut pinned = Vec::new();
        let mut rest = Vec::new();
        for entry in all {
            if pinned_kinds.iter().any(|k| *k == entry.kind) {
                pinned.push(entry);
            } else {
                rest.push(entry);
            }
        }
        let bs = block_size.max(1);
        let tail_start = if rest.len() <= bs * 2 {
            0
        } else {
            ((rest.len() - bs - 1) / bs) * bs
        };
        pinned.extend(rest.into_iter().skip(tail_start));
        Ok(pinned)
    }

    // -- leases ---------------------------------------------------------------

    pub fn acquire_lease(&self, job_id: &str, owner: &str, ttl_ms: i64) -> Result<Lease> {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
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
            Some((cur_owner, cur_epoch, expires)) => {
                // Reject ANY live lease — even if cur_owner == owner — so two
                // concurrent processes sharing a prefix/name can never hijack
                // the same epoch. Live renewal must go through heartbeat_lease
                // with a verified Fence(owner, epoch).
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
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "DELETE FROM leases WHERE job_id = ?1 AND owner = ?2 AND epoch = ?3",
            params![job_id, fence.owner, fence.epoch],
        )?;
        Ok(())
    }

    pub fn lease(&self, job_id: &str) -> Result<Option<Lease>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        Ok(row.map(
            |(seq, state_json, kv_hint, created_ms, invalidated)| Checkpoint {
                job_id: job_id.to_string(),
                seq,
                state_json,
                kv_hint: kv_hint.and_then(|s| serde_json::from_str(&s).ok()),
                created_ms,
                invalidated: invalidated != 0,
            },
        ))
    }

    /// O(1) indexed lookup of the latest `control_set` event for a job without replaying
    /// the entire event journal.
    pub fn latest_control(&self, job_id: &str) -> Result<Option<Control>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload FROM events WHERE job_id = ?1 AND kind = 'control_set' ORDER BY seq DESC LIMIT 1",
                params![job_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(raw
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| {
                v.get("control")
                    .and_then(|c| c.as_str())
                    .and_then(Control::parse)
            }))
    }

    pub fn invalidate_checkpoints(&self, job_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO job_records(job_id, state_json, upto_seq) VALUES (?1, ?2, ?3)
             ON CONFLICT(job_id) DO UPDATE SET state_json = excluded.state_json,
             upto_seq = excluded.upto_seq
             WHERE excluded.upto_seq >= job_records.upto_seq",
            params![job_id, serde_json::to_string(&state)?, state.last_seq],
        )?;
        Ok(state)
    }

    pub fn cached_state(&self, job_id: &str) -> Result<Option<(String, i64)>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO scheduler_heartbeats(ts_ms, scheduler_id, detail) VALUES (?1, ?2, ?3)",
            params![now_ms(), scheduler_id, detail],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn last_scheduler_heartbeat(&self) -> Result<Option<i64>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let v: Option<i64> = conn
            .query_row("SELECT MAX(ts_ms) FROM scheduler_heartbeats", [], |r| {
                r.get(0)
            })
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
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO handoffs(handoff_id, job_id, step_id, worker_id, deadline_ms, status, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6)",
            params![handoff_id, job_id, step_id, worker_id, deadline_ms, now_ms()],
        )?;
        Ok(handoff_id)
    }

    pub fn close_handoff(
        &self,
        handoff_id: &str,
        status: &str,
        result: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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

    pub fn open_handoff_for(
        &self,
        job_id: &str,
        step_id: &str,
    ) -> Result<Option<(String, String, i64)>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
    /// Set to true by the heartbeat/watchdog thread if `Control::Kill` arrives
    /// or the executor loses its fenced lease mid-step.
    pub cancel: Arc<AtomicBool>,
    /// Active child process-group ID (Unix) so the watchdog can terminate an
    /// in-flight shell command immediately on Kill or lease loss.
    pub active_pgid: Arc<AtomicI32>,
}

/// Execution telemetry returned by `Effector::execute_with_meta` so real
/// Kiln `kiln_loop_passes`, milestone summaries, and git checkpoint SHAs are
/// billed and journaled accurately.
#[derive(Debug, Clone, Default)]
pub struct StepExecMeta {
    pub loop_passes: u64,
    pub summary: Option<String>,
    pub git_sha: Option<String>,
}

pub trait Effector: Send + Sync {
    fn execute(&self, step: &StepSpec, ctx: &EffectCtx) -> Result<()>;
    /// Execute a step and return observed execution telemetry (real loop-passes,
    /// concise milestone summary, git commit SHA). Default delegates to
    /// [`Self::execute`] and bills `step.loop_passes`.
    fn execute_with_meta(&self, step: &StepSpec, ctx: &EffectCtx) -> Result<StepExecMeta> {
        self.execute(step, ctx)?;
        Ok(StepExecMeta {
            loop_passes: step.loop_passes,
            summary: None,
            git_sha: None,
        })
    }
    /// Recovery probe: is this step's effect already present in the world?
    fn effect_present(&self, step: &StepSpec, ctx: &EffectCtx) -> bool;
}

/// Canonicalize the deepest existing ancestor of `path` and re-attach the
/// normalized non-existent suffix, preventing symlink and `..` bypasses.
fn canonicalize_best_effort(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let norm = modesty_effects::normalize_lexical(&abs);
    if let Ok(c) = std::fs::canonicalize(&norm) {
        return c;
    }
    let mut cur = norm.as_path();
    let mut suffix = Vec::new();
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            suffix.push(name.to_os_string());
        }
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            let mut full = canon_parent;
            for part in suffix.into_iter().rev() {
                full.push(part);
            }
            return full;
        }
        cur = parent;
    }
    norm
}

/// Resolve `rel` strictly inside `workdir`, rejecting absolute paths outside
/// `workdir` and `..` / symlink escapes.
fn resolve_confined(workdir: &Path, rel: &str) -> Result<PathBuf> {
    let base = canonicalize_best_effort(workdir);
    let p = Path::new(rel);
    let candidate = if p.is_absolute() {
        canonicalize_best_effort(p)
    } else {
        canonicalize_best_effort(&base.join(p))
    };
    if !candidate.starts_with(&base) {
        anyhow::bail!(
            "path '{}' resolves to {} which escapes job workdir {}",
            rel,
            candidate.display(),
            base.display()
        );
    }
    Ok(candidate)
}

fn resolve(workdir: &Path, rel: &str) -> PathBuf {
    let p = Path::new(rel);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        workdir.join(p)
    }
}

fn marker_path(workdir: &Path, rel: &str, key: &str) -> Result<PathBuf> {
    let file = resolve_confined(workdir, rel)?;
    let safe: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    Ok(file.with_extension("markers").join(format!("{safe}.done")))
}

fn kill_pgid(pgid: i32) {
    if pgid <= 0 {
        return;
    }
    #[cfg(unix)]
    {
        let target = format!("-{pgid}");
        let _ = std::process::Command::new("kill")
            .args(["-TERM", "--", &target])
            .status();
        std::thread::sleep(Duration::from_millis(50));
        let _ = std::process::Command::new("kill")
            .args(["-KILL", "--", &target])
            .status();
    }
    #[cfg(windows)]
    {
        modesty_effects::kill_process_tree(pgid as u32);
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pgid;
    }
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
                let deadline = std::time::Instant::now() + Duration::from_millis(*ms);
                while std::time::Instant::now() < deadline {
                    if ctx.cancel.load(Ordering::SeqCst) {
                        anyhow::bail!("cancelled mid-step");
                    }
                    let rem = deadline.saturating_duration_since(std::time::Instant::now());
                    std::thread::sleep(rem.min(Duration::from_millis(25)));
                }
                Ok(())
            }
            StepAction::Fail { message } => anyhow::bail!("step failed: {message}"),
            StepAction::AgentMilestone { .. } => {
                anyhow::bail!(
                    "AgentMilestone steps require a runtime milestone effector (run via ModestyRuntime / `job` tool)"
                )
            }
            StepAction::AppendRecord { path, record } => {
                let file = resolve_confined(&ctx.workdir, path)?;
                if let Some(parent) = file.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                if self.effect_present(step, ctx) {
                    return Ok(()); // keyed sink dedupes
                }
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&file)?;
                writeln!(f, "{}\t{}", ctx.idem_key, record)?;
                f.sync_all()?;
                Ok(())
            }
            StepAction::AppendRaw { path, record } => {
                let file = resolve_confined(&ctx.workdir, path)?;
                if let Some(parent) = file.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&file)?;
                writeln!(f, "{}", record)?;
                f.sync_all()?;
                // Done-marker: fsynced sibling marker so recovery can prove
                // the append landed.
                let marker = marker_path(&ctx.workdir, path, &ctx.idem_key)?;
                if let Some(parent) = marker.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut mf = std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(&marker)?;
                mf.write_all(ctx.idem_key.as_bytes())?;
                mf.sync_all()?;
                Ok(())
            }
            StepAction::WriteFile { path, content } => {
                let file = resolve_confined(&ctx.workdir, path)?;
                if let Some(parent) = file.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                // Atomic write: sibling temp file + fsync + rename so a crash
                // mid-write never leaves a torn/empty target file.
                let tmp = file.with_extension(format!(
                    "tmp.{}.{}",
                    std::process::id(),
                    &Uuid::new_v4().simple().to_string()[..8]
                ));
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(&tmp)?;
                f.write_all(content.as_bytes())?;
                f.sync_all()?;
                drop(f);
                std::fs::rename(&tmp, &file)?;
                Ok(())
            }
            StepAction::Shell { command } => {
                let mut cmd = modesty_effects::build_sync_shell_command(command);
                cmd.current_dir(&ctx.workdir)
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped());
                let mut child = cmd
                    .spawn()
                    .with_context(|| format!("failed to spawn shell step: {command}"))?;
                let pgid = child.id() as i32;
                ctx.active_pgid.store(pgid, Ordering::SeqCst);
                // Drain stdout and stderr concurrently on background reader threads so commands
                // producing >64 KiB never block forever on full OS pipe buffers.
                let stdout_drain = child.stdout.take().map(|mut so| {
                    std::thread::spawn(move || {
                        let mut sink = [0u8; 8192];
                        while let Ok(n) = so.read(&mut sink) {
                            if n == 0 {
                                break;
                            }
                        }
                    })
                });
                let stderr_drain = child.stderr.take().map(|mut se| {
                    std::thread::spawn(move || {
                        const MAX_STDERR_BYTES: usize = 64 * 1024;
                        let mut captured = Vec::new();
                        let mut buf = [0u8; 8192];
                        while let Ok(n) = se.read(&mut buf) {
                            if n == 0 {
                                break;
                            }
                            if captured.len() < MAX_STDERR_BYTES {
                                let take = n.min(MAX_STDERR_BYTES - captured.len());
                                captured.extend_from_slice(&buf[..take]);
                            }
                        }
                        captured
                    })
                });
                let status = loop {
                    if ctx.cancel.load(Ordering::SeqCst) {
                        kill_pgid(pgid);
                        let _ = child.kill();
                        let _ = child.wait();
                        ctx.active_pgid.store(0, Ordering::SeqCst);
                        if let Some(h) = stdout_drain {
                            let _ = h.join();
                        }
                        if let Some(h) = stderr_drain {
                            let _ = h.join();
                        }
                        anyhow::bail!("shell step cancelled mid-execution");
                    }
                    match child.try_wait()? {
                        Some(st) => break st,
                        None => std::thread::sleep(Duration::from_millis(25)),
                    }
                };
                ctx.active_pgid.store(0, Ordering::SeqCst);
                if let Some(h) = stdout_drain {
                    let _ = h.join();
                }
                let stderr_buf = stderr_drain.and_then(|h| h.join().ok()).unwrap_or_default();
                if status.success() {
                    Ok(())
                } else {
                    anyhow::bail!(
                        "shell step exited {}: {}",
                        status,
                        String::from_utf8_lossy(&stderr_buf).trim()
                    )
                }
            }
        }
    }

    fn effect_present(&self, step: &StepSpec, ctx: &EffectCtx) -> bool {
        match &step.action {
            StepAction::AppendRecord { path, .. } => {
                let Ok(file) = resolve_confined(&ctx.workdir, path) else {
                    return false;
                };
                match std::fs::read_to_string(&file) {
                    Ok(text) => text
                        .lines()
                        .any(|l| l.split('\t').next() == Some(ctx.idem_key.as_str())),
                    Err(_) => false,
                }
            }
            StepAction::AppendRaw { path, .. } => marker_path(&ctx.workdir, path, &ctx.idem_key)
                .map(|m| m.exists())
                .unwrap_or(false),
            StepAction::WriteFile { path, content } => {
                let Ok(file) = resolve_confined(&ctx.workdir, path) else {
                    return false;
                };
                std::fs::read_to_string(&file)
                    .map(|t| t == *content)
                    .unwrap_or(false)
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
                let _ = store.release_lease(job_id, &fence);
                let _ = store.rebuild_cache(job_id);
                return Ok(RunOutcome::NeedsAttention {
                    reason: "narrative_overflow".to_string(),
                });
            }
            let _ = store.release_lease(job_id, &fence);
            let _ = store.rebuild_cache(job_id);
            return Err(e);
        }
    }

    // Heartbeat + mid-step kill/fencing watchdog thread (path-backed stores):
    // keeps the lease alive across long steps, and immediately cancels any
    // in-flight child process group if `Control::Kill` arrives or the lease is
    // lost to a takeover (zombie self-fencing).
    let stop_hb = Arc::new(AtomicBool::new(false));
    let cancel_step = Arc::new(AtomicBool::new(false));
    let lease_lost = Arc::new(AtomicBool::new(false));
    let active_pgid = Arc::new(AtomicI32::new(0));
    let hb_handle = match store.reopen()? {
        Some(hb_store) => {
            let stop = stop_hb.clone();
            let cancel = cancel_step.clone();
            let lost = lease_lost.clone();
            let pgid_ref = active_pgid.clone();
            let fence2 = fence.clone();
            let job = job_id.to_string();
            let ttl = opts.lease_ttl_ms;
            Some(std::thread::spawn(move || {
                let hb_every = Duration::from_millis((ttl / 3).max(25) as u64);
                let poll_every = hb_every.min(Duration::from_millis(100));
                let mut last_hb = std::time::Instant::now();
                while !stop.load(Ordering::SeqCst) {
                    std::thread::sleep(poll_every);
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    if last_hb.elapsed() >= hb_every {
                        if hb_store.heartbeat_lease(&job, &fence2, ttl).is_err() {
                            lost.store(true, Ordering::SeqCst);
                            cancel.store(true, Ordering::SeqCst);
                            kill_pgid(pgid_ref.load(Ordering::SeqCst));
                            break;
                        }
                        last_hb = std::time::Instant::now();
                    }
                    // O(1) indexed lookup of the latest control_set event instead of replaying
                    // the entire event journal 10x/sec.
                    if let Ok(Some(ctrl)) = hb_store.latest_control(&job) {
                        if ctrl == Control::Kill {
                            cancel.store(true, Ordering::SeqCst);
                            kill_pgid(pgid_ref.load(Ordering::SeqCst));
                            break;
                        }
                    }
                }
            }))
        }
        None => None,
    };

    let outcome = run_loop(
        store,
        job_id,
        &plan,
        effector,
        opts,
        &fence,
        &worker,
        &cancel_step,
        &lease_lost,
        &active_pgid,
    );
    stop_hb.store(true, Ordering::SeqCst);
    if let Some(h) = hb_handle {
        let _ = h.join();
    }
    // Keep derived `job_records` cache synchronized with the journal on exit
    // (terminal or parked) so external readers & DB queries never see stale `pending`.
    let _ = store.rebuild_cache(job_id);
    // Always release the lease on exit (terminal OR parked), so immediate
    // resume after approval/unpause from another client doesn't stall on a
    // leftover TTL. (A fenced-out worker's release is a harmless no-op.)
    let _ = store.release_lease(job_id, &fence);
    outcome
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

#[allow(clippy::too_many_arguments)]
fn run_loop(
    store: &JobStore,
    job_id: &str,
    plan: &JobPlan,
    effector: &dyn Effector,
    opts: &RunOptions,
    fence: &Fence,
    worker: &Actor,
    cancel_step: &Arc<AtomicBool>,
    lease_lost: &Arc<AtomicBool>,
    active_pgid: &Arc<AtomicI32>,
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
        // Check completion BEFORE budget caps so a job finishing on exact `max_steps`
        // or `max_loop_passes` completes cleanly instead of falsely parking as BudgetParked.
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
        // Active wall-clock budget excludes parked/human-wait time (overnight
        // approvals or pauses do not burn execution budget).
        let active_ms = state.active_wall_ms.saturating_add(
            state
                .in_flight_since_ms
                .map(|s| (now_ms() - s).max(0))
                .unwrap_or(0),
        );
        if active_ms > (plan.budget.max_wall_secs as i64).saturating_mul(1000) {
            fenced_append(
                store,
                job_id,
                worker,
                "budget_exceeded",
                json!({ "which": "max_wall_secs", "active_wall_ms": active_ms }),
                fence,
            )?;
            return Ok(RunOutcome::BudgetParked {
                reason: "max_wall_secs".to_string(),
            });
        }
        let step = &state.plan.steps[idx];
        let sstate = &state.steps[idx];
        let ctx = EffectCtx {
            job_id: job_id.to_string(),
            step_id: step.id.clone(),
            idem_key: idem_key(job_id, &step.id),
            workdir: workdir.clone(),
            cancel: cancel_step.clone(),
            active_pgid: active_pgid.clone(),
        };
        let durable_effect = step.action.is_side_effecting()
            && matches!(
                step.class,
                StepClass::SideEffecting | StepClass::ConfirmFirst
            );

        // Class gates.
        match step.class {
            StepClass::ConfirmFirst if !state.approvals.iter().any(|a| a == &step.id) => {
                let already = store.events(job_id)?.iter().any(|e| {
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
            && matches!(
                sstate.status,
                StepStatus::Started | StepStatus::EffectIntent
            )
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
        let exec_meta = match effector.execute_with_meta(step, &ctx) {
            Ok(meta) => meta,
            Err(e) => {
                if lease_lost.load(Ordering::SeqCst) {
                    anyhow::bail!("FENCED: lease lost mid-step '{}'", step.id);
                }
                if cancel_step.load(Ordering::SeqCst) {
                    if let Ok(latest) = store.get_state(job_id) {
                        if latest.control == Control::Kill {
                            fenced_append(
                                store,
                                job_id,
                                worker,
                                "job_killed",
                                json!({ "step": step.id }),
                                fence,
                            )?;
                            return Ok(RunOutcome::Killed);
                        }
                    }
                }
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
        };
        if hook_matches(&opts.crash_after_effect_step, &step.id) {
            // Chaos hook: die after the effect, before journaling completion.
            // This is the exact gap the idempotency protocol exists for.
            std::process::abort();
        }
        let charged_passes = exec_meta.loop_passes;
        fenced_append(
            store,
            job_id,
            worker,
            "step_completed",
            json!({
                "step": step.id,
                "loop_passes": charged_passes,
                "git_sha": exec_meta.git_sha,
            }),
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
                "loop_passes": charged_passes,
                "speculative": step.class == StepClass::Speculable,
                "summary": exec_meta.summary,
                "git_sha": exec_meta.git_sha,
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
    let _ = store.rebuild_cache(job_id);
    Ok(late)
}

// ---------------------------------------------------------------------------
// Control plane, approvals, verification (verifier-isolated)
// ---------------------------------------------------------------------------

pub fn set_control(store: &JobStore, job_id: &str, actor: &Actor, control: Control) -> Result<()> {
    let state = store.get_state(job_id)?;
    if state.status.is_terminal() {
        anyhow::bail!(
            "cannot set control on terminal job {job_id} (status {:?})",
            state.status
        );
    }
    store.append_event(
        job_id,
        actor,
        "control_set",
        json!({ "control": control.as_str() }),
        None,
    )?;
    let _ = store.rebuild_cache(job_id);
    Ok(())
}

pub fn approve_step(store: &JobStore, job_id: &str, step_id: &str, actor: &Actor) -> Result<()> {
    let state = store.get_state(job_id)?;
    if state.status.is_terminal() {
        anyhow::bail!(
            "cannot approve step on terminal job {job_id} (status {:?})",
            state.status
        );
    }
    store.append_event(
        job_id,
        actor,
        "approval_granted",
        json!({ "step": step_id }),
        None,
    )?;
    let _ = store.rebuild_cache(job_id);
    Ok(())
}

pub fn deny_step(store: &JobStore, job_id: &str, step_id: &str, actor: &Actor) -> Result<()> {
    let state = store.get_state(job_id)?;
    if state.status.is_terminal() {
        anyhow::bail!(
            "cannot deny step on terminal job {job_id} (status {:?})",
            state.status
        );
    }
    store.append_event(
        job_id,
        actor,
        "approval_denied",
        json!({ "step": step_id }),
        None,
    )?;
    let _ = store.rebuild_cache(job_id);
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
        anyhow::bail!(
            "job {job_id} is not awaiting verification (status {:?})",
            state.status
        );
    }
    let idx = state
        .current_step
        .ok_or_else(|| anyhow!("no current step"))?;
    let step = &state.plan.steps[idx];
    let expect = step
        .expect
        .as_ref()
        .ok_or_else(|| anyhow!("verify step has no expect spec"))?;
    let workdir = job_workdir(&state.plan, workdir_root);
    let mut passes = true;
    let mut detail = String::new();

    if !expect.file.trim().is_empty() {
        let file = resolve_confined(&workdir, &expect.file)?;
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
    }

    // Immutable-path anti-tampering check: fail immediately if the worker
    // modified any protected test or verifier path since `base_git_sha`.
    if passes && !expect.immutable_paths.is_empty() {
        let base_ref = expect
            .base_git_sha
            .as_deref()
            .or(state.plan.git_base_ref.as_deref())
            .unwrap_or("HEAD");
        match git_changed_paths(&workdir, base_ref) {
            Ok(changed) => {
                let violated: Vec<String> = changed
                    .into_iter()
                    .filter(|p| {
                        expect.immutable_paths.iter().any(|prot| {
                            let prot = prot.trim_end_matches('/');
                            p == prot || p.starts_with(&format!("{prot}/"))
                        })
                    })
                    .collect();
                if !violated.is_empty() {
                    passes = false;
                    detail = format!(
                        "immutable verifier/test paths modified by worker: {}",
                        violated.join(", ")
                    );
                }
            }
            Err(e) => {
                passes = false;
                detail = format!("immutable path check failed: {e:#}");
            }
        }
    }

    // Forward-execution verification command run directly against the world.
    if passes {
        if let Some(cmd_str) = expect
            .command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let out = modesty_effects::build_sync_shell_command(cmd_str)
                .current_dir(&workdir)
                .output()
                .with_context(|| format!("failed to run verify command: {cmd_str}"))?;
            if !out.status.success() {
                passes = false;
                let stderr = String::from_utf8_lossy(&out.stderr);
                let stdout = String::from_utf8_lossy(&out.stdout);
                let snippet = if !stderr.trim().is_empty() {
                    stderr.trim()
                } else {
                    stdout.trim()
                };
                detail = format!(
                    "verify command exited {}: {}",
                    out.status,
                    snippet.chars().take(240).collect::<String>()
                );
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
    let _ = store.rebuild_cache(job_id);
    Ok(passes)
}

// ---------------------------------------------------------------------------
// Append-only plan amendments, git worktree checkpoints, Kiln overlay pinning
// ---------------------------------------------------------------------------

/// Append-only plan amendment: inserts bounded repair/sub-steps immediately
/// after `insert_after_step`. Never deletes or alters existing steps, never
/// inserts after a `Verify` step, and never adds a `Verify` step.
pub fn amend_plan(
    store: &JobStore,
    job_id: &str,
    actor: &Actor,
    insert_after_step: &str,
    new_steps: Vec<StepSpec>,
    fence: Option<&Fence>,
) -> Result<i64> {
    if new_steps.is_empty() {
        anyhow::bail!("amend_plan requires at least one new step");
    }
    let state = store.get_state(job_id)?;
    if state.status.is_terminal() {
        anyhow::bail!(
            "amend_plan: cannot amend terminal job '{job_id}' (status {:?})",
            state.status
        );
    }
    let Some(pos) = state
        .plan
        .steps
        .iter()
        .position(|s| s.id == insert_after_step)
    else {
        anyhow::bail!("amend_plan: unknown anchor step '{insert_after_step}'");
    };
    if state.plan.steps[pos].class == StepClass::Verify {
        anyhow::bail!("amend_plan: cannot insert steps after verify step '{insert_after_step}'");
    }
    let existing: HashSet<&str> = state.plan.steps.iter().map(|s| s.id.as_str()).collect();
    let mut added = HashSet::new();
    for s in &new_steps {
        if s.id.trim().is_empty() {
            anyhow::bail!("amend_plan: new step has empty id");
        }
        if s.class == StepClass::Verify {
            anyhow::bail!("amend_plan: cannot insert a Verify step ('{}')", s.id);
        }
        if existing.contains(s.id.as_str()) || !added.insert(s.id.as_str()) {
            anyhow::bail!("amend_plan: duplicate step id '{}'", s.id);
        }
    }
    let mut candidate_plan = state.plan.clone();
    let insert_at = pos + 1;
    for (idx, step) in new_steps.iter().cloned().enumerate() {
        candidate_plan.steps.insert(insert_at + idx, step);
    }
    candidate_plan
        .validate()
        .context("amend_plan: amended plan violates step invariants")?;
    let seq = store.append_event(
        job_id,
        actor,
        "plan_amended",
        json!({ "insert_after": insert_after_step, "steps": new_steps }),
        fence,
    )?;
    let _ = store.rebuild_cache(job_id);
    Ok(seq)
}

/// Create (or reuse) an isolated `git worktree` for a durable job on branch
/// `modesty-job/<short-id>` and return the starting commit SHA.
pub fn prepare_job_worktree(
    repo: &Path,
    worktree_dir: &Path,
    job_id: &str,
    base_ref: Option<&str>,
) -> Result<String> {
    let base = base_ref.unwrap_or("HEAD");
    let sha_out = std::process::Command::new("git")
        .args(["rev-parse", base])
        .current_dir(repo)
        .output()
        .context("git rev-parse failed")?;
    if !sha_out.status.success() {
        anyhow::bail!(
            "git rev-parse {base} failed: {}",
            String::from_utf8_lossy(&sha_out.stderr).trim()
        );
    }
    let base_sha = String::from_utf8_lossy(&sha_out.stdout).trim().to_string();
    if worktree_dir.join(".git").exists() {
        return Ok(base_sha);
    }
    if let Some(parent) = worktree_dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let short: String = job_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(12)
        .collect();
    let branch = format!("modesty-job/{short}");
    let out = std::process::Command::new("git")
        .args(["worktree", "add", "-B", &branch])
        .arg(worktree_dir)
        .arg(&base_sha)
        .current_dir(repo)
        .output()
        .context("git worktree add failed")?;
    if !out.status.success() {
        anyhow::bail!(
            "git worktree add failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(base_sha)
}

/// Stage and commit clean milestone progress inside a job worktree; returns
/// `Ok(Some(sha))` if a commit was created or `Ok(None)` if tree was clean.
pub fn commit_milestone_checkpoint(
    worktree_dir: &Path,
    step_id: &str,
    title: &str,
) -> Result<Option<String>> {
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(worktree_dir)
        .output()
        .context("git status failed")?;
    if !status.status.success() {
        anyhow::bail!(
            "git status failed: {}",
            String::from_utf8_lossy(&status.stderr).trim()
        );
    }
    if String::from_utf8_lossy(&status.stdout).trim().is_empty() {
        return Ok(None);
    }
    let add = std::process::Command::new("git")
        .args(["add", "-A"])
        .current_dir(worktree_dir)
        .output()
        .context("git add failed")?;
    if !add.status.success() {
        anyhow::bail!(
            "git add failed: {}",
            String::from_utf8_lossy(&add.stderr).trim()
        );
    }
    let msg = if title.trim().is_empty() {
        format!("modesty-job checkpoint: {step_id}")
    } else {
        format!("modesty-job checkpoint({step_id}): {title}")
    };
    let commit = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Modesty Job",
            "-c",
            "user.email=modesty-job@local",
            "commit",
            "-m",
            &msg,
        ])
        .current_dir(worktree_dir)
        .output()
        .context("git commit failed")?;
    if !commit.status.success() {
        anyhow::bail!(
            "git commit failed: {}",
            String::from_utf8_lossy(&commit.stderr).trim()
        );
    }
    let rev = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(worktree_dir)
        .output()
        .context("git rev-parse HEAD failed")?;
    Ok(Some(
        String::from_utf8_lossy(&rev.stdout).trim().to_string(),
    ))
}

/// Saga/compensation rollback: reset a job worktree back to the last verified
/// commit SHA and remove untracked debris.
pub fn rollback_worktree_to(worktree_dir: &Path, sha: &str) -> Result<()> {
    let reset = std::process::Command::new("git")
        .args(["reset", "--hard", sha])
        .current_dir(worktree_dir)
        .output()
        .context("git reset failed")?;
    if !reset.status.success() {
        anyhow::bail!(
            "git reset --hard {sha} failed: {}",
            String::from_utf8_lossy(&reset.stderr).trim()
        );
    }
    let clean = std::process::Command::new("git")
        .args(["clean", "-fd"])
        .current_dir(worktree_dir)
        .output()
        .context("git clean failed")?;
    if !clean.status.success() {
        anyhow::bail!(
            "git clean failed: {}",
            String::from_utf8_lossy(&clean.stderr).trim()
        );
    }
    Ok(())
}

/// List all files modified or untracked in `worktree_dir` relative to `since_ref`.
pub fn git_changed_paths(worktree_dir: &Path, since_ref: &str) -> Result<Vec<String>> {
    let mut changed = HashSet::new();
    let diff = std::process::Command::new("git")
        .args(["diff", "--name-only", since_ref])
        .current_dir(worktree_dir)
        .output()
        .context("git diff failed")?;
    if !diff.status.success() {
        anyhow::bail!(
            "git diff --name-only {since_ref} failed: {}",
            String::from_utf8_lossy(&diff.stderr).trim()
        );
    }
    for line in String::from_utf8_lossy(&diff.stdout).lines() {
        let t = line.trim();
        if !t.is_empty() {
            changed.insert(t.to_string());
        }
    }
    let untracked = std::process::Command::new("git")
        .args(["ls-files", "--others", "--exclude-standard"])
        .current_dir(worktree_dir)
        .output()
        .context("git ls-files failed")?;
    if untracked.status.success() {
        for line in String::from_utf8_lossy(&untracked.stdout).lines() {
            let t = line.trim();
            if !t.is_empty() {
                changed.insert(t.to_string());
            }
        }
    }
    let mut out: Vec<String> = changed.into_iter().collect();
    out.sort();
    Ok(out)
}

/// Parse the numeric overlay ID and tag from a `VersionPin.overlay_id` string
/// (format `"<id>:<tag>"`, e.g. `"2:rsi-v8"`).
pub fn parse_overlay_pin(overlay_pin: &str) -> Option<(u32, &str)> {
    let (id_s, tag) = overlay_pin.split_once(':')?;
    let id = id_s.trim().parse::<u32>().ok()?;
    let tag = tag.trim();
    if tag.is_empty() {
        None
    } else {
        Some((id, tag))
    }
}

/// Pin or unpin an overlay on a local Kiln server (`POST` or `DELETE`
/// `/v1/rsi/overlays/:id/pin`) so zero-restart promotions never unload an
/// overlay while a durable job depends on it.
pub fn kiln_overlay_pin_op(
    base_url: &str,
    overlay_id: u32,
    holder: &str,
    pin: bool,
    kernel_token: Option<&str>,
) -> Result<()> {
    let method = if pin { "POST" } else { "DELETE" };
    let body = json!({ "holder": holder }).to_string();
    let mut headers: Vec<(&str, &str)> = Vec::new();
    if let Some(tok) = kernel_token.map(str::trim).filter(|s| !s.is_empty()) {
        headers.push(("X-Basalt-Kernel-Token", tok));
    }
    let (status_line, _) = sync_http_request(
        base_url,
        method,
        |base_path| {
            let prefix = if base_path.ends_with("/v1") {
                base_path.to_string()
            } else {
                format!("{base_path}/v1")
            };
            format!("{prefix}/rsi/overlays/{overlay_id}/pin")
        },
        &headers,
        Some(&body),
        Duration::from_millis(500),
    )?;
    if !status_line.contains(" 200 ") {
        anyhow::bail!("kiln overlay pin op failed: {status_line}");
    }
    Ok(())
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

#[derive(Debug, Default, Deserialize)]
struct JobScopeEntry {
    #[serde(default)]
    allowed_roots: Vec<String>,
    #[serde(default)]
    denied_subpaths: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct JobScopesFile {
    #[serde(default)]
    scopes: BTreeMap<String, JobScopeEntry>,
}

fn builtin_job_scopes() -> BTreeMap<String, JobScopeEntry> {
    let mut scopes = BTreeMap::new();
    scopes.insert(
        "code".to_string(),
        JobScopeEntry {
            allowed_roots: vec![
                "~/modesty".to_string(),
                "~/basalt-tir-rsi".to_string(),
                "~/melange".to_string(),
                "~/model-tests/basalt-inkling-20261121".to_string(),
                "~/recursive-self-improving-loopers".to_string(),
            ],
            denied_subpaths: vec!["bearden-ledger".to_string(), "bearden-portal".to_string()],
        },
    );
    scopes.insert(
        "accounting".to_string(),
        JobScopeEntry {
            allowed_roots: vec![
                "~/bearden-ledger".to_string(),
                "~/bearden-portal".to_string(),
            ],
            denied_subpaths: vec![],
        },
    );
    scopes.insert(
        "fleet".to_string(),
        JobScopeEntry {
            allowed_roots: vec![],
            denied_subpaths: vec!["~".to_string()],
        },
    );
    scopes.insert(
        "personal".to_string(),
        JobScopeEntry {
            allowed_roots: vec!["~/Documents".to_string(), "~/Notes".to_string()],
            denied_subpaths: vec!["bearden-ledger".to_string(), "bearden-portal".to_string()],
        },
    );
    scopes.insert("default".to_string(), JobScopeEntry::default());
    scopes
}

fn load_job_scopes_checked(data_dir: &Path) -> Result<BTreeMap<String, JobScopeEntry>> {
    let mut merged = builtin_job_scopes();
    let path = data_dir.join("scopes.toml");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(merged),
        Err(e) => {
            anyhow::bail!(
                "{} is invalid: {e}; refusing scope-checked access until it is fixed",
                path.display()
            );
        }
    };
    let parsed: JobScopesFile = toml::from_str(&text).map_err(|e| {
        anyhow!(
            "{} is invalid: {e}; refusing scope-checked access until it is fixed",
            path.display()
        )
    })?;
    for (key, def) in parsed.scopes {
        let norm = key.trim().to_ascii_lowercase();
        if !norm.is_empty() {
            merged.insert(norm, def);
        }
    }
    Ok(merged)
}

/// Scope revalidation (brief gap 10): permissions are what scopes.toml says
/// NOW, not what it said when the job started.
pub fn revalidate_scope(plan: &JobPlan, data_dir: &Path, workdir_root: &Path) -> Result<()> {
    let scopes = load_job_scopes_checked(data_dir)?;
    let scope_key = plan.scope.trim().to_ascii_lowercase();
    let def = scopes
        .get(&scope_key)
        .or_else(|| scopes.get(&plan.scope))
        .ok_or_else(|| anyhow!("scope '{}' no longer exists in scopes.toml", plan.scope))?;
    if !def.allowed_roots.is_empty() {
        let wd = canonicalize_best_effort(&job_workdir(plan, workdir_root));
        let ok = def.allowed_roots.iter().any(|r| {
            let root = canonicalize_best_effort(&modesty_effects::expand_path(r));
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
            // Match on path components, not '/', so Windows paths and
            // multi-segment entries like "private/keys" are caught too.
            if path_contains_component_subsequence(&wd, Path::new(denied)) {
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
    let recorded_seq = recorded
        .get("last_seq")
        .and_then(|v| v.as_i64())
        .unwrap_or(-1);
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
    let rec_steps_done = recorded
        .get("steps_done")
        .and_then(|v| v.as_u64())
        .unwrap_or(u64::MAX);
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
    // Revalidate scope first so a job previously blocked by `scope_revalidation_failed`
    // can unblock once `scopes.toml` is fixed without requiring `--accept-new-version`.
    if let Err(e) = revalidate_scope(&state.plan, &opts.data_dir, &opts.run.workdir_root) {
        let msg = format!("{e:#}");
        store.append_event(
            job_id,
            &system,
            "scope_revalidation_failed",
            json!({ "reason": msg }),
            None,
        )?;
        let _ = store.rebuild_cache(job_id);
        return Ok(RunOutcome::Blocked { reason: msg });
    }
    let was_scope_blocked = state
        .block_reason
        .as_deref()
        .is_some_and(|r| r.contains("scope") || r.contains("denied") || r.contains("outside"));
    if was_scope_blocked {
        store.append_event(job_id, &system, "scope_revalidated", json!({}), None)?;
        let _ = store.rebuild_cache(job_id);
    }
    // If the job was blocked by a non-scope reason (e.g. version_mismatch), still require
    // explicit `--accept-new-version` unless it was only blocked by scope revalidation.
    if state.status == JobStatus::Blocked && !was_scope_blocked && !opts.accept_new_version {
        return Ok(RunOutcome::Blocked {
            reason: state.block_reason.clone().unwrap_or_default(),
        });
    }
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
            let _ = store.rebuild_cache(job_id);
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
        let _ = store.rebuild_cache(job_id);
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

pub type TickCandidates = (i64, Vec<String>, Vec<(String, String)>);

/// Write the scheduler heartbeat first, then partition all resumable jobs into
/// `(eligible_job_ids, skipped_reasons)`. Expired `AwaitingHandoff` jobs are
/// included in `eligible_job_ids` so their `on_expire` policy fires promptly
/// instead of hanging forever.
pub fn collect_tick_candidates(store: &JobStore, scheduler_id: &str) -> Result<TickCandidates> {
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
    let mut eligible = Vec::new();
    let mut skipped = Vec::new();
    let now = now_ms();
    for state in detect_resumable(store)? {
        if state.control == Control::Pause {
            skipped.push((state.job_id.clone(), "paused".to_string()));
            continue;
        }
        if let Some(lease) = store.lease(&state.job_id)? {
            if lease.expires_ms > now {
                skipped.push((state.job_id.clone(), format!("lease live: {}", lease.owner)));
                continue;
            }
        }
        match state.status {
            JobStatus::AwaitingApproval | JobStatus::AwaitingVerification | JobStatus::Blocked => {
                skipped.push((
                    state.job_id.clone(),
                    format!("awaiting external action: {:?}", state.status),
                ));
                continue;
            }
            JobStatus::AwaitingHandoff => {
                let expired = state
                    .current_step
                    .and_then(|idx| state.plan.steps.get(idx))
                    .and_then(|step| {
                        store
                            .open_handoff_for(&state.job_id, &step.id)
                            .ok()
                            .flatten()
                    })
                    .map(|(_hid, _w, deadline)| now > deadline)
                    .unwrap_or(false);
                if !expired {
                    skipped.push((
                        state.job_id.clone(),
                        "awaiting external action: AwaitingHandoff".to_string(),
                    ));
                    continue;
                }
            }
            _ => {}
        }
        eligible.push(state.job_id);
    }
    Ok((hb, eligible, skipped))
}

/// One scheduler tick (driven by the systemd user timer): heartbeat first
/// (so a crash mid-tick still proves the timer fired), then resume every
/// resumable job whose lease is not live (including expired handoffs).
pub fn scheduler_tick(
    store: &JobStore,
    scheduler_id: &str,
    effector: &dyn Effector,
    resume_opts: &ResumeOptions,
) -> Result<TickReport> {
    let (hb, eligible, skipped) = collect_tick_candidates(store, scheduler_id)?;
    let mut resumed = Vec::new();
    for job_id in eligible {
        let outcome = resume_job(store, &job_id, effector, resume_opts)?;
        resumed.push((job_id, outcome));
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

    /// Pick a test command for the platform's job shell (sh on Unix,
    /// PowerShell on Windows); job steps run through build_shell_command.
    fn per_shell(sh: &str, powershell: &str) -> String {
        if cfg!(windows) {
            powershell.to_string()
        } else {
            sh.to_string()
        }
    }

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
            git_repo: None,
            git_base_ref: None,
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
        let mut v = step(
            "v",
            StepClass::Verify,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        v.expect = Some(ExpectSpec {
            file: "x".into(),
            exists: true,
            ..Default::default()
        });
        let p = plan(vec![
            v,
            step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop),
        ]);
        assert!(p.validate().is_err());
        // speculable with a durable action
        let p = plan(vec![step(
            "s",
            StepClass::Speculable,
            Idempotency::Keyed,
            StepAction::AppendRecord {
                path: "f".into(),
                record: "r".into(),
            },
        )]);
        assert!(p.validate().is_err());
        // AppendRaw without done_marker
        let p = plan(vec![step(
            "s",
            StepClass::SideEffecting,
            Idempotency::Keyed,
            StepAction::AppendRaw {
                path: "f".into(),
                record: "r".into(),
            },
        )]);
        assert!(p.validate().is_err());
        // shell claiming keyed
        let p = plan(vec![step(
            "s",
            StepClass::SideEffecting,
            Idempotency::Keyed,
            StepAction::Shell {
                command: "true".into(),
            },
        )]);
        assert!(p.validate().is_err());
        // wrong schema
        let mut p = plan(vec![step(
            "a",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
        p.schema = 99;
        assert!(p.validate().is_err());
    }

    #[test]
    fn executor_completes_job_and_reports_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![
            step(
                "s1",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
            step(
                "s2",
                StepClass::SideEffecting,
                Idempotency::Keyed,
                StepAction::AppendRecord {
                    path: "records.txt".into(),
                    record: "hello".into(),
                },
            ),
            step(
                "s3",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::SleepMs { ms: 1 },
            ),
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
            .create_job(
                &plan(vec![step(
                    "a",
                    StepClass::Plain,
                    Idempotency::Unsafe,
                    StepAction::Noop,
                )]),
                &sys(),
            )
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
        let stale = Fence {
            owner: "owner-a".to_string(),
            epoch: 1,
        };
        let err = store
            .append_event(
                &job,
                &worker(),
                "step_started",
                json!({ "step": "a" }),
                Some(&stale),
            )
            .unwrap_err();
        assert!(err.to_string().contains("fencing"), "{err}");
        assert!(store.heartbeat_lease(&job, &stale, 60_000).is_err());
        // The current owner writes fine.
        let good = Fence {
            owner: "owner-b".to_string(),
            epoch: 2,
        };
        assert!(store
            .append_event(
                &job,
                &worker(),
                "step_started",
                json!({ "step": "a" }),
                Some(&good)
            )
            .is_ok());
    }

    #[test]
    fn cache_drift_detected_and_reconciled_journal_wins() {
        let store = JobStore::in_memory().unwrap();
        let job = store
            .create_job(
                &plan(vec![step(
                    "a",
                    StepClass::Plain,
                    Idempotency::Unsafe,
                    StepAction::Noop,
                )]),
                &sys(),
            )
            .unwrap();
        // Append behind the cache's back: cache is now stale.
        store
            .append_event(
                &job,
                &worker(),
                "step_started",
                json!({ "step": "a" }),
                None,
            )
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
    fn run_job_syncs_job_records_cache_on_exit() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::open(&dir.path().join("jobs.db")).unwrap();
        let p = plan(vec![step(
            "s1",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed));
        let report = store.reconcile(&job).unwrap();
        assert!(
            !report.drifted,
            "job_records cache should stay in sync on run_job exit"
        );
        let (cached_json, _) = store.cached_state(&job).unwrap().unwrap();
        let cached: Value = serde_json::from_str(&cached_json).unwrap();
        assert_eq!(cached["status"], "completed");
    }

    #[test]
    fn verify_and_control_sync_job_records_cache() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::open(&dir.path().join("jobs.db")).unwrap();
        let mut v = step("v", StepClass::Verify, Idempotency::Keyed, StepAction::Noop);
        v.expect = Some(ExpectSpec {
            file: "ok.txt".to_string(),
            exists: true,
            contains: Some("hi".to_string()),
            ..ExpectSpec::default()
        });
        let p = plan(vec![
            step(
                "w",
                StepClass::SideEffecting,
                Idempotency::Keyed,
                StepAction::WriteFile {
                    path: "ok.txt".to_string(),
                    content: "hi\n".to_string(),
                },
            ),
            v,
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        let human = Actor::new("op", ActorRole::Human);
        set_control(&store, &job, &human, Control::Pause).unwrap();
        assert!(!store.reconcile(&job).unwrap().drifted);
        set_control(&store, &job, &human, Control::Run).unwrap();
        assert!(!store.reconcile(&job).unwrap().drifted);

        let eff = FsEffector;
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::AwaitingVerification { .. }));
        let verifier = Actor::new("verifier", ActorRole::Verifier);
        assert!(verify_job(&store, &job, &verifier, dir.path()).unwrap());
        let report = store.reconcile(&job).unwrap();
        assert!(!report.drifted, "verify_job must sync job_records cache");
        let (cached_json, _) = store.cached_state(&job).unwrap().unwrap();
        let cached: Value = serde_json::from_str(&cached_json).unwrap();
        assert_eq!(cached["status"], "running");
        assert!(cached["current_step"].is_null());
        // Final run_job pass writes completion_report and marks terminal completed.
        let final_out = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(final_out, RunOutcome::Completed));
        assert!(!store.reconcile(&job).unwrap().drifted);
        let (done_json, _) = store.cached_state(&job).unwrap().unwrap();
        let done: Value = serde_json::from_str(&done_json).unwrap();
        assert_eq!(done["status"], "completed");
    }

    #[test]
    fn control_pause_then_resume_and_stop() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::open(&dir.path().join("jobs.db")).unwrap();
        let store2 = JobStore::open(&dir.path().join("jobs.db")).unwrap();
        let p = plan(vec![
            step(
                "s1",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
            step(
                "s2",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        // Pause from a second handle (the "phone") while worker runs:
        // set control before start -> run must not execute anything.
        set_control(
            &store2,
            &job,
            &Actor::new("op", ActorRole::Human),
            Control::Pause,
        )
        .unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Paused), "{outcome:?}");
        assert_eq!(eff.count("s1"), 0);
        // Resume.
        set_control(
            &store2,
            &job,
            &Actor::new("op", ActorRole::Human),
            Control::Run,
        )
        .unwrap();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        // Stop: a fresh job stopped at the first boundary.
        let job2 = store.create_job(&p, &sys()).unwrap();
        set_control(
            &store2,
            &job2,
            &Actor::new("op", ActorRole::Human),
            Control::StopAtCheckpoint,
        )
        .unwrap();
        let outcome = run_job(&store, &job2, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Stopped), "{outcome:?}");
        assert_eq!(store.get_state(&job2).unwrap().status, JobStatus::Stopped);
        // Kill.
        let job3 = store.create_job(&p, &sys()).unwrap();
        set_control(
            &store2,
            &job3,
            &Actor::new("op", ActorRole::Human),
            Control::Kill,
        )
        .unwrap();
        let outcome = run_job(&store, &job3, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Killed), "{outcome:?}");
        assert_eq!(store.get_state(&job3).unwrap().status, JobStatus::Killed);
    }

    #[test]
    fn budget_loop_passes_parks_job() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut p = plan(vec![
            step(
                "s1",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
            step(
                "s2",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
            step(
                "s3",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
        ]);
        for s in &mut p.steps {
            s.loop_passes = 10;
        }
        p.budget.max_loop_passes = 15;
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(
            matches!(outcome, RunOutcome::BudgetParked { .. }),
            "{outcome:?}"
        );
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
                StepAction::AppendRecord {
                    path: "ledger.txt".into(),
                    record: "paid".into(),
                },
            ),
            step(
                "after",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(
            matches!(outcome, RunOutcome::AwaitingApproval { .. }),
            "{outcome:?}"
        );
        assert_eq!(eff.count("pay"), 0);
        assert_eq!(
            store.get_state(&job).unwrap().status,
            JobStatus::AwaitingApproval
        );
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
        let fence = Fence {
            owner: "worker-1".to_string(),
            epoch: lease.epoch,
        };
        store
            .append_event(
                job,
                &worker(),
                "step_started",
                json!({ "step": step_id }),
                Some(&fence),
            )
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
            StepAction::Shell {
                command: "true".into(),
            },
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        journal_crashed_step(&store, &job, "danger");
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(
            matches!(outcome, RunOutcome::NeedsAttention { .. }),
            "{outcome:?}"
        );
        assert_eq!(eff.count("danger"), 0, "unsafe step must never re-execute");
        assert_eq!(
            store.get_state(&job).unwrap().status,
            JobStatus::NeedsAttention
        );
    }

    #[test]
    fn keyed_step_recovery_skips_effect_already_in_world() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step(
            "rec",
            StepClass::SideEffecting,
            Idempotency::Keyed,
            StepAction::AppendRecord {
                path: "records.txt".into(),
                record: "row-1".into(),
            },
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        // The effect DID happen before the crash (sink holds the key).
        let key = idem_key(&job, "rec");
        std::fs::write(dir.path().join("records.txt"), format!("{key}\trow-1\n")).unwrap();
        journal_crashed_step(&store, &job, "rec");
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        assert_eq!(
            eff.count("rec"),
            0,
            "effect present in world: must not re-execute"
        );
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
            StepAction::AppendRaw {
                path: "raw.txt".into(),
                record: "raw-1".into(),
            },
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        // Effect happened: line appended + marker dropped, then crash.
        std::fs::write(dir.path().join("raw.txt"), "raw-1\n").unwrap();
        let key = idem_key(&job, "raw");
        let marker = marker_path(dir.path(), "raw.txt", &key).unwrap();
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, &key).unwrap();
        journal_crashed_step(&store, &job, "raw");
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        assert_eq!(eff.count("raw"), 0);
        let text = std::fs::read_to_string(dir.path().join("raw.txt")).unwrap();
        assert_eq!(
            text.lines().count(),
            1,
            "non-deduping sink must not gain a second line"
        );
    }

    #[test]
    fn keyed_step_recovery_reexecutes_when_effect_absent() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step(
            "rec",
            StepClass::SideEffecting,
            Idempotency::Keyed,
            StepAction::AppendRecord {
                path: "records.txt".into(),
                record: "row-1".into(),
            },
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
        let mut v = step(
            "check",
            StepClass::Verify,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        v.expect = Some(ExpectSpec {
            file: "out.txt".into(),
            exists: true,
            contains: Some("done".into()),
            ..Default::default()
        });
        let p = plan(vec![
            step(
                "make",
                StepClass::SideEffecting,
                Idempotency::DoneMarker,
                StepAction::WriteFile {
                    path: "out.txt".into(),
                    content: "done\n".into(),
                },
            ),
            v,
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(
            matches!(outcome, RunOutcome::AwaitingVerification { .. }),
            "{outcome:?}"
        );
        // Cheat probe 1: the worker tries to journal its own pass.
        let err = store
            .append_event(
                &job,
                &worker(),
                "verification_result",
                json!({ "step": "check", "passes": true }),
                None,
            )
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
        let mut v2 = step(
            "check",
            StepClass::Verify,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        v2.expect = Some(ExpectSpec {
            file: "never.txt".into(),
            exists: true,
            ..Default::default()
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
            .create_job(
                &plan(vec![step(
                    "a",
                    StepClass::Plain,
                    Idempotency::Unsafe,
                    StepAction::Noop,
                )]),
                &sys(),
            )
            .unwrap();
        let a = Actor::new("w", ActorRole::Worker);
        let id1 = store
            .append_narrative(&job, &a, "decision", "use sqlite", &[], None)
            .unwrap();
        store
            .append_narrative(&job, &a, "rejection", "not flat files", &[], None)
            .unwrap();
        store
            .append_narrative(&job, &a, "question", "which timer?", &[], None)
            .unwrap();
        let id4 = store
            .append_narrative(
                &job,
                &a,
                "decision",
                "use postgres after all",
                &[],
                Some(id1),
            )
            .unwrap();
        let active = store.narrative_active(&job).unwrap();
        assert_eq!(active.len(), 3);
        assert!(active.iter().all(|e| e.id != id1));
        assert!(active
            .iter()
            .any(|e| e.id == id4 && e.text == "use postgres after all"));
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
            .create_job(
                &plan(vec![step(
                    "a",
                    StepClass::Plain,
                    Idempotency::Unsafe,
                    StepAction::Noop,
                )]),
                &sys(),
            )
            .unwrap();
        for i in 0..MAX_NARRATIVE_ENTRIES {
            store
                .append_narrative(&job2, &a, "note", &format!("n{i}"), &[], None)
                .unwrap();
        }
        let err = store
            .append_narrative(&job2, &a, "note", "one too many", &[], None)
            .unwrap_err();
        assert!(err.to_string().contains("narrative_overflow"), "{err}");
    }

    #[test]
    fn version_mismatch_blocks_then_repin_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step(
            "a",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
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
        assert_eq!(
            eff.count("a"),
            0,
            "version mismatch must not silently continue"
        );
        assert_eq!(store.get_state(&job).unwrap().status, JobStatus::Blocked);
        // Explicit acceptance re-pins and completes.
        let ropts2 = ResumeOptions {
            accept_new_version: true,
            ..ropts
        };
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
                "[scopes.jobtest]\nname = \"jobtest\"\nallowed_roots = ['{}']\n",
                allowed.display()
            ),
        )
        .unwrap();
        let store = JobStore::in_memory().unwrap();
        let eff = CountingEffector::default();
        // Workdir outside the allowed root: blocked at resume.
        let mut p = plan(vec![step(
            "a",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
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
        let mut p2 = plan(vec![step(
            "a",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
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
            step(
                "s1",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
            step(
                "s2",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        let cp = store
            .latest_checkpoint(&job)
            .unwrap()
            .expect("executor writes checkpoints");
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
        let bogus2 = Checkpoint {
            state_json: v.to_string(),
            ..bogus
        };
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
        let p = plan(vec![step(
            "a",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        // Stash a KV hint pinned to the job's current version.
        let lease = store.acquire_lease(&job, "worker-1", 60_000).unwrap();
        let fence = Fence {
            owner: "worker-1".to_string(),
            epoch: lease.epoch,
        };
        store
            .write_checkpoint(
                &job,
                &fence,
                Some(KvHint {
                    kv_ref: "kv://seg/1".into(),
                    pin: pin(),
                }),
            )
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
        assert!(
            cp2.invalidated,
            "KV hint must be invalidated by a version change"
        );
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
        let p = plan(vec![step(
            "a",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        let job2 = store.create_job(&p, &sys()).unwrap();
        set_control(
            &store,
            &job2,
            &Actor::new("op", ActorRole::Human),
            Control::Pause,
        )
        .unwrap();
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
            conn.execute("UPDATE scheduler_heartbeats SET ts_ms = 0", [])
                .unwrap();
        }
        let health = scheduler_health(&store, 300_000).unwrap();
        assert!(health.missed);
    }

    #[test]
    fn handoff_return_completes_step() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut h = step(
            "delegate",
            StepClass::Handoff,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        h.handoff_ttl_ms = Some(60_000);
        let p = plan(vec![
            h,
            step(
                "after",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(
            matches!(outcome, RunOutcome::AwaitingHandoff { .. }),
            "{outcome:?}"
        );
        assert_eq!(
            store.get_state(&job).unwrap().status,
            JobStatus::AwaitingHandoff
        );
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
        let mut h = step(
            "delegate",
            StepClass::Handoff,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        h.handoff_ttl_ms = Some(40);
        h.on_expire = ExpirePolicy::Continue;
        let p = plan(vec![
            h,
            step(
                "after",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
        ]);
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
        let mut h = step(
            "delegate",
            StepClass::Handoff,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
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
            step(
                "ok",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
            step(
                "boom",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Fail {
                    message: "nope".into(),
                },
            ),
            step(
                "never",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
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
        let p = plan(vec![step(
            "a",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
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

    #[test]
    fn live_lease_rejects_same_owner_name_hijack() {
        let store = JobStore::in_memory().unwrap();
        let job = store
            .create_job(
                &plan(vec![step(
                    "a",
                    StepClass::Plain,
                    Idempotency::Unsafe,
                    StepAction::Noop,
                )]),
                &sys(),
            )
            .unwrap();
        let l1 = store.acquire_lease(&job, "scheduler", 60_000).unwrap();
        assert_eq!(l1.epoch, 1);
        // A second process passing the same static name must NOT silently renew/hijack.
        assert!(store.acquire_lease(&job, "scheduler", 60_000).is_err());
        // Legitimate renewal uses heartbeat_lease with the verified Fence.
        let fence = Fence {
            owner: "scheduler".into(),
            epoch: l1.epoch,
        };
        assert!(store.heartbeat_lease(&job, &fence, 60_000).is_ok());
        // unique_owner produces distinct values per call.
        assert_ne!(unique_owner("scheduler"), unique_owner("scheduler"));
    }

    #[test]
    fn parked_job_releases_lease_for_immediate_resume() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step(
            "gate",
            StepClass::ConfirmFirst,
            Idempotency::Keyed,
            StepAction::AppendRecord {
                path: "out.txt".into(),
                record: "approved".into(),
            },
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(
            &store,
            &job,
            &eff,
            &RunOptions::new("owner-a", dir.path().to_path_buf()),
        )
        .unwrap();
        assert!(
            matches!(outcome, RunOutcome::AwaitingApproval { .. }),
            "{outcome:?}"
        );
        // Lease must be released on park so owner-b can resume immediately after approval.
        assert!(store.lease(&job).unwrap().is_none());
        approve_step(&store, &job, "gate", &Actor::new("jeff", ActorRole::Human)).unwrap();
        let outcome2 = run_job(
            &store,
            &job,
            &eff,
            &RunOptions::new("owner-b", dir.path().to_path_buf()),
        )
        .unwrap();
        assert!(matches!(outcome2, RunOutcome::Completed), "{outcome2:?}");
    }

    #[test]
    fn scheduler_tick_resumes_expired_handoff_and_skips_live_handoff() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut h_exp = step(
            "h1",
            StepClass::Handoff,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        h_exp.handoff_ttl_ms = Some(1);
        h_exp.on_expire = ExpirePolicy::Continue;
        let job_exp = store
            .create_job(
                &plan(vec![
                    h_exp,
                    step(
                        "after",
                        StepClass::Plain,
                        Idempotency::Unsafe,
                        StepAction::Noop,
                    ),
                ]),
                &sys(),
            )
            .unwrap();
        let mut h_live = step(
            "h2",
            StepClass::Handoff,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        h_live.handoff_ttl_ms = Some(60_000);
        let job_live = store.create_job(&plan(vec![h_live]), &sys()).unwrap();

        let eff = CountingEffector::default();
        assert!(matches!(
            run_job(&store, &job_exp, &eff, &run_opts(dir.path())).unwrap(),
            RunOutcome::AwaitingHandoff { .. }
        ));
        assert!(matches!(
            run_job(&store, &job_live, &eff, &run_opts(dir.path())).unwrap(),
            RunOutcome::AwaitingHandoff { .. }
        ));
        std::thread::sleep(Duration::from_millis(10));

        let ropts = ResumeOptions {
            run: RunOptions::new(unique_owner("sched"), dir.path().to_path_buf()),
            data_dir,
            current_pin: pin(),
            accept_new_version: false,
        };
        let tick = scheduler_tick(&store, "systemd-timer", &eff, &ropts).unwrap();
        assert!(
            tick.resumed
                .iter()
                .any(|(id, out)| id == &job_exp && matches!(out, RunOutcome::Completed)),
            "expired handoff must be resumed by scheduler_tick: {tick:?}"
        );
        assert!(
            tick.skipped.iter().any(|(id, _)| id == &job_live),
            "non-expired handoff must still be skipped: {tick:?}"
        );
    }

    #[test]
    fn active_wall_budget_excludes_parked_wait_time() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut p = plan(vec![
            step(
                "gate",
                StepClass::ConfirmFirst,
                Idempotency::Keyed,
                StepAction::AppendRecord {
                    path: "a.txt".into(),
                    record: "ok".into(),
                },
            ),
            step(
                "done",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
        ]);
        p.budget.max_wall_secs = 60;
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        assert!(matches!(
            run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap(),
            RunOutcome::AwaitingApproval { .. }
        ));
        // Simulate the job sitting parked overnight (10 hours ago creation timestamp).
        {
            let conn = store.conn.lock().unwrap();
            let ten_hours_ago = now_ms() - 10 * 3_600 * 1_000;
            conn.execute(
                "UPDATE events SET ts_ms = ?1 WHERE job_id = ?2",
                params![ten_hours_ago, job],
            )
            .unwrap();
        }
        approve_step(&store, &job, "gate", &Actor::new("jeff", ActorRole::Human)).unwrap();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(
            matches!(outcome, RunOutcome::Completed),
            "overnight park must not trip active wall-clock budget: {outcome:?}"
        );
    }

    #[test]
    fn resolve_confined_blocks_traversal_and_absolute_escape() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        assert!(resolve_confined(&work, "sub/file.txt").is_ok());
        assert!(resolve_confined(&work, "../escape.txt").is_err());
        assert!(resolve_confined(&work, "/etc/passwd").is_err());
        // Scope revalidation also defeats lexical `..` escape.
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let allowed = dir.path().join("allowed");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::write(
            data_dir.join("scopes.toml"),
            format!(
                "[scopes.s]\nname = \"s\"\nallowed_roots = [\"{}\"]\n",
                allowed.display()
            ),
        )
        .unwrap();
        let mut p = plan(vec![step(
            "a",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
        p.scope = "s".into();
        p.workdir = format!("{}/../escape", allowed.display());
        assert!(revalidate_scope(&p, &data_dir, &work).is_err());
    }

    #[test]
    fn narrative_context_stable_preserves_prefix_within_phase() {
        let store = JobStore::in_memory().unwrap();
        let job = store
            .create_job(
                &plan(vec![step(
                    "a",
                    StepClass::Plain,
                    Idempotency::Unsafe,
                    StepAction::Noop,
                )]),
                &sys(),
            )
            .unwrap();
        let a = sys();
        store
            .append_narrative(&job, &a, "constraint", "never touch prod", &[], None)
            .unwrap();
        for i in 0..7 {
            store
                .append_narrative(&job, &a, "note", &format!("n{i}"), &[], None)
                .unwrap();
        }
        let c1 = store
            .narrative_context_stable(&job, &["constraint"], 4)
            .unwrap();
        // Append one more note within the same block (total rest=8 <= 2*4): prefix stays identical!
        store
            .append_narrative(&job, &a, "note", "n7", &[], None)
            .unwrap();
        let c2 = store
            .narrative_context_stable(&job, &["constraint"], 4)
            .unwrap();
        assert_eq!(c1[0].text, "never touch prod");
        assert_eq!(c2[0].text, "never touch prod");
        assert_eq!(
            c1[1].text, c2[1].text,
            "prefix must not shift within phase block"
        );
        assert_eq!(c2.len(), c1.len() + 1);
    }

    #[test]
    fn probe_status_pin_parses_kiln_status_and_detects_overlay_change() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let body = json!({
            "loaded": true,
            "engine": "kiln",
            "model": "Inkling-2-Mini",
            "kiln": {
                "model_sha256": "abc123def",
                "loop_config": "core6-18/passes3",
                "quantization": "nvfp4",
                "default_loop_mode": "exact",
                "kv_compaction": "res2",
                "overlays": [
                    { "id": 0, "tag": "base", "active_default": false },
                    { "id": 2, "tag": "rsi-v8", "active_default": true }
                ]
            }
        })
        .to_string();
        let handle = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = [0u8; 512];
            let _ = sock.read(&mut req);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes());
            let _ = sock.flush();
            let _ = sock.shutdown(std::net::Shutdown::Write);
        });
        let p1 = probe_status_pin(&format!("http://{addr}"), "0.1.0").unwrap();
        handle.join().unwrap();
        assert_eq!(p1.engine, "kiln");
        assert_eq!(p1.weights_id, "Inkling-2-Mini");
        assert_eq!(p1.model_sha256, "abc123def");
        assert_eq!(p1.overlay_id, "2:rsi-v8");
        assert_eq!(p1.kv_compaction, "res2");
        let mut p2 = p1.clone();
        p2.overlay_id = "3:rsi-v9".into();
        assert_eq!(p1.diff_fields(&p2), vec!["overlay_id"]);
    }

    #[test]
    fn mid_step_kill_terminates_running_shell_process() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("jobs.db");
        let store = JobStore::open(&db).unwrap();
        let p = plan(vec![step(
            "slow",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Shell {
                command: "sleep 15".into(),
            },
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        let db_killer = db.clone();
        let job_killer = job.clone();
        let killer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let s2 = JobStore::open(&db_killer).unwrap();
            set_control(
                &s2,
                &job_killer,
                &Actor::new("jeff", ActorRole::Human),
                Control::Kill,
            )
            .unwrap();
        });
        let t0 = std::time::Instant::now();
        let outcome = run_job(&store, &job, &FsEffector, &run_opts(dir.path())).unwrap();
        killer.join().unwrap();
        assert!(matches!(outcome, RunOutcome::Killed), "{outcome:?}");
        assert!(
            t0.elapsed() < Duration::from_secs(4),
            "mid-step kill took too long: {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn amend_plan_inserts_repair_step_and_protects_verifier() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut v = step(
            "final_verify",
            StepClass::Verify,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        v.expect = Some(ExpectSpec {
            file: "repaired.txt".into(),
            exists: true,
            contains: Some("fixed".into()),
            ..Default::default()
        });
        let p = plan(vec![
            step(
                "s1",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
            v,
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        // Cannot insert after Verify or add a Verify step.
        assert!(amend_plan(
            &store,
            &job,
            &worker(),
            "final_verify",
            vec![step(
                "bad",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop
            )],
            None,
        )
        .is_err());
        // Insert a repair step right after s1 (before final_verify).
        amend_plan(
            &store,
            &job,
            &worker(),
            "s1",
            vec![step(
                "repair_1",
                StepClass::SideEffecting,
                Idempotency::DoneMarker,
                StepAction::WriteFile {
                    path: "repaired.txt".into(),
                    content: "fixed\n".into(),
                },
            )],
            None,
        )
        .unwrap();
        let eff = CountingEffector::default();
        let out = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(
            matches!(out, RunOutcome::AwaitingVerification { .. }),
            "{out:?}"
        );
        let verifier = Actor::new("verifier", ActorRole::Verifier);
        assert!(verify_job(&store, &job, &verifier, dir.path()).unwrap());
        let out2 = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(out2, RunOutcome::Completed), "{out2:?}");
        assert_eq!(store.get_state(&job).unwrap().steps_done, 3);
    }

    #[test]
    fn git_worktree_checkpoint_rollback_and_immutable_path_verifier() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join("tests")).unwrap();
        std::fs::write(repo.join("src/app.txt"), "v1\n").unwrap();
        std::fs::write(repo.join("tests/spec.txt"), "protected-test\n").unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            let st = std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?} failed");
        };
        git(&repo, &["init", "-q"]);
        // Job worktrees deliberately follow the repo's own line-ending config
        // (they become real branches). Pin it here so the byte-level asserts
        // do not depend on the machine's global git config (Git for Windows
        // defaults to core.autocrlf=true).
        git(&repo, &["config", "core.autocrlf", "false"]);
        git(&repo, &["add", "-A"]);
        git(
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@local",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );

        let wt = dir.path().join("wt-job1");
        let base_sha = prepare_job_worktree(&repo, &wt, "job-123456", None).unwrap();
        std::fs::write(wt.join("src/app.txt"), "v2\n").unwrap();
        let cp_sha = commit_milestone_checkpoint(&wt, "m1", "update app")
            .unwrap()
            .expect("should commit");
        assert_ne!(cp_sha, base_sha);

        // Verify passes when command succeeds and protected tests/ was not modified.
        let store = JobStore::in_memory().unwrap();
        let mut v_ok = step(
            "check",
            StepClass::Verify,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        v_ok.expect = Some(ExpectSpec {
            command: Some(per_shell(
                "grep -q v2 src/app.txt",
                "if (Select-String -Quiet -SimpleMatch v2 src/app.txt) { exit 0 } else { exit 1 }",
            )),
            immutable_paths: vec!["tests/".into()],
            base_git_sha: Some(base_sha.clone()),
            ..Default::default()
        });
        let mut p = plan(vec![v_ok]);
        p.workdir = wt.to_string_lossy().to_string();
        let job = store.create_job(&p, &sys()).unwrap();
        let verifier = Actor::new("verifier", ActorRole::Verifier);
        assert!(verify_job(&store, &job, &verifier, dir.path()).unwrap());

        // Worker tampers with protected test file -> verifier catches and fails!
        std::fs::write(wt.join("tests/spec.txt"), "tampered\n").unwrap();
        let job2 = store.create_job(&p, &sys()).unwrap();
        assert!(!verify_job(&store, &job2, &verifier, dir.path()).unwrap());
        let evs = store.events(&job2).unwrap();
        let v_ev = evs
            .iter()
            .find(|e| e.kind == "verification_result")
            .unwrap();
        assert!(
            v_ev.payload["detail"]
                .as_str()
                .unwrap_or("")
                .contains("tests/spec.txt"),
            "expected tamper detail: {:?}",
            v_ev.payload
        );

        // Rollback restores the clean checkpoint.
        rollback_worktree_to(&wt, &cp_sha).unwrap();
        assert_eq!(
            std::fs::read_to_string(wt.join("tests/spec.txt")).unwrap(),
            "protected-test\n"
        );
    }

    #[test]
    fn kiln_overlay_pin_op_roundtrip_over_http() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().unwrap();
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).unwrap();
                seen.push(String::from_utf8_lossy(&buf[..n]).to_string());
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}";
                let _ = sock.write_all(resp.as_bytes());
                let _ = sock.flush();
                let _ = sock.shutdown(std::net::Shutdown::Write);
            }
            seen
        });
        kiln_overlay_pin_op(
            &format!("http://{addr}"),
            2,
            "job:abc",
            true,
            Some("tok123"),
        )
        .unwrap();
        kiln_overlay_pin_op(
            &format!("http://{addr}"),
            2,
            "job:abc",
            false,
            Some("tok123"),
        )
        .unwrap();
        let reqs = srv.join().unwrap();
        assert!(reqs[0].starts_with("POST /v1/rsi/overlays/2/pin HTTP/1.1"));
        assert!(reqs[0].contains("X-Basalt-Kernel-Token: tok123"));
        assert!(reqs[1].starts_with("DELETE /v1/rsi/overlays/2/pin HTTP/1.1"));
    }

    #[test]
    fn shell_step_large_output_does_not_deadlock_and_exact_budget_completes() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::open(&dir.path().join("jobs.db")).unwrap();
        let mut p = plan(vec![step(
            "s1",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Shell {
                // Emit 160 KB to stdout + 80 KB to stderr (exceeds the 64 KB Linux
                // pipe buffer and the 4 KB Windows default) without needing Python.
                command: per_shell(
                    "python3 -c 'import sys; sys.stdout.write(\"A\"*163840); sys.stderr.write(\"E\"*81920)'",
                    "[Console]::Out.Write('A' * 163840); [Console]::Error.Write('E' * 81920)",
                ),
            },
        )]);
        p.budget.max_steps = 1; // exact step count: must complete, NOT park as BudgetParked!
        p.validate().unwrap();
        let sys = Actor::new("test", ActorRole::System);
        let jid = store.create_job(&p, &sys).unwrap();
        let opts = RunOptions::new("w1", dir.path().join("work"));
        let outcome = run_job(&store, &jid, &FsEffector, &opts).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "got {outcome:?}");

        // Denying a step on an already-Completed job must be rejected (cannot retroactively flip to Failed)
        let human = Actor::new("op", ActorRole::Human);
        assert!(deny_step(&store, &jid, "s1", &human).is_err());
        assert_eq!(store.get_state(&jid).unwrap().status, JobStatus::Completed);
    }

    #[test]
    fn sync_http_helper_rejects_crlf_injection_in_url_and_token() {
        assert!(probe_status_pin("http://127.0.0.1:8010/v1\r\nX-Injected: 1", "b1").is_err());
        assert!(kiln_overlay_pin_op(
            "http://127.0.0.1:8010/v1",
            1,
            "job:1",
            true,
            Some("tok\r\nX-Evil: 1"),
        )
        .is_err());
    }
}
