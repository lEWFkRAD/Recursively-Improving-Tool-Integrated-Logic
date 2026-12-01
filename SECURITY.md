# Security Policy

## Security Model & Hard Invariants

Modesty is a local-first agent harness that executes filesystem edits, shell commands, and MCP plugin tools on behalf of an LLM. Its security architecture relies on defense-in-depth invariants enforced in Rust:

1. **Encrypted Secrets Vault (`modesty-secrets`):**
   - Secrets are encrypted at rest in `~/.modesty/vault.enc` using `XChaCha20-Poly1305` with a `0600` local keyfile (`master.key`) or Argon2id-derived passphrase key.
   - Plugins receive only explicitly declared `secret_scopes` via `secret://<scope>/<name>` handles.
   - HTTP `GET /api/secrets` returns only handle names—never raw secret values.
2. **Automatic Output Redaction (`SecretRedactor`):**
   - All vault secret values (`>= 6` chars) and built-in token patterns (`sk-...`, `ghp_...`, `xox[baprs]-...`, `Bearer ...`, PEM private keys) are scrubbed to `[REDACTED]` before entering model history, tool outcomes, `audit.db`, `rsi.db`, or external memory retains.
3. **Tiered Effect Policy & Hard-Deny Commands (`modesty-effects`):**
   - Destructive patterns (`rm -rf /`, `mkfs`, `dd if=`, fork bombs, `shutdown`, `reboot`, plus user-configured `deny_command_patterns`) always evaluate to `EffectDecision::Deny`—even when auto-approval / `--yolo` mode is enabled.
4. **Symlink-Safe Atomic Diff Application:**
   - `apply_unified_diff` rejects path traversal (`..`), absolute paths, and symlinks whose canonicalized target escapes `repo_dir`. Backups are captured before writes and automatically restored on write error.
5. **Append-Only Audit Trail:**
   - `~/.modesty/audit.db` enforces `BEFORE UPDATE` and `BEFORE DELETE` SQLite triggers so audit records cannot be mutated or erased via SQL.
6. **Sandboxed Desktop Previews (`desktop/`):**
   - Electron runs with `contextIsolation: true` and `nodeIntegration: false`.
   - Inline HTML/SVG previews render inside `<iframe sandbox="allow-scripts">` without `allow-same-origin`.
   - Local file preview IPC restricts reads to the user's home directory or `/tmp` and allowlisted extensions (`.html`, `.htm`, `.svg`).

## Supported Versions

| Version | Supported |
| --- | --- |
| `main` (`0.1.x`) | Yes |

## Reporting a Vulnerability

If you discover a security vulnerability (secret leakage, policy bypass, path traversal, sandbox escape, or auth bypass):

1. **Please do NOT file a public GitHub issue.**
2. Use GitHub's **Private Vulnerability Reporting** ("Security" tab -> "Report a vulnerability") on this repository, or contact the maintainer directly.
3. Include a clear description, reproduction steps or minimal proof-of-concept, affected crate/file, and any suggested mitigation.

We aim to acknowledge reports within 48 hours and coordinate a fix and advisory before public disclosure.
