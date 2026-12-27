#!/usr/bin/env bash
# Collect the messages of the sources into po/seabag.pot and merge them into every po/*.po.
# With --check: fail when a catalog misses a message.
set -euo pipefail
cd "$(dirname "$0")/.."

# POTFILES.in lists files and folders; a folder means every .rs file below it.
files=$(
    sed -e 's/#.*//' -e '/^[[:space:]]*$/d' po/POTFILES.in |
    while IFS= read -r path; do
        if [ -d "$path" ]; then
            find "$path" -name '*.rs' -print
        elif [ -f "$path" ]; then
            printf '%s\n' "$path"
        fi
    done | LC_ALL=C sort
)
pot=po/seabag.pot
[ "${1:-}" = --check ] && pot=$(mktemp) && trap 'rm -f "$pot"' EXIT
mkdir -p po
# shellcheck disable=SC2086
messages=$(python3 -I scripts/messages.py $files)
printf '%s\n' "$messages" | xgettext --language=C --from-code=UTF-8 --keyword=gettext --keyword=ngettext:1,2 \
    --add-location=file --package-name=seabag --output="$pot" -
sed -i '/^"POT-Creation-Date/d; s/charset=CHARSET/charset=UTF-8/' "$pot"
for po in po/*.po; do
    [ -e "$po" ] || continue
    if [ "${1:-}" = --check ]; then
        msgcmp "$po" "$pot"
    else
        msgmerge --quiet --update --backup=none --no-fuzzy-matching "$po" "$pot"
    fi
done
