#!/usr/bin/env bash
set -euo pipefail

REPO_DIR="${MODESTY_REPO_DIR:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
BIN_PATH="$REPO_DIR/target/release/modesty"
INSTALL_BIN="${MODESTY_INSTALL_BIN:-$HOME/.local/bin/modesty}"
BACKUP_BIN="${INSTALL_BIN}.last-good"
MODESTY_BIND="${MODESTY_BIND:-127.0.0.1:8790}"
RELOAD_LOG="${MODESTY_RELOAD_LOG:-$HOME/.modesty/self-reload.log}"
COMMIT_MSG="${1:-self-evolve: verified harness update}"
DO_RESTART="${2:-false}"
UI_ONLY="${3:-false}"

cd "$REPO_DIR"

echo "[self_rebuild] 1/4 Checking Desktop GUI syntax..."
node --check "$REPO_DIR/desktop/main.js"
node --check "$REPO_DIR/desktop/preload.js"
node --check "$REPO_DIR/desktop/renderer/app.js"
if [[ -d "$REPO_DIR/desktop/renderer/modules" ]]; then
  shopt -s nullglob
  for mod_js in "$REPO_DIR"/desktop/renderer/modules/*.js; do
    node --check "$mod_js"
  done
  shopt -u nullglob
fi
echo "[self_rebuild] Desktop UI syntax OK."

if [[ "$UI_ONLY" != "true" ]]; then
  echo "[self_rebuild] 2/4 Backing up last-known-good binary & running Rust tests..."
  mkdir -p "$(dirname "$INSTALL_BIN")"
  if [[ -f "$INSTALL_BIN" ]]; then
    cp -f "$INSTALL_BIN" "$BACKUP_BIN"
  elif [[ -f "$BIN_PATH" ]]; then
    cp -f "$BIN_PATH" "$BACKUP_BIN"
  fi
  cargo test --offline --manifest-path "$REPO_DIR/Cargo.toml" -q
  echo "[self_rebuild] All Rust tests passed."

  echo "[self_rebuild] 3/4 Building & atomically installing release binary (--offline)..."
  cargo build --release --offline --manifest-path "$REPO_DIR/Cargo.toml" -q
  TMP_INSTALL="${INSTALL_BIN}.new.$$"
  install -m 0755 "$BIN_PATH" "$TMP_INSTALL"
  mv -f "$TMP_INSTALL" "$INSTALL_BIN"
  echo "[self_rebuild] Release binary installed atomically: $INSTALL_BIN"
else
  echo "[self_rebuild] 2-3/4 UI-only mode: skipped Rust rebuild."
fi

echo "[self_rebuild] 4/4 Recording git checkpoint..."
if [[ -d "$REPO_DIR/.git" ]]; then
  git add -u
  if ! git diff --cached --quiet; then
    git commit -m "$COMMIT_MSG" >/dev/null
    REV="$(git rev-parse --short HEAD)"
    echo "[self_rebuild] Committed verified changes at $REV ($COMMIT_MSG)."
  else
    echo "[self_rebuild] No tracked file changes to commit."
  fi
fi

if [[ "$DO_RESTART" == "true" ]]; then
  echo "[self_rebuild] Scheduling health-checked restart of modesty.service (in 1.5s)..."
  mkdir -p "$(dirname "$RELOAD_LOG")"
  export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
  export DBUS_SESSION_BUS_ADDRESS="${DBUS_SESSION_BUS_ADDRESS:-unix:path=$XDG_RUNTIME_DIR/bus}"

  WATCHDOG_SCRIPT='
    exec >>"$RELOAD_LOG" 2>&1
    echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] self-reload watchdog started (bind=$MODESTY_BIND)"
    sleep 1.5
    systemctl --user restart modesty.service
    sleep 2.5
    probe_addr="${MODESTY_BIND#http://}"
    probe_addr="${probe_addr#https://}"
    probe_addr="${probe_addr/#0.0.0.0:/127.0.0.1:}"
    health_url="http://${probe_addr}/api/health"
    if ! curl -sf "$health_url" >/dev/null 2>&1; then
      echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] health probe FAILED ($health_url) — rolling back to $BACKUP_BIN"
      if [[ -f "$BACKUP_BIN" ]]; then
        tmp_rb="${INSTALL_BIN}.rollback.$$"
        install -m 0755 "$BACKUP_BIN" "$tmp_rb"
        mv -f "$tmp_rb" "$INSTALL_BIN"
        systemctl --user restart modesty.service
        echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] rollback complete"
      else
        echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] rollback skipped: $BACKUP_BIN not found"
      fi
    else
      echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] health probe OK ($health_url)"
    fi
  '

  if command -v systemd-run >/dev/null 2>&1 && systemd-run --user --scope --quiet true 2>/dev/null; then
    BACKUP_BIN="$BACKUP_BIN" INSTALL_BIN="$INSTALL_BIN" MODESTY_BIND="$MODESTY_BIND" RELOAD_LOG="$RELOAD_LOG" \
      systemd-run --user --scope --quiet bash -c "$WATCHDOG_SCRIPT" >/dev/null 2>&1 </dev/null &
  else
    BACKUP_BIN="$BACKUP_BIN" INSTALL_BIN="$INSTALL_BIN" MODESTY_BIND="$MODESTY_BIND" RELOAD_LOG="$RELOAD_LOG" \
      setsid bash -c "$WATCHDOG_SCRIPT" >/dev/null 2>&1 </dev/null &
  fi
  echo "[self_rebuild] Safe reload scheduled (auto-rollback armed; log: $RELOAD_LOG)."
fi

echo "[self_rebuild] SUCCESS."
