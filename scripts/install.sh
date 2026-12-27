#!/usr/bin/env bash
# Build the Debian package and install it: the application, the command line and the Nautilus
# extension.
#
# Usage: scripts/install.sh [--default]
#   --default  make Seabag the application that opens archives
#
# The package is installed system-wide with apt, so sudo asks for your password.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

DEFAULT=0
for a in "$@"; do
    case "$a" in
        --default) DEFAULT=1 ;;
        -h|--help) sed -n '2,8p' "$0"; exit 0 ;;
        *) echo "unknown argument: $a" >&2; exit 2 ;;
    esac
done

if [ "$(id -u)" = 0 ]; then
    echo "error: run this as your own user, not as root" >&2
    exit 1
fi

echo "== build the package"
scripts/package-deb.sh

VERSION=$(scripts/version.sh)
ARCH=$(dpkg --print-architecture 2>/dev/null || true)
ARCH=${ARCH:-amd64}

echo "== install the package"
sudo apt install "./dist/seabag_${VERSION}_${ARCH}.deb"

if [ "$DEFAULT" = 1 ]; then
    echo "== make Seabag the default for archives"
    seabag-gui --make-default
fi

echo
echo "Installed. GNOME Files loads the menu items the next time it starts: nautilus -q"
if [ "$DEFAULT" = 0 ]; then
    echo "To make Seabag the default application for archives: seabag-gui --make-default"
fi
