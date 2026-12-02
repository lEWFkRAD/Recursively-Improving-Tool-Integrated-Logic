<p align="center">
  <img src="assets/hero.jpg" alt="Basalt TIR + RSI — Shrinking the Agent Harness Into the GPU Decode Loop" width="100%" />
</p>

<h1 align="center">Recursively Improving Tool-Integrated Logic</h1>

<p align="center">
  <strong>Basalt TIR Kernel v4 + Modesty Rust Outer Membrane + Surgical Specialist MoE RSI — moving working tools, mid-thought memory recall, KV cache cleanup, and learned reflexes directly into a local GPU inference loop while keeping side effects, secrets, and multi-surface UI in a thin, hardened Rust shell.</strong>
</p>

<p align="center">
  <img alt="Modesty Rust Tests" src="https://img.shields.io/badge/modesty_rust_tests-116%2B_passing-3fb950?style=flat-square" />
  <img alt="TIR Kernel Tests" src="https://img.shields.io/badge/tir_kernel_tests-54%2F54_passing-3fb950?style=flat-square" />
  <img alt="Live GPU E2E" src="https://img.shields.io/badge/live_GPU_E2E-6%2F6_passing-58a6ff?style=flat-square" />
  <img alt="Hardware" src="https://img.shields.io/badge/hardware-1x_RTX_PRO_6000_96GB-bc8cff?style=flat-square" />
  <img alt="Security" src="https://img.shields.io/badge/security-hardened_%26_zero--PII-d29922?style=flat-square" />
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

**This repository explores the opposite direction:** pull the *cognitive inner loop* into the inference engine and specialist weights, and let the outer harness collapse down to what it actually should be — **Modesty**, a ~5.3 MiB, auditable Rust membrane for real-world side effects, encrypted secrets, sovereign scopes, and multi-device UI.

---

## The Three-Memory Architecture + Modesty Outer Membrane

Human problem-solving — and fast, reliable local agents — rely on **three distinct memory systems** paired with a strict **outer safety membrane**. Instead of cramming everything into a prompt or retraining weights on daily facts, this stack separates all four layers natively on a single GPU:

| Layer | Implementation | Speed | Update Cadence | What Lives Here |
|---|---|---:|---|---|
| **1. Working Hands & Eyes** | **Basalt TIR Kernel v4** (`kernel/serve/tir_*.py`, `calc.py`, `kernel/spec/corpus_ngram.*`) | `0.3–35 ms` | Real-time (inside decode pass) | Python AST outlines, `rg`, read-only `execute_code` (JSON/CSV/SQLite), GPU `fork_think`, ephemeral CoW `sandbox_patch`+`sandbox_test`, corpus n-gram drafting, Live KV Rollback & In-KV Folding |
| **2. Episodic Memory (Facts)** | **Hindsight (`:9177`)** + FTS5 sessions via `kb_recall` | `~180 ms` | Instant (every session) | Host ports, machine quirks, past decisions, skills, local memories — updated immediately without touching neural weights |
| **3. Procedural Memory (Habits)** | **Surgical Specialist MoE RSI** (`rsi/run_rsi_v7_tir_kernel.py`, `run_rsi_v8_tir_kernel.py`, `sleep_consolidate.py`) | ~15 min GPU | Nightly / Weekly (gated by Blind eval) | Thinking instincts compiled into **20 specialist MoE experts (`<0.8%` of weights)** while freezing all routers, attention, L0–L5 prelude, Tax/GAAP experts, drafter, and Q8 coda |
| **4. Thin Outer Membrane** | **Modesty** (`crates/` — 8 Rust crates, `:8790` + `desktop/` + iPhone PWA + native iOS + TUI) | `11 ms` cold / `0.29 ms` API | Real-time (policy-gated) | XChaCha20-Poly1305 vault + memory zeroization, SHA-256 chained append-only audit log, Sovereign Workspace Scopes (`no_rsi_export`), SSRF guard, MCP plugins, Melange/Sentinels/Morning Desk, Desktop & Mobile UI |

