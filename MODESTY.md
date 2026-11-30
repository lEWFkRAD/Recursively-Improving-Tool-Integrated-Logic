<p align="center"><img src="assets/hero-modesty.svg" alt="Modesty hero" width="100%"/></p>

# Modesty

**Modesty** is a lightweight, fast Rust agent harness purpose-built around **Inkling-2-Mini**, **Basalt Engine**, **TIR Kernel v4 (`X-Basalt-TIR: kernel_merge`)**, and **Surgical MoE RSI**.

Basalt's TIR Kernel v4 already owns the cognitive read/search/calc/shadow-test inner loop inside the GPU decode pass. Modesty is the thin, auditable Rust outer membrane that owns **Secrets**, **After-Effects**, **TUI & Web UI**, **Gateways**, **MCP Plugins**, and **RSI telemetry**.

## Architecture (Side-by-Side with Hermes)

Modesty runs cleanly alongside Hermes:

| Layer | Shared / Owned | Location |
| --- | --- | --- |
| Basalt Engine + TIR v4 | Shared (`X-Basalt-TIR: kernel_merge`) | `http://127.0.0.1:8010/v1` |
| Hindsight Memory + Skills | Shared (read-only via TIR `kb_recall`) | `:9177`, `~/.hermes/skills` |
| Modesty State | Isolated | `~/.modesty/` (`sessions.db`, `audit.db`, `rsi.db`, `vault.enc`, `master.key`, `backups/`, `plugins/`) |

## Workspace Crates

| Crate | Responsibility |
| --- | --- |
| `modesty-secrets` | Encrypted XChaCha20-Poly1305 vault (`vault.enc` + `0600` keyfile or Argon2id passphrase), scoped `secret://scope/name` handles, automatic output redaction |
| `modesty-effects` | After-effects engine: tiered policy (`VERIFIED PASS` auto-apply with backup rollback, confirm raw writes/exec, hard-deny destructive patterns), atomic unified-diff applier, append-only SQLite audit log |
| `modesty-rsi` | Zero-PII trajectory store, `/good` & `/bad` feedback, scorecard vs pre-TIR baseline, JSONL export, and `run_rsi_v7_tir_kernel.py` orchestrator |
| `modesty-plugins` | Built-in MCP client (**stdio** + **Streamable HTTP**) + `~/.modesty/plugins/<name>/manifest.toml` with scoped secret injection |
| `modesty-core` | Basalt SSE client (`X-Basalt-TIR: kernel_merge`, `X-Basalt-Kernel-Token`, `X-Basalt-Cwd`), TIR/rollback/fold event parser, SQLite+FTS5 sessions, agent turn loop |
| `modesty-gateways` | Embedded zero-build dark Web UI + Axum HTTP/SSE/webhook API (`127.0.0.1:8787`) + Telegram long-polling bot with inline Approve/Deny buttons |
| `modesty-tui` | Native `ratatui` TUI cockpit with live GPU/VRAM/temp bar, inline TIR/rollback/fold timeline, and `y`/`n` approval modal |
| `modesty-cli` | Single `modesty` binary wiring everything together |
cargo build --release
./target/release/modesty status
./target/release/modesty tui
./target/release/modesty ask "Use fs_inspect to list ~/modesty/crates"
./target/release/modesty serve --bind 127.0.0.1:8787 --telegram

# Secrets vault (values are never printed by list)
./target/release/modesty secret set telegram bot_token "<TOKEN>"
./target/release/modesty secret list

# RSI telemetry & closed-loop training
./target/release/modesty rsi status
./target/release/modesty rsi export ./traces.jsonl
./target/release/modesty rsi train            # dry-run preview
./target/release/modesty rsi train --execute  # runs RSI-v7 MoE GSPO + Blind Gate
```

## TUI Controls & Slash Commands

* **Keys:** `Enter` send · `Tab` toggle thinking · `PgUp`/`PgDn` scroll · `y`/`n` approve/deny modal · `Ctrl+C` quit
* **Commands:** `/new` · `/rsi` · `/good` · `/bad` · `/audit` · `/plugins` · `/thinking` · `/quit`

## MCP Plugins & Connectors

Drop a `manifest.toml` in `~/.modesty/plugins/<name>/manifest.toml` (see `examples/plugins/echo-mcp/`):

```toml
name = "echo-mcp"
transport = "stdio" # or "http" with url = "https://..."
command = "python3"
args = ["-u", "examples/plugins/echo-mcp/server.py"]
secret_scopes = ["demo"]

[env]
DEMO_TOKEN = "secret://demo/api_token"
```
