# A light node for a part of a chain: which chains, by what means, and what is proposed

2026-12-22. The question: *hear all that a chain's network says, keep the state of a few contracts true, answer JSON-RPC
from it, and send transactions -- without a full node -- on Ethereum, Arbitrum, Robinhood Chain and others.*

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
| HEAD | the newest block, and proof that it is the chain's | beacon gossip; validators' signatures | the sequencer's feed: every block's hash, signed | gossip: every block, signed | block gossip; validators' votes (Polygon: its producer's seal, then the stake's milestones) |
| TAKE | the slots, with proof | peers (`snap`) | **no peers**: `eth_getProof` of any JSON-RPC | **no peers**: the same | peers (`snap`) |
| FOLLOW | what each block changed | peers' trie nodes; from 2027-01-26 each block's access list | run the transactions, and prove what came of it | the same | peers' trie nodes |
| RUN | `eth_call`, gas | an EVM here | an EVM here | an EVM here | an EVM here |
| SEND | get a transaction in | peers and builders | the sequencer's HTTPS, nothing else | the same | peers and builders |

Two things follow, and the design rests on them.

1. **Rollups have no public network that gives state, and no public mempool.** Nitro has no peer protocol at all; op-reth
   refuses to serve `snap`, and of some 385 OP Stack nodes that answered none offered it (found). So "hear the
   messages of all nodes" is, on a rollup, "hear the one who makes the blocks" -- which is better: signed, complete, and
   first.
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
  from then on.
* **SEND**: to the sequencer, and told when the signed feed has it in a block.

## The proposals, best first

### 1. Arbitrum One and Robinhood Chain as a service

**Why first**: it is what was asked for, nobody else was found to do it (Colibri checks single answers on Arbitrum One;
Tycho indexes pools of both chains without proofs; Helios does neither: found), and it is built.

**What is missing for a service that is relied on**

* **A source of proofs that does not tire.** Free JSON-RPCs answer 429 after minutes at two views a second (run). Three
  ways: a paid plan of one provider beside the free ones (the program needs only `eth_getProof`, `eth_getCode` and
  `eth_getBlockByHash`); fewer views (`--idle`, `--every`: a pool that nobody trades costs next to nothing); a node of
  one's own (pruned: Arbitrum 2.87 TB, Robinhood 1.32 TB, 64 GB of memory; found).
* **Gaps in the feed: built** (2026-12-24). Two feeds are listened to at once, and what neither brought comes from the archive of
  signed messages (`GET /feed/v1/chunk/N`: at least 800 messages back on both). A longer gap needs no filling for
  the state: the next signed head is proved by itself.
