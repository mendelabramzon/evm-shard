//! Heads from the consensus layer: the beacon blocks cochain's listener hears gossiped (its `beacon` ring, raw), read
//! for what each says of the execution block it carries -- its number, its hash, the root of the state after it.
//!
//! This is where a state root should come from. The peer that serves the state is then asked only for proofs
//! against a root it did not choose: to pass a wrong value it would have to break a hash, and to pass a wrong root
//! it is not asked. What is read is what the consensus network's peers pass around, heard from two dozen of them.
//!
//! Whether the block is signed by the validator whose turn it was, and of the time it was heard at, is asked where somebody can tell
//! ([`Heads::judge`]: `run --attest`): one that is not is as if it had not been heard. That takes some milliseconds of work, and the block's way is not
//! made longer by them: it is found out while the nodes are asked for the block ([`Heads::beside`]), which have to run it
//! first. Only where false blocks were heard of late is it looked at first, and nobody asked after one that is false. (The sync
//! committee's votes, which come some seconds later, are not waited for: [`crate::attest`] counts them.)
//!
//! A block reaches the gossip a second or two into its slot, before execution nodes have run it: a node asked for a
//! proof against its state root answers "not held" for the first moments.
//!
//! Both layouts are read. Before Glamsterdam the execution payload is inside the block's body ([`read`]). After it
//! (Gloas) the block carries only a builder's bid -- the hash of the execution block and its parent -- and the
//! payload travels apart, in an envelope on the `execution_payload` topic (code 10 on the ring), which carries the
//! block whole with its access list ([`crate::gloas`]).

use crate::attest::{Judge, Took};
use crate::hex::short;
use shard_base::rec;
use shard_base::ring::{Poll, Reader};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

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
    /// Who tells whether a block is by the validator whose turn it was, if anybody does; and what came of it.
    pub judge: Option<Judge>,
    pub judged: Judged,
    /// The block given last, if it was given before it was looked at whose it is.
    open: Option<Gossiped>,
    /// When the ring was opened (ns): what it held then is read, and not counted.
    opened: u64,
}

/// A gossiped block whose signature is looked at: its bytes; its slot, and the hash of its execution block; when it was heard (ns).
struct Gossiped {
    ssz: Vec<u8>,
    slot: u64,
    hash: [u8; 32],
    at: u64,
}

/// Whose the blocks were that were gossiped, where that is asked.
#[derive(Default)]
pub struct Judged {
    /// By the validator whose turn it was; not by that one: such a block is not given; not known whose turn it was: given as if nobody
    /// had asked.
    pub signed: u64,
    pub refused: u64,
    pub unknown: u64,
    /// How long it took to know it of those that are signed; and how long they had to wait for it.
    took: Took,
    waited: Took,
    /// When the last one was refused; and the time (in slots' lengths) of the last one that was said.
    lied: Option<Instant>,
    said: u64,
}

impl Judged {
    /// Whether to say that a block heard at this time (ns) was refused: once in a slot's length, however many there are, and whatever
    /// slots they name.
    fn news(&mut self, at: u64) -> bool {
        std::mem::replace(&mut self.said, at / shard_beacon::SLOT_NS) != at / shard_beacon::SLOT_NS
    }

    /// As the status has it.
    pub fn say(&self) -> String {
        format!("{{\"signed\":{},\"refused\":{},\"not_known\":{},\"check_ms\":{},\"waited_ms\":{}}}", self.signed, self.refused, self.unknown, self.took.say(), self.waited.say())
    }
}

/// Bids remembered, and envelopes kept waiting for theirs.
const BIDS_KEPT: usize = 64;
const EARLY_KEPT: usize = 8;
/// Envelopes heard within this long: they come (ns).
const PAYLOADS_COME_NS: u64 = 120_000_000_000;
/// How long false blocks are read one after the other before whoever asked for the next one is answered (a check is some
/// milliseconds of work, and anybody can send any number of them): it has other things to look at.
const PATIENCE: Duration = Duration::from_millis(250);
/// For so long after a false block every one is looked at before it is given. So it is, too, while nothing was heard for so long
/// (ns) that the gossip may count as silent: a block that ends the silence has to be a true one.
const WARY: Duration = Duration::from_secs(3600);
const SILENT_NS: u64 = 30_000_000_000;

impl Heads {
    /// The ring at `path`, from the oldest record it still holds. `net`: only that network's blocks.
    pub fn open(path: &str, net: Option<u64>) -> std::io::Result<Heads> {
        let mut ring = Reader::open(Path::new(path))?;
        ring.seek_oldest();
        let now = shard_base::now_ns();
        Ok(Heads { ring, net, lost: 0, last: now, payloads: None, bids: Default::default(), early: Default::default(), judge: None, judged: Judged::default(), open: None, opened: now })
    }

