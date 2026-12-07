# Qwen4-35B-A3B on the RTX 3090 (forge) — runtime proof kit

Receipts and reproducible scripts for **MOD-5**: running quantized **Qwen4-35B-A3B** (`UD-IQ2_XXS`) on a 24 GB **RTX 3090** (`sm_86`, ZOTAC Trinity OC, VBIOS `94.02.42.80.9F`) at **4 concurrent sessions × 96K context (`98,304` tokens/slot)** via `llama.cpp v1.1.1`, plus the full root-cause proof and mitigation for the recurring `Xid 62` crashes.

## What's here
- `serve-qwen4-3090.sh` — launches `llama-server` (`llama.cpp v1.1.1`) with `UD-IQ2_XXS`, **4 parallel slots × 96K guaranteed context** (`--parallel 4 --kv-unified --kv-unified-per-slot 98304`, `q8_0` KV, Flash Attention `on`).
- `soak.sh` — N-round single-stream generation soak that checks kernel logs for new Xids each round and halts on the first one. Usage: `soak.sh [rounds]`.
- `stress-96k.py` — 3-phase long-context & concurrency stress test (`4× ~20K` concurrent prefill+decode, `1× ~66K` single-session context, and a 12-round `4×` concurrent soak) with GPU telemetry and Xid guard.

## Requirements
- `llama.cpp` **v1.1.1 or newer**. Older builds (e.g. `b12651`) reject the model with `unknown pre-tokenizer type: 'qwen4'`; `v1.1.1` added native `qwen4exp` support and `--kv-unified-per-slot`.
  Build: `cmake -B build -DGGML_CUDA=ON && cmake --build build --target llama-server`.
- Model: `unsloth/Qwen4-35B-A3B-GGUF`, quant `UD-IQ2_XXS` (~22 GiB on disk across 2 shards). Point `MODEL` in `serve-qwen4-3090.sh` at shard 1 of 2.

---

## RTX 3090 `Xid 62` Root-Cause Investigation (2026-12-07)

Earlier crashes on forge (`14× Xid 62` PMU RISC-V halts on `595.99.02` with GSP disabled, plus `Xid 119/175/79` on `595.99.02-open`) initially looked like backside GDDR6X overheating or a `595.99.02` PMU regression. Controlled isolation on a **fresh cold power-off** and upgraded driver **`595.112.07`** ruled out both and pinned down the real cause:

### 1. Driver `595.112.07` + Cold-Boot Bisect (`1695 MHz` / `280 W` cap)
| Stage | Workload | Duration | Result |
|---|---|---|---|
| **1** | Live Qwen4 `:8094` (`4×` concurrent bursts + idle dips) | 33 s | **PASS** (`~241 tok/s`, `223 W`, `38°C`, `0` Xids) |
| **2A** | `gpustress mem` 18 GiB @ **280 W** (100% VRAM BW) | 180 s | **PASS** (`4,013` passes / ~144 TiB R/W, `0` bit errors, `0` Xids, `49°C`) |
| **2B** | `gpustress mem` 18 GiB @ **200 W** (exact Dec 3 reproducer) | 180 s | **PASS** (`2,536` passes / ~91 TiB R/W, `0` bit errors, `0` Xids, `43°C`) |
| **2C** | `gpustress compute` @ **280 W** (4 bytes VRAM, pure FMA) | **< 1 s** | **CRASH — `Xid 62, 32545ce1 00014658 ...`** → watchdog reboot |

At the exact crash instant in Stage 2C:
```text
11:25:20.782  12.29 W, 32°C, fans 62%, SM 210 MHz, mem 405 MHz, 0% util, 25 MiB, P8
11:25:21      NVRM: Xid (PCI:0000:01:00): 62, 32545ce1 00014658 00000000 202cbd66 202cbbf2 202cafc0 202e5b10 202cde42
```

