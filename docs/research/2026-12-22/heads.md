# Proving the head by consensus

> Checked afterwards by others: [checks.md](checks.md) has what they corrected (here: heads-13). It goes before what is written here.

Written 2026-12-22. Tags: **[S]** read in source/spec, **[D]** said by docs or an EIP, **[M]** measured or checked by me today, **[3]** third party, **[I]** inferred.
Spec text is `ethereum/consensus-specs` tag **v1.7.1** (published 2026-12-22 15:12 UTC), under `https://github.com/ethereum/consensus-specs/blob/v1.7.1/`.
Scripts that made the [M] checks: (working files, not kept: `heads/scripts/`) (`lc.py`, `gloas.py`, `proof.py`, `psig.py`, `ev.py`, `hev.py`, `zisk.py`, `eplate.py`, `rt.py`, `l1.py`, `op.py`, `op2.py`, `bsc.py`, `keys.py`, `consts.py`).

## 0. What changes the design

1. **Two thirds of the sync committee can be had at 8.1-8.2 s of the same slot, not at 13-16 s.** The topic `sync_committee_contribution_and_proof` carries it; cochain's beacon listener already takes that topic. After Glamsterdam: ~6.1 s. [M]
2. **The proposer's signature can be checked at arrival, with a proven key.** One public Lodestar node serves Merkle proofs of the state: 704 bytes for the proposers of two epochs, 1.6 KB for a key, 19.7 KB for 32 keys. [M]
3. **After Glamsterdam (mainnet epoch 505600, 2027-01-26 14:40:23 UTC) the light-client header names the PARENT payload's block hash**, one block behind, and gives no state root. The header must be fetched and hashed. [S][M]
4. **A real-time zk proof of every mainnet block is public today.** I verified four with a 250 KB proof, ~10 ms each; the proven public value is the block's hash. Fetchable 8-27 s after it was made. [M]
5. **The sync committee has an end date in sight, and its worth is falling.** Izar (draft, no epoch) deletes it. From Gloas until Izar, attester slashings are to be switched off (EIP-8560). The Ethereum Foundation is in "war mode" over elliptic curves. Build the BLS part small and replaceable.

## 1. Ethereum light-client protocol

### 1.1 Mainnet constants
| | |
|---|---|
| genesis time | 1606824023; slot 12 s; 32 slots an epoch |
| genesis validators root | `0x4b363db94e286120d76eb905340fdd4e54bfe9f06bf33ff6cf5ad27f511bfe95` |
| sync committee | 512 keys, period 256 epochs = 8,192 slots (27.3 h); `period = slot / 8192` |

