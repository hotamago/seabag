#!/usr/bin/env bash
# Check the sources the way CI does. Stop at the first failure.
#
# Usage: scripts/check.sh [--quick]
#   --quick  skip clippy and tests (used when packaging a release)
#
# A missing tool (desktop-file-validate, appstreamcli, glib-compile-schemas, msgfmt) prints a
# warning and the step is skipped; with CI=true a missing tool is an error.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

QUICK=0
for a in "$@"; do
    case "$a" in
        --quick) QUICK=1 ;;
        *) echo "unknown argument: $a" >&2; exit 2 ;;
    esac
done

step() { printf '\n== %s\n' "$*"; }

# Called from the else branch of a step: an error with CI=true, a warning otherwise.
missing() {
    if [ "${CI:-}" = true ]; then
        echo "missing $1" >&2
        exit 1
    fi
    echo "warning: missing $1, skipping the step" >&2
}

step "cargo fmt"
cargo fmt --all --check

if [ "$QUICK" = 0 ]; then
    step "cargo clippy"
    cargo clippy --workspace --all-targets --locked -- -D warnings

    step "cargo test"
    # The tests skip the original tools that are not installed.
    if [ "${CI:-}" = true ]; then export SEABAG_REQUIRE_TOOLS=1; fi
    cargo test --workspace --locked
fi

step "desktop file"
if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate data/io.github.hotamago.Seabag.desktop
else
    missing desktop-file-validate
fi

step "AppStream metadata"
if command -v appstreamcli >/dev/null 2>&1; then
    appstreamcli validate --no-net data/io.github.hotamago.Seabag.metainfo.xml
else
    missing appstreamcli
fi

step "GSettings schema"
if command -v glib-compile-schemas >/dev/null 2>&1; then
    glib-compile-schemas --strict --dry-run data
else
    missing glib-compile-schemas
fi

step "gettext catalogs"
if command -v msgfmt >/dev/null 2>&1; then
    for po in po/*.po; do
        [ -e "$po" ] || continue
        msgfmt --check --output-file=/dev/null "$po"
    done
    scripts/update-po.sh --check
else
    missing msgfmt
fi

step "shell syntax"
for script in scripts/*.sh; do
    bash -n "$script"
done

echo "== done"
