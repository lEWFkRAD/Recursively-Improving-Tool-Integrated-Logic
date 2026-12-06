# Modesty Architecture

This document explains how Modesty's 8 Rust crates (240+ offline workspace tests), zero-build Electron desktop UI, and embedded iPhone PWA / native iOS companion fit together, why each boundary exists, and what performance & safety invariants govern changes.

## Design Philosophy: Thin Outer Membrane

Traditional agent harnesses implement file reads, code search, math, and test sandboxes as outer HTTP tool-calling loops. Every small read forces a full prompt re-submission and round-trip latency.

**Modesty separates cognition from side effects:**

- **Inner Loop (Engine / GPU):** When talking to a Basalt TIR v4 backend (`X-Basalt-TIR: kernel_merge`), read-only inspection (`fs_inspect`, `kb_recall`, `sys_probe`), computation (`python_calc`), and shadow testing (`sandbox_shell`, `sandbox_patch`, `sandbox_test`, `sandbox_diff`) happen *inside a single GPU streaming turn*.
- **Outer Membrane (Modesty in Rust):** Modesty handles everything that touches persistent state, credentials, or external networks—with deterministic KV-prefix preservation, scope isolation, policy enforcement, cryptographic auditability, redaction, and telemetry.
- **Standard OpenAI Fallback:** Setting `tir_mode = "off"` runs Modesty cleanly against any standard OpenAI-compatible server (`vLLM`, `llama.cpp`, `SGLang`, cloud APIs) using Modesty's built-in outer tools.

---

## Crate-by-Crate Breakdown

### 1. `modesty-secrets`
- **Encryption & Memory Hygiene:** `XChaCha20-Poly1305` authenticated encryption with random 24-byte nonces. Supports either a `0600` local keyfile (`~/.modesty/master.key`) or passphrase derivation via `Argon2id`. Atomic writes via `.tmp` + `0600` chmod + rename, plus volatile byte/string zeroization (`zeroize_bytes`, `zeroize_string`) on drop, overwrite, removal, and save.
- **Scoped Handles:** Plugins and gateways reference secrets via `secret://<scope>/<name>` and can only resolve scopes explicitly listed in their manifest's `secret_scopes`.
- **Zero-Regex `SecretRedactor`:** A single-pass pure-Rust byte scanner scrubs all vault literals (`>= 6` chars) plus standard credential formats (`sk-...`, `ghp_...`, `xox[baprs]-...`, `Bearer ...`, PEM private keys). Clean strings hit a zero-allocation `Cow::Borrowed` fast path. Shared behind `Arc<RwLock<SecretRedactor>>` across `ModestyRuntime` and `EffectEngine`.

### 2. `modesty-effects`
- **Policy Evaluation:** Every mutating tool call maps to an `EffectRequest` (`ApplyVerifiedDiff`, `WriteFile`, `EditFile`, `ExecCommand`, `PluginTool`, `SendMessage`, `SelfRebuild`) evaluated into `Auto`, `Confirm`, or `Deny`.
- **Hard-Deny Precedence:** `deny_command_patterns` are checked case-insensitively with zero allocations before any auto-approve override can take effect.
- **SSRF Guard (`is_blocked_ip`):** Blocks outbound fetches to loopback, RFC1918 private ranges, CGNAT, link-local / cloud metadata (`169.254.169.254`), IPv6 ULA, and IPv4-mapped IPv6 private addresses.
- **Atomic Unified-Diff Applier:** Validates every target path against `..` traversal, absolute paths, and canonicalized symlink escapes outside `repo_dir`; plans all file updates in memory; snapshots originals into `~/.modesty/backups/<uuid>/`; and rolls back all written files if any write fails.
- **Tamper-Evident Append-Only Audit Log:** SQLite database (`~/.modesty/audit.db`) in `WAL` mode with `BEFORE UPDATE` and `BEFORE DELETE` triggers that `RAISE(ABORT, 'audit_log is append-only')` plus per-row **SHA-256 hash chaining** verified on demand by `AuditLog::verify_chain()` (`POST /api/audit/verify`).

### 3. `modesty-core`
- **Typed Streaming Client (`BasaltClient`):**
  - Sends borrowed `ChatCompletionPayload<'a>` structs (avoiding full-history `serde_json::Value` tree clones).
  - Parses SSE frames via borrowed `SseChunk<'a>` deserialization and a single-drain cursor buffer over `tcp_nodelay(true)` keep-alive connections.
  - Caches `X-Basalt-Kernel-Token`, `X-Basalt-TIR`, and `X-Basalt-Cwd` in default headers and caches `/status` responses for 1.5s to keep concurrent GUI polling sub-millisecond.
- **Sovereign Workspace Scopes:** Separates workflows (`code`, `accounting`, `ops`, `personal`) with per-scope root confinement, persona defaults, and `no_rsi_export = true` zero-PII enforcement.
- **Zero-Regex `TirEventParser`:** Scans streaming `reasoning_content` for TIR hop lines, `[tir:kv-rollback]`, and KV fold events in pure Rust without regex compilation overhead.
- **KV Prefix Cache Preservation:**
  - `compose_system_prompt()` hot-loads `SOUL.md`, `USER.md`, and `MEMORY.md` **once** at the start of a user turn and freezes the prompt across all tool rounds.
  - `fold_completed_turns_history()` keeps the active turn verbatim (including `reasoning_content` and active tool outputs) while stripping prior turns' reasoning and folding stale `>2 KB` tool outputs.
