<p align="center">
  <img src="assets/hero.jpg" alt="Basalt TIR + RSI — Shrinking the Agent Harness Into the GPU Decode Loop" width="100%" />
</p>

<h1 align="center">Recursively Improving Tool-Integrated Logic</h1>

<p align="center">
  <strong>Basalt TIR Kernel v4 + Surgical Specialist MoE RSI — moving working tools, mid-thought memory recall, KV cache cleanup, and learned reflexes directly into a local GPU inference loop so the external agent harness can shrink to a thin, auditable shell.</strong>
</p>

<p align="center">
  <img alt="Unit Tests" src="https://img.shields.io/badge/unit_tests-54%2F54_passing-3fb950?style=flat-square" />
  <img alt="Live GPU E2E" src="https://img.shields.io/badge/live_GPU_E2E-6%2F6_passing-58a6ff?style=flat-square" />
  <img alt="Hardware" src="https://img.shields.io/badge/hardware-1x_RTX_PRO_6000_96GB-bc8cff?style=flat-square" />
  <img alt="Security" src="https://img.shields.io/badge/remote_tier1_isolation-triple--locked-d29922?style=flat-square" />
</p>

---

## Why This Exists

Modern local AI agents spend most of their time **fighting their own harness**.

When we audited **112 days of real daily agent usage** on our own workstation (**21,578 sessions, 12,703 tool-using turns, 192,414 tool calls**), the bottleneck wasn't raw GPU tok/s — it was the external HTTP harness loop:

- **15.24 tool calls per user turn on average** (`p90 = 41`, `p99 = 153`, `max = 449`).
- **119,067 `terminal → terminal` loops**, with a **23.2% error/retry rate** (`33,532` failed commands permanently glued into chat history).
- **10,065 `execute_code → execute_code` loops** (`14.8%` error rate).
- **~9,500 edit-test cycles** (`write_file`/`patch` ↔ `terminal`) mutating real files on disk by trial and error.
- **Massive permanent context bloat:** `read_file` averaged **7,059 chars/call** and `skill_view` averaged **10,761 chars/call**, triggering **200+ daily context compactions**.

The standard industry answer is to bolt on *more* harness: bigger system prompts, external RAG pre-fetchers, retry wrappers, Docker sandboxes, sub-agent routers, and separate summarizer LLMs. That makes agents **heavier, slower, and more brittle**.

**This repository explores the opposite direction:** pull the *cognitive inner loop* into the inference engine and specialist weights, and let the outer harness collapse down to what it actually should be — a thin, safe membrane for real-world side effects, secrets, and user UI.

---

## The Three-Memory Architecture

Human problem-solving — and fast, reliable local agents — rely on **three distinct memory systems**. Instead of cramming everything into a prompt or retraining weights on daily facts, this stack separates all three natively on a single GPU:

| Memory Layer | Implementation | Speed | Update Cadence | What Lives Here |
|---|---|---:|---|---|
| **1. Working Hands & Eyes** | **Basalt TIR Kernel v4** (`serve/tir_*.py`, `calc.py`, `service.py`) | `0.3–35 ms` | Real-time (inside decode pass) | Python AST outlines, `rg`, read-only `execute_code` (JSON/CSV/SQLite), GPU `fork_think`, ephemeral CoW `sandbox_patch`+`sandbox_test`, Live KV Rollback & In-KV Folding |
| **2. Episodic Memory (Facts)** | **Hindsight (`:9177`)** + FTS5 sessions via `kb_recall` | `~180 ms` | Instant (every session) | Host ports, machine quirks, past decisions, skills, local memories — updated immediately without touching neural weights |
| **3. Procedural Memory (Habits)** | **Surgical Specialist MoE RSI** (`rsi/run_rsi_v7_tir_kernel.py`) | ~15 min GPU | Weekly (gated by Blind eval) | Thinking instincts compiled into **20 specialist MoE experts (`<0.8%` of weights)** while freezing all routers, attention, L0–L5 prelude, Tax/GAAP experts, drafter, and Q8 coda |