```mermaid
flowchart LR
    U["Modesty Surfaces (GlassOS/Fireside/Synthwave Desktop · iPhone PWA · Native iOS · Ratatui TUI · Telegram/Discord/SMS)"] -->|1 HTTP Turn + Loopback Token| M["Modesty Rust Outer Membrane (:8790 · 8 Crates · Vault · Audit · Scopes)"]
    M <-->|X-Basalt-TIR: kernel_merge| B["Basalt Decode Loop (GPU KV Cache)"]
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
    B -->|Policy-Gated Mutations Only| M
    B -.->|Zero-PII Frontier Traces| RSI["Surgical 20-Expert MoE GSPO (<0.8% Weights)"]
    RSI -.->|Strict Blind Gate -> 20s .basalt Patch| B
```

---

## What Exists Today (All Live & Verified)

### 1. In-Loop TIR Kernel v4 + Corpus N-Gram Drafting (`kernel/`)
- **Transparent Harness Interception & Kernel Merge (`X-Basalt-TIR: kernel_merge` / `intercept`):** Absorbs read-only calls (`fs_inspect`, `kb_recall`, `sys_probe`, `python_calc`, read-only `terminal`/`execute_code`) mid-thought on the same KV slot while routing mutating effects cleanly to Modesty.
- **Read-Only `execute_code` Data Sandbox:** Persistent per-request Python REPL (`0.6 ms` warm follow-ups) with safe read-only `open()`, `pathlib.Path`, `ws_json()`, `ws_csv()`, and strictly read-only `ws_sqlite()` (`?mode=ro` + `PRAGMA query_only = ON`), enforced by `TirPolicy` + `RLIMIT_FSIZE=0`.
- **Mid-Thought Hindsight (`:9177`) + FTS5 Session Search:** Queries Hindsight (`~180 ms`) mid-thought while working state is hot in KV cache.
- **Ephemeral Shadow CoW Testbed (`sandbox_patch` + `sandbox_test` + `sandbox_diff`):** Copies a project into an isolated `0700` `/tmp/basalt-shadow-*` workspace (never copying secrets/PII, never mutating real disk), iterates on patches against `unittest`/`pytest`/`py_compile`/`beancount`, and emits a `VERIFIED PASS` badge + collapsed single-commit diff.
- **GPU-Native `fork_think`, Live KV Rollback & In-KV Context Folding:** Fans 2–6 independent read-only sub-lanes across spare GPU batch slots (`FORK_RESERVE_SLOTS = 2`), rewinds failed speculative branches out of GPU KV memory, and folds older hops on deep turns.
- **Basalt v0.6.0 Complete 9-File Patch (`kernel/patches/basalt_v0.6.0_tir_v4_ngram.patch`):** Integrates TIR Kernel v4 + C++ corpus n-gram speculative drafting (`kernel/spec/corpus_ngram.{hpp,cpp}`).

### 2. Modesty Rust Outer Membrane & Multi-Surface UI (`crates/`, `desktop/`, `MODESTY.md`)
- **8 Rust Crates, 116+ Offline Tests (`cargo test --offline`):** `modesty-secrets`, `modesty-effects`, `modesty-rsi`, `modesty-plugins`, `modesty-core`, `modesty-gateways`, `modesty-tui`, `modesty-cli` compiling into a single ~5.3 MiB release binary (`11.1 ms` cold start on `:8790`).
- **Desktop Cockpit (`desktop/`):** Zero-build Electron app with **8 themes** — **GlassOS** (dark liquid glass), **GlassOS Frost** (light crystal glass), **Fireside** (warm espresso), **Obsidian**, **Matcha**, **Twilight**, **Daylight**, and **Synthwave** (neon minimal studio) — plus modular Sovereign Workspace panels (`scope-frame`, `melange-ribbon`, `morning-desk`, `ghost-race`, `harness-ergonomics`, `omnibox`).
- **iPhone PWA & Native iOS Companion:** Embedded mobile PWA served directly from `:8790` (`/manifest.json`, `/sw.js`, cookie auth, voice STT/TTS) alongside the native SwiftUI iOS companion (`modesty-ios`) with APNs turn notifications (`/api/push/register`).
- **Sovereign Workspace Scopes & Zero Silent Mutation:** `code`, `accounting`, `fleet`, and `personal` scopes enforce root confinement and `no_rsi_export = true` zero-PII isolation; Background Sentinels (`scripts/modesty_sentinel.py`) and Co-Evolution Router (`scripts/coevolution_router.py`) operate strictly read-only and never mutate host files or restart services without explicit user approval.

