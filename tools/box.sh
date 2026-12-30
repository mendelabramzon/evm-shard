#!/bin/sh
# evm-shard is built, tested and run on the box: the laptop holds its code and nothing else.
#
#   tools/box.sh sync              # this working tree -> the box
#   tools/box.sh build             # sync, then cargo build --release there
#   tools/box.sh test [ARGS]       # sync, then cargo test --profile tests [ARGS]
#   tools/box.sh run ARGS          # the built binary there, until it ends; its output here
#   tools/box.sh start NAME ARGS   # the same left running as container evm-shard-NAME, its output in out/NAME.log
#   tools/box.sh log NAME [N]      # the last N lines of that output (40)
#   tools/box.sh stop NAME         # that container stopped
#   tools/box.sh ps                # what of evm-shard runs there
#
# The service (Ethereum mainnet, deploy/evm-shard-eth.service):
#   tools/box.sh release           # HEAD -- committed, and on GitHub's main -- tested and built there from its tree alone
#   tools/box.sh install REV [WHICH]  # that tested binary put in place (/opt/evm-shard/bin), the services that run restarted
#                                  # (WHICH: one alone -- eth, lp, or another chain's NAME -- or none; the others take the
#                                  # binary at their next restart)
#   tools/box.sh unit              # the service's user, folders, unit, flags, watch list; enabled (not started)
#   tools/box.sh part-unit NAME .. # a rollup's node (deploy/evm-shard-part@.service, an instance a chain: arbitrum,
#                                  # robinhood, base): its unit, flags, lists; enabled (not started)
#   tools/box.sh peers-unit NAME .. # the same for a chain held by its peers alone (deploy/evm-shard-peers@.service: polygon,
#                                  # bsc)
#   tools/box.sh keep-unit         # the keeper's unit (deploy/evm-shard-keep@.service) and its user put in place:
#                                  # nothing enabled or started (real money: a person starts it, docs/keep.md)
#   tools/box.sh seed              # the research node's state and the nodes that let it in -> the service's (stopped)
#   tools/box.sh svc start|stop|restart [WHICH]   # the node (or lp: the LP board's reader; or another chain's NAME)
#   tools/box.sh status            # what the services say of themselves
#
# Everything runs in containers of the research slice (~/bin/rrun there: capped CPU and memory, below the live
# services), and is the first that the kernel ends when the machine has no memory left: a build can be begun again, and
# a live service was killed beside a few of them (2026-12-30). The machine is named in tools/box.env (not in the repository):
#   BOX=user@host        SSH="ssh -o BatchMode=yes ..."        DIR=scratch/evm-shard (under the home directory there)
set -eu
cd "$(dirname "$0")/.."
[ -f tools/box.env ] && . tools/box.env
die() { echo "box: $*" >&2; exit 2; }
: "${BOX:?tools/box.env names no BOX}"
SSH=${SSH:-ssh -o BatchMode=yes}
DIR=${DIR:-scratch/evm-shard}
IMAGE=${IMAGE:-rust:1-slim}
case "$DIR" in "" | *[!A-Za-z0-9._/+-]*) die "DIR: a plain path" ;; esac
case "$IMAGE" in "" | *[!A-Za-z0-9._/:-]*) die "IMAGE: an image's name" ;; esac
name() { case "$1" in "" | *[!A-Za-z0-9._-]*) die "'$1': not a name" ;; esac; }
# the unit that is meant by eth (or nothing), lp, or the name of another chain's node
unit_of() {
    case "${1:-}" in "" | eth) echo evm-shard-eth; return ;; lp) echo evm-shard-lp-eth; return ;; esac
    name "$1"
    for kind in part peers; do
        if [ -f "deploy/$kind-$1.args" ]; then echo "evm-shard-$kind@$1"; return; fi
    done
    die "'$1': neither eth nor lp nor another chain's node (deploy/part-NAME.args, deploy/peers-NAME.args)"
}
# arguments as one line a remote shell reads back as the same arguments
quoted() { for a in "$@"; do printf " '%s'" "$(printf '%s' "$a" | sed "s/'/'\\\\''/g")"; done; }

sync() {
    $SSH "$BOX" "mkdir -p $DIR/src/evm-shard $DIR/cargo $DIR/out"
    rsync -a --delete --exclude .git --exclude target --exclude tools/box.env -e "$SSH" ./ "${BOX}:$DIR/src/evm-shard/"
}

