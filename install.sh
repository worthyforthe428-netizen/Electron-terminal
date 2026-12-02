#!/usr/bin/env bash
# Installer for Electron terminal (https://github.com/worthyforthe428-netizen/Electron-terminal)
#
# What it does:
#   1. Refuses to run on anything other than Linux.
#   2. Installs system dependencies (C toolchain, fish, GUI libraries) with your package manager.
#   3. Installs Rust/cargo through rustup if it is missing (or too old for edition 2024).
#   4. Builds the project in release mode.
#   5. Installs the binary to ~/.local/bin and adds a desktop entry.
#
# Usage:
#   ./install.sh                 # from inside a clone of the repo
#   curl -fsSL https://raw.githubusercontent.com/worthyforthe428-netizen/Electron-terminal/main/install.sh | bash
#
# Environment overrides:
#   INSTALL_DIR   where the binary goes        (default: ~/.local/bin)
#   SRC_DIR       where to clone when piped    (default: ~/.local/src/Electron-terminal)
#   SKIP_DEPS=1   skip the system package step

set -euo pipefail

readonly REPO_URL="https://github.com/worthyforthe428-netizen/Electron-terminal.git"
readonly CRATE_NAME="electron"          # binary name produced by cargo (Cargo.toml [package].name)
readonly BIN_NAME="electron-terminal"   # installed name; avoids clashing with the Electron framework's `electron`
readonly MIN_RUST_MINOR=85              # edition 2024 needs Rust >= 1.85
readonly INSTALL_DIR="${INSTALL_DIR:-$HOME/.local/bin}"
readonly SRC_DIR="${SRC_DIR:-$HOME/.local/src/Electron-terminal}"
readonly DESKTOP_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/applications"

# ---------- output helpers ----------
if [[ -t 1 ]]; then
    C_BLUE=$'\e[1;34m' C_GREEN=$'\e[1;32m' C_YELLOW=$'\e[1;33m' C_RED=$'\e[1;31m' C_RESET=$'\e[0m'
else
    C_BLUE='' C_GREEN='' C_YELLOW='' C_RED='' C_RESET=''
fi
info() { printf '%s==>%s %s\n' "$C_BLUE" "$C_RESET" "$*"; }
ok()   { printf '%s ✓%s %s\n' "$C_GREEN" "$C_RESET" "$*"; }
warn() { printf '%s !%s %s\n' "$C_YELLOW" "$C_RESET" "$*" >&2; }
die()  { printf '%s ✗%s %s\n' "$C_RED" "$C_RESET" "$*" >&2; exit 1; }

have() { command -v "$1" >/dev/null 2>&1; }

# ---------- 1. platform check ----------
check_platform() {
    local os
    os="$(uname -s)"
    if [[ "$os" != "Linux" ]]; then
        die "Electron only supports Linux (detected: $os). Installation aborted."
    fi
    if [[ "$EUID" -eq 0 ]]; then
        die "Don't run this as root. Run it as your normal user; sudo is used only for system packages."
    fi
    ok "Linux detected ($(uname -m))"
}

# ---------- 2. system dependencies ----------
run_sudo() {
    if have sudo; then sudo "$@"
    elif have doas; then doas "$@"
    else die "Need sudo or doas to install system packages (or re-run with SKIP_DEPS=1)."
    fi
}

install_system_deps() {
    if [[ "${SKIP_DEPS:-0}" == "1" ]]; then
        warn "SKIP_DEPS=1 set, skipping system packages"
        return
    fi

    info "Installing system dependencies"
    if have pacman; then
        run_sudo pacman -S --needed --noconfirm \
            base-devel git curl pkgconf fish \
            libxkbcommon wayland libx11 libxcursor libxi libxrandr mesa fontconfig
    elif have apt-get; then
        run_sudo apt-get update
        run_sudo apt-get install -y \
            build-essential git curl pkg-config fish \
            libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev libxi-dev libxrandr-dev \
            libgl1-mesa-dev libfontconfig1-dev
    elif have dnf; then
        run_sudo dnf install -y \
            gcc gcc-c++ make git curl pkgconf-pkg-config fish \
            libxkbcommon-devel wayland-devel libX11-devel libXcursor-devel libXi-devel libXrandr-devel \
            mesa-libGL-devel fontconfig-devel
    elif have zypper; then
        run_sudo zypper --non-interactive install \
            gcc gcc-c++ make git curl pkg-config fish \
            libxkbcommon-devel wayland-devel libX11-devel libXcursor-devel libXi-devel libXrandr-devel \
            Mesa-libGL-devel fontconfig-devel
    elif have xbps-install; then
        run_sudo xbps-install -Sy \
            base-devel git curl pkg-config fish-shell \
            libxkbcommon-devel wayland-devel libX11-devel libXcursor-devel libXi-devel libXrandr-devel \
            MesaLib-devel fontconfig-devel
    else
        warn "Unknown package manager. Install these yourself: a C compiler, git, curl, pkg-config,"
        warn "fish, and the libxkbcommon / wayland / X11 / OpenGL development libraries."
    fi

    have fish || die "fish shell is required but was not found after installing dependencies."
    ok "System dependencies ready"
}

