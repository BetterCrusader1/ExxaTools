#!/usr/bin/env bash
# ExxaTools one-line installer and updater.
set -euo pipefail

REPO="https://github.com/BetterCrusader1/ExxaTools.git"
BRANCH="main"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
ROOT="${EXXATOOLS_SOURCE:-$DATA_HOME/exxatools/source}"
case "$ROOT" in
    /*) ;;
    *) ROOT="$(pwd)/$ROOT" ;;
esac

log() {
    printf 'exxatools: %s\n' "$*"
}

as_root() {
    if [ "$(id -u)" -eq 0 ]; then
        "$@"
    elif command -v sudo >/dev/null 2>&1; then
        sudo "$@"
    else
        printf 'exxatools: root privileges or sudo are required for dependency installation\n' >&2
        return 1
    fi
}

version_ge() {
    [ "$(printf '%s\n%s\n' "$2" "$1" | sort -V | head -n 1)" = "$2" ]
}

install_rust() {
    log "installing a current Rust toolchain with rustup"
    if command -v rustup >/dev/null 2>&1; then
        rustup update stable >/dev/null
        rustup default stable >/dev/null
    else
        curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs |
            sh -s -- -y --profile minimal --default-toolchain stable >/dev/null
    fi
    export PATH="$HOME/.cargo/bin:$PATH"
}

install_system_deps() {
    if command -v apt-get >/dev/null 2>&1; then
        log "installing build dependencies with apt"
        as_root apt-get update
        as_root apt-get install -y git curl build-essential pkg-config libgtk-4-dev libadwaita-1-dev
    elif command -v dnf >/dev/null 2>&1; then
        log "installing build dependencies with dnf"
        as_root dnf install -y git curl gcc gcc-c++ make pkgconf-pkg-config gtk4-devel libadwaita-devel
    elif command -v pacman >/dev/null 2>&1; then
        log "installing build dependencies with pacman"
        as_root pacman -S --needed --noconfirm git curl base-devel pkgconf gtk4 libadwaita
    else
        cat >&2 <<'EOF'
exxatools: unsupported distribution for automatic dependency installation.
Install git, curl, a C toolchain, pkg-config, GTK4 development files and
libadwaita development files, then rerun this script.
EOF
        exit 1
    fi
}

need_system_deps() {
    ! command -v git >/dev/null 2>&1 ||
        ! command -v curl >/dev/null 2>&1 ||
        ! command -v cc >/dev/null 2>&1 ||
        ! command -v pkg-config >/dev/null 2>&1 ||
        ! pkg-config --exists gtk4 libadwaita-1 2>/dev/null
}

if need_system_deps; then
    install_system_deps
fi

cargo_version=""
if command -v cargo >/dev/null 2>&1; then
    cargo_version="$(cargo --version 2>/dev/null | awk '{print $2}' || true)"
fi
if [ -z "$cargo_version" ] || ! version_ge "$cargo_version" "1.89.0"; then
    install_rust
fi

if [ -d "$ROOT/.git" ]; then
    log "updating source in $ROOT"
    if [ -n "$(git -C "$ROOT" status --porcelain)" ]; then
        printf 'exxatools: %s has local changes; commit or stash them before updating\n' "$ROOT" >&2
        exit 1
    fi
    git -C "$ROOT" fetch origin
    current_branch="$(git -C "$ROOT" rev-parse --abbrev-ref HEAD)"
    if [ "$current_branch" != "$BRANCH" ]; then
        git -C "$ROOT" checkout "$BRANCH"
    fi
    git -C "$ROOT" merge --ff-only "origin/$BRANCH"
elif [ -e "$ROOT" ]; then
    printf 'exxatools: %s exists but is not a git checkout; move it away or set EXXATOOLS_SOURCE\n' "$ROOT" >&2
    exit 1
else
    log "downloading ExxaTools into $ROOT"
    mkdir -p "$(dirname "$ROOT")"
    git clone --branch "$BRANCH" "$REPO" "$ROOT"
fi

log "building ExxaTools"
cd "$ROOT"
export EXXA_NO_SETUP=1
export CARGO_TARGET_DIR="$ROOT/target"
cargo build --release --locked

log "wiring exxa into the session"
setup_output="$("$ROOT/target/release/exxa" setup)"
if printf '%s' "$setup_output" | grep -q '"error":'; then
    printf '%s\n' "$setup_output" >&2
    printf 'exxatools: setup did not complete; fix the reported step and run: %s setup\n' "$ROOT/target/release/exxa" >&2
    exit 1
fi

cat <<EOF
exxatools: installed. Open a new terminal, then run:
  exxa steam
  exxa window

Update later with:
  exxa update
EOF
