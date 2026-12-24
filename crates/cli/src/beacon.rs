//! Heads from the consensus layer: the beacon blocks cochain's listener hears gossiped (its `beacon` ring, raw), read
//! for what each says of the execution block it carries -- its number, its hash, the root of the state after it.
//!
//! This is where a state root should come from. The peer that serves the state is then asked only for proofs
//! against a root it did not choose: to pass a wrong value it would have to break a hash, and to pass a wrong root
//! it is not asked. (The block's own signature -- its proposer's, and some seconds later the sync committee's -- is not
//! looked at here: what is read is what the consensus network's peers pass around, heard from two dozen of them.
//! [`crate::attest`] checks both, beside.)
//!
//! A block reaches the gossip a second or two into its slot, before execution nodes have run it: a node asked for a
//! proof against its state root answers "not held" for the first moments.
//!
//! Both layouts are read. Before Glamsterdam the execution payload is inside the block's body ([`read`]). After it
//! (Gloas) the block carries only a builder's bid -- the hash of the execution block and its parent -- and the
//! payload travels apart, in an envelope on the `execution_payload` topic (code 10 on the ring), which carries the
//! block whole with its access list ([`crate::gloas`]).

use shard_base::rec;
use shard_base::ring::{Poll, Reader};
use std::path::Path;

/// What a gossiped beacon block says of its execution block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub slot: u64,
    pub number: u64,
    pub hash: [u8; 32],
    pub parent: [u8; 32],
    pub state_root: [u8; 32],
    /// The block's time (its slot's start), seconds.
    pub time: u64,
    /// When the listener received it, nanoseconds.
    pub heard_ns: u64,
}

fn u32_at(b: &[u8], i: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?) as usize)
}

fn u64_at(b: &[u8], i: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(i..i + 8)?.try_into().ok()?))
}

/// A signed beacon block (SSZ): the message's offset, then in the message slot (8), proposer (8), parent root (32),
/// state root (32) and the body's offset; in the body the execution payload's offset at 380; in the payload the
/// parent hash at 0, the state root at 52, the number at 404, the timestamp at 428, the block hash at 472.
pub fn read(ssz: &[u8], heard_ns: u64) -> Option<Seen> {
    let m = ssz.get(u32_at(ssz, 0).filter(|o| *o == 100)?..)?;
    let body = m.get(u32_at(m, 80).filter(|o| *o == 84)?..)?;
    // the body's offsets in order, and the payload one that reads as a payload (its own offsets after its 528 fixed
    // bytes): what is not a block of these forks is not read as one
    let parts = crate::gloas::parts(body, 396, &[200, 204, 208, 212, 216, 380, 384, 388, 392])?;
    let p = parts[5];
    crate::gloas::parts(p, 528, &[436, 504, 508])?;
    Some(Seen {
        slot: u64_at(m, 0)?,
        number: u64_at(p, 404)?,
        hash: p.get(472..504)?.try_into().ok()?,
        parent: p.get(..32)?.try_into().ok()?,
        state_root: p.get(52..84)?.try_into().ok()?,
        time: u64_at(p, 428)?,
        heard_ns,
    })
}

/// The gossip's bytes with their compression undone.
pub(crate) fn plain(g: &rec::Gossip) -> Option<Vec<u8>> {
    match g.enc {
        rec::ENC_PLAIN => Some(g.data.to_vec()),
        rec::ENC_NATIVE_SNAPPY if snap::raw::decompress_len(g.data).ok()? <= 16 << 20 => snap::raw::Decoder::new().decompress_vec(g.data).ok(),
        _ => None,
    }
}

/// The ring's code of the `execution_payload` topic (Gloas): a builder's envelope, the execution block whole.
pub const TOPIC_PAYLOAD: u16 = 10;

/// What the consensus layer said of an execution block.
#[derive(Clone, Debug)]
pub enum Heard {
    /// A beacon block of before Glamsterdam: the execution block it carries.
    Block(Seen),
    /// A beacon block of Gloas: the hash of the execution block it bids for, and that block's parent -- the block
    /// itself comes later, if its builder sends it. When the listener was told (ns).
    Bid(crate::gloas::Bid, u64),
    /// An execution payload's envelope: the block whole (its header rebuilt and its hash checked), with its access
    /// list. When the listener was told (ns).
    Payload(Box<crate::gloas::Envelope>, u64),
}

