#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$SCRIPT_DIR"

# Prefer the ultra-lightweight native Rust binary (~850 KB, ~15 MB RAM, <0.3% CPU)
# Set MODESTY_HOLOGRAM_ELECTRON=1 to force the Electron fallback window.
if [[ "${MODESTY_HOLOGRAM_ELECTRON:-0}" != "1" ]]; then
  for cand in \
    "$SCRIPT_DIR/../target/release/modesty-hologram" \
    "$HOME/.local/bin/modesty-hologram" \
    "$SCRIPT_DIR/../target/debug/modesty-hologram" \
    "$(command -v modesty-hologram 2>/dev/null || true)"; do
    if [[ -n "$cand" && -x "$cand" ]]; then
      exec "$cand" "$@"
    fi
  done
fi

needs_no_sandbox() {
  [[ "$(uname -s)" == "Linux" ]] || return 1
  local sb="$SCRIPT_DIR/node_modules/electron/dist/chrome-sandbox"
  if [[ -f "$sb" && -u "$sb" ]] && [[ "$(stat -c '%u' "$sb" 2>/dev/null || echo 1)" == "0" ]]; then
    return 1
  fi
  local unpriv_clone apparmor_unpriv
  unpriv_clone="$(cat /proc/sys/kernel/unprivileged_userns_clone 2>/dev/null || echo 1)"
  apparmor_unpriv="$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_userns 2>/dev/null || echo 0)"
  if [[ "$unpriv_clone" == "0" || "$apparmor_unpriv" == "1" ]]; then
    return 0
  fi
  return 1
}

ARGS=()
if needs_no_sandbox; then
  ARGS+=(--no-sandbox)
fi
ARGS+=(--enable-transparent-visuals --class=modesty-hologram)
exec "$SCRIPT_DIR/node_modules/.bin/electron" "${ARGS[@]}" "$SCRIPT_DIR/hologram-main.js" "$@"
