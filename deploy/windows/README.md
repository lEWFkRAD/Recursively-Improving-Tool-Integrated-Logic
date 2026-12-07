# Modesty Windows Enterprise Fleet Deployment

This folder contains the repeatable enterprise deployment, update, memory-isolation, and compliance telemetry kit for Bearden firm Windows workstations.

## Architecture

1. **Layered firm config (`config.firm.toml` + `config.toml`):**
   - `config.firm.toml` is fleet-managed and overwritten on updates.
   - `config.toml` holds per-desk preferences (`cwd`, `thinking_level`, private `hindsight_bank = "staff-<desk>"`).
   - Hard security locks are enforced in `modesty-core`: user edits in `config.toml` can never remove firm `deny_command_patterns`, weaken `Confirm`/`Deny` policy decisions, enable `auto_approve`, unhide restricted models, or redirect private memory writes onto `hindsight_shared_bank`.
2. **Split Hindsight memory + zero-SSH HTTP team wiki:**
   - Each workstation has a private bank (`staff-<computername>`) and an optional read-only shared firm bank (`firm-shared`). Recall merges both with explicit bank labels; retain defaults to the private desk bank.
   - `scripts/team_wiki_http_mcp.py` runs on SHATNER (`:8095/mcp`) with SHA-256 hashed per-user bearer tokens and strict per-user write confinement (`team-wiki/<user>/*.md`), eliminating Administrator SSH keys on staff PCs.
3. **SHA-256 release channels (`canary` -> `stable`):**
   - `publish-release.ps1` stages `modesty.exe`, `config.firm.toml`, `scopes.staff.toml`, fleet MCP manifests, desktop UI, and skills under `\\SHATNER\M\modesty-deploy\releases\<version>\` and updates `channels\canary.json` or `channels\stable.json`.
   - `update-modesty.ps1` runs on staff PCs (logon + daily scheduled task) with zero Rust toolchain required. It verifies the SHA-256 hash of `modesty.exe` before touching the running binary and automatically rolls back if `/api/health` fails.
5. **Desktop app for staff (`ModestyDesktop.psm1`):**
   - `publish-release.ps1` stages the full desktop app in `releases\<version>\desktop\` and the Electron runtime once per version in `runtime\electron-<version>\`. `manifest.json` records `desktop.app_tree_sha256` and `desktop.electron_tree_sha256` (SHA-256 over every file's path and hash). Publishing needs the Electron runtime in `desktop\node_modules\electron\dist\`: run `npm ci` then `npx install-electron --no` in `desktop\` (Electron 45+ no longer downloads it during `npm install`), or pass `-ElectronDist`; pass `-SkipDesktop` to publish without it.
   - `install-staff.ps1` installs the app per user (no admin) to `%LOCALAPPDATA%\Modesty\desktop\` and creates Start-menu and desktop `Modesty` shortcuts that carry the app's AppUserModelID, so a pinned icon and the open window share one taskbar button. `-NoDesktopShortcut` skips the desktop icon; `-SkipDesktop` skips the app. A desktop failure is reported in the `DesktopApp` field but does not fail the server install.
   - `update-modesty.ps1` updates the app from the release after checking both hashes. Each Electron version installs into its own folder, so an update never overwrites a runtime that an open window is using. It refreshes the Start-menu shortcut, and the desktop icon only if the user still has one. A desktop failure is logged and never rolls back the server.
4. **Central Fleet Health & audit-chain heartbeat:**
   - `send-heartbeat.ps1` posts strictly non-PII workstation telemetry (`version`, `channel`, `firm_config_active`, `auto_approve`, `mcp_tool_count`, `audit_ok`, `audit_verified`, `audit_head_hash`) every 15 minutes to Onyx's Fleet Health board (`:8778/api/modesty/heartbeat`).

## Quick start

### 1. Publish a canary release (from Jeff-B or CI)
```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File deploy\windows\publish-release.ps1 -Channel canary
```

### 2. Install or onboard a staff workstation
```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File deploy\windows\install-staff.ps1 `
    -Channel stable `
    -InstallUpdaterTask `
    -HeartbeatUrl "http://onyx-linux.tail3bf242.ts.net:8778/api/modesty/heartbeat" `
    -HeartbeatToken "<token-from-onyx>"
```
Add `-EnableSage50` only on authorized accounting machines.

### 3. Promote canary to stable after testing
```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File deploy\windows\publish-release.ps1 -PromoteCanaryToStable
```

### 4. Wire the Excel task-pane add-in to Modesty
```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File deploy\windows\wire-excel-modesty.ps1
```

### 5. Deploy zero-SSH HTTP team-wiki on SHATNER
```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File deploy\windows\install-team-wiki-server.ps1 -IssueFor @("jeffb","susan","charles","chris","reception")
```
