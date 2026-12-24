//! A chain's newest block by the word of its own nodes, where they tell each other of blocks (Polygon, BSC).
//!
//! On every session an [`Ear`] hears the blocks that its node names: each once, by its hash when the node has run it, or whole
//! before that. All of them write on one [`Board`] -- which block, named by whom, since when -- and ask the first two who name a
//! block for its header. A header is held to the chain's [`Rule`]: who may make a block, by which signature. What is followed
//! is the highest block that several sessions named and that the rule lets stand.
//!
//! What this is worth. The rule proves who made a block. That the network took it is the word of the nodes heard, and that it
//! stays is known only of a block that is final ([`Rule::last`]): no block is followed that has another one in the final one's place.

use crate::args::Args;
use crate::chain::{self, Block};
use crate::chains::Chain;
use crate::hex::{hex, short};
use crate::run::Found;
use shard_base::header::Header;
use shard_net::peer::Start;
use shard_net::{Ear, Peer};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Why a header does not stand: it may yet, when more is known (that is being asked for); or never.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Not {
    Yet(String),
    Ever(String),
}

/// What a chain's blocks are held to. (Every header that is heard comes by, so that a rule can learn from one what it needs for
/// the next: where a header has the votes for the one before it, say.)
pub trait Rule: Send + Sync {
    /// A node of the chain that let this side in, before it counts as a session: whatever the rule has to ask of the chain's own
    /// nodes is asked here, on the dial's thread (BSC's: the header that is trusted, by its hash, and those of the epochs since).
    /// An error: the node is of no use.
    fn meet(&self, _p: &mut Peer) -> Result<(), &'static str> {
        Ok(())
    }
    /// Whether the chain's rules let this header be made by whoever signed it. `now`: seconds since 1970.
    fn judge(&self, h: &Header, now: u64) -> Result<(), Not>;
    /// The newest block that is known to be final, by its number and hash.
    fn last(&self) -> Option<(u64, [u8; 32])>;
    /// What there is to say of it all, as members of a JSON object (`"a":1,"b":2`).
    fn say(&self) -> String;
}

/// A header is asked of the first so many who name its block, and of those who do later as long as it has not come after a while.
const ASKS: u32 = 2;
const ASK_AGAIN: Duration = Duration::from_millis(250);
/// Blocks remembered; of those that do not stand (yet), how many that one session alone has named, and for how long.
const KEPT: usize = 512;
const LOOSE: usize = 32;
const LOOSE_FOR: Duration = Duration::from_secs(60);
/// What the rule could not say yet it is asked again after so long, then after twice that, to the second at the most.
const SOON: (Duration, Duration) = (Duration::from_millis(100), Duration::from_secs(1));
/// This many blocks behind the newest they are followed one after the other; further behind, on to the newest.
const BEHIND: u64 = 2;
/// A block is tried this many times.
const TRIES: u32 = 3;
/// A node is of no use whose head is older than this when it lets this side in, or that named no block for as long while others did.
const OLD: Duration = Duration::from_secs(60);
/// So many blocks' times are kept, to say how soon they are heard.
const TIMES: usize = 400;
/// No block to follow for so long: said, once.
const SILENT: Duration = Duration::from_secs(20);
/// Blocks that are refused are said no more often than this (their number is in the status): after a change of the chain's rules
/// that is not known here it would be every one.
const REFUSED: Duration = Duration::from_secs(10);

struct Told {
    number: u64,
    /// The sessions that named it.
    by: Vec<u64>,
    /// When the first did, and when as many had as are enough (ns).
    first: u64,
    sure: Option<u64>,
    header: Option<(Block, Vec<u8>)>,
    asks: u32,
    asked: Instant,
    /// What the rule said, once it said it for good; what it said last, and when it is asked again.
    stands: Option<bool>,
    why: String,
    again: Instant,
    wait: Duration,
    tried: u32,
}

#[derive(Default)]
struct Inner {
    told: HashMap<[u8; 32], Told>,
    /// The highest block that stands; and how long after their time blocks were first heard, and heard of enough (ms).
    best: u64,
    times: VecDeque<(f64, f64)>,
    /// When a block was last given to follow (or first asked for), and whether it was said that none comes.
    given: Option<Instant>,
    said: bool,
    /// Blocks refused, and when one was last said.
    refused: u64,
    refused_said: Option<Instant>,
}

