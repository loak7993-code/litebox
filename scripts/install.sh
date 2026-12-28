#!/usr/bin/env bash
# Install a prebuilt LiteBox release binary (Linux).
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/loak7993-code/litebox/main/scripts/install.sh | bash
# Environment:
#   LITEBOX_VERSION  release tag to install (default: latest, e.g. v0.2.0)
#   LITEBOX_BIN_DIR  destination directory (default: $HOME/.local/bin)
set -euo pipefail

REPO="loak7993-code/litebox"
VERSION="${LITEBOX_VERSION:-latest}"
BIN_DIR="${LITEBOX_BIN_DIR:-$HOME/.local/bin}"

case "$(uname -s)" in
    Linux) ;;
    *)
        echo "error: prebuilt binaries are Linux-only; build from source with cargo:" >&2
        echo "  cargo install --git https://github.com/${REPO}.git" >&2
        exit 1
        ;;
esac

case "$(uname -m)" in
    x86_64 | amd64) TARGET="x86_64-unknown-linux-gnu" ;;
    *)
        echo "error: no prebuilt binary for $(uname -m); build from source with cargo:" >&2
        echo "  cargo install --git https://github.com/${REPO}.git" >&2
        exit 1
        ;;
esac

if [ "$VERSION" = "latest" ]; then
    BASE_URL="https://github.com/${REPO}/releases/latest/download"
else
    BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"
fi
ASSET="litebox-${TARGET}.tar.gz"

fetch() {
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL -o "$2" "$1"
    elif command -v wget >/dev/null 2>&1; then
        wget -q -O "$2" "$1"
    else
        echo "error: curl or wget is required" >&2
        exit 1
    fi
}

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

echo "downloading ${ASSET} (${VERSION})"
fetch "${BASE_URL}/${ASSET}" "$TMP/$ASSET"

if fetch "${BASE_URL}/${ASSET}.sha256" "$TMP/$ASSET.sha256" 2>/dev/null; then
    (cd "$TMP" && sha256sum -c "$ASSET.sha256")
else
    echo "warning: checksum file not available; skipping verification" >&2
fi

tar -xzf "$TMP/$ASSET" -C "$TMP"
mkdir -p "$BIN_DIR"
install -m 0755 "$TMP/litebox" "$BIN_DIR/litebox"
echo "installed $("$BIN_DIR/litebox" --version 2>/dev/null || echo litebox) to $BIN_DIR/litebox"
case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *) echo "note: add $BIN_DIR to your PATH" ;;
esac
