# A part of a chain from its own peers and nobody else: Polygon PoS (`evm-shard run --network 137`) and BNB Smart Chain (`--network 56`)

On Ethereum `evm-shard run` takes contracts from the chain's peers, but which block is the newest it hears from a
listener of the consensus layer that runs beside it. On Polygon PoS and BNB Smart Chain the peers say that as well: each
node passes a new block on to the others. So there the whole node is one process that joins the chain's own network. It
finds the nodes, hears the blocks, takes the contracts whole, proves every slot, and answers. No full node, no key, no disk
but for a snapshot, and no JSON-RPC that it leans on.

```sh
evm-shard run --network 137 --contracts data/pools-polygon.txt --tokens data/tokens-polygon.txt \
    --peers peers.txt --remember peers.txt --known known.txt --trust-file heimdall.txt \
    --ring polygon.ring --ring-mb 32 --status polygon.status --snapshot polygon.snap --rpc 127.0.0.1:8561

evm-shard run --network 56 --contracts data/pools-bsc.txt --tokens data/tokens-bsc.txt \
    --peers peers.txt --remember peers.txt --known known.txt --trust-file parlia.txt \
    --ring bsc.ring --ring-mb 32 --status bsc.status --snapshot bsc.snap --rpc 127.0.0.1:8562
```

What it gives is what it gives on Ethereum: `docs/interface.md` says it for the door, the ring, the status and the
snapshot (`--calls` and `--send` are not to be had here: below, under limits). What differs is told here.

`deploy/peers-polygon.args` and `deploy/peers-bsc.args` have the flags for a service (`evm-shard-peers@polygon`,
`evm-shard-peers@bsc`). `tools/box.sh peers-unit polygon bsc` puts both in place, enabled and not started, once a binary is there
(`tools/box.sh install REV`); `tools/box.sh svc start polygon` starts one (or stop, restart). The doors are 127.0.0.1:8561 and, of
`bsc`, 8562. Ring and status are in `/dev/shm/evm-shard-peers/`, and what the next start goes on from is in
`/var/lib/evm-shard-peers/NAME/`. Each has 1,500 MB of memory at the most.

| | Polygon PoS (137) | BNB Smart Chain (56) |
|---|---|---|
| a block comes every | 1.5 s | 0.45 s |
| its nodes have the state of | the last 128 blocks: 3.2 minutes | the last 128 blocks: 58 s |
| a block is made by | one producer, for 6,400 blocks | 21 validators by turns, eight blocks each |
| which blocks are final is said by | Heimdall, a second chain | the blocks that come after: the validators' votes stand in their headers |
| a block is final after | 6 s | 0.9 s |
| who is asked besides the chain's peers | Heimdall's public nodes, every six seconds, each answer with its proof | nobody; public JSON-RPCs once, for a hash to begin with, if none is given |

## What is proved, and what is taken on trust

A block climbs three rungs, which differ by chain. Every one of them is told (`shard_attested`, below).

**What is followed** is the highest block that is named, sealed, and built on the last final one: every header between
the two was heard, and each names the one before it by its hash. Every slot is proved against that block's state root,
by the Merkle proofs of `snap/1` when a contract is taken and by the trie's nodes, each by its hash, from then on. So a
wrong value can come only with a wrong block.

A seal alone is not enough: whoever may make blocks can seal any number of them on parents that he made up, and it costs him
nothing. So a header that is missing between is asked for by its hash. Only if no block that is built on the final one was heard
of for a while (30 seconds on Polygon, 10 on BNB Smart Chain), or at a start none at all yet, is one followed whose way down is
not known. The block that is held is left if the final one turns out not to be among its forebears, because a newer block became
final; or if nobody gives what it is built on while others come that are linked. Then the highest block that is built on the
final one is gone to, be it higher or lower: a walk goes from any state to any other.

Whoever acts on a value decides which rung it needs, as with any node's head: the door serves the newest at once.

### Polygon PoS

