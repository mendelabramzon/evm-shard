# `evm-shard keep`: one Uniswap v3 position, kept

The keeper holds one liquidity position in one v3 pool. It opens the position around the price, watches it every block,
moves it when the price has left its range, and closes it at a stop. It builds and signs every transaction itself.
Each action is written to a JSON-lines log that can be checked against the chain.

```
evm-shard keep --pool 0xPOOL --chain-id 1 --key FILE --book FILE --rpc HOST:PORT [--state HOST:PORT]
    [--half-width 150] [--size 1000] [--max-size 1000] [--tol-bp 30] [--recenter-after 5] [--stop-bp 300]
    [--eth-in1 X] [--blocks N] [--log FILE] [--tip-gwei 0.05] [--max-fee-gwei 30] [--max-gas 900000]
    [--max-tx-eth 0.01] [--stale 60] [--adopt] [--send]
```

Without `--send` nothing is sent. Each step is simulated (`eth_call`) and logged as `would_send` with what the simulation
returned. A step that depends on an earlier one (a swap before its approval) shows as `reverts` there.

## The pool and the chain

- **Tokens, fee and tick spacing** are read from the pool.
- **The pool** must be the factory's `getPool` for those tokens and fee.
- **The position manager and the router** (`0xc364…fe88` and `0x68b3…fc45`) must name the same factory.
- **`--chain-id`** must match the RPC's chain id. The transactions are signed for that chain.

## What it reads

- **The pool**, each block: a snapshot (price, tick, and the range's fee growth inside), every word read at one block.
  - That block is the head of the state endpoint, `--state`. On the box this is the node's door: storage proved
    against the state root.
  - `--rpc` must hold that block under the same hash.
  - The snapshot must be no older than `--stale` seconds, and no older than the keeper's own last transaction.
- **Everything else** comes from `--rpc`: the head, balances, nonces, receipts, and the position as the manager holds it
  (`positions(id)`).

## What it does

**Open.** The range is whole tick spacings around the tick, at least `--half-width` bp each side.
1. The token held in excess is swapped for the other through SwapRouter02. The swap is wrapped in
   `multicall(deadline, …)`, and its minimum output is `--tol-bp` under the pool's price, less the fee.
2. The pool is read again.
3. The position is minted with at most `--size` of token1, valued at the price. `--size` is capped at `--max-size`.
   - The minimums are what the desired amounts would take at a price `--tol-bp` higher (token0) or lower (token1).
   - The keeper refuses to open unless it holds ETH for three transactions at `--max-tx-eth`, kept for the way out.

**Move.** If the price is out of range for `--recenter-after` blocks in a row, the keeper closes the position, checks the
stop again, and opens a new one. A skipped block restarts the count.

**Close.** One manager `multicall` runs `decreaseLiquidity` (all of it) and then `collect` (everything owed).
- The minimums are what that liquidity would give at a price `--tol-bp` either way.
- The NFT is kept, empty.

**Stop.** The keeper compares the whole wallet with simply holding its starting tokens, both at the pool's price.
- The wallet counts its tokens, the position, and the fees owed, less gas.
- Gas is converted at `--eth-in1`: raw units of token1 per wei. For USDC with ETH at $3,000 this is `3e-9`. It is
  required with `--send`.
- If the wallet trails holding by more than `--stop-bp` of the size, the keeper closes and stops.
- Each block checks the stop first, then the end of `--blocks`, then a move.

**Retries.** A step that is refused, because its simulation reverts or the transaction reverts, is tried again from a
fresh reading. There are three tries in all, a few seconds apart.

## Its fees, counted against what it was paid

At each close the keeper computes what it is owed:
- the fees earned since the manager's checkpoint (`feeGrowthInside…LastX128`), as the pool computes them:
  `(growth inside − checkpoint) × liquidity >> 128`, floored;
- plus `tokensOwed`.

It compares this with what the tokens' own `Transfer` events to the key paid beyond the principal (the manager's
`DecreaseLiquidity`). A difference is logged as `fees_differ`. A swap that lands between the keeper's reading and its
close also counts as a difference.

## The book (`--book FILE`)

The book is written before each transaction leaves. It is written aside and then moved into place. It holds:
- the starting tokens and the price at the start;
- gas spent;
- the position's NFT;
- every transaction sent that has not yet been seen in a block.

A mint's NFT is written to the book together with its receipt.

On start, the keeper first resolves the book's pending transactions:
- one with a receipt is resolved;
- one whose nonce another transaction used is dropped;
- one still outstanding stops the keeper with exit 3. If it never left, remove it from the book.

The keeper also refuses, with exit 3, if the key holds a position in this pool that the book does not name. `--adopt`
takes up the newest such position. With no book, its tokens count as part of the starting tokens.

## Bounds and the key

- **Gas:** the base fee may not exceed `--max-fee-gwei`. The cap is `min(2 × base + tip, --max-fee-gwei)`. The gas
  estimate may not exceed `--max-gas`. Gas limit × fee cap may not exceed `--max-tx-eth`.
- **Head age:** before each signature, the head may be no older than `--stale` seconds.
- **Unconfirmed transactions:** one not in a block within 3 minutes stops the keeper with exit 3. It stays in the book.
  A timeout is never read as a cancel.
- **Exit codes:** 0 done; 2 an error or a step refused three times; 3 something left out there, which the message
  names. When a position stays open, the message gives its NFT. The next start takes it up.
- **The key:** a hex file, opened once without following a link. The opened file must be a regular file owned by this
  user, readable by no one else (`chmod 600`). The key is never written out.

## Tried on a fork

`tools/keep-fork-test.sh` runs the keeper end to end on anvil: a fork of mainnet under chain id 31337, with anvil's
well-known test keys. Nothing signed there is valid on mainnet.

The keeper opens a WBTC/USDC 0.3% position. It is then killed, as a crash would.
- Without its book it refuses (exit 3).
- With its book it takes the position up.

A second account pushes the price out of the range, and the keeper moves the position. A small swap back pays the new
position fees. At the end the keeper closes.

Each close's fees paid matched its counted fees exactly (2026-12-17):
- the move: 1,567,901 raw USDC;
- the end: 2 raw WBTC.

## Not yet: needed before it sends on mainnet

- **HTTPS.** The JSON-RPC client speaks plain HTTP with a `Content-Length`. A public or private-relay endpoint needs TLS
  (for example a local forwarding proxy) and chunked replies.
- **Supervision.** A unit that restarts the keeper after exit 2 but not after exit 3 (`RestartPreventExitStatus=3`).
- **Replacing a stuck transaction** (same nonce, higher fee). This is an operator action for now.
