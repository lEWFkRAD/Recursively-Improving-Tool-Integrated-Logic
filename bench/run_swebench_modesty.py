#!/usr/bin/env python3
"""Deterministic SWE-bench Lite evaluator for Modesty + Basalt TIR v4.

Creates a clean git checkout at each task's official `base_commit`, runs `modesty --yolo`
on the official `problem_statement`, captures `git diff`, applies the official `test_patch`,
and executes every `FAIL_TO_PASS` and `PASS_TO_PASS` test function to verify resolution.
"""
from __future__ import annotations

import argparse
import json
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

ALL_TASKS_JSON = Path.home() / "modesty-bench" / "swebench_lite_all.json"
SYMPY_REPO = Path.home() / "modesty-bench" / "swebench" / "sympy"
WORK_ROOT = Path.home() / "modesty-bench" / "swebench" / "work"
MODESTY_BIN = Path(__file__).resolve().parent.parent / "target" / "release" / "modesty"

DEFAULT_IDS = [
    "sympy__sympy-24909",
    "sympy__sympy-24213",
    "sympy__sympy-24152",
    "sympy__sympy-24102",
    "sympy__sympy-24066",
]


def parse_test_files_from_patch(test_patch: str) -> list[str]:
    files = []
    for line in test_patch.splitlines():
        if line.startswith("+++ b/"):
            p = line[6:].strip()
            if p not in files:
                files.append(p)
    return files


def run_sympy_tests(repo_dir: Path, test_files: list[str], test_funcs: list[str]) -> tuple[bool, str]:
    """Run specific SymPy test functions directly via sympy.utilities.runtests or direct import."""
    code = f"""
import importlib.util, sys, traceback
sys.path.insert(0, {str(repo_dir)!r})
files = {test_files!r}
targets = {test_funcs!r}
found = {{}}
for rel in files:
    spec = importlib.util.spec_from_file_location("mod_" + rel.replace("/", "_").replace(".", "_"), {str(repo_dir)!r} + "/" + rel)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    for name in targets:
        if hasattr(mod, name):
            found[name] = getattr(mod, name)
missing = [t for t in targets if t not in found]
if missing:
    print("MISSING:", missing)
    sys.exit(2)
failed = []
for name in targets:
    try:
        found[name]()
        print("PASS:", name)
    except Exception:
        failed.append(name)
        print("FAIL:", name)
        traceback.print_exc()
if failed:
    sys.exit(1)
print(f"ALL_OK {{len(targets)}}/{{len(targets)}}")
"""
    proc = subprocess.run(
        [sys.executable, "-c", code],
        cwd=str(repo_dir),
        capture_output=True,
        text=True,
        timeout=90,
    )
    out = ((proc.stdout or "") + "\n" + (proc.stderr or "")).strip()
    return proc.returncode == 0, out


def prepare_worktree(instance_id: str, base_commit: str) -> Path:
    """Export an isolated single-commit git repo at `base_commit` so future fix commits are never visible."""
    WORK_ROOT.mkdir(parents=True, exist_ok=True)
    wt = WORK_ROOT / instance_id
    if wt.exists():
        subprocess.run(
            ["git", "-C", str(SYMPY_REPO), "worktree", "remove", "--force", str(wt)],
            capture_output=True,
        )
        shutil.rmtree(wt, ignore_errors=True)
    wt.mkdir(parents=True, exist_ok=True)
    archive = subprocess.run(
        ["git", "-C", str(SYMPY_REPO), "archive", "--format=tar", base_commit],
        check=True,
        capture_output=True,
    )
    subprocess.run(
        ["tar", "-xf", "-", "-C", str(wt)],
        input=archive.stdout,
        check=True,
        capture_output=True,
    )
    subprocess.run(["git", "-C", str(wt), "init", "-q"], check=True, capture_output=True)
    subprocess.run(["git", "-C", str(wt), "config", "user.email", "bench@modesty.local"], check=True, capture_output=True)
    subprocess.run(["git", "-C", str(wt), "config", "user.name", "Modesty Bench"], check=True, capture_output=True)
    subprocess.run(["git", "-C", str(wt), "add", "-A"], check=True, capture_output=True)
    subprocess.run(["git", "-C", str(wt), "commit", "-q", "-m", f"base {base_commit[:12]}"], check=True, capture_output=True)
    return wt