One thing does not come from Polygon's peers: **whose turn it is to make blocks, and which blocks are final**. That is
kept by Polygon's second chain, Heimdall. It is fetched over HTTPS from public nodes of Heimdall's, each answer with its
proof: nothing false that such a node says is believed. It can keep silent, or say what was true a while ago; then the
next one is asked.

| | says | when (median) | what it is worth |
|---|---|---|---|
| **named** | two of the nodes listened to named this block | 0.2 to 0.4 s after its time | that it is going round. Two strangers' word, who may be one |
| **sealed** | the producer whose turn it is signed the header | at the same moment | the word of that one producer. It could seal two blocks at one height, or one whose state is wrong, and no rule read here takes its stake for that |
| **final** | Heimdall's state has a milestone that ends with this block or a later one: two thirds of the stake voted for its hash | 6 s after its time, five blocks behind the newest | what Polygon calls final: its own nodes never go back behind it. But Heimdall (0.14.4) takes no stake for a false vote either |

What is held on trust:

1. **One header of Heimdall's**, `--trust HEIGHT:0xHASH`. Everything that Heimdall says is proved from it on. Without
   the flag the node begins with a header that two public servers of two houses (Polygon's own and Allnodes') name
   alike, and says so: in the log, and as `trusted_by` at the door. To give your own, take one from a source you trust,
   not older than 18 hours; it is `block_id.hash` of `/commit?height=N` on any CometBFT RPC of Heimdall's.
2. **Two thirds of Polygon's stake.** In December 2026 ten validators of 99 have that much between them.
3. **The one producer** whose turn it is, for the six seconds until its blocks are final.
4. **This machine's clock.** A header of Heimdall's that is older than 18 hours is not gone on from: a validator that
   left gets its stake back 80 checkpoints later, about 21 hours, and could sign anything after that at no cost. A block
   that is more than 30 seconds ahead of the clock waits.

**Why Heimdall, and how it is proved.** Until the upgrade called Rio the producers were in a contract of the chain itself
(`0x..1000`). It is no longer written to: the last turn it knows ended with block 77,421,055, on 2025-10-08. So the state
that this node could prove by itself does not say whose turn it is, and Heimdall's has to be asked.

`crates/polygon` is a light client of Heimdall, some 700 lines. From the trusted header on it takes any later one that
more than two thirds of the validators' stake signed (99 validators, secp256k1). A header's `app_hash` is the root of
everything Heimdall keeps, so the spans (who makes which 6,400 blocks) and the milestones (the last final block) are
read from its state with a proof each. About 12 KB every six seconds; sooner when a block is sealed by somebody whose
turn it is not as far as is known, for a turn is taken over when a producer fails.

A milestone is agreed on by votes that 99 validators attach to a block of Heimdall's. They could be fetched and counted
here. The state under a signed header says the same with one proof, so that is what is read.

`--trust-file FILE` keeps the last header that was proved, and with which one it all began. A restart within 18 hours
goes on from there and asks nobody whom to trust. If `--trust` is given too, the file counts only if it began with that
very header.

**If Heimdall's nodes keep silent.** The next span is known soon after one began, so blocks are followed for another 2.7 to
5 hours. Which are final is not known meanwhile: `final` stands still, and `heimdall.trouble` says why. After that nobody
knows whose turn it is and nothing is followed; the log and the status say so. `--heimdall URL` (once or more) names other
nodes. Any CometBFT RPC of Heimdall's will do.

### BNB Smart Chain

Everything stands in the headers that the chain's own nodes hand round.

| | says | when (median) | what it is worth |
|---|---|---|---|
| **sealed** | the validator whose turn it is signed the header; or another of them, who says that he stands in | known 0.14 s after its time | that one validator's word. Two blocks of his at one height *on the same parent* cost him 200 BNB and his place for 30 days, if somebody shows them to the chain within a day. That binds the one whose turn it is. Blocks on different parents cost him nothing, and one that the others do not take earns him nothing |
| **justified** | the next header has the votes of two thirds of the validators for this one | 0.45 s later | at least 14 of 21 have run it and voted for it |
| **final** | the block after it is justified too | 0.9 s later | what the chain calls final: its nodes never go back behind it. But a false vote costs nothing today: the chain has a rule for it, and it is switched off (`enableMaliciousVoteSlash` of the contract `0x..1001`, read on 2026-12-24) |

