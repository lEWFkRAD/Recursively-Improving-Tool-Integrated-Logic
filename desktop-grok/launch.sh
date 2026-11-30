#!/usr/bin/env bash
set -euo pipefail
APP_DIR="/home/jeffrey-watts/modesty/desktop-grok"
export MODESTY_API_URL="${MODESTY_API_URL:-http://127.0.0.1:8790}"

# Ensure modesty daemon is reachable (systemd --user manages it, fallback check).
if ! curl -sf "${MODESTY_API_URL}/api/status" >/dev/null 2>&1; then
  systemctl --user start modesty.service >/dev/null 2>&1 || true
fi

exec "${APP_DIR}/node_modules/.bin/electron" --no-sandbox "${APP_DIR}" "$@"
