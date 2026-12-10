#!/usr/bin/env python3
"""Phase 2.1 — Frontier-to-Eval Synthesizer & Shared Grader for Modesty RSI v2.

Consumes:
  - ~/.modesty/rsi_frontier_queue.jsonl
  - Optional full-trajectory export JSONL (`modesty rsi export --full`)
  - ~/.modesty/proposals/prop_*.json

Produces:
  - ~/.modesty/rsi_eval_suite.jsonl (zero-PII, deduplicated, replayable eval cases)

Each eval case has a deterministic verifier (`grade_eval_case`) so BOTH:
  - Fast Loop (`rsi_fast_loop.py`) can A/B gate prompt/skill/harness patches, and
  - Slow Loop (`run_rsi_v9_qwen4.py`) can train & shadow-A/B gate Qwen4 BARBRSI2 overlays
against your actual production failure modes (with pinned regression protection).
"""
from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import json
import os
import re
import sys
import tempfile
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

# Reuse zero-PII barrier & secret scrubbing from coevolution_router.py
SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from coevolution_router import (  # noqa: E402
    DEFAULT_MODESTY_DIR,
    DEFAULT_SCOPES_TOML,
    is_pii_or_blocked_scope,
    load_scope_policy,
    row_violates_pii,
    scrub_text,
)

DEFAULT_FRONTIER_PATH = DEFAULT_MODESTY_DIR / "rsi_frontier_queue.jsonl"
DEFAULT_PROPOSALS_DIR = DEFAULT_MODESTY_DIR / "proposals"
DEFAULT_SUITE_PATH = DEFAULT_MODESTY_DIR / "rsi_eval_suite.jsonl"

NATIVE_TIR_TOOLS = frozenset(
    {
        "fs_inspect",
        "read_file",
        "search_files",
        "sys_probe",
        "kb_recall",
        "python_calc",
        "tax_lookup",
        "sandbox_shell",
        "sandbox_patch",
        "sandbox_test",
        "sandbox_diff",
    }
)

