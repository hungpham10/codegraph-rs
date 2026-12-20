#!/bin/sh
# codegraph install script
# Usage: curl -fsSL https://raw.githubusercontent.com/hungpham10/codegraph-rs/main/scripts/install.sh | sh

set -eu

REPO="hungpham10/codegraph-rs"
BIN_NAME="codegraph"
INSTALL_DIR="${CODEGRAPH_INSTALL_DIR:-$HOME/.local/bin}"

uname_s="$(uname -s | tr '[:upper:]' '[:lower:]')"
uname_m="$(uname -m)"

case "$uname_s/$uname_m" in
  linux/aarch64)  target="aarch64-unknown-linux-gnu" ;;
  darwin/arm64)   target="aarch64-apple-darwin" ;;
  linux/x86_64|darwin/x86_64)
    echo "no prebuilt binary for $uname_s/$uname_m (x86_64 archives are retired)" >&2
    echo "build from source instead: git clone https://github.com/$REPO && cd codegraph-rs && cargo build --release -p codegraph" >&2
    exit 1
    ;;
  *) echo "unsupported platform: $uname_s/$uname_m" >&2; exit 1 ;;
esac

tag="$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" | grep -m1 tag_name | sed -E 's/.*"([^"]+)".*/\1/')"
[ -n "$tag" ] || { echo "could not detect latest tag" >&2; exit 1; }

url="https://github.com/$REPO/releases/download/$tag/codegraph-$target.tar.xz"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "Downloading $url"
curl -fsSL "$url" -o "$tmp/cg.tar.xz"
tar -xJf "$tmp/cg.tar.xz" -C "$tmp"
mkdir -p "$INSTALL_DIR"
# cargo-dist wraps the binary in a per-target directory (e.g.
# codegraph-x86_64-apple-darwin/codegraph), so locate it instead of assuming
# it sits at the archive root.
bin_path=$(find "$tmp" -name "$BIN_NAME" -type f | head -n1)
install -m 0755 "$bin_path" "$INSTALL_DIR/$BIN_NAME"

# Strip the macOS quarantine attribute so Gatekeeper doesn't flag the binary
# (we don't code-sign the prebuilt binary, so a downloaded file is quarantined).
if [ "$uname_s" = "darwin" ]; then
  xattr -cr "$INSTALL_DIR/$BIN_NAME" 2>/dev/null || true
fi

echo "Installed $BIN_NAME $tag to $INSTALL_DIR"
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *) echo "Note: $INSTALL_DIR is not in PATH. Add it or move the binary." ;;
esac
