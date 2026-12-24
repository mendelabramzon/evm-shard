//! Glamsterdam's consensus side (Gloas: EIP-7732, enshrined proposer-builder separation), as a listener meets it.
//!
//! Before the fork a beacon block carried its execution block. After it the beacon block carries a builder's *bid*:
//! the hash of the execution block it commits to, and that block's parent. The block itself travels apart, sent by
//! the builder in an *envelope* on a topic of its own (`execution_payload`): the whole payload -- state root, number,
//! transactions, and the block's access list (EIP-7928) as the execution layer wrote it.
//!
//! An envelope is taken only if the execution header rebuilt from it hashes to the block hash it names (the spec's
//! `compute_execution_block_hash`, which every consensus node runs before passing an envelope on). The header
//! commits to the access list by its hash, so a list read from an envelope that passes is the block's own: nothing
//! has to be asked of an execution node to follow it.
//!
//! SSZ, as `ethereum/consensus-specs` (`specs/gloas`) has it, checked on Hoodi's blocks (forked 2026-12-15): a
//! container's fixed part in field order, each variable field an offset into what follows (progressive containers,
//! EIP-7495, serialize as containers do).

use shard_base::keccak::keccak256;
use shard_base::rlp;
use sha2::{Digest, Sha256};
use shard_trie::{root_of, subtree, Leaf};

/// Keccak-256 of the RLP of an empty list: every header's ommers hash since the merge.
pub const EMPTY_OMMERS: [u8; 32] = [
    0x1d, 0xcc, 0x4d, 0xe8, 0xde, 0xc7, 0x5d, 0x7a, 0xab, 0x85, 0xb5, 0x67, 0xb6, 0xcc, 0xd4, 0x1a, 0xd3, 0x12, 0x45, 0x1b, 0x94, 0x8a, 0x74, 0x13, 0xf0, 0xa1, 0x42, 0xfd, 0x40, 0xd4, 0x93, 0x47,
];

fn u32_at(b: &[u8], i: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?) as usize)
}

fn u64_at(b: &[u8], i: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(i..i + 8)?.try_into().ok()?))
}

fn word_at(b: &[u8], i: usize) -> Option<[u8; 32]> {
    b.get(i..i + 32)?.try_into().ok()
}

/// The variable parts of a container whose fixed part is `fixed` bytes long, by the offsets at `at` (in field order):
/// each part runs from its offset to the next one's (the last to the end). The first offset must be the fixed
/// part's length, and the offsets must not fall back or pass the end.
pub(crate) fn parts<'a>(b: &'a [u8], fixed: usize, at: &[usize]) -> Option<Vec<&'a [u8]>> {
    let offs: Vec<usize> = at.iter().map(|i| u32_at(b, *i)).collect::<Option<_>>()?;
    if b.len() < fixed || offs.first() != Some(&fixed) {
        return None;
    }
    let mut out = Vec::with_capacity(offs.len());
    for (k, o) in offs.iter().enumerate() {
        let end = offs.get(k + 1).copied().unwrap_or(b.len());
        if *o > end || end > b.len() {
            return None;
        }
        out.push(&b[*o..end]);
    }
    Some(out)
}

/// Transactions in a block at the most: whatever has more is not read. Its gas allows far fewer: each costs 12,000 at the least,
/// so many would cost 1.6 billion. (One may be a byte long, and becomes a hundred where all are held to their root: anybody can
/// put millions of such into sixteen megabytes.)
pub(crate) const TRANSACTIONS: usize = 1 << 17;

/// A block's transactions as SSZ lists them: the offsets of the items first, each item to the next one's offset.
fn items(b: &[u8]) -> Option<Vec<&[u8]>> {
    if b.is_empty() {
        return Some(Vec::new());
    }
    let first = u32_at(b, 0)?;
    if first % 4 != 0 || first == 0 || first > b.len() || first / 4 > TRANSACTIONS {
        return None;
    }
    let at: Vec<usize> = (0..first / 4).map(|k| k * 4).collect();
    parts(b, first, &at)
}

