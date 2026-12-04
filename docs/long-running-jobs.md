# Durable Long-Running Jobs

Implementation of `docs/long-running-tasks-brief.md`: multi-hour,
multi-step tasks that survive process crashes, session restarts, and host
reboots. Code: `crates/modesty-core/src/jobs.rs`; surfaces: the `modesty
jobs` CLI subcommands and the standalone `modesty-jobs` binary (same
engine; the binary is what the systemd timer and the chaos tests drive).

## Invariants

- **The journal is the only truth.** `jobs.db` (SQLite, WAL,
  `synchronous=FULL`) holds an append-only `events` stream and a
  `narrative` stream. Job state is always a fold of the journal. The
  `job_records` table is a rebuildable cache; `reconcile` detects and
  repairs drift. Checkpoints are hints validated against the journal
  tail before use.
- **Fencing.** Every executor write carries the lease (owner, epoch).
  Takeover increments the epoch; a revived stale owner cannot write or
  heartbeat.
- **No double execution.** Side-effecting steps declare an idempotency
  mode. `keyed`: the sink dedupes on the stable key `job_id:step_id`.
  `done_marker`: the effect leaves a checkable trace. On recovery the
  executor checks the world before re-executing. `unsafe` steps found
  in flight after a crash park the job as `needs_attention` instead of
  re-running.
- **Verifier isolation.** The worker cannot journal a verification
  result or an approval; the journal ACL restricts those event kinds to
  Verifier / Human actors. A job's final verify step is checked against
  the world by `verify`, never by the worker's self-report.
- **Version pinning.** Jobs pin weights, quantization, loop config,
  engine build, and plan schema. Resuming under a different pin blocks
  the job and invalidates KV checkpoint hints; only
  `resume --accept-new-version` re-pins. KV checkpoints are validated
  hints only — there is no durable KV restore in the engine yet, and
  the harness treats any version change as invalidating them.
- **Budgets** are steps, wall-clock, and loop-passes (not tokens).
  Hitting a cap parks the job (`budget_parked`) and reports.
- **Narrative** entries (decisions, rejections, questions, constraints)
  are stored verbatim with provenance, can be superseded (never
  edited), and overflow refuses rather than dropping entries. Context
  uses a bounded hot tier (`narrative_context`); the full stream is
  retrieved just-in-time. Journal text is untrusted input on resume.

## Step classes

`plain` (no durable effect), `side_effecting`, `confirm_first` (parks
for a human `approve`), `speculable` (read-only/revocable actions only,
enforced at plan validation), `verify` (final step; expectation checked
by the verifier), `handoff` (delegated to a subagent lane with a
deadline; expiry policy `continue` / `fail_job` / `retry_once`; late
returns are journaled as late and change nothing).

## Control plane

`control <job> pause|stop|kill|run` is honored at every step boundary —
stop is a mechanism, not a hope. Paused jobs are skipped by the
scheduler tick.

## Re-entry

`deploy/systemd/modesty-jobs-reentry.{service,timer}` (user timer,
every 5 min, `Persistent=true`) runs one tick: heartbeat first, then
resume every resumable job with no live lease. `scheduler-health
<interval_ms>` reports `missed: true` when the heartbeat gap exceeds
2x the interval. The units ship uninstalled; see the service file for
install commands. The tick never restarts the gateway.

## Usage

```sh
modesty jobs create plan.json          # or: modesty-jobs --db ... create --plan plan.json
modesty jobs run <job_id>
modesty jobs status <job_id>
modesty jobs approve <job_id> <step>
modesty jobs verify <job_id>
modesty jobs tick
modesty jobs reports <job_id>
```

`--data-dir` selects the Modesty home (default `~/.modesty`); jobs live
in `<data-dir>/jobs.db`, step effects in `<data-dir>/job-work` unless
the plan names a workdir.

## Testing

- Unit: `cargo test -p modesty-core --lib jobs::`
- Process chaos + soak: `cargo test -p modesty-core --test jobs_integration`
  (SIGKILL mid-step; aborts in the effect/journal gap for keyed and
  done-marker sinks; abort after intent; version-change resume; a
  30-step mixed soak with injected kills, an approval gate, a handoff,
  and a final world-state verification).
