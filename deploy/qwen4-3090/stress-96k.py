#!/usr/bin/env python3
"""3-phase stress test for Qwen4-35B-A3B (4x 96K) on an RTX 3090.

Phases:
  A: 4x concurrent ~20K-token prompts (~78K active KV across all 4 slots)
  B: 1x ~66K-token single-session prompt + decode (>64K verification)
  C: 12-round 4x concurrent generation soak with a mid-soak idle dip

Checks journalctl for new NVIDIA Xids after every phase/round and halts
immediately if any Xid is detected.
"""
import argparse
import concurrent.futures as cf
import json
import subprocess
import sys
import time
import urllib.request


BASE_PARA = (
    "The appellate review board examined medical records, service treatment notes, "
    "diagnostic imaging reports, and lay statements across multiple regional "
    "facilities while verifying chronological continuity of symptoms. "
)


def xid_count() -> int:
    r = subprocess.run(
        ["journalctl", "-k", "-b", "--no-pager"],
        capture_output=True,
        text=True,
        check=False,
    )
    return sum(1 for line in r.stdout.splitlines() if "NVRM: Xid" in line)


def gpu_snap() -> str:
    r = subprocess.run(
        [
            "nvidia-smi",
            "--query-gpu=power.draw,temperature.gpu,fan.speed,clocks.sm,memory.used,pstate",
            "--format=csv,noheader",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    return r.stdout.strip()


def run_req(url: str, model: str, tag: str, repeats: int, max_tok: int = 96):
    # Unique prefix prevents prefix-cache hits from bypassing real prefill/KV load.
    doc = f"Case {tag} header {time.time_ns()}: " + (BASE_PARA * repeats)
    body = json.dumps(
        {
            "model": model,
            "messages": [
                {
                    "role": "user",
                    "content": (
                        f"{doc}\n\nIn 2 concise sentences, summarize the scope "
                        f"of review for Case {tag}."
                    ),
                }
            ],
            "max_tokens": max_tok,
            "chat_template_kwargs": {"enable_thinking": False},
        }
    ).encode()
    t0 = time.time()
    req = urllib.request.Request(url, body, {"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=600) as resp:
        data = json.load(resp)
    dt = time.time() - t0
    usage = data.get("usage", {})
    return tag, usage.get("prompt_tokens", 0), usage.get("completion_tokens", 0), dt


def main() -> int:
    ap = argparse.ArgumentParser(description="Qwen4 4x96K RTX 3090 stress test")
    ap.add_argument("--url", default="http://127.0.0.1:8094/v1/chat/completions")
    ap.add_argument("--model", default="qwen4-35b-a3b")
    ap.add_argument("--slots", type=int, default=4)
    ap.add_argument("--soak-rounds", type=int, default=12)
    args = ap.parse_args()

    x0 = xid_count()
    print(f"START | xids={x0} | {gpu_snap()}", flush=True)

    print(f"=== Phase A: {args.slots}x concurrent ~20K long-context ===", flush=True)
    t0 = time.time()
    with cf.ThreadPoolExecutor(args.slots) as ex:
        res_a = list(
            ex.map(lambda i: run_req(args.url, args.model, f"A{i}", 650, 96), range(args.slots))
        )
    dt_a = time.time() - t0
    for tag, pt, ct, dt in res_a:
        print(f"  slot {tag}: prompt={pt} tok, gen={ct} tok, wall={dt:.1f}s", flush=True)
    print(
        f"Phase A done in {dt_a:.1f}s | total_prompt={sum(r[1] for r in res_a)} "
        f"| xids={xid_count()} | {gpu_snap()}",
        flush=True,
    )
    if xid_count() > x0:
        print("FAIL: new Xid detected in Phase A", file=sys.stderr)
        return 1

    print("=== Phase B: 1x ~66K single-session context ===", flush=True)
    tag, pt, ct, dt = run_req(args.url, args.model, "B66K", 2200, 96)
    print(
        f"  slot {tag}: prompt={pt} tok, gen={ct} tok, wall={dt:.1f}s "
        f"| xids={xid_count()} | {gpu_snap()}",
        flush=True,
    )
    if xid_count() > x0:
        print("FAIL: new Xid detected in Phase B", file=sys.stderr)
        return 1

    print(f"=== Phase C: {args.soak_rounds}-round {args.slots}x concurrent soak ===", flush=True)
    tot_gen, tot_dt = 0, 0.0
    for rnd in range(1, args.soak_rounds + 1):
        t1 = time.time()
        with cf.ThreadPoolExecutor(args.slots) as ex:
            res_c = list(
                ex.map(
                    lambda i: run_req(args.url, args.model, f"C{rnd}_{i}", 8, 192),
                    range(args.slots),
                )
            )
        dt = time.time() - t1
        gen = sum(r[2] for r in res_c)
        tot_gen += gen
        tot_dt += dt
        if rnd in (1, args.soak_rounds // 2, args.soak_rounds):
            print(
                f"  round {rnd}/{args.soak_rounds}: {gen} tok in {dt:.2f}s "
                f"({gen / dt:.1f} tok/s) | xids={xid_count()} | {gpu_snap()}",
                flush=True,
            )
        if xid_count() > x0:
            print(f"FAIL: new Xid detected in Phase C round {rnd}", file=sys.stderr)
            return 1
        if rnd == args.soak_rounds // 2:
            time.sleep(8)

    print(
        f"ALL PHASES PASS | avg_soak={tot_gen / tot_dt:.1f} tok/s "
        f"| new_xids={xid_count() - x0} | {gpu_snap()}",
        flush=True,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
