//! The watched pools' swaps, block by block, from cochain's receipts ring: every receipt of a block, the block's
//! receipts checked against its header (a "receipts" line says so, and how many there are). What the LP board needs to
//! credit a position with the fees of the swaps that happened inside its range -- and no other.
//!
//! A pool's fee counter grows, at each swap, by its fee over the liquidity where the price passed: a swap that pushes
//! the price through a range holding almost nothing makes it leap, and none of that is paid to liquidity where the
//! price ends the block. The counters at a block's end cannot tell the two apart; the swaps can: each one moves the
//! price from where the last one left it to where its event says, and a unit of liquidity inside a band earns the fee
//! on the part of that move inside the band.

use crate::check::bytes_of;
use crate::hex::unhex;
use crate::rpc::{elements, member};
use shard_base::keccak::keccak256;
use shard_base::rec;
use shard_base::ring::{Poll, Reader};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::{Duration, Instant};

/// One swap of a pool: the price after it (sqrtPriceX96), its fee (v4: the event's, protocol's part in it, millionths;
/// v3: none -- the pool's), and the amounts (v3: the pool's side, in > 0; v4: the swapper's, in < 0).
#[derive(Clone, Debug, PartialEq)]
pub struct Swap {
    pub sqrt: [u8; 20],
    pub fee: Option<u32>,
    pub a0: i128,
    pub a1: i128,
}

impl Swap {
    /// What went in: (token0, token1), raw.
    pub fn amounts_in(&self, v4: bool) -> (f64, f64) {
        let inn = |a: i128| if v4 { if a < 0 { a.unsigned_abs() as f64 } else { 0.0 } } else { a.max(0) as f64 };
        (inn(self.a0), inn(self.a1))
    }

    /// Whether token0 went in (a swap of zero for one), by its amounts; none in, or both: not said.
    pub fn zero_for_one(&self, v4: bool) -> Option<bool> {
        let (i0, i1) = self.amounts_in(v4);
        match (i0 > 0.0, i1 > 0.0) {
            (true, false) => Some(true),
            (false, true) => Some(false),
            _ => None,
        }
    }
}

/// What a block's receipts say of one pool.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PoolBlock {
    pub swaps: Vec<Swap>,
    /// A flash loan's fee (v3) or a donation (v4), in token0 and in token1: the counters grow with no swap.
    pub paid: (bool, bool),
    /// Its protocol fee set anew (what a swap pays it may change within the block).
    pub fee_set: bool,
    /// An event of it that does not read (amounts past 128 bits): its swaps are not to be taken.
    pub bad: bool,
}

/// What the ring says of a block, so far.
#[derive(Debug, PartialEq)]
pub enum Said {
    /// Its receipts, every one, checked against its header: each pool's events (a pool not named had none).
    Whole(HashMap<String, PoolBlock>),
    /// Not yet.
    Wait,
    /// Never: the ring did not keep them, or said they are missing, or not all were read.
    Gone,
}

/// cochain's receipts ring, read for the watched pools' swaps.
pub struct Feed {
    path: String,
    ring: Reader,
    ino: u64,
    looked: Instant,
    manager: [u8; 20],
    v3: HashMap<[u8; 20], String>,
    v4: HashMap<[u8; 32], String>,
    /// Blocks being read: receipts read, and each pool's events so far.
    reading: BTreeMap<(u64, [u8; 32]), (u64, HashMap<String, PoolBlock>)>,
    /// Blocks whose receipts were all read and checked.
    whole: BTreeMap<(u64, [u8; 32]), HashMap<String, PoolBlock>>,
    /// Blocks said missing, or not all read when their receipts were done.
    gone: BTreeMap<(u64, [u8; 32]), ()>,
    /// The oldest block the ring held when it was entered: nothing older is there to be read.
    oldest: Option<u64>,
    /// Blocks up to this one were let go (whole or under way): not to be waited for.
    evicted: u64,
    sigs: Sigs,
}

struct Sigs {
    v3_swap: [u8; 32],
    v4_swap: [u8; 32],
    v3_flash: [u8; 32],
    v4_donate: [u8; 32],
    v3_set: [u8; 32],
    v4_set: [u8; 32],
}

/// Blocks kept, whole or under way.
const KEPT: usize = 2048;
/// Records read at one pump at the most (the reader's queue is seen to between).
const PUMP: usize = 20_000;

