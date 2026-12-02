# Architecture: Three-Memory Local Agent Stack + Hardened Modesty Outer Membrane

Traditional LLM agents keep almost all intelligence, memory, tool routing, retry handling, and compaction in an **external harness** communicating with a stateless model over slow HTTP turns.

**`basalt-tir-rsi`** inverts that split on a single workstation GPU (NVIDIA RTX PRO 6000 Blackwell 96 GB running Basalt v0.6.0 + `Inkling-2-Mini`) paired with **Modesty**, a ~5.3 MiB Rust outer membrane serving Desktop (GlassOS / Fireside / Synthwave), iPhone PWA, Native iOS Companion, Ratatui TUI, and messaging gateways on `127.0.0.1:8790`:

## 1. The Four-Layer Architecture

| Layer | Implementation | Latency | Update Cadence | What Lives Here |
|---|---|---|---|---|
| **Working / Sensory-Motor** | **Basalt TIR Kernel v4** (`kernel/serve/tir_*.py`, `calc.py`, `kernel/spec/corpus_ngram.*`) | `0.3–35 ms` | Real-time (inside decode pass) | File outlines (`ast`), `rg`, read-only Python/JSON/CSV/SQLite (`execute_code`), GPU `fork_think`, CoW `sandbox_patch`+`sandbox_test`, corpus n-gram drafting, Live KV Rollback & In-KV Folding |
| **Episodic (Facts)** | **Hindsight** (`:9177`) + FTS5 sessions via `kb_recall` | `~180 ms` | Instant (every session) | Host ports, machine quirks, past decisions, skills, memories — never stale, zero weight training required |
| **Procedural (Habits)** | **Surgical Specialist MoE RSI** (`rsi/run_rsi_v7_tir_kernel.py`, `run_rsi_v8_tir_kernel.py`, `sleep_consolidate.py`) | ~15 min GPU | Nightly / Weekly (gated by Blind eval) | Thinking instincts compiled into **20 specialist MoE experts (`<0.8%` of weights)** while freezing all routers, attention, L0–L5 prelude, Tax/GAAP experts, drafter, and Q8 coda |
| **Thin Outer Membrane** | **Modesty** (`crates/` — 8 Rust crates, 116+ offline tests + `desktop/`) | `11 ms` cold / `0.29 ms` API | Policy-gated per turn | Encrypted `XChaCha20-Poly1305` vault + zeroization, SHA-256 hash-chained audit log, Sovereign Workspace Scopes (`no_rsi_export`), SSRF guard, hardened gateway auth, MCP plugins, Desktop/PWA/iOS/TUI surfaces |

## 2. Hardened End-to-End Security Boundary

### A. Inference & TIR Kernel Boundary (Local Owner vs. External Guests)
Because the same Basalt GPU instance can serve local loopback clients (`:8010`) and external peers (`:8443` / LAN), Tier 1 host tools are **triple-locked**:

1. **Reverse Proxy Layer (`security/door8010.py`):** Strips `X-Basalt-*` control headers from non-loopback peers and stamps `X-Forwarded-For` provenance.
2. **Transport + Token Auth Gate (`kernel/serve/tir_kernel.py`):** Tier 1 requires `--tir-kernel-token-file`, `remote_reason() == ""` (strict loopback with zero proxy/forwarding headers), AND constant-time HMAC match on `X-Basalt-Kernel-Token`. Unauthorized callers never see Tier 1 specs in rendered prompts, and any prompt-injected Tier 1 call is hard-refused before dispatch.
3. **Out-of-Process Policy Worker (`kernel/serve/tir_worker.py` + `tir_policy.py`):** Runs in a separate process over a `0600` Unix domain socket enforcing:
   - Symlink-safe read-only path jail (`realpath`)
   - Hard secret & PII denylist (`.env*`, `.ssh`, `auth.json`, `config.yaml*`, keys, client folders)
   - Regex secret redaction on all outputs
   - Zero-shell read-only `terminal` classifier (`shell=False`)
   - Read-only `execute_code` AST + `RLIMIT_FSIZE=0` + `ws_sqlite` (`?mode=ro` + `PRAGMA query_only = ON`)
   - Ephemeral `0700` `/tmp/basalt-shadow-*` CoW workspace (`tir_shadow.py`) that never copies secrets and never touches real disk.

