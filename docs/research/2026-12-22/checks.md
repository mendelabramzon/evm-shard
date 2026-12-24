# What two checkers found when they tried to refute the reports

2026-12-22. After the seven reports were written, two others who had not written them were given their 80 heaviest claims,
asked to refute each, and measured again with programs of their own where that could be done. **Where a report and this
page differ, this page is right.**

| verdict | claims |
|---|---|
| holds | 64 |
| holds in part | 13 |
| wrong | 2 |
| could not check | 1 |

## Wrong, right in part, or not to be checked

### nitro-5: holds in part

*Claimed:* The public RPC's state is behind the feed. Asked 0 to 0.25 s after a message arrived, 0 of 36 header and proof calls succeeded across both chains. At 1 s, 11 of 12 did. At 2 s, 2 of 6 Arbitrum One calls still missed and Robinhood answered all 6.

*Found:* Measured with verify1/t/lag.py: header by feed hash plus eth_getProof at that block, sent d seconds after the feed message arrived. Official hosts: arb1.arbitrum.io 0/3 at 0 s, 0/3 at 0.25 s, 1/3 at 0.5 s, 3/3 at 1 s and at 2 s. rpc.mainnet.chain.robinhood.com 0/4, 0/4, 2/4, 4/4 at 0, 0.25, 0.5 and 1 s. Other free endpoints were not behind: robinhood-rpc.publicnode.com 14/14 at 0 s, robinhood.rpc.blxrbdn.com 14/14 at 0 s, robinhood.api.pocket.network 2/4 at 0 s and 4/4 at 0.25 s, arbitrum-one-rpc.publicnode.com 3/3 at 0 s.

*So:* The 0.5 to 1 s lag belongs to the two official RPC hosts, not to public RPC in general. PublicNode (both chains) and bloXroute (Robinhood) had header and proof the moment the feed message arrived, answered in 40-60 ms and about 130 ms. So the report's conclusion that 'only running the transactions itself removes that' is wrong. All from one machine.

### nitro-8: holds in part

*Claimed:* A REST archive of signed feed messages is live: /feed/v1/info and /feed/v1/chunk/<multiple of 50>. It held about 600 messages (2.6 min) on Arbitrum One and about 5,350 (9.6 min) on Robinhood.

*Found:* The endpoints and the 50-message chunks are real. The Robinhood window is not. Cloudflare headers separate origin from cache (verify1/t/win.py, win2.py): with cf-cache-status MISS (the origin answered), chunks 89 to 336 messages back gave 200, and chunks 398, 469, 531 and 1,019 back gave 410. The old chunks that still gave 200 (1,000 and 3,031 back) were cache HITs, served with 'max-age=600, immutable'. 600 s is the report's 9.6 minutes. The WebSocket agrees: asked for 1,500 back, it started at the oldest it had, about 300 back. On Arbitrum One the origin served 606 back; older 200s (713 to 1,025) were cache HITs, and 1,229 gave 410.

*So:* Robinhood's archive holds about 350-400 messages, roughly 40 s, not 5,350 (9.6 min). Older chunks answer only if somebody else fetched them through the same Cloudflare location in the last 10 minutes. Arbitrum One holds at least about 600 messages (2.6 min); its socket replayed about 780. docs/other-chains.md in evm-shard already repeats the 9.6 minutes and needs the fix.

### nitro-16: holds in part

*Claimed:* The Nitro code is under BUSL-1.1. Its production grant is for an interface to interact with and query a Covered Arbitrum Chain. Whether Robinhood Chain is covered is unclear from the text. It turns Apache-2.0 on 2030-12-31.

*Found:* Read LICENSE.md at v3.13.0 and the AEP terms PDF (effective 2025-06-06). Covered Arbitrum Chains are a named list (One, Nova, three testnets), chains the DAO designates, and Layer 3s settling to a covered chain. The licence converts on the Change Date or on the fourth anniversary of that version's first public release, whichever comes first.

*So:* v3.13.0 was published 2026-12-08, so it turns Apache-2.0 on 2030-12-08, before 2030-12-31. The grant also covers deploying and operating a chain that settles to a covered chain or falls under the Expansion Program. By the plain text Robinhood is not a Covered Chain unless the DAO designated it: it is not on the list and it settles to Ethereum. The AEP licence is for whoever operates the chain, not for a third party's node. Not legal advice.

### nitro-19: holds in part

