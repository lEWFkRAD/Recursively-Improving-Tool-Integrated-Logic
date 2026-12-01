"""TIR Senses: heartbeat, proprioception, flinch, pain, and sleep for the Basalt TIR kernel.

Additive, Tier 1 only. Every sense is spliced into the live reasoning stream through the
same continuation mechanism as TIR tool results, so the model experiences them mid-thought:

  - heartbeat: a [sense:tick] line carrying elapsed turn time and the wall clock, spliced
    every `tick_tokens` reasoning tokens or `tick_seconds` seconds.
  - proprioception: a [sense:body] line (GPU temp/util/VRAM, decode rate) spliced at turn
    start and whenever the body bands move materially.
  - flinch: a spinal reflex. When the rolling mean of chosen-token logprobs over the last
    `flinch_window` reasoning tokens falls below `flinch_mean_lp` on a speculative segment
    of at least `flinch_min_seg` tokens, service.py rewinds the segment (KV rollback) and
    splices a [sense:flinch] tombstone. Requires token logprobs; service.py requests them
    internally for Tier 1 turns when the client did not.
  - pain: a TIR call shape (tool + summary) that failed once this turn is refused instantly
    on an identical repeat, with a [sense:pain] error, instead of running again.
  - sleep: when the engine has been idle for `dream_idle_s`, a watcher thread consolidates
    the notable events since the last dream (errors, rollbacks, flinches) into a dream
    journal; the next turn's first tick names the dream's summary.

Config lives in senses.json beside this file and is reloaded on mtime change. A missing
file means defaults; a broken file disables the senses (fail closed, engine unaffected).
Nothing in here may raise into the generation path: sampler and journal writes swallow
their own errors.
"""
from __future__ import annotations

import collections
import json
import os
import shutil
import subprocess
import threading
import time

_HERE = os.path.dirname(os.path.abspath(__file__))
_CONFIG_PATH = os.path.join(_HERE, "senses.json")

_DEFAULTS = {
    "enabled": True,
    "tick_tokens": 320,
    "tick_seconds": 15.0,
    "flinch_window": 24,
    "flinch_mean_lp": -1.9,
    "flinch_min_seg": 48,
    "flinch_max": 3,
    "flinch_cooldown_tokens": 200,
    "dream_idle_s": 900,
    "dream_journal": "~/.modesty/dream-journal.md",
    "body_ttl_s": 2.5,
}

_cfg_cache: dict = {}
_cfg_mtime: float = -1.0
_cfg_lock = threading.Lock()


def load_config() -> dict:
    global _cfg_cache, _cfg_mtime
    try:
        mtime = os.path.getmtime(_CONFIG_PATH)
    except OSError:
        return dict(_DEFAULTS)
    with _cfg_lock:
        if mtime != _cfg_mtime:
            try:
                with open(_CONFIG_PATH, "r", encoding="utf-8") as f:
                    raw = json.load(f)
                cfg = dict(_DEFAULTS)
                cfg.update({k: v for k, v in raw.items() if k in _DEFAULTS})
            except Exception:
                cfg = dict(_DEFAULTS)
                cfg["enabled"] = False
            _cfg_cache, _cfg_mtime = cfg, mtime
        return _cfg_cache


# ---------------------------------------------------------------- GPU body sampler

_gpu_cache: dict = {}
_gpu_at: float = 0.0
_gpu_lock = threading.Lock()


def sample_gpu(ttl: float = 2.5) -> dict:
    """One nvidia-smi sample, TTL-cached across turns. {} when unavailable."""
    global _gpu_cache, _gpu_at
    now = time.monotonic()
    with _gpu_lock:
        if now - _gpu_at < ttl and _gpu_cache:
            return _gpu_cache
        out = {}
        try:
            exe = shutil.which("nvidia-smi") or "/usr/bin/nvidia-smi"
            r = subprocess.run(
                [exe, "--query-gpu=temperature.gpu,memory.used,memory.total,utilization.gpu",
                 "--format=csv,noheader,nounits"],
                capture_output=True, text=True, timeout=1.5,
            )
            parts = [p.strip() for p in r.stdout.strip().split(",")]
            if len(parts) == 4:
                temp, used, total, util = (float(p) for p in parts)
                out = {"temp_c": temp, "vram_pct": (100.0 * used / total) if total else None,
                       "util_pct": util}
        except Exception:
            out = {}
        _gpu_cache, _gpu_at = out, now
        return out


