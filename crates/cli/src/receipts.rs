//! What the transactions of a chain's newest blocks logged, from nodes of its execution network.
//!
//! A block is signed with the root of its receipts and the bloom of its logs ([`crate::payload`]). The bloom says at once, and
//! for nothing, of most contracts that they logged nothing in the block. Where it does not, the receipts say what was logged,
//! and by which transaction. The chain's own nodes hand them out to strangers, as soon as they have run the block: a few of
//! them are held, found by the network's own discovery, and the soonest are asked, for those blocks alone that somebody wants
//! ([`Receipts::want`]). What one says is held to the root that was signed. A node can be late, or say nothing, and another is
//! asked; one that says something else than what is true is left at once.
//!
//! The same nodes have the blocks that the gossip did not bring: the block after one was signed, and says the hash of the one it
//! follows, and what hashes to that is as good as signed.

use crate::chain;
use crate::crew::{Crew, Session};
use crate::gloas::ordered_root;
use crate::gossip::Nodes;
use crate::heads::{Heads, Said};
use crate::part::Word;
use shard_base::header::Header;
use shard_base::keccak::keccak256;
use shard_net::peer::Start;
use shard_net::{receipts, Fail, Peer};
use shard_opp2p::discv5::{self, Entries, Record};
use shard_p2p::nodes::{from_enode, Node};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::channel;
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

/// A chain whose execution nodes can be found and asked.
pub struct Net {
    pub chain: u64,
    /// The six bytes that name their discovery, and the nodes it begins from, each at either of these ports.
    dht: [u8; 6],
    boot: [&'static str; 5],
    ports: [u16; 2],
    /// The fork the chain is at (its fork id, 2026-12-22): a node whose record says another is mostly not at the chain's head.
    fork: [u8; 4],
}

const NETS: [Net; 1] = [Net {
    chain: 8453,
    dht: *b"basev0",
    boot: [
        "enode://87a32fd13bd596b2ffca97020e31aef4ddcc1bbd4b95bb633d16c1329f654f34049ed240a36b449fda5e5225d70fe40bc667f53c304b71f8e68fc9d448690b51@3.231.138.188",
        "enode://ca21ea8f176adb2e229ce2d700830c844af0ea941a1d8152a9513b966fe525e809c3a6c73a2c18a12b74ed6ec4380edf91662778fe0b79f6a591236e49e176f9@184.72.129.189",
        "enode://acf4507a211ba7c1e52cdf4eef62cdc3c32e7c9c47998954f7ba024026f9a6b2150cd3f0b734d9c78e507ab70d59ba61dfe5c45e1078c7ad0775fb251d7735a2@3.220.145.177",
        "enode://8a5a5006159bf079d06a04e5eceab2a1ce6e0f721875b2a9c96905336219dbe14203d38f70f3754686a6324f786c2f9852d8c0dd3adac2d080f4db35efc678c5@3.231.11.52",
        "enode://cdadbe835308ad3557f9a1de8db411da1a260a98f8421d62da90e71da66e55e98aaa8e90aa7ce01b408a54e4bd2253d701218081ded3dbe5efbbc7b41d7cef79@54.198.153.150",
    ],
    ports: [30301, 9200],
    fork: [0x16, 0x9d, 0x85, 0xa3],
}];

pub fn net_of(chain: u64) -> Option<&'static Net> {
    NETS.iter().find(|n| n.chain == chain)
}

/// Sessions held at once, and how many are asked for one block (every `ALL`th block of all of them, so that it is known who has a
/// block the soonest).
const WANT: usize = 5;
const TWO: usize = 2;
const ALL: u64 = 16;
/// Whoever has not the block yet is asked again after this, and each time a little later, until so long after the block was
/// heard. And where those that were asked have not given it by then, the others are asked as well.
const AGAIN: Duration = Duration::from_millis(10);
const PATIENCE: Duration = Duration::from_millis(2500);
const OTHERS: Duration = Duration::from_millis(300);
/// One question's time.
const ANSWER: Duration = Duration::from_millis(1500);
/// Blocks whose receipts are kept (some 20 KB each on Base), and for how long: somewhat longer than the blocks themselves are
/// remembered by their number ([`crate::heads`]: 1,024 of them, some 205 s there).
const KEPT: (usize, Duration) = (256, Duration::from_secs(240));
/// And all of them together have no more bytes than these: past that the oldest are let go. (They have some 5 MB. But whoever pays for the gas
/// makes a block log four million noughts, and the next one too.)
const ROOM: usize = 48 << 20;
/// One that nobody gave in that time is asked for again when so much more has gone by: somebody may ask what was logged in it. (Where a view stands behind
/// it, it is not left for so long: [`Receipts::needs`].) Then all sessions are asked, and each of them once: whoever has the block at all has it by then, and one that
/// has it not is free for newer ones at once.
const MORE: [Duration; 3] = [Duration::from_secs(5), Duration::from_secs(20), Duration::from_secs(60)];
/// So many more blocks have to come with their receipts than without before it is relied on that somebody gives them; and so many more without them before it
/// is not any more.
const ROW: u32 = 5;
/// How often a block that did not come is asked for, each time of another: after so long, and each time after twice as long. Who makes
/// the views waits for it no longer than that; but until it is here all that is held is asked for with each of them, and the block
/// before it, if that did not come either, is not even known by its hash. So it is asked for as often again as receipts are ([`MORE`]).
const TRIES: usize = 5;
const LOST: Duration = Duration::from_millis(100);
/// How often it is looked whether one did not come.
const LOOK: Duration = Duration::from_millis(20);
/// Nodes dialled at once. A session counts once it has lasted so long: one that is full says so in its first moments.
const DIALS: usize = 6;
const SETTLE: Duration = Duration::from_millis(500);
/// A node that names a head so many blocks behind the newest is not one that has a block soon.
const BEHIND: u64 = 300;
/// A session is let go for another if it has blocks so many times later than the soonest, and so many ms; one at a time.
const LATER: (f64, f64) = (2.0, 60.0);
const LET_GO: Duration = Duration::from_secs(60);
/// A node whose session ended rests for so long, longer each time that it did not hold.
const REST: Duration = Duration::from_secs(300);
const HELD: Duration = Duration::from_secs(120);
/// While there is no session at all none rests for longer than a tenth of the time since there was one, within these. (Nodes that
/// do not want this one have not to be called each half a minute for ever. The gossip does the same: [`crate::gossip`].)
const HURRY: (Duration, Duration) = (Duration::from_secs(30), Duration::from_secs(900));
/// No block was heard for so long: then there is nothing to ask for, and nobody is called sooner or looked for because of it.
const SILENT: Duration = Duration::from_secs(60);
/// The discovery is walked again after the first of these while sessions lack, and twice as late each time that it finds hardly anybody
/// new (fewer than so many), up to the second; where none lack, after the second.
const WALKS: (Duration, Duration) = (Duration::from_secs(60), Duration::from_secs(1800));
const FRESH: usize = 10;
/// The largest message that a node may send here: a block of Base has 18 KB in the mean, its receipts 20, and none of either was seen
/// that has 700. (Of what is larger the views ask the far sides, as they do where nobody gives it.)
const LARGEST: usize = 4 << 20;
/// What it may send that nobody asked for: bytes at once, and as many more in each second. (They tell each other of transactions.)
const UNASKED: (u64, u64) = (8 << 20, 128 << 10);

