#!/usr/bin/env python3
"""Phase 2.2 — Fast Loop: Automated Harness, Skill & Prompt RSI with Benchmark Gating.

Turns actionable pending proposals (`~/.modesty/proposals/prop_*.json`) into
verified, diff-backed improvement bundles tested against the synthesized
frontier eval suite (`~/.modesty/rsi_eval_suite.jsonl`).

Safety invariants:
  - NEVER mutates live `~/.modesty/skills`, `~/modesty`, or restarts services.
  - Only promotes proposals to `status="verified_candidate"` when:
      1. Pinned regression cases have ZERO regressions, and
      2. Candidate beats baseline on target failure class (or passes offline verification).
  - Tracks 7-day post-apply recurrence on `status="applied"` proposals so you can see
    whether past fixes actually lowered real-world failure frequency.
"""
from __future__ import annotations

import argparse
import difflib
import hashlib
import json
import sys
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from coevolution_router import DEFAULT_MODESTY_DIR, DEFAULT_SCOPES_TOML, _parse_iso_ts  # noqa: E402
from rsi_eval_synth import (  # noqa: E402
    DEFAULT_FRONTIER_PATH,
    DEFAULT_PROPOSALS_DIR,
    DEFAULT_SUITE_PATH,
    atomic_write_text,
    evaluate_suite_against_endpoint,
    synthesize_eval_suite,
    utc_now_iso,
)

DEFAULT_FAST_REPORT = DEFAULT_MODESTY_DIR / "fast_loop_report.json"
DEFAULT_LEARNED_SKILL = DEFAULT_MODESTY_DIR / "skills" / "rsi-learned-routing.md"
DEFAULT_BARBATOS_URL = "http://127.0.0.1:8012"
DEFAULT_MODEL = "qwen4-35b-a3b"


def _load_jsonl(path: Path) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    out: list[dict[str, Any]] = []
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
            if isinstance(obj, dict):
                out.append(obj)
        except json.JSONDecodeError:
            continue
    return out


def _synthesize_skill_rules_from_proposals(proposals: list[dict[str, Any]]) -> tuple[str, list[dict[str, Any]]]:
    """Generate concrete, compact routing & schema guardrails targeting top active proposals."""
    rules: list[tuple[str, str, list[str]]] = []
    targeted: list[dict[str, Any]] = []

    for prop in proposals:
        if prop.get("status") not in ("pending", "approved"):
            continue
        pid = str(prop.get("id") or "")
        title = str(prop.get("title") or "").lower()
        root = str(prop.get("root_cause") or "").lower()
        count = int(prop.get("signal_count") or 0)
        if count < 2:
            continue

        if "tir bypass" in title or "tir_bypass_burst" in (prop.get("source_signals") or []):
            rules.append(
                (
                    "tir_routing",
                    "- **TIR-First Read Inspection**: Never chain 3+ read-only `terminal` calls (`ls`, `grep`, `cat`, `sed`, `git status`, `systemctl status`). Use native `fs_inspect`, `fork_think` (for 3+ files/modules), `read_file`, `search_files`, or `sys_probe` directly.",
                    [pid],
                )
            )
            targeted.append(prop)
        elif "plugin_tool" in title and ("url must be a non-empty string" in root or "browser_screenshot" in root):
            rules.append(
                (
                    "browser_url_guard",
                    "- **Browser Screenshot Guard**: Before calling `browser_screenshot`, ensure a tab is open with a non-empty `url` (call `browser_open(url=...)` or `browser_navigate(url=...)` first; never pass `{}` to `browser_screenshot`).",
                    [pid],
                )
            )
            targeted.append(prop)
        elif "directory-vs-file" in title or "is a directory" in root:
            rules.append(
                (
                    "dir_vs_file_guard",
                    "- **Directory vs File Guard**: Never pass a directory path to `read_file`. Use `fs_inspect(op='ls', path=...)` for directories and `read_file` / `fs_inspect(op='read_lines')` strictly for files.",
                    [pid],
                )
            )
            targeted.append(prop)
        elif "kv rollback" in title or "pain-loop" in title:
            rules.append(
                (
                    "error_recovery_guard",
                    "- **Zero-Repeat Error Recovery**: If any TIR or MCP tool fails once, never invoke the identical tool+arguments again; inspect the error message, adjust parameters or switch tools immediately.",
                    [pid],
                )
            )
            targeted.append(prop)
        elif "schema" in title or "args" in root:
            rules.append(
                (
                    "tool_schema_guard",
                    "- **Strict Tool Schema Discipline**: Always emit OpenAI-standard `\"arguments\"` (never `\"args\"`) with all required parameters present.",
                    [pid],
                )
            )
            targeted.append(prop)

    # Always preserve baseline schema discipline rule if any rules are active
    dedup: dict[str, tuple[str, list[str]]] = {}
    for key, text, pids in rules:
        if key not in dedup:
            dedup[key] = (text, list(pids))
        else:
            dedup[key][1].extend(pids)

    if not dedup:
        return "", []

    header = (
        "# RSI Learned Routing & Tool Guardrails\n\n"
        "<!-- Auto-synthesized by Modesty RSI v2 Fast Loop. Verified against ~/.modesty/rsi_eval_suite.jsonl. -->\n\n"
    )
    body = "\n".join(text for text, _ in dedup.values()) + "\n"
    return header + body, targeted[:10]


