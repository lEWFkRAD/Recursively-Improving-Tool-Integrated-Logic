# Looped-Transformer Engine — Research & Build Plan

**Date:** 2026-12-03
**Scope:** Onyx-Linux / Basalt TIR + RSI stack
**Status:** Research done, design sketched, not yet built

---

## TL;DR

The pinned model is **already a looped transformer** (`Inkling2LoopForConditionalGeneration`, 24 layers, recurrent depth), but the serving stack treats it as fixed-depth. KV pressure is the real bottleneck: 12 slots x 262K tokens x 48 KiB/token = **~144 GiB KV**, far beyond VRAM headroom. A loop-aware, tiered-KV engine (GPU -> RAM -> NVMe) is the natural next step.

---

## 1. Background

### The model
- Architecture: `Inkling2LoopForConditionalGeneration` (looped transformer)
- 24 layers, hidden 2304, 8 KV heads, head_dim 128
- Sliding window 1024, 128 experts/layer (8 active), MoE
- 26.56B stored params / 2.71B active per token
- Native context: 1,048,576 tokens (pack-stated); production cap 262,144
- KV dtype: FP8, `--kv-pool`, 12 slots x 262K

### Why looped matters
A looped transformer reuses the same block across multiple rounds instead of stacking distinct layers. Extra compute without extra parameters. But naive per-round KV caching explodes memory with loop count.

Key paper (alphaXiv 2611.13378, Nov 2026): **Looped CED** — place the loop in a sparse causal encoder that produces global KV, not in the decoder. Train under stochastic recurrence depth so rounds converge to a fixed point. Every round then shares the last round's KV: zero round-wise KV growth.
- Recovers 86-93% of looped gain with **1/6 the global KV**
- Fits 38 x 128K requests vs 0 naive (~3.6x throughput on 8K prompts)

### TIR + RSI interaction
- **TIR Kernel v4** (`kernel/serve/tir_*.py`): read-only tools, `fork_think`, `sandbox_patch`/`sandbox_test`, corpus n-gram drafting, Live KV Rollback, In-KV Context Folding — all inside the decode pass.
- **RSI** (`rsi/`): compiles specialist MoE experts from session traces (nightly/weekly, gated by blind eval). Frozen routers/attention/L0-L5.
- Both are KV-centric: TIR rollback rewinds `prompt` in GPU KV; RSI reads/writes the same session KV.
- **Design hook:** treat the recurrent core as the TIR-hosting region. TIR hops happen inside the loop; rollback/fold operate on the *shared* KV, not per-round KV.

---

## 2. KV pressure — the real problem

### Numbers
- Per-token KV: 24 layers x 8 KV heads x 128 head_dim x 2 (K+V) x 1 byte (FP8) = **49,152 bytes = 48 KiB/token**
- 262K tokens/slot = **~12 GiB/slot**
- 12 slots = **~144 GiB total KV**
- Model weights: ~19 GiB
- VRAM headroom after weights + reserve: ~10-12 GiB

### Current tiering (partial)
- GPU KV pool (12 slots x 262K, FP8)
- 16 GiB RAM conversation cache (16 slots, 2K min tokens) — prefix/session reuse
- 24 GiB NVMe disk cache

**Gap:** this is prefix/session reuse, not per-token KV overflow. No loop-awareness, no policy for speculative/folded KV spilling.

### Proposed tiered policy
1. **GPU VRAM**: active decode window + shared loop prefix + TIR working set
2. **Host RAM**: recent session KV, conversation-cache prefixes, folded digests
3. **NVMe**: cold/archived session KV, deep history, RSI trace-derived digests

### Research backing
- **BasinKV** (Dec 2026): drop-in KV offload to RAM+NVMe for llama.cpp/SGLang/vLLM
- **KVSwap** (Nov 2025): disk-aware offload; NVMe ~1.8 GB/s
- **py-kvcache**: even 3B models hit ~8.75 GiB at 80K context

---

## 3. Proposed engine shape

A small Rust engine (sibling to `~/basalt-tir-rsi`) that:

1. **Hosts a looped-depth core** — same block reused N rounds; TIR hops inside the loop; rollback/fold on shared KV
2. **Tiers KV** — GPU -> RAM -> NVMe, hot/cold policy keyed on TIR working set + session recency
3. **Feeds RSI** — session traces + folded digests go to RSI pipeline; RSI experts frozen into the looped core
4. **Stays thin** — Modesty remains the outer membrane; engine is the GPU/KV service

---

## 4. Milestones

### M1 — Design (DONE)
- Research doc written: `~/basalt-tir-rsi/docs/research/looped-transformers-kv-tiering.md`
- Key facts confirmed: model is looped, 48 KiB/token, ~144 GiB KV pool

### M2 — Rust prototype (NEXT)
- Small Rust crate wrapping the pinned Basalt engine
- Adds a RAM/NVMe KV tier sidecar
- Exposes tier telemetry (GPU/RAM/NVMe occupancy, spill/restore counts)
- Does NOT replace Basalt; sits alongside it

### M3 — Looped-variant measurement
- If a looped-depth checkpoint/variant is available, run it through the tiered path
- Measure KV-per-token vs naive; verify shared-KV-across-rounds hypothesis
- Target: fit far more concurrent sessions on same VRAM

### M4 — RSI hookup
- Fold RSI digests into the RAM tier so nightly consolidation reads warm KV
- RSI experts frozen into the looped core
- Close the loop: session traces -> RSI -> warm KV -> next session

---

## 5. Open questions
- Does Basalt's `--kv-pool` already spill to RAM/NVMe, or is conversation cache the only tier?
- What is the actual per-token FP8 KV size on this exact checkpoint (verify 48 KiB)?
- Is there a looped-depth checkpoint/variant available, or is the current pack fixed-depth?
- Does TIR rollback operate on shared KV or per-round KV today?

---

## 6. Recommended next step

**Start M2**: build the Rust KV-tier sidecar prototype. It's low-risk, doesn't touch the pinned engine, and gives measurable telemetry on the tiering policy. Once M2 lands, M3 (looped-variant measurement) becomes a natural second step.