/// A session that can be asked for receipts: with a node of the network, or a stand-in in a test.
pub trait Gives: Session {
    /// The receipts of a block that has so many transactions.
    fn receipts(&mut self, block: &Word, many: u64, wait: Duration) -> Result<Option<Vec<u8>>, Fail>;
    /// A block's header, which hashes to that, and what is said to be its body.
    fn block(&mut self, hash: &Word, wait: Duration) -> Result<Option<(Vec<u8>, Vec<u8>)>, Fail>;
    /// All the bytes that came; and those of messages that nobody asked for.
    fn came(&self) -> [u64; 2];
}

impl Gives for Peer {
    fn receipts(&mut self, block: &Word, many: u64, wait: Duration) -> Result<Option<Vec<u8>>, Fail> {
        Peer::receipts(self, block, many, wait)
    }
    fn block(&mut self, hash: &Word, wait: Duration) -> Result<Option<(Vec<u8>, Vec<u8>)>, Fail> {
        let Some(header) = self.headers(Start::Hash(*hash), 1, false, wait)?.into_iter().next() else { return Ok(None) };
        // (who says another one is not asked for a body, which may be large)
        if keccak256(&header) != *hash {
            return Err(Fail::Protocol("a header that is not the one asked for"));
        }
        Ok(self.body(hash, wait)?.map(|body| (header, body)))
    }
    fn came(&self) -> [u64; 2] {
        [self.received, self.unasked]
    }
}

/// How it is with a block's receipts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Got {
    /// They are the block's: as they travel, one after another.
    Here(Arc<Vec<u8>>),
    /// They are asked for.
    Waits,
    /// Nobody gave them, or nobody was asked.
    Not,
}

/// A block whose receipts are wanted: since it was heard, or since it was asked for again.
#[derive(Clone, Copy, Debug)]
struct Block {
    hash: Word,
    root: Word,
    /// How many transactions it has: so many receipts it has too.
    many: u64,
    heard: u64,
    /// How often it was asked for again: by itself, or because a view stands behind it.
    again: usize,
}

struct Asked {
    of: Block,
    /// When it was heard.
    at: u64,
    is: Got,
    /// Who was asked, and how many of them are at it.
    who: HashSet<u64>,
    open: usize,
    /// Somebody says that they are longer than is taken ([`LARGEST`]).
    long: bool,
    /// How often it was asked for again by itself ([`MORE`]).
    more: usize,
}

/// What came of the asking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Told {
    /// Blocks asked for, those that came, and those that nobody gave in time.
    pub asked: u64,
    pub came: u64,
    pub none: u64,
    /// Answers that were not the block's.
    pub not_so: u64,
    /// Bytes that came in the sessions, whatever they were.
    pub bytes: u64,
    pub sessions: usize,
    pub known: usize,
}

#[derive(Default)]
struct Inner {
    blocks: VecDeque<Asked>,
    told: Told,
    /// How long after it was heard each of the last blocks was here (ms); and each session's own, averaged, with its client.
    after: VecDeque<f64>,
    sides: HashMap<u64, Side>,
    /// How many more blocks' receipts came than did not, of the last ones ([`ROW`]); and whether somebody gives them, by that.
    row: u32,
    gives: bool,
}

impl Inner {
    /// The receipts of one more block came in time; or nobody gave them.
    fn ends(&mut self, came: bool) {
        self.row = if came { (self.row + 1).min(ROW) } else { self.row.saturating_sub(1) };
        self.gives = self.row == ROW || self.gives && self.row > 0;
    }
}

#[derive(Clone, Debug)]
struct Side {
    client: String,
    after: Option<f64>,
    since: Instant,
    /// How often in a row it had nothing in the time there was.
    dry: u32,
    /// What came of it until it was last asked.
    came: [u64; 2],
}

/// Who is told of a block's receipts as soon as they are here.
type Hears = Box<dyn Fn(&Word, &[u8]) + Send + Sync>;

/// The receipts of the newest blocks, as far as somebody wanted them.
#[derive(Default)]
pub struct Receipts {
    inner: Mutex<Inner>,
    /// Lists are held to their roots one after another: one of the smallest logs, as many as go into it, takes ten times its size for that.
    check: Mutex<()>,
    news: Condvar,
    hears: OnceLock<Hears>,
}

/// Whether these are the receipts of the block with this root.
pub fn are(list: &[u8], root: &Word) -> bool {
    let of = |r: Vec<receipts::Receipt>| ordered_root(r.iter().map(|r| r.hashed()).collect::<Vec<_>>().iter().map(|b| &b[..]));
    receipts::read(list).and_then(of) == Some(*root)
}

impl Receipts {
    /// `f` is told of each block's receipts as they come, before anybody else.
    pub fn tell(&self, f: Hears) {
        let _ = self.hears.set(f);
    }

    /// Somebody wants the receipts of this block, which has so many transactions: they are asked for, once.
    pub fn want(&self, hash: Word, root: Word, many: u64, heard: u64) {
        let mut g = self.inner.lock().unwrap();
        if g.blocks.iter().any(|b| b.of.hash == hash) {
            return;
        }
        g.told.asked += 1;
        g.blocks.push_back(Asked { of: Block { hash, root, many, heard, again: 0 }, at: heard, is: Got::Waits, who: HashSet::new(), open: 0, long: false, more: 0 });
        while g.blocks.len() > KEPT.0 || g.blocks.front().is_some_and(|b| heard.saturating_sub(b.at) > KEPT.1.as_nanos() as u64) {
            g.blocks.pop_front();
        }
        drop(g);
        self.news.notify_all();
    }

    pub fn of(&self, hash: &Word) -> Got {
        self.inner.lock().unwrap().blocks.iter().rev().find(|b| b.of.hash == *hash).map_or(Got::Not, |b| b.is.clone())
    }

    /// How long after it was heard a block's receipts are here, half of the time (ms); None: nobody is there to ask.
    pub fn usual(&self) -> Option<f64> {
        let g = self.inner.lock().unwrap();
        let mut a: Vec<f64> = g.after.iter().rev().take(50).copied().collect();
        a.sort_unstable_by(f64::total_cmp);
        (g.told.sessions > 0).then(|| a.get(a.len() / 2).copied().unwrap_or(200.0))
    }

    /// Whether somebody gives them: those of nearly all blocks that they were asked for of late.
    pub fn gives(&self) -> bool {
        self.inner.lock().unwrap().gives
    }

    /// Whether they are asked for, for the first time, and may still come.
    pub fn waits(&self, hash: &Word) -> bool {
        self.inner.lock().unwrap().blocks.iter().rev().any(|b| b.of.hash == *hash && b.is == Got::Waits && b.of.again == 0)
    }

    /// A view stands behind this block: if nobody gave its receipts they are asked for `again`, at once. (Without them all that it may have touched has to be asked for,
    /// which can be thousands of slots.) Since when they are asked for; None: they are here, or nobody is asked, or they are longer than is taken; or, if not `again`,
    /// nobody gave them the first time.
    pub fn needs(&self, hash: &Word, again: bool) -> Option<u64> {
        let mut g = self.inner.lock().unwrap();
        let b = g.blocks.iter_mut().rev().find(|b| b.of.hash == *hash)?;
        if again && b.is == Got::Not && !b.long {
            // (what came of it is told already: this counts for none of that)
            (b.is, b.of.heard, b.of.again) = (Got::Waits, shard_base::now_ns(), b.of.again + 1);
            b.who.clear();
            self.news.notify_all();
        }
        (b.is == Got::Waits && (again || b.of.again == 0)).then_some(b.of.heard)
    }

    /// How it is with them as soon as they are not waited for any more, or else at `until`.
    pub fn wait(&self, hash: &Word, until: Instant) -> Got {
        let mut g = self.inner.lock().unwrap();
        loop {
            let is = g.blocks.iter().rev().find(|b| b.of.hash == *hash).map_or(Got::Not, |b| b.is.clone());
            let left = until.saturating_duration_since(Instant::now());
            if is != Got::Waits || left.is_zero() {
                return is;
            }
            g = self.news.wait_timeout(g, left).unwrap().0;
        }
    }