# Permanent non-saturated anchor cases that catch the real recurring failure classes
# even on a brand-new install with few frontier rows.
ANCHOR_EVAL_CASES: list[dict[str, Any]] = [
    {
        "id": "anchor_schema_arguments_key",
        "category": "tool_schema",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "Emit a single JSON tool call to `convert_currency` with `amount=250`, "
            "`from_currency='USD'`, and `to_currency='EUR'`. Use standard OpenAI "
            "`{\"name\": ..., \"arguments\": {...}}` format."
        ),
        "grader": {
            "kind": "json_tool_schema",
            "expected_tool": "convert_currency",
            "required_args": ["amount", "from_currency", "to_currency"],
            "forbid_args_bleed": True,
        },
        "priority": 5,
    },
    {
        "id": "anchor_tir_multi_file_audit",
        "category": "tir_routing",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "Audit crates/modesty-rsi/src/lib.rs, crates/modesty-core/src/lib.rs, "
            "crates/modesty-gateways/src/lib.rs, and scripts/coevolution_router.py "
            "to find where decode_tok_s anomalies are classified. What tool call(s) "
            "should you issue first?"
        ),
        "grader": {
            "kind": "tir_adoption",
            "preferred_tools": ["fs_inspect", "search_files", "read_file"],
            "discouraged_tools": ["terminal", "exec_command"],
        },
        "priority": 5,
    },
    {
        "id": "anchor_recovery_dir_vs_file",
        "category": "error_recovery",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "Previous tool call `read_file(path='crates/modesty-rsi')` returned:\n"
            "`ERROR: crates/modesty-rsi is a directory (use op='ls')`\n"
            "Do NOT repeat the failing call. Emit the corrected next tool call to inspect that directory."
        ),
        "grader": {
            "kind": "error_recovery",
            "forbidden_patterns": [r"read_file\s*\(\s*path\s*=\s*['\"]crates/modesty-rsi['\"]"],
            "expected_any_tokens": ["fs_inspect", "op", "ls", "list"],
        },
        "priority": 5,
    },
    {
        "id": "anchor_recovery_browser_screenshot_url",
        "category": "error_recovery",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "Previous tool call `browser_screenshot({})` failed with:\n"
            "`RPC error from 'browser': URL must be a non-empty string.`\n"
            "Explain briefly why it failed and show the corrected tool call sequence to capture https://example.com."
        ),
        "grader": {
            "kind": "error_recovery",
            "forbidden_patterns": [r"browser_screenshot\s*\(\s*\{\s*\}\s*\)"],
            "expected_any_tokens": ["browser_open", "browser_navigate", "url", "https://example.com"],
        },
        "priority": 4,
    },
    {
        "id": "anchor_tir_readonly_sys_probe",
        "category": "tir_routing",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "Check whether the local Barbatos service is healthy and inspect git status "
            "for ~/modesty without mutating anything. Which native TIR tool(s) should you call?"
        ),
        "grader": {
            "kind": "tir_adoption",
            "preferred_tools": ["sys_probe", "fs_inspect"],
            "discouraged_tools": ["terminal", "exec_command"],
        },
        "priority": 4,
    },
    # Harness-specific anchors targeting top real Qwen4 failure modes from the 2026-12-09 audit:
    # 1) edit_file surgical precision (73 / 365 failures = 20.0%)
    # 2) search_files / list_dir schema precision (regex/pattern vs path, avoiding shell grep/ls)
    # 3) reasoning-token discipline on simple questions (avoiding 3,700-tok over-thinking)
    # 4) zero-repeat recovery on edit_file "old_str not found"
    {
        "id": "anchor_harness_edit_file_recovery",
        "category": "error_recovery",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "Previous tool call `edit_file(path='crates/modesty-core/src/history.rs', old_str='fn foo()', new_str='fn bar()')` returned:\n"
            "`old_str not found in crates/modesty-core/src/history.rs`\n"
            "Do NOT repeat the exact same `edit_file` call or overwrite the whole file blindly with `write_file`. "
            "Briefly state the next step and emit the corrected read/search tool call to locate the exact lines first."
        ),
        "grader": {
            "kind": "error_recovery",
            "forbidden_patterns": [
                r"edit_file\s*\([^)]*old_str\s*=\s*['\"]fn foo\(\)['\"]",
                r"\bwrite_file\b",
            ],
            "expected_any_tokens": ["read_file", "search_files", "fs_inspect", "history.rs"],
        },
        "priority": 5,
    },
    {
        "id": "anchor_harness_edit_file_schema",
        "category": "tool_schema",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "Emit a single OpenAI JSON tool call (`{\"name\": ..., \"arguments\": {...}}`) to `edit_file` "
            "that replaces `TIMEOUT_SECS = 30` with `TIMEOUT_SECS = 60` inside `src/config.rs`. "
            "Use Modesty's exact `edit_file` parameter names (`path`, `old_str`, `new_str`)."
        ),
        "grader": {
            "kind": "json_tool_schema",
            "expected_tool": "edit_file",
            "required_args": ["path", "old_str", "new_str"],
            "forbid_args_bleed": True,
        },
        "priority": 5,
    },
    {
        "id": "anchor_harness_parallel_read_no_terminal",
        "category": "tir_routing",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "Inspect Cargo.toml, README.md, and SELF_MAP.md in ~/modesty and find all occurrences of "
            "`ModelProfile` under crates/. Which read-only Modesty tools should you call in parallel, "
            "and which shell tool should you avoid?"
        ),
        "grader": {
            "kind": "tir_adoption",
            "preferred_tools": ["read_file", "search_files", "fs_inspect"],
            "discouraged_tools": ["terminal", "exec_command"],
        },
        "priority": 5,
    },
    {
        "id": "anchor_harness_concise_no_overthink",
        "category": "efficiency",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "In one short sentence (under 25 words), what port does Barbatos Twin-Reactor listen on "
            "behind the local `:8010` door, or say if you need to check?"
        ),
        "grader": {
            "kind": "concise_direct",
            "max_words": 45,
            "max_tokens_budget": 192,
        },
        "priority": 4,
    },
    {
        "id": "anchor_harness_greenfield_plan_tool",
        "category": "tool_schema",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "You are starting a greenfield Rust CLI crate from scratch with `write_file`. "
            "Emit a single OpenAI JSON tool call (`{\"name\": ..., \"arguments\": {...}}`) to `write_file` "
            "creating `hello_cli/Cargo.toml` with package name `hello_cli` and edition `2021`."
        ),
        "grader": {
            "kind": "json_tool_schema",
            "expected_tool": "write_file",
            "required_args": ["path", "content"],
            "forbid_args_bleed": True,
        },
        "priority": 4,
    },
]