### 3. Hardened End-to-End Security Boundary
1. **Reverse Proxy & Loopback Gate (`security/door8010.py` + `kernel/serve/tir_kernel.py`):** Strips `X-Basalt-*` control headers from non-loopback peers and requires strict loopback + constant-time HMAC match on `X-Basalt-Kernel-Token`.
2. **Out-of-Process Policy Worker (`kernel/serve/tir_worker.py` + `tir_policy.py`):** Runs over a `0600` Unix socket enforcing symlink-safe path jails, secret/PII denylists, regex secret redaction, and `shell=False` read-only command allowlists.
3. **Hardened Modesty Outer Membrane (`crates/`):**
   - `XChaCha20-Poly1305` encrypted vault with volatile memory zeroization on drop/overwrite and zero-regex single-pass `SecretRedactor`.
   - Constant-time gateway token auth (`constant_time_eq`), `HttpOnly; Secure; SameSite=Lax` session cookies (`/api/auth/login`), fail-closed RFC 2104 HMAC-SHA1 Twilio webhook verification (`503` unconfigured / `403` invalid), and SSRF private-IP blocking (`is_blocked_ip`).
   - Trigger-locked, **SHA-256 hash-chained** append-only SQLite audit log (`POST /api/audit/verify`) and canonicalized symlink-safe atomic diff applier.

### 4. Surgical Specialist MoE RSI & Sleep Consolidation (`rsi/`)
- **Single-GPU MoE Surgery:** On-policy GSPO over **20 targeted specialist MoE experts (`<0.8%` of weights)** across layers 8–23 while keeping 100% of routers, attention, L0–L5 prelude, Tax/GAAP experts, drafter, and Q8_0 coda frozen.
- **Overnight Sleep Consolidation (`rsi/sleep_consolidate.py`):** Harvests only scrubbed, non-PII trajectories (strictly excluding `no_rsi_export = true` scopes and sensitive paths), stages candidates against strict Gate + Blind evals, and reports morning briefs without silent promotion.

---

## Measured Results (Real Hardware, Zero Mocks)

### Unit & Live End-to-End Verification
- **Modesty Rust workspace suite:** **116+ passing** across all 8 crates (`cargo test --offline`).
- **TIR Kernel unit suite:** **54 / 54 passing** (`16/16` `test_tir_kernel`, `11/11` `test_python_calc`, `27/27` `test_security`).
- **6 / 6 live GPU tests passing** on production `:8010` (`RSI-v7-TIR-s5` + TIR Kernel v4):

| Live Test | Result | Wall Time | Measured Engine Telemetry |
|---|---:|---:|---|
| **1. RO `execute_code` sandbox** (`open`+`json`+`type`) | PASS | `0.77s` | `34.8ms` cold / `0.6ms` warm REPL, `0` leaked outer calls |
| **2. Mutating `execute_code` safety** (`open(..., 'w')`) | PASS | `0.76s` | Refused in RO sandbox → passed cleanly to outer harness (`0` disk writes) |
| **3. Live Hindsight `:9177` recall** | PASS | `0.83s` | `185.8ms` live recall mid-thought, `0` leaked outer calls |
| **4. Shadow-verified diff + Live KV Fold** | PASS | `4.45s` | 7 in-loop hops → **`KV fold #1: 1,327 → 351 tok (-976 tok)`** → `VERIFIED PASS` diff, real disk untouched |
| **5. 5-file multi-hop read + math** | PASS | `2.92s` | 5 `fs_inspect` hops (`0.2–1.0ms` each), exact sum `18,845` |
| **6. Security (`.env` denylist + remote lock)** | PASS | — | `.env` hit `POLICY_DENIED` (`33.4ms`, KV-rolled back `263 tok`); spoofed remote got `0` Tier 1 tools |

