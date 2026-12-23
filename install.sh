#!/bin/sh
# Builds the tools from source and installs them on Linux.
set -eu

TOOLS="kg"

usage() {
    cat <<'EOF'
Usage: ./install.sh [OPTIONS]

Builds the tools and installs them for the current user in ~/.local/bin
(or in /usr/local/bin when run by root).

  --system        Install for all users in /usr/local/bin; asks for sudo
                  only to copy the files, never to build
  --prefix DIR    Install in DIR/bin instead
  --uninstall     Remove the tools from the chosen location
  -h, --help      Show this help

Needs the Rust toolchain (https://rustup.rs or your distribution's package).
EOF
}

say() { printf '%s\n' "$*"; }
die() { printf 'install.sh: %s\n' "$*" >&2; exit 1; }

prefix=
system=no
uninstall=no
while [ $# -gt 0 ]; do
    case $1 in
        --system) system=yes ;;
        --prefix) [ -n "${2:-}" ] || die "--prefix needs a directory"; prefix=$2; shift ;;
        --prefix=?*) prefix=${1#*=} ;;
        --uninstall) uninstall=yes ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown option '$1' (see --help)" ;;
    esac
    shift
done

[ "$(uname -s)" = Linux ] || die "this script supports Linux only"
[ "$system" = no ] || [ -z "$prefix" ] || die "use either --system or --prefix, not both"

uid=$(id -u)
if [ -z "$prefix" ]; then
    if [ "$system" = yes ] || [ "$uid" -eq 0 ]; then
        prefix=/usr/local
    else
        [ -n "${HOME:-}" ] || die "HOME is not set; use --prefix"
        prefix=$HOME/.local
    fi
fi
case $prefix in /*) ;; *) prefix=$PWD/$prefix ;; esac
bin=$prefix/bin

# Only --system may escalate; anywhere else, missing permission is an error.
as_owner() {
    if [ "$system" = yes ] && [ "$uid" -ne 0 ]; then
        sudo "$@"
    else
        "$@"
    fi
}
if [ "$system" = yes ] && [ "$uid" -ne 0 ]; then
    command -v sudo >/dev/null 2>&1 || die "--system needs sudo; or run this as root"
fi

if [ "$uninstall" = yes ]; then
    for tool in $TOOLS; do
        if [ -e "$bin/$tool" ]; then
            as_owner rm -- "$bin/$tool"
            say "Removed $bin/$tool"
        else
            say "$bin/$tool is not installed"
        fi
    done
    exit 0
fi

if [ "$uid" -eq 0 ] && [ -n "${SUDO_USER:-}" ]; then
    die "do not build with sudo: run './install.sh --system' as yourself"
fi
# rustup's directory is often missing from PATH in non-login shells.
if ! command -v cargo >/dev/null 2>&1 && [ -x "${CARGO_HOME:-${HOME:-}/.cargo}/bin/cargo" ]; then
    PATH=${CARGO_HOME:-$HOME/.cargo}/bin:$PATH
fi
command -v cargo >/dev/null 2>&1 || die "cargo not found: install Rust from https://rustup.rs"

root=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
target=$root/target/install
for tool in $TOOLS; do
    say "Building $tool..."
    # From the project directory, so its own cargo and toolchain settings apply.
    (cd "$root" && cargo build --release --locked --package "$tool" --target-dir "$target")
done

as_owner mkdir -p -- "$bin"
for tool in $TOOLS; do
    # Copy, then rename: an upgrade works even while the old version is running.
    as_owner install -m 755 -- "$target/release/$tool" "$bin/.$tool.new"
    as_owner mv -f -- "$bin/.$tool.new" "$bin/$tool"
    say "Installed $("$bin/$tool" --version) in $bin"
done

case :$PATH: in
    *:"$bin":*)
        for tool in $TOOLS; do
            found=$(command -v "$tool" || true)
            [ "$found" = "$bin/$tool" ] || say "Note: '$tool' currently runs $found, which comes first in PATH"
        done
        ;;
    *)
        say ""
        say "$bin is not in your PATH. For bash or zsh, add this to your shell profile:"
        say "  export PATH=\"$bin:\$PATH\""
        ;;
esac