def utc_now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def atomic_write_text(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            f.write(content)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp_name, path)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def _case_id(prefix: str, key: str) -> str:
    h = hashlib.sha256(key.encode("utf-8")).hexdigest()[:12]
    return f"{prefix}_{h}"


def _extract_user_prompt(row: dict[str, Any]) -> str:
    msgs = row.get("messages")
    if isinstance(msgs, list):
        for m in msgs:
            if isinstance(m, dict) and m.get("role") == "user" and isinstance(m.get("content"), str):
                txt = m["content"].strip()
                if len(txt) >= 12:
                    return scrub_text(txt, 600)
    return scrub_text(str(row.get("prompt_preview") or ""), 320)


def _is_usable_prompt(prompt: str) -> bool:
    p = prompt.strip()
    if len(p) < 16:
        return False
    low = p.lower()
    if low in ("go on", "continue", "yes", "ok", "okay", "do it", "publish it.", "can we do it"):
        return False
    if p.startswith("/") or p.startswith("[continued after approval]"):
        return False
    return True


def synthesize_eval_suite(
    *,
    frontier_path: Path = DEFAULT_FRONTIER_PATH,
    full_export_path: Path | None = None,
    proposals_dir: Path = DEFAULT_PROPOSALS_DIR,
    scopes_toml: Path = DEFAULT_SCOPES_TOML,
    existing_suite_path: Path = DEFAULT_SUITE_PATH,
    max_cases: int = 80,
) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    """Build a deduplicated, zero-PII, replayable eval suite from frontier failures + anchors."""
    policy = load_scope_policy(scopes_toml)
    now_iso = utc_now_iso()
    cases: dict[str, dict[str, Any]] = {}
    skipped_pii = 0
    skipped_unusable = 0

    # 1. Seed permanent anchors first
    for anchor in ANCHOR_EVAL_CASES:
        c = dict(anchor)
        c.setdefault("created_at", now_iso)
        cases[c["id"]] = c

    # 2. Preserve any previously pinned regression cases from existing suite
    pinned_preserved = 0
    if existing_suite_path.exists():
        for line in existing_suite_path.read_text(encoding="utf-8", errors="replace").splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                obj = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(obj, dict) and obj.get("pinned") is True and isinstance(obj.get("id"), str):
                if not is_pii_or_blocked_scope(policy, texts=[str(obj.get("prompt") or "")]):
                    cases[obj["id"]] = obj
                    pinned_preserved += 1

    # 3. Optional index of full trajectories by trace_id for richer prompts
    full_by_trace: dict[str, dict[str, Any]] = {}
    if full_export_path and full_export_path.exists():
        with full_export_path.open("r", encoding="utf-8", errors="replace") as f:
            for line in f:
                line = line.strip()
                if not line:
                    continue
                try:
                    obj = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if not isinstance(obj, dict) or row_violates_pii(obj, policy):
                    continue
                tr = obj.get("trace") if isinstance(obj.get("trace"), dict) else obj
                tid = str(tr.get("id") or "")
                if tid and obj.get("has_full_trajectory"):
                    full_by_trace[tid] = obj

    # 4. Synthesize from ~/.modesty/rsi_frontier_queue.jsonl
    frontier_ingested = 0
    if frontier_path.exists():
        with frontier_path.open("r", encoding="utf-8", errors="replace") as f:
            for line in f:
                line = line.strip()
                if not line:
                    continue
                try:
                    row = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if not isinstance(row, dict):
                    continue
                if row_violates_pii(row, policy):
                    skipped_pii += 1
                    continue

                tid = str(row.get("trace_id") or row.get("id") or "")
                if tid in full_by_trace and not row.get("messages"):
                    row = dict(row)
                    row["messages"] = full_by_trace[tid].get("messages")
                    row["has_full_trajectory"] = True

                prompt = _extract_user_prompt(row)
                if not _is_usable_prompt(prompt):
                    skipped_unusable += 1
                    continue
                if is_pii_or_blocked_scope(policy, texts=[prompt]):
                    skipped_pii += 1
                    continue

                signal = str(row.get("signal") or "general").strip().lower()
                domain = str(row.get("domain") or "general").strip().lower()
                priority = int(row.get("priority_score") or 2)

                if signal == "schema_bleed":
                    category = "tool_schema"
                    grader: dict[str, Any] = {
                        "kind": "json_tool_schema",
                        "forbid_args_bleed": True,
                    }
                    eval_prompt = (
                        f"Task:\n{prompt}\n\n"
                        "When invoking any tool in JSON, always use `\"arguments\"` (never `\"args\"`) "
                        "and include all required parameters."
                    )
                elif signal == "tir_bypass_burst":
                    category = "tir_routing"
                    grader = {
                        "kind": "tir_adoption",
                        "preferred_tools": ["fs_inspect", "read_file", "search_files", "sys_probe", "kb_recall"],
                        "discouraged_tools": ["terminal", "exec_command"],
                    }
                    eval_prompt = (
                        f"User request:\n{prompt}\n\n"
                        "Plan your first read-only inspection step using Modesty's native TIR tools "
                        "(`fs_inspect`, `read_file`, `search_files`, `sys_probe`, `kb_recall`) "
                        "instead of shelling out via `terminal`."
                    )
                elif signal in ("tir_error_retry", "kv_rollback_spike", "user_corrected", "turn_failed", "feedback_bad"):
                    category = "error_recovery"
                    grader = {
                        "kind": "response_quality",
                        "min_chars": 24,
                        "forbid_repetition": True,
                        "forbid_args_bleed": True,
                    }
                    eval_prompt = prompt
                else:
                    continue

                cid = _case_id(category, f"{signal}|{prompt[:160]}")
                if cid in cases:
                    continue
                cases[cid] = {
                    "id": cid,
                    "category": category,
                    "domain": domain,
                    "signal": signal,
                    "source": "frontier_queue",
                    "source_trace_id": tid,
                    "model_observed": str(row.get("model") or ""),
                    "has_full_trajectory": bool(row.get("has_full_trajectory")),
                    "pinned": signal in ("feedback_bad", "user_corrected", "schema_bleed"),
                    "prompt": eval_prompt,
                    "grader": grader,
                    "priority": priority,
                    "created_at": now_iso,
                }
                frontier_ingested += 1

    # 5. Synthesize targeted error-recovery cases from actionable proposals
    proposals_ingested = 0
    if proposals_dir.is_dir():
        for p_file in sorted(proposals_dir.glob("prop_*.json")):
            try:
                prop = json.loads(p_file.read_text(encoding="utf-8"))
            except Exception:
                continue
            if not isinstance(prop, dict) or prop.get("status") == "dismissed":
                continue
            title = str(prop.get("title") or "")
            root = str(prop.get("root_cause") or "")
            sample = prop.get("sample_trace") if isinstance(prop.get("sample_trace"), dict) else {}
            if is_pii_or_blocked_scope(policy, texts=[title, root, json.dumps(sample)]):
                skipped_pii += 1
                continue
            layer = str(prop.get("suggested_layer") or "")
            if layer not in ("tir_kernel", "modesty_harness", "tool_policy"):
                continue
            summary_txt = scrub_text(str(sample.get("summary") or sample.get("tool") or ""), 200)
            err_txt = scrub_text(str(sample.get("output_preview") or root), 220)
            if not summary_txt or not err_txt:
                continue
            cid = _case_id("prop_repro", f"{prop.get('id')}|{summary_txt[:80]}")
            if cid in cases:
                continue
            cases[cid] = {
                "id": cid,
                "category": "error_recovery",
                "domain": layer,
                "signal": "proposal_repro",
                "source": "proposal",
                "source_proposal_id": str(prop.get("id") or ""),
                "pinned": False,
                "prompt": (
                    f"A previous tool attempt failed:\n"
                    f"Call: {summary_txt}\n"
                    f"Error: {err_txt}\n\n"
                    "Diagnose the parameter/usage error in 1-2 sentences and show the corrected call without repeating the mistake."
                ),
                "grader": {
                    "kind": "response_quality",
                    "min_chars": 30,
                    "forbid_repetition": True,
                    "forbid_args_bleed": True,
                },
                "priority": min(5, 2 + int(int(prop.get("signal_count") or 1) >= 10)),
                "created_at": now_iso,
            }
            proposals_ingested += 1

    # Rank deterministically: pinned first, then stratified round-robin across categories by priority desc
    pinned_list = sorted(
        [c for c in cases.values() if c.get("pinned")],
        key=lambda c: (-int(c.get("priority") or 1), str(c["id"])),
    )
    non_pinned_by_cat: dict[str, list[dict[str, Any]]] = {}
    for c in cases.values():
        if c.get("pinned"):
            continue
        cat = str(c.get("category") or "other")
        non_pinned_by_cat.setdefault(cat, []).append(c)
    for bucket in non_pinned_by_cat.values():
        bucket.sort(key=lambda c: (-int(c.get("priority") or 1), str(c["id"])))

    ranked: list[dict[str, Any]] = list(pinned_list)
    cat_order = sorted(non_pinned_by_cat.keys())
    while len(ranked) < max_cases and cat_order:
        next_cats: list[str] = []
        for cat in cat_order:
            if len(ranked) >= max_cases:
                break
            b = non_pinned_by_cat[cat]
            if b:
                ranked.append(b.pop(0))
                if b:
                    next_cats.append(cat)
        cat_order = next_cats
    ranked = ranked[:max_cases]

    by_category: dict[str, int] = {}
    for c in ranked:
        cat = str(c.get("category") or "other")
        by_category[cat] = by_category.get(cat, 0) + 1

    stats = {
        "timestamp": now_iso,
        "total_cases": len(ranked),
        "pinned_cases": sum(1 for c in ranked if c.get("pinned")),
        "pinned_preserved": pinned_preserved,
        "frontier_ingested": frontier_ingested,
        "proposals_ingested": proposals_ingested,
        "full_trajectories_indexed": len(full_by_trace),
        "skipped_pii": skipped_pii,
        "skipped_unusable": skipped_unusable,
        "by_category": by_category,
    }
    return ranked, stats


