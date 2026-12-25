# SEND: pending transactions and one's own, from a node that holds part of the state

> Checked afterwards by others: [checks.md](checks.md) has what they corrected. It goes before what is written here.

Read 2026-12-22. Marks: [S] source read, [D] official docs, [M] measured here today, [C] measured earlier in the local cochain/evm-shard notes, [T] third party, [I] inferred. No transaction was sent. Working files: (working files, not kept: `send/`).

Client versions read: geth v1.17.11, reth v2.12.1, Nethermind 2.3.0, Besu 26.12.1, bsc v1.8.3, bor v2.13.2, avalanchego v1.15.4, nitro v3.13.0, op-geth v1.101702.3.

## 0. The short answer

| Chain | HEAR pending | SEND | A verdict comes from |
|---|---|---|---|
| Ethereum | devp2p; about half of what lands | full tx pushed to every eth session; or builders by HTTPS | own hash echoed by a peer it was not sent to; the block |
| Arbitrum One | nothing public | `https://arb1-sequencer.arbitrum.io/rpc` | the HTTPS answer, then the signed feed |
| Robinhood | nothing public | `https://sequencer.mainnet.chain.robinhood.com` (AWS us-east-2) | the same |
| Base | nothing public | `https://mainnet-sequencer.base.org`, also conditional on pool slots | block gossip, every 200 ms |
| OP, Unichain, Ink | nothing public | their sequencer hosts, section 4 | subblocks/flashblocks, block gossip |
| BSC | devp2p, but builders make >96% of blocks | devp2p and builders' HTTPS | block, 450 ms |
| Polygon | devp2p, few public peers | devp2p, or the private endpoint | block |
| Avalanche C | its own p2p, not devp2p | RPC, or its own p2p | block |

What a part-node must add to hold for itself to send without an RPC:
- **Ethereum:** its own account, and the head header.
- **Arbitrum chains:** its own account and about 12-30 slots of one address (section 5.1).
- **OP Stack:** its own account and 4 slots of one address (section 5.2).

With those, the exact L1 fee was reproduced for 45 of 45 Arbitrum and 26 of 26 Base transactions [M].

| Question | From this topic |
|---|---|
| HEAD | not answered here. SEND needs only the head's base fee, gas limit and timestamp |
| TAKE | own account by proof; the fee slots by the same `eth_getProof` as the pools |
| FOLLOW | public pending is a hint, never a source of state: half of the flow and 9 in 10 swaps are missing |
| RUN | gas estimate by revm over the held closure, then the fee formulas below |
| SEND | this file |

## 1. Ethereum devp2p

### 1.1 What each client does with a transaction [S]

| | geth 1.17.11 | reth 2.12.1 | Nethermind 2.3.0 | Besu 26.12.1 |
|---|---|---|---|---|
| Sends in full | to ceil(sqrt(peers)), if ≤4,096 B | to round(sqrt(peers)), any size (soft 128 KiB a message) | **only its own local txs**, to all | to round(sqrt(peers)) |
| Which peers | siphash(self, peer, **sender**, key): same sender, same peers | map order | | random |
| Others get | hash at once | hash at once | hash, on a **1,000 ms timer** | hash |
| On hearing a hash | waits **500 ms** for a push, then asks; 5 s timeout | asks **at once** if the peer is idle | asks at once; retry after 3,500 ms | asks on a 500 ms task |
| Max peers | 50 (16 dialled, 34 inbound) | 100 out, 30 in | 50, a third kept for outbound | 25 |
| A useful peer is kept | **yes**, see 1.3 | no: random drop | no | no |
| Blob tx in full | **disconnect** | announce only | announce only | announce only |

Files: geth `eth/handler.go`, `eth/fetcher/tx_fetcher.go`, `eth/handler_eth.go`, `eth/dropper.go`, `eth/txtracker/tracker.go`; reth `crates/net/network/src/transactions/`; Nethermind `TxBroadcaster.cs`, `TxFloodController.cs`, `RetryCache.cs`; Besu `TransactionBroadcaster.java` and the `eth/transactions` package.