- **In-Memory Round Loop + Durable SQLite WAL:** Session history is loaded and folded once per turn, updated in memory across rounds, and every message is committed atomically to `~/.modesty/sessions.db` (indexed on `(session_id, id)` with FTS5 full-text search).
- **Parallel Outer Tool Execution & Harness Ergonomics:** Independent tool calls execute concurrently via `futures_util::future::join_all` while preserving exact ordering; supports background task tracking, turn checkpoints & restore, interactive AskUser pauses, and per-session todo plans.

### 4. `modesty-plugins`
- Discovers TOML manifests in `~/.modesty/plugins/`.
- Spawns enabled **stdio** and **Streamable HTTP** MCP servers concurrently via `tokio::task::JoinSet`, resolving only each plugin's authorized `secret_scopes` into its environment/headers.
- Exposes discovered tools to the model as `mcp__<plugin>__<tool>`.

### 5. `modesty-rsi`
- Stores scrubbed, zero-PII `TurnTrace` rows in `~/.modesty/rsi.db` (`WAL` mode, indexed on `ts DESC` and `(session_id, ts)`), strictly skipping any scope with `no_rsi_export = true`.
- Automatically tags regression/diagnostic turns (`tir_bypass_burst`, `tir_error_retry`, `low_decode_tps`, `kv_rollback_spike`).
- Computes TIR efficiency %, KV cache hit %, p90 client tools/turn, and median decode tok/s against pre-TIR baselines.
- Streams prioritized JSONL exports through `BufWriter` (negative feedback & anomalous turns first) for offline training.

### 6. `modesty-gateways`
- **Hardened Axum HTTP/SSE API (`127.0.0.1:8790`):** Powers the Electron Desktop UI, embedded iPhone PWA, and native iOS companion:
  - **Auth & Sessions:** Constant-time token verification (`constant_time_eq`), `POST /api/auth/login` issuing `HttpOnly; Secure; SameSite=Lax` cookies, `GET /api/auth/check`, and `Authorization: Bearer` support.
  - **Mobile PWA & Native iOS:** `/manifest.json`, `/sw.js`, `/api/voice/stt`, `/api/voice/tts`, and APNs device token registration (`POST /api/push/register` in `src/push.rs`).
  - **Core & Harness API:** `/api/health`, `/api/status`, `/api/personas`, `/api/models`, `/api/scopes`, `/api/sessions` CRUD, `/api/chat` (SSE), `/api/approvals/:id/decide(-stream)`, `/api/tasks/*`, `/api/checkpoints/*`, `/api/ask/:id`, `/api/todos/:session`, `/api/speculate/*`, `/api/settings`, `/api/policy/auto-approve`, `/api/memory`, `/api/secrets`, `/api/plugins`, `/api/audit` + `/api/audit/verify`, `/api/rsi/*`.
  - **Sovereign Intelligence Bridges:** `/api/melange/*` (hash-verified timeline recordings & provenance), `/api/sentinels/*` (read-only background triage cases requiring explicit approval), `/api/morning-desk/*` (overnight brief & promotion controls), `/api/proposals`.
  - **OpenAI Compatibility:** `GET /v1/models`, `POST /v1/chat/completions` (with bounded LRU/TTL session cache).
- **Messaging Gateways:** Telegram long-polling bot (inline Approve/Deny keyboards), Discord REST channel poller, and fail-closed Twilio SMS webhook (`POST /api/sms/twilio`) enforcing pure-Rust RFC 2104 HMAC-SHA1 `X-Twilio-Signature` verification (`503` when unconfigured, `403` on missing/invalid signature).

### 7. `modesty-tui` & `modesty-cli`
- `modesty-cli` parses arguments synchronously **before** creating any Tokio runtime:
  - Pure sync subcommands (`--version`, `personas`, `secret`, `rsi`, `audit`, `portable`) spawn **zero** Tokio threads and skip plugin/TLS initialization.
  - Interactive/one-shot subcommands (`tui`, `ask`, `status`, `plugins`) run on a single-threaded `current_thread` runtime.
  - `modesty serve` runs on a 4–8 worker Tokio runtime (scaled via `available_parallelism`) and initializes MCP plugins asynchronously so the HTTP listener binds on `:8790` immediately.

### 8. Desktop GUI (`desktop/`)
- Zero-build Electron wrapper (`main.js`, `preload.js`) + modular vanilla HTML/CSS/JS renderer (`renderer/index.html`, `renderer/styles.css`, `renderer/app.js`, and 14 modules in `renderer/modules/`), plus companion floating desktop widget (`widget-main.js`, `widget-preload.js`, `widget/`).
- Ships 15 themes (**Rack**, **Nocturne**, **Nocturne Paper**, **Instrument**, **Barbatos**, **Tekkadan**, **GlassOS**, **GlassOS Light**, **Fireside**, **Obsidian**, **OLED**, **Matcha**, **Twilight**, **Daylight**, **Synthwave**), connects directly to `modesty serve` (`127.0.0.1:8790`), and auto-spawns `target/release/modesty serve` if not running.
- Enforces `contextIsolation: true`, `nodeIntegration: false`, `sandbox: true`, Content Security Policy, trusted-sender IPC verification, sandboxed `srcdoc` iframes for HTML/SVG previews, and strict path confinement (excluding sensitive credential directories) on local file previews.