impl Heard {
    /// What it says of an execution block in full -- a block of before the fork, or an envelope's -- (a bid says
    /// only the block's hash and parent: `None`).
    pub fn seen(&self) -> Option<Seen> {
        match self {
            Heard::Block(s) => Some(s.clone()),
            Heard::Payload(e, heard_ns) => {
                let b = crate::chain::read(&e.header)?;
                Some(Seen { slot: e.slot, number: b.number, hash: b.hash, parent: b.parent, state_root: b.state_root, time: b.time, heard_ns: *heard_ns })
            }
            Heard::Bid(..) => None,
        }
    }
}

/// The listener's ring, read for blocks.
pub struct Heads {
    ring: Reader,
    net: Option<u64>,
    /// Records the ring ran over before they were read.
    pub lost: u64,
    /// When the listener heard the newest thing of a block it holds (ns; at first, when the ring was opened).
    pub last: u64,
    /// When it heard the newest envelope (ns). While envelopes come, a bid is not followed by asking a node for its
    /// block: the envelope brings it.
    pub payloads: Option<u64>,
    /// The blocks the last bids were for, and their parents: an envelope is taken only for one of them (its beacon
    /// block heard first), with that parent.
    bids: std::collections::VecDeque<([u8; 32], [u8; 32])>,
    /// Envelopes heard before their bid, kept a little while.
    early: std::collections::VecDeque<(crate::gloas::Envelope, u64)>,
}

/// Bids remembered, and envelopes kept waiting for theirs.
const BIDS_KEPT: usize = 64;
const EARLY_KEPT: usize = 8;
/// Envelopes heard within this long: they come (ns).
const PAYLOADS_COME_NS: u64 = 120_000_000_000;

impl Heads {
    /// The ring at `path`, from the oldest record it still holds. `net`: only that network's blocks.
    pub fn open(path: &str, net: Option<u64>) -> std::io::Result<Heads> {
        let mut ring = Reader::open(Path::new(path))?;
        ring.seek_oldest();
        Ok(Heads { ring, net, lost: 0, last: shard_base::now_ns(), payloads: None, bids: Default::default(), early: Default::default() })
    }

    /// Whether envelopes have come lately (heard in the last two minutes): the listener takes the `execution_payload`
    /// topic.
    pub fn payloads_come(&self) -> bool {
        self.payloads.is_some_and(|t| shard_base::now_ns().saturating_sub(t) < PAYLOADS_COME_NS)
    }

    /// How long since the listener heard anything of a block (ns).
    pub fn silent_ns(&self) -> u64 {
        shard_base::now_ns().saturating_sub(self.last)
    }