/// What all the ears heard.
pub struct Board {
    chain: &'static Chain,
    forks: Vec<[u8; 4]>,
    rule: Box<dyn Rule>,
    enough: usize,
    inner: Mutex<Inner>,
    news: Condvar,
    sessions: AtomicU64,
}

impl Board {
    /// `--named N` (2): so many sessions name a block before it is followed.
    pub fn new(a: &Args, chain: &'static Chain, rule: Box<dyn Rule>) -> Arc<Board> {
        Arc::new(Board { chain, forks: chain.fork_ids(a), rule, enough: a.num("--named", 2).max(1) as usize, inner: Mutex::default(), news: Condvar::new(), sessions: AtomicU64::new(0) })
    }

    /// A node that let this side in: whether it is of this chain and has its head. If so its blocks are heard from now on.
    pub fn greet(self: &Arc<Self>, p: &mut Peer) -> Result<(), &'static str> {
        if p.snap == 0 {
            return Err("it serves no state");
        }
        let (_, fork, _) = shard_p2p::wire::status_fork(&p.status).ok_or("a Status without a fork id")?;
        if !self.forks.contains(&fork) {
            return Err("it is at another fork");
        }
        let (hash, _) = p.head().ok_or("a Status that names no head")?;
        let raw = p.headers(Start::Hash(hash), 1, false, Duration::from_secs(4)).map_err(|_| "it does not give the header of its head")?;
        let b = raw.first().and_then(|r| chain::read(r)).filter(|b| b.hash == hash).ok_or("it does not have its own head")?;
        let now = shard_base::now_ns();
        if b.time.saturating_add(OLD.as_secs()) < now / 1_000_000_000 {
            return Err("its head is old");
        }
        self.rule.meet(p)?;
        if Header::read(&raw[0]).is_none_or(|h| matches!(self.rule.judge(&h, now / 1_000_000_000), Err(Not::Ever(_)))) {
            return Err("its head is nobody's block");
        }
        let id = self.sessions.fetch_add(1, Relaxed) + 1;
        self.header(id, &raw[0], true, now);
        p.listen(Box::new(Listener { board: self.clone(), id, newest: b.number, since: Instant::now() }));
        Ok(())
    }

    /// Session `id` names blocks: those whose headers it is to be asked for.
    fn named(&self, id: u64, blocks: &[([u8; 32], u64)], now: u64) -> Vec<[u8; 32]> {
        let (mut g, mut ask) = (self.inner.lock().unwrap(), Vec::new());
        g.forget(now);
        for (hash, number) in blocks {
            if !g.room(hash, id) {
                continue;
            }
            let t = g.told.entry(*hash).or_insert_with(|| Told::new(*number, now));
            t.name(id, now, self.enough);
            if t.header.is_none() && (t.asks < ASKS || t.asked.elapsed() >= ASK_AGAIN) {
                (t.asks, t.asked) = (t.asks + 1, Instant::now());
                ask.push(*hash);
            }
        }
        drop(g);
        self.news.notify_all();
        ask
    }

    /// A header, by session `id`. `sent`: it names the block by it; else it is the answer to being asked, and taken only of a
    /// block that was named.
    fn header(&self, id: u64, raw: &[u8], sent: bool, now: u64) {
        let Some(b) = chain::read(raw) else { return };
        let mut g = self.inner.lock().unwrap();
        g.forget(now);
        if !if sent { g.room(&b.hash, id) } else { g.told.contains_key(&b.hash) } {
            return;
        }
        let t = g.told.entry(b.hash).or_insert_with(|| Told::new(b.number, now));
        if sent {
            t.name(id, now, self.enough);
        }
        if t.header.is_none() {
            // (its number is what the header says, whatever was said before it came)
            (t.number, t.header) = (b.number, Some((b, raw.to_vec())));
        }
        drop(g);
        self.news.notify_all();
    }

    /// The next block to follow after `head`, waited for up to `wait`: the highest that stands -- or, if there are few between,
    /// the first of those that lead to it, so that one after the other is followed.
    pub fn next(&self, head: &Block, wait: Duration) -> Option<Found> {
        let until = Instant::now() + wait;
        let mut g = self.inner.lock().unwrap();
        g.given.get_or_insert_with(Instant::now);
        loop {
            if let Some(hash) = self.choose(&mut g, head) {
                (g.given, g.said) = (Some(Instant::now()), false);
                let t = g.told.get_mut(&hash).unwrap();
                t.tried += 1;
                let b = t.header.as_ref().unwrap().0.clone();
                return Some(Found { jumped: b.number != head.number + 1, heard: Some(t.first), b, list: None });
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                if g.given.is_some_and(|t| t.elapsed() >= SILENT) && !std::mem::replace(&mut g.said, true) {
                    println!("no block to follow after {} for {} s: {}", head.number, SILENT.as_secs(), g.why(self.enough));
                }
                return None;
            }
            // (what does not stand yet is looked at again in a moment)
            g = self.news.wait_timeout(g, left.min(Duration::from_millis(50))).unwrap().0;
        }
    }

    fn choose(&self, g: &mut Inner, head: &Block) -> Option<[u8; 32]> {
        self.look(g);
        let good = g.told.iter().filter(|(_, t)| t.stands == Some(true) && t.number > head.number && t.by.len() >= self.enough && t.tried < TRIES);
        // (of two at one height the one heard first)
        let (hash, number) = good.max_by_key(|(_, t)| (t.number, u64::MAX - t.first)).map(|(h, t)| (*h, t.number))?;
        if number > g.best {
            // a new highest block: how soon it was heard, once
            let t = &g.told[&hash];
            let after = |ns: u64| (ns as i64 - t.header.as_ref().unwrap().0.time as i64 * 1_000_000_000) as f64 / 1e6;
            let times = (after(t.first), after(t.sure.unwrap_or(t.first)));
            // (the first is the head of a node that just let this side in)
            if g.best > 0 {
                g.times.push_back(times);
            }
            if g.times.len() > TIMES {
                g.times.pop_front();
            }
            g.best = number;
        }
        // (its forebears stand by it: whoever made it made it on them)
        let first = if number <= head.number + BEHIND { g.above(&hash, head.number + 1) } else { None };
        Some(first.filter(|h| g.told.get(h).is_some_and(|t| t.header.is_some() && t.tried < TRIES)).unwrap_or(hash))
    }

    /// Every block that it is time for is held to the rule, and those above the final block to that.
    fn look(&self, g: &mut Inner) {
        let now = shard_base::now_ns() / 1_000_000_000;
        let refused: Vec<(u64, [u8; 32], String)> = g.told.iter_mut().filter_map(|(h, t)| t.judge(&*self.rule, now).then(|| (t.number, *h, t.why.clone()))).collect();
        for (number, hash, why) in refused {
            g.refuse(|| format!("#{number} ({}): refused: {why}", short(&hash)));
        }
        let Some((n, of)) = self.rule.last() else { return };
        let against: Vec<[u8; 32]> = g.told.iter().filter(|(h, t)| t.stands == Some(true) && t.number > n && g.above(h, n).is_some_and(|x| x != of)).map(|(h, _)| *h).collect();
        for h in against {
            let t = g.told.get_mut(&h).unwrap();
            t.stands = Some(false);
            let number = t.number;
            g.refuse(|| format!("#{number} ({}): not followed: it is not built on the final block {n} ({})", short(&h), short(&of)));
        }
    }

    /// The highest block that stands (a contract is taken at its state), if one is known.
    pub fn newest(&self, above: u64) -> Option<Block> {
        let mut g = self.inner.lock().unwrap();
        self.look(&mut g);
        let best = g.told.values().filter(|t| t.stands == Some(true) && t.by.len() >= self.enough && t.number > above).max_by_key(|t| t.number)?;
        best.header.as_ref().map(|(b, _)| b.clone())
    }

    /// As the status and the door have it: the newest block by its maker's seal, the newest that is final, how soon they are
    /// heard, and what the rule adds.
    pub fn say(&self) -> String {
        let (g, last) = (self.inner.lock().unwrap(), self.rule.last());
        let top = g.told.iter().filter(|(_, t)| t.stands == Some(true)).max_by_key(|(_, t)| t.number);
        let proposed = top.map_or("null".into(), |(h, t)| format!("{{\"block\":{},\"hash\":\"0x{}\",\"named_by\":{}}}", t.number, hex(h), t.by.len()));
        // whether what is followed is built on the final block: known where every header between was heard
        let on = |n: u64, h: [u8; 32]| top.and_then(|(t, _)| g.above(t, n)).map_or("null".into(), |x| (x == h).to_string());
        let last = last.map_or("null".into(), |(n, h)| format!("{{\"block\":{n},\"hash\":\"0x{}\",\"ours\":{}}}", hex(&h), on(n, h)));
        let p = |of: fn(&(f64, f64)) -> f64, x: f64| {
            let mut all: Vec<f64> = g.times.iter().map(of).collect();
            all.sort_by(f64::total_cmp);
            all.get((all.len() as f64 * x) as usize).copied().unwrap_or(0.0)
        };
        let waiting = g.told.values().filter(|t| t.stands.is_none() && !t.why.is_empty()).max_by_key(|t| t.number).map_or(String::new(), |t| format!(",\"not_yet\":\"#{}: {}\"", t.number, t.why));
        format!(
            "{{\"proposed\":{proposed},\"final\":{last},\"refused\":{},\"first_after_ms\":{{\"p50\":{:.0},\"p90\":{:.0}}},\"enough_after_ms\":{{\"p50\":{:.0},\"p90\":{:.0}}}{waiting},{}}}",
            g.refused,
            p(|t| t.0, 0.5),
            p(|t| t.0, 0.9),
            p(|t| t.1, 0.5),
            p(|t| t.1, 0.9),
            self.rule.say()
        )
    }
}

