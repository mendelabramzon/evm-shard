# Arbitrum Nitro: what it gives a node that holds part of the state

> Checked afterwards by others: [checks.md](checks.md) has what they corrected (here: nitro-5, nitro-8, nitro-16, nitro-19). It goes before what is written here.

Read 2026-12-22. Source: `OffchainLabs/nitro` v3.13.0 (commit `b72783f`, newest public release) and its go-ethereum submodule `282af63`. The public endpoints say `v3.14.0-rc.1`; that tag is not in the public repository (404).
Marks: **[S]** read in source, **[D]** official docs, **[M]** measured here, **[T]** third party, **[I]** inferred. Links: N = https://github.com/OffchainLabs/nitro/blob/v3.13.0/ , G = https://github.com/OffchainLabs/go-ethereum/blob/282af63b9086edbad2ec015ab27dfac48b1ac483/

## 0. The five answers

| | Answer | State |
|---|---|---|
| HEAD | The feed. The sequencer signs the L2 block hash with each message. The header (state root) comes from any RPC and is checked by its hash. | Works on both chains, 5 of 5 blocks [M] |
| TAKE | `eth_getProof` alone, with no snap peer and no list of slots: walk the storage trie with ground keys (section 4). | A 560-slot V3 pool taken whole from a public RPC in 5 requests; rebuilt root equal to `storageHash` [M] |
| FOLLOW | No block access lists, no p2p, no state-diff stream, and none planned that I found. Either run the block's transactions, or read `storageHash` and walk what changed. | Design in section 5; the following loop itself was not run |
| RUN | revm plus ArbOS rules; Rust crates exist in the Nitro monorepo (`crates/arbos`, `evm`, `precompiles`, `storage`, `state-root`). Business Source License 1.1. | Not built here |
| SEND | HTTPS to the sequencer or a public RPC. No gossip and no public mempool. | Nothing was sent |

## 1. The feed

### Message [S: N`broadcaster/message/message.go`]
```
{version:1,
 messages:[{sequenceNumber,
   message:{message:{header:{kind,sender,blockNumber(L1),timestamp,requestId|null,baseFeeL1},
                     l2Msg(base64), batchGasCost?, batchDataTokens?:{length,nonzeros}},
            delayedMessagesRead},
   blockHash?, signatureV2(base64, 65 bytes), blockMetadata?}],
 confirmedSequenceNumberMessage?:{sequenceNumber}}
```
Signed bytes, secp256k1 over keccak256 of, with no length prefixes:
`"Arbitrum Nitro Feed:" | chainId u64 | seq u64 | blockHash (if present) | blockMetadata | delayedMessagesRead u64 | kind u8 | sender 20 | L1 block u64 | timestamp u64 | requestId (if present) | baseFeeL1 minimal big-endian (if non-null) | l2Msg` (all big-endian).
`batchGasCost` and `batchDataTokens` are **not** signed.

- Signer recovered with this layout [M]: Arbitrum One `0xc1b634853cb333d3ad8663715b08f41a3aec47cc`, Robinhood `0xdaa526086787d9debe1d7f3ffdb1fe50cf8687f4`. The flag's help text says it is the batch poster's wallet [S].
- `blockHash` is optional in the format (nil when the result was not stored while refilling the backlog [S]). It was present in 50 of 50 sampled messages on each chain [M]. Treat a missing one as "no head".
- `blockMetadata`: version byte 0, then one bit a transaction for "timeboosted". All zero on Arbitrum One, `null` on Robinhood [M].
- Block number = seq + 22,207,817 on Arbitrum One, = seq on Robinhood [M].
- Rate [M]: Arbitrum One 3.82 blocks/s over 10,000 blocks, Robinhood 9.29.

### What the public front does, against the source

