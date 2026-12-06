#!/usr/bin/env python3
"""
GUI + Backend Long-Horizon Bottleneck Profiler for Modesty (127.0.0.1:8790)
===========================================================================
Drives Modesty through the EXACT HTTP/SSE endpoints used by the Electron GUI
across an 8-turn, multi-step software engineering session inside
~/modesty-bench/long_horizon_proj while concurrently polling /api/status &
/api/sessions (simulating live GUI background polling) and measuring:

  - TTFE (Time to First SSE Event)
  - TTFT (Time to First Content Token)
  - Max silent inter-event gap (UI freeze detector)
  - SSE event rate (events/sec — detects renderer DOM thrash risk!)
  - Per-turn wall time, decode tok/s, TIR hops, rollbacks, folds, client tools
  - Concurrent /api/status & /api/sessions p50/p95/max latency during streaming
  - Approval continuation latency (/api/approvals/:id/decide-stream)
  - Backend modesty.service RSS memory before & after
"""

import argparse
import json
import os
import shutil
import statistics
import subprocess
import sys
import threading
import time
import urllib.request
from pathlib import Path

API = os.environ.get("MODESTY_BENCH_API", "http://127.0.0.1:8790").rstrip("/")
PROJ_DIR = Path.home() / "modesty-bench" / "long_horizon_proj"
OUT_JSON = Path.home() / "modesty-bench" / "gui_profile_results.json"


def _percentile_linear(sorted_vals: list[float], q: float) -> float:
    n = len(sorted_vals)
    if n == 0:
        return 0.0
    if n == 1:
        return float(sorted_vals[0])
    pos = max(0.0, min(1.0, q)) * (n - 1)
    lo = int(pos)
    hi = min(lo + 1, n - 1)
    frac = pos - lo
    return float(sorted_vals[lo]) * (1.0 - frac) + float(sorted_vals[hi]) * frac


def api_json(method: str, path: str, payload: dict | None = None, timeout: float = 15.0) -> tuple[float, dict | list]:
    t0 = time.monotonic()
    data = json.dumps(payload).encode() if payload is not None else None
    headers = {"Content-Type": "application/json"} if data is not None else {}
    req = urllib.request.Request(API + path, data=data, headers=headers, method=method)
    with urllib.request.urlopen(req, timeout=timeout) as r:
        body = json.loads(r.read().decode("utf-8"))
    return round((time.monotonic() - t0) * 1000.0, 2), body


def get_modesty_service_rss_mib() -> float:
    try:
        out = subprocess.check_output(["pgrep", "-f", "modesty serve"], text=True).strip().splitlines()
        if not out:
            return 0.0
        root_pid = int(out[0].strip())
        seen: set[int] = set()
        stack = [root_pid]
        rss_kb = 0
        while stack:
            pid = stack.pop()
            if pid in seen:
                continue
            seen.add(pid)
            try:
                txt = Path(f"/proc/{pid}/status").read_text()
                for line in txt.splitlines():
                    if line.startswith("VmRSS:"):
                        rss_kb += int(line.split()[1])
                        break
                for tid_dir in Path(f"/proc/{pid}/task").iterdir():
                    try:
                        for tok in (tid_dir / "children").read_text().split():
                            stack.append(int(tok))
                    except Exception:
                        continue
            except Exception:
                continue
        return round(rss_kb / 1024.0, 1)
    except Exception:
        pass
    return 0.0


