# Modesty

<p align="center">
  <strong>A ~5.3 MiB, ultra-fast Rust agent harness built for Tool-Integrated Reasoning (Basalt TIR v4), Sovereign Workspace Scopes, and Active Closed-Loop RSI.</strong>
</p>

<p align="center">
  <a href="#why-modesty">Why Modesty</a> •
  <a href="#measured-footprint--benchmarks">Benchmarks</a> •
  <a href="#architecture">Architecture</a> •
  <a href="#quickstart">Quickstart</a> •
  <a href="#desktop-gui-mobile--tui">Desktop, Mobile &amp; TUI</a> •
  <a href="#security-model">Security</a> •
  <a href="CONTRIBUTING.md">Contributing</a>
</p>

---

## Why Modesty?

Modern agent frameworks are typically 100+ MB Python or Node runtimes that shuttle every `ls`, `grep`, `cat`, and unit test across HTTP tool-call round-trips—thrashing the model's KV cache, burning seconds per hop, and mixing untrusted tool output with raw secrets in memory.

**Modesty flips that architecture inside out.**

When paired with an inference engine supporting **Tool-Integrated Reasoning** (such as [Basalt TIR v4](https://github.com/lEWFkRAD/Recursively-Improving-Tool-Integrated-Logic) with `X-Basalt-TIR: kernel_merge`), the cognitive read/search/calc/shadow-test inner loop runs *inside the GPU decode pass* in sub-millisecond hops. Modesty is the **thin, auditable Rust outer membrane** around that engine—and works cleanly with any OpenAI-compatible chat completions endpoint when TIR is off.

Modesty owns the six things an LLM engine should never do directly:

1. **Encrypted Secrets (`modesty-secrets`)** — XChaCha20-Poly1305 vault (`~/.modesty/vault.enc`) with volatile memory zeroization on drop/overwrite, scoped `secret://scope/name` handles, and a zero-regex single-pass `SecretRedactor` that scrubs raw credentials before anything reaches the model, logs, or UI.
2. **Tiered After-Effects (`modesty-effects`)** — Policy-gated workspace mutations (`edit_file`, `write_file`, `apply_verified_diff`, `terminal`, `self_rebuild`) with canonicalized symlink-escape protection, automatic backups & rollback, hard-deny destructive command filters, SSRF private-IP blocking, and a SQLite trigger-locked **SHA-256 hash-chained append-only audit log** (`POST /api/audit/verify`).
3. **KV-Cache-Preserving Agent Loop (`modesty-core`)** — Frozen per-turn system prompts, harness-side **Outer KV-Fold** (keeps the active turn verbatim while folding stale >2 KB prior tool outputs), Sovereign Workspace Scopes (`code`, `accounting`, `ops`, `personal`), parallel outer tool execution, typed zero-tree SSE streaming, and SQLite WAL + FTS5 session persistence.
4. **Active Closed-Loop RSI (`modesty-rsi`)** — Zero-PII turn telemetry (enforcing `no_rsi_export = true` on sensitive scopes like `accounting`), automatic anomaly tagging (`tir_bypass_burst`, `tir_error_retry`, `low_decode_tps`, `kv_rollback_spike`), TIR efficiency & KV cache hit scorecards, and prioritized JSONL export for offline MoE/LoRA self-improvement.
5. **MCP Plugins & Multi-Channel Gateways (`modesty-plugins`, `modesty-gateways`)** — Concurrent stdio & Streamable HTTP MCP client, hardened Axum HTTP/SSE API on `127.0.0.1:8790` with constant-time auth & `HttpOnly; Secure; SameSite=Lax` cookies, OpenAI-compatible `/v1/chat/completions`, embedded iPhone PWA (`/manifest.json`, `/sw.js`, voice STT/TTS), native iOS companion push (`/api/push/register` APNs), Telegram long-polling bot, Discord channel bot, and HMAC-SHA1-verified Twilio SMS webhook.
6. **Desktop GUI, Mobile PWA/iOS & Native TUI (`desktop/`, `modesty-gateways`, `modesty-tui`)** — Zero-build Electron desktop cockpit with **GlassOS**, **GlassOS Frost**, **Fireside**, **Obsidian**, **Matcha**, **Twilight**, **Daylight**, and **Synthwave** themes; installable iPhone PWA + native SwiftUI iOS companion (`modesty-ios`); and a native Ratatui terminal cockpit.

---

## Measured Footprint & Benchmarks

### Harness Runtime Footprint (Linux x86_64, `--release`)

| Metric | Modesty (`v0.1`) | Notes |
| --- | ---: | --- |
| **Workspace test suite** | **116+ tests** | `cargo test --offline` across all 8 Rust crates |
| **Release binary size** | **~5.3 MiB** | Single static-SQLite stripped binary (`lto = "fat"`, `panic = "abort"`, zero `regex` crates) |
| **`modesty serve` cold-to-ready** | **11.1 ms** | Binds HTTP/SSE on `:8790` + async background MCP startup |
| **`modesty serve` idle RSS** | **7.45 MiB** | Lean 2-worker Tokio runtime (**3 OS threads** total) |
| **`/api/sessions` p95 latency** | **0.29 ms** | SQLite WAL + covering indexes + `prepare_cached` |
| **`modesty audit --limit 5`** | **1.86 ms** / 6.05 MiB | Sync fast-path (0 Tokio threads, no plugin spawn) |
| **`modesty personas`** | **1.19 ms** / 4.83 MiB | Zero async runtime startup |

### End-to-End Evaluation (with Inkling-2-Mini + Basalt TIR v4)

| Benchmark | Result | Throughput / Wall Time |
| --- | --- | --- |
| **AIME 2025** (`t=14` TIR) | **93.3%** (28 / 30) | 663.1 agg tok/s |
| **HMMT 2026** (`t=14` TIR) | **72.7%** (24 / 33) | 456.1 agg tok/s |
| **LiveCodeBench** (`t=8` TIR) | **64.0%** (112 / 175) | 520.2 agg tok/s |
| **SWE-bench Lite** (SymPy subset) | **60.0%** (3 / 5) | 20.5 s mean wall time (61 TIR hops) |

---

## Architecture

```mermaid
flowchart LR
  UI["Desktop (GlassOS/Fireside/Synthwave) / iPhone PWA & iOS / TUI / Telegram / Discord / SMS"]
  GW["modesty-gateways (:8790 Axum HTTP + SSE + Auth Cookies + APNs Push + /v1/chat/completions)"]
  CORE["modesty-core (Scopes · Frozen Prompt · Outer KV-Fold · Typed SSE · SQLite WAL+FTS5)"]
  BASALT["Basalt TIR v4 Engine (kernel_merge in-GPU tools) or any OpenAI API"]
  EFF["modesty-effects (Policy · Atomic Diff · SSRF Guard · SHA-256 Chained Audit)"]
  SEC["modesty-secrets (XChaCha20-Poly1305 Vault · Zeroization · Zero-Regex Redactor)"]
  PLUG["modesty-plugins (Parallel MCP stdio + Streamable HTTP)"]
  RSI["modesty-rsi (Zero-PII Telemetry · Scope Isolation · Anomaly Tagging · JSONL Export)"]

  UI <--> GW
  GW <--> CORE
  CORE <--> BASALT
  CORE --> EFF
  CORE --> PLUG
  CORE --> RSI
  SEC -. scrubs & scopes .-> CORE
  SEC -. scrubs & scopes .-> EFF
  SEC -. injects env .-> PLUG
  SEC -. scrubs .-> RSI
```

### Workspace Crates (8 Crates + Desktop UI)

| Crate | Purpose |
| --- | --- |
| [`modesty-secrets`](crates/modesty-secrets) | XChaCha20-Poly1305 encrypted vault (`vault.enc`), Argon2id or `0600` keyfile unlock, volatile secret zeroization on drop/overwrite, scoped `secret://scope/name` resolution, single-pass zero-regex `SecretRedactor` |
| [`modesty-effects`](crates/modesty-effects) | Tiered after-effect policy (`Auto` / `Confirm` / `Deny`), hard-deny destructive patterns, SSRF private-IP blocking (`is_blocked_ip`), atomic unified-diff applier with symlink escape checks & rollback backups, SHA-256 hash-chained append-only SQLite `audit.db` |
| [`modesty-rsi`](crates/modesty-rsi) | Zero-PII trajectory store (`rsi.db`), strict `no_rsi_export` scope isolation, automatic anomaly tagging, TIR efficiency & KV hit scorecards, prioritized JSONL export, offline trainer hook |
| [`modesty-plugins`](crates/modesty-plugins) | Parallel MCP client (**stdio** + **Streamable HTTP**) loading manifests from `~/.modesty/plugins/` with scoped secret injection |
| [`modesty-core`](crates/modesty-core) | Typed SSE client (`X-Basalt-TIR: kernel_merge`), zero-regex `TirEventParser`, Sovereign Workspace Scopes, SQLite WAL+FTS5 `SessionStore`, outer KV-fold, background tasks/checkpoints/todos, built-in personas, Hindsight & Markdown memory |
| [`modesty-gateways`](crates/modesty-gateways) | Hardened Axum HTTP/SSE API (`127.0.0.1:8790`), constant-time auth & `HttpOnly; Secure; SameSite=Lax` session cookies, embedded iPhone PWA (`/manifest.json`, `/sw.js`, voice STT/TTS), APNs push registration (`/api/push/register`), Melange/Sentinels/Morning Desk/Ghost Race routes, OpenAI-compatible `/v1/models` & `/v1/chat/completions`, Telegram, Discord, and HMAC-SHA1-verified Twilio SMS gateways |
| [`modesty-tui`](crates/modesty-tui) | Native Ratatui terminal cockpit with 4 true-color themes, Model/Session pickers, Thinking cycler, collapsible GPU/TIR sidebar, multiline editor, and `y`/`a`/`n` approval modal |
| [`modesty-cli`](crates/modesty-cli) | Single `modesty` binary with lazy Tokio initialization (`tui`, `ask`, `serve`, `portable`, `status`, `secret`, `rsi`, `audit`, `plugins`, `personas`) |
| [`desktop/`](desktop) | Lightweight, zero-build Electron desktop GUI with 8 themes (GlassOS, GlassOS Frost, Fireside, Obsidian, Matcha, Twilight, Daylight, Synthwave), Scope Frame, Melange Ribbon, Morning Desk, Ghost Race, Harness Ergonomics, collapsible `ReasoningPanel`, inline HTML/SVG previews, and full harness controls |

See [ARCHITECTURE.md](ARCHITECTURE.md) for a full technical breakdown.

---

## Quickstart

### Prerequisites

- **Rust 1.80+** (`cargo`, `rustc`)
- **Node.js 20+** (only needed for the optional Electron desktop GUI in `desktop/`)
- An OpenAI-compatible or **Basalt TIR v4** backend (defaults to `http://127.0.0.1:8010/v1`)

### Build & Run the Rust Harness

```bash
git clone https://github.com/lEWFkRAD/modesty.git
cd modesty

# Run all 116+ workspace tests offline
cargo test --offline

# Build the ~5.3 MiB optimized release binary
cargo build --release

# Inspect status, models & built-in personas
./target/release/modesty personas
./target/release/modesty models
./target/release/modesty status

# Launch the native terminal cockpit
./target/release/modesty tui

# One-shot streaming CLI turn with explicit model & thinking level
./target/release/modesty --model inkling2-mini --thinking medium ask --no-plugins "Inspect crates/ and summarize the workspace."

# Start the persistent HTTP/SSE daemon + embedded iPhone PWA on port 8790
./target/release/modesty serve --bind 127.0.0.1:8790
```

### Portable Mode (a drive you can carry)

`modesty portable` builds a self-contained drive layout: a copy of the binary, a `data/` dir for sessions/vault/memory, and launchers for double-click. The brain stays home; the drive holds local state.

```bash
# Build a drive layout, baking in your tunnel URL
./target/release/modesty portable /mnt/usb/modesty --base-url https://your-tunnel.example.com/v1 --desktop

# Layout produced:
#   /mnt/usb/modesty/modesty        (binary copy)
#   /mnt/usb/modesty/data/           (sessions, vault, memory, backups)
#   /mnt/usb/modesty/run.sh          (Linux/macOS launcher)
#   /mnt/usb/modesty/run.bat         (Windows launcher)
#   /mnt/usb/modesty/modesty.desktop (icon launcher, with --desktop)
```

Plug the drive in, then double-click `run.sh`, `run.bat`, or `modesty.desktop`. The launcher sets `MODESTY_DATA_DIR` to the drive's `data/` dir and execs the binary.

Useful flags and env vars for the portable leash:

- `--data-dir <path>` / `MODESTY_DATA_DIR` — where sessions, vault, and memory live.
- `--base-url <url>` / `MODESTY_BASE_URL` — which Basalt endpoint to talk to (the tunnel).
- `MODESTY_VAULT_PASSPHRASE` — force passphrase-only vault mode instead of `master.key`.

### Configuration

Copy [`config.example.toml`](config.example.toml) to `~/.modesty/config.toml` and customize your endpoint, model, TIR mode (`kernel_merge`, `intercept`, or `off`), and policy:

```bash
mkdir -p ~/.modesty
cp config.example.toml ~/.modesty/config.toml
```

Built-in personas can be selected via `--persona <name>` or `persona = "..."` in `config.toml`:
`modesty` (default) · `coder` · `researcher` · `security-reviewer` · `accountant`.

---

## Desktop GUI, Mobile & TUI

### Desktop App (`desktop/`)

Modesty ships its own zero-build Electron UI—no bundler step, no heavy framework overhead:

```bash
cd desktop
npm install
npm start
```

Highlights:
- **8 Themes** with 1-click sidebar dots & Settings gallery: **GlassOS** (dark liquid glass), **GlassOS Frost** (airy frosted light glass), **Fireside** (warm espresso), **Obsidian** (crisp monochrome dark), **Matcha** (deep sage), **Twilight** (soft dusk), **Daylight** (warm paper), and **Synthwave** (neon minimal studio).
- **Sovereign Workspace Modules** — `scope-frame.js` (isolated scopes with visual privacy banners), `melange-ribbon.js` (hash-verified timeline recordings & provenance), `morning-desk.js` (overnight Sentinel briefs & RSI promotion queue), `ghost-race.js` (speculative branch previews), and `harness-ergonomics.js` (live background tasks, checkpoints, AskUser prompts, todos).
- **Live & Replayed `ReasoningPanel`** — Expands cleanly while thinking (with live elapsed timer and TIR hop pills), collapses when the final answer arrives, and replays saved `reasoning_content` when reopening past threads.
- **Floating Composer** — Live model selector (auto-discovered from `/v1/models`), 1-click **Thinking Level** segmented bar (`Off` / `Low` / `Med` / `High` / `Max`), Show Trace toggle, Auto-approve pill, and instant Stop/Cancel (`Esc`).
- **Inline Artifacts** — Sandboxed HTML & SVG preview cards, syntax-highlighted code blocks with Copy, and click-to-zoom image lightbox (`/preview ~/path/to/report.html`).
- **Full Harness Cockpit** — Thread search/rename/delete, `SOUL.md`/`USER.md`/`MEMORY.md` editor, Approvals queue, Active RSI scorecard & dataset exporter, Gateways manager, Vault handle manager, and SHA-256 hash-chain Audit viewer.

### iPhone PWA & Native iOS Companion

- **Embedded iPhone PWA (`GET /` on `:8790`):** Served directly from `modesty-gateways` with `/manifest.json`, `/sw.js`, `HttpOnly; Secure; SameSite=Lax` cookie authentication (`/api/auth/login`), voice STT/TTS (`/api/voice/stt`, `/api/voice/tts`), image/file attachments, and mobile-optimized SSE streaming.
- **Native iOS Companion (`modesty-ios`):** Connects to `modesty serve` over HTTPS/Bearer auth with native APNs turn-completion notifications via `POST /api/push/register`.

### Native TUI (`modesty tui`)

A responsive, keyboard-first terminal cockpit built directly into the single Rust binary:

- **4 True-Color Themes** (`/theme [fireside|obsidian|matcha|twilight]`) matching the desktop app.
- **Live Modals & Telemetry** — Interactive **Model Picker** (`Ctrl+M`), **Session Switcher** (`Ctrl+S`, with saved `reasoning_content` replay), instant **Thinking Level** cycler (`Ctrl+T`: `off` → `low` → `medium` → `high` → `max`), and collapsible **Telemetry Sidebar** (`Ctrl+B`, auto-hides on narrow terminals) showing VRAM & KV bar meters, decode tok/s, rollbacks/folds, and recent TIR hops.
- **Multiline Cursor Editor** — `Shift+Enter`/`Alt+Enter`/`Ctrl+J` for multiline prompts (auto-expands 1–5 lines), `Left`/`Right`/`Home`/`End`/`Ctrl+W`, `↑`/`↓` & `Alt+↑`/`Alt+↓` command history, `Tab` slash-command autocomplete (with live popover hints) or reasoning trace toggle, and instant `Esc`/`Ctrl+C` stream cancellation.
- **Rich Terminal Output** — Markdown headings, fenced code blocks with language headers, inline code, bold, blockquotes, live Braille spinner with elapsed timer, collapsible `▸ Thought` / `▾ Reasoning` drawer, and `y` (Approve) / `a` (Approve + Auto) / `n` (Deny) approval modal.
- **Slash Commands:** `/model` · `/think` · `/theme` · `/sessions` · `/new` · `/clear` · `/auto` · `/rsi` · `/good` · `/bad` · `/audit` · `/plugins` · `/thinking` · `/help` · `/quit`

---

## Secrets, MCP Plugins & Gateways

### Encrypted Secrets Vault

```bash
# Seal a secret (stored encrypted in ~/.modesty/vault.enc; values are never printed)
modesty secret set telegram bot_token "<TOKEN>"
modesty secret list
modesty secret rm telegram bot_token
```

### MCP Plugins

Drop a manifest TOML into `~/.modesty/plugins/<name>.toml` (see [`examples/plugins/echo-mcp/`](examples/plugins/echo-mcp)):

```toml
name = "echo-mcp"
transport = "stdio" # or "http" with url = "https://..."
command = "python3"
args = ["-u", "examples/plugins/echo-mcp/server.py"]
secret_scopes = ["demo"]

[env]
DEMO_TOKEN = "secret://demo/api_token"
```

### Active RSI Loop

```bash
modesty rsi status                 # Scorecard: TIR efficiency, KV hit %, decode tok/s, anomalies
modesty rsi export ./traces.jsonl  # Export zero-PII prioritized JSONL (bad feedback & anomalies first)
modesty rsi train                  # Dry-run trainer preview
```

---

## Security Model

Modesty enforces **hard, fail-closed safety invariants** (detailed in [SECURITY.md](SECURITY.md)):

1. **Hard-Deny Command Patterns** — Destructive shell patterns (`rm -rf /`, `mkfs`, `dd if=`, fork bombs, `shutdown`, `reboot`, plus user-defined rules) are *always* denied—even when `--auto-approve` / `--yolo` or Telegram auto-mode is active.
2. **Automatic Secret Redaction & Memory Zeroization** — `modesty-secrets` zeroizes key material and secret strings on drop/overwrite, and `SecretRedactor` scrubs all vault secrets and common credential formats (`sk-...`, `ghp_...`, `xox[baprs]-...`, `Bearer ...`, PEM private keys) across tool outputs, audit entries, RSI traces, and Hindsight retains.
3. **Tamper-Evident Append-Only Audit Log** — `~/.modesty/audit.db` installs SQLite `BEFORE UPDATE` and `BEFORE DELETE` triggers that abort any tampering attempt, chains every row with SHA-256 hashes verifiable via `POST /api/audit/verify`, and validates canonicalized paths against symlink escapes before touching disk.
4. **Hardened Gateway Auth & Webhook Verification** — Constant-time token verification (`constant_time_eq`), `HttpOnly; Secure; SameSite=Lax` session cookies, fail-closed RFC 2104 HMAC-SHA1 `X-Twilio-Signature` validation (`503` if unconfigured, `403` on invalid signature), and SSRF private-IP blocking (`is_blocked_ip`) on outbound fetches.
5. **Zero PII Contamination & Zero Silent Disk Mutation** — Scopes with `no_rsi_export = true` (e.g., `accounting`) never write to `rsi.db` training exports, and Background Sentinels / Co-Evolution Router never mutate host files or restart services without explicit user approval.

---

## Contributing & License

Contributions are welcome! Please read [CONTRIBUTING.md](CONTRIBUTING.md), [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md), and [SECURITY.md](SECURITY.md) before opening a pull request.

Licensed under the [MIT License](LICENSE).