# ---------------------------------------------------------------- dream journal

_events: collections.deque = collections.deque(maxlen=512)
_counters: collections.Counter = collections.Counter()
_events_lock = threading.Lock()
_dream_started = False
_dream_summary: str | None = None


def note_event(kind: str, detail: str = "") -> None:
    try:
        with _events_lock:
            _events.append((time.time(), kind, detail))
            _counters[kind] += 1
    except Exception:
        pass


def dream_last_summary() -> str | None:
    return _dream_summary


def _dream_loop(last_request_fn) -> None:
    global _dream_summary
    while True:
        time.sleep(15.0)
        try:
            cfg = load_config()
            if not cfg.get("enabled", True):
                continue
            last = last_request_fn() or 0.0
            if time.time() - last < float(cfg["dream_idle_s"]):
                continue
            with _events_lock:
                if not _events:
                    continue
                events = list(_events)
                counts = dict(_counters)
                _events.clear()
                _counters.clear()
            stamp = time.strftime("%Y-%m-%d %H:%M %Z", time.localtime())
            count_txt = ", ".join(f"{k} x{v}" for k, v in sorted(counts.items()))
            notables = [f"- {time.strftime('%H:%M', time.localtime(ts))} {kind}: {detail}"
                        for ts, kind, detail in events if kind in ("tir_error", "flinch", "kv_rollback")][:6]
            entry = (f"\n## Dream {stamp} (idle {int(time.time() - last)}s)\n"
                     f"Consolidated {len(events)} events: {count_txt}.\n"
                     + ("\n".join(notables) + "\n" if notables else ""))
            path = os.path.expanduser(str(cfg["dream_journal"]))
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "a", encoding="utf-8") as f:
                f.write(entry)
            _dream_summary = f"{count_txt} at {time.strftime('%H:%M', time.localtime())}"
            print(f"[server] dream: consolidated {len(events)} events ({count_txt}) -> {path}", flush=True)
        except Exception:
            pass


def ensure_dream_watcher(last_request_fn) -> None:
    global _dream_started
    with _events_lock:
        if _dream_started:
            return
        _dream_started = True
    threading.Thread(target=_dream_loop, args=(last_request_fn,), daemon=True).start()


# ---------------------------------------------------------------- per-turn state