/// What a beacon block of Gloas says of the execution block it bids for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bid {
    /// The beacon block's slot, and its parent's root.
    pub slot: u64,
    pub parent_root: [u8; 32],
    /// The execution block the bid commits to, and that block's parent.
    pub block_hash: [u8; 32],
    pub parent_block_hash: [u8; 32],
    pub builder_index: u64,
    pub gas_limit: u64,
}

/// A `SignedBeaconBlock` read as Gloas lays it out, if it is one: the bid in its body
/// (`signed_execution_payload_bid`, the twelfth field) must name the block's own slot and parent -- a block of an
/// earlier fork read this way does not.
///
/// The message: slot (8), proposer (8), parent root (32), state root (32), the body's offset. The body's fixed part
/// (396 bytes): randao reveal 96, eth1 data 72, graffiti 32, five offsets, the sync aggregate 160, then the offsets of
/// the BLS changes (380), the bid (384), the payload attestations (388), the parent's execution requests (392). The
/// signed bid: its message's offset, a signature (96). The bid (224 fixed): parent block hash 0, parent block root
/// 32, block hash 64, prev randao 96, fee recipient 128, gas limit 148, builder index 156, slot 164, value 172,
/// execution payment 180, the blob commitments' offset 188, the execution requests' root 192.
pub fn bid_of(ssz: &[u8]) -> Option<Bid> {
    let m = ssz.get(u32_at(ssz, 0).filter(|o| *o == 100)?..)?;
    let (slot, parent_root) = (u64_at(m, 0)?, word_at(m, 16)?);
    let body = m.get(u32_at(m, 80).filter(|o| *o == 84)?..)?;
    let p = parts(body, 396, &[200, 204, 208, 212, 216, 380, 384, 388, 392])?;
    let signed = p[6];
    let bid = signed.get(u32_at(signed, 0).filter(|o| *o == 100)?..)?;
    let _ = parts(bid, 224, &[188])?;
    let b = Bid { slot, parent_root, block_hash: word_at(bid, 64)?, parent_block_hash: word_at(bid, 0)?, builder_index: u64_at(bid, 156)?, gas_limit: u64_at(bid, 148)? };
    (u64_at(bid, 164)? == slot && word_at(bid, 32)? == parent_root).then_some(b)
}

/// An execution payload's envelope, read and checked: the execution header rebuilt from it, whose hash is the block
/// hash the payload names.
#[derive(Clone, Debug)]
pub struct Envelope {
    pub slot: u64,
    pub beacon_block_root: [u8; 32],
    pub builder_index: u64,
    /// The execution block's header, as the execution layer writes it (RLP): [`crate::chain::read`] reads it.
    pub header: Vec<u8>,
    /// Its hash: the payload's `block_hash`.
    pub hash: [u8; 32],
    /// The block's access list (RLP), whose hash the header holds.
    pub list: Vec<u8>,
}

/// A number as the RLP of a number (big-endian, no leading zeros).
fn put_be(be: &[u8], out: &mut Vec<u8>) {
    let skip = be.iter().take_while(|b| **b == 0).count();
    rlp::put_bytes(&be[skip..], out);
}

/// The root of the trie that maps `rlp(index)` to each value in turn (`compute_ordered_trie_root`): a block's
/// transactions root, its withdrawals root. Its keys are of one, two or three bytes (0x80, 0x01..0x7f, 0x81xx,
/// 0x82xxxx), none the beginning of another: built at once from them in order.
pub fn ordered_root<'a>(values: impl Iterator<Item = &'a [u8]>) -> Option<[u8; 32]> {
    let mut kv: Vec<(Vec<u8>, &[u8])> = Vec::new();
    for (i, v) in values.enumerate() {
        if v.is_empty() {
            return None;
        }
        let mut key = Vec::with_capacity(4);
        rlp::put_num(i as u64, &mut key);
        kv.push((key, v));
    }
    kv.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let leaves: Vec<Leaf> = kv.iter().map(|(k, v)| Leaf { key: k, value: v }).collect();
    Some(root_of(&subtree(&leaves, 0)))
}