**The square root is a rule for senders, not for receivers.** No client objects to a stranger who pushes in full. So one's own transaction goes in full, in one `Transactions` message (0x02), to **every** session at once. Announcing it instead costs up to 500 ms at each geth, and was asked for only 1.9% of the time (125 of 6,616; far node 22 of 3,129) [C].

### 1.2 What gets a sender dropped [S]
- **geth**
  - Disconnects for: a blob tx in full, a duplicate hash within one message, more than 5,000 txs in a message, more than 10 MB, an announced type that is wrong, an announced size off by more than 8 B, bad KZG.
  - If over 25% of a batch of 128 is refused, it sleeps 200 ms. Known, stale-nonce or poor-balance txs cost no more than that.
  - While not synced it silently ignores transactions.
- **reth**: penalty only for txs invalid by consensus (chain id, type, intrinsic gas); already seen costs 0; ban below -50*1024.
- **Nethermind** is the strict one, over 60 s windows:
  - one `Invalid` tx: disconnect;
  - over 10 not-accepted txs a second (**already known counts**): about 89% of that peer's gossip ignored;
  - over 100 a second: disconnect;
  - ≥4,096 announced hashes requested, with under about 8% of 128 samples answered in two windows: disconnect.
  - Therefore never push the whole heard pool at Nethermind, and always be able to serve what was announced.
- **Besu**: malformed RLP disconnects; txs in messages older than 60 s are discarded.

### 1.3 Earning a place at geth [S]
Every 3-7 min a full geth drops one random peer older than 10 min. The top 10% per category per pool are protected: with 34 inbound, 3 by finalized inclusions and 3 by recent; with 16 dialled, 1 and 1.

- Credit goes to the **first peer whose delivery the pool accepted**, pushed or fetched, once the tx is in a block, and only if it arrived before the block's time.
- EMA alpha is 0.05 a block for recent and 0.0001 for finalized (half-life about 23 h). Statistics are lost on disconnect.
- So relaying early, whole, valid transactions is what keeps an inbound slot. Relaying by hash earns little: geth waits 500 ms and someone else has usually pushed.
- In since v1.17.5 (PR 34702). Reth's rotation explicitly has no such protection.

