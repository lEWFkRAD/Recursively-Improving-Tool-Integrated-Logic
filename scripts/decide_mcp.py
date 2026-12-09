#!/usr/bin/env python3
"""Zero-dependency MCP stdio bridge to the local Qwen4 decision adapter.

Exposes one read-only tool, `decide`, wrapping the Jev-style decision
adapter at http://127.0.0.1:8015/v1/decide (choice / score / yes-no with
calibrated confidence). An ABSTAIN from the adapter is a normal tool
result, never an error and never converted into a guess.

NOT enabled in the live gateway: this file is only the plugin. Enabling
takes a manifest under ~/.modesty/plugins/ plus a gateway restart
(see the build report, 2026-12-08).
"""
from __future__ import annotations

import json
import os
import sys
import urllib.error
import urllib.request
from typing import Any

ADAPTER_URL = os.environ.get(
    "DECIDE_ADAPTER_URL", "http://127.0.0.1:8015"
).rstrip("/")
# The adapter's own end-to-end deadline is 20s; allow a small margin so a
# busy-engine ABSTAIN(engine_busy) comes back as a normal result instead
# of the plugin timing out first. Hard cap: 25s, so a call never hangs.
HTTP_TIMEOUT_SECS = 25.0
MAX_HTTP_BYTES = 2 * 1024 * 1024

TOOLS: list[dict[str, Any]] = [
    {
        "name": "decide",
        "description": (
            "Ask the local Qwen4 decision adapter (Jev-style typed decisions) "
            "for one calibrated decision and use its answer instead of "
            "guessing. kind='choice': pick one of the given candidates. "
            "kind='yesno': answer a yes/no question. kind='score': produce "
            "a number inside the given range. Returns the decision with its "
            "calibrated confidence, or ABSTAIN with a reason when the "
            "adapter is not confident enough -- an abstention is a real "
            "answer: fall back to your own reasoning or ask the user, do "
            "not treat the top candidate as decided."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "decision_type": {
                    "type": "string",
                    "description": (
                        "Caller-chosen label for this class of decision, "
                        "e.g. 'modesty:turn-route'. Recorded on the "
                        "DecisionRecord. Default 'unspecified'."
                    ),
                },
                "kind": {
                    "type": "string",
                    "enum": ["choice", "score", "yesno"],
                    "description": "Decision kind: choice, score, or yesno.",
                },
                "prompt": {
                    "type": "string",
                    "description": (
                        "The question or decision prompt, with any context "
                        "the decision needs inlined in the text."
                    ),
                },
                "candidates": {
                    "type": "array",
                    "description": (
                        "Required for kind='choice': at least 2 candidates, "
                        "each {label, id?}. Ids default to A, B, C, ..."
                    ),
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": {"type": "string"},
                            "label": {"type": "string"},
                        },
                        "required": ["label"],
                        "additionalProperties": False,
                    },
                },
                "range": {
                    "type": "object",
                    "description": (
                        "Required for kind='score': numeric range "
                        "{min, max} with min < max."
                    ),
                    "properties": {
                        "min": {"type": "number"},
                        "max": {"type": "number"},
                    },
                    "required": ["min", "max"],
                    "additionalProperties": False,
                },
                "tolerance": {
                    "type": "number",
                    "description": (
                        "Optional for kind='score': absolute agreement band "
                        "around the sample median (default 5% of range)."
                    ),
                },
                "evidence_refs": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": (
                        "Optional opaque evidence references, recorded on "
                        "the DecisionRecord."
                    ),
                },
            },
            "required": ["kind", "prompt"],
            "additionalProperties": False,
        },
        "annotations": {
            "readOnlyHint": True,
            "destructiveHint": False,
        },
    },
]

_LETTERS = "ABCDEFGHIJKLMNOPQRSTUVWXYZ"


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args: Any, **kwargs: Any) -> None:
        return None


_OPENER = urllib.request.build_opener(_NoRedirect)


