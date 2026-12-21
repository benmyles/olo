#!/usr/bin/env bash
# Packs Olo apps, and what shows other programs (olo-outside), to run on another computer for `olo-remote` (a prototype).
# Each goes with the C library it was built against, so that computer's own
# may be older. Same processor (x86-64) only.
#
# PLAIN is a folder of the C library and its like (ld-linux-x86-64.so.2,
# libc.so.6, libm, libgcc_s, libstdc++, libz, libxkbcommon.so.0) from a
# distribution built for any x86-64. This computer's may be built for its own processor (CachyOS's
# are for AVX-512: on an older one every app died of SIGILL as it started).
# The apps are then linked with that distribution's Scrt1.o too, by a `cc -B`.
#
#   jato build -p olo-remote $(apps/remote/pack.sh --packages)
#   PLAIN=DIR apps/remote/pack.sh OUT.tar.gz [PROGRAM…]
#
# With no programs named, it packs Olo's apps that work on a computer
# reached over ssh (OLO_APPS, below). Left out: those of this computer's own
# hardware or session (Camera, Phone, Screenshot, Agent Screens, Olo
# Doctor), those of the person's accounts and secrets (Passwords, Mail,
# Calendar, Weather, Token Manager, Armada, Rex), those that ask polkit
# for root, which nobody can answer over ssh (OS Updates, DriveSetup,
# DiskBackup), and the web apps.
#
# On the other computer: tar xzf OUT.tar.gz, which makes `olo-host/`. Deskbar
# does that itself (Set Up Olo on …), with the package beside `target/debug`
# (target/olo-host.tar.gz), in `share/olo` beside an installed `bin`, or named
# by OLO_HOST_PACKAGE. Its build (a hash of its programs) goes in
# `olo-host/BUILD` and beside it (OUT.build): two computers whose builds differ
# aren't connected, and Deskbar offers to update the other.
set -euo pipefail
OLO_APPS=(olo-tracker olo-terminal olo-termd olo-styled-edit olo-activity olo-viewer olo-deskcalc olo-disk-usage olo-logs olo-todo olo-speedtest olo-outside)
if [ "${1:-}" = --packages ]; then
    # (The packages that build them, where their names differ: olo-termd
    # is olo-terminal's, olo-outside olo-remote's.)
    for app in "${OLO_APPS[@]}"; do
        case $app in
            olo-termd | olo-outside) ;;
            olo-todo) printf -- '-p %s-app ' "$app" ;;
            *) printf -- '-p %s ' "$app" ;;
        esac
    done
    echo
    exit
fi
out=$(realpath -m "$1")
shift
[ $# -gt 0 ] || set -- "${OLO_APPS[@]}"
built=$(cd "$(dirname "$0")/../.." && pwd)/target/debug
work=$(mktemp -d /var/tmp/olo-pack.XXXXXX)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/olo-host/lib"
loader=ld-linux-x86-64.so.2
cp -L "${PLAIN:?the folder of plain x86-64 libraries}"/*.so* "$work/olo-host/lib/"
# (Found by its programs in a folder above them.)
mkdir "$work/olo-host/data"
for what in fonts icons themes words; do
    cp -r "$built/../../data/$what" "$work/olo-host/data/"
done
for app; do
    strip -o "$work/olo-host/lib/$app.bin" "$built/$app"
    if readelf -n "$built/$app" "$work/olo-host/lib/"*.so* 2>/dev/null | grep "ISA needed" | grep -v "x86-64-baseline$"; then
        echo "$app, or a library with it, is for newer processors only" >&2
        exit 1
    fi
    for needed in $(ldd "$built/$app" | awk '$2 == "=>" { print $1 }' | grep -v ^/); do
        [ -e "$work/olo-host/lib/$needed" ] || { echo "$app needs $needed, which isn't in $PLAIN" >&2; exit 1; }
    done
    # (Beside the loader too: an app looks for its helpers beside the
    # program it runs as, which is the loader.)
    cat > "$work/olo-host/lib/$app" <<RUN
#!/bin/sh
d=\$(dirname "\$(readlink -f "\$0")")
exec "\$d/$loader" --library-path "\$d" "\$d/$app.bin" "\$@"
RUN
    chmod +x "$work/olo-host/lib/$app"
    ln -s "lib/$app" "$work/olo-host/$app"
done
build=$(cd "$work/olo-host/lib" && sha256sum -- *.bin | sha256sum | cut -c1-16)
echo "$build" > "$work/olo-host/BUILD"
tar -C "$work" -czf "$out" olo-host
echo "$build" > "${out%.tar.gz}.build"
ls -lh "$out" | awk '{ print $5, $9 }'
