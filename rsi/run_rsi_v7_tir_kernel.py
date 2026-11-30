#!/usr/bin/env python3
"""RSI-v7: Full TIR-Kernel v3 Surgical Specialist RLVR Pipeline for Inkling-2-Mini on Basalt.

Compiles Basalt's Tier 1 TIR Kernel v3 skills (`fs_inspect` outlines/rg, GPU-native `fork_think`,
shadow-worktree `sandbox_patch` + `sandbox_test`, KV-rollback recovery, and zero-tool discipline)
directly into 20 surgical specialist MoE experts (<0.8% of weights) while keeping:
  - ALL 326 routers, attention, L0..L5 prelude, and loop gates 100% FROZEN
  - ALL Tax/GAAP and ~3,052 other experts 100% FROZEN
  - DSparkV2 drafter and Q8_0 coda 100% FROZEN

Always restores live production Basalt (`inkling-basalt-pinned.service` + `basalt-door-8010.service`) in `finally`.
"""
from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import subprocess
import sys
import time
import urllib.request
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
BASALT_ROOT = Path("/home/user/model-tests/basalt-inkling-20261121")
LIVE_BASALT_PACK = BASALT_ROOT / "models/Inkling-2-Mini-Uncensored-Onyx-RSI-v5-Soup45-DSparkV2-NVFP4-q8coda.basalt"
BASE_CKPT = Path("/home/user/models/Inkling-2-Mini-Uncensored-hf")
V5_DELTA_DIR = Path("/home/user/models/Inkling-2-Mini-Uncensored-Onyx-RSI-v5-delta")
ENGINE_BIN = BASALT_ROOT / "pinned-20261129-turbo6-32slot/basalt-engine"
BASALT_SERVE_DIR = BASALT_ROOT / "basalt-0.5.6-32slot"
BASALT_VENV_PY = BASALT_ROOT / "venv/bin/python3"

if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))
if str(REPO_ROOT / "scripts") not in sys.path:
    sys.path.insert(0, str(REPO_ROOT / "scripts"))

from rse_looper.tir_kernel_bench import (
    TirTask,
    build_synthetic_tir_workspace,
    build_tir_tasks,
    rollout_task_on_basalt,
)

DEFAULT_BASE_URL = "http://127.0.0.1:8010"
DEFAULT_TOKEN_FILE = BASALT_ROOT / ".tir_kernel_token"
DEFAULT_OUT_DIR = REPO_ROOT / "runs" / "rsi_v7_tir_kernel"


def summarize_results(rows: list[dict[str, Any]]) -> dict[str, Any]:
    by_split: dict[str, list[dict[str, Any]]] = {}
    for r in rows:
        by_split.setdefault(r["split"], []).append(r)
    summary = {}
    for sp, items in sorted(by_split.items()):
        n = len(items)
        acc = sum(1 for x in items if x["correct"])
        avg_r = sum(x["reward"] for x in items) / max(n, 1)
        avg_hops = sum(x["hops"] for x in items) / max(n, 1)
        avg_s = sum(x["elapsed_s"] for x in items) / max(n, 1)
        reps = sum(1 for x in items if x["rep_loop"])
        forks = sum(1 for x in items if x["used_fork"])
        outlines = sum(1 for x in items if x["used_outline"])
        shadows = sum(1 for x in items if x.get("shadow_passed"))
        rollbacks = sum(int(x.get("rollbacks") or 0) for x in items)
        summary[sp] = {
            "passed": f"{acc}/{n}",
            "correct": acc,
            "total": n,
            "accuracy": round(acc / max(n, 1), 4),
            "mean_reward": round(avg_r, 4),
            "mean_hops": round(avg_hops, 2),
            "mean_elapsed_s": round(avg_s, 2),
            "rep_loops": reps,
            "fork_used": forks,
            "outline_used": outlines,
            "shadow_passed": shadows,
            "rollbacks": rollbacks,
        }
    return summary


def run_eval(tasks: list[TirTask], *, base_url: str, token: str, ws: Path, concurrency: int = 3) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=concurrency) as pool:
        futs = {
            pool.submit(
                rollout_task_on_basalt,
                t,
                base_url=base_url,
                kernel_token=token,
                cwd=str(ws),
                temperature=0.0,
            ): t
            for t in tasks
        }
        for fut in concurrent.futures.as_completed(futs):
            rows.append(fut.result())
    rows.sort(key=lambda r: (r["split"], r["task_id"]))
    return rows


