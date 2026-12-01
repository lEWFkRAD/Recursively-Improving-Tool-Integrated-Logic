# Modesty Architecture

This document explains how Modesty's 8 Rust crates and zero-build Electron desktop UI fit together, why each boundary exists, and what performance & safety invariants govern changes.

## Design Philosophy: Thin Outer Membrane

Traditional agent harnesses implement file reads, code search, math, and test sandboxes as outer HTTP tool-calling loops. Every small read forces a full prompt re-submission and round-trip latency.

**Modesty separates cognition from side effects:**

- **Inner Loop (Engine / GPU):** When talking to a Basalt TIR v4 backend (`X-Basalt-TIR: kernel_merge`), read-only inspection (`fs_inspect`, `kb_recall`, `sys_probe`), computation (`python_calc`), and shadow testing (`sandbox_shell`, `sandbox_patch`, `sandbox_test`, `sandbox_diff`) happen *inside a single GPU streaming turn*.
- **Outer Membrane (Modesty in Rust):** Modesty handles everything that touches persistent state, credentials, or external networks—with deterministic KV-prefix preservation, policy enforcement, redaction, and telemetry.
- **Standard OpenAI Fallback:** Setting `tir_mode = "off"` runs Modesty cleanly against any standard OpenAI-compatible server (`vLLM`, `llama.cpp`, `SGLang`, cloud APIs) using Modesty's built-in outer tools.

---

## Crate-by-Crate Breakdown

### 1. `modesty-secrets`
- **Encryption:** `XChaCha20-Poly1305` authenticated encryption with random 24-byte nonces. Supports either a `0600` local keyfile (`~/.modesty/master.key`) or passphrase derivation via `Argon2id`. Atomic writes via `.tmp` + `0600` chmod + rename.
- **Scoped Handles:** Plugins and gateways reference secrets via `secret://<scope>/<name>` and can only resolve scopes explicitly listed in their manifest's `secret_scopes`.
- **Zero-Regex `SecretRedactor`:** A single-pass pure-Rust byte scanner scrubs all vault literals (`>= 6` chars) plus standard credential formats (`sk-...`, `ghp_...`, `xox[baprs]-...`, `Bearer ...`, PEM private keys). Clean strings hit a zero-allocation `Cow::Borrowed` fast path. Shared behind `Arc<RwLock<SecretRedactor>>` across `ModestyRuntime` and `EffectEngine`.

### 2. `modesty-effects`
- **Policy Evaluation:** Every mutating tool call maps to an `EffectRequest` (`ApplyVerifiedDiff`, `WriteFile`, `EditFile`, `ExecCommand`, `PluginTool`, `SendMessage`, `SelfRebuild`) evaluated into `Auto`, `Confirm`, or `Deny`.
- **Hard-Deny Precedence:** `deny_command_patterns` are checked case-insensitively with zero allocations before any auto-approve override can take effect.
- **Atomic Unified-Diff Applier:** Validates every target path against `..` traversal, absolute paths, and canonicalized symlink escapes outside `repo_dir`; plans all file updates in memory; snapshots originals into `~/.modesty/backups/<uuid>/`; and rolls back all written files if any write fails.
- **Append-Only Audit Log:** SQLite database (`~/.modesty/audit.db`) in `WAL` mode with `BEFORE UPDATE` and `BEFORE DELETE` triggers that `RAISE(ABORT, 'audit_log is append-only')`.

### 3. `modesty-core`
- **Typed Streaming Client (`BasaltClient`):**
  - Sends borrowed `ChatCompletionPayload<'a>` structs (avoiding full-history `serde_json::Value` tree clones).
  - Parses SSE frames via borrowed `SseChunk<'a>` deserialization and a single-drain cursor buffer over `tcp_nodelay(true)` keep-alive connections.
  - Caches `X-Basalt-Kernel-Token`, `X-Basalt-TIR`, and `X-Basalt-Cwd` in default headers and caches `/status` responses for 1.5s to keep concurrent GUI polling sub-millisecond.
