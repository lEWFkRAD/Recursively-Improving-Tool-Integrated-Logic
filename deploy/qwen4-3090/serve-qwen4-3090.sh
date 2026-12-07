#!/usr/bin/env bash
# Qwen4-35B-A3B (UD-IQ2_XXS) on an RTX 3090 (24 GB) via llama.cpp v1.1.1+.
# Verified 2026-12-07 on driver 595.112.07 with 4x 96K full-context slots:
#   - 18.1 GiB VRAM used / 6.3 GiB free (393,216 unified q8_0 KV pool)
#   - On 750 W PSUs, cap max SM clock + power before starting to avoid GA102
#     microsecond transient droops (Xid 62):
#       sudo nvidia-smi -pm 1 -pl 250 -lgc 210,1450 -lmc 405,9501
set -euo pipefail

LLAMA="${LLAMA:-$HOME/buildtmp/llama-v1/build-qwen4/bin/llama-server}"
MODEL="${MODEL:-$HOME/models/qwen4-35b-a3b/UD-IQ2_XXS/Qwen4-35B-A3B-UD-IQ2_XXS-00001-of-00002.gguf}"
HOST="${HOST:-127.0.0.1}"
PORT="${PORT:-8094}"
PARALLEL="${PARALLEL:-4}"
CTX_PER_SLOT="${CTX_PER_SLOT:-98304}"

exec "$LLAMA" \
  --model "$MODEL" \
  --alias qwen4-35b-a3b \
  --host "$HOST" \
  --port "$PORT" \
  --n-gpu-layers 999 \
  --parallel "$PARALLEL" \
  --kv-unified \
  --kv-unified-per-slot "$CTX_PER_SLOT" \
  --flash-attn on \
  --cache-type-k q8_0 \
  --cache-type-v q8_0 \
  --temp 0.7 \
  --jinja \
  --no-mmproj-offload
