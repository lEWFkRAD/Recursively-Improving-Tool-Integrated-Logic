# Long-Running Task Support — Review Amendments and Build Brief

Source: Modesty's design draft (2026-12-03), reviewed by Kip at Jeff's request.
Status: approved to build, in the slices at the bottom. Decisions in section 3 are
settled unless Jeff overrides.

## 1. What the draft gets right

The five mechanisms are the correct skeleton. The adversarial risk list is the
strongest part, especially narrative loss under context folding (risk 3) and the
no-single-source-of-truth problem (risk 7). Build on it as written.

## 2. Gaps the draft does not cover

1. **Control plane.** The draft notes orphaned background tasks ignore chat stop
   messages but designs no fix. The job record needs a `control` field
   (run / pause / stop-at-checkpoint / kill-now) that the executor checks at
   every step boundary. Stop must be a mechanism, not a hope.
2. **Double execution on resume.** A crash between performing a step's side
   effect (write, push, send) and journaling it means resume runs the step
   twice. Steps must declare idempotency or carry a done-marker protocol, and
   reconciliation must verify side effects in the world, not only read state.
3. **Two live owners.** Phone, desktop, and a scheduled re-entry can all detect
   the same in-flight job and resume it at once. Jobs need a lease: owner id,
   heartbeat, expiry, and a takeover rule. (Distinct from risk 5, which covers
   a dead owner.)
4. **Budget envelope.** A durable 6-7 hr task can be durably expensive. Every
   job carries max steps, max wall-clock, and max tokens; hitting any cap parks
   the job and reports, never silently continues.
5. **Approval gates.** Steps that send, spend, delete, or push are classified
   at plan time: auto vs. confirm-first. A confirm-first step parks the job in
   `awaiting_approval`; it does not fail and does not proceed.
6. **Reporting contract.** Re-entry reporting needs a cadence: summaries at
   step boundaries only, one consolidated completion report, no per-check spam.
   Surface job status as a card in the app, following the staged-pack /
   Morning Desk pattern already in the product.
7. **Chaos test is a build requirement.** The system's whole claim is surviving
   crashes. Slice acceptance requires a fault-injection test: kill -9 mid-step,
   host-process restart, verify resume correctness and no double execution.
   Unverifiable durability is not durability.
8. **Schema versioning.** Builds ship daily; a 7-hour job started under record
   format v1 must resume under v2. Version the record; write migrators, or
   refuse gracefully with the journal intact.
9. **Assume host reboot, not session restart.** Onyx itself crashed and
   rebooted on 2026-12-03 (GPU fault). Any mechanism that lives only in the
   daemon's memory fails the exact case this feature exists for.
10. **Scope revalidation at resume.** A resumed job re-checks scopes.toml; its
    permissions are what scopes say now, not what they said at start. The
    journal inherits the job's scope for privacy and RSI-export purposes.
11. **Multi-job policy.** Define queueing: one long job per lane, explicit
    priority, and what a second 6-hour request does (queue, not collide).
12. **Independent completion check.** A job's final step is a verification step
    executed against the world (forward-execution), not the worker's
    self-report. House doctrine: nothing accepted without it.

## 3. Open decisions — settled

- **Reconciliation rule:** the journal is the only truth. The job record is a
  derived cache, rebuildable from the journal at any time. Checkpoints are
  hints, validated against the journal tail before use. Background-task status
  is advisory and never wins a conflict.
- **Journal storage:** SQLite in WAL mode, alongside sessions.db / rsi.db.
  Two tables: `events` (status stream) and `narrative` (decision stream:
  decisions, rejected alternatives, open questions, constraints). A plain file
  invites the torn-append failure the draft itself flags.
- **Scheduled re-entry:** systemd user timer, following the sleep-consolidation
  pattern already proven on this box (timer + idle guard + flock). The timer
  writes a heartbeat each fire; a missed heartbeat is itself reportable. No
  in-daemon scheduler as the primary mechanism.
- **Narrative stream:** structured entries {ts, kind, text, refs}, carried
  through context folding verbatim, never summarized. Bounded by count; the
  bound drops nothing silently (overflow parks the job and reports).

## 4. Build slices

1. Job record + two-stream SQLite journal + lease + control flags, behind the
   existing background-task path. Chaos test included.
2. Resume-on-start detection, reconciliation (journal wins), checkpoint
   freshness validation, scope revalidation.
3. systemd re-entry, heartbeat observability, reporting contract,
   awaiting_approval parking.
4. Subagent handoff ownership and liveness, including the never-returns path.

Each slice lands with its tests before the next begins.

## 5. Research amendments (2026-12-03, from Kip's literature comparison)

Full report: ~/workspace/research_notes on Kip's VM (long-running-agent-tasks-looped-models research run, 2026-12-03). The design matches the Temporal/Restate/DBOS + Anthropic harness consensus on its skeleton. These items amend it:

1. **Fencing tokens.** The lease needs a monotonic epoch, checked on every
   write. A stalled owner that revives after lease expiry must be unable to
   write. Steps carry stable idempotency keys (job id + step id) presented to
   downstream sinks; non-dedupeable sinks get saga/compensation entries.
2. **Decomposition rule.** Per METR/Ord: success decays exponentially with
   task length at a roughly constant per-minute failure rate; the 80% horizon
   is about a quarter of the 50% horizon. Jobs longer than the measured
   sub-horizon must decompose into independently verifiable sub-jobs. Measure
   Modesty's own failure rate; do not assume it.
3. **Verifier isolation.** The worker may only flip a `passes` field. Tests,
   gates, and scorers are immutable to the worker (METR documented scorer
   tampering in 30.4% of o3 RE-Bench runs). Add cheat probes.
4. **Version pinning.** A job pins model weights, loop config, engine build,
   and plan schema at start. A version change across resume invalidates KV
   checkpoints and requires revalidation, never silent continuation. The
   nightly training cycle makes this a routine case, not an edge case.
5. **Context ceiling.** Verbatim narrative is preserved in storage, not held
   always in context. Tier it: hot summary in context, full stream retrieved
   just-in-time. Active context stays small (AgentFold holds ~7K; degradation
   is measurable by ~113K tokens).
6. **Supersession.** Narrative entries can be invalidated by later entries
   (bi-temporal: record when it was true and when it was learned). Append-only
   storage, superseding semantics.
7. **Looped-model rules.** Budget in loop-passes, not tokens. Never raise the
   loop count as a retry strategy (untrained depth extrapolation collapses).
   Latent deliberation is invisible to the journal, so step rationales must be
   externalized to count as auditable. Plan artifacts stay strict JSON.
8. **KV checkpoints are hints.** Same rule as task checkpoints: validated
   against the journal, invalidated by any change in weights, quantization,
   loop config, or engine version. Fork at approval gates and journal the
   losing branch as a rejected alternative. Add a `speculable` step class
   (read-only / revocable) for speculative tool execution.
9. **Training-data governance.** The nightly cycle trains only on
   verified-clean trajectories, keeps a frozen holdout, and gates on a
   forgetting regression check.
10. **Journal integrity.** Journal content is untrusted input on resume
    (prompt-injection surface). Provenance-tag entries; the executor does not
    treat journal text as instructions.