impl Told {
    fn new(number: u64, now: u64) -> Told {
        Told { number, by: Vec::new(), first: now, sure: None, header: None, asks: 0, asked: Instant::now(), stands: None, why: String::new(), again: Instant::now(), wait: SOON.0 / 2, tried: 0 }
    }

    fn name(&mut self, id: u64, now: u64, enough: usize) {
        if !self.by.contains(&id) {
            self.by.push(id);
            if self.by.len() == enough {
                self.sure = Some(now);
            }
        }
    }

    /// Held to the rule, if it was not yet, or if it is time to ask again. True: refused by it, now.
    fn judge(&mut self, rule: &dyn Rule, now: u64) -> bool {
        if self.stands.is_some() || Instant::now() < self.again {
            return false;
        }
        let Some(h) = self.header.as_ref().and_then(|(_, raw)| Header::read(raw)) else { return false };
        match rule.judge(&h, now) {
            Ok(()) => (self.stands, self.why) = (Some(true), String::new()),
            Err(Not::Yet(why)) => {
                self.wait = (2 * self.wait).min(SOON.1);
                (self.again, self.why) = (Instant::now() + self.wait, why);
            }
            Err(Not::Ever(why)) => (self.stands, self.why) = (Some(false), why),
        }
        self.stands == Some(false)
    }
}

