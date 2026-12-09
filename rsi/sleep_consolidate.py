#!/usr/bin/env python3
"""Pillar 1 — Nightly Sleep Consolidation Daemon for Modesty + Basalt + Melange.

Runs as a low-priority systemd user timer (`03:15` local, `Nice=15`, `IOSchedulingClass=idle`):
  1. Acquires exclusive `fcntl.flock` lock on `~/.modesty/sleep.lock`.
  2. Verifies Idle Guard:
       - GPU utilization (`nvidia-smi <= 10%`)
       - Basalt `/v1/status` (`active == 0`)
       - Last interactive Modesty turn in `~/.modesty/sessions.db` (`>= 20 min` ago)
     Supports `--force-idle` and `--dry-run`.
  3. Exports zero-PII trajectories via `modesty rsi export` (strictly filtering out any
     `no_rsi_export = true` scope from `~/.modesty/scopes.toml`, always blocking
     `accounting` and `personal`) AND merges counterfactual GSPO pairs from unencrypted
     Melange timelines (`~/.modesty/melange/*.db` via `export_counterfactual_gspo` when
     available, skipping encrypted timelines).
  4. Threshold decision (`>= 10` new frontier/counterfactual rows):
       - >= threshold -> Full Soup45 RSI-v8 via `run_rsi_v8_tir_kernel.py --execute`
       - <  threshold -> Lightweight consolidation (Co-Evolution triage + `.bng` refresh)
  5. Stages winning `.basalt` pack metadata into `~/.modesty/staged_pack.json` for
     1-click Morning Desk promotion. NEVER auto-swaps live Basalt unless `--auto-promote`
     is explicitly passed.
  6. Refreshes `.bng` corpus n-gram table when `build_corpus_ngram.py` & `bench_ngram_ab.py`
     exist, atomically swapping only on 0-mismatch bit-exact acceptance gain.
  7. Appends a capped structured Markdown summary to `~/.modesty/dream-journal.md` and
     optionally posts a summary card to Modesty's webhook endpoint.
"""
from __future__ import annotations

import argparse
import fcntl
import hashlib
import inspect
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import tomllib
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

HOME = Path.home()
MODESTY_DIR = HOME / ".modesty"
LOCK_FILE = MODESTY_DIR / "sleep.lock"
STATE_FILE = MODESTY_DIR / "sleep_state.json"
SCOPES_TOML = MODESTY_DIR / "scopes.toml"
SESSIONS_DB = MODESTY_DIR / "sessions.db"
RSI_DB = MODESTY_DIR / "rsi.db"
DREAM_JOURNAL = MODESTY_DIR / "dream-journal.md"
STAGED_PACK_JSON = MODESTY_DIR / "staged_pack.json"
DRAFTER_QUEUE_JSON = MODESTY_DIR / "drafter_queue.json"
MELANGE_DIR = MODESTY_DIR / "melange"

REPO_ROOT = Path(__file__).resolve().parent.parent
RSI_VENV_PY = REPO_ROOT / ".venv" / "bin" / "python"
RSI_V9_SCRIPT = REPO_ROOT / "rsi" / "run_rsi_v9_qwen4.py"
RSI_V8_SCRIPT = REPO_ROOT / "rsi" / "run_rsi_v8_tir_kernel.py"
COEVOLUTION_SCRIPT = HOME / "modesty" / "scripts" / "coevolution_router.py"
FAST_LOOP_SCRIPT = HOME / "modesty" / "scripts" / "rsi_fast_loop.py"
MELANGE_SRC_DIR = HOME / "melange" / "src"

BASALT_ROOT = HOME / "model-tests" / "basalt-inkling-20261121"
NGRAM_TOOLS_DIR = BASALT_ROOT / "ngram-tools"
BUILD_NGRAM_SCRIPT = NGRAM_TOOLS_DIR / "build_corpus_ngram.py"
BENCH_NGRAM_SCRIPT = NGRAM_TOOLS_DIR / "bench_ngram_ab.py"
NGRAM_BUILDER_BIN = BASALT_ROOT / "basalt-turbo5-prefill" / "build" / "basalt-ngram-build"
LIVE_NGRAM_BNG = NGRAM_TOOLS_DIR / "inkling_code_tax_corpus.bng"
TOKENIZER_DIR = HOME / "models" / "Inkling-2-Mini-Uncensored-hf"
BASALT_VENV_PY = BASALT_ROOT / "venv" / "bin" / "python3"
DEFAULT_TOKEN_FILE = BASALT_ROOT / ".tir_kernel_token"


def select_ml_python() -> str:
    """Prefer the RSI repo .venv python (has torch+transformers+tokenizers), falling back to Basalt venv then sys.executable."""
    for cand in (RSI_VENV_PY, BASALT_VENV_PY):
        if cand.exists() and os.access(cand, os.X_OK):
            return str(cand)
    return sys.executable

DEFAULT_BASALT_URL = "http://127.0.0.1:8012"
DEFAULT_MODESTY_URL = "http://127.0.0.1:8790"

HARD_NO_EXPORT_SCOPES = frozenset({"accounting", "personal"})
HARD_PII_PATH_MARKERS = (
    "client-ledger",
    ".beancount",
    "vault.enc",
    "master.key",
    "/.ssh/",
    "client_tax",
    "tax_return",
)

MAX_JOURNAL_SECTIONS = 50
MAX_JOURNAL_BYTES = 64 * 1024


def utc_now() -> datetime:
    return datetime.now(timezone.utc)


def utc_now_iso() -> str:
    return utc_now().strftime("%Y-%m-%dT%H:%M:%SZ")


def parse_iso_timestamp(ts_str: str) -> datetime | None:
    """Parse RFC3339 / ISO-8601 timestamps including 9-digit nanosecond precision."""
    if not ts_str or not isinstance(ts_str, str):
        return None
    s = ts_str.strip()
    if s.endswith("Z"):
        s = s[:-1] + "+00:00"
    # Truncate >6 fractional second digits so Python datetime.fromisoformat always succeeds
    s = re.sub(r"(\.\d{6})\d+", r"\1", s)
    try:
        dt = datetime.fromisoformat(s)
        if dt.tzinfo is None:
            dt = dt.replace(tzinfo=timezone.utc)
        return dt.astimezone(timezone.utc)
    except ValueError:
        return None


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


def _expand_blocked_path_variants(raw_root: str) -> list[str]:
    s = raw_root.strip()
    if not s:
        return []
    variants = {s.lower()}
    expanded = os.path.expanduser(s)
    variants.add(expanded.lower())
    home_str = str(HOME).rstrip("/")
    if expanded == home_str or expanded.startswith(home_str + "/"):
        variants.add(("~" + expanded[len(home_str):]).lower())
    return sorted(variants)


def load_scope_policy(scopes_path: Path = SCOPES_TOML) -> dict[str, Any]:
    blocked_scopes = set(HARD_NO_EXPORT_SCOPES)
    encrypted_scopes = set(HARD_NO_EXPORT_SCOPES)
    blocked_paths: list[str] = list(HARD_PII_PATH_MARKERS)

    if scopes_path.exists():
        try:
            with scopes_path.open("rb") as f:
                data = tomllib.load(f)
            scopes = data.get("scopes", {})
            if isinstance(scopes, dict):
                for name, cfg in scopes.items():
                    if not isinstance(cfg, dict):
                        continue
                    sname = str(name).strip().lower()
                    if cfg.get("no_rsi_export") is True:
                        blocked_scopes.add(sname)
                        for root in cfg.get("allowed_roots", []) or []:
                            if isinstance(root, str) and root.strip():
                                blocked_paths.extend(_expand_blocked_path_variants(root))
                    if cfg.get("encrypt_melange_timeline") is True:
                        encrypted_scopes.add(sname)
        except Exception:
            pass

    return {
        "blocked_scopes": frozenset(blocked_scopes),
        "encrypted_scopes": frozenset(encrypted_scopes),
        "blocked_paths": tuple(sorted(set(p.lower() for p in blocked_paths if p))),
    }