What is held on trust:

1. **The hash of one header.** The chain names its validators in every thousandth block, the first of an epoch: every
   seven and a half minutes. One such header is trusted; the next epoch's is taken when it is final by the votes of the
   validators known before it, and so on (`crates/bsc`, some 400 lines). `--trust 0xHASH` is the hash of an epoch's first
   block (a number that 1,000 divides), not older than a day, from a source you trust: any explorer or node of your own
   shows it. Without the flag five public JSON-RPCs, each of another house, are asked for that hash, and at least three
   have to say it, and none another; the log and `trusted_by` at the door say so. The header itself is given by a peer.
2. **Fourteen of the twenty-one validators.** Nothing is seen here of who is behind them.
3. **The one validator** whose block it is, until the next one is final, about a second later. It can be any of the
   twenty-one: one who stands in for another is to wait a while, and not to have sealed just before. The chain's nodes see
   to that before they vote; here it is not looked at. So one of them, with a node of his own, could seal a few blocks in a
   row on the last final one. If they are higher than the chain's own they are followed, until the next block is final and
   they are not built on it. He could begin again on that one. What must not be his alone to say is to be read of a block
   that is final.
4. **This machine's clock.** A header that is older than a day is not gone on from. For so long the chain takes a proof
   that somebody sealed two blocks on one parent. That covers little: of a second history that fourteen of them signed
   it would be the first block alone. But the older a header is, the more of those whom it names have left the chain and
   have nothing to lose there. A block whose time is more than ten seconds ahead of the clock waits.

`--trust-file FILE` keeps the last epoch whose validators judge already. A restart within a day goes on from there and
asks nobody whom to trust: any node gives the headers of the epochs since. If `--trust` is given too, the file counts
only if it began with that very block. If nothing was final for a day (the machine slept), the beginning is looked for anew.

As a rule it is the third header of an epoch that has the votes by which the first is final, and the validators in it
known. Later votes do as well, as long as it is the validators of the epoch before who give them: for its first 88 blocks.
If none of those became final (forty seconds; not seen), nobody could prove from the old validators who the new ones are.
Then the beginning is looked for anew, by the public JSON-RPCs' word, once three nodes have shown that it is so: by all the
headers from the epoch's first one to the one after the last that the old validators judge, in a row, sealed by more than half of
them. (Nobody makes such a run without their keys, nor takes the votes out of one, for the seal covers them. Whoever shows less is
taken for a node that lacks them.) A hash given with `--trust` is not dropped for that: the log and `validators.trouble` say that a
later one is needed.

The votes also go round by themselves, before the next block has them (`bsc/1`). They are not listened to: to offer that
protocol moves the numbers of all other messages, for a rung that comes 0.45 seconds later anyway.

## How its nodes are found

**Polygon PoS:**

* **The DNS list** (`pos.polygon-peers.io`, 304 nodes). Its records are old: they still name the fork before the last.
  The nodes behind them are not, so they are knocked at whatever their record says. The bootnodes in Bor's source answer
  nothing.
* **A walk of the discovery** (discv4, `--walk` 60 seconds) from there. That network is shared by many chains: each node
  named is asked for its record, and only those with Polygon's current fork id (`f97dd23d`) that serve state are kept. A
  walk of a minute finds some 1,700 to 2,000. They are knocked at after the list's, since most are not to be reached: of
  220 tried, 193 did not take the connection.
* One in ten of the list's nodes lets a stranger in, and half of these serve state.

**BNB Smart Chain** has no list that is kept up. The discovery is walked from the six bootnodes in the source of its
client, for three minutes: of 15,520 nodes named 12,189 gave a record, and 162 of these are at the chain's current fork
(`23d35e07`) and serve state. (Those that run reth-bsc do not.) The ones that can be reached are written to `--known`, and
the next start knocks at them without waiting for a walk. Nine in ten are full: 292 of 319 knocks in ten minutes, and 18 let
this side in.

