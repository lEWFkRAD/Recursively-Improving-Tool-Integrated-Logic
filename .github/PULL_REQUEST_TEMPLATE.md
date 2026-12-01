## Summary
Describe what this PR changes and why.

## Verification
- [ ] `cargo test --workspace` passes
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` passes
- [ ] `npm --prefix desktop run check` passes (if `desktop/` changed)
- [ ] Added or updated unit/integration tests for new behavior

## Hard Safety Invariants Check
- [ ] `deny_command_patterns` in `modesty-effects` are intact and enforced even under auto-approve
- [ ] `SecretRedactor` scrubs all new output/log/telemetry surfaces; raw vault secrets are never exposed
- [ ] Append-only SQLite triggers on `audit_log` remain intact

## Performance Impact (if applicable)
Include before/after binary size, RSS, or latency numbers for performance-sensitive changes.
