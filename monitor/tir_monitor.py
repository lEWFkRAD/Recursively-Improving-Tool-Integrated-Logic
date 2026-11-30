#!/usr/bin/env python3
"""2-Week Production Monitor for Basalt TIR Kernel v3 + Hermes Intercept.

Tracks real before/after impact with zero GPU overhead by combining:
  1. Live Basalt systemd journal telemetry (TIR calls, latencies, KV rollbacks, security refusals)
  2. Aggregate read-only Hermes `state.db` metrics (round-trips/prompt, read-tool leakage, compactions)
  3. Live `:8010` health & VRAM headroom check

Usage:
  python3 ~/onyx-engine/tir_monitor.py --days 14
  python3 ~/onyx-engine/tir_monitor.py --days 1 --telegram   # send concise daily scorecard to Telegram
"""
from __future__ import annotations

import argparse
import json
import re
import sqlite3
import statistics
import subprocess
import time
import urllib.request
from collections import Counter
from pathlib import Path

HERMES_DB = Path("/home/user/.hermes/state.db")
HERMES_ENV = Path("/home/user/.hermes/.env")
REPORT_DIR = Path("/home/user/onyx-engine/tir-monitor-reports")
# Baseline established Nov 15-29 before TIR Kernel v1/v3 activation
PRE_TIR_BASELINE = {
    "mean_tools_per_turn": 9.9,
    "p50_tools_per_turn": 4,
    "p90_tools_per_turn": 21,
    "pct_bursts_5plus": 49.3,
}

TIR_CALL_RE = re.compile(r"native TIR #\d+ \(([^)]+)\):.*?\(([0-9.]+)ms\)")
ROLLBACK_RE = re.compile(r"KV rollback #\d+: reclaimed (\d+) tok after (\S+) error")
FOLD_RE = re.compile(r"KV fold #\d+: compressed (\d+) older TIR hops \(\d+ -> \d+ tok, saved (\d+) tok\)")
REFUSED_RE = re.compile(r"refused unauthorized Tier 1 TIR call '([^']+)'")
DONE_RE = re.compile(r"s\d+ done\s+pp=(\d+)/(\d+)c.*?tg=(\d+)\s+([0-9.]+)t/s.*?end=(\w+)")


def collect_basalt_journal(days: int) -> dict:
    since = f"{days} days ago"
    proc = subprocess.run(
        ["journalctl", "--user", "-u", "inkling-basalt-pinned.service", "--since", since, "--no-pager"],
        capture_output=True, text=True, check=False,
    )
    by_tool = Counter()
    latencies: list[float] = []
    rollbacks = 0
    reclaimed_tok = 0
    folds = 0
    fold_saved_tok = 0
    refusals = Counter()
    done_total = 0
    done_errors = 0
    tok_rates: list[float] = []

    for ln in (proc.stdout or "").splitlines():
        m = TIR_CALL_RE.search(ln)
        if m:
            by_tool[m.group(1)] += 1
            try:
                latencies.append(float(m.group(2)))
            except ValueError:
                pass
            continue
        m = ROLLBACK_RE.search(ln)
        if m:
            rollbacks += 1
            reclaimed_tok += int(m.group(1))
            continue
        m = FOLD_RE.search(ln)
        if m:
            folds += 1
            fold_saved_tok += int(m.group(2))
            continue
        m = REFUSED_RE.search(ln)
        if m:
            refusals[m.group(1)] += 1
            continue
        m = DONE_RE.search(ln)
        if m:
            done_total += 1
            if m.group(5) == "error":
                done_errors += 1
            try:
                rate = float(m.group(4))
                if rate < 5000:
                    tok_rates.append(rate)
            except ValueError:
                pass

    latencies.sort()
    return {
        "window_days": days,
        "tir_calls_total": sum(by_tool.values()),
        "tir_by_tool": dict(by_tool.most_common(12)),
        "tir_median_ms": round(statistics.median(latencies), 2) if latencies else 0.0,
        "tir_p95_ms": round(latencies[int(len(latencies) * 0.95)], 2) if latencies else 0.0,
        "kv_rollbacks": rollbacks,
        "kv_tokens_reclaimed": reclaimed_tok,
        "kv_folds": folds,
        "kv_fold_tokens_saved": fold_saved_tok,
        "unauthorized_tier1_refusals": dict(refusals),
        "requests_done": done_total,
        "requests_error": done_errors,
        "median_decode_tok_s": round(statistics.median(tok_rates), 1) if tok_rates else 0.0,
    }


