<p align="center">
  <img src="docs/assets/modesty-hero.jpg" alt="Modesty — Sovereign Agent Harness · M-01" width="100%" />
</p>

<p align="center">
  <strong>A sovereign, single-binary Rust agent harness for the Barbatos inference engine (native TIR), multi-agent fleets, live Build Watch telemetry, durable jobs, peer messaging, and RSI telemetry.</strong>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Rust-10_Crates-26262A?style=flat-square&logo=rust&logoColor=E9E6DD&labelColor=1B1B1F" alt="Rust 10 Crates" />
  <img src="https://img.shields.io/badge/Tests-333_Passing-3FBDB6?style=flat-square&labelColor=1B1B1F" alt="333 Passing Tests" />
  <img src="https://img.shields.io/badge/Engine-Barbatos_TIR_%2B_OpenAI-FF6556?style=flat-square&labelColor=1B1B1F" alt="Barbatos TIR + OpenAI" />
  <img src="https://img.shields.io/badge/Clients-Desktop_%C2%B7_TUI_%C2%B7_iOS_%C2%B7_Android_Port_%C2%B7_PWA-26262A?style=flat-square&labelColor=1B1B1F" alt="Desktop, TUI, iOS, Android Port, PWA" />
  <img src="https://img.shields.io/badge/License-MIT-82868B?style=flat-square&labelColor=1B1B1F" alt="MIT License" />
</p>

<p align="center">
  <a href="#why-modesty">Why Modesty</a> •
  <a href="#subagents-build-watch--modular-cockpit">Subagents &amp; Build Watch</a> •
  <a href="#tailscale-hosted-sites">Tailscale Sites</a> •
  <a href="#benchmarks--footprint">Benchmarks</a> •
  <a href="#architecture">Architecture</a> •
  <a href="#quickstart">Quickstart</a> •
  <a href="#desktop-tui-ios--android">Desktop, TUI, iOS &amp; Android</a> •
  <a href="#security-model">Security</a>
</p>

---

> **Canonical repository:** Gitea (`git.onyxisystems.com/modesty/modesty`) is the source of truth for this project. The GitHub mirror is not guaranteed to match Gitea main.

## Why Modesty?

Modern agent frameworks ship 100+ MB Python or Node runtimes that shuttle every `ls`, `grep`, `cat`, and unit test across slow HTTP round-trips—thrashing the model's KV cache, burning seconds per hop, and exposing raw secrets alongside untrusted tool output.

**Modesty flips that architecture inside out.**