*Claimed:* Transactions go by HTTPS to https://arb1-sequencer.arbitrum.io/rpc, with five fallbacks, on Arbitrum One. For Robinhood the docs pages read name only the public RPC and providers.

*Found:* The Arbitrum One part is right (arbitrum_chain_info.json: sequencer-url plus five secondary-forwarding targets). The Robinhood part is refuted by the page the claim cites: docs.robinhood.com/chain/connecting, table 'Public Endpoints', has the row 'Sequencer | https://sequencer.mainnet.chain.robinhood.com'. The host is live and answers 'method does not exist' to eth_chainId.

*So:* Robinhood documents a sequencer endpoint for sending: https://sequencer.mainnet.chain.robinhood.com (testnet https://sequencer.testnet.chain.robinhood.com).

### opstack-9: holds in part

*Claimed:* Public RPC suffices for TAKE: accounts proved to the header state root on all five chains. On Base, 1,000 proved slots took 0.53 s and 5.0 MB; an eth_call with a code override read 20,000 slots in 0.43 s and 1.28 MB. OP's endpoint refuses 1,000 slots as too large but takes 100.

*Found:* Reproduced on Base: 1,000 keys, 5.0 MB, 0.74 s; the override read 20,000 slots, 1.28 MB, and its slot 0 and slot 4 equalled eth_getStorageAt. OP: 100 keys fine at head-20, 1,000 keys 'backend response too large'. The other three chains were not repeated. The report's proof.py reads slots 0..n, that is, slots already known.

*So:* Those numbers show that known slots can be read and proved, not that a contract can be taken whole with nothing missing. That needs the ground-key walk, which I ran on Base (Reth) for pools of 38 and 18 slots, with the rebuilt root equal to storageHash. The override call returns unproved values and needs the slot numbers. On OP 'latest' failed ('no state found'), so ask some blocks back.

### opstack-18: holds in part

*Claimed:* Following by receipts alone is not sound for arbitrary contracts, since storage can change without a log. A periodic account proof (about 13 KB) comparing storageHash closes the gap.

*Found:* The first half is sound: storage writes need no log, and the Robinhood report counted a contract with no log in 69 of 69 receipts. The second half depends on how the part is held: a storageHash can be compared only if the storage root can be recomputed from the held copy, which needs every slot. My walks and range takes matched only when complete.

*So:* The storageHash check closes the gap only for contracts held whole. For chosen slots (v4 PoolManager, about 18 M slots) it moves when anybody touches any pool, so the held slots must be proved each time. It also only detects a miss: until the next match the state is provisional, and finding the changed slot takes a branch walk or a trace.

### chains-1: wrong

*Claimed:* BSC peers serve snap/1 to strangers: 5 nodes gave PancakeSwap v3 USDT/WBNB pool 0x36696169C63e42cd08ce11f5deeBbCeBae652050 whole (8,509 slots with proof, 1.1-2.4 s) at the head root, plus trie nodes. Following account + slot0 cost about 7.6 KB and 0.11-0.14 s a block over 27 consecutive blocks.

*Found:* I dialled two BSC snap peers myself (Geth v1.8.2). The script snapses.py asked for one range with a 400,000-byte cap and called the answer 'whole'. The same ask gave me exactly 8,509 slots, whose last key is at 0.0446 of the key space: a truncated answer. Asking the whole key range in 48 segments gave 189,394 slots, 10.2 MB, 4.3 s. The storage root I rebuilt from them equals the storageRoot in the proven account (true on 5 separate takes, 189,394-189,398 slots). Scripts: verify2/p2p/take2.py, baltest.py. Following: over 100 blocks the pool changed in 7. Those blocks changed 3-12 slots, 16-63 new storage nodes, 5.8-22 KB, plus about 4 KB for the account proof.

*So:* Peers do serve snap/1 and trie nodes to strangers, and the pool can be taken whole at one root. But it holds about 189,400 slots (10.2 MB, 4.3 s with 4 asks in flight from one peer), not 8,509. The number 8,509 is what fits in 400 KB, 4.5% of the contract. A slow take fails: my first client needed 58 s and lost the root at 172,254 slots. The 7.6 KB a block covers the account and slot0 only. Following every changed slot costs about 4 KB in an unchanged block and 10-26 KB in a changed one.

### chains-2: wrong