**Both:**

* **The nodes that it followed before** (`--peers`, `--remember`) come first. A node is written there once a block that it
  named is final (or held, as long as none is known to be final): that it lets this side in is no sign that it is of this
  chain.
* While a session is looked for the discovery is walked again every half hour, and every node of it may be knocked at anew.
* A node is taken only if it is at the current fork, serves `snap/1`, gives the header of its own head, and that head is
  less than a minute old on Polygon, 20 seconds on BNB Smart Chain: some that answer are months behind. One that was full is
  knocked at again after 45 seconds; a node that sees the same address sooner than that closes without a word. If several
  let this side in at the same moment one is taken; the others are kept for five seconds, in case another is wanted, and left.
  (These are knocked at again as those that were full are.)
* A session is ended whose node is so far (a minute, 20 seconds) behind the final block, or has named no newer block for as long
  while a newer one is held here. All of them are, for others, if
  none named a block to follow for as long, or for half as long if there is known to be a newer final block. One that is
  silent altogether is asked for a sign of life after 25 seconds, and ended if none comes.

After the chain's next fork the id has to be told until it is written into `crates/cli/src/chains.rs`: `--fork-id
0x........`. If a fork changes what a header holds, or how it is voted for, the program has to be changed too: on BNB Smart
Chain a header with other fields than today's is refused.

## Which block is followed

Every session listens. A node sends a new block whole to a few of its peers before it has run it, and names it by its
hash to the rest once it has. All sessions write on one board: which block, named by whom, since when. The first two who
name one are asked for its header; if it does not come within a quarter of a second, the next who named it.

A block is followed once `--named` sessions named it, its seal is that of somebody who may make it, and it is linked to the last
final one. On BNB Smart Chain the newest of these is gone to each time, and those between are passed over. On Polygon one
follows after the other as long as the node is no more than two behind; further behind it goes on to the newest at once. The
chain may turn at any time: a higher block on another branch of the final one's is followed as any other. A block whose number
the chain cannot have come to since the last final one is not followed, whoever sealed it.

`--named` is 2 on Polygon, where the seal is all that a block brings with it. On BNB Smart Chain it is 1: a block there has
the votes of two thirds of the validators for the one before it. A block is refused there that was sealed by nobody of its
epoch's validators, or that has votes which are not theirs.

What a session may take of the board is its share: 64 blocks that do not stand (yet) or are not linked to the final one,
whoever else named them, each kept for a minute at the most (18 seconds on BNB Smart Chain). Who names more than that again
and again is let go. So is who sends a header longer than 16 KB: a message has room for one of 16 MB, and the longest real
ones are of 2.3 KB (BNB Smart Chain's, of an epoch's first block). So whoever names blocks that are none fills no memory,
and two of them together keep no others' blocks out.

## Taking and following at this pace

* **Taking.** A node nearby gives 5 to 10 MB a second, so ten pools are there within seconds. A contract that takes
  longer than three quarters of the time for which its nodes have a state (2.4 minutes on Polygon, 43 seconds on BNB Smart
  Chain) is gone on with at the state of a newer block, from where it was; what moved between the two is healed at the end
  by the trie's nodes, and the whole must hash to the account's storage root as ever.
* **Following.** To walk down a trie level by level takes a dozen round trips. Here most of the places are asked for with the
  first two questions: with the first the levels that move with every block, with the second the ways to the watched accounts
  and, in the contracts that change, the slots that are likely to have moved (`crates/cli/src/guess.rs`). A wrong guess costs
  its bytes and nothing else, since a node counts only by the hash that its parent has for it. A block that changes nothing here
  is one round trip, at times two; one that changes a pool is two if all was guessed (half of them). What was not guessed is
  looked for two levels at a time, each node that is needed with those held below it: four round trips, seldom more.
* **Whom to ask.** Each question goes to the two nearest sessions, and the first answer counts. (The portions of a contract that
  is being taken go to the nearest alone, and to all if that one has them not.) A node may be some
  seconds behind the chain, and stay so: what the two nearest have nothing of is asked of all sessions, for as long as it
  is this block that is walked to.
* **Falling behind.** With nodes far away a block can take longer than the next one takes to come, on BNB Smart Chain
  above all. Then one or several are passed over, and one walk brings the changes of all: with the nearest node 163 ms away
  that was one block in fifty, and what was held was never much older than a second.
* **Starting again.** The snapshot, and the ring behind it, are gone on from: what changed since is walked to. If three
  blocks in a row could not be walked to though nodes answered, the contracts that changed are taken whole. (That take stays
  at one block's state, unlike the first one: what does not come while the nodes have it is dropped, and the next blocks
  are walked to again.) A snapshot older than 50,000 blocks (21 hours on Polygon, 6 on BNB Smart Chain) is not gone on
  from: everything is taken anew, which takes seconds.

## At the door and in the status

As on Ethereum, but `heads` is `"peers"`, and `shard_attested` (also `attested` in the status) says how far the blocks
have come. On Polygon:

```json
{"proposed":{"block":99605541,"hash":"0x121e..","named_by":4},
 "final":{"block":99605537,"hash":"0xf9d4..","ours":true},"refused":0,
 "first_after_ms":{"p50":197,"p90":535},"enough_after_ms":{"p50":202,"p90":550},
 "turn":{"span":15811,"by":"0x826a..","from":99605056,"to":99611455},
 "heimdall":{"height":60927374,"time":1798113835,"validators":99},
 "trusted":"60926916:0xe162..","trusted_by":"2 public nodes that agree"}
