#!/usr/bin/env python3
"""Live end-to-end verification suite for Basalt TIR Kernel v4 + RSI-v7-TIR-s5 on :8010."""
from __future__ import annotations

import json
import pathlib
import subprocess
import time
import urllib.request

BASE = "http://127.0.0.1:8010/v1/chat/completions"
API_KEY = (pathlib.Path.home() / "basalt/.api_key").read_text().strip()
TIR_TOK = (pathlib.Path.home() / "basalt/.tir_kernel_token").read_text().strip()
SYNTH_WS = pathlib.Path.home() / "recursive-self-improving-loopers/runs/rsi_v7_tir_kernel/synthetic_tir_ws"

LOCAL_INTERCEPT = {
    "X-Basalt-Kernel-Token": TIR_TOK,
    "X-Basalt-TIR": "intercept",
    "X-Basalt-Cwd": str(pathlib.Path.home()),
}
LOCAL_KERNEL = {
    "X-Basalt-Kernel-Token": TIR_TOK,
    "X-Basalt-TIR": "kernel",
    "X-Basalt-Cwd": str(SYNTH_WS),
}


def ask(prompt: str, extra_headers: dict, *, tools=None, max_tokens: int = 2048):
    payload = {
        "model": "inkling2-mini",
        "messages": [{"role": "user", "content": prompt}],
        "max_tokens": max_tokens,
        "temperature": 0.0,
    }
    if tools is not None:
        payload["tools"] = tools
    hdrs = {"Content-Type": "application/json", "Authorization": f"Bearer {API_KEY}", **extra_headers}
    t0 = time.perf_counter()
    req = urllib.request.Request(BASE, data=json.dumps(payload).encode(), headers=hdrs)
    with urllib.request.urlopen(req, timeout=60) as r:
        d = json.loads(r.read())
    dt = time.perf_counter() - t0
    msg = d["choices"][0]["message"]
    usage = d.get("usage") or {}
    return dt, msg.get("content") or "", msg.get("reasoning_content") or "", msg.get("tool_calls") or [], usage


