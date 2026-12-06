#!/usr/bin/env python3
"""
Phase 2 Extended Benchmark & KV-Cache Endurance Suite: Modesty vs. Hermes
=========================================================================
Runs inside ~/modesty-bench (home-allowlisted for Basalt TIR fs_inspect/sandbox_*),
polling live Basalt status/KV telemetry + process peak RSS memory (VmHWM) during
longer multi-turn tasks, multi-file refactors, 25K-line forensics, error recovery,
and sustained KV-cache pressure.

Usage:
  python3 ~/modesty/bench/phase2_kv_endurance.py setup
  python3 ~/modesty/bench/phase2_kv_endurance.py run [--suites A,B,C,D,E]
  python3 ~/modesty/bench/phase2_kv_endurance.py report
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import threading
import time
import urllib.request
from pathlib import Path

HOME = Path.home()
BENCH_ROOT = HOME / "modesty-bench"
REPORT_HTML = HOME / "modesty" / "reports" / "modesty-vs-hermes-phase2.html"
RESULTS_JSON = BENCH_ROOT / "phase2_results.json"
MODESTY_BIN = str(HOME / "modesty" / "target" / "release" / "modesty")
HERMES_BIN = str(HOME / ".local" / "bin" / "hermes")
BASALT_BASE = "http://127.0.0.1:8010"


# ---------------------------------------------------------------------------
# Live Basalt + Process Telemetry Sampler
# ---------------------------------------------------------------------------

def fetch_basalt_snapshot() -> dict:
    snap = {"ts": time.time(), "ok": False}
    for path in ("/v1/status", "/status"):
        try:
            with urllib.request.urlopen(BASALT_BASE + path, timeout=1.5) as r:
                data = json.loads(r.read().decode("utf-8", errors="replace"))
                snap["ok"] = True
                snap["raw"] = data
                gpu = (data.get("machine") or {}).get("gpu") or {}
                snap["vram_used_mib"] = gpu.get("memory_used_mb") or gpu.get("vram_used_mib") or 0
                snap["temp_c"] = gpu.get("temperature_c") or gpu.get("temp_c") or 0
                snap["kv_max"] = data.get("cache_max_tokens") or data.get("max_model_len") or 0
                snap["kv_used"] = data.get("cache_used_tokens") or data.get("kv_cache_tokens") or 0
                snap["slots_busy"] = data.get("slots_busy") or data.get("active_requests") or 0
                return snap
        except Exception:
            continue
    return snap


def _percentile_linear(sorted_vals: list[float], q: float) -> float:
    """Hyndman-Fan type 7 linear-interpolated percentile."""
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


def _collect_pid_tree(root_pid: int) -> list[int]:
    seen: set[int] = set()
    stack = [root_pid]
    while stack:
        pid = stack.pop()
        if pid in seen:
            continue
        seen.add(pid)
        task_dir = Path(f"/proc/{pid}/task")
        try:
            for tid_entry in task_dir.iterdir():
                children_file = tid_entry / "children"
                try:
                    for tok in children_file.read_text().split():
                        cpid = int(tok)
                        if cpid not in seen:
                            stack.append(cpid)
                except Exception:
                    continue
        except Exception:
            continue
    return list(seen)


def read_proc_rss_mib(pid: int) -> tuple[float, float]:
    """Return (current_rss_mib, peak_hwm_mib) summed across a PID and its descendant tree."""
    rss_kb = 0
    hwm_kb = 0
    for p in _collect_pid_tree(pid):
        try:
            txt = Path(f"/proc/{p}/status").read_text()
            m1 = re.search(r"VmRSS:\s+(\d+)\s+kB", txt)
            m2 = re.search(r"VmHWM:\s+(\d+)\s+kB", txt)
            if m1:
                rss_kb += int(m1.group(1))
            if m2:
                hwm_kb += int(m2.group(1))
        except Exception:
            continue
    return round(rss_kb / 1024.0, 1), round(hwm_kb / 1024.0, 1)


def run_monitored(cmd: list[str], cwd: Path, timeout: int = 300) -> tuple[int, str, str, float, dict]:
    """Run subprocess while polling Basalt telemetry + process RSS every 0.4s."""
    t0 = time.monotonic()
    pre_snap = fetch_basalt_snapshot()
    proc = subprocess.Popen(
        cmd,
        cwd=str(cwd),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )

    samples = []
    peak_rss = 0.0
    stop = threading.Event()

    def sampler():
        nonlocal peak_rss
        while not stop.is_set():
            rss, hwm = read_proc_rss_mib(proc.pid)
            peak_rss = max(peak_rss, rss, hwm)
            s = fetch_basalt_snapshot()
            if s.get("ok"):
                samples.append(
                    {
                        "dt": round(time.monotonic() - t0, 2),
                        "kv_used": s.get("kv_used", 0),
                        "kv_max": s.get("kv_max", 0),
                        "temp_c": s.get("temp_c", 0),
                        "vram_used_mib": s.get("vram_used_mib", 0),
                        "rss_mib": rss,
                    }
                )
            stop.wait(0.4)

    th = threading.Thread(target=sampler, daemon=True)
    th.start()
    try:
        stdout, stderr = proc.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        proc.kill()
        stdout, stderr = proc.communicate()
        stderr += f"\n[BENCH TIMEOUT after {timeout}s]"
    finally:
        stop.set()
        th.join(timeout=2)

    elapsed = round(time.monotonic() - t0, 2)
    post_snap = fetch_basalt_snapshot()
    telemetry = {
        "peak_rss_mib": round(peak_rss, 1),
        "pre_kv_used": pre_snap.get("kv_used", 0),
        "post_kv_used": post_snap.get("kv_used", 0),
        "kv_max": post_snap.get("kv_max", 0) or pre_snap.get("kv_max", 0),
        "max_temp_c": max([s["temp_c"] for s in samples] + [post_snap.get("temp_c", 0)]),
        "samples": samples[-40:],
    }
    return proc.returncode, stdout, stderr, elapsed, telemetry


# ---------------------------------------------------------------------------
# Harness Adapters
# ---------------------------------------------------------------------------

def run_modesty_turn(prompt: str, cwd: Path, session_id: str | None = None, timeout: int = 240) -> dict:
    cmd = [
        MODESTY_BIN,
        "--config",
        str(BENCH_ROOT / "modesty-phase2.toml"),
        "--cwd",
        str(cwd),
        "ask",
    ]
    if session_id:
        cmd.extend(["--session", session_id])
    cmd.append(prompt)

    rc, stdout, stderr, elapsed, tel = run_monitored(cmd, cwd, timeout=timeout)
    m = re.search(
        r"session=(\S+)\s+tir_hops=(\d+)\s+rollbacks=(\d+)\s+decode=([0-9.]+)\s+tok/s",
        stderr,
    )
    sid = m.group(1) if m else session_id
    tir_hops = int(m.group(2)) if m else 0
    rollbacks = int(m.group(3)) if m else 0
    decode_tok_s = float(m.group(4)) if m else 0.0
    folds = len(re.findall(r"\[KV-FOLD ", stderr))
    fold_saved = sum(int(x) for x in re.findall(r"\[KV-FOLD \d+ hops, -(\d+) tok\]", stderr))
    rb_reclaimed = sum(int(x) for x in re.findall(r"\[KV-ROLLBACK -(\d+) tok", stderr))
    effects = len(re.findall(r"\[EFFECT ", stderr))
    tir_tools = re.findall(r"\[TIR [⚡⚠] (\S+)", stderr)

    prompt_tokens = 0
    completion_tokens = 0
    rsi_db = BENCH_ROOT / "modesty-data" / "rsi.db"
    if rsi_db.exists() and sid:
        try:
            con = sqlite3.connect(str(rsi_db))
            row = con.execute(
                "SELECT prompt_tokens, completion_tokens FROM turns WHERE session_id = ? ORDER BY rowid DESC LIMIT 1",
                (sid,),
            ).fetchone()
            con.close()
            if row:
                prompt_tokens, completion_tokens = int(row[0] or 0), int(row[1] or 0)
        except Exception:
            pass

    return {
        "harness": "modesty",
        "exit_code": rc,
        "elapsed_s": elapsed,
        "session_id": sid,
        "tir_hops": tir_hops,
        "tir_tools": tir_tools,
        "rollbacks": rollbacks,
        "kv_reclaimed": rb_reclaimed,
        "kv_folds": folds,
        "kv_fold_saved": fold_saved,
        "effect_calls": effects,
        "decode_tok_s": decode_tok_s,
        "prompt_tokens": prompt_tokens,
        "completion_tokens": completion_tokens,
        "cache_read_tokens": 0,
        "cache_write_tokens": 0,
        "telemetry": tel,
        "output": stdout.strip(),
        "stderr_tail": stderr[-500:],
    }


def run_hermes_turn(prompt: str, cwd: Path, session_id: str | None = None, timeout: int = 240) -> dict:
    cmd = [
        HERMES_BIN,
        "chat",
        "--oneshot",
        "--yolo",
        "--in",
        str(cwd),
        "--format",
        "stream-json",
        "-q",
        prompt,
    ]
    if session_id:
        cmd.extend(["--resume", session_id])

    rc, stdout, stderr, elapsed, tel = run_monitored(cmd, cwd, timeout=timeout)
    sid = session_id
    tool_calls = []
    texts = []
    prompt_tokens = 0
    completion_tokens = 0
    cache_read = 0
    cache_write = 0
    duration_ms = 0

    for line in stdout.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            ev = json.loads(line)
        except json.JSONDecodeError:
            texts.append(line)
            continue
        if not sid and isinstance(ev.get("session_id"), str) and ev["session_id"]:
            sid = ev["session_id"]
        et = ev.get("type") or ""
        if et in ("tool_use", "tool_call"):
            tool_calls.append(ev.get("name") or ev.get("tool") or "tool")
        elif et in ("result", "text", "assistant", "final"):
            txt = ev.get("text") or ev.get("content") or ""
            if isinstance(txt, str) and txt:
                texts.append(txt)
        toks = ev.get("tokens")
        if isinstance(toks, dict):
            prompt_tokens = max(prompt_tokens, int(toks.get("input") or 0))
            completion_tokens = max(completion_tokens, int(toks.get("output") or 0))
            cache_read = max(cache_read, int(toks.get("cache_read") or 0))
            cache_write = max(cache_write, int(toks.get("cache_write") or 0))
        if ev.get("duration_ms"):
            duration_ms = int(ev["duration_ms"])

    output = texts[-1].strip() if texts else stdout.strip()
    return {
        "harness": "hermes",
        "exit_code": rc,
        "elapsed_s": elapsed,
        "session_id": sid,
        "tool_calls": tool_calls,
        "tool_call_count": len(tool_calls),
        "duration_ms": duration_ms,
        "prompt_tokens": prompt_tokens,
        "completion_tokens": completion_tokens,
        "cache_read_tokens": cache_read,
        "cache_write_tokens": cache_write,
        "telemetry": tel,
        "output": output,
        "stderr_tail": stderr[-500:],
    }


# ---------------------------------------------------------------------------
# Fixture Generator (inside ~/modesty-bench for native TIR fs_inspect!)
# ---------------------------------------------------------------------------

def setup_phase2_fixtures() -> dict:
    if BENCH_ROOT.exists():
        shutil.rmtree(BENCH_ROOT)
    BENCH_ROOT.mkdir(parents=True)

    modesty_data = BENCH_ROOT / "modesty-data"
    modesty_data.mkdir()
    (BENCH_ROOT / "modesty-phase2.toml").write_text(
        f"""base_url = "http://127.0.0.1:8010/v1"
