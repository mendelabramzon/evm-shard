# Robinhood Chain (4663) for a part-node

> Checked afterwards by others: [checks.md](checks.md) has what they corrected. It goes before what is written here.

Read and measured 2026-12-22, about 21:00-22:20 UTC. Tags: **[src]** read in source, **[doc]** official docs, **[meas]** measured here,
**[3p]** third party, **[inf]** inferred. Scripts and raw answers: (working files, not kept: `robinhood/`).
RPC names: RH = rpc.mainnet.chain.robinhood.com, dRPC = robinhood.drpc.org, Pocket = robinhood.api.pocket.network,
PN = robinhood-rpc.publicnode.com, BX = robinhood.rpc.blxrbdn.com.

## 1. What this means for the design

| need | today, without a node or a key | state |
|---|---|---|
| HEAD | public feed: signed `blockHash` per block; fetch the header by hash, `keccak(rlp(header)) == blockHash` gives `stateRoot`. The standard 16-field header RLP works | header hash recomputed [meas]; the feed signature is cochain's |
| TAKE whole | `debug_storageRangeAt` on dRPC, no key: hashed key, preimage and value in order. Rebuild the trie, compare with `storageHash` in `eth_getProof` | **done [meas]**: v3 META/USDG, 4,522 slots, 1 page, root equal |
| TAKE slots | `eth_getProof` at latest | v4 must go this way: PoolManager is ~19 M slots |
| FOLLOW | `debug_traceBlockByNumber` + `prestateTracer` `diffMode` on Pocket or dRPC, no key | **checked [meas]**: 3 blocks, 10 changed slots of 2 contracts, 10 equal to `eth_getProof` at that block |
| FOLLOW early | Fast Feed (paid): each tx with receipt and logs before the block is on the public feed | not bought; docs only |
| RUN | EVM with Arbitrum rules, plus the filter list of precompile 0x74 (section 4) | open |
| SEND | `eth_sendRawTransaction` to the sequencer URL; order is by tip since 2026-12-17 | documented; nothing sent |

The third-party debug calls are favours, not contracts: ~10 blocks/s x 7-480 KB a trace is a heavy load for a keyless endpoint
(three consecutive traces: 194, 155, 155 KB). Use them to bootstrap and audit; use a paid provider or an own node for the steady state [inf].

## 2. Chain facts

