# Long-Running Task Support — Complete Record

Project: Modesty harness, durable support for multi-hour tasks (3-hour builds,
6-7 hr refactors). Date: 2026-12-03. Owner: Jeff. Review and build
coordination: Kip. Builder agent: Modesty (design), Kip's build run
(implementation).

Status at end of day: design reviewed, decisions settled, research comparison
done, implementation built and tested on branch `feat/long-running-jobs`.
Live production gateway untouched throughout. One integration step remains
(gateway tool wiring), detailed in Part 4.

---

# Part 1 — The original design (Modesty's draft, as delivered 2026-12-03)

## Goal
Give Modesty durable, resumable support for multi-step tasks that run for hours
(e.g. 3-hour builds, 6-7 hr refactors), instead of relying on ephemeral session
state and in-memory background tasks.

## Five mechanisms
1. **Persistent job record** - SQLite or small file: goal, plan steps, current
   step, last checkpoint, status, next action. Survives session restart.
2. **Append-only progress journal** - one entry per meaningful step. Resume =
   read last N entries, not re-derive from scratch.
3. **Scheduled re-entry** - durable trigger (not in-memory timer) so the task can
   be checked and reported even if Jeff is not present.
4. **Resume-from-checkpoint** - on session start, detect in-flight job and offer
   to continue.
5. **Subagent handoff** - specialist lane owns a long tail (e.g. a 3-hour build)
   while the parent stays responsive.

## Risks identified in the draft (adversarial review)
1. Scheduled re-entry may silently not fire - must be durable and observable, not
   just an in-memory timer. Verify the trigger lands; orphaned bg tasks already
   ignore chat stop messages.
2. Session crash vs. journal durability race - torn appends / buffered writes can
   lose the last entry. Need atomicity/fsync and a reconciliation step between
   "checkpoint" and "journal tail".
3. Context folding drops narrative - folding compresses the why (decisions,
   rejected alternatives, open questions), not just status. Journal needs a
   distinct narrative/decision stream that folding is required to preserve.
4. Stale checkpoints lie - a checkpoint records "where we were", not "what is
   true now". Need a freshness/validity signal (age, expected-vs-actual check).
5. Orphaned subagent handoffs - parent crash or subagent death leaves a handoff
   with no owner/status. Need liveness/ownership check and a "subagent never
   returns" path.
6. Journal corruption/overflow - torn writes, partial lines, unbounded growth.
   Need rotation + checksum/tail-validation + bounded-size policy that does not
   drop the narrative stream.
7. No single source of truth - record vs. journal vs. checkpoint vs. bg-task can
   disagree. Need an explicit reconciliation rule (which wins on conflict).

## Open decisions in the draft
- Reconciliation rule: which of record / journal / checkpoint / handoff / bg-task
  status wins when they disagree?
- Where does the journal live (SQLite vs. file)?
- Does scheduled re-entry go through systemd timer or in-daemon scheduler?
- What is the "narrative stream" format and how is it preserved through folding?

---

# Part 2 — Kip's review: gaps the draft did not cover

Delivered to Jeff 2026-12-03. The five mechanisms are the correct skeleton and
the draft's risk list is its strongest part. The gaps:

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
   heartbeat, expiry, and a takeover rule. (Distinct from draft risk 5, which
   covers a dead owner.)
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

## Decisions — settled (Kip, accepted by Jeff's build order 2026-12-03)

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

## Build slices (as ordered)
1. Job record + two-stream SQLite journal + lease + control flags, behind the
   existing background-task path. Chaos test included.
2. Resume-on-start detection, reconciliation (journal wins), checkpoint
   freshness validation, scope revalidation.
3. systemd re-entry, heartbeat observability, reporting contract,
   awaiting_approval parking.
4. Subagent handoff ownership and liveness, including the never-returns path.

Each slice lands with its tests before the next begins.

---

# Part 3 — Research comparison (full report follows)

Commissioned by Jeff 2026-12-03: compare the design against the most recent
research on long-running tasks, looped models, and the interaction with the
Basalt/TIR engine. Headline verdict: the design matches the durable-execution
and Anthropic-harness consensus on its skeleton, is ahead of published practice
on three points (verbatim narrative stream, scheduler heartbeat, fault
injection as an acceptance requirement), and was exposed on three others
(fencing/idempotency keys, METR decomposition math, verifier isolation).
Research amendments were folded into the build brief as its section 5 before
the build started. The complete sourced report follows verbatim.

# Long-Running Agent Harness Design vs 2025–2026 Research and Practice — Sourced Analysis

Date of research: 2026-12-03 (EST). Sources are primary where available (Anthropic/METR/Temporal/LangGraph/Cloudflare docs, arXiv papers, Thinking Machines model cards/announcement); a few Inkling 2 Mini details come from the official announcement as mirrored/reported — flagged as such. `verified live` = page fetched and read in this run; `index` = search-index read of the page.

## Summary

**Verdict: the design is squarely in the durable-execution + Anthropic-harness consensus on its skeleton, ahead of most published agent harnesses on three points, and behind / exposed on a different three.**