impl Inner {
    /// Whether session `id` may name a block: whoever names what nobody else does, and what does not stand, has its share of
    /// what is remembered and no more.
    fn room(&self, hash: &[u8; 32], id: u64) -> bool {
        self.told.contains_key(hash) || self.told.values().filter(|t| t.stands != Some(true) && t.by == [id]).count() < LOOSE
    }

    /// The block at the height `number` on which `hash` is built (itself, at its own), as far as every header between was heard.
    fn above(&self, hash: &[u8; 32], number: u64) -> Option<[u8; 32]> {
        let mut at = *hash;
        loop {
            let (b, _) = self.told.get(&at)?.header.as_ref()?;
            match b.number.cmp(&number) {
                std::cmp::Ordering::Equal => return Some(at),
                std::cmp::Ordering::Less => return None,
                std::cmp::Ordering::Greater if b.number == number + 1 => return Some(b.parent),
                std::cmp::Ordering::Greater => at = b.parent,
            }
        }
    }

    /// A block is refused: counted, and said if none was for a while.
    fn refuse(&mut self, words: impl Fn() -> String) {
        self.refused += 1;
        if self.refused_said.is_none_or(|t| t.elapsed() >= REFUSED) {
            self.refused_said = Some(Instant::now());
            println!("{} (refused so far: {})", words(), self.refused);
        }
    }

