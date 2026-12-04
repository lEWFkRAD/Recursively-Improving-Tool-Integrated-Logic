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
- **Fencing & process-unique leases.** Every executor write carries the
  lease `(owner, epoch)` checked inside a SQLite `BEGIN IMMEDIATE`
  transaction. CLI and worker binaries generate process-unique owner IDs
  (`prefix:pid:rand`), live leases cannot be re-acquired by matching owner
  string (must heartbeat with fence), leases release cleanly on park
  (approval/pause/handoff/block), and the heartbeat watchdog self-fences
  and terminates active child process groups on `Control::Kill` or lease
  loss.
- **No double execution & workdir confinement.** Side-effecting steps
  declare an idempotency mode. `keyed`: the sink dedupes on `job_id:step_id`.
  `done_marker`: the effect drops an fsynced trace. `WriteFile` writes
  atomically via temp-file + fsync + rename. All step and verifier file
  paths are canonicalized and strictly confined to the job workdir;
  `revalidate_scope` canonicalizes before checking `scopes.toml`.
  `unsafe` steps found in flight after a crash park as `needs_attention`.
- **Verifier isolation.** The worker cannot journal a verification
  result or an approval; the journal ACL restricts those event kinds to
  Verifier / Human actors. A job's final verify step is checked against
  the world by `verify`, never by the worker's self-report.
- **Backend-aware version pinning (Kiln-first, Basalt/remote fallback).**
  Jobs pin `engine`, `weights_id`, `model_sha256`, `overlay_id`,
  `loop_config`, `loop_mode`, `quantization`, `kv_compaction`,
  `engine_build`, and `plan_schema`. `modesty jobs` and `modesty-jobs`
  probe live `/v1/status` (`--status-url` / `MODESTY_JOBS_STATUS_URL` /
  `cfg.base_url`) instead of static defaults. On Kiln, pinning an overlay
  (`POST /v1/rsi/overlays/:id/pin`) + routing via `X-Kiln-Overlay` allows
  in-flight jobs to finish across zero-restart RSI promotions without
  silent weight drift. Resuming under a different pin blocks the job and
  invalidates KV checkpoint hints; only `resume --accept-new-version`
  re-pins.
- **Budgets** are steps, active execution wall-clock (excluding parked
  human-wait/pause time), and loop-passes (fed from Kiln's
  `kiln_loop_passes` usage telemetry, not tokens). Hitting a cap parks the
  job (`budget_parked`) and reports.
- **Narrative** entries (decisions, rejections, questions, constraints)
  are stored verbatim with provenance, can be superseded (never
  edited), and overflow refuses rather than dropping entries. Context
  uses a prefix-cache-friendly block-aligned hot tier
  (`narrative_context_stable`) so Kiln's RadixPrefixTree + CoW prefix
  cache stays hot within a phase; the full stream is retrieved
  just-in-time. Journal text is untrusted input on resume.

## Kiln engine hooks

When backed by Kiln (`kiln-server` on `:8012` staging or `:8010` prod):

- `/v1/status` exposes `kiln.{model_sha256, loop_config, quantization, default_loop_mode, kv_compaction, overlays[*].pinned_by, bg_max_temp_c}`.
- `/v1/chat/completions` emits `kiln_loop_passes`, `kiln_overlay_id`, and `kiln_loop_mode` in both JSON and SSE `usage`.
- `X-Kiln-Priority: background` isolates background job warm KV slots from interactive chat tabs, yields scheduling priority to active interactive turns, and enforces the GPU thermal guard (`KILN_BG_MAX_TEMP_C`, default `82°C`, returning `503` + `Retry-After: 30`).
- `X-Kiln-Tir-Policy: readonly` refuses mutating/code-exec Tier-1 TIR syscalls (`sandbox_patch`, `sandbox_test`, `sandbox_shell`) while allowing read-only Tier-0 and Tier-1 tools (`fs_inspect`, `kb_recall`, `sys_probe`, `fork_think`, `sandbox_diff`).
- `POST /v1/rsi/overlays/:id/pin` and `DELETE /v1/rsi/overlays/:id/pin` (loopback/HMAC control-auth gated) protect pinned overlays from `unload` while a job relies on them.

## Step classes

`plain` (no durable effect), `side_effecting`, `confirm_first` (parks
for a human `approve`), `speculable` (read-only/revocable actions only,
enforced at plan validation and clamped via `X-Kiln-Tir-Policy: readonly`),
`agent_milestone` (drives Modesty's turn loop with Kiln background
priority, pinned overlay, prefix-stable narrative, optional `verify_cmd`,
and `git worktree` commit/rollback), `verify` (final step; checks file
expectations, forward-execution `command`, and `immutable_paths` git-diff
anti-tampering by the independent verifier), `handoff` (delegated to a
subagent lane with a deadline; expiry policy `continue` / `fail_job` /
`retry_once`; late returns are journaled as late and change nothing).

Plans also support append-only `amend_plan` (`plan_amended` events) to
insert bounded repair steps before the final `verify` step without
altering the immutable outer contract or verifier.

## Chat tool (`job`)

Wired alongside `bg_task` in `ModestyRuntime` (`crates/modesty-core/src/lib.rs`)
with actions `create`, `start`, `resume`, `list`, `status`, `reports`,
`narrative`, `narrate`, `amend`, and `control`. `approve`, `deny`, and
`verify` are explicitly refused on the LLM tool path to preserve human and
verifier isolation.

## Control plane

`control <job> pause|stop|kill|run` is honored at every step boundary —
stop is a mechanism, not a hope. Paused jobs are skipped by the
scheduler tick.

## Re-entry

`deploy/systemd/modesty-jobs-reentry.{service,timer}` (user timer,
every 5 min, `Persistent=true`) runs under `flock -n` with `tick --detach`:
heartbeat first, then dispatches detached per-job `resume` workers for
every resumable job with no live lease — including expired
`awaiting_handoff` jobs so their `on_expire` policy fires promptly —
without blocking the 5-minute heartbeat. `scheduler-health <interval_ms>`
reports `missed: true` when the heartbeat gap exceeds 2x the interval.
The units ship uninstalled; see the service file for install commands.
The tick never restarts the gateway.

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
