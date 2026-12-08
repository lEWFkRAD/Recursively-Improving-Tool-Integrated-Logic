# Modesty v0.1.0 Public Beta — Release Packet

Prepared: 2026-12-07
Owner: Jeffrey A. Watts (Onyx Intelligence Systems LLC)
Repo: `https://github.com/lEWFkRAD/modesty`
Release: `https://github.com/lEWFkRAD/modesty/releases/tag/v0.1.0`

---

## 1. Branding (Variation 6 / M-01 "Modular Rack & Circuit Grid")

Everything public-facing uses the M-01 hardware design language already shipped in Desktop, TUI, and README assets (`docs/assets/modesty-hero.jpg`, `docs/assets/modesty-rack-strip.jpg`, `docs/assets/modesty-social-preview.png`).

### Visual Identity
- **Aesthetic:** Anodized charcoal rack unit. Industrial precision, not sci-fi neon, not corporate SaaS gloss. Tactile switches, clean telemetry, zero bloat.
- **Palette:**
  - Charcoal N-01 (`#26262A` base, `#1B1B1F` deep, `#2E2E33` raised panel)
  - Steel Gray S-02 (`#82868B` muted metal / labels)
  - Off-White W-03 (`#E9E6DD` primary ink)
  - Coral Orange C-04 (`#FF6556` primary action / live indicator)
  - LED Teal T-05 (`#3FBDB6` verified / healthy / telemetry)
- **Display Font:** Chakra Petch (Medium / SemiBold / Bold, SIL OFL 1.1) for wordmark, headings, and status tags. Monospace for metrics, commands, and paths.
- **Assets Ready:**
  - `docs/assets/modesty-hero.jpg` (README hero, blog header)
  - `docs/assets/modesty-social-preview.png` (GitHub social preview, X/Reddit/HN OG card)
  - `docs/assets/modesty-rack-strip.jpg` (feature divider / thread visual)
  - `desktop/icon.png` (1024x1024 V6 master mark), `icon.ico`, `icon.icns`
- **Hard Guardrail:** No "MAGI" branding anywhere. Keep attribution clean: Modesty and Barbatos by Jeffrey A. Watts (Onyx Intelligence Systems LLC), with Nicho and Glizzy on Modesty; TurboFit credited to Christopher Hardwick (SouthpawIN).

### Positioning & Tagline Options
- **Primary one-liner:** One 13 MB Rust binary. Encrypted vault, tamper-evident audit log, durable jobs, and any OpenAI-compatible or local LLM backend.
- **Short tagline (bio / badge):** The local-first Rust agent harness built like rack hardware.
- **Technical hook:** Stop shipping 150 MB Python runtimes to wrap an API call. Modesty boots in ~11 ms, idles under 8 MB RAM, and keeps your secrets out of the model context.

---

## 2. Voice & Writing Rules

Public copy should sound like the builder, not a marketing agency.

### Tone
- **Grounded, technical, calm, direct.** Show numbers, real binary sizes, and honest limits.
- **Proof over adjectives.** Say "12.6 MB Linux binary, 265 workspace tests passing, boots in 11 ms" instead of "blazing-fast revolutionary next-gen agentic platform."
- **Honest about beta status.** State clearly what works today (CLI, TUI, HTTP/SSE daemon, Desktop GUI, MCP plugins, durable jobs, subagents, OpenAI-compatible endpoints) and what is still rough (macOS Intel needs source build, desktop app is zero-build Electron from source for now, iOS companion is on TestFlight / private build, native TIR requires Barbatos).
- **Plain declarative sentences.** No em dashes, no buzzword stacks, no three-item poster slogans, no hype emojis.

### Words to Use vs. Avoid
- **Use:** single binary, local-first, encrypted vault, hash-chained audit log, durable jobs, OpenAI-compatible, Barbatos, MIT licensed, prebuilt binary, beta.
- **Avoid:** game-changer, revolutionary, seamless, unlock, supercharge, enterprise-grade (unless citing the actual Windows firm deploy kit), AI-powered, next-gen.

---

## 3. Ready-to-Use Launch Copy

### A. Show HN Post
**Title:** `Show HN: Modesty – A 13 MB Rust agent harness with an encrypted vault and durable jobs`

