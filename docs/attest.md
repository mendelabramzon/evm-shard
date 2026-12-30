# Which of Ethereum's newest blocks its validators signed

A block hash is worth what its signatures are worth. `evm-shard run` takes the newest block from the consensus layer's
gossip at the moment it arrives, and proves every slot against that block's state root; but that the block is the
chain's is, without this, the gossip's word. `crates/beacon` and `evm-shard attest` check it, with one thing held on trust: the
root of one final beacon block, no older than two weeks. And with `--attest` the node passes over a gossiped block that the
validator whose turn it was did not sign.

```sh
evm-shard attest --heads /dev/shm/cochain/beacon.ring --trust-file trust     # a line a slot
evm-shard run .. --attest --trust-file /var/lib/evm-shard/trust              # in the node; `shard_attested` at its door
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

## What the node does with it (`run --attest`)

* **A gossiped block that is proved not to be by the validator whose turn it was is not followed.** Whose turn each slot is, and
  that one's key, are known here minutes before the slot begins, so a block is held to them the moment it is heard. One that names
  another validator, or whose signature is not his, is as if it had not been heard: it is no sign that the gossip
  speaks, and after the fork no builder's envelope is taken for its bid. The log says it once in the time of a slot, and `proposers`
  in the status counts: `signed`, `refused`, `not_known`.
* **The slot it names has to be of the time it was heard at.** One that had not begun then (half a second is allowed), or that began
  more than four slots before, is not followed either, whoever signed it. Whose turn such a slot is may not be known here, or not any
  more: a block could name one for just that.
* **It does not hold a block up.** To hash a block and check its signature is some milliseconds of work (`check_ms`). It is done while
  the nodes are asked for the block, which takes longer: they have to run it first. How long blocks waited for it after all is
  `waited_ms`. For an hour after a false block the check comes first, so that no number of them has the nodes asked after blocks
  that nobody has; a block then waits as long as the check takes. After the fork it is done when the bid comes, a second
  or more before the execution block.
* **What it is worth.** Before, anybody who reached the listener could have the node ask after a block that nobody has, for up to eight
  seconds, while the true one waited; and with a serving node of his own he could have it follow one. Now he needs the key of a
  validator whose turn it is, or was in the last four slots, who loses his stake if he signs two blocks.
* **It waits for nothing.** Where the turns or the key are not known (yet), the block is followed as without the switch, and counted
  as `not_known`: that is so for the first moments after a start, and for as long as `--proofs` gives nothing. The rungs
  above are not waited for either: the newest state is served at once, and `shard_attested` says how far the blocks have
  come. Whoever trades on a block decides which rung they need.
* **If the turns themselves were wrong**, as after a chain that turned back over the beginning of an epoch, the votes say so: once two
  thirds of the committee sign a block of another validator than the one whose turn it should have been, the turns are forgotten and
  asked again. And if of all that is heard nothing may be followed for 36 seconds, the serving nodes' headers are followed, as when
  the gossip is silent.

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
  and looked at when two thirds have voted for it. A block that says it has more than 16,384 transactions is not read: no
  block's gas pays for so many, and to hash them would take long.
* **The root to begin from**: `--trust-file` if it is there (each final block's root is written to it, so a restart needs
  nobody); else `--trust 0xROOT`; else, on mainnet, what four of five public checkpoint servers call final. A root older
  than two weeks is refused: validators who have left since could sign another history for nothing. So is the one in the file, if
  no run has written to it for so long. Then a fresh `--trust 0xROOT` beside the file is taken; or take the file away, and (on
  mainnet) those servers are asked. Until then `run` tries again every minute, says so in the log, and does not know whose a
  block is (`not_known`); `attest` and `part --attested` end at the start.

## What it is not

* **What is not gossip is not held to this.** While the listener is silent the serving nodes' headers are followed, and those are
  their word alone. Two things tell it: `heads` in the status is `node (the gossip silent)`, and `proposed` and `attested` in
  `shard_attested` stand still. (`final` goes on: beacon nodes are asked for that.)
* A proposer can sign two blocks for one slot. Both are his, so either may be followed; the next block says which the chain kept, and the
  log says that there were two. That he may lose his stake for it is what holds him back, nothing here.
* After the fork, who sent an envelope is not looked at: it is taken only for the block that a rightly signed bid names, by its hash.
  Whether that builder's own signature is on it is not checked.
* **A fork that this program does not know** changes the name under which validators sign, and then no signature is right to it: every
  block is refused until the turns it knows are over, 13 minutes at the most, and the nodes' headers are followed meanwhile. After
  that the blocks are followed as without `--attest`. (Both names of Glamsterdam are tried for every block: should the fork come
  sooner or later than the time written here, nothing is refused for it.)
* Whose turns the slots are is not kept on disk: after a start it is asked again.
* When a block was heard is told by the clock of the listener's machine. One that is slow by more than a second or two has true
  blocks refused as too early, and after 36 seconds of that the nodes' headers are followed.
* A light client believes two thirds of a committee, not that every rule was kept. `docs/research/2026-12-22/heads.md` says what
  that has been worth so far.

## Measured

2026-12-24, whose a gossiped block is:

* **On mainnet** (`run --attest --calls --send`, two pools, eight minutes, on a machine of two small processors to which the
  listener's blocks were passed on): 35 blocks followed, the first before the turns were known, 34 signed by their proposers. To hash a
  block and check its signature took 5 ms in the median and 9 at the 90th percentile; for six minutes nobody lied, and nine in ten
  blocks waited less than a millisecond for it. In the last two minutes three false copies went before every block (another
  signature, another validator's name, another execution block): 30, all refused, one line a slot. The ten blocks behind them, now
  looked at first, were followed in 132 ms in the median; the 22 before, with the same nodes, in 128.
* **On mainnet again, once the slot was held to the time** (that night, three runs of eight minutes on the same small machine): 118
  blocks followed, six before the turns were known, 112 signed by their proposers. Before 79 of them came four false copies each, of
  the kind that had got by until then: signed by nobody, with another state root and execution block, and naming the slot 64 later, the
  next, the one 40 before, or the block's own. All 316 were refused. (Until then one that named a slot 64 later had the nodes asked
  after it for eight seconds, while the true block waited.) From being heard to being applied a block took 400, 370 and 630 ms in
  the median behind them, and 380, 310 and 520 in the few minutes before; of that it waited 4 to 7 ms for the check.
* **On the listener's machine**, beside the live services (five and a half minutes, 89 blocks): from the moment the turns were
  known all of them, 27, were signed by their proposers. There the same work takes 22 ms in the median and 71 at the 90th
  percentile: the processor is busy, and has no instructions for SHA-256. (It took 60 before a block's transactions were hashed eight
  at a time.) That is why it is done while the nodes are asked, and not before.
* **On Hoodi, after Glamsterdam** (eight minutes; blocks and envelopes polled from a beacon node): 42 blocks followed from their
  envelopes, two before the turns were known, 40 signed by their proposers; of 63 false copies, three before each of 21 blocks, all
  were refused. The check took 4 ms in the median and held no block up: the bid is there before its envelope.
* From a start until the turns and the keys were proved: 8 and 18 seconds on the listener's machine, some 25 on Hoodi, a minute in the
  first trial above. The public node that cuts the proofs answers one question every few seconds.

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