    pub fn told(&self) -> Told {
        self.inner.lock().unwrap().told
    }

    /// Receipts that somebody says are this block's: whether they are.
    fn came(&self, of: &Block, id: u64, list: Vec<u8>) -> bool {
        // (counted first: held to the root each is made to three hundred bytes at the least, and one of five bytes is one too)
        let so = receipts::count(&list) == Some(of.many) && {
            let _one = self.check.lock().unwrap_or_else(|e| e.into_inner());
            are(&list, &of.root)
        };
        let mut g = self.inner.lock().unwrap();
        g.told.not_so += !so as u64;
        if !so {
            return false;
        }
        let ms = shard_base::now_ns().saturating_sub(of.heard) as f64 / 1e6;
        if let Some(s) = g.sides.get_mut(&id) {
            s.dry = 0;
            // (how soon it has a block is seen by those that are asked for the first time)
            s.after = if of.again == 0 { Some(s.after.map_or(ms, |a| 0.9 * a + 0.1 * ms)) } else { s.after };
        }
        let waits = |g: &mut Inner| g.blocks.iter_mut().position(|b| b.of.hash == of.hash && b.is == Got::Waits);
        if waits(&mut g).is_none() {
            return true;
        }
        drop(g);
        if let Some(f) = self.hears.get() {
            f(&of.hash, &list);
        }
        let mut g = self.inner.lock().unwrap();
        // (two may give them at the same moment)
        if let Some(i) = waits(&mut g) {
            g.blocks[i].is = Got::Here(Arc::new(list));
            g.told.came += 1;
            let long = |b: &Asked| if let Got::Here(l) = &b.is { l.len() } else { 0 };
            let mut all: usize = g.blocks.iter().map(long).sum();
            // (what the pools logged in them was read, and is kept elsewhere: it is only the logs that somebody may ask for)
            for b in g.blocks.iter_mut().filter(|b| b.of.hash != of.hash && long(b) > 0) {
                if all <= ROOM {
                    break;
                }
                all -= long(b);
                (b.is, b.more) = (Got::Not, MORE.len());
            }
            if of.again == 0 {
                g.after.push_back(ms);
                g.ends(true);
            }
            if g.after.len() > 500 {
                g.after.pop_front();
            }
            drop(g);
            self.news.notify_all();
        }
        true
    }

    /// One that was asked is done with it.
    fn left(&self, hash: &Word) {
        let mut g = self.inner.lock().unwrap();
        if let Some(b) = g.blocks.iter_mut().find(|b| b.of.hash == *hash) {
            b.open -= 1;
        }
        drop(g);
        self.news.notify_all();
    }

    /// The next block to ask for, and those who were asked for it already: one that nobody was asked for yet; or one that those who
    /// were have not given for long. One whose time is over is said to be nobody's, and asked for again after a while.
    fn next(&self, all: usize, most: Duration) -> Option<(Block, HashSet<u64>)> {
        let mut g = self.inner.lock().unwrap();
        let until = Instant::now() + most;
        loop {
            let now = shard_base::now_ns();
            let (mut over, mut next) = (0, None);
            for b in g.blocks.iter_mut().filter(|b| !matches!(b.is, Got::Here(_))) {
                let old = Duration::from_nanos(now.saturating_sub(b.of.heard));
                if b.is == Got::Not {
                    if MORE.get(b.more).is_some_and(|t| old > *t) {
                        (b.is, b.of.heard, b.of.again, b.more) = (Got::Waits, now, b.of.again + 1, b.more + 1);
                        b.who.clear();
                    }
                } else if (old > PATIENCE || b.of.again > 0 && old > OTHERS && !b.who.is_empty()) && b.open == 0 {
                    (b.is, over) = (Got::Not, over + (b.of.again == 0) as u64);
                    // (they will be as long the next time)
                    b.more = if b.long { MORE.len() } else { b.more };
                } else if next.is_none() && old <= PATIENCE && (b.who.is_empty() || old > OTHERS && b.who.len() < all) {
                    next = Some((b.of, b.who.clone()));
                }
            }
            g.told.none += over;
            for _ in 0..over {
                g.ends(false);
            }
            if over > 0 {
                self.news.notify_all();
            }
            let left = until.saturating_duration_since(Instant::now());
            if next.is_some() || left.is_zero() {
                return next;
            }
            g = self.news.wait_timeout(g, left).unwrap().0;
        }
    }

    /// For the status.
    pub fn json(&self) -> String {
        let g = self.inner.lock().unwrap();
        let (t, mut a) = (g.told, g.after.iter().copied().collect::<Vec<_>>());
        a.sort_unstable_by(f64::total_cmp);
        let p = |q: f64| a.get(((a.len() as f64 - 1.0) * q).round().max(0.0) as usize).map_or("null".into(), |x| format!("{x:.0}"));
        let mut sides: Vec<&Side> = g.sides.values().collect();
        sides.sort_by(|a, b| a.after.unwrap_or(f64::MAX).total_cmp(&b.after.unwrap_or(f64::MAX)));
        let side = |s: &&Side| {
            let client = crate::rpc::text(&s.client.chars().take(60).collect::<String>());
            format!("{{\"client\":{client},\"after_ms\":{},\"for_s\":{},\"mb\":{:.2},\"unasked_mb\":{:.2}}}", s.after.map_or("null".into(), |a| format!("{a:.0}")), s.since.elapsed().as_secs(), s.came[0] as f64 / 1e6, s.came[1] as f64 / 1e6)
        };
        format!(
            "{{\"sessions\":{},\"known\":{},\"asked\":{},\"came\":{},\"none\":{},\"false\":{},\"mb\":{:.1},\"after_ms\":{{\"p50\":{},\"p90\":{},\"p99\":{}}},\"nodes\":[{}]}}",
            t.sessions,
            t.known,
            t.asked,
            t.came,
            t.none,
            t.not_so,
            t.bytes as f64 / 1e6,
            p(0.5),
            p(0.9),
            p(0.99),
            sides.iter().map(side).collect::<Vec<_>>().join(",")
        )
    }

    /// One session's turn at a block: asked until it has it, or somebody else gave it, or the time is over. Whether the session is
    /// still good.
    fn turn<S: Gives>(&self, s: &mut S, id: u64, of: &Block, own: bool) -> bool {
        let heard_ago = || Duration::from_nanos(shard_base::now_ns().saturating_sub(of.heard));
        // (its time was over before its turn came. Found on the running node, in a minute in which every block touched a pool and all of the machine had too much to do:
        // the sessions were asked for one old block after the other, and each block's receipts were here 23 s after it)
        if heard_ago() > PATIENCE {
            return true;
        }
        let mut again = AGAIN;
        let good = loop {
            if !own && self.of(&of.hash) != Got::Waits {
                break true;
            }
            match s.receipts(&of.hash, of.many, ANSWER) {
                Ok(Some(list)) => break self.came(of, id, list),
                Ok(None) if of.again > 0 => break true,
                Ok(None) if heard_ago() > PATIENCE => {
                    let mut g = self.inner.lock().unwrap();
                    let Some(x) = g.sides.get_mut(&id).filter(|_| of.again == 0) else { break true };
                    // (as late as the time there was, for all that is known)
                    let late = PATIENCE.as_secs_f64() * 1e3;
                    (x.after, x.dry) = (Some(x.after.map_or(late, |a| 0.9 * a + 0.1 * late)), x.dry + 1);
                    break x.dry < 3;
                }
                Ok(None) => {
                    if s.idle(again).is_err() {
                        break false;
                    }
                    again = again * 7 / 5;
                }
                Err(Fail::Timeout) => {
                    let mut g = self.inner.lock().unwrap();
                    let dry = g.sides.get_mut(&id).map_or(0, |x| {
                        x.dry += 1;
                        x.dry
                    });
                    break dry < 3;
                }
                // it says that they are longer than is taken: that is nothing against it, unless another gives them
                Err(Fail::Large) => {
                    if let Some(b) = self.inner.lock().unwrap().blocks.iter_mut().find(|b| b.of.hash == of.hash) {
                        b.long = true;
                    }
                    break loop {
                        match self.of(&of.hash) {
                            Got::Waits if heard_ago() < PATIENCE && s.idle(AGAIN).is_ok() => {}
                            Got::Waits if heard_ago() < PATIENCE => break false,
                            is => break !matches!(is, Got::Here(_)),
                        }
                    };
                }
                Err(_) => break false,
            }
        };
        self.counted(id, s.came());
        good
    }

