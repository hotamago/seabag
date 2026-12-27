#!/usr/bin/env bash
# Remove the package and the default associations that point to Seabag.
#
# Usage: scripts/uninstall.sh
#
# Running it more than once is safe.
set -euo pipefail

if [ "$(id -u)" = 0 ]; then
    echo "error: run this as your own user, not as root" >&2
    exit 1
fi

echo "== remove the package"
sudo apt remove seabag

echo "== remove the default associations"
mimeapps=${XDG_CONFIG_HOME:-$HOME/.config}/mimeapps.list
if [ -f "$mimeapps" ]; then
    tmp=$(mktemp)
    trap 'rm -f "$tmp"' EXIT
    awk '
        /^\[/ { print; next }
        /io\.github\.hotamago\.Seabag\.desktop/ {
            split($0, parts, "=")
            key = parts[1]
            n = split(parts[2], apps, ";")
            value = ""
            for (i = 1; i <= n; i++) {
                gsub(/^[[:space:]]+|[[:space:]]+$/, "", apps[i])
                if (apps[i] == "" || apps[i] == "io.github.hotamago.Seabag.desktop") continue
                value = value apps[i] ";"
            }
            if (value != "") print key "=" value
            next
        }
        { print }
    ' "$mimeapps" > "$tmp"
    if cmp -s "$mimeapps" "$tmp"; then
        echo "no Seabag associations in $mimeapps"
    else
        install -m644 "$tmp" "$mimeapps"
        echo "removed the Seabag associations from $mimeapps"
    fi
fi

echo "== done"
