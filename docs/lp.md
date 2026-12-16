# Where providing liquidity paid

`evm-shard lp` reads the node's ring and says, for every watched Uniswap pool, what liquidity there earned and
what it lost to arbitrage over the last 24 hours and the last hour, for positions of several widths. It ranks the
pools on a board. cochain reads the board to answer "where should I provide liquidity now, and why" over MCP.

```sh
evm-shard lp --ring /dev/shm/evm-shard/eth.ring --rpc 127.0.0.1:8547 --out /var/lib/evm-shard/lp \
    --board /dev/shm/evm-shard/eth-lp.json --status /dev/shm/evm-shard/eth-lp.status --size-usd 1000
```

On the box it runs as the system service `evm-shard-lp-eth` (`deploy/`). Its flags are in `/etc/evm-shard/lp-eth.args`.
`tools/box.sh svc restart lp` restarts it.

## What it reads

The node's POOL records hold each pool's words after every block that changed them:

* price and tick;
* liquidity in range;
* the two fee counters;
* the fees.

These words come from storage proved against each block's state root. The node's RPC endpoint tells the reader what
each pool is (its tokens, their decimals, its tick spacing) and what its words were when the reader started.

## What it says

* **Fees, exactly.** A pool's fee counter for a token grows at every swap that pays that token in. It grows by the
  fee paid to liquidity divided by the liquidity in range. So the counter's growth between two blocks is exactly
  what one unit of liquidity in range earned between them.
  * Liquidity added just before a swap and removed just after takes a share of the fee. The counter already shows
    that, since it grows by less.
  * The protocol's share is not included.
  * Fees paid in token0 are valued in token1 at each block's price.
* **What arbitrage took.** Liquidity in range loses to arbitrage as the price moves. Per unit of liquidity the loss
  is a quarter of the root of the price, times the square of the move in the price's logarithm. This is
  loss-versus-rebalancing (Milionis, Moallemi, Roughgarden, Zhang). It is measured block by block, from the
  pool's own price.
* **Positions.** It models a position for each half-width: 1, 5, 10, 25, 50, 100 and 500 bp, and the whole range.
  * Each position starts centred on the price.
  * It earns fees and bears the arbitrage loss only in blocks where the price stays inside it.
  * The first block the price leaves it, the position is moved, centred on the new price. Each move counts. In that
    block it bears the loss of the move up to its edge and takes none of the block's fees (they cannot be told
    apart).
  * Its fees and loss are divided by what one unit of its liquidity is worth at its centre. That gives the share
    of the position's value it earned and lost.
  * Widths narrower than the pool's tick spacing allows are skipped. One tick is about one basis point, and the
    narrowest position is one spacing wide.
* **Dollars.**
  * USDC counts as one dollar. Every other token is priced through its deepest pool with a token that already has a
    price.
  * A move costs 450,000 gas, at the base fee of the block it was made in plus 0.1 gwei. It also costs a swap of half
    the position at the pool's own fee, because a position out of range is all one token.
  * A position's dollars a day at `--size-usd` = size × (fees × (1 − share) − loss) − moves × (gas + that swap). The
    share is the position's own liquidity over the liquidity in range with it, at the pool's price now: a position is
    paid its share of what the liquidity there earns, so a pool with little liquidity pays a sizable position little
    of its rate. A pool with no dollar price (tokens not proved) is not sized: no dollars.
  * The board ranks pools by their best position's dollars a day over the last 24 hours. On cochain's perps board,
    the last day was the best guide to the next.
* **Evidence.** For each pool the board gives:
  * the fee counters at the window's start and now;
  * the blocks they were read at;
  * where they lie (the holder contract and the two slots).

  Anyone with an archive node can check them with `eth_getStorageAt` at those blocks.

## The board (`--board`, every `--board-every` seconds, 60)

