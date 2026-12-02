#!/usr/bin/env bash
set -euo pipefail

REPO_DIR="${MODESTY_REPO_DIR:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
BIN_PATH="$REPO_DIR/target/release/modesty"
BACKUP_BIN="$REPO_DIR/target/release/modesty.last-good"
COMMIT_MSG="${1:-self-evolve: verified harness update}"
DO_RESTART="${2:-false}"
UI_ONLY="${3:-false}"

cd "$REPO_DIR"

echo "[self_rebuild] 1/4 Checking Desktop GUI syntax..."
node --check "$REPO_DIR/desktop/main.js"
node --check "$REPO_DIR/desktop/preload.js"
node --check "$REPO_DIR/desktop/renderer/app.js"
echo "[self_rebuild] Desktop UI syntax OK."

if [[ "$UI_ONLY" != "true" ]]; then
  echo "[self_rebuild] 2/4 Backing up last-known-good binary & running Rust tests..."
  if [[ -f "$BIN_PATH" ]]; then
    cp -f "$BIN_PATH" "$BACKUP_BIN"
  fi
  cargo test --offline --manifest-path "$REPO_DIR/Cargo.toml" -q
  echo "[self_rebuild] All Rust tests passed."

  echo "[self_rebuild] 3/4 Building release binary (--offline)..."
  cargo build --release --offline --manifest-path "$REPO_DIR/Cargo.toml" -q
  echo "[self_rebuild] Release build complete: $BIN_PATH"
else
  echo "[self_rebuild] 2-3/4 UI-only mode: skipped Rust rebuild."
fi

echo "[self_rebuild] 4/4 Recording git checkpoint..."
if [[ -d "$REPO_DIR/.git" ]]; then
  git add -A
  if ! git diff --cached --quiet; then
    git commit -m "$COMMIT_MSG" >/dev/null
    REV="$(git rev-parse --short HEAD)"
    echo "[self_rebuild] Committed verified changes at $REV ($COMMIT_MSG)."
  else
    echo "[self_rebuild] No file changes to commit."
  fi
fi

if [[ "$DO_RESTART" == "true" ]]; then
  echo "[self_rebuild] Scheduling health-checked restart of modesty.service (in 1.5s)..."
  nohup bash -c '
    sleep 1.5
    export XDG_RUNTIME_DIR="/run/user/$(id -u)"
    export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
    systemctl --user restart modesty.service
    sleep 2.5
    if ! curl -sf http://127.0.0.1:8790/api/status >/dev/null 2>&1; then
      if [[ -f "'"$BACKUP_BIN"'" ]]; then
        cp -f "'"$BACKUP_BIN"'" "'"$BIN_PATH"'"
        systemctl --user restart modesty.service
      fi
    fi
  ' >/tmp/modesty-self-reload.log 2>&1 </dev/null &
  echo "[self_rebuild] Safe reload scheduled (auto-rollback armed if health check fails)."
fi

echo "[self_rebuild] SUCCESS."