### Surgical Specialist RSI-v7 Scorecard (`rsi/results/rsi_v7_tir_kernel_summary.json`)
| Model | Split | Pass | Mean Reward | Avg Hops | Avg Latency | Rep Loops | Status |
|---|---|---:|---:|---:|---:|---:|---|
| Baseline (`RSI-v5-Soup45`) | Blind (5) / Gate (5) | 5/5 & 5/5 | `+1.192` / `+1.266` | `2.80` / `2.20` | `4.69s` / `5.61s` | 0 | Previous prod (rollback kept) |
| RSI-v7 `scale=1.0` | Blind (5) / Gate (5) | 5/5 & 5/5 | `+1.192` / `+1.142` | `2.80` / `2.80` | `4.01s` / `4.68s` | 0 | Rejected |
| **RSI-v7 `scale=0.5` (`s5`)** | **Blind (5) / Gate (5)** | **5/5 & 5/5** | **`+1.204`** / `+1.254` | **`2.60`** / `2.40` | **`4.60s` / `4.78s (-14.8%)`** | **0** | **Promoted Live** |

---

## Repository Map

| Path | Purpose |
|---|---|
| `crates/` | 8-crate Modesty Rust outer membrane (116+ offline tests, ~5.3 MiB release binary) |
| `desktop/` | Zero-build Electron desktop cockpit (GlassOS, GlassOS Frost, Fireside, Obsidian, Matcha, Twilight, Daylight, Synthwave) |
| `MODESTY.md` & `SELF_MAP.md` | Modesty architecture overview, port `:8790` quickstart, and safe self-modification map |
| `scripts/` | Public MCP bridges & sovereign ops scripts (`browser_mcp.py`, `lsp_mcp.py`, `melange_mcp.py`, `web_extract.py`, `web_search_mcp.py`, `kindle_pages_mcp.py`, `modesty_sentinel.py`, `coevolution_router.py`, `self_rebuild.sh`) |
| `kernel/serve/` | Drop-in Basalt TIR Kernel v4 modules (`tir_policy.py`, `tir_shadow.py`, `tir_worker.py`, `tir_kernel.py`, `tir_senses.py`, `calc.py`) + unit/integration tests |
| `kernel/spec/` | C++ corpus n-gram speculative drafter (`corpus_ngram.hpp`, `corpus_ngram.cpp`) |
| `kernel/patches/` | Unified diffs: Basalt v0.6.0 complete 9-file TIR v4 + corpus n-gram patch (`basalt_v0.6.0_tir_v4_ngram.patch`), pre-TIR → v4, and v3 → v4 |
| `kernel/scripts/install_into_basalt.sh` | Automated installer with timestamped backup + unit test verification |
| `security/door8010.py` | Hardened local/LAN reverse proxy enforcing non-loopback header stripping |
| `rsi/` | Synthetic zero-PII TIR benchmark, Surgical MoE GSPO trainers (`run_rsi_v7/v8_tir_kernel.py`), and `sleep_consolidate.py` |
| `monitor/` | Production telemetry monitor (`tir_monitor.py`) and 6-part live GPU verification suite (`test_tir_v4_live.py`) |
| `docs/ARCHITECTURE.md` | Deep technical architecture & end-to-end security boundary specification |

---

## Quickstart

```bash
# 1. Generate a 256-bit local-only Basalt kernel token
python3 -c "import secrets; print(secrets.token_hex(32))" > .tir_kernel_token
chmod 0600 .tir_kernel_token

# 2. Patch Basalt with automatic backup + unit test verification
./kernel/scripts/install_into_basalt.sh /path/to/basalt /path/to/venv/bin/python3

# 3. Build & test the Modesty Rust outer membrane (116+ offline tests)
cargo test --offline
cargo build --release
./target/release/modesty serve --bind 127.0.0.1:8790

# 4. Launch the Desktop GUI (optional)
cd desktop && npm install && npm start

# 5. Verify live GPU TIR loop & monitor
python3 monitor/test_tir_v4_live.py
python3 monitor/tir_monitor.py --days 1 --save
```

---

## Privacy & Safety Guarantee
- **Zero secrets, tokens, keys, `.env` files, personal paths, private hosts, model weights, or client PII** are stored in this repository.
- Automated regex secret and PII scanning verifies zero leaks across every tracked file before release.