```

On BNB Smart Chain:

```json
{"proposed":{"block":141242649,"hash":"0x26e1..","named_by":4},
 "final":{"block":141242647,"hash":"0xd71a..","ours":true},"refused":0,
 "first_after_ms":{"p50":131,"p90":197},"enough_after_ms":{"p50":131,"p90":197},
 "turn":{"by":"0x37e9..","from":141242648,"to":141242655},
 "validators":{"epoch":141242000,"number":21},
 "justified":{"block":141242648,"hash":"0xb831..","votes":21,"of":21},
 "trusted":"141241000:0xfafc..","trusted_by":"3 public servers that agree"}
```

* `proposed`: the highest block that is sealed as it should be and built on the final one (as long as there is one such),
  and how many sessions named it. `final`: the last final one; `ours` says whether it is on one chain with the block that is
  held (`null`: a header between them was not heard).
  `justified`: the last one that the validators voted for, and how many of them did.
* `first_after_ms`, `enough_after_ms`: how long after their time blocks were first named, and named by enough. A header's
  time on Polygon is in whole seconds and blocks come every 1.5, so half of them seem half a second later than they are.
  BNB Smart Chain's headers have the milliseconds.
* `turn`: whose blocks these are. `trusted`, `trusted_by`: where the chain of proofs begins, and by whose word.
* `not_yet`: the newest block that does not stand yet, and why. `refused`: blocks that never will. `heimdall.trouble`,
  `validators.trouble`: what is wrong there.
* The log has a line a minute: how many blocks were held in it (those with a line of their own not counted), how long after
  their time, what they changed. A block that is not the child of the one before has a line of its own; with `--verbose` each
  has one.

## Flags of its own

| | |
|---|---|
| `--trust HEIGHT:0xHASH` | Polygon: the header of Heimdall's to begin with |
| `--trust 0xHASH` | BNB Smart Chain: the first block of an epoch to begin with |
| `--trust-file FILE` | the last one that was proved: read at the start; written every minute, or with each epoch |
| `--heimdall URL` | Polygon: a CometBFT RPC of Heimdall's, once or more (else two public ones). One alone needs `--trust`, or a `--trust-file` of the last 18 hours: else nodes on two hosts have to name the same header to begin with |
| `--trust-by URL` | BNB Smart Chain: a JSON-RPC that is asked for the hash to begin with, if there is none; once or more (else five public ones). Three have to agree, or all if there are fewer |
| `--named N` (2; 1 on BNB Smart Chain) | so many sessions name a block before it is followed |
| `--walk SECONDS` (60; 180) | how long the discovery is walked |
| `--fork-id 0x..` | the fork id that the nodes must have (else the one written in the program), once or more |
| `--sessions N` (5; 6) | 3 on Ethereum: each is an ear as well |

`--heads` and `--attest` are Ethereum's and are refused.

## Measured on Polygon PoS

Live on 2026-12-24, on a machine with two small processors, the nodes that let it in 25 to 40 ms away. A block's time is
the one in its header, which has whole seconds only: half of the blocks are half a second younger than it says. The
first column is of two runs: one that began with nothing held, as far as "all held"; and a later one by the program as
it is now, begun from a snapshot.

| | `data/pools-polygon.txt`: eight v3 pools and all of v4 | twelve v3 pools (an earlier build) |
|---|---|---|
| slots | 857,000 | 1,081,000 |
| known at the start | the nodes that had let it in before | nothing |
| first session, after the first knock | 0.9 s | 1.8 s |
| all held, after the first question | 5.9 s | 22 s |
| then followed: blocks | 400 of 400, in ten minutes | 263 of 263, in seven |
| a block's state held, after its time: median, nine in ten, the slowest | 0.49, 0.60, 0.74 s | 0.45, 0.58, 1.03 s |
| a block costs | 40 KB, 201 at the most | 20 KB |
| in all | 85 KB/s in, 1.3 KB/s out | 37 KB/s in, 0.7 KB/s out |
| memory, at its highest | 230 MB | 290 MB |
| processor | 2.9% of one | 2.4% of one |
| compared with two public JSON-RPCs at the same blocks | 9 blocks: 270 words of the pools, 720 slots at random (375 not zero): no difference | 6 blocks: 144 words, 480 slots (395 not zero): no difference |

* Of 399 blocks 212 changed nothing here: 24 ms, one round trip (154) or two (58). 187 changed something: 89 ms (median;
  nine in ten within 119, the slowest 165), two round trips (90), four (77), or three to seven (20).
* A block was known to be final 6.3 s after its time (nine in ten within 7.3, the slowest 8.3): five blocks behind the
  newest that was held. What was held was built on the final block at every look, once a second.
* Started again seven minutes after it was stopped: the snapshot read in 1.9 s, a session 2.0 s after the first knock,
  and what 284 blocks had changed (372 slots of 8 contracts, 720 KB) had in 324 ms.
* The program as it is now, which follows only what is linked to the final block, begun with nothing held, and knowing the
  nodes that had let it in before: a session 1.0 s after the first knock, all 857,000 slots 6.7 s after the first question,
  then 397 of 397 blocks in ten minutes, held 0.48 s after their time (median; nine in ten within 0.62, the slowest 0.76).
  At every look, once a second for nine minutes, the block held was known to be built on the final one. Against two public
  JSON-RPCs, 9 blocks: 270 words, 720 slots at random (375 not zero): no difference.
* **From afar**, the nodes 200 ms away, a hundred minutes of an earlier build that looked for what it had not foreseen a
  level at a time (seven to nine round trips): 4,111 of 4,117 blocks followed. Three times it was more than two blocks
  behind and went on to the newest. A block's state was held 0.85 s after its time (median; nine in ten within 2.1 s,
  the slowest 3.0). A change of turn went by in it, and the first block of the new producer was followed like any other.
  (With four round trips such a block should take half a second less there: not measured.)
* A take that outlives its state, forced by a build made for it: v4's 439,000 slots from the states of eight blocks; ten
  slots set and six cleared at the end, and the root was the account's.
* The snapshot (46 MB) is written in 0.3 s; once it took 16, when the machine had swapped the process out.
* **As a service** (`evm-shard-peers@polygon`), its first five days (2026-12-25 to 30): 334,403 blocks followed and 151 passed
  over (all but 3 of these in the last twelve hours, when the machine was short of memory and of processors), none taken back; a
  block's state held, until the morning of the last day, 0.55 s after its time (median; nine in ten within 0.82, 99 in 100
  within 1.06, the slowest 2.71); 208 MB resident, 3.5% of one processor, 34 KB a block.
* Not seen live: a turn of the chain. Whether a producer failed in those days was not looked at.

## Measured on BNB Smart Chain

Live on 2026-12-24, on the same machine. A block's time is the one in its header, to the millisecond.

| `data/pools-bsc.txt`: ten v3 pools, eight of them PancakeSwap's | with the nodes that let it in | with only the 59 nodes that are 120 ms away or more |
|---|---|---|
| slots | 860,000 | the same |
| known at the start | nothing | a snapshot of 13 minutes before |
| first session, after the first knock | 15 s | 48 s |
| all held, after the first question | 27 s: 47 MB, by a first node 134 ms away | 3.5 s for the 1,381 slots that had changed since (16 round trips) |
| then followed: blocks | 1,238 of 1,241, in ten minutes | 605 of 618, in five |
| the two nearest nodes | 13 and 28 ms away | 163 and 190 ms away |
| a block's state held, after its time: median, nine in ten, the slowest | 0.18, 0.28, 0.65 s | 0.57, 0.71, 1.02 s |
| a block costs | 50 KB, 252 at the most | 60 KB, 364 at the most |
| in all | 280 KB/s in, 3.4 KB/s out | not measured |
| memory, at its highest | 237 MB | not measured |
| processor | 5.4% of one | not measured |
| compared with public JSON-RPCs at the same blocks | 9 blocks: 360 words of the pools, 640 slots at random (465 not zero): no difference | 3 blocks: 120 words, 240 slots (175 not zero): no difference |

* Of 1,237 blocks 1,067 changed something here: 46 ms (median; nine in ten within 102, the slowest 332), two round trips,
  seldom more than three. With one more pool and a first node nearby, 971,000 slots were whole in 12 s, and in the five
  minutes after that 657 of 657 blocks were followed.
* **What comes in** is some 24 GB a day. The answers are some three fifths of it: each question goes to the two nearest nodes, and
  each block asks one. The rest nobody asked for: a node sends each of its peers what blocks and transactions it hears of,
  16 to 29 KB/s a session. `--sessions 3` halves that part; fewer pools make the other smaller.
* Started again 22 minutes after it was stopped: the snapshot read in 1.9 s, a session as soon as that, and what 2,976
  blocks had changed (1,953 slots of all ten contracts, 1.9 MB) had in 0.9 s: the state of the newest block was held 3.6 s
  after the start. Then 282 of 282 blocks, 0.15 s after their time (median; the slowest 0.38).
* A block was known to be final when the second one after it was there: at every look, once a second for a minute, the last
  final block was two behind the one held, or one. In the two runs three epochs began, and their validators were taken over.
* The program as it is now, which follows only what is linked to the final block, begun with nothing held, and knowing the
  nodes that had let it in before, the two nearest 10 and 14 ms away: a session 1.4 s after the first knock, all 861,000 slots
  7.1 s after the first question, then 1,315 of 1,315 blocks in ten minutes, held 0.13 s after their time (median; nine in
  ten within 0.19, the slowest 0.45), for 32 KB a block. At every look, once a second for nine minutes, the block held was
  known to be built on the final one. Against a public JSON-RPC, 9 blocks: 360 words, 720 slots at random (543 not zero):
  no difference.
* The same with the far nodes only, the nearest 136 ms away, begun from a snapshot of 30,000 blocks before (3.8 hours): what
  had changed since (12,212 slots of all ten contracts, 7.7 MB) had by one walk of 14 s, then 632 of 632 blocks, held 0.45 s
  after their time (median; the slowest 1.05). 3 blocks compared, 120 words and 240 slots: no difference.
* **As a service** (`evm-shard-peers@bsc`), its first five days (2026-12-25 to 30): 1,113,477 blocks followed and 845 passed
  over (all but 258 of these in the last twelve hours, when the machine was short of memory and of processors), none taken back;
  a block's state held, until the morning of the last day, 0.26 s after its time (median; nine in ten within 0.38, 99 in 100
  within 0.54, the slowest 2.49); 185 MB resident, 6.3% of one processor, 37 KB a block.
* Not seen live: a turn of the chain. Whether a validator did not come in those days was not looked at (in the trial all 1,241
  blocks were made in turn).

## Limits

* **Only what is held.** The door answers for the contracts held, as on Ethereum (`docs/interface.md`). How these chains
  run a transaction (their own forks and contracts, what a contract is told of its block) was not looked at: a call would be run
  by Ethereum's rules, and the next block's price reckoned as there. So `--calls` and `--send` are refused.
* **Two sessions may be one party.** Nodes cost nothing. That matters little: what they name must be sealed by whoever may
  make it, and built on the last final block. What they could do together is to show a block that was sealed and that the
  network did not take, or to keep a new one back. On Polygon the first ends with the next milestone; the second needs all
  sessions but one (with `--named 2` a block is followed as soon as two honest ones name it), and ends when half a minute
  went by without a block to follow, though Heimdall has a newer final one. On BNB Smart Chain one honest session is enough
  against both: the chain's own blocks after it show which one the validators voted for. If all sessions are one party's,
  which block is the newest is that party's to say, within what the validators sealed; a minute without a new block (20
  seconds on BNB Smart Chain) and they are left for others. `--named 3 --sessions 8` makes it harder on either.
* **A sealed block is not run here.** Whether its transactions were run rightly is its maker's word until two thirds of the
  stake (Polygon) or of the validators (BNB Smart Chain) have voted for it.
* **Getting in.** The first session came 1 to 9 seconds after the first knock in ten starts on Polygon, but that is luck:
  nine in ten nodes are full for a stranger, or do not answer. On BNB Smart Chain it came after 15, 21 and 38 seconds with
  nothing kept from before, and after 1.9 with the nodes that were.
* **Pools that change in new places** (a tick crossed for the first time, one of v4's thousands of pools) cost four
  round trips, at times up to seven. With nodes 25 ms away that is a tenth of a second; with nodes 200 ms away the
  better part of one. What would save one more: contracts that change in most blocks asked for with the first question,
  for some 30 KB more a block (not built).
* **A contract is taken from one end to the other**, each portion asked of the nearest node, and of all if that one has it not
  (one question in sixteen goes to all anyway). The largest in these lists, 439,000 slots, is there in seconds. One of tens of
  millions would take many minutes, going on from state to state; to ask several nodes for several parts of it at once would
  shorten that (not built).
* **The next fork.** Without `--fork-id` a node that does not know it finds nobody after it.
* **Heimdall is asked over HTTPS**, not by its own peers. For whom that is one house too many: `--trust HEIGHT:0xHASH` to begin
  with (without it, and without a `--trust-file` of the last 18 hours, nodes on two hosts have to name the same header: one alone
  never begins, no block is followed, and the log says why), and `--heimdall` with a node of one's own.
* **The first start on BNB Smart Chain** asks public JSON-RPCs over HTTPS, unless `--trust` is given: once, for one hash.
* **PancakeSwap's Infinity** (one contract that has all of its pools, as Uniswap's v4) is not read; its contract can be held
  like any other. And `evm-shard lp` and `check-fees` do not reckon PancakeSwap's pools: they say so and end.

## Another chain

What differs by chain is in one place, `crates/cli/src/chains.rs`: the number, where nodes are found and by which fork
ids they are known, how long a node is left in peace, the block time, how many blocks a state is served for, how many
sessions have to name a block, where Uniswap v4 lives, and how the newest block is known. For a chain whose nodes gossip
blocks the last is a `Rule` (`crates/cli/src/board.rs`): *may whoever signed this header make this block* -- yes, never, or
not yet -- and *which block is the last final one*. Every header that is heard comes by it, and every node that lets this
side in can be asked something first. The board, the pool, the walk and the guessing are the same for all. The two rules
are `polygon.rs` and `bsc.rs` beside it, each on a light client in a crate of its own (`crates/polygon`, `crates/bsc`) that
knows no network, no file and no clock.