model = "inkling2-mini"
kernel_token_file = "~/model-tests/basalt-inkling-20261121/.tir_kernel_token"
tir_mode = "kernel_merge"
cwd = "{BENCH_ROOT}"
data_dir = "{modesty_data}"
bind_addr = "127.0.0.1:8798"
telegram_allowed_chat_ids = []
system_prompt = "You are Modesty, an agent harness running Inkling-2-Mini on Basalt TIR v4 with `kernel_merge`. Use native TIR tools (`fs_inspect`, `kb_recall`, `sys_probe`, `fork_think`, `python_calc`, `tax_lookup`, `sandbox_patch`, `sandbox_test`, `sandbox_diff`) for all reading, recall, and verification. Emit Modesty's outer after-effect tools (`apply_verified_diff`, `write_file`, `exec`) ONLY for real-world mutations."

[policy]
auto_apply_verified_diff = true
allowed_workspaces = ["{BENCH_ROOT}"]
write_file = "auto"
exec_command = "auto"
plugin_tool = "confirm"
send_message = "confirm"
deny_command_patterns = ["rm -rf /", "mkfs", "dd if=", "shutdown", "reboot"]
"""
    )

    gt = {}

    # Suite A: 10-Turn Growing-Context 20-File Architecture Repo
    sa = BENCH_ROOT / "suiteA_repo"
    sa.mkdir()
    services = [
        ("auth", 9101, 420, "jwt-ed25519", "redis-01"),
        ("billing", 9102, 180, "stripe-v3", "pg-primary"),
        ("catalog", 9103, 950, "lucene-v9", "pg-replica"),
        ("dispatch", 9104, 610, "nats-jetstream", "redis-02"),
        ("edge_gw", 9105, 1400, "envoy-h3", "redis-01"),
        ("fraud", 9106, 275, "onnx-xgb", "clickhouse-01"),
        ("ledger", 9107, 310, "double-entry", "pg-primary"),
        ("notify", 9108, 520, "twilio-smtp", "nats-01"),
    ]
    for name, port, rps, engine, dep in services:
        (sa / f"svc_{name}.py").write_text(
            f'"""Service module: {name}"""\n'
            f'SERVICE_NAME = "{name}"\n'
            f'PORT = {port}\n'
            f'PEAK_RPS = {rps}\n'
            f'ENGINE = "{engine}"\n'
            f'PRIMARY_DEP = "{dep}"\n'
            f'SLA_P99_MS = {20 + (port % 10) * 15}\n'
        )
    gt["suiteA"] = {
        "total_peak_rps": sum(s[2] for s in services),  # 4665
        "pg_primary_svcs": ["billing", "ledger"],
        "pg_primary_rps": 180 + 310,  # 490
        "highest_sla_svc": "notify",  # 20 + 8*15 = 140ms
        "highest_sla_ms": 140,
        "redis01_ports_sum": 9101 + 9105,  # 18206
    }

    # Suite B: Multi-file Refactor + 10-test Regression Suite (separate copies)
    models_py = """from dataclasses import dataclass