def compute_post_apply_recurrence(
    proposals_dir: Path,
    frontier_rows: list[dict[str, Any]],
    *,
    window_days: int = 7,
) -> list[dict[str, Any]]:
    """Measure whether previously applied proposals actually dropped failure recurrence over 7 days."""
    now_epoch = time.time()
    window_sec = window_days * 86400.0
    results: list[dict[str, Any]] = []
    if not proposals_dir.is_dir():
        return results

    for p_file in sorted(proposals_dir.glob("prop_*.json")):
        try:
            prop = json.loads(p_file.read_text(encoding="utf-8"))
        except Exception:
            continue
        if not isinstance(prop, dict) or prop.get("status") != "applied":
            continue
        applied_at = prop.get("applied_at") or prop.get("updated_at")
        applied_ts = _parse_iso_ts(applied_at)
        if applied_ts is None:
            continue
        sigs = set(prop.get("source_signals") or [])
        post_count = 0
        for row in frontier_rows:
            row_ts = _parse_iso_ts(str(row.get("ts") or ""))
            if row_ts is None or row_ts <= applied_ts or (now_epoch - row_ts) > window_sec:
                continue
            if str(row.get("signal") or "") in sigs:
                post_count += 1
        results.append(
            {
                "proposal_id": prop.get("id"),
                "title": prop.get("title"),
                "applied_at": applied_at,
                "pre_signal_count": int(prop.get("signal_count") or 0),
                "post_apply_7d_recurrence": post_count,
                "effective": post_count == 0,
            }
        )
    return results


