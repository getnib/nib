#!/bin/sh
set -eu

REPO="getnib/nib"
INSTALL_DIR="${NIB_INSTALL_DIR:-$HOME/.local/bin}"

need() {
  command -v "$1" >/dev/null 2>&1 || {
    echo "nib installer: missing required command '$1'" >&2
    exit 1
  }
}

need uname
need tar
need mktemp

if command -v curl >/dev/null 2>&1; then
  fetch() { curl -fsSL "$1" -o "$2"; }
elif command -v wget >/dev/null 2>&1; then
  fetch() { wget -qO "$2" "$1"; }
else
  echo "nib installer: need curl or wget" >&2
  exit 1
fi

os="$(uname -s)"
arch="$(uname -m)"

case "$os" in
  Linux)  os_part="unknown-linux-gnu" ;;
  Darwin) os_part="apple-darwin" ;;
  MINGW*|MSYS*|CYGWIN*)
    echo "nib installer: on Windows run: irm https://raw.githubusercontent.com/getnib/nib/main/install.ps1 | iex" >&2
    exit 1
    ;;
  *)
    echo "nib installer: unsupported OS '$os' (build from source with cargo)" >&2
    exit 1
    ;;
esac

case "$arch" in
  x86_64|amd64)  arch_part="x86_64" ;;
  arm64|aarch64) arch_part="aarch64" ;;
  *)
    echo "nib installer: unsupported architecture '$arch' (build from source with cargo)" >&2
    exit 1
    ;;
esac

target="${arch_part}-${os_part}"
version="${NIB_VERSION:-latest}"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

if [ "$version" = "latest" ]; then
  base_url="https://github.com/$REPO/releases/latest/download"
  sums_url="$base_url/SHA256SUMS.txt"
else
  case "$version" in
    v*) tag="$version" ;;
    *)  tag="v$version" ;;
  esac
  base_url="https://github.com/$REPO/releases/download/$tag"
  sums_url="$base_url/SHA256SUMS.txt"
fi

fetch "$sums_url" "$tmp/SHA256SUMS.txt"

asset="$(awk -v t="$target" '$2 ~ t "\\.tar\\.gz$" { print $2; exit }' "$tmp/SHA256SUMS.txt")"
if [ -z "$asset" ]; then
  if command -v cargo >/dev/null 2>&1; then
    echo "Prebuilt binary not yet published for $target; installing from source via cargo..."
    exec cargo install --git "https://github.com/$REPO" --locked
  fi
  echo "nib installer: no prebuilt release archive for $target yet." >&2
  echo "Install Rust and build from source:" >&2
  echo "  cargo install --git https://github.com/$REPO --locked" >&2
  exit 1
fi

expected="$(awk -v a="$asset" '$2 == a { print $1; exit }' "$tmp/SHA256SUMS.txt")"
if [ -z "$expected" ]; then
  echo "nib installer: missing checksum for $asset" >&2
  exit 1
fi

echo "Downloading $asset..."
fetch "$base_url/$asset" "$tmp/$asset"

if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "$tmp/$asset" | awk '{print $1}')"
elif command -v shasum >/dev/null 2>&1; then
  actual="$(shasum -a 256 "$tmp/$asset" | awk '{print $1}')"
else
  echo "nib installer: need sha256sum or shasum to verify download" >&2
  exit 1
fi

if [ "$actual" != "$expected" ]; then
  echo "nib installer: checksum mismatch for $asset" >&2
  echo "  expected: $expected" >&2
  echo "  actual:   $actual" >&2
  exit 1
fi

tar -xzf "$tmp/$asset" -C "$tmp"
mkdir -p "$INSTALL_DIR"
# Try the new binary beside the old one; the old one is replaced only when the new one runs.
new="$INSTALL_DIR/.nib.new.$$"
trap 'rm -rf "$tmp" "$new"' EXIT
install -m 0755 "$tmp/nib" "$new"

version_out="$("$new" --version 2>&1)" || version_ok=0
case "$version_out" in
  *"GLIBC_"*|*"not found"*|*"version \`"*) version_ok=0 ;;
esac
if [ "${version_ok:-1}" = 0 ]; then
  echo "nib installer: downloaded binary could not run cleanly on this system:" >&2
  echo "  $version_out" >&2
  echo "This prebuilt Linux binary needs glibc 2.35+ (Ubuntu 22.04+, Debian 12+)." >&2
  echo "Build from source instead: cargo install --git https://github.com/$REPO --locked" >&2
  exit 1
fi
mv -f "$new" "$INSTALL_DIR/nib"
# The new nib looks after agents that wait for a wake or work with the replaced one.
"$INSTALL_DIR/nib" --version >/dev/null 2>&1 || :
echo "Installed nib to $INSTALL_DIR/nib ($version_out)"
case ":${PATH:-}:" in
  *":$INSTALL_DIR:"*) ;;
  *)
    echo "Add it to PATH:"
    echo "  export PATH=\"$INSTALL_DIR:\$PATH\""
    ;;
esac
