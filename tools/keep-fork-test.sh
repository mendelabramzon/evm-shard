#!/bin/sh
# evm-shard keep, end to end on a fork of mainnet: no real money. anvil forks mainnet at its head under chain id 31337
# (nothing signed here is good on mainnet), a block every 2 s, on 127.0.0.1:8545; the accounts are anvil's well-known
# test keys. On the box, from ~/scratch/evm-shard, after tools/box.sh build:
#
#   sh src/evm-shard/tools/keep-fork-test.sh
#
# 1. the keeper's account swaps 1 ETH into USDC; the keeper opens a WBTC/USDC 0.3% position (half-width 60 bp) and is
#    killed, as a crash would, once it is open;
# 2. started again without its book it must refuse (exit 3: a position no book names); with its book it takes the
#    position up (no second mint);
# 3. a second account pushes the price out of the range: the keeper moves the position; a small swap back pays the new
#    one fees; at the end it closes -- each close's fees paid set against its counters'. The log: out/keep-test.log.
set -eu
cd "$HOME/scratch/evm-shard"
IMG=ghcr.io/foundry-rs/foundry:stable
RPC=http://127.0.0.1:8545
FORK=${FORK:-https://ethereum-rpc.publicnode.com}
K0=ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80
K1=59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d
A0=0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266
A1=0x70997970C51812dc3A010C7d01b50e0d17dc79C8
WETH=0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2
USDC=0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48
WBTC=0x2260fac5e5542a773aa44fbcfedf7c193bc2c599
POOL=0x99ac8ca7087fa4a2a1fb6357269965a2014abc35
ROUTER=0x68b3465833fb72a70ecdf485e0e4c7bd8665fc45
SIG='exactInputSingle((address,address,uint24,address,uint256,uint256,uint160))'
cast() { docker run --rm --network host "$IMG" "cast $*"; }
keeper() {
    ~/bin/rrun --rm --name evm-shard-keep-test --network host --user "$(id -u):$(id -g)" -e HOME=/tmp \
        -v "$PWD/src/evm-shard/target/release:/bin-shard:ro" -v "$PWD/out:/out" -w /out rust:1-slim \
        /bin-shard/evm-shard keep --rpc 127.0.0.1:8545 --chain-id 31337 --pool $POOL --key /out/keep-test.key \
        --half-width 60 --size 1000 --max-size 1000 --recenter-after 3 --stop-bp 2000 --eth-in1 "$ETH_IN1" \
        --log /out/keep-test.log "$@"
}
seen() { grep -c "\"event\":\"$1\"" out/keep-test.log || true; }
until_seen() { # an event, how many, within how many seconds
    i=0
    while [ "$(seen "$1")" -lt "$2" ]; do
        i=$((i + 1))
        if [ $i -gt "$3" ]; then echo "no $1 (x$2) after $3 s"; return 1; fi
        sleep 1
    done
}
trap 'docker rm -f evm-shard-anvil evm-shard-keep-test >/dev/null 2>&1 || true' EXIT

docker rm -f evm-shard-anvil evm-shard-keep-test >/dev/null 2>&1 || true
~/bin/rrun -d --rm --name evm-shard-anvil --network host -m 2g --cpus 1 "$IMG" \
    "anvil --fork-url $FORK --host 127.0.0.1 --port 8545 --block-time 2 --chain-id 31337 --silent"
for i in $(seq 1 60); do cast block-number --rpc-url $RPC >/dev/null 2>&1 && break; sleep 1; done
echo "fork at block $(cast block-number --rpc-url $RPC), chain $(cast chain-id --rpc-url $RPC)"

# the keeper's USDC: 1 ETH in (the router wraps it); what a wei is worth in raw USDC, from that
cast send $ROUTER "'$SIG'" "'($WETH,$USDC,500,$A0,1000000000000000000,0,0)'" --value 1ether --private-key $K0 --rpc-url $RPC >/dev/null
BAL0=$(cast call $USDC "'balanceOf(address)(uint256)'" $A0 --rpc-url $RPC | cut -d' ' -f1)
ETH_IN1=$(awk "BEGIN { printf \"%.6e\", $BAL0 / 1e18 }")
echo "the keeper holds $BAL0 raw USDC; a wei of gas is $ETH_IN1 raw USDC"
printf '%s\n' $K0 > out/keep-test.key && chmod 600 out/keep-test.key
rm -f out/keep-test.log out/keep-test.book out/keep-test.book.tmp out/keep-test-none.book
touch out/keep-test.log

# 1. open, then killed
keeper --book /out/keep-test.book --blocks 1000 --send > out/keep-test-1.out 2>&1 &
until_seen opened 1 120
docker kill evm-shard-keep-test >/dev/null 2>&1 || true
wait || true
echo "1. opened, then killed; its book: $(cat out/keep-test.book)"

# 2. without its book: refused; with it: taken up
set +e
keeper --book /out/keep-test-none.book --blocks 5 --send > out/keep-test-2a.out 2>&1
code=$?
set -e
echo "2. without its book: exit $code -- $(grep -h UNRESOLVED out/keep-test-2a.out | head -1)"
[ "$code" -eq 3 ] || { cat out/keep-test-2a.out; exit 1; }
n=$(seen status)
keeper --book /out/keep-test.book --blocks 45 --send > out/keep-test-2.out 2>&1 &
KEEP=$!
until_seen status $((n + 3)) 60
echo "   with its book: watching NFT $(grep -o '"position":"[0-9]*"' out/keep-test.book), opened $(seen opened) time(s) so far"

# 3. pushed out of its range: 1,500 ETH into USDC, then that USDC into WBTC through this pool (WBTC's price up)
cast send $ROUTER "'$SIG'" "'($WETH,$USDC,500,$A1,1500000000000000000000,0,0)'" --value 1500ether --private-key $K1 --rpc-url $RPC >/dev/null
BAL=$(cast call $USDC "'balanceOf(address)(uint256)'" $A1 --rpc-url $RPC | cut -d' ' -f1)
cast send $USDC "'approve(address,uint256)'" $ROUTER $BAL --private-key $K1 --rpc-url $RPC >/dev/null
cast send $ROUTER "'$SIG'" "'($USDC,$WBTC,3000,$A1,$BAL,0,0)'" --private-key $K1 --rpc-url $RPC >/dev/null
echo "3. pushed: $BAL raw USDC into WBTC"
until_seen opened 2 90
# a small swap back through the new range: 0.002 WBTC into USDC (fees for the new position)
cast send $WBTC "'approve(address,uint256)'" $ROUTER 200000 --private-key $K1 --rpc-url $RPC >/dev/null
cast send $ROUTER "'$SIG'" "'($WBTC,$USDC,3000,$A1,200000,0,0)'" --private-key $K1 --rpc-url $RPC >/dev/null
echo "   swapped back 0.002 WBTC"
wait $KEEP || true

echo "--- the keeper's log, statuses left out"
grep -v '"status"' out/keep-test.log
echo "--- its book at the end: $(cat out/keep-test.book)"
python3 - <<'EOF'
import json
ev = [json.loads(l) for l in open("out/keep-test.log")]
kinds = [e["event"] for e in ev]
closed = [e for e in ev if e["event"] == "closed"]
print(f"opened {kinds.count('opened')}, closed {len(closed)}, fees_differ {kinds.count('fees_differ')}, "
      f"mints sent {sum(1 for e in ev if e['event'] == 'sent' and e['what'] == 'mint')}")
for c in closed:
    same = (c["fees0_paid"], c["fees1_paid"]) == (c["fees0_counted"], c["fees1_counted"])
    print(f"  close of {c['id']} ({c['why']}): paid {c['fees0_paid']}/{c['fees1_paid']}, "
          f"counted {c['fees0_counted']}/{c['fees1_counted']}: {'EQUAL' if same else 'DIFFER'}")
book = json.load(open("out/keep-test.book"))
print("book at the end: position", book["position"], "pending", book["pending"])
EOF