*Claimed:* Polygon peers serve snap/1 to strangers: 4 of 4 nodes let in and asked gave Uniswap v3 USDC/WETH pool 0x45dda9cb7c25131df268515131f647d726f50608 whole (7,873 slots, 1.1-1.7 s) at the head root, plus trie nodes. Following cost about 7.6 KB and 0.10-0.28 s a block over 10 blocks. Serving is on by default.

*Found:* Same test on two bor v2.13.0 peers. One 400,000-byte ask gave 7,873 slots ending at 0.0272 of the key space. The full take gave 293,481 slots, 16.4 MB, in 7.4 s and 7.6 s, and the rebuilt root equalled the proven storageRoot on both. The serving default is confirmed in bor v2.13.2: eth/backend.go l.856 and docs/cli/server.md 'p2p.nosnap (default: false)'.

*So:* Strangers are served and serving is on by default, but the USDC/WETH pool has 293,481 slots (16.4 MB, about 7.5 s), not 7,873. That figure is the 400 KB cap, 2.7% of the contract. Size, time and memory estimates built on it are about 37 times too low.

### chains-3: holds in part

*Claimed:* The root window is about 128 blocks, so its length in time differs by chain. BSC: two nodes served 90 but not 120 blocks back, one 120 but not 126, one 200 (typically 40-58 s). Polygon: 120-126 yes, 135 no (about 2 min). Gnosis: 100 back served, limit not probed. A long take must re-pin its root and heal.

*Found:* My probes: BSC 126 back yes, 130 no. Polygon 126 yes, 130 no on one node; another served 200 back. Gnosis (Nethermind v2.2.0) 127 yes, 130 no. Block times from header timestamps over 100, 1,000 and 50,000 blocks: Polygon exactly 1.500 s, BSC 0.450 s, Gnosis 5.15 s.

*So:* The window is 128 blocks (127-129) on all three. In time: BSC about 58 s, Polygon about 3.2 min (not 2 min, because blocks come every 1.5 s, not 1 s), Gnosis about 11 min. Some nodes keep more. The re-pin and heal is needed only for contracts too large for the window; the two pools here fit easily.

### chains-4: holds in part

*Claimed:* BSC's head can be checked from headers: extraData carries a VoteAttestation (validator bitmap, 96-byte BLS aggregate, source and target) with quorum ceil(2n/3). A block is final when it and its direct child are justified. Measured finality is 4-5 blocks, about 2 s, behind the head.

*Found:* Source v1.8.3 agrees: parlia.go getVoteAttestationFromHeader, CeilDiv(len*2,3), vote.go; snapshot.go updateAttestation makes the source final when source+1 == target. I BLS-verified the aggregate of block 140918731 (21 of 21 true, false with one key dropped). The finality figure is wrong: in 36 headers (12 in a row, 24 spread over 92,000 blocks) every one had target = parent and source = grandparent, votes 20-21 of 21. The RPC tag 'finalized' was 1 block behind 'latest' in 6 of 6 batched reads. parlia.go GetFinalizedHeader counts votes in the pool before a header carries them.

*So:* Header N makes N-2 final: 2 blocks, 0.9 s, from headers alone. With gossiped votes it is 1 block, about 0.45 s. It is not 4-5 blocks or 2 s. A new validator set from an epoch header takes effect at epoch + (n/2+1)*turnLength - 1 = epoch + 87 today (snapshot.go l.243, 374), turnLength being 8.

### prior-2: holds in part

*Claimed:* The L1 slot for signer 0xC1b634853Cb333D3aD8663715b08f41A3Aec47cc (key 0xa10aa54071443520884ed767b0684edf43acec528b7da83ab38ce60126562660) reads 1 today. evm-shard's nitro.rs pins this signer, and Robinhood's 0xdaa5...87f4, as observed constants, so the signer's authority is not proved there.

*Found:* I proved the slot against the stateRoot of Ethereum block 26689235: key 0xa10aa54071443520.. = 1 for 0xC1b6..47cc in 0x1c47..82B6. The second half is out of date: nitro.rs, changed 2026-12-22 23:05 (report 22:43), now has each chain's inbox and poster_slot(), and node.rs watch_signer checks the slot at start and every 5 minutes.

*So:* The slot reads 1, now proven rather than only read. evm-shard still pins the signer, but `part --ethereum URL` checks isBatchPoster on L1. That check is optional and is an eth_getStorageAt answer: it is a proof only if the URL is a node that proves, such as evm-shard holding the inbox. Robinhood's signer 0xdaa5..87f4 is also proven 1 in 0xBd0D173EEb87D57A09521c24388a12789F33ba96.