def _iter_obj_strings(obj: Any):
    if isinstance(obj, str):
        if obj:
            yield obj
    elif isinstance(obj, dict):
        for v in obj.values():
            yield from _iter_obj_strings(v)
    elif isinstance(obj, (list, tuple)):
        for item in obj:
            yield from _iter_obj_strings(item)


def row_violates_pii(row: dict[str, Any], policy: dict[str, Any]) -> bool:
    if not isinstance(row, dict):
        return False
    trace = row.get("trace") if isinstance(row.get("trace"), dict) else row
    meta = row.get("metadata") if isinstance(row.get("metadata"), dict) else {}
    if row.get("no_rsi_export") is True or trace.get("no_rsi_export") is True or meta.get("no_rsi_export") is True:
        return True
    for candidate in (row.get("scope"), trace.get("scope"), meta.get("scope")):
        if isinstance(candidate, str) and candidate.strip().lower() in policy["blocked_scopes"]:
            return True

    def _scan_strings():
        for key in (
            "prompt_preview",
            "response_preview",
            "prompt",
            "response",
            "chosen",
            "rejected",
            "chosen_response",
            "rejected_response",
            "chosen_diff",
            "rejected_diff",
            "counterexample",
        ):
            for src in (trace, row):
                val = src.get(key)
                if isinstance(val, str) and val:
                    yield val
        for ev_key in ("messages", "chosen_events", "rejected_events", "tir_hops"):
            for src in (row, trace):
                items = src.get(ev_key)
                if isinstance(items, list):
                    for item in items:
                        if isinstance(item, dict):
                            if item.get("no_rsi_export") is True:
                                yield "__no_rsi_export_sentinel__"
                            sc = item.get("scope")
                            if isinstance(sc, str) and sc.strip().lower() in policy["blocked_scopes"]:
                                yield "__blocked_scope_sentinel__"
                        yield from _iter_obj_strings(item)

    for txt in _scan_strings():
        if txt in ("__no_rsi_export_sentinel__", "__blocked_scope_sentinel__"):
            return True
        low = txt.lower()
        for marker in policy["blocked_paths"]:
            if marker in low:
                return True
    return False


# ---------------------------------------------------------------------------
# Idle Guard
# ---------------------------------------------------------------------------


