#!/usr/bin/env bash
# Unified atomic deploy + post-deploy smoke test for all Modesty services on onyx-linux.
#
# Builds the release workspace (modesty, modesty-relay, modesty-jobs, modesty-agy-mcp),
# atomically installs to Jeff's live binaries (+ modesty-demo and darbey when passwordless
# sudo is available), restarts all units, verifies every endpoint's HTTP 200 + build_git_sha
# parity + public Cloudflare hostnames, and rolls back automatically on failure.
#
# Usage:
#   deploy-modesty                 # full test + build + install + restart + smoke check
#   deploy-modesty --skip-tests    # skip cargo test (still runs desktop syntax check)
#   deploy-modesty --no-offline    # allow cargo network access if lockfile changed
set -euo pipefail

export PATH="$HOME/.local/bin:$HOME/.cargo/bin:$PATH"
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
export DBUS_SESSION_BUS_ADDRESS="${DBUS_SESSION_BUS_ADDRESS:-unix:path=$XDG_RUNTIME_DIR/bus}"

REPO_DIR="${MODESTY_REPO_DIR:-$HOME/modesty}"
LOCK_FILE="${MODESTY_DEPLOY_LOCK:-$HOME/.modesty/deploy-onyx.lock}"
SKIP_TESTS=false
OFFLINE_FLAG="--offline"

for arg in "$@"; do
  case "$arg" in
    --skip-tests) SKIP_TESTS=true ;;
    --no-offline) OFFLINE_FLAG="" ;;
    -h|--help)
      sed -n '2,12p' "$0"
      exit 0
      ;;
    *)
      echo "[deploy-modesty] Unknown argument: $arg" >&2
      exit 2
      ;;
  esac
done

mkdir -p "$(dirname "$LOCK_FILE")" "$HOME/.local/bin"
exec 9>"$LOCK_FILE"
if ! flock -n 9; then
  echo "[deploy-modesty] ERROR: another deploy is already running ($LOCK_FILE)." >&2
  exit 1
fi

cd "$REPO_DIR"
TARGET_SHA="$(git rev-parse --short HEAD)"
echo "[deploy-modesty] Target commit: $TARGET_SHA ($(git log -1 --format=%s HEAD))"

echo "[deploy-modesty] 1/5 Checking Desktop JS syntax..."
if [[ -f "$REPO_DIR/desktop/check.mjs" ]]; then
  (cd "$REPO_DIR/desktop" && node check.mjs)
fi

if [[ "$SKIP_TESTS" != "true" ]]; then
  echo "[deploy-modesty] 2/5 Running Rust workspace tests..."
  cargo test $OFFLINE_FLAG -q -p modesty-llm -p modesty-core -p modesty-gateways -p modesty-relay
else
  echo "[deploy-modesty] 2/5 Skipping Rust tests (--skip-tests)."
fi

echo "[deploy-modesty] 3/5 Building release workspace..."
cargo build --release $OFFLINE_FLAG --workspace

MODESTY_BIN="$REPO_DIR/target/release/modesty"
RELAY_BIN="$REPO_DIR/target/release/modesty-relay"
HAS_SUDO=false
if sudo -n true 2>/dev/null; then
  HAS_SUDO=true
fi

# Save rollback copies before overwriting anything
[[ -f "$HOME/.local/bin/modesty" ]] && cp -f "$HOME/.local/bin/modesty" "$HOME/.local/bin/modesty.last-good"
[[ -f "$HOME/.local/bin/modesty-relay" ]] && cp -f "$HOME/.local/bin/modesty-relay" "$HOME/.local/bin/modesty-relay.last-good"
if [[ "$HAS_SUDO" == "true" ]]; then
  sudo test -f /home/modesty-demo/bin/modesty && sudo cp -f /home/modesty-demo/bin/modesty /home/modesty-demo/bin/modesty.last-good
  sudo test -f /home/darbey/.local/bin/modesty && sudo cp -f /home/darbey/.local/bin/modesty /home/darbey/.local/bin/modesty.last-good
fi

rollback() {
  echo "[deploy-modesty] ROLLING BACK to .last-good binaries..." >&2
  if [[ -f "$HOME/.local/bin/modesty.last-good" ]]; then
    install -m 0755 "$HOME/.local/bin/modesty.last-good" "$HOME/.local/bin/modesty.rb.$$"
    mv -f "$HOME/.local/bin/modesty.rb.$$" "$HOME/.local/bin/modesty"
  fi
  if [[ -f "$HOME/.local/bin/modesty-relay.last-good" ]]; then
    install -m 0755 "$HOME/.local/bin/modesty-relay.last-good" "$HOME/.local/bin/modesty-relay.rb.$$"
    mv -f "$HOME/.local/bin/modesty-relay.rb.$$" "$HOME/.local/bin/modesty-relay"
  fi
  systemctl --user restart modesty.service modesty-relay.service modesty-sentinel.service || true
  if [[ "$HAS_SUDO" == "true" ]]; then
    if sudo test -f /home/modesty-demo/bin/modesty.last-good; then
      sudo install -o modesty-demo -g modesty-demo -m 0755 /home/modesty-demo/bin/modesty.last-good /home/modesty-demo/bin/modesty.rb.$$
      sudo mv -f /home/modesty-demo/bin/modesty.rb.$$ /home/modesty-demo/bin/modesty
      sudo systemctl restart modesty-demo.service || true
    fi
    if sudo test -f /home/darbey/.local/bin/modesty.last-good; then
      sudo install -o darbey -g darbey -m 0755 /home/darbey/.local/bin/modesty.last-good /home/darbey/.local/bin/modesty.rb.$$
      sudo mv -f /home/darbey/.local/bin/modesty.rb.$$ /home/darbey/.local/bin/modesty
      sudo -u darbey XDG_RUNTIME_DIR="/run/user/$(id -u darbey)" systemctl --user restart modesty.service || true
    fi
  fi
}

