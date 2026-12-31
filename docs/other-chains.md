# A light node for a part of a chain: which chains, by what means, and what is proposed

2026-12-22. The question: *hear all that a chain's network says, keep the state of a few contracts true, answer JSON-RPC
from it, and send transactions -- without a full node -- on Ethereum, Arbitrum, Robinhood Chain and others.*

**All seven proposals are built, and six nodes run as services on one machine since 2026-12-25** (what was built after that runs
there since 2026-12-30 and 31): Ethereum (`evm-shard run`, with calls, sending and the validators' word), Arbitrum One, Robinhood
Chain and Base (`evm-shard part`), Polygon PoS and BNB Smart Chain (`evm-shard run --network 137` and `56`). Together they take
1.7 GB of memory and 42% of one processor. What each gave stands in `README.md`. Not done, for each takes somebody's word: a first
real transaction (money), a paid JSON-RPC (money), Robinhood's terms (below).

How each thing here is known is said beside it: **run** -- done with this repo's own program on the live chain;
**checked** -- read on the chain or in the source by hand, outside the program; **found** -- one of the research reports
says so (`docs/research/2026-12-22/`, with their own marks and links). Two others then tried to refute the 80 heaviest
claims of those: 64 held, 13 held in part, 2 were wrong, 1 could not be checked (`checks.md` there). What is said here is
as corrected.

## The answer

**It works, and on more chains than expected; but "listen to the peers" is only half of it, and which half differs by
chain.**

A node of a part needs five things. No chain gives all five the same way.

| | what it is | Ethereum | Arbitrum, Robinhood | Base, OP, Unichain, Ink | BSC, Polygon, Gnosis |
|---|---|---|---|---|---|
| HEAD | the newest block, and proof that it is the chain's | beacon gossip; validators' signatures | the sequencer's feed: every block's hash, signed | gossip: every block, signed | block gossip; a validator's seal, then the votes of two thirds (BSC: in the next headers; Polygon: the stake's milestones) |
| TAKE | the slots, with proof | peers (`snap`) | **no peers**: `eth_getProof` of any JSON-RPC | **no peers**: the same | peers (`snap`) |
| FOLLOW | what each block changed | peers' trie nodes; from 2027-01-26 each block's access list | run the transactions, and prove what came of it | the same; on Base the blocks' receipts say what they touched, and that is proved | peers' trie nodes |
| RUN | `eth_call`, gas | an EVM here | an EVM here | an EVM here | an EVM here |
| SEND | get a transaction in | peers and builders | the sequencer's HTTPS, nothing else | the same | peers and builders |

(Of the last column HEAD, TAKE and FOLLOW are built, for Polygon and BSC: proposal 4. RUN and SEND are not, and for Gnosis
nothing is.)

Two things follow, and the design rests on them.

1. **Rollups have no public network that gives state, and no public mempool.** Nitro has no peer protocol at all; op-reth
   refuses to serve `snap`, and of some 385 OP Stack nodes that answered none offered it (found). So "hear the
   messages of all nodes" is, on a rollup, "hear the one who makes the blocks" -- which is better: signed, complete, and on
   Arbitrum One and Robinhood about as early as a public node says that there is a block ("How soon", below).
2. **State can be taken from anybody if the root is signed.** A public JSON-RPC is a stranger who hands over slots with
   proofs. It can refuse or be late; it cannot lie. So no provider is trusted, and any can be swapped for another.

## What was built for this: `evm-shard part`

`docs/part.md` says how it is used, what it proves and what was measured. In short (**run**):

* **HEAD**: the feed of Arbitrum One and Robinhood, every message's signature checked against the sequencer's key; the
  gossip of Base and the other OP Stack chains, likewise.
* **TAKE and FOLLOW**: chosen slots of chosen contracts -- for a v3 or v4 pool, its price, liquidity, fees and the ticks
  around the price -- proved from the block's state root by any JSON-RPC. A median of **228 ms** after a block was heard
  on Arbitrum One and **176 ms** on Robinhood (2026-12-24), with free JSON-RPCs and two small processors; 250 and 326 ms
  while the host of these withheld four fifths of them.
