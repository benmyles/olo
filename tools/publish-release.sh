#!/bin/bash
# Make and publish Olo's release on GitHub from this tree's HEAD, in one
# go and the same way each time (Ben, 2026-11-24: "add a script/tool or
# something to publish the release more reliably in the future too, and
# make sure you always run it in the background so you can move on with
# work instead of waiting for a slow upload").
#
#   tools/publish-release.sh NOTES.md [--dry-run]
#
# NOTES.md: the release's notes, as the last release's are written
# ("What's new", "What's fixed", "Files"); VERSION in it is put in as the
# release's own (olo-VERSION-x86_64.tar.zst). --dry-run makes and checks
# everything and publishes nothing.
#
# Run it in the background: building, packing and uploading 2.3 GB take a
# while, and nothing in it needs anyone. Everything it does is written to
# $WORK/publish.log (WORK: /var/tmp/olo-release unless OLO_RELEASE_WORK
# says), its last line "published URL", "dry run: … made and checked", or
# "failed: WHY", and its exit is 0 only when the release is up whole.
#
# What it does, each step stopping it where it fails:
#  1. HEAD is on origin (a release's tag names a commit GitHub has), and
#     is checked out on its own (tools/hooks/checkout-at, $WORK/src): the
#     build reads that, not the working tree, so work goes on meanwhile.
#  2. Builds the workspace in release in a Fedora 44 container
#     (tools/release-image: the oldest Fedora a release is for, its
#     programs linking that Fedora's own libraries and glibc: built on
#     another system, a release may not start on Fedora at all), with
#     Jato, in a target folder and a Jato cache of the release's own.
#  3. Makes the files with tools/release.sh, in the same container.
#  1b. The whole suite, every test forced to run, under five minutes, in
#      this host's dev profile (the checkout being released).
#  3b. The helper Rex carries for this machine is there, and answers for
#     agents (tools/dev/rex-carried-check: an installed Olo's own agents
#     run it).
#  4. Unpacks them as Setup does (olo-release's a_real_release_unpacks).
#  5. Unpacks Olo in plain Fedora 44 and Fedora 45 containers and asks
#     every program what it can't find (ldd): none may lack a library.
#  6. Names it vYYYY.MM.DD, "Olo YYYY.MM.DD"; a second one on a day
#     vYYYY.MM.DD.2, "Olo YYYY.MM.DD (update 2)", and so on.
#  7. Publishes it at HEAD's full hash with the five files, as the
#     latest; a file that didn't go up is sent again (three tries).
#  8. Checks GitHub has each file whole (its size).
#  9. Keeps the latest release and the two before it on GitHub and
#     deletes the older ones (tools/release-prune.sh; Ben, 2026-11-26:
#     "for the releases in github let's just keep latest + 2 previous
#     ones"). Their tags stay, so step 6 never gives a name twice. A
#     release GitHub wouldn't delete is said in the log and doesn't undo
#     the publish: the new release is up either way.
# 10. Where this computer is itself a Rex host with Olo's pieces on it,
#     puts the release's own there (tools/dev/host-upgrade: the helper
#     that is `olo agent` and the agents service, the skill, the `olo`
#     command), as the desktop would when it next connects upgraded:
#     the agents working here have a fix as soon as it is released,
#     whenever the desktop is (Ben, 2026-11-26: "as you build the new
#     releases please upgrade the services, skills etc on this rex host
#     automatically for me"). OLO_NO_HOST_UPGRADE=1 leaves the host be.
#     What it couldn't do is said in the log and doesn't undo the publish.
set -euo pipefail
NOTES=${1:?usage: tools/publish-release.sh NOTES.md [--dry-run]}
NOTES=$(realpath "$NOTES")
cd "$(dirname "$0")/.."
REPO=$(pwd)
GIT_DIR_OF_ALL=$(git rev-parse --path-format=absolute --git-common-dir)
DRY=0
[ "${2:-}" = --dry-run ] && DRY=1
WORK=${OLO_RELEASE_WORK:-/var/tmp/olo-release}
mkdir -p "$WORK/target" "$WORK/jato" "$HOME/.cargo/registry"
LOG="$WORK/publish.log"
: > "$LOG"
say() { echo "$(date -u +%H:%M:%S) $*" | tee -a "$LOG"; }
fail() { say "failed: $*"; exit 1; }
step() { say "== $*"; }
IMAGE=olo-fedora44-build
DOCKER="docker"
docker info > /dev/null 2>&1 || DOCKER="sudo docker"
USERNS=()
if $DOCKER --version 2>/dev/null | grep -qi podman && [ "$(id -u)" != 0 ]; then
    USERNS=(--userns=keep-id)
