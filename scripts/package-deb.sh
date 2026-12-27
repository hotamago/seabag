#!/usr/bin/env bash
# Build the Debian package: dist/seabag_<version>_<arch>.deb.
#
# Usage: scripts/package-deb.sh [VERSION]
#   VERSION defaults to the version in Cargo.toml; a different VERSION is refused so that the
#   package always matches the sources.
#   SKIP_BUILD=1 packages the binaries in target/release that were built already.
set -euo pipefail
umask 022

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

VERSION=$(scripts/version.sh "$@")

ARCH=$(dpkg --print-architecture 2>/dev/null || true)
ARCH=${ARCH:-amd64}
MULTIARCH=$(dpkg-architecture -qDEB_HOST_MULTIARCH 2>/dev/null || true)
MULTIARCH=${MULTIARCH:-x86_64-linux-gnu}

if [ "${SKIP_BUILD:-0}" = 1 ]; then
    echo "== use the binaries in target/release"
else
    echo "== build release"
    cargo build --release --locked -p seabag -p seabag-gui -p seabag-nautilus
fi

for file in target/release/seabag target/release/seabag-gui target/release/libseabag_nautilus.so; do
    if [ ! -f "$file" ]; then
        echo "error: $file is missing; run without SKIP_BUILD=1 to build it" >&2
        exit 1
    fi
done

DIST=$ROOT/dist
mkdir -p "$DIST"
WORK=$(mktemp -d -t seabag-deb.XXXXXX)
trap 'rm -rf "$WORK"' EXIT

PKG=$WORK/pkg
DOC=$PKG/usr/share/doc/seabag

echo "== build the package tree"
install -Dm755 target/release/seabag "$PKG/usr/bin/seabag"
install -Dm755 target/release/seabag-gui "$PKG/usr/bin/seabag-gui"
install -Dm644 target/release/libseabag_nautilus.so \
    "$PKG/usr/lib/$MULTIARCH/nautilus/extensions-4/libseabag-nautilus.so"

install -Dm644 data/io.github.hotamago.Seabag.desktop \
    "$PKG/usr/share/applications/io.github.hotamago.Seabag.desktop"
install -Dm644 data/io.github.hotamago.Seabag.metainfo.xml \
    "$PKG/usr/share/metainfo/io.github.hotamago.Seabag.metainfo.xml"
install -Dm644 data/io.github.hotamago.Seabag.gschema.xml \
    "$PKG/usr/share/glib-2.0/schemas/io.github.hotamago.Seabag.gschema.xml"
install -Dm644 data/icons/io.github.hotamago.Seabag.svg \
    "$PKG/usr/share/icons/hicolor/scalable/apps/io.github.hotamago.Seabag.svg"
install -Dm644 data/icons/io.github.hotamago.Seabag-symbolic.svg \
    "$PKG/usr/share/icons/hicolor/symbolic/apps/io.github.hotamago.Seabag-symbolic.svg"