* **FORECAST**: the feed's transactions are run here on what is held, so `pending` answers for a block about a
  millisecond after it was heard (with a fifth of the processors 2 on Arbitrum One and 60 at Robinhood's pace); two to
  nine in ten of the changes on Arbitrum One and three to seven in ten on Robinhood were foretold to the last digit, by
  the hour.
* **RUN**: `eth_call` and `eth_estimateGas` on the held state; what a call lacks is fetched with its proof, and held
  until nobody has asked for it for ten minutes (on Base for one: `--forget`).
* **SEND**: to the sequencer, and told when the signed feed has it in a block.

## The proposals, best first

### 1. Arbitrum One and Robinhood Chain as a service: built

**Why first**: it is what was asked for, nobody else was found to do it (Colibri checks single answers on Arbitrum One;
Tycho indexes pools of both chains without proofs; Helios does neither: found), and it is built.

**It is one** (`deploy/evm-shard-part@.service`): in its first five days 768,233 views of Arbitrum One and 1,530,093 of Robinhood,
with free JSON-RPCs alone; by now half of them are here within 240 and 189 ms of the block. **What is missing before it is relied
on**

* **A source of proofs that does not tire.** Free JSON-RPCs answer 429 after minutes at two views a second (run). Three ways: a
  paid plan of one provider beside the free ones (the program needs only `eth_getProof`, `eth_getCode` and `eth_getBlockByHash`;
  where a plan has them it makes use of `debug_storageRangeAt` too, which gives what `--whole` holds in pages, and of
  `eth_getLogs`, which tells the forecast whose transactions it missed); fewer views (`--idle`, `--every`: a pool that nobody
  trades costs next to nothing); a node of one's own (pruned: Arbitrum 2.87 TB, Robinhood 1.32 TB, 64 GB of memory; found).
* **Gaps in the feed: built** (2026-12-24). Two feeds are listened to at once, and what neither brought comes from the archive of
  signed messages (`GET /feed/v1/chunk/N`: at least 800 messages back on both). A longer gap needs no filling for
  the state: the next signed head is proved by itself.
* **Units: built** (an instance a chain; `docs/part.md`, "As a service").
* **Robinhood's terms** give its services for testing and development (2.4), call its RPC not meant for production (2.1) and
  forbid making the services available to others (5.2); the public feed is not named in them
  (https://docs.robinhood.com/chain/terms-of-service/, read 2026-12-23). To be settled with Robinhood before anything rests on it.

### 2. Ethereum: the last three gaps closed, no JSON-RPC anywhere: built

The node that runs (`evm-shard run`: 372 contracts, every slot, proved each block) lacked a proven head, calls, and sending. It has
them now, each behind a switch of its own (2026-12-24; `docs/interface.md`):

* **The head proved by the validators** (`--attest`; `crates/beacon`, `docs/attest.md`; **run** on mainnet's live gossip). The proposer's
  signature is checked as a block arrives, against a key proven from the state, and a gossiped block that is not its
  proposer's is not followed. Two thirds of the sync committee are heard some 8 to 9 s into the slot -- not a slot later,
  as this repo's README had it -- from a topic cochain's listener takes already. So a block says of itself: *proposed*,
  *attested*, *final*. Beacon nodes are asked over HTTPS for the committee, the final blocks and the proofs of whose turn it is;
  nothing of it is believed.
* **Calls** (`--calls`: `eth_call`, `eth_estimateGas`, and state of any account; **run**). What a call touches and is not held (a token's
  balance of the pool) is fetched from the peers by `snap` with its proof, as `part` fetches it by JSON-RPC: a quote of
  Uniswap's costs 232 ms the first time and a millisecond at the next blocks. The 310 answers that were compared with a
  public JSON-RPC's at the same block were all equal.
* **Sending** (`--send`, `--send-to URL`): the whole transaction to the sessions at once, but for one or two that are kept silent and
  tell when it has come round; and to the builders named. Three of them made 62 of 70 blocks looked at (Titan, BuilderNet, Quasar:
  found). It is followed into its block, by that block's own transactions. **Run** on a private network of three geths, and on public ones
  only with transactions too old to enter a block: none has been sent that could.

Left to do: a first real transaction, small, to know how soon one from here is in a block, and what the builders say to it (that
takes money: its owner decides); and a source of heads of the node's own, for a machine without cochain's listener. `keep`
still sends through one relay.

It was done with the fork in mind: **Glamsterdam, 2027-01-26 14:40:23 UTC**. From then a light-client header names the PARENT
block's payload; gas is priced anew, so gas limits written into code break; the gas limit goes from 60M to 200M; and the
fork id in the handshake must be the new one (found). What was tried of each part under its rules is in `docs/interface.md`,
"At the fork".

### 3. Base: built

The most traded chain here after Ethereum ($916M a day; Arbitrum $124M, Robinhood $279M: checked, DefiLlama). `part --chain
base` hears its gossip and proves slots, and is a service (`deploy/part-base.args`). Before what stands below was built it had,
with one free JSON-RPC, a view every 0.9 s, 0.4 to 0.5 s old, for 25 minutes (run). What is not good there yet is the forecast
(one change in twenty, or none) and the first minutes, while sessions are being won: only one call in 25 to 60 finds a peer with
room (run). Where a port can be opened others call as well.

* **Be called, too: built** (2026-12-24, `--listen 0.0.0.0:PORT`; `docs/part.md`, "Called by others"). Peers that are full for a
  stranger still call others themselves. In three times 15 minutes two, five and three callers brought blocks, once three of
  them within 30 s; most who call are full themselves and hang up at once (run). It wants a port that is open to the world.
* **Ask only when something moved: built** (2026-12-24, on for Base; `docs/part.md`, "Asked only where something
  moved"). The header of each block, made again from what was signed, has the bloom of its logs. And Base's execution
  peers, open to strangers (209 of 789 answered: found), hand out its receipts some 25 ms after the block is heard
  (run). So which pools a block touched is known before a proof is asked for, and only those are proved. In ten minutes
  three free JSON-RPCs were asked 1,106 times and not 7,708, for 29 MB and not 374, and nearly every block had its view,
  1 ms old in the median, instead of every second one, 262 ms old (run). Five days of it: 98 in a hundred of 2.1 million blocks
  had a view, 92 in a hundred of these without a question, for 1.5 GB a day and not 39 (run, 2026-12-25 to 30).
* **Ask for the newest block as such: built** (the same day, there: "The newest block as such"). A node of the common kind
  (reth, its proof window left at 0) proves only the block that is its newest, and that lasts 200 ms. Asked for `latest`, all
  in one batch, it gives a view of whichever block it is, held to the root the sequencer signed. That gave less than was hoped:
  PublicNode's, alone, 20 views for each hundred blocks instead of 13; beside two that prove older blocks as many as before, and
  younger ones (run). What is wanted is still a JSON-RPC that proves older blocks, or a node of one's own.
* **Send on condition: built** (2026-12-24; `shard_sendIf` and `shard_ifPrice`, `docs/part.md`). Base takes a transaction with
  "only if this slot still holds X" (`base_sendRawTransactionValidity`; found). A node that holds exactly those slots is made for
  it. Its test network's sequencer read one of a key that owns nothing, with its conditions, and refused it for want of funds
  (run). None has been in a block yet: that takes money, if only a test network's.
* Its access lists will not come: the change that would bring them was closed unmerged (found). Not worth waiting for.
* **Pools held whole: built** (section 7; `docs/part.md`, "Asked only where something moved"). Nobody was found who gives pages
  for this chain, so they come by proofs alone: 71,900 slots but for some 300 in 22 s where nothing else is asked for
  (`evm-shard whole`), in a minute beside the views and another pool; and most of these in some minutes more, for a slot's
  number has to be found for each that leads there (run, 2026-12-25). They go with the views for nothing: what a pool's logs say
  was written is proved for the view anyway. WETH/USDC 0.05% has some 412,000, more than is taken unless `--whole-most` says so.

### 4. Polygon and BSC by their peers alone: built

This is the closest thing to the idea as asked: every value comes from peers. `evm-shard run --network 137` and `--network
56` (`docs/peers-only.md`) is one process that joins the chain's network, hears its blocks from its nodes, takes whole
contracts from them and proves every slot (**run**, 2026-12-24):

| | Polygon | BSC |
|---|---|---|
| held | 857,000 slots: eight v3 pools and all of Uniswap v4 | 860,000 slots: ten v3 pools, eight of them PancakeSwap's |
| whole after the first question | 5.9 s | 27 s, by a node 134 ms away |
| followed in ten minutes | 400 of 400 blocks | 1,238 of 1,241 blocks |
| a block's state held, after its time | 0.49 s (median), the slowest 0.74 | 0.18 s, the slowest 0.65 |
| with nodes far away | 200 ms: 0.85 s, and three at the most | 163 ms: 0.57 s, and one at the most |
| against public JSON-RPCs at the same blocks | 270 words of the pools, 720 slots at random: the same | 480 words, 880 slots: the same |

**Polygon**: a block is followed if two nodes named it, the producer whose turn it is sealed it, and it is built on the last
final one. Whose turn it is, and
which blocks are final, the chain's own state does not say (any more). Polygon's second chain, Heimdall, does; it is asked
over HTTPS and proved from one trusted header of it on, by the signatures of two thirds of the stake. The milestones' 99
votes need not be fetched and counted: Heimdall's state says the same with one proof.

**BSC**: a block is followed if one of the validators sealed it and it is built on the last final one. The votes of two thirds
of them for the block before stand in each header (BLS), so a block is known to be final two blocks later, 0.9 s, by nothing
but the headers that go round.
Who the validators are is proved from one trusted header on, an epoch of a thousand blocks at a time. BSC trades $702M a
day, Polygon $97M.

What it took was less than thought: the Ethereum node's code carried over, and what differs by chain is in one place
(`crates/cli/src/chains.rs`).

Left: calls and sending. How these chains run a transaction, and what its gas costs, was not looked at. So `--calls` and `--send`
are refused there, and the door answers for the contracts that are held and for no others (`docs/peers-only.md`, "Limits"). For
Gnosis, the third of their column in the table above, nothing was built, and this program was not tried there.

### 5. What a transaction's sender needs, on the rollups: built

`part` tells a sender what he has to know before he signs (2026-12-24; `docs/part.md`, "Sending", "Tips", "What a
transaction costs"): the number of his next transaction, counted with those that went from here and are in no block
yet; what the others pay for their place, which orders every block now; and what it costs whole, with the fee for its
bytes. It sends over connections that stand ready, and tells from the signed feed which block has it. The sequencers
of both of Arbitrum's chains, and that of Base's test network, read a transaction of a key that owns nothing and
refused it for want of funds (run); its way into a block was tried against a sequencer of the tests' own. **A real
transaction needs the owner's word.**

(On Ethereum `run --send` counts the next number too, and tells which block has the transaction. But its door has neither
`shard_tips` nor `shard_cost`, nor `eth_gasPrice`. On Polygon and BSC nothing is sent: `--send` is refused.)

### 6. A ladder of trust down from Ethereum: built

A sequencer's word is one party's. Ethereum says more, and `part --ethereum URL --attested --ladder` proves it, from a
block that two thirds of Ethereum's sync committee signed (2026-12-24; `docs/part.md`, "The ladder"):

| rung | says | how old the block is then |
|---|---|---|
| signed | the sequencer said so | not at all |
| the signer is the chain's | Ethereum's state names this key | (asked every 5 minutes) |
| asserted | somebody put this block's hash on Ethereum, with money at stake (on Robinhood only two named validators may) | 1 to 2.1 hours on Arbitrum One, 0.6 to 1.3 on Robinhood, 0.7 to 1.7 on Base, up to 1.5 on the others and 12 on Ink |
| confirmed | nobody showed it to be wrong in time | 6.4 to 6.5 days on Arbitrum's two, 5 on Base, 7 on the others |

* **That the rungs are of one ladder** is proved too: each of these chains keeps the hashes of its own last blocks in
  a contract, so one slot says whether the asserted block is in the chain that is signed now. It was on all seven
  (run). Walking there by the blocks' parents would have been 14,000 headers an hour on Arbitrum One. Of the confirmed
  block it is known once the node has run for as long as that took: nobody proves a state so old for nothing (run).
* It costs an Ethereum JSON-RPC two calls every five minutes on Arbitrum's two chains and four on Base, with up to six more when
  one more was asserted or confirmed, and one of the chain's own mostly one or two. The first look takes more (`docs/part.md`,
  "The ladder").
* What was thought to be missing is not: the claims of OP Mainnet, Unichain and Ink, which are for several chains at
  once, are read too (their code holds the list of the roots; run).
* Not had: old states of Base from more than one free JSON-RPC (the chain's own has half an hour of them). So where
  only that one is asked, what links a claim to the chain is that its block's signature was heard, and that takes an
  hour or two after a start.

### 7. Contracts held whole on a rollup: built

`part` holds a window of ticks; of a contract that `--whole` names it holds every slot as well (`docs/part.md`, "Contracts held
whole"). So a swap of any size runs at the door with nothing to fetch, `shard_pool` tells the depth from all ticks, and one
number, the contract's storage root, says whether all of it is right (**run**, 2026-12-25):

* **taken by pages** (`debug_storageRangeAt`) where a JSON-RPC knows that method: the three v3 pools of Robinhood's list, 182,000
  slots, in 20 to 27 s and 20 MB; three of Arbitrum One's, 397,000 slots, in 23 s and 27 MB, and the largest there, 585,000, in 94 s
  and 43 MB. Of the free ones only dRPC's was found to know it, for these two chains. Proofs, which every one of them gives, are
  ten to thirty times the bytes and take minutes, and some places stay open;
* **followed for nothing**: the root in each view's proof says whether what the forecast and the view know to be written was
  all. It was, 317 times of 318 on Robinhood and 35 of 35 on Arbitrum One (where two were missed in a trial before). Where it
  is not, the hashes say what is to be asked for;
* **290 bytes of memory a slot.** The PoolManagers stay out: 17.7 million slots on Robinhood, 674,000 on Arbitrum One. A v4 pool
  can be held with all of its ticks inside them, as slots of the views.

On Base, where nobody was found who gives pages, they come by proofs (section 3). Left: somebody there who does, or a node of one's
own.

## What was tried and is not proposed

* **Holding the contracts around a pool as proved pieces**, so that forecasts have them: four times the bytes, the free
  JSON-RPCs tired within minutes, and forecasts got worse (run). They are followed by running instead.
* **Forecasts from Ethereum's mempool**: 45% of transactions and one swap in ten are public before their block (found).
* **Waiting for rollups' access lists**: switched off by design on Nitro, dropped on Base, refused by op-reth. Only World
  Chain streams them, to any stranger, 45 ms after the block is built (found) -- and it traded $0.3M on the day this was
  written, where Base traded $1,067M (DefiLlama, 2026-12-23).
* **HyperEVM, Monad, MegaETH**: no state root in the header, no proofs, or proofs from the operator alone (found).
* **Avalanche**: a header commits to state five seconds old (found).

## Whose software does something like it

* **ethrex `psn`** and **chibi** (October 2026): partial nodes for a wallet on Ethereum -- keys, not whole contracts; a
  proven head, calls that fetch what they miss. The same idea of a call run again until nothing is missing.
* **Geth's** partial state is a draft untouched since April; no released Geth has it.
* **Helios** (Ethereum, OP Stack), **Colibri** (also Arbitrum One): check single answers of a JSON-RPC; hold nothing.

(All found: `docs/research/2026-12-22/prior.md`.)

## How soon

Measured three times on the morning of 2026-12-31 (06:18, 06:58 and 07:38 UTC, a minute and a half each, ten minutes for Ethereum) on the
machine that the services run on, whose processors other programs kept busy but for 1 to 4 in a hundred of their time: the time from when
a public node (PublicNode's, `newHeads` over a WebSocket) told of a block until `latest` at the door here was that block or a later one.
The door was asked every 25 ms (**checked**, by scripts beside the services). Of the three measurements the middle one is given. The last
column is the same a day before, when the services were those of the release of 2026-12-25.

| | median | nine in ten within | blocks | the day before: median and nine in ten |
|---|---|---|---|---|
| Base, some 900 slots around the price and two v4 pools whole | 10 ms | 173 ms | 1,266 | 493 and 887 ms |
| Polygon, eight pools and all of v4 whole | 39 ms | 134 ms | 167 | 192 and 236 ms |
| BSC, ten pools whole | 175 ms | 273 ms | 558 | 191 and 328 ms |
| Ethereum, 372 contracts whole | 238 ms | 410 ms | 102 | 128 and 391 ms |
| Arbitrum One, some 1,300 slots | 325 ms | 659 ms | 869 | 393 and 740 ms |
| Robinhood, some 1,000 slots | 385 ms | 666 ms | 1,899 | 784 and 1,034 ms |

(From when a block was known here until its state was held it was 6 ms on Base, 92 on Ethereum, 188 on Robinhood and 231 on Arbitrum One,
the median of these two hours. On the last two that is mostly the JSON-RPC's time: how soon it has the block and answers for it. On Base
nobody has to be asked for nine blocks in ten. On Ethereum the numbers are of a few dozen blocks each time, and were 96 to 251 ms; the day
before it was of 21. A block that gets no view of its own waits for the next one.)

* **So this is no way to know of a block first.** A public node says that there is a block before what that block did to the contracts
  held here is proved: some hundredths of a second before on Base and Polygon, some tenths on the others. What one has for the wait: the
  values are proved, all are of one block, and they are here. An answer at the door took 1 ms in the median (nine in ten within 3;
  2026-12-30), the same question to the same public node 14 to 19 ms, and seconds on BSC (`eth_getStorageAt`, 25 times each, over one kept
  connection).
* **The forecast is as early as the public node.** On Arbitrum One `pending` answered for a block 3 ms before the public node told of it,
  in the median (nine in ten within 48 ms after); on Robinhood 41 ms after (within 138). It cannot be earlier than the feed that it is
  made from: read by a script of its own the day before, that came 25 ms before the public node on Arbitrum One, and 29 ms after it on
  Robinhood.
* **What made the difference to the day before.** On Base the program asks only where something moved, and not for all that is held with
  every view (`docs/part.md`, "Asked only where something moved"). On Robinhood the service's connection to its feed, eight hours old, had
  brought every block half a second late, as late as the feed that is meant to be behind; and so had those before it, for days: `pending`
  came 487 ms after the public node. Such a connection is found out now and given up for a new one (`docs/part.md`, "What it does, block
  by block").

## What it costs

| | memory | network | disk |
|---|---|---|---|
| `part`, 4 to 6 pools of Arbitrum One or Robinhood | 30-105 MB after five minutes, 80-140 MB after half an hour | 125-505 KB/s of proofs, a third to a half of it for the forecast; the feed beside | none |
| the same, some of them whole | 29 MB more for 100,000 slots | 7 to 12 MB once for 100,000 slots where a JSON-RPC gives pages (dRPC's does), then next to nothing more | none |
| `part`, five pools of Base, two of them whole and two but for a few places | 205 MB | 1.5 GB a day from JSON-RPCs (17 KB/s), 0.7 of receipts, the gossip beside; and at each start 40 to 54 MB for 100,000 slots held whole, which come by proofs | none |
| the three as services, 4 hours, with what is whole | Arbitrum One 181 MB, Robinhood 152, Base 162 | from the JSON-RPCs 82, 196 and 17 KB/s, which is 7.3, 17.4 and 1.5 GB a day; Base's gossip 137 KB/s | none |
| `run`, Ethereum, 372 contracts whole | 0.69 GB | 215 KB a block | a snapshot file |
| `run`, Polygon, eight v3 pools and all of v4 whole | 0.24 GB | 34 KB a block; 85 KB/s with the gossip | a snapshot file |
| `run`, BSC, ten v3 pools whole | 0.27 GB | 37 KB a block; 280 KB/s with the gossip | a snapshot file |
| a full node: Ethereum | 16-32 GB | | about 1 TB |
| a full node: Arbitrum / Robinhood / Base | 64 GB | | 2.9 / 1.3 / 1.5 TB |

## Sources

The seven reports in `docs/research/2026-12-22/` carry the links for all that is marked *found*. The ones the ranking
rests on:

* Nitro has no peer protocol, and its feed: https://github.com/OffchainLabs/nitro , https://docs.arbitrum.io/run-arbitrum-node/sequencer/run-feed-relay
* Robinhood: https://docs.robinhood.com/chain/sequencer-feed/ , https://docs.robinhood.com/chain/priority-gas-auction/ ,
  https://docs.robinhood.com/chain/terms-of-service/
* OP Stack without `snap`: https://github.com/ethereum-optimism/optimism/issues/21687 ,
  https://docs.optimism.io/notices/archive/op-geth-deprecation.md
* Base: https://docs.base.org/upgrades/denim/200ms-blocks , https://github.com/base/base/pull/7034 ,
  https://docs.base.org/specifications/build-transaction/predicates-and-safety.md
* The light-client protocol: https://github.com/ethereum/consensus-specs/tree/v1.7.1/specs
* BSC and Polygon: https://github.com/bnb-chain/bsc/releases/tag/v1.8.3 , https://github.com/0xPolygon/bor/releases/tag/v2.13.2
* What is traded where: https://api.llama.fi/overview/dexs
* Public and private transactions: https://mempool-dumpster.flashbots.net/
* Partial nodes: https://github.com/lambdaclass/ethrex/blob/v34.0.0/docs/l1/fundamentals/partial_stateful_node.md ,
  https://github.com/weiihann/chibi , https://github.com/ethereum/go-ethereum/pull/33764 , https://github.com/corpus-core/colibri-stateless