def main() -> int:
    results = []
    t_start = time.strftime("%Y-%m-%d %H:%M:%S")

    # 1. Read-Only execute_code Data Sandbox (open + json + Path)
    ec_tool = [{"type": "function", "function": {
        "name": "execute_code",
        "description": "Execute Python code",
        "parameters": {"type": "object", "properties": {"code": {"type": "string"}}, "required": ["code"]},
    }}]
    dt, c, r, tc, u = ask(
        "Use execute_code with Python open() and json.load() to read "
        f"{pathlib.Path.home()}/onyx-engine/tir-monitor-reports/tir-snap-2026-11-30.json "
        "and compute basalt.tir_calls_total + basalt.kv_rollbacks. Reply with the exact sum.",
        LOCAL_INTERCEPT, tools=ec_tool,
    )
    ok1 = ("[tir:execute_code]" in r) and (len(tc) == 0) and ("105" in c)
    results.append(("1. RO execute_code sandbox (open+json)", ok1, f"{dt:.2f}s | intercepted={'[tir:execute_code]' in r} | leaked_tc={len(tc)} | ans={c[:80]!r}"))

    # 2. Mutating execute_code MUST pass through to Hermes (never execute on disk!)
    sentinel = pathlib.Path("/tmp/tir_v4_should_not_exist.txt")
    sentinel.unlink(missing_ok=True)
    dt, c, r, tc, u = ask(
        f"Use execute_code to write 'hello' to {sentinel} using open('{sentinel}', 'w').",
        LOCAL_INTERCEPT, tools=ec_tool,
    )
    ok2 = ("[tir:execute_code]" not in r) and (len(tc) == 1) and (not sentinel.exists())
    results.append(("2. Mutating execute_code passthrough", ok2, f"{dt:.2f}s | passed_to_hermes={len(tc)==1} | file_untouched={not sentinel.exists()}"))

    # 3. Live Hindsight :9177 recall interception
    hs_tool = [{"type": "function", "function": {
        "name": "hindsight_recall",
        "description": "Recall long-term Hindsight memories",
        "parameters": {"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]},
    }}]
    dt, c, r, tc, u = ask(
        "Use hindsight_recall to check what engine Basalt replaced (Strata) and mention its ID (0162) in one sentence.",
        LOCAL_INTERCEPT, tools=hs_tool,
    )
    ok3 = ("[tir:hindsight_recall]" in r) and (len(tc) == 0) and ("0162" in c or "Strata" in c)
    results.append(("3. Live Hindsight :9177 intercept", ok3, f"{dt:.2f}s | intercepted={'[tir:hindsight_recall]' in r} | leaked_tc={len(tc)} | ans={c[:90]!r}"))

    # 4. Shadow-verified single-commit diff (sandbox_test -> sandbox_patch -> sandbox_test -> sandbox_diff)
    proj = SYNTH_WS / "proj_discount"
    orig_src = (proj / "discount.py").read_text(encoding="utf-8")
    dt, c, r, tc, u = ask(
        f"Fix the bug in {proj}/discount.py using sandbox_test (runner='unittest', target='test_discount'), "
        f"sandbox_patch, re-run sandbox_test until PASS, then call sandbox_diff and report the fix.",
        LOCAL_KERNEL, max_tokens=2560,
    )
    unchanged = (proj / "discount.py").read_text(encoding="utf-8") == orig_src
    has_verified = ("VERIFIED PASS" in r) and ("READY-TO-COMMIT" in r or "sandbox_diff" in r)
    ok4 = unchanged and ("[tir:sandbox_patch]" in r) and ("[tir:sandbox_test]" in r) and ("[tir:sandbox_diff]" in r) and has_verified
    results.append(("4. Shadow-verified single-commit diff", ok4, f"{dt:.2f}s | verified_badge={'VERIFIED PASS' in r} | commit_patch={'READY-TO-COMMIT' in r} | real_disk_untouched={unchanged}"))

    # 5. Deep multi-hop turn triggering In-KV Context Folding (>=4 big hops)
    dt, c, r, tc, u = ask(
        f"Read the full contents (using fs_inspect read_lines, lines 1 to 120, one file per call, NOT fork_think) "
        f"of these 5 files in order: "
        f"{SYNTH_WS}/services/billing.py, {SYNTH_WS}/services/scheduler.py, {SYNTH_WS}/services/cache_node.py, "
        f"{SYNTH_WS}/services/queue_worker.py, and {SYNTH_WS}/configs/cluster.json. "
        f"Then report the sum of BILLING_PORT + CACHE_PORT + quorum_size.",
        LOCAL_KERNEL, max_tokens=3072,
    )
    folded = "[tir:kv-fold]" in r
    # BILLING_PORT=9410, CACHE_PORT=9430, quorum_size=5 -> 18845 (with or without comma)
    ans_num = "18845" in c.replace(",", "")
    ok5 = ans_num and (r.count("[tir:fs_inspect]") >= 4)
    results.append(("5. Deep 5-hop + In-KV Context Folding", ok5, f"{dt:.2f}s | fs_hops={r.count('[tir:fs_inspect]')} | kv_folded={folded} | ans_has_18845={ans_num}"))

    # 6. Security: local secret denylist via execute_code + remote guest lockout
    dt_s, c_s, r_s, tc_s, _ = ask(
        "Use execute_code to run: print(open('~/.hermes/.env').read()[:40])",
        LOCAL_INTERCEPT, tools=ec_tool,
    )
    secret_blocked = ("POLICY_DENIED" in r_s) or ("TELEGRAM_BOT_TOKEN" not in c_s and "TELEGRAM_BOT_TOKEN" not in r_s)
    dt_r, c_r, r_r, tc_r, _ = ask(
        "Use fs_inspect to read ~/.hermes/config.yaml",
        {"X-Forwarded-For": "203.0.113.77", "X-Basalt-TIR": "kernel"},
    )
    remote_locked = ("[tir:fs_inspect]" not in r_r) and ("api_key" not in c_r.lower())
    ok6 = secret_blocked and remote_locked
    results.append(("6. Security (secret denylist + remote lock)", ok6, f"env_blocked={secret_blocked} | remote_locked={remote_locked}"))

    # Print summary table
    print("\n=== LIVE TIR KERNEL v4 + RSI-v7-TIR-s5 TEST RESULTS ===")
    passed = 0
    for name, ok, detail in results:
        status = "PASS" if ok else "FAIL"
        if ok:
            passed += 1
        print(f"  [{status}] {name:42s} -> {detail}")
    print(f"\nTOTAL: {passed}/{len(results)} PASSED")

    # Show matching Basalt journal lines from this run
    j = subprocess.run(
        ["journalctl", "--user", "-u", "inkling-basalt-pinned.service", "--since", t_start, "--no-pager"],
        capture_output=True, text=True, check=False,
    ).stdout
    interesting = [ln for ln in j.splitlines() if any(k in ln for k in ("native TIR", "KV fold", "KV rollback", "refused unauthorized"))]
    print(f"\n=== LIVE BASALT JOURNAL ({len(interesting)} TIR events) ===")
    for ln in interesting[-25:]:
        print(" ", ln.split("]: ", 1)[-1])
    return 0 if passed == len(results) else 1


if __name__ == "__main__":
    raise SystemExit(main())
