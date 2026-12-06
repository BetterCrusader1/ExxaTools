#!/usr/bin/env bash
# ExxaTools one-line installer and updater.
set -euo pipefail

REPO="https://github.com/BetterCrusader1/ExxaTools.git"
BRANCH="main"
MIN_RUST="1.92.0"
MIN_GTK="4.8"
MIN_ADWAITA="1.4"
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

rust_is_current() {
    local tool version
    for tool in cargo rustc; do
        version="$("$tool" --version 2>/dev/null | awk 'NR == 1 { print $2 }')" || return 1
        [ -n "$version" ] && version_ge "$version" "$MIN_RUST" || return 1
    done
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
        ! pkg-config --exists "gtk4 >= $MIN_GTK" "libadwaita-1 >= $MIN_ADWAITA"
}

check_library() {
    local package="$1" minimum="$2" version
    if ! version="$(pkg-config --modversion "$package" 2>/dev/null)"; then
        printf 'exxatools: %s development files are missing (need version %s or newer)\n' "$package" "$minimum" >&2
        return 1
    fi
    if ! pkg-config --atleast-version="$minimum" "$package"; then
        printf 'exxatools: %s %s is too old (need version %s or newer)\n' "$package" "$version" "$minimum" >&2
        return 1
    fi
}

if need_system_deps; then
    install_system_deps
fi

if ! command -v pkg-config >/dev/null 2>&1; then
    printf 'exxatools: pkg-config is required to check the GTK4 and libadwaita development files\n' >&2
    exit 1
fi
libraries_ok=true
check_library gtk4 "$MIN_GTK" || libraries_ok=false
check_library libadwaita-1 "$MIN_ADWAITA" || libraries_ok=false
if [ "$libraries_ok" = false ]; then
    printf 'exxatools: install the required development libraries or use a newer distribution release\n' >&2
    exit 1
fi

if [ -e "$ROOT/.git" ]; then
    log "updating source in $ROOT"
    origin="$(git -C "$ROOT" config --get remote.origin.url || true)"
    origin="${origin,,}"
    case "${origin%.git}" in
        https://github.com/bettercrusader1/exxatools|git@github.com:bettercrusader1/exxatools|ssh://git@github.com/bettercrusader1/exxatools) ;;
        *)
            printf 'exxatools: origin in %s must point to %s; fix the remote or use a different EXXATOOLS_SOURCE\n' "$ROOT" "$REPO" >&2
            exit 1
            ;;
    esac
    status="$(git -C "$ROOT" status --porcelain)"
    if [ -n "$status" ]; then
        printf 'exxatools: %s has local changes; commit or stash them before updating\n' "$ROOT" >&2
        exit 1
    fi
    git -C "$ROOT" fetch origin
    current_branch="$(git -C "$ROOT" rev-parse --abbrev-ref HEAD)"
    if [ "$current_branch" != "$BRANCH" ]; then
        git -C "$ROOT" checkout "$BRANCH"
    fi
    local_commits="$(git -C "$ROOT" rev-list --count "origin/$BRANCH..HEAD")"
    if [ "$local_commits" != 0 ]; then
        printf 'exxatools: local %s has commits not on origin/%s; save them on a separate branch and align %s with origin/%s, or use a clean checkout\n' "$BRANCH" "$BRANCH" "$BRANCH" "$BRANCH" >&2
        exit 1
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

cd "$ROOT"
if ! rust_is_current; then
    install_rust
fi
if ! rust_is_current; then
    printf 'exxatools: cargo and rustc %s or newer are required; check your active Rust toolchain\n' "$MIN_RUST" >&2
    exit 1
fi

log "building ExxaTools"
export EXXA_NO_SETUP=1
export CARGO_TARGET_DIR="$ROOT/target"
cargo build --release --locked

log "checking the patched Vapor Forge engine"
if engine_output="$("$ROOT/target/release/exxa" engine ensure)"; then
    if printf '%s\n' "$engine_output" | grep -qE '^[[:space:]]*"restart_steam_required":[[:space:]]*true'; then
        log "Vapor Forge was installed or updated. Restart Steam to load it."
    fi
else
    printf 'exxatools: warning: could not install or verify patched Vapor Forge (release or network may be unavailable). Continuing setup; run exxa engine install when available.\n' >&2
fi

log "wiring exxa into the session"
setup_output="$("$ROOT/target/release/exxa" setup)"
if printf '%s\n' "$setup_output" | grep -E '^[[:space:]]*"error":[[:space:]]' >/dev/null; then
    printf '%s\n' "$setup_output" >&2
    printf 'exxatools: binary built, but session setup did not complete; fix the reported step and run: %s setup\n' "$ROOT/target/release/exxa" >&2
    exit 1
fi

log "ExxaTools binary installed."
if ! printf '%s\n' "$setup_output" | grep -E '^[[:space:]]*"container_wrapper":[[:space:]]*true[[:space:]]*,?[[:space:]]*$' >/dev/null; then
    printf 'exxatools: warning: Steam container wrapper was not installed. Check Steam and run exxa engine install, then exxa setup again; use exxa doctor to diagnose Steam integration.\n' >&2
fi

cat <<EOF
Open a new terminal, then run:
  exxa steam
  exxa window

Update later with:
  exxa update
EOF
