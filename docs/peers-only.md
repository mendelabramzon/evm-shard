# A part of a chain from its own peers and nobody else: `evm-shard run --network 137` (Polygon PoS)

On Ethereum `evm-shard run` takes contracts from the chain's peers, but which block is the newest it hears from a
listener of the consensus layer that runs beside it. On Polygon PoS the peers say that as well: each node passes a new
block on to the others. So there the whole node is one process that joins the chain's own network. It finds the nodes,
hears the blocks, takes the contracts whole, proves every slot, and answers. No JSON-RPC, no full node, no key, no disk
but for a snapshot.

```sh
evm-shard run --network 137 --contracts data/pools-polygon.txt --tokens data/tokens-polygon.txt \
    --peers peers.txt --remember peers.txt --known known.txt --trust-file heimdall.txt \
    --ring polygon.ring --ring-mb 32 --status polygon.status --snapshot polygon.snap --rpc 127.0.0.1:8561
```

What it gives is what it gives on Ethereum: `docs/interface.md` says it for the door, the ring, the status and the
snapshot. What differs is told here. `deploy/peers-polygon.args` has the flags for a service (`evm-shard-peers@polygon`).

One thing does not come from Polygon's peers: **whose turn it is to make blocks, and which blocks are final**. That is
kept by Polygon's second chain, Heimdall. It is fetched over HTTPS from public nodes of Heimdall's, each answer with its
proof: nothing false that such a node says is believed. It can keep silent, or say what was true a while ago; then the
next one is asked.

## What is proved, and what is taken on trust

A block climbs three rungs. Every one of them is told (`shard_attested`, below).

| | says | when (median) | what it is worth |
|---|---|---|---|
| **named** | two of the nodes listened to named this block | 0.2 to 0.4 s after its time | that it is going round. Two strangers' word, who may be one |
| **sealed** | the producer whose turn it is signed the header | at the same moment | the word of that one producer. It could seal two blocks at one height, or one whose state is wrong, and no rule read here takes its stake for that |
| **final** | Heimdall's state has a milestone that ends with this block or a later one: two thirds of the stake voted for its hash | 6 s after its time, five blocks behind the newest | what Polygon calls final: its own nodes never go back behind it. But Heimdall (0.14.4) takes no stake for a false vote either |

**What is followed** is the highest block that is named and sealed. Every slot is proved against that block's state
root, by the Merkle proofs of `snap/1` when a contract is taken and by the trie's nodes, each by its hash, from then on.
So a wrong value can come only with a wrong block. A block with another one than the final one among its forebears is
never followed. If the block that is held turns out to be such a one, because a newer block became final, the highest
block that is built on the final one is gone to, be it higher or lower: a walk goes from any state to any other.

Whoever acts on a value decides which rung it needs, as with any node's head: the door serves the newest at once.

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

### Why Heimdall, and how it is proved

Until the upgrade called Rio the producers were in a contract of the chain itself (`0x..1000`). It is no longer written
to: the last turn it knows ended with block 77,421,055, on 2025-10-08. So the state that this node could prove by itself
does not say whose turn it is, and Heimdall's has to be asked.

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

### If Heimdall's nodes keep silent

The next span is known soon after one began, so blocks are followed for another 2.7 to 5 hours. Which are final is not
known meanwhile: `final` stands still, and `heimdall.trouble` says why. After that nobody knows whose turn it is and
nothing is followed; the log and the status say so. `--heimdall URL` (once or more) names other nodes. Any CometBFT RPC
of Heimdall's will do.

## How its nodes are found

* **The DNS list** (`pos.polygon-peers.io`, 304 nodes). Its records are old: they still name the fork before the last.
  The nodes behind them are not, so they are knocked at whatever their record says. The bootnodes in Bor's source answer
  nothing.
* **A walk of the discovery** (discv4, `--walk` 60 seconds) from there. That network is shared by many chains: each node
  named is asked for its record, and only those with Polygon's current fork id (`f97dd23d`) that serve state are kept. A
  walk of a minute finds some 1,700 to 2,000. They are knocked at after the list's, since most are not to be reached: of
  220 tried, 193 did not take the connection.