def check_gpu_idle(max_gpu_util: int = 10) -> dict[str, Any]:
    smi = shutil.which("nvidia-smi")
    if not smi:
        return {"ok": False, "available": False, "max_util_pct": None, "reason": "nvidia-smi not found"}
    try:
        res = subprocess.run(
            [smi, "--query-gpu=utilization.gpu", "--format=csv,noheader,nounits"],
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        if res.returncode != 0:
            return {
                "ok": False,
                "available": True,
                "max_util_pct": None,
                "reason": f"nvidia-smi rc={res.returncode}: {res.stderr.strip()[:120]}",
            }
        vals = [int(x.strip()) for x in res.stdout.splitlines() if x.strip().isdigit()]
        if not vals:
            return {"ok": False, "available": True, "max_util_pct": None, "reason": "no GPU util readings"}
        mx = max(vals)
        return {
            "ok": mx <= max_gpu_util,
            "available": True,
            "max_util_pct": mx,
            "per_gpu_pct": vals,
            "threshold_pct": max_gpu_util,
            "reason": "idle" if mx <= max_gpu_util else f"GPU busy ({mx}% > {max_gpu_util}%)",
        }
    except Exception as exc:
        return {"ok": False, "available": True, "max_util_pct": None, "reason": f"nvidia-smi error: {exc}"}


def query_basalt_active(basalt_url: str, token_file: Path = DEFAULT_TOKEN_FILE) -> dict[str, Any]:
    url = basalt_url.rstrip("/") + "/v1/status"
    headers = {"Accept": "application/json"}
    if token_file.exists():
        try:
            tok = token_file.read_text(encoding="utf-8").strip()
            if tok:
                headers["X-Basalt-Kernel-Token"] = tok
        except OSError:
            pass
    req = urllib.request.Request(url, headers=headers, method="GET")
    try:
        with urllib.request.urlopen(req, timeout=4.0) as resp:
            payload = json.loads(resp.read().decode("utf-8", errors="replace"))
        active = 0
        if isinstance(payload, dict):
            if isinstance(payload.get("active"), int):
                active = max(active, int(payload["active"]))
            act = payload.get("activity")
            if isinstance(act, dict) and isinstance(act.get("in_flight"), int):
                active = max(active, int(act["in_flight"]))
            slots = payload.get("slots")
            if isinstance(slots, dict) and isinstance(slots.get("active"), int):
                active = max(active, int(slots["active"]))
            live = payload.get("live")
            if isinstance(live, dict):
                lslots = live.get("slots")
                if isinstance(lslots, dict) and isinstance(lslots.get("active"), int):
                    active = max(active, int(lslots["active"]))
                if isinstance(live.get("queued"), int):
                    active = max(active, int(live["queued"]))
            if payload.get("busy") is True:
                active = max(active, 1)
            barbatos_blk = payload.get("barbatos") if isinstance(payload.get("barbatos"), dict) else {}
            dual_motor = barbatos_blk.get("dual_motor") if isinstance(barbatos_blk.get("dual_motor"), dict) else {}
            q4_legacy = payload.get("qwen4") if isinstance(payload.get("qwen4"), dict) else {}
            dflash2_mean_accept_len = None
            for q4_src in (dual_motor, q4_legacy, barbatos_blk):
                if not q4_src:
                    continue
                for k in ("qwen4_active_turns", "qwen4_interactive_turns"):
                    v = q4_src.get(k)
                    if isinstance(v, int):
                        active = max(active, int(v))
                if dflash2_mean_accept_len is None and q4_src.get("qwen4_dflash2_mean_accept_len") is not None:
                    dflash2_mean_accept_len = q4_src.get("qwen4_dflash2_mean_accept_len")
        else:
            dflash2_mean_accept_len = None
        return {
            "ok": active == 0,
            "reachable": True,
            "active": active,
            "dflash2_mean_accept_len": dflash2_mean_accept_len,
            "reason": "idle" if active == 0 else f"Barbatos has {active} active/in-flight request(s)",
        }
    except urllib.error.URLError as exc:
        return {
            "ok": True,
            "reachable": False,
            "active": 0,
            "reason": f"Basalt unreachable ({exc.reason}); treating active=0",
        }
    except Exception as exc:
        return {
            "ok": False,
            "reachable": False,
            "active": None,
            "reason": f"Basalt status probe error: {exc}",
        }


def check_modesty_interactive_idle(sessions_db: Path, min_idle_minutes: float = 20.0) -> dict[str, Any]:
    if not sessions_db.exists():
        return {"ok": True, "last_turn_ts": None, "idle_minutes": None, "reason": "sessions.db not present"}
    try:
        conn = sqlite3.connect(f"file:{sessions_db}?mode=ro", uri=True, timeout=5.0)
    except sqlite3.Error as exc:
        return {"ok": False, "last_turn_ts": None, "idle_minutes": None, "reason": f"sessions.db open error: {exc}"}
    try:
        row = conn.execute(
            "SELECT created_at FROM messages WHERE role = 'user' ORDER BY id DESC LIMIT 1"
        ).fetchone()
        if row is None or not row[0]:
            row = conn.execute(
                "SELECT updated_at FROM sessions ORDER BY updated_at DESC LIMIT 1"
            ).fetchone()
        if row is None or not row[0]:
            return {"ok": True, "last_turn_ts": None, "idle_minutes": None, "reason": "no interactive turns recorded"}
        ts_str = str(row[0])
        dt = parse_iso_timestamp(ts_str)
        if dt is None:
            return {"ok": False, "last_turn_ts": ts_str, "idle_minutes": None, "reason": f"unparseable timestamp: {ts_str}"}
        age_min = max(0.0, (utc_now() - dt).total_seconds() / 60.0)
        return {
            "ok": age_min >= min_idle_minutes,
            "last_turn_ts": ts_str,
            "idle_minutes": round(age_min, 2),
            "threshold_minutes": min_idle_minutes,
            "reason": (
                f"idle {age_min:.1f}m >= {min_idle_minutes:.0f}m"
                if age_min >= min_idle_minutes
                else f"recent interactive turn {age_min:.1f}m ago (< {min_idle_minutes:.0f}m)"
            ),
        }
    except sqlite3.Error as exc:
        return {"ok": False, "last_turn_ts": None, "idle_minutes": None, "reason": f"sessions.db query error: {exc}"}
    finally:
        conn.close()


def evaluate_idle_guard(
    *,
    basalt_url: str,
    sessions_db: Path,
    max_gpu_util: int,
    min_idle_minutes: float,
    force_idle: bool,
) -> dict[str, Any]:
    gpu = check_gpu_idle(max_gpu_util)
    basalt = query_basalt_active(basalt_url)
    modesty = check_modesty_interactive_idle(sessions_db, min_idle_minutes)
    all_ok = bool(gpu["ok"] and basalt["ok"] and modesty["ok"])
    return {
        "gpu": gpu,
        "basalt": basalt,
        "modesty_sessions": modesty,
        "all_idle": all_ok,
        "force_idle": force_idle,
        "would_proceed": bool(all_ok or force_idle),
    }


# ---------------------------------------------------------------------------
# Trajectory Export + Melange Counterfactual GSPO Merge
# ---------------------------------------------------------------------------


def find_modesty_bin() -> str | None:
    candidate = HOME / ".local" / "bin" / "modesty"
    if candidate.exists() and os.access(candidate, os.X_OK):
        return str(candidate)
    return shutil.which("modesty")


def load_sleep_state(state_path: Path = STATE_FILE) -> dict[str, Any]:
    if state_path.exists():
        try:
            data = json.loads(state_path.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                return data
        except Exception:
            pass
    return {"seen_ids": [], "last_run_at": None, "last_bng_refresh_at": None}


def export_modesty_trajectories(
    *,
    policy: dict[str, Any],
    seen_ids: set[str],
    out_jsonl: Path,
    dry_run: bool,
    limit: int = 1000,
) -> dict[str, Any]:
    """Export Modesty RSI trajectories and filter out any no_rsi_export scope / PII."""
    modesty_bin = find_modesty_bin()
    raw_export_path = out_jsonl.with_suffix(".raw.jsonl")
    source_used = None
    exported_rows: list[dict[str, Any]] = []
    skipped_pii = 0
    total_scanned = 0
    new_frontier_ids: list[str] = []

    if dry_run:
        # In dry-run, avoid mutating disk or invoking external export side-effects;
        # inspect existing rsi.db read-only to estimate exportable & frontier rows.
        source_used = "rsi.db (read-only dry-run estimate)"
        if RSI_DB.exists():
            try:
                conn = sqlite3.connect(f"file:{RSI_DB}?mode=ro", uri=True, timeout=5.0)
                conn.row_factory = sqlite3.Row
                cols = {r[1] for r in conn.execute("PRAGMA table_info(turns)").fetchall()}
                scope_sel = ", scope" if "scope" in cols else ""
                sql = (
                    f"SELECT id, ts, prompt_preview, response_preview, tir_hops, feedback, anomaly_tags{scope_sel} "
                    "FROM turns ORDER BY ts DESC LIMIT ?"
                )
                for r in conn.execute(sql, (limit,)):
                    total_scanned += 1
                    row = {
                        "id": r["id"],
                        "ts": r["ts"],
                        "prompt_preview": r["prompt_preview"] or "",
                        "response_preview": r["response_preview"] or "",
                        "tir_hops": json.loads(r["tir_hops"] or "[]"),
                        "user_feedback": r["feedback"],
                        "anomaly_tags": json.loads(r["anomaly_tags"] or "[]"),
                        "scope": r["scope"] if "scope" in cols else None,
                    }
                    if row_violates_pii(row, policy):
                        skipped_pii += 1
                        continue
                    exported_rows.append(row)
                    is_frontier = bool(
                        row["anomaly_tags"]
                        or str(row.get("user_feedback") or "").lower() in ("bad", "down", "negative")
                    )
                    if is_frontier and r["id"] not in seen_ids:
                        new_frontier_ids.append(str(r["id"]))
                conn.close()
            except Exception as exc:
                return {
                    "ok": False,
                    "source": source_used,
                    "error": str(exc),
                    "total_scanned": 0,
                    "sanitized_rows": 0,
                    "skipped_pii": 0,
                    "new_frontier_ids": [],
                    "rows": [],
                }
        return {
            "ok": True,
            "source": source_used,
            "modesty_bin": modesty_bin,
            "total_scanned": total_scanned,
            "sanitized_rows": len(exported_rows),
            "skipped_pii": skipped_pii,
            "new_frontier_ids": new_frontier_ids,
            "rows": exported_rows,
        }

    # Live run: invoke `modesty rsi export --full` into staging temp file (fallback to compact export if older bin)
    if modesty_bin:
        source_used = f"{modesty_bin} rsi export --full"
        try:
            res = subprocess.run(
                [modesty_bin, "rsi", "export", "--full", str(raw_export_path), "--limit", str(limit)],
                capture_output=True,
                text=True,
                timeout=120,
                check=False,
            )
            if res.returncode != 0 or not raw_export_path.exists():
                source_used = f"{modesty_bin} rsi export"
                res = subprocess.run(
                    [modesty_bin, "rsi", "export", str(raw_export_path), "--limit", str(limit)],
                    capture_output=True,
                    text=True,
                    timeout=120,
                    check=False,
                )
            if res.returncode != 0 or not raw_export_path.exists():
                source_used = f"fallback (modesty rsi export rc={res.returncode})"
        except subprocess.TimeoutExpired:
            source_used = "fallback (modesty rsi export timed out after 120s)"
            raw_export_path.unlink(missing_ok=True)
    else:
        source_used = "modesty binary not found"

    if raw_export_path.exists():
        try:
            with raw_export_path.open("r", encoding="utf-8", errors="replace") as f:
                for line in f:
                    line = line.strip()
                    if not line:
                        continue
                    try:
                        obj = json.loads(line)
                    except json.JSONDecodeError:
                        continue
                    if not isinstance(obj, dict):
                        continue
                    total_scanned += 1
                    if row_violates_pii(obj, policy):
                        skipped_pii += 1
                        continue
                    exported_rows.append(obj)
                    tr = obj.get("trace") if isinstance(obj.get("trace"), dict) else obj
                    tid = str(tr.get("id") or hashlib.sha256(line[:256].encode()).hexdigest()[:16])
                    tags = tr.get("anomaly_tags") or []
                    fb = str(tr.get("user_feedback") or tr.get("feedback") or "").lower()
                    if (tags or fb in ("bad", "down", "negative")) and tid not in seen_ids:
                        new_frontier_ids.append(tid)
        finally:
            raw_export_path.unlink(missing_ok=True)

    return {
        "ok": True,
        "source": source_used,
        "modesty_bin": modesty_bin,
        "total_scanned": total_scanned,
        "sanitized_rows": len(exported_rows),
        "skipped_pii": skipped_pii,
        "new_frontier_ids": new_frontier_ids,
        "rows": exported_rows,
    }


def _try_import_melange_exporter() -> tuple[Any | None, Any | None]:
    if MELANGE_SRC_DIR.exists() and str(MELANGE_SRC_DIR) not in sys.path:
        sys.path.insert(0, str(MELANGE_SRC_DIR))
    exporter_fn = None
    store_cls = None
    try:
        from living_replay.basalt_parallel_runner import export_counterfactual_gspo
        from living_replay.store import TimelineStore
        if callable(export_counterfactual_gspo):
            exporter_fn = export_counterfactual_gspo
            store_cls = TimelineStore
    except Exception:
        pass
    return exporter_fn, store_cls


def _melange_rows_block_export(rows: list[Any], policy: dict[str, Any]) -> bool:
    """Fail-closed inspection of Melange SQLite event rows for no_rsi_export, blocked scope, or PII paths."""
    blocked_all = policy["blocked_scopes"] | policy["encrypted_scopes"]
    for r in rows:
        raw_payload = str(r["payload"] or "")
        low = raw_payload.lower()
        for marker in policy["blocked_paths"]:
            if marker in low:
                return True
        if raw_payload:
            try:
                parsed = json.loads(raw_payload)
            except Exception:
                return True
            if isinstance(parsed, dict):
                if parsed.get("no_rsi_export") is True:
                    return True
                sc = str(parsed.get("scope") or "").strip().lower()
                if sc and sc in blocked_all:
                    return True
                edit = parsed.get("edit")
                if isinstance(edit, dict):
                    if edit.get("no_rsi_export") is True:
                        return True
                    esc = str(edit.get("scope") or "").strip().lower()
                    if esc and esc in blocked_all:
                        return True
    return False


def collect_melange_counterfactual_gspo(
    *,
    melange_dir: Path,
    policy: dict[str, Any],
    seen_ids: set[str],
) -> dict[str, Any]:
    """Collect counterfactual GSPO pairs from unencrypted Melange stores, skipping encrypted timelines."""
    pairs: list[dict[str, Any]] = []
    new_ids: list[str] = []
    skipped_encrypted = 0
    skipped_pii = 0
    stores_scanned = 0

    if not melange_dir.exists():
        return {
            "stores_scanned": 0,
            "pairs": [],
            "new_ids": [],
            "skipped_encrypted": 0,
            "skipped_pii": 0,
            "used_melange_api": False,
        }

    exporter_fn, timeline_store_cls = _try_import_melange_exporter()
    used_api = False

    # Deduplicate Melange stores: directory stores (<name>.db/timeline.sqlite) and standalone *.db files
    candidate_entries: list[tuple[Path, Path | None]] = []
    seen_db_paths: set[Path] = set()
    for p in sorted(melange_dir.glob("*/timeline.sqlite")):
        if p.is_file():
            rp = p.resolve()
            if rp not in seen_db_paths:
                seen_db_paths.add(rp)
                candidate_entries.append((p, p.parent))
    for p in sorted(melange_dir.glob("*.db")):
        if p.is_file():
            rp = p.resolve()
            if rp not in seen_db_paths:
                seen_db_paths.add(rp)
                candidate_entries.append((p, None))

    for db_path, store_dir in candidate_entries:
        parent = store_dir if store_dir is not None else db_path.parent
        scope_hint = (store_dir.name if store_dir is not None else db_path.stem).lower()

        # Hard skip encrypted timelines or blocked scopes before reading payloads
        if (parent / "key.json").exists():
            skipped_encrypted += 1
            continue
        if any(s in scope_hint for s in policy["encrypted_scopes"] | policy["blocked_scopes"]):
            skipped_encrypted += 1
            continue

        # Verify SQLite does not contain encrypted payloads or blocked main-branch metadata (fail closed)
        try:
            conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=3.0)
            conn.row_factory = sqlite3.Row
        except sqlite3.Error:
            continue

        try:
            tables = {r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()}
            if "events" in tables:
                enc = conn.execute("SELECT 1 FROM events WHERE payload LIKE '%\"__enc__\"%' LIMIT 1").fetchone()
                if enc is not None:
                    skipped_encrypted += 1
                    continue
                main_meta = conn.execute(
                    "SELECT kind, payload FROM events WHERE branch = 'main' "
                    "AND kind IN ('session_meta', 'context_note', 'fork') ORDER BY id ASC"
                ).fetchall()
                if _melange_rows_block_export(main_meta, policy):
                    skipped_encrypted += 1
                    continue

            stores_scanned += 1
            extracted: list[dict[str, Any]] = []
            api_skipped_encrypted = False

            # Prefer Melange's native `export_counterfactual_gspo(store, out_jsonl, skip_encrypted=True)`
            if exporter_fn is not None and timeline_store_cls is not None and store_dir is not None:
                store = None
                tmp_out_path = None
                try:
                    store = timeline_store_cls(store_dir, key_provider=None)
                    with tempfile.NamedTemporaryFile(prefix="melange_gspo_", suffix=".jsonl", delete=False) as tf:
                        tmp_out_path = Path(tf.name)
                    summary = exporter_fn(store, tmp_out_path, skip_encrypted=True)
                    if isinstance(summary, dict) and summary.get("skipped_encrypted"):
                        api_skipped_encrypted = True
                        skipped_encrypted += 1
                    else:
                        used_api = True
                        if tmp_out_path.exists():
                            with tmp_out_path.open("r", encoding="utf-8", errors="replace") as fh:
                                for ln in fh:
                                    ln = ln.strip()
                                    if not ln:
                                        continue
                                    try:
                                        obj = json.loads(ln)
                                    except json.JSONDecodeError:
                                        continue
                                    if isinstance(obj, dict):
                                        extracted.append(obj)
                except Exception:
                    extracted = []
                finally:
                    if store is not None:
                        db_conn = getattr(store, "db", None)
                        if db_conn is not None:
                            try:
                                db_conn.close()
                            except Exception:
                                pass
                    if tmp_out_path is not None:
                        tmp_out_path.unlink(missing_ok=True)

            if api_skipped_encrypted:
                continue

            # Built-in read-only fallback parser for Melange fork branches (when native exporter is unavailable)
            if not extracted and not used_api and "events" in tables:
                try:
                    branches = [
                        r[0]
                        for r in conn.execute("SELECT DISTINCT branch FROM events WHERE branch != 'main'").fetchall()
                    ]
                    for br in branches:
                        br_rows = conn.execute(
                            "SELECT id, parent_event, kind, payload FROM events WHERE branch = ? ORDER BY id ASC",
                            (br,),
                        ).fetchall()
                        if not br_rows:
                            continue
                        parent_ev = br_rows[0]["parent_event"]
                        base_rows = []
                        if parent_ev is not None:
                            base_rows = conn.execute(
                                "SELECT id, kind, payload FROM events WHERE branch = 'main' AND id >= ? ORDER BY id ASC",
                                (parent_ev,),
                            ).fetchall()
                        if _melange_rows_block_export(br_rows, policy) or _melange_rows_block_export(base_rows, policy):
                            skipped_pii += 1
                            continue
                        pair_id = "melange_gspo_" + hashlib.sha256(f"{db_path.name}:{br}:{br_rows[0]['id']}".encode()).hexdigest()[:12]
                        extracted.append({
                            "id": pair_id,
                            "source": "melange_counterfactual",
                            "branch": br,
                            "checkpoint_event": parent_ev,
                            "chosen_events": [dict(r) for r in br_rows],
                            "rejected_events": [dict(r) for r in base_rows],
                        })
                except sqlite3.Error:
                    pass
        finally:
            conn.close()

        for item in extracted:
            if row_violates_pii(item, policy):
                skipped_pii += 1
                continue
            pid = str(item.get("id") or hashlib.sha256(json.dumps(item, sort_keys=True).encode()).hexdigest()[:16])
            item.setdefault("id", pid)
            item.setdefault("source", "melange_counterfactual")
            pairs.append(item)
            if pid not in seen_ids:
                new_ids.append(pid)

    return {
        "stores_scanned": stores_scanned,
        "pairs": pairs,
        "new_ids": new_ids,
        "skipped_encrypted": skipped_encrypted,
        "skipped_pii": skipped_pii,
        "used_melange_api": used_api,
    }


# ---------------------------------------------------------------------------
# .bng Corpus N-Gram Refresh
# ---------------------------------------------------------------------------


def refresh_ngram_table(
    *,
    merged_jsonl: Path | None,
    dry_run: bool,
    force_refresh: bool = False,
) -> dict[str, Any]:
    """Rebuild candidate .bng table from non-PII code/sanitized corpora and atomically swap only on measured gain."""
    prereqs = {
        "build_corpus_ngram": BUILD_NGRAM_SCRIPT.exists(),
        "bench_ngram_ab": BENCH_NGRAM_SCRIPT.exists(),
        "basalt_ngram_build": NGRAM_BUILDER_BIN.exists(),
        "tokenizer_dir": TOKENIZER_DIR.exists(),
    }
    if not all(prereqs.values()):
        return {
            "status": "skipped_missing_tools",
            "swapped": False,
            "prereqs": prereqs,
        }

    # Check if drafter queue asks for refresh or if live .bng is > 24h old
    drafter_recommends = False
    drafter_reason = ""
    if DRAFTER_QUEUE_JSON.exists():
        try:
            dq = json.loads(DRAFTER_QUEUE_JSON.read_text(encoding="utf-8"))
            drafter_recommends = bool(dq.get("needs_bng_refresh"))
            drafter_reason = str(dq.get("reason") or "")
        except Exception:
            pass

    stale_hours = None
    if LIVE_NGRAM_BNG.exists():
        stale_hours = round((time.time() - LIVE_NGRAM_BNG.stat().st_mtime) / 3600.0, 2)

    # Safe non-PII inputs ONLY (explicitly excludes ~/client-ledger and personal dirs!)
    safe_inputs: list[Path] = []
    for candidate in (
        HOME / "modesty" / "crates",
        HOME / "modesty" / "scripts",
        REPO_ROOT / "scripts",
        HOME / "melange" / "src",
    ):
        if candidate.exists():
            safe_inputs.append(candidate)
    if merged_jsonl and merged_jsonl.exists() and merged_jsonl.stat().st_size > 0:
        safe_inputs.append(merged_jsonl)

    if dry_run:
        return {
            "status": "dry_run_ready",
            "swapped": False,
            "prereqs": prereqs,
            "drafter_recommends": drafter_recommends,
            "drafter_reason": drafter_reason,
            "live_bng": str(LIVE_NGRAM_BNG),
            "live_bng_exists": LIVE_NGRAM_BNG.exists(),
            "live_bng_age_hours": stale_hours,
            "safe_inputs": [str(p) for p in safe_inputs],
        }

    should_run = force_refresh or drafter_recommends or (not LIVE_NGRAM_BNG.exists()) or (stale_hours is not None and stale_hours >= 24.0)
    if not should_run:
        return {
            "status": "skipped_fresh",
            "swapped": False,
            "live_bng_age_hours": stale_hours,
            "drafter_recommends": drafter_recommends,
        }

    py_bin = select_ml_python()
    cand_bng = NGRAM_TOOLS_DIR / f".candidate_sleep_{int(time.time())}.bng"
    try:
        build_cmd = [
            py_bin,
            str(BUILD_NGRAM_SCRIPT),
            "--tokenizer", str(TOKENIZER_DIR),
            "--builder", str(NGRAM_BUILDER_BIN),
            "--out", str(cand_bng),
            "--inputs", *[str(p) for p in safe_inputs],
        ]
        b_res = subprocess.run(build_cmd, capture_output=True, text=True, timeout=600, check=False)
        if b_res.returncode != 0 or not cand_bng.exists():
            cand_bng.unlink(missing_ok=True)
            return {
                "status": "build_failed",
                "swapped": False,
                "returncode": b_res.returncode,
                "stderr_tail": b_res.stderr[-400:],
            }

        # Measure acceptance gain via bench_ngram_ab.run_suite (candidate vs live)
        bench_code = (
            "import json, sys\n"
            f"sys.path.insert(0, {str(NGRAM_TOOLS_DIR)!r})\n"
            "import bench_ngram_ab as b\n"
            "from transformers import AutoTokenizer\n"
            "tok = AutoTokenizer.from_pretrained(b.MODEL_HF)\n"
            "prompts = b.load_prompts(tok)\n"
            f"live_path = {str(LIVE_NGRAM_BNG)!r} if {LIVE_NGRAM_BNG.exists()!r} else None\n"
            "base_res, base_stats = b.run_suite(prompts, live_path)\n"
            f"cand_res, cand_stats = b.run_suite(prompts, {str(cand_bng)!r})\n"
            "mism = 0\n"
            "for name, _ in prompts:\n"
            "    x, y = base_res[name]['tokens'], cand_res[name]['tokens']\n"
            "    mism += sum(1 for a, c in zip(x, y) if a != c) + abs(len(x) - len(y))\n"
            "print(json.dumps({'mismatches': mism, 'base': base_stats, 'cand': cand_stats}))\n"
        )
        ab_res = subprocess.run([py_bin, "-c", bench_code], capture_output=True, text=True, timeout=600, check=False)
        if ab_res.returncode != 0:
            cand_bng.unlink(missing_ok=True)
            return {
                "status": "bench_failed",
                "swapped": False,
                "returncode": ab_res.returncode,
                "stderr_tail": ab_res.stderr[-400:],
            }
        # Parse last JSON line from stdout
        ab_json = None
        for line in reversed(ab_res.stdout.splitlines()):
            line = line.strip()
            if line.startswith("{") and line.endswith("}"):
                try:
                    ab_json = json.loads(line)
                    break
                except json.JSONDecodeError:
                    continue
        if not ab_json:
            cand_bng.unlink(missing_ok=True)
            return {"status": "bench_unparseable", "swapped": False}

        mismatches = int(ab_json.get("mismatches", 1))
        base_acc = float((ab_json.get("base") or {}).get("avg_acc_all", 0.0))
        cand_acc = float((ab_json.get("cand") or {}).get("avg_acc_all", 0.0))
        gain = round(cand_acc - base_acc, 4)

        if mismatches == 0 and cand_acc > base_acc:
            os.replace(cand_bng, LIVE_NGRAM_BNG)
            return {
                "status": "swapped_improved",
                "swapped": True,
                "mismatches": mismatches,
                "base_avg_acc": round(base_acc, 4),
                "cand_avg_acc": round(cand_acc, 4),
                "acc_gain": gain,
            }
        cand_bng.unlink(missing_ok=True)
        return {
            "status": "rejected_no_gain" if mismatches == 0 else "rejected_parity_mismatch",
            "swapped": False,
            "mismatches": mismatches,
            "base_avg_acc": round(base_acc, 4),
            "cand_avg_acc": round(cand_acc, 4),
            "acc_gain": gain,
        }
    except Exception as exc:
        cand_bng.unlink(missing_ok=True)
        return {"status": "error", "swapped": False, "error": str(exc)}


# ---------------------------------------------------------------------------
# RSI-v8 Training & Pack Staging
# ---------------------------------------------------------------------------


def run_coevolution_triage(dataset_path: Path | None, dry_run: bool) -> dict[str, Any]:
    if not COEVOLUTION_SCRIPT.exists():
        return {"ok": False, "reason": f"missing {COEVOLUTION_SCRIPT}"}
    cmd = [sys.executable, str(COEVOLUTION_SCRIPT), "--json"]
    if dataset_path and dataset_path.exists():
        cmd += ["--input", str(dataset_path)]
    if dry_run:
        cmd.append("--dry-run")
    try:
        res = subprocess.run(cmd, capture_output=True, text=True, timeout=180, check=False)
        if res.returncode != 0:
            return {"ok": False, "returncode": res.returncode, "stderr": res.stderr[-300:]}
        return {"ok": True, "summary": json.loads(res.stdout)}
    except Exception as exc:
        return {"ok": False, "error": str(exc)}


def _to_pct(val: Any) -> float | None:
    if val is None or isinstance(val, bool):
        return None
    try:
        f = float(val)
    except (TypeError, ValueError):
        return None
    if f <= 1.0:
        f *= 100.0
    return round(f, 2)


def _compute_tir_pass_pct(tir_summary: Any) -> float | None:
    if not isinstance(tir_summary, dict):
        return None
    total_correct = 0
    total_n = 0
    for split_key in ("gate", "blind"):
        sp = tir_summary.get(split_key)
        if isinstance(sp, dict) and isinstance(sp.get("correct"), (int, float)) and isinstance(sp.get("total"), (int, float)):
            total_correct += int(sp["correct"])
            total_n += int(sp["total"])
    if total_n > 0:
        return round(100.0 * total_correct / total_n, 2)
    gate = tir_summary.get("gate")
    if isinstance(gate, dict):
        return _to_pct(gate.get("accuracy"))
    return None


def run_fast_loop_pass(*, barbatos_url: str, dry_run: bool, live_eval: bool) -> dict[str, Any]:
    """Run Phase 2 Fast Loop (frontier eval synthesis + verified skill/harness bundle staging)."""
    if not FAST_LOOP_SCRIPT.exists():
        return {"ok": False, "skipped": True, "reason": f"missing {FAST_LOOP_SCRIPT}"}
    cmd = [sys.executable, str(FAST_LOOP_SCRIPT), "--base-url", barbatos_url, "--json"]
    if dry_run:
        cmd.append("--dry-run")
    if live_eval and not dry_run:
        cmd.append("--live-eval")
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=600, check=False)
        if proc.returncode == 0 and proc.stdout.strip():
            return {"ok": True, "report": json.loads(proc.stdout)}
        return {"ok": False, "returncode": proc.returncode, "stderr_tail": proc.stderr[-300:]}
    except Exception as exc:
        return {"ok": False, "error": str(exc)}


