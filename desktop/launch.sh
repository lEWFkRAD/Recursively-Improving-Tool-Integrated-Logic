#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$SCRIPT_DIR"
# Transparent visuals only when glass mode is on (env or desktop prefs);
# with glass off the flag just costs XWayland/software-compositing CPU.
ARGS=(--no-sandbox)
PREFS_FILE="${HOME}/.modesty/desktop-prefs.json"
if [[ "${MODESTY_GLASS_WINDOW:-}" == "1" ]] || grep -Eq '"glassWindow"[[:space:]]*:[[:space:]]*true' "$PREFS_FILE" 2>/dev/null; then
  ARGS+=(--enable-transparent-visuals)
fi
exec "$SCRIPT_DIR/node_modules/.bin/electron" "${ARGS[@]}" "$SCRIPT_DIR" "$@"
