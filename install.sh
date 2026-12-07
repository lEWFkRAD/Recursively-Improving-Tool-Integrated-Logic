#!/bin/bash
# Modesty installer: downloads the right prebuilt binary for your platform.
set -euo pipefail

REPO="lEWFkRAD/modesty"
VERSION="${MODESTY_VERSION:-v0.1.0}"
INSTALL_DIR="${MODESTY_INSTALL_DIR:-${HOME}/.local/bin}"

OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
ARCH="$(uname -m)"

case "${OS}-${ARCH}" in
  linux-x86_64)
    BINARY="modesty-Linux-X64"
    ;;
  darwin-arm64)
    BINARY="modesty-macOS-ARM64"
    ;;
  *)
    echo "Error: unsupported platform ${OS}-${ARCH}." >&2
    echo "Windows users: download modesty-Windows-X64.exe from https://github.com/${REPO}/releases/tag/${VERSION}" >&2
    echo "Other platforms: build from source with 'cargo build --release'." >&2
    exit 1
    ;;
esac

URL="https://github.com/${REPO}/releases/download/${VERSION}/${BINARY}"

echo "Downloading Modesty ${VERSION} for ${OS}-${ARCH}..."
mkdir -p "${INSTALL_DIR}"
TMP="$(mktemp "${INSTALL_DIR}/.modesty.XXXXXX")"
trap 'rm -f "${TMP}"' EXIT
curl -fsSL "${URL}" -o "${TMP}"
chmod +x "${TMP}"
mv "${TMP}" "${INSTALL_DIR}/modesty"

echo "Installed to ${INSTALL_DIR}/modesty"
if ! command -v modesty >/dev/null 2>&1; then
  echo "Add ${INSTALL_DIR} to your PATH, then run: modesty --version"
else
  "${INSTALL_DIR}/modesty" --version
fi
