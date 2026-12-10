//! Parallel tool-call batch planner, conflict detector, and cancellable wave executor
//! for the Modesty harness agent loop (MOD-76 Part B).
//!
//! Safety invariants:
//! - Only strictly read-only, independent calls are eligible for concurrent execution.
//! - Writes, terminal/shell commands, destructive operations, and non-read-only MCP plugin
//!   tools always serialize (`ToolBatchWave::Serial`) and never run concurrently with siblings.
//! - Results are always returned in original emitted call order regardless of completion order.
//! - Mid-batch cancellation records per-call outcome: `Completed`, `Cancelled`, or `NotRun`.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::{watch, Mutex, Semaphore};

use crate::{resolve_path_for_scope, resolve_tool_path};

pub const DEFAULT_MAX_PARALLEL_TOOL_CALLS: usize = 8;
pub const DEFAULT_TOOL_CALL_TIMEOUT_SECS: u64 = 120;

/// Coarse mutability classification used to decide parallel eligibility and conflict rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolMutability {
    /// Strictly read-only, side-effect-free call eligible for concurrent wave execution.
    ReadOnly,
    /// Targets a specific file or directory for mutation (`write_file`, `edit_file`).
    FileWrite,
    /// Arbitrary or global side effect (terminal, diff, rebuild, messaging, mutating MCP, unknown).
    GlobalSideEffect,
}

/// Metadata extracted for a single tool call in an assistant batch before wave planning.
#[derive(Debug, Clone)]
pub struct BatchCallDescriptor {
    pub index: usize,
    pub tool_name: String,
    pub mutability: ToolMutability,
    /// Resolved target path when this call reads or writes a filesystem path.
    pub target_path: Option<PathBuf>,
    /// True if this call targets the filesystem as a read (`read_file`, `search_files`, `list_dir`).
    pub is_file_read: bool,
    /// True if already short-circuited by loop guard or malformed JSON before execution.
    pub loop_blocked: bool,
}

/// Detected conflict between two calls in the same assistant batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchConflict {
    pub call_index: usize,
    pub conflicting_with: usize,
    pub reason: String,
}

/// Ordered execution unit produced by [`plan_tool_batch_waves`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolBatchWave {
    /// Consecutive read-only (or fast-fail loop-blocked) calls that may run concurrently
    /// up to the configured semaphore concurrency cap.
    Parallel(Vec<usize>),
    /// Side-effecting call that runs strictly alone, after all prior waves complete and
    /// before any subsequent wave starts.
    Serial(usize),
}

/// Per-call lifecycle outcome returned by [`execute_waves_cancellable`].
#[derive(Debug)]
pub enum CallSlotOutcome<T> {
    /// Call completed normally (or returned its own tool error / timeout) before cancellation.
    Completed(T),
    /// Call had already started running when turn cancellation fired.
    Cancelled,
    /// Call never started because turn cancellation fired before it acquired a run slot.
    NotRun,
}

/// Aggregate result of running all waves in a batch.
#[derive(Debug)]
pub struct BatchExecutionReport<T> {
    /// One entry per input call, strictly in original emitted call order (`0..total_calls`).
    pub outcomes: Vec<CallSlotOutcome<T>>,
    /// True if turn cancellation interrupted the batch.
    pub cancelled: bool,
}

