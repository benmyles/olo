# What tools/dev/deb-install-check runs in a clean Ubuntu 26.04 container
# (and step 5b of tools/publish-release.sh), the packages at /dist: apt
# installs them as a person would, then every program and PAM module is
# asked of the dynamic linker. `ldd -r` resolves every library and symbol
# without running the program: running one with no display
# (`olo-session --version`) starts a session.
set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
if ! apt-get install -y -qq /dist/olo_*.deb /dist/olo-wallpapers_*.deb >/tmp/apt.log 2>&1; then
    tail -40 /tmp/apt.log; echo "deb-install-check: apt could not install the packages" >&2; exit 1
fi
dpkg-query -W -f="installed \${Package} \${Version}\n" olo olo-wallpapers
[ "$(cat /usr/share/olo/installed-by)" = deb ] || { echo "deb-install-check: no installed-by marker" >&2; exit 1; }
bad=0 n=0
for b in /usr/bin/olo-* /usr/lib/olo/*.so /usr/bin/libpam_olo_face.so; do
    n=$((n + 1))
    if out=$(ldd -r "$b" 2>&1 | grep -E "not found|undefined symbol"); then
        printf "%s:\n%s\n" "$b" "$out"; bad=1
    fi
done
[ $bad = 0 ] || { echo "deb-install-check: programs that would not start (above)" >&2; exit 1; }
echo "deb-install-check: $n programs and modules find every library and symbol"
