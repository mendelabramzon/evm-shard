# OP Stack chains for a part-node: Base, World Chain, Ink, Unichain, OP Mainnet

> Checked afterwards by others: [checks.md](checks.md) has what they corrected (here: opstack-9, opstack-18). It goes before what is written here.

State on 2026-12-22. Marks: **[M]** measured by me today, **[S]** read in source, **[D]** official docs, **[3]** third party, **[I]** inferred.
Own tools and raw data: (working files, not kept: `opstack/`) (`tools/`, `flb.py`, `flban.py`, `el.py`, `rcroot.py`, `proof.py`, `games.py`, `ws.py`).

## 1. The answer in one table

| Need | Base (0.2 s) | World Chain (2 s) | Unichain (1 s) / Ink (1 s) / OP (2 s) |
|---|---|---|---|
| HEAD | CL gossip `/optimism/8453/3/blocks`, signed, real stateRoot and receiptsRoot | CL gossip, or `flblk/2` over devp2p (builder-signed, real state root each ~200 ms) | CL gossip, signed |
| TAKE | `eth_getProof` / state-override reads on public RPC, proved to the signed root. No snap peer found | same | same |
| FOLLOW | receipts from an EL peer (proved to receiptsRoot), then changed slots by proof. No BAL | **the BAL itself, in every flashblock, to a stranger** | receipts and proofs. No BAL. Unichain also has a flashblock WebSocket with receipts, without slots |
| RUN | revm + Base's own precompiles (B20) | revm + op-revm + World's | op-revm; from 2027-01-11 Lagoon rules |
| SEND | `https://mainnet-sequencer.base.org` | `https://worldchain-mainnet-sequencer.g.alchemy.com` | sequencer URLs, section 7 |

What changes the design:

1. **Snap is not available on OP chains.** op-geth is dead, op-reth refuses `--snap.v2`, and none of the ~385 nodes that answered me advertised snap.
2. **Base's EL peers are open and useful.** 209 of 789 dialled answered. One served a head block's receipts, which I rebuilt into the header's receiptsRoot. "Which of my contracts was touched" therefore needs no RPC.
3. **World Chain already ships block access lists every ~200 ms to any devp2p peer**, median 45 ms after the builder's stamp.
4. **Public RPC is enough for TAKE**: 1,000 proved slots in 0.5 s on Base; 20,000 unproved slots in one 1.3 MB call.

## 2. Execution clients and devp2p