fi
# Podman gives a container the caller's proxy settings (HTTPS_PROXY and
# the rest) unless told not to. One on this computer's own loopback (an
# agent's session has one: http://127.0.0.1:PORT) is nobody inside a
# container, where 127.0.0.1 is the container: dnf there "could not
# connect … via 127.0.0.1" and the check of step 5 ended the script with
# no word of why (2026-11-26). Such a proxy isn't passed on.
NOPROXY=()
if $DOCKER --version 2>/dev/null | grep -qi podman && env | grep -iE '^(https?|all|ftp)_proxy=' | grep -qE '://(127\.[0-9.]+|localhost|\[::1\])[:/]'; then
    NOPROXY=(--http-proxy=false)
fi
# The container sees the tree at its own path (paths in the programs are
# the tree's), the release's target folder over its target/, and Jato.
in_image() {
    # (The checkout is a worktree: its .git names the repository's own,
    # which it must see, read-only, to say what commit it is. The
    # repository's own, wherever this is run from: run from a checkout
    # that is itself a worktree, `$REPO/.git` is a file, and the
    # release's files couldn't be made, "gitfile does not point to a
    # valid repository", 2026-11-27.)
    $DOCKER run --rm "${USERNS[@]}" "${NOPROXY[@]}" --user "$(id -u):$(id -g)" \
        -v "$ROOT:$ROOT" -v "$WORK/target:$ROOT/target" -v "$GIT_DIR_OF_ALL:$GIT_DIR_OF_ALL:ro" -v "$HOME/.cargo/registry:/home/builder/.cargo/registry" \
        -v "$(command -v jato):/usr/local/bin/jato:ro" -v "$WORK/jato:/jato" -e JATO_CACHE_DIR=/jato -e HOME=/home/builder \
        "$@" -w "$ROOT" "$IMAGE" sh -c "git config --global --add safe.directory '$ROOT'; git config --global --add safe.directory '$REPO'; git config --global --add safe.directory '${GIT_DIR_OF_ALL%/.git}'; $IN"
}

step "1. the commit"
[ -f "$NOTES" ] || fail "no notes at $NOTES"
git fetch -q origin
SHA=$(git rev-parse HEAD)
git merge-base --is-ancestor "$SHA" origin/main || fail "HEAD ($SHA) isn't on origin/main: push it first"
# (Built from a checkout of its own: the working tree may change meanwhile.)
ROOT=$(tools/hooks/checkout-at "$SHA" "$WORK/src" 2>> "$LOG") || fail "couldn't check out $SHA (see $LOG)"
cd "$ROOT"
say "HEAD $SHA, on origin/main, checked out in $ROOT"

step "1b. the suite, every test forced to run"
# (The whole suite, under its five minutes, in the release's own checkout
# and on this host, in the dev profile: a release is the one place it runs
# (DEVLOOP-1). Jato restores what it built before, so this is about a
# minute; the same suite in release inside the image would build every
# test target again, close to a second release build.)
# (What it said goes in the log where it fails: which tests, how long. It
# was dropped with the variable, and a failed release named no test,
# 2026-12-01.)
SUITE=$(tools/dev/test-budget 2>> "$LOG") || {
    printf '%s\n' "$SUITE" >> "$LOG"
    fail "the suite is over five minutes, or failing (see $LOG)"
}
say "$(printf '%s\n' "$SUITE" | grep -E '^test-budget: ' | tail -1)"

step "2. the release build, in Fedora 44"
$DOCKER build -q --build-arg UID="$(id -u)" --build-arg GID="$(id -g)" -t "$IMAGE" tools/release-image >> "$LOG" 2>&1 || fail "the build image couldn't be made"
IN="jato build --release --workspace" in_image >> "$LOG" 2>&1 || fail "the release build failed (see $LOG)"
say "built"