    /// Why nothing newer is followed: how it stands with the newest block that was named.
    fn why(&self, enough: usize) -> String {
        let Some(t) = self.told.values().max_by_key(|t| t.number) else { return "none was named".into() };
        let how = match (t.stands, &t.header) {
            _ if t.tried >= TRIES => "no node gave its state".to_string(),
            (_, None) => "its header did not come".to_string(),
            (Some(true), _) if t.by.len() < enough => format!("{enough} are to name it"),
            (Some(true), _) => "it stands".to_string(),
            _ => t.why.clone(),
        };
        format!("the newest is #{}, named by {} nodes: {how}", t.number, t.by.len())
    }

    /// What does not stand is let go of after a while, and the oldest if there are too many.
    fn forget(&mut self, now: u64) {
        self.told.retain(|_, t| t.stands == Some(true) || now.saturating_sub(t.first) < LOOSE_FOR.as_nanos() as u64);
        if self.told.len() > KEPT {
            let mut all: Vec<u64> = self.told.values().map(|t| t.first).collect();
            all.sort_unstable();
            let from = all[all.len() - KEPT * 3 / 4];
            self.told.retain(|_, t| t.first >= from);
        }
    }
}

/// One session's ear.
struct Listener {
    board: Arc<Board>,
    id: u64,
    /// The highest block that its node named, and since when it is listened to.
    newest: u64,
    since: Instant,
}

impl Ear for Listener {
    fn named(&mut self, blocks: &[([u8; 32], u64)]) -> Vec<[u8; 32]> {
        self.newest = blocks.iter().map(|b| b.1).fold(self.newest, u64::max);
        self.board.named(self.id, blocks, shard_base::now_ns())
    }

    fn header(&mut self, raw: &[u8], sent: bool) {
        if let (true, Some(n)) = (sent, Header::read(raw).and_then(|h| h.number())) {
            self.newest = self.newest.max(n);
        }
        self.board.header(self.id, raw, sent, shard_base::now_ns());
    }