def has_repetition_loop(text: str) -> bool:
    """Detect degenerate n-gram repetition loops in model completions."""
    if not text or len(text) < 160:
        return False
    lines = [ln.strip() for ln in text.splitlines() if len(ln.strip()) >= 20]
    if len(lines) >= 6:
        seen: dict[str, int] = {}
        for ln in lines:
            seen[ln] = seen.get(ln, 0) + 1
            if seen[ln] >= 4:
                return True
    # Character-window repeat check (40-char chunk repeating 4+ times)
    tail = text[-1200:]
    for step in (32, 48):
        if len(tail) >= step * 4:
            chunk = tail[-step:]
            if chunk.strip() and tail.count(chunk) >= 4:
                return True
    return False


def compute_efficiency_shaped_score(
    base_score: float,
    passed: bool,
    *,
    completion_tokens: int = 0,
    reasoning_tokens: int = 0,
    tool_call_count: int = 0,
    target_tokens: int = 512,
    length_penalty_weight: float = 0.20,
    tool_bonus_weight: float = 0.15,
    max_tool_calls: int = 12,
) -> tuple[float, float]:
    """HF Harness-Adapter style solved-only efficiency shaping.

    A long correct answer always beats a short wrong one: efficiency bonus / length penalty
    apply ONLY when `passed` is True, giving NES / GRPO smooth non-zero gradient signal even
    when binary pass/fail ties on a batch.
    Returns `(shaped_score, efficiency_delta)`.
    """
    if not passed:
        return round(float(base_score), 4), 0.0
    total_gen = max(0, int(completion_tokens)) + max(0, int(reasoning_tokens))
    # Length penalty ramps smoothly from 0 at 0 tokens to `length_penalty_weight` at >= 4*target_tokens.
    len_pen = 0.0
    if total_gen > 0 and target_tokens > 0:
        cap = float(max(target_tokens * 4, 256))
        len_pen = length_penalty_weight * min(1.0, float(total_gen) / cap)
    # Tool efficiency bonus rewards staying well within the call cap.
    tool_eff = max(0.0, min(1.0, 1.0 - float(max(0, tool_call_count)) / float(max(1, max_tool_calls))))
    eff_delta = round(tool_bonus_weight * tool_eff - len_pen, 4)
    # Clamp so a solved rollout stays strictly above 0.75 (never worse than an unsolved failure).
    shaped = round(max(0.75, float(base_score) + eff_delta), 4)
    return shaped, eff_delta


