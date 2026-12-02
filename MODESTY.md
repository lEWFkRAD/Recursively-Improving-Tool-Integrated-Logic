<p align="center"><img src="assets/hero-modesty.svg" alt="Modesty hero" width="100%"/></p>

# Modesty

**Modesty** is a ~5.3 MiB, ultra-fast Rust agent harness purpose-built around **Inkling-2-Mini**, **Basalt Engine**, **TIR Kernel v4 (`X-Basalt-TIR: kernel_merge`)**, **Sovereign Workspace Scopes**, and **Surgical MoE RSI**.

Basalt's TIR Kernel v4 owns the cognitive read/search/calc/shadow-test inner loop inside the GPU decode pass. Modesty is the thin, auditable Rust outer membrane (8 workspace crates, **116+ offline tests**) that owns **Encrypted Secrets**, **Tiered After-Effects**, **Desktop GUI / iPhone PWA / Native iOS Companion / Ratatui TUI**, **Hardened Gateways**, **MCP Plugins**, and **Zero-PII RSI Telemetry**.

## Architecture

| Layer | Shared / Owned | Location |
| --- | --- | --- |
| Basalt Engine + TIR v4 | Shared (`X-Basalt-TIR: kernel_merge`) | `http://127.0.0.1:8010/v1` |
| Hindsight Memory + Skills | Shared (read-only via TIR `kb_recall`) | `:9177`, `~/.hermes/skills` |
| Modesty HTTP/SSE Daemon + PWA | Owned | `http://127.0.0.1:8790` |
| Modesty State | Isolated | `~/.modesty/` (`sessions.db`, `audit.db`, `rsi.db`, `vault.enc`, `master.key`, `backups/`, `plugins/`, `scopes.toml`) |

## Workspace Crates (8 Crates + Zero-Build Desktop GUI)

| Crate | Responsibility |
| --- | --- |
| `modesty-secrets` | Encrypted `XChaCha20-Poly1305` vault (`vault.enc` + `0600` keyfile or `Argon2id` passphrase), volatile memory zeroization on drop/overwrite, scoped `secret://scope/name` handles, single-pass zero-regex `SecretRedactor` |
| `modesty-effects` | Tiered after-effects engine (`Auto` / `Confirm` / `Deny`, hard-deny destructive patterns), SSRF private-IP guard (`is_blocked_ip`), atomic unified-diff applier with symlink escape checks & rollback backups, SHA-256 hash-chained append-only SQLite `audit.db` (`POST /api/audit/verify`) |
| `modesty-rsi` | Zero-PII trajectory store (`rsi.db`), strict `no_rsi_export = true` scope isolation, `/good` & `/bad` feedback, anomaly tagging, scorecard vs pre-TIR baseline, prioritized JSONL export, and offline RSI trainer orchestrator |
| `modesty-plugins` | Concurrent MCP client (**stdio** + **Streamable HTTP**) + `~/.modesty/plugins/<name>.toml` manifests with strict `secret_scopes` injection |
| `modesty-core` | Typed Basalt SSE client (`X-Basalt-TIR: kernel_merge`, `X-Basalt-Kernel-Token`, `X-Basalt-Cwd`), zero-regex `TirEventParser`, Sovereign Workspace Scopes, outer KV-fold, SQLite WAL+FTS5 sessions, background tasks/checkpoints/todos, built-in personas |
| `modesty-gateways` | Hardened Axum HTTP/SSE API (`127.0.0.1:8790`), constant-time token auth & `HttpOnly; Secure; SameSite=Lax` cookies, embedded iPhone PWA (`/manifest.json`, `/sw.js`, voice STT/TTS), native iOS APNs push (`/api/push/register`), Melange/Sentinels/Morning Desk/Ghost Race routes, OpenAI-compatible `/v1/chat/completions`, Telegram long-polling bot, Discord bot, and fail-closed HMAC-SHA1-verified Twilio SMS webhook |
| `modesty-tui` | Native `ratatui` TUI cockpit with 4 true-color themes, Model/Session pickers, Thinking cycler, live GPU/VRAM/TIR sidebar, multiline editor, and `y`/`a`/`n` approval modal |
| `modesty-cli` | Single `modesty` binary with lazy Tokio initialization (`tui`, `ask`, `serve`, `portable`, `status`, `secret`, `rsi`, `audit`, `plugins`, `personas`) |
| `desktop/` | Zero-build Electron desktop cockpit with **8 themes** (**GlassOS**, **GlassOS Frost**, **Fireside**, **Obsidian**, **Matcha**, **Twilight**, **Daylight**, **Synthwave**), Scope Frame, Melange Ribbon, Morning Desk, Ghost Race, Harness Ergonomics, and sandboxed HTML/SVG previews |

## Quickstart

```bash
# Run all 116+ Rust workspace tests offline
cargo test --offline

# Build the optimized release binary (~5.3 MiB)
cargo build --release
./target/release/modesty status
./target/release/modesty tui
./target/release/modesty ask "Use fs_inspect to list ~/modesty/crates"

# Start the persistent HTTP/SSE daemon + embedded iPhone PWA on port 8790
./target/release/modesty serve --bind 127.0.0.1:8790

# Secrets vault (values are never printed by list)
./target/release/modesty secret set telegram bot_token "<TOKEN>"
./target/release/modesty secret list

# RSI telemetry & closed-loop training
./target/release/modesty rsi status
./target/release/modesty rsi export ./traces.jsonl
./target/release/modesty rsi train            # dry-run preview
./target/release/modesty rsi train --execute  # runs Surgical MoE GSPO + Blind Gate
```

## Desktop, Mobile PWA/iOS & TUI

- **Desktop GUI (`desktop/`):** Launch via `cd desktop && npm install && npm start` (connects to `http://127.0.0.1:8790`). Ships **GlassOS**, **GlassOS Frost**, **Fireside**, **Obsidian**, **Matcha**, **Twilight**, **Daylight**, and **Synthwave** themes plus modular Sovereign Workspace panels (`scope-frame`, `melange-ribbon`, `morning-desk`, `ghost-race`, `harness-ergonomics`, `omnibox`).
- **iPhone PWA & Native iOS Companion:** Visit your gateway URL (`MODESTY_PUBLIC_HOST`, default `modesty.example.com`) on Safari to install the PWA (`/manifest.json`, `/sw.js`, cookie auth, voice STT/TTS), or connect the native SwiftUI companion (`modesty-ios`) with APNs turn notifications via `POST /api/push/register`.
- **TUI Controls & Slash Commands:**
  - **Keys:** `Enter` send · `Shift+Enter`/`Alt+Enter` newline · `Ctrl+M` models · `Ctrl+T` thinking · `Ctrl+S` sessions · `Ctrl+B` sidebar · `Tab` autocomplete/reasoning · `y`/`a`/`n` approve/deny modal · `Esc`/`Ctrl+C` cancel/quit
  - **Commands:** `/model` · `/think` · `/theme` · `/sessions` · `/new` · `/clear` · `/auto` · `/rsi` · `/good` · `/bad` · `/audit` · `/plugins` · `/thinking` · `/help` · `/quit`

## MCP Plugins & Connectors

Drop a manifest TOML into `~/.modesty/plugins/<name>.toml` (see `examples/plugins/echo-mcp/`):

```toml
name = "echo-mcp"
transport = "stdio" # or "http" with url = "https://..."
command = "python3"
args = ["-u", "examples/plugins/echo-mcp/server.py"]
secret_scopes = ["demo"]

[env]
DEMO_TOKEN = "secret://demo/api_token"
```
