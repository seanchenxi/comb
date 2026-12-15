#!/bin/sh
# comb installer for macOS and Linux.
#   curl -fsSL https://raw.githubusercontent.com/seanchenxi/comb/main/install.sh | sh
# Options (environment variables):
#   COMB_VERSION      tag to install, e.g. v0.1.0 (default: latest release)
#   COMB_INSTALL_DIR  where to put the binary (default: ~/.local/bin)
#   COMB_REPO         GitHub repository owner/name (default below)
#   COMB_DOWNLOAD_URL base URL holding the release files (mirror, tests)
set -eu

REPO="${COMB_REPO:-seanchenxi/comb}"
VERSION="${COMB_VERSION:-latest}"
INSTALL_DIR="${COMB_INSTALL_DIR:-$HOME/.local/bin}"

err() { echo "comb install: $*" >&2; exit 1; }

case "$(uname -s)" in
  Darwin) os=apple-darwin ;;
  Linux) os=unknown-linux-musl ;;
  *) err "unsupported system $(uname -s) (on Windows use install.ps1)" ;;
esac
case "$(uname -m)" in
  x86_64|amd64) arch=x86_64 ;;
  arm64|aarch64) arch=aarch64 ;;
  *) err "unsupported architecture $(uname -m)" ;;
esac
# An x86_64 shell under Rosetta on Apple Silicon: prefer the native binary.
if [ "$os" = apple-darwin ] && [ "$arch" = x86_64 ] && \
   [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then
  arch=aarch64
fi
target="$arch-$os"
asset="comb-$target.tar.gz"

if [ "$VERSION" = latest ]; then
  base="https://github.com/$REPO/releases/latest/download"
else
  base="https://github.com/$REPO/releases/download/$VERSION"
fi
base="${COMB_DOWNLOAD_URL:-$base}"

if command -v curl >/dev/null 2>&1; then
  fetch() { curl -fsSL --retry 3 -o "$2" "$1"; }
elif command -v wget >/dev/null 2>&1; then
  fetch() { wget -q -O "$2" "$1"; }
else
  err "curl or wget is required"
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT INT TERM

echo "Downloading $asset ($VERSION) from $REPO..."
fetch "$base/$asset" "$tmp/$asset" || err "download failed: $base/$asset"
fetch "$base/$asset.sha256" "$tmp/$asset.sha256" || err "checksum download failed"

expected="$(awk '{print $1}' "$tmp/$asset.sha256")"
if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "$tmp/$asset" | awk '{print $1}')"
else
  actual="$(shasum -a 256 "$tmp/$asset" | awk '{print $1}')"
fi
[ "$expected" = "$actual" ] || err "checksum mismatch for $asset"

tar -xzf "$tmp/$asset" -C "$tmp"
mkdir -p "$INSTALL_DIR"
mv -f "$tmp/comb-$target/comb" "$INSTALL_DIR/comb"
chmod 755 "$INSTALL_DIR/comb"

echo "comb installed: $INSTALL_DIR/comb ($("$INSTALL_DIR/comb" --version 2>/dev/null || echo "?"))"
command -v git >/dev/null 2>&1 || echo "Note: comb needs git; install it before use."
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *)
    echo
    echo "$INSTALL_DIR is not in your PATH. Add it, for example:"
    case "${SHELL:-}" in
      */zsh) echo "  echo 'export PATH=\"$INSTALL_DIR:\$PATH\"' >> ~/.zshrc && exec zsh" ;;
      */bash) echo "  echo 'export PATH=\"$INSTALL_DIR:\$PATH\"' >> ~/.bashrc && exec bash" ;;
      *) echo "  export PATH=\"$INSTALL_DIR:\$PATH\"" ;;
    esac
    ;;
esac
