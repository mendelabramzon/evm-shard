# `evm-shard keep`: one Uniswap v3 position, kept

The keeper holds one liquidity position in one v3 pool. It opens the position around the price, watches it every block,
moves it when the price has left its range, and closes it at a stop. It builds and signs every transaction itself.
Each action is written to a JSON-lines log that can be checked against the chain.

```
evm-shard keep --pool 0xPOOL --chain-id 1 --key FILE --book FILE --rpc URL [--state URL] [--send-to URL]
    [--half-width 150] [--size 1000] [--max-size 1000] [--tol-bp 30] [--recenter-after 5] [--stop-bp 300]
    [--eth-in1 X] [--blocks N] [--log FILE] [--tip-gwei 0.05] [--max-fee-gwei 30] [--max-gas 900000]
    [--max-tx-eth 0.01] [--stale 60] [--adopt] [--send]
```

A URL is `host:port` (plain HTTP, as the node's door is asked), `http://host[:port][/path]`, or
`https://host[:port][/path]`. HTTPS is rustls with Mozilla's roots, and the server's certificate and name are checked.
An answer is read whole, whether by its one length, in chunks (to the trailers' end), or to a clean close. Interim
answers are passed over, and a redirect is refused, never followed. The name's lookup, the TLS handshake and every
read and write are bounded, and the whole is within 60 s. The keeper takes answers of up to 16 MiB. `--send-to` is
where transactions go: a private relay keeps them out of the public mempool (MEV Blocker, Flashbots Protect). Its chain
id must match. Reads and receipts stay at `--rpc`.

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
   - The minimums are computed in the pool's own integers (`v3math.rs`: TickMath, SqrtPriceMath, FullMath, the
     periphery's LiquidityAmounts). They are the least of what the desired amounts would take, as the manager makes
     their liquidity and the pool rounds the tokens up, at the price, at a price `--tol-bp` higher, and at one `--tol-bp`
     lower; then one unit under. Both minimums must be at least one unit, so a mint of one token only reverts.
   - A mint's liquidity anywhere in the tolerance is at least the least the manager makes at the interval's ends (it
     rises, then falls, with the price), less a unit. The minimums are that liquidity's tokens at the interval's ends,
     rounded down, then a unit under.
   - The size bounds the mint's worth at the highest price its minimums admit, where token0 is dearest:
     `(d0 + 1) × price × (1 + tol) + d1 + 1 ≤ size`.
   - The liquidity's burn must be readable anywhere in its range (all token0 at its foot, all token1 at its top), and a
     close's principal plus its fees must fit the manager's 128-bit sums.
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
- How far it trails is taken from each token's change since the start, in integers, then valued at the price, so a
  small loss is not lost in two large floats.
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
- one whose nonce another transaction used, and that has had no receipt for a minute, stops the keeper with exit 3: look it up,
  and if the other took its place take it out of the book and set the book's `next_nonce` to one past its nonce (else the next
  start stops with exit 3 again);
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
- **A node's refusal:** an answer is taken only whole: status 200, one JSON object, version 2.0, this call's id, and
  a result or an error (a code and a message), not both. Only the node's own refusals that cannot follow a send that
  left take the transaction out of the book: insufficient funds, intrinsic gas too low, a fee under the base fee, past
  the block's gas limit, an invalid sender. "Already known" counts as sent. Anything else is unresolved (exit 3),
  "nonce too low" and "underpriced" included: a relay that passed the transaction on and tried again can say them of
  one already in a block.
- **A call's own deadline** (the router's and the manager's) must have a minute left at the head's time just before
  signing, or the step is built again.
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

## The pool's own integers

`v3math.rs` does the pool's price math in 512-bit words: `sqrt_at` (TickMath.getSqrtRatioAtTick), the amount deltas
with their rounding, FullMath's `mulDiv`, and the manager's liquidity for amounts. Its twenty factors were checked
against exact arithmetic to half a unit. It gives the pool's documented end roots, Codex's extreme-tick cases (999,999,999
of token1 at the lowest ticks) and fifteen roots computed apart. Every snapshot checks it too: the pool's price must lie
inside its tick by this tick math, or the snapshot is refused. Floats stay only where a target is aimed at: the split
before a swap, and a dollar's worth at the price.

## Known limits (left for later)

- **A close's residual after a crash.** Liquidity someone adds to the NFT between the keeper's reading and its close is
  closed again on the spot. After a crash at that moment, a start watches the residual as an ordinary position instead.
- **A pending transaction whose nonce another took** is never dropped by the keeper. It stops with exit 3 and says so;
  a person takes it out of the book and raises the book's `next_nonce`.

- **Replacing a stuck transaction** (same nonce, higher fee) is an operator action.
- **A private relay may drop a transaction instead of landing a revert.** The keeper then sees no receipt for 5 minutes
  and stops with exit 3, and a person looks.

## Under systemd

`deploy/evm-shard-keep@.service` is a unit template, one instance per position: `evm-shard-keep@NAME` reads
`/etc/evm-shard/keep-NAME.args`. Its user is `evm-shard-keep`, and its state folder `/var/lib/evm-shard-keep/NAME`
holds the key, book, lock and log, readable by that user alone. It runs in `cochain.slice` with a strict file system
and system calls. It is restarted 30 s after exit 2, six times an hour at most, and never after exit 0 or exit 3.
`tools/box.sh keep-unit` puts the unit file in place and creates its user; it enables and starts nothing.

`tools/keep-unit-test.sh` gives those same settings to a transient unit on an anvil fork (no unit file, no
daemon-reload). Results, 2026-12-17:
1. Killed: started again, it took its position up, with no second mint.
2. With the fork frozen, each start failed (exit 2) and was started again, three times. With the fork back, it went on.
3. With an unknown pending transaction put in its book: exit 3, not started again.
4. Run to its end: it closed and exited 0, not started again.

## Going live (L1 step 3: only with the user's yes, wallet, amount and day stop)

1. Release and install the build (`tools/box.sh release`, then `install REV`); run `tools/box.sh keep-unit`.
2. Put the wallet's key in place: `sudo install -d -o evm-shard-keep -g evm-shard-keep -m 0700
   /var/lib/evm-shard-keep/wbtc-usdc`, then `sudo install -o evm-shard-keep -g evm-shard-keep -m 0600 KEYFILE
   /var/lib/evm-shard-keep/wbtc-usdc/key`.
3. Copy `deploy/keep-wbtc-usdc.args.example` to `/etc/evm-shard/keep-wbtc-usdc.args` with the user's size and day stop,
   **first without `--send`**. Start the unit and read the dry run's `would_send` and `would_open` lines.
4. Add `--send`, then start: `sudo systemctl start evm-shard-keep@wbtc-usdc`. Its log is
   `/var/lib/evm-shard-keep/wbtc-usdc/keep.log`.