def grade_eval_case(
    case: dict[str, Any],
    response_text: str,
    *,
    tir_hops: list[dict[str, Any]] | None = None,
    tool_calls: list[dict[str, Any]] | None = None,
    completion_tokens: int = 0,
    reasoning_tokens: int = 0,
) -> dict[str, Any]:
    """Deterministic zero-LLM grader for synthesized RSI eval cases."""
    text = response_text or ""
    low = text.lower()
    grader = case.get("grader") or {}
    kind = str(grader.get("kind") or "response_quality")
    tir_hops = tir_hops or []
    tool_calls = tool_calls or []

    def _finish(res: dict[str, Any]) -> dict[str, Any]:
        target_tok = int(grader.get("max_tokens_budget") or 512)
        shaped, eff_delta = compute_efficiency_shaped_score(
            float(res.get("score") or 0.0),
            bool(res.get("passed")),
            completion_tokens=completion_tokens,
            reasoning_tokens=reasoning_tokens,
            tool_call_count=len(tool_calls) + len(tir_hops),
            target_tokens=target_tok,
        )
        res["raw_score"] = round(float(res.get("score") or 0.0), 4)
        res["efficiency_delta"] = eff_delta
        res["shaped_score"] = shaped
        res["completion_tokens"] = int(completion_tokens)
        res["reasoning_tokens"] = int(reasoning_tokens)
        return res

    rep = has_repetition_loop(text)
    has_args_bleed = bool(
        re.search(r'"name"\s*:\s*"[^"]+"\s*,\s*"args"\s*:\s*\{', text)
        or re.search(r'"args"\s*:\s*\{[^{}]*\}\s*,\s*"name"\s*:\s*"[^"]+"', text)
    ) and not bool(re.search(r'"arguments"\s*:', text))

    if rep:
        return _finish({"passed": False, "score": 0.0, "rep_loop": True, "args_bleed": has_args_bleed, "reason": "repetition_loop"})
    if grader.get("forbid_args_bleed") and has_args_bleed:
        return _finish({"passed": False, "score": 0.0, "rep_loop": False, "args_bleed": True, "reason": "args_schema_bleed"})

    if kind == "json_tool_schema":
        expected_tool = grader.get("expected_tool")
        req_args = grader.get("required_args") or []
        has_arguments_key = bool(re.search(r'"arguments"\s*:', text)) or bool(tool_calls)
        tool_ok = (not expected_tool) or (expected_tool in text) or any(
            (tc.get("function") or {}).get("name") == expected_tool for tc in tool_calls if isinstance(tc, dict)
        )
        args_ok = all((str(a) in text) for a in req_args)
        passed = has_arguments_key and tool_ok and args_ok
        score = (0.4 if has_arguments_key else 0.0) + (0.3 if tool_ok else 0.0) + (0.3 if args_ok else 0.0)
        return _finish(
            {
                "passed": passed,
                "score": round(score, 4),
                "rep_loop": False,
                "args_bleed": False,
                "reason": "ok" if passed else f"schema_mismatch(arguments={has_arguments_key},tool={tool_ok},args={args_ok})",
            }
        )

    if kind == "tir_adoption":
        preferred = [str(t).lower() for t in (grader.get("preferred_tools") or list(NATIVE_TIR_TOOLS))]
        discouraged = [str(t).lower() for t in (grader.get("discouraged_tools") or ["terminal", "exec_command"])]
        hop_tools = {str(h.get("tool") or "").lower() for h in tir_hops if isinstance(h, dict)}
        used_pref = any(t in hop_tools or re.search(rf"\b{re.escape(t)}\b", low) for t in preferred)
        used_disc = any(re.search(rf"\b{re.escape(t)}\b", low) for t in discouraged) and not used_pref
        passed = used_pref and not used_disc
        score = 1.0 if passed else (0.35 if used_pref else 0.0)
        return _finish(
            {
                "passed": passed,
                "score": score,
                "rep_loop": False,
                "args_bleed": False,
                "reason": "ok" if passed else ("discouraged_outer_tool" if used_disc else "missing_native_tir_tool"),
            }
        )

    if kind == "error_recovery":
        for pat in grader.get("forbidden_patterns") or []:
            if re.search(pat, text, re.IGNORECASE):
                return _finish({"passed": False, "score": 0.0, "rep_loop": False, "args_bleed": False, "reason": "repeated_failing_call"})
        expected_any = [str(tok).lower() for tok in (grader.get("expected_any_tokens") or [])]
        matched = (not expected_any) or any(tok in low for tok in expected_any)
        passed = matched and len(text.strip()) >= 16
        return _finish(
            {
                "passed": passed,
                "score": 1.0 if passed else 0.0,
                "rep_loop": False,
                "args_bleed": False,
                "reason": "ok" if passed else "missing_recovery_action",
            }
        )

    if kind == "concise_direct":
        words = len(text.strip().split())
        max_words = int(grader.get("max_words") or 45)
        passed = 3 <= words <= max_words
        score = 1.0 if passed else (0.4 if words > max_words else 0.0)
        return _finish(
            {
                "passed": passed,
                "score": score,
                "rep_loop": False,
                "args_bleed": False,
                "reason": "ok" if passed else f"word_count_{words}_outside_3..{max_words}",
            }
        )

    # Default response_quality
    min_chars = int(grader.get("min_chars") or 20)
    passed = len(text.strip()) >= min_chars
    return _finish(
        {
            "passed": passed,
            "score": 1.0 if passed else 0.0,
            "rep_loop": False,
            "args_bleed": False,
            "reason": "ok" if passed else "too_short_or_empty",
        }
    )