def check_qwen4_drafter_health(idle_guard: dict[str, Any]) -> dict[str, Any]:
    """Inspect Qwen4 DFlash2 acceptance telemetry and local-only drafter_queue.json (retires dead Inkling .bng)."""
    accept_len = (idle_guard.get("basalt") or {}).get("dflash2_mean_accept_len")
    local_avg = None
    needs_attention = False
    if DRAFTER_QUEUE_JSON.exists():
        try:
            dq = json.loads(DRAFTER_QUEUE_JSON.read_text(encoding="utf-8"))
            if isinstance(dq, dict):
                ewma = dq.get("per_model_ewma_tok_s") or {}
                local_avg = ewma.get("qwen4-35b-a3b") or dq.get("avg_tok_s")
                needs_attention = bool(dq.get("needs_bng_refresh"))
        except Exception:
            pass
    status = "healthy" if not needs_attention else "monitor_dflash2_decode"
    return {
        "status": status,
        "swapped": False,
        "engine": "barbatos_qwen4_dflash2",
        "dflash2_mean_accept_len": accept_len,
        "qwen4_ewma_tok_s": local_avg,
        "needs_attention": needs_attention,
    }


def stage_winning_pack(
    train_report: dict[str, Any],
    report_path: Path,
    *,
    auto_promote: bool,
    barbatos_url: str = DEFAULT_BASALT_URL,
) -> dict[str, Any]:
    """Stage winning Qwen4 BARBRSI2 overlay (or legacy .basalt pack) into ~/.modesty/staged_pack.json."""
    winner = train_report.get("winner")
    if not isinstance(winner, dict) or not winner.get("accepted"):
        return {
            "staged": False,
            "reason": str(train_report.get("summary") or "no accepted winner in RSI-v9 train report"),
        }

    is_overlay = bool(winner.get("cand_overlay"))
    pack_path = Path(str(winner.get("cand_overlay") or winner.get("cand_basalt") or ""))
    pack_sha256 = None
    pack_size = None
    if pack_path.exists():
        pack_size = pack_path.stat().st_size
        h = hashlib.sha256()
        with pack_path.open("rb") as f:
            for chunk in iter(lambda: f.read(1024 * 1024), b""):
                h.update(chunk)
        pack_sha256 = h.hexdigest()

    gate_summary = winner.get("gate_summary") if isinstance(winner.get("gate_summary"), dict) else {}
    tir_summary = winner.get("tir_summary") if isinstance(winner.get("tir_summary"), dict) else {}
    bfcl_summary = winner.get("bfcl_summary") if isinstance(winner.get("bfcl_summary"), dict) else {}
    baseline_tir = train_report.get("baseline_tir") if isinstance(train_report.get("baseline_tir"), dict) else {}

    if is_overlay:
        by_cat = gate_summary.get("by_category") or {}
        bfcl_600 = _to_pct((by_cat.get("tool_schema") or {}).get("accuracy", gate_summary.get("accuracy")))
        blind192 = _to_pct(gate_summary.get("accuracy"))
        blind192_rep = round(
            100.0 * float(gate_summary.get("rep_loops") or 0) / max(int(gate_summary.get("total") or 1), 1), 2
        )
        tir_pass = _to_pct((by_cat.get("tir_routing") or {}).get("accuracy", gate_summary.get("accuracy")))
        base_g = train_report.get("baseline_gate") or {}
        tir_baseline = _to_pct(((base_g.get("by_category") or {}).get("tir_routing") or {}).get("accuracy", base_g.get("accuracy")))
    else:
        bfcl_600 = _to_pct(winner.get("bfcl_600") if winner.get("bfcl_600") is not None else bfcl_summary.get("accuracy"))
        tir_blind = tir_summary.get("blind") if isinstance(tir_summary.get("blind"), dict) else {}
        blind192 = _to_pct(winner.get("blind192") if winner.get("blind192") is not None else tir_blind.get("accuracy"))
        blind192_rep = winner.get("blind192_rep")
        if blind192_rep is None and isinstance(tir_blind.get("rep_loops"), (int, float)):
            blind_total = int(tir_blind.get("total") or 0)
            blind192_rep = round(100.0 * float(tir_blind["rep_loops"]) / max(blind_total, 1), 2)
        tir_pass = _to_pct(winner.get("tir_pass")) if winner.get("tir_pass") is not None else _compute_tir_pass_pct(tir_summary)
        tir_baseline = (
            _to_pct(train_report.get("tir_baseline"))
            if train_report.get("tir_baseline") is not None
            else _compute_tir_pass_pct(baseline_tir)
        )

    draft_tok_s = winner.get("draft_tok_s")
    if draft_tok_s is None and DRAFTER_QUEUE_JSON.exists():
        try:
            dq = json.loads(DRAFTER_QUEUE_JSON.read_text(encoding="utf-8"))
            if isinstance(dq, dict) and isinstance(dq.get("avg_tok_s"), (int, float)) and float(dq["avg_tok_s"]) > 0:
                draft_tok_s = round(float(dq["avg_tok_s"]), 2)
        except Exception:
            pass

    staged_meta = {
        "staged_at": utc_now_iso(),
        "kind": "barbrsi2_overlay" if is_overlay else "basalt_pack",
        "model": train_report.get("model") or "qwen4-35b-a3b",
        "status": "promoted" if auto_promote else "staged_pending_approval",
        "auto_promoted": bool(auto_promote),
        "name": pack_path.name,
        "pack_path": str(pack_path),
        "overlay_path": str(pack_path) if is_overlay else None,
        "promote_url": f"{barbatos_url.rstrip('/')}/v1/rsi/overlays/load" if is_overlay else None,
        "pack_name": pack_path.name,
        "pack_size_bytes": pack_size,
        "pack_sha256": pack_sha256,
        "scale": winner.get("scale"),
        "composite_score": winner.get("composite_score"),
        "delta_composite": winner.get("delta_composite"),
        "accepted": bool(winner.get("accepted")),
        "bfcl_600": bfcl_600,
        "blind192": blind192,
        "blind192_rep": blind192_rep,
        "tir_pass": tir_pass,
        "tir_baseline": tir_baseline,
        "draft_tok_s": draft_tok_s,
        "gates": {
            "tir_v41": tir_pass,
            "bfcl_600": bfcl_600,
            "blind192": blind192,
            "draft_tok_s": draft_tok_s,
            "identity_ok": (train_report.get("identity_check") or {}).get("ok"),
        },
        "gate_summary": gate_summary if is_overlay else None,
        "tir_summary": winner.get("tir_summary"),
        "bfcl_summary": winner.get("bfcl_summary"),
        "baseline_tir": train_report.get("baseline_tir"),
        "baseline_bfcl": train_report.get("baseline_bfcl"),
        "report_path": str(report_path),
        "base_pack": train_report.get("base_pack"),
    }
    atomic_write_text(STAGED_PACK_JSON, json.dumps(staged_meta, indent=2) + "\n")

    return {
        "staged": True,
        "kind": staged_meta["kind"],
        "staged_pack_json": str(STAGED_PACK_JSON),
        "pack_path": str(pack_path),
        "composite_score": winner.get("composite_score"),
        "auto_promoted": bool(auto_promote),
    }