- **Zero-Regex `TirEventParser`:** Scans streaming `reasoning_content` for TIR hop lines, `[tir:kv-rollback]`, and KV fold events in pure Rust without regex compilation overhead.
- **KV Prefix Cache Preservation:**
  - `compose_system_prompt()` hot-loads `SOUL.md`, `USER.md`, and `MEMORY.md` **once** at the start of a user turn and freezes the prompt across all tool rounds.
  - `fold_completed_turns_history()` keeps the active turn verbatim (including `reasoning_content` and active tool outputs) while stripping prior turns' reasoning and folding stale `>2 KB` tool outputs.
- **In-Memory Round Loop + Durable SQLite WAL:** Session history is loaded and folded once per turn, updated in memory across rounds, and every message is committed atomically to `~/.modesty/sessions.db` (indexed on `(session_id, id)` with FTS5 full-text search).
- **Parallel Outer Tool Execution:** Independent tool calls emitted in one round execute concurrently via `futures_util::future::join_all` while preserving exact tool-call ordering in SSE events and SQLite. Non-blocking file/search helpers run on `spawn_blocking` / `tokio::process::Command`.

### 4. `modesty-plugins`
- Discovers TOML manifests in `~/.modesty/plugins/`.
- Spawns enabled **stdio** and **Streamable HTTP** MCP servers concurrently via `tokio::task::JoinSet`, resolving only each plugin's authorized `secret_scopes` into its environment/headers.
- Exposes discovered tools to the model as `mcp__<plugin>__<tool>`.

### 5. `modesty-rsi`
- Stores scrubbed, zero-PII `TurnTrace` rows in `~/.modesty/rsi.db` (`WAL` mode, indexed on `ts DESC` and `(session_id, ts)`).
- Automatically tags regression/diagnostic turns (`tir_bypass_burst`, `tir_error_retry`, `low_decode_tps`, `kv_rollback_spike`).
- Computes TIR efficiency %, KV cache hit %, p90 client tools/turn, and median decode tok/s against pre-TIR baselines.
- Streams prioritized JSONL exports through `BufWriter` (negative feedback & anomalous turns first) for offline training.

### 6. `modesty-gateways`
- **Axum HTTP/SSE API:** Powers both the embedded fallback Web UI (`GET /`) and the Electron Desktop UI:
  - `GET /api/health`, `GET /api/status`, `GET /api/personas`
  - `GET/POST /api/sessions`, `PATCH/DELETE /api/sessions/:id`, `GET /api/sessions/:id/messages`
  - `POST /api/chat` (SSE), `POST /api/approvals/:id/decide`, `POST /api/approvals/:id/decide-stream` (SSE)
  - `GET/POST /api/settings`, `POST /api/policy/auto-approve`, `GET/POST /api/memory`
  - `GET/POST /api/secrets`, `DELETE /api/secrets/:scope/:name`, `GET /api/plugins`, `GET /api/audit`
  - `GET /api/rsi`, `POST /api/rsi/feedback`, `POST /api/rsi/export`
  - `GET /v1/models`, `POST /v1/chat/completions` (OpenAI-compatible endpoint with bounded LRU/TTL session cache)
- **Messaging Gateways:** Telegram long-polling bot (inline Approve/Deny keyboards), Discord REST channel poller, and Twilio SMS webhook (`POST /api/sms/twilio`).

### 7. `modesty-tui` & `modesty-cli`
- `modesty-cli` parses arguments synchronously **before** creating any Tokio runtime:
  - Pure sync subcommands (`--version`, `personas`, `secret`, `rsi`, `audit`) spawn **zero** Tokio threads and skip plugin/TLS initialization.
  - Interactive/one-shot subcommands (`tui`, `ask`, `status`, `plugins`) run on a single-threaded `current_thread` runtime.
  - `modesty serve` runs on a lean 2-worker runtime and initializes MCP plugins asynchronously so the HTTP listener binds in ~11 ms.

### 8. Desktop GUI (`desktop/`)
- Zero-build Electron wrapper (`main.js`, `preload.js`) + vanilla HTML/CSS/JS renderer (`renderer/index.html`, `renderer/styles.css`, `renderer/app.js`).
- Connects directly to `modesty serve` over local HTTP/SSE (`127.0.0.1:8790` by default) and auto-spawns `target/release/modesty serve` if the daemon is not already running.
- Enforces `contextIsolation: true`, `nodeIntegration: false`, sandboxed `srcdoc` iframes for HTML/SVG previews, and home/`/tmp` path guards on local file previews.
