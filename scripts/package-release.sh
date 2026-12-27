#!/usr/bin/env bash
# Build the release files in dist/: the Debian package and SHA256SUMS.
#
# Usage: scripts/package-release.sh [VERSION]
#   VERSION defaults to the version in Cargo.toml; a different VERSION is refused so that a
#   release tag always matches the build.
set -euo pipefail
umask 022

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

VERSION=$(scripts/version.sh "$@")

DIST=$ROOT/dist
rm -rf "$DIST"
mkdir -p "$DIST"

echo "== .deb"
"$ROOT/scripts/package-deb.sh" "$VERSION"

ARCH=$(dpkg --print-architecture 2>/dev/null || true)
ARCH=${ARCH:-amd64}
FILES=("seabag_${VERSION}_${ARCH}.deb")

echo "== SHA256SUMS"
(cd "$DIST" && sha256sum "${FILES[@]}" > SHA256SUMS)

echo "== done: $DIST"
ls -lh "$DIST"