step "3. the files"
rm -rf "$WORK/target/dist"
IN="tools/release.sh target/dist" in_image >> "$LOG" 2>&1 || fail "tools/release.sh failed (see $LOG)"
DIST="$WORK/target/dist"
ARCHIVE=$(ls "$DIST"/olo-*-x86_64.tar.zst | grep -v wallpapers | head -1)
VERSION=$(basename "$ARCHIVE" | sed -E 's/^olo-(.*)-x86_64\.tar\.zst$/\1/')
FILES=("$DIST/olo-installer-x86_64" "$DIST/olo-installer-x86_64.sha256" "$DIST/olo-installer-x86_64.sha512" "$ARCHIVE" "$ARCHIVE.sha256" "$ARCHIVE.sha512" "$DIST/olo-wallpapers-$VERSION.tar.zst")
for extra in Olo-Agent-Armada-x86_64.AppImage olo-armadad-linux-x86_64 oa-linux-x86_64 olo-armadad-linux-aarch64 oa-linux-aarch64; do
    if [ -s "$DIST/$extra" ]; then
        FILES+=("$DIST/$extra" "$DIST/$extra.sha256" "$DIST/$extra.sha512")
    fi
done
for f in "${FILES[@]}"; do [ -s "$f" ] || fail "tools/release.sh didn't make $(basename "$f")"; done
say "Olo $VERSION: $(du -ch "${FILES[@]}" | tail -1 | cut -f1) in ${#FILES[@]} files"

step "3b. the helper Rex carries"
# (What an installed Olo's own agents run: a release whose native helper
# didn't build carries an empty one, and Activity then shows nothing of the
# desktop's agents at all. It must be there for this machine, and answer
# for agents — `agent --protocol` and `agent` (BUG-29).)
IN="tools/dev/rex-carried-check target/release" in_image >> "$LOG" 2>&1 || fail "Rex carries no helper that answers for agents (see $LOG)"
say "$(grep -E '^PASS: ' "$LOG" | tail -1)"

step "4. unpacked as Setup does"
IN="jato test --release -p olo-release a_real_release -- --ignored --nocapture" in_image -e "OLO_RELEASE=$ROOT/target/dist/$(basename "$ARCHIVE")" >> "$LOG" 2>&1 || fail "the release doesn't unpack (see $LOG)"
grep -q "test tests::a_real_release_unpacks ... ok" "$LOG" || fail "the unpacking test didn't run"
say "$(grep -E '^version .* unpacked' "$LOG" | tail -1)"

