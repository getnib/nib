#!/usr/bin/env sh
set -eu

TARGET_DIR=".nib/skills"
if [ "${1:-}" = "--global" ]; then
  TARGET_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/nib/skills"
elif [ -n "${1:-}" ]; then
  echo "Usage: $0 [--global]" >&2
  exit 2
fi

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/../.." && pwd)

mkdir -p "$TARGET_DIR"

installed=0
for src in "$SCRIPT_DIR"/skills/* "$REPO_ROOT"/skills/*; do
  [ -d "$src" ] || continue
  [ -f "$src/SKILL.md" ] || continue
  name=$(basename -- "$src")
  rm -rf "$TARGET_DIR/$name"
  cp -R "$src" "$TARGET_DIR/$name"
  installed=$((installed + 1))
done

echo "Installed $installed bug-bounty and verification skills into $TARGET_DIR"