def _build_payload(args: dict[str, Any]) -> dict[str, Any]:
    kind = str(args.get("kind", "")).strip()
    if kind not in ("choice", "score", "yesno"):
        raise ValueError("kind must be one of: choice, score, yesno")
    prompt = str(args.get("prompt", "")).strip()
    if not prompt:
        raise ValueError("prompt is required")
    payload: dict[str, Any] = {
        "decision_type": str(args.get("decision_type") or "unspecified"),
        "kind": kind,
        "prompt": prompt,
    }
    refs = args.get("evidence_refs")
    if refs:
        if not isinstance(refs, list):
            raise ValueError("evidence_refs must be an array of strings")
        payload["evidence_refs"] = [str(r) for r in refs]
    if kind == "choice":
        raw = args.get("candidates")
        if not isinstance(raw, list) or len(raw) < 2:
            raise ValueError("kind='choice' requires at least 2 candidates")
        candidates = []
        seen: set[str] = set()
        for idx, item in enumerate(raw):
            if not isinstance(item, dict) or not str(item.get("label", "")).strip():
                raise ValueError("each candidate requires a label")
            cid = str(item.get("id") or _LETTERS[idx])
            if cid in seen:
                raise ValueError(f"duplicate candidate id: {cid}")
            seen.add(cid)
            candidates.append({"id": cid, "label": str(item["label"])})
        payload["candidates"] = candidates
    elif kind == "score":
        rng = args.get("range")
        if not isinstance(rng, dict):
            raise ValueError("kind='score' requires range {min, max}")
        lo, hi = rng.get("min"), rng.get("max")
        if not isinstance(lo, (int, float)) or not isinstance(hi, (int, float)):
            raise ValueError("range min/max must be numbers")
        if not lo < hi:
            raise ValueError("range min must be below max")
        payload["range"] = {"min": lo, "max": hi}
        tol = args.get("tolerance")
        if tol is not None:
            if not isinstance(tol, (int, float)) or tol < 0:
                raise ValueError("tolerance must be a non-negative number")
            payload["tolerance"] = float(tol)
    return payload


def _post_decide(payload: dict[str, Any]) -> dict[str, Any]:
    data = json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(
        ADAPTER_URL + "/v1/decide",
        data=data,
        headers={"Content-Type": "application/json", "Accept": "application/json"},
        method="POST",
    )
    with _OPENER.open(req, timeout=HTTP_TIMEOUT_SECS) as resp:
        raw = resp.read(MAX_HTTP_BYTES).decode("utf-8", errors="replace")
    return json.loads(raw)


def _fmt_num(value: Any) -> str:
    if value is None:
        return "-"
    if isinstance(value, float):
        return f"{value:.2f}"
    return str(value)


