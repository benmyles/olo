#!/bin/bash
# Make and publish Olo's release on GitHub from this tree's HEAD, in one
# go and the same way each time (Ben, 2026-11-24: "add a script/tool or
# something to publish the release more reliably in the future too, and
# make sure you always run it in the background so you can move on with
# work instead of waiting for a slow upload").
#
#   tools/publish-release.sh NOTES.md [--dry-run]
#   tools/publish-release.sh --choose-only
#
# NOTES.md: the release's notes, as the last release's are written
# ("What's new", "What's fixed", "Files"); VERSION in it is put in as the
# release's own (olo-VERSION-x86_64.tar.zst). --dry-run makes and checks
# everything and publishes nothing.
#
# Run it in the background: building, packing and uploading 2.3 GB take a
# while, and nothing in it needs anyone. Everything it does is written to
# $WORK/publish.log (WORK: OLO_RELEASE_WORK; else /var/tmp/olo-release
# where that is the caller's own or not there yet; else
# /var/tmp/olo-release-ACCOUNT; taken only where it is a folder of the
# caller's own, no link, that nobody else can write, and made 0700 where
# it isn't there: what is uploaded is built in it),
# its last line "published URL", "dry run: … made and checked", or
# "failed: WHY", and its exit is 0 only when the release is up whole.
#
# Where its containers run is chosen by trying, in this order, each a real
# run of the image the release is built on (tools/release-image's FROM),
# each with a time limit of its own, the first that runs taken: docker;
# podman, rootless (where docker isn't podman already); `sudo -n docker`
# (never a password asked for); a machine of its own. The log names what
# was chosen and why each one before it was passed over. --choose-only
# does that alone: it says what it would choose and why, and builds,
# writes and publishes nothing (so its first real run isn't a release's).
# OLO_RELEASE_TRY_LIMIT is each try's limit in seconds (600: the image
# pulled on a slow line); sudo's own check has 20.
#
# Where no container can run here (an agent's session: its sandbox lets
# nothing mount, and its one id leaves podman none to map), the suite
# (1b) and the container steps (2 to 5) run in a Fedora 44 machine of the
# release's own, on a QEMU of this computer (tools/dev/armada-vm, which
# says what to install where there is none): the work folder (the
# checkout, Jato), the Git store, the cargo registry and this computer's
# Rust toolchain shared with it at their own paths, what tools/needs.txt
# lists installed in it. Everything is built, tested and packed from a
# copy of the commit on its own disk (cloned from the store, Git LFS's
# files whole; its HEAD the commit and its git status clean, checked
# before anything is built), the builds' targets and Jato's caches there
# too; `dist` is copied back out. What is published is published from
# here, and the machine goes with the script however it ends. Run it
# holding every place of this host's build slot: it takes none itself,
# so its caller asks for all four, `oa slot exec build --` four times in a
# row before it: the suite's five minutes are the suite's, not other
# builds'.
# OLO_RELEASE_MACHINE=1 asks for the machine where containers could run.
# Where the build goes, the suite goes: wherever the build is a
# machine's, the suite runs in that machine too, never in the session
# that started it (an agent's session can't run 38 of its tests, so a
# release made from one would never pass its suite there).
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
#      this host's dev profile (the checkout being released); in the
#      machine, where there is one, as its own user, sam.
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
USAGE="usage: tools/publish-release.sh NOTES.md [--dry-run] | --choose-only"
CHOOSE_ONLY=0
if [ "${1:-}" = --choose-only ]; then
    CHOOSE_ONLY=1
else
    NOTES=${1:?$USAGE}
    NOTES=$(realpath "$NOTES")
fi
cd "$(dirname "$0")/.."
REPO=$(pwd)
VM="$REPO/tools/dev/armada-vm"