/// The `requests_hash` of a block's execution requests (EIP-7685): SHA-256 over the SHA-256 of each request list
/// that is not empty, its type byte first. `requests` is the SSZ container of the lists, one per type in type order:
/// `lists` of them (three since Electra; five in Gloas, with the builders' deposits and exits).
pub fn requests_hash(requests: &[u8], lists: usize) -> Option<[u8; 32]> {
    let lists = parts(requests, 4 * lists, &(0..lists).map(|k| k * 4).collect::<Vec<_>>())?;
    let mut all = Sha256::new();
    for (t, l) in lists.iter().enumerate() {
        if !l.is_empty() {
            let mut h = Sha256::new();
            h.update([t as u8]);
            h.update(l);
            all.update(h.finalize());
        }
    }
    Some(all.finalize().into())
}

/// An execution header rebuilt from a payload as the consensus layer holds it (SSZ; Deneb's fields first: parent hash
/// 0, fee recipient 32, state root 52, receipts root 84, logs bloom 116 (256), prev randao 372, number 404, gas limit
/// 412, gas used 420, timestamp 428, extra data's offset 436, base fee 440 (32, little-endian), block hash 472, the
/// transactions' offset 504, the withdrawals' 508, blob gas used 512, excess blob gas 520), as the execution layer
/// writes it: the beacon block's parent root and the requests' hash beside it, and after Glamsterdam the access
/// list's hash and the slot. Returns the header (RLP) and the block hash the payload names.
fn header(p: &[u8], extra: &[u8], txs: &[&[u8]], withdrawals: &[u8], parent_beacon_root: &[u8], requests: &[u8], amsterdam: Option<(&[u8], u64)>) -> Option<(Vec<u8>, [u8; 32])> {
    // the request lists: Electra's three, and Gloas's two for builders beside them
    let lists = if amsterdam.is_some() { 5 } else { 3 };
    if extra.len() > 32 || withdrawals.len() % 44 != 0 {
        return None;
    }
    let tx_root = ordered_root(txs.iter().copied())?;
    let wds: Vec<Vec<u8>> = withdrawals
        .chunks(44)
        .map(|w| {
            let mut f = Vec::new();
            rlp::put_num(u64::from_le_bytes(w[0..8].try_into().unwrap()), &mut f);
            rlp::put_num(u64::from_le_bytes(w[8..16].try_into().unwrap()), &mut f);
            rlp::put_bytes(&w[16..36], &mut f);
            rlp::put_num(u64::from_le_bytes(w[36..44].try_into().unwrap()), &mut f);
            let mut o = Vec::new();
            rlp::put_list(&f, &mut o);
            o
        })
        .collect();
    let wd_root = ordered_root(wds.iter().map(|w| &w[..]))?;
    let mut base_fee = p.get(440..472)?.to_vec();
    base_fee.reverse();
    let mut f = Vec::with_capacity(800);
    rlp::put_bytes(p.get(0..32)?, &mut f); // parent hash
    rlp::put_bytes(&EMPTY_OMMERS, &mut f);
    rlp::put_bytes(p.get(32..52)?, &mut f); // fee recipient
    rlp::put_bytes(p.get(52..84)?, &mut f); // state root
    rlp::put_bytes(&tx_root, &mut f);
    rlp::put_bytes(p.get(84..116)?, &mut f); // receipts root
    rlp::put_bytes(p.get(116..372)?, &mut f); // logs bloom
    rlp::put_num(0, &mut f); // difficulty
    for at in [404, 412, 420, 428] {
        rlp::put_num(u64_at(p, at)?, &mut f); // number, gas limit, gas used, timestamp
    }
    rlp::put_bytes(extra, &mut f);
    rlp::put_bytes(p.get(372..404)?, &mut f); // prev randao (the mix hash)
    rlp::put_bytes(&[0; 8], &mut f); // nonce
    put_be(&base_fee, &mut f);
    rlp::put_bytes(&wd_root, &mut f);
    rlp::put_num(u64_at(p, 512)?, &mut f); // blob gas used
    rlp::put_num(u64_at(p, 520)?, &mut f); // excess blob gas
    rlp::put_bytes(parent_beacon_root, &mut f);
    rlp::put_bytes(&requests_hash(requests, lists)?, &mut f);
    if let Some((list, slot)) = amsterdam {
        rlp::put_bytes(&keccak256(list), &mut f); // the access list's hash
        rlp::put_num(slot, &mut f); // the slot number
    }
    let mut out = Vec::with_capacity(f.len() + 4);
    rlp::put_list(&f, &mut out);
    Some((out, word_at(p, 472)?))
}

