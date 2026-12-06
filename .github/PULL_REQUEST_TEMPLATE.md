## What
What does this PR change?

## Why
Why is this change needed? Link the issue / task order it answers.

## How tested
Evidence, not claims: commands run, test output, measurements, screenshots
from the real app where the change is visual or on-device.

## Risk
What could this break? Anything touching production paths, gateways, or the
safety invariants gets called out here explicitly.

## Verification checklist
- [ ] `cargo fmt --all -- --check` passes
- [ ] `cargo test --workspace` passes
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` passes
- [ ] `npm --prefix desktop run check` passes (if `desktop/` changed)
- [ ] Added or updated unit/integration tests for new behavior
- [ ] CI is green on this PR

## Hard Safety Invariants Check
- [ ] `deny_command_patterns` in `modesty-effects` are intact and enforced even under auto-approve
- [ ] `SecretRedactor` scrubs all new output/log/telemetry surfaces; raw vault secrets are never exposed
- [ ] Append-only SQLite triggers on `audit_log` remain intact
- [ ] No secrets, keys, tokens, or credentials in this diff — ever

## Performance Impact (if applicable)
Include before/after binary size, RSS, or latency numbers for performance-sensitive changes.
