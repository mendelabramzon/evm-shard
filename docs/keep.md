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

Without `--send` nothing is sent and the book is not written. Each step is simulated (`eth_call`) and logged as
`would_send` with what the simulation returned. A step that depends on an earlier one (a swap before its approval) shows
as `reverts` there.

Flags it does not know are refused, and so are `--name=value` and a flag given twice with different values. A switch
(`--send`, `--adopt`) takes no value, so `--send false` is refused rather than read as sending.

## The pool and the chain

- **Tokens, fee and tick spacing** are read from the pool.
- **The pool** must be the factory's `getPool` for those tokens and fee.
- **The position manager and the router** (`0xc364…fe88` and `0x68b3…fc45`) must name the same factory.
- **`--chain-id`** must match the RPC's chain id. The transactions are signed for that chain.

## What it reads

- **The pool**, each block: a snapshot (price, tick, and the range's fee growth inside), every word read at one block.
  - That block is the head of the state endpoint, `--state`. On the box this is the node's door: storage proved
    against the state root.
  - `--rpc` must hold that block under the same hash, both before and after the reads.
  - The snapshot must be no older than `--stale` seconds once the reads are done, and no older than the keeper's own
    last transaction.
  - The position (`positions(id)`) and the balances are read at that same block.
- **Everything else** comes from `--rpc`: the head, balances, nonces, receipts, and the position as the manager holds it
  (`positions(id)`).

## What it does

**Open.** The stop is checked first. The range is whole tick spacings around the tick, at least `--half-width` bp each
side. The lower side is the farther one in ticks: 150 bp is 152 ticks.
1. The token held in excess is swapped for the other through SwapRouter02. The swap is wrapped in
   `multicall(deadline, …)`, and its minimum output is `--tol-bp` under the pool's price, less the fee.
2. The pool is read again.
3. The position is minted with at most `--size` of token1, valued at the price. `--size` is capped at `--max-size`.
   - The minimums are what the desired amounts would take at a price `--tol-bp` higher (token0) or lower (token1).
     They are then taken down by 1e-9, by four units of the pool's Q64.96 roots at that liquidity, and by one unit, because a float of a tick's root is not the pool's integer one. Both minimums must be at least one unit, so a mint of one token only reverts.
   - A swap whose floor would round to zero is refused, and so is a mint that would lack either token.

**Move.** If the price is out of range for `--recenter-after` blocks in a row, the keeper closes the position, checks the
stop again, and opens a new one. A skipped block restarts the count.

**Close.** One manager `multicall` runs `decreaseLiquidity` (all of it) and then `collect` (everything owed).
- The minimums are what that liquidity would give at a price `--tol-bp` either way.
- The NFT is kept. It is read again afterwards, and the keeper lets it go only once it is empty; liquidity added to it
  in the meantime is closed again.

**Stop.** The keeper compares the whole wallet with simply holding its starting tokens, both at the pool's price.
- The wallet counts its tokens, the position, and the fees owed, less gas.
- Gas is converted at `--eth-in1`: raw units of token1 per wei. For USDC with ETH at $3,000 this is `3e-9`. It is
  required with `--send`.
- If the wallet trails holding by more than `--stop-bp` of the size, the keeper closes and stops. It marks the book
  `stopped` before the close leaves. A stopped book is never used to open again: a start with it closes whatever it
  holds and opens nothing. Trading again needs a new book.
- Each block checks the stop first, then the end of `--blocks`, then a move.

**Retries.** A step that fails (a reading) or is refused (its simulation reverts, or the transaction reverts) is tried
again from a fresh reading. There are three tries in all, a few seconds apart. A failed reading of the watch loop is
retried every 2 s; after 60 in a row the keeper stops with exit 3.

## Its fees, counted against what it was paid

At each close the keeper computes what it is owed:
- the fees earned since the manager's checkpoint (`feeGrowthInside…LastX128`), as the pool computes them:
  `(growth inside − checkpoint) × liquidity >> 128`, floored;
- plus `tokensOwed`.

It compares this with what the tokens' own `Transfer` events to the key paid beyond the principal (the manager's
`DecreaseLiquidity`). A difference is logged as `fees_differ`. A swap that lands between the keeper's reading and its
close also counts as a difference.

## The book (`--book FILE`)

One keeper per book: a lock on `FILE.lock` is held for the whole run. The book is written before each transaction
leaves. It goes to a new file of its own (never through a link, never over another file), is synced, moved into place,
and the move is synced too. It holds:
- the starting tokens and the price at the start (a book is only begun when the wallet holds something);
- gas spent;
- the block of the last settled transaction, so nothing older is read after a restart;
- the position's NFT;
- whether it is stopped;
- every transaction sent and not yet settled, with what a close was counted to bring.