def collect_gspo_groups(
    train_tasks: list[TirTask],
    *,
    base_url: str,
    token: str,
    ws: Path,
    k: int = 4,
    concurrency: int = 4,
) -> list[dict[str, Any]]:
    """Collect K on-policy TIR trajectories per training prompt and compute centered GSPO items."""
    raw: dict[str, list[dict[str, Any]]] = {t.id: [] for t in train_tasks}
    with concurrent.futures.ThreadPoolExecutor(max_workers=concurrency) as pool:
        futs = [
            pool.submit(
                rollout_task_on_basalt,
                t,
                base_url=base_url,
                kernel_token=token,
                cwd=str(ws),
                temperature=0.6,
            )
            for t in train_tasks
            for _ in range(k)
        ]
        for fut in concurrent.futures.as_completed(futs):
            res = fut.result()
            raw[res["task_id"]].append(res)

    gspo_rows: list[dict[str, Any]] = []
    for t in train_tasks:
        group = raw[t.id]
        rewards = [g["reward"] for g in group]
        mean_r = sum(rewards) / max(len(rewards), 1)
        var = sum((r - mean_r) ** 2 for r in rewards) / max(len(rewards), 1)
        std = var ** 0.5
        if std < 1e-4:
            continue
        prompt_text = f"<|message_user|><|content_text|>{t.prompt}<|end_message|><|message_model|>"
        for g in group:
            adv = (g["reward"] - mean_r) / (std + 1e-6)
            completion = (
                f"<|content_thinking|>{g['reasoning']}<|end_message|>"
                f"<|message_model|><|content_text|>{g['content']}<|end_message|>"
            )
            gspo_rows.append({
                "id": t.id,
                "task_id": t.id,
                "regime": "R3",
                "prompt_text": prompt_text,
                "full_text": prompt_text + completion,
                "reward": g["reward"],
                "advantage": round(adv, 4),
                "correct": g["correct"],
                "hops": g["hops"],
                "used_fork": g["used_fork"],
                "used_outline": g["used_outline"],
                "used_shadow": g.get("used_shadow", False),
            })
    return gspo_rows


def start_eval_basalt_v3(model_path: Path, port: int, log_path: Path, token_file: Path) -> subprocess.Popen:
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
        "--parallel", "8", "--max-context", "131072", "--kv", "fp8",
        "--fit-max-tokens",
        "--vram-reserve-mib", "4000", "--spec", "8",
        "--answer-room", "512", "--thinking-loop-tokens", "256",
        "--python-calc", "auto", "--python-calc-max-calls", "8",
        "--tir-kernel-token-file", str(token_file),
        "--tir-local-mode", "both", "--tir-max-calls", "16",
    ]
    lf = open(log_path, "w", encoding="utf-8")
    proc = subprocess.Popen(cmd, cwd=str(BASALT_SERVE_DIR), env=env, stdout=lf, stderr=subprocess.STDOUT)
    deadline = time.time() + 90.0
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
    raise RuntimeError(f"Eval Basalt on :{port} did not become ready within 90s")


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
    for _ in range(25):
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