* **The nodes that it followed before** (`--peers`, `--remember`) come first. A node is written there once a block that it
  named is held: that it lets this side in is no sign that it is of this chain.

While a session is looked for the discovery is walked again every half hour, and every node of it may be knocked at anew.

One in ten of the list's nodes lets a stranger in, and half of these serve state. A node is taken only if it is at the
current fork, serves `snap/1`, gives the header of its own head, and that head is less than a minute old: some that
answer are months behind. One that was full is knocked at again after 45 seconds; a node that sees the same address
sooner than that closes without a word. A session is ended whose node is a minute behind the block that is held; all of
them are, for others, if none named a block to follow for a minute (half of one if Heimdall says that there is a newer
final block). One that is silent altogether is asked for a sign of life after 25 seconds, and ended if none comes.

After the chain's next fork the id has to be told until it is written into `crates/cli/src/chains.rs`: `--fork-id
0x........`.

## Which block is followed

Every session listens. A node sends a new block whole to a few of its peers before it has run it, and names it by its
hash to the rest once it has. All sessions write on one board: which block, named by whom, since when. The first two who
name one are asked for its header; if it does not come within a quarter of a second, the next who named it.

A block is followed once `--named` (2) sessions named it and its seal is that of the producer whose span it is. One
after the other as long as the node is no more than two behind; further behind it goes on to the newest at once. The
chain may turn at any time: a higher block on another branch is followed as any other. A block whose number the chain
cannot have come to since the last final one is not followed, whoever sealed it.

What a session may take of the board is its share: 64 blocks that do not stand (yet), whoever else named them, each kept
for a minute at the most. Who names more than that again and again is let go. So whoever names blocks that are none
fills no memory, and two of them together keep no others' blocks out.

## Taking and following at this pace

A block comes every 1.5 seconds, and Polygon's nodes keep the state of the last 128: 3.2 minutes.

* **Taking.** A node nearby gives 8 to 10 MB a second, so ten pools are there within seconds. A contract that takes
  longer than 2.4 minutes is gone on with at the state of a newer block, from where it was; what moved between the two
  is healed at the end by the trie's nodes, and the whole must hash to the account's storage root as ever.
* **Following.** To walk down a trie level by level takes a dozen round trips. Here most of the places are asked for
  with the first question: the levels that move with every block, the ways to the watched accounts, and in a changed
  contract the slots that are likely to have moved (`crates/cli/src/guess.rs`). A wrong guess costs its bytes and
  nothing else, since a node counts only by the hash that its parent has for it. A block that changes nothing here is
  one round trip, at times two; one that changes a pool is two if all was guessed (half of them). What was not guessed
  is looked for two levels at a time, each node that is needed with those held below it: four round trips, seldom more.
* **Starting again.** The snapshot, and the ring behind it, are gone on from: what changed since is walked to. If three
  blocks in a row could not be walked to, the contracts that changed are taken whole. A snapshot older than 50,000
  blocks (21 hours) is not gone on from: everything is taken anew, which takes seconds.

## At the door and in the status

As on Ethereum, but `heads` is `"peers"`, and `shard_attested` (also `attested` in the status) says how far the blocks
have come:

```json
{"proposed":{"block":99605541,"hash":"0x121e..","named_by":4},
 "final":{"block":99605537,"hash":"0xf9d4..","ours":true},"refused":0,
 "first_after_ms":{"p50":197,"p90":535},"enough_after_ms":{"p50":202,"p90":550},
 "turn":{"span":15811,"by":"0x826a..","from":99605056,"to":99611455},
 "heimdall":{"height":60927374,"time":1798113835,"validators":99},
 "trusted":"60926916:0xe162..","trusted_by":"2 public nodes that agree"}
