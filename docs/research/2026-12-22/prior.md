# Prior art and partial statefulness, as of 2026-12-22

> Checked afterwards by others: [checks.md](checks.md) has what they corrected (here: prior-2). It goes before what is written here.

How each thing is known: **[src]** read in source at the version named; **[doc]** said by docs/spec; **[meas]** measured
today from this machine; **[3rd]** third party; **[inf]** inferred.

## 0. The short answer

* **No released Geth has a partial-state flag.** The PR (go-ethereum #33764) is a draft, untouched since 2026-04-19.
* **ethrex has shipped one** (`ethrex psn`, merged 2026-10-22, in v34.0.0, optional cargo feature), after **chibi** (weiihann,
  2026-10). Both are wallet nodes that hold *keys*, not whole contracts. They have what evm-shard lacks: a verified head,
  calls that fetch their misses with proofs, sending. evm-shard has what they lack: whole contracts, a storage root checked each block.
* **Arbitrum already has a verified-RPC client**: Colibri (corpus-core), since 2026-11-18: feed signature, checked against a
  batch-poster key proven on L1 by the sync committee. Helios, Nimbus and ethrex/chibi do not do Arbitrum. Nobody found holds
  a *part* of an Arbitrum chain's state and checks it.
* **Glamsterdam mainnet is fixed: 2027-01-26 14:40:23 UTC**, epoch 505600, with the gas limit going 60M -> **200M** at the same epoch.

## 1. Nodes that keep part of the state

### 1.1 Geth, PR #33764 (CPerezz), "eth: add partial statefulness mode via EIP-7928"
<https://github.com/ethereum/go-ethereum/pull/33764>, draft, open; head be19e2c6; last touched 2026-04-19; +8,349 lines, 50 files. [src]

| | |
|---|---|
| flags | `--partial-state`, `--partial-state.contracts A,B`, `--partial-state.contracts-file F` (JSON `{"version":1,"contracts":[{"address":..}]}`), `--partial-state.bal-retention` (256), `--partial-state.chain-retention` (1024 blocks) |
| holds | the WHOLE account trie + storage and code of listed contracts |
| disk | ~59 GiB against ~640 GiB (PR text; the author's talk says 59 GB is with USDC + DAI) [3rd] |
| take | snap sync with skip markers |
| follow | BAL via `engine_newPayloadV5`; needs a consensus client |
| root check | per block, over the whole account trie -- but see below |
| RPC | `eth_getStorageAt`, `getCode`, `call`, `estimateGas` give explicit errors for untracked contracts; `getProof` works for any account |

What its source says that its description does not (`core/state/partial/state.go`, `core/blockchain_partial.go`, `eth/handler_partial.go`):
1. A BAL gives slot values, not new storage roots, so for every UNtracked contract written in a block it asks snap peers for the
   account, one at a time, 5 s timeout, up to 6 tries. The answer's proof is **not checked** (`queryAccountStorageRoot` reads
   `resp.Accounts` only).
2. If any is unresolved, a **state-root mismatch is only a warning**, and the node chains on from its own wrong root.
3. The BAL-hash-against-header check in `ProcessBlockWithBAL` is **commented out** (TODO). I did not trace whether another path covers it.
4. A reorg deeper than the BAL retention: "partial state resync not yet implemented".

EIP-8268 (storage roots in BALs, Draft, 2026-05-21) exists to fix 1-2. It is in **no** list of the Hegota meta EIP (EIP-8081).
**evm-shard does not need it**: it proves only the watched accounts, not the whole account trie.

### 1.2 ethrex `psn` (PR #7439, merged 2026-10-22; read at v34.0.0) [src/doc]
<https://github.com/lambdaclass/ethrex/blob/v34.0.0/docs/l1/fundamentals/partial_stateful_node.md>, crate `tooling/partial`. Build with `--features partial`.

* HEAD: embedded light client (Altair protocol, Electra + Gloas indices, BLS) over the beacon REST API; header from devp2p, hash-checked.
* TAKE: single-key snap ranges (origin = limit). No whole contracts. Cap 1,024 keys, LRU; `--watch` pins accounts, the rest is learned from use.
* FOLLOW: BALs over snap/2 then eth/71, up to 32 blocks; a longer gap, a reorg or a withheld list = pins proved again, learned keys dropped.
* RUN: levm over a database that **records misses; the result is withheld, the misses are proved at the same anchor, the call is run again**
  (max 64 rounds). Round trips grow with dependency depth, not key count.
* SEND: broadcast to its best eth peers, rebroadcast every 5 head moves; receipts of own transactions proved.
* Measured by its authors on Sepolia: 29-34 MB, 3% of a core, 8 KB disk, first anchor after 4 min. [3rd]
* Pre-Amsterdam it re-proves its pins every block, so on mainnet it is of little use before 2027-01-26.
* No storage root is ever checked: a held slot is right because the BAL is committed and the start was proved.
* EIP-8440 chain proofs: modes off/observe/require; only mock proofs exist.

**A proof trap it documents**: a *range* verifier accepts, for a one-key request, a reply built for the next key that carries the
queried key's leaf among its proof nodes -- the key then "verifies" as absent. evm-shard is not exposed: `sync.rs::account_in` and
`read_block` walk the proof to the key (`proof::get`), and `range::verify` rebuilds an origin leaf from the leaves handed in. [src; read, not run]

### 1.3 chibi (<https://github.com/weiihann/chibi>, created 2026-10-05, last push 2026-12-16) [doc]
The original of 1.2. Rust, revm + reth crates. Serves in 20 s-3 min on Sepolia. "Mainnet support is in the code but untested."

### 1.4 Others
| client | state |
|---|---|
| Erigon | issue #20587 (open, last touched 2026-06-06): plan only; sparse snapshots over BitTorrent; will also "tolerate divergence" of the root |
| Reth | no merged partial mode found. EPF7 fellows' fork (`owanikin/partial-statefulness-and-state-expiry`): flags and explicit errors on a devnet, 2026-06; no later result found |
| Ress | stateless Reth, ~14 GB; experimental by its own README; repo last pushed 2026-10-20 |
| Nethermind, Nimbus, Besu | no partial-state mode found (issue search; the Besu search failed, so Besu is unchecked) |

**Peers.** Reth v2.12.1 serves snap/2 only with `--snap.v2`, off by default, "experimental" [src]. Geth v1.17.11 advertises snap/2
and snap/1 together, except while syncing by snap/1 [src]. `GetTrieNodes` is absent from snap/2; since peers take the highest shared version, a node
that wants trie nodes must offer only snap/1 (evm-shard does). No date for snap/1's removal found.

### 1.5 Is it simpler to run Geth with a flag?
No, not today. After the PR lands, for a trading user:

| | Geth partial (if merged) | evm-shard | ethrex psn / chibi |
|---|---|---|---|
| disk / memory | ~59 GiB / a Geth | none (snapshot file) / 0.6 GB for 372 contracts | KB / ~30 MB |
| start | hours of snap sync [inf] | seconds to minutes | minutes |
| also needs | a consensus client | beacon gossip | a beacon REST URL |
| any account's balance/nonce | yes, all | watched only | on demand, proved |
| `eth_call` | yes; error at an untracked contract | documented as not built (an uncommitted `crates/evm` is in the tree; not read) | yes, fills misses |
| root checked each block | whole state, but tolerates mismatch | every watched contract, strict | never |
| whole contract (all ticks) | yes | yes | no |
| other chains | no | the design can | no |

## 2. Verified-RPC clients

| client | version | head | state from | L2 |
|---|---|---|---|---|
| Helios | 0.12.2, 2026-12-07 | sync committee | `eth_getProof` per account at an RPC; for calls `eth_createAccessList` first, then proofs 20 at a time | OP Stack (op-mainnet, base): sequencer signature, signer slot provable on L1. **Arbitrum: no** (request #735 open) |
| Colibri | v3.2.5, 2026-12-21 | sync committee; stateless, per request | a prover server | OP Stack, **Arbitrum One** |
| Nimbus verified proxy | in nimbus-eth1 `verified_proxy/`, "experimental" | light client | `eth_getProof` RPC | OP Stack mentioned for `safe` |
| Lodestar prover | moved out of the monorepo 2026-05 | light client | RPC | not checked further |
| Kevlar | last push 2024-12 | - | - | dormant |
| Portal | trin: "no longer actively maintained"; specs repo still edited 2026-12-11; shisui last push 2025-11 | - | - | not something to build on |

Helios's call path needs `eth_createAccessList`, which **both public Arbitrum and Robinhood endpoints refuse**. The miss loop of 1.2 does not need it.

### 2.1 Colibri on Arbitrum -- the closest prior art for HEAD [src: `src/chains/arb/doc.md`, v3.2.5]
```
digest = keccak256("Arbitrum Nitro Feed:" | be64(chainId) | be64(sequence) | blockHash | signedTail)
signedTail = blockMetadata | be64 delayedMessagesRead | u8 kind | poster[20] | be64 l1Block | be64 timestamp
           | requestId[32]? | baseFeeL1 (minimal BE)? | l2Msg
sequence   = l2 block number - 22207817 (Arbitrum One)
signature  = 65 bytes r|s|v, no EIP-191 prefix
```
* The signer must be in `SequencerInbox.isBatchPoster`: Arbitrum One inbox `0x1c479675ad559DC151F6Ec7ed3FbF8ceE79582B6`, mapping slot 3,
  key `keccak(pad32(signer)|pad32(3))`, value 1. **[meas]** for `0xC1b634853Cb333D3aD8663715b08f41A3Aec47cc` (key
  `0xa10aa540...6562660`) Ethereum returns 1 today.
* evm-shard (`nitro.rs`) and cochain pin the signer as an observed constant. This is the missing proof of it.
* Older blocks: one storage proof of the EIP-2935 contract `0x0000F90827F1C53a10cb7A02335B175320002935`, slot `n % 393168`.
  **[meas]** true on **both** chains: slots for head-5, head-1000, head-390000 equal those blocks' hashes. One proof under any trusted
  header authenticates any of the last 393,168 blocks (~27 h on Arbitrum; ~11 h on Robinhood at 10 blocks/s [inf]).
* Not built there: L1 assertion anchor, Stylus, Robinhood (another chain can be registered with id + inbox, but the genesis constant stays Arbitrum One's).
* Its own warning: a sequencer can sign two blocks for one sequence number; both verify.

## 3. Products holding pool state

| product | take | follow | verified? |
|---|---|---|---|
| **Tycho** (0.574.3, 2026-12-22) | history from the contract's creation via Substreams; else `debug_storageRangeAt` / traces at an RPC | Substreams deltas per block; "under 100 ms" processing [3rd] | no proof or root check in `account_extractor.rs` / `rpc/mod.rs` [src] |
| Envio HyperSync | - (logs, txs, blocks, not state) | hosted | server recomputes transactionsRoot and receiptsRoot at ingest; the client trusts Envio [doc] |
| Shovel | logs/txs to Postgres | RPC | nothing found |
| amms-rs | RPC sync | logs | nothing found; last push 2025-10 |
| Reth ExEx | the full node's own state | in process | by the full node |

**Tycho already covers Arbitrum and Robinhood**: Uniswap v2/v3/v4, Ekubo, Aero, PancakeSwap Infinity and more [src/doc]. On Robinhood its
Uniswap v3 package is `ethereum-uniswap-v3-logs-only/robinhood-uniswap-v3.yaml`: pool state from **events alone**. So events are
enough in practice for v3 quotes. A part-node's edge is proof, no third party, and no hosted hop -- not coverage.

Tycho's **DCI** is worth copying: an *entry point* is traced once, the contracts and slots it read are watched, and slots that could change the trace
(proxies, oracle pointers) are *retriggers*: written -> trace again.

Uniswap's own off-chain state service: not looked into.

## 4. EIP-7928 and what follows

**Contents** [doc, EIP, Last Call]: `[address, storage_changes[slot,[[index,value]..]], storage_reads[slot..], balance_changes, nonce_changes, code_changes]`.
* Reads carry **keys only, no values**, and no transaction index. No-op writes appear as reads.
* Writes carry the value after **each transaction**, so a block can be replayed transaction by transaction.
* No storage roots. No pre-values.
* Retention: >= 14,299 epochs = **63.5 days** via the Engine API; snap/2 and eth/71 may serve that window. evm-shard's 1,024-block fill limit could be far longer.

**Size** [doc]: 1,000 mainnet blocks, Oct 2026, 60M limit, 30.3M gas used: **92.1 KiB** compressed on average, 136.6 raw; p95 150, p99 185, max 235 compressed.
766 accounts, 986 writes, 1,201 reads a block. No measurement at 200M found. Scaling linearly with the limit: ~307 KiB average [inf; an upper guess, since
`STORAGE_WRITE` rises 2,800 -> 10,000]. Item cap: 200M/2000 = 100,000 a block.

**Date** [src]: eth-clients/mainnet #20 (merged 2026-12-18), go-ethereum #36492 (merged 2026-12-22): `amsterdamTime` 1800974423, fork id after it `0xb58019c7`;
before it `0x07c9462e` with next `0x6b58b057`; `GAS_LIMIT_SCHEDULE` 200,000,000 from epoch 505600. ACDE #251 confirmed the date on 12-17.
Geth's newest release (v1.17.11, 12-03) predates it.

**After it**
| | status today | effect on a part-node |
|---|---|---|
| EIP-8037 / 8038 (in Glamsterdam) | scheduled | new slot 64 x 1530 = 97,920 state gas (was 20,000): held contracts grow slower; gas estimates change |
| EIP-7668 no bloom | declined for Hegota 12-17 [3rd]; the meta EIP still says considered | blooms stay usable |
| EIP-8025 optional proofs | Draft, declined for Hegota; optional, so clients may still ship it | later: replaces trust in validators |
| EIP-8440 chain proofs | PR, unmerged; no real prover | same |
| EIP-7862 delayed state root | declined | the root stays in its own block: good |
| EIP-8188/8295/8296 write age, tiering | 8188 declined; others drafts | none soon |
| EIP-7864 / 8297 binary tree | drafts, in no fork list | none in the next fork; would replace the trie code |
| eth/72, eth/73 | blob cells | only version negotiation |
| Hegota (EIP-8141 frame txs) | scheduled | a new transaction type to decode |

## 5. Techniques

**No client found serves a deduplicated multiproof of chosen keys.**
| method | who | form |
|---|---|---|
| `eth_getProof` | all; 1,024 keys max in Geth v1.17.11 and Reth v2.12.1 | full path per key |
| `eth_getMultiProof` | Reth since 2026-08-03; **removed by op-reth**; method not found on public Arbitrum and Robinhood [meas] | many accounts, one walk, but returns `Vec<EIP1186>`: still duplicated |
| `eth_getStorageValues` | spec; Geth, 1,024 slots; not found on Arbitrum/Robinhood [meas] | values, no proof |
| `debug_executionWitness` | Geth, Reth, Nethermind, Besu, Erigon, ethrex, and Nitro (in its geth fork; needs the debug namespace: method not found on both public endpoints [meas]) | deduplicated node set, but of a whole block's reads |
| `eth_getBlockAccessList` | spec; removed by op-reth | - |

**Duplication measured today** (slots 0..n-1; Arbitrum: v3 WETH/USDC 0.05% pool `0xC696...E8D0`; Robinhood: the EIP-2935 contract):

| | slots | time | on the wire (gzip) | JSON | node bytes | unique node bytes |
|---|---:|---:|---:|---:|---:|---:|
| Arbitrum | 1 | 0.15 s | 6.6 KB | 12.7 KB | 2.5 KB | 2.5 KB |
| | 8 | 0.27 s | 20.6 KB | 47.5 KB | 19.6 KB | 15.9 KB |
| | 100 | 0.74 s | 192 KB | 516 KB | 248 KB | 136 KB |
| | 1,000 | 3.65 s | 1.88 MB | 5.13 MB | 2.49 MB | 0.98 MB |
| Robinhood | 8 | 0.27 s | 20.7 KB | 47.8 KB | 19.9 KB | 16.1 KB |
| | 1,000 | 1.30 s | 1.82 MB | 4.99 MB | 2.43 MB | 0.92 MB |

(One sample each.) Account proof: 3.6 KB / 3.3 KB. Both endpoints took 1,000 keys. So proofs cost ~1.9 KB a slot on the wire: right for tens of slots, wrong for a whole contract.

**Worth borrowing**
1. *Root-closing* [inf]: read all of a contract's slots cheaply and unproved (the code-override call: 20,000 in 2.7 s), rebuild the storage trie, compare with
   `storageHash` from ONE account proof. Equal root = every value right AND nothing missing. It needs every slot number; for a v3 pool these come from the layout (tick bitmap -> ticks, observations, positions
   from events). Positions are the hard part. Colibri's design page describes the same check for the 2935 contract.
2. *Partial proofs* (Reth 2.0): keep the sparse trie across blocks, ask only for nodes not held; halved its proof requests [doc]. evm-shard's `accounts.rs` already does so over snap; over `eth_getProof` a client cannot ask for less than a path.
3. *Miss loop* (1.2) with *DCI retriggers* (3) for RUN.
4. *Predict the written slots* from decoded transactions or logs (Reth prewarming does it by optimistic execution), then one `eth_getProof` for predicted slots: the storage root in the same answer says whether the prediction was complete.

## 6. Not found
* A partial-state node for any Arbitrum-family chain; Helios or Nimbus support for one.
* A BAL size measured at a 200M gas limit.
* A date for snap/1's removal.
* A public method returning a deduplicated multiproof of chosen keys.
* Robinhood in Colibri; its SequencerInbox was not looked for here.
* Not checked: latency of the verified-RPC clients (no benchmark run or found), Besu's partial-state plans, whether PR #33764 checks the BAL hash elsewhere.
