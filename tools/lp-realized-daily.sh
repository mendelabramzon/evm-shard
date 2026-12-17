#!/bin/sh
# Once a day on the box (quant's cron, 01:15 UTC): what real positions made in the LP board's pools over the last 7
# days, day by day, by width (tools/lp-realized.py), put where the LP reader reads it (--realized): it passes each
# pool's record through onto the board as "realized". The pools: NAMES (the 20 the first replay took, 2026-12-17).
#
#   15 1 * * * sh $HOME/scratch/evm-shard/src/evm-shard/tools/lp-realized-daily.sh >> $HOME/scratch/evm-shard/out/lp-check/realized-daily.log 2>&1
set -eu
cd "$HOME/scratch/evm-shard"
NAMES=${NAMES:-v3-USDC-WETH-3000,v3-WETH-USDT-500,v4-ETH-WBTC-500-10,v3-USDC-WETH-500,v3-WBTC-USDC-3000,v3-WETH-USDT-3000,v3-WBTC-USDT-3000,v4-USDC-USDT-7-1,v3-WBTC-WETH-500,v4-USDC-cbBTC-3000-60,v3-WBTC-WETH-3000,v3-WBTC-USDT-500,v4-LBTC-cbBTC-200-2,v4-ETH-WBTC-3000-60,v4-USDT-USDS-5-1,v4-ETH-USDC-3000-60,v4-WBTC-USDT-3000-60,v3-WBTC-cbBTC-100,v3-AUSD-USDC-100,v4-ETH-USDT-3000-60}
OUT=/var/lib/evm-shard-realized/realized-7d.json
echo "$(date -u +%FT%TZ) begun"
cp /dev/shm/evm-shard/eth-lp.json out/lp-check/board-daily.json
docker rm -f evm-shard-realized-daily >/dev/null 2>&1 || true
~/bin/rrun --rm --name evm-shard-realized-daily --user "$(id -u):$(id -g)" -v "$PWD/out:/out" \
    -v "$PWD/src/evm-shard/tools:/tools:ro" python:3.12-slim \
    sh -c "exec python3 -u /tools/lp-realized.py /out/lp-check/board-daily.json /out/lp-check/realized-daily.json --names $NAMES --days 7 --lookback 30 --cap 60"
install -m 0644 out/lp-check/realized-daily.json "$OUT.tmp"
mv "$OUT.tmp" "$OUT"
echo "$(date -u +%FT%TZ) written: $OUT"
