# Chains whose peers serve state, witnesses or state changes

> Checked afterwards by others: [checks.md](checks.md) has what they corrected (here: chains-1, chains-2, chains-3, chains-4, chains-5, chains-7, chains-14, chains-16). It goes before what is written here.

Researcher key: `chains`. Measured 2026-12-22, 21:00-23:59 UTC, from one machine and one IP.
Each claim is marked: **[src]** read in the source at the tag named; **[doc]** said by official docs or a proposal; **[meas]** measured by me; **[inf]** inferred; **[3p]** third party.
Scripts and raw output: (working files, not kept: `chains/`) (p2p client in `p2p/`).

## 0. Answer

1. **BSC, Polygon PoS and Gnosis work by peers alone for HEAD, TAKE and FOLLOW today.** Strangers' nodes let us in, and gave whole-pool storage with proofs at a root one block old, plus trie nodes. [meas] No witness and no RPC is needed. evm-shard's Ethereum design (snap range proofs, then trie nodes against each header's stateRoot) carries over with a new head check and faster timing.
2. **Best third target: BSC.** It has the most DEX volume of the chains that pass ($702M/day; Polygon $97M; Gnosis $1.2M), a head proof that sits in the headers, BLS votes that peers push to strangers, and block access lists on the way. Its cost is speed: 450 ms blocks, and a root window of only 40-58 s on most nodes.
3. **Polygon is the easiest port and should be second in line.** The window is about 2 min, blocks take 1 s, and >=2/3-of-stake milestones run 0-3 blocks behind the head. Its witness protocol works for strangers, but **a witness holds only the state before the block**. It serves RUN, not FOLLOW.
4. **The hard part is getting a seat, not getting an answer.** "Too many peers" is the usual reply. Every up-to-date node that let us in and was asked for snap did serve it.
5. **New: public reth RPCs already compute EIP-7928 lists with values** on chains that have no such fork (BSC, Base, Plasma, Tempo, Arc). A part-node that holds a contract whole can check such an untrusted list with one account proof a block (section 6).
6. HyperEVM, Monad and MegaETH do not work: respectively no state root, non-Ethereum page trie with no proofs, and SALT witnesses from the operator only.

## 1. Final table

| Chain | Head authenticated by | State with proofs from | Changes from | Verdict | DEX $M 24h / $B 30d |
|---|---|---|---|---|---|
| **BSC** (56) | >=2/3 validators' BLS vote attestation in header `extraData`; votes also gossiped on `bsc/1` | peers, snap/1 [meas] | peers' trie nodes at each root [meas]; later BAL in blocks (BEP-732, draft) | **peers alone** | 702 / 24.0 |
| **Polygon** (137) | producer's seal, then Heimdall milestone (>=2/3 of stake) | peers, snap/1 [meas] | peers' trie nodes [meas]; witness is pre-state only | **peers alone** (milestones come from Heimdall: its RPC untrusted, or its CometBFT p2p) | 97 / 4.86 |
| **Gnosis** (100) | beacon chain, as Ethereum | peers, snap/1 (Nethermind) [meas] | peers' trie nodes; BAL when its Glamsterdam is dated | **peers alone** (beacon light client not tested) | 1.2 / 0.10 |
| **Avalanche C** (43114) | ACP-118 BLS signatures by >=67% of stake, on request | peers' leaf requests [src, not dialled]; public RPC [meas] | v1.15.4: re-ask leaves at recent roots [src]; removed on master | **public RPC as untrusted proofs**; peers alone only for checkpoints | 35 / 1.42 |
| **Base** (8453) | sequencer-signed unsafe blocks, then L1 | public RPC [meas] | public RPC proofs, or BAL + proof [meas] | **public RPC** | 916 / 32.1 |
| **Tempo** | BLS threshold finalization certificate, one fixed key | public RPC [meas] | same, BAL offered [meas] | **public RPC** | 0.01 / 0.005 |
| **Arc** | Malachite commit certificate by RPC [meas] | public RPC [meas] | same, BAL offered [meas] | **public RPC** | 13 / 0.74 |
| **Plasma** | not researched | public RPC [meas] | same, BAL offered [meas] | **public RPC** (head open) | 2.9 / 0.10 |
| **Berachain** (80094) | CometBFT (BeaconKit) | public RPC [meas]; peers have no snap [meas] | RPC proofs | **public RPC** | 0.3 / 0.026 |
| **Sonic** (146) | DAG events; no light client found | public RPC [meas] | RPC proofs | **public RPC, weak head** | 0.6 / 0.034 |
| **Monad** (143) | MonadBFT certificates | none: page trie, `eth_getProof` unsupported [doc, meas] | peers' statesync has no proofs, whole state only [src] | **does not work** | 25 / 1.16 |
| **HyperEVM** (999) | HyperBFT, root not in header | none: `stateRoot` is zero [meas] | execution only | **does not work** | 225 / 12.3 (all Hyperliquid) |
| **MegaETH** | one sequencer | SALT witnesses from operator's endpoint [doc] | witness + execution | **does not work now** | 0.05 / 0.006 |

Volumes: [DefiLlama dexs API](https://api.llama.fi/overview/dexs), 2026-12-22. [3p] For scale: Ethereum 948/45.4, Robinhood 279/11.7, Arbitrum 124/4.85.

## 2. What was measured over p2p

Pure Python client: RLPx/ECIES, discv4 + ENR, `eth/68-69`, `snap/1`, `wit`, `bsc`. The `eth` handshake echoes the peer's own status.

| | Polygon | BSC | Gnosis |
|---|---|---|---|
| Discovery | bootnodes in the source dead; DNS list works (304 ENRs) | 4 of 6 bootnodes answer UDP; no DNS list | discv4 |
| Current fork id | `f97dd23d` | `23d35e07` | `cfca387c` |
| Nodes with that fork id | 1,520 (1,187 with snap, 29 with wit), 100 s crawl | ~353 ENRs (81 with snap), 90 s crawl | 171 (78 with snap) |
| Let in on first dial | 40 of 304 (121 "too many peers", 97 timeouts) | 171 hellos of 420, impostor nets included | 98 hellos of 150, most then "too many peers" |
| Snap served | **4 of 4** asked | **5 nodes**; another was 4 months stale | **2 of 2** that kept us, after minutes of redialling |
| Pool taken whole | USDC/WETH `0x45dda9cb7c25131df268515131f647d726f50608`, 7,873 slots, 1.1-1.7 s | USDT/WBNB `0x36696169C63e42cd08ce11f5deeBbCeBae652050`, 8,509 slots, 1.1-2.4 s | no pool taken; WXDAI `0xe91D153E0b41518A2Ce8Dd3D7944Fa863463A97d`, first 943 slots with proof |
| Oldest root served | 120-126 blocks back yes, 135 no (~2 min) | 90 yes/120 no (two nodes), 120 yes/126 no (one), 200 yes/1000 no (one): ~40-58 s typical | 100 back yes (limit not probed) |
| Follow: account + slot0 proof | 7.6 KB, 0.10-0.28 s a block, 10 of 10 blocks | 7.6 KB, 0.11-0.14 s a block, 27 of 27 blocks | not run |
| Header seen after block time | 0.5-1.1 s | 0.2-2.1 s | head age 3.6 and 6.6 s |

- Following one pool costs about 7.6 KB/s on Polygon and 17 KB/s on BSC (2.2 blocks/s): 0.7 and 1.5 GB a day. Many pools share the top trie nodes, so the cost grows slower than the count. [inf from meas]
- Redialling one node within ~30 s from the same IP gets a silent close. Wait 45 s or more. [meas]
- Range proofs were received and counted, and roots and values read. My script did not verify every range proof; evm-shard's own verifier must.

## 3. Polygon PoS

Releases read: [bor v2.13.2](https://github.com/0xPolygon/bor/releases/tag/v2.13.2) (2026-12-22), [heimdall-v2 v0.14.4](https://github.com/0xPolygon/heimdall-v2/releases/tag/v0.14.4) (2026-12-15).

**Timing** [src `params/config.go`]: Rio at 77414656 (one elected producer a span); MadhugiriPro 80084800 (1 s blocks, PIP-75); Giugliano 85268500; Chicago 87218600; Valencia 89531000; Austin 91949700; Uburu 96787900; Salvador 99034200; Hampi not scheduled. Span 6,400 blocks, sprint 16. The header carries its own block's stateRoot.

### HEAD
- Last 65 bytes of `extraData` = producer's secp256k1 signature over `SealHash` (RLP of header fields 0-14 with the 65 bytes cut, plus baseFee). `consensus/bor/bor.go` l.158, 196-230, 959. [src]
- **Checked by me**: block 99515097's recovered signer `0xe8de70b95a4d105aff6584a722242726016956fe` is the only selected producer of span 15796 (blocks 99509056-99515455). [meas]
- So before a milestone the head rests on **one key**. The milestone is what makes it safe.
- **Milestone**: every Heimdall validator puts a `MilestoneProposition` (block hashes, start number) in its CometBFT vote extension. The next Heimdall block's `txs[0]` is the marshalled `ExtendedCommitInfo` with all votes. The longest run with >=2/3 of power is final. `app/abci.go`, `x/milestone/abci/abci.go` l.148-453. [src] Purley (Heimdall height 58280000) packs parent hashes to 8 bytes. [src]
- Heimdall block 60819274: one tx of 33,816 bytes, 99 votes, blocks 99514505-506, 100% of 3,767,071,748 power. [meas] I summed powers but did **not** check the extension signatures.
- Lag behind head: 0-3 blocks over 8 samples. Heimdall blocks every ~1.2 s, chain id `heimdallv2-137`, CometBFT 0.38.26. [meas]
- Light client: CometBFT header chain with secp256k1eth keys (99 validators), then the vote extensions of H in block H+1. Cost ~34 KB per Heimdall block, about 28 KB/s if every one is read; one per 10 blocks is enough. [inf]
- Untrusted sources: `heimdall-api.polygon.technology/milestones/latest`, `/bor/spans/latest`, `polygon-heimdall-rpc.publicnode.com`, `tendermint-api.polygon.technology`. [meas]

### TAKE and FOLLOW
- snap/1 is registered when `SnapshotCache > 0 && !NoSnapServing` (`eth/backend.go` l.851-856); `p2p.nosnap` defaults to false. [src] So serving is on by default.
- DNS list: `enrtree://AKUEZKN7PSKVNR65FZDHECMKOJQSGPARGTPPBI7WS2VUL4EGR6XPC@pos.polygon-peers.io`. Its records are old (fork id `22d523b2`); use them as seeds for a discv4 crawl and filter on the current fork id. [meas]
- Public RPC fallback works: `polygon-bor-rpc.publicnode.com` and `polygon.drpc.org` serve `eth_getProof` at latest. [meas]

### The `wit` protocol [src `eth/protocols/wit/protocol.go`, `eth/handler_wit.go`]
Capability `wit`, versions 1, 2, 3 (WIT0, WIT1, WIT2) with 4, 6, 7 messages. Message cap 16 MiB, page 15 MiB.

| Code | Message | Layout |
|---|---|---|
| 0x00 | NewWitness | whole witness |
| 0x01 | NewWitnessHashes | hashes, numbers |
| 0x02 | GetWitness | `[reqId, [[[blockHash, page], ...]]]` (the inner struct is its own list: one more level than it looks) |
| 0x03 | Witness | `[reqId, [[data, hash, page, totalPages], ...]]` |
| 0x04 | GetWitnessMetadata | `[reqId, [[hash, ...]]]`, at most 64 |
| 0x05 | WitnessMetadata | `[reqId, [[hash, totalPages, size, blockNumber, available], ...]]` |
| 0x06 | SignedNewWitnessHashes | `{BlockHash, BlockNumber, WitnessHash, WitnessSize, Signature[65]}` |

- Signature preimage: `keccak("bor-wit2-announce\x00" || blockHash || u64be number || witnessHash || u64be size)`, by the scheduled producer. Receivers cap at 64/s (burst 256); 5 strikes a minute disconnects. [src]
- Witness = RLP `[context header, headers[], state nodes[]]`. **No bytecode.** Two nodes may make different witnesses for one block. [src]
- Making and keeping them is off by default (`witness.enable`, `producewitnesses`, `syncwithwitnesses` all false). [src]

**Measured**
- 29 nodes advertise it; 28 refused on the first dial, several let us in within minutes. One of them had no witnesses at all.
- 36 witnesses: 1.4 MB least, 2.2 MB median, 5.0 MB most, always one page. That is ~2.3 MB/s, or ~200 GB a day.
- The head block's witness was served (2.56 MB). 38 signed announcements came in 20 s.
- Retention: 6,400 blocks back yes, 6,600 no, on two nodes (~1.8 h). Matches `WitnessRetentionBlocks = 6400` in `core/rawdb/pruner_strategy_wit.go` l.12. [PIP-72](https://github.com/maticnetwork/Polygon-Improvement-Proposals/blob/main/PIPs/PIP-72.md) says 64,000; the code disagrees.
- Decoded witness of 99515097: 6,798 nodes. `headers[0]` is the parent and its stateRoot is among the nodes. USDC/WETH's slot0 was readable; untouched pools were absent.

**Can a stateless node follow Polygon fully verified today?** Yes in source: `core/stateless.go` `ExecuteStateless` (l.54) replays a block on its witness and checks state and receipt roots; syncmode `stateless` exists. It needs all code (PIP-72: ~30 GB code + 60 GB trie nodes at start [doc]) and ~20 Mbit/s. [inf] I did not run it. For a part-node it is the wrong tool: new pool values need full execution, while the same values as proofs cost ~300 times fewer bytes.

**Use for witnesses**: RUN. With a witness for block N one can replay or trace any transaction in N, or call any contract the block touched, without holding that contract.

### SEND
`eth/68-69` Transactions to peers; peers gossip hashes and full transactions to us (hundreds in 40 s). [meas] Bor has a private-tx and preconf relay straight to producers (`relay.bp-rpc-endpoints`, `relay.enable-private-tx`, off by default) [src `docs/cli/server.md`]. With one producer a span, reaching that producer is what counts. No transaction was sent.

## 4. BSC

Releases read: [bsc v1.8.3](https://github.com/bnb-chain/bsc/releases/tag/v1.8.3) (2026-12-17), reth-bsc v1.0.1.

**Timing**: 450 ms since Fermi (2026-01-14, BEP-619), epoch 1,000 blocks, turn length 16. Jenner live 2026-12-08; Hooke on testnet only (2026-12-21). [src `params/config.go`] BEP-670 (250 ms) is a draft [doc]: it would cut the root window to ~32 s. Milliseconds of the block time sit in `mixHash`. [src]

### HEAD: fast finality from headers alone
`extraData` [src `consensus/parlia/parlia.go` l.415, 472; `core/types/vote.go` l.26-47]:
```
vanity 32 || (epoch blocks only: count 1, n x (address 20 + BLS key 48), turnLength 1)
          || RLP VoteAttestation || seal 65
VoteAttestation = { VoteAddressSet uint64 bitmap, AggSignature 96,
                    Data { SourceNumber, SourceHash, TargetNumber, TargetHash }, Extra }
```
- The aggregate BLS signature is over `rlpHash(VoteData)`. Quorum: `ceil(2n/3)` validators (l.563). The target may be up to 3 ancestors back (BEP-590). [src]
- Final = a justified block whose direct child is justified (l.2262-2300). [src] Measured lag 4-5 blocks, ~2 s. [meas]
- The validator set comes from epoch headers, so a light client needs a trusted epoch header, then every header or at least each epoch header with a valid attestation. [inf]
- **Faster: votes.** `bsc/1` peers push raw votes to strangers: 33,990 messages in 25 s over 11 sessions, 320 target blocks. [meas] A listener can add up its own quorum before the next header carries it. Parsed, not BLS-verified by me.

### TAKE and FOLLOW
- snap/1 is served unless `DisableSnapProtocol` or `SnapshotCache = 0`. `TriesVerifyMode` other than `local` (a "fast node") turns it off by itself. [src] **reth-bsc never advertised snap** (0 of 36). [meas]
- `bsc` protocol: BscCap 0x00, Votes 0x01, GetBlocksByRange 0x02, BlocksByRange 0x03 (v1: 2 messages, v2: 4). [src] The capability message comes before the `eth` status, so a client must accept messages out of order. [meas]
- `eth/68` has an extra UpgradeStatus 0x0b, `[[disableTxBroadcast]]`. [src]
- Filter hard: other nets answer on the same discovery, and one peer's head was 4 months old. Check chain id, fork id and head age. [meas]
- Public RPC: `bsc-dataseed.bnbchain.org` refuses `eth_getProof` ("limit exceeded"); `bsc-rpc.publicnode.com` serves it, and `eth_getFinalizedHeader`. [meas]

### Access lists
- **BEP-592** (keys without values, outside consensus, sent on `bsc/3`) was **removed**: [PR 3690](https://github.com/bnb-chain/bsc/pull/3690), merged 2026-05-19; the flag is now a no-op. [src]
- **BEP-732** (open PR, draft): EIP-7928 lists with the hash in the header, carried in NewBlock, fetched over `eth/71`. [doc] Fetch and propagation merged 2026-11-26 ([PR 3899](https://github.com/bnb-chain/bsc/pull/3899)), kept 1,344,000 blocks, ~7 days. Switched on at **Ptolemy** by [PR 3923](https://github.com/bnb-chain/bsc/pull/3923), still open, with no date. [src]
- When it lands, evm-shard's planned Ethereum BAL follower should work here with a changed seal rule. [inf]

### SEND
Peers take `eth/68` Transactions; one reth-bsc peer sent us 792 tx messages. [meas] Much of the flow goes to builders instead [inf], so p2p gossip is not the fastest route in. No transaction was sent.

## 5. Avalanche C-Chain

Release read: [avalanchego v1.15.4](https://github.com/ava-labs/avalanchego/releases/tag/v1.15.4) (2026-12-08). coreth is archived; its code now lives in avalanchego.

- **SAE is live** (ACP-194, Helicon, 2026-09-22): the header's stateRoot is the last *settled* block's, 5 s behind execution. Measured block 0x6307183: settled height 0x630717b, 8 blocks back. **No proof can be fresher than ~5 s.** Anything newer needs execution of the queued transactions.
- **State requests** [src `vms/evm/statesync/handlers/handlers.go`, `hashdb/handler.go`]: `GetLeafRequest{root_hash, account_hash, start_key, key_limit}` returns up to 1,024 leaves with a range proof. Handler ids: SignatureRequest 2, FirewoodProof 3, EVMLeaf 4, EVMCode 5, EVMBlock 6, EVMAtomicLeaf 7. No request for single trie nodes. I found no throttle around them.
- **Recent roots: served by v1.15.4 by accident, gone in the next release.** `vms/evm/imp/cchain/vm.go` l.303-314 means to give the server its own database, but writes `tdb := ...` inside the `if`, which shadows the outer variable. The server therefore gets the execution database, which keeps at least 128 recent roots in memory (`saedb/tracker.go`, `stateHistory`, `retain`). [Commit eda6411fb](https://github.com/ava-labs/avalanchego/commit/eda6411fb) (2026-12-15, #6519) changes it to `tdb =`. After that, a hashdb node serves only roots on disk: one per 4,096 blocks, unless archival. [src; effect inferred, not dialled]
- **Firewood nodes** answer range and change proofs (`ChangeProofRequest{start_root, end_root, ...}`) over recent revisions. This is the only peer protocol found that sends *proven changes between two roots*. [src] How many nodes run Firewood: unknown.
- **HEAD**: ACP-118. Ask validators to sign a warp payload with the hash of an accepted block; check >=67% of stake against the P-Chain set. 621 validators, all with BLS keys; the 85 largest make 67%. [meas] That is >=85 requests per proof, so one every few seconds, not every block. The HTTP `warp` API is gone since Helicon ("method does not exist"). [meas]
- RPC: `api.avax.network` refuses `eth_getProof`; `avalanche-c-chain-rpc.publicnode.com` and `avalanche.drpc.org` serve it. [meas]
- Verdict: public RPC proofs, ACP-118 for the head. Do not build FOLLOW on peers' leaf requests.

## 6. Access lists from public RPC, checkable by a part-node

`eth_getBlockAccessList("latest")` on 2026-12-22 [meas]:

| Serves it, with values | Does not |
|---|---|
| `bsc-rpc.publicnode.com` (reth-bsc v1.0.1), `base-rpc.publicnode.com` (reth v2.8.1/base v1.7.0), `rpc.plasma.to`, `rpc.tempo.xyz`, `arc-rpc.publicnode.com` | publicnode's Ethereum, Polygon, Arbitrum, Avalanche, Optimism, Unichain, Berachain; `mainnet.base.org` (filtered); Gnosis; Sonic; Monad; Arc's own RPC |

- BSC: 4 blocks, 126-178 KB of JSON, 0.08-0.20 s, 343-509 changed slots each. Base: 4 blocks, 39-143 KB, 0.06-0.11 s. In every pool/token I compared, the last value in the list equalled `eth_getStorageAt` at that block (same server, so this shows consistency, not truth).
- These chains have no BAL hash in their headers: **the list is untrusted**. It can still be used safely:
  1. The shard holds contract C whole, so it has C's storage trie.
  2. Apply the list's final values for C and compute the new storage root.
  3. Compare with the storageRoot in C's account proof against the authenticated header.
  4. Equal: every change is proven complete and right. Not equal: discard and walk the trie nodes.
- Gain: one account proof and one list a block, whatever the number of changed slots, with no walk of storage trie nodes. The per-transaction order of changes in the list stays **unproven**. [inf]
- Not a gain for one or two pools: 7.6 KB of proofs beats a 150 KB list.
- **May stop.** The execution API says to answer -32001 before Amsterdam, and Nethermind, Besu and Erigon do. Two reth PRs to do the same ([28189](https://github.com/paradigmxyz/reth/pull/28189), [29290](https://github.com/paradigmxyz/reth/pull/29290)) were closed, not merged. Use it as an accelerator only.

## 7. The others

**Gnosis.** Same consensus and fork design as Ethereum, 5 s slots. Nodes are mostly Nethermind v2.2-2.3, whose snap server has a 128-block limit (`SnapServingMaxDepth`) and is on by default in the halfpath layout. [src] Two gave storage ranges, trie nodes, and a root 100 blocks back (~8 min window). [meas] Its Glamsterdam page includes EIP-7928 unmodified, with no date. [doc] evm-shard should run here nearly unchanged, but there is little to trade.

**Base.** The most DEX volume after Ethereum. No peer serves state in a way I tested; that belongs to the OP-stack topic. Its public RPCs serve both proofs and lists at the head, so it is the strongest target for the *RPC-proof* mode. Head: unsafe blocks signed by the sequencer, from general knowledge, not checked here.

**Berachain.** bera-reth v1.4.6; 7 of 15 bootnodes let us in, `eth/66-69` only, no snap. [meas] `rpc.berachain.com` serves `eth_getProof`. Head: CometBFT via BeaconKit v1.5.2.

**Sonic.** v2.2.8, own `opera` protocol with events and transactions, no state messages (`gossip/protocol.go`). [src] `rpc.soniclabs.com` serves `eth_getProof`. Block-vote types remain in `inter/inter_llr.go`; whether live nodes still send them was not checked.

**Monad.** The docs say it: storage tries commit to pages, roots differ from Ethereum's, `eth_getProof` is unsupported ([differences](https://docs.monad.xyz/developer-essentials/differences.md)). [doc] Peers' statesync sends account and storage upserts by prefix **without proofs**; the root is checked only when the whole state is in (`statesync_client.cpp` l.242), and servers can answer NotWhitelisted. [src] A part cannot be verified.

**HyperEVM.** Header `stateRoot` is all zeros and `eth_getProof` does not exist. [meas] Only execution of blocks from the gossip can give state, with trust in the gossip.

**MegaETH.** mega-reth v2.3.1, `eth_getProof` "not supported". [meas] State sits in a [SALT](https://github.com/megaeth-labs/salt) trie. The official [stateless-validator](https://github.com/megaeth-labs/stateless-validator) replays each block on a SALT witness taken from `--witness-endpoint` or an R2 bucket, both the operator's. [doc] I found no public witness endpoint. If one opens, this becomes a small, fully verified execution follower.

**Tempo.** Each finalized block has a Commonware BLS12-381 threshold certificate against a fixed network key: one signature check for the head (`crates/consensus/src/finalization_verifier/mod.rs`). [src] `consensus_getLatest` on `rpc.tempo.xyz` returns it. [meas] Cheapest head of all; almost no DEX volume.

**Arc.** Malachite BFT; `arc_getCertificate(height)` on `rpc.mainnet.arc.io` returns the validators' signatures. [meas] That RPC refuses proofs, but `arc-rpc.publicnode.com` serves `eth_getProof` and access lists. [meas] Together: verified head and state from two untrusted servers. $13M a day.

**Plasma.** reth v2.10.0, proofs and lists from `rpc.plasma.to`. [meas] Head proof not researched.

**Nethermind on Arbitrum** (seen in passing): its plugin's mainnet config has `NetworkingEnabled: false` and `SnapSync: false`, so it opens no snap peers for Arbitrum. [src [config](https://github.com/NethermindEth/nethermind-arbitrum/blob/HEAD/src/Nethermind.Arbitrum/Properties/configs/arbitrum-mainnet.json)]

## 8. The five answers

| | BSC | Polygon | Avalanche | Base, Arc, Tempo, Plasma |
|---|---|---|---|---|
| HEAD | headers + votes by p2p; BLS >=2/3; ~2 s final | headers by p2p + seal; milestone 0-3 blocks | ACP-118 poll of >=85 validators | per chain (table 1) |
| TAKE | snap ranges at head-2; must finish or re-pin within ~40 s | snap ranges; ~120 s | RPC proofs, or peers at a 4,096-block checkpoint | `eth_getProof`, slot list from logs or a list |
| FOLLOW | account + changed nodes each block or each 2-4 blocks | same, each block | RPC proofs at settled roots, 5 s late | RPC proof; list + account proof |
| RUN | local EVM on held contracts, code by snap GetByteCodes | same; witness for whole-block replay | same | same |
| SEND | `eth/68` gossip; also an RPC or builder | `eth/68` gossip | any RPC (p2p gossip not tried) | sequencer or public RPC |

A long take across a short window: ask ranges at root R1, and when R1 ages out go on at R2, then heal with trie nodes at R2. This is geth's snap heal, limited to one contract. [inf]

## 9. Third target: BSC, with Polygon beside it

| | BSC | Polygon |
|---|---|---|
| DEX volume | 7 times Polygon's | |
| Head trust | all in headers; needs BLS12-381 | needs a second chain's light client |
| Time to react | 450 ms, ~40-58 s window | 1 s, ~120 s window |
| Peers with snap found | 81 by ENR | 1,187 by ENR |
| Changes | BAL committed in the header at Ptolemy | nothing planned found |

Build order: a chain module with fork id, seeds, header hash and seal, finality rule, window length. Polygon first proves it on easy ground (many peers, long window); BSC is where the value is.

**Risks**: a seat can be lost at any moment, so hold 4 or more snap peers and the RPC as an untrusted spare. BSC operators moving to reth-bsc removes snap servers. BEP-670 would shorten the window.

## 10. Not found or not done

- Avalanche p2p was not dialled (needs a TLS staking handshake). All claims on its handlers are from source.
- Heimdall vote-extension signatures and BSC BLS aggregates were not verified cryptographically.
- No date for Ptolemy (BSC BAL), Gnosis Glamsterdam or Bor's Hampi.
- No public MegaETH witness endpoint. No Sonic light client. Plasma's head proof not researched.
- Share of Avalanche nodes on Firewood or archival: unknown.
- How long a snap seat lasts, and how many bytes a peer tolerates: only minutes were tested.
- No chain besides Polygon was found whose peers serve execution witnesses; the list of chains checked is table 1.
- No transaction was sent anywhere, so SEND is from source and from what peers sent us.
