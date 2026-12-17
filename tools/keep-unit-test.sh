#!/bin/sh
# evm-shard keep under systemd, on a fork of mainnet: deploy/evm-shard-keep@.service's own settings -- its user, its
# state folder, the strict file system and system calls, restarts after exit 2 and none after exit 0 or 3 -- given to a
# transient unit (no unit file installed, no daemon-reload). The fork and its test keys as in keep-fork-test.sh (chain
# id 31337: nothing signed here is good on mainnet). On the box, from ~/scratch/evm-shard, after tools/box.sh build:
#
#   sh src/evm-shard/tools/keep-unit-test.sh
#
# 1. it opens a position, and is killed: systemd starts it again, and it takes the position up (no second mint);
# 2. the fork frozen (docker pause): each start fails (exit 2) and is started again; the fork back, it goes on;
# 3. a pending transaction no chain knows put in its book: it stops with exit 3, and is NOT started again;
# 4. taken out again, it runs its blocks to the end, closes, and exits 0: not started again.
set -eu
cd "$HOME/scratch/evm-shard"
IMG=ghcr.io/foundry-rs/foundry:stable
RPC=http://127.0.0.1:8545
FORK=${FORK:-https://ethereum-rpc.publicnode.com}
K0=ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80
A0=0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266
WETH=0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2
USDC=0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48
POOL=0x99ac8ca7087fa4a2a1fb6357269965a2014abc35
ROUTER=0x68b3465833fb72a70ecdf485e0e4c7bd8665fc45
SIG='exactInputSingle((address,address,uint24,address,uint256,uint256,uint160))'
UNIT=evm-shard-keep-forktest-$$
# a folder of its own, outside the live instances' (/var/lib/evm-shard-keep/NAME), made new by this run alone
DIR=/var/lib/evm-shard-keeptest-$$
cast() { docker run --rm --network host "$IMG" "cast $*"; }
state() { systemctl show -p ActiveState -p Result -p ExecMainStatus -p NRestarts $UNIT 2>/dev/null | tr '\n' ' '; }
seen() { sudo cat $DIR/keep.log 2>/dev/null | grep -c "\"event\":\"$1\"" || true; }
until_seen() { # an event, how many, within how many seconds
    i=0
    while [ "$(seen "$1")" -lt "$2" ]; do
        i=$((i + 1))
        if [ $i -gt "$3" ]; then echo "no $1 (x$2) after $3 s: $(state)"; return 1; fi
        sleep 1
    done
}
start() { # the unit, its blocks
    sudo systemd-run --quiet --unit=$UNIT --slice=research.slice \
        -p User=evm-shard-keep -p Group=evm-shard-keep -p StateDirectory=evm-shard-keeptest-$$ -p StateDirectoryMode=0700 \
        -p WorkingDirectory=$DIR -p UMask=0077 -p Restart=on-failure -p RestartSec=5 -p RestartPreventExitStatus=3 \
        -p MemoryMax=200M -p NoNewPrivileges=true -p ProtectSystem=strict -p ProtectHome=true -p PrivateTmp=true \
        -p PrivateDevices=true -p ProtectKernelTunables=true -p ProtectKernelModules=true -p ProtectControlGroups=true \
        -p RestrictSUIDSGID=true -p "RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX" -p LockPersonality=true \
        -p MemoryDenyWriteExecute=true -p SystemCallArchitectures=native -p SystemCallFilter=@system-service \
        -p CapabilityBoundingSet= \
        $DIR/evm-shard keep --rpc 127.0.0.1:8545 --chain-id 31337 --pool $POOL --key key --book book --log keep.log \
        --half-width 60 --size 1000 --max-size 1000 --recenter-after 3 --stop-bp 2000 --eth-in1 "$ETH_IN1" --blocks "$1" --send
}
cleanup() {
    sudo systemctl stop $UNIT >/dev/null 2>&1 || true
    sudo systemctl reset-failed $UNIT >/dev/null 2>&1 || true
    docker unpause evm-shard-anvil >/dev/null 2>&1 || true
    docker rm -f evm-shard-anvil >/dev/null 2>&1 || true
}
trap cleanup EXIT
docker ps -a --format '{{.Names}}' | grep -qx evm-shard-anvil && { echo "an evm-shard-anvil runs already: not this test's"; exit 1; }

# the keeper's user (the live unit's), its test folder, the build, the test key
getent passwd evm-shard-keep >/dev/null || sudo useradd --system --no-create-home --home-dir /var/lib/evm-shard-keep --shell /usr/sbin/nologin evm-shard-keep
sudo test -e $DIR && { echo "$DIR is there already: not this run's"; exit 1; }
sudo install -d -o evm-shard-keep -g evm-shard-keep -m 0700 $DIR
sudo install -o evm-shard-keep -g evm-shard-keep -m 0700 src/evm-shard/target/release/evm-shard $DIR/evm-shard
printf '%s\n' $K0 | sudo install -o evm-shard-keep -g evm-shard-keep -m 0600 /dev/stdin $DIR/key

# the fork (started again, up to three times, if it does not answer: its upstream can be slow to give the fork's state)
for try in 1 2 3; do
    docker rm -f evm-shard-anvil >/dev/null 2>&1 || true
    ~/bin/rrun -d --name evm-shard-anvil --network host -m 2g --cpus 1 "$IMG" \
        "anvil --fork-url $FORK --host 127.0.0.1 --port 8545 --block-time 2 --chain-id 31337 --silent" >/dev/null
    for i in $(seq 1 45); do cast block-number --rpc-url $RPC >/dev/null 2>&1 && break 2; sleep 1; done
    echo "the fork did not answer (try $try): $(docker logs evm-shard-anvil 2>&1 | tail -2)"
done
# the fork's chain, and nothing signed here for another
[ "$(cast chain-id --rpc-url $RPC)" = 31337 ] || { echo "127.0.0.1:8545 is not the fork (chain $(cast chain-id --rpc-url $RPC))"; exit 1; }
cast send $ROUTER "'$SIG'" "'($WETH,$USDC,500,$A0,1000000000000000000,0,0)'" --value 1ether --chain 31337 --private-key $K0 --rpc-url $RPC >/dev/null
BAL0=$(cast call $USDC "'balanceOf(address)(uint256)'" $A0 --rpc-url $RPC | cut -d' ' -f1)
ETH_IN1=$(awk "BEGIN { printf \"%.6e\", $BAL0 / 1e18 }")
echo "fork at block $(cast block-number --rpc-url $RPC); the keeper holds $BAL0 raw USDC"

# 1. opened, then killed: started again, the position taken up
start 1000
until_seen opened 1 120
sudo systemctl kill -s KILL $UNIT
sleep 3
until_seen begun 2 30
sleep 8
echo "1. killed: $(state); begun $(seen begun) times, opened $(seen opened)"
[ "$(seen opened)" -eq 1 ] || { echo "a second mint"; exit 1; }

# 2. the fork frozen: starts fail (exit 2) and are started again; the fork back, it goes on
r0=$(systemctl show -p NRestarts --value $UNIT)
docker pause evm-shard-anvil >/dev/null
sudo systemctl kill -s KILL $UNIT
sleep 75
echo "2. frozen: $(state)"
r1=$(systemctl show -p NRestarts --value $UNIT)
[ "$r1" -ge $((r0 + 3)) ] || { echo "not started again after its failed starts ($r0 -> $r1)"; exit 1; }
journalctl -u $UNIT --no-pager -o cat 2>/dev/null | grep -q 'status=2' || sudo journalctl -u $UNIT --no-pager | grep -q 'status=2/INVALIDARGUMENT' || echo "   (exit 2 not found in the journal by its words; restarts counted: $r0 -> $r1)"
docker unpause evm-shard-anvil >/dev/null
b=$(seen begun)
s=$(seen status)
until_seen status $((s + 3)) 120
echo "   back: $(state); begun $(seen begun) times (was $b), opened $(seen opened)"
[ "$(seen opened)" -eq 1 ] || { echo "a second mint"; exit 1; }

# 3. a transaction no chain knows put in its book: exit 3, not started again
sudo systemctl stop $UNIT
sudo cp $DIR/book $DIR/book.kept
sudo python3 - "$DIR/book" <<'PY'
import json, sys
p = sys.argv[1]
b = json.load(open(p))
b["pending"] = [{"nonce": b["next_nonce"], "hash": "0x" + "ab" * 32, "what": "approve", "extra": ""}]
open(p, "w").write(json.dumps(b, separators=(",", ":")) + "\n")
PY
start 1000
sleep 20
echo "3. a transaction no chain knows: $(state)"
systemctl show -p ExecMainStatus --value $UNIT | grep -qx 3 || { echo "not exit 3"; exit 1; }
sleep 10
[ "$(systemctl show -p NRestarts --value $UNIT)" = 0 ] || { echo "started again after exit 3"; exit 1; }
sudo systemctl reset-failed $UNIT

# 4. taken out: it runs to its end, closes, exits 0 -- not started again
sudo cp $DIR/book.kept $DIR/book
sudo chown evm-shard-keep:evm-shard-keep $DIR/book
c=$(seen closed)
start 15
until_seen closed $((c + 1)) 150
sleep 8
echo "4. to its end: $(state); closed $(seen closed)"
systemctl is-active -q $UNIT && { echo "still running"; exit 1; }
systemctl is-failed -q $UNIT && { echo "it failed"; exit 1; }
sudo cat $DIR/keep.log | tail -1 | grep -q '"ok":true' || { echo "its last run did not end well"; exit 1; }

echo "--- the log, statuses left out"
sudo cat $DIR/keep.log | grep -v '"status"' | cut -c1-230
echo "--- its book: $(sudo cat $DIR/book)"
sudo rm -rf $DIR