    /// Whether a block may be given: any but one that is proved to be not by the validator whose turn it was. `waits`: whether
    /// anything waits for that meanwhile.
    fn stands(&mut self, b: &Gossiped, waits: bool) -> bool {
        let t = Instant::now();
        let is = self.judge.as_ref().map(|judge| judge(&b.ssz, b.at));
        let took = t.elapsed();
        self.settle(b, is, took, if waits { took } else { Duration::ZERO })
    }

    /// What was found out of a block, written down: `is` as the judge says it (`None`: there is no judge), after how long, and how
    /// long the block waited for it. Whether it stands.
    fn settle(&mut self, b: &Gossiped, is: Option<Option<bool>>, took: Duration, waited: Duration) -> bool {
        let j = &mut self.judged;
        match is {
            None => {}
            Some(Some(true)) => {
                j.took.note(took);
                j.waited.note(waited);
                if j.signed == 0 {
                    println!("slot {}: signed by the validator whose turn it was. A gossiped block that is not is not followed, from now on", b.slot);
                }
                j.signed += 1;
            }
            Some(Some(false)) => {
                j.refused += 1;
                j.lied = Some(Instant::now());
                if j.news(b.at) {
                    println!("slot {}: a gossiped block ({}) is not signed by the validator whose turn it was, or not of the time it came at: not followed", b.slot, short(&b.hash));
                }
                return false;
            }
            Some(None) => j.unknown += (b.at >= self.opened) as u64,
        }
        self.last = self.last.max(b.at);
        true
    }