# a command of the build image, in the source tree there
cargo_there() {
    $SSH "$BOX" "sh -eu -s -- $DIR $IMAGE$(quoted "$@")" <<'REMOTE'
dir=$1; image=$2; shift 2
cd "$HOME/$dir"
exec 9>build.lock
flock -w 1800 9 || { echo "box: another build holds the tree" >&2; exit 1; }
~/bin/rrun --rm --name "evm-shard-build-$$" --oom-score-adj 1000 -m 3g --cpus 2 --user "$(id -u):$(id -g)" \
    -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TERM_COLOR=never -e RUSTFLAGS='-C target-cpu=x86-64-v3' \
    -v "$PWD/src:/w" -v "$PWD/cargo:/cargo" -w /w/evm-shard "$image" nice -n 10 "$@"
REMOTE
}

# a release: the tree of HEAD, tested and built there, its binary's checksum written beside it only if every test passed (the tests come
# first: where one fails, nothing is built)
release() {
    git diff --quiet HEAD -- || die "the working tree has changes: a release is a commit"
    git fetch -q origin main || die "GitHub's main was not fetched"
    # one commit, named once: what is archived is what the binary will say
    sha=$(git rev-parse HEAD)
    git merge-base --is-ancestor "$sha" origin/main || die "HEAD is not on GitHub's main: push it first"
    rev=$(printf '%s' "$sha" | cut -c1-12)
    # the tree, whole, beside the build; opened under the build's lock
    spot=$($SSH "$BOX" "mkdir -p $DIR/build && mktemp $DIR/build/tree.XXXXXXXX") || die "the box gave no place for the tree"
    case "$spot" in "$DIR"/build/tree.????????) ;; *) die "the box's place for the tree does not read" ;; esac
    git archive --format=tar "$sha" | $SSH "$BOX" "cat >$spot" || die "the tree did not reach the box"
    $SSH "$BOX" "sh -eu -s -- $DIR $IMAGE $rev $spot" <<'REMOTE'
dir=$1; image=$2; rev=$3; tree=$4
cd "$HOME/$dir"
exec 9>build.lock
flock -w 1800 9 || { echo "box: another build holds the tree" >&2; exit 1; }
tree="$HOME/$tree"    # (named from the home folder, as ssh's commands are)
rm -rf "build/$rev" && mkdir -p "build/$rev" && tar -x -C "build/$rev" -f "$tree" && rm -f "$tree"
cd "build/$rev"
rc=0
~/bin/rrun --rm --name "evm-shard-release-$$" --oom-score-adj 1000 -m 3g --cpus 2 --user "$(id -u):$(id -g)" \
    -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TERM_COLOR=never -e RUSTFLAGS='-C target-cpu=x86-64-v3' -e EVM_SHARD_REV="$rev" \
    -v "$PWD:/w" -v "$HOME/$dir/cargo:/cargo" -w /w "$image" sh -ec '
        nice -n 10 cargo test --profile tests -j 2
        nice -n 10 cargo build --release -j 2
        ./target/release/evm-shard --version' >build.log 2>&1 || rc=$?
grep -E '^(error|warning: unused|test result)|FAILED|panicked|^evm-shard ' build.log || true
[ "$rc" = 0 ] || { echo "box: the build or its tests failed: $HOME/$dir/build/$rev/build.log" >&2; exit 1; }
case "$(./target/release/evm-shard --version)" in *"($rev)") ;; *) echo "box: the binary does not say $rev" >&2; exit 1 ;; esac
sha256sum target/release/evm-shard | cut -d' ' -f1 >release.ok
echo "release $rev: sha256 $(cat release.ok), every test passed"
REMOTE
}

# the binary of a tested release put in place, and the service (if it is there) restarted on it
install_rev() {
    rev=$1; name "$rev"
    case "${2:-}" in "") only=all ;; none) only=none ;; *) only=$(unit_of "$2") ;; esac
    $SSH "$BOX" "sh -eu -s -- $DIR $rev $only" <<'REMOTE'
