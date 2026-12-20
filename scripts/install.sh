#!/bin/sh
# Build the release binary and install it with its man page.
set -eu

usage() {
    cat <<'USAGE'
usage: scripts/install.sh [options]

Builds target/release/orch with cargo and installs:
  <prefix>/bin/orch
  <prefix>/share/man/man1/orch.1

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

ensure_dir() {
    if ! install -d "$1" 2>/dev/null; then
        echo "orch install: cannot create directory '$1'" >&2
        echo "orch install: run with sudo, or install for your user with --user (or PREFIX=\$HOME/.local)." >&2
        exit 1
    fi
}

install_file() {
    source="$1"
    target="$2"
    mode="$3"
    if ! install -m "$mode" "$source" "$target" 2>/dev/null; then
        echo "orch install: cannot write '$target'" >&2
        echo "orch install: run with sudo, or install for your user with --user (or PREFIX=\$HOME/.local)." >&2
        exit 1
    fi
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
