#!/usr/bin/env bash
# Installs the ceiba binary into ~/.local/bin: a release download with a checksum check, or a build from source.
set -euo pipefail

REPO="burgerjang/ceiba"
BIN_DIR="${PREFIX:+$PREFIX/bin}"
BIN_DIR="${BIN_DIR:-$HOME/.local/bin}"
FROM_SOURCE=0
usage() {
  cat <<'TEXT'
usage: install.sh [--build] [--bin-dir DIR] [--uninstall]
  curl -fsSL https://raw.githubusercontent.com/burgerjang/ceiba/main/install.sh | bash
  CEIBA_VERSION=vX.Y.Z installs that release instead of the latest.
  CEIBA_RELEASE_URL=URL downloads the release files from URL, for a mirror.
TEXT
}
UNINSTALL=0
while [ $# -gt 0 ]; do
  case "$1" in
    --build) FROM_SOURCE=1; shift ;;
    --bin-dir) BIN_DIR="${2:?--bin-dir needs a path}"; shift 2 ;;
    --uninstall) UNINSTALL=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done
DEST="$BIN_DIR/ceiba"

if [ "$UNINSTALL" -eq 1 ]; then
  rm -f "$DEST"
  echo "removed $DEST. Your data in ~/.ceiba is kept."
  exit 0
fi

need() { command -v "$1" >/dev/null 2>&1; }

asset_name() {
  case "$(uname -s)-$(uname -m)" in
    Darwin-arm64) echo "ceiba-macos-arm64.tar.gz" ;;
    Linux-x86_64) echo "ceiba-linux-x86_64.tar.gz" ;;
    *) return 1 ;;
  esac
}

sha256() {
  if need shasum; then shasum -a 256 "$1" | cut -d' ' -f1; else sha256sum "$1" | cut -d' ' -f1; fi
}

download() {
  local asset tag base work expected actual
  asset="$(asset_name)" || return 1
  need curl || return 1
  tag="${CEIBA_VERSION:-latest}"
  if [ -n "${CEIBA_RELEASE_URL:-}" ]; then
    base="$CEIBA_RELEASE_URL"
  elif [ "$tag" = "latest" ]; then
    base="https://github.com/$REPO/releases/latest/download"
  else
    base="https://github.com/$REPO/releases/download/$tag"
  fi
  work="$(mktemp -d)"
  curl -fsSL --retry 3 -o "$work/$asset" "$base/$asset" || return 1
  curl -fsSL --retry 3 -o "$work/SHA256SUMS" "$base/SHA256SUMS" || return 1
  expected="$(grep " $asset\$" "$work/SHA256SUMS" | cut -d' ' -f1)"
  actual="$(sha256 "$work/$asset")"
  if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
    echo "error: the checksum of $asset does not match SHA256SUMS" >&2
    exit 1
  fi
  tar -xzf "$work/$asset" -C "$work"
  mkdir -p "$BIN_DIR"
  install -m 0755 "$work/ceiba" "$DEST"
}

build() {
  need cargo || { echo "error: no release for this machine and no cargo to build with" >&2; exit 1; }
  local src
  src="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" 2>/dev/null && pwd || true)"
  if [ -z "$src" ] || [ ! -f "$src/Cargo.toml" ]; then
    need git || { echo "error: need git to fetch the source" >&2; exit 1; }
    src="$(mktemp -d)/ceiba"
    git clone --depth 1 "https://github.com/$REPO" "$src"
  fi
  cargo build --release --manifest-path "$src/Cargo.toml" -p ceiba
  mkdir -p "$BIN_DIR"
  install -m 0755 "$src/target/release/ceiba" "$DEST"
}

if [ "$FROM_SOURCE" -eq 1 ] || ! download; then
  [ "$FROM_SOURCE" -eq 1 ] || echo "no release download for this machine; building from source"
  build
fi
echo "installed $("$DEST" --version) at $DEST"
case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *) echo "add $BIN_DIR to your PATH" ;;
esac