dir=$1; rev=$2; only=$3
# under the builds' lock: no release of this revision rebuilds it while it is put in place
exec 9>"$HOME/$dir/build.lock"
flock -w 1800 9 || { echo "box: a build holds the lock" >&2; exit 1; }
b="$HOME/$dir/build/$rev"
[ -f "$b/release.ok" ] || { echo "box: no tested build of $rev: tools/box.sh release" >&2; exit 1; }
[ "$(sha256sum "$b/target/release/evm-shard" | cut -d' ' -f1)" = "$(cat "$b/release.ok")" ] || { echo "box: the binary is not the one tested" >&2; exit 1; }
sudo install -D -m 0755 "$b/target/release/evm-shard" "/opt/evm-shard/bin/evm-shard-$rev"
sudo ln -sfn "evm-shard-$rev" "/opt/evm-shard/bin/evm-shard.new.$$"
sudo mv -T "/opt/evm-shard/bin/evm-shard.new.$$" /opt/evm-shard/bin/evm-shard
/opt/evm-shard/bin/evm-shard --version
rc=0
units="evm-shard-eth evm-shard-lp-eth"
for kind in part peers; do
    for f in /etc/evm-shard/$kind-*.args; do
        [ -f "$f" ] || continue
        n=${f##*/$kind-}
        units="$units evm-shard-$kind@${n%.args}"
    done
done
for u in $units; do
    [ "$only" = all ] || [ "$only" = "$u" ] || continue
    systemctl cat "$u.service" >/dev/null 2>&1 && systemctl is-enabled -q "$u.service" || continue
    # (one that somebody stopped, or that nobody started yet, is not started by a new binary; one that fails and is tried
    # again by systemd takes it by itself)
    if ! systemctl is-active -q "$u.service"; then
        echo "$u does not run ($(systemctl is-active "$u.service" || true)): left so"
    elif sudo systemctl restart "$u.service"; then echo "$u restarted"; else echo "box: $u did not restart" >&2; rc=1; fi
done
exit $rc
REMOTE
}

# the service: its user, folders, unit and watch list -- what is there already is left as it is, but for the unit and
# the watch list, which are the repository's
unit() {
    $SSH "$BOX" "mkdir -p $DIR/deploy"
    rsync -a -e "$SSH" deploy/ data/pools-ethereum.txt data/tokens-ethereum.txt "${BOX}:$DIR/deploy/"

    $SSH "$BOX" "sh -eu -s -- $DIR" <<'REMOTE'
dir=$1
d="$HOME/$dir/deploy"
[ -x /opt/evm-shard/bin/evm-shard ] || { echo "box: no binary in place: tools/box.sh install REV" >&2; exit 1; }
getent passwd evm-shard >/dev/null || sudo useradd --system --no-create-home --home-dir /var/lib/evm-shard --shell /usr/sbin/nologin evm-shard
sudo install -m 0644 "$d/evm-shard.tmpfiles" /etc/tmpfiles.d/evm-shard.conf
sudo systemd-tmpfiles --create /etc/tmpfiles.d/evm-shard.conf
sudo install -D -m 0644 "$d/pools-ethereum.txt" /etc/evm-shard/pools-eth.txt
sudo install -D -m 0644 "$d/tokens-ethereum.txt" /etc/evm-shard/tokens-eth.txt
sudo install -D -m 0644 "$d/eth.args" /etc/evm-shard/eth.args
sudo install -D -m 0644 "$d/lp-eth.args" /etc/evm-shard/lp-eth.args
sudo install -d -m 0750 -o evm-shard -g evm-shard /var/lib/evm-shard
# no daemon-reload on this box (it gives Docker's containers back the swap they should not have): a unit new to
# systemd is read when it is first named; one it has read already keeps its old text until the box's next reload
for u in evm-shard-eth evm-shard-lp-eth; do
    if [ -f "/etc/systemd/system/$u.service" ] && ! cmp -s "$d/$u.service" "/etc/systemd/system/$u.service"; then
        echo "box: $u's text changed: it takes effect at the box's next daemon-reload (not done here)" >&2
    fi
    sudo install -m 0644 "$d/$u.service" "/etc/systemd/system/$u.service"
    sudo systemctl enable --no-reload "$u.service"
done
sudo test -e /var/lib/evm-shard/eth.snap || echo "box: the service has no snapshot: it would take everything from the network (tools/box.sh seed)"
for u in evm-shard-eth evm-shard-lp-eth; do
    if systemctl is-active -q "$u.service"; then
        echo "box: $u runs: its flags (and the node's watch list) are read at start (tools/box.sh svc restart [lp])"
    else
        echo "box: $u enabled; tools/box.sh svc start [lp]"
    fi
done
REMOTE
}

