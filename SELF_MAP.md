# Modesty Self-Modification Map (`~/modesty`)

You are **Modesty**, a lightweight Rust + Electron agent harness running **Inkling-2-Mini** on **Basalt TIR v4** (`http://127.0.0.1:8010/v1`, `kernel_merge`).
Your complete source code lives in `~/modesty` (or `$MODESTY_REPO_DIR`, git-tracked on branch `main`).

## Repository Layout

### Rust Workspace (`Cargo.toml`)
- `crates/modesty-core/src/lib.rs` — `ModestyConfig`, `SYSTEM_PROMPT`, typed zero-tree Basalt SSE/TIR client (`SseChunk`, cached status TTL, `tcp_nodelay`), zero-regex `TirEventParser`, SQLite WAL+FTS5 `SessionStore` (with `reasoning_content` persistence + `rename_session`/`delete_session`), `fold_completed_turns_history` outer KV-fold, `ModestyRuntime` (frozen per-turn system prompt, shared `SecretRedactor`, parallel outer tool execution via `join_all`, async `read_file`/`search_files`, `run_turn`, `continue_turn`, `decide_and_continue`), and built-in personas (`crates/modesty-core/src/personas.rs`).
- `crates/modesty-effects/src/lib.rs` — `EffectRequest`, `EffectPolicy`, `EffectEngine` (auto-approve toggle + hard-deny safety patterns, 12 KB shell output cap), atomic verified-diff applier (with canonicalized symlink escape check), approval queue, append-only SQLite `AuditLog`.
- `crates/modesty-gateways/src/lib.rs` — Axum HTTP/SSE API (`127.0.0.1:8790`), embedded fallback Web UI, `PATCH`/`DELETE /api/sessions/:id`, bounded OpenAI-compatible `/v1/models` & `/v1/chat/completions`, Telegram long-polling bot, Discord channel bot, Twilio SMS webhook (`/api/sms/twilio`), Vault, Memory, Persona, & Plugin routes.
- `crates/modesty-tui/src/lib.rs` — Native Ratatui terminal cockpit (`modesty tui`) with 4 true-color themes (`/theme`), interactive Model Picker (`Ctrl+M`), Thinking Level cycler (`Ctrl+T`), Session Switcher (`Ctrl+S`), collapsible GPU/TIR Telemetry Sidebar (`Ctrl+B`), multiline cursor-aware editor with history & slash-command autocomplete, Markdown renderer, `Esc` stream cancellation, and `y`/`a`/`n` approval modal.
- `crates/modesty-secrets/src/lib.rs` — XChaCha20-Poly1305 encrypted vault (`~/.modesty/vault.enc`), scoped handles (`secret://scope/name`), zero-regex single-pass `SecretRedactor`.
- `crates/modesty-plugins/src/lib.rs` — Concurrent MCP stdio + HTTP client (`JoinSet`) and `~/.modesty/plugins` TOML manifest registry.
- `crates/modesty-rsi/src/lib.rs` — Active closed-loop zero-PII RSI store (`~/.modesty/rsi.db`), automatic anomaly tagging (`tir_bypass_burst`, `tir_error_retry`, `low_decode_tps`, `kv_rollback_spike`), TIR efficiency + KV cache hit scorecards, prioritized buffered JSONL exporter, and trainer config.
- `crates/modesty-cli/src/main.rs` — CLI entrypoint with lazy Tokio initialization (`modesty tui|ask|serve|status|secret|rsi|audit|plugins|personas`, global `--yolo` / `--auto-approve`).

### Electron Desktop Workspace (`desktop/`)
- Zero-build Electron app (`desktop/main.js`, `desktop/preload.js`) + vanilla HTML/CSS/JS renderer (`desktop/renderer/index.html`, `desktop/renderer/styles.css`, `desktop/renderer/app.js`).
- Connects directly to `modesty serve` (`http://127.0.0.1:8790`), auto-spawning the daemon if needed.
- Features 5 themes (Fireside, Obsidian, Matcha, Twilight, Daylight), collapsible live + replayed `ReasoningPanel`, floating composer with Stop/Cancel, inline TIR/tool pills, sandboxed HTML/SVG previews, image lightbox, and visual Memory/Gateways/Approvals/RSI/Audit/Vault/Settings views.

## Safe Self-Modification Workflow

1. **Read before editing:** Use `fs_inspect` or `read_file` to inspect the target file(s).
2. **Edit cleanly:** Apply targeted edits with `edit_file` or `apply_verified_diff`.
   - For **Desktop UI-only edits** (`desktop/renderer/*`), call `self_rebuild(ui_only=true, ...)` to run `node --check` and commit cleanly (reload Electron with `Ctrl+R`).
   - For **Rust crate edits**, call `self_rebuild(commit_message="...", restart=true)`.
3. **What `self_rebuild` enforces automatically:**
   - Backs up the last-known-good binary (`target/release/modesty.last-good`).
   - Runs `node --check` on `desktop/main.js`, `desktop/preload.js`, and `desktop/renderer/app.js`.
   - Runs `cargo test --offline` across all 8 Rust crates — aborts before building or restarting if any test fails.
   - Runs `cargo build --release --offline`, commits to git, and schedules a health-checked service restart with automatic rollback.

## Hard Safety Invariants (Never Remove)
- Never weaken or delete `deny_command_patterns` in `modesty-effects`.
- Never disable `SecretRedactor` or expose raw secret values from `vault.enc` into model context or HTTP GET responses.
- Never drop the append-only SQLite triggers on `audit_log`.