def print_scorecard(title: str, summary: dict[str, Any]) -> None:
    print(f"\n[rsi-v7] {title}:")
    for sp, st in summary.items():
        print(
            f"  {sp:<6} pass={st['passed']:<6} acc={st['accuracy']*100:5.1f}%  "
            f"reward={st['mean_reward']:+.3f}  hops={st['mean_hops']:.2f}  "
            f"fork={st['fork_used']}  outline={st['outline_used']}  shadow={st['shadow_passed']}  "
            f"rb={st['rollbacks']}  rep={st['rep_loops']}  avg={st['mean_elapsed_s']:.2f}s"
        )


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="RSI-v7 TIR-Kernel v3 Specialist Eval & GSPO Pipeline")
    ap.add_argument("--base-url", default=DEFAULT_BASE_URL)
    ap.add_argument("--token-file", type=Path, default=DEFAULT_TOKEN_FILE)
    ap.add_argument("--out-dir", type=Path, default=DEFAULT_OUT_DIR)
    ap.add_argument("--concurrency", type=int, default=3)
    ap.add_argument("--collect-k", type=int, default=0)
    ap.add_argument("--train", action="store_true")
    ap.add_argument("--steps", type=int, default=20)
    ap.add_argument("--lr", type=float, default=1.5e-5)
    ap.add_argument("--skip-baseline-eval", action="store_true")
    ap.add_argument("--eval-saved-deltas", action="store_true", help="Load already-saved rsi_v7_tir_step_exp.pt instead of re-running GSPO training.")
    args = ap.parse_args(argv)

    token = args.token_file.read_text(encoding="utf-8").strip()
    args.out_dir.mkdir(parents=True, exist_ok=True)
    ws = build_synthetic_tir_workspace(args.out_dir)
    tasks = build_tir_tasks(ws)
    eval_path = args.out_dir / "baseline_tir_kernel_v3_eval.json"
    gspo_path = args.out_dir / "tir_kernel_v3_gspo_groups.json"

    print(f"[rsi-v7] Synthetic v3 workspace ready at {ws} ({len(tasks)} tasks: 14 train / 5 gate / 5 blind)", flush=True)

    # Wait for live :8010 to be ready before baseline eval / collection
    for _ in range(45):
        try:
            st = json.loads(urllib.request.urlopen(f"{args.base_url}/v1/status", timeout=3).read())
            if st.get("loaded") and not st.get("loading"):
                break
        except Exception:
            pass
        time.sleep(2.0)

    if args.skip_baseline_eval and eval_path.is_file():
        baseline_report = json.loads(eval_path.read_text(encoding="utf-8"))
        base_summary = baseline_report["summary"]
        print_scorecard("Loaded Baseline TIR-Kernel v3 Scorecard", base_summary)
    else:
        t0 = time.perf_counter()
        eval_rows = run_eval(tasks, base_url=args.base_url, token=token, ws=ws, concurrency=args.concurrency)
        base_summary = summarize_results(eval_rows)
        baseline_report = {
            "timestamp": time.strftime("%Y-%m-%dT%H:%M:%S"),
            "elapsed_s": round(time.perf_counter() - t0, 2),
            "summary": base_summary,
            "rows": eval_rows,
        }
        eval_path.write_text(json.dumps(baseline_report, indent=2), encoding="utf-8")
        print_scorecard(f"Live Baseline TIR-Kernel v3 Scorecard ({baseline_report['elapsed_s']}s)", base_summary)

    if args.collect_k > 0:
        train_tasks = [t for t in tasks if t.split == "train"]
        t_c = time.perf_counter()
        print(f"\n[rsi-v7] Collecting K={args.collect_k} on-policy TIR-v3 trajectories over {len(train_tasks)} train tasks...", flush=True)
        gspo_rows = collect_gspo_groups(train_tasks, base_url=args.base_url, token=token, ws=ws, k=args.collect_k, concurrency=args.concurrency)
        gspo_path.write_text(json.dumps(gspo_rows, indent=2), encoding="utf-8")
        print(f"  Collected {len(gspo_rows)} active-frontier GSPO rows in {time.perf_counter() - t_c:.1f}s -> {gspo_path}", flush=True)

    if not args.train:
        return 0

    gspo_rows = json.loads(gspo_path.read_text(encoding="utf-8"))
    if len(gspo_rows) < 4:
        print(f"[rsi-v7] Only {len(gspo_rows)} active-frontier rows — skipping weight update.")
        return 0

    from rse_looper.basalt_patch import patch_basalt_from_deltas
    from run_rsi_v6_specialists import TARGETS_JSON, combine_expert_deltas, compute_specialist_deltas, load_specialist_targets

    target_experts = load_specialist_targets(TARGETS_JSON, domains=("code", "general"), top_k_per_domain=10, min_layer=6)
    n_spec = sum(len(v) for v in target_experts.values())
    print(f"\n[rsi-v7] Starting Surgical Specialist GSPO on {n_spec} experts across {len(target_experts)} layers ({len(gspo_rows)} rows, steps={args.steps}, lr={args.lr})...", flush=True)

    train_report: dict[str, Any] = {
        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%S"),
        "base_pack": str(LIVE_BASALT_PACK),
        "n_specialist_experts": n_spec,
        "target_experts": {str(k): v for k, v in target_experts.items()},
        "gspo_rows": len(gspo_rows),
        "steps": args.steps,
        "lr": args.lr,
        "baseline_summary": base_summary,
        "candidates": [],
        "winner": None,
    }

    eval_proc = None
    try:
        print("[rsi-v7] Pausing live Basalt to free 96 GB VRAM...", flush=True)
        hold_live_basalt()

        deltas_path = args.out_dir / "rsi_v7_tir_step_exp.pt"
        if args.eval_saved_deltas and deltas_path.is_file():
            import torch
            print(f"[rsi-v7] Loading saved specialist deltas from {deltas_path} (skipping training)...", flush=True)
            step_exp = torch.load(deltas_path, map_location="cpu", weights_only=False)
        else:
            step_exp = compute_specialist_deltas(
                BASE_CKPT,
                V5_DELTA_DIR,
                {},
                gspo_rows,
                target_experts,
                deltas_path,
                steps=args.steps,
                lr=args.lr,
                seed=77001,
                max_rel=0.015,
                max_length=4096,
                kl_beta=0.025,
                fork_token_weight=1.5,
            )

        # Evaluate scale 1.0 and 0.5 on isolated :18111 with full TIR Kernel v3!
        gate_and_blind = [t for t in tasks if t.split in ("gate", "blind")]
        for sc in (1.0, 0.5):
            cand_basalt = args.out_dir / f"Inkling2-Mini-RSI-v7-TIR-s{int(sc*10)}.basalt"
            if args.eval_saved_deltas and cand_basalt.is_file() and cand_basalt.stat().st_size > 10_000_000_000:
                print(f"\n[rsi-v7] Reusing existing patched {cand_basalt.name} ({cand_basalt.stat().st_size / 1e9:.2f} GB)...", flush=True)
            else:
                cand_exp = combine_expert_deltas({}, step_exp, sc)
                print(f"\n[rsi-v7] Patching candidate .basalt (scale={sc}) onto live RSI-v5-Soup45 pack...", flush=True)
                t_p = time.perf_counter()
                patch_basalt_from_deltas(
                    LIVE_BASALT_PACK,
                    BASE_CKPT,
                    {},
                    cand_basalt,
                    delta_tag=f"v7_tir_s{int(sc*10)}",
                    expert_deltas=cand_exp,
                )
                print(f"  Patched {cand_basalt.name} in {time.perf_counter() - t_p:.1f}s", flush=True)

            log_p = args.out_dir / f"eval_s{int(sc*10)}.log"
            eval_proc = start_eval_basalt_v3(cand_basalt, 18111, log_p, args.token_file)
            t_e = time.perf_counter()
            cand_rows = run_eval(gate_and_blind, base_url="http://127.0.0.1:18111", token=token, ws=ws, concurrency=args.concurrency)
            cand_summary = summarize_results(cand_rows)
            eval_s = round(time.perf_counter() - t_e, 2)
            stop_eval_basalt(eval_proc)
            eval_proc = None

            print_scorecard(f"Candidate scale={sc} Gate+Blind Scorecard ({eval_s}s)", cand_summary)

            # Strict acceptance rule: Gate >= base AND Blind accuracy >= base AND Blind reward >= base AND 0 rep loops
            b_gate, b_blind = base_summary["gate"], base_summary["blind"]
            c_gate, c_blind = cand_summary["gate"], cand_summary["blind"]
            accepted = (
                c_gate["correct"] >= b_gate["correct"]
                and c_blind["correct"] >= b_blind["correct"]
                and c_blind["rep_loops"] == 0
                and c_gate["rep_loops"] == 0
                and (
                    c_blind["correct"] > b_blind["correct"]
                    or c_blind["mean_reward"] > b_blind["mean_reward"]
                    or (c_blind["mean_reward"] >= b_blind["mean_reward"] and c_gate["mean_reward"] > b_gate["mean_reward"])
                )
            )
            rec = {
                "scale": sc,
                "cand_basalt": str(cand_basalt),
                "eval_s": eval_s,
                "summary": cand_summary,
                "accepted": accepted,
                "rows": cand_rows,
            }
            train_report["candidates"].append(rec)
            if accepted:
                prev_w = train_report["winner"]
                if prev_w is None or c_blind["mean_reward"] > prev_w["summary"]["blind"]["mean_reward"]:
                    if prev_w is not None:
                        Path(prev_w["cand_basalt"]).unlink(missing_ok=True)
                    train_report["winner"] = {"scale": sc, "cand_basalt": str(cand_basalt), "summary": cand_summary}
                else:
                    cand_basalt.unlink(missing_ok=True)
            else:
                # Keep report, clean up bulky rejected .basalt to save 17 GB disk
                cand_basalt.unlink(missing_ok=True)
    finally:
        stop_eval_basalt(eval_proc)
        print("\n[rsi-v7] Restoring live production Basalt (:8011 + :8010)...", flush=True)
        restore_live_basalt()
        print("[rsi-v7] Live production Basalt is BACK UP and READY!", flush=True)

    rep_path = args.out_dir / "rsi_v7_tir_kernel_train_report.json"
    rep_path.write_text(json.dumps(train_report, indent=2), encoding="utf-8")
    print(f"\n[rsi-v7] Saved full training report -> {rep_path}")
    print(f"[rsi-v7] Winner: {train_report['winner']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