### 1.4 How fast, and how to see it
- 95% of txs went from the first to the last of 4 nodes (US, Germany) within **0.468 s**; two nodes covered ≥99.79%. [arXiv 2607.22040](https://arxiv.org/abs/2607.22040), July 2026, data of September 2025 [T].
- A node with 6,000 peers heard **blocks** only 20-40 ms before the median (ethPandaOps, January 2026) [T]. More sessions buy certainty, not much time.
- Public txs then wait: first heard to block timestamp p10 1.6 s, p50 6.8 s, p90 18.3 s; 84.7% within 12 s [M, section 2.1].
- ethPandaOps, 2026-07-13: a tx public for ≥8 s and competitively priced was left out of the next block 3.03% of the time, 1.63% in their last 30 days [T].

**To see it spread:** push to N-k sessions and keep k silent. When a silent peer announces or pushes the hash, the network has it. The k first-echo times are the propagation measurement. No eth message returns a verdict, so silence from all k after about 2 s means refused everywhere or stuck [I].

### 1.5 webtx/1: made for exactly this, and not deployed [S][M]
Geth has a separate door for strangers to submit transactions over QUIC/WebTransport (PRs 35950, 36092, 36261, November 2026; spec merged into ethereum/devp2p 2026-12-08, `execution/webtx.md`, `transport/webtransport.md`).
- Own budget of 100 connections, 8 per IP, **outside maxpeers**. No node key needed.
- HTTP/3 extended CONNECT to `/devp2p`, header `WT-Available-Protocols: webtx/1`. Frame: 1-byte id, 3-byte big-endian size, snappy body.
- `TxSubmit` 0x00: 1-16 txs, ≤256 KiB, no blobs, within 10 s.
- `TxResult` 0x01: one code a tx: 0 OK, 1 known, 2 nonce, 3 fee, 4 price too low, 5 funds, 6 gas limit, 7 pool, 8 invalid. **The only pool verdict a stranger can get.** Any non-OK code: 5 min cooldown for the IP in the source.
- Off unless `--quic.port` is set; then the ENR has a `quic` key.
- **Measured: 0 of the 1,000 mainnet records in [ethereum/discv4-dns-lists](https://github.com/ethereum/discv4-dns-lists) of today carry `quic`.** A list of 1,000 is not a crawl, but do not build on this yet.

### 1.6 Coming
- **EIP-8077** (sender and nonce in announcements): draft, "considered" for Hegotá; no client has it. It would let a taker fetch only the senders it cares about.
- **eth/72** (EIP-8070, sparse blobpool): in geth now. Announcements carry a custody mask; blob data moves as cells (0x14/0x15). A sender of ordinary txs can ignore it.

## 2. Private flow

### 2.1 How much is private [M]
Flashbots' [Mempool Dumpster](https://mempool-dumpster.flashbots.net/) of 2026-12-17 (995,499 txs) joined with 70 random blocks of that day (18,180 txs):

| | Heard publicly before the block |
|---|---|
| all | **45.5%** (4.8% only at or after it, ~50% never) |
| plain transfers | 57.0% |
| calls | 39.9% |
| no tip | 0.0% of 593 |
| Titan (34 blocks) | 36.4% |
| Quasar (18) | 48.8% |
| BuilderNet (10) | 52.3% |
| Eureka (3) | 59.0% |
| self-built or unnamed (2) | 94.0% |

Limits: one day; only txs first heard that day; the dumpster also takes commercial feeds, so a plain node hears less. It agrees with the local measurement of 2026-12-10: 38-41% before, 54-58% never, **89-90% of swaps never** [C]. Earlier: 31.8% private in November 2024, 50.1% in February 2025 ([arXiv 2512.17602](https://arxiv.org/abs/2512.17602)) [T].

**Consequence:** on Ethereum pending txs cannot predict a pool's next state. They are worth hearing for the 10% of swaps seen, for fee estimates, and for relay credit.

### 2.2 Where to send privately [D]

| Who | Endpoint | Methods | Notes |
|---|---|---|---|
| Titan | `https://rpc.titanbuilder.xyz`, better `us.` `eu.` `ap.rpc.titanbuilder.xyz` | `eth_sendRawTransaction`, `eth_sendPrivateTransaction`, `eth_sendBundle` | 50 req/s; us-east-1, eu-central-1, ap-northeast-1 |
| BuilderNet | `https://rpc.buildernet.org`, `direct-us.` `direct-eu.` `direct-ap.buildernet.org` | `eth_sendRawTransaction`, `eth_sendBundle` | `X-Flashbots-Signature` by any key; 1,000 requests in 10 s, ten NEW connections a second, ten at once ([its page](https://buildernet.org/docs/send-orderflow), read 2026-12-25); kept until the nonce moves; bundles can target slots and logs |
| Quasar | `https://rpc.quasar.win` | | from flashbots/dowg `builder-registrations.json` |
| Eureka | `https://rpc.eurekabuilder.xyz` | | same list |
| Flashbots Protect | `https://rpc.flashbots.net`, `/fast` | `eth_sendRawTransaction` | tries 25 blocks; `/fast` shares with all registered builders |
| MEV Blocker | `https://rpc.mevblocker.io/fast` `/noreverts` `/fullprivacy` `/maxbackruns` | `eth_sendRawTransaction` | site names four of its "5 endpoints" |

Titan, Quasar and BuilderNet built 62 of the 70 sampled blocks (89%) [M, small sample]. Three requests in parallel therefore reach most blocks without a middleman. Privacy then rests on three parties' word.

### 2.3 What ePBS and FOCIL change
- **FOCIL (EIP-7805) is off the table:** moved to "Declined for Inclusion" in Hegotá on 2026-12-11 (EIP-8081) and not in Glamsterdam. There is no inclusion-list right for public txs to plan on.
- **ePBS (EIP-7732)** comes with Glamsterdam: Sepolia 2026-10-06, Hoodi 2026-12-15. The EIP leaves the mainnet date blank; Arbitrum's docs say 2027-01-26 "planned"; and **20 of 1,000 mainnet node records already announce fork time 0x6b58b057 = 2027-01-26 14:40:23 UTC** [M].
- For sending: builders become registered on chain and bid by gossip or directly; the relay leaves the trust path. The builder still picks transactions from its own pool, so **the endpoints above stay the way in** [I]. New for hearing: the bid (with block hash) comes with the beacon block and the payload later, and a payload can be withheld. A tx is included only once the payload is revealed.

## 3. Other L1s

**BSC** (450 ms blocks: 45.000 s for 100 blocks [M])
- Forwarding is geth's: sqrt push by sender hash, ≤4,096 B, others by hash. `BroadcastTransactions` uses `allNonEVNPeers()`: validator-network peers are skipped. A peer can declare `DisablePeerTxBroadcast` in the upgrade status [S `eth/handler.go`].
- 48Club 56.7% and BlockRazor 39.8% of builder blocks; fallback to a validator's own pool <0.02% ([arXiv 2602.15395](https://arxiv.org/abs/2602.15395), February 2026) [T]. A tx gossiped on devp2p lands because those builders listen too.
- Send to both:
  - `https://puissant-builder.48.club` (`eth_sendPrivateTransaction`, `eth_sendRawTransaction`, `eth_sendBundle`);
  - BlockRazor `https://{tokyo,frankfurt,virginia,dublin}.builder.blockrazor.io` (needs a key), or keyless `https://bsc.blockrazor.xyz/fullprivacy`;
  - bloXroute `https://bsc-builder-*.blxrbdn.com`.
  - Registry: [bsc-mev-info `mainnet/builder-list.toml`](https://github.com/bnb-chain/bsc-mev-info).
- About 150 pending tx/s heard from two sessions [C]. Private share: no measurement found.

**Polygon**
- bor v2.13.2 gossips like geth by default. Flags: `disable-tx-propagation`, announce-only, `relay.enable-private-tx`, `relay.bp-rpc-endpoints`. Private and conditional txs are never gossiped [S].
- A small elected set of producers builds (VEBloP), and a private mempool endpoint opened on 2026-04-02 ([blog](https://polygon.technology/blog/polygon-launches-private-mempool-mev-protection-is-now-a-one-line-integration)). The post does not give its URL.
- Only one public bor peer gave txs (~35/s) [C]. Pool price floor 25 gwei.

**Avalanche C-Chain:** not devp2p. Transactions move by avalanchego's own p2p (`TxGossipHandlerID`): push every 100 ms to 100 validators and the top 90% of stake; bloom-filter pull every 1 s [S `vms/evm/sae/vm.go`, `network/p2p/gossip/system.go`]. Hearing them needs a client for that protocol; submit by RPC. The Helicon upgrade (execution apart from consensus) was scheduled for 2026-09-22 15:00 UTC.

**Gnosis:** ordinary public devp2p pool, plus optional Shutter: the encrypted tx goes into a sequencer contract on chain and is decrypted at the slot of a registered proposer ([spec](https://github.com/gnosischain/specs/blob/master/shutter/high-level.md)). Inclusion averaged about 3 min in 2024; no newer figure found. devp2p sending not tried.

**Berachain:** bera-reth v1.4.6 is built with the Reth SDK, so reth's rules in 1.1 should hold [I]. Not measured.

## 4. Rollups: the shortest way to the sequencer

Tested with `eth_sendRawTransaction("0x")`, which is refused as "typed transaction too short" and so shows the method is open without sending anything. From a machine whose Cloudflare exit was Stockholm [M]:

| Chain | Endpoint | Behind | TCP / whole call | Methods |
|---|---|---|---|---|
| Arbitrum One | `https://arb1-sequencer.arbitrum.io/rpc` | Cloudflare | 3 / 165 ms | raw; `…Conditional` until 2027-01-17; `…Sync` answers but docs say RPC nodes only |
| Robinhood | `https://sequencer.mainnet.chain.robinhood.com` | **AWS us-east-2 (Ohio), no CDN** | 122 / 370 ms | raw, `…Sync`, `…Conditional` answered |
| Base | `https://mainnet-sequencer.base.org` | Cloudflare; docs hint us-east-1 | 4 / 159 ms | raw, **`base_sendRawTransactionValidity`**; `…Sync`, `eth_sendBundle`, `eth_chainId` refused (403) |
| OP | `https://mainnet-sequencer.optimism.io` | Google | 26 / 88 ms | raw |
| Unichain | `https://mainnet-sequencer.unichain.org` | Google | 110 / 337 ms | raw |
| Ink | `https://rpc-gel.inkonchain.com` (registry gives the same as its RPC) | Google | 28 / 101 ms | raw |

Hosts from the vendors' docs and [superchain-registry](https://github.com/ethereum-optimism/superchain-registry/tree/main/superchain/configs/mainnet). TLS setup is two of the three round trips, so **a warm connection cuts Robinhood from 370 to about 125 ms** [I from the timings]. Rate limits exist everywhere; no vendor publishes a number for the sequencer host.

### 4.1 Ordering now

| Chain | Block | Order | Since |
|---|---|---|---|
| Arbitrum One | 250 ms, 2 rounds of 125 ms | **priority fee per round**, ties by arrival | PGA replaced Timeboost 2026-09-23 |
| Robinhood | 100 ms, 1 round | priority fee; no-tip txs after | PGA replaced first-come 2026-12-17 17:15 UTC |
| Base | 200 ms, full blocks | priority fee, from a **snapshot of the pool taken when the block starts** | Denim 2026-11-05 |
| OP | 2 s, 200 ms subblocks | priority fee; the stake experiment ended by its own terms four weeks after 2026-05-26 | |
| Unichain, Ink | 1 s, 200 ms flashblocks (Unichain) | priority fee [T for Unichain; not confirmed for Ink] | |

Arbitrum and Robinhood [D docs.arbitrum.io/how-arbitrum-works/priority-gas-auction, docs.robinhood.com/chain/priority-gas-auction; S nitro `execution/gethexec/sequencer.go`, `pga/`]:
- Bid = min(maxPriorityFee, maxFee - baseFee). It is really **charged**, on execution gas (gasUsed - gasUsedForL1), also when the tx reverts.
- A waiting tx gets a boost each round, smaller for large txs.
- Queue 10,000, timeout 12 s. **A nonce gap is held for only 1 s.** Replacement needs +10% on both fees. Max tx 95,000 B, 32M gas.
- `eth_sendRawTransaction` answers after execution today, so its error is the verdict. Announced 2026-10-28, not live: it will answer at admission. **Take confirmation from the feed, not from the answer.**
- `eth_getTransactionCount("pending")` equals latest: count nonces locally.

Base ([transaction ordering](https://docs.base.org/specifications/transactions/transaction-ordering.md)) [D]:
- Block B starts at T, reaches a good node at about T+120 ms, and B+1's snapshot is at T+200 ms. That leaves about **80 ms** to react, only from near us-east-1.
- Nothing can enter a block already being built, whatever it pays.

### 4.2 Conditional sending on pool slots
**Base: `base_sendRawTransactionValidity(rawTx, {validity:[...]})`** on the public sequencer endpoint, keyless; it answered with a parse error for an empty tx [M]. Docs: [method](https://docs.base.org/specifications/build-transaction/base_sendRawTransactionValidity.md), [predicates](https://docs.base.org/specifications/build-transaction/predicates-and-safety.md).
- Predicates on `storage` (address, slot, mask, op, value), `balance`, `nonce`, `block_number`; ops `< <= = != > >=`; up to 64.
- Checked against state **immediately before the tx would run**. False means it stays pending, unpaid.
- A `block_number` upper bound within 60 s is required. No EIP-7702 senders.
- This fits a node that holds pool slots: "run only while slot0's price bits are in this range". Uniswap v3 `slot0` is slot 0; mask 0xff..ff (160 bits) is sqrtPriceX96.

Arbitrum's `eth_sendRawTransactionConditional` (known accounts and slots) ends on One and Nova on 2027-01-17. The Robinhood host still answers the method [M]; no end date for Robinhood was found.

### 4.3 Paid and third-party paths
- **Fast Feed** (Arbitrum One from 17 USDG a day; Robinhood from 0.0007 WETH an hour): each tx with receipt and **logs** as executed. It comes after ordering and shows no pending txs, so it helps FOLLOW, not SEND.
- BlockRazor Robinhood relay (`https://{eu,us,ap,ap2}.robinhood.blockrazor.io`, free at 1 tx per 5 s): its own test against the official **RPC** endpoint won 60-70% of same-nonce races [T]. Not compared with the sequencer host.

## 5. Building and checking one's own transaction with no RPC

### 5.1 Arbitrum One and Robinhood: slots
All at **`0xA4B05FffffFffFFFFfFFfffFfffFFfffFfFfFFFf`** (ArbOS state). Rule [S `arbos/storage/storage.go`]: `slot(space, n) = keccak(space ‖ be32(n)[:31])[:31] ‖ last byte of n`; `sub(space, id) = keccak(space ‖ id)`; the root space is empty. Slot addresses are **the same on every ArbOS chain**. Both chains run ArbOS 61. Read by one `eth_getProof` each at blocks 535,803,934 and 144,450,471, and compared with `ArbGasInfo` [M].

| Slot | What | One | Robinhood |
|---|---|---|---|
| `0x15fed0451499512d95f3ec5a41c878b9de55f21878b5b4e190d4667ec709b400` | ArbOS version | 61 | 61 |
| `…b403` / `…b406` | network / infra fee account | | |
| `…b407` | brotli level | 1 | 1 |
| `…b40b` | collect tips | 1 | 1 |
| `0xa9f6f085d78d1d37c5819e5c16c9e03198bd14e08cd1f6f8191bc6207b9e9707` | **L1 price per unit** (wei) | 29,013,636 | **0** |
| `0xe54de2a4cdacc0a0059d2b6e16348103df8c4aff409c31e40ec73d11926c8202` | **base fee of the next block** | 20,000,000 | 20,182,000 |
| `…8203` | minimum base fee | 20,000,000 | 20,000,000 |
| `…8207` | gas limit per tx | 32,000,000 | 32,000,000 |
| `0x52232757544c763eb1c1511dc67b97f352c88a089b72a204b89e1c66fc278300` | number of gas constraints | 6 | 2 |
| `0x3f7acd5dfea0f400b20ee8227e84b8c9f0440358ededd3c2043024a948526400` +0/+1/+2 | constraint 0: target / window / backlog | 60M / 9 / .. | 60M / 15 / .. |
| `0xb030e80be1d37b800ea9902aab7481a1eea35835f84698282506b483b7472100` +0/+1/+2 | constraint 1 | 41M / 52 | 15M / 86,400 |
| `0x15feb681c0d80d6dd4522f2158aecf87aabe907423539f227812e8c90210b400` | constraint 2 | 29M / 329 | |
| `0x8ecee7fb465f53613bd7b42d2402ed3df2f6042d126f420232661aac17f0f200` | constraint 3 | 20M / 2,105 | |
| `0x17650a1d3a10f7c15c10bf5564cdb9520ed027a69d8e5c570fc89bdfeb692500` | constraint 4 | 14M / 13,485 | |
| `0xc2af9c3b011102e7665469ff70f63acdc0d1477bd7c96edb90ab98e73d499f00` | constraint 5 | 10M / 86,400 | |
| `0xefc8dd7022cc6868c21a903d9f02794bd02dbc621457d359f75e9f68bc7b1100` | features; bit 0 = EIP-7623 calldata floor | 0 | 1 |

`…8204` (legacy gas backlog) is not used while constraints exist.

**The next base fee is known before the block.** `ProduceBlock` copies slot `…8202` of the parent state into the new header [S `arbos/block_processor.go`]. Checked: the slot after block N equalled `baseFeePerGas` of N+1 on both chains, while N's own header differed (20,032,000 / 20,000,000 and 20,180,000 / 20,182,000) [M].

To go further ahead, for each constraint: backlog = max(0, backlog + gas used - target × seconds passed); exponent = sum of backlog/(window × target) in basis points; base fee = minimum × exp(exponent), 4-term approximation, exponent capped at 8.5 [S `l2pricing/model.go`].

**L1 fee, exact** [S `l1pricing.go`, `tx_processor.go`]:
```
units      = 16 * len(brotli(level 1, window 22, signed tx bytes))
posterGas  = pricePerUnit * units / effectiveGasPrice   # with the tip, since tips are collected
gasUsed    = posterGas + EVM gas
```
**45 of 45 txs in 3 blocks matched `gasUsedForL1`** with the system libbrotlienc 1.1.0 [M]. On Robinhood the price is 0 now, so there is no L1 part; hold the slot, it can change. After Glamsterdam the DAO raises One's floor per token 10→16 and per-batch gas 210,000→480,000; the price slot follows by itself.

**Gas limit:** revm over the held closure, plus posterGas computed at a lower gas price than expected. Nitro's own estimate uses max(7/8 × price, minimum) and pads the L1 cost.

### 5.2 OP Stack: slots
All at **`0x4200000000000000000000000000000000000015`** (L1Block), set by the first tx of each block [S op-geth `core/types/rollup_cost.go`]. Checked against `GasPriceOracle` on Base, OP, Unichain and Ink [M].

| Slot | Bytes, big-endian | What |
|---|---|---|
| `0x1` | whole | L1 base fee |
| `0x3` | [16:20] base fee scalar, [20:24] blob base fee scalar, [24:32] sequence number | Base 2,269 / 1,055,762; OP 5,227 / 1,014,213; Unichain 2,000 / 900,000; Ink 4,424 / 810,831 |
| `0x7` | whole | L1 blob base fee |
| `0x8` | [18:20] DA footprint scalar, [20:24] operator fee scalar, [24:32] operator fee constant | operator fee 0 on all four; DA scalar 148 Base, 400 the others |

```
size  = max(100e6, 836500 * FastLZ(signed tx bytes) - 42585600)
l1Fee = size * (16 * baseFeeScalar * l1BaseFee + blobScalar * l1BlobBaseFee) / 1e12
total = gasUsed * price + l1Fee + operatorFee
```
**26 of 26 txs of a Base block matched the receipt's `l1Fee`** [M]. The FastLZ length must be the Solady/op-geth variant that re-reads 24 bits for each hash; an almost-right one passed 37 of 47. The slots move with the L1 origin, so leave a margin for the next block. Operator fee since Jovian = gas × scalar × 100 + constant (Isthmus: gas × scalar / 1e6 + constant); 0 on all four today.

**Next L2 base fee:** EIP-1559 from the parent header with the parameters in `extraData`: version (1 B), denominator (4), elasticity (4), minimum base fee (8). Base `0x01 000003e8 00000005 00000000004c4b40` = 1000, 5, 5,000,000 wei: at most +0.4% / -0.1% a block [D]. Since Jovian the parent's DA footprint also counts (header `blobGasUsed`).

The OP Stack's Lagoon fork (OP, Unichain, Ink: 2027-01-11 16:00:01 UTC) allows sequencer-given gas refunds in a final 0x7D tx. A receipt can then be lower than an estimate; the docs say not live yet.

### 5.3 Ethereum
- **Own account:** nonce and balance by proof at the head. Between proofs: own nonce from own txs in block bodies; balance also moves by internal transfers that leave no log, so prove again before signing. **From Glamsterdam the block access list gives nonce and balance after each change**, checked by the header hash.
- **Next base fee:** EIP-1559 from the head header; exact. A maxFee of 2× base fee covers 5 full blocks in a row (1.125^5 = 1.80, ^6 = 2.03).
- **Caps:** 2^24 = 16,777,216 gas a tx (EIP-7825, final; from Glamsterdam it binds execution gas only, state gas comes on top, EIP-8037). Geth pool: 16 pending slots an account guaranteed, 64 queued, price bump 10%, minimum tip 1 wei. **Besu: minimum price 1,000 wei. Nethermind re-sends own txs only if maxFee ≥ 70% of base fee.**
- **Gas changes at Glamsterdam** (EIPs in last call):

| | Now | Glamsterdam |
|---|---|---|
| Intrinsic, plain call to a contract | 21,000 | 12,000 + 3,000 (+6,000 with value) |
| Cold account | 2,600 | 3,000 |
| Cold slot read | 2,100 | 2,100 |
| Changing an existing slot | 2,800 | **10,000** |
| New slot (0→x) | 20,000 | 10,000 + state gas 64 × 1,530 = **97,920** |
| New account | 25,000 | state gas 120 × 1,530 = 183,600 |
| Clearing refund | 4,800 | 11,616 |
| Calldata floor per token | 10 | 16 |

EIPs 2780, 7976, 7981, 8037, 8038. **Any hard-coded gas limit for a swap breaks**; estimate with the fork's rules from its timestamp on.

### 5.4 Token side
Hold as well the sender's balance and allowance slots: `keccak(owner ‖ p)` and `keccak(spender ‖ keccak(owner ‖ q))`, with p, q per token. Do not guess them: run `balanceOf` once in revm and record the slot read. Together with the pool's slots this makes the local run of one's own swap complete.

## 6. Being dialled

- **geth** only dials candidates whose ENR has an `eth` entry with a compatible fork id (`NewNodeFilter`). discv4 and discv5 are both on. The entry is `[[forkhash, forknext], ...]` [S `eth/protocols/eth/discovery.go`].
- **reth** can enforce the fork id in the ENR; off by default. Nodes may still come without one, and are judged at Status.
- geth and reth accept one inbound connection per IP per 30 s, so many identities on one address do not help quickly.
- **Mainnet fork id now `07c9462e`, next 0** for 980 of 1,000 listed nodes; 20 have next `6b58b057` [M]. **Update the record before 2027-01-26**, or it stops matching.
- Of the same records: 145 have IPv6, 713 `snap`, 0 `quic`.

Measured [C]:

| Network | Result |
|---|---|
| Ethereum, TCP 30303 | 42 inbound in the first 15 min, mostly ended at once |
| Ethereum, dialling out | 1,440 dials in 11 min, 1,245 "too many peers" |
| Base, 9222 (consensus gossip) | 47 inbound in 15 min, two held 301 and 364 s |
| Polygon, 30304, discv4 | 1,231 pinged, 1,148 bonded, record fetched 117 times, 0 bor nodes dialled in within 10 min |

Why it matters: when we dial a geth node we compete for its 34 inbound slots, which are full. A node that dials us uses one of its own 16 dialled slots, and it chose us [I].

## 7. Proposals, best first

1. **One signer door, two paths.** Input: signed bytes and "public" or "private". Check nonce, balance, fee and simulated result against the part first.
   - Public: full push to all eth sessions except k = 3-5 held back as echo detectors.
   - Private: Titan regional, BuilderNet, Quasar in parallel.
   - Rebroadcast each block until the nonce moves.
2. **Hold the fee slots** of sections 5.1 and 5.2 as ordinary slots of the part. Cheap, exact, removes `eth_gasPrice`, `eth_estimateGas` and fee oracles.
3. **Rollup sender:** one warm HTTP/2 connection to each sequencer host, local nonce counter, tip chosen per round, confirmation from the signed feed or block gossip. For Robinhood run it in us-east-2, for Base in us-east-1.
4. **Base validity transactions on held pool slots.** Test on Sepolia first.
5. **Relay heard txs whole to geth, reth and Besu**, only ones whose sender check passes, with at most a few a second to Nethermind. Measure session life against a control group; this is the test of section 1.3.
6. **Propagation experiment** (needs the user's word: it spends gas). 10 self-transfers from a fresh account, alternately pushed to 5, 20 and all sessions; record echo times and inclusion delay.
7. **BSC as a second target of the public path**, same code as geth's, plus 48Club and BlockRazor.
8. **webtx/1 client:** wait. Check weekly how many records carry `quic`.

## 8. Not found or not done
- Published rate limits of any sequencer endpoint; sequencer regions of Arbitrum One and OP.
- The time from submission to inclusion on any chain, measured: needs a transaction.
- A 2026 figure for BSC's or Polygon's private share; the URL of Polygon's private endpoint.
- Shutter's share of Gnosis validators in 2026; any measurement of Berachain.
- How many nodes in the whole network run webtx; only the 1,000-node list was checked.
- Ink's ordering rule and its flashblocks from a primary source.
- The OP Mainnet fee check against receipts: its public RPC answered 403 on `eth_getBlockReceipts`. The formula is the same as Base's.
- Whether pushing whole really lengthens sessions with geth: read in source, not measured.
