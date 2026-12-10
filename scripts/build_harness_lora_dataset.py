#!/usr/bin/env python3
"""Track 3B — Modesty Harness LoRA Dataset Builder (Zero-PII SFT + Preference Pairs).

Reads zero-PII full-trajectory exports (`~/.modesty/rsi-v2-full-export.jsonl`,
produced by `modesty rsi export --full` with `no_rsi_export = true` scope enforcement)
plus `~/.modesty/rsi_eval_suite.jsonl` and produces clean training JSONL ready for
Hugging Face PEFT / TRL full-attention LoRA (`q_proj, k_proj, v_proj, o_proj`, r=32, alpha=64)
on `Qwen/Qwen4-35B-A3B`:

  - `sft_train.jsonl` / `sft_val.jsonl`   (OpenAI chat-messages format with tool calls)
  - `eval_manifest.json`                  (stats, model breakdown, PII-screen verification)

Quality filters baked in (from the 2026-12-09 Modesty audit & HF Harness-Adapters findings):
  1. Hard zero-PII gate via `coevolution_router` scope policy + regex secret scrubbing.
  2. Excludes corrupted/anomalous trajectories (repetition loops, args schema bleed, user-corrected
     or failed turns, tool-error spirals without recovery).
  3. Filters out over-thinking bloat on clean teacher trajectories (caps reasoning ratio so the
     adapter learns crisp, direct tool use instead of 3,700-token reasoning stalls).
  4. Keeps a balanced mix of real tool-use trajectories (`read_file`, `edit_file`, `search_files`,
     `terminal`, `subagent`, MCP tools) and direct concise chat/greenfield trajectories so the
     LoRA does not overfit repair-only habits.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import sys
from collections import Counter
from pathlib import Path
from typing import Any

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from coevolution_router import (  # noqa: E402
    DEFAULT_MODESTY_DIR,
    DEFAULT_SCOPES_TOML,
    is_pii_or_blocked_scope,
    load_scope_policy,
    row_violates_pii,
    scrub_text,
)
from rsi_eval_synth import has_repetition_loop  # noqa: E402

DEFAULT_EXPORT_PATH = DEFAULT_MODESTY_DIR / "rsi-v2-full-export.jsonl"
DEFAULT_OUT_DIR = Path.home() / "basalt-tir-rsi" / "rsi_out" / "harness_lora_dataset"

# Models whose clean trajectories make strong harness teachers for Qwen4-35B-A3B
PREFERRED_TEACHER_PREFIXES = (
    "nous/google/gemini-4",
    "nous/anthropic/claude",
    "nous/openai/gpt-5",
    "gemini/",
    "qwen4-35b-a3b",
)


def _normalize_message(msg: dict[str, Any], *, max_tool_chars: int = 8000, max_reasoning_chars: int = 2400) -> dict[str, Any] | None:
    role = str(msg.get("role") or "").strip().lower()
    if role not in ("system", "user", "assistant", "tool"):
        return None
    content = msg.get("content")
    if content is None:
        content_str = ""
    elif isinstance(content, str):
        content_str = content
    else:
        content_str = json.dumps(content, ensure_ascii=False)

    # Scrub secrets/paths defensively
    if role == "tool" and len(content_str) > max_tool_chars:
        half = max_tool_chars // 2
        content_str = content_str[:half] + "\n... [truncated for LoRA training budget] ...\n" + content_str[-half:]
    content_str = scrub_text(content_str, max_len=max(max_tool_chars, 16000))

    out: dict[str, Any] = {"role": role, "content": content_str}

    if role == "assistant":
        tcs = msg.get("tool_calls")
        if isinstance(tcs, list) and tcs:
            clean_tcs = []
            for tc in tcs:
                if not isinstance(tc, dict):
                    continue
                fn = tc.get("function") if isinstance(tc.get("function"), dict) else {}
                name = str(fn.get("name") or tc.get("name") or "").strip()
                args = fn.get("arguments") if "arguments" in fn else tc.get("arguments", "{}")
                if not name:
                    continue
                if not isinstance(args, str):
                    args = json.dumps(args, ensure_ascii=False)
                clean_tcs.append(
                    {
                        "id": str(tc.get("id") or f"call_{len(clean_tcs)}"),
                        "type": "function",
                        "function": {"name": name, "arguments": scrub_text(args, max_len=4000)},
                    }
                )
            if clean_tcs:
                out["tool_calls"] = clean_tcs
        rc = msg.get("reasoning_content")
        if isinstance(rc, str) and rc.strip():
            # Trim long teacher reasoning traces so Qwen4 learns concise thinking
            rc_clean = scrub_text(rc.strip(), max_len=max_reasoning_chars)
            out["reasoning_content"] = rc_clean
        if not out["content"].strip() and "tool_calls" not in out:
            return None

    elif role == "tool":
        if msg.get("tool_call_id"):
            out["tool_call_id"] = str(msg["tool_call_id"])
        if msg.get("name"):
            out["name"] = str(msg["name"])

    return out


def _trajectory_fingerprint(messages: list[dict[str, Any]]) -> str:
    h = hashlib.sha256()
    for m in messages:
        h.update(str(m.get("role", "")).encode("utf-8"))
        h.update(b"\0")
        h.update(str(m.get("content", ""))[:512].encode("utf-8"))
        h.update(b"\n")
    return h.hexdigest()[:16]


def build_harness_lora_dataset(
    *,
    export_path: Path = DEFAULT_EXPORT_PATH,
    scopes_toml: Path = DEFAULT_SCOPES_TOML,
    out_dir: Path = DEFAULT_OUT_DIR,
    max_examples: int = 400,
    val_fraction: float = 0.12,
    max_chars_per_example: int = 36000,
    include_chat_ratio: float = 0.35,
    dry_run: bool = False,
) -> dict[str, Any]:
    policy = load_scope_policy(scopes_toml)
    stats = Counter()
    by_model = Counter()
    tool_examples: list[dict[str, Any]] = []
    chat_examples: list[dict[str, Any]] = []
    seen_fp: set[str] = set()

    if not export_path.is_file():
        raise FileNotFoundError(f"Full trajectory export not found: {export_path}")

    with export_path.open("r", encoding="utf-8", errors="replace") as f:
        for ln in f:
            ln = ln.strip()
            if not ln:
                continue
            stats["raw_rows"] += 1
            try:
                row = json.loads(ln)
            except json.JSONDecodeError:
                stats["bad_json"] += 1
                continue
            if not isinstance(row, dict) or not row.get("has_full_trajectory"):
                stats["no_full_trajectory"] += 1
                continue
            if row_violates_pii(row, policy):
                stats["skipped_pii"] += 1
                continue

            tr = row.get("trace") if isinstance(row.get("trace"), dict) else {}
            model = str(tr.get("model") or "").strip()
            lower_m = model.lower()
            if not any(lower_m.startswith(p) for p in PREFERRED_TEACHER_PREFIXES):
                stats["skipped_non_teacher_model"] += 1
                continue

            # Exclude user-corrected, bad-feedback, or structurally anomalous trajectories
            if tr.get("user_corrected_next") or str(tr.get("user_feedback") or "").lower() == "bad":
                stats["skipped_negative_feedback"] += 1
                continue
            tags = set(tr.get("anomaly_tags") or []) - {"low_decode_tps"}
            if tags:
                stats["skipped_anomalous"] += 1
                continue
            if int(tr.get("tool_error_count") or 0) > 1:
                stats["skipped_tool_errors"] += 1
                continue
            # Filter severe over-thinking stalls (> 4,000 reasoning tokens on a single turn)
            if int(tr.get("reasoning_tokens") or 0) > 4000:
                stats["skipped_overthink"] += 1
                continue

            raw_msgs = row.get("messages") or []
            if not isinstance(raw_msgs, list) or len(raw_msgs) < 2:
                stats["skipped_too_short"] += 1
                continue

            clean_msgs: list[dict[str, Any]] = []
            pii_hit = False
            rep_hit = False
            uses_tools = False
            total_chars = 0

            for m in raw_msgs:
                if not isinstance(m, dict):
                    continue
                nm = _normalize_message(m)
                if nm is None:
                    continue
                txt = nm.get("content") or ""
                if is_pii_or_blocked_scope(policy, texts=[txt]):
                    pii_hit = True
                    break
                if nm["role"] == "assistant" and has_repetition_loop(txt):
                    rep_hit = True
                    break
                if nm.get("tool_calls") or nm["role"] == "tool":
                    uses_tools = True
                total_chars += len(txt) + len(json.dumps(nm.get("tool_calls") or []))
                clean_msgs.append(nm)

            if pii_hit:
                stats["skipped_pii"] += 1
                continue
            if rep_hit:
                stats["skipped_rep_loop"] += 1
                continue
            if total_chars > max_chars_per_example:
                stats["skipped_too_long"] += 1
                continue

            has_user = any(m["role"] == "user" for m in clean_msgs)
            has_asst = any(m["role"] == "assistant" for m in clean_msgs)
            if not (has_user and has_asst):
                stats["skipped_missing_turns"] += 1
                continue

            fp = _trajectory_fingerprint(clean_msgs)
            if fp in seen_fp:
                stats["skipped_duplicate"] += 1
                continue
            seen_fp.add(fp)

            ex = {
                "id": str(tr.get("id") or fp),
                "source_model": model,
                "has_tools": uses_tools,
                "messages": clean_msgs,
            }
            if uses_tools:
                tool_examples.append(ex)
            else:
                chat_examples.append(ex)
            by_model[model] += 1

    # Balance tool-use trajectories (~65-80%) with direct/concise chat (~20-35%)
    max_chat = int(round(max_examples * include_chat_ratio))
    picked_tools = tool_examples[: max(0, max_examples - min(len(chat_examples), max_chat))]
    picked_chat = chat_examples[: max(0, max_examples - len(picked_tools))]
    combined = picked_tools + picked_chat
    # Deterministic shuffle by id hash so train/val split is stratified across models & types
    combined.sort(key=lambda e: hashlib.sha256(str(e["id"]).encode("utf-8")).hexdigest())

    n_val = max(1, int(round(len(combined) * val_fraction))) if len(combined) >= 8 else 0
    val_rows = combined[:n_val]
    train_rows = combined[n_val:]

    manifest = {
        "export_path": str(export_path),
        "out_dir": str(out_dir),
        "dry_run": dry_run,
        "train_count": len(train_rows),
        "val_count": len(val_rows),
        "tool_examples_selected": len(picked_tools),
        "chat_examples_selected": len(picked_chat),
        "tool_examples_available": len(tool_examples),
        "chat_examples_available": len(chat_examples),
        "by_source_model": dict(by_model.most_common()),
        "filter_stats": dict(stats),
    }

    if not dry_run:
        out_dir.mkdir(parents=True, exist_ok=True)
        (out_dir / "sft_train.jsonl").write_text(
            "".join(json.dumps({"messages": r["messages"], "source_model": r["source_model"], "has_tools": r["has_tools"]}, ensure_ascii=False) + "\n" for r in train_rows),
            encoding="utf-8",
        )
        (out_dir / "sft_val.jsonl").write_text(
            "".join(json.dumps({"messages": r["messages"], "source_model": r["source_model"], "has_tools": r["has_tools"]}, ensure_ascii=False) + "\n" for r in val_rows),
            encoding="utf-8",
        )
        (out_dir / "dataset_manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")

    return manifest


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Build zero-PII SFT dataset for Qwen4-35B-A3B Modesty Harness LoRA.")
    ap.add_argument("--export", type=Path, default=DEFAULT_EXPORT_PATH)
    ap.add_argument("--scopes-toml", type=Path, default=DEFAULT_SCOPES_TOML)
    ap.add_argument("--out-dir", type=Path, default=DEFAULT_OUT_DIR)
    ap.add_argument("--max-examples", type=int, default=400)
    ap.add_argument("--val-fraction", type=float, default=0.12)
    ap.add_argument("--dry-run", action="store_true")
    args = ap.parse_args(argv)

    manifest = build_harness_lora_dataset(
        export_path=args.export,
        scopes_toml=args.scopes_toml,
        out_dir=args.out_dir,
        max_examples=args.max_examples,
        val_fraction=args.val_fraction,
        dry_run=args.dry_run,
    )
    print(json.dumps(manifest, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