# ---------- 3. Rust toolchain ----------
load_cargo_env() {
    # shellcheck disable=SC1091
    [[ -f "$HOME/.cargo/env" ]] && source "$HOME/.cargo/env"
    return 0
}

rust_minor_version() {
    # "rustc 1.86.0 (...)" -> 86
    rustc --version | awk '{print $2}' | cut -d. -f2
}

ensure_rust() {
    load_cargo_env

    if ! have cargo || ! have rustc; then
        info "cargo not found, installing Rust via rustup"
        have curl || die "curl is required to install rustup."
        curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
        load_cargo_env
        have cargo || die "rustup finished but cargo is still not on PATH."
    fi

    local minor
    minor="$(rust_minor_version)"
    if (( minor < MIN_RUST_MINOR )); then
        if have rustup; then
            info "Rust 1.$minor is too old (need 1.$MIN_RUST_MINOR+), updating"
            rustup update stable
            rustup default stable >/dev/null
        else
            die "Rust 1.$minor is too old (need 1.$MIN_RUST_MINOR+) and wasn't installed via rustup. Update it with your package manager."
        fi
    fi
    ok "$(cargo --version)"
}

# ---------- 4. locate source ----------
find_source_dir() {
    local script_dir
    # BASH_SOURCE is empty when the script is piped into bash.
    script_dir="$(cd "$(dirname "${BASH_SOURCE[0]:-.}")" 2>/dev/null && pwd || true)"

    if [[ -n "$script_dir" && -f "$script_dir/Cargo.toml" ]] \
        && grep -q "^name = \"$CRATE_NAME\"" "$script_dir/Cargo.toml"; then
        printf '%s\n' "$script_dir"
        return
    fi

    have git || die "git is required to download the source."
    if [[ -d "$SRC_DIR/.git" ]]; then
        info "Updating existing clone in $SRC_DIR" >&2
        git -C "$SRC_DIR" pull --ff-only >&2
    else
        info "Cloning $REPO_URL into $SRC_DIR" >&2
        mkdir -p "$(dirname "$SRC_DIR")"
        git clone --depth 1 "$REPO_URL" "$SRC_DIR" >&2
    fi
    printf '%s\n' "$SRC_DIR"
}

# ---------- 5. build ----------
build_project() {
    local src="$1"
    info "Compiling in release mode (first build can take a few minutes)"
    cargo build --release --manifest-path "$src/Cargo.toml"
    [[ -x "$src/target/release/$CRATE_NAME" ]] || die "Build finished but $src/target/release/$CRATE_NAME is missing."
    ok "Build succeeded"
}

# ---------- 6. install ----------
install_binary() {
    local src="$1"
    mkdir -p "$INSTALL_DIR"
    install -m 755 "$src/target/release/$CRATE_NAME" "$INSTALL_DIR/$BIN_NAME"
    ok "Installed $INSTALL_DIR/$BIN_NAME"

    case ":$PATH:" in
        *":$INSTALL_DIR:"*) ;;
        *) warn "$INSTALL_DIR is not on your PATH. Add it, e.g. for fish: fish_add_path $INSTALL_DIR" ;;
    esac
}

install_desktop_entry() {
    mkdir -p "$DESKTOP_DIR"
    cat > "$DESKTOP_DIR/$BIN_NAME.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Electron Terminal
Comment=A lightweight terminal powered by fish
Exec=$INSTALL_DIR/$BIN_NAME
Icon=utilities-terminal
Terminal=false
Categories=System;TerminalEmulator;
EOF
    have update-desktop-database && update-desktop-database "$DESKTOP_DIR" >/dev/null 2>&1 || true
    ok "Desktop entry added ($DESKTOP_DIR/$BIN_NAME.desktop)"
}

main() {
    printf '%s⚡ Electron terminal installer%s\n\n' "$C_BLUE" "$C_RESET"
    check_platform
    install_system_deps
    ensure_rust

    local src
    src="$(find_source_dir)"
    build_project "$src"
    install_binary "$src"
    install_desktop_entry

    printf '\n%sDone!%s Launch it with: %s%s%s\n' "$C_GREEN" "$C_RESET" "$C_BLUE" "$BIN_NAME" "$C_RESET"
}

main "$@"