When paired with [Barbatos](https://github.com/lEWFkRAD/barbatos) (our native Rust Looped-MoE inference engine with native `kernel_merge` Tool-Integrated Reasoning; it runs the Qwen4-35B-A3B pack standalone in production), the cognitive read/search/calc/shadow-test inner loop runs *inside the GPU decode pass* in sub-millisecond hops. Modesty is the **thin, auditable Rust outer membrane** around Barbatos—and works seamlessly with any OpenAI-compatible chat completions endpoint when TIR is off.

Modesty owns the seven things an LLM engine should never do directly:

1. **Encrypted Secrets (`modesty-secrets`)** — XChaCha20-Poly1305 vault (`~/.modesty/vault.enc`) with volatile memory zeroization on drop/overwrite, scoped `secret://scope/name` handles, and a zero-regex single-pass `SecretRedactor` that scrubs credentials before anything hits the model, logs, or UI.
2. **Tiered After-Effects & Tamper-Evident Audit (`modesty-effects`)** — Policy-gated workspace mutations (`edit_file`, `write_file`, `apply_verified_diff`, `terminal`, `self_rebuild`) with symlink-escape protection, automatic rollback backups, hard-deny destructive command filters, SSRF private-IP blocking, and a SQLite trigger-locked **SHA-256 hash-chained append-only audit log** (`POST /api/audit/verify`).
3. **KV-Cache-Preserving Agent Loop, Subagents & Durable Jobs (`modesty-core`)** — Frozen per-turn system prompts, harness-side **Outer KV-Fold**, Sovereign Workspace Scopes (`code`, `accounting`, `ops`, `personal`), native **Subagent Delegation** (`spawn` / `wait` / `list` / `inspect` / `steer` / `pause` / `resume` / `stop` / `kill`) with SQLite `subagent_runs` persistence & live SSE delta streaming, crash-resumable **Durable Long-Running Jobs** (`jobs.db`) with fenced leases & phase narratives, **Parallel Tool-Call Batches** (wave scheduler with grouped TIR batch UI, MOD-76), and SQLite WAL + FTS5 session storage. (The jobs engine is built and chaos-tested; wiring a job tool into the live gateway turn loop is not yet enabled.)
4. **RSI Telemetry & Export (`modesty-rsi`)** — Zero-PII turn telemetry (enforcing `no_rsi_export = true` on sensitive scopes like `accounting`), automatic anomaly tagging (`tir_bypass_burst`, `tir_error_retry`, `low_decode_tps`, `kv_rollback_spike`), TIR efficiency & KV hit scorecards, and prioritized JSONL export for offline MoE/LoRA self-improvement. (The telemetry and export path is what runs today; the promotion gates for closing the self-improvement loop are parked.)
5. **MCP Plugins, Provider Presets, Peer Messaging, Preview Panels & Multi-Channel Gateways (`modesty-plugins`, `modesty-gateways`, `modesty-peer`, `modesty-relay`)** — Parallel stdio & Streamable HTTP MCP client, native **Gemini provider preset** (`gemini/...` shorthand routing, per-model reasoning-effort clamping, vault secret resolution, thought-signature round-tripping, MOD-50), end-to-end encrypted **peer-to-peer agent messaging** (`modesty-peer`) over a zero-knowledge mailbox **relay** (`modesty-relay`, live at relay.onyxisystems.com), hardened Axum HTTP/SSE daemon on `127.0.0.1:8790`, OpenAI-compatible `/v1/chat/completions`, authenticated reverse proxy & auto-discovery for **Promarchus Build Watch** (`/api/preview-panels`, `/api/build-watch/*`), Artifact Library (`/api/artifacts`), embedded iPhone PWA, native APNs push, Telegram, Discord, and HMAC-SHA1-verified Twilio SMS.
6. **Sovereign Cockpit Across Every Surface (`desktop/`, `modesty-tui`, `modesty-mobile`)** — Designed around the **Variation 6 "Modular Rack & Circuit Grid"** industrial design system (Charcoal anodized panels, Coral `#FF6556`, LED Teal `#3FBDB6`, Chakra Petch typography) across a zero-build Electron Desktop GUI, a native Ratatui TUI, an embedded iPhone PWA, and a native SwiftUI + Rust UniFFI iOS/iPadOS/watchOS/CarPlay app.
7. **Portable Leash (`modesty portable`)** — Stamp a self-contained USB drive with the binary, encrypted local `data/` directory, and desktop launchers so your workspace travels with you while your inference rig stays home.

---

## Subagents, Build Watch & Modular Cockpit

<p align="center">
  <img src="docs/assets/modesty-rack-strip.jpg" alt="Modesty Modular Rack — Subagents, M-01 Core, and Build Watch" width="100%" />
</p>

### Native Subagent Fleet (Humans & Agents)
Delegate parallel research, verification, and implementation tasks with full live visibility and mid-flight steering—strictly scoped to the session that spawned them:
- **Full Agent Tooling:** `subagent` supports `spawn`, `wait` (single or `all`), `list`, `inspect`, `steer` (with optional `interrupt`), `pause`, `resume`, `stop`, and `kill`, with per-agent `model`, `thinking_level`, `tools` whitelist, `cwd`, and `context`.
- **Live Background Watching:** Watch any subagent's live reasoning trace, streaming tokens, and tool calls side-by-side without leaving your main conversation—in the Desktop `#split-inspector` pane, the full Fleet modal (`Ctrl+Shift+A`), the TUI Subagent Cockpit (`Ctrl+F` / `/agents` / `/spawn` / `/steer`), or iOS/iPadOS split view.
- **Session-Scoped & Persistent:** Backed by `subagent_runs` in `sessions.db` with rolling live buffers and zero cross-session bleed when starting a new thread.

### Promarchus Build Watch Preview Panel Plugin
Modesty natively embeds **Promarchus Build Watch** as a first-class, authenticated preview panel plugin inside Desktop (`#split-inspector` → **Build Watch** tab or `Ctrl+Shift+W`) and iOS (`...` → **Build Watch**):
- **Unified Telemetry:** Tails `~/.modesty/sessions.db` (`sessions`, `messages`, and `subagent_runs`) directly alongside Hermes sessions, rendering live multi-lane subagent timelines, diff/file activity, and 11 interactive views (`Overview`, `3D Deck`, `Timeline`, `Artifacts`, `Changes`, `Diff`, `Web Preview`, `Search`, and more).
- **Zero-Friction Authenticated Proxy:** `modesty serve` exposes `/api/preview-panels`, `POST /api/build-watch-start` (1-click on-demand launcher), and `/api/build-watch/*` (authenticated reverse proxy supporting Bearer tokens, `HttpOnly` session cookies, and custom manifests in `~/.modesty/preview-panels/*.json`).
- **Auto-Sync with Active Thread:** Switching sessions in Modesty automatically syncs the Build Watch pane to that thread via `postMessage`.

---

## Tailscale Hosted Sites

<p align="center">
  <img src="docs/assets/modesty-tailscale-sites-hero.jpg" alt="Modesty M-01 — Tailscale Sites" width="100%" />
</p>

Publish static dashboards, HTML bundles, and supervised local web apps directly onto your tailnet over `tailscale serve`—then browse, preview, and manage them across every Modesty surface:

- **Instant HTTPS Hosting (`tailscale_site` tool, `/api/sites`, `modesty sites`):** Auto-allocates dedicated HTTPS ports (`:8500–8599`) by default (with optional custom ports or `/sites/<slug>` subpaths), stays tailnet-private unless public Funnel is explicitly confirmed, and logs every mutation to the tamper-evident audit chain.
- **Process Supervision & Live Discovery:** Optionally supervises local dev servers (`command`, `cwd`, `auto_start`) with crash backoff, process-group cleanup, and secret-redacted logs—while auto-discovering existing `tailscale serve` routes on the host and letting you pin remote tailnet sites.
- **Native Viewing Across Every App:** Open and inspect hosted sites directly inside Desktop (`Ctrl+Shift+S`, responsive preview & Dock-to-Inspector), native iOS (`WKWebView`), native Android (`WebView`), embedded PWA (`#sites-sheet`), and native TUI (`/sites`).

---

## Benchmarks & Footprint

### Harness Runtime Footprint (Linux x86_64, `--release`)

| Metric | Modesty (`v0.1`) | Notes |
| --- | ---: | --- |
| **Workspace test suite** | **333 tests** | `cargo test --workspace` verified on main `05f3d26`, 2026-12-07 (333 passed, `0` failures) across all 10 Rust crates |
| **Release binary size** | **12.6 MB** (Linux x86_64) | v0.1.0 release assets: Linux x86_64 12.6 MB, macOS ARM64 11.3 MB, Windows x64 16.3 MB. Single static-SQLite stripped binary (`lto = "fat"`, `panic = "abort"`, zero `regex` crates) with full TUI, Gateways, Subagents, Durable Jobs, PWA & Build Watch proxy |
| **`modesty serve` cold-to-ready** | **11.1 ms** | Binds HTTP/SSE on `:8790` + async background MCP startup |
| **`modesty serve` idle RSS** | **7.45 MiB** | Lean 2-worker Tokio runtime (**3 OS threads** total) |
| **`/api/sessions` p95 latency** | **0.29 ms** | SQLite WAL + covering indexes + `prepare_cached` |
| **`modesty audit --limit 5`** | **1.86 ms** / 6.05 MiB | Sync fast-path (0 Tokio threads, no plugin spawn) |
| **`modesty personas`** | **1.19 ms** / 4.83 MiB | Zero async runtime startup |

### Historical End-to-End Evaluation (with Inkling-2-Mini + Native TIR)

These results predate the current default model. The shipped default is now `qwen4-35b-a3b` (see `config.example.toml`); Inkling is not loaded in the current stack, and no equivalent Qwen4 evaluation set has been published in this README yet.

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
  UI["Desktop (Rack V6 + 13 Themes) / Native iOS & Watch / TUI / PWA / Telegram / Discord / SMS"]
  GW["modesty-gateways (:8790 Axum HTTP + SSE + Subagent SSE + /api/build-watch/* Proxy + APNs)"]
  CORE["modesty-core (Scopes · Subagent Fleet · Durable Jobs · Outer KV-Fold · SQLite WAL+FTS5)"]
  BARBATOS["Barbatos Engine (Looped-MoE · Native TIR · Qwen4 standalone in production) or any OpenAI API"]
  BW["Promarchus Build Watch (sessions.db + subagent_runs · 11 Live Telemetry & Preview Plugins)"]
  EFF["modesty-effects (Policy · Atomic Diff · SSRF Guard · SHA-256 Chained Audit)"]
  SEC["modesty-secrets (XChaCha20-Poly1305 Vault · Zeroization · Zero-Regex Redactor)"]
  PLUG["modesty-plugins (Parallel MCP stdio + Streamable HTTP)"]
  RSI["modesty-rsi (Zero-PII Telemetry · Scope Isolation · Anomaly Tagging · JSONL Export)"]
  PEER["modesty-peer (E2E-Encrypted Peer Messaging Primitives + Local Store)"]
  RELAY["modesty-relay (Zero-Knowledge HTTP/SSE Mailbox Relay · relay.onyxisystems.com)"]

  UI <--> GW
  GW <--> CORE
  GW <--> BW
  CORE <--> BARBATOS
  CORE --> EFF
  CORE --> PLUG
  CORE --> RSI
  CORE --> PEER
  PEER <--> RELAY
  SEC -. scrubs & scopes .-> CORE
  SEC -. scrubs & scopes .-> EFF
  SEC -. injects env .-> PLUG
  SEC -. scrubs .-> RSI
```

### Workspace Crates (10 Rust Crates + Desktop UI)

| Crate | Purpose |
| --- | --- |
| [`modesty-secrets`](crates/modesty-secrets) | XChaCha20-Poly1305 encrypted vault (`vault.enc`), Argon2id or `0600` keyfile unlock, volatile secret zeroization on drop/overwrite, scoped `secret://scope/name` resolution, single-pass zero-regex `SecretRedactor` |
| [`modesty-effects`](crates/modesty-effects) | Tiered after-effect policy (`Auto` / `Confirm` / `Deny`), hard-deny destructive patterns, SSRF private-IP blocking (`is_blocked_ip`), atomic unified-diff applier with symlink escape checks & rollback backups, SHA-256 hash-chained append-only SQLite `audit.db` |
| [`modesty-rsi`](crates/modesty-rsi) | Zero-PII trajectory store (`rsi.db`), strict `no_rsi_export` scope isolation, automatic anomaly tagging, TIR efficiency & KV hit scorecards, prioritized JSONL export, offline trainer hook |
| [`modesty-plugins`](crates/modesty-plugins) | Parallel MCP client (**stdio** + **Streamable HTTP**) loading manifests from `~/.modesty/plugins/` with scoped secret injection |
| [`modesty-core`](crates/modesty-core) | Typed SSE client (Barbatos native TIR `kernel_merge` + OpenAI-compatible), zero-regex `TirEventParser`, Sovereign Workspace Scopes, native **Subagent Fleet** (`subagent_runs` + live SSE fan-out + mid-flight steering), parallel tool-call batches (wave scheduler + grouped TIR batch UI), crash-resumable **Durable Jobs** (`jobs.db`), SQLite WAL+FTS5 `SessionStore`, outer KV-fold, built-in personas, Hindsight & Markdown memory |
| [`modesty-gateways`](crates/modesty-gateways) | Hardened Axum HTTP/SSE API (`127.0.0.1:8790`), constant-time auth & `HttpOnly; Secure; SameSite=Lax` cookies, `/api/subagents/*`, `/api/jobs/*`, `/api/artifacts/*`, `/api/preview-panels`, authenticated `/api/build-watch/*` reverse proxy & on-demand launcher, embedded iPhone PWA, APNs push (`/api/push/register`), Melange/Sentinels/Morning Desk/Ghost Race routes, OpenAI-compatible `/v1/models` & `/v1/chat/completions`, Telegram, Discord, and Twilio SMS |
| [`modesty-tui`](crates/modesty-tui) | Native Ratatui terminal cockpit with **Variation 6 Rack** default theme + 4 additional palettes, `Ctrl+F` Subagent Fleet cockpit, Model/Session pickers, Thinking cycler, collapsible GPU/TIR sidebar, multiline editor, and `y`/`a`/`n` approval modal |
| [`modesty-cli`](crates/modesty-cli) | Single `modesty` binary with lazy Tokio initialization (`tui`, `ask`, `serve`, `portable`, `status`, `secret`, `rsi`, `audit`, `plugins`, `personas`) |
| [`modesty-peer`](crates/modesty-peer) | End-to-end encrypted peer-to-peer agent messaging primitives (contact cards, P-256 crypto, envelopes) and local SQLite store (see [`docs/peer-messaging-spec.md`](docs/peer-messaging-spec.md)) |
| [`modesty-relay`](crates/modesty-relay) | Zero-knowledge HTTP/SSE mailbox relay for peer-to-peer messaging; the relay service runs live at relay.onyxisystems.com |
| [`desktop/`](desktop) | Lightweight, zero-build Electron desktop GUI with **13 themes** (Variation 6 **Rack** default), Multi-Pane Split Chat, session-scoped Subagent rail & `#split-inspector` live background watcher, embedded **Build Watch** preview tab (`Ctrl+Shift+W`), Durable Jobs, Artifact Library, Scope Frame, Melange Ribbon, Morning Desk, Ghost Race, and full harness controls |

See [ARCHITECTURE.md](ARCHITECTURE.md) and [desktop/BRAND.md](desktop/BRAND.md) for deeper technical and visual design specs.

---

## Quickstart

### Prerequisites

- **Rust 1.80+** (`cargo`, `rustc`)
- **Node.js 20+** (only needed for the optional Electron desktop GUI in `desktop/`)
- A **[Barbatos](https://github.com/lEWFkRAD/barbatos)** or OpenAI-compatible backend (defaults to `http://127.0.0.1:8010/v1`)

### Build & Run the Rust Harness

```bash
git clone https://github.com/lEWFkRAD/modesty.git
cd modesty

# Run all 333 workspace tests (verified on main, 2026-12-07)
cargo test --offline

# Build the optimized single-binary release
cargo build --release

# Inspect status, models & built-in personas
./target/release/modesty personas
./target/release/modesty models
./target/release/modesty status

# Launch the native terminal cockpit
./target/release/modesty tui

# One-shot streaming CLI turn with explicit model & thinking level
./target/release/modesty --model qwen4-35b-a3b --thinking medium ask --no-plugins "Inspect crates/ and summarize the workspace."

# Start the persistent HTTP/SSE daemon + embedded iPhone PWA + Build Watch proxy on port 8790
./target/release/modesty serve --bind 127.0.0.1:8790
```

### Portable Mode (A Drive You Can Carry)

`modesty portable` builds a self-contained drive layout: a copy of the binary, a `data/` dir for sessions/vault/memory, and double-click launchers. The brain stays home; the drive holds local state.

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

Useful flags and env vars for the portable leash:
- `--data-dir <path>` / `MODESTY_DATA_DIR` — where sessions, vault, and memory live.
- `--base-url <url>` / `MODESTY_BASE_URL` — which Barbatos / OpenAI endpoint to talk to.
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

## Desktop, TUI, iOS & Android

### Desktop App (`desktop/`)

Modesty ships a zero-build Electron desktop cockpit—no bundler step, instant startup:

```bash
cd desktop
npm install
npm start
```

Highlights:
- **13 Themes** led by **Rack (Modesty V6)** (matte anodized charcoal, `#FF6556` coral, `#3FBDB6` LED teal, Chakra Petch) alongside **Nocturne**, **Paper**, **Instrument**, **OLED**, **Fireside**, **Obsidian**, **GlassOS**, **GlassOS Frost**, **Matcha**, **Twilight**, **Daylight**, and **Synthwave**.
- **Session-Scoped Subagent Rail & Live Watcher** — Sleek inline Rack task rows inside assistant turns, a slim centered composer rail strictly scoped to the active session, side-by-side live reasoning/content streaming inside `#split-inspector`, and a full Fleet manager (`Ctrl+Shift+A`) to spawn, steer, pause, resume, or stop subagents.
- **Embedded Build Watch Preview Panel (`Ctrl+Shift+W`)** — Live Promarchus Build Watch tab inside `#split-inspector` with view switcher pills (`Overview`, `3D Deck`, `Timeline`, `Artifacts`, `Changes`, `Diff`, `Web`), Sync Thread toggle, and 1-click on-demand server start.
- **Multi-Pane Split Chat & Omnibox (`Ctrl+K`)** — Run parallel sessions side-by-side, jump to any thread/command/subagent/preview view instantly via the Omnibox.
- **Sovereign Workspace Modules** — `scope-frame.js` (isolated scopes with visual privacy banners), `melange-ribbon.js` (hash-verified timeline recordings & provenance), `morning-desk.js` (overnight Sentinel briefs & RSI promotion queue), `ghost-race.js` (speculative branch previews), `jobs-panel.js` (durable background jobs), `artifacts-panel.js` (Artifact Library), and `harness-ergonomics.js` (checkpoints, AskUser prompts, todos).
- **Live & Replayed `ReasoningPanel`** — Expands cleanly while thinking (live elapsed timer & TIR hop pills), collapses when the final answer arrives, and replays saved `reasoning_content` on reopened threads.

### Native TUI (`modesty tui`)

A responsive, keyboard-first terminal cockpit compiled directly into the single Rust binary:

- **Variation 6 Rack Default Theme** + `/theme` palette switching.
- **Subagent Fleet Cockpit (`Ctrl+F` / `/agents`)** — Master-detail live view of subagents with live reasoning/output streaming, `/spawn`, `/steer`, pause/resume/kill controls, top bar & sidebar fleet badges, and inline `SubagentProgress` chips.
- **Live Modals & Telemetry** — Model Picker (`Ctrl+M`), Session Switcher (`Ctrl+S`), Thinking Level cycler (`Ctrl+T`: `off` → `low` → `medium` → `high` → `max`), collapsible GPU/TIR Telemetry Sidebar (`Ctrl+B`), Scope/Sentinel/Morning Desk modals, and `y`/`a`/`n` approval modal.
- **Multiline Cursor Editor** — `Shift+Enter`/`Alt+Enter`/`Ctrl+J` multiline prompts, `↑`/`↓` history, `Tab` slash-command autocomplete or trace toggle, and `Esc`/`Ctrl+C` cancellation.
- **Slash Commands:** `/agents` · `/spawn` · `/steer` · `/model` · `/think` · `/theme` · `/sessions` · `/new` · `/clear` · `/auto` · `/rsi` · `/good` · `/bad` · `/audit` · `/plugins` · `/thinking` · `/help` · `/quit`

### Native iOS / iPadOS / watchOS Companion & Embedded PWA

- **Native iOS App ([`modesty-mobile`](https://git.onyxisystems.com/modesty/modesty-mobile)):** Native SwiftUI + shared Rust UniFFI (`client-core`) companion with Variation 6 branding, iPad side-by-side Subagent Live Watcher, embedded Build Watch sheet, Dual Split Chat, Durable Jobs, Voice Calls, Live Activities / Dynamic Island, Apple Watch & CarPlay support, **Peers** peer messaging over the live relay, and APNs turn-completion push notifications. Build 197 (Peers + Watch Brain Dump) is in TestFlight.
- **Android App (port in progress, same `modesty-mobile` repo):** A true port of the iOS app is under way on the `jeff/android-full-parity` branch (PR #3). It is not merged and is not yet at full parity with iOS. The Google Play listing is ready to send for review and has not been sent; the app remains a draft with the internal test release live.
- **Embedded iPhone PWA (`GET /` on `:8790`):** Served directly from `modesty-gateways` with `/manifest.json`, `/sw.js`, `HttpOnly; Secure; SameSite=Lax` cookie auth, voice STT/TTS, image/file attachments, and mobile SSE streaming.

---

## Secrets, MCP Plugins & RSI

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

### RSI Telemetry & Export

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
4. **Hardened Gateway Auth & Webhook Verification** — Constant-time token verification (`constant_time_eq`), `HttpOnly; Secure; SameSite=Lax` session cookies, token-stripping authenticated reverse proxy for preview panels, fail-closed RFC 2104 HMAC-SHA1 `X-Twilio-Signature` validation (`503` if unconfigured, `403` on invalid signature), and SSRF private-IP blocking (`is_blocked_ip`) on outbound fetches.
5. **Zero PII Contamination & Zero Silent Disk Mutation** — Scopes with `no_rsi_export = true` (e.g., `accounting`) never write to `rsi.db` training exports, and Background Sentinels / Co-Evolution Router never mutate host files or restart services without explicit user approval.

---

## In Development

- **`modesty-agy-mcp`** (MOD-51): a single-file Rust MCP stdio plugin that delegates to the `agy` CLI. PR #36 is open and not merged, so it is not part of the shipped harness yet.

## Contributing & License

Contributions are welcome! Please read [CONTRIBUTING.md](CONTRIBUTING.md), [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md), and [SECURITY.md](SECURITY.md) before opening a pull request.

## Credits

- **Modesty**: built by Jeffrey A. Watts of Onyx Intelligence Systems LLC, with Nicho and Glizzy.
- **Barbatos**: the Onyx native-TIR inference engine Modesty runs on, built by Jeffrey A. Watts.
- **TurboFit**: adaptive local-inference runtime and Hermes Agent provider by Christopher Hardwick (SouthpawIN); Jeffrey A. Watts is a contributor.

Licensed under the [MIT License](LICENSE).

## Beta Testing

Want to try Modesty before it's fully polished? Here's how:

### Quick Install (Linux x86_64, macOS Apple Silicon)

No macOS Intel prebuilt ships in v0.1.0; Intel Mac users build from source (below).

```bash
curl -fsSL https://raw.githubusercontent.com/lEWFkRAD/modesty/v0.1.0/install.sh | bash
```

This downloads the prebuilt binary to `~/.local/bin/modesty`. Make sure that directory is in your PATH.

### Windows

Download `modesty-Windows-X64.exe` from the [releases page](https://github.com/lEWFkRAD/modesty/releases/tag/v0.1.0) and run it. No toolchain required. The Windows set is complete on main and tagged v0.1.0, and the same installer is published as the Gitea v0.1.0 release asset.

### Build from Source

Prefer to build yourself?

```bash
git clone https://github.com/lEWFkRAD/modesty.git
cd modesty
cargo build --release
./target/release/modesty --version
```

### What You Get

- **Single Rust binary** (v0.1.0 assets: 12.6 MB Linux x86_64, 11.3 MB macOS ARM64, 16.3 MB Windows x64) — no Python/Node runtime required for the core harness
- **Desktop GUI** (Electron), **native TUI**, **iOS companion app**, and an **Android port in progress**
- **Durable long-running jobs** with crash-resumable state
- **Subagent fleet delegation** — spawn parallel specialists
- **MCP plugins**, encrypted secrets vault, Build Watch telemetry

### Feedback

Found a bug? Have a feature request? Open an issue at https://github.com/lEWFkRAD/modesty/issues

We're actively iterating. Your feedback shapes what comes next.
