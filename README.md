# evm-shard

A node for a PART of an EVM chain. It holds the contracts it is told to watch -- every storage slot of them -- keeps
them true block after block, each block's result set against the chain's own state root, and gives them to whoever
asks: a door that answers as a node does (`eth_getStorageAt` and its kin; with `--calls`, `eth_call` too), a ring that says every
change, a file the state is kept in. No full node behind it, no RPC provider: it asks the network's peers for pieces and takes none of
them on their word.

It is a product of its own, built alone (`cargo build`: it needs no other repository). cochain is its first user:
`docs/interface.md` says what a user is given and how to take it.

**Ready for Glamsterdam** (E3, 2026-12-17; mainnet's fork targeted for 2027-01-26): the node follows each block by
what its header commits to -- a trie walk before the fork, the block's access list (EIP-7928) from the first block
that has one, with nothing changed by hand. Only the watched contracts a list names are proved (a few KB a block,
where proving all 372 took 1.4 MB); blocks missed, or since a restart, are filled in by their lists; blocks the chain
leaves are taken back by what they replaced. It reads the consensus layer's new layout (ePBS, EIP-7732): a beacon
block's bid, and the builder's envelope that carries the block whole -- taken only if the header rebuilt from it
hashes to its block hash, so a block is followed with no round trip but the proofs. Rehearsed on Hoodi, which forked
on 2026-12-15 (below).

**Where providing liquidity paid** (E2, 2026-12-16): the node says every Uniswap pool it holds as a POOL record each
block that changes it -- price, liquidity, and the fee counters, the fees a unit of liquidity in range has earned,
read from proved storage. `evm-shard lp` turns them into a board of the last 24 hours and the last hour: for each
pool, fees per unit of liquidity exactly, less what arbitrage took (loss-versus-rebalancing), for positions of eight
widths with their moves' gas and swaps, sized by the position's share of the pool's liquidity (`docs/lp.md`). Its
fees are held against the pools' own Swap events in cochain's verified receipts (`check-fees`): equal to the rounding
of a swap's steps, block after block. cochain's owner asks it over MCP (`rank_lp_pools`, `get_lp_pool`).

**Heads by the validators' signatures** (2026-12-23): `--attest` says of Ethereum's newest blocks who signed them -- the
proposer as a block arrives, two thirds of the sync committee some 8 to 9 s into the slot, then finality -- from one
trusted root on, before and after the fork (`docs/attest.md`). A gossiped block that the validator whose turn it was did not
sign is not followed (2026-12-24).

**Calls and sending at the same door** (2026-12-24): `--calls` runs `eth_call` and `eth_estimateGas`, and answers for any
account: what is not held is fetched from the peers with its proof. A quote by Uniswap's own quoter takes a quarter of a second the
first time and a millisecond at the next blocks. `--send` takes a signed transaction, looks at it by the rules and its sender's proved
account, gives it to the peers (and to the builders named), and tells which block has it. With both, a wallet or a bot reads the
newest state, calls and sends by this node alone; for receipts, logs, older blocks and what others pay for gas it still asks a
provider. No transaction has been sent on a public network with it yet (`docs/interface.md`).

**Polygon and BNB Smart Chain by their peers alone** (2026-12-24): `evm-shard run --network 137`, or `56`, is one process
that joins the chain's network, hears its blocks from its nodes and holds each to its maker's signature, takes whole
contracts from them, and proves every slot. Which blocks are final it proves from Polygon's second chain, or by the votes
of BNB Smart Chain's validators. Some 860,000 slots (eight v3 pools and all of v4 there, ten v3 pools here) were whole in
six seconds, and in 27 from a node far away. For ten minutes every block was followed on Polygon, half a second after its
time, and all but three of 1,241 on BNB Smart Chain, where one comes every 0.45 s, 0.18 s after theirs; in less than 240 MB
of memory (`docs/peers-only.md`).

**Rollups too** (2026-12-22): `evm-shard part` keeps chosen slots of Arbitrum One, Robinhood Chain, Base and other OP
Stack chains, where no peer hands out state. It hears each block signed by whoever makes it, takes the slots from any
JSON-RPC with their proofs, runs the blocks' transactions ahead of the proofs, answers `eth_call`, and sends
(`docs/part.md`). Pools that it is told to (`--whole`) it holds with every slot there too: taken in seconds where a JSON-RPC gives a
contract's slots in pages, and proved whole again by each block's root. Which chains work by what means, and what is proposed next:
`docs/other-chains.md`.

```sh
evm-shard run --network 1 --tree all.mainnet.ethdisco.net --contracts data/pools-ethereum.txt \
    --heads /dev/shm/cochain/beacon.ring --ring eth.ring --status eth.status --snapshot eth.snap --rpc 127.0.0.1:8547
```

On Ethereum mainnet today that is 372 contracts -- every Uniswap v3 pool of the stablecoins among themselves and of
ETH and BTC with them, and all of Uniswap v4 -- 2.49 million slots in 590 MB of memory, taken whole in 15 seconds,
each block applied and proved a median 170 ms after the consensus layer gossips it (1.2 s at the 90th percentile:
the wait is the serving node's import of the block, and its round trips).

The question it was started to answer (2026-12-16): *can one store only a part of the chain's state snapshot and still
read contracts' slots, verified -- a "full node for a few contracts", say the Uniswap v3/v4 pools -- light, fast, and
without trusting whoever serves the data?*

**Yes.** It was done the same day, on live networks:

* **Ethereum mainnet** (today's rules): four contracts -- three Uniswap v3 pools and a system contract, 251,749 storage
  slots -- downloaded from a stranger's node in 1.3 s (15 s from one 280 ms away), every piece proved against the
  head's state root; then followed for 40 blocks (and 28 in an earlier run), each block's changed slots fetched as
  trie nodes and the pools' storage roots found equal to the chain's after every block. The blocks to follow were
  taken from the consensus layer's gossip, and a block was held and proved a median **76 ms after it was gossiped**.
  63 MB of memory, no disk, ~0% of a core. The ETH price read from the copy's own slot 0: $1,372.7.
* **Hoodi** (Ethereum's testnet where the Glamsterdam fork went live on 2026-12-15; mainnet is targeted for
  2027-01-26): six contracts followed for 37 blocks from the blocks' **access lists** alone -- no transaction run,
  nothing asked about their storage -- and after every block every contract's account (storage root, balance, nonce,
  code hash) was equal to the one proved from the new state root. One round trip a block.
* The whole of **Uniswap v4 on mainnet** (its PoolManager: every v4 pool's state, 1,831,961 slots, 95 MB) was
  downloaded and proved in **9.1 seconds** from one peer.
* **Every stablecoin pool of Uniswap v3 and v4 on mainnet** that could be found without reading an event -- 233 v3
  pools and 468 v4 pools of 85 stablecoins, found by looking the pairs up in the exchanges' own proved storage --
  is held (234 contracts, 1.88 million slots, 443 MB of memory, taken whole in 12 s from a near node) and was
  followed for 39 blocks, every contract's storage root equal to the chain's after each. About 200 KB a block.
* **The ETH and BTC pools** beside them (2026-12-16): every pool of ETH, WETH, wstETH, WBTC, cbBTC, tBTC or LBTC
  with each other and with every stablecoin -- 138 v3 pools, 211 v4 pools. With them the node (`evm-shard run`)
  holds 372 contracts, 2,492,460 slots.

It is not "sharding" in the protocol's sense: Ethereum's state is one tree and nobody partitions it. It is the client
that keeps a part. That works because the state is a Merkle tree: one hash in every block header commits to all of it,
so any part can be checked without the rest. What made it cheap to *follow* a part is new: since Glamsterdam every
block carries a list of exactly what it changed (EIP-7928), committed in its header.

## What was measured

All from one machine in Tokyo (the box), as a stranger to every node: a fresh key, no reputation, outbound
connections only. `tools/box.sh run ...` reproduces each; the runs' outputs are on the box in
`~/scratch/evm-shard/out/` (`main1`, `main2`, `hoodi1`, `hoodi2`, `size1`, `bals1`, `peers-*`, `pools1`,
`stable1`-`stable3`, `relay1`).

**A contract taken whole** (`snap` protocol; every run of slots proved against the account's storage root, the
account against the block's state root; mainnet block 26,642,811 and after):

| contract (mainnet) | slots | keys + values | time | from |
|---|---:|---:|---:|---|
| Uniswap v3 USDC/WETH 0.05% | 161,808 | 8.7 MB | 0.8 s (5.5 s) | Geth, near (Nethermind, 280 ms away) |
| Uniswap v3 WETH/USDT 0.05% | 41,858 | 2.2 MB | 0.2 s (3.0 s) | same |
| Uniswap v3 WBTC/WETH 0.3% | 31,701 | 1.7 MB | 0.2 s (1.5 s) | same |
| EIP-4788 beacon roots | 16,382 | 0.9 MB | 0.1 s (5.2 s) | same |
| Uniswap v3 factory | 150,193 | 8.0 MB | 0.5 s | Geth, near |
| **Uniswap v4 PoolManager** (all v4 pools) | 1,831,961 | 94.6 MB | **9.1 s** | same |
| WETH | 7,206,323 | 365.8 MB | 24.6 s | same |
| USDC | 18,831,183 | 847.4 MB | 54.3 s | same |

The factory's 150,193 slots say how many v3 pools exist: two slots a pool, so about 75,000.

**Kept true, block after block:**

| | mainnet today (no access lists) | Hoodi (access lists) |
|---|---|---|
| how | trie nodes (`snap/1` `GetTrieNodes`) | the block's access list (`eth/71`) |
| watched | 4 contracts, 251,749 slots | 6 contracts, 24,777 slots |
| blocks followed | 40 (near peer) + 28 (far peer) | 25 + 12 |
| root of the copy = the chain's, after every block | 68 of 68, every contract | 37 of 37, every contract |
| received a block | 28 KB (far peer's run, walks not shared: 49 KB) | 26 KB |
| round trips a block | 1 for the accounts + 5..7 for the walks, all contracts together | **1** (the list and all account proofs together) |
| time a block | near peer: the walks 6 ms; far peer (280 ms): 5.7 s | 0.24..0.47 s (= the round trip to that peer) |

**From gossip to proved** (mainnet, the 40-block run; heads read from cochain's beacon ring, `watch --heads`): a
block reaches the consensus layer's gossip 2.0 s into its slot (median). The node asked for proofs had run it 95 ms
later (median; 17 ms at best, 980 ms at the 90th percentile -- it is asked again every 60 ms until it has). The
watched contracts were held and proved **76 ms** after the block was taken from the ring (median; 12 ms at best,
1.5 s at the 90th percentile). The wait is the serving node's, not this one's.

What the pools did in those 40 mainnet blocks: USDC/WETH 0.05% changed in 18 (4.7 slots a block it changed in, 8 at
the most; 24 trie nodes); WETH/USDT 0.05% in 15 (4.5 slots; 22 nodes); WBTC/WETH 0.3% in none. A swap writes four or
five slots of a pool: price and tick, the two fee counters, the oracle's slot.

**The node** (`evm-shard run`, mainnet, 2026-12-16, blocks 26,643,921 on; 372 contracts: 371 Uniswap v3 pools --
the stablecoins' and the ETH and BTC coins' -- and the v4 PoolManager):

| | |
|---|---|
| held | 2,492,460 slots; 590 MB of memory; whole in 15.3 s from a near node |
| a block | applied and proved a median 172 ms after the consensus layer gossips it, 1.19 s at the 90th percentile, 2.1 s at the most (116 blocks, one near node); 260 KB (310 at p90); 4-10 contracts and 40-110 slots change |
| a block the chain did not keep | one in the first hour (a late block): the next block was not its child, was confirmed with the serving node by its hash, and the copy walked to it; the ring's BLOCK record says so |
| stopped and started | Started 14 blocks after its snapshot: 372 of 372 contracts from the file, nothing downloaded; the first block walked what had changed (1.6 MB, 19 contracts, 462 slots) and every root was the chain's |
| the door | `eth_getStorageAt` of the USDC/WETH pool's slot 0 and 4 answered from the copy; USDC itself (not held) refused, not zero |
| on Hoodi (access lists) | the same node followed by the blocks' lists; its ring showed each block's changes, then the block -- the block-hash contract's new slot is the block before's hash |

**The node as a service** (`evm-shard-eth` on the box since 2026-12-16 18:15 UTC, in `cochain.slice`; `deploy/`,
`docs/interface.md`):

| | |
|---|---|
| its own answers, against cochain's | `check-swaps`: every swap of a watched pool in cochain's receipts (whose roots cochain proved) set against the node's ring and door, block after block. First hour: 285 blocks, 3,020 pool swaps -- price and tick equal in 3,020, liquidity in 3,012 of 3,012 (the rest changed after the swap in the same block); **0 differ** |
| its history | `replay`: a snapshot brought forward by nothing but the ring, through a hard kill (`docker kill`) and a start -- 19 blocks, 1,239 slots, 129 storage roots equal to the ones the node proved, 0 differ |
| killed, started | it brought its snapshot onto its own ring (8 blocks) and went on from exactly the state it had told; its next block says so (its base) |
| restarted | a session 3.4-7.2 s after the start in seven of ten tries, 31-46 s in three (the near nodes full: hundreds knocked at, nine in ten full); the door answers a moment after the session; the next block applied 4.7-12.9 s after the start in the quick ones (it waits for the chain's next block) |
| costs | 619 MB resident (656 MB at the most); six threads; 3 sessions, the nearest asked first |
| five days with calls, sending and the validators' word (`--attest --calls --send`; 2026-12-25 to 30) | 653 MB resident (830 at the most), 16 threads, 3.1% of one processor; 41,274 blocks followed, 8 passed over, none taken back; held (until the morning of the 30th) 2.30 s after the block's time in the median, 3.76 at the 90th percentile, 7.12 at the 99th |

**Other chains beside it** (services on the same machine since 2026-12-25; the first three `evm-shard part`, `docs/part.md`; the last two
`evm-shard run` by their peers alone, `docs/peers-only.md`). Every value is proved against the state root of a block that the chain's
sequencer or producer signed:

| | door | held | how old the newest state is: median, 9 in 10 | measured over | memory | of one processor |
|---|---|---|---|---|---:|---:|
| Arbitrum One | 127.0.0.1:8557 | 1,266 slots, and three pools whole | 240, 450 ms after the block was heard | 30,745 views, 4 hours | 181 MB | 5.6% |
| Robinhood Chain | :8558 | 1,084 slots, and three pools whole | 189, 395 ms | 36,399 views, 4 hours | 152 MB | 9.4% |
| Base | :8559 | 5,125 slots, among them two v4 pools whole; two v3 pools of 190,140 slots but for 17 places | 6, 68 ms | 72,325 views, 4 hours | 162 MB | 14.2% |
| Polygon PoS | :8561 | 861,638 slots, nine contracts whole | 0.55, 0.82 s after the block's time | 334,403 blocks, 151 passed over; five days | 250 MB | 3.5% |
| BNB Smart Chain | :8562 | 863,760 slots, ten contracts whole | 0.26, 0.38 s | 1,113,477 blocks, 845 passed over; five days | 281 MB | 6.3% |

(Ethereum's door is 127.0.0.1:8547.) A pool is added by a line in `data/pools-NAME.txt`: `tools/box.sh part-unit NAME`, or
`peers-unit NAME`, puts the list in place, and `tools/box.sh svc restart NAME` has it read.

The rollups' numbers are of the release of 2026-12-31, on a machine whose processors other programs kept busy; the ages are
what each program said of its last 600 views, looked at once a minute, and the median of these looks. The ages of the last
two rows are of the five days until the morning of the 30th. Memory is of 2026-12-31 in every row: what was resident and what
the machine had swapped out, together. The first release, with no pool whole, had 768,233 views of Arbitrum One in five days,
1,530,093 of Robinhood Chain and 911,586 of Base.

**Every stablecoin pool** (mainnet, blocks 26,643,443-26,643,642; `evm-shard pools`, then `watch --contracts`):

| | |
|---|---|
| tokens | 88 stablecoins with 3M or more on Ethereum (stablecoins.llama.fi: `data/stablecoins-ethereum.txt`); 85 are contracts on this chain (proved); 3,570 pairs |
| v3 | the factory's storage whole (150,195 slots, 0.8 s); `getPool` found at slot 5, the fee table at slot 4; every fee under a million asked of the copy: four are enabled (0.01, 0.05, 0.3, 1%); **233 pools** trade two of the tokens -- all there are |
| v4 | the PoolManager whole (1,832,087 slots, 8.7 s); its pools found at slot 6; 37.9 million keys tried (every pair, 1,181 fees, 9 tick spacings, no hooks) in 122 s: **468 pools**. Pools with a hooks contract or a fee off that grid are not found this way |
| held | 234 contracts (233 v3 pools, the PoolManager), 1,881,568 slots; 443 MB; whole in 12 s from a near node, 3-4 min from far ones |
| followed | 4 + 15 + 20 blocks in three runs, every contract equal to the chain's after each |
| a block costs | by a proof of each account: 895 KB of proofs, 1.07 MB in all. By the walk of the account trie: **117 KB** (185 nodes; the first walk 1,539), 195 KB in all with the storage walks |
| a block takes | near node: 0.1-0.2 s after it is gossiped (ten round trips of a millisecond); far node: 4 s |
| read from the copy | USDC/USDT 0.01% (v3): 1.00104 USDT a USDC; USDC/USDT 0.0008% (v4): 1.00094. The registry's own price of USDT that hour: 0.99883 |

In those blocks the v4 contract changed in nearly every one (about 30 slots a block), USDC/USDT 0.01% now and
then, the other pools hardly ever: a block touches one to three of the 234.

**Passing transactions on** (`evm-shard relay`, mainnet): every pending transaction cochain's listener heard was
announced at once to a node; a node asks for an announced transaction only if nobody has given it yet.

| node | for | told | asked for |
|---|---:|---:|---:|
| Geth 1.16.8, near | 420 s | 6,616 | 125 (1.9%; 3.6% in the first two minutes) |
| Geth 1.14.12, far | 202 s (it left) | 3,129 | 22 (0.7%) |

So from this machine, by announcements alone, about one transaction in fifty reaches a node before any of its
other peers brought it: the share an average peer of fifty has. Why that matters is in
`docs/full-node-for-a-part.md`: a go-ethereum node sheds a random peer every few minutes while it is full, but
never one of the tenth that brought it most of the transactions that got into blocks.

**Glamsterdam, rehearsed on Hoodi** (E3, 2026-12-17; 16 contracts -- the 15 its blocks write most, and the deposit
contract -- 597,143 slots):

| | |
|---|---|
| the new layout read | 77 envelopes from a beacon node's API: the header rebuilt from each hashes to its block hash, and is the bid's of its beacon block (76 of 76); the same rebuilding, without Glamsterdam's two fields, of 44 of 44 mainnet blocks from cochain's beacon ring (up to 453 transactions) |
| a block from its envelope | the block and its list taken from the gossip ring (a stand-in: `tools/beacon-poll.py` and `evm-shard feed`), nothing asked but the proofs of the contracts it changed: 2-6 contracts, 7-22 KB, one round trip (~100 ms to the Hoodi node) |
| a restart | down two minutes: the snapshot and the ring brought it to its last block, the 9 blocks between filled in by their lists in one step (528 ms, 57 KB, nothing taken whole) |
| an old file | a day old (past the 1,024 blocks filled in by lists): every contract proved at the head, the 2 that changed taken whole |
| the gossip silent | 36 s without a block: the serving nodes' headers followed until it spoke again |
| sessions | Geth 1.17.11, `eth/72`, snap/1 and snap/2 (offered from the first block with a list) |

**Access lists on Hoodi** (48 blocks, each list's hash equal to its header's field): 3.3 KB a block, 50 accounts (38
changed), 16 slots written. Hoodi is nearly empty; on mainnet the specification's own measurement is ~92 KiB a block
compressed at a 60M gas limit. Mainnet's Geth 1.17 nodes already speak `eth/72` and `snap/2` (and `snap/1` to one
who offers only that); Nethermind 2.2 and 2.3 `eth/72`.

**Who serves it** (strangers let in / dialled):

| network | let in | what they offered |
|---|---|---|
| Ethereum mainnet | 9 in 10 are full. One run: no session in 250 dials; another: one in 996 (it lasted 28 blocks); two more were let in at their 10th and 11th dial, by two nodes of one network near the box, and kept | Geth, Nethermind: `snap`, proofs, trie nodes. Reth: `eth` only, no `snap` |
| Hoodi | 2 in ~110 | Geth 1.17.11: `eth/72`, `snap/2`, access lists |
| BSC | 4 in 200 of those met by a walk; of the 162 met that serve state (2026-12-24): 18 in 319 dials, 292 were full | the four no `snap`; the 18 `snap/1`: proofs, trie nodes |
| Polygon | 1 in 200 met by a walk; 26 of the 304 on its own list, knocked at once each (2026-12-24) | that one no `snap`; 13 of the 26 `snap/1`: proofs, trie nodes |

## How it works

**1. A contract whole.** The `snap` protocol (what full nodes use to sync) hands over any account with the trie
nodes that prove it against a state root, and a contract's storage as runs of consecutive slots, each run with a proof
of its two ends. From the two ends' proofs and the slots themselves the storage root is rebuilt
(`shard-trie::range`): it comes out right only if the run is complete and true -- a slot left out, slipped in or
changed makes another hash. So the peer cannot shorten the storage or alter it; it can only refuse. Code is checked
by its hash. Nodes serve this for their last ~128 blocks' states.

**2. Kept true by access lists** (Ethereum from Glamsterdam: Sepolia since 2026-10-06, Hoodi since 12-15, mainnet
targeted 2027-01-26). Every block has a list of every account and slot it touched, with the values after each
transaction; the header holds the list's hash, and a block whose list is not exactly what its execution did is invalid
(EIP-7928). So the node takes the list (`eth/71`, or -- soon -- with the block itself from the consensus layer's
gossip), checks its hash against the header, and applies the part that concerns its contracts. An account that is
not in the list was not touched. Nothing is executed. Then the check: the contract's storage is held as the chain
holds it, a trie, so its root after the block is computed from the copy (a few hashes a changed slot) and set against
the storage root in the account proved from the new state root.

**3. Kept true by trie nodes** (any chain whose nodes speak `snap/1`; mainnet until the fork). Without lists nobody
says what a block changed, but the roots do: the account is proved against the new state root; if its storage root
moved, the new storage trie is walked from the root down, asking only for nodes whose hash differs from what is
held at the same place (`heal`). A block that changed four slots of 160,000 costs ~25 nodes. It needs nothing but
two roots, so it also repairs a copy that is many blocks old, or one that sat on a block the chain left. Its cost
is round trips: one a level of the trie. (`snap/2` removes these messages in favour of the lists.)

**4. The accounts, by a walk too.** "Did this contract change?" is asked of every watched contract every block. A
proof each is 3.7 KB; for hundreds, most of a megabyte, nearly all of it nodes that did not move. Instead the
account trie is walked from the new state root down the watched accounts' ways, and a node is asked for only if
its parent names it by another hash than the one remembered at that place (`accounts.rs`). A remembered hash met
again proves everything below it unchanged. It asks for exactly the nodes that moved (the test holds it to that).

**Finding what to watch** needs no indexer where the exchange keeps a table: a v3 pool is `getPool[a][b][fee]` in
the factory, a v4 pool's state lies at the hash of its key in the PoolManager; both contracts are taken whole and
asked (`pools.rs`). Where the tables lie in storage is found, not assumed: by looking for a pool everybody knows.

Reading a slot of a held contract is a hash and a walk in memory: no network, no disk.

## What is proved, and what is not yet

Proved, against a block header: every account, every slot, the code, the completeness of every run, every access
list. A peer can refuse or stall; it cannot make a wrong value pass (the tests in `shard-trie` try: one slot dropped
from the middle, the first, the last, one value changed, one key slipped in -- with the state's 32-byte keys, and
with keys so short that nodes sit inside their parents). A second, independent read of the code looked for an input
that passes a wrong value and found none; what it did find was fixed the same day: a node could end the process
with one oversized Status, two loops had no end, an answer could be far larger than what was asked for.

**That the root is the chain's** is a proof of its own, beside the first. By default the probes take headers from the
peer that serves the state; a peer that invented a header could serve a state consistent with it. `--heads RING` takes
the state roots from somewhere else instead: the beacon blocks cochain's listener hears from its two dozen consensus peers
(`beacon.rs`). The serving peer is then asked for proofs against a root it did not choose. A gossiped block is taken as
the next at once, without waiting for signatures, and only where it fits: the child of the block held, with the next
number -- or, when blocks between were missed or the chain turned, one the serving node knows too by its hash. A
second block at a height already held is reported and not followed (the next block says which the chain kept); one
whose state no node comes to hold is passed over. Who signed it is found out beside that, from what cochain's listener
hears already:

* Ethereum: `evm-shard attest`, or `run --attest` (`docs/attest.md`), from one trusted root on. *Proposed*: the
  validator whose turn it was signed the block, known as it arrives: with `run --attest` a gossiped block that is not so signed is not
  followed. *Attested*: two thirds of the sync committee (512 validators) signed its root, known some 8 to 9 s into the
  slot. *Final*. For these the node does not wait: it serves the newest state at once, and says at `shard_attested` how
  far the blocks have come.
* OP Stack chains (Base, Ink), Arbitrum, Robinhood: the sequencer's signature on each block, before anything is taken:
  `evm-shard part` -- and with `--attested` that the key is the chain's, proved from a block Ethereum's validators signed.
  With `--ladder` it also tells which of the chain's blocks are asserted on Ethereum and which confirmed, and whether
  they are in the chain that is signed.
* Polygon: `run --network 137` (`docs/peers-only.md`). No block is followed that the producer whose turn it is did not
  sign; which blocks are final is proved from Heimdall, its second chain, and said at `shard_attested`.
* BSC: `run --network 56` (the same document). No block is followed that none of the 21 validators sealed; which are final is
  proved by the votes of two thirds of them, which stand in the headers of the blocks that come next. On both chains what is
  followed is built on the last final block, as long as one that is so built is heard of. Where none is known yet (at a start), or
  none was heard of for 30 seconds (10 on BNB Smart Chain), the highest sealed one is followed until there is one again.

What a part-node cannot prove alone, ever: that the block as a whole was executed rightly -- it lacks the rest of the
state. It trusts the chain's validators for that, as every light client does. (Zero-knowledge proofs of whole blocks
would close that too, and are the roadmap's answer; with them this design is Vitalik Buterin's "partially stateless
node" of May 2025.)

## Chain by chain

| chain | head from | a contract whole | kept true by | state of things |
|---|---|---|---|---|
| Ethereum mainnet | beacon gossip (cochain has it) | `snap` (measured) | trie nodes now (measured); access lists from the fork | works today; sessions are scarce (below) |
| Hoodi, Sepolia | same | `snap` (measured) | access lists (measured) | works today |
| Arbitrum, Robinhood | the sequencer's feed, each block's hash signed (measured) | no peer network at all: slots by `eth_getProof` of any JSON-RPC (measured); whole v3 pools in pages from dRPC, held to the root (measured) | the block's transactions run here, then proofs (measured); no access lists, by design | **works: `evm-shard part`** |
| Base, OP Mainnet, Unichain, Ink, World Chain | the chain's gossip, each block signed whole (measured on Base) | **no `snap` anywhere**: op-geth is ended, op-reth refuses it, none of ~385 nodes offered it; slots as above, and whole v3 pools by the same proofs (measured on Base) | as above; on Base only where a block touched them, by its receipts, which its peers give (measured); only World Chain streams access lists | **works: `evm-shard part`**; on Base the forecast is worth little yet, and the first minutes are uneven |
| Polygon | its nodes' own gossip, each block signed by its producer; final by milestones of 2/3 of the stake, proved (measured) | `snap/1`: 857,000 slots, 44 MB, in 5.9 s (measured) | trie nodes (measured); a root's state is kept 128 blocks, 3.2 min | **works: `evm-shard run --network 137`** |
| BSC | its nodes' own gossip, each block sealed by a validator; final 0.9 s later by the votes of two thirds of them, proved (measured) | `snap/1`: 860,000 slots, 47 MB, in 27 s, the node 134 ms away (measured) | trie nodes (measured); a root's state is kept 128 blocks, 58 s | **works: `evm-shard run --network 56`** |
| Gnosis | beacon chain, as Ethereum | `snap/1` from 2 of 2 | trie nodes | the same; hardly any trade |
| HyperEVM, Monad, MegaETH | | no state root in the header / no proofs / the operator's alone | | do not work |

The rows from Gnosis down are what the research of 2026-12-22 measured with programs of its own
(`docs/research/2026-12-22/`), not this node.

## What it costs

* **Memory**: 251,747 slots with their whole tries in 63 MB: ~250 bytes a slot as written today (a plain structure;
  three times less is within reach). All of Uniswap v4: ~0.5 GB. A few hundred busy v3 pools: tens to hundreds of MB.
* **Network**, with access lists: the list (mainnet ~92 KiB a block) once, whatever is watched, plus ~3.7 KB of
  account proof for each watched contract the block changed. Without lists: an account proof a watched contract a
  block (3.7 KB each -- fine for tens, heavy for thousands) and the trie nodes of what changed.
* **CPU**: hashing. Taking a contract whole hashes its trie twice (the proofs, then the copy): the 161,807-slot
  pool was checked, built and rooted inside the 5.5 s its download took. A block: a few hashes a changed slot.
* A full node of the same chain: hundreds of GB to ~1 TB of disk and 16-32 GB of memory.

## The hard parts, said plainly

1. **Getting in.** On mainnet 9 nodes in 10 are full for a stranger, and a node that lets one in may drop it minutes
   later (the first mainnet session here lasted 28 blocks). That is no judgement of us: a full node is a stranger
   too, and gets its peers by knocking on, by being dialled, and keeps them by bringing transactions first
   (`docs/full-node-for-a-part.md` has go-ethereum's rules, with its constants). What follows for this node: a
   lasting identity and a port others can dial; passing on what cochain's listener hears -- as whole
   transactions, not announcements, since a node waits half a second for anybody else before it asks an
   announcer; and the nodes that let it in remembered (`--remember`, `--peers`): most of those that did are of
   one network near the box, and let it in at once, every time.
2. **Calls need more than the contract.** Reading slots needs the contract alone. *Running* its code (`eth_call`, a
   swap simulated) needs whatever the code touches: a pool's swap reads the two tokens' balances of the pool. That
   set is known for pools and small (the tokens' code, a few of their slots); for an arbitrary contract it is not
   bounded. So a miss is fetched with its proof when it is met (`--calls`): a round trip for each step of the call's way the
   first time, nobody asked the next.
3. **Validating transactions "of the shard"** -- re-running the transactions that touched the watched contracts and
   comparing with what the block claims -- becomes possible with access lists (they say which transactions wrote
   which slots, and give every value written), needs an EVM (revm), and for chains without lists has no complete
   answer: nothing says which transactions touched a contract except running all of them.
4. **Before the fork, round trips.** Five to nine a changed contract. All contracts are walked together already. On Polygon and
   BNB Smart Chain, where blocks come faster than that, the paths of the slots that a swap always writes are asked for
   beforehand, by guess (`crates/cli/src/guess.rs`): two round trips for a block that changes a pool if all was guessed, else
   three or four, seldom more. On Ethereum this is not switched on.
5. **Hashes of slots.** `snap` gives Keccak-256 of each slot's number, not the number. Enough to answer "slot N of
   contract C"; to *list* a pool's ticks one computes their slot numbers from the layout and looks each up.

## The code

```
crates/base    shard-base    Keccak, RLP, a header's fields, the shared-memory ring and its records (cochain's files, copied)
crates/p2p     shard-p2p     the RLPx transport, eth's wire, DNS lists and discv4 (cochain's files, copied)
crates/trie    shard-trie    proofs of one key and of a run of keys; a whole trie in memory whose root follows its changes;
                             a part of one (some keys, and the hashes on their ways) brought from root to root by proofs
crates/state   shard-state   an account; a block's access list (EIP-7928) read in place; a watched contract
crates/net     shard-net     a devp2p session that asks: headers, bodies, receipts, accounts, storage runs, code, trie nodes, access lists
crates/evm     shard-evm     a call run over state that may have holes: its answer, or what it lacked (revm)
crates/opp2p   shard-opp2p   an OP Stack network's gossip, as one of its peers (cochain's files, copied)
crates/beacon  shard-beacon  Ethereum's consensus as far as signatures prove it: the sync committee and its votes, a block's
                             proposer, the final block; SSZ and the BLS check (blst), before and after Glamsterdam
crates/polygon shard-polygon who makes Polygon's blocks and which are final: a producer's seal; a light client of Heimdall
crates/bsc     shard-bsc     who makes BNB Smart Chain's blocks and which are final: a validator's seal, the votes in the headers
crates/cli     evm-shard     the node (run: the follow loop, the door, the ring, the snapshot; ask, tail), the
                             Uniswap pools held (uni: their words, ticks, depth), the LP board (lp) and its checks
                             (check-swaps, check-fees), the keeper (keep), the node for a rollup's slots (part) and the
                             contracts it holds whole (whole, take, wholes), who signed Ethereum's newest blocks (attest),
                             and the probes it grew from (peers, watch, pools, relay, bals, size)
data/                        the stablecoins looked for (a registry's list, with its date), the pools found, the
                             tokens' decimals and pegs
docs/interface.md            what a user of the node is given: the door, the ring's records, the status, the snapshot
docs/peers-only.md           `run` on Polygon and BNB Smart Chain: a chain's own nodes and nobody else; what is proved, what is
                             taken on trust
docs/part.md                 `evm-shard part`: its door, its switches, what it proves, what was measured
docs/attest.md               which of Ethereum's newest blocks its validators signed: what that proves, what is asked of whom
docs/other-chains.md         chain by chain: what works, what is proposed, in what order; what is not worth it
docs/research/2026-12-22/    the research under it: seven reports with their sources, and what two checkers corrected
docs/lp.md                   the LP board: what it reads, what it says, its files, what it does not say
docs/keep.md                 the keeper (`keep`): one Uniswap v3 position opened, moved, and closed at a stop: what it checks,
                             when it gives up; with `--send` it signs and sends, with real money
docs/full-node-for-a-part.md what each function of a full node takes when a part is kept; how peers are got and kept
deploy/                      the system services (the node; the LP board; the node for a rollup; the node on Polygon and BNB Smart
                             Chain; the keeper, with an example of its flags): their units, their flags, their folders
tools/box.sh                 build, test and run on the box (never on the laptop); release, install, the service
```

The transport (RLPx, `eth`'s wire, discovery), RLP, Keccak and the ring are cochain's files, copied into
`crates/base` and `crates/p2p` (each says from which commit): evm-shard is built alone, and the ring it writes is
read by cochain's own reader.

```sh
tools/box.sh test                       # everything, on the box
# the service: a release (a commit on origin/main, built and tested on the box), put in place, restarted
tools/box.sh release && tools/box.sh install REV && tools/box.sh status
# what it holds and tells, against cochain's receipts, and its history
HOSTNET=1 tools/box.sh start check check-swaps --rpc 127.0.0.1:8547 --ring /shard/eth.ring \
    --receipts /rings/ethereum-receipts.ring --contracts /out/pools-all.txt --minutes 360
HOSTNET=1 tools/box.sh start fees check-fees --rpc 127.0.0.1:8547 --ring /shard/eth.ring \
    --receipts /rings/ethereum-receipts.ring --minutes 360
tools/box.sh run pool-state --snapshot /out/base.snap --contracts /out/pools-ethereum.txt \
    --tokens /out/tokens-ethereum.txt --pool v3-USDC-USDT-100
tools/box.sh run replay --snapshot /out/base.snap --ring /shard/eth.ring
# the node: started, asked, read, stopped (its state is written and read back at the next start)
tools/box.sh start main-run run --tree all.mainnet.ethdisco.net --network 1 --snap 1 --peers /out/peers-mainnet.txt \
    --remember /out/peers-mainnet.txt --heads /rings/beacon.ring --contracts /out/pools-all.txt \
    --ring /out/eth.ring --status /out/eth.status --snapshot /out/eth.snap --rpc 127.0.0.1:8547
tools/box.sh log main-run
tools/box.sh stop main-run
# the probes
tools/box.sh run peers --tree all.hoodi.ethdisco.net --network 560048
tools/box.sh run bals  --tree all.hoodi.ethdisco.net --network 560048 --blocks 48
tools/box.sh start hoodi watch --tree all.hoodi.ethdisco.net --network 560048 --blocks 25 \
    --contract 0x000f3df6d732807ef1319fb7b8bb8522d0beac02=beacon-roots
tools/box.sh start main watch --tree all.mainnet.ethdisco.net --network 1 --snap 1 --dials 5000 --v3 \
    --heads /rings/beacon.ring --contract 0x88e6a0c2ddd26feeb64f039a2c41296fcb3f5640=v3-USDC-WETH-0.05
tools/box.sh log main
# (--remember FILE writes down the nodes that let the probe in; --peers FILE knocks at those first another time)
tools/box.sh run size --tree all.mainnet.ethdisco.net --network 1 --snap 1 \
    --contract 0x000000000004444c5dc75cb358380d2e3de08a90=uniswap-v4-PoolManager
# the stablecoin pools: found, then kept
tools/box.sh run pools --tree all.mainnet.ethdisco.net --network 1 --peers /out/peers-mainnet.txt \
    --tokens /out/stable-tokens.txt --out /out/stable-pools.txt
tools/box.sh start stable watch --tree all.mainnet.ethdisco.net --network 1 --snap 1 --v3 \
    --peers /out/peers-mainnet.txt --heads /rings/beacon.ring --contracts /out/stable-pools.txt
# what the listener hears, passed on to a node
tools/box.sh run relay --tree all.mainnet.ethdisco.net --network 1 --eth 68,69,70,71 \
    --peers /out/peers-mainnet.txt --pending /rings/ethereum-pending.ring --seconds 420
```

## Next

Done since the first day: the node itself (`run`: watch list, snapshot and restart, the ring, the door), the
stablecoin and ETH/BTC pools found and held, the accounts by a walk, evm-shard built alone; (E1) a service on the
box, kept by several sessions at once, its ring a history a reader can trust across restarts, set against cochain's
receipts; (E2) the pools said as POOL records, their ticks and depth at the door, the LP board, its fees held against
the Swap events, and v4 pools with hooks; (E3) Glamsterdam: blocks by their access lists from the fork on, only what
changed proved, gaps filled and turns taken back by lists, the consensus layer's new layout and envelopes read.
`docs/full-node-for-a-part.md` goes through a full node's functions and the ideas; what is next:

1. **Heads proved by consensus**: built (`--attest`): a gossiped block its proposer did not sign is not followed, and how many
   validators signed one is told beside the state. Next: a source of heads of its own, for running without cochain.
2. **The fork** (mainnet targeted 2027-01-26): the node is ready (E3). What remains is cochain's beacon listener
   taking the fork's topics -- its new digest, the Gloas beacon block, and the `execution_payload` envelopes as ring
   code 10 (until it does, the node follows the serving nodes' headers after 36 s of silence) -- and a look on the
   day.
3. **Sessions**: a port others can dial (the nodes near are full more often than not); whole transactions passed
   on.
4. **More behind the door**: calls, any account's state and sending are built (`--calls`, `--send`). Next: a first real transaction,
   to know what an order sent this way is worth beside a provider's (its owner decides: it takes money); `eth_getProof` (the
   storage half is ready); receipts and logs.
5. **Other chains**: all that `docs/other-chains.md` proposed is built, and runs beside the Ethereum node. Next: a JSON-RPC that does
   not tire, or a node of one's own, for the rollups' proofs; and Robinhood's word on its terms.

## Sources

* EIP-7928, block-level access lists: https://eips.ethereum.org/EIPS/eip-7928
* EIP-8159, `eth/71` (access lists between peers): https://eips.ethereum.org/EIPS/eip-8159
* EIP-8189, `snap/2` (lists instead of trie nodes): https://eips.ethereum.org/EIPS/eip-8189
* The `snap` protocol: https://github.com/ethereum/network-specs (`execution/snap.md`)
* Glamsterdam on the testnets and its mainnet target:
  https://blog.ethereum.org/2026/09/17/glamsterdam-testnet-announcement ,
  https://primexbt.com/news/ethereum-developers-target-jan-26-for-glamsterdam-mainnet-launch/
* Vitalik Buterin, "A local-node-favoring delta to the scaling roadmap" (2025-05-19), the partially stateless node:
  https://ethresear.ch/t/a-local-node-favoring-delta-to-the-scaling-roadmap/22368
* World Chain's access lists with flashblocks:
  https://www.theblock.co/news/ecosystems/2026-08-05-world-chain-first-production-l2-block-access-lists-via-flashblocks-410651
* BSC's access lists: BEP-592 removed (https://github.com/bnb-chain/bsc/pull/3690), EIP-7928's to come
  (https://github.com/bnb-chain/bsc/pull/3923)
* No `snap` on OP Stack chains: https://github.com/ethereum-optimism/optimism/issues/21687
* All others for the chains beside Ethereum: `docs/other-chains.md`

## Licence

MIT OR Apache-2.0.
