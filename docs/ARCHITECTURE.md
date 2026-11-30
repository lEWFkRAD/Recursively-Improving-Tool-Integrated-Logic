# Architecture: Three-Memory Local Agent Stack (TIR Kernel v4 + Hindsight + Surgical MoE RSI)

Traditional LLM agents keep almost all intelligence, memory, tool routing, retry handling, and compaction in an **external harness** communicating with a stateless model over slow HTTP turns.

**`basalt-tir-rsi`** inverts that split on a single workstation GPU (NVIDIA RTX PRO 6000 Blackwell 96 GB running Basalt v0.5.6 + `Inkling-2-Mini`):

## 1. The Three-Memory Split

| Memory Type | Implementation | Latency | Update Cadence | What Lives Here |
|---|---|---|---|---|
| **Working / Sensory-Motor** | **Basalt TIR Kernel v4** (`serve/tir_*.py`, `calc.py`, `service.py`) | `0.3–35 ms` | Real-time (inside decode pass) | File outlines (`ast`), `rg`, read-only Python/JSON/CSV/SQLite (`execute_code`), GPU `fork_think`, CoW `sandbox_patch`+`sandbox_test`, Live KV Rollback & In-KV Folding |
| **Episodic (Facts)** | **Hindsight** (`:9177`) + FTS5 sessions via `kb_recall` | `~180 ms` | Instant (every session) | Host ports, machine quirks, past decisions, skills, memories — never stale, zero weight training required |
| **Procedural (Habits)** | **Surgical Specialist MoE RSI** (`rsi/run_rsi_v7_tir_kernel.py`) | Weekly (~15 min GPU) | Weekly (gated by Blind eval) | Thinking instincts compiled into **20 specialist MoE experts (`<0.8%` of weights)** while freezing all routers, attention, L0–L5 prelude, Tax/GAAP experts, drafter, and Q8 coda |

## 2. Two-Tier Security Boundary (Local Owner vs. Cloud Guests)

Because the same Basalt GPU instance serves both local Hermes (`:8010` loopback) and external cloud guests (`:8443` / LAN), Tier 1 host tools are **triple-locked**:

1. **Reverse Proxy Layer (`security/door8010.py`):** Strips `X-Basalt-*` control headers from non-loopback peers and stamps `X-Forwarded-For` provenance.
2. **Transport + Token Auth Gate (`kernel/serve/tir_kernel.py`):** Tier 1 requires `--tir-kernel-token-file`, `remote_reason() == ""` (strict loopback with zero proxy/forwarding headers), AND constant-time HMAC match on `X-Basalt-Kernel-Token`. Unauthorized callers never see Tier 1 specs in rendered prompts, and any prompt-injected Tier 1 call is hard-refused before dispatch.
3. **Out-of-Process Policy Worker (`kernel/serve/tir_worker.py` + `tir_policy.py`):** Runs in a separate process over a `0600` Unix domain socket enforcing:
   - Symlink-safe read-only path jail (`realpath`)
   - Hard secret & PII denylist (`.env*`, `.ssh`, `auth.json`, `config.yaml*`, keys, client folders)
   - Regex secret redaction on all outputs
   - Zero-shell read-only `terminal` classifier (`shell=False`)
   - Read-only `execute_code` AST + `RLIMIT_FSIZE=0` + `ws_sqlite` (`?mode=ro` + `PRAGMA query_only = ON`)
   - Ephemeral `0700` `/tmp/basalt-shadow-*` CoW workspace (`tir_shadow.py`) that never copies secrets and never touches real disk.

## 3. KV-Native Control Inside the Decode Loop

Running TIR inside `serve/service.py` unlocks capabilities an external harness or Docker container cannot replicate:

- **Live KV Rollback:** If every TIR call in a speculative pass fails (`ERROR:`, excluding `sandbox_test` so tracebacks stay visible) and burned `>= 32` tokens, Basalt rewinds `prompt` to before the failed segment and injects a 1-line `[KV-ROLLBACK]` tombstone — erasing dead ends from GPU memory.
- **In-KV Context Folding:** On deep multi-hop turns (`>= 4` TIR hops where older hops exceed `1,200` tokens), Basalt compresses older hops (`0 .. -3`) into a dense `[KV-FOLDED]` digest while preserving the 2 most recent hops verbatim.
- **GPU-Native `fork_think`:** Spawns 2–6 independent read-only sub-lanes concurrently across spare GPU batch slots (always reserving `FORK_RESERVE_SLOTS = 2` slots for incoming/guest traffic, max recursion depth `1`).

## 4. Transparent Harness Interception

When Hermes passes `X-Basalt-TIR: intercept`, Basalt leaves Hermes's system prompt and tool list untouched. Whenever Inkling invokes a strictly read-only Hermes tool (`read_file`, `search_files`, `skill_view`, `skills_list`, `session_search`, `hindsight_recall`, read-only `memory`, safe read-only `terminal`, or read-only `execute_code`), Basalt executes it in-loop and continues decoding on the same KV slot. Any mutating tool (`patch`, `write_file`, mutating `terminal`/`execute_code`, `browser_exec`, etc.) passes straight through to Hermes unchanged.