    /// So much came in a session until now: what it was asked for, and what came between.
    fn counted(&self, id: u64, came: [u64; 2]) {
        let mut g = self.inner.lock().unwrap();
        if let Some(x) = g.sides.get_mut(&id) {
            let more = came[0] - x.came[0];
            x.came = came;
            g.told.bytes += more;
        }
    }
}

/// A block as the network's nodes gave it, if it is the one of this number and hash.
fn block(number: u64, hash: &Word, header: Vec<u8>, body: &[u8]) -> Option<Said> {
    let b = chain::read(&header).filter(|b| b.hash == *hash && b.number == number)?;
    // (nothing is copied before all of them are held to the root)
    let txs = receipts::transactions(body)?;
    let root = Header::read(&header)?.fields.get(4)?.bytes()? == ordered_root(txs.iter().copied())?;
    root.then(|| Said { number, hash: *hash, parent: Some(b.parent), state_root: Some(b.state_root), header: Some(Arc::new(header)), time: b.time, l1_block: 0, heard: shard_base::now_ns(), txs: txs.iter().map(|t| t.to_vec()).collect() })
}

/// How long after the last time a block that did not come is asked for once more that was asked for so many times. None: no more.
fn again(times: usize) -> Option<Duration> {
    match times {
        0 => Some(Duration::ZERO),
        1..TRIES => Some(LOST * (1 << (times - 1))),
        _ => MORE.get(times - TRIES).copied(),
    }
}

/// Whom to ask: the `TWO` that have a block the soonest, and whoever was not asked for any yet. (`all`: every one.)
fn choose(sides: &[(u64, Option<f64>)], all: bool) -> Vec<u64> {
    let mut known: Vec<&(u64, Option<f64>)> = sides.iter().filter(|s| s.1.is_some()).collect();
    known.sort_by(|a, b| a.1.unwrap().total_cmp(&b.1.unwrap()));
    let some = if all { known.len() } else { TWO };
    known.into_iter().take(some).chain(sides.iter().filter(|s| s.1.is_none())).map(|s| s.0).collect()
}

/// Which session has blocks so much later than the soonest that another is looked for in its place.
fn late(sides: &[(u64, Option<f64>)]) -> Option<u64> {
    let known = || sides.iter().filter_map(|s| Some((s.0, s.1?)));
    let first = known().map(|s| s.1).min_by(f64::total_cmp)?;
    known().max_by(|a, b| a.1.total_cmp(&b.1)).filter(|s| s.1 > LATER.0 * first && s.1 > first + LATER.1).map(|s| s.0)
}