```mermaid
flowchart LR
    U["User / Hermes (Thin Outer Shell)"] -->|1 HTTP Turn + Loopback Token| B["Basalt Decode Loop (GPU KV Cache)"]
    subgraph TIR["TIR Kernel v4 (Inside Decode Loop)"]
        B --> T0["Tier 0: python_calc / tax_lookup / ctx_grep"]
        B --> T1["Tier 1 Worker (0600 Unix Socket)"]
        B --> FT["GPU fork_think (Spare Batch Slots)"]
        B --> KV["Live KV Rollback & In-KV Folding"]
    end
    T1 --> FS["fs_inspect (AST outline, rg, read_lines)"]
    T1 --> EC["RO execute_code (open, Path, JSON, CSV, RO SQLite)"]
    T1 --> HS["kb_recall (Skills, Memories, FTS5 Sessions, Hindsight :9177)"]
    T1 --> SH["Shadow CoW Sandbox (sandbox_patch + sandbox_test + verified diff)"]
    B -->|Mutating / Real-World Actions Only| U
    B -.->|Weekly Zero-PII Frontier Traces| RSI["Surgical 20-Expert MoE GSPO (<0.8% Weights)"]
    RSI -.->|Strict Blind Gate -> 20s .basalt Patch| B
```

---

## What Exists Today (All Live & Verified)

### 1. In-Loop TIR Kernel v4 (Inside Basalt's Decode Loop)
- **Transparent Harness Interception (`X-Basalt-TIR: intercept`):** Works with **zero code changes to Hermes**. Local Hermes sends loopback headers; Basalt silently absorbs read-only calls (`read_file`, `search_files`, `skills_list`/`skill_view`, `session_search`, `hindsight_recall`, read-only `memory`, safe zero-shell read-only `terminal`, and read-only `execute_code`) mid-thought on the same KV slot. Mutating tools (`patch`, `write_file`, mutating shell/code, browser, Telegram) pass straight through to Hermes.
- **Read-Only `execute_code` Data Sandbox:** Persistent per-request Python REPL (`0.6 ms` warm follow-ups) with safe read-only `open()`, `pathlib.Path`, 1-arg `type()`, `ws_json()`, `ws_csv()`, and strictly read-only `ws_sqlite()` (`?mode=ro` + `PRAGMA query_only = ON`), enforced by `TirPolicy` + `RLIMIT_FSIZE=0`. Any write/subprocess/network script automatically passes through to Hermes.
- **Mid-Thought Hindsight (`:9177`) + FTS5 Session Search:** Instead of guessing RAG queries before thinking starts, the model inspects real code/logs first, realizes *mid-sentence* it needs historical context, queries Hindsight (`~180 ms`) while its working state is hot in KV cache, and keeps decoding without breaking stride.
- **AST Outlines (`fs_inspect op='outline'`):** Returns class/function/line-range maps in `~0.8 ms` instead of dumping 7,000-char files into chat history.
- **Ephemeral Shadow CoW Testbed (`sandbox_patch` + `sandbox_test` + `sandbox_diff`):** Copies a project into an isolated `0700` `/tmp/basalt-shadow-*` workspace (never copying secrets/PII, never mutating real disk), iterates on patches against `unittest`/`pytest`/`py_compile`/`beancount`, and emits a `VERIFIED PASS` badge + collapsed **single-commit patch block** ready for one clean Hermes `patch` call.
- **GPU-Native `fork_think`:** Fans 2–6 independent read-only sub-checks across spare GPU batch slots in parallel (always reserving `FORK_RESERVE_SLOTS = 2` slots for incoming/guest traffic, max recursion depth 1).
- **Live KV Rollback & In-KV Context Folding:**
  - *KV Rollback:* Rewinds failed speculative branches (`>=32` tokens) directly out of GPU KV memory and drops in a 1-line tombstone.
  - *In-KV Folding:* On deep multi-hop turns (`>=4` hops, `>=1,200` older tokens), folds older hops into a compact digest while preserving the 2 most recent hops verbatim.

### 2. Triple-Locked Security Boundary (Shared Local + Cloud Serving)
Because the same GPU serves local Hermes (`:8010` loopback) and external cloud guests (`:8443` / LAN), Tier 1 host tools are locked at **three independent layers**:
1. **`security/door8010.py`:** Strips `X-Basalt-*` control headers from non-loopback peers and stamps `X-Forwarded-For`.
2. **`kernel/serve/tir_kernel.py`:** Requires `--tir-kernel-token-file`, `remote_reason() == ""` (strict loopback, zero forwarding headers), AND constant-time HMAC match on `X-Basalt-Kernel-Token`. Unauthorized callers never see Tier 1 specs, and prompt-injected Tier 1 calls are hard-refused.
3. **`kernel/serve/tir_worker.py` + `tir_policy.py`:** Out-of-process `0600` Unix-socket worker enforcing a symlink-safe path jail, secret/PII denylist (`.env*`, `.ssh`, `auth.json`, `config.yaml*`, keys, client dirs), regex secret redaction, and `shell=False` command allowlists.

