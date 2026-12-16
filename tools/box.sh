#!/bin/sh
# evm-shard is built, tested and run on the box: the laptop holds its code and nothing else.
#
#   tools/box.sh sync              # this working tree, and the commit of ../cochain it builds on -> the box
#   tools/box.sh build             # sync, then cargo build --release there
#   tools/box.sh test [ARGS]       # sync, then cargo test --release [ARGS]
#   tools/box.sh run ARGS          # the built binary there, until it ends; its output here
#   tools/box.sh start NAME ARGS   # the same left running as container evm-shard-NAME, its output in out/NAME.log
#   tools/box.sh log NAME [N]      # the last N lines of that output (40)
#   tools/box.sh stop NAME         # that container stopped
#   tools/box.sh ps                # what of evm-shard runs there
#
# Everything runs in containers of the research slice (~/bin/rrun there: capped CPU and memory, below the live
# services). The machine is named in tools/box.env (not in the repository):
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
# arguments as one line a remote shell reads back as the same arguments
quoted() { for a in "$@"; do printf " '%s'" "$(printf '%s' "$a" | sed "s/'/'\\\\''/g")"; done; }

sync() {
    $SSH "$BOX" "mkdir -p $DIR/src/evm-shard $DIR/cargo $DIR/out"
    rsync -a --delete --exclude .git --exclude target --exclude tools/box.env -e "$SSH" ./ "${BOX}:$DIR/src/evm-shard/"
    # cochain: a commit's tree, never its working tree (that may be another session's); sent only when it is another
    rev=$(git -C ../cochain rev-parse HEAD)
    has=$($SSH "$BOX" "cat $DIR/src/cochain/REV 2>/dev/null || true")
    if [ "$has" != "$rev" ]; then
        git -C ../cochain archive --format=tar "$rev" Cargo.toml Cargo.lock crates |
            $SSH "$BOX" "rm -rf $DIR/src/cochain.new && mkdir -p $DIR/src/cochain.new && tar -x -C $DIR/src/cochain.new -f - && echo $rev >$DIR/src/cochain.new/REV && rm -rf $DIR/src/cochain && mv $DIR/src/cochain.new $DIR/src/cochain"
        echo "box: cochain $rev"
    fi
}

# a command of the build image, in the source tree there
cargo_there() {
    $SSH "$BOX" "sh -eu -s -- $DIR $IMAGE$(quoted "$@")" <<'REMOTE'
dir=$1; image=$2; shift 2
cd "$HOME/$dir"
exec 9>build.lock
flock -w 1800 9 || { echo "box: another build holds the tree" >&2; exit 1; }
~/bin/rrun --rm --name "evm-shard-build-$$" -m 3g --cpus 2 --user "$(id -u):$(id -g)" \
    -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TERM_COLOR=never -e RUSTFLAGS='-C target-cpu=x86-64-v3' \
    -v "$PWD/src:/w" -v "$PWD/cargo:/cargo" -w /w/evm-shard "$image" nice -n 10 "$@"
REMOTE
}

# the built binary there: `how` is what docker run is told of its life (--rm -i, or -d with a name)
binary_there() {
    how=$1; shift
    $SSH "$BOX" "sh -eu -s -- $DIR $IMAGE '$how'$(quoted "$@")" <<'REMOTE'
dir=$1; image=$2; how=$3; shift 3
cd "$HOME/$dir"
[ -x src/evm-shard/target/release/evm-shard ] || { echo "box: no binary there: tools/box.sh build" >&2; exit 1; }
# shellcheck disable=SC2086
# (cochain's rings, where the box has them: read only -- a reader never touches a ring but to load from it)
rings=; [ -d /dev/shm/cochain ] && rings="-v /dev/shm/cochain:/rings:ro"
# shellcheck disable=SC2086
~/bin/rrun $how $rings -m 2g --cpus 1.5 --user "$(id -u):$(id -g)" -e HOME=/tmp \
    -v "$PWD/src/evm-shard/target/release:/bin-shard:ro" -v "$PWD/out:/out" -w /out "$image" "$@"
REMOTE
}

cmd=${1:-}; [ $# -gt 0 ] && shift
case "$cmd" in
sync) sync ;;
build) sync; cargo_there cargo build --release -j 2 ;;
test) sync; cargo_there cargo test --release -j 2 "$@" ;;
run) binary_there "--rm" /bin-shard/evm-shard "$@" ;;
start)
    n=${1:-}; name "$n"; shift
    binary_there "-d --rm --name evm-shard-$n" sh -c 'exec "$@" >"/out/$0.log" 2>&1' "$n" /bin-shard/evm-shard "$@" ;;
log) n=${1:-}; name "$n"; lines=${2:-40}; name "$lines"; $SSH "$BOX" "tail -n $lines $DIR/out/$n.log" ;;
stop) n=${1:-}; name "$n"; $SSH "$BOX" "docker stop evm-shard-$n" ;;
ps) $SSH "$BOX" "docker ps --filter name=evm-shard- --format '{{.Names}}\t{{.Status}}'" ;;
*) sed -n '2,11p' "$0"; exit 2 ;;
esac