def stream_sse(path: str, payload: dict, timeout: float = 180.0) -> dict:
    """Consume an SSE stream exactly like Electron's consumeSseStream(), capturing timing telemetry."""
    t_start = time.monotonic()
    data = json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(
        API + path,
        data=data,
        headers={"Content-Type": "application/json", "Accept": "text/event-stream"},
        method="POST",
    )

    ttfe_ms = None
    ttft_ms = None
    last_ev_t = t_start
    max_gap_ms = 0.0
    max_gap_after = "start"
    prev_kind = "start"

    event_counts: dict[str, int] = {}
    tir_hops = []
    pending_approvals = []
    tool_execs = []
    rollbacks = 0
    folds = 0
    content_chars = 0
    reasoning_chars = 0
    trace = None
    errors = []

    with urllib.request.urlopen(req, timeout=timeout) as resp:
        for raw_line in resp:
            line = raw_line.decode("utf-8", errors="replace").strip()
            if not line.startswith("data:"):
                continue
            now = time.monotonic()
            if ttfe_ms is None:
                ttfe_ms = round((now - t_start) * 1000.0, 1)
            gap_ms = (now - last_ev_t) * 1000.0
            if gap_ms > max_gap_ms:
                max_gap_ms = gap_ms
                max_gap_after = prev_kind
            last_ev_t = now

            try:
                ev = json.loads(line[5:].strip())
            except json.JSONDecodeError:
                continue

            kind = ev.get("event") or ev.get("type") or "unknown"
            event_counts[kind] = event_counts.get(kind, 0) + 1
            prev_kind = kind

            if kind == "content_delta":
                txt = ev.get("text") or ""
                if txt and ttft_ms is None:
                    ttft_ms = round((now - t_start) * 1000.0, 1)
                content_chars += len(txt)
            elif kind == "reasoning_delta":
                reasoning_chars += len(ev.get("text") or "")
            elif kind == "tir_hop":
                tir_hops.append(
                    {
                        "tool": ev.get("tool"),
                        "latency_ms": ev.get("latency_ms", 0),
                        "ok": ev.get("ok", True),
                    }
                )
            elif kind == "kv_rollback":
                rollbacks += 1
            elif kind == "kv_fold":
                folds += 1
            elif kind == "tool_call_pending" and ev.get("approval"):
                pending_approvals.append(ev["approval"])
            elif kind == "tool_executed" and ev.get("outcome"):
                tool_execs.append(
                    {
                        "tool": ev.get("tool"),
                        "status": ev["outcome"].get("status"),
                        "ok": ev["outcome"].get("ok"),
                    }
                )
            elif kind == "error":
                errors.append(ev.get("message"))
            elif kind == "done":
                trace = ev.get("trace")

    elapsed_s = round(time.monotonic() - t_start, 2)
    total_events = sum(event_counts.values())
    return {
        "elapsed_s": elapsed_s,
        "ttfe_ms": ttfe_ms,
        "ttft_ms": ttft_ms,
        "max_gap_ms": round(max_gap_ms, 1),
        "max_gap_after": max_gap_after,
        "total_events": total_events,
        "events_per_sec": round(total_events / max(elapsed_s, 0.01), 1),
        "event_counts": event_counts,
        "content_deltas": event_counts.get("content_delta", 0),
        "content_chars": content_chars,
        "reasoning_chars": reasoning_chars,
        "tir_hops": len(tir_hops),
        "tir_total_ms": round(sum(h["latency_ms"] for h in tir_hops), 1),
        "rollbacks": rollbacks,
        "folds": folds,
        "tool_execs": tool_execs,
        "pending_approvals": pending_approvals,
        "decode_tok_s": (trace or {}).get("decode_tok_s", 0),
        "prompt_tokens": (trace or {}).get("prompt_tokens", 0),
        "completion_tokens": (trace or {}).get("completion_tokens", 0),
        "errors": errors,
    }