```

* `proposed`: the highest block that is sealed as it should be, and how many sessions named it. `final`: the last final
  one; `ours` says whether it is on one chain with the block that is held (`null`: a header between them was not heard).
* `first_after_ms`, `enough_after_ms`: how long after their time blocks were first named, and named by enough. A
  header's time is in whole seconds and blocks come every 1.5, so half of them seem half a second later than they are.
* `turn`: whose blocks these are. `trusted`, `trusted_by`: where the chain of proofs begins, and by whose word.
* `not_yet`: the newest block that does not stand yet, and why. `refused`: blocks that never will. `heimdall.trouble`:
  what is wrong there.

## Flags of its own

| | |
|---|---|
| `--trust HEIGHT:0xHASH` | the header of Heimdall's to begin with |
| `--trust-file FILE` | the last one that was proved: read at the start, written every minute |
| `--heimdall URL` | a CometBFT RPC of Heimdall's, once or more (else two public ones) |
| `--named N` (2) | so many sessions name a block before it is followed |
| `--walk SECONDS` (60) | how long the discovery is walked |
| `--fork-id 0x..` | the fork id that the nodes must have (else the one written in the program), once or more |
| `--sessions N` | 5 here, 3 on Ethereum: each is an ear as well |

`--heads` and `--attest` are Ethereum's and are refused.

## Measured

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
* **From afar**, the nodes 200 ms away, a hundred minutes of an earlier build that looked for what it had not foreseen a
  level at a time (seven to nine round trips): 4,111 of 4,117 blocks followed. Three times it was more than two blocks
  behind and went on to the newest. A block's state was held 0.85 s after its time (median; nine in ten within 2.1 s,
  the slowest 3.0). A change of turn went by in it, and the first block of the new producer was followed like any other.
  (With four round trips such a block should take half a second less there: not measured.)
* A take that outlives its state, forced by a build made for it: v4's 439,000 slots from the states of eight blocks; ten
  slots set and six cleared at the end, and the root was the account's.
* The snapshot (46 MB) is written in 0.3 s; once it took 16, when the machine had swapped the process out.
* Not seen live: a turn of the chain, a producer that fails, a run of days.

## Limits

* **Only what is held.** The door answers for the contracts held, as on Ethereum (`docs/interface.md`). How Polygon runs
  a transaction (its own forks and contracts) was not looked at: a call run here would be run by Ethereum's rules.
* **Two sessions may be one party.** Nodes cost nothing. That matters little: what they name must be sealed by the
  producer. What they could do together is to show a block that the producer sealed and the network did not take, or to
  keep a new one back. The first ends with the next milestone; the second needs all sessions but one (with `--named 2`
  a block is followed as soon as two honest ones name it), and ends when Heimdall's final block is half a minute above
  the held one. `--named 3 --sessions 8` makes both harder.
* **A sealed block is not run here.** Whether its transactions were run rightly is the producer's word until two thirds
  of the stake have voted for it.
* **Getting in.** The first session came 1 to 9 seconds after the first knock in ten starts, but that is luck: nine in
  ten nodes are full for a stranger, or do not answer.
* **Pools that change in new places** (a tick crossed for the first time, one of v4's thousands of pools) cost four
  round trips, at times up to seven. With nodes 25 ms away that is a tenth of a second; with nodes 200 ms away the
  better part of one. What would save one more: contracts that change in most blocks asked for with the first question,
  for some 30 KB more a block (not built).
* **The next fork.** Without `--fork-id` a node that does not know it finds nobody after it.
* **Heimdall is asked over HTTPS**, not by its own peers. For whom that is one house too many: `--heimdall` with a node
  of one's own.

## Another chain

What differs by chain is in one place, `crates/cli/src/chains.rs`: the number, where nodes are found and by which fork
ids they are known, how long a node is left in peace, the block time, how many blocks a state is served for, where
Uniswap v4 lives, and how the newest block is known. For a chain whose nodes gossip blocks the last is a `Rule`
(`crates/cli/src/board.rs`): *may whoever signed this header make this block* -- yes, never, or not yet -- and *which
block is the last final one*. Every header that is heard comes by it, and every node that lets this side in can be asked
something first. The board, the pool, the walk and the guessing are the same for all.

BSC is to be the next. What is known of it (`docs/research/2026-12-22/`) fits: its nodes gossip blocks, and each header
carries the votes of two thirds of the validators for the one before, so its rule learns finality from the headers that
come by and needs no second chain. Its blocks come every 0.45 seconds and a state is served for 58, so round trips count
for more there. (To see to: the times in the log and in `first_after_ms` are by the header's whole seconds; BSC has the
milliseconds in `mixHash`.)