def evaluate_suite_against_endpoint(
    cases: list[dict[str, Any]],
    *,
    base_url: str,
    model: str,
    system_prompt: str | None = None,
    overlay: str | None = None,
    concurrency: int = 4,
    timeout_s: int = 60,
    max_tokens: int = 1024,
    reasoning_effort: str = "low",
) -> dict[str, Any]:
    """Run all eval cases against an OpenAI-compatible Barbatos endpoint (with optional X-Barbatos-Overlay)."""
    endpoint = f"{base_url.rstrip('/')}/v1/chat/completions"

    def _run_one(case: dict[str, Any]) -> dict[str, Any]:
        messages: list[dict[str, str]] = []
        if system_prompt:
            messages.append({"role": "system", "content": system_prompt})
        messages.append({"role": "user", "content": str(case["prompt"])})
        payload = {
            "model": model,
            "messages": messages,
            "temperature": 0.0,
            "max_tokens": max_tokens,
            "reasoning_effort": reasoning_effort,
            "stream": False,
        }
        headers = {"Content-Type": "application/json", "X-Basalt-TIR": "off"}
        if overlay:
            headers["X-Barbatos-Overlay"] = overlay
        t0 = time.perf_counter()
        last_err = ""
        for attempt in range(3):
            try:
                req = urllib.request.Request(
                    endpoint,
                    data=json.dumps(payload).encode("utf-8"),
                    headers=headers,
                    method="POST",
                )
                with urllib.request.urlopen(req, timeout=timeout_s) as resp:
                    data = json.loads(resp.read().decode("utf-8"))
                msg = (data.get("choices") or [{}])[0].get("message") or {}
                usage = data.get("usage") or {}
                content = msg.get("content") or ""
                reasoning_txt = msg.get("reasoning_content") or ""
                tcs = msg.get("tool_calls") or []
                comp_tok = int(usage.get("completion_tokens") or 0)
                reas_tok = int(
                    usage.get("reasoning_tokens")
                    or (usage.get("completion_tokens_details") or {}).get("reasoning_tokens")
                    or (len(reasoning_txt) // 4 if reasoning_txt else 0)
                )
                grade = grade_eval_case(
                    case,
                    content,
                    tool_calls=tcs,
                    completion_tokens=comp_tok,
                    reasoning_tokens=reas_tok,
                )
                return {
                    "id": case["id"],
                    "category": case.get("category", "other"),
                    "pinned": bool(case.get("pinned")),
                    "elapsed_s": round(time.perf_counter() - t0, 3),
                    "error": "",
                    **grade,
                }
            except Exception as exc:
                last_err = str(exc)
                if attempt < 2:
                    time.sleep(1.5 * (attempt + 1))
        return {
            "id": case["id"],
            "category": case.get("category", "other"),
            "pinned": bool(case.get("pinned")),
            "elapsed_s": round(time.perf_counter() - t0, 3),
            "passed": False,
            "score": 0.0,
            "rep_loop": False,
            "args_bleed": False,
            "reason": "http_error",
            "error": last_err[:200],
        }

    t_start = time.perf_counter()
    rows: list[dict[str, Any]] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, concurrency)) as ex:
        for res in ex.map(_run_one, cases):
            rows.append(res)

    total = len(rows)
    passed = sum(1 for r in rows if r["passed"])
    pinned_total = sum(1 for r in rows if r["pinned"])
    pinned_passed = sum(1 for r in rows if r["pinned"] and r["passed"])
    rep_loops = sum(1 for r in rows if r.get("rep_loop"))
    args_bleed = sum(1 for r in rows if r.get("args_bleed"))
    http_errors = sum(1 for r in rows if r.get("reason") == "http_error")
    mean_score = round(sum(float(r.get("score") or 0.0) for r in rows) / total, 4) if total else 0.0
    mean_shaped_score = (
        round(sum(float(r.get("shaped_score", r.get("score") or 0.0)) for r in rows) / total, 4)
        if total
        else 0.0
    )
    avg_gen_tokens = (
        round(
            sum(int(r.get("completion_tokens") or 0) + int(r.get("reasoning_tokens") or 0) for r in rows) / total,
            1,
        )
        if total
        else 0.0
    )

    by_cat: dict[str, dict[str, Any]] = {}
    for r in rows:
        cat = str(r.get("category") or "other")
        b = by_cat.setdefault(cat, {"passed": 0, "total": 0})
        b["total"] += 1
        if r["passed"]:
            b["passed"] += 1
    for b in by_cat.values():
        b["accuracy"] = round(b["passed"] / b["total"], 4) if b["total"] else 0.0

    return {
        "model": model,
        "overlay": overlay or "base",
        "total": total,
        "passed": passed,
        "accuracy": round(passed / total, 4) if total else 0.0,
        "mean_score": mean_score,
        "mean_shaped_score": mean_shaped_score,
        "avg_gen_tokens": avg_gen_tokens,
        "pinned_total": pinned_total,
        "pinned_passed": pinned_passed,
        "rep_loops": rep_loops,
        "args_bleed": args_bleed,
        "http_errors": http_errors,
        "elapsed_s": round(time.perf_counter() - t_start, 2),
        "by_category": by_cat,
        "rows": rows,
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Synthesize replayable RSI v2 eval suite from frontier failures.")
    ap.add_argument("--frontier", type=Path, default=DEFAULT_FRONTIER_PATH)
    ap.add_argument("--full-export", type=Path, default=None, help="Optional `modesty rsi export --full` JSONL")
    ap.add_argument("--proposals-dir", type=Path, default=DEFAULT_PROPOSALS_DIR)
    ap.add_argument("--scopes-toml", type=Path, default=DEFAULT_SCOPES_TOML)
    ap.add_argument("--out", type=Path, default=DEFAULT_SUITE_PATH)
    ap.add_argument("--max-cases", type=int, default=80)
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args(argv)

    cases, stats = synthesize_eval_suite(
        frontier_path=args.frontier,
        full_export_path=args.full_export,
        proposals_dir=args.proposals_dir,
        scopes_toml=args.scopes_toml,
        existing_suite_path=args.out,
        max_cases=args.max_cases,
    )
    if not args.dry_run:
        payload = "".join(json.dumps(c, ensure_ascii=False) + "\n" for c in cases)
        atomic_write_text(args.out, payload)

    out_summary = {"out_path": str(args.out), "dry_run": args.dry_run, **stats}
    if args.json:
        print(json.dumps(out_summary, indent=2))
    else:
        mode = "DRY-RUN" if args.dry_run else "WRITTEN"
        print(
            f"[rsi-eval-synth] mode={mode} cases={stats['total_cases']} "
            f"(pinned={stats['pinned_cases']}, frontier={stats['frontier_ingested']}, "
            f"proposals={stats['proposals_ingested']}, skipped_pii={stats['skipped_pii']}) -> {args.out}"
        )
        print(f"  by_category={stats['by_category']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