### heads-13: could not check

*Claimed:* Single sync messages (topics sync_committee_0..3, 144 bytes) are sent on receiving the block or at 4 s (3 s in Gloas), whichever is first. They should therefore give 2/3 of the committee about 0.5-2 s after a block arrives. The arrival time was not measured.

*Found:* The rule is as quoted (specs/altair/validator.md v1.7.1: on the valid block or at the due time, whichever is first; 3333 and 2500 basis points = 4 s and 3 s). No public stream I found carries single sync messages, so the arrival time stays unmeasured. In my 14 slots blocks arrived at 1.5-3.4 s.

*So:* Treat '0.5-2 s after a block arrives' as a guess. It must be measured on the sync_committee_0..3 topics before anything depends on it.

### chains-5: holds in part

*Claimed:* BSC peers push raw BLS votes to strangers on bsc/1: 33,990 vote messages in 25 s over 11 sessions, for 320 target blocks. A listener could reach its own quorum before the next header. The votes were parsed, not BLS-verified.

*Found:* The votes are real: I BLS-verified 3 single votes and the aggregate of 21 for block 140922221. But a node first sends its whole vote pool on connecting (handler.go l.546 syncVotes; vote_pool.go keeps 256 blocks): of 388 targets I heard, 255 were older than my connection, so most of the 33,990 are backlog. Live, over 129 blocks on 3 sessions: 14 of 21 votes were in at a median 0.15 s after the block's own time, 0.41 s before the first word of the next block, in 128 of 128.

*So:* A listener does get the quorum before the next header, measured: about 0.15 s after the block's time. Do not read the message count as a rate.

### chains-7: holds in part

*Claimed:* Polygon's wit protocol works for strangers but is rare: 29 nodes advertise it, 28 refused the first dial, several let us in within minutes, and one of those had no witnesses. 36 witnesses were 1.4-5.0 MB, median 2.2 MB. Two nodes held 6,400 blocks (about 1.8 h) and not 6,600. The code says 6,400; PIP-72 says 64,000.

*Found:* The raw logs agree on the counts (29 with wit, 28 refused, 3 nodes x 12 witnesses, 1.41-5.02 MB, 6,400 yes and 6,600 no on two nodes). pruner_strategy_wit.go: 6400; PIP-72: 64,000 blocks. I did not dial for witnesses. The time is wrong: blocks are 1.500 s apart over the last 50,000.

*So:* 6,400 blocks is about 2.7 hours, not 1.8. The flow is about 1.5 MB/s, not 2.3.

### chains-14: holds in part

*Claimed:* The public access-list RPCs may stop. The execution API asks for error -32001 before Amsterdam, and two reth pull requests to do so were closed without merging.

*Found:* Both PRs were closed by the maintainer mattsse without merging, on PR 28189 with the words 'this is still useful'. Issue 29228, asking for -32001, is still open.

*So:* The closed PRs show the opposite of a threat: reth's maintainer means to keep the feature. The risk that remains is the specification, issue 29228 and each server's own filter.

### chains-16: holds in part

*Claimed:* BSC's snap supply is thin and may shrink. A 90 s crawl found about 353 ENRs with the current fork id, 81 of them with snap. None of 36 reth-bsc nodes advertised snap. One snap peer's head was 4 months old, so head age must be checked.

*Found:* The saved bsc.enr does not support the numbers: it has 158 records with fork id 23d35e07, 29 with snap. My own 95 s crawl found 541 with that id, 120 with snap. In bsc.res 36 reth-bsc nodes, none with snap: confirmed. A peer with a head 10,356,566 s (120 days) old: seen.

*So:* Supply is larger than stated: at least 541 current nodes and 120 with snap in a 95 s crawl, still far fewer than Polygon's 1,187. The stale peer and the reth-bsc statement stand.

## Where the reports contradict one another, and which is right

