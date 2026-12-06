#!/usr/bin/env bash
set -euo pipefail

patch_dir="$(cd -- "$(dirname -- "$0")" && pwd)"
patch="$patch_dir/v0.2.0-family-lock-logout.patch"
upstream=c203fa36beb58851a12a5d1f82287410d2447e78
name=vapor-forge-v0.2.0-exxa
output=
case "${1:-}" in
    "") ;;
    --bundle) if [ "$#" -eq 2 ]; then output="$(mkdir -p -- "$2" && cd -- "$2" && pwd)"; fi ;;
esac
if [ "$#" -ne 0 ] && [ -z "$output" ]; then
    echo "usage: $0 [--bundle OUTPUT_DIR]" >&2
    exit 2
fi

work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
src="$work/src"
git init -q "$src"
git -C "$src" fetch --depth 1 https://github.com/Hintay/vapor-forge "$upstream"
git -C "$src" checkout --detach FETCH_HEAD
test "$(git -C "$src" rev-parse HEAD)" = "$upstream"
git -C "$src" apply --check "$patch"
git -C "$src" apply "$patch"

bundle="$work/$name"
mkdir -p "$bundle/i686" "$bundle/x86_64"
if [ -n "$output" ]; then
    tar --exclude=.git -C "$work" -czf "$output/$name-source.tar.gz" src
fi
(
    cd "$src"
    export CARGO_TARGET_DIR="$work/target"
    export CFLAGS_i686_unknown_linux_gnu=-DLUAJIT_NO_UNWIND
    export CFLAGS_x86_64_unknown_linux_gnu=-DLUAJIT_NO_UNWIND
    export GIT_COMMIT="$upstream"
    export VAPOR_FORGE_BUILD_VERSION=v0.2.0
    for arch in i686 x86_64; do
        cargo zigbuild --release --locked -p vapor-forge-audit-loader --target "$arch-unknown-linux-gnu.2.17"
        cp "$CARGO_TARGET_DIR/$arch-unknown-linux-gnu/release/libvapor_forge.so" "$bundle/$arch/"
    done
    cargo zigbuild --release --locked -p vapor-forge-proton-inject --target x86_64-unknown-linux-gnu.2.17
    cp "$CARGO_TARGET_DIR/x86_64-unknown-linux-gnu/release/libvapor_forge_proton_inject.so" "$bundle/x86_64/"
    python3 scripts/check-glibc-baseline.py 2.17 "$bundle/"{i686,x86_64}/libvapor_forge.so "$bundle/x86_64/libvapor_forge_proton_inject.so"
    python3 scripts/generate-third-party-licenses.py "$bundle/THIRD_PARTY_LICENSES.md"
    cp LICENSE README.md "$bundle/"
    install -m 755 scripts/install.sh "$bundle/install.sh"
)
ln -s ../x86_64/libvapor_forge_proton_inject.so "$bundle/i686/libvapor_forge_proton_inject.so"

if [ -n "$output" ]; then
    tar -C "$work" -czf "$output/$name-linux.tar.gz" "$name"
    (cd "$output" && sha256sum "$name-linux.tar.gz" > SHA256SUMS.txt)
else
    export XDG_DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
    bash "$bundle/install.sh" install
fi
