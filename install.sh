#!/bin/bash
# Modesty installer — downloads the right binary for your platform
set -euo pipefail

REPO="lEWFkRAD/modesty"
VERSION="v0.1.0"
INSTALL_DIR="${HOME}/.local/bin"

# Detect platform
OS=$(uname -s | tr '[:upper:]' '[:lower:]')
ARCH=$(uname -m)

case "${OS}-${ARCH}" in
  linux-x86_64)
    BINARY="modesty-Linux-X64"
    ;;
  darwin-arm64)
    BINARY="modesty-macOS-ARM64"
    ;;
  darwin-x86_64)
    BINARY="modesty-macOS-X64"
    ;;
  *)
    echo "Error: unsupported platform ${OS}-${ARCH}"
    echo "Windows users: download modesty-Windows-X64.exe from the release page."
    echo "Other platforms: build from source or wait for a future release."
    exit 1
    ;;
esac

URL="https://github.com/${REPO}/releases/download/${VERSION}/${BINARY}"

echo "Downloading Modesty ${VERSION} for ${OS}-${ARCH}..."
mkdir -p "${INSTALL_DIR}"
curl -fsSL "${URL}" -o "${INSTALL_DIR}/modesty"
chmod +x "${INSTALL_DIR}/modesty"

echo "Installed to ${INSTALL_DIR}/modesty"
echo "Make sure ${INSTALL_DIR} is in your PATH, then run: modesty --version"