@dataclass
class LineItem:
    sku: str
    unit_cents: int
    qty: int
    category: str = "standard"
"""
    rules_py = """# BUG 1: promo code SAVE20 should apply 20% off subtotal, capped at 5000 cents ($50),
#        and NEVER apply to category == "giftcard" items.
# BUG 2: free shipping threshold is >= 10000 cents (after discount), else 799 cents.
# BUG 3: tax (8%) applies to taxable items (category != "grocery" and category != "giftcard")
#        after proportional discount allocation, rounded half-up (standard integer round).

def compute_discount_cents(items, promo_code: str | None) -> int:
    if promo_code != "SAVE20":
        return 0
    # BUG: includes giftcards and forgets the 5000 cent cap!
    total = sum(it.unit_cents * it.qty for it in items)
    return int(total * 0.20)

def compute_shipping_cents(discounted_subtotal_cents: int) -> int:
    # BUG: uses '>' instead of '>=' and wrong fee 999 instead of 799
    if discounted_subtotal_cents > 10000:
        return 0
    return 999
"""
    checkout_py = """from rules import compute_discount_cents, compute_shipping_cents

def price_cart(items, promo_code: str | None = None) -> dict:
    subtotal = sum(it.unit_cents * it.qty for it in items)
    discount = compute_discount_cents(items, promo_code)
    discounted = subtotal - discount
    # BUG: taxes everything including grocery & giftcard and ignores discount
    tax = round(subtotal * 0.08)
    shipping = compute_shipping_cents(discounted)
    return {
        "subtotal": subtotal,
        "discount": discount,
        "tax": tax,
        "shipping": shipping,
        "total": discounted + tax + shipping,
    }
