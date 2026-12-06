#!/bin/sh
set -eu

PATCH_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
WORK=${TMPDIR:-/tmp}/vapor-forge-v0.2.0-build
rm -rf "$WORK"
git clone --depth 1 --branch v0.2.0 https://github.com/Hintay/vapor-forge "$WORK"
cd "$WORK"
git apply "$PATCH_DIR/v0.2.0-depot-injection.patch"
git apply "$PATCH_DIR/v0.2.0-family-lock-logout.patch"
# shellcheck disable=SC1091
[ ! -f "$HOME/.cargo/env" ] || . "$HOME/.cargo/env"
CFLAGS_x86_64_unknown_linux_gnu=-DLUAJIT_NO_UNWIND \
  cargo build --release -p vapor-forge-audit-loader --target x86_64-unknown-linux-gnu
install -Dm755 target/x86_64-unknown-linux-gnu/release/libvapor_forge.so \
  "$HOME/.local/share/vapor-forge/x86_64/libvapor_forge.so"
rm -f "$HOME/.local/share/vapor-forge/x86_64/.exxatools-pattern-overrides"
printf '%s\n' 'patched Vapor Forge v0.2.0 installed; restart Steam'