echo "[deploy-modesty] 4/5 Atomically installing binaries and restarting services..."
install -m 0755 "$MODESTY_BIN" "$HOME/.local/bin/modesty.new.$$"
mv -f "$HOME/.local/bin/modesty.new.$$" "$HOME/.local/bin/modesty"

install -m 0755 "$RELAY_BIN" "$HOME/.local/bin/modesty-relay.new.$$"
mv -f "$HOME/.local/bin/modesty-relay.new.$$" "$HOME/.local/bin/modesty-relay"

if [[ "$HAS_SUDO" == "true" ]]; then
  if sudo test -d /home/modesty-demo/bin; then
    sudo install -o modesty-demo -g modesty-demo -m 0755 "$MODESTY_BIN" "/home/modesty-demo/bin/modesty.new.$$"
    sudo mv -f "/home/modesty-demo/bin/modesty.new.$$" /home/modesty-demo/bin/modesty
  fi
  if sudo test -d /home/darbey/.local/bin; then
    sudo install -o darbey -g darbey -m 0755 "$MODESTY_BIN" "/home/darbey/.local/bin/modesty.new.$$"
    sudo mv -f "/home/darbey/.local/bin/modesty.new.$$" /home/darbey/.local/bin/modesty
  fi
else
  echo "[deploy-modesty] Note: passwordless sudo unavailable; skipping modesty-demo and darbey installs."
fi

systemctl --user daemon-reload
systemctl --user restart modesty.service modesty-relay.service modesty-sentinel.service
if [[ "$HAS_SUDO" == "true" ]]; then
  sudo systemctl restart modesty-demo.service
  sudo -u darbey XDG_RUNTIME_DIR="/run/user/$(id -u darbey)" systemctl --user restart modesty.service
fi

echo "[deploy-modesty] 5/5 Running post-deploy smoke & SHA parity checks..."
check_json_sha() {
  local label="$1"
  local url="$2"
  local body=""
  for _ in $(seq 1 15); do
    if body="$(curl -fsS --max-time 4 "$url" 2>/dev/null)"; then
      break
    fi
    sleep 1
  done
  if [[ -z "$body" ]]; then
    echo "[deploy-modesty] FAIL: $label ($url) unreachable" >&2
    return 1
  fi
  local got_sha
  got_sha="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); print(d.get("build_git_sha",""))' "$body" 2>/dev/null || true)"
  if [[ "$got_sha" != "$TARGET_SHA" ]]; then
    echo "[deploy-modesty] FAIL: $label build_git_sha='$got_sha' expected='$TARGET_SHA'" >&2
    return 1
  fi
  echo "  [OK] $label ($url) -> build_git_sha=$got_sha"
}

check_http_200() {
  local label="$1"
  local url="$2"
  local code="000"
  for _ in $(seq 1 10); do
    code="$(curl -sS -o /dev/null -w '%{http_code}' --max-time 6 "$url" 2>/dev/null || echo 000)"
    if [[ "$code" == "200" ]]; then
      echo "  [OK] $label ($url) -> HTTP 200"
      return 0
    fi
    sleep 1
  done
  echo "[deploy-modesty] FAIL: $label ($url) returned HTTP $code (expected 200)" >&2
  return 1
}

FAILED=0
check_json_sha "modesty :8790"       "http://127.0.0.1:8790/api/health" || FAILED=1
check_json_sha "modesty-relay :8795" "http://127.0.0.1:8795/healthz"    || FAILED=1
if [[ "$HAS_SUDO" == "true" ]]; then
  check_json_sha "modesty-demo :8793" "http://127.0.0.1:8793/api/health" || FAILED=1
  check_json_sha "darbey :8800"       "http://127.0.0.1:8800/api/health" || FAILED=1
fi
check_http_200 "public modesty.onyxisystems.com" "https://modesty.onyxisystems.com/" || FAILED=1
check_http_200 "public demo.onyxisystems.com"    "https://demo.onyxisystems.com/"    || FAILED=1

if [[ "$FAILED" -ne 0 ]]; then
  rollback
  exit 1
fi

echo "[deploy-modesty] SUCCESS: all Modesty services live and verified at $TARGET_SHA."