    /// Something done for the block given last (a node asked whether it has it), and meanwhile, where that is open still, looked at whose
    /// it is. `None`: it is not by the validator whose turn it was. What is done is told so as soon as it is known, by the flag: it need not
    /// go on.
    pub fn beside<T>(&mut self, what: impl FnOnce(&AtomicBool) -> T) -> Option<T> {
        let not = AtomicBool::new(false);
        let (Some(b), Some(judge)) = (self.open.take(), &self.judge) else { return Some(what(&not)) };
        let (done, (is, took), waited) = std::thread::scope(|s| {
            let look = std::thread::Builder::new().name("whose".into()).spawn_scoped(s, || {
                let t = Instant::now();
                let is = judge(&b.ssz, b.at);
                not.store(is == Some(false), Relaxed);
                (is, t.elapsed())
            });
            let done = what(&not);
            let t = Instant::now();
            // (no thread to be had: it is not known whose it is)
            (done, look.ok().and_then(|l| l.join().ok()).unwrap_or((None, Duration::ZERO)), t.elapsed())
        });
        self.settle(&b, Some(is), took, waited).then_some(done)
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
    /// for its block was heard (before it, or a little after: then it is given in the bid's place). A block that is refused
    /// is as if it had not been heard: no sign of life, and no envelope is taken for its bid.
    ///
    /// A block of before the fork is given before it is known whose it is, if all is calm: whoever goes on with it does so
    /// [`Heads::beside`] that. (A bid's block comes a second later than the bid: there is time to look first.)
    pub fn next(&mut self) -> Option<Heard> {
        let (t, refused) = (Instant::now(), self.judged.refused);
        // (the last one was not gone on with: whose it was does not matter)
        self.open = None;
        loop {
            if self.judged.refused > refused && t.elapsed() > PATIENCE {
                return None;
            }
            match self.ring.poll() {
                Poll::Empty => return None,
                Poll::Lost(n) => self.lost += n,
                Poll::Rec(r) => {
                    if r.kind != rec::GOSSIP {
                        continue;
                    }
                    let at = r.ts_ns;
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
                            self.last = self.last.max(at);
                            self.payloads = Some(self.payloads.unwrap_or(0).max(at));
                            return Some(Heard::Payload(Box::new(e), at));
                        }
                        self.early.push_back((e, at));
                        while self.early.len() > EARLY_KEPT {
                            self.early.pop_front();
                        }
                        continue;
                    }
                    if let Some(b) = crate::gloas::bid_of(&ssz) {
                        let fits = |e: &crate::gloas::Envelope| e.hash == b.block_hash && crate::chain::read(&e.header).is_some_and(|h| h.parent == b.parent_block_hash);
                        let waits = self.early.iter().position(|(e, _)| fits(e));
                        if !self.stands(&Gossiped { ssz, slot: b.slot, hash: b.block_hash, at }, waits.is_some()) {
                            continue;
                        }
                        self.bids.push_back((b.block_hash, b.parent_block_hash));
                        while self.bids.len() > BIDS_KEPT {
                            self.bids.pop_front();
                        }
                        if let Some(k) = waits {
                            let (e, ts) = self.early.remove(k).unwrap();
                            self.payloads = Some(self.payloads.unwrap_or(0).max(ts));
                            return Some(Heard::Payload(Box::new(e), ts));
                        }
                        return Some(Heard::Bid(b, at));
                    }
                    if let Some(seen) = read(&ssz, at) {
                        let b = Gossiped { ssz, slot: seen.slot, hash: seen.hash, at };
                        let calm = self.judged.lied.is_none_or(|t| t.elapsed() > WARY) && self.silent_ns() < SILENT_NS;
                        if self.judge.is_some() && calm {
                            self.open = Some(b);
                        } else if !self.stands(&b, true) {
                            continue;
                        }
                        return Some(Heard::Block(seen));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::Seen;

    /// A signed beacon block of before Glamsterdam that says this of its execution block, with a signature of nothing but this byte.
    pub fn block_of(s: &Seen, signature: u8) -> Vec<u8> {
        // the payload: 528 bytes of fixed fields (its extra data, transactions and withdrawals empty, after them)
        let mut p = vec![0u8; 528];
        p[..32].copy_from_slice(&s.parent);
        p[52..84].copy_from_slice(&s.state_root);
        p[404..412].copy_from_slice(&s.number.to_le_bytes());
        p[428..436].copy_from_slice(&s.time.to_le_bytes());
        p[472..504].copy_from_slice(&s.hash);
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
        m[..8].copy_from_slice(&s.slot.to_le_bytes());
        m[80..84].copy_from_slice(&84u32.to_le_bytes());
        m.extend_from_slice(&body);
        let mut ssz = vec![signature; 100];
        ssz[..4].copy_from_slice(&100u32.to_le_bytes());
        ssz.extend_from_slice(&m);
        ssz
    }
}

#[cfg(test)]
mod tests {
    use super::testing::block_of;
    use super::*;
    use shard_base::ring::Writer;

    #[test]
    fn a_gossiped_block_says_its_execution_blocks_number_hash_and_state_root() {
        let says = Seen { slot: 13_000_000, number: 26_642_811, hash: [0xcc; 32], parent: [0xaa; 32], state_root: [0xbb; 32], time: 1_797_423_000, heard_ns: 77 };
        let ssz = block_of(&says, 0);
        assert_eq!(read(&ssz, 77), Some(says));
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

    /// A listener's ring, and it read by one who can tell whose a block is: by its signature's first byte, 1 is its proposer's, 2 is
    /// not, of another it is not known.
    fn judged(name: &str, before: &[(u16, &[u8], u64)]) -> (impl FnMut(u16, &[u8], u64), Heads) {
        let file = std::env::temp_dir().join(format!("evm-shard-heads-{name}-{}", std::process::id()));
        let mut w = Writer::create(&file, 1 << 20).unwrap();
        let mut put = move |topic: u16, ssz: &[u8], at: u64| w.publish(rec::GOSSIP, 0, at, &[&rec::gossip_head(1, topic, rec::ENC_PLAIN, 0), ssz]).map(|_| ()).unwrap();
        before.iter().for_each(|(topic, ssz, at)| put(*topic, ssz, *at));
        let mut h = Heads::open(&file.to_string_lossy(), Some(1)).unwrap();
        h.judge = Some(Box::new(|ssz, at| Some(ssz[4]).filter(|b| at > 0 && matches!(b, 1 | 2)).map(|b| b == 1)));
        std::fs::remove_file(&file).unwrap();
        (put, h)
    }

    #[test]
    fn a_block_that_is_not_its_proposers_is_as_if_it_had_not_been_heard() {
        let says = |n: u64| Seen { slot: 13_000_000 + n, number: 26_642_811 + n, hash: [n as u8; 32], parent: [0xaa; 32], state_root: [0xbb; 32], time: 1_797_423_000, heard_ns: 0 };
        let now = shard_base::now_ns();
        let (mut put, mut h) = judged("false", &[(1, &block_of(&says(0), 0), now - 1_000_000_000)]);
        let number = |h: Option<Heard>| h.map(|h| h.seen().unwrap().number - 26_642_811);
        // what the ring held when it was opened, of which nothing is known: given, and not counted
        assert_eq!((number(h.next()), h.beside(|_| 7), h.judged.unknown), (Some(0), Some(7), 0));
        // while all is calm a block is given at once, and a false one found out beside what is done for it: no sign of life
        let last = h.last;
        put(1, &block_of(&says(1), 2), now + 5_000_000_000);
        assert_eq!((number(h.next()), h.judged.refused), (Some(1), 0));
        let ended = |not: &AtomicBool| {
            let t = Instant::now();
            while !not.load(Relaxed) && t.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(1));
            }
            t.elapsed() < Duration::from_secs(10)
        };
        let mut told = false;
        assert!(h.beside(|not| told = ended(not)).is_none() && told && h.last == last && h.judged.refused == 1);
        // from then on none is given that is false
        put(1, &block_of(&Seen { hash: [0xee; 32], ..says(1) }, 2), now + 5_000_000_000);
        assert!(h.next().is_none() && h.last == last);
        assert_eq!(h.judged.refused, 2);
        // (one line is said for them in a slot's length; they may name another slot each)
        let at = now / shard_beacon::SLOT_NS * shard_beacon::SLOT_NS + 24_000_000_000;
        assert_eq!([at, at + 1, at + 11_999_999_999, at + 12_000_000_000, at + 12_000_000_001].map(|t| h.judged.news(t)), [true, false, false, true, false]);
        // the proposer's own, right behind two more of them; and one of which it is not known, as if nobody had asked
        put(1, &block_of(&says(1), 2), now + 5_000_000_000);
        put(1, &block_of(&says(1), 1), now + 6_000_000_000);
        put(1, &block_of(&says(2), 0), now + 7_000_000_000);
        assert_eq!((number(h.next()), h.last), (Some(1), now + 6_000_000_000));
        assert_eq!((number(h.next()), h.last), (Some(2), now + 7_000_000_000));
        assert!(h.next().is_none() && h.beside(|_| ()).is_some());
        let said = h.judged.say();
        assert!(said.starts_with("{\"signed\":1,\"refused\":3,\"not_known\":1,\"check_ms\":{\"p50\":0.") && said.ends_with("}}") && said.contains("\"waited_ms\":{"), "{said}");
        // an hour later all is calm again: given at once, and signed when that is known; one that nobody goes on with is not looked at
        h.judged.lied = Instant::now().checked_sub(WARY + Duration::from_secs(1));
        if h.judged.lied.is_some() {
            put(1, &block_of(&says(3), 1), now + 8_000_000_000);
            put(1, &block_of(&says(4), 1), now + 9_000_000_000);
            assert_eq!((number(h.next()), number(h.next()), h.judged.signed, h.last), (Some(3), Some(4), 1, now + 7_000_000_000));
            assert_eq!((h.beside(|not| not.load(Relaxed)), h.judged.signed, h.last), (Some(false), 2, now + 9_000_000_000));
        }
        // a block that ends a silence is looked at before it is given
        h.judged.lied = None;
        h.last = now - 40_000_000_000;
        put(1, &block_of(&says(5), 2), now + 10_000_000_000);
        put(1, &block_of(&says(5), 1), now + 11_000_000_000);
        assert_eq!((number(h.next()), h.judged.refused, h.last), (Some(5), 4, now + 11_000_000_000));
        // where nobody is asked every block is given
        h.judge = None;
        put(1, &block_of(&says(6), 2), now + 12_000_000_000);
        assert_eq!((number(h.next()), h.judged.refused, h.last), (Some(6), 4, now + 12_000_000_000));
    }

    /// After Glamsterdam: what a false block bids for is no sign that its builder's envelope is the chain's. The last block before the fork
    /// is looked at beside what is done for it, a bid before it is given; each once.
    #[test]
    fn the_bid_of_a_block_that_is_not_its_proposers_brings_no_envelope() {
        let (block, envelope) = (&include_bytes!("../tests/gloas/hoodi-4606534-block.ssz")[..], &include_bytes!("../tests/gloas/hoodi-4606534-envelope.ssz")[..]);
        let signed = |by: u8| [&block[..4], &[by], &block[5..]].concat();
        let now = shard_base::now_ns();
        let (mut put, mut h) = judged("bid", &[]);
        put(1, &block_of(&Seen { slot: 4_606_533, number: 4_229_473, hash: [5; 32], parent: [4; 32], state_root: [3; 32], time: 1_797_491_796, heard_ns: 0 }, 1), now);
        assert!(matches!(h.next(), Some(Heard::Block(s)) if s.number == 4_229_473) && h.judged.signed == 0);
        assert!(h.beside(|_| ()).is_some() && h.judged.signed == 1);
        put(1, &signed(2), now);
        put(TOPIC_PAYLOAD, envelope, now);
        assert!(h.next().is_none() && !h.payloads_come() && h.bids.is_empty());
        // the proposer's own block, for the same: the envelope that was there before it is given in its place
        put(1, &signed(1), now);
        assert!(matches!(h.next(), Some(Heard::Payload(e, _)) if e.slot == 4_606_534) && h.payloads_come());
        assert!(h.beside(|_| ()).is_some());
        assert_eq!((h.judged.signed, h.judged.refused), (2, 1));
    }
}
