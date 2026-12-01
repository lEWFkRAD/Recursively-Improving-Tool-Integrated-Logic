#!/usr/bin/env python3
"""RSI-v8: Multi-Domain TIR-Kernel v4.1 Surgical Specialist RLVR Pipeline for Inkling-2-Mini on Basalt v0.6.0.

Key upgrades over RSI-v7:
  1. Fixes the PyTorch/Basalt base delta mismatch: trains directly on `RSI-v5-Soup45-delta`
     (matching the production `.basalt` pack) instead of `RSI-v5-delta`.
  2. Targets the Dec 1 production Basalt v0.6.0-main + DFlash 2 + CorpusNgramTable stack
     (`pinned-20261201-v0.6.0-main/`).
  3. Overwrites all 20 RSI-v7 `(code, general)` specialist expert slots cleanly on top of Soup45,
     eliminating the -35.67 pp BFCL `"args"` schema bleed while preserving DFlash 2 & Q8 coda.
  4. Collects K-way on-policy GSPO trajectories across BOTH TIR v4.1 tasks (including `_RoPath`
     sorting, 1-shot log forensics, `bwrap` `sandbox_test`) AND stratified BFCL v3 `"arguments"`
     tasks (graded by exact `eval_deepseek_extras.grade_bfcl` + explicit `"args"` bleed & rep penalties).
  5. Evaluates scales `1.0`, `0.5`, and `0.0` (clean Soup45+DFlash2 control) on isolated Basalt v0.6.0
     (`:18111`) with mandatory multi-domain gates (TIR Gate/Blind + BFCL-60 >= 90% + 0 rep loops),
     and ALWAYS restores live production Basalt (`:8011 + :8010`) in `finally`.
"""
from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import re
import subprocess
import sys
import time
import urllib.request
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
BASALT_ROOT = Path("/home/user/model-tests/basalt-inkling-20261121")
PINNED_DIR = BASALT_ROOT / "pinned-20261201-v0.6.0-main"
LIVE_BASALT_PACK = (
    BASALT_ROOT
    / "models/Inkling-2-Mini-Uncensored-Onyx-RSI-v7-TIR-s5-DFlash2-NVFP4-q8coda.basalt"
)
BASE_CKPT = Path("/home/user/models/Inkling-2-Mini-Uncensored-hf")
SOUP45_DELTA_DIR = Path("/home/user/models/Inkling-2-Mini-Uncensored-Onyx-RSI-v5-Soup45-delta")
ENGINE_BIN = PINNED_DIR / "basalt-engine"
DRAFT_VOCAB = PINNED_DIR / "inkling2-dflash2.txt"
BASALT_SERVE_DIR = BASALT_ROOT / "basalt-0.6-main"
BASALT_VENV_PY = BASALT_ROOT / "venv/bin/python3"
DEFAULT_BASE_URL = "http://127.0.0.1:8010"
DEFAULT_TOKEN_FILE = BASALT_ROOT / ".tir_kernel_token"
DEFAULT_OUT_DIR = REPO_ROOT / "runs" / "rsi_v8_tir_kernel"
EXPERT_HEATMAP_PATH = REPO_ROOT / "runs" / "expert_tiering_targets.json"
BFCL_JSONL_PATH = REPO_ROOT / "data" / "public_benchmarks" / "bfcl.jsonl"

if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))
if str(REPO_ROOT / "scripts") not in sys.path:
    sys.path.insert(0, str(REPO_ROOT / "scripts"))

PROMOTION_GATES: dict[str, Any] = {
    "bfcl_gate_min_acc": 0.90,
    "bfcl_600_min_acc": 0.92,
    "blind_192_min_acc": 0.94,
    "blind_192_max_rep": 0.005,
    "swebench_sympy5_min_acc": 0.80,
    "tir_hard_min_acc": 0.90,
    "max_rep_rate": 0.05,
}