/// Returns true if two normalized filesystem paths are identical or one is an ancestor of the other.
pub fn paths_overlap(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

/// Classify a normalized tool call's mutability fail-closed.
///
/// For MCP plugin tools (`plugin_read_only`), only `Some(true)` is treated as `ReadOnly`.
/// Any unknown tool defaults to `GlobalSideEffect` (never parallelized silently).
pub fn classify_tool_mutability(
    tool_name: &str,
    args: &Value,
    plugin_read_only: Option<bool>,
) -> ToolMutability {
    if let Some(ro) = plugin_read_only {
        return if ro {
            ToolMutability::ReadOnly
        } else {
            ToolMutability::GlobalSideEffect
        };
    }
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase());

    match tool_name {
        "read_file" | "search_files" | "list_dir" | "web_search" | "web_search_ex"
        | "web_fetch" | "session_stats" | "body_state" | "search_session" | "read_session"
        | "load_skill" | "skills_list" | "skill_view" | "hindsight_recall" | "peer_list"
        | "ctx_grep" | "ctx_lines" | "ctx_info" => ToolMutability::ReadOnly,

        "memory" => match action.as_deref() {
            None | Some("read") | Some("get") | Some("list") | Some("search") | Some("view") => {
                ToolMutability::ReadOnly
            }
            _ => ToolMutability::GlobalSideEffect,
        },
        "job" => match action.as_deref() {
            Some("list") | Some("status") | Some("inspect") | Some("events") | Some("tail") => {
                ToolMutability::ReadOnly
            }
            _ => ToolMutability::GlobalSideEffect,
        },
        "bg_task" => match action.as_deref() {
            Some("list") | Some("status") | Some("logs") | Some("tail") | Some("output") => {
                ToolMutability::ReadOnly
            }
            _ => ToolMutability::GlobalSideEffect,
        },
        "subagent" => match action.as_deref() {
            Some("list") | Some("status") | Some("inspect") => ToolMutability::ReadOnly,
            _ => ToolMutability::GlobalSideEffect,
        },
        "tailscale_site" => match action.as_deref() {
            Some("list") | Some("status") | Some("get") | Some("logs") => ToolMutability::ReadOnly,
            _ => ToolMutability::GlobalSideEffect,
        },
        "plan" | "todo" | "todo_list" => match action.as_deref() {
            Some("read") | Some("list") | Some("get") | Some("status") => ToolMutability::ReadOnly,
            _ => ToolMutability::GlobalSideEffect,
        },

        "write_file" | "edit_file" => ToolMutability::FileWrite,

        // Everything else — terminal, exec, apply_verified_diff, self_rebuild, send_message,
        // peer_message, memory_update, hindsight_retain, ask_user, file_attach, mcp_plugin,
        // plan_*, goal_update, unknown tools — is strictly serialized (fail-closed).
        _ => ToolMutability::GlobalSideEffect,
    }
}

