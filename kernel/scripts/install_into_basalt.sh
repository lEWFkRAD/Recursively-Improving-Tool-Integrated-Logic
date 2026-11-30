#!/usr/bin/env bash
# Safely install TIR Kernel v4 into a Basalt v0.5.6 checkout with automatic backup & test verification.
# Usage: ./kernel/scripts/install_into_basalt.sh /path/to/basalt-0.5.6-32slot [/path/to/venv/bin/python3]
set -euo pipefail

if [ $# -lt 1 ]; then
    echo "Usage: $0 <BASALT_DIR> [PYTHON_BIN]" >&2
    exit 1
fi

BASALT_DIR="$(realpath "$1")"
PY_BIN="${2:-python3}"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
STAMP="$(date +%Y%m%d-%H%M%S)"
BACKUP_DIR="${BASALT_DIR}/../backup-pre-tir-v4-${STAMP}"

if [ ! -d "${BASALT_DIR}/serve" ]; then
    echo "ERROR: ${BASALT_DIR}/serve not found" >&2
    exit 1
fi

echo "[1/4] Backing up ${BASALT_DIR}/serve -> ${BACKUP_DIR}/serve"
mkdir -p "${BACKUP_DIR}"
cp -a "${BASALT_DIR}/serve" "${BACKUP_DIR}/serve"

echo "[2/4] Applying TIR Kernel v4 patch..."
if patch -p0 --dry-run --forward -d "${BASALT_DIR}/serve" < "${REPO_ROOT}/kernel/patches/basalt_pre_tir_to_v4.patch" >/dev/null 2>&1; then
    patch -p0 --forward -d "${BASALT_DIR}/serve" < "${REPO_ROOT}/kernel/patches/basalt_pre_tir_to_v4.patch"
else
    echo "  Note: pre-TIR patch did not apply cleanly (maybe v3 is already installed); copying drop-in TIR modules..."
    for f in tir_policy.py tir_shadow.py tir_worker.py tir_kernel.py calc.py tests/test_tir_kernel.py; do
        cp "${REPO_ROOT}/kernel/serve/${f}" "${BASALT_DIR}/serve/${f}"
    done
    echo "  Check kernel/patches/basalt_v3_to_v4.patch if service.py/config.py/server.py need updating."
fi

echo "[3/4] Running TIR Kernel v4 + calc + security unit tests..."
(
    cd "${BASALT_DIR}"
    "${PY_BIN}" -m unittest serve.tests.test_tir_kernel serve.tests.test_python_calc serve.tests.test_security -q
)

echo "[4/4] Done! Backup preserved at: ${BACKUP_DIR}"
echo "Next: add --tir-kernel-token-file, --tir-local-mode both, --tir-hindsight-url http://127.0.0.1:9177 to your Basalt launcher and restart."
