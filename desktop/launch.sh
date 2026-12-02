#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$SCRIPT_DIR"
exec "$SCRIPT_DIR/node_modules/.bin/electron" --no-sandbox --enable-transparent-visuals "$SCRIPT_DIR" "$@"
