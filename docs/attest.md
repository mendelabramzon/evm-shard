# Which of Ethereum's newest blocks its validators signed

A block hash is worth what its signatures are worth. `evm-shard run` takes the newest block from the consensus layer's
gossip at the moment it arrives, and proves every slot against that block's state root; but that the block is the
chain's was, until now, the gossip's word. `crates/beacon` and `evm-shard attest` check it, with one thing held on trust: the
root of one final beacon block, no older than two weeks.

```sh
evm-shard attest --heads /dev/shm/cochain/beacon.ring --trust-file trust     # a line a slot
evm-shard run .. --attest --trust-file /var/lib/evm-shard/trust              # beside the node; `shard_attested` at its door
evm-shard part --chain arbitrum .. --ethereum https://any-rpc --attested     # the sequencer's key, proved on Ethereum
```

## What a block climbs

| | says | when | what it is worth |
|---|---|---|---|
| heard | a peer sent it | 1.4-4.3 s into its slot (half by 2.3) | nothing by itself |
| **proposed** | the validator whose turn it was signed it | at the same moment | that validator loses its stake if it signs two |
| **attested** | 342 or more of the 512 of the sync committee signed its root | 8.1-10.1 s into the slot (half by 8.3, nine in ten by 9.2) | two thirds of 512 drawn from all validators; no stake is lost for a false vote |
| **final** | the chain cannot leave it without a third of all stake being lost | 13-19 minutes | Ethereum's own finality |

* **Whose turn it was** is a list in the chain's state (`proposer_lookahead`), and so is every validator's key. Once an
  epoch both are asked of a beacon node with a proof, and held to the state root of a block that was attested here: 0.7
  KB for the turns of an epoch, 1.6 KB a key.
* **The votes** come by gossip (`sync_committee_contribution_and_proof`, which cochain's listener takes already), in four
  groups of 128. Each sum is checked alone and counts for the members it names. Where the votes were missed, the next block
  carries them, some four seconds later.
* **The block itself** is hashed whole here, so its execution block (number, hash, state root) is the one that was signed for.
* **From Glamsterdam on** (mainnet 2027-01-26 14:40:23 UTC) a beacon block only bids for its execution block: who votes for it
  vouches for the execution block BEFORE it. That is what `attested` then names, with the bid beside it. Tried on Hoodi,
  which has had that fork since 2026-12-15.

## What is asked of whom

Nothing here is believed; everything is checked against the root that is trusted.

* **The ring** (`--heads`): blocks and votes. Read only.
* **Beacon nodes** (`--beacon URL`, several; for mainnet two public ones are known): the committee at the start and every 27
  hours, the final block once an epoch. Each is asked in turn until one gives what is right; one that gave what is wrong,
  or a final block or a committee no newer than what is held, is not the first to be asked the next time.
* **A node that cuts proofs** (`--proofs URL`; Lodestar's route `/eth/v0/beacon/proof/state/`; for mainnet a public one is
  known and asked, also where `--beacon` names others): the turns and the keys. Without it blocks are attested and final all
  the same, and `proposed` stays unknown: that is said once, at the start.
* **How much is checked**: anybody can send false votes and blocks, and a check costs a millisecond or two. At most 100 a
  second go to votes for blocks that were heard, 20 to other votes and 40 to blocks. What is over is not looked at; where
  votes were missed for it the next block still carries them, and a block so passed over is kept, some thousand of a slot,
  and looked at when two thirds have voted for it.
* **The root to begin from**: `--trust-file` if it is there (each final block's root is written to it, so a restart needs
  nobody); else `--trust 0xROOT`; else, on mainnet, what four of five public checkpoint servers call final. A root older
  than two weeks is refused: validators who have left since could sign another history for nothing.

## What it is not

* `run` does not wait for any of this, and does not refuse a block that lacks it: the newest state is served at once, as
  before, and `shard_attested` says how far the blocks have come. Whoever trades on a block decides which rung they need.
* A light client believes two thirds of a committee, not that every rule was kept. `docs/research/2026-12-22/heads.md` says what
  that has been worth so far.

## Measured

2026-12-23, on the box, the program beside the live services and reading the listener's ring:

* **Mainnet, seven minutes, 73 blocks**: every one attested by its own slot's votes, none only by the next block's; 363 to 465
  votes were in at the moment two thirds were reached. From the moment the turns were known, every block (31 of 31) was
  signed by its proposer. The final block was proved. 1.5% of one processor; 1.5 MB of memory beside the mapped ring.
* **Hoodi, four minutes, after the Glamsterdam fork**: blocks polled from a beacon node, no gossip and so no votes: each
  attested by the votes in the block after it, 13-16 s into its slot (477-479 of 512), and signed by its proposer once
  the turns were known.
* **`run --attest`**, one pool of 162,217 slots, three minutes. The first 2.3 of them went in finding a node with room for a
  stranger (1,439 knocked at), so only three blocks were followed: the last served 1.7 s after its time and attested at
  9.0 s. `shard_attested` answered from the moment the door opened.
* **`part --attested`** on Arbitrum One and Robinhood: the sequencer's key proved from an Ethereum block of the last minute, by
  way of a free JSON-RPC, before the first view.
* Public servers disagree for a minute or two once an epoch, as each learns of the new final block; the program asks again
  every 15 seconds, up to twelve times. `--trust-file` spares a restart that.