* **Units: built** (`deploy/evm-shard-part@.service`, an instance a chain; `docs/part.md`, "As a service").
* **Robinhood's terms** give its services for testing and development (2.4), call its RPC not meant for production (2.1) and
  forbid making the services available to others (5.2); the public feed is not named in them
  (https://docs.robinhood.com/chain/terms-of-service/, read 2026-12-23). To be settled with Robinhood before anything rests on it.

### 2. Ethereum: the last three gaps closed, no JSON-RPC anywhere

The node that runs (`evm-shard run`: 372 contracts, every slot, proved each block) lacked a proven head, calls, and sending.

* **The head proved by the validators: built** (`crates/beacon`, `evm-shard attest`, `run --attest`; `docs/attest.md`),
  and tried on mainnet's live gossip (**run**). The proposer's signature is checked as a block arrives, against a key
  proven from the state; two thirds of the sync committee are heard some 8 to 9 s into the slot -- not a slot later, as
  this repo's README had it -- from a topic cochain's listener takes already. So a block says of itself: *proposed*,
  *attested*, *final*. Left to do: switched on in the service, and the node passing over a block its proposer did not
  sign.
* **Calls** (`eth_call`, `eth_estimateGas`) at the node's door: `crates/evm` does it now. What a call touches and is not
  held (a token's balance of the pool) is fetched by `snap` with its proof, as `part` fetches it by JSON-RPC.
* **Sending**: the whole transaction to every session at once, and to three builders who made 62 of 70 blocks looked at
  (Titan, BuilderNet, Quasar: found). `keep` sends through one relay today.

Do it with the fork in mind: **Glamsterdam, 2027-01-26 14:40:23 UTC**. From then a light-client header names the PARENT
block's payload; gas is priced anew, so gas limits written into code break; the gas limit goes from 60M to 200M; and the
fork id in the handshake must be the new one (found).

### 3. Base

The most traded chain here after Ethereum ($916M a day; Arbitrum $124M, Robinhood $279M: checked, DefiLlama). `part
--chain base` hears its gossip and proves slots: with one free JSON-RPC a view every 0.9 s, 0.4 to 0.5 s old, for 25
minutes (run). What is not good there yet is the forecast (one change in twenty, or none) and the first minutes, while
sessions are being won: only one call in 25 to 60 finds a peer with room (run).

* **Be called, too.** Peers that are full for a stranger still call others themselves: a machine with an open port and a
  record in the discovery was called 47 times in 15 minutes, and two of the callers stayed (301 and 364 s: found). The
  answering side of the protocol is written (`crates/opp2p`, `serve`) and not yet used by `part`. About 100 lines, and a
  port that is open to the world.
* **Ask only when something moved.** Base's execution peers are open to strangers (209 of 789 answered) and hand out a
  block's receipts, which hash to the receipts root the sequencer signed (found). So which pools a block touched is known
  from peers, with proof; then one proof for those. About 600 lines on `crates/p2p`.
* **Ask for the newest block as such.** A node of the common kind (reth, its proof window left at 0) proves only the block
  that is its newest, and that lasts 200 ms: two of the four free JSON-RPCs answered "too old" to 17 of 22 questions (run),
  so one is all there is to lean on. Asked for `latest`, with the header in the same batch, they would give a view of
  whichever block it is -- held to the signed block of that hash. About 150 lines.
* **Send on condition: built** (2026-12-24; `shard_sendIf` and `shard_ifPrice`, `docs/part.md`). Base takes a transaction with
  "only if this slot still holds X" (`base_sendRawTransactionValidity`; found). A node that holds exactly those slots is made for
  it. Its test network's sequencer read one of a key that owns nothing, with its conditions, and refused it for want of funds
  (run). None has been in a block yet: that takes money, if only a test network's.
* Its access lists will not come: the change that would bring them was closed unmerged (found). Not worth waiting for.
* **Pools held whole** (section 7) come by proofs alone here: 75,349 slots in 44 s and 30 MB, with 89 places that nobody could
  show (run, 2026-12-24). WETH/USDC 0.05% has some 422,000, more than is taken unless `--whole-most` says so.

### 4. Polygon by its peers alone: built. BSC the same way: next

This is the closest thing to the idea as asked: every value comes from peers. `evm-shard run --network 137`
(`docs/peers-only.md`) is one process that joins Polygon's network, hears its blocks from its nodes, takes whole
contracts from them and proves every slot (**run**, 2026-12-24):

* 857,000 slots -- eight v3 pools and all of Uniswap v4 -- held whole 5.9 s after the first question;
* 400 of 400 blocks followed in ten minutes, each block's state held half a second after the time in its header (median
  0.49 s, the slowest 0.74 s) with nodes 25 ms away; 0.85 s, and three at the most, with nodes 200 ms away;
* the same as two public JSON-RPCs at the same blocks, in 270 words of the pools and 720 slots at random.

A block is followed if two nodes named it and the producer whose turn it is sealed it. Whose turn it is, and which
blocks are final, the chain's own state does not say (any more). Polygon's second chain, Heimdall, does; it is asked
over HTTPS and proved from one trusted header of it on, by the signatures of two thirds of the stake.

What it took was less than thought: the Ethereum node's code carried over, and what differs by chain is now in one place
(`crates/cli/src/chains.rs`). The milestones' 99 votes need not be fetched and counted: Heimdall's state says the same
with one proof.

**BSC** lets strangers in too, and gave a large v3 pool whole: 189,394 slots (10.2 MB) in 4.3 s (found, and measured
again by a checker). To do: its rule for the head -- the validators' BLS votes in each header, which make a block final
two blocks later, 0.9 s -- and the pace: a block every 450 ms, and a state is served for 128 of them, 58 s. BSC trades
$702M a day, Polygon $97M.

### 5. What a transaction's sender needs, on every chain

`part` sends and confirms (both sequencers read a transaction of a key that owns nothing, and refused it for want of
funds; its way into a block was tried against a sequencer of the tests' own). To add: nonces counted here (a gap is held
one second on Arbitrum's chains, then refused); the tip, which orders every block there now; the fee for the bytes on
the OP Stack (the formula was right for 26 of 26 transactions: found). **A real transaction needs the owner's word.**

### 6. A ladder of trust down from Ethereum

A sequencer's word is one party's. Ethereum says more, and this repo's Ethereum node can prove it:

| rung | says | when | state |
|---|---|---|---|
| signed | the sequencer said so | at once | built |
| the signer is the chain's | Ethereum's state names this key, in a block two thirds of its sync committee signed | every 5 minutes | built (`--ethereum URL --attested`) |
| asserted | a staked validator put this block's hash on Ethereum (on Robinhood only two named ones may) | 30-60 min | the hash recomputed for both chains (found); about 150 lines |
| confirmed | nobody disputed it | 6.4 days | the same |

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

Left: Base, where nobody gives pages (section 3).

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

## What it costs

| | memory | network | disk |
|---|---|---|---|
| `part`, 4 to 6 pools of one rollup | 30-105 MB after five minutes, 80-140 MB after half an hour | 125-505 KB/s of proofs, a third to a half of it for the forecast; the feed beside | none |
| the same, some of them whole | 29 MB more for 100,000 slots | 7 to 12 MB once for 100,000 slots, then next to nothing more | none |
| `run`, Ethereum, 372 contracts whole | 0.6 GB | 260 KB a block | a snapshot file |
| `run`, Polygon, eight v3 pools and all of v4 whole | 0.23 GB | 40 KB a block; 85 KB/s with the gossip | a snapshot file |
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