def collect_hermes_metrics(days: int) -> dict:
    if not HERMES_DB.is_file():
        return {"available": False}
    con = sqlite3.connect(f"file:{HERMES_DB}?mode=ro", uri=True, timeout=2.0)
    try:
        cur = con.cursor()
        cutoff = time.time() - days * 86400
        cur.execute(
            "SELECT session_id, role, tool_name FROM messages WHERE timestamp >= ? ORDER BY session_id, id",
            (cutoff,),
        )
        bursts: list[int] = []
        tool_counts = Counter()
        cur_sid = None
        cur_burst = 0
        for sid, role, tname in cur:
            if sid != cur_sid:
                if cur_burst > 0:
                    bursts.append(cur_burst)
                cur_sid = sid
                cur_burst = 0
            if role == "user":
                if cur_burst > 0:
                    bursts.append(cur_burst)
                    cur_burst = 0
            elif role == "tool":
                cur_burst += 1
                if tname:
                    tool_counts[tname] += 1
        if cur_burst > 0:
            bursts.append(cur_burst)

        cur.execute(
            "SELECT COUNT(*), SUM(CASE WHEN compacted=1 THEN 1 ELSE 0 END) FROM messages WHERE timestamp >= ?",
            (cutoff,),
        )
        total_msgs, compacted_msgs = cur.fetchone() or (0, 0)
    finally:
        con.close()

    bursts.sort()
    n = len(bursts)
    return {
        "available": True,
        "prompted_tool_turns": n,
        "total_client_tool_calls": sum(bursts),
        "mean_tools_per_turn": round(sum(bursts) / n, 2) if n else 0.0,
        "p50_tools_per_turn": bursts[n // 2] if n else 0,
        "p90_tools_per_turn": bursts[int(n * 0.9)] if n else 0,
        "pct_bursts_5plus": round(100.0 * sum(1 for b in bursts if b >= 5) / n, 1) if n else 0.0,
        "top_client_tools": dict(tool_counts.most_common(8)),
        "compacted_msgs": int(compacted_msgs or 0),
        "total_msgs": int(total_msgs or 0),
    }


def check_live_health() -> dict:
    svcs = {}
    for s in ("inkling-basalt-pinned.service", "basalt-door-8010.service", "hermes-gateway.service"):
        r = subprocess.run(["systemctl", "--user", "is-active", s], capture_output=True, text=True, check=False)
        svcs[s] = (r.stdout or "").strip() or "unknown"
    status = {}
    try:
        st = json.loads(urllib.request.urlopen("http://127.0.0.1:8010/v1/status", timeout=3).read())
        gpu = (st.get("machine") or {}).get("gpu") or {}
        status = {
            "loaded": bool(st.get("loaded")),
            "model": st.get("model"),
            "ctx": st.get("cache_max_tokens"),
            "vram_used_mib": gpu.get("used_mib"),
            "vram_total_mib": gpu.get("total_mib"),
            "temp_c": gpu.get("temp_c"),
        }
    except Exception as e:
        status = {"loaded": False, "error": str(e)}
    return {"services": svcs, "basalt": status}


def format_summary(days: int, health: dict, basalt: dict, hermes: dict) -> str:
    b = health["basalt"]
    lines = [
        f"Basalt TIR Monitor ({days}d window) · {time.strftime('%Y-%m-%d %H:%M')}",
        f"Health: model={b.get('model')} loaded={b.get('loaded')} VRAM={b.get('vram_used_mib')}/{b.get('vram_total_mib')} MiB ({b.get('temp_c')}C)",
        f"TIR Kernel: {basalt['tir_calls_total']} in-loop calls (med {basalt['tir_median_ms']}ms, p95 {basalt['tir_p95_ms']}ms) | "
        f"KV rollbacks={basalt['kv_rollbacks']} ({basalt['kv_tokens_reclaimed']} tok) | "
        f"KV folds={basalt.get('kv_folds', 0)} ({basalt.get('kv_fold_tokens_saved', 0)} tok saved) | "
        f"unauth refusals={sum(basalt['unauthorized_tier1_refusals'].values())}",
        f"Top TIR tools: {basalt['tir_by_tool']}",
        f"Requests: {basalt['requests_done']} done, {basalt['requests_error']} errors, med decode {basalt['median_decode_tok_s']} tok/s",
    ]
    if hermes.get("available"):
        lines.append(
            f"Hermes bursts (vs pre-TIR 9.9 avg / p90 21 / 49.3% >=5): "
            f"mean={hermes['mean_tools_per_turn']} p50={hermes['p50_tools_per_turn']} "
            f"p90={hermes['p90_tools_per_turn']} >=5={hermes['pct_bursts_5plus']}% "
            f"(compacted={hermes['compacted_msgs']})"
        )
    return "\n".join(lines)


def send_telegram(text: str) -> None:
    env = {}
    for ln in HERMES_ENV.read_text(errors="replace").splitlines():
        if "=" in ln and not ln.strip().startswith("#"):
            k, v = ln.split("=", 1)
            env[k.strip()] = v.strip().strip('"').strip("'")
    token = env["TELEGRAM_BOT_TOKEN"]
    chat_id = env["TELEGRAM_ALLOWED_USERS"].split(",")[0].strip()
    subprocess.run(
        [
            "curl", "-sS", "--max-time", "15", "-X", "POST",
            f"https://api.telegram.org/bot{token}/sendMessage",
            "-d", f"chat_id={chat_id}",
            "--data-urlencode", f"text={text}",
        ],
        check=True,
        capture_output=True,
    )


def main() -> int:
    ap = argparse.ArgumentParser(description="Monitor Basalt TIR Kernel + Hermes telemetry over 14 days")
    ap.add_argument("--days", type=int, default=1)
    ap.add_argument("--save", action="store_true", help="Append daily JSON snapshot under ~/onyx-engine/tir-monitor-reports")
    ap.add_argument("--telegram", action="store_true", help="Send concise summary to Telegram")
    args = ap.parse_args()

    health = check_live_health()
    basalt = collect_basalt_journal(args.days)
    hermes = collect_hermes_metrics(args.days)
    txt = format_summary(args.days, health, basalt, hermes)
    print(txt)

    if args.save:
        REPORT_DIR.mkdir(parents=True, exist_ok=True)
        snap = {
            "timestamp": time.strftime("%Y-%m-%dT%H:%M:%S"),
            "pre_tir_baseline": PRE_TIR_BASELINE,
            "health": health,
            "basalt": basalt,
            "hermes": hermes,
        }
        out = REPORT_DIR / f"tir-snap-{time.strftime('%Y-%m-%d')}.json"
        out.write_text(json.dumps(snap, indent=2), encoding="utf-8")
        print(f"Saved snapshot -> {out}")

    if args.telegram:
        send_telegram(txt)
        print("Sent Telegram update.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
