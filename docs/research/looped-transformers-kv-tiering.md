# Looped Transformers + TIR/RSI + Tiered KV — Research & Engine Design

**Date:** 2026-12-03 · **Scope:** Onyx-Linux / Basalt TIR + RSI stack

## 1. Looped transformers (recurrent depth)

A looped transformer reuses the same transformer block across multiple passes
("rounds") instead of stacking distinct layers. Hidden states from round N
become input to round N+1. Examples: Universal Transformers (2018), Ouro
(ByteDance, Oct 2025), Nanbeige 4.2 (same 22-layer stack twice), NVIDIA Dory
(input block + recurrent core + output block).

Key property: **extra computation without extra parameters**. But serving cost
grows: every round produces attention KV states, so naive per-round caching
bounds batch size hard.

### KV growth in looped models
- Naive per-layer + per-round cache: a single 128K request can not fit at all
  (DeepSeek-V4.1-Flash, 8 rounds, 4xGB200 node).
- **Looped CED** (alphaXiv 2611.13378, Nov 2026): place the loop in a sparse
  causal **encoder** that produces global KV, not in the decoder. Train the
  encoder loop under stochastic recurrence depth so rounds converge to a
  fixed point. Every round then shares the last round's KV — zero round-wise
  KV growth.
  - Matches unlooped minimal-memory footprint, recovers 86-93% of looped
    gain with **1/6 of global KV**.
  - Fits 38 x 128K requests vs 0 naive, ~3.6x throughput on 8K prompts.
- Token-level routing (Mixture-of-Recursions): different token positions get
  different recursive depths — useful for adaptive compute.

### Implication for our engine
If/when the Basalt backend supports recurrent depth (or we build a looped
variant), the win is **more depth per parameter** — but only pays off at
serving time if KV is shared across rounds. Otherwise the KV cache explodes
with loop count.

## 2. TIR + RSI interaction

- **TIR Kernel v4** (`kernel/serve/tir_*.py`) runs inside the decode pass:
  read-only tools, `fork_think`, `sandbox_patch`/`sandbox_test`, corpus
  n-gram drafting, **Live KV Rollback**, **In-KV Context Folding**.
- **RSI** (`rsi/`) compiles specialist MoE experts from session traces —
  nightly/weekly, gated by blind eval. Frozen routers/attention/L0-L5.
- Both are **KV-centric**: TIR's rollback rewinds `prompt` in GPU KV; RSI
  freezes weights but reads/writes the same session KV.

**Design hook:** a looped-depth engine should treat the recurrent core as the
TIR-hosting region — TIR hops happen inside the loop, and rollback/folding
should operate on the *shared* KV, not per-round KV.

## 3. KV cache tiering (RAM / NVMe)

Current state: 12 slots x 262K context, FP8 KV, `--kv-pool`, plus a 16 GiB RAM
conversation cache (16 slots, 2K min tokens) + 24 GiB disk cache.

This is already a **partial tier** (GPU VRAM -> RAM -> NVMe), but:
- Conversation cache is **prefix/session** reuse, not per-token KV overflow.
- No policy for *speculative* or *folded* KV spilling.
- No looped-depth awareness.

### What the research says
- **BasinKV** (Zellige, Dec 2026): drop-in offload of KV to RAM + NVMe across
  llama.cpp / SGLang / vLLM. Eases long-context limits; benchmarks pending.
- **KVSwap** (Nov 2025): disk-aware offload for on-device; NVMe ~1.8 GB/s,
  eMMC ~250 MB/s.
- **py-kvcache**: even a 3B model uses ~112 KiB/token; 80K context ~= 8.75 GiB.
  Long contexts quickly overflow VRAM.
- Straight-line rule: **RAM first, then NVMe**, keep hot KV (recent window +
  shared loop prefix) on GPU, spill cold/folded segments down.

### Tiered policy (proposed)
1. **GPU VRAM**: active decode window + shared loop prefix + TIR working set.
2. **Host RAM**: recent session KV, conversation-cache prefixes, folded digests.
3. **NVMe**: cold/archived session KV, deep history, RSI trace-derived digests.

## 4. Proposed engine shape

A small Rust engine (`~/basalt-tir-rsi` or a new sibling) that:

1. **Hosts a looped-depth core** — same block reused N rounds; TIR hops happen
   inside the loop; rollback/fold operate on shared KV.
2. **Tiers KV** — GPU -> RAM -> NVMe, with a hot/cold policy keyed on TIR
   working set and session recency.
3. **Feeds RSI** — session traces + folded digests go to the RSI pipeline for
   specialist-expert compilation; RSI experts are frozen into the looped core.
4. **Stays thin** — Modesty remains the outer membrane; engine is the GPU/KV
   service.

### MVP milestones
- **M1 (design)**: this doc + a KV-tier policy sketch.
- **M2 (prototype)**: Rust crate that wraps the pinned Basalt engine, adds a
  RAM/NVMe KV tier sidecar, and exposes tier telemetry.
- **M3 (looped variant)**: if a looped-depth model/checkpoint is available,
  run it through the same tiered path and measure KV-per-token vs naive.
- **M4 (RSI hookup)**: fold RSI digests into the RAM tier so nightly
  consolidation reads warm KV.

## 5. Open questions
- Is the pinned Inkling checkpoint looped/recurrent-depth native, or
  fixed-depth? (Need to check model config.)
- Does Basalt's `--kv-pool` already spill to RAM/NVMe, or is conversation
  cache the only tier?
- What's the actual per-token FP8 KV size on this model?

## 6. Confirmed facts (2026-12-03)

- **Model IS a looped transformer**: `Inkling2LoopForConditionalGeneration`.
  24 layers, hidden 2304, 8 KV heads, head_dim 128, sliding window 1024,
  128 experts/layer (8 active), MoE, 26.56B stored / 2.71B active params.
- **Native context**: 1,048,576 tokens (pack-stated). Production cap: 262,144.
- **KV layout**: FP8, `--kv-pool`, 12 slots x 262K.
- **Per-token KV size**: 24 layers x 8 KV heads x 128 head_dim x 2 (K+V) x 1 byte (FP8)
  = **49,152 bytes = 48 KiB/token**.
- **12 slots x 262K** = **~144 GiB KV** — far beyond the ~10-12 GiB VRAM headroom
  after weights (~19 GiB model) + reserve. This is the real pressure point.
- **Current tiering**: GPU KV pool + 16 GiB RAM conversation cache (16 slots,
  2K min tokens) + 24 GiB NVMe disk cache. Prefix/session reuse only, not
  per-token KV overflow.

## 7. Key insight

The model is already looped (recurrent depth), but the serving stack treats it
as a fixed-depth model and never exploits the loop structure for KV sharing.
Per the Looped CED paper, if rounds share final-round KV, a 128K request that
cannot fit naively could fit in 1/6 the global KV. The current 144 GiB KV pool
for 12 slots is largely **per-layer, per-slot** — not loop-aware.

**Opportunity**: a loop-aware KV manager that (a) shares KV across loop rounds
and (b) tiers the overflow GPU->RAM->NVMe, could fit far more concurrent
sessions on the same VRAM.