[S `configs/mainnet.yaml`, `presets/mainnet/altair.yaml`; digests computed by me; Fulu's last one equals the digest cochain hears on the network]

| fork | version | epoch | gossip digest |
|---|---|---|---|
| Altair | 0x01000000 | 74240 | afcaaba0 |
| Bellatrix | 0x02000000 | 144896 | 4a26c58b |
| Capella | 0x03000000 | 194048 | bba4da96 |
| Deneb | 0x04000000 | 269568 | 6a95a1a9 |
| Electra | 0x05000000 | 364032 | ad532ceb |
| Fulu | 0x06000000 | 411392 | cc2c5cdb |
| blob change (15) | - | 412672 | cb0d1acc |
| blob change (21) | - | 419072 | **8c9f62fe** (now) |
| **Gloas** | 0x07000000 | **505600** | **ce2153ed** [I: holds only if no blob entry is added before] |

Hoodi: Gloas version 0x80000910, epoch 143616, genesis root `0x212f13fc4df078b6cb7db228f1c8307566dcecf900867401a92023d7ba99cb5f`, genesis time 1742213400. Sepolia: 0x90000076, epoch 353024. [M/S]

### 1.2 Domains and digests
```
fork_data_root(v) = sha256(v padded right to 32 || genesis_validators_root)
domain(type, v)   = type(4) || fork_data_root(v)[0..28]
signing_root      = sha256(object_root || domain)
digest(epoch)     = fork_data_root(v)[0..4]                                         before Fulu
                  = (fork_data_root(v) XOR sha256(le64(E) || le64(MAX_BLOBS)))[0..4]   from Fulu
    (E, MAX_BLOBS) = last BLOB_SCHEDULE entry with E <= epoch; if none (364032, 9)
```
**The blob rule (EIP-7892) touches only the p2p digest, never a signing domain.** [S `specs/fulu/beacon-chain.md`]

| domain type | value |
|---|---|
| BEACON_PROPOSER | 0x00000000 |
| BEACON_ATTESTER | 0x01000000 |
| SYNC_COMMITTEE | 0x07000000 |
| BEACON_BUILDER | 0x0B000000 |
| PTC_ATTESTER | 0x0C000000 |

Ready domains for the sync committee, mainnet:
- Fulu `0700000082fae541f8a3db43adb5e7997ac5f562cf682ce6bc41b8ec28ba1a07`
- Gloas `07000000c044d452c571c5ee951f38f290bdcf6bd520a5fa1f99da6e70a91ea4`

Proposer domains: the same with the first byte 00.

BLS: keys in G1 (48 bytes), signatures in G2 (96), DST `BLS_SIG_BLS12381G2_XMD:SHA-256_SSWU_RO_POP_`, `FastAggregateVerify`. [M: verifies live]

### 1.3 Generalized indices
| what | tree | Altair-Deneb | Electra, Fulu | Gloas |
|---|---|---|---|---|
| finalized root | state | 105 | **169** (7 hashes) | **735** (9) |
| current sync committee | state | 54 | **86** (6) | **2945** (11) |
| next sync committee | state | 55 | **87** (6) | **2946** (11) |
| execution | body | 25 from Capella (4) | **25** (4) | **2856** (11): `signed_execution_payload_bid.message.parent_block_hash` |

[S `specs/{electra,gloas}/light-client/sync-protocol.md`; every Electra and Gloas number checked on live data, Fulu on mainnet and Gloas on Hoodi: M, except next committee 2946 (from the spec only)]

Not in the light-client spec, derived by me; the same formula gives the spec's own numbers:

| what | Fulu | Gloas | checked |
|---|---|---|---|
| `proposer_lookahead` (64 x u64, 16 chunks) | 101; chunk i = 1616+i | 2960; chunk i = 47360+i | [M] both |
| pubkey leaf of validator i | ((150<<40)+i)*8 | `prog(i,716)*8` | [M] both |
| bid's own `block_hash` in the body | - | **22857** (14 hashes) | [I] |
| `ptc_window` | - | 2968 | [I] |

Gloas state and body are progressive containers (EIP-7688/7495). Index of field i under root r (r=2 for a container, since the active-field bits are mixed in on the right; r=2g for a list at g):
```
prog(i, r): w=1; s=0; while i >= s+w { r=2r+1; s+=w; w*=4 }  return (2r)*w + (i-s)
```
Leaf of a 48-byte pubkey: `sha256(pubkey || 16 zero bytes)`.

A verifier needs **no progressive merkleization**: the light-client containers themselves are plain. Only the index numbers changed.

### 1.4 Layouts (SSZ, little-endian, offsets in bytes)
```
BeaconBlockHeader 112: slot 0, proposer_index 8, parent_root 16, state_root 48, body_root 80
SyncCommittee 24624:   512 x 48 pubkeys, aggregate_pubkey 48
SyncAggregate 160:     bits 64 (bit i = byte i/8, bit i%8), signature 96
```
**Fulu (Electra types), variable size**
```
ExecutionPayloadHeader fixed 584 + extra_data(0..32): parent_hash 0, fee_recipient 32, state_root 52,
  receipts_root 84, logs_bloom 116, prev_randao 372, block_number 404, gas_limit 412, gas_used 420,
  timestamp 428, extra_data offset 436, base_fee 440 (LE u256), block_hash 472, transactions_root 504,
  withdrawals_root 536, blob_gas_used 568, excess_blob_gas 576
LightClientHeader: beacon 112 | off 4 | execution_branch 4x32 | execution
Bootstrap:        off(header) 4 | current_sync_committee 24624 | branch 6x32 | header
Update:           off(attested) 4 | next_sync_committee 24624 | branch 6x32 | off(finalized) 4 |
                  finality_branch 7x32 | sync_aggregate 160 | signature_slot 8 | attested | finalized
FinalityUpdate:   off 4 | off 4 | finality_branch 7x32 | sync_aggregate 160 | signature_slot 8 | attested | finalized
OptimisticUpdate: off 4 | sync_aggregate 160 | signature_slot 8 | attested
```
Execution header root: 17 leaves padded to 32; `extra_data` is `sha256(pad32(data) || le256(len))`; `logs_bloom` is 8 chunks.

**Gloas, all fixed size**
```
LightClientHeader 496:  beacon 112 | execution_block_hash 32 | execution_branch 11x32
Bootstrap 25472:        header 496 | current_sync_committee 24624 | branch 11x32
Update 26424:           attested 496 | next_sync_committee 24624 | branch 11x32 | finalized 496 |
                        finality_branch 9x32 | sync_aggregate 160 | signature_slot 8
FinalityUpdate 1448:    attested 496 | finalized 496 | finality_branch 9x32 | aggregate 160 | signature_slot 8
OptimisticUpdate 664:   attested 496 | aggregate 160 | signature_slot 8
```
Sizes confirmed on Hoodi's API: 664, 1448, 25472, 26436 (= 12 framing + 26424). Mainnet optimistic 1024 = 172+244+584+24 extra. [M]

The API's `updates` answer in SSZ frames each item: `le64 length | digest 4 | data`, length counting the digest. [M]

### 1.5 Verification, step by step
**Start.** Given trusted block root R: `htr(header.beacon) == R`; execution branch against `body_root`; `htr(current_sync_committee)` at index 86 / 2945 against `state_root`. Store the committee for `period(header.slot)`.

**Each update** [S `specs/altair/light-client/sync-protocol.md`]
1. Bits set >= 1 to be valid. **Use >= 342 of 512 (`3n >= 1024`) before trusting anything.**
2. `now_slot >= signature_slot > attested.slot >= finalized.slot`.
3. Execution branch of attested (and finalized) header, by the fork of **that header's** slot.
4. Finality branch: leaf `htr(finalized.beacon)`, index by the attested slot, root `attested.state_root`.
5. Next committee branch, when present, against the same root. Take it only when `period(attested) == period(signature_slot)`.
6. Committee = the one of `period(signature_slot)`, **not** of the attested slot.
7. Fork version = version at `epoch(signature_slot - 1)`. Signing root over `htr(attested.beacon)`.
8. Aggregate the participants' keys (decompress once per period), one pairing check.
9. Finalized header moves on >= 2/3. Optimistic header moves on more than half the best recent participation; I would demand 2/3 there too.

**Skipping forward** from a checkpoint: one Update a period, `/updates?start_period=P&count=N` (max 128).

**At the fork**: a message's type follows the digest of its **attested** slot. An update can attest a Fulu header and be signed in Gloas.

Run today: bootstrap at the finalized root, both updates' committees, finality, both signatures (510 of 512), all true on mainnet; the same on Hoodi under Gloas rules (480 of 512). [M]

### 1.6 What Gloas does to the execution head
- The attested beacon block of slot N proves `parent_block_hash`: the payload of the block **before** N. [S full-node.md] Checked on Hoodi: attested 4647223 gave `0x07379a19...`, the bid hash of 4647222, while 4647223's own was `0xfa86e0e8...`. [M]
- N's own payload hash is in the same body at index 22857. A node that has the whole block from gossip hashes the body and needs no branch. That hash is **committed, not yet validated**: the builder may not reveal, and voters for N have not run it.
- So: committee signs N (6.1 s) => the hash of payload N is bound. Committee signs N+1 naming it as parent => honest voters found it valid (~18 s after N began). [I]
- State root: rebuild the header from the envelope and hash it (evm-shard does this) or ask a devp2p peer for the header by hash.
- The light client need not check the builder's signature: the payload is authenticated by its hash against the bid. [I]

### 1.7 When things arrive
Mainnet, 15 slots through Lodestar's public event stream; Hoodi (Gloas), 7 slots. Seconds into the slot, as received here. [M]

| event | mainnet (Fulu) | Hoodi (Gloas) |
|---|---|---|
| block gossiped | 1.3-3.4 | 0.1-1.5 |
| payload envelope | in the block | 0.4-3.2 |
| payload committee votes (450-488 of 512 seen) | - | begin ~0.1 s after the payload, half within ~0.5 s |
| sync messages due [S] | 4.0, or on receiving the block | 3.0, or on receiving the block |
| **contributions reach 2/3** | **8.12-8.22** | first ones **6.1** |
| contributions total | 503-509 of 512 | not summed |
| light-client optimistic update | 13.4-15.6 | 12.2-13.5 |

The light-client gossip topics are later still by rule: not before 1/3 (Gloas 1/4) of the NEXT slot. [S] A listener that has blocks reads `sync_aggregate` from the next block and never needs them.

**Check of the shortcut**: slot 15929643, four contributions (one per subcommittee) aggregated, 501 keys, `FastAggregateVerify` true, last one in at 8.18 s. [M]

**Faster still, not measured**: topics `sync_committee_0..3`, single messages, sent on receiving the block. Expected 2/3 at roughly block arrival + 0.5-2 s, about 512 x 144 bytes = 74 KB a slot before gossip duplicates. [I from S `specs/altair/validator.md`]

```
SyncCommitteeMessage 144:      slot 8 | beacon_block_root 32 | validator_index 8 | signature 96
SyncCommitteeContribution 160: slot 8 | beacon_block_root 32 | subcommittee_index 8 | bits 16 | signature 96
ContributionAndProof 264:      aggregator_index 8 | contribution 160 | selection_proof 96
SignedContributionAndProof 360: message 264 | signature 96
```
Rules for the shortcut:
- Message = the 32-byte beacon block root, domain by epoch of the **message's slot**.
- Committee = that of `period(slot + 1)`. At the last slot of a period it is the next one.
- Subcommittee s covers keys `128*s .. 128*s+127`.
- Keep the best contribution for each (root, s); combine only different s. Overlapping ones in one s cannot be added.
- Late voters sign the previous root: seen at slot 15929651. Group by root.
- The outer signatures need the aggregator's key; a pure listener can skip them, since the inner aggregate proves itself.
- Single messages name a validator index, not a seat. Learn index -> key once a period from any API; a wrong answer fails the signature.

### 1.8 Gossip and requests
Topics `/eth2/<digest>/<name>/ssz_snappy`: `beacon_block`, `sync_committee_contribution_and_proof`, `sync_committee_{0..3}`, `light_client_finality_update`, `light_client_optimistic_update`; Gloas adds `execution_payload`, `execution_payload_bid`, `payload_attestation_message`, `proposer_preferences`. [S]

Requests: `/eth2/beacon_chain/req/<name>/1/ssz_snappy`

| name | request | answer |
|---|---|---|
| `light_client_bootstrap` | block root, 32 bytes | one chunk |
| `light_client_updates_by_range` | start_period u64, count u64 | up to 128 chunks |
| `light_client_finality_update` | empty | one chunk |
| `light_client_optimistic_update` | empty | one chunk |

Each answer chunk: result byte (0 ok, 3 unavailable), 4-byte digest, varint length, snappy frames.

**Who serves by p2p by default** [S]

| client | default |
|---|---|
| Lighthouse v8.3.3 | on (`--disable-light-client-server` turns it off) |
| Nimbus | on, new data only (`--light-client-data-serve=true`, import `only-new`) |
| Lodestar | API works live [M]; p2p default not read |
| Prysm | off (`--enable-light-client`) |
| Teku 26.12.0 | REST types exist; p2p serving not established |
| Grandine 3.0.0-rc.5 | no file of that name in its tree |

I did not ask any p2p peer for these. That remains to be tried.

### 1.9 Public beacon APIs today [M]
| endpoint | light client | events | state proofs |
|---|---|---|---|
| `https://ethereum-beacon-api.publicnode.com` (Lighthouse 8.3.3) | yes; bootstrap 800 epochs old served | refused | no |
| `https://lodestar-mainnet.chainsafe.io` (Lodestar 2.1.0) | yes; same | **yes** | **yes**, `/eth/v0/beacon/proof/state/...`; 429 when asked faster than ~1/s |
| `https://docs-demo.quiknode.pro` (Lighthouse) | yes | not tried | not tried |
| `https://www.lightclientdata.org` (Helios' documented default) | **503** | | |
| `https://ethereum-hoodi-beacon-api.publicnode.com`, `https://lodestar-hoodi.chainsafe.io` | yes, Gloas; publicnode gave 404 for the newest finalized bootstrap, Lodestar served it | Lodestar yes | Lodestar yes |
| same two hosts for `sepolia` | yes, Gloas | | |

### 1.10 The first root without trusting one party
- Six checkpoint servers gave the **same** finalized root for epoch 497800 (`0xaa781c6f...`): `sync-mainnet.beaconcha.in`, `mainnet.checkpoint.sigp.io`, `mainnet-checkpoint-sync.attestant.io`, `sync.invis.tools`, `mainnet-checkpoint-sync.stakely.io`, `checkpointz.pietjepuk.net`. No light-client data there. [M]
- Rule: ask six, require four equal at one epoch, store the root; after that only the node's own last finalized root is used.
- Free cross-check: an execution header carries `parentBeaconBlockRoot`, and evm-shard already holds the EIP-4788 contract.
- Keep the stored root younger than 14 days (Helios' limit [S]). Nodes SHOULD serve bootstraps for the block-serving range, ~14,299 epochs (63 days) under Gloas' formula. [S, computed]

### 1.11 Test vectors
Release assets of v1.7.1: `minimal.tar.gz` 478 MB, `mainnet.tar.gz` 996 MB. Suites `light_client/{sync, single_merkle_proof, update_ranking, data_collection}` per fork, formats in `tests/formats/light_client/`. [M/S]
**Cheaper**: Helios vendors the needed ones, including fork crossings, in `ethereum/consensus-core/testdata/` (files of 0.7-3 KB). [S]

## 2. What can be checked at arrival

### 2.1 The proposer's signature
- `state.proposer_lookahead`: 64 proposers, this epoch and the next, fixed when an epoch begins (EIP-7917). `lookahead[slot % 32]` = this epoch, `[32 + slot % 32]` = next. [S]
- Gloas leaves slashed validators out when the list is **made** (EIP-8045); a made list does not change. [S]
- Keys never change for an index. [I; no index reuse in the spec]

**Proofs, served by Lodestar** [M, checked to the header's state root]

| asked | hashes | bytes |
|---|---|---|
| all 64 proposers (Fulu) | 22 | 704 |
| one key (Fulu) | 51 | 1,632 |
| 32 keys at once (Fulu) | 617 | 19,744 |
| all 64 proposers (Gloas) | 27 | 864 |
| one key (Gloas) | 44 | 1,408 |

Request: `/eth/v0/beacon/proof/state/{state_root}?format=0x<descriptor>`. Descriptor: walk the wanted leaves and their siblings in pre-order, write 0 for an inner node and 1 for a leaf, pad with 0 to bytes. The answer's `leaves` come in the same order. It is a Lodestar route, not in the standard API; a standard one (`/states/{id}/leaves`) is an open proposal, beacon-APIs #664.

**Procedure**: once an epoch, take a header signed by 2/3 of the committee in this or the previous epoch; prove the lookahead against its `state_root`; prove missing keys; keep keys for ever. The finalized state is **too old**: two epochs back, its list has run out. At arrival: signing root = `sha256(htr(header) || domain(00000000, version(epoch(slot))))`, one BLS check. Verified live on slot 15929661. [M]

**When nobody serves proofs**
1. Take the whole state once: 341,129,769 bytes, ~3.6 s from a checkpoint server [M], hash it in a stream, keep the keys. ~2.43 million validators [I from the size], 117 MB as 48-byte keys, 39 MB as 16-byte hashes of them.
2. Or take a key from any API unproven. It fails or fits the signature, and is proven after the fact once the committee signs that block, since the state transition checked the same signature. The weakness: one party feeding both a false key and a false block, until 8 s into the slot.

**Worth**: the rightful proposer said it, and a second block at one height costs it a proposer slashing (kept by EIP-8560). It does not say the block is valid or will stay.

### 2.2 Attestations
Per slot: active validators/32, ~28,000 of 901,505 (EIP-8390's count). To check an aggregate: the committee shuffling (needs all active indices and the seed), all keys, a sum of keys, one pairing check. Memory ~100-250 MB, plus a way to follow the registry each epoch, for which no cheap proof is served. Aggregates are due at 8 s, 6 s in Gloas: **the same moment as contributions**. So they give weight, not time. Not worth building for speed; worth it only if stake-weighted finality is wanted. [I]

### 2.3 A full consensus node without an execution client
| | says |
|---|---|
| Nimbus docs | 4 GB memory, 200 GB disk; `--no-el`: "will remain optimistically synced" [D/S] |
| Grandine README | ~2.5 GB on mainnet [D, undated] |
| ethPandaOps, March 2026 | Lighthouse ~5.6 cores, Prysm ~1.9, Lodestar and Nimbus under 1. Large machines serving APIs too [3] |
| Lighthouse 8.4 | EL optional from Gloas with a local proof engine (PR 10262) [S] |

It gives fork choice, attestation weight, real finality and proofs of anything from its own state. It does **not** give execution validity: without an EL it is optimistic. Fits a machine of 8 GB, not a 2 GB one. I found no controlled Fulu-era memory or bandwidth comparison.
**Best use here**: one Nimbus or Lodestar on the box as the project's own source of state proofs, not as the head.

## 3. What a sync-committee signature is worth
- **No penalty for lying.** "It is not slashable" (EIP-8390). EIP-7657, which would add one, is **Stagnant**. [D]
- 512 seats, one per ~1,761 validators, about 0.06% of the set. [D]
- Drawn by effective balance, up to 2,048 ETH a validator, so seats follow stake. Chance that an attacker with share p gets >= 342 seats, per period [I, binomial]:

| p | chance | about once in |
|---|---|---|
| 1/3 | 8e-54 | never |
| 1/2 | 1e-14 | 1e11 years |
| 0.55 | 4e-8 | 87,000 years |
| 0.60 | 9e-4 | 3.5 years |

- So the real attacks are bribery or shared operators: 342 key-holders, known 27-54 h ahead, losing nothing in protocol. There is no honest "cost" figure; EIP-7657 itself advises against relying on it alone above 512 x 32 = 16,384 ETH.
- **What it buys an attacker of a trading node**: a false header shown to one victim. The victim also needs the false state served. Peers and proofs from independent places raise the cost more than any threshold.

**Changing under our feet**
- **EIP-8560** (Draft, "Move to Last Call" proposed today): from Gloas to Izar blocks with attester slashings are invalid. In spec v1.7.1 since this morning. While it holds, **finality too has no automatic penalty**. Client support at the mainnet fork: not verified. [S]
- **Curves**: EF declared BN254 insecure on 2026-12-06 and "Ethereum L1 is not at risk" [D]. Vitalik Buterin, same day: BLS12-381 "maybe within nation-state reach, in any case no longer comfortably safe" [3]. No attack is public. One recovered key for an aggregate of any 342 committee members would forge every light-client message of that period. [I, by EIP-8560's own reasoning]
- **Izar** (draft in v1.7.1, epoch unset): removes the sync committee (EIP-8390) and BLS (EIP-8530). EF is "exploring" consensus-layer post-quantum security in Q1 2027 [D, 2026-12-08]; other dates in the press run to 2028-29.
- **Successor**: EIP-8566, opened **today** (EIPs PR 13007, specs PR 6055, beacon-APIs PR 701): a light client holds the "core" validators and checks XMSS signatures. Not merged.

## 4. Rust libraries
| crate | newest | notes |
|---|---|---|
| `blst` | 0.3.17 (2026-07-24) | C and assembly, needs only a C compiler; `portable` feature. Lighthouse uses it (`crypto/bls`) |
| `bls12_381` (zkcrypto) | 0.9.2 (2026-11-11), MSRV 1.85 | pure Rust; **Helios** uses 0.8 with `experimental` (hash-to-curve) |
| `blstrs` | 0.8.0 | wrapper over blst |
| `milagro_bls` | not on crates.io under that name | gone from Lighthouse's features |
| `ethereum_ssz` 0.10.4, `ssz_types` 0.14.1, `tree_hash` 0.12.1 | | Lighthouse pins git revisions; Helios uses 0.9 / 0.11 / 0.10 |
| `ssz_rs` | 0.9.0 (2023) | not maintained |

[M crates.io, S Cargo.toml of both]

**Advice**
- No SSZ crate. All structures are fixed or have one offset; htr is ~150 lines on the `sha2` already in the tree. The whole verifier is about 600-900 lines. [I; Helios' `consensus_core.rs` is 23 KB, its types 24 KB with fork generics]
- BLS: `blst` with `portable`. evm-shard's `crates/evm` says "no C libraries beyond secp256k1", so a C compiler is already needed; if the rule is to stand, `bls12_381` with `experimental`. Load is 1-3 pairing checks a slot, so speed does not decide. I built and timed neither.
- Helios as a dependency: works for Gloas types, but **its mainnet config still has the Gloas epoch at `u64::MAX`** (master, last commit 2026-12-10). It would refuse mainnet after 2027-01-26 unless updated. It speaks HTTP only and does not use contributions or proposer signatures. Use it as the reference to test against. [S]

## 5. Other chains
**An L2 head by an Ethereum storage proof.** Chain of proof: sync committee -> execution block hash -> header -> stateRoot -> account -> slot. All of it checked against Ethereum's state root. [M]

### Arbitrum One and Robinhood Chain
| | Arbitrum One | Robinhood |
|---|---|---|
| Rollup | `0x4DCeB440657f21083db8aDd07665f8ddBe1DCfc0` | `0x23A19d23e89166adedbDcB432518AB01e4272D94` |
| SequencerInbox | `0x1c479675ad559DC151F6Ec7ed3FbF8ceE79582B6` | `0xBd0D173EEb87D57A09521c24388a12789F33ba96` |

Rollup slots [S `nitro-contracts/test/storage/RollupCore`]: **116 `_latestConfirmed`**, **117 `_assertions`** (mapping by assertion hash).
```
assertionHash = keccak(parentAssertionHash || keccak(abi.encode(AssertionState)) || afterInboxBatchAcc)
AssertionState = 6 words: L2 block hash, send root, batch u64, position u64, machineStatus (1 = finished), endHistoryRoot
node slot  = keccak(assertionHash || 117)
  word 0: firstChildBlock u64 (low) | secondChildBlock u64 | createdAtBlock u64 | isFirstChild u8 | status u8 (1 pending, 2 confirmed)
  word 1: configHash
```
Event `AssertionCreated` (topic `0x901c3aee23cf4478825462caaab375c606ab83516060388344f0650340753630`), data words 13-18 = that state, word 19 = inbox accumulator.

Recomputed for the newest assertion of both chains: hash equal, node proven with status 1, slot 116 equal to `latestConfirmed()`; 9.5-9.6 KB of proofs. [M] So the event may come from anybody. (`nitro.md` section 7 gives the hash with "Global state:"; that is the challenge machine's hash, not the assertion's.)

Rule: `secondChildBlock` of the parent != 0 means a rival assertion exists; stop trusting the pending one.

Sequencer's key: SequencerInbox **slot 3 `isBatchPoster`**, `keccak(pad32(address) || 3)` = 1. Proven for Robinhood's feed signer `0xdaa526086787d9debe1d7f3ffdb1fe50cf8687f4`. [M] That ties the feed's signature to Ethereum; slot 9 `isSequencer` is 0 for it.

Ladder: signed feed (sub-second) -> batch on Ethereum (inputs only) -> assertion pending (~1 h) -> confirmed (~6.4 days). [other reports here]

### OP Stack
- Output root = `keccak(32 zero bytes || stateRoot || messagePasserStorageRoot || blockHash)`; the third is the header's `withdrawalsRoot`, so the L2 header alone gives it. **Checked for Base block 73932360 and World block 39320908.** [M]
- DisputeGameFactory: **slot 104** `_disputeGameList` length; entry i at `keccak(104) + i` = `type u32 | timestamp u64 | game address 160`. [S/M]
- The claim is **not in storage**: it sits in the game's code. Prove the account, compare `codeHash`, read the arguments at byte 98: `creator 20 | rootClaim 32 | l1Head 32 | ...` then Base (type 621): `l2Block 32`; World (type 1): `gameType 4 | l2Block 32`. Proof ~5.8 KB + code 384-876 bytes. [M]
- AnchorStateRegistry (develop branch): slot 2 `anchorGame`, 3-4 starting root, 5 blacklist, 6 respected type + retirement time. [S, not checked on chain]
- Sequencer's key: SystemConfig slot `keccak("systemconfig.unsafeblocksigner")` = `0x65a7ed542fb37fe237fdfbdd70b31598523fe5b32879e307bae27a0bd9581c08`. For Base (`0x73a79Fab69143498Ed3712e519A88a918e1f4072`) it proves to `0xaf6e19be0f9ce7f8afd49a1824851023a8249e8a`. [M]

Factories: Base `0x43edB88C4B80fDD2AdFF2412A7BebF9dF42cB40e`, World `0x069c4c579671f8c120b1327a73217D01Ea2EC5ea`. Super-root games (type 9: OP, Unichain, Ink) use another preimage; not worked out.

### BSC
Header `extraData`: `vanity 32 | [epoch block: n u8, n x (address 20, BLS key 48), turnLength u8] | RLP attestation | seal 65`.
Attestation = `[bitmap u64, signature 96, [srcNumber, srcHash, tgtNumber, tgtHash], extra]`; message = `keccak(rlp(vote data))`, no domain, same BLS DST. Bit i = i-th validator **sorted by address**. Quorum ceil(2n/3).
**Verified**: block 140917522, 21 of 21, target its parent; epoch 1,000 blocks. [M] The header at 140917000 says turnLength **8** (`chains.md` says 16).
A new set takes effect about `(n/2+1)*turnLength` blocks after the epoch block; I used that rule from memory and did not hit the case.
Final = a justified block whose child is justified (`chains.md`). Double votes are slashable [I].

### Polygon
Producer's secp256k1 seal at once; milestone = votes of >= 2/3 of Heimdall stake in CometBFT vote extensions, 0-3 blocks behind. To verify: follow Heimdall's headers with its validator set, then the 99 extension signatures (~34 KB). Rules and sources: `chains.md` section Polygon. I verified none of these signatures.

## 6. Proofs of whole blocks
### Can a light node verify one a block today? Yes, for Ethereum mainnet
From ethproofs.org's public routes, no key [M]:
- `/api/realtime/proofs`, `/api/blocks?machine_type=multi&page_size=N`
- `/api/proofs/download/{proof_id}`, `/api/verification-keys/download/{proof_id}`

24 consecutive blocks, seconds from the block's slot start to the prover's own finish time:

| prover | median | proof |
|---|---|---|
| Airbender v3, 4 GPUs | 6.0 | 1.03 MB |
| **ZisK, 4 GPUs** | **6.7** | **250 KB** |
| ZisK, 2 GPUs | 8.0 | 250 KB |
| zkDTVM, 1 GPU | 9.0 | 241 KB |
| Pico 3.2, 4 GPUs | 11.0 | 255 KB |
| Ziren, 4 GPUs | 20.9 | 270 KB |

First proof median 6.0 s (max 7.3), third 7.4 s (max 9.8), at least 7 proofs a block.

**Availability is later than proving**: listed and downloaded 8-27 s after proving in the realtime route, 23-41 s after the slot began in the blocks route. (`dapplion/ethproofs_bridge` says "about five minutes"; I saw less.) Expect **~20-40 s after the slot starts**.

**Verified here**: blocks 26689065-26689068, ZisK, verifier package 0.5.0 (`zisk-verifier` 1.4.0-alpha) run as WebAssembly: true in 9-12 ms; one bit of the hash changed: false. The proof's public value is the block hash, equal to the chain's. [M]
```
proof file: u64 = 1 | u64 = 68 (public words: 4 key + 64 values) | program key 32 | public values 64 x u64, each 4 bytes of data then 4 zero bytes
block hash = bytes 48.. , 8 words, first 4 bytes of each
setup key   = a589b0b5494072b2ce3b1ceed58539668424a4e857f8da3921e1e8c20df05cef
program key = 65fd0b4751d8b2c1a737525e4f48b4ead841da77f49fee9b997d4304cf252cb4
```
Native Rust: crate `zisk-verifier` 1.5.0-alpha (2026-12-21); pin the version the prover uses.

**What it proves**: the guest re-executes the block from the parent header's state root and emits the hash only on success [S `0xPolygonHermez/ziskethone`, `cpp-guest/src/main.cpp`]. So parent state + rules => this header. It does not prove the block is canonical; that stays with consensus.

**What is missing before trusting it alone**
- The program key was taken from the server. Rebuild the guest and derive it, or it means nothing. I did not.
- Keys change with every release (index 7 for this cluster).
- Provers are volunteers: ethproofs shows 80.9% of slots proven under 10 s over all evaluated provers, 14.7% offline.
- Soundness target of the current phase: "100-bit provable"; not all systems there yet. Demand two different systems.
- Use hash-based (STARK) proofs, not BN254-wrapped ones.
- At Glamsterdam the guests change; the 200M gas limit scheduled for the same epoch will slow proving. [I]

### EIP-8025, optional proofs by gossip
- Draft. **Declined for Hegota** (EIP-8081). Needs no fork: opt-in. [D]
- Topic `execution_proof`; `SignedExecutionProof`; proof <= 400 KiB, up to 4 types a payload; requests `ExecutionProofsByRange`, `ByRoot`, `Status`. [D] ZisK's 250 KB fits, Airbender's 1 MB does not.
- Public input there is the SSZ root of the whole engine request, `successful_validation`, chain id, schema id.
- Lighthouse 8.4 has it behind `--proof-engine-endpoint`; `dapplion/eth_proof_verifier` is a Rust verifier (12-30 ms a proof, SP1 and ZisK) and the best code to read. On mainnet nobody can use it before Gloas.
- Whether proofs flow on Hoodi's gossip now: not checked.

### TEE
No public service attesting every Ethereum L1 block was found (one search). Base's dispute games of type 621 carry a TEE proof at creation (`opstack.md`).

## 7. Design for evm-shard
```
arrived    block hashed, child of the head                              ~1.3-3.4 s
proposed   + proposer's signature by a proven key                       same moment
attested   + 342 of 512 by contributions                                8.1 s (Gloas 6.1)
built on   + next block's committee names this payload as parent        next slot, same offset
executed   + zk proof of this hash (optional)                           ~20-40 s
final      + finality branch                                            2-3 epochs
```
1. `crates/heads` (new): constants, htr of 5 containers, branch check, BLS, store. Works from bytes, does no I/O. Feeds: cochain's ring, a beacon API, later its own p2p.
2. State on disk: last finalized root, current and next committee, keys of proposers seen.
3. Every block record says its rung. Undo when a block at `proposed` is not the one `attested`.
4. If 2/3 is missing at 9 s, say "unattested"; do not stop serving.

### Not done, honestly
- No p2p connection was made by me; single sync messages and p2p light-client requests are untested.
- No BLS library was built or timed.
- Two checkpoint servers sent me the whole 341 MB state each: they ignored my range header. More load than intended; files deleted.
