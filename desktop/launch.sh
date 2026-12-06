#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$SCRIPT_DIR"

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
  echo "[modesty-desktop] Notice: Linux kernel/AppArmor restricts unprivileged userns and chrome-sandbox is not SUID root; falling back to --no-sandbox." >&2
  ARGS+=(--no-sandbox)
fi

# Transparent visuals only when glass mode is on (env or desktop prefs);
# with glass off the flag just costs XWayland/software-compositing CPU.
PREFS_FILE="${HOME}/.modesty/desktop-prefs.json"
if [[ "${MODESTY_GLASS_WINDOW:-}" == "1" ]] || grep -Eq '"glassWindow"[[:space:]]*:[[:space:]]*true' "$PREFS_FILE" 2>/dev/null; then
  ARGS+=(--enable-transparent-visuals)
fi
exec "$SCRIPT_DIR/node_modules/.bin/electron" "${ARGS[@]}" "$SCRIPT_DIR" "$@"