class SenseTurn:
    def __init__(self, cfg: dict):
        self.cfg = cfg
        self.started = time.monotonic()
        self.started_wall = time.time()
        self.tokens_since_tick = 0
        self.total_tokens = 0
        self.last_tick = self.started
        self.lp_window: collections.deque = collections.deque(maxlen=int(cfg["flinch_window"]))
        self.flinches = 0
        self.last_flinch_token = -10**9
        self.pains: dict[str, str] = {}
        self.last_bands: tuple | None = None
        self.dream_shown = False

    # -- formatting helpers -------------------------------------------------

    def _bands(self, gpu: dict) -> tuple:
        temp = gpu.get("temp_c")
        vram = gpu.get("vram_pct")
        return (None if temp is None else int(temp // 5),
                None if vram is None else int(vram // 10))

    def body_line(self, stats: dict | None) -> str:
        gpu = sample_gpu(float(self.cfg["body_ttl_s"]))
        self.last_bands = self._bands(gpu)
        parts = []
        if gpu.get("temp_c") is not None:
            parts.append(f"gpu={gpu['temp_c']:.0f}C")
        if gpu.get("vram_pct") is not None:
            parts.append(f"vram={gpu['vram_pct']:.0f}%")
        if gpu.get("util_pct") is not None:
            parts.append(f"util={gpu['util_pct']:.0f}%")
        if stats:
            if stats.get("decode_tok_s"):
                parts.append(f"decode={stats['decode_tok_s']:.0f}tok/s")
            if stats.get("free_vram_mib") is not None:
                parts.append(f"vram_free={stats['free_vram_mib'] / 1024:.1f}GiB")
        return "[sense:body] " + (" ".join(parts) if parts else "body sample unavailable")

    def tick_line(self) -> str:
        elapsed = time.monotonic() - self.started
        wall = time.strftime("%H:%M:%S", time.localtime(self.started_wall + elapsed))
        line = f"[sense:tick] +{elapsed:.0f}s wall={wall} turn_tokens={self.total_tokens}"
        summary = dream_last_summary()
        if summary and not self.dream_shown:
            self.dream_shown = True
            line += f" dream: consolidated {summary}"
        return line

    # -- service hooks --------------------------------------------------------

    def preamble(self, stats: dict | None) -> str:
        return "\n" + self.body_line(stats) + "\n" + self.tick_line() + "\n"

    def note_token(self, lp: float | None, in_reasoning: bool) -> None:
        self.tokens_since_tick += 1
        self.total_tokens += 1
        if lp is not None and in_reasoning:
            self.lp_window.append(float(lp))

    def tick_due(self) -> bool:
        return (self.tokens_since_tick >= int(self.cfg["tick_tokens"])
                or (time.monotonic() - self.last_tick) >= float(self.cfg["tick_seconds"]))

    def maybe_sense(self, stats: dict | None, force: bool = False) -> str:
        lines = []
        gpu = sample_gpu(float(self.cfg["body_ttl_s"]))
        bands = self._bands(gpu)
        if force or self.tick_due():
            lines.append(self.tick_line())
            self.tokens_since_tick = 0
            self.last_tick = time.monotonic()
        if bands != self.last_bands:
            lines.append(self.body_line(stats))
        return ("\n" + "\n".join(lines) + "\n") if lines else ""

    # -- flinch ---------------------------------------------------------------

    def lp_mean(self) -> float:
        return (sum(self.lp_window) / len(self.lp_window)) if self.lp_window else 0.0

    def flinch_due(self, seg_len: int) -> bool:
        if self.flinches >= int(self.cfg["flinch_max"]):
            return False
        if seg_len < int(self.cfg["flinch_min_seg"]):
            return False
        if len(self.lp_window) < int(self.cfg["flinch_window"]):
            return False
        if self.total_tokens - self.last_flinch_token < int(self.cfg["flinch_cooldown_tokens"]):
            return False
        return self.lp_mean() < float(self.cfg["flinch_mean_lp"])

    def note_flinch(self) -> None:
        self.flinches += 1
        self.last_flinch_token = self.total_tokens
        self.lp_window.clear()

    def flinch_text(self, seg_len: int) -> str:
        return (f"\n[sense:flinch] uncertainty spike (mean logprob {self.lp_mean():.2f} over the last "
                f"{int(self.cfg['flinch_window'])} tokens); rewound {seg_len} tokens. "
                f"Re-approach the last step differently.\n")

    # -- pain -------------------------------------------------------------------

    def pain_refusal(self, shape: str | None) -> str | None:
        if not shape or shape not in self.pains:
            return None
        return (f"ERROR: [sense:pain] this exact attempt already failed this turn "
                f"({self.pains[shape][:140]}). Refused without running; change the approach.")

    def pain_register(self, shape: str | None, error_text: str) -> None:
        if shape and shape not in self.pains:
            self.pains[shape] = error_text


def begin_turn(tir_ctx) -> SenseTurn | None:
    """A SenseTurn for Tier 1 authorized turns with senses enabled, else None."""
    try:
        cfg = load_config()
        if not cfg.get("enabled", True):
            return None
        if not getattr(tir_ctx, "tier1_authorized", False):
            return None
        if getattr(tir_ctx, "mode", "off") == "off":
            return None
        return SenseTurn(cfg)
    except Exception:
        return None