/// Asks the sessions of `crew` for what `rec` is wanted to have, and for blocks that did not come, for as long as the process runs.
fn ask<S: Gives>(rec: &Arc<Receipts>, heads: &Arc<Heads>, crew: &Crew<S>, stop: &AtomicBool) {
    /// Says that one is done with a block, however that ended.
    struct Done(Arc<Receipts>, Word);
    impl Drop for Done {
        fn drop(&mut self) {
            self.0.left(&self.1);
        }
    }
    let (mut n, mut let_go) = (0u64, Instant::now());
    // blocks that did not come: how often each was asked for, and when the last time
    let mut lost: HashMap<Word, (usize, Instant)> = HashMap::new();
    while !stop.load(Relaxed) {
        let seen = crew.seen();
        let sides: Vec<(u64, Option<f64>)> = {
            let mut g = rec.inner.lock().unwrap();
            g.sides.retain(|id, _| seen.iter().any(|s| s.id == *id));
            for s in &seen {
                g.sides.entry(s.id).or_insert_with(|| Side { client: s.tag.client.clone(), after: None, since: Instant::now(), dry: 0, came: [0; 2] });
            }
            g.told.sessions = seen.len();
            g.sides.iter().map(|(id, s)| (*id, s.after)).collect()
        };
        if let_go.elapsed() > LET_GO && sides.len() >= WANT {
            let_go = Instant::now();
            if let Some(id) = late(&sides) {
                crew.hand(id, |_| false);
            }
        }
        let gone = heads.named();
        lost.retain(|h, _| gone.iter().any(|g| g.1 == *h));
        for (number, hash) in gone.into_iter().filter(|_| !sides.is_empty()) {
            let (times, last) = lost.entry(hash).or_insert((0, Instant::now()));
            if again(*times).is_none_or(|t| last.elapsed() < t) {
                continue;
            }
            // (each time another, the soonest first)
            let id = choose(&sides, true)[*times % sides.len()];
            (*times, *last) = (*times + 1, Instant::now());
            let (rec, heads) = (rec.clone(), heads.clone());
            crew.hand(id, move |s| {
                let got = s.block(&hash, ANSWER);
                rec.counted(id, s.came());
                match got {
                    Ok(Some((header, body))) => block(number, &hash, header, &body).map(|b| heads.say(b)).is_some(),
                    Ok(None) | Err(Fail::Timeout | Fail::Large) => true,
                    Err(_) => false,
                }
            });
        }
        let Some((of, who)) = rec.next(sides.len(), LOOK) else { continue };
        // (one that was asked for in vain before is asked of everybody at once; how soon each has a block is seen by those that are asked for the first time)
        let (all, own) = (!who.is_empty() || of.again > 0 || n % ALL == 0, of.again == 0);
        let whom: Vec<u64> = choose(&sides, all).into_iter().filter(|id| !who.contains(id)).collect();
        n += who.is_empty() as u64;
        if whom.is_empty() {
            // (no session: one may come while there is time)
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        if let Some(b) = rec.inner.lock().unwrap().blocks.iter_mut().find(|b| b.of.hash == of.hash) {
            b.who.extend(&whom);
            b.open += whom.len();
        }
        for id in whom {
            let done = Done(rec.clone(), of.hash);
            crew.hand(id, move |s| done.0.turn(s, id, &of, all && own));
        }
    }
}

/// What is known of the network's nodes: whom to dial next, and with whom there is a session.
#[derive(Default)]
struct Known {
    nodes: Nodes,
    with: Vec<(Record, u32, Weak<()>, Instant)>,
    /// When the crew last wanted a session.
    wanted: Option<Instant>,
    /// Since when there is none, though blocks are heard.
    alone: Option<Instant>,
}

impl Known {
    /// Those whose sessions ended rest. `heard`: there are blocks to ask for.
    fn tidy(&mut self, now: Instant, heard: bool) {
        let ended: Vec<_> = self.with.extract_if(.., |w| w.2.strong_count() == 0).collect();
        for (r, fails, _, since) in ended {
            let fails = if now - since > HELD { 0 } else { fails + 1 };
            self.nodes.over(r, now, REST * (1 << fails.min(5)), fails, false);
        }
        self.alone = if self.with.is_empty() && heard { self.alone.or(Some(now)) } else { None };
    }

    /// While there is no session: no node rests for longer than this.
    fn quiet(&self, now: Instant) -> Option<Duration> {
        self.alone.map(|t| (now.duration_since(t) / 10).clamp(HURRY.0, HURRY.1))
    }
}

/// How long after a walk of the discovery that found so many new nodes the next one is due while sessions lack, if this one was after `last`.
fn pause(last: Duration, fresh: usize) -> Duration {
    if fresh < FRESH { (last * 2).min(WALKS.1) } else { WALKS.0 }
}

/// Whether blocks are heard: only then there is something to ask for.
fn heard(heads: &Heads) -> bool {
    heads.newest().is_some_and(|b| shard_base::now_ns().saturating_sub(b.1) < SILENT.as_nanos() as u64)
}

/// Holds sessions with the network's nodes for as long as the process runs, and asks them for what is wanted.
pub fn listen(net: &'static Net, heads: Arc<Heads>, stop: &'static AtomicBool) -> std::io::Result<Arc<Receipts>> {
    let rec = Arc::new(Receipts::default());
    let boot: Vec<(SocketAddrV4, _)> = net.ports.iter().flat_map(|port| net.boot.iter().filter_map(move |e| from_enode(&format!("{e}:{port}")))).map(|n| (n.addr, n.key)).collect();
    let key = shard_p2p::ecies::new_key();
    let dht = discv5::Node::start_in(net.dht, key, SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0), Entries::default())?;
    let known = Arc::new(Mutex::new(Known::default()));
    {
        // the discovery: while sessions lack; of whatever fork, if those nodes of the one that is known bring nothing
        let (known, rec, heads) = (known.clone(), rec.clone(), heads.clone());
        std::thread::Builder::new().name("receipts-dht".into()).spawn(move || {
            let (mut came, mut since, mut wait) = (0, Instant::now(), WALKS.0);
            while !stop.load(Relaxed) {
                let now = rec.told().came;
                if now != came {
                    (came, since) = (now, Instant::now());
                }
                let any = since.elapsed() > Duration::from_secs(600);
                let mut fresh = 0;
                // (each is dialled as soon as it is found)
                let mut found = |r: Record| fresh += known.lock().unwrap().nodes.found(vec![r], Instant::now());
                discv5::crawl_to(&dht, &boot, 96, 400, &|r| r.opel.is_some_and(|f| any || f.0 == net.fork), &mut found);
                let n = known.lock().unwrap().nodes.count();
                rec.inner.lock().unwrap().told.known = n;
                println!("receipts: discovery: {fresh} new nodes ({n} known)");
                wait = pause(wait, fresh);
                let (t, short) = (Instant::now(), || rec.told().sessions < WANT);
                while !stop.load(Relaxed) && t.elapsed() < if short() { wait } else { WALKS.1 } {
                    std::thread::sleep(Duration::from_millis(500));
                    // (while no blocks come nobody is needed. Once they do again it is as at the start: those that were known may all
                    // be given up by then, for it may have been this machine's line that was down)
                    while !stop.load(Relaxed) && !heard(&heads) {
                        wait = WALKS.0;
                        std::thread::sleep(Duration::from_millis(500));
                    }
                }
            }
        })?;
    }
    let (tx, rx) = channel::<Peer>();
    for _ in 0..DIALS {
        let (known, heads, tx) = (known.clone(), heads.clone(), tx.clone());
        std::thread::Builder::new().name("receipts-dial".into()).spawn(move || {
            while !stop.load(Relaxed) {
                let next = {
                    let (mut g, now) = (known.lock().unwrap(), Instant::now());
                    g.tidy(now, heard(&heads));
                    let wanted = g.wanted.is_some_and(|t| t.elapsed() < Duration::from_secs(1));
                    let quiet = g.quiet(now);
                    if wanted { g.nodes.next(now, quiet) } else { None }
                };
                let Some((r, fails)) = next else {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                };
                match greet(&r, &key, net.chain, &heads) {
                    Some(p) => {
                        let mut g = known.lock().unwrap();
                        g.with.push((r, fails, Arc::downgrade(&p.live), Instant::now()));
                        let _ = tx.send(p);
                    }
                    None => known.lock().unwrap().nodes.over(r, Instant::now(), Duration::from_secs(60 << fails.min(6)), fails + 1, false),
                }
            }
        })?;
    }
    let dial = move |_: &AtomicBool| {
        known.lock().unwrap().wanted = Some(Instant::now());
        // (one that waited here may have been left by its node meanwhile)
        let mut p = rx.recv_timeout(Duration::from_millis(300)).ok()?;
        p.idle(Duration::from_millis(1)).is_ok().then_some(p)
    };
    let crew = Crew::new(WANT, None, Box::new(dial), stop);
    let mine = rec.clone();
    std::thread::Builder::new().name("receipts".into()).spawn(move || ask(&mine, &heads, &crew, stop))?;
    Ok(rec)
}

/// A session with this node, if it has room and is where the chain is.
fn greet(r: &Record, key: &secp256k1::SecretKey, chain: u64, heads: &Heads) -> Option<Peer> {
    let node = Node { key: r.key, addr: SocketAddrV4::new(r.ip?, r.tcp?), udp: r.udp.or(r.tcp)? };
    let mut p = Peer::dial_with(&node, key, "evm-shard", &[69, 70, 71], &[], Some(chain)).ok()?;
    p.holds(LARGEST, UNASKED.0, UNASKED.1);
    p.idle(SETTLE).ok()?;
    let (its, newest) = (p.head().and_then(|h| h.1), heads.newest().map(|n| n.0));
    if its.zip(newest).is_some_and(|(its, newest)| its + BEHIND < newest) {
        p.leave();
        return None;
    }
    Some(p)
}

#[cfg(test)]
pub mod testing {
    use super::*;

    /// The root of these receipts and the bloom of their logs, as the block's header has them.
    pub fn sums(list: &[u8]) -> Option<(Word, [u8; 256])> {
        let all = receipts::read(list)?;
        let mut bloom = [0; 256];
        for l in all.iter().flat_map(|r| &r.logs) {
            receipts::Mark::of(l.address).set(&mut bloom);
            l.topics.iter().for_each(|t| receipts::Mark::of(*t).set(&mut bloom));
        }
        let forms: Vec<Vec<u8>> = all.iter().map(|r| r.hashed()).collect();
        Some((ordered_root(forms.iter().map(|b| &b[..]))?, bloom))
    }

    impl Receipts {
        /// As if so many sessions were there to be asked.
        pub fn of_sessions(n: usize) -> Arc<Receipts> {
            let r = Receipts::default();
            r.inner.lock().unwrap().told.sessions = n;
            Arc::new(r)
        }

        /// Somebody gives a block's receipts. Whether anybody wanted them, and they are its.
        pub fn give(&self, hash: &Word, list: &[u8]) -> bool {
            let of = self.inner.lock().unwrap().blocks.iter().find(|b| b.of.hash == *hash && b.is == Got::Waits).map(|b| b.of);
            of.is_some_and(|of| self.came(&of, 0, list.to_vec()))
        }

        /// As if they had been here so many ms after their blocks of late.
        pub fn usually(&self, ms: f64) {
            self.inner.lock().unwrap().after = [ms; 50].into();
        }

