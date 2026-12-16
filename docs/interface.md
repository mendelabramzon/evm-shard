# Using evm-shard

evm-shard is a process that holds a part of an EVM chain's state -- the contracts it is told to watch, whole -- keeps
that part true block after block, and gives it to whoever asks. This is what it gives, and how to take it. cochain
is its first user; nothing here is cochain's alone.

```sh
evm-shard run --network 1 --tree all.mainnet.ethdisco.net --snap 1 --peers peers.txt --remember peers.txt \
    --contracts pools.txt --heads /dev/shm/cochain/beacon.ring \
    --ring eth.ring --ring-mb 64 --status eth.status --snapshot eth.snap --rpc 127.0.0.1:8547
```

On the box it is the system service `evm-shard-eth` (`deploy/`): its flags are `/etc/evm-shard/eth.args`, its ring
and status in `/dev/shm/evm-shard/`, its snapshot and remembered nodes in `/var/lib/evm-shard/`, the door on
`127.0.0.1:8547`; it runs in `cochain.slice` with 1,500 MB at the most and is started again if it ends.
`tools/box.sh release`, `install REV`, `svc start|stop|restart`, `status`.

It stops when told to (SIGTERM, SIGINT), after the block under way, and writes the state -- unless a ring holds every
block since this run last wrote it (a periodic snapshot, and less than half the ring written since): then the next
start brings the snapshot onto the ring's blocks, and the sessions are let go at once (`--save-at-stop`: written
all the same).

**A start** reads the snapshot (4 s for 2.5 million slots), brings it forward by the ring's blocks after it -- to
exactly the state it last told -- and meanwhile knocks at the nodes that let it in before (`--peers`), then the nodes the DNS list named last time (`--known`),
twelve at once, the list walked again alongside. With a session, the door opens: it answers for the ring's last block until the next is
applied. Restarted on the box (2026-12-16, ten tries): a session 3.4-7.2 s after the start in seven, 31-46 s in
three (the nodes near were full: hundreds of nodes knocked at, nine in ten full); the door opens a moment after the
session; the first new block is applied when the chain makes it (4.7-12.9 s after the start in the quick ones).
Being dialled (a port of its own, sprint E7) is what takes the wait away.

## What is watched