def _render_record(rec: dict[str, Any]) -> str:
    kind = rec.get("kind", "?")
    outcome = rec.get("outcome") or {}
    status = outcome.get("status")
    candidates = rec.get("candidates") or []
    by_id = {c.get("id"): c for c in candidates}
    lines: list[str] = []
    if status == "decision":
        if kind == "score":
            lines.append(f"DECISION (score): {_fmt_num(outcome.get('value'))}")
        else:
            winner = by_id.get(outcome.get("winner_id")) or {}
            label = winner.get("label", outcome.get("winner_id", "?"))
            lines.append(f"DECISION ({kind}): {label}")
            lines.append(
                f"winner_id: {outcome.get('winner_id')} "
                f"(calibrated_confidence: "
                f"{_fmt_num(winner.get('calibrated_confidence'))}, "
                f"raw_score: {_fmt_num(winner.get('raw_score'))})"
            )
        if outcome.get("margin") is not None:
            lines.append(f"margin: {_fmt_num(outcome.get('margin'))}")
        for cand in candidates:
            if kind == "score":
                lines.append(
                    f"score value {_fmt_num(outcome.get('value'))}: "
                    f"agreement raw_score {_fmt_num(cand.get('raw_score'))}, "
                    f"calibrated_confidence "
                    f"{_fmt_num(cand.get('calibrated_confidence'))}"
                )
            elif cand.get("id") != outcome.get("winner_id"):
                lines.append(
                    f"  - {cand.get('id')} \"{cand.get('label')}\": "
                    f"calibrated {_fmt_num(cand.get('calibrated_confidence'))}, "
                    f"raw {_fmt_num(cand.get('raw_score'))}"
                    + (
                        f" ({cand.get('rejection_reason')})"
                        if cand.get("rejection_reason")
                        else ""
                    )
                )
    else:
        reason = outcome.get("abstain_reason") or "unknown"
        lines.append(f"ABSTAIN ({kind}): {reason}")
        top_id = outcome.get("top_candidate_id")
        if top_id and top_id in by_id:
            top = by_id[top_id]
            lines.append(
                f"top_candidate (NOT decided): {top_id} \"{top.get('label')}\" "
                f"calibrated {_fmt_num(top.get('calibrated_confidence'))}, "
                f"raw {_fmt_num(top.get('raw_score'))}"
            )
        lines.append(
            "The adapter did not reach a confident decision. Do not treat "
            "the top candidate as the answer; decide another way or ask."
        )
    samples = rec.get("samples") or {}
    drawn = samples.get("drawn")
    if drawn:
        samples_part = f"samples: {samples.get('valid', '?')}/{drawn} valid"
    else:
        # Logprob-scored records draw no vote samples.
        samples_part = f"raw_score_source: {rec.get('raw_score_source', '?')}"
    lines.append(
        f"decision_id: {rec.get('decision_id', '?')} | "
        f"decision_type: {rec.get('decision_type', 'unspecified')} | "
        f"calibration: {rec.get('calibration_version', '?')} | "
        f"{samples_part} | "
        f"latency_ms: {_fmt_num(rec.get('latency_ms'))}"
    )
    return "\n".join(lines)


def _call_tool(name: str, args: dict[str, Any]) -> str:
    if name != "decide":
        raise ValueError(f"Unknown tool: {name}")
    payload = _build_payload(args)
    try:
        record = _post_decide(payload)
    except urllib.error.HTTPError as err:
        detail = err.read(65536).decode("utf-8", errors="replace")[:500]
        return (
            f"DECIDE UNAVAILABLE: adapter returned HTTP {err.code}: {detail}\n"
            "Treat this as no decision; fall back to your own reasoning."
        )
    except Exception as exc:  # timeout, connection refused, bad JSON
        return (
            f"DECIDE UNAVAILABLE: {type(exc).__name__}: {exc}\n"
            "Treat this as no decision; fall back to your own reasoning."
        )
    return _render_record(record)


def _send(obj: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def main() -> None:
    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except Exception:
            continue

        msg_id = msg.get("id")
        method = msg.get("method")
        params = msg.get("params") or {}
        if msg_id is None:
            continue

        try:
            if method == "initialize":
                _send(
                    {
                        "jsonrpc": "2.0",
                        "id": msg_id,
                        "result": {
                            "protocolVersion": "2024-11-05",
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "modesty-decide", "version": "1.0.0"},
                        },
                    }
                )
            elif method == "tools/list":
                _send({"jsonrpc": "2.0", "id": msg_id, "result": {"tools": TOOLS}})
            elif method == "tools/call":
                tool_name = str(params.get("name", ""))
                tool_args = params.get("arguments") or {}
                out = _call_tool(tool_name, tool_args)
                _send(
                    {
                        "jsonrpc": "2.0",
                        "id": msg_id,
                        "result": {
                            "content": [{"type": "text", "text": out}]
                        },
                    }
                )
            else:
                _send(
                    {
                        "jsonrpc": "2.0",
                        "id": msg_id,
                        "error": {"code": -32601, "message": f"Method not found: {method}"},
                    }
                )
        except Exception as exc:
            _send(
                {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "error": {"code": -32000, "message": str(exc)},
                }
            )


if __name__ == "__main__":
    main()