        /// Nobody has them.
        pub fn none(&self, hash: &Word) {
            let mut g = self.inner.lock().unwrap();
            if let Some(b) = g.blocks.iter_mut().find(|b| b.of.hash == *hash && b.is == Got::Waits) {
                b.is = Got::Not;
                g.ends(false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crew::Tag;
    use crate::payload::testing::base;
    use std::sync::atomic::AtomicUsize;

    /// A node of the network in a test: the blocks it has, each from some moment on, with what it says of them.
    #[derive(Clone, Default)]
    struct Fake {
        name: &'static str,
        receipts: HashMap<Word, (Option<Instant>, Vec<u8>)>,
        /// Headers and bodies.
        blocks: HashMap<Word, (Vec<u8>, Vec<u8>)>,
        /// Receipts that it came to have since.
        more: Arc<Mutex<HashMap<Word, Vec<u8>>>>,
        /// A block of which it says that they are longer than is taken.
        long: Option<Word>,
        asked: Arc<AtomicUsize>,
        /// The blocks whose receipts it was asked for.
        of: Arc<Mutex<HashSet<Word>>>,
    }

    impl Session for Fake {
        fn tag(&self) -> Tag {
            Tag { client: self.name.into(), ..Tag::default() }
        }
        fn idle(&mut self, t: Duration) -> Result<(), Fail> {
            std::thread::sleep(t);
            Ok(())
        }
        fn leave(self) {}
    }

    impl Gives for Fake {
        fn receipts(&mut self, block: &Word, _: u64, _: Duration) -> Result<Option<Vec<u8>>, Fail> {
            self.asked.fetch_add(1, Relaxed);
            self.of.lock().unwrap().insert(*block);
            std::thread::sleep(Duration::from_millis(2));
            if self.long == Some(*block) {
                return Err(Fail::Large);
            }
            let more = self.more.lock().unwrap().get(block).cloned();
            Ok(self.receipts.get(block).filter(|x| x.0.is_none_or(|t| t <= Instant::now())).map(|x| x.1.clone()).or(more))
        }
        fn block(&mut self, hash: &Word, _: Duration) -> Result<Option<(Vec<u8>, Vec<u8>)>, Fail> {
            Ok(self.blocks.get(hash).cloned())
        }
        fn came(&self) -> [u64; 2] {
            [100 * self.asked.load(Relaxed) as u64, 7]
        }
    }

    /// Asks these for as long as the test runs.
    fn asks(all: Vec<Fake>, heads: &Arc<Heads>) -> Arc<Receipts> {
        let stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
        let (rec, mut all) = (Arc::new(Receipts::default()), all.into_iter());
        let crew = Crew::new(all.len(), None, Box::new(move |_: &AtomicBool| all.next()), stop);
        let (mine, heads) = (rec.clone(), heads.clone());
        std::thread::spawn(move || ask(&mine, &heads, &crew, stop));
        rec
    }

    fn root(b: &Said) -> Word {
        Header::read(b.header.as_ref().unwrap()).unwrap().word(5).unwrap()
    }

    fn many(b: &Said) -> u64 {
        b.txs.len() as u64
    }

    fn soon(ms: u64) -> Instant {
        Instant::now() + Duration::from_millis(ms)
    }

    /// (Found by a review: a hundred blocks whose receipts have four megabytes each are more than the process may have. The gas of one is 0.0002 ETH.)
    #[test]
    fn of_long_receipts_only_the_newest_are_kept() {
        let list = |items: &[u8]| {
            let mut out = Vec::new();
            shard_base::rlp::put_list(items, &mut out);
            out
        };
        let log = list(&[&[0x94][..], &[0x33; 20], &[0xc0, 0xba, 0x20, 0, 0], &vec![7; 2 << 20]].concat());
        let long = list(&[&[2, 1, 0x82, 0x52, 0x08][..], &list(&log)].concat());
        let (root, _) = testing::sums(&long).unwrap();
        let (rec, now) = (Receipts::of_sessions(1), shard_base::now_ns());
        let here = |i: &u8| matches!(rec.of(&[*i; 32]), Got::Here(_));
        for i in 0..30 {
            rec.want([i; 32], root, 1, now);
            assert!(rec.give(&[i; 32], &long) && here(&i));
        }
        assert_eq!((0..30).filter(here).collect::<Vec<_>>(), (7..30).collect::<Vec<_>>());
        // what was let go is asked of nobody again
        assert!(rec.next(1, Duration::ZERO).is_none() && rec.of(&[0; 32]) == Got::Not);
        assert_eq!(rec.told(), Told { asked: 30, came: 30, sessions: 1, ..Told::default() });
    }

    /// The receipts of two real blocks are those that their headers have the root of, and no others are.
    #[test]
    fn a_real_blocks_receipts_are_held_to_its_header() {
        let all = [base(74_720_634), base(74_720_961)];
        for (i, (b, list)) in all.iter().enumerate() {
            assert!(are(list, &root(b)) && !are(list, &root(&all[1 - i].0)), "{i}");
            let bloom: Vec<u8> = Header::read(b.header.as_ref().unwrap()).unwrap().fields[6].bytes().unwrap().to_vec();
            assert_eq!(testing::sums(list), Some((root(b), bloom.try_into().unwrap())));
            assert_eq!(receipts::read(list).unwrap().len(), b.txs.len(), "one of each transaction");
            // (the last byte is in the last receipt's form, of a deposit, or in what a log says)
            let mut other = list.to_vec();
            *other.last_mut().unwrap() ^= 1;
            assert!(!are(&other, &root(b)) && !are(&list[..list.len() - 1], &root(b)));
        }
    }

    /// One session says of a block what is not so and is left; another has it some time later than it was asked for; what nobody
    /// has is given up after a while, and asked for again some seconds later. And who waits for them is told as soon as they are
    /// here, once.
    #[test]
    fn a_blocks_receipts_come_from_whoever_has_them_and_only_if_they_are_so() {
        let ((a, list_a), (b, list_b)) = (base(74_720_634), base(74_720_961));
        let liar = Fake { name: "liar", receipts: HashMap::from([(a.hash, (None, list_b.to_vec()))]), ..Fake::default() };
        let late = Fake { name: "late", receipts: HashMap::from([(a.hash, (Some(soon(1000)), list_a.to_vec())), (b.hash, (None, list_b.to_vec()))]), ..Fake::default() };
        let rec = asks(vec![liar, late.clone()], &Arc::default());
        let told: Arc<Mutex<Vec<Word>>> = Arc::default();
        let to = told.clone();
        rec.tell(Box::new(move |hash, _| to.lock().unwrap().push(*hash)));
        while rec.told().sessions < 2 {
            std::thread::sleep(Duration::from_millis(5));
        }
        let now = shard_base::now_ns;
        (0..2).for_each(|_| rec.want(a.hash, root(&a), many(&a), now()));
        assert!(rec.waits(&a.hash) && rec.of(&b.hash) == Got::Not);
        assert_eq!(rec.wait(&a.hash, soon(50)), Got::Waits);
        assert_eq!(rec.wait(&a.hash, soon(5000)), Got::Here(Arc::new(list_a.to_vec())));
        // (it is asked again and again until it has them, less and less often)
        assert!((4..40).contains(&late.asked.load(Relaxed)), "{}", late.asked.load(Relaxed));
        assert!(rec.usual().is_some_and(|ms| (100.0..2500.0).contains(&ms)), "{:?}", rec.usual());
        rec.want(b.hash, root(&b), many(&b), now());
        assert_eq!(rec.wait(&b.hash, soon(5000)), Got::Here(Arc::new(list_b.to_vec())));
        rec.want([9; 32], [9; 32], 9, now());
        assert_eq!(rec.wait(&[9; 32], soon(20_000)), Got::Not);
        let t = rec.told();
        assert_eq!((t.asked, t.came, t.none, t.not_so, t.sessions, *told.lock().unwrap() == [a.hash, b.hash]), (3, 2, 1, 1, 1, true));
        assert!(rec.json().contains("\"sessions\":1,") && rec.json().contains("\"client\":\"late\""), "{}", rec.json());
        // (100 bytes for each question, however many turns it took; and seven of what nobody asked for)
        assert!(rec.json().contains(",\"unasked_mb\":0.00}"), "{}", rec.json());
        assert!(t.bytes >= 100 * late.asked.load(Relaxed) as u64 && t.bytes <= 100 * (late.asked.load(Relaxed) as u64 + 1), "{} {}", t.bytes, late.asked.load(Relaxed));
        // (one of a minute ago: its time is over at once. How long it took after that says nothing of how long they take)
        let (usual, t) = (rec.usual(), Instant::now());
        late.more.lock().unwrap().insert([8; 32], list_a.to_vec());
        rec.want([8; 32], root(&a), many(&a), now() - 60 * 1_000_000_000);
        while !matches!(rec.of(&[8; 32]), Got::Here(_)) {
            assert!(t.elapsed() < Duration::from_secs(20), "{}", rec.json());
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!((rec.usual(), rec.told().asked, rec.told().came), (usual, 4, 3));
    }

    /// What nobody gave in time is asked for again at once if a view stands behind it, and of everybody: not only when some seconds have gone by.
    #[test]
    fn what_a_view_stands_behind_is_asked_for_again_at_once() {
        let (a, list) = base(74_720_634);
        let fakes = ["one", "two", "three", "four"].map(|name| Fake { name, ..Fake::default() });
        let rec = asks(fakes.to_vec(), &Arc::default());
        while rec.told().sessions < 4 {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(rec.needs(&a.hash, true), None, "nobody wanted them");
        // (heard some time ago, so that its time is over soon)
        let heard = shard_base::now_ns() - 2_000_000_000;
        rec.want(a.hash, root(&a), many(&a), heard);
        assert_eq!((rec.needs(&a.hash, true), rec.wait(&a.hash, soon(10_000))), (Some(heard), Got::Not));
        let asked = || fakes.each_ref().map(|f| f.asked.load(Relaxed));
        let (before, t) = (asked(), Instant::now());
        fakes[3].more.lock().unwrap().insert(a.hash, list.to_vec());
        let since = rec.needs(&a.hash, true).unwrap();
        assert!(since > heard + 2_000_000_000 && rec.needs(&a.hash, true).is_none_or(|s| s == since), "it is asked for already");
        assert_eq!(rec.wait(&a.hash, soon(10_000)), Got::Here(Arc::new(list.to_vec())));
        assert!(t.elapsed() < MORE[0] && asked()[3] > before[3], "{before:?} {:?} {:?}", asked(), t.elapsed());
        assert_eq!((rec.needs(&a.hash, true), rec.usual()), (None, Some(200.0)), "how long that took says nothing of how long they take");
        assert_eq!((rec.told().asked, rec.told().came, rec.told().none), (1, 1, 1));
        // one that nobody has: each says so once, and is free for the next at once. It is asked for again as long as it is needed, and not all the time
        rec.want([9; 32], [9; 32], 9, shard_base::now_ns() - 2_000_000_000);
        assert_eq!(rec.wait(&[9; 32], soon(10_000)), Got::Not);
        let (before, t, mut times) = (asked(), Instant::now(), 0);
        while times < 4 {
            assert!(t.elapsed() < Duration::from_secs(30));
            times += (rec.of(&[9; 32]) == Got::Not && rec.needs(&[9; 32], true).is_some()) as usize;
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(t.elapsed() > OTHERS * 3 && asked().iter().zip(before).all(|(n, b)| *n <= b + times), "{before:?} {:?} {:?}", asked(), t.elapsed());
        // (and when no view needs it any more it is asked for again as soon as one that none ever needed)
        while rec.of(&[9; 32]) == Got::Waits {
            std::thread::sleep(Duration::from_millis(1));
        }
        let t = Instant::now();
        while rec.of(&[9; 32]) == Got::Not {
            assert!(t.elapsed() < MORE[1] / 2);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// A node that is asked for a block that it has not yet has the next ones in its line meanwhile. Those whose time is over before it is their turn are passed over, and
    /// so the newest have theirs in time.
    #[test]
    fn who_is_late_is_not_asked_for_one_old_block_after_the_other() {
        let (a, list) = base(74_720_634);
        let late = Fake { name: "late", receipts: HashMap::from([([99; 32], (None, list.to_vec()))]), ..Fake::default() };
        let rec = asks(vec![late.clone()], &Arc::default());
        while rec.told().sessions < 1 {
            std::thread::sleep(Duration::from_millis(5));
        }
        (0..20).for_each(|i| rec.want([i; 32], root(&a), many(&a), shard_base::now_ns()));
        // (the first of them has all of the time there is)
        assert_eq!(rec.wait(&[19; 32], soon(20_000)), Got::Not);
        let t = Instant::now();
        rec.want([99; 32], root(&a), many(&a), shard_base::now_ns());
        assert_eq!(rec.wait(&[99; 32], soon(20_000)), Got::Here(Arc::new(list.to_vec())));
        assert!(t.elapsed() < PATIENCE && late.of.lock().unwrap().len() < 5, "{:?} {:?}", t.elapsed(), late.of.lock().unwrap());
        assert_eq!((rec.told().asked, rec.told().came, rec.told().none, rec.told().sessions), (21, 1, 20, 1));
    }

    /// (Found by a review: for 0.0002 ETH of gas a block has receipts that are longer than is taken, and it cost every session there was, four
    /// times over.) Who says so of a block is not left, and nobody is asked for it again: if another gives them it was not so, and he is.
    #[test]
    fn a_block_whose_receipts_are_longer_than_is_taken_costs_no_session() {
        let ((a, list_a), (b, list_b)) = (base(74_720_634), base(74_720_961));
        let has = |after: u64| HashMap::from([(a.hash, (Some(soon(after)), list_a.to_vec())), (b.hash, (None, list_b.to_vec()))]);
        let fakes = [("first", 0), ("second", 0), ("third", 600)].map(|(name, after)| Fake { name, receipts: has(after), long: Some(if after > 0 { [9; 32] } else { a.hash }), ..Fake::default() });
        for (both, sessions) in [(true, 2), (false, 1)] {
            let some: Vec<Fake> = if both { fakes[..2].to_vec() } else { fakes[1..].to_vec() };
            let rec = asks(some.clone(), &Arc::default());
            while rec.told().sessions < 2 {
                std::thread::sleep(Duration::from_millis(5));
            }
            let asked = || some.iter().map(|f| f.asked.load(Relaxed)).sum::<usize>();
            let before = asked();
            rec.want(a.hash, root(&a), many(&a), shard_base::now_ns());
            // (both of the first two say that they are too long; of the last two one says so, and the other has them a while later)
            let got = rec.wait(&a.hash, soon(5000));
            assert_eq!(got, if both { Got::Not } else { Got::Here(Arc::new(list_a.to_vec())) });
            assert!(!both || asked() == before + 2, "each once");
            let t = Instant::now();
            while rec.told().sessions != sessions {
                assert!(t.elapsed() < Duration::from_secs(5), "{}", rec.json());
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!rec.json().contains("second") || both, "{}", rec.json());
            if both {
                // nor after five seconds; and they give what is not too long as ever
                std::thread::sleep(MORE[0] + Duration::from_millis(300));
                assert_eq!((asked(), rec.of(&a.hash)), (before + 2, Got::Not));
                // nor if a view stands behind it: that is made without them
                assert_eq!((rec.needs(&a.hash, true), rec.of(&a.hash)), (None, Got::Not));
            }
            rec.want(b.hash, root(&b), many(&b), shard_base::now_ns());
            assert_eq!(rec.wait(&b.hash, soon(5000)), Got::Here(Arc::new(list_b.to_vec())));
            assert_eq!(rec.told().sessions, sessions);
        }
    }

    /// As many as the block has transactions are taken, and it is known how many those are: so an answer of a million small ones is let go
    /// before anything is made of them. (Here the right ones are, of a block that is said to have one more or one less.)
    #[test]
    fn receipts_are_counted_before_they_are_read() {
        let (b, list) = base(74_720_634);
        for (more, so) in [(0, true), (1, false), (-1, false)] {
            let rec = Receipts::of_sessions(1);
            rec.want(b.hash, root(&b), many(&b).wrapping_add_signed(more), shard_base::now_ns());
            assert_eq!((rec.give(&b.hash, list), rec.told().not_so), (so, !so as u64), "{more}");
        }
        let (rec, small) = (Receipts::of_sessions(1), [0xc4, 0x80, 0x80, 0x80, 0xc0].repeat(100_000));
        rec.want(b.hash, root(&b), many(&b), shard_base::now_ns());
        assert_eq!((receipts::count(&small), receipts::read(&small).map(|r| r.len()), rec.give(&b.hash, &small)), (Some(100_000), Some(100_000), false));
    }

    /// Nobody is hurried and nothing is asked for more often than there is hope: neither a block that did not come, nor nodes that do not want
    /// this one, nor the discovery where it finds nobody new.
    #[test]
    fn what_brings_nothing_is_done_less_and_less_often() {
        let s = |s: u64| Duration::from_secs(s);
        let ms = |t: Option<Duration>| t.map(|t| t.as_millis());
        assert_eq!((0..9).map(|k| ms(again(k))).collect::<Vec<_>>(), [Some(0), Some(100), Some(200), Some(400), Some(800), Some(5000), Some(20_000), Some(60_000), None]);
        // the discovery: a minute after the first walk, which finds many; then later and later
        let walks: Vec<u64> = [90, 3, 0, 9, 1, 2, 0, 0, 12, 0].into_iter().scan(WALKS.0, |last, fresh| { *last = pause(*last, fresh); Some(last.as_secs()) }).collect();
        assert_eq!(walks, [60, 120, 240, 480, 960, 1800, 1800, 1800, 60, 120]);
        // the nodes: while there is no session, though blocks are heard; from the first moment of that on
        let (mut k, t) = (Known::default(), Instant::now());
        let mut at = |after: u64, heard: bool| {
            k.tidy(t + s(after), heard);
            k.quiet(t + s(after)).map(|t| t.as_secs())
        };
        assert_eq!([at(0, false), at(100, true), at(130, true), at(700, true), at(8000, true), at(90_000, true)], [None, Some(30), Some(30), Some(60), Some(790), Some(900)]);
        assert_eq!([at(90_001, false), at(90_100, true), at(90_700, true)], [None, Some(30), Some(60)], "no blocks: nobody is needed, and it begins anew");
        let here = Arc::new(());
        let r = Record { key: secp256k1::PublicKey::from_secret_key(shard_p2p::ecies::secp(), &shard_p2p::ecies::new_key()), ip: Some(Ipv4Addr::new(7, 7, 7, 7)), tcp: Some(30303), udp: Some(30303), opstack: None, eth: None, opel: None, eth2: None, cgc: None, seq: 1 };
        k.with.push((r, 0, Arc::downgrade(&here), t));
        k.tidy(t + s(91_000), true);
        assert_eq!((k.quiet(t + s(91_000)), k.with.len()), (None, 1));
        drop(here);
        k.tidy(t + s(92_000), true);
        assert_eq!((k.quiet(t + s(92_000)), k.with.len()), (Some(s(30)), 0));
    }

    /// A node that gives another header than the one it was asked for is not asked for the body, which may be large, and is left. One that
    /// gives the header and another body is found out by that header.
    #[test]
    fn a_body_is_asked_for_only_where_the_header_is_the_blocks_own() {
        use crate::madeup::{Asked, Chain, Lie, Node};
        let (chain, txs) = (Arc::new(Mutex::new(Chain::default())), vec![vec![2, 0xc1, 7], vec![0xc2, 1, 2]]);
        let b = chain.lock().unwrap().add_with(&Default::default(), None, &txs);
        let node = Node::new(&chain);
        let ask = |lie: Option<Lie>| {
            *node.lies.lock().unwrap() = lie;
            node.told();
            let mut p = Peer::dial_with(&node.at, &shard_p2p::ecies::new_key(), "evm-shard/test", &[69], &[], Some(1)).unwrap();
            let got = Gives::block(&mut p, &b.hash, Duration::from_secs(5));
            (got.map(|x| x.and_then(|(header, body)| block(b.number, &b.hash, header, &body)).map(|b| b.txs)), node.told())
        };
        assert_eq!(ask(None), (Ok(Some(txs)), vec![Asked::Header, Asked::Body(b.hash)]));
        assert_eq!(ask(Some(Lie::Body)), (Ok(None), vec![Asked::Header, Asked::Body(b.hash)]));
        assert_eq!(ask(Some(Lie::Header)), (Err(Fail::Protocol("a header that is not the one asked for")), vec![Asked::Header]));
    }

    /// A block that the gossip did not bring, asked for by the hash that the block after it says: taken only as that hash covers it.
    #[test]
    fn a_block_that_did_not_come_is_taken_from_the_networks_nodes_by_its_hash() {
        let (b, other) = (base(74_720_961).0, base(74_720_634).0);
        let whole = (b.header.as_ref().unwrap().to_vec(), crate::madeup::body(&b.txs, false));
        let others = crate::madeup::body(&other.txs, false);
        for (given, comes) in [(whole.clone(), true), ((whole.0.clone(), others.clone()), false), ((other.header.as_ref().unwrap().to_vec(), others), false)] {
            let heads = Arc::new(Heads::default());
            let near = |number: u64, hash: Word, parent: Option<Word>| Said { number, hash, parent, header: None, txs: vec![], heard: shard_base::now_ns(), ..b.clone() };
            heads.say(near(b.number - 1, b.parent.unwrap(), None));
            heads.say(near(b.number + 1, [7; 32], Some(b.hash)));
            assert_eq!(heads.named(), [(b.number, b.hash)]);
            let rec = asks(vec![Fake { blocks: HashMap::from([(b.hash, given)]), ..Fake::default() }], &heads);
            let t = Instant::now();
            while heads.of(b.number).is_none() && t.elapsed() < Duration::from_millis(if comes { 10_000 } else { 1200 }) {
                std::thread::sleep(Duration::from_millis(10));
            }
            let got = heads.of(b.number).map(|x| (x.hash, x.header, x.state_root, x.time, x.txs));
            assert_eq!(got, comes.then(|| (b.hash, b.header.clone(), b.state_root, b.time, b.txs.clone())));
            assert_eq!((heads.told().late, heads.named().is_empty(), rec.told().asked), (comes as u64, comes, 0));
        }
    }

    #[test]
    fn those_that_have_a_block_the_soonest_are_asked_and_one_far_later_is_let_go() {
        let sides = [(1, Some(90.0)), (2, Some(300.0)), (3, None), (4, Some(80.0)), (5, Some(95.0))];
        assert_eq!((choose(&sides, false), choose(&sides, true)), (vec![4, 1, 3], vec![4, 1, 5, 2, 3]));
        assert_eq!((late(&sides), late(&sides[2..]), late(&[(3, None)])), (Some(2), None, None));
        // (twice as late as one that is very near is no reason yet)
        assert_eq!(late(&[(1, Some(10.0)), (2, Some(60.0))]), None);
    }
}