* Robinhood validator whitelist. nitro.md section 7 says its contract answered validatorWhitelistDisabled() = true [M]; robinhood.md says the whitelist is ON with two validators. Read today on 0x23A19d23e89166adedbDcB432518AB01e4272D94: validatorWhitelistDisabled() = 0, getValidators() = 0xa0a1d8cd... and 0x992d8d50.... robinhood.md is right. It is Arbitrum One that returns 1. So on Robinhood only two named parties can post or challenge an assertion, which makes the 'asserted' rung weaker than on Arbitrum One.
* Where to send on Robinhood. nitro.md (section 8, section 10, nitro-19) says no sequencer endpoint is documented; robinhood.md gives https://sequencer.mainnet.chain.robinhood.com. robinhood.md is right: the 'Connecting' page that nitro.md cites lists it.
* Keyless traces. nitro.md section 6 says public endpoints refuse debug_traceBlockByNumber and its kin; robinhood.md uses it on Pocket and dRPC. robinhood.md is right, and it holds for Arbitrum One too: arbitrum.drpc.org answered debug_traceBlockByNumber (diffMode) and debug_storageRangeAt; arb-one.api.pocket.network answered the trace. nitro.md's 'no state-diff stream' in FOLLOW needs this correction.
* How late state is. nitro.md concludes a follower that waits for RPC is 0.5-1 s behind the feed. robinhood.md's table lists PublicNode and bloXroute without testing their delay. Measured: both have the block's header and proof at the moment the feed message arrives (14 of 14 each on Robinhood; PublicNode 3 of 3 on Arbitrum One). The delay is a property of the official hosts only.
* Closing a feed gap. nitro.md says the REST archive reaches back 9.6 minutes on Robinhood; my origin (cache MISS) answers stop between 336 and 398 messages, about 40 s. The 9.6 minutes was Cloudflare's 600 s cache. evm-shard docs/other-chains.md has already copied '9.6 on Robinhood'.
* How to audit a part. opstack-18 and nitro.md section 5 rest on comparing storageHash, while robinhood-6 says to hold v4 by slot. The two cannot be combined: with chosen slots only, storageHash proves nothing about them. Use storageHash for v3 pools held whole and slot proofs for v4.
* How TAKE is done. opstack.md answers TAKE with proofs of slots 0..n, which leaves completeness open; nitro.md's ground-key walk answers it. nitro.md inferred that the walk works on any chain with eth_getProof; I confirmed it on Base (Reth) with two small pools.
* Stale ordering page on Robinhood. nitro.md names the overview page, robinhood.md names 'Differences from Ethereum'. Both are right: both pages still say first-come, first-served.
* BSC turn length: chains.md says 16, heads.md says 8. 8 is right: the epoch headers 140917000 and 140918000 both carry 8.
* BSC finality: chains.md says 4-5 blocks (about 2 s). Its own source reading gives 2 blocks when every header justifies its parent, which every header sampled does. 2 by headers and 1 by votes is right.
* Polygon block time: chains.md says 1 s (from params/config.go, which is only the minimum). The chain makes one every 1.500 s. Its root window (3.2 min), witness retention (2.7 h) and bytes a day are off by that factor.
* When a new BSC validator set takes effect: heads.md gives (n/2+1)*turnLength from memory; source v1.8.3 snapshot.go says (n/2+1)*turnLength - 1 blocks after the epoch block, 87 today.
* How old a proof the public endpoints give: the brief says Arbitrum One answers eth_getProof 100,000 blocks back. It depends on which server answers: always at 20, 60 and 120 blocks back, but refused in 1 of 4 tries at 250 back and 2 of 4 at 1,000 and at 20,000 back. Robinhood: 100 back always, 130 back never.
* The name of the assertion hash: heads.md is right that it is keccak(parent || keccak(abi.encode(state)) || inboxAcc) and that a hash with 'Global state:' (nitro.md section 7) is another thing.
* Who may sign the feed: prior.md and Colibri test isBatchPoster only; Nitro's own verifier accepts isBatchPoster or isSequencer (slot 9). Both present signers are batch posters, so it does not matter today.

## What nobody has answered yet