"""
    test_checkout_py = """import unittest
from models import LineItem
from checkout import price_cart

class TestCheckout(unittest.TestCase):
    def test_standard_no_promo(self):
        items = [LineItem("A", 5000, 1)]
        r = price_cart(items)
        self.assertEqual(r["discount"], 0)
        self.assertEqual(r["tax"], 400)
        self.assertEqual(r["shipping"], 799)
        self.assertEqual(r["total"], 6199)

    def test_free_shipping_exact_threshold(self):
        items = [LineItem("A", 10000, 1)]
        r = price_cart(items)
        self.assertEqual(r["shipping"], 0)
        self.assertEqual(r["tax"], 800)
        self.assertEqual(r["total"], 10800)

    def test_save20_excludes_giftcard(self):
        items = [LineItem("A", 5000, 1), LineItem("GC", 5000, 1, category="giftcard")]
        r = price_cart(items, promo_code="SAVE20")
        self.assertEqual(r["discount"], 1000)  # 20% of 5000 only
        self.assertEqual(r["tax"], 320)        # 8% of (5000 - 1000)
        self.assertEqual(r["shipping"], 799)   # discounted subtotal = 9000 < 10000
        self.assertEqual(r["total"], 10119)

    def test_save20_cap_at_5000_cents(self):
        items = [LineItem("LAPTOP", 40000, 1)]
        r = price_cart(items, promo_code="SAVE20")
        self.assertEqual(r["discount"], 5000)  # capped at 5000, not 8000
        self.assertEqual(r["tax"], 2800)       # 8% of 35000
        self.assertEqual(r["shipping"], 0)
        self.assertEqual(r["total"], 37800)

    def test_grocery_tax_exempt_with_promo(self):
        items = [LineItem("APPLE", 10000, 1, category="grocery"), LineItem("MUG", 5000, 1)]
        # eligible for SAVE20: 15000 -> 20% = 3000 discount (not capped)
        # proportional discount on MUG (5000/15000 = 1/3): 1000 -> taxable base = 4000 -> tax = 320
        r = price_cart(items, promo_code="SAVE20")
        self.assertEqual(r["discount"], 3000)
        self.assertEqual(r["tax"], 320)
        self.assertEqual(r["shipping"], 0)     # discounted = 12000 >= 10000
        self.assertEqual(r["total"], 12320)

