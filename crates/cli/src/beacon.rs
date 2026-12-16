//! Heads from the consensus layer: the beacon blocks cochain's listener hears gossiped (its `beacon` ring, raw), read
//! for what each says of the execution block it carries -- its number, its hash, the root of the state after it.
//!
//! This is where a state root should come from. The peer that serves the state is then asked only for proofs
//! against a root it did not choose: to pass a wrong value it would have to break a hash, and to pass a wrong root
//! it is not asked. (The block's own signature -- its proposer's, and a slot later the sync committee's -- is not
//! checked yet: what is read here is what the consensus network's peers pass around, heard from two dozen of them.)
//!
//! A block reaches the gossip a second or two into its slot, before execution nodes have run it: a node asked for a
//! proof against its state root answers "not held" for the first moments.
//!
//! The layout read is the one before Glamsterdam (the execution payload inside the block's body); after it the
//! payload travels apart, on a topic of its own, and this reader has to learn that.

use cochain_core::rec;
use cochain_core::ring::{Poll, Reader};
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
    let m = ssz.get(u32_at(ssz, 0)?..)?;
    let body = m.get(u32_at(m, 80)?..)?;
    let p = body.get(u32_at(body, 380)?..)?;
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
fn plain(g: &rec::Gossip) -> Option<Vec<u8>> {
    match g.enc {
        rec::ENC_PLAIN => Some(g.data.to_vec()),
        rec::ENC_NATIVE_SNAPPY if snap::raw::decompress_len(g.data).ok()? <= 16 << 20 => snap::raw::Decoder::new().decompress_vec(g.data).ok(),
        _ => None,
    }
}

/// The listener's ring, read for blocks.
pub struct Heads {
    ring: Reader,
    net: Option<u64>,
    /// Records the ring ran over before they were read.
    pub lost: u64,
}

impl Heads {
    /// The ring at `path`, from the oldest record it still holds. `net`: only that network's blocks.
    pub fn open(path: &str, net: Option<u64>) -> std::io::Result<Heads> {
        let mut ring = Reader::open(Path::new(path))?;
        ring.seek_oldest();
        Ok(Heads { ring, net, lost: 0 })
    }

    /// The next block gossiped, if one waits in the ring. Never waits.
    pub fn next(&mut self) -> Option<Seen> {
        loop {
            match self.ring.poll() {
                Poll::Empty => return None,
                Poll::Lost(n) => self.lost += n,
                Poll::Rec(r) => {
                    if r.kind != rec::GOSSIP {
                        continue;
                    }
                    let Some(g) = rec::read_gossip(r.data) else { continue };
                    // topic 1: beacon_block
                    if g.topic != 1 || self.net.is_some_and(|n| n != g.net) {
                        continue;
                    }
                    if let Some(seen) = plain(&g).and_then(|ssz| read(&ssz, r.ts_ns)) {
                        return Some(seen);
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
        // the payload: 528 bytes of fixed fields
        let mut p = vec![0u8; 528];
        p[..32].copy_from_slice(&[0xaa; 32]);
        p[52..84].copy_from_slice(&[0xbb; 32]);
        p[404..412].copy_from_slice(&26_642_811u64.to_le_bytes());
        p[428..436].copy_from_slice(&1_797_423_000u64.to_le_bytes());
        p[472..504].copy_from_slice(&[0xcc; 32]);
        // the body: its fixed part up to the payload's offset (and one more), then the payload
        let mut body = vec![0u8; 392];
        body[380..384].copy_from_slice(&392u32.to_le_bytes());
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
        // as the listener keeps it: snappy's block format, or plain
        let packed = snap::raw::Encoder::new().compress_vec(&ssz).unwrap();
        let head = rec::gossip_head(1, 1, rec::ENC_NATIVE_SNAPPY, 13_000_000);
        let payload = [&head[..], &packed[..]].concat();
        let g = rec::read_gossip(&payload).unwrap();
        assert_eq!(plain(&g).as_deref(), Some(&ssz[..]));
    }
}