def append_dream_journal(entry_md: str, journal_path: Path = DREAM_JOURNAL) -> None:
    """Append a structured Markdown section to ~/.modesty/dream-journal.md and cap cleanly."""
    existing = ""
    if journal_path.exists():
        try:
            existing = journal_path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            existing = ""

    combined = (existing.rstrip() + "\n\n" + entry_md.strip() + "\n").lstrip("\n")

    # Split on top-level `## ` sections and cap to MAX_JOURNAL_SECTIONS & MAX_JOURNAL_BYTES
    parts = re.split(r"(?m)^(?=## )", combined)
    sections = [p.strip() for p in parts if p.strip()]
    if len(sections) > MAX_JOURNAL_SECTIONS:
        sections = sections[-MAX_JOURNAL_SECTIONS:]

    capped = "\n\n".join(sections) + "\n"
    while len(capped.encode("utf-8")) > MAX_JOURNAL_BYTES and len(sections) > 1:
        sections.pop(0)
        capped = "\n\n".join(sections) + "\n"

    atomic_write_text(journal_path, capped)


def post_webhook_summary(modesty_url: str, summary_md: str, payload_meta: dict[str, Any]) -> dict[str, Any]:
    """Never POST to /api/webhook/sleep (which triggers an LLM turn); only POST if MODESTY_SLEEP_NOTIFY_URL is set."""
    notify_url = os.environ.get("MODESTY_SLEEP_NOTIFY_URL", "").strip()
    if not notify_url:
        print(
            "[sleep-consolidate] --notify logged cleanly to dream-journal.md "
            "(MODESTY_SLEEP_NOTIFY_URL not configured; skipped /api/webhook/sleep LLM turn)",
            file=sys.stderr,
        )
        return {
            "sent": False,
            "skipped": True,
            "reason": "MODESTY_SLEEP_NOTIFY_URL not configured (avoided triggering LLM webhook)",
        }
    if notify_url.rstrip("/").endswith("/api/webhook/sleep"):
        return {
            "sent": False,
            "skipped": True,
            "reason": "refused to POST to /api/webhook/sleep (triggers LLM turn)",
        }
    body = json.dumps({
        "message": summary_md,
        "sleep_consolidation": payload_meta,
    }).encode("utf-8")
    req = urllib.request.Request(
        notify_url,
        data=body,
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=8.0) as resp:
            return {"sent": 200 <= resp.status < 300, "ok": 200 <= resp.status < 300, "status": resp.status}
    except Exception as exc:
        return {"sent": False, "ok": False, "error": str(exc)}