    /// The next thing gossiped of a block, if one waits in the ring. Never waits. An envelope is given only once a bid
    /// for its block was heard (before it, or a little after: then it is given in the bid's place).
    pub fn next(&mut self) -> Option<Heard> {
        loop {
            match self.ring.poll() {
                Poll::Empty => return None,
                Poll::Lost(n) => self.lost += n,
                Poll::Rec(r) => {
                    if r.kind != rec::GOSSIP {
                        continue;
                    }
                    let Some(g) = rec::read_gossip(r.data) else { continue };
                    if (g.topic != 1 && g.topic != TOPIC_PAYLOAD) || self.net.is_some_and(|n| n != g.net) {
                        continue;
                    }
                    let Some(ssz) = plain(&g) else { continue };
                    if g.topic == TOPIC_PAYLOAD {
                        let Some(e) = crate::gloas::envelope(&ssz) else { continue };
                        let Some(parent) = crate::chain::read(&e.header).map(|h| h.parent) else { continue };
                        // (an envelope without its bid yet is not a sign of life: it is not given)
                        if self.bids.contains(&(e.hash, parent)) {
                            self.last = self.last.max(r.ts_ns);
                            self.payloads = Some(self.payloads.unwrap_or(0).max(r.ts_ns));
                            return Some(Heard::Payload(Box::new(e), r.ts_ns));
                        }
                        self.early.push_back((e, r.ts_ns));
                        while self.early.len() > EARLY_KEPT {
                            self.early.pop_front();
                        }
                        continue;
                    }
                    if let Some(b) = crate::gloas::bid_of(&ssz) {
                        self.last = self.last.max(r.ts_ns);
                        self.bids.push_back((b.block_hash, b.parent_block_hash));
                        while self.bids.len() > BIDS_KEPT {
                            self.bids.pop_front();
                        }
                        let fits = |e: &crate::gloas::Envelope| e.hash == b.block_hash && crate::chain::read(&e.header).is_some_and(|h| h.parent == b.parent_block_hash);
                        if let Some(k) = self.early.iter().position(|(e, _)| fits(e)) {
                            let (e, ts) = self.early.remove(k).unwrap();
                            self.payloads = Some(self.payloads.unwrap_or(0).max(ts));
                            return Some(Heard::Payload(Box::new(e), ts));
                        }
                        return Some(Heard::Bid(b, r.ts_ns));
                    }
                    if let Some(seen) = read(&ssz, r.ts_ns) {
                        self.last = self.last.max(r.ts_ns);
                        return Some(Heard::Block(seen));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gossiped_block_says_its_execution_blocks_number_hash_and_state_root() {
        // the payload: 528 bytes of fixed fields (its extra data, transactions and withdrawals empty, after them)
        let mut p = vec![0u8; 528];
        p[..32].copy_from_slice(&[0xaa; 32]);
        p[52..84].copy_from_slice(&[0xbb; 32]);
        p[404..412].copy_from_slice(&26_642_811u64.to_le_bytes());
        p[428..436].copy_from_slice(&1_797_423_000u64.to_le_bytes());
        p[472..504].copy_from_slice(&[0xcc; 32]);
        for at in [436, 504, 508] {
            p[at..at + 4].copy_from_slice(&528u32.to_le_bytes());
        }
        // the body: its fixed part (396: the lists before the payload empty), the payload, then the lists after it
        let mut body = vec![0u8; 396];
        for at in [200, 204, 208, 212, 216, 380] {
            body[at..at + 4].copy_from_slice(&396u32.to_le_bytes());
        }
        for at in [384, 388, 392] {
            body[at..at + 4].copy_from_slice(&(396 + 528u32).to_le_bytes());
        }
        body.extend_from_slice(&p);
        // the message: slot, proposer, parent, state, the body's offset; the signed block: the message's offset, a signature
        let mut m = vec![0u8; 84];
        m[..8].copy_from_slice(&13_000_000u64.to_le_bytes());
        m[80..84].copy_from_slice(&84u32.to_le_bytes());
        m.extend_from_slice(&body);
        let mut ssz = vec![0u8; 100];
        ssz[..4].copy_from_slice(&100u32.to_le_bytes());
        ssz.extend_from_slice(&m);
        let seen = read(&ssz, 77).unwrap();
        assert_eq!(seen, Seen { slot: 13_000_000, number: 26_642_811, hash: [0xcc; 32], parent: [0xaa; 32], state_root: [0xbb; 32], time: 1_797_423_000, heard_ns: 77 });
        // cut short anywhere: not read, and nothing is indexed past the end
        for n in [0, 3, 100, 183, 500, ssz.len() - 30] {
            assert_eq!(read(&ssz[..n], 0), None);
        }
        // a payload whose own offsets do not read: not a block
        let mut bad = ssz.clone();
        let at = 100 + 84 + 396 + 436;
        bad[at..at + 4].copy_from_slice(&600u32.to_le_bytes());
        assert_eq!(read(&bad, 0), None);
        // as the listener keeps it: snappy's block format, or plain
        let packed = snap::raw::Encoder::new().compress_vec(&ssz).unwrap();
        let head = rec::gossip_head(1, 1, rec::ENC_NATIVE_SNAPPY, 13_000_000);
        let payload = [&head[..], &packed[..]].concat();
        let g = rec::read_gossip(&payload).unwrap();
        assert_eq!(plain(&g).as_deref(), Some(&ssz[..]));
    }
}
