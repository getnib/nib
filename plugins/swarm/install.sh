#!/usr/bin/env sh
set -eu

GLOBAL=0
WITH_BB=0
for arg in "$@"; do
  case "$arg" in
    --global) GLOBAL=1 ;;
    --with-bug-bounty) WITH_BB=1 ;;
    -h|--help)
      echo "Usage: $0 [--global] [--with-bug-bounty]"
      exit 0
      ;;
    *)
      echo "Usage: $0 [--global] [--with-bug-bounty]" >&2
      exit 2
      ;;
  esac
done

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)

if [ "$GLOBAL" -eq 1 ]; then
  SKILLS_TARGET="${XDG_CONFIG_HOME:-$HOME/.config}/nib/skills"
  BIN_TARGET="${XDG_CONFIG_HOME:-$HOME/.config}/nib/bin"
  CLI_SHIM="${XDG_BIN_HOME:-$HOME/.local/bin}/nib-swarm"
else
  SKILLS_TARGET=".nib/skills"
  BIN_TARGET=".nib/bin"
  CLI_SHIM=""
fi

mkdir -p "$SKILLS_TARGET" "$BIN_TARGET"
cp "$SCRIPT_DIR/bin/swarm" "$BIN_TARGET/swarm"
chmod +x "$BIN_TARGET/swarm"

if [ -n "$CLI_SHIM" ]; then
  mkdir -p "$(dirname -- "$CLI_SHIM")"
  ln -sf "$BIN_TARGET/swarm" "$CLI_SHIM"
fi

installed=0
for src in "$SCRIPT_DIR"/skills/*; do
  [ -d "$src" ] || continue
  [ -f "$src/SKILL.md" ] || continue
  name=$(basename -- "$src")
  rm -rf "$SKILLS_TARGET/$name"
  cp -R "$src" "$SKILLS_TARGET/$name"
  installed=$((installed + 1))
done

echo "Installed swarm CLI to $BIN_TARGET/swarm and $installed swarm skills into $SKILLS_TARGET"
if [ -n "$CLI_SHIM" ]; then
  echo "Linked global CLI command at $CLI_SHIM"
fi

if [ "$WITH_BB" -eq 1 ]; then
  BB_INSTALL="$SCRIPT_DIR/../bug-bounty/install.sh"
  if [ ! -f "$BB_INSTALL" ]; then
    echo "Missing bug-bounty installer at $BB_INSTALL" >&2
    exit 1
  fi
  if [ "$GLOBAL" -eq 1 ]; then
    sh "$BB_INSTALL" --global
  else
    sh "$BB_INSTALL"
  fi
fi