| | value | how |
|---|---|---|
| public mainnet | 2026-07-01 | [Arbitrum DAO factsheet](https://forum.arbitrum.foundation/t/arbitrumdao-factsheet-robinhood-chain-mainnet-launch/31041) |
| block 1 | timestamp 1777567931 (2026-04-30); genesis hash `0xaad15f3d...305c` | [meas] |
| block time | 100 ms nominal [doc]; 9.0 blocks/s over the last 864,000 blocks | [meas] |
| transactions | **~57/s**: 72 blocks spread over 23.6 h, 453 user txs; median 3 a block, mean 6.3, max 74. Small sample, long tail | [meas] |
| earlier burst | 240-286 tx/s for some minutes on 2026-12-10, 97% to one contract | cochain README |
| gas | 1.06 M a block, 9.6 Mgas/s (same sample) | [meas] |
| node version | RH runs nitro v3.14.0-rc.1; others v3.11.2 to v3.13.0. Latest stable release v3.13.0 (2026-12-08) | [meas], GitHub |
| ArbOS | 61 (`arbOSVersion()` = 116 = 55+61; mixHash agrees); no upgrade scheduled | [meas] |
| data | Ethereum blobs, no committee: `DataAvailabilityCommittee: false` | [chain info](https://cdn.robinhood.com/assets/generated_assets/hoodchain_docsite/chain-node-configs/robinhood-chain-info.json) |
| batches | 23 in 60 L1 blocks (~31 s apart); the one looked at: type 3, 3 blobs, `0x3e5aa082` | [meas] |
| genesis | custom file (626,691 bytes, has an alloc) needed to start a node | [doc], [meas] |
| max code size | 96 KB, init code 192 KB | [doc], chain info |

**What the transactions are.** 21% (95 of 453) call `0xe844701934d9c6085b292e428f41b911cc0b3872` (one own event each) and 15% (69)
call `0x3abe1cd339f8b94d4ab0eaaa4e02fdda35a9953f`, which emitted **no log in any of 69 receipts**. Packed short selectors; they look like
price updates of proprietary AMMs or bots [inf]; owners not identified. In 44 blocks with receipts: 347 txs, 80% succeeded, 132 swap
events (88 v3-style, 44 v4). 317 of 453 txs set a nonzero priority fee. Consequence: such contracts cannot be followed by events.

### Contracts on Ethereum ([protocol contracts](https://docs.robinhood.com/chain/protocol-contracts/), chain info; read at L1 26,688,8xx)

| | |
|---|---|
| Rollup | `0x23A19d23e89166adedbDcB432518AB01e4272D94` (deployed at 24,994,238) |
| SequencerInbox | `0xBd0D173EEb87D57A09521c24388a12789F33ba96` |
| Delayed Inbox | `0x1A07cc4BD17E0118BdB54D70990D2158AbAD7a2D` |
| Bridge / Outbox | `0xDf8755334ce7A73cCF6b581C02eA649AE3E864b3` / `0xf0ce991ea4A0d2400A4AB49b20ae333f6Dce3DE9` |
| batch poster = feed signer | `0xdaa526086787d9debe1d7f3ffdb1fe50cf8687f4` (`isBatchPoster` = 1) |
| validators | BoLD, whitelist ON. `getValidators()`: `0xa0a1d8cd6f867a583a39232a477ff231afd8ec4c`, `0x992d8d50548fcccaf11147a9a692c496011c8aa0`; operated by Offchain Labs and Alchemy [doc] |
| `confirmPeriodBlocks` | 45,818 L1 blocks = 6 d 8.7 h; `challengeGracePeriodBlocks` 14,400 |
| stake | 1 WETH; `minimumAssertionPeriod` 75; `validatorAfkBlocks` 201,600 (28 d) |
| `wasmModuleRoot` | `0xc10cd7ec6acaf1c441a3f6bd0900ad20f15855ba775a96f1939118cbc629dc97` |
| `maxTimeVariation` | 28,800 blocks / 300 blocks / 345,600 s / 3,600 s |

**L1 as an anchor [meas].** An assertion puts an L2 block hash on Ethereum. Two seen 210 L1 blocks (42 min) apart; the newest named block
144,392,540, 0.86 h behind the head. `AssertionConfirmed` (`0xfc42829b...`, data = blockHash, sendRoot) named a block 154.4 h old.
`safe` was 434 s behind, `finalized` 799 s. In `AssertionCreated` (`0x901c3aee...`) the new block hash is data word 13 (from 0).

**Governance.** Security council of 8 (Robinhood has 2): 6 of 8 with a 7-day timelock, 7 of 8 for emergencies without it
([governance](https://docs.robinhood.com/chain/governance/)). [L2BEAT](https://l2beat.com/layer2s/projects/robinhood): "not even a Stage 0 project",
two whitelisted challengers, contracts instantly upgradable [3p].

## 3. Feeds, ordering, sending: changed on 2026-12-17

Sources: [Sequencer Feed](https://docs.robinhood.com/chain/sequencer-feed/), [PGA](https://docs.robinhood.com/chain/priority-gas-auction/),
[Notices](https://docs.robinhood.com/chain/notices-and-upgrades/), [Connecting](https://docs.robinhood.com/chain/connecting/).

| endpoint | what | terms |
|---|---|---|
| `wss://feed.mainnet.chain.robinhood.com` | public block feed; permessage-deflate required since 2026-09-17 | free, no uptime promise |
| `wss://delayed-feed.mainnet.chain.robinhood.com` | same, ~500 ms later, separate capacity (since 2026-09-22) | free, the supported fallback |
| `wss://fast-feed.mainnet.chain.robinhood.com` | **each tx when executed, with receipt and logs, before its block is on the public feed** | ticket, 1 connection each |
| `wss://txfeed.testnet.chain.robinhood.com/` | testnet Fast Feed; labelled "public", yet 401 without a token [meas] | testnet ticket, 1 h, min 0.0004 |
| `https://sequencer.mainnet.chain.robinhood.com` | takes transactions; `eth_chainId`, `eth_blockNumber`, `eth_getBalance` do not exist there [meas] | - |

**Fast Feed.** Tickets contract `0x4f3de96fc38e98df5EbFa626b0EAE67A4b491655`, paid in WETH from an internal balance. Rounds of 1 h,
target 25, at most 200 tickets, floor 0.0007 WETH, EIP-4844-style pricing. Buy in round N for N+1 with `purchaseTickets(round, price, n, keccak(apiKey))`;
connect with `Authorization: Bearer <apiKey>`. On chain now: round 1544, **price 0.0023575 WETH (~$3.6 at ~$1,546/ETH), 26 sold**. All day at that
price ~$87, at the floor ~$26 [inf]. JSON: `version, kind (Transaction|PGARoundEnd), timestamp_ms, pga_round, transaction{block_number, tx_index,
raw_tx, tx_hash, receipt{status, gas_used, gas_used_for_l1, cumulative_gas_used, effective_gas_price, base_fee, logs[]}}`. Block numbers are
tentative, messages may be dropped, no replay, no state, **no signature in the documented fields**. Robinhood says it saves "roughly 10ms of
waiting on a local node". So: an early hint, to be settled by the signed public feed.

**Order.** Priority gas auction since 2026-12-17: highest tip first inside each 100 ms block, ties by arrival; private mempool. No Timeboost: PGA is
the ordering policy (Arbitrum One dropped Timeboost for PGA too). A tx not included in 12 s is dropped with an error; reverts pay the tip; a replacement
needs +10% and both stay in the queue. `getCollectTips()` = 1 on chain. "Differences from Ethereum" still says first-come, first-served: stale.

**Fees [meas].** Minimum base fee 0.02 gwei; sampled 0.0200-0.0210. Block and tx gas limit 32 M (`getMaxTxGasLimit`, `getMaxBlockGasLimit`);
calldata 95 KB a block [doc]. Header `gasLimit` is the usual 2^50. EIP-7623 active since 2026-12-02 (`isCalldataPriceIncreaseEnabled` = 1).

## 4. Transaction filtering is part of the state transition

[L2BEAT](https://l2beat.com/layer2s/projects/robinhood) describes `ArbFilteredTransactionsManager`, precompile `0x...0074` of ArbOS 61: a filterer registers tx
hashes and the state transition then fails them, even when forced in through L1. 6,277 entries on 2026-12-14 [3p; not read in Nitro source here].
Robinhood's docs admit sequencer-level screening. A node that re-executes feed transactions must hold that precompile's state too, or it will diverge [inf].

## 5. Running a full node

[Docs](https://docs.robinhood.com/chain/run-a-full-node/): 8+ cores, 64 GB RAM (128 recommended), local NVMe of 2x chain size + 20%, an L1 execution RPC **and** a beacon
endpoint. Image named `offchainlabs/nitro-node:v3.11.2-3599aca` (notices recommend v3.11.4). Flags: `--chain.info-files`, `--init.genesis-json-file`,
`--parent-chain.connection.url`, `--parent-chain.blob-client.beacon-url`, `--node.feed.input.url` (twice: public and delayed), `--init.url=<snapshot>`.

[Snapshots](https://snapshot-explorer.arbitrum.io/?chain=Robinhood+Chain), base `https://robinhood-snapshots.offchainlabs.com` [meas, its API]:

| date | type | size | state scheme |
|---|---|---:|---|
| 2026-12-14 | Pruned | 1,322 GB | hash |
| 2026-12-19 | Full-path | 1,378 GB | path |
| 2026-12-16 | Archive-path | 1,966 GB | path |

Pruned grew 46 GB in 11 days (~4 GB/day). The docs say archives must sync from genesis; the explorer does list archives.

## 6. RPC endpoints [meas unless said]

| | getProof latest | older proof | old storage | block trace, diffMode | storageRangeAt | createAccessList |
|---|---|---|---|---|---|---|
| RH | yes | 100 back (task's measurement) | - | no | - | no |
| PN | yes | not 1,000 back | token needed | no | - | yes |
| dRPC | yes at `latest`; failed at an explicit number 5 back | no | yes (block 50 M) | **yes** | **yes** | yes |
| Pocket | yes, also by recent number | not 1,000 back | yes (block 50 M) | **yes** | no | yes |
| BX | yes, also by recent number | not 1,000 back | no | no | no | yes |

* RH answered 429 "limit will reset in 60 seconds" after some 65 spaced requests (several large multicalls). `eth_getLogs`: 10,000,000 blocks for one value a topic, 100,000 with a list.
* [Chainstack](https://docs.chainstack.com/docs/robinhood-methods.md) (key): `debug_trace*`, `debug_storageRangeAt` on recent blocks, `eth_getProof` ~128 blocks. [Alchemy](https://www.alchemy.com/rpc/robinhood.md): no debug or trace API.
  [QuickNode](https://www.quicknode.com/docs/robinhood.md): debug methods. Robinhood also lists Blockdaemon, Validation Cloud, GlobalStake, Pinax. Prices and rate limits not compared.
* `debug_storageRangeAt(block, i)` gives the state BEFORE tx i ([state_accessor.go](https://github.com/OffchainLabs/go-ethereum/blob/master/eth/state_accessor.go), `stateAtTransaction`). For the state after block N ask N+1 with index 0.
  My take used the last index of its block and matched `storageHash` at `latest`; the same-block proof call failed, so it shows the pool unchanged between the two, not a same-block match.

**Contract sizes**, estimated from the density of the first 1,000 hashed keys: v3 USDG/WETH 0.01% ~97,000 slots; NVDA/WETH ~40,000; cbBTC/USDG ~8,000; META/USDG 4,522 (counted);
stock registry 198 (counted); **v4 PoolManager ~19.2 million**, ten times mainnet's. At evm-shard's 235 bytes a slot that is ~4.5 GB: hold chosen v4 pools by slot.

## 7. Uniswap (addresses from developers.uniswap.org; code present on chain where marked *)

| | |
|---|---|
| v2 factory* / router | `0x8bceaa40b9acdfaedf85adf4ff01f5ad6517937f` / `0x89e5db8b5aa49aa85ac63f691524311aeb649eba` |
| v3 factory* | `0x1f7d7550b1b028f7571e69a784071f0205fd2efa` |
| v3 position manager* / QuoterV2 / TickLens | `0x73991a25c818bf1f1128deaab1492d45638de0d3` / `0x33e885ed0ec9bf04ecfb19341582aadcb4c8a9e7` / `0x7dfd4f31be6814d2906bde155c3e1b146eac1468` |
| v4 PoolManager* | `0x8366a39cc670b4001a1121b8f6a443a643e40951` |
| v4 PositionManager* / StateView* / Quoter | `0x58daec3116aae6d93017baaea7749052e8a04fa7` / `0xf3334192d15450cdd385c8b70e03f9a6bd9e673b` / `0x8dc178efb8111bb0973dd9d722ebeff267c98f94` |
| Universal Router / 2.1.2 | `0x8876789976decbfcbbbe364623c63652db8c0904` / `0x204FAca1764B154221e35c0d20aBb3c525710498` |

Pages: [v2](https://developers.uniswap.org/docs/protocols/v2/deployments), [v3](https://developers.uniswap.org/docs/protocols/v3/deployments/v3-robinhood-chain-deployments), [v4](https://developers.uniswap.org/docs/protocols/v4/deployments).
Multicall3 is at its usual `0xcA11bde05977b3631167028862bE2a173976CA11`.

**Volume, 24 h** ([DefiLlama](https://api.llama.fi/overview/dexs/robinhood-chain)): $272 M in all; Uniswap v3 $82 M, v4 $59 M, Aero Slipstream $34 M, Metric $16 M, Ramses $11 M. TVL $974 M.

### Pools worth watching (GeckoTerminal 24 h; state read by eth_call)

v3, each equal to `factory.getPool`. All nine have the protocol fee on (`feeProtocol` 0x44 = 1/4 each way).

| pool | address | fee / spacing | trades | volume | TVL |
|---|---|---|---:|---:|---:|
| **WETH/USDG** | `0x52e65b17fb6e5ba00ed806f37afcd2daa50271ca` | 100 / 1 | 169,978 | $41.4 M | $8.2 M |
| ANT/USDG | `0x75ae79fd767a7cc410ab4eed13f8d3498e878d6a` | 500 / 10 | 29,477 | $8.0 M | $1.1 M |
| NVDA/WETH | `0x62ab521f71431f78ac374cdbadc6cda3c8916b6c` | 500 / 10 | 16,144 | $6.1 M | $1.4 M |
| SPCX/WETH | `0xc3c9f0171490ef0f4536fe493f3b0ebb5ee0cb5e` | 500 / 10 | 15,885 | $1.5 M | $0.3 M |
| SPCX/USDG | `0xc61284332117c3fb23a2a56cceffd07f7af60029` | 500 / 10 | 15,184 | $3.7 M | $1.2 M |
| WETH/USDG | `0x69bfaf19c9f377bb306a89aed9f6b07e2c1a8d9a` | 500 / 10 | 13,248 | $1.6 M | $0.7 M |
| NVDA/USDG | `0xd4eb21209c4d6093f80b5b84f5c45cc093ea14a3` | 500 / 10 | 9,735 | $2.1 M | $1.5 M |
| META/USDG | `0xbfeb2e8adc8ad18878cb4c625e24030b9671e44d` | 500 / 10 | 6,395 | $2.0 M | $0.1 M |
| cbBTC/USDG | `0x9664d869540e9d0a76f12c6623946c6d5d201e09` | 500 / 10 | 5,465 | $0.6 M | $0.15 M |

WETH/USDG 0.01% read: tick -202885 (~$1,546/ETH), liquidity 462575479212415265; later raw slot 0 `0x0001442a402a400e6cfce78a...` equals `slot0()` in the
standard v3 layout, slot 4 equals `liquidity()`; its oracle ring is 10,816 long. It logged a swap in 8 of 44 sampled blocks.

v4 (pool key checked: keccak(key) = id):

| pool | id | fee / spacing | hooks | trades | TVL |
|---|---|---|---|---:|---:|
| ETH/USDG VolatilePair | `0xa791e5169faf703c0b63fd9552c33ec1128a773a00f5dc33a640da62a022cd35` | dynamic / 1 | `0x987e330f00b79864a07fe81dfac344d0078abcc0` | 25,374 | $3.6 M |
| SPY/USDG | `0xe1ae6a4c6ccc9f037389a8d50a4f577bde1a9fe01d85d88ecbbd39955ce53288` | 100 / 1 | none | 6,439 | $0.3 M |
| ETH/USDG | `0xbac3aa3b91584a53a579b3c999a56756e954e59247e497bad1d25a4334bde551` | dynamic / 10 | `0x06a889870c8f83640d6816319f72e2aa579b6080` | 4,836 | $3.5 M |
| ETH/NVDA | `0x71f9660f9535e3e81d720696a58ea80274da8b2c6eb7c3acb22611d977439a5c` | 500 / 10 | none | 3,925 | $0.07 M |
| GOOGL/SPY | `0x6d0f67069596c7ef9d1ce6981c1b6dbcd9a91b0c5393aebe9dd07c35e412df30` | 250 / 3 | none | 3,895 | $0.5 M |

* `0x987e...` is Uniswap Labs' [VolatilePairHook](https://developers.uniswap.org/docs/protocols/uniswap-labs-hooks/volatile-pair/deployments), an upgradable proxy; its fee is in the hook (`feeConfig(poolId)`). Address flags: before/after initialize, before/after add liquidity, before/after swap.
* `0x06a8...`: beforeInitialize + beforeSwap; owner not identified. `0xb3ca29cf721380cee8b8e4755f3865ebc68fe8cc` (MOW/ETH, $29 M "TVL", 1,168 trades) has the swap-delta flags, so pool math alone is wrong there.
* long.xyz launchpad pools live in the same PoolManager (hook `0x4e3468951d49f2eea976ed0d6e75ffcb44a9a544`, spacing 8). Keys missing from PositionManager come from the `Initialize` event.
* **By volume v4 looks different and is not real**: eleven USDG pools named PONS, CASHCAT and AI, each a different token, show $51-60 M with 22-61 trades and mostly zero liquidity: wash trading [inf]. Rank by trades and liquidity, never by volume.

**Other concentrated-liquidity DEXes are not v3 copies.** Aero Slipstream (factory `0xc63d7338c178e805c544b8f897066bd3bbcbe136`): `slot0()` has 6 words, no fee protocol, fee dynamic. Ramses (factory `0xe0c4ceb92d08ca985bb70fe0a22feb121a9854a8`): 7 words, `fee()` separate from spacing.
WETH/USDG there: `0x7615926023bb149f36095645c2a81dc367d39750` (28,893 trades) and `0xfae65eaa11943f45e83d5b45dc7a7c801c51bfb0` (16,638).

## 8. Tokens

WETH `0x0Bd7D308f8E1639FAb988df18A8011f41EAcAD73`; USDG `0x5fc5360D0400a0Fd4f2af552ADD042D716F1d168` (6 decimals). No canonical USDC on Robinhood's
[token page](https://docs.robinhood.com/chain/contracts/); USDG is the dollar.
Stock tokens: 216, all active, from `https://api.robinhood.com/rhj/assets`; full list saved in (working files, not kept: `robinhood/stock-tokens-4663.json`).

NVDA `0xd0601CE157Db5bdC3162BbaC2a2C8aF5320D9EEC`, SPCX `0x4a0E65A3EcceC6dBe60AE065F2e7bb85Fae35eEa`, SPY `0x117cc2133c37B721F49dE2A7a74833232B3B4C0C`,
QQQ `0xD5f3879160bc7c32ebb4dC785F8a4F505888de68`, META `0xc0D6457C16Cc70d6790Dd43521C899C87ce02f35`, AAPL `0xaF3D76f1834A1d425780943C99Ea8A608f8a93f9`,
GOOGL `0x2e0847E8910a9732eB3fb1bb4b70a580ADAD4FE3`, TSLA `0x322F0929c4625eD5bAd873c95208D54E1c003b2d`, MSFT `0xe93237C50D904957Cf27E7B1133b510C669c2e74`,
AMZN `0x12f190a9F9d7D37a250758b26824B97CE941bF54`, COIN `0x6330D8C3178a418788dF01a47479c0ce7CCF450b`.

### Stock tokens: can a pool's balance move without a pool event? [src: Sourcify, `src/Stock.sol`, implementation `0xb35490d6f9163de4f80d88dc75c3516eb64c5ae2`]

* **Not rebasing.** `balanceOf` is raw. Splits and dividends change `uiMultiplier()` (ERC-8056) only: CRWD 4.0, SNDK 8.0, NVDA 1.00188. The PRICE a pool should show moves with it, and `uiMultiplier()` switches by clock at `effectiveAt` **with no transaction and no storage write**. Watch slots base..base+2 at `0x395525728d1d6f4af44d273368682dd92b28e7464d750ef3212d3cb7f5959d00` (multiplier, new, effectiveAt).
* **Can be burned from a pool.** `adminBurn(from, amount)` (ADMIN_BURNER_ROLE) needs neither unpaused nor unblocked: the pool's balance falls, with a Transfer event of the token and no pool event.
* **Can stop.** One contract, `0xe10b6f6b275de231345c20d14ab812db62151b00` (AccessControlsRegistry), is the beacon, global pause and block list of the stock tokens (NVDA's beacon slot read; 198 slots in all). Transfers, transferFrom and approve revert if paused or if sender, recipient or caller is blocked. Each token has its own `paused` too. Swaps then revert while the pool's state stays still. `upgradeTo` there changes every token's code.
* `oraclePaused()` is advisory only. Balances: OpenZeppelin ERC-7201 base `0x52c63247e1f47db19d5ce0460030c497f067ca4cebf71ba98eeadabe20bace00`.

### USDG [src: Sourcify, implementation `0x68184c449e1a8f34fa18d289737129fd27b66f8f`]

* Balances: mapping at slot 1, **packed**: low 8 bytes balance (uint64), then uint64 shares, uint16 payout group, uint40 time. Mask the low 64 bits. For WETH/USDG 0.01%: slot `...e7fbb10686` = `balanceOf` 996,360,128,134 [meas].
* Rewards are never included in `balanceOf`. Freeze map at slot 7; pause packed in slot 4; `decreaseSupplyFromAddress` burns from an address with a Transfer event. Upgradable (UUPS), with facets.

## 9. Terms of service ([page](https://docs.robinhood.com/chain/terms-of-service/), last updated 2026-12-17)

They cover the sequencer, Fast Feed, public RPC, snapshots and docs, not the chain itself. Points that matter (not legal advice):

* 2.3 lists as prohibited "Any activity that interferes with, disrupts, degrades, or attempts to circumvent the intended operation ... including ... **use of automated tools (such as bots, scrapers, or spiders)**". Read literally it could cover any program; read in place it is about disruption. The docs meanwhile offer the feeds to trading bots.
* 2.1: the public RPC is rate limited and "not intended for production-grade, high-throughput, or latency-sensitive applications".
* 2.4(a): Services used "solely for lawful testing, experimentation, evaluation, and development purposes".
* 5.2: no making the Services available to third parties, no mirroring them into another application, no use "to develop or operate a competing product or service". **Re-serving the feed or RPC answers publicly is the exposed case.**
* 2.2: no VPN or proxy that masks location.

A production service should ask Robinhood in writing, or take its data from a provider with its own contract or from Ethereum's blobs.

## 10. Not found, not done

* No official TPS figure or `eth_getProof` depth; no published numeric rate limit for the public RPC.
* Owners of `0xe844...`, `0x3abe...`, `0x06a8...`. Blockscout is behind a bot check and was not used.
* Fast Feed lead over the public feed not measured (needs a ticket, that is, a transaction). Mainnet tip levels not measured beyond "70% set one".
* 0x74 filtering not read in Nitro source. FOLLOW checked on 3 blocks only. No long run against the keyless debug endpoints.
* Tatum, Blockdaemon, Validation Cloud, GlobalStake, Pinax not tested.
