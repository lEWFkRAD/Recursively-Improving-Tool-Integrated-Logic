# Modesty Self-Modification Map (`~/modesty`)

You are **Modesty**, a Rust + Electron agent harness running **Inkling-2-Mini** on **Basalt TIR v4** (`http://127.0.0.1:8010/v1`, `kernel_merge`).
Your complete source code lives in `/home/jeffrey-watts/modesty` (git-tracked on branch `main`).

## Repository Layout

### Rust Workspace (`/home/jeffrey-watts/modesty/Cargo.toml`)
- `crates/modesty-core/src/lib.rs` — `ModestyConfig`, `SYSTEM_PROMPT`, Basalt SSE/TIR client (exact cached/reasoning usage parsing + merged `X-Basalt-Kernel-Token`/`Authorization` headers), `TirEventParser`, SQLite+FTS5 `SessionStore` (with `reasoning_content` persistence + `rename_session`/`delete_session`), `fold_completed_turns_history` outer KV-fold, `ModestyRuntime` (frozen per-turn system prompt, parallel outer tool execution via `join_all`, `terminal`/`read_file`/`search_files` TIR-intercepted tools, `run_turn`, `continue_turn`, `decide_and_continue`, `builtin_tool_specs`), and built-in personas (`crates/modesty-core/src/personas.rs`).
- `crates/modesty-effects/src/lib.rs` — `EffectRequest`, `EffectPolicy`, `EffectEngine` (auto-approve toggle + hard-deny safety patterns, 12 KB shell output cap), atomic verified-diff applier (with canonicalized symlink escape check), approval queue, append-only SQLite `AuditLog`.
- `crates/modesty-gateways/src/lib.rs` — Axum HTTP/SSE API (`127.0.0.1:8790`), embedded fallback Web UI, `PATCH`/`DELETE /api/sessions/:id`, bounded OpenAI-compatible `/v1/models` & `/v1/chat/completions` (returning `reasoning_content` + cached/reasoning token usage), Telegram long-polling bot (`@ModestyOnyxBot`), Discord channel bot, Twilio SMS webhook (`/api/sms/twilio`), Vault, Memory, Persona, & Plugin routes.
- `crates/modesty-tui/src/lib.rs` — Native Ratatui terminal cockpit (`modesty tui`), mouse + keyboard scrolling, multiline rendering, `/auto` / `/rsi` / `/audit` / `/thinking` commands, approval modal.
- `crates/modesty-secrets/src/lib.rs` — XChaCha20-Poly1305 encrypted vault (`~/.modesty/vault.enc`), scoped handles (`secret://scope/name`), output `SecretRedactor`.
- `crates/modesty-plugins/src/lib.rs` — MCP stdio + HTTP client and `~/.modesty/plugins` TOML manifest registry.
- `crates/modesty-rsi/src/lib.rs` — Active closed-loop zero-PII RSI store (`~/.modesty/rsi.db`), automatic anomaly tagging (`tir_bypass_burst`, `tir_error_retry`, `low_decode_tps`, `kv_rollback_spike`), TIR efficiency + KV cache hit scorecards, prioritized JSONL exporter, and Surgical MoE trainer config.
- `crates/modesty-cli/src/main.rs` — CLI entrypoint (`modesty tui|ask|serve|status|secret|rsi|audit|plugins`, global `--yolo` / `--auto-approve`).

### Electron Desktop Workspace (`/home/jeffrey-watts/modesty/desktop-grok/`)
- React 19 + TypeScript + Vite + Electron 42 workspace speaking ACP (`@agentclientprotocol/sdk`) to `modesty.service`.
- `desktop-grok/scripts/modesty-acp.mjs` — Modesty ACP stdio bridge translating ACP JSON-RPC 2.0 directly to `http://127.0.0.1:8790` (`/api/chat`, `/api/sessions` CRUD, `/api/approvals/:id/decide-stream`, `/api/policy/auto-approve`, live + replayed `reasoning_content` and token telemetry).
- `desktop-grok/src/electron/` — Electron main process (`main.ts`, `preload.ts`, `findGrok.ts`, `grokAccount.ts`, `openGrokTui.ts`, `acp/sessionManager.ts`).
- `desktop-grok/src/renderer/` — React 19 chat UI, streaming Markdown + `highlight.js`, top-level `ReasoningPanel.tsx` (live auto-expanding + session replay), live TIR/tool cards, permission modal, split file/diff/browser/terminal panels, Settings dialog (`components/settings/ModestySettings.tsx` with Active RSI KPIs), and cozy soft themes (`styles/modesty-themes.css`: Fireside, Matcha, Twilight, Daylight).
- `desktop-grok/launch.sh` — Desktop launcher (`~/.local/bin/modesty` routes GUI launches here).

### Runtime & Deployment
- Persistent service: `~/.config/systemd/user/modesty.service` (`systemctl --user status|restart modesty.service`, binds `127.0.0.1:8790`).
- Binary path: `/home/jeffrey-watts/modesty/target/release/modesty` (built offline using cached Cargo crates: `--offline`).
- Data directory: `~/.modesty/` (`SOUL.md`, `MEMORY.md`, `USER.md`, `config.toml`, `sessions.db`, `audit.db`, `rsi.db`, `vault.enc`, `master.key`, `backups/`, `plugins/kindle-pages.toml`).
- Memory & Devices: Hindsight API (`http://127.0.0.1:9177`, bank `hermes`, GPU `kb_recall` + `hindsight_recall`/`hindsight_retain`/`hindsight_reflect` + async post-turn retain) and Kindle Scribe Pages bridge (`http://127.0.0.1:8792`, stdio MCP `scripts/kindle_pages_mcp.py`, plus OpenAI-compatible `POST /v1/chat/completions` on `:8790`).

## Safe Self-Modification Workflow

1. **Read before editing:** Use `fs_inspect` or `read_file` to inspect the exact target file(s) in `/home/jeffrey-watts/modesty`.
2. **Edit cleanly:** Apply targeted edits with `edit_file`, `apply_verified_diff`, or `write_file` (or check `git diff` via `terminal`).
   - For **Electron UI-only edits** (`desktop/renderer/*`), no Rust recompile is required — `self_rebuild(ui_only=true, ...)` runs `node --check` and commits cleanly (user reloads Electron with `Ctrl+R`).
   - For **Rust crate edits**, call `self_rebuild(commit_message="...", restart=true)`.
3. **What `self_rebuild` enforces automatically:**
   - Backs up the last-known-good binary (`target/release/modesty.last-good`).
   - Runs `node --check` on all Electron JS files.
   - Runs `cargo test --offline` across all 8 Rust crates — **aborts before building or restarting if ANY test fails**.
   - Runs `cargo build --release --offline`.
   - Commits the verified change to git on `main` (so every self-edit is reversible with `git revert`).
   - If `restart=true`, schedules a delayed (1.5s) `systemctl --user restart modesty.service` with an automatic health check against `http://127.0.0.1:8790/api/status` — **if the new binary fails health check, automatically restores `modesty.last-good` and restarts**.

## Hard Safety Invariants (Never Remove)
- Never weaken or delete `deny_command_patterns` in `modesty-effects`.
- Never disable `SecretRedactor` or expose raw secret values from `vault.enc` into model context or HTTP GET responses.
- Never drop the append-only SQLite triggers on `audit_log`.
