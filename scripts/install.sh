#!/bin/sh
# Build the release binary and install it with its man page.
set -eu

usage() {
    cat <<'USAGE'
usage: scripts/install.sh [options]

Builds target/release/orch as your user (do not run the whole script with sudo: sudo would use
root's rustup environment) and installs:
  <prefix>/bin/orch
  <prefix>/share/man/man1/orch.1

If the prefix is not writable, only the install steps use sudo.

options:
  --system           install to /usr/local (default; may need sudo)
  --user             install to $HOME/.local (no root needed)
  --prefix <dir>     install under <dir> (absolute path; also PREFIX=<dir>)
  --no-build         skip `cargo build --release`, install the existing binary
  -h, --help         print this text

examples:
  ./scripts/install.sh
  ./scripts/install.sh --user
  PREFIX=/opt/orch ./scripts/install.sh
USAGE
}

PREFIX="${PREFIX:-/usr/local}"
NO_BUILD=0

while [ "$#" -gt 0 ]; do
    case "$1" in
        -h|--help)
            usage
            exit 0
            ;;
        --system)
            PREFIX="/usr/local"
            shift
            ;;
        --user)
            if [ -z "${HOME:-}" ]; then
                echo "orch install: HOME is not set; use --prefix <absolute path>" >&2
                exit 2
            fi
            PREFIX="$HOME/.local"
            shift
            ;;
        --prefix)
            if [ "$#" -lt 2 ] || [ -z "$2" ]; then
                echo "orch install: --prefix needs an absolute path" >&2
                exit 2
            fi
            PREFIX="$2"
            shift 2
            ;;
        --prefix=*)
            PREFIX="${1#--prefix=}"
            if [ -z "$PREFIX" ]; then
                echo "orch install: --prefix needs an absolute path" >&2
                exit 2
            fi
            shift
            ;;
        --no-build)
            NO_BUILD=1
            shift
            ;;
        *)
            echo "orch install: unknown option '$1'" >&2
            usage >&2
            exit 2
            ;;
    esac
done

case "$PREFIX" in
    /*) ;;
    *)
        echo "orch install: prefix '$PREFIX' must be an absolute path" >&2
        exit 2
        ;;
esac

if [ "${NO_BUILD:-0}" -eq 0 ] && [ -n "${SUDO_USER:-}" ] && [ "${SUDO_USER:-root}" != "root" ]; then
    echo "orch install: run this script without sudo; it builds as your user and asks for sudo only to install into '$PREFIX'." >&2
    echo "orch install: try ./scripts/install.sh (or ./scripts/install.sh --user)." >&2
    exit 2
fi

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)
BINARY="$ROOT/target/release/orch"
BIN_DIR="$PREFIX/bin"
MAN_DIR="$PREFIX/share/man/man1"

if [ "$NO_BUILD" -eq 0 ]; then
    echo "orch install: building release binary..."
    if ! (cd "$ROOT" && cargo build --release --locked -p orch --bin orch); then
        echo "orch install: cargo build failed" >&2
        exit 1
    fi
fi

if [ ! -x "$BINARY" ]; then
    echo "orch install: '$BINARY' does not exist; run without --no-build first" >&2
    exit 1
fi

run_privileged() {
    if [ "$(id -u)" -eq 0 ]; then
        "$@"
    elif command -v sudo >/dev/null 2>&1; then
        sudo "$@"
    else
        return 1
    fi
}

permission_hint() {
    echo "orch install: could not install into '$PREFIX'; run as your user with --user (or PREFIX=\$HOME/.local) or make the prefix writable." >&2
}

ensure_dir() {
    if install -d "$1" 2>/dev/null; then
        return 0
    fi
    echo "orch install: requesting elevated permissions to create '$1' (use --user to avoid sudo)" >&2
    if run_privileged install -d "$1"; then
        return 0
    fi
    permission_hint
    exit 1
}

install_file() {
    if install -m "$3" "$1" "$2" 2>/dev/null; then
        return 0
    fi
    echo "orch install: requesting elevated permissions to write '$2' (use --user to avoid sudo)" >&2
    if run_privileged install -m "$3" "$1" "$2"; then
        return 0
    fi
    permission_hint
    exit 1
}

ensure_dir "$BIN_DIR"
ensure_dir "$MAN_DIR"
install_file "$BINARY" "$BIN_DIR/orch" 0755
install_file "$ROOT/man/man1/orch.1" "$MAN_DIR/orch.1" 0644

echo "orch install: installed $BIN_DIR/orch"
echo "orch install: installed $MAN_DIR/orch.1"
case ":${PATH:-}:" in
    *":$BIN_DIR:"*) ;;
    *) echo "orch install: note: $BIN_DIR is not on PATH; add it to run 'orch' directly" ;;
esac
