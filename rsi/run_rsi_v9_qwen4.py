#!/usr/bin/env python3
"""RSI-v9: Closed-Loop Frontier-Driven Surgical MoE Overlay RLVR for Qwen4-35B-A3B on Barbatos.

Upgrades over dead Inkling-2-Mini / Basalt-v0.6 RSI-v8:
  1. Targets production `qwen4-35b-a3b` on Barbatos (`:8012`) using zero-restart `BARBRSI2`
     surgical expert overlays (~20-80 MB) instead of repacking 35 GiB `.basalt` files.
  2. Works directly from `Qwen4-35B-A3B-Obliterated-NVFP4-q8coda.basalt` — dequantizing target
     experts (`512 x 2048` NVFP4/Q8_0) straight out of the `.basalt` container with NO separate
     BF16 `.safetensors` shards required.
  3. Actually trains on your real frontier failures: consumes `--dataset` full trajectories,
     `~/.modesty/rsi_frontier_queue.jsonl`, and `~/.modesty/rsi_eval_suite.jsonl` mixed with
     BFCL-v3 schema anchors to prevent forgetting.
  4. Runs antithetic low-rank NES / SPSA surgical expert updates directly against Barbatos's
     live shadow overlay routing (`X-Barbatos-Overlay: <tag>`) — zero inference downtime!
  5. Enforces a mandatory `scale=0.0` identity sanity check before accepting any candidate,
     structurally eliminating the Dec 3 baseline-mismatch bug forever.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import re
import struct
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

import numpy as np

HOME = Path.home()
MODESTY_DIR = HOME / ".modesty"
MODESTY_SCRIPTS_DIR = HOME / "modesty" / "scripts"
BARBATOS_SCRIPTS_DIR = HOME / "barbatos" / "scripts"

for _p in (MODESTY_SCRIPTS_DIR, BARBATOS_SCRIPTS_DIR):
    if str(_p) not in sys.path:
        sys.path.insert(0, str(_p))

import barbatos_rsi_bridge as bridge  # noqa: E402
from rsi_eval_synth import (  # noqa: E402
    DEFAULT_FRONTIER_PATH,
    DEFAULT_PROPOSALS_DIR,
    DEFAULT_SUITE_PATH,
    evaluate_suite_against_endpoint,
    grade_eval_case,
    synthesize_eval_suite,
)

DEFAULT_QWEN4_BASALT = HOME / "models" / "Qwen4-35B-A3B-Obliterated-NVFP4-q8coda.basalt"
DEFAULT_BARBATOS_URL = "http://127.0.0.1:8012"
DEFAULT_MODEL_ID = "qwen4-35b-a3b"
DEFAULT_TOKEN_FILE = HOME / "model-tests" / "basalt-inkling-20261121" / ".tir_kernel_token"
DEFAULT_BFCL_PATH = HOME / "recursive-self-improving-loopers" / "data" / "public_benchmarks" / "bfcl.jsonl"
DEFAULT_OUT_DIR = HOME / "basalt-tir-rsi" / "rsi_out" / "rsi_v9_qwen4"

# Default surgical specialist slots in deep Qwen4 coda + upper routing layers:
# 8 NVFP4 upper experts (L32..35, 2 per layer) + 8 Q8_0 coda experts (L36..39, 2 per layer, highest precision).
DEFAULT_TARGET_EXPERTS: list[tuple[int, int]] = [
    (32, 17),
    (32, 143),
    (33, 64),
    (33, 192),
    (34, 128),
    (34, 41),
    (35, 201),
    (35, 95),
    (36, 12),
    (36, 154),
    (37, 88),
    (37, 219),
    (38, 173),
    (38, 52),
    (39, 240),
    (39, 107),
]

# Exact E2M1 & UE4M3 LUTs mirroring barbatos-rsi/src/quant.rs
E2M1_POS = np.array([0.0, 0.5, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0], dtype=np.float32)
E2M1_LUT = np.concatenate([E2M1_POS, -E2M1_POS]).astype(np.float32)


def _build_ue4m3_lut() -> np.ndarray:
    lut = np.zeros(127, dtype=np.float32)
    for c in range(1, 127):
        e = (c >> 3) & 0xF
        m = c & 0x7
        if e == 0:
            lut[c] = m / 512.0
        else:
            lut[c] = (1.0 + m * 0.125) * (2.0 ** (e - 7))
    return lut


UE4M3_LUT = _build_ue4m3_lut()


def dequantize_q8_0_matrix(buf: bytes, n_elems: int) -> np.ndarray:
    """Exact NumPy dequantizer matching barbatos-rsi/src/quant.rs::dequantize_q8_0."""
    nb = n_elems // 32
    raw = np.frombuffer(buf, dtype=np.uint8).reshape(nb, 34)
    scales = np.frombuffer(raw[:, :2].tobytes(), dtype=np.float16).astype(np.float32).reshape(nb, 1)
    qs = raw[:, 2:].view(np.int8).astype(np.float32)
    return (qs * scales).reshape(n_elems)


def quantize_q8_0_matrix(arr: np.ndarray) -> bytes:
    """Exact NumPy quantizer matching barbatos-rsi/src/quant.rs::try_quantize_q8_0."""
    x = np.asarray(arr, dtype=np.float32).reshape(-1, 32)
    amax = np.max(np.abs(x), axis=1, keepdims=True)
    d = np.where(amax > 0.0, amax / 127.0, 0.0).astype(np.float32)
    d_f16 = d.astype(np.float16)
    d_eff = d_f16.astype(np.float32)
    inv = np.where(d_eff > 0.0, 1.0 / d_eff, 0.0)
    q = np.clip(np.rint(x * inv), -127, 127).astype(np.int8)
    out = np.empty((x.shape[0], 34), dtype=np.uint8)
    out[:, :2] = d_f16.view(np.uint8).reshape(-1, 2)
    out[:, 2:] = q.view(np.uint8)
    return out.tobytes()


def dequantize_nvfp4_matrix(buf: bytes, outer_scale: float, n_elems: int) -> np.ndarray:
    """Exact NumPy dequantizer matching barbatos-rsi/src/quant.rs::dequantize_nvfp4_matrix."""
    nb = n_elems // 64
    raw = np.frombuffer(buf, dtype=np.uint8).reshape(nb, 36)
    d_bytes = raw[:, :4]  # [nb, 4]
    mag = np.minimum(d_bytes & 0x7F, 126)
    sub_scales = UE4M3_LUT[mag] * np.float32(outer_scale)
    sub_scales = np.where((d_bytes & 0x7F) >= 127, 0.0, sub_scales)
    sub_scales = np.where((d_bytes & 0x80) != 0, -sub_scales, sub_scales)

    qs = raw[:, 4:].reshape(nb, 4, 8)
    lo = E2M1_LUT[qs & 0x0F]
    hi = E2M1_LUT[(qs >> 4) & 0x0F]
    vals = np.concatenate([lo, hi], axis=2)  # [nb, 4, 16]
    return (vals * sub_scales[:, :, None]).reshape(n_elems).astype(np.float32)


def quantize_nvfp4_matrix(arr: np.ndarray) -> tuple[bytes, float]:
    """Exact NumPy quantizer matching barbatos-rsi/src/quant.rs::try_quantize_nvfp4_matrix."""
    x = np.asarray(arr, dtype=np.float32).reshape(-1, 4, 16)
    nb = x.shape[0]
    global_amax = float(np.max(np.abs(x))) if x.size else 0.0
    if global_amax == 0.0:
        return bytes(nb * 36), 0.0
    outer_scale = global_amax / (6.0 * 448.0)
    sub_amax = np.max(np.abs(x), axis=2)  # [nb, 4]
    target_d = sub_amax / (6.0 * outer_scale)
    # Nearest UE4M3 code in 0..=126
    idx = np.searchsorted(UE4M3_LUT, target_d)
    idx = np.clip(idx, 0, 126)
    prev_idx = np.maximum(idx - 1, 0)
    choose_prev = np.abs(UE4M3_LUT[prev_idx] - target_d) < np.abs(UE4M3_LUT[idx] - target_d)
    d_code = np.where(choose_prev, prev_idx, idx).astype(np.uint8)
    eff_scale = (UE4M3_LUT[d_code] * np.float32(outer_scale))[:, :, None]  # [nb, 4, 1]
    normed = np.where(eff_scale > 0.0, x / np.where(eff_scale > 0.0, eff_scale, 1.0), 0.0)
    signs = (normed < 0.0).astype(np.uint8) << 3
    mags = np.abs(normed)
    # Nearest magnitude in E2M1_POS = [0, 0.5, 1, 1.5, 2, 3, 4, 6]
    # Midpoints: [0.25, 0.75, 1.25, 1.75, 2.5, 3.5, 5.0]
    mids = np.array([0.25, 0.75, 1.25, 1.75, 2.5, 3.5, 5.0], dtype=np.float32)
    q_mag = np.searchsorted(mids, mags, side="right").astype(np.uint8)
    q_code = (signs | q_mag) & 0x0F  # [nb, 4, 16]
    lo = q_code[:, :, :8]
    hi = q_code[:, :, 8:]
    packed_qs = (lo | (hi << 4)).reshape(nb, 32)
    out = np.empty((nb, 36), dtype=np.uint8)
    out[:, :4] = d_code
    out[:, 4:] = packed_qs
    return out.tobytes(), float(outer_scale)


def dequantize_qwen4_expert(fmt: int, blob: bytes) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
    """Dequantize a Qwen4-35B-A3B expert blob from `.basalt` into FP32 (gate, up, down) matrices."""
    g = bridge.GEOM_QWEN4_35B
    m_elems = g.matrix_elems
    if fmt == bridge.FMT_NVFP4:
        mb = g.nvfp4_matrix_bytes
        s_g, s_u, s_d, _ = struct.unpack("<4f", blob[3 * mb : 3 * mb + 16])
        gate = dequantize_nvfp4_matrix(blob[0:mb], s_g, m_elems).reshape(g.n_ff_exp, g.n_embd)
        up = dequantize_nvfp4_matrix(blob[mb : 2 * mb], s_u, m_elems).reshape(g.n_ff_exp, g.n_embd)
        down = dequantize_nvfp4_matrix(blob[2 * mb : 3 * mb], s_d, m_elems).reshape(g.n_embd, g.n_ff_exp)
        return gate, up, down
    if fmt == bridge.FMT_Q8_0:
        mb = g.q8_0_matrix_bytes
        gate = dequantize_q8_0_matrix(blob[0:mb], m_elems).reshape(g.n_ff_exp, g.n_embd)
        up = dequantize_q8_0_matrix(blob[mb : 2 * mb], m_elems).reshape(g.n_ff_exp, g.n_embd)
        down = dequantize_q8_0_matrix(blob[2 * mb : 3 * mb], m_elems).reshape(g.n_embd, g.n_ff_exp)
        return gate, up, down
    raise ValueError(f"unsupported expert format {fmt}")


def requantize_qwen4_expert(layer: int, gate: np.ndarray, up: np.ndarray, down: np.ndarray) -> tuple[int, bytes]:
    """Requantize FP32 (gate, up, down) matrices back into Qwen4 native NVFP4/Q8_0 blob."""
    g = bridge.GEOM_QWEN4_35B
    fmt = g.target_format_for_layer(layer)
    if fmt == bridge.FMT_NVFP4:
        gb, sg = quantize_nvfp4_matrix(gate)
        ub, su = quantize_nvfp4_matrix(up)
        db, sd = quantize_nvfp4_matrix(down)
        blob = gb + ub + db + struct.pack("<4f", sg, su, sd, 0.0)
        assert len(blob) == g.nvfp4_blob_bytes
        return fmt, blob
    blob = quantize_q8_0_matrix(gate) + quantize_q8_0_matrix(up) + quantize_q8_0_matrix(down)
    assert len(blob) == g.q8_0_blob_bytes
    return fmt, blob


def build_low_rank_perturbation(
    rng: np.random.Generator,
    shape: tuple[int, int],
    *,
    rank: int,
    sigma: float,
    ref_rms: float,
) -> np.ndarray:
    """Generate a smooth rank-r Gaussian perturbation scaled to the target matrix RMS."""
    rows, cols = shape
    a = rng.standard_normal((rows, rank), dtype=np.float32)
    b = rng.standard_normal((rank, cols), dtype=np.float32)
    delta = (a @ b) / math.sqrt(float(rank * cols))
    return (delta * np.float32(sigma * max(ref_rms, 1e-4))).astype(np.float32)


def clip_relative_delta(base: np.ndarray, delta: np.ndarray, max_rel: float) -> np.ndarray:
    b_norm = float(np.linalg.norm(base))
    d_norm = float(np.linalg.norm(delta))
    cap = max_rel * max(b_norm, 1e-6)
    if d_norm > cap and d_norm > 0.0:
        return (delta * np.float32(cap / d_norm)).astype(np.float32)
    return delta


def _parse_bfcl_ground_truth(gt: Any) -> tuple[str | None, list[str]]:
    """Extract expected tool name and required argument names from BFCL ground_truth."""
    if not isinstance(gt, list) or not gt:
        return None, []
    first = gt[0]
    if not isinstance(first, dict) or not first:
        return None, []
    tool_name = next(iter(first.keys()))
    params = first.get(tool_name)
    req_args: list[str] = []
    if isinstance(params, dict):
        for k, allowed in params.items():
            # Treat parameter as required unless empty-string sentinel marks it optional
            if isinstance(allowed, list) and "" in allowed:
                continue
            req_args.append(str(k))
    return str(tool_name), req_args


def _stride_sample(items: list[dict[str, Any]], count: int) -> list[dict[str, Any]]:
    if count <= 0 or not items:
        return []
    if len(items) <= count:
        return list(items)
    step = len(items) / float(count)
    return [items[int(i * step)] for i in range(count)]


def load_bfcl_anchor_cases(bfcl_path: Path, limit: int = 32) -> list[dict[str, Any]]:
    """Load stratified BFCL-v3 tool-schema cases (2/3 multiple, 1/3 simple) with real ground-truth grading."""
    if not bfcl_path.exists() or limit <= 0:
        return []
    multiple_rows: list[dict[str, Any]] = []
    simple_rows: list[dict[str, Any]] = []
    for ln in bfcl_path.read_text(encoding="utf-8", errors="replace").splitlines():
        if not ln.strip():
            continue
        try:
            row = json.loads(ln)
        except json.JSONDecodeError:
            continue
        prompt = str(row.get("prompt") or "").strip()
        if not prompt:
            continue
        subset = str(row.get("subset") or "").lower()
        if "multiple" in subset:
            multiple_rows.append(row)
        elif "simple" in subset:
            simple_rows.append(row)

    n_mult = min(len(multiple_rows), max(1, (2 * limit) // 3))
    n_simp = min(len(simple_rows), limit - n_mult)
    if n_mult + n_simp < limit:
        n_mult = min(len(multiple_rows), limit - n_simp)

    picked_mult = _stride_sample(multiple_rows, n_mult)
    picked_simp = _stride_sample(simple_rows, n_simp)
    interleaved: list[dict[str, Any]] = []
    im = is_ = 0
    while im < len(picked_mult) or is_ < len(picked_simp):
        for _ in range(2):
            if im < len(picked_mult):
                interleaved.append(picked_mult[im])
                im += 1
        if is_ < len(picked_simp):
            interleaved.append(picked_simp[is_])
            is_ += 1

    out: list[dict[str, Any]] = []
    for idx, row in enumerate(interleaved[:limit]):
        expected_tool, req_args = _parse_bfcl_ground_truth(row.get("ground_truth"))
        grader: dict[str, Any] = {
            "kind": "json_tool_schema",
            "forbid_args_bleed": True,
        }
        if expected_tool:
            grader["expected_tool"] = expected_tool
        if req_args:
            grader["required_args"] = req_args
        out.append(
            {
                "id": f"bfcl_{row.get('id', idx)}",
                "category": "tool_schema",
                "source": "bfcl_anchor",
                "subset": str(row.get("subset") or ""),
                "pinned": idx < min(8, limit // 2),
                "prompt": str(row.get("prompt") or "").strip(),
                "grader": grader,
                "priority": 4,
            }
        )
    return out


def summarize_eval_rows(rows: list[dict[str, Any]], *, model: str, overlay: str = "base") -> dict[str, Any]:
    """Recompute evaluate_suite_against_endpoint summary dict from a subset of graded rows."""
    total = len(rows)
    passed = sum(1 for r in rows if r.get("passed"))
    pinned_total = sum(1 for r in rows if r.get("pinned"))
    pinned_passed = sum(1 for r in rows if r.get("pinned") and r.get("passed"))
    rep_loops = sum(1 for r in rows if r.get("rep_loop"))
    args_bleed = sum(1 for r in rows if r.get("args_bleed"))
    http_errors = sum(1 for r in rows if r.get("reason") == "http_error")
    mean_score = round(sum(float(r.get("score") or 0.0) for r in rows) / total, 4) if total else 0.0
    elapsed_s = round(sum(float(r.get("elapsed_s") or 0.0) for r in rows), 2)
    by_cat: dict[str, dict[str, Any]] = {}
    for r in rows:
        cat = str(r.get("category") or "other")
        b = by_cat.setdefault(cat, {"passed": 0, "total": 0})
        b["total"] += 1
        if r.get("passed"):
            b["passed"] += 1
    for b in by_cat.values():
        b["accuracy"] = round(b["passed"] / b["total"], 4) if b["total"] else 0.0
    return {
        "model": model,
        "overlay": overlay,
        "total": total,
        "passed": passed,
        "accuracy": round(passed / total, 4) if total else 0.0,
        "mean_score": mean_score,
        "pinned_total": pinned_total,
        "pinned_passed": pinned_passed,
        "rep_loops": rep_loops,
        "args_bleed": args_bleed,
        "http_errors": http_errors,
        "elapsed_s": elapsed_s,
        "by_category": by_cat,
        "rows": rows,
    }


def split_hard_mined_train_gate(
    pool_cases: list[dict[str, Any]],
    pool_rows: list[dict[str, Any]],
    *,
    max_train_cases: int = 24,
    max_train_anchors: int = 8,
) -> tuple[list[dict[str, Any]], list[dict[str, Any]], dict[str, int]]:
    """Build disjoint hard-mined Train (for NES headroom) and held-out Gate splits from baseline results."""
    row_by_id = {str(r.get("id")): r for r in pool_rows}
    pinned_cases: list[dict[str, Any]] = []
    non_pinned_hard_by_cat: dict[str, list[dict[str, Any]]] = {}
    non_pinned_pass_structured: list[dict[str, Any]] = []
    non_pinned_pass_other: list[dict[str, Any]] = []

    for c in pool_cases:
        cid = str(c.get("id"))
        r = row_by_id.get(cid) or {}
        is_hard = (not bool(r.get("passed"))) or (float(r.get("score") or 0.0) < 0.999)
        if c.get("pinned"):
            pinned_cases.append(c)
            continue
        if is_hard:
            cat = str(c.get("category") or "other")
            non_pinned_hard_by_cat.setdefault(cat, []).append(c)
        else:
            gkind = str((c.get("grader") or {}).get("kind") or "response_quality")
            if gkind != "response_quality":
                non_pinned_pass_structured.append(c)
            else:
                non_pinned_pass_other.append(c)

    # Split non-pinned hard cases round-robin by category between train and held-out gate
    train_hard: list[dict[str, Any]] = []
    gate_hard: list[dict[str, Any]] = []
    for cat in sorted(non_pinned_hard_by_cat.keys()):
        bucket = non_pinned_hard_by_cat[cat]
        for idx, c in enumerate(bucket):
            if idx % 2 == 0 and len(train_hard) < max(4, max_train_cases - max_train_anchors):
                train_hard.append(c)
            else:
                gate_hard.append(c)

    # Add compact anti-forgetting passing anchors to train (preferring real structured graders)
    train_anchor_budget = max(4, min(max_train_anchors, max_train_cases - len(train_hard)))
    pass_pool = non_pinned_pass_structured + non_pinned_pass_other
    train_anchors = pass_pool[:train_anchor_budget]
    gate_pass = pass_pool[train_anchor_budget:]

    train_cases = train_hard + train_anchors
    gate_cases = pinned_cases + gate_hard + gate_pass

    # Fallback if everything non-pinned was tiny
    if not train_cases:
        train_cases = list(gate_cases[:max_train_cases])

    pinned_hard_count = sum(
        1
        for c in pinned_cases
        if (not bool((row_by_id.get(str(c.get("id"))) or {}).get("passed")))
        or (float((row_by_id.get(str(c.get("id"))) or {}).get("score") or 0.0) < 0.999)
    )
    meta = {
        "pool_total": len(pool_cases),
        "pool_hard_total": len(train_hard) + len(gate_hard) + pinned_hard_count,
        "train_total": len(train_cases),
        "train_hard": len(train_hard),
        "train_anchors": len(train_anchors),
        "gate_total": len(gate_cases),
        "gate_hard": len(gate_hard) + pinned_hard_count,
        "gate_pinned": len(pinned_cases),
    }
    return train_cases, gate_cases, meta


class Qwen4OverlayHttpClient:
    """Thin HTTP client for Barbatos Qwen4 `/v1/rsi/overlays/*` endpoints."""

    def __init__(self, base_url: str, token: str, timeout_s: float = 30.0) -> None:
        self.base_url = base_url.rstrip("/")
        self.token = token.strip()
        self.timeout_s = timeout_s

    def _req(self, method: str, path: str, payload: dict[str, Any] | None = None) -> dict[str, Any]:
        headers = {"Content-Type": "application/json"}
        if self.token:
            headers["X-Basalt-Kernel-Token"] = self.token
        data = json.dumps(payload).encode("utf-8") if payload is not None else None
        last_exc: Exception | None = None
        for attempt in range(12):
            try:
                req = urllib.request.Request(f"{self.base_url}{path}", data=data, headers=headers, method=method)
                with urllib.request.urlopen(req, timeout=self.timeout_s) as resp:
                    return json.loads(resp.read().decode("utf-8"))
            except (urllib.error.URLError, ConnectionError, TimeoutError) as exc:
                last_exc = exc
                if attempt < 11:
                    time.sleep(3.0)
        assert last_exc is not None
        raise last_exc

    def load_overlay(self, bundle_path: Path) -> dict[str, Any]:
        res = self._req("POST", "/v1/rsi/overlays/load", {"path": str(bundle_path.resolve()), "model": DEFAULT_MODEL_ID})
        return res["overlay"]

    def unload_overlay(self, overlay_id: int) -> None:
        try:
            self._req("DELETE", f"/v1/rsi/overlays/{overlay_id}?model={DEFAULT_MODEL_ID}")
        except Exception:
            pass

    def promote_overlay(self, overlay_id: int) -> dict[str, Any]:
        return self._req("POST", f"/v1/rsi/overlays/{overlay_id}/promote?model={DEFAULT_MODEL_ID}")

    def list_overlays(self) -> list[dict[str, Any]]:
        res = self._req("GET", "/v1/rsi/overlays")
        return res.get("qwen4_overlays") or res.get("overlays") or []


def load_dataset_summary(dataset_path: Path | None) -> dict[str, Any]:
    stats = {
        "path": str(dataset_path) if dataset_path else None,
        "exists": False,
        "total_rows": 0,
        "full_trajectory_rows": 0,
        "corrected_or_bad_rows": 0,
        "anomalous_rows": 0,
        "verified_diff_rows": 0,
    }
    if not dataset_path or not dataset_path.exists():
        return stats
    stats["exists"] = True
    with dataset_path.open("r", encoding="utf-8", errors="replace") as f:
        for ln in f:
            ln = ln.strip()
            if not ln:
                continue
            try:
                obj = json.loads(ln)
            except json.JSONDecodeError:
                continue
            stats["total_rows"] += 1
            tr = obj.get("trace") if isinstance(obj.get("trace"), dict) else obj
            if obj.get("has_full_trajectory") or (isinstance(obj.get("messages"), list) and len(obj["messages"]) > 0):
                stats["full_trajectory_rows"] += 1
            if tr.get("user_feedback") == "bad" or tr.get("user_corrected_next") or tr.get("outcome_status") in ("corrected", "failed"):
                stats["corrected_or_bad_rows"] += 1
            if tr.get("anomaly_tags"):
                stats["anomalous_rows"] += 1
            if tr.get("verified_diff_applied"):
                stats["verified_diff_rows"] += 1
    return stats


def composite_gate_score(res: dict[str, Any]) -> float:
    acc = float(res.get("accuracy") or 0.0)
    mean_s = float(res.get("mean_score") or 0.0)
    rep_pen = 0.25 * float(res.get("rep_loops") or 0)
    bleed_pen = 0.15 * float(res.get("args_bleed") or 0)
    return round(1.5 * acc + 0.5 * mean_s - rep_pen - bleed_pen, 4)


def run_preflight(args: argparse.Namespace) -> dict[str, Any]:
    reader_ok = False
    quant_snr_db = None
    if args.basalt_pack.exists():
        try:
            reader = bridge.BasaltExpertReader(args.basalt_pack, max_experts=256)
            fmt0, raw0 = reader.read_expert(*DEFAULT_TARGET_EXPERTS[0])
            g, u, d = dequantize_qwen4_expert(fmt0, raw0)
            fmt_r, raw_r = requantize_qwen4_expert(DEFAULT_TARGET_EXPERTS[0][0], g, u, d)
            g2, _, _ = dequantize_qwen4_expert(fmt_r, raw_r)
            err = float(np.mean((g - g2) ** 2))
            sig = float(np.mean(g ** 2))
            quant_snr_db = round(10.0 * math.log10(max(sig, 1e-12) / max(err, 1e-12)), 2)
            reader_ok = len(raw_r) == len(raw0)
        except Exception:
            reader_ok = False

    cases, synth_stats = synthesize_eval_suite(
        frontier_path=args.frontier,
        full_export_path=args.dataset,
        proposals_dir=DEFAULT_PROPOSALS_DIR,
        existing_suite_path=args.suite,
        max_cases=args.max_eval_cases,
    )
    bfcl_cases = load_bfcl_anchor_cases(args.bfcl_jsonl, limit=args.bfcl_n)
    dataset_stats = load_dataset_summary(args.dataset)
    checks = {
        "qwen4_basalt_pack": args.basalt_pack.exists(),
        "qwen4_expert_codec_ok": reader_ok,
        "token_file": args.token_file.exists(),
        "eval_cases_ready": len(cases) >= 5,
    }
    return {
        "version": "rsi_v9_qwen4_barbrsi2",
        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "model": args.model,
        "base_url": args.base_url,
        "basalt_pack": str(args.basalt_pack),
        "target_experts": DEFAULT_TARGET_EXPERTS[: args.num_experts],
        "checks": checks,
        "all_required_present": all(checks.values()),
        "nvfp4_roundtrip_snr_db": quant_snr_db,
        "dataset": dataset_stats,
        "eval_synth": synth_stats,
        "bfcl_anchors": len(bfcl_cases),
        "hyperparams": {
            "nes_pairs": args.nes_pairs,
            "rank": args.rank,
            "sigma": args.sigma,
            "lr": args.lr,
            "max_rel": args.max_rel,
            "scales": args.scales,
        },
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="RSI-v9: Closed-Loop Qwen4-35B-A3B BARBRSI2 Surgical Overlay RLVR")
    ap.add_argument("--dataset", type=Path, default=None, help="Full-trajectory JSONL export from `modesty rsi export --full`")
    ap.add_argument("--frontier", type=Path, default=DEFAULT_FRONTIER_PATH)
    ap.add_argument("--suite", type=Path, default=DEFAULT_SUITE_PATH)
    ap.add_argument("--bfcl-jsonl", type=Path, default=DEFAULT_BFCL_PATH)
    ap.add_argument("--basalt-pack", type=Path, default=DEFAULT_QWEN4_BASALT)
    ap.add_argument("--base-url", default=DEFAULT_BARBATOS_URL)
    ap.add_argument("--model", default=DEFAULT_MODEL_ID)
    ap.add_argument("--token-file", type=Path, default=DEFAULT_TOKEN_FILE)
    ap.add_argument("--out-dir", type=Path, default=DEFAULT_OUT_DIR)
    ap.add_argument("--num-experts", type=int, default=16, help="Number of surgical Qwen4 experts to optimize (default 16)")
    ap.add_argument("--nes-pairs", type=int, default=12, help="Antithetic low-rank NES pairs per run (default 12)")
    ap.add_argument("--rank", type=int, default=8, help="Low-rank perturbation rank (default 8)")
    ap.add_argument("--sigma", type=float, default=0.004, help="Perturbation scale relative to matrix RMS")
    ap.add_argument("--lr", type=float, default=0.008, help="NES step scale")
    ap.add_argument("--max-rel", type=float, default=0.012, help="Per-matrix relative L2 delta cap")
    ap.add_argument("--scales", type=str, default="0.0,0.125,0.25,0.5,0.75,1.0,1.5")
    ap.add_argument("--max-eval-cases", type=int, default=64)
    ap.add_argument("--bfcl-n", type=int, default=32)
    ap.add_argument("--concurrency", type=int, default=1)
    ap.add_argument("--reasoning-effort", default="off", choices=["off", "low", "medium", "high"])
    ap.add_argument("--seed", type=int, default=9001)
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--execute", action="store_true")
    args = ap.parse_args(argv)

    args.out_dir.mkdir(parents=True, exist_ok=True)
    preflight = run_preflight(args)
    plan_path = args.out_dir / "rsi_v9_qwen4_preflight.json"
    plan_path.write_text(json.dumps(preflight, indent=2) + "\n", encoding="utf-8")

    if args.dry_run or not args.execute:
        print(json.dumps({"mode": "dry_run", "plan_path": str(plan_path), **preflight}, indent=2))
        return 0 if preflight["all_required_present"] else 2

    if not preflight["all_required_present"]:
        print(f"ERROR: preflight checks failed; inspect {plan_path}", file=sys.stderr)
        return 2

    token = args.token_file.read_text(encoding="utf-8").strip()
    client = Qwen4OverlayHttpClient(args.base_url, token)

    # 1. Build candidate pool from real frontier + BFCL ground-truth anchors
    all_cases, synth_stats = synthesize_eval_suite(
        frontier_path=args.frontier,
        full_export_path=args.dataset,
        proposals_dir=DEFAULT_PROPOSALS_DIR,
        existing_suite_path=args.suite,
        max_cases=args.max_eval_cases,
    )
    bfcl_cases = load_bfcl_anchor_cases(args.bfcl_jsonl, limit=args.bfcl_n)
    pool_cases = list(all_cases) + list(bfcl_cases)

    targets = DEFAULT_TARGET_EXPERTS[: max(1, args.num_experts)]
    reader = bridge.BasaltExpertReader(args.basalt_pack, max_experts=256)

    # 2. Dequantize base experts directly from `.basalt` container
    base_raw: dict[tuple[int, int], tuple[int, bytes]] = {}
    base_f32: dict[tuple[int, int], tuple[np.ndarray, np.ndarray, np.ndarray]] = {}
    base_rms: dict[tuple[int, int], tuple[float, float, float]] = {}
    for layer, expert in targets:
        fmt, raw = reader.read_expert(layer, expert)
        base_raw[(layer, expert)] = (fmt, raw)
        g, u, d = dequantize_qwen4_expert(fmt, raw)
        base_f32[(layer, expert)] = (g, u, d)
        base_rms[(layer, expert)] = (
            float(np.sqrt(np.mean(g * g))),
            float(np.sqrt(np.mean(u * u))),
            float(np.sqrt(np.mean(d * d))),
        )

    # 3. Full-pool baseline eval -> hard-mine disjoint Train (for real NES headroom) & Gate splits
    print(f"[rsi-v9] Stage 1/4: Baseline pool eval on {args.base_url} ({args.model}, effort={args.reasoning_effort}) | pool={len(pool_cases)}", flush=True)
    base_pool = evaluate_suite_against_endpoint(
        pool_cases,
        base_url=args.base_url,
        model=args.model,
        concurrency=1,
        reasoning_effort=args.reasoning_effort,
    )
    if base_pool["http_errors"] > 0:
        print(f"ERROR: Barbatos baseline had {base_pool['http_errors']} HTTP errors", file=sys.stderr)
        return 1

    train_cases, gate_cases, split_meta = split_hard_mined_train_gate(pool_cases, base_pool["rows"])
    pool_row_map = {str(r.get("id")): r for r in base_pool["rows"]}
    base_gate = summarize_eval_rows(
        [pool_row_map[str(c["id"])] for c in gate_cases if str(c["id"]) in pool_row_map],
        model=args.model,
        overlay="base",
    )
    base_train = summarize_eval_rows(
        [pool_row_map[str(c["id"])] for c in train_cases if str(c["id"]) in pool_row_map],
        model=args.model,
        overlay="base",
    )
    base_comp = composite_gate_score(base_gate)
    base_train_comp = composite_gate_score(base_train)
    print(
        f"[rsi-v9] Hard-mined split: train={split_meta['train_total']} (hard={split_meta['train_hard']}, base_comp={base_train_comp}) | "
        f"gate={split_meta['gate_total']} (hard={split_meta['gate_hard']}, pinned={split_meta['gate_pinned']}, base_comp={base_comp})",
        flush=True,
    )

    # 4. Mandatory scale=0.0 Identity Sanity Check (exact raw base experts via BARBRSI2)
    print("[rsi-v9] Stage 2/4: Running mandatory scale=0.0 BARBRSI2 bit-exact identity check...", flush=True)
    s0_patches = [
        bridge.ExpertPatch(layer, expert, base_raw[(layer, expert)][0], base_raw[(layer, expert)][1])
        for layer, expert in targets
    ]
    s0_bundle = bridge.DynamicDeltaBundle(
        geometry=bridge.GEOM_QWEN4_35B,
        tag=f"rsi_v9_id_{int(time.time())}",
        patches=s0_patches,
        metadata={"scale": 0.0, "model": args.model},
    )
    s0_path = args.out_dir / "qwen4_rsi_v9_s000_identity.barbrsi"
    s0_bundle.save(s0_path)
    ov_s0 = client.load_overlay(s0_path)
    identity_probes = [
        "What is 17 * 23? Answer with just the integer.",
        "What is 144 / 12? Answer with just the integer.",
        "Reply with the single word OK.",
    ]
    probe_matches = 0
    try:
        for pr in identity_probes:
            body = json.dumps(
                {
                    "model": args.model,
                    "messages": [{"role": "user", "content": pr}],
                    "temperature": 0.0,
                    "max_tokens": 32,
                    "reasoning_effort": "off",
                    "stream": False,
                }
            ).encode("utf-8")
            req_b = urllib.request.Request(
                f"{args.base_url.rstrip('/')}/v1/chat/completions",
                data=body,
                headers={"Content-Type": "application/json", "X-Basalt-TIR": "off"},
                method="POST",
            )
            req_o = urllib.request.Request(
                f"{args.base_url.rstrip('/')}/v1/chat/completions",
                data=body,
                headers={
                    "Content-Type": "application/json",
                    "X-Basalt-TIR": "off",
                    "X-Barbatos-Overlay": ov_s0["tag"],
                },
                method="POST",
            )
            with urllib.request.urlopen(req_b, timeout=30) as rb:
                tb = json.loads(rb.read().decode("utf-8"))["choices"][0]["message"].get("content", "")
            with urllib.request.urlopen(req_o, timeout=30) as ro:
                to = json.loads(ro.read().decode("utf-8"))["choices"][0]["message"].get("content", "")
            if tb == to:
                probe_matches += 1
        s0_gate = evaluate_suite_against_endpoint(
            gate_cases,
            base_url=args.base_url,
            model=args.model,
            overlay=ov_s0["tag"],
            concurrency=1,
            reasoning_effort=args.reasoning_effort,
        )
    finally:
        client.unload_overlay(int(ov_s0["id"]))
        s0_path.unlink(missing_ok=True)

    identity_ok = (
        probe_matches == len(identity_probes)
        and s0_gate["http_errors"] == 0
    )
    print(
        f"[rsi-v9] Identity check: bit_exact_probes={probe_matches}/{len(identity_probes)}, "
        f"base_acc={base_gate['accuracy']}, s0_acc={s0_gate['accuracy']}, ok={identity_ok}",
        flush=True,
    )
    if not identity_ok:
        print(
            f"ERROR: scale=0.0 identity gate FAILED (probes={probe_matches}/{len(identity_probes)}, "
            f"base={base_gate['accuracy']} vs s0={s0_gate['accuracy']}, http_err={s0_gate['http_errors']})",
            file=sys.stderr,
        )
        return 1

    # 5. Antithetic low-rank NES gradient estimation over live Barbatos shadow overlays
    print(f"[rsi-v9] Stage 3/4: Antithetic low-rank NES ({args.nes_pairs} pairs, rank={args.rank}, experts={len(targets)})...", flush=True)
    grad_acc: dict[tuple[int, int], list[np.ndarray]] = {
        k: [np.zeros_like(v[0]), np.zeros_like(v[1]), np.zeros_like(v[2])]
        for k, v in base_f32.items()
    }
    nes_trace: list[dict[str, Any]] = []
    rng = np.random.default_rng(args.seed)

    for pair_idx in range(args.nes_pairs):
        eps: dict[tuple[int, int], tuple[np.ndarray, np.ndarray, np.ndarray]] = {}
        for k in targets:
            g0, u0, d0 = base_f32[k]
            rg, ru, rd = base_rms[k]
            eps[k] = (
                build_low_rank_perturbation(rng, g0.shape, rank=args.rank, sigma=args.sigma, ref_rms=rg),
                build_low_rank_perturbation(rng, u0.shape, rank=args.rank, sigma=args.sigma, ref_rms=ru),
                build_low_rank_perturbation(rng, d0.shape, rank=args.rank, sigma=args.sigma, ref_rms=rd),
            )
        scores_pm: list[float] = []
        for sign_lbl, sign in (("pos", 1.0), ("neg", -1.0)):
            patches = []
            for layer, expert in targets:
                g0, u0, d0 = base_f32[(layer, expert)]
                eg, eu, ed = eps[(layer, expert)]
                fmt, blob = requantize_qwen4_expert(
                    layer,
                    g0 + np.float32(sign) * eg,
                    u0 + np.float32(sign) * eu,
                    d0 + np.float32(sign) * ed,
                )
                patches.append(bridge.ExpertPatch(layer, expert, fmt, blob))
            tag = f"rsi_v9_nes_p{pair_idx}_{sign_lbl}_{int(time.time())}"
            p_path = args.out_dir / f"{tag}.barbrsi"
            bridge.DynamicDeltaBundle(geometry=bridge.GEOM_QWEN4_35B, tag=tag, patches=patches).save(p_path)
            ov = client.load_overlay(p_path)
            try:
                res = evaluate_suite_against_endpoint(
                    train_cases,
                    base_url=args.base_url,
                    model=args.model,
                    overlay=ov["tag"],
                    concurrency=args.concurrency,
                    reasoning_effort=args.reasoning_effort,
                )
                scores_pm.append(composite_gate_score(res))
            finally:
                client.unload_overlay(int(ov["id"]))
                p_path.unlink(missing_ok=True)
        diff = scores_pm[0] - scores_pm[1]
        nes_trace.append({"pair": pair_idx, "r_pos": scores_pm[0], "r_neg": scores_pm[1], "diff": round(diff, 4)})
        if abs(diff) > 1e-6:
            for k in targets:
                eg, eu, ed = eps[k]
                grad_acc[k][0] += np.float32(diff) * eg
                grad_acc[k][1] += np.float32(diff) * eu
                grad_acc[k][2] += np.float32(diff) * ed

    nonzero_diffs = [abs(float(t["diff"])) for t in nes_trace if abs(float(t["diff"])) > 1e-6]
    active_pairs = len(nonzero_diffs)
    if active_pairs > 0:
        # Normalize across active nonzero pairs so flat pairs don't wash out real gradient signal
        norm_denom = float(2.0 * active_pairs * max(args.sigma, 1e-5))
        for k in targets:
            grad_acc[k][0] /= np.float32(norm_denom)
            grad_acc[k][1] /= np.float32(norm_denom)
            grad_acc[k][2] /= np.float32(norm_denom)

    # 6. Sweep candidate scales & gate on held-out frontier + BFCL + pinned regressions
    scales = [float(s.strip()) for s in args.scales.split(",") if s.strip() and float(s.strip()) > 0.0]
    candidates: list[dict[str, Any]] = []
    winner: dict[str, Any] | None = None

    if active_pairs == 0:
        print("[rsi-v9] Stage 4/4: Skipped candidate sweep (0 active NES pairs with nonzero diff)", flush=True)
    else:
        print(f"[rsi-v9] Stage 4/4: Shadow A/B gating {len(scales)} candidate scales (active_nes_pairs={active_pairs}/{args.nes_pairs})...", flush=True)
        for sc in scales:
            patches = []
            for layer, expert in targets:
                g0, u0, d0 = base_f32[(layer, expert)]
                dg = clip_relative_delta(g0, np.float32(args.lr * sc) * grad_acc[(layer, expert)][0], args.max_rel)
                du = clip_relative_delta(u0, np.float32(args.lr * sc) * grad_acc[(layer, expert)][1], args.max_rel)
                dd = clip_relative_delta(d0, np.float32(args.lr * sc) * grad_acc[(layer, expert)][2], args.max_rel)
                fmt, blob = requantize_qwen4_expert(layer, g0 + dg, u0 + du, d0 + dd)
                patches.append(bridge.ExpertPatch(layer, expert, fmt, blob))

            tag = f"qwen4_rsi_v9_s{int(round(sc * 100)):03d}"
            cand_path = args.out_dir / f"{tag}.barbrsi"
            bridge.DynamicDeltaBundle(
                geometry=bridge.GEOM_QWEN4_35B,
                tag=tag,
                patches=patches,
                metadata={"model": args.model, "scale": sc, "nes_pairs": args.nes_pairs, "active_pairs": active_pairs},
            ).save(cand_path)

            ov = client.load_overlay(cand_path)
            try:
                gate_res = evaluate_suite_against_endpoint(
                    gate_cases,
                    base_url=args.base_url,
                    model=args.model,
                    overlay=ov["tag"],
                    concurrency=1,
                    reasoning_effort=args.reasoning_effort,
                )
            finally:
                client.unload_overlay(int(ov["id"]))

            comp = composite_gate_score(gate_res)
            base_bfcl_acc = (base_gate["by_category"].get("tool_schema") or {}).get("accuracy", 0.0)
            cand_bfcl_acc = (gate_res["by_category"].get("tool_schema") or {}).get("accuracy", 0.0)
            accepted = (
                gate_res["http_errors"] == 0
                and gate_res["rep_loops"] == 0
                and gate_res["pinned_passed"] >= base_gate["pinned_passed"]
                and cand_bfcl_acc >= base_bfcl_acc
                and gate_res["accuracy"] >= base_gate["accuracy"]
                and comp > base_comp
            )
            rec = {
                "scale": sc,
                "tag": tag,
                "cand_overlay": str(cand_path),
                "gate_summary": {k: v for k, v in gate_res.items() if k != "rows"},
                "composite_score": comp,
                "delta_composite": round(comp - base_comp, 4),
                "accepted": accepted,
            }
            candidates.append(rec)
            if accepted:
                if winner is None or comp > winner["composite_score"]:
                    if winner is not None:
                        Path(winner["cand_overlay"]).unlink(missing_ok=True)
                    winner = rec
                else:
                    cand_path.unlink(missing_ok=True)
            else:
                cand_path.unlink(missing_ok=True)

    train_report = {
        "version": "rsi_v9_qwen4_barbrsi2",
        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "model": args.model,
        "base_pack": str(args.basalt_pack),
        "target_experts": targets,
        "split_meta": split_meta,
        "identity_check": {
            "ok": identity_ok,
            "base_acc": base_gate["accuracy"],
            "s0_acc": s0_gate["accuracy"],
        },
        "baseline_train_composite": base_train_comp,
        "baseline_gate": {k: v for k, v in base_gate.items() if k != "rows"},
        "baseline_composite": base_comp,
        "active_nes_pairs": active_pairs,
        "nes_trace": nes_trace,
        "candidates": candidates,
        "winner": winner,
        "summary": (
            f"accepted {winner['tag']} (delta={winner['delta_composite']:+.4f})"
            if winner
            else (
                "no nonzero NES gradient signal on train split"
                if active_pairs == 0
                else "no candidate beat baseline with zero regressions"
            )
        ),
    }
    rep_path = args.out_dir / "rsi_v9_qwen4_train_report.json"
    rep_path.write_text(json.dumps(train_report, indent=2) + "\n", encoding="utf-8")
    print(f"[rsi-v9] Report saved -> {rep_path} | {train_report['summary']}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