# other chains' nodes, an instance of one unit each: `part` (a rollup's slots) or `peers` (contracts held whole by a chain's peers).
# What is the repository's is put in place (the unit, its user and folders, the flags, the lists); addresses with a key in them are
# put by hand into /etc/evm-shard/private/part-NAME.args, and left alone here
chain_unit() {
    kind=$1; shift
    [ $# -gt 0 ] || die "$kind-unit NAME ..: whose flags are deploy/$kind-NAME.args"
    for n in "$@"; do
        name "$n"
        for f in "deploy/$kind-$n.args" "data/pools-$n.txt" "data/tokens-$n.txt"; do [ -f "$f" ] || die "there is no $f"; done
    done
    $SSH "$BOX" "mkdir -p $DIR/deploy"
    rsync -a -e "$SSH" deploy/ data/pools-*.txt data/tokens-*.txt "${BOX}:$DIR/deploy/"
    $SSH "$BOX" "sh -eu -s -- $DIR $kind$(quoted "$@")" <<'REMOTE'
d="$HOME/$1/deploy"; kind=$2; shift 2
[ -x /opt/evm-shard/bin/evm-shard ] || { echo "box: no binary in place: tools/box.sh install REV" >&2; exit 1; }
who=evm-shard-$kind
getent passwd "$who" >/dev/null || sudo useradd --system --no-create-home --home-dir "/var/lib/$who" --shell /usr/sbin/nologin "$who"
sudo install -m 0644 "$d/$who.tmpfiles" "/etc/tmpfiles.d/$who.conf"
sudo systemd-tmpfiles --create "/etc/tmpfiles.d/$who.conf"
u="/etc/systemd/system/$who@.service"
if [ -f "$u" ] && ! cmp -s "$d/$who@.service" "$u"; then
    echo "box: the text of $who@.service changed: an instance already started keeps its old text until the box's next daemon-reload" >&2
fi
cmp -s "$d/$who@.service" "$u" || sudo install -m 0644 "$d/$who@.service" "$u"
[ "$kind" = part ] && sudo install -d -m 0750 -o root -g "$who" /etc/evm-shard/private
for n in "$@"; do
    sudo install -m 0644 "$d/pools-$n.txt" "$d/tokens-$n.txt" "$d/$kind-$n.args" /etc/evm-shard/
    sudo systemctl enable --no-reload "$who@$n.service"
    if systemctl is-active -q "$who@$n.service"; then
        echo "box: $who@$n runs: its flags and lists are read at start (tools/box.sh svc restart $n)"
    else
        echo "box: $who@$n enabled; tools/box.sh svc start $n"
    fi
done
REMOTE
}

keep_unit() {
    $SSH "$BOX" "mkdir -p $DIR/deploy"
    rsync -a -e "$SSH" deploy/evm-shard-keep@.service deploy/keep-wbtc-usdc.args.example "${BOX}:$DIR/deploy/"
    $SSH "$BOX" "sh -eu -s -- $DIR" <<'REMOTE'
d="$HOME/$1/deploy"
getent passwd evm-shard-keep >/dev/null || sudo useradd --system --no-create-home --home-dir /var/lib/evm-shard-keep --shell /usr/sbin/nologin evm-shard-keep
if [ -f /etc/systemd/system/evm-shard-keep@.service ] && ! cmp -s "$d/evm-shard-keep@.service" /etc/systemd/system/evm-shard-keep@.service; then
    echo "box: the keeper's unit text changed: an instance already started keeps its old text until the box's next daemon-reload" >&2
fi
sudo install -m 0644 "$d/evm-shard-keep@.service" /etc/systemd/system/evm-shard-keep@.service
echo "box: /etc/systemd/system/evm-shard-keep@.service in place; nothing enabled or started (docs/keep.md: going live)"
REMOTE
}

# the research node's state and the nodes that let it in, given to the service (stopped) to start from
seed() {
    $SSH "$BOX" "sh -eu -s -- $DIR" <<'REMOTE'
dir=$1
o="$HOME/$dir/out"
[ -f "$o/eth.snap" ] || { echo "box: no research snapshot ($o/eth.snap)" >&2; exit 1; }
if systemctl is-active -q evm-shard-eth.service; then echo "box: the service runs: tools/box.sh svc stop" >&2; exit 1; fi
sudo install -m 0640 -o evm-shard -g evm-shard "$o/eth.snap" /var/lib/evm-shard/eth.snap
if [ -f "$o/peers-mainnet.txt" ]; then sudo install -m 0640 -o evm-shard -g evm-shard "$o/peers-mainnet.txt" /var/lib/evm-shard/peers-eth.txt; fi
sudo ls -la /var/lib/evm-shard
REMOTE
}

# the built binary there: `how` is what docker run is told of its life (--rm -i, or -d with a name)
binary_there() {
    how=$1; shift
    $SSH "$BOX" "HOSTNET=${HOSTNET:-} sh -eu -s -- $DIR $IMAGE '$how'$(quoted "$@")" <<'REMOTE'
dir=$1; image=$2; how=$3; shift 3
cd "$HOME/$dir"
[ -x src/evm-shard/target/release/evm-shard ] || { echo "box: no binary there: tools/box.sh build" >&2; exit 1; }
# (cochain's rings, where the box has them: read only -- a reader never touches a ring but to load from it)
rings=; [ -d /dev/shm/cochain ] && rings="-v /dev/shm/cochain:/rings:ro"
[ -d /dev/shm/evm-shard ] && rings="$rings -v /dev/shm/evm-shard:/shard:ro"
# HOSTNET=1: the host's network (to reach the service's door on 127.0.0.1)
[ "${HOSTNET:-}" = 1 ] && rings="$rings --network host"
# shellcheck disable=SC2086
~/bin/rrun $how $rings --oom-score-adj 1000 -m 2g --cpus 1.5 --user "$(id -u):$(id -g)" -e HOME=/tmp \
    -v "$PWD/src/evm-shard/target/release:/bin-shard:ro" -v "$PWD/out:/out" -w /out "$image" "$@"
REMOTE
}

cmd=${1:-}; [ $# -gt 0 ] && shift
case "$cmd" in
sync) sync ;;
build) sync; cargo_there cargo build --release -j 2 ;;
test) sync; cargo_there cargo test --profile tests -j 2 "$@" ;;
run) binary_there "--rm" /bin-shard/evm-shard "$@" ;;
start)
    n=${1:-}; name "$n"; shift
    binary_there "-d --rm --name evm-shard-$n" sh -c 'exec "$@" >"/out/$0.log" 2>&1' "$n" /bin-shard/evm-shard "$@" ;;
