#!/usr/bin/env bash
# Print the version from Cargo.toml, after checking it against an expected value.
#
# Usage: scripts/version.sh [EXPECTED]   (a leading v is ignored, so a tag name works)
set -euo pipefail
cd "$(dirname "$0")/.."

cargo=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' Cargo.toml)
expected=${1:-$cargo}
if [ -z "$cargo" ] || [ "${expected#v}" != "$cargo" ]; then
    echo "error: version '$expected' does not match Cargo.toml '$cargo'" >&2
    exit 1
fi
echo "$cargo"
