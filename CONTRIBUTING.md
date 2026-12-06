# Contributing to Modesty

Thank you for your interest in contributing to **Modesty**! Modesty is designed to stay small, fast, auditable, and rock-solid as the outer membrane for Tool-Integrated Reasoning (TIR) engines and local coding agents.

## Guiding Principles

1. **Keep It Lightweight:** Modesty compiles to a ~5.3 MiB binary with ~7.5 MiB idle RSS and ~11 ms daemon startup. Avoid adding heavy crates (especially regex engines, proc-macro-heavy frameworks, or redundant transitive dependencies) when clean standard-library Rust does the job.
2. **Protect the Hot Path:** SSE streaming (`BasaltClient::stream_chat`), TIR event parsing (`TirEventParser`), and output redaction (`SecretRedactor`) run on every streamed token or tool output. Prefer zero-copy borrowed deserialization, `Cow`, and single-pass scans.
3. **Zero Build Step for Desktop UI:** `desktop/` is intentionally pure HTML/CSS/JS running inside Electron so contributors and self-modifying agents can inspect, syntax-check (`node --check`), and iterate in milliseconds.
4. **Never Break Safety Invariants:** Every PR is checked against Modesty's hard safety invariants (below).

---

## Hard Safety Invariants (Non-Negotiable)

Pull requests **must never**:
- Weaken, bypass, or remove `deny_command_patterns` in `crates/modesty-effects` (hard-deny rules must apply even in `--auto-approve` / `--yolo` and gateway auto-modes).
- Disable or weaken `SecretRedactor`, or expose raw secret values from `vault.enc` into LLM context, HTTP `GET` responses, audit logs, or RSI traces.
- Drop or weaken the SQLite append-only triggers (`audit_log_no_update`, `audit_log_no_delete`) in `crates/modesty-effects`.
- Bypass canonicalized symlink-escape validation in `apply_unified_diff`.

---

## Local Development Setup

### Prerequisites
- Rust toolchain `1.80+` (`rustfmt`, `clippy`, `cargo`)
- Node.js `20+` (for Desktop GUI syntax checks and Electron runtime)

### Running Checks Locally

Before opening a pull request, run:

```bash
# 1. Formatting
cargo fmt --all -- --check

# 2. Lints (zero warnings)
cargo clippy --workspace --all-targets -- -D warnings

# 3. Full Rust unit & integration tests
cargo test --workspace

# 4. Release build check
cargo build --release

# 5. Desktop GUI JS syntax check
npm --prefix desktop run check
```

---

## Project Layout

- `crates/modesty-secrets` — Encrypted vault (`vault.enc`) & zero-regex `SecretRedactor`
- `crates/modesty-effects` — Policy engine, atomic verified-diff applier, append-only SQLite audit log
- `crates/modesty-core` — Basalt SSE/TIR client, `TirEventParser`, SQLite WAL+FTS5 sessions, outer KV-fold, personas
- `crates/modesty-rsi` — Zero-PII RSI telemetry, anomaly classification, JSONL export
- `crates/modesty-plugins` — Parallel MCP client (stdio + Streamable HTTP)
- `crates/modesty-gateways` — Axum HTTP/SSE API, OpenAI `/v1/chat/completions`, Web UI, Telegram/Discord/SMS
- `crates/modesty-tui` — Native Ratatui terminal cockpit
- `crates/modesty-cli` — CLI entrypoint with lazy Tokio runtime startup
- `desktop/` — Original zero-build Electron Desktop GUI

---

## Pull Request Process

1. **Branch:** Create a focused branch from `main` named for the owner: `jeff/<slug>` or `nicho/<slug>` (e.g. `nicho/3090-prefill`). No direct pushes to `main` — every change lands through a PR, squash-merged, with CI green. The full rules live in [docs/GOVERNANCE.md](docs/GOVERNANCE.md).
2. **Small, Focused Diffs:** Keep each PR scoped to one feature, bug fix, or optimization.
3. **Add Tests:** New behavior and bug fixes must include unit or integration tests (`cargo test --workspace`). If optimizing a hot path or binary size, include before/after measurements in the PR description.
4. **Conventional Commits:** Prefer clear prefixes (`feat:`, `fix:`, `perf:`, `docs:`, `refactor:`, `test:`, `ci:`).
5. **Review:** Ensure CI passes cleanly (Rust test, clippy, fmt, release build, and Desktop JS syntax check).

---

## Reporting Bugs & Requesting Features

- Use the [Bug Report](.github/ISSUE_TEMPLATE/bug_report.md) or [Feature Request](.github/ISSUE_TEMPLATE/feature_request.md) templates.
- For security vulnerabilities, **do not** open a public issue — follow [SECURITY.md](SECURITY.md).