# Where the release's containers run (above): DOCKER the command that runs
# them here, or MACHINE the machine's name; CHOSEN says which in words, and
# PASSED why each one tried before it was passed over, a line each.
BASE_IMAGE=$(awk '/^FROM / { print $2; exit }' tools/release-image/Dockerfile)
TRY_LIMIT=${OLO_RELEASE_TRY_LIMIT:-600}
DOCKER=
MACHINE=
CHOSEN=
PASSED=()
WHY=
passed() { PASSED+=("$1: passed over: $2"); }
last_words() { printf '%s\n' "$1" | grep -v '^[[:space:]]*$' | tail -n 1; }
# (Why a try failed, in a line: sudo's first where it is sudo that refused,
# which says why ("The "no new privileges" flag is set…"; its last only says
# what a container's owner might change), else the tool's last.)
why_words() {
    local first
    first=$(printf '%s\n' "$1" | grep -m 1 -v '^[[:space:]]*$')
    case "$first" in
        sudo:*) printf '%s\n' "$first" ;;
        *) last_words "$1" ;;
    esac
}
# (A real run of the image by COMMAND… (`docker`, `sudo -n docker`), bounded:
# a daemon that never answers, or a pull that never ends, is passed over in
# its time, never waited on. Why not, in WHY.)
runs_image() {
    local out rc=0 limit
    out=$(timeout -k 5 "$TRY_LIMIT" "$@" run --rm "$BASE_IMAGE" true 2>&1 < /dev/null) || rc=$?
    [ $rc = 0 ] && return 0
    if [ $rc = 124 ] || [ $rc = 137 ]; then
        limit=$([ $((TRY_LIMIT % 60)) = 0 ] && echo "$((TRY_LIMIT / 60)) min" || echo "$TRY_LIMIT s")
        WHY="timed out after $limit pulling and running $BASE_IMAGE"
    else
        WHY=$(why_words "$out")
        [ -n "$WHY" ] || WHY="exit $rc running $BASE_IMAGE"
    fi
    return 1
}
choose_runner() {
    if [ "${OLO_RELEASE_MACHINE:-}" = 1 ]; then
        MACHINE=olo-release-$$
        CHOSEN="a machine of its own, as OLO_RELEASE_MACHINE=1 asks"
        return 0
    fi
    local out rc
    # 1. docker
    if ! command -v docker > /dev/null; then
        passed docker "not installed"
    elif runs_image docker; then
        DOCKER=docker CHOSEN=docker
        return 0
    else
        passed docker "$WHY"
    fi
    # 2. podman, rootless
    if ! command -v podman > /dev/null; then
        passed podman "not installed"
    elif command -v docker > /dev/null && timeout -k 5 20 docker --version 2>/dev/null < /dev/null | grep -qi podman; then
        passed podman "docker here is podman, tried above"
    elif runs_image podman; then
        DOCKER=podman CHOSEN="podman, rootless"
        return 0
    else
        passed podman "$WHY"
    fi
    # 3. sudo -n docker: never a password asked for, and its check bounded too.
    if ! command -v docker > /dev/null; then
        passed "sudo docker" "docker isn't installed"
    else
        rc=0
        out=$(timeout -k 5 20 sudo -n docker info 2>&1 > /dev/null < /dev/null) || rc=$?
        if [ $rc = 124 ] || [ $rc = 137 ]; then
            passed "sudo docker" "sudo -n docker info didn't answer in 20 s"
        elif [ $rc != 0 ]; then
            out=$(why_words "$out")
            passed "sudo docker" "${out:-sudo -n docker info: exit $rc}"
        elif runs_image sudo -n docker; then
            DOCKER="sudo docker" CHOSEN="sudo docker"
            return 0
        else
            passed "sudo docker" "$WHY"
        fi
    fi
    # 4. A machine of its own, on QEMU here: the direct road alone, which
    # takes its processors, disk, shares and packages (podman's takes none).
    if ! out=$(timeout -k 5 60 /usr/bin/python3 "$VM" road 2>&1); then
        passed "a machine of its own" "$(last_words "$out")"
        return 1
    fi
    case "$out" in
        direct:*)
            MACHINE=olo-release-$$
            CHOSEN="a machine of its own (${out#direct: })"
            ;;
        *)
            passed "a machine of its own" "no QEMU here, and the release's machine needs one: $(last_words "$out")"
            return 1
            ;;
    esac
}
if [ "$CHOOSE_ONLY" = 1 ]; then
    rc=0
    choose_runner || rc=$?
    for line in ${PASSED[@]+"${PASSED[@]}"}; do echo "publish-release: $line"; done
    if [ $rc = 0 ]; then
        echo "publish-release: chosen: $CHOSEN"
    else
        echo "publish-release: nothing here can run the release's containers (above): no container, and no machine"
    fi
    exit $rc