### B. Modesty Outer Membrane Hardening (`crates/`)
1. **Encrypted Vault & Zeroization (`modesty-secrets`):** `XChaCha20-Poly1305` encryption (`~/.modesty/vault.enc`) with `Argon2id` or `0600` keyfile unlock, volatile byte/string zeroization on drop/overwrite/save, strict per-plugin `secret_scopes`, and a single-pass zero-regex `SecretRedactor`.
2. **Policy, SSRF Guard & Tamper-Evident Audit (`modesty-effects`):**
   - Hard-deny command patterns checked before any `--auto-approve` override.
   - SSRF private-IP blocklist (`is_blocked_ip`) blocking loopback, RFC1918, CGNAT, cloud metadata (`169.254.169.254`), and IPv6 ULA/mapped private targets.
   - Canonicalized symlink-escape-safe atomic unified-diff applier with automatic backup snapshots and rollback.
   - SQLite trigger-locked append-only `audit.db` with per-row **SHA-256 hash chaining** verified via `POST /api/audit/verify`.
3. **Gateway Auth & Fail-Closed Webhooks (`modesty-gateways` on `:8790`):**
   - Constant-time token verification (`constant_time_eq`) for both `Authorization: Bearer` headers and `HttpOnly; Secure; SameSite=Lax` session cookies (`POST /api/auth/login`, `GET /api/auth/check`, configurable public host via `MODESTY_PUBLIC_HOST`, default `modesty.example.com`).
   - Fail-closed RFC 2104 HMAC-SHA1 `X-Twilio-Signature` validation (`503` when unconfigured, `403` on missing/invalid signature).
   - Validated APNs device token registration (`POST /api/push/register`, topic configurable via `MODESTY_APNS_TOPIC`).
4. **Sovereign Scopes & Zero Silent Mutation (`modesty-core`, `modesty-rsi`, `scripts/`):**
   - Scopes with `no_rsi_export = true` (`accounting`, `personal`) are excluded from `rsi.db` exports and sleep consolidation (`rsi/sleep_consolidate.py`).
   - Background Sentinels (`scripts/modesty_sentinel.py`) and Co-Evolution Router (`scripts/coevolution_router.py`) never mutate host files or restart services without explicit user approval.

## 3. KV-Native Control Inside the Decode Loop

Running TIR inside `serve/service.py` unlocks capabilities an external harness or Docker container cannot replicate:

- **Live KV Rollback:** If every TIR call in a speculative pass fails (`ERROR:`, excluding `sandbox_test` so tracebacks stay visible) and burned `>= 32` tokens, Basalt rewinds `prompt` to before the failed segment and injects a 1-line `[KV-ROLLBACK]` tombstone — erasing dead ends from GPU memory.
- **In-KV Context Folding:** On deep multi-hop turns (`>= 4` TIR hops where older hops exceed `1,200` tokens), Basalt compresses older hops (`0 .. -3`) into a dense `[KV-FOLDED]` digest while preserving the 2 most recent hops verbatim.
- **GPU-Native `fork_think`:** Spawns 2–6 independent read-only sub-lanes concurrently across spare GPU batch slots (always reserving `FORK_RESERVE_SLOTS = 2` slots for incoming/guest traffic, max recursion depth `1`).
- **Outer KV-Fold (`modesty-core`):** Freezes `SOUL.md`/`USER.md`/`MEMORY.md` once per turn and folds stale `>2 KB` tool outputs from completed turns so Basalt's GPU KV prefix cache stays warm across multi-turn sessions.

## 4. Multi-Surface Clients (`desktop/`, PWA, iOS, TUI)

- **Zero-Build Electron Desktop (`desktop/`):** Connects to `http://127.0.0.1:8790` with `contextIsolation: true`, `nodeIntegration: false`, sandboxed `srcdoc` HTML/SVG previews, 8 themes (**GlassOS**, **GlassOS Frost**, **Fireside**, **Obsidian**, **Matcha**, **Twilight**, **Daylight**, **Synthwave**), and modular panels (`scope-frame`, `melange-ribbon`, `morning-desk`, `ghost-race`, `harness-ergonomics`, `omnibox`).
- **Embedded iPhone PWA & Native iOS Companion:** `modesty-gateways` serves an installable mobile PWA (`/manifest.json`, `/sw.js`, voice STT/TTS, cookie auth) and supports the native SwiftUI companion (`modesty-ios`) with APNs turn notifications.
- **Native Ratatui TUI (`modesty tui`):** Single-binary terminal cockpit with 4 true-color themes, Model/Session pickers, Thinking cycler, collapsible GPU/TIR telemetry sidebar, and `y`/`a`/`n` approval modal.
