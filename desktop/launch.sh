#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
export MODESTY_DESKTOP_DIR="$SCRIPT_DIR"

for cand in \
  "$SCRIPT_DIR/../target/release/modesty-desktop" \
  "$HOME/.local/bin/modesty-desktop" \
  "$SCRIPT_DIR/../target/debug/modesty-desktop" \
  "$(command -v modesty-desktop 2>/dev/null || true)"; do
  if [[ -n "$cand" && -x "$cand" ]]; then
    exec "$cand" "$@"
  fi
done

echo "[modesty-desktop] native modesty-desktop binary not found; build with: cargo build --release -p modesty-desktop" >&2
exit 1