impl Feed {
    /// The ring at `path`, from the oldest record it holds.
    pub fn open(path: &str, manager: [u8; 20]) -> std::io::Result<Feed> {
        let mut ring = Reader::open(Path::new(path))?;
        ring.seek_oldest();
        let sig = |s: &str| keccak256(s.as_bytes());
        Ok(Feed {
            path: path.to_string(),
            ring,
            ino: crate::history::inode(path),
            looked: Instant::now(),
            manager,
            v3: HashMap::new(),
            v4: HashMap::new(),
            reading: BTreeMap::new(),
            whole: BTreeMap::new(),
            gone: BTreeMap::new(),
            oldest: None,
            evicted: 0,
            sigs: Sigs {
                v3_swap: sig("Swap(address,address,int256,int256,uint160,uint128,int24)"),
                v4_swap: sig("Swap(bytes32,address,int128,int128,uint160,uint128,int24,uint24)"),
                v3_flash: sig("Flash(address,address,uint256,uint256,uint256,uint256)"),
                v4_donate: sig("Donate(bytes32,address,uint256,uint256)"),
                v3_set: sig("SetFeeProtocol(uint8,uint8,uint8,uint8)"),
                v4_set: sig("ProtocolFeeUpdated(bytes32,uint24)"),
            },
        })
    }

    /// The pools to read the events of, all of them (those not named again are no longer read): a v3 pool by its
    /// address, a v4 pool by its id; each named by its key.
    pub fn watch_all<'a>(&mut self, pools: impl Iterator<Item = (&'a str, bool, [u8; 20], [u8; 32])>) {
        self.v3.clear();
        self.v4.clear();
        for (key, v4, holder, id) in pools {
            if v4 {
                self.v4.insert(id, key.to_string());
            } else {
                self.v3.insert(holder, key.to_string());
            }
        }
    }

    /// What the ring holds now, read (`PUMP` records at the most). A ring set aside for another at its path is left
    /// for the new one, read from its start.
    pub fn pump(&mut self) {
        if self.looked.elapsed() >= Duration::from_secs(5) {
            self.looked = Instant::now();
            let now = crate::history::inode(&self.path);
            if now != self.ino {
                if let Ok(mut r) = Reader::open(Path::new(&self.path)) {
                    r.seek_oldest();
                    (self.ring, self.ino) = (r, now);
                    // what was under way in the old one is not whole
                    let under_way: Vec<(u64, [u8; 32])> = self.reading.keys().copied().collect();
                    for k in under_way {
                        self.reading.remove(&k);
                        self.gone.insert(k, ());
                    }
                }
            }
        }
        for _ in 0..PUMP {
            // (what was read, owned: the ring is not borrowed while it is taken)
            let got = match self.ring.poll() {
                Poll::Empty => break,
                Poll::Lost(_) => None,
                Poll::Rec(r) => Some((r.kind == rec::EVENT_LINE).then(|| String::from_utf8_lossy(r.data).into_owned())),
            };
            match got {
                // the blocks under way lost records: not whole
                None => {
                    let under_way: Vec<(u64, [u8; 32])> = self.reading.keys().copied().collect();
                    for k in under_way {
                        self.reading.remove(&k);
                        self.gone.insert(k, ());
                    }
                }
                Some(Some(line)) => self.line(&line),
                Some(None) => {}
            }
        }
        while self.reading.len() > KEPT {
            if let Some((k, _)) = self.reading.pop_first() {
                self.evicted = self.evicted.max(k.0);
            }
        }
        while self.whole.len() > KEPT {
            if let Some((k, _)) = self.whole.pop_first() {
                self.evicted = self.evicted.max(k.0);
            }
        }
        while self.gone.len() > KEPT {
            if let Some((k, _)) = self.gone.pop_first() {
                self.evicted = self.evicted.max(k.0);
            }
        }
    }

    fn line(&mut self, line: &str) {
        let (Some(kind), Some(block)) = (member(line, "kind"), member(line, "block").and_then(|b| b.parse::<u64>().ok())) else { return };
        // (blocks a little before the first read may still be finished: cochain does not always finish them in turn)
        self.oldest.get_or_insert(block.saturating_sub(64));
        match kind.trim_matches('"') {
            "receipt" => {
                let hash = member(line, "block_hash").and_then(|h| unhex::<32>(h.trim_matches('"'))).unwrap_or([0; 32]);
                let entry = self.reading.entry((block, hash)).or_default();
                entry.0 += 1;
                let Some(logs) = member(line, "logs") else { return };
                let s = &self.sigs;
                for log in elements(logs) {
                    let (Some(addr), Some(topics), Some(data)) = (member(log, "address").and_then(|x| unhex::<20>(x.trim_matches('"'))), member(log, "topics"), member(log, "data").and_then(bytes_of)) else { continue };
                    let topics: Vec<[u8; 32]> = elements(topics).into_iter().filter_map(|t| unhex::<32>(t.trim_matches('"'))).collect();
                    let Some(t) = topics.first() else { continue };
                    let v4 = addr == self.manager;
                    let key = if v4 { topics.get(1).and_then(|id| self.v4.get(id)) } else { self.v3.get(&addr) };
                    let Some(key) = key else { continue };
                    let pb = entry.1.entry(key.clone()).or_default();
                    if (v4 && *t == s.v4_swap) || (!v4 && *t == s.v3_swap) {
                        if data.len() < if v4 { 192 } else { 160 } {
                            pb.bad = true;
                            continue;
                        }
                        let (Some(a0), Some(a1)) = (signed(&data[..32]), signed(&data[32..64])) else {
                            pb.bad = true;
                            continue;
                        };
                        let mut sqrt = [0u8; 20];
                        sqrt.copy_from_slice(&data[64 + 12..96]);
                        let fee = v4.then(|| u32::from_be_bytes(data[160 + 28..192].try_into().unwrap()));
                        pb.swaps.push(Swap { sqrt, fee, a0, a1 });
                    } else if (v4 && *t == s.v4_donate) || (!v4 && *t == s.v3_flash) {
                        // Donate: amount0, amount1; Flash: amount0, amount1, paid0, paid1 (the fees)
                        let at = if v4 { 0 } else { 64 };
                        let nonzero = |i: usize| data.get(i..i + 32).is_some_and(|w| w.iter().any(|b| *b != 0));
                        pb.paid = (pb.paid.0 || nonzero(at), pb.paid.1 || nonzero(at + 32));
                    } else if (v4 && *t == s.v4_set) || (!v4 && *t == s.v3_set) {
                        pb.fee_set = true;
                    }
                }
            }
            "receipts" => {
                // checked against the header, and every transaction's receipt read here
                let hash = member(line, "hash").and_then(|h| unhex::<32>(h.trim_matches('"'))).unwrap_or([0; 32]);
                let txs = member(line, "txs").and_then(|x| x.parse::<u64>().ok());
                let (read, pools) = self.reading.remove(&(block, hash)).unwrap_or_default();
                if member(line, "verified") == Some("true") && txs == Some(read) {
                    self.whole.insert((block, hash), pools);
                } else {
                    self.gone.insert((block, hash), ());
                }
            }
            "receipts_missing" => {
                let hash = member(line, "hash").and_then(|h| unhex::<32>(h.trim_matches('"'))).unwrap_or([0; 32]);
                self.reading.remove(&(block, hash));
                self.gone.insert((block, hash), ());
            }
            _ => {}
        }
    }

    /// What the ring says of a block (its events taken when it is whole).
    pub fn said(&mut self, block: u64, hash: [u8; 32]) -> Said {
        if let Some(s) = self.whole.remove(&(block, hash)) {
            return Said::Whole(s);
        }
        if self.gone.contains_key(&(block, hash)) || self.oldest.is_some_and(|o| block < o) || (self.evicted > 0 && block <= self.evicted) {
            return Said::Gone;
        }
        Said::Wait
    }
}