**Body:**
> Hi HN,
>
> I built Modesty (MIT) because I got tired of running 150+ MB Python and Node agent frameworks just to orchestrate tools, keep secrets out of prompts, and survive a crash mid-task.
>
> Modesty is a single static-SQLite Rust binary (~12.6 MB on Linux, 11.3 MB on Apple Silicon, 16.3 MB on Windows) that talks to any OpenAI-compatible endpoint (Ollama, llama.cpp, vLLM, OpenRouter, or our own local inference engine, Barbatos).
>
> What is in the v0.1.0 public beta:
> - Encrypted secrets vault (XChaCha20-Poly1305) with scoped `secret://scope/name` handles and single-pass redaction before anything touches logs, UI, or the model.
> - Policy-gated workspace effects (edit, diff, shell) with symlink-escape checks, automatic backups, hard-deny command filters, and a SQLite trigger-locked SHA-256 hash-chained audit log.
> - Native TUI (`modesty tui`), persistent HTTP/SSE daemon (`modesty serve`), subagent delegation, and crash-resumable durable jobs (`jobs.db`).
> - Parallel MCP plugin support (stdio and Streamable HTTP) and a portable USB mode (`modesty portable`).
> - Optional zero-build Electron desktop cockpit in `desktop/`.
>
> Quick install (Linux x86_64 / macOS ARM64):
> `curl -fsSL https://raw.githubusercontent.com/lEWFkRAD/modesty/v0.1.0/install.sh | bash`
>
> Windows x64 binary is attached directly to the release.
>
> Repo: https://github.com/lEWFkRAD/modesty
> Release: https://github.com/lEWFkRAD/modesty/releases/tag/v0.1.0
>
> Honest caveats: this is v0.1.0 beta. macOS Intel users still need to compile from source, the desktop GUI runs via Electron from the repo rather than a signed installer yet, and the native GPU TIR loop requires Barbatos (though standard OpenAI-compatible tool calling works out of the box with any backend).
>
> Looking for real-world breakages, rough onboarding edges, and feedback on the policy/vault ergonomics. Happy to answer questions about the architecture.

### B. Reddit (r/LocalLLaMA & r/rust)
**r/LocalLLaMA Title:** `Modesty v0.1.0 Public Beta: 13 MB single-binary Rust agent harness (encrypted vault, durable jobs, TUI + Desktop, works with any OpenAI-compatible local server)`

**r/rust Title:** `Modesty v0.1.0 (MIT): 8-crate single-binary Rust AI agent harness (11 ms startup, <8 MB idle RSS, XChaCha20 vault, SQLite hash-chained audit log)`

**Body:**
> Releasing the first public beta of Modesty, an open-source (MIT) Rust agent harness we have been dogfooding daily on Linux and Windows.
>
> Prebuilt binaries are up for Linux x86_64 (12.6 MB), macOS Apple Silicon (11.3 MB), and Windows x64 (16.3 MB). No Python or Node runtime required for the core CLI, TUI, or daemon.
>
> Highlights:
> - Works with any OpenAI-compatible endpoint (llama.cpp, vLLM, Ollama, Barbatos, cloud APIs).
> - Encrypted secrets vault (`~/.modesty/vault.enc`, XChaCha20-Poly1305) with automatic redaction so raw keys stay out of prompts and logs.
> - Policy-gated file edits and shell commands with automatic backups and a tamper-evident SHA-256 hash-chained SQLite audit log.
> - Native Ratatui TUI, persistent HTTP/SSE daemon, MCP plugin client, subagent spawning, and crash-resumable durable jobs.
> - Optional Electron desktop app (`desktop/`) themed like a charcoal modular rack.
>
> Install on Linux / Apple Silicon:
> `curl -fsSL https://raw.githubusercontent.com/lEWFkRAD/modesty/v0.1.0/install.sh | bash`
>
> Windows binary and release notes: https://github.com/lEWFkRAD/modesty/releases/tag/v0.1.0
>
> What we want from beta testers: try pointing it at your local model server, run `modesty tui`, break the config or MCP setup, and open an issue with what tripped you up.

### C. X / Social Launch Thread (4 posts)
1. **Hook (attach `modesty-social-preview.png`):**
   Modesty v0.1.0 public beta is live (MIT).
   One 13 MB Rust binary for local and OpenAI-compatible AI agents.
   Encrypted secrets vault. Tamper-evident audit log. Native TUI, Desktop UI, MCP plugins, subagents, durable jobs.
   Prebuilt binaries for Linux, Apple Silicon, and Windows:
   https://github.com/lEWFkRAD/modesty/releases/tag/v0.1.0
2. **Footprint (attach `modesty-rack-strip.jpg`):**
   Why Rust? Most agent stacks ship 150+ MB Python/Node runtimes to wrap HTTP calls.
   Modesty compiles to a single static-SQLite binary (~12.6 MB on Linux), boots `modesty serve` in ~11 ms, idles under 8 MB RAM, and runs 265 workspace tests offline.
