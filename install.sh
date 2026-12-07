#!/bin/bash
# Modesty installer — downloads the right binary for your platform
set -euo pipefail

REPO="lEWFkRAD/modesty"
VERSION="v0.1.0"
INSTALL_DIR="${HOME}/.local/bin"

# Detect platform
OS=$(uname -s | tr '[:upper:]' '[:lower:]')
ARCH=$(uname -m)



URL="https://github.com/${REPO}/releases/download/${VERSION}/${BINARY}"

echo "Downloading Modesty ${VERSION} for ${OS}-${ARCH}..."
mkdir -p "${INSTALL_DIR}"
curl -fsSL "${URL}" -o "${INSTALL_DIR}/modesty"
chmod +x "${INSTALL_DIR}/modesty"

echo "Installed to ${INSTALL_DIR}/modesty"
echo "Make sure ${INSTALL_DIR} is in your PATH, then run: modesty --version"