fi
GIT_DIR_OF_ALL=$(git rev-parse --path-format=absolute --git-common-dir)
DRY=0
[ "${2:-}" = --dry-run ] && DRY=1
if [ -n "${OLO_RELEASE_WORK:-}" ]; then
    WORK=$OLO_RELEASE_WORK
elif [ ! -e /var/tmp/olo-release ] || [ "$(stat -c %u /var/tmp/olo-release)" = "$(id -u)" ]; then
    WORK=/var/tmp/olo-release
else
    WORK=/var/tmp/olo-release-$(id -un)
fi
# (What is built and uploaded is made in it: taken only where it is a folder of the
# caller's own, no link, that nobody else can write (in /var/tmp any account can make a
# name first); made private where it isn't there. Said before anything is written.)
case "$WORK" in /*) ;; *) echo "publish-release: OLO_RELEASE_WORK is a full path, not $WORK" >&2; exit 1 ;; esac
if [ ! -e "$WORK" ] && [ ! -L "$WORK" ]; then
    mkdir -p "$(dirname "$WORK")" && mkdir -m 0700 "$WORK" || { echo "publish-release: couldn't make $WORK" >&2; exit 1; }
fi
if [ -L "$WORK" ] || [ ! -d "$WORK" ] || [ "$(stat -c %u "$WORK")" != "$(id -u)" ]; then
    echo "publish-release: $WORK isn't a folder of this account's own (a link, a file, or another's): nothing is built in it; OLO_RELEASE_WORK names one of yours" >&2
    exit 1
fi
# (Writable by others: refused. By its group: only where that group is the
# caller's own and no one else's, as a person's umask of 002 leaves their
# folders: its gid the caller's, no member listed, no other account's
# primary group.)
mode=$(stat -c %a "$WORK")
group_alone() {
    local gid=$1 me
    me=$(id -un)
    [ "$gid" = "$(id -g)" ] || return 1
    [ -z "$(getent group "$gid" | cut -d: -f4 | tr ',' '\n' | grep -vx "$me")" ] || return 1
    [ -z "$(getent passwd | awk -F: -v g="$gid" -v me="$me" '$4 == g && $1 != me')" ]
}
if [ $(( 8#$mode & 8#002 )) -ne 0 ] || { [ $(( 8#$mode & 8#020 )) -ne 0 ] && ! group_alone "$(stat -c %g "$WORK")"; }; then
    echo "publish-release: $WORK can be written by others than this account, and what is uploaded is made in it: chmod go-w $WORK" >&2
    exit 1
fi
# (The registry as cargo takes it: CARGO_HOME's, else ~/.cargo's. It was
# always ~/.cargo's, and a run with a HOME of its own gave the machine an
# empty registry, its suite fetching every crate there, 2026-12-08.)
CARGO_AT=${CARGO_HOME:-$HOME/.cargo}
mkdir -p "$WORK/target" "$WORK/jato" "$CARGO_AT/registry"
LOG="$WORK/publish.log"
: > "$LOG"
say() { echo "$(date -u +%H:%M:%S) $*" | tee -a "$LOG"; }
fail() { say "failed: $*"; exit 1; }
step() { say "== $*"; }
IMAGE=olo-fedora44-build
step "where its containers run"
choose_runner_rc=0
choose_runner || choose_runner_rc=$?
for line in ${PASSED[@]+"${PASSED[@]}"}; do say "$line"; done
[ "$choose_runner_rc" = 0 ] || fail "nothing here can run the release's containers (above): no container, and no machine"
say "chosen: $CHOSEN"
# (A command run in the machine, as its `sam`, each word quoted for its shell.)
guest() { "$VM" ssh "$MACHINE" "$(printf '%q ' "$@")"; }
# (Where a container's target, cargo registry, Jato and Jato's cache come
# from: in the machine, the target, the registry and the cache on its own
# disk (9p is slow for a build's many small files, the registry's locks
# wouldn't reach this computer's cargo, and Jato's index is a memory map
# 9p can't give: "libmdbx error 22: Invalid argument", the first dry run's
# step 4, 2026-12-08), Jato a copy in the work folder.)
TARGET_AT="$WORK/target"
REGISTRY_AT="$CARGO_AT/registry"
RUSTUP_AT=${RUSTUP_HOME:-$HOME/.rustup}
JATO_AT=$(command -v jato)
JATO_CACHE_AT="$WORK/jato"
CONTAINER_OPTS=()
USERNS=()
if [ -n "$MACHINE" ]; then
    DOCKER="guest podman"
    TARGET_AT=/home/sam/olo-release/target
    REGISTRY_AT=/home/sam/olo-release/cargo/registry
    JATO_AT="$WORK/jato-bin"
    JATO_CACHE_AT=/home/sam/olo-release/jato
    USERNS=(--userns=keep-id)
    # (The shared folders are 9p's, which SELinux in the machine labels for
    # no container: the machine is the release's alone.)
    CONTAINER_OPTS=(--security-opt label=disable)
elif $DOCKER --version 2>/dev/null | grep -qi podman && [ "$(id -u)" != 0 ]; then
    USERNS=(--userns=keep-id)
fi
# Podman gives a container the caller's proxy settings (HTTPS_PROXY and
# the rest) unless told not to. One on this computer's own loopback (an
# agent's session has one: http://127.0.0.1:PORT) is nobody inside a
# container, where 127.0.0.1 is the container: dnf there "could not
# connect … via 127.0.0.1" and the check of step 5 ended the script with
# no word of why (2026-11-26). Such a proxy isn't passed on.
NOPROXY=()
# (In the machine there is no proxy to pass on.)
if [ -z "$MACHINE" ] && $DOCKER --version 2>/dev/null | grep -qi podman && env | grep -iE '^(https?|all|ftp)_proxy=' | grep -qE '://(127\.[0-9.]+|localhost|\[::1\])[:/]'; then
    NOPROXY=(--http-proxy=false)
fi
# The container sees the tree at its own path (paths in the programs are
# the tree's): the release's checkout, or in the machine the commit's copy
# on its disk; the release's target folder over its target/, and Jato.
in_image() {
    # (The checkout is a worktree: its .git names the repository's own,
    # which it must see, read-only, to say what commit it is. The
    # repository's own, wherever this is run from: run from a checkout
    # that is itself a worktree, `$REPO/.git` is a file, and the
    # release's files couldn't be made, "gitfile does not point to a
    # valid repository", 2026-11-27.)
    $DOCKER run --rm "${USERNS[@]}" "${NOPROXY[@]}" "${CONTAINER_OPTS[@]}" --user "$(id -u):$(id -g)" \
        -v "$SRC_AT:$ROOT" -v "$TARGET_AT:$ROOT/target" -v "$GIT_DIR_OF_ALL:$GIT_DIR_OF_ALL:ro" -v "$REGISTRY_AT:/home/builder/.cargo/registry" \
        -v "$JATO_AT:/usr/local/bin/jato:ro" -v "$JATO_CACHE_AT:/jato" -e JATO_CACHE_DIR=/jato -e HOME=/home/builder \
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

# The release's machine, started before the suite where there is to be
# one: what tools/needs.txt lists installed in it, for the suite. Its disk,
# in GB (a qcow2 overlay: it takes from this computer what is written).
MACHINE_DISK=200
machine_up() {
    # (As much of this computer's memory as half of it, up to 96 GB, and
    # its processors, or as many as CARGO_BUILD_JOBS says: a release build
    # is the build slot's holder's.)
    memory=$(awk '/^MemTotal/ { m = int($2 / 2048); print (m > 98304 ? 98304 : m) }' /proc/meminfo)
    cp --reflink=auto "$(command -v jato)" "$JATO_AT"
    # (A name taken, 3, is another's: never taken down, another tried.
    # `$$` repeats between sessions, each agent's run counting its processes
    # from 1, and the machines' folder is the account's for all of them.
    # Ports taken meanwhile, 4: this run's own machine, taken down, other
    # ports tried. Anything else: this run's own, taken down, and said.)
    for try in 1 2 3 4 5 6; do
        rc=0
        "$VM" up "$MACHINE" --image fedora44 --cpus "${CARGO_BUILD_JOBS:-$(nproc)}" --memory "$memory" --disk "$MACHINE_DISK" --packages podman \
            --share "$WORK" --share "$GIT_DIR_OF_ALL:ro" --share "$CARGO_AT/registry:ro" --share "$RUSTUP_AT:ro" \
            --ssh-port $((20000 + RANDOM % 20000)) --quic-port $((40000 + RANDOM % 20000)) --while-alive $$ >> "$LOG" 2>&1 || rc=$?
        case $rc in
            0) break ;;
            3) MACHINE=olo-release-$$-$try ;;
            4) "$VM" down "$MACHINE" >> "$LOG" 2>&1 || true ;;
            *)
                "$VM" down "$MACHINE" >> "$LOG" 2>&1 || true
                fail "the release's machine didn't start (see $LOG)"
                ;;
        esac
    done
    [ "$rc" = 0 ] || fail "the release's machine couldn't start: its names were taken or no ports were free, six tries (see $LOG)"
    trap '"$VM" down "$MACHINE" > /dev/null 2>&1 || true' EXIT
    guest sh -c "mkdir -p $TARGET_AT $REGISTRY_AT $JATO_CACHE_AT && cp -a '$CARGO_AT/registry/.' $REGISTRY_AT/" >> "$LOG" 2>&1 || fail "the machine couldn't take the cargo registry (see $LOG)"
    say "in a machine of its own: $("$VM" list | grep "^$MACHINE" | cut -f1-2 | tr '\t' ' ')"
    # (The release's own list, as of the commit released: what a computer
    # the suite runs on has, tools/setup.sh's too. A pc: need with no
    # package is dnf's pkgconfig(NAME), as setup.sh asks for it.)
    local needs=() check package
    while read -r check package; do
        needs+=("${package:-pkgconfig(${check#pc:})}")
    done < <(grep -Ev '^[[:space:]]*(#|$)' "$ROOT/tools/needs.txt")
    [ ${#needs[@]} -gt 0 ] || fail "tools/needs.txt lists nothing"
    guest sudo dnf -y install "${needs[@]}" >> "$LOG" 2>&1 || fail "the machine couldn't install what tools/needs.txt lists (see $LOG)"
    say "what the suite needs installed in it: ${#needs[@]} packages"
}
if [ -n "$MACHINE" ]; then machine_up; fi

# Where it is built, tested and packed from: the release's checkout here;
# in the machine, a copy of the commit on the machine's own disk (over 9p
# the suite paid cargo's freshness check on every file, 117 s of its 337,
# the 2026-12-08 dry run). Exactly the commit: cloned from the Git store
# (shared read-only, its objects read from there), its Git LFS files put
# whole from the release's checkout, then its HEAD the commit and `git
# status` empty, untracked and ignored files counted, checked and said
# before anything is built. A difference stops the run. Where a person
# keeps a checkout, ~/src/olo: the fuzz crate's sandbox test lets nothing
# else of HOME into its sandbox, and a copy at ~/olo-release/src showed
# there as a leak (the 2026-12-08 dry run).
SRC_AT=$ROOT
if [ -n "$MACHINE" ]; then
    SRC_AT=/home/sam/src/olo
    cat > "$WORK/machine-copy.sh" <<'EOF'
set -eu
store=$1 from=$2 to=$3 sha=$4
for d in "$store" "${store%/.git}" "$to"; do git config --global --add safe.directory "$d"; done
rm -rf "$to"
GIT_LFS_SKIP_SMUDGE=1 git clone --quiet --shared --no-checkout "$store" "$to"
cd "$to"
# (Nothing is fetched for LFS: its files come whole from the checkout the
# release made, and `git status` below cleans each to compare it.)
git lfs install --local --skip-smudge > /dev/null
git checkout --quiet --detach "$sha"
git lfs ls-files -n > .git/lfs-files
lfs=0
while IFS= read -r f; do cp "$from/$f" "$f"; lfs=$((lfs + 1)); done < .git/lfs-files
# (Git calls a file whose size isn't its index's changed, unread: put
# whole over their pointers, each LFS file is added again, which writes
# its size there. One that isn't the commit's then differs from HEAD.)
git --literal-pathspecs add --pathspec-from-file=.git/lfs-files
head=$(git rev-parse HEAD)
[ "$head" = "$sha" ] || { echo "its HEAD is $head, not $sha"; exit 3; }
differs=$(git status --porcelain=v1 --untracked-files=all --ignored)
[ -z "$differs" ] || { echo "its git status isn't clean: $(printf '%s\n' "$differs" | head -5 | tr '\n' ' ')"; exit 3; }
echo "$(git ls-files | wc -l) tracked files, $lfs of them Git LFS's (whole), HEAD $head, git status clean"
EOF
    copied=$(guest sh "$WORK/machine-copy.sh" "$GIT_DIR_OF_ALL" "$ROOT" "$SRC_AT" "$SHA" 2>> "$LOG") \
        || fail "the machine's copy of $SHA isn't the commit, and nothing was built: ${copied:-the copy failed} (see $LOG)"
    say "the commit copied to the machine's own disk, $SRC_AT: $copied"
fi

step "1b. the suite, every test forced to run"
# (The whole suite, under its five minutes, in the release's own checkout
# and on this host, in the dev profile: a release is the one place it runs
# (DEVLOOP-1). Jato restores what it built before, so this is about a
# minute; the same suite in release inside the image would build every
# test target again, close to a second release build. Where the release
# has a machine, in the machine: an agent's session is no computer as
# people have it, and 38 of the suite's tests can't run in one.)
# (What it said goes in the log where it fails: which tests, how long. It
# was dropped with the variable, and a failed release named no test,
# 2026-12-01.)
if [ -n "$MACHINE" ]; then
    # (In the machine, as its sam, on a computer as people have it: in the
    # commit's copy on the machine's own disk, its target and Jato's cache
    # on that disk too, this computer's toolchain (the one
    # rust-toolchain.toml pins, shared read-only at its own path: its
    # programs on PATH, no rustup to write in it), Jato the
    # work folder's copy, a cargo home of the machine's own with the
    # registry's copy. No Jato cache comes in, so its suite is built from
    # nothing: tens of minutes, not the minute here.)
    # (Nothing is fetched there, in either of test-budget's phases
    # (CARGO_NET_OFFLINE): a build that fetched is one Jato doesn't keep,
    # and the timed phase then built the workspace again, 676 s against the
    # 300, 2026-12-08. A crate the copy lacks fails the run, named.)
    # (Jato's budget there, half the machine's disk: its default, a tenth of
    # the disk, 20 GiB of 200, evicted the build's own results before the
    # timed phase could take them back, the same day. The machine's disk is
    # btrfs, where Jato's results are clones of the target's files.)
    toolchain=$(dirname "$(rustup which rustc 2>> "$LOG")")
    case $toolchain in
        "$RUSTUP_AT"/*) ;;
        *) fail "the toolchain the tree pins ($toolchain) isn't in $RUSTUP_AT, which the machine is given" ;;
    esac
    OWN=/home/sam/olo-release
    rm -rf "$WORK/suite"
    SUITE=$(guest sh -c "set -e
        mkdir -p $OWN/suite-jato $OWN/bin
        ln -sfn '$JATO_AT' $OWN/bin/jato
        cd '$SRC_AT'
        rc=0
        env PATH='$toolchain':$OWN/bin:/usr/local/bin:/usr/bin:/usr/local/sbin:/usr/sbin CARGO_HOME=$OWN/cargo RUSTUP_HOME='$RUSTUP_AT' \
            CARGO_NET_OFFLINE=true JATO_CACHE_DIR=$OWN/suite-jato JATO_MAX_SIZE=$((MACHINE_DISK / 2))GiB tools/dev/test-budget || rc=\$?
        echo \"the whole test build: \$(du -sh $SRC_AT/target | cut -f1) of target, \$(du -sh $OWN/suite-jato | cut -f1) of Jato's cache (its budget $((MACHINE_DISK / 2)) GiB)\" >&2
        exit \$rc" 2>> "$LOG") || {
        printf '%s\n' "$SUITE" >> "$LOG"
        # (Its own output is in the machine's /var/tmp, which goes with it.)
        mkdir -p "$WORK/suite"
        guest sh -c "cp /var/tmp/olo-test-budget-* '$WORK/suite/'" >> "$LOG" 2>&1 || true
        say "the suite's own output, copied out of the machine: $WORK/suite"
        # (Cargo's own words where the copy lacked a crate: it names it.)
        missing=$(grep -a -h -m1 -E '^error: .*(offline|no matching package|failed to download|failed to get)' "$WORK"/suite/olo-test-budget-*.build 2> /dev/null)
        [ -z "$missing" ] || fail "the machine's copy of the cargo registry ($CARGO_AT/registry) lacks what the suite needs, and nothing is fetched there: $missing (fetch it here, with cargo fetch in $ROOT, and run again)"
        fail "the suite is over five minutes, or failing (see $LOG)"
    }
else
    SUITE=$(tools/dev/test-budget 2>> "$LOG") || {
        printf '%s\n' "$SUITE" >> "$LOG"
        fail "the suite is over five minutes, or failing (see $LOG)"
    }
fi
# (Its time, its slowest tests and binaries, in the log as it passed too:
# a green suite's own output is deleted, and goes with the machine.)
while IFS= read -r line; do
    case $line in "test-budget: "*) say "$line" ;; *) printf '%s\n' "$line" >> "$LOG" ;; esac
done <<< "$SUITE"

step "2. the release build, in Fedora 44"
$DOCKER build -q --build-arg UID="$(id -u)" --build-arg GID="$(id -g)" -t "$IMAGE" "$SRC_AT/tools/release-image" >> "$LOG" 2>&1 || fail "the build image couldn't be made"
IN="jato build --release --workspace" in_image >> "$LOG" 2>&1 || fail "the release build failed (see $LOG)"
say "built"

step "3. the files"
rm -rf "$WORK/target/dist"
IN="tools/release.sh target/dist" in_image >> "$LOG" 2>&1 || fail "tools/release.sh failed (see $LOG)"
if [ -n "$MACHINE" ]; then
    guest cp -a "$TARGET_AT/dist" "$WORK/target/" >> "$LOG" 2>&1 || fail "the files couldn't be copied out of the machine (see $LOG)"
fi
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
    out=$($DOCKER run --rm "${NOPROXY[@]}" "${CONTAINER_OPTS[@]}" -e "ARCHIVE=$(basename "$ARCHIVE")" -v "$DIST:/dist:ro" -v "$WORK/ldd-check.sh:/c.sh:ro" "registry.fedoraproject.org/fedora:$v" sh /c.sh 2>&1 | tail -20) || true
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