def evaluate_task(task: dict, timeout_s: int = 240) -> dict:
    iid = task["instance_id"]
    base_commit = task["base_commit"]
    test_patch = task["test_patch"]
    f2p = json.loads(task["FAIL_TO_PASS"])
    p2p = json.loads(task["PASS_TO_PASS"])
    test_files = parse_test_files_from_patch(test_patch)

    print(f"\n[swebench] === {iid} (base={base_commit[:8]}, f2p={len(f2p)}, p2p={len(p2p)}) ===", flush=True)
    wt = prepare_worktree(iid, base_commit)

    prompt = (
        f"You are solving a real SymPy GitHub issue in the git repository at {wt}.\n\n"
        f"Issue description:\n{task['problem_statement']}\n\n"
        "Instructions:\n"
        "1. Locate the relevant source file(s) using `search_files` / `read_file`.\n"
        "2. Diagnose the root cause concisely and immediately apply a clean, minimal fix using `edit_file`.\n"
        "3. Run a fast targeted reproduction and unit test via `terminal` (`python3 -c ...`) to verify your fix and ensure no regressions.\n"
        "4. Stop as soon as tests pass and summarize your fix in 2-3 sentences."
    )

    t0 = time.time()
    timed_out = False
    try:
        proc = subprocess.run(
            [str(MODESTY_BIN), "--auto-approve", "--persona", "coder", "--cwd", str(wt), "ask", prompt],
            capture_output=True,
            text=True,
            timeout=timeout_s,
        )
        combined_log = (proc.stdout or "") + "\n" + (proc.stderr or "")
    except subprocess.TimeoutExpired as exc:
        timed_out = True
        out_s = exc.stdout.decode("utf-8", "replace") if isinstance(exc.stdout, bytes) else (exc.stdout or "")
        err_s = exc.stderr.decode("utf-8", "replace") if isinstance(exc.stderr, bytes) else (exc.stderr or "")
        combined_log = out_s + "\n" + err_s
    elapsed_s = round(time.time() - t0, 2)
    tir_hops = len(re.findall(r"\[TIR ", combined_log))
    m_done = re.search(r"tir_hops=(\d+)\s+rollbacks=(\d+)\s+decode=([0-9.]+)", combined_log)
    if m_done:
        tir_hops = max(tir_hops, int(m_done.group(1)))
    decode_tps = float(m_done.group(3)) if m_done else 0.0

    # Capture agent's git diff (excluding untracked junk)
    agent_diff = subprocess.run(
        ["git", "-C", str(wt), "diff"],
        capture_output=True,
        text=True,
    ).stdout

    # Reset test files to base_commit before applying official test_patch so agent edits to tests don't conflict
    if test_files:
        subprocess.run(
            ["git", "-C", str(wt), "checkout", "--", *test_files],
            capture_output=True,
        )
    apply_tp = subprocess.run(
        ["git", "-C", str(wt), "apply", "-"],
        input=test_patch,
        capture_output=True,
        text=True,
    )
    if apply_tp.returncode != 0:
        return {
            "instance_id": iid,
            "resolved": False,
            "elapsed_s": elapsed_s,
            "tir_hops": tir_hops,
            "decode_tps": decode_tps,
            "diff_lines": len(agent_diff.splitlines()),
            "error": f"test_patch apply failed: {apply_tp.stderr[:200]}",
        }

    f2p_ok, f2p_out = run_sympy_tests(wt, test_files, f2p)
    p2p_ok, p2p_out = (True, "no p2p") if not p2p else run_sympy_tests(wt, test_files, p2p)
    resolved = bool(f2p_ok and p2p_ok and agent_diff.strip())

    print(
        f"[swebench] {iid}: resolved={resolved} | f2p={f2p_ok} | p2p={p2p_ok} | "
        f"timed_out={timed_out} | diff_lines={len(agent_diff.splitlines())} | "
        f"time={elapsed_s}s | tir_hops={tir_hops} | decode={decode_tps:.1f} tok/s",
        flush=True,
    )
    return {
        "instance_id": iid,
        "resolved": resolved,
        "f2p_ok": f2p_ok,
        "p2p_ok": p2p_ok,
        "timed_out": timed_out,
        "elapsed_s": elapsed_s,
        "tir_hops": tir_hops,
        "decode_tps": decode_tps,
        "diff_lines": len(agent_diff.splitlines()),
        "f2p_tail": f2p_out[-300:],
        "p2p_tail": p2p_out[-200:],
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--ids", default=",".join(DEFAULT_IDS))
    ap.add_argument("--runs", type=int, default=1, help="Number of replicate trials per task (default 1)")
    ap.add_argument("--out-json", default=str(Path(__file__).resolve().parent.parent / "reports" / "swebench_lite.json"))
    args = ap.parse_args()

    wanted = [x.strip() for x in args.ids.split(",") if x.strip()]
    runs = max(1, int(args.runs))
    all_rows = {r["instance_id"]: r for r in json.loads(ALL_TASKS_JSON.read_text())}
    results = []
    t0 = time.time()
    for run_idx in range(1, runs + 1):
        for iid in wanted:
            if iid not in all_rows:
                print(f"Skipping unknown instance_id: {iid}", flush=True)
                continue
            r = evaluate_task(all_rows[iid])
            r["run"] = run_idx
            results.append(r)

    n_res = sum(1 for r in results if r["resolved"])
    summary = {
        "benchmark": "SWE-bench Lite (SymPy 2022-2023 subset)",
        "harness": "Modesty + Basalt TIR v4 (kernel_merge)",
        "replicates": runs,
        "resolved": n_res,
        "total": len(results),
        "pass_rate_pct": round(100.0 * n_res / max(1, len(results)), 2),
        "mean_elapsed_s": round(sum(r["elapsed_s"] for r in results) / max(1, len(results)), 2),
        "total_tir_hops": sum(r["tir_hops"] for r in results),
        "elapsed_total_s": round(time.time() - t0, 2),
        "tasks": results,
    }
    out = Path(args.out_json)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({k: v for k, v in summary.items() if k != "tasks"}, indent=2), flush=True)


if __name__ == "__main__":
    main()