`--contracts FILE`: a line a contract, `0xADDRESS=name` (the name is for people). `--contract` adds one. A line
`v4:ID=name` names a pool INSIDE a contract (Uniswap v4's PoolManager): it tells a reader which pools to decode
and changes nothing of what the node holds. A contract is held whole or not at all.

## The door (`--rpc ADDR`)

JSON-RPC over HTTP, one request a body, answered as a node answers:

| method | answer |
|---|---|
| `eth_chainId`, `eth_blockNumber` | the chain; the head held |
| `eth_getBlockByNumber` (`latest`) | the head: `number`, `hash`, `parentHash`, `stateRoot`, `timestamp` |
| `eth_getStorageAt` (address, slot) | the slot's 32 bytes |
| `eth_getCode`, `eth_getBalance`, `eth_getTransactionCount` (address) | of a held contract's account |
| `shard_status` | the status line below |
| `shard_held` | every held contract: address, name, slots, storage root |

What makes it a node of a PART:

* **An address that is not held is refused** (`-32001`), never answered with zeros: the node does not know what the
  rest of the state holds, and says so. A slot of a HELD contract that holds nothing is zero, and that is known:
  the contract is held whole.
* **The state is the head's.** A block tag may be left out, be `latest`, or be the head's own number; any other is
  refused (`-32003`). Nothing older is kept (the ring, kept by an archive, is the history).
* **What is answered is all of one block.** While a block is being applied, state is refused (`-32002`) rather
  than answered half-way; applying takes a few milliseconds. Before the first block is applied: the block the ring
  brought the snapshot to (or the snapshot's own block, as the ring told it), if every contract is the snapshot's;
  otherwise refused until the first block.

Not yet behind the door: `eth_getProof` (the storage half is ready, the account half needs the trie nodes on the
watched accounts' ways kept), `eth_call`, logs, sending transactions.

## The ring (`--ring PATH`)

Every change, as it is applied: a shared-memory ring in cochain's own format (one writer, any number of readers,
each at its own pace; `shard_base::ring::Reader`, or cochain's `cochain_core::ring::Reader` -- the same code). The
records (`shard_base::rec::shard`), little endian:

```text
BLOCK   (32) 168  chain u64 | number u64 | time u64 | hash [32] | parent [32] | state_root [32] | flags u32
                  | changed u32 | base_number u64 | base_hash [32]
ACCOUNT (33) 132  number u64 | address [20] | nonce u64 | balance [32] | storage_root [32] | code_hash [32]
SLOT    (34)  92  number u64 | address [20] | key [32] | value [32]
HELD    (35)  68  number u64 | address [20] | slots u64 | storage_root [32]
CODE    (36) 28+  number u64 | address [20] | code (the rest)
START   (37) 48+  number u64 | hash [32] | chain u64 | address [20] x n
```

* **A block's records come BEFORE its BLOCK record**, each with the block's number: who reads a BLOCK record has
  read everything that block changed in what is held. `changed` is how many ACCOUNT records it has; a SLOT or CODE
  record has its contract's ACCOUNT record in the same block.
* **`base_number`, `base_hash`: the state the block's records start from** -- the block before it on the ring, or
  (after a start) the state the node started from. A reader whose state is that block applies the records; one
  whose state is another asks the door again. This is the rule that keeps a reader true across gaps, restarts and
  blocks the chain took back.
* **SLOT `key` is the slot as the chain keys it: Keccak-256 of its number** (32 bytes, big endian). A reader hashes
  the slots it cares for once and matches on (address, key). `value` zero: the slot holds nothing.
* **Values are what holds AFTER the block, never differences.**
* BLOCK `flags` bit 0: the block was learned from the consensus layer's gossip. Bit 1: it is NOT the child of its
  base -- blocks between were not followed, or the chain turned. What is held is this block's all the same: the
  SLOT records before it say every slot that differs from the base.
* ACCOUNT: a held contract's account after the block (its storage root is the root the block's slots bring it to);
  CODE: its code changed (the ACCOUNT record names the new code's hash).
* HELD: **the ring does not carry the contract at this block** -- nothing else of it is in the block. A reader
  forgets what it holds of it and asks the door. Said for a contract the node took whole from the network (with
  its first block), and for the largest contracts of a block whose records would pass an eighth of the ring.
* START: a writer began, at the state of block `number`, holding the contracts it names. Records after the last
  BLOCK and before it are of a block never finished: dropped. A contract a reader holds and the writer does not
  name is not carried from there on: forgotten (the door, if it is watched again later).
* **One node writes a ring** (`PATH.lock` is held while it runs). At a start the node sets a ring aside
  (`PATH.set-aside`) that is another chain's, of another size, or whose history does not hold, and begins a new
  one at the path: **a reader that has read nothing for a few seconds checks whether the path is still the file it
  opened (its inode), and opens the new one** (`evm-shard tail` does).
* Reading: open the ring, ask the door for the block it answers for (`eth_getBlockByNumber`: number and hash) and
  the slots wanted, then apply each BLOCK whose base is the state held -- from the first whose base is the door's
  block -- with the records read since the BLOCK or START before it. A block whose base is another, a ring run
  over, a HELD contract wanted, a ring set aside: the door again. `evm-shard check-swaps` reads it this way.
* `evm-shard tail --ring PATH --slots` prints it; `evm-shard replay --snapshot FILE --ring PATH` brings a snapshot
  forward by it and checks every root.

### Reading a pool from it

| | slot | holds |
|---|---|---|
| Uniswap v3 pool (its own contract) | 0 | sqrtPriceX96 (low 160 bits), then the tick (24 bits, signed) |
| | 1, 2 | the fees ever earned by a unit of in-range liquidity, token 0 and 1 (X128) |
| | 4 | the liquidity in range |
| Uniswap v4 pool (inside the PoolManager) | `s = keccak(id, 6)` | sqrtPriceX96, tick, then the fees' settings |
| | `s+1`, `s+2` | the fees ever earned by a unit of liquidity |
| | `s+3` | the liquidity in range |

The key on the ring is `keccak(slot)`: for a v3 pool `keccak(0)`, `keccak(4)`; for a v4 pool `keccak(s)`,
`keccak(s+3)`. `evm-shard pools` finds the pools and their ids; `data/pools-ethereum.txt` is the list as found.

## The status (`--status FILE`, `shard_status`)

One line of JSON, rewritten every block: `chain`, `head`, `hash`, `state_root`, `head_time`; `contracts`, `slots`;
`blocks_followed`; `blocks_between` (blocks passed over between two followed ones: a gap is walked over, not lost);
`gossiped_never_held` (blocks the gossip named and no node came to hold); `walked_again` (a walk that came out with
another root than the chain's and was done again: should stay 0); `last_block_ms`, `last_block_bytes`; `by` (trie
nodes, or access lists); `heads` (gossip, or the serving node); `sessions` (each: `node`, `client`, `eth`, `snap`,
`lists`, `rtt_ms`, `wins` -- questions it answered first --, `secs`); `sessions_taken`, `sessions_let_go` (slow
ones culled, and ones whose answer did not check); `snapshot_block`; `build`; `started`, `at`.

## Sessions

The node keeps `--sessions` (3) sessions with serving nodes. Each question goes to the two nearest that are not
busy, and the first answer that checks against the block's roots is taken; every sixteenth question goes to all, so
that a node grown nearer is found. A node whose answer does not check is let go, and the slowest is let go now and
then for another. The nodes that let it in are remembered (`--remember`, the newest 32) and knocked at first; the
nodes the DNS list named (`--known`, the newest 3,000) next, so that a start does not wait for a walk of the list.

## The snapshot (`--snapshot FILE`)

The whole held state as of one block, written every `--snapshot-every` seconds (600) -- and at a stop when there is
no ring: `crates/cli/src/store.rs` says the format. It ends in its own hash; a file cut short is not read. A node
started from it brings it forward by its ring, then walks from the chain's head down to what changed since,
however old it is. (On a chain followed by access lists the lists between are not asked for yet: contracts that
changed since the file are taken whole again.)

## What it proves, and what it takes on trust

Every account, slot and code it holds is proved against the state root of the block it says it holds. The state
root itself is taken from the consensus layer's gossip (`--heads`) or from the serving node, and is not yet checked
against the validators' signatures: README, "What is proved". A reader that needs more than that should wait a
block or two before acting on a value, as it would with any node's head.

## What it costs (mainnet, 372 contracts: 371 Uniswap v3 pools and the v4 PoolManager)

2.49 million slots; 619 MB resident as a service (656 MB at the most); six threads; taken whole in 15 s from a near
node; a block applied a median 172 ms after it is gossiped with a near node (1.2 s at the 90th percentile; 3-4 s
with one a quarter of a second away: a block is some fourteen round trips); 180-360 KB a block from the network; a
snapshot of 140 MB, written in 1.4-1.7 s and read in 3.6-4.4 s.