echo "== man pages and completions"
MAN=$WORK/man
mkdir -p "$MAN"
target/release/seabag man "$MAN"
for page in "$MAN"/*; do
    [ -f "$page" ] || continue
    name=$(basename "$page")
    gzip -9n -c "$page" > "$WORK/$name.gz"
    install -Dm644 "$WORK/$name.gz" "$PKG/usr/share/man/man1/$name.gz"
done
target/release/seabag completions bash > "$WORK/seabag.bash"
target/release/seabag completions zsh > "$WORK/seabag.zsh"
target/release/seabag completions fish > "$WORK/seabag.fish"
install -Dm644 "$WORK/seabag.bash" "$PKG/usr/share/bash-completion/completions/seabag"
install -Dm644 "$WORK/seabag.zsh" "$PKG/usr/share/zsh/vendor-completions/_seabag"
install -Dm644 "$WORK/seabag.fish" "$PKG/usr/share/fish/vendor_completions.d/seabag.fish"

echo "== translations"
for po in po/*.po; do
    [ -e "$po" ] || continue
    lang=$(basename "$po" .po)
    msgfmt --check --output-file="$WORK/$lang.mo" "$po"
    install -Dm644 "$WORK/$lang.mo" "$PKG/usr/share/locale/$lang/LC_MESSAGES/seabag.mo"
done

echo "== changelog and copyright"
install -Dm644 packaging/deb/copyright "$DOC/copyright"
DATE=$(LC_ALL=C date -R)
cat > "$WORK/changelog" <<EOF
seabag ($VERSION) unstable; urgency=medium

  * Release $VERSION.

 -- hotamago <hotamago@users.noreply.github.com>  $DATE
EOF
install -Dm644 "$WORK/changelog" "$DOC/changelog"
gzip -9n "$DOC/changelog"

echo "== dependencies"
# dpkg-shlibdeps reads debian/control; the file is only there to give it a package name.
# DEBIAN in the package tree tells it where the package root is.
mkdir -p "$WORK/debian" "$PKG/DEBIAN"
cat > "$WORK/debian/control" <<EOF
Source: seabag
Section: utils
Priority: optional
Maintainer: hotamago <hotamago@users.noreply.github.com>
Standards-Version: 4.7.0

Package: seabag
Architecture: any
Description: Archive manager for GNOME
 Seabag compresses and extracts archives in GNOME.
EOF

SHLIBS=$(cd "$WORK" && dpkg-shlibdeps -O -e"$PKG/usr/bin/seabag" -e"$PKG/usr/bin/seabag-gui")
SHLIBS=${SHLIBS#shlibs:Depends=}
if [ -z "$SHLIBS" ]; then
    echo "error: dpkg-shlibdeps found no dependencies" >&2
    exit 1
fi

# The Nautilus extension is optional: Nautilus does not have to be installed, so its libraries
# are a Recommends. Libraries that the application already depends on are left out.
EXT_SHLIBS=$(cd "$WORK" && dpkg-shlibdeps -O \
    -e"$PKG/usr/lib/$MULTIARCH/nautilus/extensions-4/libseabag-nautilus.so")
EXT_SHLIBS=${EXT_SHLIBS#shlibs:Depends=}
main_names=$(printf '%s\n' "$SHLIBS" | tr ',' '\n' | sed 's/^[[:space:]]*//; s/[[:space:]].*//')
RECOMMENDS=7zip-rar
while IFS= read -r dep; do
    dep=${dep# }
    [ -n "$dep" ] || continue
    name=${dep%% *}
    if ! printf '%s\n' "$main_names" | grep -qxF "$name"; then
        RECOMMENDS="$RECOMMENDS, $dep"
    fi
done < <(printf '%s\n' "$EXT_SHLIBS" | tr ',' '\n')

chmod -R u=rwX,go=rX "$PKG/usr"

cat > "$PKG/DEBIAN/control" <<EOF
Package: seabag
Version: $VERSION
Section: utils
Priority: optional
Architecture: $ARCH
Maintainer: hotamago <hotamago@users.noreply.github.com>
Homepage: https://github.com/hotamago/seabag
Depends: $SHLIBS, 7zip (>= 23)
Recommends: $RECOMMENDS
Description: Archive manager for GNOME
 Compress and extract archives in GNOME, both directions with the same care.
 .
 It extracts zip, 7z, rar, tar with any compression, iso, cab, deb, rpm and
 dozens more formats into the folder of the archive, and creates zip, 7z,
 tar.zst, tar.xz, tar.gz, tar.bz2, tar.lz4 and tar archives with compression
 levels, AES-256 passwords, encrypted file names and volumes.
EOF

OUT="$DIST/seabag_${VERSION}_${ARCH}.deb"
rm -f "$OUT"
dpkg-deb --build --root-owner-group "$PKG" "$OUT"
echo "== done: $OUT"
ls -lh "$OUT"