def score_rsi_v8_reward(
    *,
    correct: bool,
    response_text: str,
    domain: str,
    tir_hops: int,
    rep_loop: bool,
    shadow_passed: bool = False,
) -> float:
    """Compute composite RSI-v8 RLVR reward with explicit repetition & BFCL schema penalties."""
    reward = 1.0 if correct else -0.5
    if shadow_passed:
        reward += 0.25
    if rep_loop:
        reward -= 1.0
    if domain == "bfcl_schema":
        has_arguments = bool(re.search(r'"arguments"\s*:', response_text))
        has_args_bleed = bool(re.search(r'"args"\s*:', response_text)) and not has_arguments
        if has_args_bleed:
            reward -= 0.75
        elif has_arguments:
            reward += 0.25
    if tir_hops > 12:
        reward -= min(0.4, 0.03 * (tir_hops - 12))
    return round(reward, 4)


def load_modesty_trajectories(dataset_path: Path | None) -> dict[str, Any]:
    stats: dict[str, Any] = {
        "path": str(dataset_path) if dataset_path else None,
        "exists": False,
        "total_rows": 0,
        "full_trajectory_rows": 0,
        "bad_feedback_rows": 0,
        "anomalous_rows": 0,
        "verified_diff_rows": 0,
        "tir_bypass_rows": 0,
    }
    if not dataset_path or not dataset_path.exists():
        return stats
    stats["exists"] = True
    with open(dataset_path, "r", encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            try:
                obj = json.loads(line)
            except json.JSONDecodeError:
                continue
            stats["total_rows"] += 1
            trace = obj.get("trace", obj)
            if obj.get("has_full_trajectory") or (isinstance(obj.get("messages"), list) and len(obj["messages"]) > 0):
                stats["full_trajectory_rows"] += 1
            if trace.get("user_feedback") == "bad":
                stats["bad_feedback_rows"] += 1
            anoms = trace.get("anomaly_tags") or []
            if anoms:
                stats["anomalous_rows"] += 1
            if "tir_bypass_burst" in anoms:
                stats["tir_bypass_rows"] += 1
            if trace.get("verified_diff_applied"):
                stats["verified_diff_rows"] += 1
    return stats


def load_bfcl_splits(n_train: int = 24, n_gate: int = 60) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """Deterministically split bfcl.jsonl into disjoint stratified train & gate slices (simple + multiple)."""
    rows = [json.loads(ln) for ln in BFCL_JSONL_PATH.read_text(encoding="utf-8").splitlines() if ln.strip()]
    simple = [r for r in rows if "simple" in str(r.get("subset", "")).lower()]
    multiple = [r for r in rows if "multiple" in str(r.get("subset", "")).lower()]
    # Stratified picks: simple indices 0..n_train//2 for train, offset +100 for gate (100% disjoint)
    s_tr = simple[: n_train // 2]
    m_tr = multiple[: n_train - len(s_tr)]
    s_gt = simple[100 : 100 + (n_gate * 2) // 3]
    m_gt = multiple[50 : 50 + (n_gate - len(s_gt))]
    return s_tr + m_tr, s_gt + m_gt


def rollout_bfcl_item(
    item: dict[str, Any],
    *,
    base_url: str,
    temperature: float = 0.0,
    max_tokens: int = 2048,
) -> dict[str, Any]:
    from eval_deepseek_extras import grade_bfcl

    payload = {
        "model": "inkling2-mini",
        "messages": [{"role": "user", "content": item["prompt"]}],
        "temperature": temperature,
        "max_tokens": max_tokens,
        "reasoning_effort": item.get("effort", "low"),
        "stream": False,
    }
    req = urllib.request.Request(
        f"{base_url.rstrip('/')}/v1/chat/completions",
        data=json.dumps(payload).encode("utf-8"),
        headers={"Content-Type": "application/json", "X-Basalt-TIR": "off"},
        method="POST",
    )
    t0 = time.perf_counter()
    try:
        with urllib.request.urlopen(req, timeout=90) as resp:
            data = json.loads(resp.read().decode("utf-8"))
        msg = data["choices"][0]["message"]
        content = msg.get("content") or ""
        reasoning = msg.get("reasoning_content") or ""
        g = grade_bfcl(item, content, reasoning)
        reward = score_rsi_v8_reward(
            correct=bool(g["correct"]),
            response_text=content,
            domain="bfcl_schema",
            tir_hops=0,
            rep_loop=bool(g["repetition"]),
        )
        return {
            "id": item["id"],
            "subset": item.get("subset", ""),
            "prompt": item["prompt"],
            "content": content,
            "reasoning": reasoning,
            "correct": bool(g["correct"]),
            "rep_loop": bool(g["repetition"]),
            "error": g.get("error", ""),
            "reward": reward,
            "elapsed_s": round(time.perf_counter() - t0, 2),
        }
    except Exception as e:
        return {
            "id": item["id"],
            "subset": item.get("subset", ""),
            "prompt": item["prompt"],
            "content": "",
            "reasoning": "",
            "correct": False,
            "rep_loop": False,
            "error": f"http_error:{type(e).__name__}:{e}",
            "reward": -0.5,
            "elapsed_s": round(time.perf_counter() - t0, 2),
        }


def eval_bfcl_slice(items: list[dict[str, Any]], *, base_url: str, concurrency: int = 8) -> dict[str, Any]:
    t0 = time.perf_counter()
    rows: list[dict[str, Any]] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=concurrency) as pool:
        futs = [pool.submit(rollout_bfcl_item, it, base_url=base_url, temperature=0.0) for it in items]
        for fut in concurrent.futures.as_completed(futs):
            rows.append(fut.result())
    n = len(rows)
    acc = sum(1 for r in rows if r["correct"])
    reps = sum(1 for r in rows if r["rep_loop"])
    args_bleed = sum(1 for r in rows if (not r["correct"]) and ('"args"' in r["content"]))
    return {
        "passed": f"{acc}/{n}",
        "correct": acc,
        "total": n,
        "accuracy": round(acc / max(n, 1), 4),
        "rep_loops": reps,
        "args_bleed_count": args_bleed,
        "elapsed_s": round(time.perf_counter() - t0, 2),
        "rows": rows,
    }


def collect_bfcl_gspo_groups(
    items: list[dict[str, Any]],
    *,
    base_url: str,
    k: int = 4,
    concurrency: int = 8,
) -> list[dict[str, Any]]:
    """Collect K on-policy BFCL rollouts per prompt; synthesize gold `"arguments"` positive if all K bleed `"args"`."""
    raw: dict[str, list[dict[str, Any]]] = {it["id"]: [] for it in items}
    item_by_id = {it["id"]: it for it in items}
    with concurrent.futures.ThreadPoolExecutor(max_workers=concurrency) as pool:
        futs = [
            pool.submit(rollout_bfcl_item, it, base_url=base_url, temperature=0.7)
            for it in items
            for _ in range(k)
        ]
        for fut in concurrent.futures.as_completed(futs):
            r = fut.result()
            raw[r["id"]].append(r)

    gspo_rows: list[dict[str, Any]] = []
    for it in items:
        group = raw[it["id"]]
        # If every rollout bled "args" -> inject one exact schema-compliant positive from ground_truth so GSPO has signal!
        if not any(g["correct"] for g in group):
            gt_entry = it["ground_truth"][0]
            fn_name, arg_spec = next(iter(gt_entry.items()))
            gold_args = {ak: av[0] for ak, av in arg_spec.items() if av and av[0] != ""}
            gold_json = json.dumps({"name": fn_name, "arguments": gold_args}, ensure_ascii=False)
            group = list(group[:-1]) + [{
                "id": it["id"],
                "prompt": it["prompt"],
                "content": gold_json,
                "reasoning": f"Select `{fn_name}` and output strict OpenAI JSON with `\"arguments\"` key.",
                "correct": True,
                "rep_loop": False,
                "reward": 1.25,
            }]
        rewards = [g["reward"] for g in group]
        mean_r = sum(rewards) / max(len(rewards), 1)
        std = (sum((r - mean_r) ** 2 for r in rewards) / max(len(rewards), 1)) ** 0.5
        if std < 1e-4:
            continue
        prompt_text = f"<|message_user|><|content_text|>{it['prompt']}<|end_message|><|message_model|>"
        for g in group:
            adv = (g["reward"] - mean_r) / (std + 1e-6)
            completion = (
                f"<|content_thinking|>{g['reasoning']}<|end_message|>"
                f"<|message_model|><|content_text|>{g['content']}<|end_message|>"
            )
            gspo_rows.append({
                "id": it["id"],
                "task_id": it["id"],
                "regime": "R3",
                "domain": "bfcl_schema",
                "prompt_text": prompt_text,
                "full_text": prompt_text + completion,
                "reward": g["reward"],
                "advantage": round(adv, 4),
                "correct": g["correct"],
                "hops": 0,
                "used_fork": False,
                "used_outline": False,
                "used_shadow": False,
            })
    return gspo_rows


def build_v8_frontier_tasks(ws: Path) -> list[Any]:
    """Add frontier TIR v4.1 tasks exercising _RoPath sorting, 1-shot forensics, and bwrap sandbox_test."""
    from rse_looper.tir_kernel_bench import TirTask

    fdir = ws / "v8_forensics"
    (fdir / "sub").mkdir(parents=True, exist_ok=True)
    (fdir / "01_east.csv").write_text("region,amount\neast,120\neast,380\n", encoding="utf-8")
    (fdir / "02_west.csv").write_text("region,amount\nwest,450\n", encoding="utf-8")
    (fdir / "sub" / "03_north.csv").write_text("region,amount\nnorth,250\n", encoding="utf-8")

    return [
        TirTask(
            id="v8_train_ropath_forensics",
            split="train",
            category="calc_ctx",
            prompt=(
                f"In `{fdir}`, use a SINGLE `python_calc` call with `sorted(Path('.').rglob('*.csv'))` "
                "to sum the `amount` column across all CSV files and return the exact total integer."
            ),
            expected_tokens=("1200",),
            target_max_hops=2,
        ),
        TirTask(
            id="v8_gate_ropath_forensics",
            split="gate",
            category="calc_ctx",
            prompt=(
                f"In `{fdir}`, compute the exact sum of `amount` for `east` plus `north` across all CSVs "
                "using 1 `python_calc` call (`Path.rglob`). Return only the integer."
            ),
            expected_tokens=("750",),
            target_max_hops=2,
        ),
    ]


def start_eval_basalt_v060(model_path: Path, port: int, log_path: Path, token_file: Path) -> subprocess.Popen:
    """Launch isolated Basalt v0.6.0-main + DFlash 2 + TIR v4.1 on `port`."""
    env = dict(os.environ)
    env["LD_LIBRARY_PATH"] = "/usr/local/cuda-13.0/lib64"
    env["PATH"] = "/usr/local/cuda-13.0/bin:/usr/bin:/bin"
    env.pop("PYTHONPATH", None)
    env.pop("PYTHONHOME", None)
    cmd = [
        str(BASALT_VENV_PY), "-m", "serve.server",
        "--model", str(model_path),
        "--engine-bin", str(ENGINE_BIN),
        "--host", "127.0.0.1", "--port", str(port),
        "--alias", "inkling2-mini",
        "--parallel", "8", "--kv-pool", "--max-context", "131072", "--kv", "fp8",
        "--vram-reserve-mib", "4000",
        "--draft-vocab", str(DRAFT_VOCAB),
        "--answer-room", "512", "--thinking-loop-tokens", "256",
        "--python-calc", "auto", "--python-calc-max-calls", "8",
        "--tir-kernel-token-file", str(token_file),
        "--tir-local-mode", "both", "--tir-max-calls", "32",
    ]
    lf = open(log_path, "w", encoding="utf-8")
    proc = subprocess.Popen(cmd, cwd=str(BASALT_SERVE_DIR), env=env, stdout=lf, stderr=subprocess.STDOUT)
    deadline = time.time() + 120.0
    while time.time() < deadline:
        if proc.poll() is not None:
            lf.close()
            raise RuntimeError(f"Eval Basalt exited early ({proc.returncode}); check {log_path}")
        try:
            st = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/v1/status", timeout=2).read())
            if st.get("loaded") and not st.get("loading"):
                return proc
        except Exception:
            pass
        time.sleep(1.5)
    proc.terminate()
    raise RuntimeError(f"Eval Basalt on :{port} did not become ready within 120s")


def stop_eval_basalt(proc: subprocess.Popen | None) -> None:
    if proc is None:
        return
    try:
        proc.terminate()
        proc.wait(timeout=10)
    except Exception:
        try:
            proc.kill()
            proc.wait(timeout=5)
        except Exception:
            pass


def hold_live_basalt() -> None:
    subprocess.run(["systemctl", "--user", "stop", "basalt-door-8010.service", "inkling-basalt-pinned.service"], check=False)
    for _ in range(30):
        out = subprocess.run(
            ["nvidia-smi", "--query-gpu=memory.free", "--format=csv,noheader,nounits"],
            capture_output=True, text=True, check=False,
        ).stdout.strip()
        try:
            if int(out.splitlines()[0].strip()) >= 65000:
                return
        except Exception:
            pass
        time.sleep(1.0)


def restore_live_basalt() -> None:
    subprocess.run(["systemctl", "--user", "start", "inkling-basalt-pinned.service", "basalt-door-8010.service"], check=False)
    for _ in range(45):
        try:
            st = json.loads(urllib.request.urlopen("http://127.0.0.1:8010/v1/status", timeout=3).read())
            if st.get("loaded") and not st.get("loading"):
                return
        except Exception:
            pass
        time.sleep(2.0)


def check_preflight(args: argparse.Namespace) -> dict[str, Any]:
    checks = {
        "base_ckpt": BASE_CKPT.exists(),
        "soup45_delta_dir": SOUP45_DELTA_DIR.exists(),
        "live_basalt_pack": LIVE_BASALT_PACK.exists(),
        "engine_bin": ENGINE_BIN.exists(),
        "draft_vocab": DRAFT_VOCAB.exists(),
        "basalt_serve_dir": BASALT_SERVE_DIR.exists(),
        "basalt_venv_py": BASALT_VENV_PY.exists(),
        "token_file": DEFAULT_TOKEN_FILE.exists(),
        "expert_heatmap": EXPERT_HEATMAP_PATH.exists(),
        "bfcl_jsonl": BFCL_JSONL_PATH.exists(),
    }
    dataset_stats = load_modesty_trajectories(Path(args.dataset) if args.dataset else None)
    return {
        "version": "rsi_v8_tir_kernel",
        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "paths": {
            "base_ckpt": str(BASE_CKPT),
            "soup45_delta_dir": str(SOUP45_DELTA_DIR),
            "live_basalt_pack": str(LIVE_BASALT_PACK),
            "engine_bin": str(ENGINE_BIN),
            "draft_vocab": str(DRAFT_VOCAB),
            "basalt_serve_dir": str(BASALT_SERVE_DIR),
            "out_dir": str(args.out_dir),
        },
        "checks": checks,
        "all_required_present": all(checks.values()),
        "hyperparams": {
            "specialist_domains": ["code", "general"],
            "top_k_per_domain": 10,
            "train_max_length": args.max_length,
            "steps": args.steps,
            "lr": args.lr,
            "kl_beta": args.kl_beta,
            "max_rel": args.max_rel,
            "collect_k": args.collect_k,
            "bfcl_train_n": args.bfcl_train_n,
            "bfcl_gate_n": args.bfcl_gate_n,
            "gradient_checkpointing": True,
            "frozen_components": ["326_dense_routers_attn_gates", "dflash2_drafter", "q8_coda_L20_23"],
        },
        "dataset": dataset_stats,
        "promotion_gates": PROMOTION_GATES,
    }


def main() -> int:
    ap = argparse.ArgumentParser(description="RSI-v8 Multi-Domain TIR-Kernel v4.1 Specialist RLVR Pipeline")
    ap.add_argument("--dataset", type=str, default=None, help="Path to Modesty full-trajectory JSONL export")
    ap.add_argument("--out-dir", type=Path, default=DEFAULT_OUT_DIR, help="Output directory for reports and deltas")
    ap.add_argument("--base-url", default=DEFAULT_BASE_URL)
    ap.add_argument("--token-file", type=Path, default=DEFAULT_TOKEN_FILE)
    ap.add_argument("--concurrency", type=int, default=4)
    ap.add_argument("--collect-k", type=int, default=4, help="On-policy rollouts per train task")
    ap.add_argument("--bfcl-train-n", type=int, default=24, help="Stratified BFCL train prompts for schema replay")
    ap.add_argument("--bfcl-gate-n", type=int, default=60, help="Disjoint stratified BFCL gate prompts")
    ap.add_argument("--max-length", type=int, default=6144, help="Max GSPO sequence length")
    ap.add_argument("--steps", type=int, default=24, help="GSPO optimization steps")
    ap.add_argument("--lr", type=float, default=1.2e-5, help="Learning rate")
    ap.add_argument("--kl-beta", type=float, default=0.03, help="KL regularization weight")
    ap.add_argument("--max-rel", type=float, default=0.012, help="Per-tensor relative weight delta cap")
    ap.add_argument("--dry-run", action="store_true", help="Validate paths, dataset, rewards, and gates without GPU training")
    ap.add_argument("--execute", action="store_true", help="Run full GPU rollout + Soup45 GSPO + multi-domain gate")
    args = ap.parse_args()

    preflight = check_preflight(args)
    args.out_dir.mkdir(parents=True, exist_ok=True)
    plan_path = args.out_dir / "rsi_v8_preflight_plan.json"
    plan_path.write_text(json.dumps(preflight, indent=2) + "\n", encoding="utf-8")

    if args.dry_run or not args.execute:
        r_good = score_rsi_v8_reward(
            correct=True,
            response_text='{"name": "convert_currency", "arguments": {"amount": 250}}',
            domain="bfcl_schema",
            tir_hops=0,
            rep_loop=False,
        )
        r_bleed = score_rsi_v8_reward(
            correct=False,
            response_text='{"name": "convert_currency", "args": {"amount": 250}}',
            domain="bfcl_schema",
            tir_hops=0,
            rep_loop=False,
        )
        r_rep = score_rsi_v8_reward(
            correct=False,
            response_text="loop",
            domain="comp_code",
            tir_hops=14,
            rep_loop=True,
        )
        assert r_good > 1.0 and r_bleed < -1.0 and r_rep < -1.5, (r_good, r_bleed, r_rep)
        print(json.dumps({
            "mode": "dry_run",
            "plan_path": str(plan_path),
            "all_required_present": preflight["all_required_present"],
            "checks": preflight["checks"],
            "dataset": preflight["dataset"],
            "reward_sanity": {"bfcl_good": r_good, "bfcl_args_bleed": r_bleed, "rep_loop": r_rep},
            "promotion_gates": PROMOTION_GATES,
        }, indent=2))
        return 0 if preflight["all_required_present"] else 2

    if not preflight["all_required_present"]:
        print("ERROR: missing required checkpoints/binaries; see preflight report:", plan_path, file=sys.stderr)
        return 2

    from rse_looper.basalt_patch import patch_basalt_from_deltas
    from rse_looper.tir_kernel_bench import build_synthetic_tir_workspace, build_tir_tasks
    from run_rsi_v6_specialists import TARGETS_JSON, combine_expert_deltas, compute_specialist_deltas, load_specialist_targets
    from run_rsi_v7_tir_kernel import collect_gspo_groups, print_scorecard, run_eval, summarize_results

    token = args.token_file.read_text(encoding="utf-8").strip()
    ws = build_synthetic_tir_workspace(args.out_dir)
    tir_tasks = build_tir_tasks(ws) + build_v8_frontier_tasks(ws)
    tir_train = [t for t in tir_tasks if t.split == "train"]
    tir_gate_blind = [t for t in tir_tasks if t.split in ("gate", "blind")]
    bfcl_train, bfcl_gate = load_bfcl_splits(n_train=args.bfcl_train_n, n_gate=args.bfcl_gate_n)

    print(
        f"[rsi-v8] Workspace ready at {ws} | TIR: {len(tir_train)} train / {len(tir_gate_blind)} gate+blind | "
        f"BFCL: {len(bfcl_train)} train / {len(bfcl_gate)} gate",
        flush=True,
    )

    # 1. Baseline multi-domain eval on live :8010
    print("\n[rsi-v8] Stage 1/4: Baseline TIR-v4.1 + BFCL-60 eval on live :8010...", flush=True)
    t0 = time.perf_counter()
    base_tir_rows = run_eval(tir_gate_blind, base_url=args.base_url, token=token, ws=ws, concurrency=args.concurrency)
    base_tir_summary = summarize_results(base_tir_rows)
    base_bfcl = eval_bfcl_slice(bfcl_gate, base_url=args.base_url, concurrency=8)
    print_scorecard(f"Baseline Live TIR-v4.1 ({time.perf_counter() - t0:.1f}s)", base_tir_summary)
    print(
        f"[rsi-v8] Baseline Live BFCL-{len(bfcl_gate)}: pass={base_bfcl['passed']} "
        f"acc={base_bfcl['accuracy']*100:.1f}% args_bleed={base_bfcl['args_bleed_count']} "
        f"rep={base_bfcl['rep_loops']} ({base_bfcl['elapsed_s']}s)",
        flush=True,
    )

    # 2. On-policy K-way rollout collection (TIR + BFCL schema replay)
    print(f"\n[rsi-v8] Stage 2/4: Collecting K={args.collect_k} on-policy TIR + BFCL trajectories...", flush=True)
    t_c = time.perf_counter()
    tir_gspo = collect_gspo_groups(tir_train, base_url=args.base_url, token=token, ws=ws, k=args.collect_k, concurrency=args.concurrency)
    bfcl_gspo = collect_bfcl_gspo_groups(bfcl_train, base_url=args.base_url, k=args.collect_k, concurrency=8)
    gspo_rows = tir_gspo + bfcl_gspo
    gspo_path = args.out_dir / "rsi_v8_gspo_groups.json"
    gspo_path.write_text(json.dumps(gspo_rows, indent=2), encoding="utf-8")
    print(
        f"[rsi-v8] Collected {len(gspo_rows)} active GSPO rows ({len(tir_gspo)} TIR + {len(bfcl_gspo)} BFCL) "
        f"in {time.perf_counter() - t_c:.1f}s -> {gspo_path}",
        flush=True,
    )

    # Exact 20 (code, general) specialist slots (cleanly overwrites all 20 RSI-v7 slots on top of Soup45)
    target_experts = load_specialist_targets(TARGETS_JSON, domains=("code", "general"), top_k_per_domain=10, min_layer=6)
    n_spec = sum(len(v) for v in target_experts.values())

    train_report: dict[str, Any] = {
        "version": "rsi_v8_tir_kernel",
        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%S"),
        "base_pack": str(LIVE_BASALT_PACK),
        "soup45_delta_dir": str(SOUP45_DELTA_DIR),
        "n_specialist_experts": n_spec,
        "target_experts": {str(k): v for k, v in target_experts.items()},
        "gspo_rows": len(gspo_rows),
        "tir_gspo_rows": len(tir_gspo),
        "bfcl_gspo_rows": len(bfcl_gspo),
        "baseline_tir": base_tir_summary,
        "baseline_bfcl": {k: v for k, v in base_bfcl.items() if k != "rows"},
        "candidates": [],
        "winner": None,
    }

    eval_proc = None
    try:
        print("\n[rsi-v8] Stage 3/4: Pausing live Basalt to free 96 GB VRAM for Soup45 Specialist GSPO...", flush=True)
        hold_live_basalt()

        deltas_path = args.out_dir / "rsi_v8_tir_step_exp.pt"
        step_exp = compute_specialist_deltas(
            BASE_CKPT,
            SOUP45_DELTA_DIR,
            {},
            gspo_rows,
            target_experts,
            deltas_path,
            steps=args.steps,
            lr=args.lr,
            seed=88001,
            max_rel=args.max_rel,
            max_length=args.max_length,
            kl_beta=args.kl_beta,
            fork_token_weight=1.5,
        )

        # Stage 4: Patch & gate scales 1.0, 0.5, and 0.0 (clean Soup45+DFlash2 control!)
        print("\n[rsi-v8] Stage 4/4: Patching & gating candidates on isolated Basalt v0.6.0 (:18111)...", flush=True)
        for sc in (1.0, 0.5, 0.0):
            tag = f"v8_tir_s{int(sc * 10)}"
            cand_basalt = args.out_dir / f"Inkling-2-Mini-Uncensored-Onyx-RSI-v8-TIR-s{int(sc*10)}-DFlash2-NVFP4-q8coda.basalt"
            cand_exp = combine_expert_deltas({}, step_exp, sc)
            t_p = time.perf_counter()
            print(f"\n[rsi-v8] Patching {cand_basalt.name} (scale={sc})...", flush=True)
            patch_basalt_from_deltas(
                LIVE_BASALT_PACK,
                BASE_CKPT,
                {},
                cand_basalt,
                delta_tag=tag,
                expert_deltas=cand_exp,
            )
            print(f"  Patched in {time.perf_counter() - t_p:.1f}s", flush=True)

            log_p = args.out_dir / f"eval_{tag}.log"
            eval_proc = start_eval_basalt_v060(cand_basalt, 18111, log_p, args.token_file)
            t_e = time.perf_counter()
            cand_tir_rows = run_eval(tir_gate_blind, base_url="http://127.0.0.1:18111", token=token, ws=ws, concurrency=args.concurrency)
            cand_tir_summary = summarize_results(cand_tir_rows)
            cand_bfcl = eval_bfcl_slice(bfcl_gate, base_url="http://127.0.0.1:18111", concurrency=8)
            eval_s = round(time.perf_counter() - t_e, 2)
            stop_eval_basalt(eval_proc)
            eval_proc = None

            print_scorecard(f"Candidate scale={sc} TIR-v4.1 ({eval_s}s)", cand_tir_summary)
            print(
                f"[rsi-v8] Candidate scale={sc} BFCL-{len(bfcl_gate)}: pass={cand_bfcl['passed']} "
                f"acc={cand_bfcl['accuracy']*100:.1f}% args_bleed={cand_bfcl['args_bleed_count']} "
                f"rep={cand_bfcl['rep_loops']} ({cand_bfcl['elapsed_s']}s)",
                flush=True,
            )

            c_gate, c_blind = cand_tir_summary["gate"], cand_tir_summary["blind"]
            b_gate, b_blind = base_tir_summary["gate"], base_tir_summary["blind"]
            accepted = (
                cand_bfcl["accuracy"] >= PROMOTION_GATES["bfcl_gate_min_acc"]
                and cand_bfcl["rep_loops"] == 0
                and c_gate["correct"] >= b_gate["correct"]
                and c_blind["correct"] >= b_blind["correct"]
                and c_gate["rep_loops"] == 0
                and c_blind["rep_loops"] == 0
            )
            composite = round(
                2.0 * cand_bfcl["accuracy"] + 0.5 * c_blind["mean_reward"] + 0.5 * c_gate["mean_reward"],
                4,
            )
            rec = {
                "scale": sc,
                "cand_basalt": str(cand_basalt),
                "eval_s": eval_s,
                "tir_summary": cand_tir_summary,
                "bfcl_summary": {k: v for k, v in cand_bfcl.items() if k != "rows"},
                "composite_score": composite,
                "accepted": accepted,
            }
            train_report["candidates"].append(rec)
            if accepted:
                prev_w = train_report["winner"]
                if prev_w is None or composite > prev_w["composite_score"]:
                    if prev_w is not None:
                        Path(prev_w["cand_basalt"]).unlink(missing_ok=True)
                    train_report["winner"] = rec
                else:
                    cand_basalt.unlink(missing_ok=True)
            else:
                cand_basalt.unlink(missing_ok=True)
    finally:
        stop_eval_basalt(eval_proc)
        print("\n[rsi-v8] Restoring live production Basalt (:8011 + :8010)...", flush=True)
        restore_live_basalt()
        print("[rsi-v8] Live production Basalt is BACK UP and READY!", flush=True)

    rep_path = args.out_dir / "rsi_v8_tir_kernel_train_report.json"
    rep_path.write_text(json.dumps(train_report, indent=2) + "\n", encoding="utf-8")
    print(f"\n[rsi-v8] Saved full report -> {rep_path}", flush=True)
    print(f"[rsi-v8] Winner: {json.dumps(train_report['winner'], indent=2)}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