/// Extract and canonicalize the target path for file-read or file-write tools.
pub fn extract_file_target_path(
    default_cwd: &str,
    tool_name: &str,
    args: &Value,
) -> Option<PathBuf> {
    let raw_path_opt = args
        .get("path")
        .or_else(|| args.get("file_path"))
        .or_else(|| args.get("repo_dir"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let effective_raw = match raw_path_opt {
        Some(r) => r,
        None if matches!(tool_name, "search_files" | "list_dir") => ".",
        None => return None,
    };
    Some(resolve_path_for_scope(&resolve_tool_path(
        default_cwd,
        effective_raw,
    )))
}

/// Build a [`BatchCallDescriptor`] for a single normalized tool call.
pub fn describe_batch_call(
    index: usize,
    default_cwd: &str,
    tool_name: &str,
    args: &Value,
    plugin_read_only: Option<bool>,
    loop_blocked: bool,
) -> BatchCallDescriptor {
    let mutability = classify_tool_mutability(tool_name, args, plugin_read_only);
    let is_file_read = matches!(tool_name, "read_file" | "search_files" | "list_dir");
    let target_path = if is_file_read || mutability == ToolMutability::FileWrite {
        extract_file_target_path(default_cwd, tool_name, args)
    } else {
        None
    };
    BatchCallDescriptor {
        index,
        tool_name: tool_name.to_string(),
        mutability,
        target_path,
        is_file_read,
        loop_blocked,
    }
}

/// Detect all intra-batch data/side-effect conflicts (overlapping writes, read depending on a
/// sibling write on an overlapping path, missing write path, or global side effects).
pub fn detect_batch_conflicts(descriptors: &[BatchCallDescriptor]) -> Vec<BatchConflict> {
    let mut conflicts = Vec::new();
    let mut prior_writes: Vec<(usize, Option<&Path>)> = Vec::new();
    let mut prior_reads: Vec<(usize, Option<&Path>)> = Vec::new();
    let mut prior_globals: Vec<usize> = Vec::new();

    for d in descriptors {
        if d.loop_blocked {
            continue;
        }
        match d.mutability {
            ToolMutability::FileWrite => {
                for &(prev_idx, prev_path) in &prior_writes {
                    let overlaps = match (prev_path, d.target_path.as_deref()) {
                        (Some(a), Some(b)) => paths_overlap(a, b),
                        _ => true,
                    };
                    if overlaps {
                        conflicts.push(BatchConflict {
                            call_index: d.index,
                            conflicting_with: prev_idx,
                            reason: format!(
                                "overlapping file write ({}) with earlier write #{}",
                                d.tool_name, prev_idx
                            ),
                        });
                    }
                }
                for &(prev_idx, prev_path) in &prior_reads {
                    let overlaps = match (prev_path, d.target_path.as_deref()) {
                        (Some(a), Some(b)) => paths_overlap(a, b),
                        (None, _) => true,
                        (Some(_), None) => true,
                    };
                    if overlaps {
                        conflicts.push(BatchConflict {
                            call_index: d.index,
                            conflicting_with: prev_idx,
                            reason: format!(
                                "file write ({}) overlaps earlier read #{}",
                                d.tool_name, prev_idx
                            ),
                        });
                    }
                }
                for &prev_idx in &prior_globals {
                    conflicts.push(BatchConflict {
                        call_index: d.index,
                        conflicting_with: prev_idx,
                        reason: format!(
                            "file write ({}) follows global side-effect #{}",
                            d.tool_name, prev_idx
                        ),
                    });
                }
                prior_writes.push((d.index, d.target_path.as_deref()));
            }
            ToolMutability::GlobalSideEffect => {
                for &(prev_idx, _) in &prior_writes {
                    conflicts.push(BatchConflict {
                        call_index: d.index,
                        conflicting_with: prev_idx,
                        reason: format!(
                            "global side-effect ({}) follows file write #{}",
                            d.tool_name, prev_idx
                        ),
                    });
                }
                for &(prev_idx, _) in &prior_reads {
                    conflicts.push(BatchConflict {
                        call_index: d.index,
                        conflicting_with: prev_idx,
                        reason: format!(
                            "global side-effect ({}) follows file read #{}",
                            d.tool_name, prev_idx
                        ),
                    });
                }
                for &prev_idx in &prior_globals {
                    conflicts.push(BatchConflict {
                        call_index: d.index,
                        conflicting_with: prev_idx,
                        reason: format!(
                            "global side-effect ({}) follows global side-effect #{}",
                            d.tool_name, prev_idx
                        ),
                    });
                }
                prior_globals.push(d.index);
            }
            ToolMutability::ReadOnly => {
                if d.is_file_read {
                    for &(prev_idx, prev_path) in &prior_writes {
                        let overlaps = match (prev_path, d.target_path.as_deref()) {
                            (Some(a), Some(b)) => paths_overlap(a, b),
                            (None, _) => true,
                            (Some(_), None) => false,
                        };
                        if overlaps {
                            conflicts.push(BatchConflict {
                                call_index: d.index,
                                conflicting_with: prev_idx,
                                reason: format!(
                                    "file read ({}) depends on earlier write #{}",
                                    d.tool_name, prev_idx
                                ),
                            });
                        }
                    }
                    for &prev_idx in &prior_globals {
                        conflicts.push(BatchConflict {
                            call_index: d.index,
                            conflicting_with: prev_idx,
                            reason: format!(
                                "file read ({}) follows global side-effect #{}",
                                d.tool_name, prev_idx
                            ),
                        });
                    }
                    prior_reads.push((d.index, d.target_path.as_deref()));
                }
            }
        }
    }
    conflicts
}

/// Partition an ordered batch of tool calls into ordered execution waves:
/// - Consecutive read-only (or loop-blocked fast-fail) calls group into `ToolBatchWave::Parallel`.
/// - Every side-effecting call (`FileWrite` or `GlobalSideEffect`) becomes a `ToolBatchWave::Serial`
///   barrier, so it never executes concurrently with any sibling and always respects call order
///   relative to reads/writes before and after it.
pub fn plan_tool_batch_waves(descriptors: &[BatchCallDescriptor]) -> Vec<ToolBatchWave> {
    let mut waves = Vec::new();
    let mut pending_parallel: Vec<usize> = Vec::new();

    for d in descriptors {
        if d.loop_blocked || d.mutability == ToolMutability::ReadOnly {
            pending_parallel.push(d.index);
        } else {
            if !pending_parallel.is_empty() {
                waves.push(ToolBatchWave::Parallel(std::mem::take(
                    &mut pending_parallel,
                )));
            }
            waves.push(ToolBatchWave::Serial(d.index));
        }
    }
    if !pending_parallel.is_empty() {
        waves.push(ToolBatchWave::Parallel(pending_parallel));
    }
    waves
}

/// Check if a later call in the same batch depends on or conflicts with an earlier unapproved
/// (`Pending`) side-effecting call and therefore must be deferred instead of racing stale state.
pub fn conflicts_with_pending_approval(
    desc: &BatchCallDescriptor,
    pending_write_paths: &[Option<PathBuf>],
    pending_global: bool,
) -> Option<String> {
    if desc.loop_blocked {
        return None;
    }
    if pending_global && (desc.is_file_read || desc.mutability != ToolMutability::ReadOnly) {
        return Some(
            "deferred: an earlier side-effecting tool call in this batch is waiting for user approval"
                .to_string(),
        );
    }
    if !pending_write_paths.is_empty() && desc.mutability == ToolMutability::GlobalSideEffect {
        return Some(
            "deferred: global side-effect depends on an earlier pending file write approval"
                .to_string(),
        );
    }
    if !pending_write_paths.is_empty()
        && (desc.is_file_read || desc.mutability == ToolMutability::FileWrite)
    {
        for wp in pending_write_paths {
            let overlaps = match (wp.as_deref(), desc.target_path.as_deref()) {
                (Some(a), Some(b)) => paths_overlap(a, b),
                (None, _) => true,
                (Some(_), None) => desc.mutability == ToolMutability::FileWrite,
            };
            if overlaps {
                let path_hint = desc
                    .target_path
                    .as_deref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "target path".to_string());
                return Some(format!(
                    "deferred: depends on an earlier pending write approval touching {path_hint}"
                ));
            }
        }
    }
    None
}

/// Compute the per-call timeout duration for a tool call.
/// Returns `None` for interactive tools (`ask_user`) that wait on human input.
pub fn effective_tool_timeout(
    tool_name: &str,
    args: &Value,
    default_timeout_secs: u64,
) -> Option<Duration> {
    let base = default_timeout_secs.max(1);
    match tool_name {
        "ask_user" => None,
        "terminal" | "exec" => {
            let requested = args
                .get("timeout_secs")
                .and_then(|v| v.as_u64())
                .map(|s| s.clamp(1, modesty_effects::MAX_EXEC_TIMEOUT_SECS))
                .unwrap_or(base);
            // Honor shorter or longer model-chosen timeouts up to MAX_EXEC_TIMEOUT_SECS,
            // giving ExecCommand's internal timeout 5s of grace to kill the process tree cleanly.
            Some(Duration::from_secs(requested.saturating_add(5)))
        }
        "subagent" | "job" => Some(Duration::from_secs(base.max(300))),
        _ => Some(Duration::from_secs(base)),
    }
}

enum SlotTrack<T> {
    NotRun,
    Running,
    Completed(T),
}

async fn wait_cancelled(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

/// Execute planned waves in order with:
/// - configurable concurrency cap (`max_concurrency`) on `ToolBatchWave::Parallel` waves,
/// - strict serial execution on `ToolBatchWave::Serial` waves,
/// - deterministic original-call-order output regardless of completion order,
/// - accurate per-call cancellation accounting (`Completed`, `Cancelled`, `NotRun`), and
/// - optional callback `on_serial_result` so callers can observe pending approvals between waves.
pub async fn execute_waves_cancellable<T, Fut, MakeFut, OnSerial>(
    waves: &[ToolBatchWave],
    total_calls: usize,
    max_concurrency: usize,
    cancel_rx: &mut watch::Receiver<bool>,
    mut make_future: MakeFut,
    mut on_serial_result: OnSerial,
) -> BatchExecutionReport<T>
where
    MakeFut: FnMut(usize) -> Fut,
    Fut: Future<Output = T>,
    OnSerial: FnMut(usize, &T),
{
    let slots: Arc<Mutex<Vec<SlotTrack<T>>>> = Arc::new(Mutex::new(
        (0..total_calls).map(|_| SlotTrack::NotRun).collect(),
    ));
    let sem = Arc::new(Semaphore::new(max_concurrency.max(1)));
    let mut cancelled = false;

    for wave in waves {
        if *cancel_rx.borrow() {
            cancelled = true;
            break;
        }
        match wave {
            ToolBatchWave::Serial(idx) => {
                let idx = *idx;
                {
                    let mut guard = slots.lock().await;
                    guard[idx] = SlotTrack::Running;
                }
                let fut = make_future(idx);
                let completed = tokio::select! {
                    biased;
                    _ = wait_cancelled(cancel_rx) => {
                        cancelled = true;
                        None
                    }
                    res = fut => Some(res),
                };
                if let Some(res) = completed {
                    on_serial_result(idx, &res);
                    let mut guard = slots.lock().await;
                    guard[idx] = SlotTrack::Completed(res);
                } else {
                    break;
                }
            }
            ToolBatchWave::Parallel(indices) => {
                if indices.len() == 1 {
                    let idx = indices[0];
                    {
                        let mut guard = slots.lock().await;
                        guard[idx] = SlotTrack::Running;
                    }
                    let fut = make_future(idx);
                    let completed = tokio::select! {
                        biased;
                        _ = wait_cancelled(cancel_rx) => {
                            cancelled = true;
                            None
                        }
                        res = fut => Some(res),
                    };
                    if let Some(res) = completed {
                        let mut guard = slots.lock().await;
                        guard[idx] = SlotTrack::Completed(res);
                    } else {
                        break;
                    }
                } else {
                    let mut futs = Vec::with_capacity(indices.len());
                    for &idx in indices {
                        let fut = make_future(idx);
                        let sem_c = Arc::clone(&sem);
                        let slots_c = Arc::clone(&slots);
                        let cancel_check = cancel_rx.clone();
                        futs.push(async move {
                            let Ok(_permit) = sem_c.acquire_owned().await else {
                                return;
                            };
                            if *cancel_check.borrow() {
                                // Never started: leave slot as NotRun.
                                return;
                            }
                            {
                                let mut guard = slots_c.lock().await;
                                guard[idx] = SlotTrack::Running;
                            }
                            let res = fut.await;
                            let mut guard = slots_c.lock().await;
                            guard[idx] = SlotTrack::Completed(res);
                        });
                    }
                    tokio::select! {
                        biased;
                        _ = wait_cancelled(cancel_rx) => {
                            cancelled = true;
                            break;
                        }
                        _ = futures_util::future::join_all(futs) => {}
                    }
                }
            }
        }
    }

    let mut guard = slots.lock().await;
    let outcomes = guard
        .drain(..)
        .map(|slot| match slot {
            SlotTrack::Completed(v) => CallSlotOutcome::Completed(v),
            SlotTrack::Running => CallSlotOutcome::Cancelled,
            SlotTrack::NotRun => CallSlotOutcome::NotRun,
        })
        .collect();

    BatchExecutionReport {
        outcomes,
        cancelled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    #[test]
    fn eligibility_and_wave_planning_rules() {
        let descs = vec![
            describe_batch_call(0, "/ws", "read_file", &json!({"path": "a.rs"}), None, false),
            describe_batch_call(
                1,
                "/ws",
                "search_files",
                &json!({"pattern": "foo"}),
                None,
                false,
            ),
            describe_batch_call(
                2,
                "/ws",
                "mcp__docs__get_page",
                &json!({"id": "1"}),
                Some(true),
                false,
            ),
            describe_batch_call(
                3,
                "/ws",
                "write_file",
                &json!({"path": "a.rs", "content": "x"}),
                None,
                false,
            ),
            describe_batch_call(4, "/ws", "read_file", &json!({"path": "a.rs"}), None, false),
            describe_batch_call(
                5,
                "/ws",
                "mcp__stripe__charge",
                &json!({"amount": 100}),
                Some(false),
                false,
            ),
            describe_batch_call(6, "/ws", "unknown_custom_tool", &json!({}), None, false),
        ];

        assert_eq!(descs[0].mutability, ToolMutability::ReadOnly);
        assert_eq!(descs[1].mutability, ToolMutability::ReadOnly);
        assert_eq!(descs[2].mutability, ToolMutability::ReadOnly);
        assert_eq!(descs[3].mutability, ToolMutability::FileWrite);
        assert_eq!(descs[4].mutability, ToolMutability::ReadOnly);
        // Fail-closed: non-read-only MCP and unknown tools are GlobalSideEffect.
        assert_eq!(descs[5].mutability, ToolMutability::GlobalSideEffect);
        assert_eq!(descs[6].mutability, ToolMutability::GlobalSideEffect);

        let waves = plan_tool_batch_waves(&descs);
        assert_eq!(
            waves,
            vec![
                ToolBatchWave::Parallel(vec![0, 1, 2]),
                ToolBatchWave::Serial(3),
                ToolBatchWave::Parallel(vec![4]),
                ToolBatchWave::Serial(5),
                ToolBatchWave::Serial(6),
            ]
        );
    }

    #[test]
    fn conflict_detection_catches_overlapping_writes_and_dependent_reads() {
        let same_file_writes = vec![
            describe_batch_call(
                0,
                "/ws",
                "write_file",
                &json!({"path": "src/lib.rs"}),
                None,
                false,
            ),
            describe_batch_call(
                1,
                "/ws",
                "edit_file",
                &json!({"path": "./src/lib.rs"}),
                None,
                false,
            ),
        ];
        let conflicts = detect_batch_conflicts(&same_file_writes);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].call_index, 1);
        assert_eq!(conflicts[0].conflicting_with, 0);

        let write_then_read = vec![
            describe_batch_call(
                0,
                "/ws",
                "write_file",
                &json!({"path": "src/foo.rs"}),
                None,
                false,
            ),
            describe_batch_call(
                1,
                "/ws",
                "read_file",
                &json!({"path": "src/foo.rs"}),
                None,
                false,
            ),
        ];
        let conflicts2 = detect_batch_conflicts(&write_then_read);
        assert_eq!(conflicts2.len(), 1);
        assert!(conflicts2[0].reason.contains("depends on earlier write"));

        // Writes are still always serialized even for disjoint paths.
        let disjoint_writes = vec![
            describe_batch_call(
                0,
                "/ws",
                "write_file",
                &json!({"path": "a.rs"}),
                None,
                false,
            ),
            describe_batch_call(
                1,
                "/ws",
                "write_file",
                &json!({"path": "b.rs"}),
                None,
                false,
            ),
        ];
        assert_eq!(
            plan_tool_batch_waves(&disjoint_writes),
            vec![ToolBatchWave::Serial(0), ToolBatchWave::Serial(1)]
        );
    }

    #[tokio::test]
    async fn parallel_wave_enforces_cap_and_preserves_call_order_under_out_of_order_completion() {
        let waves = vec![ToolBatchWave::Parallel(vec![0, 1, 2, 3])];
        let (_tx, mut cancel_rx) = watch::channel(false);
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));
        // Deliberately inverted latencies: call 0 is slowest, call 2 is fastest.
        let delays_ms = [90u64, 50, 10, 60];

        let t0 = Instant::now();
        let report = execute_waves_cancellable(
            &waves,
            4,
            2, // concurrency cap = 2
            &mut cancel_rx,
            |idx| {
                let inf = Arc::clone(&in_flight);
                let mx = Arc::clone(&max_seen);
                let d = delays_ms[idx];
                async move {
                    let cur = inf.fetch_add(1, Ordering::SeqCst) + 1;
                    mx.fetch_max(cur, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(d)).await;
                    inf.fetch_sub(1, Ordering::SeqCst);
                    format!("result-{idx}")
                }
            },
            |_, _| {},
        )
        .await;
        let elapsed = t0.elapsed();

        assert!(!report.cancelled);
        assert_eq!(
            max_seen.load(Ordering::SeqCst),
            2,
            "must run concurrently up to cap=2"
        );
        assert!(
            elapsed < Duration::from_millis(190),
            "parallel execution ({elapsed:?}) should beat sequential sum (210ms)"
        );

        let vals: Vec<String> = report
            .outcomes
            .into_iter()
            .map(|o| match o {
                CallSlotOutcome::Completed(v) => v,
                other => panic!("expected Completed, got {other:?}"),
            })
            .collect();
        assert_eq!(vals, vec!["result-0", "result-1", "result-2", "result-3"]);
    }

    #[tokio::test]
    async fn mid_batch_cancellation_records_completed_cancelled_and_not_run() {
        // Wave 1 has 3 parallel calls with concurrency cap = 2:
        // - slot 0 finishes fast (5ms)
        // - slot 1 hangs until cancelled
        // - slot 2 waits for slot 0's permit, starts, and hangs until cancelled
        // Wave 2 has serial slot 3 which never runs.
        let waves = vec![
            ToolBatchWave::Parallel(vec![0, 1, 2]),
            ToolBatchWave::Serial(3),
        ];
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let started_count = Arc::new(AtomicUsize::new(0));

        let tx_clone = cancel_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(45)).await;
            let _ = tx_clone.send(true);
        });

        let report = execute_waves_cancellable(
            &waves,
            4,
            2,
            &mut cancel_rx,
            |idx| {
                let sc = Arc::clone(&started_count);
                async move {
                    sc.fetch_add(1, Ordering::SeqCst);
                    if idx == 0 {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                        format!("done-{idx}")
                    } else {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        format!("done-{idx}")
                    }
                }
            },
            |_, _| {},
        )
        .await;

        assert!(report.cancelled);
        assert_eq!(report.outcomes.len(), 4);
        assert!(matches!(
            &report.outcomes[0],
            CallSlotOutcome::Completed(v) if v == "done-0"
        ));
        assert!(matches!(&report.outcomes[1], CallSlotOutcome::Cancelled));
        assert!(matches!(&report.outcomes[2], CallSlotOutcome::Cancelled));
        assert!(matches!(&report.outcomes[3], CallSlotOutcome::NotRun));
    }

    #[test]
    fn pending_file_write_defers_later_global_side_effect_in_same_batch() {
        let root = std::env::temp_dir().join("modesty-mod76-pending-global");
        let root_str = root.to_string_lossy();
        let calls = [
            (
                "write_file",
                json!({"path": "src/lib.rs", "content": "pub fn x() {}"}),
            ),
            ("terminal", json!({"command": "cargo test"})),
            (
                "apply_verified_diff",
                json!({"path": "src/lib.rs", "diff": "..."}),
            ),
            ("read_file", json!({"path": "README.md"})),
        ];
        let descs: Vec<_> = calls
            .iter()
            .enumerate()
            .map(|(i, (name, args))| describe_batch_call(i, &root_str, name, args, None, false))
            .collect();
        let pending_paths = vec![descs[0].target_path.clone()];

        // Global side-effects (`terminal`, `apply_verified_diff`) MUST be deferred when an earlier
        // FileWrite is awaiting user approval.
        assert!(
            conflicts_with_pending_approval(&descs[1], &pending_paths, false).is_some(),
            "terminal must be deferred after pending write_file"
        );
        assert!(
            conflicts_with_pending_approval(&descs[2], &pending_paths, false).is_some(),
            "apply_verified_diff must be deferred after pending write_file"
        );
        // Unrelated read of README.md is still allowed.
        assert!(
            conflicts_with_pending_approval(&descs[3], &pending_paths, false).is_none(),
            "disjoint read_file should not be deferred"
        );
    }
}