| | Source (stock relay) | Measured 2026-12-22 |
|---|---|---|
| Client without a sequence header | whole backlog, up to 240 messages a frame, from the second-to-last batch | about live only, one message a frame, both chains |
| `Arbitrum-Requested-Sequence-Number: n` | from n; all if n is older than the backlog | works 300 back on both |
| Requested number in the future | nothing until live | live messages begin at once |
| Compression | `Arbitrum-permessage-deflate` with a fixed dictionary; off by default | Arbitrum One: none, `permessage-deflate` or the Arbitrum one. Robinhood: 400 without compression, either name offered |
| `Arbitrum-Feed-Client-Version: 2` | needed only if the server requires it | accepted; not needed on Arbitrum One |
| `confirmedSequenceNumberMessage` | sent when batches are read back | none in about 6 s listens |

So the front is not the stock relay [I]. The docs say the custom dictionary will be required soon [D: https://docs.arbitrum.io/run-arbitrum-node/sequencer/run-feed-relay]; dictionary file: N`wsbroadcastserver/dictionary.go`.

Limits: the docs ask for at most 2 upstream connections an endpoint and say a few disconnects a day are normal [D]. Stock limits (off by default) are 5 an IPv4, 20 a /48, 10 a /64, answer 429 [S].

### REST archive of the feed (new in v3.13.0; client in N`broadcastclient/backfill.go`)
- `GET /feed/v1/info` gives `{"chainId":42161,"feedVersion":1,"chunkSize":50}`.
- `GET /feed/v1/chunk/<seq, multiple of 50>` gives 50 signed messages. 404 not full yet, 410 evicted, 406 needs gzip, 400 not aligned.
- Live at `https://arb1.arbitrum.io`, `https://arb1-feed.arbitrum.io` and `https://rpc.mainnet.chain.robinhood.com` [M].
- Window held [M]: Arbitrum One about 600 messages (2.6 min), Robinhood about 5,350 (9.6 min).

This closes a socket gap with **signed** messages. Beyond the window only Ethereum's batches or an RPC's parent-hash chain remain.

### Reorgs [S]
A sequence number is never said twice on one connection: `broadcaster/backlog` drops seq <= its end, and the client connection skips seq <= the last sent. A sequencer reorg would show as a parent hash that does not match, a different hash on another feed, or a different batch on Ethereum. **Check `parentHash` at every header.** The secondary feeds are listed in N`cmd/chaininfo/arbitrum_chain_info.json` (`arb1-delayed-feed`, `arb1-feed-fallback-1..5`); Robinhood: `wss://delayed-feed.mainnet.chain.robinhood.com` [D].

### Fast Feed (paid, unsigned)
Each transaction with its receipt and logs as soon as it is executed, before its block closes. No state changes, no replay, tentative.

| | Arbitrum One [D] | Robinhood [D: https://docs.robinhood.com/chain/sequencer-feed] |
|---|---|---|
| Since | 2026-09-23 | 2026-12-17 17:00 UTC |
| Endpoint | `wss://arb1-txfeed.arbitrum.io/` | `wss://fast-feed.mainnet.chain.robinhood.com` |
| Round, target / max tickets | 24 h, 100 / 200 | 1 h, 25 / 200 |
| Floor | 17 USD (USDG) a day | 0.0007 WETH an hour |
| Tickets contract | `0x451DD62C26b753d07d6104aaC6865AaE73a6A598` | `0x4f3de96fc38e98df5EbFa626b0EAE67A4b491655` |

## 2. From a feed message to a block

Block = `[start tx 0x6A] + parsed txs`, each followed by the redeems it scheduled (0x68) [S: N`arbos/block_processor.go`, `arbos/parse_l2.go`, `arbos/internal_tx.go`].

- Start tx: `0x6A | rlp[chainId, data]`, data = `startBlock(l1BaseFee, l1BlockNumber, l2BlockNumber, timePassed)`, selector `0x6bf6a42d`. The l1BaseFee word was 0 in the two start transactions printed [M].
- Message kinds: 3 L2 message, 6 end of block, 7 funded by L1, 8 rollup event, 9 submit retryable, 11 initialize, 12 ETH deposit, 13 batch posting report. L2 kinds: 0 unsigned, 1 contract, 3 batch (u64 length prefixes, depth 16), 4 signed tx.
- Types, hash = keccak(type | rlp) [S: G`core/types/arb_types.go`]:

| Type | Fields |
|---|---|
| 0x64 deposit | chainId, L1RequestId, From, To, Value |
| 0x65 unsigned | chainId, From, Nonce, GasFeeCap, Gas, To, Value, Data |
| 0x66 contract | chainId, RequestId, From, GasFeeCap, Gas, To, Value, Data |
| 0x68 retry | chainId, Nonce, From, GasFeeCap, Gas, To, Value, Data, TicketId, RefundTo, MaxRefund, SubmissionFeeRefund |
| 0x69 submit retryable | chainId, RequestId, From, L1BaseFee, DepositValue, GasFeeCap, Gas, RetryTo, RetryValue, Beneficiary, MaxSubmissionFee, FeeRefundAddr, RetryData |
| 0x6A internal | chainId, Data |

**Header**: 16 RLP fields, ending at `baseFeePerGas`. No withdrawals, blob, requests or access-list fields [S, M].

| Field | Value |
|---|---|
| miner | message sender (`0xa4b0...73657175656e636572`) |
| difficulty / gasLimit | 1 / 2^50 |
| extraData | sendRoot |
| mixHash | sendCount u64, L1 block u64, ArbOS version u64, then byte 25 = 1 if tips are collected |
| nonce | delayedMessagesRead |
| timestamp | max(message, parent) |

Receipts are standard `[status, cumulativeGasUsed, bloom, logs]` with the type prefix. `gasUsedForL1` and `effectiveGasPrice` are not under the receipts root.

**Checked here** with a pure Python keccak, RLP, trie and secp256k1, on Arbitrum One blocks 535788867, 535788874, 535788887 and Robinhood 144414450, 144414475, all kind 3: signer recovered; feed hash = RPC hash; header hash rebuilt; transactions root rebuilt from the **feed's** transactions plus the start tx; receipts root rebuilt from the RPC's receipts. All true. ArbOS was 61 on both and the tips byte was 1. Kinds 9, 12, 13 and redeems were not tested.

So everything taken from an untrusted RPC can be checked against the sequencer's signature: header, state root, transactions, receipts, logs, and any `eth_getProof`. What the signature does not prove is that the sequencer is honest; Ethereum does that (section 7).

**How far the public RPC is behind the feed** [M, three tries each, asked d seconds after the message arrived]:

| d | Arb One header | Arb One proof | Robinhood header | Robinhood proof |
|---|---|---|---|---|
| 0, 0.1, 0.25 | 0/9 | 0/9 | 0/9 | 0/9 |
| 0.5 | 0/3 | 0/3 | 2/3 | 1/3 |
| 1.0 | 3/3 | 2/3 | 3/3 | 3/3 |
| 2.0 | 2/3 | 2/3 | 3/3 | 3/3 |

One round trip was about 0.13 s. Misses at 2 s mean some machines behind the endpoint lag [I]. **A follower that waits for the RPC's state is about 0.5 to 1 s behind the feed; only running the transactions itself removes that.**

## 3. No p2p
- Nitro sets `P2P.ListenAddr=""`, `NoDial=true`, `NoDiscovery=true` [S: N`cmd/nitro/nitro.go` lines 176-178]. No bootnodes found.
- The submodule has only upstream `eth` and `snap`; there is no `eth/protocols/arb` and no `arbitrum/handler_p2p.go`.
- Snap sync was dropped: https://github.com/OffchainLabs/nitro/pull/4419, merged 2026-02-26, "The snap sync effort was aborted, so this code is no longer needed." go-ethereum PR #275 is still open.

## 4. TAKE: a whole contract from `eth_getProof`

An exclusion proof carries every node down to where the path ends, including another key's leaf. A leaf gives the hashed key and the value. So one key whose hash starts with prefix P shows everything on path P, and keys can be found by hashing counters until each wanted prefix is met. Walk breadth-first; every branch names its children; every node is checked by its hash.

**Run here** on V3 pool `0x8b6149af984140bd3f8e158ccdcd05984a4ad0f5` (LINK/ARB 0.3%, Arbitrum One), block 535792109, from `https://arbitrum-one-rpc.publicnode.com` (which names itself Nitro commit `b72783f`):

| | |
|---|---|
| Slots found | 560, 781 trie nodes |
| Requests / JSON | 5 / 1.86 MB (3.3 KB a slot) |
| Hashes tried | 393,216 |
| Time | 20 s in plain Python, most of it hashing |
| Trie rebuilt from the leaves | equal to `storageHash` |

The first run had too few hashes, left 8 prefixes unvisited and the root did not match: the check does catch an incomplete take.

- Limit: 1,024 keys a call, on both public endpoints [M]. 1,000 keys took 0.9 s (Arb One) and 2.2 s, 5.2 MB (Robinhood WETH) [M].
- Slots are known by **hashed** key only. That serves the EVM (hash the asked slot, look it up), so a store keyed by hash is enough. Absence is proven too.
- The table of keys by prefix does not depend on the contract: compute once, use for all, on every EVM chain [I]. Prefix depth 6 needs some 10^8 hashes, which is minutes in Rust [I].
- Estimated cost [I]: 100,000 slots is about 400 MB of JSON in a few hundred calls. Fine for pools; not for WETH.
- The block must stay provable while walking. Earlier measurement: Arbitrum One answered 100,000 blocks back, Robinhood 100 but not 1,000 (about 11 s at the least). On Robinhood finish within that, or move the block and re-walk only changed branches.
- If slots are already known (from logs, or known layouts), ask for them directly and use the walk only for what the root says is missing.

## 5. FOLLOW

What exists: receipts and logs (checked), `storageHash` in each account proof (checked), and nothing that lists changed slots.

- **EIP-7928 is off by design**: `IsEIP7928` is `!c.IsArbitrum() && IsAmsterdam` [S: G`params/config.go` 875-915], and N`arbos/block_processor.go`:567 says "Arbitrum chains do not enable EIP-7928". Amsterdam's EVM changes arrive with ArbOS 70 without the block format. arb-reth returns an error for `eth_getBlockAccessList`, since its executor writes balances around the recorder [S: N`crates/rpc/src/api.rs` ~1002]. ArbOS 70 has no date that I found.
- Logs are a hint, not a proof: a contract can write without a log.
- Every block changes ArbOS storage and the history contract (start tx), so the state root moves in every block even when no watched contract does.

Loop proposed [I]:
1. Feed message: verify, extend the head.
2. Run its transactions on the part; take missing accounts and slots by proof on demand. This gives a provisional state at feed time.
3. About 1 s later take `eth_getProof(contract, predicted slots, block)`. Apply the predicted writes to the held trie; if its root equals `storageHash`, the part is exact and complete.
4. If not equal, walk only the branches whose hashes differ.

The proof does not have to be taken in every block: a match at block n covers all blocks since the last match for state at n. That keeps Robinhood's 9 blocks/s within public limits.

A full state root cannot be computed by a part-node cheaply: it needs every touched account. It is also not needed; the signed hash gives it.

## 6. Own node: what it adds and costs

| Source of touched state | Where | Note |
|---|---|---|
| `debug_traceBlockByNumber` + prestateTracer `diffMode` | debug namespace | direct answer to FOLLOW, one block late |
| `arbdebug_validationInputsAt(msg, target)` | N`arbnode/api.go`:109 | all preimages (trie nodes, code, headers); only if the block validator is set up |
| `execution.recording-database.mode=chain-tip` | new in v3.13.0 | records preimages while the tip is made; works with the path scheme |
| `debug_executionWitness` | G`eth/api_debug.go`:531 | present; not tried on Arbitrum |
| live tracers | `noop`, `supply`, `block_insert_times` | none streams state changes |

Public endpoints refuse all of these.

Sizes, from each snapshot's `metadata.json` at https://snapshot.arbitrum.foundation [M]:

| Arbitrum One | Bytes |
|---|---|
| pruned, hash scheme, 2026-12-11 | 2,872,626,206,720 |
| full, path scheme, 2026-12-12 | 2,846,949,386,240 |
| archive, path scheme, 2026-12-12 | 4,423,048,468,480 |

Docs: 64 GB RAM and 8 cores at least, local NVMe; about twice the snapshot's space while unpacking. An older docs figure is about 2.3 TB pruned. The August snapshot's metadata is gone, so **monthly growth was not measured**. No Robinhood snapshots there; Robinhood's docs say 8+ cores, 64 GB, "several TBs", built from genesis plus Ethereum blobs [D: https://docs.robinhood.com/chain/run-a-full-node].

### Other clients

| Client | State |
|---|---|
| arb-reth (Nitro monorepo, `bin/arb-reth`, `crates/`) | README: Sepolia supported, Arbitrum One "Planned"; built-in chain specs include `arb1`, `robinhood`. Execution only, driven by Nitro. `crates/state-root` computes a root through a `PreimageResolver`, so it runs on proofs, not a full database [S] |
| Nethermind plugin, https://github.com/ArbitrumFoundation/nethermind-arbitrum | 0.2.1 (2026-06-15), configs for Arbitrum One and Sepolia; needs Nitro beside it [T] |
| Erigon, https://hub.docker.com/r/erigontech/nitro-erigon | Sepolia; Arbitrum One "in progress and not yet publicly available"; last image 2026-03-30 [T] |
| https://github.com/nuntax/arbitrum-reth | Independent, MIT/Apache, has a Robinhood guide; now marked unmaintained and warns of state divergences. Its own run: 105 blocks/s against Nitro v3.11.2 at 27 on a 16-core, 64 GB VPS [T] |

None keeps part of the state or streams changes, as far as I found.

License: BUSL-1.1 on the Nitro crates. The production grant is for an interface to interact with and query a "Covered Arbitrum Chain". Whether Robinhood Chain is covered is unclear to me; becomes Apache-2.0 on 2030-12-31. Read it before linking them.

## 7. What Ethereum holds

| | Arbitrum One | Robinhood |
|---|---|---|
| Rollup | `0x4DCeB440657f21083db8aDd07665f8ddBe1DCfc0` | `0x23A19d23e89166adedbDcB432518AB01e4272D94` |
| SequencerInbox | `0x1c479675ad559DC151F6Ec7ed3FbF8ceE79582B6` | `0xBd0D173EEb87D57A09521c24388a12789F33ba96` |
| Bridge | `0x8315177aB297bA92A06054cE80a67Ed4DBd7ed3a` | `0xDf8755334ce7A73cCF6b581C02eA649AE3E864b3` |
| Delayed inbox | `0x4Dbd4fc535Ac27206064B68FfCf827b0A60BAB3f` | `0x1A07cc4BD17E0118BdB54D70990D2158AbAD7a2D` |
| New assertion every [M] | about 299 L1 blocks (1 h) | 149 to 210 L1 blocks (30 to 42 min) |
| Newest asserted block's age at posting [M] | 303 L1 blocks | 212 L1 blocks |
| Dispute period [M] | 45,818 L1 blocks (6.4 days) | same |
| Bond [M] | 3,600 WETH | 1 WETH |

`arbitrum_chain_info.json` still names Arbitrum One's old rollup `0x5ef0d09d...`; use the address above (it answered with current assertions [M]). Robinhood's docs speak of a permissioned validator set, while its contract answered `validatorWhitelistDisabled() = true` [M].

**Batches** [S: N`arbstate/inbox.go`]: 40-byte header of five u64 (min/max timestamp, min/max L1 block, delayed messages after), then a flag byte (0x00 brotli, 0x50 blob hashes, 0x20 zero-heavy, 0x80 AnyTrust, 0x01 DA certificate), then brotli of RLP segments: 0 L2 message, 1 the same brotli-packed, 2 delayed messages, 3 advance timestamp, 4 advance L1 block. Batches hold inputs, **not** block hashes.

**Assertions** [S: `OffchainLabs/nitro-contracts` `src/state/GlobalState.sol`, `src/rollup/RollupLib.sol`]: `AssertionCreated` (topic `0x901c3aee23cf4478825462caaab375c606ab83516060388344f0650340753630`) carries `afterState.globalState = {bytes32Vals: [blockHash, sendRoot], u64Vals: [batch, position]}`. In its data, word 13 is the block hash, 14 the send root, 15 the batch, 16 the position.
`stateHash part = keccak("Global state:" | blockHash | sendRoot | batch u64 | pos u64)`; `assertionHash = keccak(parent | afterStateHash | inboxAcc)`.
Checked [M]: asserted hash `0x0a7d8441...` is Arbitrum One block 535,766,859, its `extraData` equal to the asserted send root; asserted `0xbc68bc1e...` is Robinhood block 144,392,540.

Tie from Ethereum to the head, by strength:
1. **Confirmed assertion** (`latestConfirmed()`): about 6.4 days old.
2. **Posted assertion**: about 1 h old, backed by a bond; anyone honest can dispute it.
3. **Batch on Ethereum**: inputs fixed within minutes. Compare the feed's messages to the batch's segments. Ordering is then as final as Ethereum; the block hash still rests on execution.
4. **Signed head**: sub-second, sequencer's word.

A part-node links 4 to 2 by the parent-hash chain of headers between them: one hour is about 14,000 headers on Arbitrum One and 33,000 on Robinhood [I], cheap to keep as they pass.

## 8. SEND

| | Arbitrum One | Robinhood |
|---|---|---|
| Endpoint | `https://arb1-sequencer.arbitrum.io/rpc`, fallbacks `-fallback-1..5` [S, D] | `https://rpc.mainnet.chain.robinhood.com` [D]. No separate sequencer URL in the docs pages read |
| Order | Priority Gas Auction since 2026-09-23; Timeboost is off [D] | Priority Gas Auction since 2026-12-17 [D: https://docs.robinhood.com/chain/priority-gas-auction]. The overview page still says first come, first served |
| Rounds | 125 ms, two a 250 ms block | 100 ms, one a block |
| Pending transactions | private | private |

- Order is by `min(maxPriorityFeePerGas, maxFeePerGas - baseFee)`, ties by arrival. The tip is paid on L2 execution gas, also when the transaction reverts. Replacement needs +10% on both fees. Queue timeout 12 s.
- `eth_sendRawTransactionConditional` stops at the Arbitrum One sequencer on 2027-01-17 [D]. `eth_sendRawTransactionSync` will return earlier, a provisional receipt; mainnet "Early 2027" [D].
- "See pending transactions" is **not possible** on these chains. The nearest is the Fast Feed: already ordered and executed.

## 9. Proposals, best first
1. **Proof-walk taker** in Rust with one shared key table. Removes the need for a snap peer on Arbitrum chains and works on any chain whose RPC answers `eth_getProof`.
2. **Signed-head module**: feed signature, header hash, parent link, REST chunk backfill, second feed compared.
3. **Follow by storage root**: `eth_getProof` on the watched set once every k blocks, predicted slots from logs, walk on a mismatch. No execution needed; about 1 s behind.
4. **Run the feed's transactions** on the part for state at feed time, confirmed by step 3. Check that revm with ArbOS gas and L1 fee rules gives the receipt's `gasUsed` and logs before trusting it.
5. **Ethereum anchor**: read `AssertionCreated`, prove the block hash, link headers to the signed head; show each answer's level (signed, batched, asserted, confirmed).
6. Own Nitro node only if public proofs fail in practice: 2.8 TB and 64 GB, with `diffMode` traces as the change stream.

## 10. Looked for and not found
- Any p2p state protocol, bootnodes, or a plan to bring one back.
- A date for ArbOS 70, or any plan for access lists on Arbitrum.
- Monthly growth of Arbitrum One's database; size of Robinhood's.
- The server side of `/feed/v1` in the public repository (only the client).
- The source of `v3.14.0-rc.1`.
- A documented Robinhood sequencer endpoint for sending.
- A client that holds part of an Arbitrum chain's state.
- Not tested: blocks with retryables, deposits or batch reports; a walk on Robinhood; walks over 560 slots; the follow loop.