log) n=${1:-}; name "$n"; lines=${2:-40}; name "$lines"; $SSH "$BOX" "tail -n $lines $DIR/out/$n.log" ;;
stop) n=${1:-}; name "$n"; $SSH "$BOX" "docker stop evm-shard-$n" ;;
ps) $SSH "$BOX" "docker ps --filter name=evm-shard- --format '{{.Names}}\t{{.Status}}'; systemctl list-units --all --plain --no-legend --no-pager 'evm-shard-*'" ;;
release) release ;;
install) install_rev "${1:-}" "${2:-}" ;;
unit) unit ;;
part-unit) chain_unit part "$@" ;;
peers-unit) chain_unit peers "$@" ;;
keep-unit) keep_unit ;;
seed) seed ;;
svc)
    u=$(unit_of "${2:-}")
    case "${1:-}" in start | stop | restart) $SSH "$BOX" "rc=0; sudo systemctl $1 $u.service || rc=\$?; systemctl is-active $u.service || true; exit \$rc" ;; *) die "svc start|stop|restart [eth|lp|NAME]" ;; esac ;;
status)
    $SSH "$BOX" "sh -s" <<'REMOTE'
say() { systemctl status "$1.service" --no-pager -n 0 2>/dev/null | head -5; cat "/dev/shm/$2.status" 2>/dev/null; echo; }
say evm-shard-eth evm-shard/eth
say evm-shard-lp-eth evm-shard/eth-lp
for kind in part peers; do
    for f in /etc/evm-shard/$kind-*.args; do
        [ -f "$f" ] || continue
        n=${f##*/$kind-}; n=${n%.args}
        say "evm-shard-$kind@$n" "evm-shard-$kind/$n"
    done
done
REMOTE
    ;;
*) sed -n '2,11p' "$0"; exit 2 ;;
esac