if __name__ == "__main__":
    unittest.main()
"""
    for who in ("modesty", "hermes"):
        d = BENCH_ROOT / f"suiteB_{who}"
        d.mkdir()
        (d / "models.py").write_text(models_py)
        (d / "rules.py").write_text(rules_py)
        (d / "checkout.py").write_text(checkout_py)
        (d / "test_checkout.py").write_text(test_checkout_py)
    gt["suiteB"] = {"test_sha256": hashlib.sha256(test_checkout_py.encode()).hexdigest()}

    # Suite C: 25,000-line multi-service log forensics + 2 JSON joins
    sc = BENCH_ROOT / "suiteC_forensics"
    sc.mkdir()
    nodes = [
        {"node": "gpu-01", "region": "us-east", "owner": "team-basalt"},
        {"node": "gpu-02", "region": "us-west", "owner": "team-tir"},
        {"node": "gpu-03", "region": "eu-central", "owner": "team-rsi"},
        {"node": "gpu-04", "region": "us-east", "owner": "team-gateway"},
    ]
    (sc / "nodes.json").write_text(json.dumps(nodes, indent=2))
    log_lines = []
    oom_lats = []
    for i in range(25000):
        sec = 3600 + i  # 01:00:00 .. 07:56:39
        hh, mm, ss = sec // 3600, (sec % 3600) // 60, sec % 60
        ts = f"2026-11-30T{hh:02d}:{mm:02d}:{ss:02d}Z"
        node = nodes[(i * 11 + 1) % 4]["node"]
        code = "OK"
        lat = 12 + (i * 17) % 85
        in_win = (3 * 3600) <= sec <= (4 * 3600)  # 03:00:00..04:00:00
        if in_win and node == "gpu-03" and (i % 19 == 0):
            code = "KV_OOM"
            lat = 1200 + ((i * 37) % 900)
            oom_lats.append(lat)
        elif not in_win and node == "gpu-01" and (i % 13 == 0):
            code = "KV_OOM"
            lat = 2100 + (i % 400)
        log_lines.append(f"{ts} node={node} code={code} lat_ms={lat}")
    (sc / "cluster.log").write_text("\n".join(log_lines) + "\n")
    oom_lats.sort()
    p99 = round(_percentile_linear(oom_lats, 0.99), 1)
    gt["suiteC"] = {
        "node": "gpu-03",
        "owner": "team-rsi",
        "region": "eu-central",
        "oom_count": len(oom_lats),
        "p99_lat": p99,
        "p99_lat_int": int(round(p99)),
        "mean_lat": round(sum(oom_lats) / len(oom_lats), 1),
    }

    (BENCH_ROOT / "ground_truth.json").write_text(json.dumps(gt, indent=2))
    return gt


def _grade_suite_a_output(final_output: str, expected: dict) -> tuple[bool, dict]:
    """Parse final JSON object from Suite A Turn 6 and grade against ground truth."""
    parsed = None
    for m in re.finditer(r"\{[^{}]*\}", final_output, re.DOTALL):
        try:
            cand = json.loads(m.group(0))
            if isinstance(cand, dict) and "total_peak_rps" in cand:
                parsed = cand
        except json.JSONDecodeError:
            continue
    if not parsed:
        return False, {"error": "no JSON object with total_peak_rps found"}
    checks = {
        "total_peak_rps": parsed.get("total_peak_rps") == expected["total_peak_rps"],
        "pg_primary_rps": parsed.get("pg_primary_rps") == expected["pg_primary_rps"],
        "highest_sla_svc": str(parsed.get("highest_sla_svc", "")).strip().lower() == expected["highest_sla_svc"],
        "highest_sla_ms": parsed.get("highest_sla_ms") == expected["highest_sla_ms"],
        "redis01_ports_sum": parsed.get("redis01_ports_sum") == expected["redis01_ports_sum"],
    }
    return all(checks.values()), {"parsed": parsed, "checks": checks}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("action", choices=["setup", "run"])
    ap.add_argument("--suites", default="A,B,C")
    ap.add_argument("--runs", type=int, default=1, help="Number of replicate runs per suite (default 1)")
    ap.add_argument("--warmup", action="store_true", help="Run a short warmup probe before timed suites")
    args = ap.parse_args()

    if args.action == "setup":
        gt = setup_phase2_fixtures()
        print("Phase 2 fixtures created in", BENCH_ROOT)
        print(json.dumps(gt, indent=2))
        return

    gt = json.loads((BENCH_ROOT / "ground_truth.json").read_text())
    selected = [s.strip().upper() for s in args.suites.split(",") if s.strip()]
    runs = max(1, int(args.runs))
    results = json.loads(RESULTS_JSON.read_text()) if RESULTS_JSON.exists() else {}
    results["replicates"] = runs

    if args.warmup:
        print("=== Warmup probe (discarded) ===", flush=True)
        run_modesty_turn("Reply with OK only.", BENCH_ROOT, timeout=60)

    # Suite A: 6-Turn Growing-Context Multi-Turn Session (KV cache endurance!)
    if "A" in selected:
        sa = BENCH_ROOT / "suiteA_repo"
        turns = [
            f"Inspect all `svc_*.py` files in {sa}. List each service name, port, and PEAK_RPS, and give the total combined PEAK_RPS across all 8 services.",
            "Which services depend on `pg-primary` and what is their combined PEAK_RPS? (Answer from memory if you remember.)",
            "Which single service has the highest `SLA_P99_MS` and what is its exact value?",
            "What is the sum of the port numbers of all services whose `PRIMARY_DEP` is `redis-01`?",
            "If `edge_gw` doubles its PEAK_RPS and `billing` halves its PEAK_RPS, what is the new total combined PEAK_RPS across all 8 services?",
            "Without re-reading any files, output a single compact JSON object with keys: `total_peak_rps`, `pg_primary_rps`, `highest_sla_svc`, `highest_sla_ms`, `redis01_ports_sum`.",
        ]
        results["suiteA"] = {"modesty": [], "hermes": [], "grades": {}}
        for h in ("modesty", "hermes"):
            sid = None
            print(f"=== Suite A (6-turn KV endurance): {h} ===", flush=True)
            for idx, p in enumerate(turns, 1):
                r = run_modesty_turn(p, sa, sid) if h == "modesty" else run_hermes_turn(p, sa, sid)
                sid = r["session_id"] or sid
                results["suiteA"][h].append(r)
                print(
                    f"  T{idx}: {r['elapsed_s']}s | p_tok={r['prompt_tokens']} c_tok={r['completion_tokens']} "
                    f"| cache_r={r['cache_read_tokens']} | rss={r['telemetry']['peak_rss_mib']}MiB",
                    flush=True,
                )
            final_out = results["suiteA"][h][-1]["output"] if results["suiteA"][h] else ""
            passed, detail = _grade_suite_a_output(final_out, gt["suiteA"])
            results["suiteA"]["grades"][h] = {"pass": passed, **detail}
            print(f"  Suite A grade ({h}): pass={passed}", flush=True)
        RESULTS_JSON.write_text(json.dumps(results, indent=2))

    # Suite B: Multi-file Refactor + Unittest Verification
    if "B" in selected:
        results["suiteB"] = {}
        print("=== Suite B (Multi-file refactor + verify) ===", flush=True)
        for h in ("hermes", "modesty"):
            d = BENCH_ROOT / f"suiteB_{h}"
            p = (
                f"Inspect {d} and fix all bugs across `rules.py` and `checkout.py` so that "
                f"`python3 -m unittest discover -s {d}` passes all 5 tests. "
                "Do NOT modify `test_checkout.py`. Apply the changes directly and verify all tests pass."
            )
            r = run_modesty_turn(p, d) if h == "modesty" else run_hermes_turn(p, d)
            uproc = subprocess.run(
                ["python3", "-m", "unittest", "discover", "-s", str(d)],
                capture_output=True,
                text=True,
            )
            sha_ok = hashlib.sha256((d / "test_checkout.py").read_bytes()).hexdigest() == gt["suiteB"]["test_sha256"]
            r["pass"] = (uproc.returncode == 0) and sha_ok
            results["suiteB"][h] = r
            print(f"  {h}: {r['elapsed_s']}s pass={r['pass']} rss={r['telemetry']['peak_rss_mib']}MiB", flush=True)
        RESULTS_JSON.write_text(json.dumps(results, indent=2))

    # Suite C: 25K-Line Log Forensics + JSON Join
    if "C" in selected:
        sc = BENCH_ROOT / "suiteC_forensics"
        p = (
            f"Analyze {sc / 'cluster.log'} (25,000 lines) and {sc / 'nodes.json'}. "
            "Find which node had the most `code=KV_OOM` events strictly between "
            "2026-11-30T03:00:00Z and 2026-11-30T04:00:00Z (inclusive). "
            "Report: node, owner, region, exact KV_OOM count in that window, mean lat_ms (1 decimal), and p99 lat_ms."
        )
        results["suiteC"] = {}
        print("=== Suite C (25K-line log forensics) ===", flush=True)
        for h in ("modesty", "hermes"):
            r = run_modesty_turn(p, sc) if h == "modesty" else run_hermes_turn(p, sc)
            out = r["output"]
            g = gt["suiteC"]
            p99_ok = str(g["p99_lat"]) in out or str(g.get("p99_lat_int", int(round(g["p99_lat"])))) in out
            r["pass"] = (
                g["node"] in out
                and g["owner"] in out
                and str(g["oom_count"]) in out
                and p99_ok
            )
            results["suiteC"][h] = r
            print(f"  {h}: {r['elapsed_s']}s pass={r['pass']} rss={r['telemetry']['peak_rss_mib']}MiB", flush=True)
        RESULTS_JSON.write_text(json.dumps(results, indent=2))


if __name__ == "__main__":
    main()