/// A `SignedExecutionPayloadEnvelope` read, its header rebuilt and its hash checked: `None` unless it reads whole
/// and the rebuilt header's hash is the payload's block hash.
///
/// The envelope (80 fixed): the payload's offset, the execution requests' offset, the builder index (8), the beacon
/// block root (32), the parent beacon block root (32). The payload (540 fixed): Deneb's 528 (see [`header`]), then
/// the access list's offset 528 and the slot number 532.
pub fn envelope(ssz: &[u8]) -> Option<Envelope> {
    let m = ssz.get(u32_at(ssz, 0).filter(|o| *o == 100)?..)?;
    let e = parts(m, 80, &[0, 4])?;
    let (p, requests) = (e[0], e[1]);
    let v = parts(p, 540, &[436, 504, 508, 528])?;
    let (txs, list, slot) = (items(v[1])?, v[3], u64_at(p, 532)?);
    let (header, claimed) = header(p, v[0], &txs, v[2], m.get(48..80)?, requests, Some((list, slot)))?;
    let hash = keccak256(&header);
    (hash == claimed).then(|| Envelope { slot, beacon_block_root: word_at(m, 16).unwrap_or([0; 32]), builder_index: u64_at(m, 8).unwrap_or(0), header, hash, list: list.to_vec() })
}

/// A beacon block of before Glamsterdam (Electra, Fulu), its execution header rebuilt from the payload in its body:
/// the header, and whether its hash is the payload's block hash. The body's fixed part (396): the payload's offset at
/// 380, the BLS changes' 384, the blob commitments' 388, the execution requests' 392.
pub fn block_header(ssz: &[u8]) -> Option<(Vec<u8>, bool, usize)> {
    let m = ssz.get(u32_at(ssz, 0).filter(|o| *o == 100)?..)?;
    let body = m.get(u32_at(m, 80).filter(|o| *o == 84)?..)?;
    let b = parts(body, 396, &[200, 204, 208, 212, 216, 380, 384, 388, 392])?;
    let (p, requests) = (b[5], b[8]);
    let v = parts(p, 528, &[436, 504, 508])?;
    let txs = items(v[1])?;
    let (header, claimed) = header(p, v[0], &txs, v[2], m.get(16..48)?, requests, None)?;
    let ok = keccak256(&header) == claimed;
    Some((header, ok, txs.len()))
}