```text
at, block, hash, since (the first block it read), window_h (hours in the 24-hour window, fewer while it is young),
eth_usd, btc_usd, base_fee_gwei, gas_per_move, move_usd, size_usd,
priced_off_peg: tokens priced more than 2x away from their peg (wrong decimals or a thin pool),
pools: best first, each:
  key, name, v4, fee, spacing, token0 and token1 (symbol, address, decimals, usd), tokens_proved (by the pool's code
  or id; a pool only named by its tokens' symbols has its returns but no dollars), price (token1 a token0), tick,
  liquidity, liquidity_usd_1pct (the liquidity in range at the price, valued as if it stood across 1% either side:
  where it ends sooner there is less -- the door's shard_pool walks the ticks), lp_fee, protocol_fee,
  h24 and h1:
    hours (the time this pool was followed in the window), changes, fees_usd and volume_usd (fees: the growth times
    the liquidity in range before each block; volume: fees over the rate its liquidity keeps -- null where that rate
    is not known: no fee, or a fee its hooks set swap by swap), fee_full_bp_day and lvr_full_bp_day (the whole
    range), vol_day_pct,
    bands: each half_width_bp, fee_bp_day, lvr_bp_day, net_bp_day (per unit of liquidity: as for a position small
    beside the pool), moves_day, gas_usd_day, rebalance_usd_day, in_range (the share of the pool's changes the position
    was in range for), share (the size's liquidity over the liquidity in range with it), usd_day,
    best (the band with the most usd_day), counters_from (block, fee_growth0, fee_growth1), counters_continuous
    (false: the pool was begun again in the window -- the counters' difference then holds growth not credited)
  counters: holder, slots, block, fee_growth0, fee_growth1 (now)
```

Every figure is per day: a window's sums over the time the pool was followed in it (`hours`), scaled to 24 hours.
The 24-hour window is the hours from the start of the hour 24 hours ago (24 to 25 hours); the 1-hour window likewise
the last hour and the one going on.

## Its files (`--out`)

* `hours/YYYY-MM-DD.tsv`: one row per pool per hour, written when the hour ends (by the blocks' own time). The
  header names the columns. A row holds:
  * the hour's sums: counter growth, value in token1, arbitrage loss, variance of the log price, estimated fees;
  * the price range;
  * the liquidity;
  * the counters at the hour's start and end, with their blocks;
  * for each width: fees and loss over the position's value, blocks in range, and moves.
* `state.tsv`: the checkpoint, rewritten every minute, and at every hour's end before the day's files (so that a
  stop between them loses nothing). It holds the last block read, each pool's last words, positions' centres, when
  it came in, the hours still open and the last 26 hours ended. A restart continues from it: it reads the ring's
  blocks after that point. A day's file is written whole each time: the rows already in it are kept, the hours held
  here put over them.

A short gap in the ring loses nothing: a pool's counters after the gap show what it earned across it (where the
ring did not say every block, the pools' words are asked of the node's door). After ten minutes or more with nothing
read, earnings across the gap are not credited to any hour, the time is not covered, and every position is centred
again. A counter that goes backwards means the chain took a block back: the fall is taken with its sign, so the
fees stay the counters' own difference. The first block after a writer began lists every pool it holds: one it no
longer holds is let go, one new is begun from its words there.

## What it does not say

* The arbitrage loss is computed from the pool's own price block by block, not from an outside price. It counts no
  moves within a block, and none the pool has not followed yet.
* A block the chain took back is undone in the fees (the counters' fall), not in the positions' paths: its moves and
  loss stay counted. That is a block or two a day; the node's own undo (sprint E4) will take them back whole. Across
  a stretch of blocks the ring did not say, a position is judged by its ends.
* A position's share of the fees is taken at the liquidity in range now; the liquidity of the window's past may
  have been more or less.
* A move is assumed to be made at the first block out of range, so time in range is an upper bound. Its swap is
  costed at the pool's fee, with no price impact.
* Fees a v4 pool's hooks take for themselves do not reach the counters, so they are not in these figures. Hooks
  that change a swap's fee are covered, because the counters show what was paid.
* A pool whose tokens were not proved has no dollar figures. Its fees and loss in basis points still stand.

## The parity test

`evm-shard check-fees --rpc 127.0.0.1:8547 --ring /dev/shm/evm-shard/eth.ring --receipts
/dev/shm/cochain/ethereum-receipts.ring --minutes 360` takes every block in which a pool swapped and its liquidity
in range stayed the same. That means no tick with liquidity on it was crossed, and no liquidity was added or
removed, flash-loaned or donated. For each such block it checks that the counters' growth times that liquidity
equals the sum of the swaps' fees from cochain's verified receipts: each swap's amount in, times its fee, less the
protocol's share. The tolerance is only the rounding of a swap's steps: a few units of the token per swap.

## For cochain

The board is a JSON file in `/dev/shm/evm-shard/`, which cochain's user can read. For live ticks and depth, ask the
node's RPC endpoint (`shard_pool`, on `127.0.0.1:8547`). The proposed owner-only MCP tools:

* `rank_lp_pools`: the board in its order, or ordered by `net_bp_day` at a given width. It can be filtered by token
  or by a minimum `tvl_1pct_usd`.
* `get_lp_pool`: one pool's entry on the board, plus `shard_pool` for its ticks and its depth right now.