    fn tired(&self) -> bool {
        // (a look at the board costs a lock: now and then is enough)
        let behind = (OLD.as_millis() / self.board.chain.block.as_millis()) as u64;
        self.since.elapsed() > OLD && self.board.inner.try_lock().is_ok_and(|g| g.best > self.newest + behind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shard_base::rlp;
    use std::sync::atomic::AtomicBool;

    /// Who may make a block here is said by the first byte of its `extraData`: 1 may, 2 not yet, 3 never.
    #[derive(Default)]
    struct Made {
        known: Arc<AtomicBool>,
        last: Arc<Mutex<Option<(u64, [u8; 32])>>>,
    }

    impl Rule for Made {
        fn judge(&self, h: &Header, _: u64) -> Result<(), Not> {
            match h.fields[12].body {
                [1] => Ok(()),
                [2] if self.known.load(Relaxed) => Ok(()),
                [2] => Err(Not::Yet("whose turn it is is not known".into())),
                _ => Err(Not::Ever("sealed by nobody".into())),
            }
        }
        fn last(&self) -> Option<(u64, [u8; 32])> {
            *self.last.lock().unwrap()
        }
        fn say(&self) -> String {
            "\"rule\":1".into()
        }
    }

    /// A header of the given number on `parent`, made by `who`; `salt` makes another of the same place.
    fn header(number: u64, parent: [u8; 32], who: u8, salt: u8) -> Vec<u8> {
        let (mut f, mut out) = (Vec::new(), Vec::new());
        for (i, len) in [32usize, 32, 20, 32, 32, 32, 256].into_iter().enumerate() {
            rlp::put_bytes(&if i == 0 { parent.to_vec() } else { vec![if i == 3 { number as u8 ^ salt } else { 0 }; len] }, &mut f);
        }
        for n in [1, number, 30_000_000, 21_000, 1_798_000_000 + number] {
            rlp::put_num(n, &mut f);
        }
        rlp::put_bytes(&[who], &mut f);
        rlp::put_bytes(&[0; 32], &mut f);
        rlp::put_bytes(&[0; 8], &mut f);
        rlp::put_num(7, &mut f);
        rlp::put_list(&f, &mut out);
        out
    }

    fn board(enough: usize) -> (Arc<Board>, Arc<AtomicBool>, Arc<Mutex<Option<(u64, [u8; 32])>>>) {
        let rule = Made::default();
        let (known, last) = (rule.known.clone(), rule.last.clone());
        let b = Board { chain: crate::chains::of(137), forks: Vec::new(), rule: Box::new(rule), enough, inner: Mutex::default(), news: Condvar::new(), sessions: AtomicU64::new(0) };
        (Arc::new(b), known, last)
    }

    /// A chain of headers, from `from` on.
    fn chain_of(from: u64, n: u64, parent: [u8; 32], salt: u8) -> Vec<(Vec<u8>, Block)> {
        let (mut all, mut on) = (Vec::new(), parent);
        for i in from..from + n {
            let raw = header(i, on, 1, salt);
            let b = chain::read(&raw).unwrap();
            on = b.hash;
            all.push((raw, b));
        }
        all
    }

    const NOW: Duration = Duration::ZERO;

    #[test]
    fn a_block_is_followed_once_several_name_it_and_its_header_is_had() {
        let (b, ..) = board(2);
        let c = chain_of(100, 3, [9; 32], 0);
        let (head, next) = (&c[0].1, &c[1]);
        // the first two who name it are asked for its header; others only if none came for a while
        assert_eq!(b.named(1, &[(next.1.hash, 101)], 50), [next.1.hash]);
        assert_eq!(b.named(2, &[(next.1.hash, 101)], 60), [next.1.hash]);
        assert!(b.named(3, &[(next.1.hash, 101)], 61).is_empty());
        std::thread::sleep(ASK_AGAIN);
        assert_eq!(b.named(4, &[(next.1.hash, 101)], 62), [next.1.hash]);
        assert!(b.next(head, NOW).is_none(), "no header yet");
        b.header(1, &next.0, false, 70);
        let f = b.next(head, NOW).unwrap();
        assert_eq!((f.b.hash, f.heard, f.jumped), (next.1.hash, Some(50), false));
        // one session's word is not enough, however often it says it, and whether by the hash or the whole block
        b.header(1, &c[2].0, true, 80);
        b.named(1, &[(c[2].1.hash, 102)], 81);
        assert!(b.next(&next.1, NOW).is_none());
        b.named(3, &[(c[2].1.hash, 102)], 90);
        let f = b.next(&next.1, NOW).unwrap();
        assert_eq!((f.b.number, f.heard), (102, Some(80)));
        assert!(b.next(&c[2].1, NOW).is_none(), "nothing after the last");
    }

    #[test]
    fn a_header_that_nobody_named_is_not_taken_and_the_number_is_the_headers_own() {
        let (b, ..) = board(1);
        let c = chain_of(100, 2, [9; 32], 0);
        b.header(1, &c[1].0, false, 5);
        assert!(b.next(&c[0].1, NOW).is_none());
        // named with a number that it does not have: once the header is there its own counts
        b.named(1, &[(c[1].1.hash, u64::MAX)], 5);
        b.header(1, &c[1].0, false, 6);
        assert_eq!(b.next(&c[0].1, NOW).unwrap().b.number, 101);
    }

    #[test]
    fn what_the_rule_refuses_is_not_followed_and_what_it_does_not_know_yet_is_asked_again() {
        let (b, known, _) = board(1);
        let head = chain::read(&header(100, [9; 32], 1, 0)).unwrap();
        b.header(1, &header(101, head.hash, 3, 0), true, 5);
        assert!(b.next(&head, NOW).is_none(), "made by one who may never");
        let raw = header(101, head.hash, 2, 1);
        b.header(1, &raw, true, 6);
        assert!(b.next(&head, NOW).is_none() && b.say().contains("\"not_yet\":\"#101: whose turn it is is not known\""), "{}", b.say());
        known.store(true, Relaxed);
        assert_eq!(b.next(&head, 2 * SOON.1).unwrap().b.hash, chain::read(&raw).unwrap().hash);
    }

    #[test]
    fn a_little_behind_every_block_is_followed_and_far_behind_only_the_newest() {
        let (b, ..) = board(1);
        let c = chain_of(100, 12, [9; 32], 0);
        for (raw, _) in &c[1..3] {
            b.header(1, raw, true, 5);
        }
        assert_eq!(b.next(&c[0].1, NOW).unwrap().b.number, 101);
        assert_eq!(b.next(&c[1].1, NOW).unwrap().b.number, 102);
        for (raw, _) in &c[3..] {
            b.header(1, raw, true, 5);
        }
        let f = b.next(&c[2].1, NOW).unwrap();
        assert_eq!((f.b.number, f.jumped), (111, true));
        // two behind, and the one between was not heard: on to the newest
        let (b, ..) = board(1);
        b.header(1, &c[2].0, true, 5);
        assert_eq!(b.next(&c[0].1, NOW).unwrap().b.number, 101 + 1);
    }

    #[test]
    fn the_chain_turns_when_the_other_branch_is_higher() {
        let (b, ..) = board(1);
        let c = chain_of(100, 3, [9; 32], 0);
        // another 102 beside the one that is held, then a 103 on it
        let other = chain_of(102, 2, c[1].1.hash, 0x80);
        b.header(1, &c[2].0, true, 5);
        b.header(1, &other[0].0, true, 6);
        assert!(b.next(&c[2].1, NOW).is_none(), "as high as the one that is held: nothing to follow yet");
        b.header(1, &other[1].0, true, 7);
        let f = b.next(&c[2].1, NOW).unwrap();
        assert_eq!((f.b.number, f.b.parent), (103, other[0].1.hash));
        assert_ne!(f.b.parent, c[2].1.hash, "not the child of what is held: the walk goes from any state to any other");
    }

    #[test]
    fn nothing_is_followed_that_has_another_block_in_the_final_ones_place() {
        let (b, _, last) = board(1);
        let c = chain_of(100, 6, [9; 32], 0);
        let other = chain_of(102, 6, c[1].1.hash, 0x80);
        for (raw, _) in c.iter().chain(&other) {
            b.header(1, raw, true, 5);
        }
        assert_eq!(b.next(&c[1].1, NOW).unwrap().b.hash, other[5].1.hash, "the higher branch, as long as nothing is final");
        assert_eq!(b.newest(0).unwrap().hash, other[5].1.hash);
        *last.lock().unwrap() = Some((103, c[3].1.hash));
        assert_eq!(b.newest(0).unwrap().hash, c[5].1.hash, "nor is a contract taken at one");
        let f = b.next(&c[3].1, NOW).unwrap();
        assert!(c.iter().any(|x| x.1.hash == f.b.hash), "{}", f.b.number);
        assert!(b.say().contains(&format!("\"final\":{{\"block\":103,\"hash\":\"0x{}\",\"ours\":true}}", hex(&c[3].1.hash))), "{}", b.say());
    }

    #[test]
    fn a_block_that_cannot_be_followed_is_let_be_after_some_tries() {
        let (b, ..) = board(1);
        let c = chain_of(100, 3, [9; 32], 0);
        b.header(1, &c[1].0, true, 5);
        assert_eq!((0..5).filter(|_| b.next(&c[0].1, NOW).is_some()).count(), TRIES as usize);
        b.header(1, &c[2].0, true, 6);
        assert_eq!(b.next(&c[0].1, NOW).unwrap().b.number, 102, "the next one is another matter");
    }

    #[test]
    fn a_node_that_names_what_nobody_knows_fills_no_memory_and_crowds_nobody_out() {
        let (b, ..) = board(2);
        let held = |b: &Board| b.inner.lock().unwrap().told.len();
        for i in 0..5000u64 {
            let hash = shard_base::keccak::keccak256(&i.to_be_bytes());
            b.named(1, &[(hash, i)], i);
            b.header(2, &header(i, hash, 3, 0), true, i);
        }
        assert_eq!(held(&b), 2 * LOOSE);
        b.newest(0);
        assert!(b.say().contains(&format!("\"refused\":{LOOSE},")), "{}", b.say());
        // others are heard all the same; and after a while it is forgotten
        let c = chain_of(6000, 2, [9; 32], 0);
        let later = 5000 + LOOSE_FOR.as_nanos() as u64;
        b.header(3, &c[1].0, true, 5000);
        b.header(4, &c[1].0, true, 5000);
        assert_eq!(b.next(&c[0].1, NOW).unwrap().b.number, 6001);
        b.named(1, &[([1; 32], 6002)], later);
        assert_eq!(held(&b), 2, "the block that stands, and the one just named");
        // of what stands so many blocks are kept
        for (raw, x) in &chain_of(7000, 2 * KEPT as u64, [9; 32], 0) {
            b.header(5, raw, true, later + x.number);
            b.header(6, raw, true, later + x.number);
            b.newest(0);
        }
        assert!(held(&b) <= KEPT + 1, "and the one that came last");
    }
}