A transaction is settled when it is two blocks deep and its block is still the chain's at its height. Only then are its
gas, its block and a mint's NFT written to the book, all in one write. A mint in a block whose receipt names no NFT
stays pending, and the keeper stops with exit 3. A receipt missing any field the keeper reads counts as no receipt yet.

On start, the keeper first settles the book's pending transactions:
- one that settles is written as above (a close's accounting is logged then);
- one whose nonce another transaction used, and that has had no receipt for a minute, is dropped;
- one still out there stops the keeper with exit 3. If it never left, remove it from the book.

The keeper also stops with exit 3:
- if the key has transactions waiting in the pool that no book names. Before every signature the key's nonce must also be the one the book expects; any other means a transaction no book names, and the keeper stops with exit 3;
- if the key holds a live position in this pool that the book does not name. `--adopt` takes up the newest such position
  when the book names none. With no book, its tokens and what it would collect count as part of the starting tokens;
- if the key holds more than 200 of the manager's NFTs, since they would not all be looked at.

## Bounds and the key

- **Gas:** the base fee may not exceed `--max-fee-gwei`. The cap is `min(2 × base + tip, --max-fee-gwei)`. The gas
  estimate may not exceed `--max-gas`. Gas limit × fee cap may not exceed `--max-tx-eth`.
- **ETH for the way out:** every transaction needs ETH for its own worst cost. One other than a close also needs a
  close's worth at `--max-tx-eth` left over.
- **A node's refusal:** if the node answers a send with an error, the transaction never left, so it comes out of the
  book. "Already known" counts as sent. If the node does not answer, the transaction is unresolved (exit 3).
- **Files:** the key, the book, the log and the lock must be four different files, by name and by the file a name points
  to.
- **Head age:** the head is read just before signing. It may be no older than `--stale` seconds.
- **Unsettled transactions:** one not settled within 5 minutes stops the keeper with exit 3. It stays in the book. A
  timeout is never read as a cancel.
- **The book's own changes** are made on a copy, written, and only then taken as the book. A write that fails before a
  send means nothing was sent. One that fails after a send is unresolved (exit 3).
- **The nonce** the book expects is kept in the book. A start whose key's nonce is not that one stops with exit 3.
- **Exit codes:** 0 done; 2 an error or a step refused three times; 3 something left out there, which the message
  names. When a position stays open, the message gives its NFT. The next start takes it up.
- **The key:** a hex file, opened once without following a link. The opened file must be a regular file owned by this
  user, readable by no one else (`chmod 600`). The key is never written out.

## Tried on a fork

`tools/keep-fork-test.sh` runs the keeper end to end on anvil: a fork of mainnet under chain id 31337, with anvil's
well-known test keys. Nothing signed there is valid on mainnet.

1. A run without `--send` logs its steps and writes no book.
2. The keeper opens a WBTC/USDC 0.3% position. It is then killed, as a crash would.
3. Without its book it refuses (exit 3). With its book it takes the position up. A second keeper on the same book is
   refused.
4. A second account pushes the price out of the range, and the keeper moves the position. A small swap back pays the new
   position fees. At the end the keeper closes.
5. A new book with a stop of 0 bp: the open's own costs pass it, so the keeper marks the book stopped and closes.
   Started again with that book, it opens nothing.

Each close's fees paid matched its counted fees exactly (2026-12-17): the move 1,243,953 raw USDC, the end 1 raw WBTC,
the stop 0.

## Known limits (Codex pass 4, left for the live step)

- **Floats, not the pool's integers.** Amounts and minimums are computed with float tick roots, then taken down by margins
  (1e-9, four Q64.96 units at the liquidity, one unit). This holds near ordinary ticks. At extreme ticks (|tick| near
  600,000 and beyond), the manager's intermediate integer rounding can still make a mint's minimum unreachable, and the
  stop's valuation can be off by a unit of a tiny position. The fix is the pool's own `TickMath` and amount-delta
  integers.
- **A close's residual after a crash.** Liquidity someone adds to the NFT between the keeper's reading and its close is
  closed again on the spot. After a crash at that moment, a start watches the residual as an ordinary position instead.
- **The node's read timeouts are per read** (20 s), not one deadline for a whole answer.
- **A pending transaction whose nonce another took** is never dropped by the keeper. It stops with exit 3 and says so;
  a person takes it out of the book.

## Not yet: needed before it sends on mainnet

- **HTTPS.** The JSON-RPC client speaks plain HTTP with a `Content-Length`. A public or private-relay endpoint needs TLS
  (for example a local forwarding proxy) and chunked replies.
- **Supervision.** A unit that restarts the keeper after exit 2 but not after exit 3 (`RestartPreventExitStatus=3`).
- **Replacing a stuck transaction** (same nonce, higher fee). This is an operator action for now.