### Clients and versions
| Client | Latest | Note |
|---|---|---|
| [base/base](https://github.com/base/base/releases) (`base-reth-node`) | v1.7.0, 2026-12-09, on Reth v2.8.1 | v1.5.1 (2026-11-04) is the minimum for Denim. base/node is archived. |
| [op-reth](https://github.com/ethereum-optimism/optimism/releases) | v2.12.0, 2026-12-09 | lives in the optimism repo, `rust/op-reth` |
| [world-chain](https://github.com/worldcoin/world-chain/releases) | v2.8.3, 2026-11-12; v2.12.0-rc.1, 2026-12-18 | Reth-based |
| [reth](https://github.com/paradigmxyz/reth/releases) | v2.12.1, 2026-12-08 | base/base main took it on 2026-12-22 |
| op-geth | support ended 2026-05-31; no Karst support, so it "can no longer follow the canonical chain" ([notice](https://docs.optimism.io/notices/archive/op-geth-deprecation.md)) [D] | |

evm-shard's README row "snap from op-geth nodes, none from reth; not probed yet" can be closed: **no snap at all today**.

### Snap in Reth [S]
- Reth serves **snap/2 only** (EIP-8189), opt-in `--snap.v2`, since v2.8.0: `crates/node/core/src/args/network.rs` L244-247, `crates/net/network/src/config.rs` L561-567.
- `crates/net/network/src/eth_requests.rs`, `on_snap_request`: GetAccountRange, GetStorageRanges, GetByteCodes, GetBlockAccessLists. No GetTrieNodes.
- Ranges are served for the last `SNAPSHOT_STATE_RETENTION = 128` blocks (`crates/storage/provider/src/providers/blockchain_provider.rs` L54). On Base that is only **25.6 s**.
- op-reth refuses the flag at startup: "snap/2 syncs from block access lists, which OP blocks never carry" (`rust/op-reth/crates/cli/src/lib.rs` L79-98; [issue 21687](https://github.com/ethereum-optimism/optimism/issues/21687)).
- base-reth-node: I found no such refusal in its CLI, and its network is built by Reth's own builder. An operator could probably switch it on [I, untested]. `docs/guides/P2P.md` in base/base says Reth supports snap/1; the source says otherwise.

### Discovery
- Base EL: discv5 with its **own protocol id `basev0`** (since Azul), discv4 off (`crates/execution/node/src/node.rs`). 5 bootnodes: `crates/common/chains/src/config.rs` L517-526. The ENR key for the EL fork id is `opel`. Current fork hash `169d85a3`, no next fork.
- Others: the shared `discv5` network, ENR `opel` (EL), `opstack` (CL; chain id as varint: `0a00` OP, `820100` Unichain, `f1bd0300` Ink, `e00300` World). 11 bootnodes: `rust/op-reth/crates/chainspec/src/bootnodes.rs`.

### Peers [M, 22:10-22:30 UTC, own Python peer, one address]
The first 120 Base dials announced a Geth client string; all later ones announced `listener/v0.1`.

| | Base | shared network |
|---|---|---|
| 90 s crawl | 1,880 records, ~731 at the live fork | 13,045 records, 331 with `opel` |
| dialled | 789 | 331 |
| completed Hello | **209** | 176 |
| still open 4 s after Status | **194** | OP 2, Ink 2, Unichain 3, World 4 of the chains of interest |
| advertised snap | **0** | **0** |
| client | base-reth-node, all but one | op-reth and relatives; no op-geth |

Base's EL peers are far easier to hold than its CL peers (cochain: ~20 dials a minute for 1-2 sessions). On the other chains EL slots are scarce ("too many peers").

### What a Base EL peer serves a stranger [M]
9 peers tried, 6 answered. Over eth/71:

| Request | Result |
|---|---|
| GetBlockHeaders by the newest hash | whole header in 80-100 ms; its keccak is the block hash |
| GetReceipts, head block | 36 receipts, 11 KB, 60-65 ms |
| GetReceipts, 1,000,000 blocks back | served by 5 of 6 |
| GetBlockAccessLists | empty entry |

Receipts were checked in full once: 45 receipts, blooms and trie rebuilt, **root equal to the header's receiptsRoot** (`rcroot.py`). Layout: `[type, status, cumulativeGas, logs]`; deposits (0x7e) add `depositNonce, depositReceiptVersion`. The request is `[id, firstReceiptIndex, [hash]]`. I tested the block RPC called latest, not how soon after gossip a peer can serve a block.

## 3. CL gossip and block time

- Topics `/optimism/<chainid>/{0..3}/blocks`; v4 (`/3/`) is in use. Message: snappy( 65-byte signature, parent beacon root, SSZ payload ). [S]
- The verifier recomputes the block hash, so stateRoot and receiptsRoot are bound to the signature. Base's signer: `0xAf6E19BE0F9cE7f8afd49a1824851023A8249e8a`, same as cochain sees. [S]
- Accepted window +5 s / -60 s; max 10 MiB; mesh 8 (6-12); heartbeat 500 ms; 30 connections by default. Base's client has no payload-by-number request, so **gaps are filled from EL peers or RPC**. [S, [D](https://docs.base.org/specifications/base-protocol/consensus/p2p)]
- Base's upgrades: Azul 2026-05-28; Beryl 2026-06-25 (**B20 tokens as Rust precompiles**); Cobalt 2026-09-30 (validity transactions); [Denim](https://docs.base.org/upgrades/denim/200ms-blocks) 2026-11-05 18:00 UTC, **200 ms blocks**, each with its own hash, state root and receipts. Milliseconds are in tx[1], a BaseTime deposit to `0x4200000000000000000000000000000000000030`, slot 0.
- Early Broadcast (since 2026-11-13): a block built at T reaches a well-connected node at ~T+120 ms and carries timestamp T+200 ms, leaving ~80 ms to get into the next. [D]
- Everest (EIP-8430 transactions) has no date.
- **Lagoon** on OP, Unichain, Ink, Soneium: 2027-01-11 16:00:01 UTC, governance pending ([upgrade 22](https://docs.optimism.io/notices/upgrade-22)). New last-in-block type `0x7D`, receipts gain `opGasRefund`, OP and Unichain interoperate. Decoder and EVM must be ready before.

### Flashblocks that remain
| Chain | Channel | Carries | State |
|---|---|---|---|
| Base | none: production stopped 2026-11-05, public WebSocket closed 2026-11-19 ([D](https://docs.base.org/upgrades/denim/migrate-from-flashblocks)); the name no longer resolves [M] | | gone |
| World Chain | `flblk/2` on devp2p | txs, real state root, **BAL** | live [M] |
| Unichain | [`wss://mainnet-flashblocks.unichain.org/ws`](https://developers.uniswap.org/docs/unichain/technical-information/flashblocks.md) | txs, receipts, new_account_balances, real receipts_root. **state_root and block_hash zero in 49 of 49; unsigned; no slots** | live [M] |
| OP Mainnet | [`wss://op-mainnet-fb-ws-pub.optimism.io/ws`](https://docs.optimism.io/op-mainnet/network-information/connecting-to-op.md) ("subblocks") | not seen: 429 "Global limit", twice | [M] |
| Ink | no endpoint found | | |

## 4. World Chain: block access lists on the wire today

### Protocol [S]
[`specs/flashblocks/p2p_v2.md`](https://github.com/worldcoin/world-chain/blob/main/specs/flashblocks/p2p_v2.md), `crates/p2p/src/protocol/handler.rs`. RLPx capability `flblk/2`, 5 ids: 0 Authorized, 1 Request, 2 Accept, 3 Reject, 4 Cancel. A node accepts any peer until `max_send_peers` (default 10).

```
Authorized = [ msg, authorization, actor_sig ]
msg        = [0, [payload_id, index, diff, metadata JSON, base | 0x80]]
authorization = [payload_id, timestamp, builder_vk (ed25519), authorizer_sig]
diff = [state_root, receipts_root, logs_bloom, gas_used, block_hash, transactions,
        withdrawals, withdrawals_root, access_list_data?]
access_list_data = [[changes (EIP-7928 AccountChanges), min_tx_index, max_tx_index], keccak]
base (index 0) = [parent_beacon_block_root, parent_hash, fee_recipient, prev_randao, block_number,
                  gas_limit, timestamp, extra_data, base_fee]
authorizer signs blake3(payload_id || timestamp_le64 || builder_vk)
builder signs    blake3(rlp(msg) || rlp(authorization))
```

### Measured: 60 s as a stranger
| | |
|---|---|
| Accepted us | 3 of ~9 nodes dialled, 0.5-0.7 s after connecting |
| Received | 490 messages, 178 distinct flashblocks, 30 blocks |
| BAL present, its keccak right | 178 of 178 |
| Builder signature right | 40 of 40 checked; key `625ebe95315d582101e3a63e0694794e591865ce70d9b8ec48c536789e281a32` |
| State root | never zero, different in every flashblock |
| Last flashblock against the canonical block | hash and root equal in 8 of 8 (39,321,255-262) |
| Delay from builder's stamp | p10 26 ms, **median 45 ms**, p90 99 ms, max 242 ms |
| Size | median 3.3 KB, p90 7.6 KB; the BAL 1.2 KB, p90 3.2 KB |
| Time before the block's timestamp | first ~1.6-1.8 s, last 0.12-0.76 s |

Limits:
- **The BAL is signed by the builder, not committed in the header.** A wrong list shows only when the part's storage root disagrees with a later proof. World's node can compute the state root from the list (`into_hashed_post_state`, `crates/primitives/src/access_list.rs`); a part-node checks its own storageHash instead.
- The mainnet authorizer key (`--flashblocks.authorizer-vk`) is not published that I could find. Pin the builder key seen and confirm it by matching canonical hashes.
- A flashblock can be dropped; keep a pending overlay until the canonical block.
- Serving nodes may optionally offer `worldchain_getFlashblockEvidence`, `_getFlashblockReceiptProof`, `_getPreconfirmedLogs` (default off).

## 5. Block access lists elsewhere

- **Base: none, no date.** [`docs/guides/GLAMSTERDAM.md`](https://github.com/base/base/blob/main/docs/guides/GLAMSTERDAM.md) plans the BAL inside the gossiped payload, left out of L1 batches, eth/71 and snap/2 "same as L1". Items there are open, including the bandwidth study.
- The implementation, [PR 5814](https://github.com/base/base/pull/5814), was **closed unmerged** (2026-11-11). [PR 7034](https://github.com/base/base/pull/7034) (open, 2026-12-17) begins "Base does not use block access lists" and removes the field from `ExecutionData`. Do not plan on Base BALs. [S]
- **OP Labs: none.** op-reth says OP blocks never carry them. A PR to put them in flashblock metadata ([20096](https://github.com/ethereum-optimism/optimism/pull/20096)) was closed on 2026-05-01: "may return to this at some point".
- Base's earlier flashblock BAL work ended with flashblocks.

## 6. TAKE over public RPC [M]

Every proof was walked from the header's stateRoot to the account and storageHash. Up to 200 slots a call were walked too, with no mismatch.

| Endpoint | 1 slot | 100 slots | 1,000 slots | 20,000 slots, `eth_call` override |
|---|---|---|---|---|
| Base `mainnet.base.org` | 13 KB, 0.12 s | 506 KB, 0.23 s | **5.0 MB, 0.53 s** | **1.28 MB, 0.43 s** |
| OP `mainnet.optimism.io` | 13 KB, 0.08 s | 543 KB, 0.32 s | refused, too large | 0.52 s |
| Unichain `mainnet.unichain.org` | 12 KB, 0.37 s | 580 KB, 2.1 s | 5.7 MB, 7.9 s | 5.1 s |
| Ink `rpc-gel.inkonchain.com` | 11 KB, 0.10 s | 449 KB, 0.67 s | 4.4 MB, 2.5 s | 0.60 s |
| World `worldchain-mainnet.g.alchemy.com/public` | 13 KB, 0.35 s | 594 KB, 0.67 s | 5.9 MB, 1.9 s | 0.35 s |

(Base: a Uniswap v3 pool; Unichain: the v4 PoolManager; the others: WETH. Slots 0..n, so many are proofs of absence.)

| Endpoint | getProof depth | Other |
|---|---|---|
| Base (base/v1.7.0) | 1,000 back fine; 10,000 and 100,000 timed out at 30 s; 1,000,000 "exceeds maximum proof window" | receipts, simulateV1, `optimism_syncStatus`, `optimism_outputAtBlock` OK; debug, trace refused |
| OP | 10,000 blocks; head to -2 sometimes "no state found" | `eth_getBlockReceipts` refused |
| Unichain | 1,000,000 fine; 10,000,000 fails | receipts OK |
| Ink | same; "latest" failed once | receipts OK |
| World | same; latest and -1 fail at times | receipts refused |

- **Ask for proofs a few blocks behind the head** (4 on OP): the proof store lags it.
- `eth_getBlockAccessList` and `debug_executionWitness` were refused everywhere. `eth_getStorageAt` works 100,000 back on all.
- Reth caps `eth_getProof` at 1,024 keys since v2.11.0; Base's node is older. Send at most 1,000.
- Base's public endpoint is free, rate limited, best effort ([D](https://docs.base.org/get-started/connect-to-base)). At 5 blocks a second, a proof each block will not last on it: ask only when touched.

## 7. SEND

| Chain | Endpoint | Connect / answer [M] |
|---|---|---|
| Base | `https://mainnet-sequencer.base.org` | 4-14 / 150-170 ms; reads refused ("rpc method is not allowed") |
| OP | `https://mainnet-sequencer.optimism.io` | 30 / 100 ms |
| Unichain | `https://mainnet-sequencer.unichain.org` | 110 / 340 ms |
| Ink | `https://rpc-gel.inkonchain.com` | 30 / 100 ms |
| World | `https://worldchain-mainnet-sequencer.g.alchemy.com` | 30 / 140 ms |

- No transaction was sent. Keep a TLS connection open: a good part of the time above is the handshake [I].
- **No public mempool.** Base always disables transaction gossip in its EL (`tx_gossip_disabled = true`) [S]. World propagates only to listed peers when `--tx-peers` is set (`crates/node/src/tx_propagation.rs`) [S]. op-reth has gossip on by default (`--rollup.disable-tx-pool-gossip`), but nodes forward to the sequencer; I did not listen for pending transactions there.
- So "all the messages in the network" on these chains means blocks and flashblocks, **not pending transactions**.
- Base orders by priority fee within a block, from a pool snapshot taken at the start of the build. [D]
- **Validity transactions** (`base_sendRawTransactionValidity`): the builder checks predicates on `storage` (address, slot, mask, operator, value), `balance`, `nonce` and `block_number` just before execution ([D](https://docs.base.org/specifications/build-transaction/predicates-and-safety.md)). A part-node can send "only if this pool's slot0 is still X", which makes its slot-level state directly useful.

## 8. Ladder of trust

| Rung | Base | OP + Unichain | Ink | World |
|---|---|---|---|---|
| Sequencer-signed | ~0.12-0.24 s | gossip | gossip | flashblock, 45 ms |
| Batch on L1 (safe) | **13-37 s behind** in 6 samples [M]; docs say ~2 min | not measured | | |
| L1 final | **~19 min** [M] | | | |
| Root claimed on L1 | **43-46 min** after the block; a game every 17-21 min | 18-27 min; hourly | 19-22 min; every 12 h | 19-31 min; hourly |
| Undisputed (anchor) | **5.0 days** | ~7.1 days | ~7.2 days | ~7.0 days |
| Game type | 621, AggregateVerifier: TEE proof at creation, ZK optional | 9, super root | 9 | 1, permissioned |

[M] from the factories (`gameCount`, `gameAtIndex`) at 22:25 UTC, 3 newest games each:

| Chain | DisputeGameFactory |
|---|---|
| Base | `0x43edB88C4B80fDD2AdFF2412A7BebF9dF42cB40e` (answers with games whose L2 blocks fit Base) |
| OP + Unichain, shared | `0xEAB7DE19B50083C1a7b95e01fF19Ace614C83536` |
| Ink | `0x10d7B35078d3baabB96Dd45a9143B94be65b12CD` |
| World | `0x069c4c579671f8c120b1327a73217D01Ea2EC5ea` |

- A Base game covers 6,000 blocks with an output root every 300 blocks (60 s) in `extraData`: `[0,32)` L2 block, `[32,52)` parent, then the roots ([D](https://docs.base.org/specifications/base-protocol/proofs/proposer)). With both TEE and ZK proofs it finalizes in 1 day.
- Only Base's claim comes with a proof when made. The others are bare claims, open to dispute (World: by permitted parties only) [I].
- An output root is `keccak(version || stateRoot || messagePasserStorageRoot || blockHash)`, so one audited root proves the whole header. [I, from the OP Stack specification as I know it; not re-read]
- The BN254 warning (Ethereum Foundation, 2026-12-06) weakens SNARK-wrapped proofs. OP Labs postponed ZK proofs on 2026-12-07; Base says its several proof systems cover it ([3](https://cointelegraph.com/news/bn254-explained-what-ethereums-warning-means-for-crypto), seen in search only). **Do not treat ZK alone as the top rung.**

## 9. A full Base node

[Docs](https://docs.base.org/specifications/node-operators/snapshots), v1.7.0: 8+ cores, 32 GB RAM minimum, 64 recommended, local NVMe. Base itself runs i7i.12xlarge.

| Snapshot | Size |
|---|---|
| minimal | ~770 GB |
| full | ~1.5 TB |
| full + proofs history (15 days) | ~2.1 TB |
| archive | ~4.5 TB |
| archive + proofs | ~5.1 TB |

Disk rule: 2 x chain + snapshot + 20%. Proof backfill takes 24-48 h. A part-node of a few pools needs megabytes [I].

## 10. How FOLLOW works without a BAL (Base, Ink, Unichain, OP)

1. A signed block arrives by gossip. Its transactions are there; its logs are not.
2. Fetch receipts by hash from 2-3 EL peers at once. Rebuild receiptsRoot. A wrong answer is caught; a peer can only stay silent.
3. No log from a watched contract: carry the state forward, provisional. A log: the pool changed.
4. Get the new slots, fastest first:
   - **From the event**: a v3/v4 `Swap` gives sqrtPrice, liquidity and tick after the swap, enough to quote inside the current range.
   - **Run the transaction** in revm on the part, fetching missing outside slots.
   - **`eth_getProof`** of the slots the event implies, 1-4 blocks later.
5. Commit when the part's own storageHash equals the proved one. Every N blocks, one zero- or one-key proof per contract (~13 KB) shows nothing was missed.

Step 5 matters: **a contract can change storage without a log**. That is rare in v3 pools, but not to be assumed for arbitrary contracts. [I]

## 11. Proposals, best first

1. **World Chain part-node on `flblk/2`.** One session gives HEAD and FOLLOW; TAKE is one proof call at head-4. It is the only OP chain where the design needs no re-execution, and the protocol already worked from a small Python script.
2. **Base part-node: gossip + receipts from EL peers + proof on touch.** Reuse cochain's gossip listener; add discv5 `basev0`, an eth/71 client and the receipts check. All three were exercised today.
3. **State-conditional sending on Base** with `storage` predicates from the part's own slots. Test on Sepolia first.
4. **One friendly or own base-reth-node with `--snap.v2`** as range server and proof source. Try the flag on Sepolia before renting ~2 TB. Only worth it for large contracts such as the v4 PoolManager, or when the public RPC limits bite.
5. **L1 audit rung**: check a part's root every 60 s of Base time against the intermediate roots, ~45 min late.
6. **Ink, Unichain, OP with the code of 2**, after Lagoon's decoder is in. Unichain's WebSocket can serve as an untrusted early hint.
7. **Do not build for Base BALs.** Watch `GLAMSTERDAM.md` and PR 7034.

## 12. Looked for and not found

- Any node serving snap on an OP chain; a test that base-reth-node accepts `--snap.v2`.
- A date for BALs on Base or OP Labs chains.
- World Chain's published mainnet authorizer key.
- An Ink flashblock endpoint; the content of OP Mainnet's subblock stream (429).
- Whether a Base EL peer can serve receipts within the 200 ms of a new block, and how many such requests a stranger may make.
- Pending-transaction gossip on op-reth chains: not listened for.
- The batch lag of OP, Unichain, Ink and World.