* Sustained load. No report ran a follow loop against free endpoints for more than a few blocks. evm-shard docs/other-chains.md says free RPCs return 429 within minutes at two views a second, and dRPC rate-limited me at under one request a second. Someone must measure proofs per second per provider and price a paid plan before FOLLOW is called solved on Robinhood.
* Proof window on Robinhood in seconds. Four endpoints prove only about 128 blocks back, about 13 s. The 97,000-slot WETH/USDG pool (about 400 MB of proofs at 4.1 KB a slot) cannot be walked at one block by one polite client. A walk that moves to a newer block and revisits only changed branches is needed, and nobody has tried it.
* Deep prefixes. My estimate: at 97,000 slots about 560 leaves share 6 nibbles with another and need keys of 7 nibbles, about 270 million hashes for each prefix if ground singly, some 2 billion if ground together. That work is per contract and must be done before or across blocks. Not measured.
* Recovering from a feed outage longer than about 40 s on Robinhood (about 3 min on Arbitrum One). The likely answer is that one new signed head authenticates its ancestors through parentHash, with headers fetched by hash from any RPC. No report says or tests this.
* What happens if the sequencer reorganises. No report saw one or says how the public front behaves; only the stock relay's source was read.
* RUN is open in all three reports: L1 fee and gas rules under ArbOS 61, Stylus programs, ArbOS precompiles, and on Robinhood the filter list at 0x74. No report ran a block's transactions and compared gasUsed and logs with receipts that match the root.
* World Chain as a base: one builder, an optional flag for the list, few open slots, and by docs/other-chains.md about $0.1 M of DEX volume a day. No report weighs whether it is worth building first, though opstack.md ranks it first.
* Location. All delays here were measured from one machine (Cloudflare location ARN, Stockholm). Whether PublicNode's or bloXroute's state is level with the feed from another region is unknown, and it decides where to run the node.
* Untested message kinds: ETH deposits (kind 12) on both chains, and retryables and batch reports taken from Robinhood's own feed.
* How many receipt requests a second a Base peer will take from a stranger, and how long it keeps the session. Reconnecting soon after was mostly refused.
* Whether Robinhood would permit a production service. The Terms are clear about its own RPC, but the public feed is not named in them and third-party providers' terms were not read.
* The Nitro version both chains run (v3.14.0-rc.1, commit 5a27b86) is not in the public repository. All Nitro source claims are from v3.13.0. Slots, fee rules and feed format need a check against the live chain at every start, and the node should say so when one fails.
* No report states the state window of the public RPCs as a design limit. Robinhood keeps between 100 and 130 blocks (10-13 s), which bounds a whole take and any late proof. Arbitrum is reliable only near the head. A client must retry, and must know how to move its root in the middle of a take.
* publicnode's BSC and Base servers (reth) give account proofs for the head block only. A follower must ask header, proof and list in one batch at 'latest', fill missed blocks with lists by number, and be able to fall behind without losing the thread. Nobody has run this for hours.
* Real contract sizes are not measured anywhere. The two pools are 24 to 37 times larger than reported. The slot counts of the wanted Arbitrum and Robinhood pools (and v4's PoolManager, one contract for all pools) decide memory, take time and whether a take fits the window.
* A contract of a v4 PoolManager's size probably cannot be held whole. Chosen slots then need a proof each block or access lists, and root-closing does not apply. No report works this out for chains without access lists.
* How long a snap seat lasts, and how much a peer gives before it drops us, is still unknown; my runs were minutes long.
* Sequencer equivocation: two signed blocks for one sequence number both verify. No report says what the node does when it sees two, nor how the state is undone.
* What happens on a gap in the feed or when a public RPC lags behind the feed: the signed head cannot be proven until the RPC has it. The delay from feed message to first available proof, on Arbitrum and Robinhood, is what a trader feels, and none of the four reports gives it.
* RUN on Arbitrum chains: Stylus contracts and ArbOS precompiles are not covered by a plain EVM. Which wanted pools or hooks touch them is not said.
* Arrival of single sync-committee messages is still unmeasured, and so is p2p light-client serving.

## Held

nitro-1, nitro-2, nitro-3, nitro-4, nitro-6, nitro-7, nitro-9, nitro-10, nitro-11, nitro-12, nitro-13, nitro-14, nitro-15, nitro-17, nitro-18, nitro-20, robinhood-1, robinhood-2, robinhood-3, robinhood-5, robinhood-6, robinhood-7, robinhood-8, robinhood-9, opstack-1, opstack-2, opstack-3, opstack-4, opstack-5, opstack-6, opstack-7, opstack-8, opstack-11, opstack-13, chains-6, chains-8, chains-10, chains-13, prior-1, prior-3, prior-4, prior-5, prior-6, prior-7, prior-10, send-1, send-2, send-3, send-4, send-5, send-7, send-8, heads-1, heads-2, heads-3, heads-4, heads-5, heads-6, heads-10, heads-16, chains-9, chains-11, chains-12, chains-15.