def prune_old_merged_datasets(modesty_dir: Path, keep: int = 3) -> int:
    """Keep only the latest `keep` sleep_merged_*.jsonl files under ~/.modesty/."""
    if not modesty_dir.is_dir():
        return 0
    files: list[tuple[float, Path]] = []
    for p in modesty_dir.glob("sleep_merged_*.jsonl"):
        try:
            files.append((p.stat().st_mtime, p))
        except OSError:
            continue
    if len(files) <= keep:
        return 0
    files.sort(key=lambda item: item[0], reverse=True)
    removed = 0
    for _mtime, old_path in files[keep:]:
        try:
            old_path.unlink()
            removed += 1
        except OSError:
            pass
    return removed


def format_journal_entry(report: dict[str, Any]) -> str:
    ts = report["timestamp"]
    mode = report["mode"]
    idle = report["idle_guard"]
    exp = report["export"]
    mel = report["melange"]
    bng = report["ngram_refresh"]
    staged = report["staging"]
    lines = [
        f"## Sleep Consolidation {ts} ({mode})",
        f"- **Idle Guard**: gpu={idle['gpu'].get('max_util_pct')}% ({idle['gpu'].get('reason')}), "
        f"basalt_active={idle['basalt'].get('active')}, "
        f"last_user_idle={idle['modesty_sessions'].get('idle_minutes')}m",
        f"- **Zero-PII Export**: sanitized={exp['sanitized_rows']} (skipped_pii={exp['skipped_pii']}), "
        f"new_frontier={exp.get('new_frontier_count', len(exp.get('new_frontier_ids', [])))}",
        f"- **Melange Counterfactuals**: pairs={mel.get('pairs_count', len(mel.get('pairs', [])))} "
        f"(new={mel.get('new_count', len(mel.get('new_ids', [])))}, "
        f"skipped_encrypted={mel['skipped_encrypted']}, skipped_pii={mel['skipped_pii']})",
        f"- **Decision**: total_new_rows={report['total_new_rows']} vs threshold={report['threshold']} -> `{mode}`",
        f"- **Qwen4 DFlash2 Drafter**: status=`{bng.get('status')}`, accept_len={bng.get('dflash2_mean_accept_len')}, ewma_tok_s={bng.get('qwen4_ewma_tok_s')}",
        f"- **Staged Overlay/Pack**: staged={staged.get('staged')} ({staged.get('pack_path') or staged.get('reason', 'none')})",
    ]
    fl = report.get("fast_loop")
    if isinstance(fl, dict) and fl.get("ok") and isinstance(fl.get("report"), dict):
        fg = fl["report"].get("gate") or {}
        lines.append(
            f"- **Fast Loop (Harness/Skill)**: eval_cases={fg.get('eval_cases', 0)}, "
            f"has_patch={fl['report'].get('has_candidate_patch')}, accepted={fg.get('accepted')} ({fg.get('reason')})"
        )
    if not staged.get("staged") and staged.get("stderr_tail"):
        tail_oneline = " ".join(str(staged["stderr_tail"]).split())[:280]
        lines.append(f"- **Staged Pack Error Tail**: `{tail_oneline}`")
    coev = report.get("coevolution")
    if isinstance(coev, dict) and coev.get("ok") and isinstance(coev.get("summary"), dict):
        q = coev["summary"].get("queues", {})
        lines.append(
            f"- **Co-Evolution Queues**: proposals={q.get('harness_proposals', {}).get('count', 0)}, "
            f"frontier={q.get('rlvr_frontier', {}).get('count', 0)}, "
            f"drafter_refresh={q.get('speculative_drafter', {}).get('needs_bng_refresh')}"
        )
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Pillar 1 — Nightly Sleep Consolidation Daemon")
    ap.add_argument("--dry-run", action="store_true", help="Inspect idle guard, counts, and plan without training or writing state")
    ap.add_argument("--force-idle", action="store_true", help="Bypass idle guard checks")
    ap.add_argument("--auto-promote", action="store_true", help="Explicitly promote winning .basalt symlink after staging (default: stage only)")
    ap.add_argument("--threshold", type=int, default=10, help="Min new frontier+counterfactual rows to trigger full RSI-v8 (default: 10)")
    ap.add_argument("--max-gpu-util", type=int, default=10, help="Max GPU utilization % to count as idle (default: 10)")
    ap.add_argument("--min-idle-minutes", type=float, default=20.0, help="Min minutes since last interactive Modesty turn (default: 20)")
    ap.add_argument("--basalt-url", default=DEFAULT_BASALT_URL, help="Basalt server base URL")
    ap.add_argument("--modesty-url", default=DEFAULT_MODESTY_URL, help="Modesty server base URL for webhook summary")
    ap.add_argument("--notify", action="store_true", help="POST summary card to Modesty webhook endpoint")
    ap.add_argument("--json", action="store_true", help="Output structured JSON report")
    args = ap.parse_args(argv)

    MODESTY_DIR.mkdir(parents=True, exist_ok=True)
    lock_fh = LOCK_FILE.open("a+", encoding="utf-8")
    try:
        fcntl.flock(lock_fh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        msg = {"ok": False, "skipped": True, "reason": f"another sleep_consolidate instance holds {LOCK_FILE}"}
        print(json.dumps(msg, indent=2) if args.json else f"[sleep-consolidate] {msg['reason']}")
        lock_fh.close()
        return 0

    try:
        policy = load_scope_policy(SCOPES_TOML)
        state = load_sleep_state(STATE_FILE)
        seen_ids = set(state.get("seen_ids") or [])

        idle_guard = evaluate_idle_guard(
            basalt_url=args.basalt_url,
            sessions_db=SESSIONS_DB,
            max_gpu_util=args.max_gpu_util,
            min_idle_minutes=args.min_idle_minutes,
            force_idle=args.force_idle,
        )

        # In live mode, exit cleanly if system is not idle (and not --force-idle)
        if not args.dry_run and not idle_guard["would_proceed"]:
            out = {
                "timestamp": utc_now_iso(),
                "mode": "deferred_not_idle",
                "dry_run": False,
                "idle_guard": idle_guard,
            }
            if args.json:
                print(json.dumps(out, indent=2))
            else:
                print(
                    f"[sleep-consolidate] Deferred (not idle): "
                    f"gpu={idle_guard['gpu']['reason']} | "
                    f"basalt={idle_guard['basalt']['reason']} | "
                    f"sessions={idle_guard['modesty_sessions']['reason']}"
                )
            return 0

        # Stage merged zero-PII dataset path
        run_stamp = utc_now().strftime("%Y%m%d_%H%M%S")
        nightly_dir = REPO_ROOT / "runs" / f"sleep_{run_stamp}"
        merged_dataset = MODESTY_DIR / f"sleep_merged_{run_stamp}.jsonl"

        exp = export_modesty_trajectories(
            policy=policy,
            seen_ids=seen_ids,
            out_jsonl=merged_dataset,
            dry_run=args.dry_run,
        )
        mel = collect_melange_counterfactual_gspo(
            melange_dir=MELANGE_DIR,
            policy=policy,
            seen_ids=seen_ids,
        )

        new_ids = list(dict.fromkeys([*exp["new_frontier_ids"], *mel["new_ids"]]))
        total_new_rows = len(new_ids)
        would_full_train = total_new_rows >= args.threshold
        mode = "full_rsi_v9_qwen4" if would_full_train else "fast_loop_consolidation"

        # Write merged zero-PII JSONL only in live mode
        merged_rows_written = 0
        if not args.dry_run:
            lines = []
            for r in exp["rows"]:
                lines.append(json.dumps(r, ensure_ascii=False))
            for p in mel["pairs"]:
                lines.append(json.dumps(p, ensure_ascii=False))
            if lines:
                atomic_write_text(merged_dataset, "\n".join(lines) + "\n")
                merged_rows_written = len(lines)

        # Always run Co-Evolution Router triage + Phase 2 Fast Loop (harness/skill/prompt evals)
        coev = run_coevolution_triage(
            merged_dataset if (not args.dry_run and merged_dataset.exists()) else None,
            dry_run=args.dry_run,
        )
        fast_loop_result = run_fast_loop_pass(
            barbatos_url=args.basalt_url,
            dry_run=args.dry_run,
            live_eval=bool((idle_guard.get("basalt") or {}).get("reachable")),
        )

        rsi_v9_result: dict[str, Any] = {"executed": False}
        staging_result: dict[str, Any] = {"staged": False, "reason": "fast_loop_consolidation"}

        if would_full_train:
            py_exec = select_ml_python()
            if args.dry_run:
                rsi_v9_result = {
                    "executed": False,
                    "dry_run_command": [
                        py_exec,
                        str(RSI_V9_SCRIPT),
                        "--dataset", str(merged_dataset),
                        "--base-url", args.basalt_url,
                        "--out-dir", str(nightly_dir),
                        "--execute",
                    ],
                    "script_exists": RSI_V9_SCRIPT.exists(),
                }
                staging_result = {
                    "staged": False,
                    "reason": "dry_run (would stage winning Qwen4 BARBRSI2 overlay into ~/.modesty/staged_pack.json)",
                }
            elif not RSI_V9_SCRIPT.exists():
                rsi_v9_result = {
                    "executed": False,
                    "returncode": -2,
                    "script_path": str(RSI_V9_SCRIPT),
                }
                staging_result = {
                    "staged": False,
                    "reason": f"RSI-v9 Qwen4 script missing at {RSI_V9_SCRIPT}",
                }
            else:
                cmd = [
                    py_exec,
                    str(RSI_V9_SCRIPT),
                    "--dataset", str(merged_dataset),
                    "--base-url", args.basalt_url,
                    "--out-dir", str(nightly_dir),
                    "--execute",
                ]
                report_path = nightly_dir / "rsi_v9_qwen4_train_report.json"
                try:
                    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=6600, check=False)
                except subprocess.TimeoutExpired:
                    rsi_v9_result = {
                        "executed": True,
                        "returncode": -1,
                        "timed_out": True,
                        "out_dir": str(nightly_dir),
                        "report_path": str(report_path),
                    }
                    staging_result = {
                        "staged": False,
                        "reason": "RSI-v9 Qwen4 timed out after 6600s",
                    }
                else:
                    rsi_v9_result = {
                        "executed": True,
                        "returncode": proc.returncode,
                        "out_dir": str(nightly_dir),
                        "report_path": str(report_path),
                    }
                    if proc.returncode == 0 and report_path.exists():
                        try:
                            train_report = json.loads(report_path.read_text(encoding="utf-8"))
                            staging_result = stage_winning_pack(
                                train_report,
                                report_path,
                                auto_promote=args.auto_promote,
                                barbatos_url=args.basalt_url,
                            )
                        except Exception as exc:
                            staging_result = {"staged": False, "reason": f"failed to parse RSI-v9 train report: {exc}"}
                    else:
                        staging_result = {
                            "staged": False,
                            "reason": f"RSI-v9 Qwen4 exited rc={proc.returncode}",
                            "stderr_tail": proc.stderr[-400:],
                        }

        # Check Qwen4 DFlash2 drafter health (retires broken Inkling .bng refresh)
        ngram_result = check_qwen4_drafter_health(idle_guard)

        # Clean up ephemeral merged dataset file if lightweight mode, and retain at most 3 merged files
        if not args.dry_run:
            if not would_full_train:
                merged_dataset.unlink(missing_ok=True)
            prune_old_merged_datasets(MODESTY_DIR, keep=3)

        report = {
            "timestamp": utc_now_iso(),
            "dry_run": args.dry_run,
            "mode": mode,
            "threshold": args.threshold,
            "total_new_rows": total_new_rows,
            "idle_guard": idle_guard,
            "export": {
                "source": exp["source"],
                "total_scanned": exp["total_scanned"],
                "sanitized_rows": exp["sanitized_rows"],
                "skipped_pii": exp["skipped_pii"],
                "new_frontier_ids": exp["new_frontier_ids"][:20],
                "new_frontier_count": len(exp["new_frontier_ids"]),
            },
            "melange": {
                "stores_scanned": mel["stores_scanned"],
                "pairs_count": len(mel["pairs"]),
                "new_ids": mel["new_ids"][:20],
                "new_count": len(mel["new_ids"]),
                "skipped_encrypted": mel["skipped_encrypted"],
                "skipped_pii": mel["skipped_pii"],
                "used_melange_api": mel["used_melange_api"],
            },
            "merged_rows_written": merged_rows_written,
            "coevolution": coev,
            "fast_loop": fast_loop_result,
            "rsi_v9_qwen4": rsi_v9_result,
            "staging": staging_result,
            "ngram_refresh": ngram_result,
            "webhook": {"sent": False},
        }
        journal_md = format_journal_entry(report)

        if not args.dry_run:
            append_dream_journal(journal_md, DREAM_JOURNAL)
            # Update persistent watermark (bounded to latest 5000 IDs)
            updated_seen = list(dict.fromkeys([*state.get("seen_ids", []), *new_ids]))[-5000:]
            state["seen_ids"] = updated_seen
            state["last_run_at"] = report["timestamp"]
            if ngram_result.get("swapped"):
                state["last_bng_refresh_at"] = report["timestamp"]
            atomic_write_text(STATE_FILE, json.dumps(state, indent=2) + "\n")

            if args.notify:
                report["webhook"] = post_webhook_summary(
                    args.modesty_url,
                    journal_md,
                    {
                        "mode": mode,
                        "total_new_rows": total_new_rows,
                        "staged": staging_result.get("staged", False),
                        "bng_swapped": ngram_result.get("swapped", False),
                    },
                )

        if args.json:
            print(json.dumps(report, indent=2))
        else:
            prefix = "[sleep-consolidate DRY-RUN]" if args.dry_run else "[sleep-consolidate]"
            print(f"{prefix} mode={mode} would_proceed={idle_guard['would_proceed']} "
                  f"new_rows={total_new_rows}/{args.threshold}")
            print(journal_md)
        return 0
    finally:
        try:
            fcntl.flock(lock_fh.fileno(), fcntl.LOCK_UN)
        except OSError:
            pass
        lock_fh.close()


if __name__ == "__main__":
    raise SystemExit(main())