step "5. every program's libraries, on Fedora 44 and 45"
cat > "$WORK/ldd-check.sh" <<'EOF'
set -e
# (What dnf says when it can't is said: thrown away, a mirror it couldn't
# reach ended the publish with no word of why.)
dnf -y -q install libinput libseat libdisplay-info libxkbcommon mesa-libgbm mesa-libEGL libdrm pixman freetype harfbuzz fontconfig pipewire-libs elfutils-libelf pam vulkan-loader sqlite-libs openssl-libs kmod-libs zstd tar > /tmp/dnf.log 2>&1 || { echo "couldn't install the libraries to check against: $(tail -2 /tmp/dnf.log | tr '\n' ' ')"; exit 3; }
mkdir -p /x && cd /x && zstd -dc /dist/$ARCHIVE | tar -xf -
n=0; for b in olo/bin/*; do out=$(ldd "$b" 2>&1 | grep "not found" || true); if [ -n "$out" ]; then echo "$b: $out"; n=$((n+1)); fi; done
echo "missing: $n of $(ls olo/bin | wc -l), $(ldd --version | head -1)"
EOF
for v in 44 45; do
    # (A check that couldn't run is said as that, not as a library missing,
    # and never ends the script unsaid.)
    out=$($DOCKER run --rm "${NOPROXY[@]}" -e "ARCHIVE=$(basename "$ARCHIVE")" -v "$DIST:/dist:ro" -v "$WORK/ldd-check.sh:/c.sh:ro" "registry.fedoraproject.org/fedora:$v" sh /c.sh 2>&1 | tail -20) || true
    echo "$out" >> "$LOG"
    echo "$out" | grep -q "^missing: " || fail "the check on Fedora $v couldn't run: $(echo "$out" | tail -2 | tr '\n' ' ')"
    echo "$out" | grep -q "^missing: 0 of" || fail "on Fedora $v a program lacks a library: $(echo "$out" | grep -v '^missing' | head -3)"
    say "Fedora $v: $(echo "$out" | grep '^missing')"
done

step "6. its name"
DAY=$(echo "$VERSION" | cut -d- -f1)
TAG="v$DAY"; TITLE="Olo $DAY"; n=1
while gh release view "$TAG" > /dev/null 2>&1 || git ls-remote --exit-code --tags origin "refs/tags/$TAG" > /dev/null 2>&1; do
    n=$((n + 1)); TAG="v$DAY.$n"; TITLE="Olo $DAY (update $n)"
done
sed "s/VERSION/$VERSION/g" "$NOTES" > "$WORK/notes.md"
say "$TAG, \"$TITLE\""

if [ "$DRY" = 1 ]; then
    say "dry run: $TAG made and checked in $DIST, nothing published"
    exit 0
fi

step "7. published"
if ! gh release create "$TAG" --title "$TITLE" --target "$SHA" --notes-file "$WORK/notes.md" --latest "${FILES[@]}" >> "$LOG" 2>&1; then
    gh release view "$TAG" > /dev/null 2>&1 || fail "GitHub didn't take the release (see $LOG)"
    say "the release is there, some of its files may not be: sent again below"
fi
# (A file that didn't go up, or went up short, is sent again. What gh
# says when it can't answer goes to the log: an empty answer was read as
# "not whole", and update 8's check failed on a file that was.)
whole() { gh release view "$TAG" --json assets -q ".assets[] | select(.name == \"$(basename "$1")\") | .size" 2>>"$LOG"; }
for f in "${FILES[@]}"; do
    for try in 1 2 3; do
        [ "$(whole "$f")" = "$(stat -c %s "$f")" ] && break
        say "$(basename "$f") isn't whole there: sending it again ($try of 3)"
        gh release upload "$TAG" "$f" --clobber >> "$LOG" 2>&1 || true
    done
done

step "8. checked"
# (Asked again, a few seconds apart, before a file is said not to be
# whole: GitHub's answer just after a large upload can lag or fail, and
# update 8's wallpapers, whole there, were said not to be 7 s after they
# were seen whole.)
for f in "${FILES[@]}"; do
    want=$(stat -c %s "$f")
    for try in 1 2 3 4 5; do
        got=$(whole "$f")
        [ "$got" = "$want" ] && break
        [ "$try" = 5 ] && fail "$(basename "$f") isn't whole on GitHub: it says ${got:-nothing} of $want bytes"
        say "$(basename "$f"): GitHub says ${got:-nothing} of $want bytes; asking again in 10 s ($try of 5)"
        sleep 10
    done
done
step "9. the older releases"
# (Only now, with the new one up whole: the last three are never fewer
# than three good ones.)
if out=$("$REPO/tools/release-prune.sh" 2>&1); then
    say "$(echo "$out" | tail -1)"
else
    say "the older releases weren't all deleted: $(echo "$out" | grep -E "couldn't|didn't" | head -3 | tr '\n' ' ')(tools/release-prune.sh again)"
fi
echo "$out" >> "$LOG"
step "10. this host"
if [ "${OLO_NO_HOST_UPGRADE:-}" = 1 ]; then
    say "left as it is (OLO_NO_HOST_UPGRADE)"
elif out=$(OLO_RELEASE_WORK="$WORK" "$REPO/tools/dev/host-upgrade" 2>&1); then
    echo "$out" >> "$LOG"
    say "$(echo "$out" | tail -1)"
else
    echo "$out" >> "$LOG"
    say "this host wasn't upgraded: $(echo "$out" | tail -1) (tools/dev/host-upgrade again)"
fi
URL=$(gh release view "$TAG" --json url -q .url)
say "published $URL"
