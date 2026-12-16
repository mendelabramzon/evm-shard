# Using evm-shard

evm-shard is a process that holds a part of an EVM chain's state -- the contracts it is told to watch, whole -- keeps
that part true block after block, and gives it to whoever asks. This is what it gives, and how to take it. cochain
is its first user; nothing here is cochain's alone.

```sh
evm-shard run --network 1 --tree all.mainnet.ethdisco.net --snap 1 --peers peers.txt --remember peers.txt \
    --contracts pools.txt --heads /dev/shm/cochain/beacon.ring \
    --ring eth.ring --ring-mb 64 --status eth.status --snapshot eth.snap --rpc 127.0.0.1:8547
```

It stops when told to (SIGTERM, SIGINT): the state is written to the snapshot, and the next start reads it.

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
* **What is answered is all of one block.** While a block is being applied, and before the first one is, state is
  refused (`-32002`) rather than answered half-way. Applying takes a few milliseconds.

Not yet behind the door: `eth_getProof` (the storage half is ready, the account half needs the trie nodes on the
watched accounts' ways kept), `eth_call`, logs, sending transactions.

## The ring (`--ring PATH`)

Every change, as it is applied: a shared-memory ring in cochain's own format (one writer, any number of readers,
each at its own pace; `shard_base::ring::Reader`, or cochain's `cochain_core::ring::Reader` -- the same code). The
records (`shard_base::rec::shard`), little endian:

```text
BLOCK   (32) 128  chain u64 | number u64 | time u64 | hash [32] | parent [32] | state_root [32] | flags u32 | changed u32
ACCOUNT (33) 132  number u64 | address [20] | nonce u64 | balance [32] | storage_root [32] | code_hash [32]
SLOT    (34)  92  number u64 | address [20] | key [32] | value [32]
HELD    (35)  68  number u64 | address [20] | slots u64 | storage_root [32]
```

* **A block's ACCOUNT and SLOT records come BEFORE its BLOCK record.** Who reads a BLOCK record has read everything
  that block changed in what is held; `changed` says in how many contracts.
* **SLOT `key` is the slot as the chain keys it: Keccak-256 of its number** (32 bytes, big endian). A reader hashes
  the slots it cares for once and matches on (address, key). `value` zero: the slot holds nothing.
* **Values are what holds AFTER the block, never differences.** So a reader that missed records, or a block the
  chain took back, is put right by the next record of the same slot.
* BLOCK `flags` bit 0: the block was learned from the consensus layer's gossip. Bit 1: it is NOT the child of the
  block before it on the ring -- blocks between were not followed, or the chain turned. What is held is this block's
  all the same: the SLOT records before it say every slot that differs from what was held.
* HELD: the contract is held whole as of that block. Its slots are not on the ring. A reader that starts asks the
  door for the slots it cares for and then applies the ring from the door's block number on (a SLOT record whose
  `number` is not above the block the door answered for is already in the answer).
* `evm-shard tail --ring PATH --slots` prints it.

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

One line of JSON, rewritten every block: `head`, `hash`, `state_root`, `head_time`; `contracts`, `slots`;
`blocks_followed`; `blocks_between` (blocks passed over between two followed ones: a gap is walked over, not lost);
`gossiped_never_held` (blocks the gossip named and no node came to hold); `walked_again` (a walk that came out with
another root than the chain's and was done again: should stay 0); `last_block_ms`, `last_block_bytes`; `by` (trie
nodes, or access lists); `heads` (gossip, or the serving node); `node`; `snapshot_block`; `started`, `at`.

## The snapshot (`--snapshot FILE`)

The whole held state as of one block, written every `--snapshot-every` seconds (600) and at a stop:
`crates/cli/src/store.rs` says the format. It ends in its own hash; a file cut short is not read. A node started
from it does not ask the network for what it holds: it walks from the chain's head down to what changed since,
however old the file is. (On a chain followed by access lists the lists between are not asked for yet: contracts
that changed since the file are taken whole again.)

## What it proves, and what it takes on trust

Every account, slot and code it holds is proved against the state root of the block it says it holds. The state
root itself is taken from the consensus layer's gossip (`--heads`) or from the serving node, and is not yet checked
against the validators' signatures: README, "What is proved". A reader that needs more than that should wait a
block or two before acting on a value, as it would with any node's head.

## What it costs (mainnet, 372 contracts: 371 Uniswap v3 pools and the v4 PoolManager)

2.49 million slots; 590 MB of memory; taken whole in 15 s from a near node; a block applied a median 172 ms after
it is gossiped with a near node (1.2 s at the 90th percentile) (3-4 s with one a quarter of a second away: a block is some fourteen round trips);
180-360 KB a block from the network; a snapshot of 140 MB, written in 2.5 s. Started again from the snapshot
fourteen blocks later it asked for 1.6 MB -- what had changed -- and nothing else.