### 3. Surgical Specialist MoE RSI (`rsi/`)
- **Why MoE Surgery Works on One GPU:** Rather than full-weight fine-tuning (slow, cluster-bound, prone to catastrophic forgetting), `run_rsi_v7_tir_kernel.py` runs on-policy GSPO over **20 targeted specialist MoE experts (`<0.8%` of weights)** across layers 8–23 while keeping **100% of routers, attention, L0–L5 prelude, Tax/GAAP experts, DSparkV2 drafter, and Q8_0 coda frozen**.
- **20-Second `.basalt` Patching & Strict Blind Gating:** Deltas (`~608 MB`) patch onto the NVFP4 `.basalt` pack in ~20 seconds and are evaluated on isolated Gate + Blind splits (`0` rep loops required).

---

## How This Differs from Docker, Stock Harnesses, and Offline RL

| Capability | Stock Harness + Docker | Offline RL (`verl` / `rLLM`) | **Basalt TIR v4 + Surgical RSI** |
|---|---|---|---|
| **Tool latency** | `50–500 ms` + full HTTP turn | Offline training only | **`0.3–35 ms` inside GPU decode pass** |
| **Live KV Rollback / In-KV Folding** | Impossible (outside engine) | No | **Native inside `service.py`** |
| **Mid-thought associative Hindsight** | Requires breaking turn / RAG guess | No | **Live `:9177` inside hot KV state** |
| **Parallel GPU slot branching (`fork_think`)** | Separate API requests | Rollout-only | **Native spare-slot fan-out** |
| **Single-GPU personal weight RSI** | Prompt/memory hacks only | Usually multi-GPU FSDP | **20-expert MoE GSPO (`<0.8%` weights) in ~15m** |
| **Heavy untrusted installs (`apt`/`npm`)** | **Docker still wins here** | N/A | Delegates safely to outer Hermes/sandbox |

---

## Measured Results (Real Hardware, Zero Mocks)

### Unit & Live End-to-End Verification
- **Unit suite:** **54 / 54 passing** (`16/16` `test_tir_kernel`, `11/11` `test_python_calc`, `27/27` `test_security`).
- **6 / 6 live GPU tests passing** on production `:8010` (`RSI-v7-TIR-s5` + TIR Kernel v4):

| Live Test | Result | Wall Time | Measured Engine Telemetry |
|---|---:|---:|---|
| **1. RO `execute_code` sandbox** (`open`+`json`+`type`) | PASS | `0.77s` | `34.8ms` cold / `0.6ms` warm REPL, `0` leaked Hermes calls |
| **2. Mutating `execute_code` safety** (`open(..., 'w')`) | PASS | `0.76s` | Refused in RO sandbox → passed cleanly to Hermes (`0` disk writes) |
| **3. Live Hindsight `:9177` recall** | PASS | `0.83s` | `185.8ms` live recall mid-thought, `0` leaked Hermes calls |
| **4. Shadow-verified diff + Live KV Fold** | PASS | `4.45s` | 7 in-loop hops → **`KV fold #1: 1,327 → 351 tok (-976 tok)`** → `VERIFIED PASS` diff, real disk untouched |
| **5. 5-file multi-hop read + math** | PASS | `2.92s` | 5 `fs_inspect` hops (`0.2–1.0ms` each), exact sum `18,845` |
| **6. Security (`.env` denylist + remote lock)** | PASS | — | `.env` hit `POLICY_DENIED` (`33.4ms`, KV-rolled back `263 tok`); spoofed remote got `0` Tier 1 tools |

