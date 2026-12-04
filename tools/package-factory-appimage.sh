#!/usr/bin/env bash
# Package standalone Olo Agent Factory (`olo-factory`) for non-Olo Linux Wayland
# desktops as a standard Type-2 AppImage (`Olo-Agent-Factory-x86_64.AppImage`).
#
# Usage:
#   tools/package-factory-appimage.sh <OLO_FACTORY_BIN> <OUTPUT_APPIMAGE>
#
# Requirements:
#   - `mksquashfs` (from `squashfs-tools`)
#   - Official AppImage static Type-2 runtime (`runtime-x86_64`) found at:
#       1) $APPIMAGE_RUNTIME (if set)
#       2) /usr/local/share/appimage/runtime-<arch>
#       3) /var/tmp/olo-appimage-cache/runtime-<arch> (auto-downloaded via curl)
set -euo pipefail

BIN=${1:?usage: tools/package-factory-appimage.sh <olo-factory-bin> <output.AppImage>}
OUT=${2:?usage: tools/package-factory-appimage.sh <olo-factory-bin> <output.AppImage>}

REPO=$(cd "$(dirname "$0")/.." && pwd)
ARCH=$(uname -m)
BIN=$(realpath "$BIN")
OUT_DIR=$(dirname "$OUT")
mkdir -p "$OUT_DIR"
OUT=$(realpath -m "$OUT")

if ! command -v mksquashfs >/dev/null 2>&1; then
    echo "package-factory-appimage.sh: mksquashfs not found (install squashfs-tools)" >&2
    exit 1
fi

RUNTIME="${APPIMAGE_RUNTIME:-}"
if [ -z "$RUNTIME" ] && [ -s "/usr/local/share/appimage/runtime-$ARCH" ]; then
    RUNTIME="/usr/local/share/appimage/runtime-$ARCH"
fi
if [ -z "$RUNTIME" ]; then
    CACHE_DIR="${OLO_APPIMAGE_CACHE:-/var/tmp/olo-appimage-cache}"
    mkdir -p "$CACHE_DIR"
    RUNTIME="$CACHE_DIR/runtime-$ARCH"
    if [ ! -s "$RUNTIME" ]; then
        URL="https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-$ARCH"
        echo "Downloading AppImage Type-2 runtime ($ARCH) from $URL..." >&2
        curl -fsSL "$URL" -o "$RUNTIME.tmp"
        mv -f "$RUNTIME.tmp" "$RUNTIME"
        chmod +x "$RUNTIME"
    fi
fi

WORK=$(mktemp -d "${TMPDIR:-/var/tmp}/olo-factory-appimage.XXXXXX")
trap 'rm -rf "$WORK"' EXIT

APPDIR="$WORK/OloAgentFactory.AppDir"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/applications" "$APPDIR/usr/share/icons/hicolor/scalable/apps"

# Copy (and strip when available) the standalone olo-factory binary.
if command -v strip >/dev/null 2>&1; then
    strip -o "$APPDIR/usr/bin/olo-factory" "$BIN" 2>/dev/null || cp "$BIN" "$APPDIR/usr/bin/olo-factory"
else
    cp "$BIN" "$APPDIR/usr/bin/olo-factory"
fi
chmod 755 "$APPDIR/usr/bin/olo-factory"

# Desktop entry & SVG icon (standard AppImage root + freedesktop paths).
cat > "$APPDIR/olo-factory.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Olo Agent Factory
GenericName=Multi-Agent Orchestration Desktop Client
Comment=Manage persistent AI agent fleets, vaults, token pools, and remote screens
Exec=olo-factory --standalone %U
Icon=olo-factory
Terminal=false
Categories=Development;System;Utility;
StartupWMClass=olo.factory
EOF
cp "$APPDIR/olo-factory.desktop" "$APPDIR/usr/share/applications/olo-factory.desktop"

ICON_SRC="$REPO/data/icons/svg/agent-factory.svg"
if [ -f "$ICON_SRC" ]; then
    cp "$ICON_SRC" "$APPDIR/olo-factory.svg"
    cp "$ICON_SRC" "$APPDIR/.DirIcon"
    cp "$ICON_SRC" "$APPDIR/usr/share/icons/hicolor/scalable/apps/olo-factory.svg"
fi

# Render a 256x256 PNG icon as well when python3 + cairosvg/rsvg-convert is available,
# so AppImage desktop integrators that prefer PNG icons find one cleanly.
if command -v rsvg-convert >/dev/null 2>&1 && [ -f "$ICON_SRC" ]; then
    rsvg-convert -w 256 -h 256 "$ICON_SRC" -o "$APPDIR/olo-factory.png"
    cp "$APPDIR/olo-factory.png" "$APPDIR/.DirIcon"
fi

cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
set -eu
HERE=$(dirname "$(readlink -f "$0")")
exec "$HERE/usr/bin/olo-factory" --standalone "$@"
EOF
chmod 755 "$APPDIR/AppRun"

SQUASH="$WORK/app.squashfs"
# Use gzip compression for maximum compatibility with every AppImage type-2 runtime build.
mksquashfs "$APPDIR" "$SQUASH" -root-owned -noappend -comp gzip -no-progress >/dev/null

cat "$RUNTIME" "$SQUASH" > "$OUT.tmp"
chmod 755 "$OUT.tmp"
mv -f "$OUT.tmp" "$OUT"
echo "Packaged AppImage: $OUT ($(du -h "$OUT" | cut -f1))"
