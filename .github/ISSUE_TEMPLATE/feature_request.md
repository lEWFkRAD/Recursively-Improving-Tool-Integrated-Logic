---
name: Feature Request
about: Propose a new capability, gateway, or optimization for Modesty
title: "[feat] "
labels: ["enhancement"]
---

## Problem / Use Case
Describe the workflow or bottleneck this would improve.

## Proposed Solution
Outline the design or API/CLI/UI change.

## Lightweight & Safety Check
- Does this add new external crate dependencies?
- Does this preserve Modesty's hard safety invariants (`deny_command_patterns`, `SecretRedactor`, append-only `audit_log`)?