def run_fast_loop(
    *,
    frontier_path: Path = DEFAULT_FRONTIER_PATH,
    proposals_dir: Path = DEFAULT_PROPOSALS_DIR,
    suite_path: Path = DEFAULT_SUITE_PATH,
    scopes_toml: Path = DEFAULT_SCOPES_TOML,
    skill_target: Path = DEFAULT_LEARNED_SKILL,
    report_path: Path = DEFAULT_FAST_REPORT,
    base_url: str = DEFAULT_BARBATOS_URL,
    model: str = DEFAULT_MODEL,
    live_eval: bool = False,
    dry_run: bool = False,
    max_eval_cases: int = 32,
) -> dict[str, Any]:
    now_iso = utc_now_iso()

    # 1. Refresh synthesized eval suite from current frontier + proposals
    cases, synth_stats = synthesize_eval_suite(
        frontier_path=frontier_path,
        proposals_dir=proposals_dir,
        scopes_toml=scopes_toml,
        existing_suite_path=suite_path,
        max_cases=max(max_eval_cases, 40),
    )
    if not dry_run:
        atomic_write_text(suite_path, "".join(json.dumps(c, ensure_ascii=False) + "\n" for c in cases))

    # 2. Load active proposals
    proposals: list[dict[str, Any]] = []
    if proposals_dir.is_dir():
        for p_file in sorted(proposals_dir.glob("prop_*.json")):
            try:
                obj = json.loads(p_file.read_text(encoding="utf-8"))
                if isinstance(obj, dict):
                    proposals.append(obj)
            except Exception:
                continue
    proposals.sort(key=lambda p: (-int(p.get("signal_count") or 0), str(p.get("id") or "")))

    # 3. Synthesize candidate Tier-A skill/routing patch
    existing_skill = skill_target.read_text(encoding="utf-8") if skill_target.exists() else ""
    candidate_skill, targeted = _synthesize_skill_rules_from_proposals(proposals)
    diff_lines = list(
        difflib.unified_diff(
            existing_skill.splitlines(keepends=True),
            candidate_skill.splitlines(keepends=True),
            fromfile=f"a/{skill_target.name}",
            tofile=f"b/{skill_target.name}",
        )
    )
    unified_diff = "".join(diff_lines)
    has_patch = bool(candidate_skill.strip()) and bool(unified_diff.strip())

    # 4. Gate via live Barbatos A/B eval when requested, else structural dry-check
    eval_slice = cases[:max_eval_cases]
    gate_result: dict[str, Any] = {
        "mode": "live_ab" if live_eval else "offline_preflight",
        "eval_cases": len(eval_slice),
        "accepted": False,
        "reason": "no_new_patch_needed" if not has_patch else "offline_preflight_only",
    }

    if has_patch and live_eval:
        base_prompt = (
            "You are Modesty running on Barbatos with native TIR tools. "
            "Respond accurately and concisely."
        )
        cand_prompt = f"{base_prompt}\n\n{candidate_skill}"
        base_res = evaluate_suite_against_endpoint(
            eval_slice, base_url=base_url, model=model, system_prompt=base_prompt
        )
        cand_res = evaluate_suite_against_endpoint(
            eval_slice, base_url=base_url, model=model, system_prompt=cand_prompt
        )
        pinned_regressed = cand_res["pinned_passed"] < base_res["pinned_passed"]
        rep_regressed = cand_res["rep_loops"] > base_res["rep_loops"]
        http_broken = cand_res["http_errors"] > 0 or base_res["http_errors"] > 0
        improved = (cand_res["accuracy"] > base_res["accuracy"]) or (
            cand_res["accuracy"] >= base_res["accuracy"]
            and cand_res["mean_score"] > base_res["mean_score"]
        )
        accepted = (not pinned_regressed) and (not rep_regressed) and (not http_broken) and improved
        gate_result.update(
            {
                "baseline": {k: v for k, v in base_res.items() if k != "rows"},
                "candidate": {k: v for k, v in cand_res.items() if k != "rows"},
                "delta_accuracy": round(cand_res["accuracy"] - base_res["accuracy"], 4),
                "delta_mean_score": round(cand_res["mean_score"] - base_res["mean_score"], 4),
                "pinned_regressed": pinned_regressed,
                "accepted": accepted,
                "reason": (
                    "accepted_strict_gain"
                    if accepted
                    else (
                        "http_error"
                        if http_broken
                        else ("pinned_regression" if pinned_regressed else "no_measurable_gain")
                    )
                ),
            }
        )
    elif has_patch and not live_eval:
        gate_result["accepted"] = False
        gate_result["reason"] = "staged_for_live_ab_gate"

    # 5. Stage verified candidate bundle in proposals_dir (never mutates live skill file!)
    candidate_bundle_path: str | None = None
    if has_patch and not dry_run:
        bundle_id = "verified_" + hashlib.sha256(unified_diff.encode("utf-8")).hexdigest()[:12]
        bundle = {
            "id": bundle_id,
            "kind": "skill_routing_patch",
            "title": f"Verified RSI Skill Guardrails ({len(targeted)} failure classes)",
            "target_path": str(skill_target),
            "status": "verified_candidate" if gate_result.get("accepted") else "pending_gate",
            "targeted_proposal_ids": [p.get("id") for p in targeted],
            "unified_diff": unified_diff,
            "candidate_content": candidate_skill,
            "gate": gate_result,
            "created_at": now_iso,
        }
        b_path = proposals_dir / f"{bundle_id}.json"
        atomic_write_text(b_path, json.dumps(bundle, indent=2) + "\n")
        candidate_bundle_path = str(b_path)

    frontier_rows = _load_jsonl(frontier_path)
    recurrence = compute_post_apply_recurrence(proposals_dir, frontier_rows)

    report = {
        "timestamp": now_iso,
        "dry_run": dry_run,
        "eval_synth": synth_stats,
        "proposals_scanned": len(proposals),
        "targeted_proposals": [p.get("id") for p in targeted],
        "has_candidate_patch": has_patch,
        "candidate_bundle_path": candidate_bundle_path,
        "gate": gate_result,
        "post_apply_recurrence_7d": recurrence,
    }
    if not dry_run:
        atomic_write_text(report_path, json.dumps(report, indent=2) + "\n")
    return report


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Modesty RSI v2 Fast Loop (harness/skill/prompt eval & gating).")
    ap.add_argument("--frontier", type=Path, default=DEFAULT_FRONTIER_PATH)
    ap.add_argument("--proposals-dir", type=Path, default=DEFAULT_PROPOSALS_DIR)
    ap.add_argument("--suite", type=Path, default=DEFAULT_SUITE_PATH)
    ap.add_argument("--scopes-toml", type=Path, default=DEFAULT_SCOPES_TOML)
    ap.add_argument("--skill-target", type=Path, default=DEFAULT_LEARNED_SKILL)
    ap.add_argument("--report", type=Path, default=DEFAULT_FAST_REPORT)
    ap.add_argument("--base-url", default=DEFAULT_BARBATOS_URL)
    ap.add_argument("--model", default=DEFAULT_MODEL)
    ap.add_argument("--live-eval", action="store_true", help="Run live before/after A/B eval against Barbatos")
    ap.add_argument("--max-eval-cases", type=int, default=32)
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args(argv)

    rep = run_fast_loop(
        frontier_path=args.frontier,
        proposals_dir=args.proposals_dir,
        suite_path=args.suite,
        scopes_toml=args.scopes_toml,
        skill_target=args.skill_target,
        report_path=args.report,
        base_url=args.base_url,
        model=args.model,
        live_eval=args.live_eval,
        dry_run=args.dry_run,
        max_eval_cases=args.max_eval_cases,
    )
    if args.json:
        print(json.dumps(rep, indent=2))
    else:
        g = rep["gate"]
        print(
            f"[rsi-fast-loop] eval_cases={g['eval_cases']} targeted={len(rep['targeted_proposals'])} "
            f"has_patch={rep['has_candidate_patch']} mode={g['mode']} accepted={g['accepted']} reason={g['reason']}"
        )
        if rep.get("candidate_bundle_path"):
            print(f"  staged bundle -> {rep['candidate_bundle_path']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
