# Governance — how this repo is run

This is the **private development repo** for the Modesty harness
(Jeff Watts / @lEWFkRAD, with Nicho collaborating). It is the source of
truth for harness development. Short rules, no exceptions without Jeff
saying so in the open:

## Repos — what goes where
- **This repo (`lEWFkRAD/modesty-dev`, private)** is the only place Modesty
  harness development happens.
- `lEWFkRAD/modesty` is the separate **public release** repo. Dev work is
  never pushed there directly; releases flow to it deliberately, by Jeff.
- The public TIR repo (`Recursively-Improving-Tool-Integrated-Logic`) must
  **never** receive Modesty harness code. If you are about to push Modesty
  work anywhere public, stop.

## Branches & pull requests
- `main` is protected by process: **no direct pushes to main.** Every
  change lands through a pull request.
- Branch names: `jeff/<slug>` for Jeff's work, `nicho/<slug>` for Nicho's
  (e.g. `nicho/3090-prefill`). One topic per branch, small focused diffs.
- PRs use the template: what / why / how tested / risk. Evidence beats
  claims — a visual or on-device change needs a real screenshot or device
  result, not a log line.
- **Squash merge only** (repo settings enforce this: merge commits and
  rebase merges are disabled, branches auto-delete after merge).
- @lEWFkRAD owns everything (see `.github/CODEOWNERS`) and is the required
  reviewer.
- **CI must be green before merge.** The `ci-gate` job in
  `.github/workflows/ci.yml` aggregates the Rust (Linux), Rust (Windows),
  and Desktop jobs and fails if any of them fail.
- Enforcement status (2026-12-06): GitHub requires a Pro plan to enforce
  branch protection / rulesets / required CODEOWNERS reviews on private
  repos, and Actions minutes for private repos are subject to the account
  billing state. Until Jeff enables those, the rules above are binding
  convention, checked by review. The repo-level settings that GitHub does
  allow on this plan (squash-only, auto-delete branches) are switched on.

## Tasks / orders
- Work is assigned as GitHub Issues. The **Task / Order** template is how
  Nicho gets orders: objective, context, an acceptance test (prefer
  physical, real-world evidence over "it compiles"), out-of-scope, and
  reporting back on the issue.
- Issue #1 is the standing example: the fenrir RTX 3090 runtime proof.

## CI
- `.github/workflows/ci.yml` runs on every PR and every push to main:
  `cargo fmt --all -- --check`, `cargo test --workspace`,
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo build --release` + CLI smoke test (Linux), the Windows test/build
  job, and the Desktop JS syntax check — aggregated by the `ci-gate` job.
- Known baseline debt (2026-12-06): the tree currently fails
  `cargo fmt --check` (large diff count). A dedicated fmt-baseline PR is
  the fix; do not bury a mass reformat inside a feature PR.

## CD — releases, and what never happens
- **No auto-deploy. Ever.** Merging to main deploys nothing, anywhere.
- A release starts only when Jeff pushes a version tag (`v*`) or runs the
  Release workflow manually. `.github/workflows/release.yml` builds, tests,
  and creates a **draft** GitHub Release with the binary attached.
- **Jeff publishes the draft himself.** Publishing the draft is the manual
  approval step. There is no deploy step in any workflow.
- **Onyx production is a manual pull by Jeff** on the box, after a release
  is published. SHATNER is the collaboration/build box; it never pushes
  code to the onyx runtime.

## Secrets
- **No secrets in this repo, ever** — no keys, tokens, passwords, pairing
  codes, or `.env` files. `.gitignore` blocks the known patterns; review
  catches the rest. If a secret lands in a commit, treat it as compromised:
  rotate it, then scrub.
- Collaborator access to shared machines is by personal key hash on the
  gate services, never by shared passwords in the repo or in issues.

## Dependencies
- Dependabot runs weekly, grouped, for Cargo, GitHub Actions, and the
  desktop npm packages. Dependency PRs go through the same CI gate.