### 2. What This Proves
- **Not a `595.99.02` driver bug:** `Xid 62` reproduced on **`595.112.07`** (the lower 28 bits of `w0` reflect the driver build CL: `0x24b06ec` on `595.99.02` → `0x2545ce1` on `595.112.07`; upper nibble is the RISC-V exception code: `0x0`, `0x3`, `0xd`).
- **Not GDDR6X overheating or bad VRAM:** The card passed **6 consecutive minutes** of 18 GiB max-bandwidth VRAM fill/verify (~235 TiB R/W, `0` bit errors, `0` Xids), then died in **< 1 s** on a 4-byte FMA kernel at `32°C`.
- **Root cause — microsecond `di/dt` transient power droop on a 750 W PSU:** Forge runs an AMD Ryzen 7 9800X3D + 4× DDR5 + 8 active VMs + RTX 3090 on a **750 W PSU**. Software power limits (`nvidia-smi -pl 280`) only average over milliseconds and cannot stop GA102's <1 ms `500–650 W` inrush spike when jumping straight from `12 W` P8 idle into `1695 MHz` FMA load. When the 12 V rail droops just short of PSU OCP, the PMU RISC-V / VRM browns out (`Xid 62`).

### 3. Verified Mitigation (`1450 MHz` max SM clock / `250 W` cap)
Power limits don't cap peak V/F voltage, but **SM clock caps (`-lgc`) do** (reducing peak $C V^2 f$ inrush current):
```bash
sudo nvidia-smi -pm 1
sudo nvidia-smi -pl 250
sudo nvidia-smi -lgc 210,1450
sudo nvidia-smi -lmc 405,9501
```
Re-running the exact same **Stage 2C (`gpustress compute` from P8 idle)** with `1450 MHz / 250 W`:
- **PASS — 60 s / 546 launches, `0` Xids** (`167 W` steady, `40°C`, `1440 MHz`, `0x0` no power-cap throttling).
- **Hardware permanent fix:** verify two separate dedicated 8-pin PCIe cables from the PSU (no daisy-chain) and upgrade to a **1000 W ATX 3.0 / 3.1 PSU** before lifting the clock cap.
- **Note on warm resets:** after an `Xid 62`, a warm reboot (`0xCF9`) can leave the PMU wedged; always perform a full cold power-off (PSU off ~30 s) after a fatal `Xid 62`.

---

## Measured Qwen4-35B-A3B Results (`595.112.07`, `1450 MHz` / `250 W`, `4 × 96K`)

Config: `--parallel 4 --kv-unified --kv-unified-per-slot 98304 --flash-attn on --cache-type-k q8_0 --cache-type-v q8_0`
- **Unified KV pool:** `393,216` tokens (`4` simultaneous slots × `98,304` tokens guaranteed per slot; ~`17.9 MiB` per 1K `q8_0` KV tokens).
- **VRAM footprint:** `18,090–18,154 MiB` used / **`6,284 MiB` free** of `24,576 MiB`.

### 3-Phase Long-Context & Concurrency Stress Test (`stress-96k.py`, 2026-12-07)
| Phase | Workload | Result | GPU Telemetry |
|---|---|---|---|
| **Baseline (32K, 1695 MHz)** | 20-round single-stream soak (Hermes, `595.99.02`) | **PASS** (`~109 tok/s` single, `~241 tok/s` 4×) | `213–223 W`, `38–40°C`, `11.8 GiB`, **0 Xids** |
| **4× Speed @ 1450 MHz** | 4× concurrent (`96` tok each, 3 rounds) | **PASS** (`221.1 tok/s` combined, ~92% of 1695 MHz) | `187 W` (-36 W), `35°C`, **0 Xids** |
| **Phase A — 4× Long-Context** | 4 simultaneous `19,566`-token prompts (**`78,264` active tokens**) | **PASS** — `27.6 s` wall (~`2,835 tok/s` combined prefill) | `213 W`, `38°C`, `1440 MHz`, `18.2 GiB`, **0 Xids** |
| **Phase B — Single >64K** | 1× **`66,070`-token** prompt + decode | **PASS** — `23.6 s` wall (~`2,800 tok/s` prefill) | `233 W`, `42°C`, fans `92%`, `18.2 GiB`, **0 Xids** |
| **Phase C — Sustained Soak** | 12 rounds × 4 concurrent sessions (with mid-soak idle dip) | **PASS** — `139.8 tok/s` avg on short 2-sentence replies | `188–199 W`, `40°C`, `18.2 GiB`, **0 Xids** |