/// `evm-shard gloas --dir DIR`: every file there read as Gloas's -- a `SignedBeaconBlock` (its bid) or a
/// `SignedExecutionPayloadEnvelope` (its header rebuilt, its hash checked) -- and each envelope set against its
/// block's bid. What a beacon node's API serves as SSZ (`/eth/v2/beacon/blocks/{slot}`,
/// `/eth/v1/beacon/execution_payload_envelopes/{slot}`): the readers checked on a stretch of a real chain.
pub fn cmd(a: &crate::args::Args) {
    let dir = a.get("--dir").unwrap_or_else(|| crate::die("--dir DIR: blocks and envelopes as SSZ files"));
    let mut names: Vec<std::path::PathBuf> = std::fs::read_dir(dir).unwrap_or_else(|e| crate::die(&format!("{dir}: {e}"))).filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_file()).collect();
    names.sort();
    let (mut bids, mut envs): (std::collections::HashMap<u64, Bid>, Vec<(u64, Envelope, usize)>) = (Default::default(), Vec::new());
    let (mut neither, mut most_txs) = (0, 0usize);
    for p in &names {
        let Ok(ssz) = std::fs::read(p) else { continue };
        if let Some(b) = bid_of(&ssz) {
            bids.insert(b.slot, b);
        } else if let Some(e) = envelope(&ssz) {
            let txs = envelope_txs(&ssz).unwrap_or(0);
            most_txs = most_txs.max(txs);
            envs.push((e.slot, e, txs));
        } else {
            neither += 1;
            println!("{}: neither a Gloas block nor an envelope whose header hashes to its block hash", p.display());
        }
    }
    let (mut agree, mut differ, mut alone) = (0, 0, 0);
    for (slot, e, txs) in &envs {
        let b = crate::chain::read(&e.header);
        match bids.get(slot) {
            Some(bid) if bid.block_hash == e.hash && b.as_ref().is_some_and(|b| b.parent == bid.parent_block_hash) => agree += 1,
            Some(bid) => {
                differ += 1;
                println!("slot {slot}: the envelope's block {} (its parent {}) is not the bid's {} (parent {})", crate::hex::short(&e.hash), b.as_ref().map_or("?".to_string(), |b| crate::hex::short(&b.parent)), crate::hex::short(&bid.block_hash), crate::hex::short(&bid.parent_block_hash));
            }
            None => alone += 1,
        }
        if let Some(b) = b {
            println!("slot {slot}: block {} 0x{} {txs} transactions, its access list {} bytes, hash = the payload's (builder {}, beacon block 0x{})", b.number, crate::hex::hex(&b.hash), e.list.len(), e.builder_index, crate::hex::hex(&e.beacon_block_root));
        }
    }
    println!("{} files: {} blocks (bids), {} envelopes whose header rebuilt hashes to their block hash ({} transactions in the largest); envelope and bid agree {agree}, differ {differ}, an envelope without its block {alone}; {neither} read as neither", names.len(), bids.len(), envs.len(), most_txs);
    if differ > 0 || neither > 0 {
        std::process::exit(1);
    }
}

/// `evm-shard gloas --ring BEACON_RING [--blocks N]`: the beacon blocks of before the fork a listener's ring holds,
/// each one's execution header rebuilt from its payload as [`envelope`] rebuilds a Gloas payload's (the same code
/// but the two fields Glamsterdam adds) and hashed: the rebuilding checked on blocks of hundreds of transactions.
pub fn cmd_ring(a: &crate::args::Args) {
    let path = a.get("--ring").unwrap_or_default();
    let want = a.num("--blocks", 64);
    let mut r = shard_base::ring::Reader::open(std::path::Path::new(path)).unwrap_or_else(|e| crate::die(&format!("{path}: {e}")));
    r.seek_oldest();
    let (mut seen, mut equal, mut most) = (0u64, 0u64, 0usize);
    while seen < want {
        match r.poll() {
            shard_base::ring::Poll::Empty => break,
            shard_base::ring::Poll::Lost(_) => {}
            shard_base::ring::Poll::Rec(rec) => {
                if rec.kind != shard_base::rec::GOSSIP {
                    continue;
                }
                let Some(g) = shard_base::rec::read_gossip(rec.data) else { continue };
                if g.topic != 1 {
                    continue;
                }
                let ssz = match g.enc {
                    shard_base::rec::ENC_PLAIN => g.data.to_vec(),
                    _ => match snap::raw::Decoder::new().decompress_vec(g.data) {
                        Ok(x) => x,
                        Err(_) => continue,
                    },
                };
                let Some((h, ok, txs)) = block_header(&ssz) else { continue };
                seen += 1;
                most = most.max(txs);
                let b = crate::chain::read(&h);
                // the node's own reader of such blocks says the same block (and does not take it for a bid)
                let read = crate::beacon::read(&ssz, 0).is_some_and(|s| b.as_ref().is_some_and(|b| (s.number, s.hash, s.parent, s.state_root) == (b.number, b.hash, b.parent, b.state_root))) && bid_of(&ssz).is_none();
                equal += (ok && read) as u64;
                println!("block {} {txs} transactions: the header rebuilt from the beacon block's payload {} its block hash; the node's reader {}", b.map_or(0, |b| b.number), if ok { "hashes to" } else { "DOES NOT hash to" }, if read { "says the same" } else { "DOES NOT say the same" });
            }
        }
    }
    println!("{seen} beacon blocks: {equal} headers rebuilt hash to their block hash and are what the node's reader says ({most} transactions in the largest)");
    if equal < seen {
        std::process::exit(1);
    }
}

