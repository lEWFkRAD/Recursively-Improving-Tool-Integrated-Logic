#!/usr/bin/env python3
"""Pillar 4 — Co-Evolution Router for the Modesty + Basalt + Melange Sovereign Stack.

Deterministically classifies observed runtime anomalies across Modesty RSI traces,
JSONL exports, audit logs, dream-journal entries, and unencrypted Melange timelines
into three non-mutating improvement queues:

  1. Harness / TIR Mechanical Queue -> ~/.modesty/proposals/prop_<hash>.json
  2. Model RLVR Frontier Queue      -> ~/.modesty/rsi_frontier_queue.jsonl
  3. Speculative Drafter Queue      -> ~/.modesty/drafter_queue.json

Safety invariants:
  - ZERO host source mutation and ZERO service restarts.
  - Hard zero-PII barrier: scopes with `no_rsi_export = true` (always including
    `accounting` and `personal`, plus any roots configured in ~/.modesty/scopes.toml)
    and encrypted Melange timelines are strictly excluded from all training queues.
  - Read-only SQLite access (`mode=ro`) to avoid interfering with live Modesty writes.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sqlite3
import statistics
import sys
import tempfile
import time
import tomllib
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Iterable

HOME = Path.home()
DEFAULT_MODESTY_DIR = HOME / ".modesty"
DEFAULT_SCOPES_TOML = DEFAULT_MODESTY_DIR / "scopes.toml"
DEFAULT_RSI_DB = DEFAULT_MODESTY_DIR / "rsi.db"
DEFAULT_AUDIT_DB = DEFAULT_MODESTY_DIR / "audit.db"
DEFAULT_DREAM_JOURNAL = DEFAULT_MODESTY_DIR / "dream-journal.md"
DEFAULT_MELANGE_DIR = DEFAULT_MODESTY_DIR / "melange"

# Fail-closed baseline PII scopes and sensitive path markers
HARD_NO_EXPORT_SCOPES = frozenset({"accounting", "personal"})
HARD_PII_PATH_MARKERS = (
    "bearden-ledger",
    ".beancount",
    "vault.enc",
    "master.key",
    "/.ssh/",
    "client_tax",
    "tax_return",
)

# Defensive secret scrubbing patterns (never leak tokens/keys into proposals or frontier rows)
SECRET_PATTERNS: list[tuple[re.Pattern[str], str]] = [
    (re.compile(r"sk-[A-Za-z0-9_\-]{16,}"), "[REDACTED_API_KEY]"),
    (re.compile(r"gh[pousr]_[A-Za-z0-9]{20,}"), "[REDACTED_GH_TOKEN]"),
    (re.compile(r"(?i)(bearer\s+)[A-Za-z0-9._\-]{16,}"), r"\1[REDACTED_TOKEN]"),
    (re.compile(r"(?i)((?:api[_-]?key|token|secret|password)\s*[:=]\s*['\"]?)([^\s'\"]{8,})"), r"\1[REDACTED]"),
    (re.compile(r"\b\d{3}-\d{2}-\d{4}\b"), "[REDACTED_SSN]"),
    (re.compile(r"\b\d{2}-\d{7}\b"), "[REDACTED_EIN]"),
]

LOW_DECODE_THRESHOLD_TOK_S = 120.0
QWEN4_LOW_DECODE_THRESHOLD_TOK_S = 80.0
MIN_DECODE_TPS_COMPLETION_TOKENS = 100
DRAFTER_AVG_TOK_S_THRESHOLD = 140.0
DRAFTER_MIN_LOW_TURNS = 5
DRAFTER_LOW_RATIO_THRESHOLD = 0.15
DRAFTER_WINDOW_DAYS = 7
DRAFTER_WINDOW_MAX_TURNS = 200
DRAFTER_EWMA_ALPHA = 0.25


def is_non_tir_or_cloud_model(model: str) -> bool:
    """Mirror modesty-rsi::is_non_tir_model so cloud/non-TIR models never poison local drafter telemetry."""
    lower = (model or "").strip().lower()
    if not lower:
        return False
    if (
        lower.startswith("openrouter/")
        or lower.startswith("nous/")
        or lower.startswith("gemini/")
        or lower in ("slash-command", "dual-motor", "barbatos", "cosd-collab")
    ):
        return True
    if "qwen4" in lower:
        return False
    return any(
        tok in lower
        for tok in (
            "qwen",
            "llama",
            "glm",
            "deepseek",
            "gemma",
            "mistral",
            "claude",
            "gpt-",
            "gemini",
        )
    )


def low_decode_tps_threshold(model: str) -> float:
    lower = (model or "").strip().lower()
    if "qwen4" in lower:
        return QWEN4_LOW_DECODE_THRESHOLD_TOK_S
    return LOW_DECODE_THRESHOLD_TOK_S


def is_actionable_harness_audit_failure(kind: str, decision: str, summary: str, output_preview: str) -> bool:
    """Filter out normal user-workspace command failures & empty web searches from harness proposals."""
    k = (kind or "").strip().lower()
    d = (decision or "").strip().lower()
    out_l = (output_preview or "").lower()
    if d == "denied":
        return True
    if k == "web_search":
        # Empty 0-result searches are normal; keep actual timeouts/crashes/exceptions.
        if "returned no results" in out_l and "timeout" not in out_l and "error:" not in out_l:
            return False
        return True
    if k == "exec_command":
        # User script exit-1 tracebacks are normal coding iteration, not harness bugs.
        harness_markers = (
            "timed out",
            "timeout",
            "bwrap",
            "sandbox",
            "permission denied",
            "panicked",
            "internal error",
            "failed to spawn",
            "broken pipe",
            "denied by",
        )
        return any(m in out_l for m in harness_markers)
    # plugin_tool RPC/schema errors, write_file/apply_verified_diff failures, etc. are actionable.
    return True


def _parse_iso_ts(raw: str | None) -> float | None:
    if not raw or not isinstance(raw, str):
        return None
    s = raw.strip()
    if not s:
        return None
    try:
        if s.endswith("Z"):
            s = s[:-1] + "+00:00"
        return datetime.fromisoformat(s).timestamp()
    except Exception:
        return None


def _percentile_linear(sorted_vals: list[float], q: float) -> float:
    """Hyndman-Fan type 7 linear-interpolated percentile on an already-sorted non-empty list."""
    n = len(sorted_vals)
    if n == 0:
        return 0.0
    if n == 1:
        return sorted_vals[0]
    pos = max(0.0, min(1.0, q)) * (n - 1)
    lo = int(pos)
    hi = min(lo + 1, n - 1)
    frac = pos - lo
    return sorted_vals[lo] * (1.0 - frac) + sorted_vals[hi] * frac


def utc_now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def scrub_text(text: str, max_len: int = 320) -> str:
    if not text:
        return ""
    cleaned = text
    for pat, repl in SECRET_PATTERNS:
        cleaned = pat.sub(repl, cleaned)
    cleaned = re.sub(r"\s+", " ", cleaned).strip()
    if len(cleaned) > max_len:
        cleaned = cleaned[: max_len - 3] + "..."
    return cleaned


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


def load_scope_policy(scopes_path: Path) -> dict[str, Any]:
    """Load ~/.modesty/scopes.toml and return blocked scopes, encrypted scopes, and blocked paths."""
    blocked_scopes = set(HARD_NO_EXPORT_SCOPES)
    encrypted_scopes = set(HARD_NO_EXPORT_SCOPES)
    blocked_paths: list[str] = list(HARD_PII_PATH_MARKERS)
    failed_closed = False

    if scopes_path.exists():
        try:
            with scopes_path.open("rb") as f:
                data = tomllib.load(f)
            scopes = data.get("scopes", {})
            if not isinstance(scopes, dict):
                raise ValueError("scopes section must be a table")
            for scope_name, cfg in scopes.items():
                if not isinstance(cfg, dict):
                    continue
                sname = str(scope_name).strip().lower()
                if cfg.get("no_rsi_export") is True:
                    blocked_scopes.add(sname)
                    for root in cfg.get("allowed_roots", []) or []:
                        if isinstance(root, str) and root.strip():
                            blocked_paths.extend(_expand_blocked_path_variants(root))
                    for root in cfg.get("workspace_roots", []) or []:
                        if isinstance(root, str) and root.strip():
                            blocked_paths.extend(_expand_blocked_path_variants(root))
                if cfg.get("encrypt_melange_timeline") is True:
                    encrypted_scopes.add(sname)
        except Exception:
            # Fail closed: if scopes.toml exists but cannot be parsed, block all exports
            failed_closed = True

    return {
        "blocked_scopes": frozenset(blocked_scopes),
        "encrypted_scopes": frozenset(encrypted_scopes),
        "blocked_paths": tuple(sorted(set(p.lower() for p in blocked_paths if p))),
        "failed_closed": failed_closed,
    }


def is_pii_or_blocked_scope(
    policy: dict[str, Any],
    *,
    scope: str | None = None,
    texts: Iterable[str] = (),
) -> bool:
    """Return True if scope or referenced paths violate the zero-PII export boundary."""
    if policy.get("failed_closed"):
        return True
    if scope:
        if scope.strip().lower() in policy["blocked_scopes"]:
            return True
    for raw in texts:
        if not raw:
            continue
        low = raw.lower()
        for marker in policy["blocked_paths"]:
            if marker in low:
                return True
    return False


def _iter_obj_strings(obj: Any) -> Iterable[str]:
    """Yield all string values recursively from event dicts/lists without truncation."""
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
    """Inspect a full trace/GSPO row (including messages, chosen_events, rejected_events) with zero truncation."""
    if policy.get("failed_closed"):
        return True
    if not isinstance(row, dict):
        return False
    trace = row.get("trace") if isinstance(row.get("trace"), dict) else row
    if row.get("no_rsi_export") is True or trace.get("no_rsi_export") is True:
        return True
    meta = row.get("metadata")
    if isinstance(meta, dict) and meta.get("no_rsi_export") is True:
        return True

    for candidate in (
        row.get("scope"),
        trace.get("scope"),
        meta.get("scope") if isinstance(meta, dict) else None,
    ):
        if isinstance(candidate, str) and candidate.strip().lower() in policy["blocked_scopes"]:
            return True

    def _scan_strings() -> Iterable[str]:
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
            "_extra_text",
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


def infer_domain(prompt: str, response: str, tir_hops: list[dict[str, Any]]) -> str:
    combined = f"{prompt} {response}".lower()
    tool_names = {str(h.get("tool", "")).lower() for h in tir_hops if isinstance(h, dict)}
    if '"arguments"' in response or '"args"' in response or "function_call" in combined or "bfcl" in combined:
        return "bfcl_schema"
    if any(k in combined for k in ("systemctl", "tailscale", "fleet", "shatner", "systemd", "journalctl")):
        return "fleet"
    if tool_names & {"python_calc", "sandbox_test", "read_file", "rg_search", "sys_probe", "patch_file"}:
        return "tir_tool"
    if any(k in combined for k in ("cargo ", "rustc", "pytest", "python", "def ", "fn ", "struct ", ".rs", ".py", "git ")):
        return "code"
    return "general"


def normalize_error_signature(raw: str) -> str:
    """Collapse paths, line numbers, UUIDs, and numbers so recurring errors cluster cleanly."""
    s = scrub_text(raw, max_len=240).lower()
    s = re.sub(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", "<uuid>", s)
    s = re.sub(r"/home/[^/\s'\"]+/[^\s'\"]+", "<path>", s)
    s = re.sub(r"\b\d+\b", "<n>", s)
    s = re.sub(r"\s+", " ", s).strip()
    return s[:160]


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


def iter_jsonl_traces(path: Path, policy: dict[str, Any] | None = None) -> Iterable[dict[str, Any]]:
    """Stream JSONL rows without loading large files (e.g., 80MB+ exports) into memory."""
    if not path or not path.exists():
        return
    with path.open("r", encoding="utf-8", errors="replace") as f:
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
            trace = obj.get("trace") if isinstance(obj.get("trace"), dict) else obj
            # Preserve top-level scope/messages metadata if present
            merged = dict(trace)
            if "scope" not in merged and "scope" in obj:
                merged["scope"] = obj["scope"]
            if "no_rsi_export" not in merged and "no_rsi_export" in obj:
                merged["no_rsi_export"] = obj["no_rsi_export"]
            if "metadata" not in merged and isinstance(obj.get("metadata"), dict):
                merged["metadata"] = obj["metadata"]
            if "messages" in obj and isinstance(obj["messages"], list):
                has_full = bool(obj.get("has_full_trajectory") or len(obj["messages"]) > 0)
                merged["_has_full_trajectory"] = has_full
                merged["has_full_trajectory"] = has_full
                if not merged.get("prompt_preview"):
                    for m in obj["messages"]:
                        if isinstance(m, dict) and m.get("role") == "user" and isinstance(m.get("content"), str):
                            merged["prompt_preview"] = m["content"][:400]
                            break
            if policy is not None:
                # Inspect FULL message bodies, chosen_events, and rejected_events with zero truncation
                # before dropping large message payloads so RAM remains flat.
                merged["_pii_blocked"] = row_violates_pii(obj, policy)
            else:
                for ev_key in ("messages", "chosen_events", "rejected_events"):
                    if ev_key in obj and ev_key not in merged:
                        merged[ev_key] = obj[ev_key]
            merged["_source"] = f"jsonl:{path.name}"
            yield merged


def iter_rsi_db_traces(rsi_db: Path) -> Iterable[dict[str, Any]]:
    if not rsi_db.exists():
        return
    try:
        conn = sqlite3.connect(f"file:{rsi_db}?mode=ro", uri=True, timeout=5.0)
        conn.row_factory = sqlite3.Row
    except sqlite3.Error:
        return
    try:
        cols = {row[1] for row in conn.execute("PRAGMA table_info(turns)").fetchall()}
        has_scope = "scope" in cols
        has_outcome = "outcome_status" in cols
        has_corrected = "user_corrected_next" in cols
        has_bypass = "tir_bypass_candidates" in cols
        extra_cols = ""
        if has_scope:
            extra_cols += ", scope"
        if has_outcome:
            extra_cols += ", outcome_status"
        if has_corrected:
            extra_cols += ", user_corrected_next"
        if has_bypass:
            extra_cols += ", tir_bypass_candidates"
        sql = (
            "SELECT id, ts, session_id, model, prompt_preview, response_preview, "
            "prompt_tokens, completion_tokens, decode_tok_s, tir_hops, kv_rollbacks, "
            "kv_tokens_reclaimed, kv_folds, kv_tokens_saved, client_tool_calls, "
            f"verified_diff_applied, feedback, anomaly_tags{extra_cols} "
            "FROM turns ORDER BY ts DESC"
        )
        for row in conn.execute(sql):
            try:
                tir_hops = json.loads(row["tir_hops"] or "[]")
                if not isinstance(tir_hops, list):
                    tir_hops = []
            except json.JSONDecodeError:
                tir_hops = []
            try:
                anomaly_tags = json.loads(row["anomaly_tags"] or "[]")
                if not isinstance(anomaly_tags, list):
                    anomaly_tags = []
            except json.JSONDecodeError:
                anomaly_tags = []
            raw_bypass = int(row["tir_bypass_candidates"]) if has_bypass and row["tir_bypass_candidates"] is not None else -1
            yield {
                "id": row["id"],
                "ts": row["ts"],
                "session_id": row["session_id"],
                "model": row["model"],
                "prompt_preview": row["prompt_preview"] or "",
                "response_preview": row["response_preview"] or "",
                "prompt_tokens": row["prompt_tokens"] or 0,
                "completion_tokens": row["completion_tokens"] or 0,
                "decode_tok_s": float(row["decode_tok_s"] or 0.0),
                "tir_hops": tir_hops,
                "kv_rollbacks": int(row["kv_rollbacks"] or 0),
                "kv_tokens_reclaimed": int(row["kv_tokens_reclaimed"] or 0),
                "kv_folds": int(row["kv_folds"] or 0),
                "kv_tokens_saved": int(row["kv_tokens_saved"] or 0),
                "client_tool_calls": int(row["client_tool_calls"] or 0),
                "tir_bypass_candidates": raw_bypass if raw_bypass >= 0 else None,
                "verified_diff_applied": bool(row["verified_diff_applied"]),
                "user_feedback": row["feedback"],
                "anomaly_tags": anomaly_tags,
                "scope": row["scope"] if has_scope else None,
                "outcome_status": (row["outcome_status"] or "") if has_outcome else "",
                "user_corrected_next": bool(row["user_corrected_next"]) if has_corrected else False,
                "_source": "rsi.db",
            }
    except sqlite3.Error:
        return
    finally:
        conn.close()


def iter_audit_failures(audit_db: Path, limit: int = 1000) -> Iterable[dict[str, Any]]:
    if not audit_db.exists():
        return
    try:
        conn = sqlite3.connect(f"file:{audit_db}?mode=ro", uri=True, timeout=5.0)
        conn.row_factory = sqlite3.Row
    except sqlite3.Error:
        return
    try:
        sql = (
            "SELECT id, ts, session_id, kind, summary, decision, ok, output_preview "
            "FROM audit_log WHERE ok = 0 OR decision = 'denied' "
            "ORDER BY ts DESC LIMIT ?"
        )
        for row in conn.execute(sql, (limit,)):
            yield dict(row)
    except sqlite3.Error:
        return
    finally:
        conn.close()


def parse_dream_journal(journal_path: Path) -> list[dict[str, Any]]:
    if not journal_path.exists():
        return []
    events: list[dict[str, Any]] = []
    line_re = re.compile(r"^-\s+(?:(\d{2}:\d{2})\s+)?(tir_error|kv_rollback|flinch|error)\s*:\s*(.+)$")
    try:
        text = journal_path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return []
    for line in text.splitlines():
        m = line_re.match(line.strip())
        if m:
            events.append({
                "time": m.group(1) or "",
                "kind": m.group(2),
                "detail": m.group(3).strip(),
            })
    return events


def _melange_events_block_export(rows: Iterable[Any], policy: dict[str, Any]) -> bool:
    """Inspect Melange SQLite event rows for no_rsi_export, blocked scope, or PII paths (fail-closed)."""
    blocked_all = policy["blocked_scopes"] | policy["encrypted_scopes"]
    for r in rows:
        raw_payload = str(r["payload"] or "")
        if is_pii_or_blocked_scope(policy, texts=[raw_payload]):
            return True
        if raw_payload:
            try:
                parsed = json.loads(raw_payload)
            except Exception:
                # Fail closed on unreadable/corrupt payload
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


def iter_melange_counterfactuals(melange_dir: Path, policy: dict[str, Any]) -> tuple[list[dict[str, Any]], int]:
    """Read unencrypted Melange timelines for counterfactual branch forks; skip encrypted/PII stores."""
    pairs: list[dict[str, Any]] = []
    skipped_encrypted = 0
    if not melange_dir.exists():
        return pairs, skipped_encrypted

    candidates: list[Path] = []
    seen_dbs: set[Path] = set()
    for p in sorted(melange_dir.glob("*.db")):
        if p.is_file():
            seen_dbs.add(p)
            candidates.append(p)
        elif p.is_dir():
            tl = p / "timeline.sqlite"
            if tl.is_file() and tl not in seen_dbs:
                seen_dbs.add(tl)
                candidates.append(tl)
    for p in sorted(melange_dir.glob("*/timeline.sqlite")):
        if p.is_file() and p not in seen_dbs:
            seen_dbs.add(p)
            candidates.append(p)

    for db_path in candidates:
        parent = db_path.parent
        # Check encryption marker or blocked scope name before opening SQLite
        stem_low = (parent.name if db_path.name == "timeline.sqlite" else db_path.stem).lower()
        if (parent / "key.json").exists():
            skipped_encrypted += 1
            continue
        if any(s in stem_low for s in policy["encrypted_scopes"] | policy["blocked_scopes"]):
            skipped_encrypted += 1
            continue
        try:
            conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=3.0)
            conn.row_factory = sqlite3.Row
        except sqlite3.Error:
            continue
        try:
            tables = {r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()}
            if "events" not in tables:
                continue
            # Check for encrypted payloads inside DB (fail closed)
            enc_hit = conn.execute(
                "SELECT 1 FROM events WHERE payload LIKE '%\"__enc__\"%' LIMIT 1"
            ).fetchone()
            if enc_hit is not None:
                skipped_encrypted += 1
                continue

            # Fail-closed inspection of 'main' branch session_meta / context_note / fork events
            main_meta_rows = conn.execute(
                "SELECT kind, payload FROM events WHERE branch = 'main' "
                "AND kind IN ('session_meta', 'context_note', 'fork') ORDER BY id ASC"
            ).fetchall()
            if _melange_events_block_export(main_meta_rows, policy):
                skipped_encrypted += 1
                continue

            branches = [
                r[0]
                for r in conn.execute("SELECT DISTINCT branch FROM events WHERE branch != 'main'").fetchall()
            ]
            for branch in branches:
                rows = conn.execute(
                    "SELECT id, parent_event, kind, payload FROM events WHERE branch = ? ORDER BY id ASC",
                    (branch,),
                ).fetchall()
                if not rows:
                    continue
                if is_pii_or_blocked_scope(policy, scope=stem_low) or _melange_events_block_export(rows, policy):
                    skipped_encrypted += 1
                    continue
                payload_texts = [str(r["payload"] or "") for r in rows]
                first_payload = {}
                try:
                    first_payload = json.loads(rows[0]["payload"])
                except Exception:
                    first_payload = {}
                prompt_hint = scrub_text(
                    str(first_payload.get("prompt") or first_payload.get("target") or first_payload.get("summary") or f"melange fork {branch}"),
                    max_len=240,
                )
                pair_id = "melange_" + hashlib.sha256(f"{db_path.name}:{branch}:{rows[0]['id']}".encode()).hexdigest()[:12]
                pairs.append({
                    "id": pair_id,
                    "domain": infer_domain(prompt_hint, " ".join(payload_texts[:2]), []),
                    "signal": "counterfactual_fork",
                    "prompt_preview": prompt_hint,
                    "included": True,
                    "source": f"melange:{db_path.name}:{branch}",
                    "event_count": len(rows),
                })
        except sqlite3.Error:
            continue
        finally:
            conn.close()

    return pairs, skipped_encrypted


def prune_stale_proposals(proposals_dir: Path, *, max_age_days: int = 14, max_files: int = 50) -> int:
    """Prune stale prop_*.json files older than max_age_days (by last_seen_ts/updated_at) and cap to max_files."""
    if not proposals_dir.is_dir():
        return 0
    cutoff = time.time() - max_age_days * 86400.0
    kept: list[tuple[float, Path]] = []
    removed = 0
    for p in proposals_dir.glob("prop_*.json"):
        try:
            fallback_ts = p.stat().st_mtime
        except OSError:
            continue
        effective_ts = fallback_ts
        try:
            data = json.loads(p.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                if isinstance(data.get("last_seen_ts"), (int, float)):
                    effective_ts = float(data["last_seen_ts"])
                else:
                    parsed = _parse_iso_ts(data.get("last_seen_at") or data.get("updated_at"))
                    if parsed is not None:
                        effective_ts = parsed
        except Exception:
            pass
        if effective_ts < cutoff:
            try:
                p.unlink()
                removed += 1
            except OSError:
                pass
        else:
            kept.append((effective_ts, p))
    if len(kept) > max_files:
        kept.sort(key=lambda item: item[0], reverse=True)
        for _ts, stale_path in kept[max_files:]:
            try:
                stale_path.unlink()
                removed += 1
            except OSError:
                pass
    return removed


def route_coevolution(
    *,
    input_jsonl: Path | None,
    rsi_db: Path,
    audit_db: Path,
    dream_journal: Path,
    melange_dir: Path,
    scopes_toml: Path,
    out_dir: Path,
    dry_run: bool,
) -> dict[str, Any]:
    policy = load_scope_policy(scopes_toml)
    now_iso = utc_now_iso()
    now_epoch = time.time()
    drafter_window_cutoff = now_epoch - DRAFTER_WINDOW_DAYS * 86400.0

    # Track traces deduplicated by trace ID (preferring --input JSONL if supplied, then rsi.db)
    seen_trace_ids: set[str] = set()
    skipped_pii_rows = 0
    total_traces_scanned = 0

    # Queue 1 accumulators: key = (suggested_layer, norm_sig)
    proposal_buckets: dict[tuple[str, str], dict[str, Any]] = {}

    def record_proposal(
        *,
        suggested_layer: str,
        title: str,
        root_cause: str,
        signature: str,
        sample_trace: dict[str, Any],
        source_signal: str,
        observed_ts: float | None = None,
    ) -> None:
        key = (suggested_layer, signature)
        obs = observed_ts if observed_ts is not None else now_epoch
        bucket = proposal_buckets.get(key)
        if bucket is None:
            h = hashlib.sha256(f"{suggested_layer}|{signature}".encode("utf-8")).hexdigest()[:12]
            proposal_buckets[key] = {
                "id": f"prop_{h}",
                "title": title,
                "root_cause": root_cause,
                "signal_count": 1,
                "sample_trace": sample_trace,
                "suggested_layer": suggested_layer,
                "status": "pending",
                "source_signals": [source_signal],
                "last_seen_ts": obs,
                "updated_at": now_iso,
            }
        else:
            bucket["signal_count"] += 1
            if obs > float(bucket.get("last_seen_ts", 0.0)):
                bucket["last_seen_ts"] = obs
            if source_signal not in bucket["source_signals"]:
                bucket["source_signals"].append(source_signal)

    # Queue 2 accumulators: deduplicated by frontier row id
    frontier_rows: dict[str, dict[str, Any]] = {}

    # Queue 3 accumulators: rolling-window decode throughput (ts, speed, model, tid, prompt, is_low, ts_str)
    decode_records: list[tuple[float, float, str, str, str, bool, str]] = []

    def ingest_trace(trace: dict[str, Any]) -> None:
        nonlocal skipped_pii_rows, total_traces_scanned
        tid = str(trace.get("id") or "")
        if not tid:
            tid = "trace_" + hashlib.sha256(
                f"{trace.get('ts','')}|{trace.get('prompt_preview','')[:120]}".encode("utf-8")
            ).hexdigest()[:12]
        if tid in seen_trace_ids:
            return
        seen_trace_ids.add(tid)
        total_traces_scanned += 1

        prompt = str(trace.get("prompt_preview") or "")
        response = str(trace.get("response_preview") or "")
        tir_hops = trace.get("tir_hops") if isinstance(trace.get("tir_hops"), list) else []

        if trace.get("_pii_blocked") or row_violates_pii(trace, policy):
            skipped_pii_rows += 1
            return

        tags_raw = trace.get("anomaly_tags") or []
        tags = [str(t) for t in tags_raw if isinstance(t, str)]
        feedback = str(trace.get("user_feedback") or trace.get("feedback") or "").strip().lower()
        try:
            decode_tok_s = float(trace.get("decode_tok_s") or 0.0)
        except (TypeError, ValueError):
            decode_tok_s = 0.0
        if not (decode_tok_s > 0.0 and decode_tok_s < 1e9):
            decode_tok_s = 0.0
        kv_rollbacks = int(trace.get("kv_rollbacks") or 0)
        client_tools = int(trace.get("client_tool_calls") or 0)
        raw_bypass = trace.get("tir_bypass_candidates")
        bypass_candidates = int(raw_bypass) if raw_bypass is not None else client_tools
        completion_tokens = int(trace.get("completion_tokens") or 0)
        verified_diff = bool(trace.get("verified_diff_applied"))
        outcome_status = str(trace.get("outcome_status") or "").strip().lower()
        user_corrected = bool(trace.get("user_corrected_next")) or outcome_status == "corrected"
        ts_str = str(trace.get("ts") or "")
        obs_ts = _parse_iso_ts(ts_str) or now_epoch
        model_name = str(trace.get("model") or "unknown").strip() or "unknown"
        is_cloud_or_non_tir = is_non_tir_or_cloud_model(model_name)
        model_tps_floor = low_decode_tps_threshold(model_name)

        # Recompute standard tags defensively if absent
        if not tags:
            if not is_cloud_or_non_tir and not tir_hops and bypass_candidates >= 8:
                tags.append("tir_bypass_burst")
            if sum(1 for h in tir_hops if isinstance(h, dict) and not h.get("ok", True)) >= 2:
                tags.append("tir_error_retry")
            if (
                not is_cloud_or_non_tir
                and (completion_tokens == 0 or completion_tokens >= MIN_DECODE_TPS_COMPLETION_TOKENS)
                and 0.0 < decode_tok_s < model_tps_floor
            ):
                tags.append("low_decode_tps")
            if kv_rollbacks >= 2:
                tags.append("kv_rollback_spike")

        # --- Queue 3: Speculative Drafter throughput telemetry (local models only, rolling window) ---
        if (
            decode_tok_s > 0.0
            and not is_cloud_or_non_tir
            and (completion_tokens == 0 or completion_tokens >= MIN_DECODE_TPS_COMPLETION_TOKENS)
        ):
            is_low = decode_tok_s < model_tps_floor
            decode_records.append((obs_ts, decode_tok_s, model_name, tid, prompt, is_low, ts_str))

        # --- Queue 1: Harness / TIR Mechanical anomalies ---
        for hop in tir_hops:
            if not isinstance(hop, dict) or hop.get("ok", True):
                continue
            tool = str(hop.get("tool") or "unknown_tool")
            summary = str(hop.get("summary") or "")
            sig = normalize_error_signature(f"{tool}: {summary}")
            layer = "tir_kernel"
            if "[sense:pain]" in summary.lower():
                title = f"TIR repeated pain-loop on `{tool}`"
                root_cause = f"Model repeatedly invoked `{tool}` with identical failing parameters triggering pain-sensor guard."
            elif "is a directory" in summary.lower():
                title = f"TIR `{tool}` directory-vs-file path mismatch"
                root_cause = f"`{tool}` received a directory path instead of file path; consider auto-fallback or sharper schema hint."
            else:
                title = f"TIR tool failure in `{tool}`"
                root_cause = f"Recurring TIR hop error in `{tool}`: {scrub_text(summary, 180)}"
            record_proposal(
                suggested_layer=layer,
                title=title,
                root_cause=root_cause,
                signature=sig,
                sample_trace={
                    "trace_id": tid,
                    "tool": tool,
                    "summary": scrub_text(summary, 220),
                    "prompt_preview": scrub_text(prompt, 160),
                },
                source_signal="tir_hop_error",
            )

        if "tir_bypass_burst" in tags:
            record_proposal(
                suggested_layer="modesty_harness",
                title="TIR bypass burst (high client tool fan-out with 0 TIR hops)",
                root_cause=(
                    "Agent executed >=8 client tool calls without engaging Basalt TIR-Kernel; "
                    "verify TIR routing prompts and eligible read-only tool delegation."
                ),
                signature="tir_bypass_burst_zero_hops",
                sample_trace={
                    "trace_id": tid,
                    "client_tool_calls": client_tools,
                    "prompt_preview": scrub_text(prompt, 180),
                },
                source_signal="tir_bypass_burst",
            )

        if kv_rollbacks >= 2 or "kv_rollback_spike" in tags:
            record_proposal(
                suggested_layer="kv_memory",
                title="KV rollback spike during tool/TIR execution",
                root_cause=(
                    "Repeated KV rollbacks (>=2 per turn) indicate avoidable dead-end tool calls "
                    "or missing upfront schema/path validation."
                ),
                signature="kv_rollback_spike",
                sample_trace={
                    "trace_id": tid,
                    "kv_rollbacks": kv_rollbacks,
                    "kv_tokens_reclaimed": int(trace.get("kv_tokens_reclaimed") or 0),
                    "prompt_preview": scrub_text(prompt, 180),
                },
                source_signal="kv_rollback_spike",
            )

        # --- Queue 2: Model RLVR Frontier Queue ---
        # Require tool-call object shape ("name" + "args") so normal code/JSON mentioning "args" isn't misclassified
        has_args_bleed = bool(
            re.search(r'"name"\s*:\s*"[^"]+"\s*,\s*"args"\s*:\s*\{', response)
            or re.search(r'"args"\s*:\s*\{[^{}]*\}\s*,\s*"name"\s*:\s*"[^"]+"', response)
        ) and not bool(re.search(r'"arguments"\s*:', response))
        frontier_signal: str | None = None
        priority = 1
        if feedback in ("bad", "down", "negative", "thumbs_down", "0"):
            frontier_signal = "feedback_bad"
            priority = 5
        elif user_corrected:
            frontier_signal = "user_corrected"
            priority = 5
        elif outcome_status == "failed":
            frontier_signal = "turn_failed"
            priority = 4
        elif has_args_bleed:
            frontier_signal = "schema_bleed"
            priority = 4
        elif "tir_error_retry" in tags:
            frontier_signal = "tir_error_retry"
            priority = 3
        elif "tir_bypass_burst" in tags:
            frontier_signal = "tir_bypass_burst"
            priority = 2
        elif "kv_rollback_spike" in tags:
            frontier_signal = "kv_rollback_spike"
            priority = 2
        elif verified_diff and (client_tools >= 4 or len(tir_hops) >= 2):
            frontier_signal = "verified_diff_trajectory"
            priority = 1

        if frontier_signal is not None:
            domain = "bfcl_schema" if frontier_signal == "schema_bleed" else infer_domain(prompt, response, tir_hops)
            row_id = f"fr_{hashlib.sha256(tid.encode('utf-8')).hexdigest()[:12]}"
            frontier_entry: dict[str, Any] = {
                "id": row_id,
                "trace_id": tid,
                "session_id": str(trace.get("session_id") or ""),
                "model": model_name,
                "domain": domain,
                "signal": frontier_signal,
                "outcome_status": outcome_status,
                "prompt_preview": scrub_text(prompt, 240),
                "response_preview": scrub_text(response, 240),
                "has_full_trajectory": bool(trace.get("has_full_trajectory")),
                "included": True,
                "anomaly_tags": tags,
                "decode_tok_s": round(decode_tok_s, 2),
                "priority_score": priority,
                "ts": str(trace.get("ts") or ""),
            }
            if isinstance(trace.get("messages"), list) and trace["messages"]:
                frontier_entry["messages"] = trace["messages"]
            frontier_rows[row_id] = frontier_entry

    # 1. Ingest --input JSONL (if provided) and rsi.db
    if input_jsonl is not None:
        for tr in iter_jsonl_traces(input_jsonl, policy=policy):
            ingest_trace(tr)
    for tr in iter_rsi_db_traces(rsi_db):
        ingest_trace(tr)

    # 2. Ingest audit.db failures (Queue 1 — tool_policy / modesty_harness)
    audit_failures_scanned = 0
    for rec in iter_audit_failures(audit_db):
        audit_failures_scanned += 1
        summary = str(rec.get("summary") or "")
        output_preview = str(rec.get("output_preview") or "")
        if is_pii_or_blocked_scope(policy, texts=[summary, output_preview]):
            skipped_pii_rows += 1
            continue
        kind = str(rec.get("kind") or "unknown")
        decision = str(rec.get("decision") or "")
        if not is_actionable_harness_audit_failure(kind, decision, summary, output_preview):
            continue
        layer = "tool_policy" if decision == "denied" else "modesty_harness"
        sig = normalize_error_signature(f"audit:{kind}:{decision}:{output_preview or summary}")
        record_proposal(
            suggested_layer=layer,
            title=f"Audit {decision or 'failure'} in `{kind}`",
            root_cause=f"Repeated audit log `{kind}` ({decision}, ok={rec.get('ok')}): {scrub_text(output_preview or summary, 180)}",
            signature=sig,
            sample_trace={
                "audit_id": str(rec.get("id") or ""),
                "kind": kind,
                "decision": decision,
                "summary": scrub_text(summary, 180),
                "output_preview": scrub_text(output_preview, 180),
            },
            source_signal=f"audit_{decision or 'error'}",
        )

    # 3. Ingest dream-journal.md events (Queue 1)
    dream_events = parse_dream_journal(dream_journal)
    for ev in dream_events:
        detail = ev["detail"]
        if is_pii_or_blocked_scope(policy, texts=[detail]):
            skipped_pii_rows += 1
            continue
        kind = ev["kind"]
        if kind == "tir_error":
            layer = "tir_kernel"
            sig = normalize_error_signature(f"dream:{detail}")
            record_proposal(
                suggested_layer=layer,
                title=f"Dream-journal TIR error pattern",
                root_cause=f"Dream journal captured repeated TIR error: {scrub_text(detail, 180)}",
                signature=sig,
                sample_trace={"source": "dream-journal.md", "kind": kind, "detail": scrub_text(detail, 200)},
                source_signal="dream_tir_error",
            )
        elif kind == "kv_rollback":
            record_proposal(
                suggested_layer="kv_memory",
                title="KV rollback spike during tool/TIR execution",
                root_cause="Repeated KV rollbacks observed across turns and dream journal.",
                signature="kv_rollback_spike",
                sample_trace={"source": "dream-journal.md", "kind": kind, "detail": scrub_text(detail, 200)},
                source_signal="dream_kv_rollback",
            )

    # 4. Ingest Melange counterfactual forks (Queue 2, skipping encrypted/PII)
    melange_pairs, skipped_encrypted_melange = iter_melange_counterfactuals(melange_dir, policy)
    for pair in melange_pairs:
        frontier_rows[pair["id"]] = pair

    # Load existing proposal statuses so dismissed/applied entries do not consume top-25 pending slots
    proposals_dir = out_dir / "proposals"
    existing_status: dict[str, tuple[str, str | None]] = {}
    if proposals_dir.is_dir():
        for p_file in proposals_dir.glob("prop_*.json"):
            try:
                ex = json.loads(p_file.read_text(encoding="utf-8"))
                if isinstance(ex, dict) and isinstance(ex.get("id"), str):
                    existing_status[ex["id"]] = (
                        str(ex.get("status") or "pending"),
                        str(ex.get("created_at")) if ex.get("created_at") else None,
                    )
            except Exception:
                pass

    active_proposals: list[dict[str, Any]] = []
    for prop in proposal_buckets.values():
        prev = existing_status.get(prop["id"])
        if prev is not None:
            st, created_at = prev
            if st in ("dismissed", "applied"):
                continue
            if st == "approved":
                prop["status"] = "approved"
            if created_at:
                prop["created_at"] = created_at
        active_proposals.append(prop)

    # Rank deterministically by signal_count then recency then id; keep top 25 active proposals
    proposals = sorted(
        active_proposals,
        key=lambda p: (-int(p["signal_count"]), -float(p.get("last_seen_ts", 0.0)), p["id"]),
    )[:25]

    frontier_list = sorted(
        frontier_rows.values(),
        key=lambda r: (-int(r.get("priority_score", 1)), r["id"]),
    )

    # Build Queue 3: Speculative Drafter Queue over rolling window (7d / last 200 turns)
    # Prevents historical slow turns from latching needs_bng_refresh=True forever.
    recent_records = [r for r in decode_records if r[0] >= drafter_window_cutoff]
    if not recent_records and decode_records:
        # Fallback to most recent turns if all trace timestamps are older than the rolling window
        recent_records = list(decode_records)
    recent_records.sort(key=lambda r: r[0], reverse=True)
    recent_records = recent_records[:DRAFTER_WINDOW_MAX_TURNS]

    decode_speeds = [r[1] for r in recent_records]
    low_speed_turns = sum(1 for r in recent_records if r[5])
    low_speed_samples = [
        {
            "trace_id": r[3],
            "model": r[2],
            "decode_tok_s": round(r[1], 2),
            "prompt_preview": scrub_text(r[4], 120),
            "ts": r[6],
        }
        for r in recent_records
        if r[5]
    ][:8]

    # Per-model EWMA (oldest -> newest within rolling window)
    model_ewma: dict[str, float] = {}
    for _ts, spd, mdl, *_rest in reversed(recent_records):
        if mdl not in model_ewma:
            model_ewma[mdl] = spd
        else:
            model_ewma[mdl] = DRAFTER_EWMA_ALPHA * spd + (1.0 - DRAFTER_EWMA_ALPHA) * model_ewma[mdl]
    model_ewma_rounded = {k: round(v, 2) for k, v in sorted(model_ewma.items())}

    total_scored = len(decode_speeds)
    avg_tok_s = round(sum(decode_speeds) / total_scored, 2) if total_scored else 0.0
    median_tok_s = round(statistics.median(decode_speeds), 2) if total_scored else 0.0
    sorted_speeds = sorted(decode_speeds)
    p10_tok_s = round(_percentile_linear(sorted_speeds, 0.10), 2) if total_scored else 0.0
    low_speed_ratio = round(low_speed_turns / total_scored, 4) if total_scored else 0.0

    reasons: list[str] = []
    if total_scored == 0:
        needs_bng_refresh = False
        reason = "No turns with measured decode_tok_s available yet."
    else:
        if low_speed_turns >= DRAFTER_MIN_LOW_TURNS:
            reasons.append(f"{low_speed_turns} recent local turns fell below model TPS floor")
        if low_speed_ratio >= DRAFTER_LOW_RATIO_THRESHOLD and low_speed_turns >= 2:
            reasons.append(f"{low_speed_ratio * 100:.1f}% of recent turns are low-speed")
        if total_scored >= 3 and avg_tok_s < DRAFTER_AVG_TOK_S_THRESHOLD:
            reasons.append(f"recent mean decode speed {avg_tok_s:.1f} tok/s < {DRAFTER_AVG_TOK_S_THRESHOLD:.0f} tok/s target")
        needs_bng_refresh = len(reasons) > 0
        reason = (
            "Refresh recommended: " + "; ".join(reasons) + "."
            if needs_bng_refresh
            else f"Healthy decode speed (avg {avg_tok_s:.1f} tok/s, median {median_tok_s:.1f} tok/s, low-speed {low_speed_turns}/{total_scored} in rolling window)."
        )

    drafter_queue = {
        "updated_at": now_iso,
        "window_days": DRAFTER_WINDOW_DAYS,
        "window_max_turns": DRAFTER_WINDOW_MAX_TURNS,
        "avg_tok_s": avg_tok_s,
        "median_tok_s": median_tok_s,
        "p10_tok_s": p10_tok_s,
        "per_model_ewma_tok_s": model_ewma_rounded,
        "total_scored_turns": total_scored,
        "low_speed_turns": low_speed_turns,
        "low_speed_ratio": low_speed_ratio,
        "threshold_tok_s": LOW_DECODE_THRESHOLD_TOK_S,
        "needs_bng_refresh": needs_bng_refresh,
        "reason": reason,
        "sample_low_speed_traces": low_speed_samples,
    }

    # Write outputs unless --dry-run
    frontier_path = out_dir / "rsi_frontier_queue.jsonl"
    drafter_path = out_dir / "drafter_queue.json"
    written_files: list[str] = []

    if not dry_run:
        proposals_dir.mkdir(parents=True, exist_ok=True)
        for prop in proposals:
            p_path = proposals_dir / f"{prop['id']}.json"
            # Preserve existing user approval/dismissal decision if file already exists
            if p_path.exists():
                try:
                    existing = json.loads(p_path.read_text(encoding="utf-8"))
                    if isinstance(existing, dict) and existing.get("status") in ("approved", "dismissed", "applied"):
                        prop["status"] = existing["status"]
                    if isinstance(existing, dict) and existing.get("created_at"):
                        prop["created_at"] = existing["created_at"]
                except Exception:
                    pass
            prop.setdefault("created_at", now_iso)
            atomic_write_text(p_path, json.dumps(prop, indent=2) + "\n")
            written_files.append(str(p_path))

        prune_stale_proposals(proposals_dir, max_age_days=14, max_files=50)

        frontier_lines = "".join(json.dumps(r, ensure_ascii=False) + "\n" for r in frontier_list)
        atomic_write_text(frontier_path, frontier_lines)
        written_files.append(str(frontier_path))

        atomic_write_text(drafter_path, json.dumps(drafter_queue, indent=2) + "\n")
        written_files.append(str(drafter_path))

    signal_breakdown = Counter(r["signal"] for r in frontier_list)
    domain_breakdown = Counter(r["domain"] for r in frontier_list)
    layer_breakdown = Counter(p["suggested_layer"] for p in proposals)

    return {
        "dry_run": dry_run,
        "timestamp": now_iso,
        "inputs": {
            "jsonl": str(input_jsonl) if input_jsonl else None,
            "rsi_db": str(rsi_db),
            "audit_db": str(audit_db),
            "dream_journal": str(dream_journal),
            "melange_dir": str(melange_dir),
            "scopes_toml": str(scopes_toml),
        },
        "scanned": {
            "traces": total_traces_scanned,
            "audit_failures": audit_failures_scanned,
            "dream_events": len(dream_events),
            "melange_counterfactuals": len(melange_pairs),
            "skipped_pii_rows": skipped_pii_rows,
            "skipped_encrypted_melange": skipped_encrypted_melange,
        },
        "queues": {
            "harness_proposals": {
                "count": len(proposals),
                "by_layer": dict(layer_breakdown),
                "top": [
                    {
                        "id": p["id"],
                        "title": p["title"],
                        "suggested_layer": p["suggested_layer"],
                        "signal_count": p["signal_count"],
                        "status": p["status"],
                    }
                    for p in proposals[:5]
                ],
                "target_dir": str(proposals_dir),
            },
            "rlvr_frontier": {
                "count": len(frontier_list),
                "by_signal": dict(signal_breakdown),
                "by_domain": dict(domain_breakdown),
                "target_path": str(frontier_path),
            },
            "speculative_drafter": {
                "avg_tok_s": drafter_queue["avg_tok_s"],
                "low_speed_turns": drafter_queue["low_speed_turns"],
                "total_scored_turns": drafter_queue["total_scored_turns"],
                "needs_bng_refresh": drafter_queue["needs_bng_refresh"],
                "reason": drafter_queue["reason"],
                "target_path": str(drafter_path),
            },
        },
        "written_files_count": len(written_files),
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Pillar 4 — Modesty Co-Evolution Router")
    ap.add_argument("--input", type=Path, default=None, help="Optional RSI JSONL export path")
    ap.add_argument("--rsi-db", type=Path, default=DEFAULT_RSI_DB, help="Path to Modesty rsi.db")
    ap.add_argument("--audit-db", type=Path, default=DEFAULT_AUDIT_DB, help="Path to Modesty audit.db")
    ap.add_argument("--dream-journal", type=Path, default=DEFAULT_DREAM_JOURNAL, help="Path to dream-journal.md")
    ap.add_argument("--melange-dir", type=Path, default=DEFAULT_MELANGE_DIR, help="Path to ~/.modesty/melange")
    ap.add_argument("--scopes-toml", type=Path, default=DEFAULT_SCOPES_TOML, help="Path to ~/.modesty/scopes.toml")
    ap.add_argument("--out-dir", type=Path, default=DEFAULT_MODESTY_DIR, help="Output base directory (default ~/.modesty)")
    ap.add_argument("--dry-run", action="store_true", help="Classify and report without writing queue files")
    ap.add_argument("--json", action="store_true", help="Print JSON summary to stdout")
    args = ap.parse_args(argv)

    summary = route_coevolution(
        input_jsonl=args.input,
        rsi_db=args.rsi_db,
        audit_db=args.audit_db,
        dream_journal=args.dream_journal,
        melange_dir=args.melange_dir,
        scopes_toml=args.scopes_toml,
        out_dir=args.out_dir,
        dry_run=args.dry_run,
    )

    if args.json:
        print(json.dumps(summary, indent=2))
    else:
        mode = "DRY-RUN" if summary["dry_run"] else "APPLIED"
        sc = summary["scanned"]
        q = summary["queues"]
        print(f"[coevolution-router] mode={mode} traces={sc['traces']} audit_failures={sc['audit_failures']} "
              f"dream_events={sc['dream_events']} melange_pairs={sc['melange_counterfactuals']} "
              f"skipped_pii={sc['skipped_pii_rows']} skipped_enc_melange={sc['skipped_encrypted_melange']}")
        print(f"  1. Harness/TIR Queue : {q['harness_proposals']['count']} proposals -> {q['harness_proposals']['target_dir']}")
        for item in q["harness_proposals"]["top"]:
            print(f"     - {item['id']} [{item['suggested_layer']}] x{item['signal_count']}: {item['title']}")
        print(f"  2. RLVR Frontier     : {q['rlvr_frontier']['count']} rows ({q['rlvr_frontier']['by_signal']}) -> {q['rlvr_frontier']['target_path']}")
        dr = q["speculative_drafter"]
        print(f"  3. Speculative Draft : avg={dr['avg_tok_s']} tok/s, low_speed={dr['low_speed_turns']}/{dr['total_scored_turns']}, "
              f"needs_bng_refresh={dr['needs_bng_refresh']} ({dr['reason']})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