/// A signed 256-bit word that fits 128 bits (else none).
fn signed(w: &[u8]) -> Option<i128> {
    let v = i128::from_be_bytes(w.get(16..32)?.try_into().ok()?);
    let ext = if v < 0 { 0xff } else { 0 };
    w.get(..16)?.iter().all(|b| *b == ext).then_some(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use shard_base::ring::Writer;

    /// A signed number as a 256-bit word (hex, two's complement).
    fn word(v: i128) -> String {
        let fill = if v < 0 { "f" } else { "0" }.repeat(32);
        format!("{fill}{:032x}", v as u128)
    }

    fn publish(w: &mut Writer, s: &str) {
        w.publish(rec::EVENT_LINE, 0, 1, &[s.as_bytes()]).unwrap();
    }

    #[test]
    fn a_blocks_events_are_given_once_its_receipts_are_whole() {
        let dir = std::env::temp_dir().join(format!("evm-shard-swaps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("receipts.ring");
        let mut w = Writer::create(&path, 1 << 20).unwrap();
        let manager = [0x44; 20];
        let pool = [0x77; 20];
        let mut f = Feed::open(path.to_str().unwrap(), manager).unwrap();
        f.watch_all([("v3pool", false, pool, [0; 32]), ("v4pool", true, manager, [0x99; 32])].into_iter());
        let hx = |b: &[u8]| crate::hex::hex(b);
        let v3sig = hx(&keccak256(b"Swap(address,address,int256,int256,uint160,uint128,int24)"));
        let v4sig = hx(&keccak256(b"Swap(bytes32,address,int128,int128,uint160,uint128,int24,uint24)"));
        let flash = hx(&keccak256(b"Flash(address,address,uint256,uint256,uint256,uint256)"));
        let sqrt = format!("{:064x}", 1u128 << 96);
        let v3data = format!("0x{}{}{}{}{}", word(1000), word(-990), sqrt, word(5), word(0));
        // (the most a v4 amount can be: i128's least, paid in)
        let v4data = format!("0x{}{}{}{}{}{}", word(i128::MIN), word(499), sqrt, word(5), word(0), word(3000));
        let h = "0x".to_string() + &"ab".repeat(32);
        let v3log = |data: &str| format!("{{\"address\":\"0x{}\",\"topics\":[\"0x{v3sig}\"],\"data\":\"{data}\"}}", hx(&pool));
        // the first block named is about the oldest the ring holds: one much older is not there to be had
        publish(&mut w, &format!("{{\"kind\":\"receipt\",\"block\":1010,\"block_hash\":\"{h}\",\"logs\":[{}]}}", v3log(&v3data)));
        // (a flash loan of the v3 pool that paid its fee in token1 only)
        let flash_data = format!("0x{}{}{}{}", word(0), word(5_000), word(0), word(3));
        publish(&mut w, &format!("{{\"kind\":\"receipt\",\"block\":1010,\"block_hash\":\"{h}\",\"logs\":[{{\"address\":\"0x{}\",\"topics\":[\"0x{v4sig}\",\"0x{}\"],\"data\":\"{v4data}\"}},{{\"address\":\"0x{}\",\"topics\":[\"0x{flash}\"],\"data\":\"{flash_data}\"}}]}}", hx(&manager), "99".repeat(32), hx(&pool)));
        f.pump();
        let hb: [u8; 32] = [0xab; 32];
        assert_eq!(f.said(1010, hb), Said::Wait, "not said whole yet");
        assert_eq!((f.said(1009, hb), f.said(900, hb)), (Said::Wait, Said::Gone), "a little older may come yet; much older is not in the ring");
        publish(&mut w, &format!("{{\"kind\":\"receipts\",\"block\":1010,\"hash\":\"{h}\",\"txs\":2,\"verified\":true}}"));
        f.pump();
        let Said::Whole(s) = f.said(1010, hb) else { panic!("whole") };
        let (v3, v4) = (&s["v3pool"], &s["v4pool"]);
        assert_eq!((v3.swaps.len(), v3.swaps[0].a0, v3.swaps[0].a1, v3.swaps[0].fee, v3.paid), (1, 1000, -990, None, (false, true)));
        assert_eq!((v4.swaps[0].a1, v4.swaps[0].fee, v4.paid), (499, Some(3000), (false, false)));
        assert_eq!(v3.swaps[0].amounts_in(false), (1000.0, 0.0));
        assert_eq!(v4.swaps[0].amounts_in(true), (i128::MIN.unsigned_abs() as f64, 0.0));
        assert_eq!((v3.swaps[0].zero_for_one(false), v4.swaps[0].zero_for_one(true)), (Some(true), Some(true)));
        assert_eq!(f.said(1010, hb), Said::Wait, "given once");
        // a block whose receipts were not all read: gone; one finished out of turn (12 before 11): whole all the same
        publish(&mut w, &format!("{{\"kind\":\"receipt\",\"block\":1012,\"block_hash\":\"{h}\",\"logs\":[]}}"));
        publish(&mut w, &format!("{{\"kind\":\"receipts\",\"block\":1012,\"hash\":\"{h}\",\"txs\":3,\"verified\":true}}"));
        publish(&mut w, &format!("{{\"kind\":\"receipt\",\"block\":1011,\"block_hash\":\"{h}\",\"logs\":[{}]}}", v3log(&format!("0x{}{}{}{}{}", "7f".repeat(32), word(-1), sqrt, word(5), word(0)))));
        publish(&mut w, &format!("{{\"kind\":\"receipts\",\"block\":1011,\"hash\":\"{h}\",\"txs\":1,\"verified\":true}}"));
        f.pump();
        assert_eq!(f.said(1012, hb), Said::Gone);
        // (an amount past 128 bits: the pool's events not to be taken)
        let Said::Whole(s) = f.said(1011, hb) else { panic!("whole, out of turn") };
        assert!(s["v3pool"].bad && s["v3pool"].swaps.is_empty());
        // pools named anew: those not named are no longer read
        f.watch_all([("v4pool", true, manager, [0x99; 32])].into_iter());
        publish(&mut w, &format!("{{\"kind\":\"receipt\",\"block\":1013,\"block_hash\":\"{h}\",\"logs\":[{}]}}", v3log(&v3data)));
        publish(&mut w, &format!("{{\"kind\":\"receipts\",\"block\":1013,\"hash\":\"{h}\",\"txs\":1,\"verified\":true}}"));
        f.pump();
        let Said::Whole(s) = f.said(1013, hb) else { panic!("whole") };
        assert!(s.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