/// `evm-shard feed --dir DIR --ring PATH --network N [--ring-mb 16]`: the beacon blocks and payload envelopes a poller
/// leaves in DIR (`block-SLOT.ssz`, `envelope-SLOT.ssz`, as a beacon node's API serves them; `tools/beacon-poll.py`)
/// published on a ring, each once and in slot order, as a consensus listener's GOSSIP records are (topic 1, topic
/// 10): a stand-in for a listener where none runs -- Hoodi, or before cochain's listener takes Glamsterdam's topics.
/// The time each is told is when it was published, a second or more after the gossip had it.
pub fn feed(a: &crate::args::Args) {
    let dir = a.get("--dir").unwrap_or_else(|| crate::die("--dir DIR"));
    let path = a.get("--ring").unwrap_or_else(|| crate::die("--ring PATH"));
    let net = a.num("--network", 0);
    let mut w = shard_base::ring::Writer::create(std::path::Path::new(path), (a.num("--ring-mb", 16) as usize) << 20).unwrap_or_else(|e| crate::die(&format!("{path}: {e}")));
    let mut done: std::collections::HashSet<String> = std::collections::HashSet::new();
    let (mut blocks, mut envelopes) = (0u64, 0u64);
    loop {
        let mut new: Vec<(u64, u16, String)> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if done.contains(&name) {
                    continue;
                }
                let topic = if name.starts_with("block-") { 1 } else if name.starts_with("envelope-") { crate::beacon::TOPIC_PAYLOAD } else { continue };
                let Some(slot) = name.split(['-', '.']).nth(1).and_then(|x| x.parse::<u64>().ok()) else { continue };
                new.push((slot, topic, name));
            }
        }
        new.sort();
        for (slot, topic, name) in new {
            let Ok(data) = std::fs::read(std::path::Path::new(dir).join(&name)) else { continue };
            let head = shard_base::rec::gossip_head(net, topic, shard_base::rec::ENC_PLAIN, slot);
            if w.publish(shard_base::rec::GOSSIP, 0, shard_base::now_ns(), &[&head, &data]).is_none() {
                crate::die("the ring took no record");
            }
            if topic == 1 {
                blocks += 1;
            } else {
                envelopes += 1;
            }
            println!("slot {slot}: {} published ({} bytes; {blocks} blocks, {envelopes} envelopes so far)", if topic == 1 { "block" } else { "envelope" }, data.len());
            done.insert(name);
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// How many transactions an envelope's payload has (`None`: it does not read).
fn envelope_txs(ssz: &[u8]) -> Option<usize> {
    let m = ssz.get(u32_at(ssz, 0)?..)?;
    let e = parts(m, 80, &[0, 4])?;
    let v = parts(e[0], 540, &[436, 504, 508, 528])?;
    Some(items(v[1])?.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Hoodi block of slot 4,606,534 and its payload's envelope (2026-12-17, as a Lighthouse node served them).
    const BLOCK: &[u8] = include_bytes!("../tests/gloas/hoodi-4606534-block.ssz");
    const ENVELOPE: &[u8] = include_bytes!("../tests/gloas/hoodi-4606534-envelope.ssz");

    fn h(s: &str) -> [u8; 32] {
        crate::hex::unhex(s).unwrap()
    }

    #[test]
    fn a_gloas_block_says_the_hash_it_bids_for_and_its_envelope_rebuilds_that_blocks_header() {
        let bid = bid_of(BLOCK).unwrap();
        assert_eq!(bid.slot, 4_606_534);
        assert_eq!(bid.parent_root, h("0x18ee6f171911e28b00462d6abb559170f7effa0e0025f1d142576c43207fde9b"));
        assert_eq!(bid.block_hash, h("0x9c90c24d4054b289dc9d538c7d7aebdc4a38f9e9251b9af5c708211355c8a1d2"));
        assert_eq!(bid.parent_block_hash, h("0x72d641fb2414ee41a69a75535e64a2f302433666d86b8d3ec3238338272dbb83"));
        assert_eq!((bid.builder_index, bid.gas_limit), (30, 200_000_000));
        // the envelope: the header rebuilt hashes to the payload's block hash, which is the bid's
        let e = envelope(ENVELOPE).unwrap();
        assert_eq!(e.hash, bid.block_hash);
        assert_eq!((e.slot, e.builder_index), (4_606_534, 30));
        assert_eq!(e.beacon_block_root, h("0x85311d56c4a37f5d28aad96f48e602aabd8713c4a0ddb7bd3f819a2174847f5d"));
        let b = crate::chain::read(&e.header).unwrap();
        assert_eq!((b.number, b.hash, b.parent, b.time, b.gas_used, b.fields), (4_229_474, bid.block_hash, bid.parent_block_hash, 1_797_491_808, 371_030, 23));
        assert_eq!(b.state_root, h("0x54f31a0781f12fd17fc98676143afb1e685e2d033302e5bd334c8dd48cefcc58"));
        // the access list is the header's, and reads
        assert_eq!(b.bal_hash, Some(keccak256(&e.list)));
        let bal = shard_state::Bal::read(&e.list).unwrap();
        assert!(bal.accounts().count() > 0);
        // a byte changed anywhere in the payload: no envelope
        for at in [100 + 80 + 52, 100 + 80 + 404, 100 + 80 + 600, ENVELOPE.len() - 1] {
            let mut bad = ENVELOPE.to_vec();
            bad[at] ^= 1;
            assert!(envelope(&bad).is_none(), "byte {at}");
        }
        // cut short anywhere: nothing read, nothing indexed past the end
        for n in [0, 3, 99, 180, 700, ENVELOPE.len() - 40] {
            assert!(envelope(&ENVELOPE[..n]).is_none());
        }
        for n in [0, 3, 99, 500, BLOCK.len() - 30] {
            assert!(bid_of(&BLOCK[..n]).is_none());
        }
        // offsets other than a signed block's own (the message at 100, its body at 84) are not taken
        let mut short_sig = BLOCK[..4].to_vec();
        short_sig[..4].copy_from_slice(&4u32.to_le_bytes());
        short_sig.extend_from_slice(&BLOCK[100..]);
        assert!(bid_of(&short_sig).is_none());
        // the block is not read as a block of before the fork, nor that one as Gloas's
        assert!(crate::beacon::read(BLOCK, 0).is_none_or(|s| s.number != 4_229_474));
    }

    #[test]
    fn a_block_of_before_the_fork_is_not_read_as_a_bid() {
        // the payload inside the body at offset 380, as Deneb to Fulu have it: the twelfth offset is the blobs'
        let mut p = vec![0u8; 528];
        p[404..412].copy_from_slice(&26_642_811u64.to_le_bytes());
        for at in [436, 504, 508] {
            p[at..at + 4].copy_from_slice(&528u32.to_le_bytes());
        }
        let mut body = vec![0u8; 396];
        for at in [200, 204, 208, 212, 216] {
            body[at..at + 4].copy_from_slice(&396u32.to_le_bytes());
        }
        let end = (396 + p.len()) as u32;
        body[380..384].copy_from_slice(&396u32.to_le_bytes());
        for at in [384, 388, 392] {
            body[at..at + 4].copy_from_slice(&end.to_le_bytes());
        }
        body.extend_from_slice(&p);
        let mut m = vec![0u8; 84];
        m[..8].copy_from_slice(&13_000_000u64.to_le_bytes());
        m[80..84].copy_from_slice(&84u32.to_le_bytes());
        m.extend_from_slice(&body);
        let mut ssz = vec![0u8; 100];
        ssz[..4].copy_from_slice(&100u32.to_le_bytes());
        ssz.extend_from_slice(&m);
        assert!(bid_of(&ssz).is_none());
        assert_eq!(crate::beacon::read(&ssz, 0).map(|s| s.number), Some(26_642_811));
    }

    #[test]
    fn requests_hashed_as_the_execution_layer_hashes_them() {
        // no requests at all: SHA-256 of nothing (three empty lists, or five)
        let empty3 = [12u32.to_le_bytes(), 12u32.to_le_bytes(), 12u32.to_le_bytes()].concat();
        let none: [u8; 32] = Sha256::digest([]).into();
        assert_eq!(requests_hash(&empty3, 3), Some(none));
        let empty5: Vec<u8> = (0..5).flat_map(|_| 20u32.to_le_bytes()).collect();
        assert_eq!(requests_hash(&empty5, 5), Some(none));
        // the lists' count is the fork's, not the container's say: three lists read as five, five as three, or one
        // offset standing for all, are not taken
        assert_eq!(requests_hash(&empty3, 5), None);
        assert_eq!(requests_hash(&empty5, 3), None);
        assert_eq!(requests_hash(&4u32.to_le_bytes(), 5), None);
        // one withdrawal request (type 1) of 76 bytes
        let mut r = [12u32.to_le_bytes(), 12u32.to_le_bytes(), 88u32.to_le_bytes()].concat();
        r.extend_from_slice(&[7u8; 76]);
        let inner: [u8; 32] = Sha256::digest([&[1u8][..], &[7u8; 76][..]].concat()).into();
        assert_eq!(requests_hash(&r, 3), Some(Sha256::digest(inner).into()));
        // offsets that fall back or pass the end
        assert_eq!(requests_hash(&[12u32.to_le_bytes(), 8u32.to_le_bytes(), 12u32.to_le_bytes()].concat(), 3), None);
        assert_eq!(requests_hash(&[12u32.to_le_bytes(), 12u32.to_le_bytes(), 99u32.to_le_bytes()].concat(), 3), None);
    }

    #[test]
    fn a_list_of_more_transactions_than_a_block_can_have_is_not_read() {
        let list = |n: usize| [(0..n).flat_map(|k| ((n * 4 + k) as u32).to_le_bytes()).collect(), vec![1; n]].concat();
        assert_eq!([3, TRANSACTIONS, TRANSACTIONS + 1].map(|n| items(&list(n)).map(|x| x.len())), [Some(3), Some(TRANSACTIONS), None]);
    }

    #[test]
    fn an_ordered_trie_of_more_than_127_values_has_keys_of_two_and_three_lengths() {
        // keys of one length (fewer than 128 values... all one byte but 0x80): the same root as the held trie's
        let vals: Vec<Vec<u8>> = (0..100u32).map(|i| i.to_be_bytes().to_vec()).collect();
        let mut t = shard_trie::Trie::new();
        for (i, v) in vals.iter().enumerate().skip(1) {
            t.insert(&[i as u8], v);
        }
        // (key 0x80 joins them: one byte too)
        t.insert(&[0x80], &vals[0]);
        assert_eq!(ordered_root(vals.iter().map(|v| &v[..])), Some(t.root()));
        // 300 values: keys of one, two and three bytes, none the beginning of another; order matters
        let vals: Vec<Vec<u8>> = (0..300u32).map(|i| i.to_be_bytes().to_vec()).collect();
        let a = ordered_root(vals.iter().map(|v| &v[..])).unwrap();
        let b = ordered_root(vals.iter().rev().map(|v| &v[..])).unwrap();
        assert_ne!(a, b);
        assert_eq!(ordered_root(std::iter::empty()), Some(shard_trie::EMPTY_ROOT));
        assert_eq!(ordered_root([&[][..]].into_iter()), None);
    }
}