3. **Security:**
   Your model should never see raw API keys.
   Modesty stores secrets in an XChaCha20-Poly1305 vault, passes scoped handles, redacts output in a single pass, and logs every file edit and command into a SHA-256 hash-chained SQLite audit log.
4. **Call to testers:**
   One-line install for Linux and Apple Silicon:
   `curl -fsSL https://raw.githubusercontent.com/lEWFkRAD/modesty/v0.1.0/install.sh | bash`
   Windows x64 .exe is on the release page. Point it at llama.cpp, Ollama, vLLM, or Barbatos and tell us what breaks: https://github.com/lEWFkRAD/modesty/issues

### D. Direct DM / Discord Invite (Warm, Low-Pressure)
> Hey, we just put out the v0.1.0 public beta of Modesty, the Rust agent harness I have been building. It is a single ~13 MB binary with a native TUI, encrypted secrets vault, MCP plugins, and durable jobs, and it works with any OpenAI-compatible local or cloud endpoint.
>
> If you have 10 minutes this week to run the installer or Windows exe and tell me the first thing that confuses you or breaks, that would be huge:
> https://github.com/lEWFkRAD/modesty/releases/tag/v0.1.0
>
> Bugs or rough edges can go straight into GitHub Issues (or just reply here).

---

## 4. Beta Rollout Plan (Phased)

### Phase 0: Pre-Flight Cleanup (Do Before Posting Publicly)
Right now the `v0.1.0` tag and release are live, but `lEWFkRAD/modesty` `main` branch is still on an older commit (`bcd3e4b`) that does not show the new Beta Testing install instructions or `install.sh` on the repo landing page. Fix these first so every visitor lands on a clean front door:
1. **Sync public `main` branch** (or update `README.md` + `install.sh` on `lEWFkRAD/modesty` `main`) so visitors see the v0.1.0 quick-install command immediately and the badge reflects 265 passing tests and current binary size.
2. **Add a 5-minute "First Run with Ollama / llama.cpp / OpenRouter" section** to the README. Most external testers do not have Barbatos yet. If they run `modesty tui` and it defaults to `127.0.0.1:8010/v1` and fails with connection refused, we lose 70% of testers in 30 seconds.
3. **Verify GitHub Issues + Issue Templates** on `lEWFkRAD/modesty` (Bug Report + Onboarding Friction template) and optionally enable GitHub Discussions for open feedback.
4. **Set the GitHub Social Preview image** in repo settings to `docs/assets/modesty-social-preview.png` so every shared link unfurls with the M-01 card.
5. **Confirm a 2-minute cold-start smoke test** on a fresh machine (Linux + Windows + Mac if available) pointing at a generic OpenAI-compatible server.

### Phase 1: Soft Seed (Days 1–3, Target: 5–10 Testers)
- Send the short DM to 5–10 trusted devs / local-LLM friends (including people from the TurboFit / Hermes / local-AI circle).
- Ask one concrete question: "Record the first 5 minutes. Where did you get stuck?"
- Fix every onboarding paper cut in a fast `v0.1.1` patch release before going wide.

### Phase 2: Community Launch (Days 4–7, Target: 30–100 Testers)
- Post on **r/LocalLLaMA** (Tuesday–Thursday morning US Eastern performs best).
- Post **Show HN** the next day (avoid splitting attention on the same hour).
- Post on **r/rust** focused on the 8-crate architecture, zero-regex redactor, static SQLite, and startup/RSS numbers.
- Post the 4-part thread on **X** with the M-01 preview card and a 20-second terminal/TUI screen recording.
- Stay in the comments for the first 3 hours to answer technical questions and log real issues immediately.

### Phase 3: Beta Loop & Conversion (Weeks 2–3)
- Ship weekly `v0.1.x` beta tags driven by tester issues (cross-platform workflow now builds all 3 binaries automatically).
- Add macOS Intel (`x86_64-apple-darwin`) and packaged Desktop installers (AppImage / dmg / exe) if desktop testers ask for them.
- Open a TestFlight public beta link for `modesty-ios` once the gateway pairing flow for self-hosted servers is ready for external users.

### Success Metrics for Beta 1
- **10+ completed external installs** across Linux, macOS ARM64, and Windows.
- **Zero "connection refused / how do I configure my model?" drop-offs** once the 5-minute OpenAI-compatible quickstart is live.
- **5+ filed bug/UX issues** that translate directly into `v0.1.1` / `v0.2.0`.