### Surgical Specialist RSI-v7 Scorecard (`rsi/results/rsi_v7_tir_kernel_summary.json`)
| Model | Split | Pass | Mean Reward | Avg Hops | Avg Latency | Rep Loops | Status |
|---|---|---:|---:|---:|---:|---:|---|
| Baseline (`RSI-v5-Soup45`) | Blind (5) / Gate (5) | 5/5 & 5/5 | `+1.192` / `+1.266` | `2.80` / `2.20` | `4.69s` / `5.61s` | 0 | Previous prod (rollback kept) |
| RSI-v7 `scale=1.0` | Blind (5) / Gate (5) | 5/5 & 5/5 | `+1.192` / `+1.142` | `2.80` / `2.80` | `4.01s` / `4.68s` | 0 | Rejected |
| **RSI-v7 `scale=0.5` (`s5`)** | **Blind (5) / Gate (5)** | **5/5 & 5/5** | **`+1.204`** / `+1.254` | **`2.60`** / `2.40` | **`4.60s` / `4.78s (-14.8%)`** | **0** | **Promoted Live** |

### Early Production Telemetry (`monitor/tir_monitor.py`)
- **Day 0 live snapshot:** `348.3 tok/s` median decode across `1,110` requests (`0` errors), `0.3 ms` median TIR latency, `33` automatic KV rollbacks reclaiming `19,152` tokens, `0` unauthorized refusals, and Hermes average bursts down to **`4.33 tools/turn`** (`p90 = 10`) vs. pre-TIR 30-day baseline **`9.9 tools/turn`** (`p90 = 21`).

---

## Repository Map

| Path | Purpose |
|---|---|
| `assets/hero.jpg` | Widescreen GitHub hero banner |
| `kernel/serve/` | Drop-in Basalt TIR Kernel v4 modules (`tir_policy.py`, `tir_shadow.py`, `tir_worker.py`, `tir_kernel.py`, `calc.py`) + 16 unit/integration tests |
| `kernel/patches/` | Unified diffs: upstream pre-TIR Basalt v0.5.6 → v4 (`basalt_pre_tir_to_v4.patch`) and v3 → v4 (`basalt_v3_to_v4.patch`) |
| `kernel/scripts/install_into_basalt.sh` | Automated installer with timestamped backup + unit test verification |
| `security/door8010.py` | Hardened local/LAN reverse proxy enforcing non-loopback header stripping |
| `security/hermes-config.example.yaml` | Sanitized Hermes `extra_headers` snippet (zero real keys/tokens) |
| `rsi/tir_kernel_bench.py` | 24-task synthetic zero-PII TIR benchmark (train/gate/blind + 3 shadow bug-fix repos) |
| `rsi/run_rsi_v7_tir_kernel.py` | Surgical 20-expert Specialist GSPO trainer + isolated Gate/Blind evaluator |
| `rsi/results/rsi_v7_tir_kernel_summary.json` | Measured RSI-v7 scorecard JSON |
| `monitor/tir_monitor.py` | 2-week production telemetry monitor (TIR latency, KV rollbacks/folds, Hermes bursts) |
| `monitor/test_tir_v4_live.py` | 6-part live GPU verification suite against `:8010` |
| `docs/ARCHITECTURE.md` | Deep technical architecture & security boundary specification |
| `docs/Basalt-TIR-v3-RSI-v7-Final-Report-2026-11-29.html` | Self-contained plain-English HTML closeout report |

---


## Quickstart

```bash
# 1. Generate a 256-bit local-only kernel token
python3 -c "import secrets; print(secrets.token_hex(32))" > .tir_kernel_token
chmod 0600 .tir_kernel_token

# 2. Patch Basalt v0.5.6 with automatic backup + unit test verification
./kernel/scripts/install_into_basalt.sh /path/to/basalt-0.5.6-32slot /path/to/venv/bin/python3

# 3. Launch Basalt with TIR Kernel v4 + Hindsight flags
#   --tir-kernel-token-file /path/to/.tir_kernel_token
#   --tir-local-mode both --tir-max-calls 16
#   --tir-sidecar-url http://127.0.0.1:8120
#   --tir-hindsight-url http://127.0.0.1:9177 --tir-hindsight-bank hermes

# 4. Wire Hermes (merge extra_headers from security/hermes-config.example.yaml into ~/.hermes/config.yaml)

# 5. Verify live & monitor over 2 weeks
python3 monitor/test_tir_v4_live.py
python3 monitor/tir_monitor.py --days 1 --save
python3 monitor/tir_monitor.py --days 7 --save --telegram
```

---

## Privacy & Safety Guarantee
- **Zero secrets, tokens, keys, `.env` files, model weights, or client PII** are stored in this repository.
- Automated secret scanning checks every committed file before release.