def main():
    ap = argparse.ArgumentParser(description="GUI + Backend Long-Horizon Bottleneck Profiler")
    ap.add_argument(
        "--allow-live-mutation",
        action="store_true",
        help="Explicitly allow toggling live gateway auto_approve during the benchmark (restored in finally).",
    )
    args = ap.parse_args()

    if PROJ_DIR.exists():
        shutil.rmtree(PROJ_DIR)
    PROJ_DIR.mkdir(parents=True)

    # Save initial auto_approve state so we restore it cleanly at the end
    _, pre_status = api_json("GET", "/api/status")
    orig_auto = bool(pre_status.get("auto_approve", False))
    if not args.allow_live_mutation:
        print(
            "Refusing to mutate live gateway auto_approve policy without --allow-live-mutation. "
            "Pass --allow-live-mutation (or point MODESTY_BENCH_API at an isolated test server).",
            file=sys.stderr,
        )
        raise SystemExit(2)
    rss_start = get_modesty_service_rss_mib()

    # Background GUI poller simulating Electron's 3s /api/status + periodic /api/sessions
    stop_poll = threading.Event()
    status_latencies = []
    sessions_latencies = []

    def gui_poller():
        tick = 0
        while not stop_poll.is_set():
            try:
                ms, _ = api_json("GET", "/api/status", timeout=10.0)
                status_latencies.append(ms)
            except Exception:
                status_latencies.append(-1.0)
            if tick % 2 == 0:
                try:
                    ms2, _ = api_json("GET", "/api/sessions", timeout=10.0)
                    sessions_latencies.append(ms2)
                except Exception:
                    sessions_latencies.append(-1.0)
            tick += 1
            stop_poll.wait(1.5)

    poller = threading.Thread(target=gui_poller, daemon=True)
    poller.start()

    # Create isolated benchmark session
    _, sess = api_json("POST", "/api/sessions")
    sid = sess["id"]
    print(f"Profiling session={sid} | start RSS={rss_start} MiB | orig_auto={orig_auto}", flush=True)

    turns_spec = [
        # Turn 1: Manual approval test (tests /api/approvals/:id/decide-stream path!)
        (
            "T1_create_with_approval",
            False,
            f"Create a Python package inside {PROJ_DIR} with two files: "
            f"1) `{PROJ_DIR}/ratelimit.py` implementing a thread-safe `TokenBucket(rate_per_sec, capacity)` with `allow(cost=1.0, now=None)` and `reset()`, "
            f"and 2) `{PROJ_DIR}/test_ratelimit.py` with 5 unittest tests (burst, refill, over-capacity, reset, zero-cost). "
            "Write both files and run unittest to confirm all pass.",
        ),
        # Turn 2..7: Auto-approve ON for smooth multi-step long-horizon execution
        (
            "T2_add_sliding_window",
            True,
            f"Now add a `SlidingWindowCounter(limit, window_sec)` class to `{PROJ_DIR}/ratelimit.py` with `allow(key, now=None)` and `remaining(key, now=None)`, "
            f"add 4 unit tests for it in `{PROJ_DIR}/test_ratelimit.py`, and run the full test suite.",
        ),
        (
            "T3_add_cli_and_bench",
            True,
            f"Add `{PROJ_DIR}/bench.py` that simulates 10,000 requests across 20 keys against both `TokenBucket` and `SlidingWindowCounter`, "
            "prints throughput (ops/sec) and allow-rate as JSON, and run it.",
        ),
        (
            "T4_audit_and_edge_cases",
            True,
            f"Inspect all files in `{PROJ_DIR}` for concurrency, negative-time, or floating-point precision edge cases. "
            "Add at least 3 edge-case tests to `test_ratelimit.py`, fix any bugs found, and verify all tests pass.",
        ),
        (
            "T5_refactor_config_module",
            True,
            f"Refactor `{PROJ_DIR}` by adding `{PROJ_DIR}/presets.py` defining 3 named rate-limit presets (`api_free`, `api_pro`, `burst_ingest`) "
            "and a `build_limiter(preset_name)` factory, add tests for all 3 presets, and run all tests.",
        ),
        (
            "T6_long_markdown_summary",
            True,
            f"Write a comprehensive architectural documentation report (with H1-H3 headings, a comparison Markdown table, nested bullet points, "
            "a numbered deployment checklist, and a Python usage code block) summarizing everything built in this session. Do not edit files.",
        ),
        (
            "T7_inline_html_dashboard",
            True,
            "Generate a self-contained interactive HTML/SVG benchmark dashboard inside a single ```html fenced code block summarizing the test counts, "
            "presets, and benchmark ops/sec from Turn 3.",
        ),
        (
            "T8_memory_recall_final",
            True,
            "Without re-reading any files, list: (1) total number of unit tests passing, (2) all 3 preset names from Turn 5, and (3) the approximate ops/sec from Turn 3.",
        ),
    ]

    turn_results = []
    try:
        for name, auto_mode, prompt in turns_spec:
            api_json("POST", "/api/policy/auto-approve", {"enabled": auto_mode})
            print(f"\n=== {name} (auto={auto_mode}) ===", flush=True)
            r = stream_sse("/api/chat", {"session_id": sid, "message": prompt})
            approvals_handled = []

            # If manual approval triggered, automatically exercise /api/approvals/:id/decide-stream!
            pending = list(r["pending_approvals"])
            while pending:
                ap = pending.pop(0)
                print(f"  -> approving {ap['id'][:8]} ({ap['request']['kind']}) via decide-stream...", flush=True)
                ar = stream_sse(f"/api/approvals/{ap['id']}/decide-stream", {"approve": True})
                approvals_handled.append(
                    {
                        "approval_id": ap["id"],
                        "kind": ap["request"]["kind"],
                        "elapsed_s": ar["elapsed_s"],
                        "ttfe_ms": ar["ttfe_ms"],
                        "ttft_ms": ar["ttft_ms"],
                        "max_gap_ms": ar["max_gap_ms"],
                        "tir_hops": ar["tir_hops"],
                        "content_deltas": ar["content_deltas"],
                        "decode_tok_s": ar["decode_tok_s"],
                    }
                )
                pending.extend(ar["pending_approvals"])

            r["name"] = name
            r["auto_mode"] = auto_mode
            r["approvals_handled"] = approvals_handled
            r["rss_mib"] = get_modesty_service_rss_mib()
            turn_results.append(r)
            print(
                f"  elapsed={r['elapsed_s']}s | TTFE={r['ttfe_ms']}ms | TTFT={r['ttft_ms']}ms "
                f"| max_gap={r['max_gap_ms']}ms (after {r['max_gap_after']}) "
                f"| deltas={r['content_deltas']} ({r['events_per_sec']} ev/s) "
                f"| TIR={r['tir_hops']} ({r['tir_total_ms']}ms) rb={r['rollbacks']} fold={r['folds']} "
                f"| p={r['prompt_tokens']} c={r['completion_tokens']} tok/s={r['decode_tok_s']:.1f} "
                f"| approvals={len(approvals_handled)} | RSS={r['rss_mib']}MiB",
                flush=True,
            )
    finally:
        stop_poll.set()
        poller.join(timeout=3)
        api_json("POST", "/api/policy/auto-approve", {"enabled": orig_auto})

    # Verify final unittest suite in PROJ_DIR
    uproc = subprocess.run(
        ["python3", "-m", "unittest", "discover", "-s", str(PROJ_DIR), "-v"],
        capture_output=True,
        text=True,
    )
    rss_end = get_modesty_service_rss_mib()

    valid_st = sorted(x for x in status_latencies if x >= 0)
    valid_se = sorted(x for x in sessions_latencies if x >= 0)
    summary = {
        "session_id": sid,
        "rss_start_mib": rss_start,
        "rss_end_mib": rss_end,
        "unittest_rc": uproc.returncode,
        "unittest_tail": (uproc.stdout + "\n" + uproc.stderr)[-500:],
        "concurrent_polling": {
            "status_samples": len(valid_st),
            "status_errors": status_latencies.count(-1.0),
            "status_p50_ms": round(statistics.median(valid_st), 1) if valid_st else 0,
            "status_p95_ms": round(_percentile_linear(valid_st, 0.95), 1) if valid_st else 0,
            "status_max_ms": round(max(valid_st), 1) if valid_st else 0,
            "sessions_samples": len(valid_se),
            "sessions_errors": sessions_latencies.count(-1.0),
            "sessions_p50_ms": round(statistics.median(valid_se), 1) if valid_se else 0,
            "sessions_p95_ms": round(_percentile_linear(valid_se, 0.95), 1) if valid_se else 0,
            "sessions_max_ms": round(max(valid_se), 1) if valid_se else 0,
        },
        "turns": turn_results,
    }
    OUT_JSON.write_text(json.dumps(summary, indent=2))
    print("\n=== CONCURRENT POLLING SUMMARY ===")
    print(json.dumps(summary["concurrent_polling"], indent=2))
    print(f"Final unittest rc={uproc.returncode} | RSS: {rss_start} -> {rss_end} MiB")


if __name__ == "__main__":
    main()