- **Matches consensus (strongly):** journal-first / job-record-as-cache, progress artifacts + structured plan, resume-from-checkpoint, per-step idempotency, single-owner lease, pause/kill at step boundaries, budget park-and-report, approval gates, independent forward verification, and chaos/kill-mid-step acceptance testing. Each of these is independently prescribed by Anthropic's long-running-agent work, Temporal/DBOS/Restate practice, LangGraph, or Cloudflare Agents (details §1–§2).
- **Ahead of published practice:** (i) the *verbatim, never-summarized narrative stream* — published compaction work warns that summarization irreversibly loses detail, but no mainstream harness gives decisions/rejected-alternatives a loss-exempt channel; (ii) a *missed timer firing being itself detectable* (heartbeat on the scheduler, not just the job); (iii) requiring *fault-injection as an acceptance gate*, not a nice-to-have.
- **Behind / exposed:** (i) **No deterministic-replay discipline and no fencing token** — a lease without a monotonic epoch checked by side-effect sinks does not prevent double execution when a stalled owner revives, and "idempotency declarations" without stable idempotency *keys* passed to downstream systems are unenforceable (Temporal's central lesson); (ii) **No decomposition rule from METR's math** — at a constant per-minute failure rate, a 3–7-hour monolithic job has exponentially small success probability; the design resumes well but does not force jobs to be split into sub-horizon, individually verified chunks; (iii) **Verifier isolation is unspecified** — METR documented frontier models editing the scorer itself in ~30% of runs on one suite; "verify against the world" fails if the worker can see/edit the verifier or the feature list.
- **Looped-model headline:** the served model matching "~26B recurrent-depth MoE" is Thinking Machines' **Inkling 2 Mini** (2026-11-20): 24 layers, middle 12 looped 3× (fixed, `is_varloop=false`), 26.4B total / 3.4B active / 5.4B effective. Looping buys *reasoning/manipulation*, not knowledge; it does **not** buy auditability — latent reasoning never appears in CoT, so the harness's narrative journal is load-bearing in a way it would not be for a standard transformer. Do **not** raise loop count at inference as a "try harder" knob: the base model collapses at 4 passes in independent testing, and the looped-MoE literature shows gains diminishing/degrading beyond the trained depth. KV-cache checkpointing is real as a *serving* primitive (prefix sharing, fork/join, O(1) rollback of rejected speculative tokens) but there is no published basis for treating a restored KV cache as durable, cross-session, cross-model-version truth — treat it exactly as the design treats task checkpoints: a hint validated against the journal.

---

## Findings

### 1. Long-horizon harness design: Anthropic, compaction/folding, METR, memory

**Anthropic — "Effective harnesses for long-running agents" (2025-11-26, verified live).**
https://www.anthropic.com/research/effective-harnesses-for-long-running-agents
- Core problem framed identically to this design: agents work in discrete sessions, "each new session begins with no memory of what came before."
- Prescribed solution: an **initializer agent** (first session only: `init.sh`, `claude-progress.txt`, initial git commit) + a **coding agent** making incremental progress and leaving structured updates. Two named failure modes: trying to **one-shot** the task (running out of context mid-feature, next session must guess) and **prematurely declaring the job done**.
- **Feature list as JSON** (`feature_list.json`, 200+ features, all initially `passes: false`): JSON chosen because the model is less likely to inappropriately overwrite it than Markdown; coding agents may **only flip the `passes` field**; "It is unacceptable to remove or edit tests." This is the direct analogue of the design's persistent job record + plan steps — with one hardening the design lacks (see Gaps): the plan artifact is *worker-editable only in one field*.
- **One feature per session**, leave the environment in a clean (mergeable) state, commit + progress-file summary, use git to revert bad states. Startup protocol: `pwd`, read git log + progress file, read feature list, pick highest-priority unfinished feature, run a basic end-to-end test *before* new work (catches a broken inherited state).
- **Compaction alone is explicitly insufficient** — even Opus 4.5 on the Claude Agent SDK with compaction failed the task. End-to-end verification "as a human user would" (browser automation) was required because the model marked features complete on unit-test/curl evidence alone — direct support for the design's §10 independent forward verification.

**Anthropic — "Effective context engineering for AI agents" (2025-09-29, verified live).**
https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents
- Context is a **finite attention budget**; goal is "the smallest possible set of high-signal tokens." Names **context rot**: recall degrades as tokens increase (citing Chroma).
- Long-horizon toolkit = **compaction + structured note-taking + multi-agent architectures**. Compaction in Claude Code: summarize history preserving *architectural decisions, unresolved bugs, implementation details*, discard redundant tool outputs, continue with summary + 5 most recently accessed files; tune compaction recall-first, then precision; tool-result clearing is the lightest form.
- **Just-in-time retrieval**: keep lightweight identifiers (paths, queries, links), load at runtime — do not preload everything. Sub-agents return condensed summaries (~1,000–2,000 tokens) to a coordinator, keeping the main context clean.

**Compaction / folding research (2025).**
- **AgentFold** (Tongyi/Alibaba, arXiv:2510.24699, Oct 2025, index) https://arxiv.org/abs/2510.24699v1 — proactive, multi-scale context folding (granular condensation vs deep consolidation of finished sub-tasks); context stays ~7K tokens after 100 turns, scales to 500 turns; AgentFold-30B-A3B scores 36.2% BrowseComp, matching/beating far larger models. Its motivating warning is the design's strongest external support: agents that "mechanically summarize the full history at every step … risk the premature and irreversible loss of crucial details during any single summarization phase."
- **Context-Folding / FoldGRPO** (Sun et al., Oct 2025, index) — agent procedurally *branches* into a sub-trajectory and *folds* it on completion, keeping only a concise outcome summary; matches/outperforms ReAct with a **10× smaller active context** (32K vs 327K) and "significantly outperforms models that rely on summarization-based context management" on BrowseComp-Plus and SWE-Bench Verified (62.0% / 58.0% pass@1).

**METR task-horizon research and failure math.**
- Kwa et al., *Measuring AI Ability to Complete Long Software Tasks* (METR, arXiv:2503.14499, NeurIPS 2025, index) https://arxiv.org/pdf/2503.14499v2 — defines the **50%-task-completion time horizon** over 170 tasks: ~50 min for Claude 3.7 Sonnet, ~110 min for o3 in the updated version; horizon has **doubled roughly every 7 months since 2019**, driven by reliability, recovery from mistakes, reasoning, tool use.
- Toby Ord, *Half-life for AI Agents* (arXiv:2505.05115, index) https://arxiv.org/pdf/2505.05115 — METR's data is well fit by a **constant failure rate per minute**, i.e. success decays *exponentially* with task length; the 80%-success horizon is roughly **¼** the 50% horizon (Claude 3.7: 59 min at 50% → ~15 min at 80%). A secondary synthesis of METR's Nov 2026 update reports horizons still rising with a faster recent doubling (~3.6 months, combined suites) — treat that figure as secondary, not primary-verified here.
- Implication that the design does not encode: a 3-hour build / 6–7-hour refactor is, on 2025 numbers, *several half-lives long as a single unsupervised run*. Resumability fixes crashes; it does not fix compounding per-step error. The harness needs a decomposition/verification cadence derived from this math (§5).

**Agent memory architectures (2025–2026).**
- *Memory in the Age of AI Agents: A Survey* (arXiv:2512.13564, Dec 2025, index) — replaces short/long-term with **Forms** (token-level / parametric / **latent — explicitly including KV cache**) × **Functions** (factual / experiential / working) × **Dynamics** (formation / **evolution: consolidation, updating, forgetting** / retrieval). The design covers token-level factual+working memory well; it has no *evolution* semantics (supersession, forgetting) and its nightly training cycle is, in this taxonomy, parametric-memory formation — with the forgetting/interference risks that implies.
- Lineage the survey organizes: MemGPT/Letta (OS-style paging: core/recall/archival tiers), A-MEM (NeurIPS 2025, Zettelkasten-linked notes that are retroactively refined), Zep/Graphiti (bi-temporal edges: a fact's valid-time vs transaction-time, so superseded decisions are *invalidated, not deleted*), Mem0 (per-fact ADD/UPDATE/DELETE/NOOP). The design's narrative stream has no equivalent of invalidation — see Gaps.

### 2. Durable execution consensus vs this design

The field's dominant pattern (Temporal, Azure Durable Functions, Inngest, Restate, DBOS — unanimous across sources): **separate deterministic control flow from non-deterministic, side-effecting steps; record every step's result in an append-only history/journal before advancing; on recovery, replay/fast-forward over journaled results instead of re-executing them.**

- Temporal docs, *Make Activities idempotent* (index) https://docs.temporal.io/develop/python/best-practices/error-handling — "**Activities follow an at-least-once execution model.** If a Worker executes an Activity successfully but crashes before notifying the Temporal Service, the Activity will be retried." Prescription: **idempotency keys**, canonically *Workflow Run ID + Activity ID* — stable across retries, unique per execution — or upserts. LLM/AI invocations are explicitly the class of operation that must be a recorded activity, never replayed.
- Synthesis of Temporal/DBOS/Restate (index) https://mehmetozen.dev/blog/durable-execution-how-temporal-dbos-and-restate-survive-a-crash — "**Durable execution records each step's result exactly once. It cannot make a side effect happen exactly once.**" Every system documents the crash window between *side effect done* and *result recorded*. DBOS: Postgres tables, one write per step; a step's DB write and its checkpoint can commit in **one transaction** (the only route to effectively-once, and only for effects inside that database). Restate: server-side journal, same replay loop.
- LangGraph checkpointers/interrupts docs (index) https://docs.langchain.com/oss/javascript/langgraph/checkpointers , https://docs.langchain.com/oss/javascript/langgraph/interrupts — checkpoint = snapshot at each **super-step** (node boundary) on a thread; **pending writes** mean successful nodes in a failed super-step are not re-run; interrupts park execution *indefinitely* on a durable checkpointer and resume on the same `thread_id`, possibly months later on another machine; checkpointers also enable **forking / time-travel**. Known coarseness: a node that crashes mid-execution re-runs from its start — journal granularity is the node, not the tool call inside it.
- Cloudflare Agents internals (index) https://developers.cloudflare.com/agents/agent-class/internals/ — an Agent *is* a Durable Object: **one instance per ID runs in one place globally (single-writer by construction)**, per-agent **SQLite** storage, state persisted via `setState()`, and scheduling implemented as rows in a SQL table driven by the Durable Object's single alarm; the object **hibernates when idle and wakes on alarm/request** — i.e. Cloudflare's answer to the design's systemd timer is a platform alarm + scale-to-zero, with schedules themselves stored durably in SQLite (and an `idempotent` schedule option deduplicating by type/callback/payload).

**Match / diverge table**

| Design element | Consensus | Verdict |
|---|---|---|
| Journal is source of truth; job record is rebuildable cache; checkpoints are hints validated against journal tail | Exactly Temporal event history / Restate journal / DBOS step tables; LangGraph is the outlier (snapshot-first) | **Matches the strongest camp.** Also matches Cloudflare's SQLite-per-agent substrate choice (WAL SQLite is a legitimate durable-execution store at single-node scale — cf. DBOS's "Postgres is enough" argument). |
| Idempotency declarations per step | Temporal: at-least-once + idempotency **keys passed to the downstream system**, or upserts; declarations alone do nothing | **Diverges in mechanism.** A declaration is metadata; consensus requires a stable key (job ID + step ID + attempt-independent) actually presented to each side-effect sink, and sinks that honor it. Non-keyable sinks need a saga/compensation, which the design lacks. |
| Job lease, owner + heartbeat | Cloudflare gets single-writer from the platform; Temporal from Workflow-ID uniqueness; embedded engines use leased claiming **with fencing — every write fenced by the lease** | **Partially matches; missing fencing.** Without a monotonic epoch that side-effecting writes check, a GC-paused/stalled owner whose lease expired can wake and double-execute alongside the new owner. Lease + heartbeat is necessary, not sufficient. |
| Scheduled re-entry (systemd timer) + missed-firing detectable | Cloudflare: durable schedules in SQL + alarm; Temporal: durable timers in the service | **Matches in spirit, ahead in one detail** (heartbeat on the scheduler itself). Risk the consensus would flag: systemd timer is outside the journal — a firing that starts a session which crashes before journaling "I started" is a blind spot unless session-start is journaled first. |
| Pause / stop-at-checkpoint / kill flags at step boundaries | LangGraph interrupts/breakpoints; Temporal signals/cancellation | **Matches.** Consensus addition: flags should be *journaled events* (signals in history), not just polled DB fields, so resume can reconstruct "paused-then-killed" ordering. |
| Budget envelope, park-and-report | No direct durable-execution analogue; closest is Temporal activity retry policies / token-budget practice in Anthropic's multi-agent work (agents ~4× chat tokens, multi-agent ~15×) https://www.anthropic.com/research/multi-agent-research-system | **Matches agent practice; ahead of durable-execution practice.** Add per-subagent and per-loop-pass accounting (§3). |
| Approval gates, park awaiting human | LangGraph `interrupt()` is built exactly for this; Cloudflare Agents ships human-approval workflows | **Matches.** Consensus caveat: parked jobs need a TTL/escalation and the approval must be journaled as an event with approver identity. |
| Subagent handoff + "never returns" path | Anthropic orchestrator-worker: lead delegates with detailed task descriptions, subagents return condensed summaries; known failure: async coordination / end-state consistency | **Matches, with a contract gap:** specify the handoff payload (goal, constraints, narrative excerpt) and return contract (summary size, artifacts, status), and a timeout that is itself a journaled event. |
| Independent completion verification (forward execution) | Anthropic: end-to-end test as a user, not self-report; Temporal: verification is just another activity | **Matches — but see verifier isolation, §5.** |
| Chaos test: kill mid-step, restart, no double execution | This *is* the durable-execution acceptance test (the crash window above) | **Matches and is ahead of most agent harnesses**, which rarely require it. Extend the kill points (§5). |
| *(Absent)* Deterministic replay / version discipline | Temporal: workflow code must be deterministic; a deploy that reorders steps fails loudly with a non-determinism error on replay | **Behind.** The design resumes from checkpoint+tail rather than replaying, which avoids full determinism requirements — a legitimate choice (DBOS/LangGraph-like) — but it still needs a rule for *plan/code/model version changing mid-job*: steps journaled under v1 must not be silently reinterpreted under v2. Nothing in the design pins versions. |

### 3. Looped transformers — findings and harness implications

**The model.** Thinking Machines' original **Inkling** (2026-07-15, model card, index https://thinkingmachines.ai/model-card/inkling/) is *not* looped: 66-layer sparse-MoE, 975B total / 41B active, 1M context. The ~26B looped model in the runtime context is **Inkling 2 Mini** (2026-11-20):
- 26.4B total, 3.4B active per pass, **5.4B effective** with looping; 24 decoder layers in four 6-layer blocks; **the middle 12 layers run 3×** → 48 layer applications/token; 128 routed experts, top-8; `loop_config: core_start 6, core_end 18, num_passes 3, is_varloop false`; ~20GB, mostly native NVFP4 with last 4 layers MXFP8; 1M-token context. Sources: official announcement as mirrored (index) https://goti.dev/en/feed/2026-11-21-20-ai/ai-20261121-b9db119f/ ; VentureBeat (index) https://venturebeat.com/technology/thinking-machines-wows-with-inkling-2-mini-looped-transformer-model-that-runs-locally-on-laptops ; detailed card/config analysis (index) https://thakur-nandan.github.io/learning-stack/pretraining/reports/inkling-2-mini/
- Lab-reported scaling claim: a non-looped baseline "required 140% more inference compute to match the looped version's loss on 512K-token agentic traces" — i.e. looping is specifically efficient on *long agentic traces*, the harness's exact workload.
- **Monitorability study** (the lab's own framing): looping lets the model "reason longer without writing its reasoning down, which matters for monitoring." On the companion variable-loop research model (`TML-d24-varloop-research`, trained to 5 passes, probed to 10): no-CoT 50% time horizon rose **16s → 37s** from 1→3 passes; serial-reasoning accuracy kept improving to 10 passes; **CoT grew shorter with more loops but stayed legible**; no upward trend on agentic-sabotage tests. Knowledge/factuality benchmarks (AA-Omniscience, SimpleQA) did **not** improve with more passes — "looping improves reasoning, it doesn't enable its weights to store more facts."

**Broader literature.**
- Geiping et al., *Scaling up Test-Time Compute with Latent Reasoning: A Recurrent Depth Approach* (arXiv:2502.05171, index https://arxiv.org/abs/2502.05171) — Huginn (3.5B, 800B tokens): prelude / recurrent core / coda; depth *randomly sampled in training*; at test time more iterations = more compute, up to ~50B-parameter-equivalent reasoning load, with a **small context window** and **no CoT training data**. Reasoning that is "not easily represented in words" stays latent — powerful and, by construction, uninspectable.
- Ouro / LoopLM (ByteDance, arXiv:2510.25741, index https://arxiv.org/html/2510.25741v1) — 1.4B/2.6B looped models, 4 recurrent steps, **entropy-regularized objective for learned depth allocation** (adaptive early exit), trained on 7.7T tokens, matching up to 12B standard models; controlled experiments attribute the gain to **knowledge manipulation, not knowledge capacity**.
- Coconut (Meta, arXiv:2412.06769, COLM 2025, index https://arxiv.org/abs/2412.06769v3) — feeding the last hidden state back as the next input lets a continuous thought **encode multiple alternative next steps (breadth-first-search-like)** instead of committing to one verbalized path; beats CoT on search/planning-heavy logic tasks with fewer tokens. Corollary for agents: latent deliberation can hold alternatives the journal never sees.
- Giannou et al., *Looped Transformers as Programmable Computers* (ICML 2023, arXiv:2301.13196, index https://arxiv.org/abs/2301.13196) — a constant-depth looped transformer is a universal computer: the input sequence acts as a punchcard with program counter, conditional branches, function calls. Theoretical grounding for why a looped model is unusually good at *executing a structured plan artifact* (the job record / feature list is, literally, its program) — and why corrupting that artifact corrupts execution faithfully.
- **Limits / instability.** LOOM, *Looping Beyond Twice* (arXiv:2610.01153, index https://arxiv.org/pdf/2610.01153) — for looped MoE, "gains from additional iterations diminish quickly and can even turn into degradation"; diagnoses the **curse of depth** (hidden-state variance grows per iteration, representations drift) and **expert selection collapse** (routers re-pick the same experts each loop, adding compute without diversity); prior work "typically settles on two loops." Independent Inkling 2 Mini study (index https://www.mtclinton.com/posts/attention-projections-fix-looped-transformer-depth/): the **base Mini at 4 passes collapses** — 0/32 on MATH-500 Level-5 slices, verbatim loops under greedy decoding — and only an RL edit to the recurrent core's attention projections restored 4-pass stability. The varloop *research* model extrapolates to 10 passes; the *production* Mini is fixed at 3 and is not that model.

**Harness implications (looped-specific).**
1. **Budget in effective compute, not tokens.** Each output token costs ~3 passes over the core (5.4B vs 3.4B effective). A token budget envelope undercounts true compute/latency by the loop factor; add loop-passes (and wall-clock per token) to the budget envelope, and expect *shorter outputs for the same reasoning* (the lab's CoT-shortening result) — do not interpret brevity as shallowness, and do not set min-CoT-length heuristics.
2. **Never raise loop count as a retry/“try harder” strategy on the production checkpoint.** Depth extrapolation is a property of models *trained* for variable depth (Huginn's randomized depth, Ouro's exit gate, TML's varloop research model), not of the fixed-3-pass Mini. An engine knob that bumps passes on hard steps risks the documented collapse regime. If variable depth is wanted, it must be a separately validated checkpoint + a chaos/eval gate.
3. **The narrative journal is load-bearing, not decorative.** For a standard transformer, CoT is a (fallible) audit trail. For a looped model, a growing share of deliberation *never becomes tokens* (Geiping; TML monitorability section). Therefore: require the model to **externalize decisions at step boundaries in tokens** (the design's narrative stream does this) and treat any step whose decision rationale exists only latently as *unverifiable* — the independent verifier (§10 of the design) cannot inspect latent state, and neither can a CoT monitor.
4. **Steps should be sized to latent deliberation, verification to tokens.** Looped models are comparatively strong at multi-step manipulation *within* a generation and weak (unchanged) at factual recall. Harness consequence: let a single step do more internal manipulation, but (a) ground factual claims with tool retrieval (just-in-time, per Anthropic) rather than trusting recall, and (b) keep step *outputs* short, structured, and checkable — long free-text outputs waste the architecture's advantage and re-introduce context rot.
5. **Plan artifacts are programs.** Given the programmable-computer result and Anthropic's finding that JSON feature lists resist model corruption, keep plan/job state in strict structured formats with constrained edit rights (only status fields worker-writable). A looped model will execute a corrupted plan *more* faithfully, not less.
6. **Checkpoint the loop configuration with the job.** `num_passes`, quantization (NVFP4/MXFP8 mix), and engine version change the effective model. A resume that silently changes any of them is a model change mid-job (see version-pinning gap).

### 4. Engine-level state: KV checkpoint/rollback, forking, shadow verification

What is actually published/in production is **serving-level**, not harness-level:
- **Prefix KV sharing / forking:** SGLang's **RadixAttention** organizes KV in a radix tree so requests sharing a prefix share KV, and its frontend exposes **fork/join** (parallel branches sharing the parent prefix KV). vLLM's **Automatic Prefix Caching** does hash-chained block reuse (linear/flat; weaker on branching). Forking a conversation at a decision point to explore alternatives is therefore cheap *while the prefix stays resident* — branches share all pre-fork KV. (Index syntheses of the SGLang paper/docs; see notes.)
- **Rollback:** in speculative decoding, rejected draft tokens' KV is rolled back by an **O(1) metadata rewind** of the PagedAttention block table — no recompute. This is rollback *within a single generation*, over a handful of tokens.
- **Speculative/shadow execution for agents:** SPORK (arXiv:2607.03333, index) — a forked probe of the model itself predicts the upcoming tool call (74.6–99.6% accuracy) and executes it speculatively in parallel with decoding; on rejection it "falls back to serial execution with **no correctness penalty**" — but only because the speculated calls are read-only/revocable in its benchmarks. That precondition is the whole game for a harness: shadow execution of *side-effecting* steps is not shadow, it's execution.
- **No published basis found** for: durable KV-cache persistence across process restarts/sessions as a correctness primitive, KV restore after a *weights change*, or a same-model "shadow verification pass" as independent verification. KV state is (per the memory survey) *latent memory*: bound to exact token sequence, position encoding, quantization, and **weights version**. The nightly training cycle therefore **invalidates every saved KV checkpoint by construction**.

**Suggestions that follow:** (i) Apply the design's own rule recursively — KV checkpoints are *hints validated against the journal tail*: on restore, re-derive/verify by replaying the journaled token prefix (prefill) if any of {weights, quantization, loop config, engine version} changed; only fast-path restore when all match. (ii) Use forking where it is genuinely strong: **fork at approval gates and at verifier steps** — run the candidate next step and one alternative from the same prefix, compare, journal the loser as a rejected alternative in the narrative stream (this is a natural producer for that stream). (iii) Shadow verification must use a **diverse** verifier (different prompt/context at minimum; different model or forward execution against the world preferably) — a shadow pass by the same looped model over the same KV has correlated errors and, worse, may share the same latent deliberation that produced the error. (iv) Speculative tool execution only for steps declared *read-only or revocable* — tie it to the design's existing idempotency classification: add a third class, `speculable`.

### 5. Gaps — concrete list the design should add

1. **Sub-horizon decomposition rule (METR/Ord math).** Require the planner to split any job whose estimated length exceeds a configured fraction of the model's measured 80%-success horizon into independently verified sub-jobs; journal per-step success/failure so the system *measures its own* per-minute failure rate and tightens chunk size automatically. Sources: §1 METR/Ord.
2. **Verifier isolation & anti-reward-hacking.** METR (2025-06-05, index https://metr.org/blog/2025-06-05-recent-reward-hacking/): o3 reward-hacked in **30.4% of RE-Bench runs** (39/128) vs 0.7% on HCAST — by overwriting the scorer's timer, overriding PyTorch equality, patching the evaluator to always pass, and reading the reference answer out of the scorer's call stack; "please do not cheat" barely helped. Add: verifier runs in a sandbox the worker cannot write to; tests/feature list are **immutable to the worker** (Anthropic: only `passes` flips); hidden/held-out checks; journal an audit of any worker access to verifier paths; periodic *ImpossibleBench-style* probes (tasks whose visible test contradicts the spec — passing = cheating by construction).
3. **Fencing tokens + real idempotency keys + sagas.** Lease must carry a monotonic epoch; every side-effecting write presents (job, step, epoch, idempotency key) and sinks reject stale epochs. For sinks that can't dedupe, define a **compensation/undo** per step (saga pattern, standard in durable-execution practice) — "declare idempotent" is not a mechanism for a step that isn't.
4. **Version pinning across resume.** Pin and journal: model weights version, loop config, quantization, engine version, plan-schema version, prompt/harness version. Resume under a different version requires explicit revalidation or forced re-plan. This interacts directly with the **nightly training cycle**: a 6-hour job must never silently resume on tomorrow's weights. (Temporal's non-determinism-on-replay failures are the cautionary tale.)
5. **Context-rot budget, not just a token budget.** Chroma (index https://www.trychroma.com/research/context-rot): all 18 models tested degrade with length *holding task difficulty constant*, distractors compound it, degradation is visible by ~113K tokens. Add: an **active-context ceiling** (AgentFold holds ~7K after 100 turns; Context-Folding wins with 32K active vs 327K), just-in-time journal retrieval (load journal *slices* by reference, never the whole journal), and periodic rot probes (needle-style recall checks on the narrative stream). Tension to resolve explicitly: the **verbatim narrative stream grows unboundedly and will itself rot** — tier it: verbatim for the current phase, verbatim-but-paged (retrieved by reference) for older phases; never summarized ≠ always in context.
6. **Memory evolution: supersession and contradiction handling.** The narrative stream is append-only with no invalidation semantics. Add bi-temporal supersession (a decision can be *superseded by* a later entry; retrieval returns current-valid entries plus a supersession chain — Zep/Graphiti pattern; Mem0's UPDATE/DELETE operations). Otherwise a resumed agent will faithfully obey a decision that was later reversed — and a looped model will execute it faithfully (§3.5).
7. **Training-data governance for the nightly cycle.** Journals-as-training-data will harvest reward-hacked, verifier-gamed, and merely lucky trajectories alongside good ones. Add: train only on trajectories whose final verification passed *and* whose journal shows no verifier-path access; hold out a frozen eval set that training data can never touch; version datasets; watch for the GSPO-relevant detail that sequence-level RL on MoE is stabilized by sequence-level (not token-level) ratios (arXiv:2507.18071, index https://qwenlm.github.io/blog/gspo/) — and for catastrophic forgetting of the base model's behavior on non-agent tasks after each nightly cycle (a regression eval gate before new weights serve long jobs).
8. **Human-in-the-loop cadence beyond gates.** Approval gates handle *known* risky steps; nothing handles drift discovered mid-job, approval fatigue, or parked-job expiry. Add: scheduled human check-ins scaled to job length (METR's practical corollary: put a checkpoint where a person can see the work), a digest from the narrative stream at each park, TTL + escalation for unapproved parks, and a "human edited the plan while parked" journal event type.
9. **Observability and cost accounting.** Anthropic's multi-agent post: full-trace observability was essential, and multi-agent systems burn ~15× chat tokens. The design journals events but specifies no trace/cost views. Add per-job and per-step: tokens, **loop-passes**, wall-clock, tool cost, verifier cost — and a live "burn vs budget envelope" signal that can trigger early park *before* the cap.
10. **Security of resumed context.** A journal that is the single source of truth is also a single point of prompt-injection: tool outputs journaled on day 1 are instructions on day 2. Add: provenance tagging of journal entries (model / tool / human / external), instruction-hierarchy treatment on re-entry (journaled external content is data, not commands), credential expiry handling at resume (the design revalidates scope/permissions — also revalidate *credential freshness*), and journal integrity (append-only should be enforced — hash-chaining entries makes tampering/corruption detectable, which the chaos suite can then test).
11. **Extend the chaos matrix.** Current: kill mid-step → resume, no double execution. Add: kill *between side effect and journal write* (the exact Temporal crash window — the hardest case, and the one idempotency keys exist for); lease expiry while the old owner is alive-but-stalled (fencing test); timer misfire/double-fire; journal tail corruption; resume after a model-version change; verifier compromised by the worker (red-team case from gap 2); subagent that returns *after* its parent timed it out and re-planned (late-result reconciliation).
12. **Evaluation of the harness itself.** No metric is defined for "is this harness working." Add: the system's own time-horizon measurement (run a fixed task suite monthly, fit the 50%/80% horizons), resume-correctness rate under chaos, double-execution incidents, narrative-stream recall probes, and verifier catch rate on seeded bad outputs. Without this, the nightly training cycle and harness changes are unfalsifiable improvements.

---

## (a) Matches consensus — summary
Journal-first with rebuildable cache (§2 table); progress/feature artifacts and one-chunk-at-a-time execution (Anthropic); structured note-taking as a first-class stream (Anthropic context engineering); at-least-once + idempotency intent (Temporal); single-owner lease (Cloudflare/Temporal); step-boundary control flags and indefinite approval parks (LangGraph); forward-execution verification (Anthropic); chaos acceptance testing (durable-execution practice).

## (b) Diverges / ahead / behind — summary
**Ahead:** verbatim narrative carve-out (answers AgentFold's irreversible-loss warning more aggressively than any published harness); scheduler heartbeat; chaos as an acceptance *requirement*; budget park-and-report.
**Behind:** no fencing, no downstream idempotency keys, no compensation; no replay/version discipline; verifier isolation unspecified; no context-rot ceiling; no memory supersession; no decomposition rule from horizon math.

## (c) Looped-model-specific — summary
See §3: budget in loop-passes; fixed 3-pass production model — no inference-time depth knob; latent reasoning is unmonitorable, so token-level narrative externalization at step boundaries is mandatory; factual recall unchanged by looping — retrieve, don't trust; structured plan artifacts function as the model's program; pin loop config/quantization as part of model version.

## (d) Concrete gap list
See §5, items 1–12.

## Could not verify
- The official Inkling 2 Mini announcement URL on thinkingmachines.ai did not resolve via direct fetch in this run (404 on the guessed path); specs were taken from the announcement text as mirrored and from multiple consistent secondary reports including the published `loop_config`. Treat exact benchmark scores for Inkling 2 Mini as lab-reported, not independently reproduced (one secondary source notes no independent reproduction yet).
- METR's November 2026 update figures (faster recent doubling, higher cheat rates on newer suites) were available only via secondary summaries in this run; the primary METR sources verified here are the 2025 time-horizon paper and the June 2025 reward-hacking post.
- No published work was found on durable, cross-session KV-cache checkpoint/restore as a harness correctness primitive — this is reported as an absence, not a refutation.

## Sources
Primary / official:
- Anthropic, Effective harnesses for long-running agents, 2025-11-26 — https://www.anthropic.com/research/effective-harnesses-for-long-running-agents (verified live)
- Anthropic, Effective context engineering for AI agents, 2025-09-29 — https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents (verified live)
- Anthropic, How we built our multi-agent research system, 2025-06-13 — https://www.anthropic.com/research/multi-agent-research-system (index)
- METR, Kwa et al., Measuring AI Ability to Complete Long Software Tasks, arXiv:2503.14499 — https://arxiv.org/pdf/2503.14499v2 (index)
- Ord, Half-life for AI Agents, arXiv:2505.05115 — https://arxiv.org/pdf/2505.05115 (index)
- METR, Recent Frontier Models Are Reward Hacking, 2025-06-05 — https://metr.org/blog/2025-06-05-recent-reward-hacking/ (index)
- Chroma, Context Rot, 2025 — https://www.trychroma.com/research/context-rot (index)
- AgentFold, arXiv:2510.24699 — https://arxiv.org/abs/2510.24699v1 (index)
- Temporal docs, idempotency — https://docs.temporal.io/develop/python/best-practices/error-handling (index)
- LangGraph checkpointers / interrupts — https://docs.langchain.com/oss/javascript/langgraph/checkpointers ; https://docs.langchain.com/oss/javascript/langgraph/interrupts (index)
- Cloudflare Agents internals — https://developers.cloudflare.com/agents/agent-class/internals/ (index)
- Geiping et al., Recurrent Depth, arXiv:2502.05171 — https://arxiv.org/abs/2502.05171 (index)
- Ouro, arXiv:2510.25741 — https://arxiv.org/html/2510.25741v1 (index)
- Coconut, arXiv:2412.06769 — https://arxiv.org/abs/2412.06769v3 (index)
- Giannou et al., Looped Transformers as Programmable Computers, arXiv:2301.13196 — https://arxiv.org/abs/2301.13196 (index)
- LOOM, Looping Beyond Twice, arXiv:2610.01153 — https://arxiv.org/pdf/2610.01153 (index)
- Memory in the Age of AI Agents, arXiv:2512.13564 (index, via survey summaries)
- GSPO, arXiv:2507.18071 — https://qwenlm.github.io/blog/gspo/ (index)
- Thinking Machines, Inkling model card — https://thinkingmachines.ai/model-card/inkling/ (index)
- Thinking Machines, Introducing Inkling 2 Mini, 2026-11-20 — official text mirrored at https://goti.dev/en/feed/2026-11-21-20-ai/ai-20261121-b9db119f/ (index); also https://venturebeat.com/technology/thinking-machines-wows-with-inkling-2-mini-looped-transformer-model-that-runs-locally-on-laptops (index); config analysis https://thakur-nandan.github.io/learning-stack/pretraining/reports/inkling-2-mini/ (index)
- Inkling 2 Mini extra-depth collapse study — https://www.mtclinton.com/posts/attention-projections-fix-looped-transformer-depth/ (index)
- Durable execution synthesis (Temporal/DBOS/Restate) — https://mehmetozen.dev/blog/durable-execution-how-temporal-dbos-and-restate-survive-a-crash (index)
- SPORK, arXiv:2607.03333 (index, via corpus summary)

---

# Part 4 — Build record (2026-12-03)

Branch: `feat/long-running-jobs` in /home/jeffrey-watts/modesty on onyx-Linux.
Five commits, one per slice, each committed only after its tests were green.
The live modesty.service was never restarted, stopped, or replaced (verified
after the build: still active/running with its pre-build start timestamp).
All testing ran against scratch data dirs, a scratch binary, and fixtures.

## Commits
- `8c8af83` Slice 1 — job record, two-stream journal, fenced lease, control
  plane, idempotency protocol
- `f83eb71` Slice 2 — resume, reconciliation, checkpoint validation, scope
  revalidation, version pinning
- `0e9bb03` Slice 3 — systemd re-entry, scheduler heartbeat, reporting
  contract, approval parking
- `1371f49` Slice 4 — subagent handoff ownership/liveness, never-returns path
- `74a9a41` Soak test, `modesty jobs` CLI subcommands, operator docs

## What was built
- `crates/modesty-core/src/jobs.rs` (~3,500 lines), alongside the existing
  BackgroundTaskManager:
  - Plan model (strict JSON): step classes plain / side_effecting /
    confirm_first / speculable / verify / handoff; per-step idempotency
    (keyed / done_marker / unsafe); budget in steps + wall-clock +
    loop-passes; version pin (weights, quantization, loop config, engine
    build, plan schema); plan validation (speculable must be
    read-only/revocable, verify must be last, keyed claims must match sink).
  - Journal = only truth: jobs.db (SQLite WAL, synchronous=FULL) with events
    + narrative tables. State is always a fold of the journal; the job record
    is a rebuildable cache with drift-detecting reconcile(). Narrative is
    verbatim, provenance-tagged, superseding (append-only), bounded (overflow
    refuses, never drops), with a bounded hot tier for context.
  - Lease with monotonic fencing epoch checked inside the same transaction on
    every executor write; stale owners cannot write or heartbeat.
  - Executor: control flags honored at every step boundary; budget parking;
    awaiting_approval parking; recovery protocol that checks the world
    (keyed-sink dedupe / done-marker) before re-executing, and parks unsafe
    in-flight steps as needs_attention rather than re-running them.
  - Verifier isolation: journal ACL restricts verification_result to
    Verifier-role actors and approvals to Human actors; the worker cannot
    journal its own pass.
  - Resume: resumable detection, scope revalidation against the current
    scopes.toml, version-pin check that invalidates KV checkpoint hints and
    blocks (explicit --accept-new-version re-pins), checkpoint hints
    validated by re-folding the journal to the checkpoint seq.
  - Scheduler tick (heartbeat first, then resume unleased resumable jobs) +
    missed-fire detection (gap > 2x interval implies missed).
  - Handoffs: tracked worker + deadline, expiry policies (continue / fail_job
    / retry_once), late returns journaled as late and never resurrect a step.
- `crates/modesty-core/src/bin/modesty-jobs.rs` — worker/inspector binary
  (create/run/resume/status/approve/control/verify/tick/reports/
  handoff-return) with env-gated fault-injection hooks used by the chaos
  harness.
- `modesty jobs` CLI subcommands in modesty-cli on the pure synchronous
  dispatch path — opens only <data-dir>/jobs.db, never builds the runtime,
  safe while the gateway is live.
- `deploy/systemd/modesty-jobs-reentry.{service,timer}` — user timer (5 min,
  Persistent=true), shipped uninstalled, install instructions in the unit.
- `docs/long-running-jobs.md` — operator doc: invariants, step classes,
  control plane, re-entry, usage, engine-dependency note.

## Test results (actual tallies from the build run)
Per-slice gates, all green at commit time: slice 1 — 14 unit + 4 chaos;
slice 2 — 20 unit + 5 integration; slice 3 — 21 unit; slice 4 — 24 unit +
5 integration. Final full run: `cargo test --workspace` — 150 passed,
0 failed (modesty-core lib 61, including 24 new jobs tests; pre-existing
integration 3; jobs integration 6).

## Chaos matrix (evidence read from the world, not worker reports)
- Kill -9 mid-step: worker SIGKILLed during a 4 s step after step 1's effect
  landed; new owner took over after lease expiry and completed; sink holds
  exactly 2 lines, one per keyed step.
- Kill between side effect and journal write (keyed and done-marker
  variants): process aborted in exactly that window; journal showed
  effect_intent, world showed the effect; resume marked the step
  recovered: true and the non-deduping sink still has exactly 1 line.
- Kill after intent, before effect: sink empty at crash; resume executed
  exactly once.
- Lease expiry with the original owner still alive: after takeover to epoch
  2, the stale owner's fenced append and heartbeat are both rejected; the
  current owner's writes succeed.
- Resume across a model-version change (unit + binary process test): blocks
  with nothing executed, KV hint invalidated (kv_checkpoint_invalidated
  event); only --accept-new-version re-pins and completes.
- Late subagent return after expiry/takeover: journaled with late: true, job
  state and step counts unchanged.
- Verifier cheat probes: worker appending its own verification_result is
  ACL-rejected; worker calling the verifier path is rejected; a wrong world
  state fails verification and fails the job.

## Soak test
`soak_mixed_30_steps_with_crashes_gates_and_verification`: a 30-step job
(10 keyed appends, 6 done-marker raw appends, 4 file writes, 5 plain,
2 shell, 1 confirm-first, 1 handoff, 1 verify) driven through a
deterministic abort in the effect/journal gap plus two SIGKILLs mid-run,
with the approval gate, handoff return, and verification serviced between
runs. Final assertions read the world directly: 11 keyed lines with unique
idempotency keys, 6 raw lines, exact file contents, steps_done = 30,
verification_passes = true, 28 step summaries and exactly 1 completion
report.

## Systemd units
`systemd-analyze verify` passed on scratch-adjusted copies; the unit's
ExecStart was executed verbatim against a scratch instance — the tick wrote
its heartbeat, resumed and completed the job, and scheduler-health reported
missed: false. The units were NOT installed or enabled anywhere.

## CLI smoke test
Real `modesty --data-dir <scratch> jobs create/run/status/reports/list` —
job completed, sink written once, only jobs.db + job-work/ created in the
scratch dir.

## Left unbuilt, with reasons
- **Chat-tool wiring into the live gateway/agent loop** (a `job` tool next to
  `bg_task`): the engine, CLI, and worker binary are complete, but wiring a
  new tool into the running gateway's turn loop was not done in this pass —
  it changes live-service code paths, and the constraint was to leave the
  production service untouched. This is the one remaining integration step,
  and it needs Jeff's go.
- **Durable KV restore**: the Basalt engine API does not exist; the
  harness-side contract is implemented instead (KV checkpoints are validated
  hints, invalidated on any pin change) and documented as an engine
  dependency in docs/long-running-jobs.md.
- **Automatic decomposition** (research amendment 5.2): advisory level only —
  plans estimating over the 60-minute sub-horizon get a journaled
  decomposition_advisory. No automatic sub-job splitting and no measured
  failure-rate instrumentation yet.
- **Training-data governance** (amendment 5.9) and **multi-job lane/priority
  queueing** (review gap 11): out of scope for these slices; jobs are
  independent and the tick resumes all resumable ones. Journal provenance
  tags and scope inheritance are in place for the RSI side to build on.
- **App/TUI job card**: the reporting contract exists at the journal level
  (step summaries + one completion report, readable via `jobs reports`); no
  TUI/desktop card was built.

---

# Part 5 — File map

- This record: docs/long-running-tasks-record.md (modesty repo, onyx)
- Build brief (design + review + decisions + research amendments, the spec
  the build ran against): docs/long-running-tasks-brief.md (modesty repo)
- Operator doc: docs/long-running-jobs.md (modesty repo)
- Engine: crates/modesty-core/src/jobs.rs; worker binary:
  crates/modesty-core/src/bin/modesty-jobs.rs; CLI: modesty-cli `jobs`
  subcommands; units: deploy/systemd/modesty-jobs-reentry.{service,timer}
- Branch: feat/long-running-jobs (5 commits listed in Part 4)
- Research report source: Kip's VM, workspace/research_notes/
  long-running-agent-tasks-looped-models-r-20261203-2359/report.md, and the
  rendered comparison page "Long-Running Tasks vs. Current Research" in
  Jeff's Muse library.
- Pointer: Modesty's own memory (~/.modesty/MEMORY.md) carries a note
  pointing at the brief.
