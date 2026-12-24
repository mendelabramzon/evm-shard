//! A chain's newest block by the word of its own nodes, where they tell each other of blocks (Polygon, BSC).
//!
//! On every session an [`Ear`] hears the blocks that its node names: each once, by its hash when the node has run it, or whole
//! before that. All of them write on one [`Board`] -- which block, named by whom, since when -- and ask the first two who name a
//! block for its header; if it does not come, by the clock, the next who named it. A header is held to the chain's [`Rule`]: who
//! may make a block, by which signature. What is followed is the highest block that several sessions named and that the rule lets
//! stand.
//!
//! What this is worth. The rule proves who made a block. That the network took it is the word of the nodes heard, and that it
//! stays is known only of a block that is final ([`Rule::last`]). So what is followed is built on that one, header by header: whoever
//! may make blocks can seal any number of them on parents that nobody ever heard of, and it costs him nothing. Where a header between
//! did not come it is asked for by its hash. Only as long as no block is there whose way down is known is one followed whose way
//! is not; and it is left for one that has it, higher or lower, as is one that turns out to have another in the final one's place.
//!
//! What a session may take of the place here is its share: whoever names more that nobody can follow is let go.

use crate::args::Args;
use crate::chain::{self, Block};
use crate::chains::Chain;
use crate::hex::{hex, short};
use crate::run::Found;
use shard_base::header::Header;
use shard_net::peer::{Start, MAX_HEADER};
use shard_net::{Ear, Peer};
use shard_p2p::nodes::Node;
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

/// What a chain's blocks are held to. (The header of every block that enough sessions named comes by, so that a rule can learn from
/// one what it needs for the next: where a header has the votes for the one before it, say.)
pub trait Rule: Send + Sync {
    /// A node of the chain that let this side in, before it counts as a session, and the block that it says is its newest: whatever
    /// the rule has to ask of the chain's own nodes is asked here, on the dial's thread (BSC's: the header that is trusted, by its
    /// hash, and those of the epochs since). An error: the node is of no use.
    fn meet(&self, _p: &mut Peer, _head: &Block) -> Result<(), &'static str> {
        Ok(())
    }
    /// Whether the chain's rules let this header be made by whoever signed it. `now`: seconds since 1970.
    fn judge(&self, h: &Header, now: u64) -> Result<(), Not>;
    /// The newest block that is known to be final, by its number and hash.
    fn last(&self) -> Option<(u64, [u8; 32])>;
    /// Another number than before if something came to be known by which a block that stood may stand no more (a turn that was
    /// taken over from below): those above the final one are then judged again.
    fn version(&self) -> u64 {
        0
    }
    /// Headers that it lacks, by where a run of them begins and how many there are: whichever session is free next is asked. (It
    /// says so once, and again when they have not come after a while.)
    fn wants(&self) -> Option<(Start, u64)> {
        None
    }
    /// A header that a node was asked for: because the rule wanted it, or for a block that was named.
    fn learn(&self, _h: &Header) {}
    /// When a block was made, in ms since 1970.
    fn time(&self, h: &Header) -> u64 {
        h.time().unwrap_or(0).saturating_mul(1000)
    }
    /// What there is to say of it all, as members of a JSON object (`"a":1,"b":2`).
    fn say(&self) -> String;
}

/// A header is asked of the first so many who name its block; and, as long as it has not come, of the next who did each time that
/// so much time went by; of all of them again after so much.
const ASKS: usize = 2;
const ASK_AGAIN: Duration = Duration::from_millis(250);
const ASK_ANEW: Duration = Duration::from_secs(2);
/// Blocks remembered; of those that do not stand (yet), or not on the final one as far as is known, how many that a session named,
/// whoever else did; and for how many of the chain's blocks one of them is kept (a minute at the most). A session that names only
/// what there is never has as many.
const KEPT: usize = 512;
const LOOSE: usize = 64;
const LOOSE_FOR: u32 = 40;
/// How far above the final block, or the highest that is linked to it, a header is asked for that nobody told of, because one that
/// was named is built on it. (With the blocks of [`LOOSE_FOR`] this is less than a session's share.)
const DOWN: u64 = 16;
/// What the rule could not say yet it is asked again after so long, then after twice that, to the second at the most.
const SOON: (Duration, Duration) = (Duration::from_millis(100), Duration::from_secs(1));
/// A block is tried this many times.
const TRIES: u32 = 3;
/// So many blocks' times are kept, to say how soon they are heard.
const TIMES: usize = 400;
/// No block to follow for so long: said, once.
const SILENT: Duration = Duration::from_secs(20);
/// Blocks that are refused are said no more often than this (their number is in the status): after a change of the chain's rules
/// that is not known here it would be every one.
const REFUSED: Duration = Duration::from_secs(10);
/// How often a session's ear looks at the board: which headers its node is to be asked for, and whether it is of any use.
const LOOK: Duration = Duration::from_millis(50);

struct Told {
    number: u64,
    /// The sessions that named it.
    by: Vec<u64>,
    /// When the first did, and when as many had as are enough (ns).
    first: u64,
    sure: Option<u64>,
    header: Option<(Block, Vec<u8>)>,
    /// The sessions that were asked for its header, and when the last was.
    asked: Vec<u64>,
    asked_at: Instant,
    /// Whether every header from the final block to this one was heard, and they lead from the one to the other (or this one is
    /// what that is built on).
    linked: bool,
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
    /// The block that is held, by its number and hash.
    held: (u64, [u8; 32]),
    /// The final block that others are linked to ([`Told::linked`]).
    last: Option<(u64, [u8; 32])>,
    /// What the rule knew when it was last asked ([`Rule::version`]).
    version: u64,
    /// The highest block that stands; and how long after their time blocks were first heard, and heard of enough (ms).
    best: u64,
    times: VecDeque<(f64, f64)>,
    /// Since when a block to follow is waited for, when that was last asked, and whether it was said that none comes.
    waits: Option<Instant>,
    asked: Option<Instant>,
    said: bool,
    /// Nothing to follow came for long, whoever is listened to: all who had their time are let go for others.
    deaf: bool,
    /// How many blocks each session named beyond its share.
    over: HashMap<u64, usize>,
    /// The nodes behind the sessions, until a block that one of them named is final: then it is written down ([`Board::held`]).
    nodes: HashMap<u64, String>,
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
    /// `--remember FILE`: the nodes that named the chain's blocks, to be knocked at first another time.
    remember: Option<String>,
    inner: Mutex<Inner>,
    news: Condvar,
    sessions: AtomicU64,
}

impl Board {
    /// `--named N` (else what the chain's entry says): so many sessions name a block before it is followed. `--remember FILE`.
    pub fn new(a: &Args, chain: &'static Chain, rule: Box<dyn Rule>) -> Arc<Board> {
        Arc::new(Board {
            chain,
            forks: chain.fork_ids(a),
            rule,
            enough: a.num("--named", chain.named).max(1) as usize,
            remember: a.get("--remember").map(str::to_string),
            inner: Mutex::default(),
            news: Condvar::new(),
            sessions: AtomicU64::new(0),
        })
    }

    /// How long a block is remembered that does not stand, or whose way down to the final one is not known.
    fn loose(&self) -> Duration {
        (LOOSE_FOR * self.chain.block).min(Duration::from_secs(60))
    }

    /// A node is of no use whose head is older than this when it lets this side in, or that is so far behind what is final; nor are
    /// all of them if for so long none named a block to follow.
    fn old(&self) -> Duration {
        self.loose().max(Duration::from_secs(20))
    }

    /// A node that let this side in: whether it is of this chain and has its head. If so its blocks are heard from now on.
    pub fn greet(self: &Arc<Self>, p: &mut Peer, node: &Node) -> Result<(), &'static str> {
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
        // (where the chain itself stands still there are no newer ones)
        let best = self.inner.lock().unwrap().best;
        if b.time.saturating_add(self.old().as_secs()) < now / 1_000_000_000 && (best == 0 || b.number < best) {
            return Err("its head is old");
        }
        self.rule.meet(p, &b)?;
        if Header::read(&raw[0]).is_none_or(|h| matches!(self.rule.judge(&h, now / 1_000_000_000), Err(Not::Ever(_)))) {
            return Err("its head is nobody's block");
        }
        let id = self.sessions.fetch_add(1, Relaxed) + 1;
        self.inner.lock().unwrap().nodes.insert(id, node.enode());
        self.header(id, &raw[0], true, now);
        p.listen(Box::new(self.ear(id, b.number)));
        Ok(())
    }

    /// The ear of session `id`, whose node's head is block `newest`.
    fn ear(self: &Arc<Self>, id: u64, newest: u64) -> Listener {
        Listener { board: self.clone(), id, newest, rose: Instant::now(), since: Instant::now(), looked: Instant::now(), spent: false }
    }

    /// Session `id` names blocks: those whose headers it is to be asked for.
    fn named(&self, id: u64, blocks: &[([u8; 32], u64)], now: u64) -> Vec<[u8; 32]> {
        let (mut g, mut ask) = (self.inner.lock().unwrap(), Vec::new());
        g.forget(now, self.loose());
        for (hash, number) in blocks {
            if !g.room(hash, id) {
                continue;
            }
            let t = g.told.entry(*hash).or_insert_with(|| Told::new(*number, now));
            t.name(id, now, self.enough);
            if t.ask(id) {
                ask.push(*hash);
            }
        }
        drop(g);
        self.news.notify_all();
        ask
    }

    /// A header, by session `id`. `sent`: it names the block by it; else it is the answer to being asked, which is shown to the
    /// rule and taken here only of a block that was named.
    fn header(&self, id: u64, raw: &[u8], sent: bool, now: u64) {
        // (before anything else is done with it: a message has room for one of 16 MB, and what is taken here stays for a while)
        let Some(b) = Some(raw).filter(|r| r.len() <= MAX_HEADER).and_then(chain::read) else { return };
        if let (false, Some(h)) = (sent, Header::read(raw)) {
            self.rule.learn(&h);
        }
        let mut g = self.inner.lock().unwrap();
        g.forget(now, self.loose());
        let room = sent && g.room(&b.hash, id);
        if !room && !g.told.contains_key(&b.hash) {
            return;
        }
        let t = g.told.entry(b.hash).or_insert_with(|| Told::new(b.number, now));
        if room {
            t.name(id, now, self.enough);
        }
        if t.header.is_none() {
            // (its number is what the header says, whatever was said before it came)
            (t.number, t.header) = (b.number, Some((b, raw.to_vec())));
        }
        drop(g);
        self.news.notify_all();
    }

    /// The next block to follow after `head`, waited for up to `wait`: the best there is ([`Board::best`]) -- or, if there are few
    /// between ([`Chain::behind`]), the first of those that lead to it, so that one after the other is followed.
    pub fn next(&self, head: &Block, wait: Duration) -> Option<Found> {
        let until = Instant::now() + wait;
        let mut g = self.inner.lock().unwrap();
        g.held = (head.number, head.hash);
        // (whoever asks was busy with a block for a while: only from now on does it wait)
        if g.asked.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
            g.waits = Some(Instant::now());
        }
        loop {
            if let Some(hash) = self.choose(&mut g) {
                (g.waits, g.said, g.deaf) = (Some(Instant::now()), false, false);
                let t = g.told.get_mut(&hash).unwrap();
                t.tried += 1;
                let b = t.header.as_ref().unwrap().0.clone();
                return Some(Found { jumped: b.number != head.number + 1, heard: Some(t.first), b, list: None });
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                let quiet = g.waits.map_or(Duration::ZERO, |t| t.elapsed());
                g.asked = Some(Instant::now());
                if quiet >= SILENT && !std::mem::replace(&mut g.said, true) {
                    println!("no block to follow after {} for {} s: {}", head.number, SILENT.as_secs(), g.why(self.enough));
                }
                // (a final block that is above the held one, and nobody named it: that is no chain that stands still)
                let missed = self.rule.last().is_some_and(|l| l.0 > head.number);
                g.deaf = quiet >= if missed { self.old() / 2 } else { self.old() };
                return None;
            }
            // (what does not stand yet is looked at again in a moment)
            g = self.news.wait_timeout(g, left.min(Duration::from_millis(50))).unwrap().0;
        }
    }

    fn choose(&self, g: &mut Inner) -> Option<[u8; 32]> {
        self.look(g);
        let (held, astray) = (g.held, self.astray(g, g.held));
        let (hash, number) = self.best(g, held, astray, TRIES)?;
        if number > g.best {
            // a new highest block: how soon it was heard, once
            let t = &g.told[&hash];
            let born = t.header.as_ref().and_then(|(_, raw)| Header::read(raw)).map_or(0, |h| self.rule.time(&h)) as f64;
            let times = (t.first as f64 / 1e6 - born, t.sure.unwrap_or(t.first) as f64 / 1e6 - born);
            // (the first is the head of a node that just let this side in)
            if g.best > 0 {
                g.times.push_back(times);
            }
            if g.times.len() > TIMES {
                g.times.pop_front();
            }
        }
        // (what was left was no block of the chain's)
        g.best = if astray { number } else { g.best.max(number) };
        // (its forebears stand by it: whoever made it made it on them)
        let first = if number <= held.0 + self.chain.behind { g.above(&hash, held.0 + 1) } else { None };
        Some(first.filter(|h| g.told.get(h).is_some_and(|t| t.header.is_some() && t.tried < TRIES)).unwrap_or(hash))
    }

    /// Whether a block may be followed as far as the rule and the sessions go.
    fn good(&self, t: &Told) -> bool {
        t.stands == Some(true) && t.by.len() >= self.enough
    }

    /// When the last block was first heard of that is built on the final one and may be followed (ns).
    fn alive(&self, g: &Inner) -> Option<u64> {
        g.told.values().filter(|t| t.linked && self.good(t)).map(|t| t.first).max()
    }

    /// The highest block that may be followed and that was not tried so many times, if it is a better one than `from`: a higher one --
    /// or, if that one is `astray`, any other that is on the chain. Of two at one height it is the one heard first.
    ///
    /// One whose way down to the final block is not known counts only if none is there of which it is, or if none was heard of for a
    /// while: else the chain would be lost sight of, until a later one is final, if a header between is missing that nobody gives.
    fn best(&self, g: &Inner, from: (u64, [u8; 32]), astray: bool, tries: u32) -> Option<([u8; 32], u64)> {
        let any = self.alive(g).is_none_or(|t| shard_base::now_ns().saturating_sub(t) >= (self.old() / 2).as_nanos() as u64);
        let better = |h: &[u8; 32], t: &Told| if t.linked { t.number > from.0 || (astray && *h != from.1) } else { any && t.number > from.0 };
        let good = g.told.iter().filter(|(h, t)| self.good(t) && t.tried < tries && better(h, t));
        good.max_by_key(|(_, t)| (t.number, u64::MAX - t.first)).map(|(h, t)| (*h, t.number))
    }

    /// Whether a block (the one that is held, or that a contract is taken at) is to be left for one that is on the chain, even a lower
    /// one: the final block has another in its place; or its rule lets it stand no more; or what it is built on was not heard in
    /// time, while blocks came after it that are built on the final one.
    fn astray(&self, g: &Inner, b: (u64, [u8; 32])) -> bool {
        let (Some(last), t) = (g.last, g.told.get(&b.1)) else { return false };
        let first = t.map_or(0, |t| t.first);
        let late = || shard_base::now_ns().saturating_sub(first) >= ASK_ANEW.as_nanos() as u64;
        g.on(b, last) == Some(false)
            || t.is_some_and(|t| t.header.is_some() && !t.why.is_empty())
            // (nor is it said of the block that the last run held, before this one followed any: the first node may be behind it)
            || (b.0 > last.0 && (g.best > 0 || b != g.held) && !t.is_some_and(|t| t.linked) && late() && self.alive(g).is_some_and(|x| x > first))
    }

    /// Every block that it is time for is held to the rule, once enough sessions named it, and those above the final block to that.
    fn look(&self, g: &mut Inner) {
        let (now, last, version) = (shard_base::now_ns() / 1_000_000_000, self.rule.last(), self.rule.version());
        if std::mem::replace(&mut g.version, version) != version {
            g.told.values_mut().filter(|t| t.stands == Some(true) && last.is_none_or(|l| t.number > l.0)).for_each(Told::anew);
        }
        let judged = g.told.iter_mut().filter(|(_, t)| t.by.len() >= self.enough);
        let refused: Vec<(u64, [u8; 32], String)> = judged.filter_map(|(h, t)| t.judge(&*self.rule, now).then(|| (t.number, *h, t.why.clone()))).collect();
        for (number, hash, why) in refused {
            g.refuse(|| format!("#{number} ({}): refused: {why}", short(&hash)));
        }
        // (by now it may have learnt of a later one from these; and one that was final is, whatever the rule knows now)
        let Some(last) = g.last.into_iter().chain(self.rule.last()).max_by_key(|l| l.0) else { return };
        g.link(last);
        let against: Vec<[u8; 32]> = g.told.iter().filter(|(h, t)| t.stands == Some(true) && !t.linked && t.number >= last.0 && g.on((t.number, **h), last) == Some(false)).map(|(h, _)| *h).collect();
        for h in against {
            let t = g.told.get_mut(&h).unwrap();
            t.stands = Some(false);
            t.why = format!("it is not built on the final block {} ({})", last.0, short(&last.1));
            let (number, why) = (t.number, t.why.clone());
            g.refuse(|| format!("#{number} ({}): not followed: {why}", short(&h)));
        }
        g.down(last.0, self.enough);
    }

    /// The highest block that may be followed, if it is a better one to take a contract at than `than`: higher, or on the chain if
    /// that one is not ([`Board::astray`]).
    pub fn newest(&self, than: &Block) -> Option<Block> {
        let mut g = self.inner.lock().unwrap();
        self.look(&mut g);
        let than = (than.number, than.hash);
        let (best, _) = self.best(&g, than, self.astray(&g, than), u32::MAX)?;
        g.told[&best].header.as_ref().map(|(b, _)| b.clone())
    }

    /// Block `b` is what is held now. Who named the final one (as long as none is known: this one) is a node of the chain, and is
    /// written down as one to begin with another time: that a node lets this side in is no sign of that.
    pub fn held(&self, b: &Block) {
        let last = self.rule.last();
        let known: Vec<String> = {
            let mut g = self.inner.lock().unwrap();
            g.held = (b.number, b.hash);
            let by = g.told.get(&last.map_or(b.hash, |l| l.1)).map_or(Vec::new(), |t| t.by.clone());
            by.iter().filter_map(|id| g.nodes.remove(id)).collect()
        };
        for node in known {
            self.remember.iter().for_each(|file| crate::pool::remember(file, &node));
        }
    }

    /// When a block was made, in seconds since 1970, as closely as its header says it.
    pub fn time(&self, b: &Block) -> f64 {
        let g = self.inner.lock().unwrap();
        let h = g.told.get(&b.hash).and_then(|t| Header::read(&t.header.as_ref()?.1));
        h.map_or(b.time as f64, |h| self.rule.time(&h) as f64 / 1e3)
    }

    /// As the status and the door have it: the newest block by its maker's seal, the newest that is final and whether what is held is
    /// on one chain with it, how soon blocks are heard, and what the rule adds.
    pub fn say(&self) -> String {
        let (g, last) = (self.inner.lock().unwrap(), self.rule.last());
        let top = g.told.iter().filter(|(_, t)| t.stands == Some(true)).max_by_key(|(_, t)| (t.linked, t.number));
        let proposed = top.map_or("null".into(), |(h, t)| format!("{{\"block\":{},\"hash\":\"0x{}\",\"named_by\":{}}}", t.number, hex(h), t.by.len()));
        // (known where every header between was heard)
        let last = last.map_or("null".into(), |l| format!("{{\"block\":{},\"hash\":\"0x{}\",\"ours\":{}}}", l.0, hex(&l.1), g.on(g.held, l).map_or("null".into(), |x| x.to_string())));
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
        Told { number, by: Vec::new(), first: now, sure: None, header: None, asked: Vec::new(), asked_at: Instant::now(), linked: false, stands: None, why: String::new(), again: Instant::now(), wait: SOON.0 / 2, tried: 0 }
    }

    fn name(&mut self, id: u64, now: u64, enough: usize) {
        if !self.by.contains(&id) {
            self.by.push(id);
            if self.by.len() == enough {
                self.sure = Some(now);
            }
        }
    }

    /// Whether session `id`, which named it, is to be asked for its header now: noted as asked.
    fn ask(&mut self, id: u64) -> bool {
        if self.header.is_some() {
            return false;
        }
        let since = self.asked_at.elapsed();
        if since >= ASK_ANEW {
            self.asked.clear();
        }
        let now = !self.asked.contains(&id) && (self.asked.len() < ASKS || since >= ASK_AGAIN);
        if now {
            self.asked.push(id);
            self.asked_at = Instant::now();
        }
        now
    }

    /// To be judged again, now.
    fn anew(&mut self) {
        (self.stands, self.again, self.wait) = (None, Instant::now(), SOON.0 / 2);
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
    /// Whether a block stands on the final one, as far as is known (as long as none is known to be final: whether it stands).
    fn firm(&self, t: &Told) -> bool {
        t.stands == Some(true) && (t.linked || self.last.is_none())
    }

    /// How many blocks session `id` named that are not firm, or not yet.
    fn loose(&self, id: u64) -> usize {
        self.told.values().filter(|t| !self.firm(t) && t.by.contains(&id)).count()
    }

    /// Whether session `id` may name a block. What is firm it may; of what is not, or not yet, it has its share and no more,
    /// whoever names the same: two who are one party would else have no bound together. Whoever goes beyond it is counted.
    fn room(&mut self, hash: &[u8; 32], id: u64) -> bool {
        let known = self.told.get(hash).is_some_and(|t| self.firm(t) || t.by.contains(&id));
        let room = known || self.loose(id) < LOOSE;
        if !room {
            *self.over.entry(id).or_default() += 1;
        }
        room
    }

    /// Finds which blocks are linked to the final one ([`Told::linked`]). What is linked stays so until another is final, though
    /// a header between is forgotten.
    fn link(&mut self, last: (u64, [u8; 32])) {
        if self.last.replace(last) != Some(last) {
            self.told.values_mut().for_each(|t| t.linked = false);
        }
        let mut at = last.1;
        while let Some(t) = self.told.get_mut(&at).filter(|t| !t.linked) {
            let Some((b, _)) = &t.header else { break };
            (t.linked, at) = (true, b.parent);
        }
        let above = |(h, t): (&[u8; 32], &Told)| t.header.as_ref().filter(|(b, _)| b.number > last.0 && !t.linked && t.stands != Some(false)).map(|(b, _)| (b.number, *h, b.parent));
        let mut up: Vec<(u64, [u8; 32], [u8; 32])> = self.told.iter().filter_map(above).collect();
        up.sort_unstable();
        for (number, hash, parent) in up {
            let on = if number == last.0 + 1 { parent == last.1 } else { self.told.get(&parent).is_some_and(|p| p.linked && p.stands != Some(false) && p.number + 1 == number) };
            self.told.get_mut(&hash).unwrap().linked = on;
        }
    }

    /// What a block a little above the final one (`last`) is built on, and nobody told of, is asked for by its hash: of those who named
    /// the block, since who has one has the one before it. So the headers between come one after the other until it is linked.
    fn down(&mut self, last: u64, enough: usize) {
        let missing = |h: &[u8; 32]| self.told.get(h).is_none_or(|t| t.header.is_none());
        // (or above the highest that is linked: if nothing became final for long that is far away from the final one)
        let top = self.told.values().filter(|t| t.linked).map(|t| t.number).fold(last, u64::max);
        let near = |n: u64| n > last + 1 && (n <= last + DOWN || (n > top && n <= top + DOWN));
        let near = self.told.values().filter(|t| t.stands == Some(true) && !t.linked && near(t.number));
        let wanted: Vec<([u8; 32], u64, Vec<u64>)> = near.filter_map(|t| t.header.as_ref().filter(|(b, _)| missing(&b.parent)).map(|(b, _)| (b.parent, b.number - 1, t.by.clone()))).collect();
        for (hash, number, by) in wanted {
            for id in by {
                // (as part of their share, but nothing that they did)
                if self.told.get(&hash).is_none_or(|t| !t.by.contains(&id)) && self.loose(id) < LOOSE {
                    let now = shard_base::now_ns();
                    self.told.entry(hash).or_insert_with(|| Told::new(number, now)).name(id, now, enough);
                }
            }
        }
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

    /// Whether two blocks are of one chain, the one built on the other, as far as every header between was heard.
    fn on(&self, a: (u64, [u8; 32]), b: (u64, [u8; 32])) -> Option<bool> {
        let (high, low) = if a.0 >= b.0 { (a, b) } else { (b, a) };
        if high.0 == low.0 {
            return Some(high.1 == low.1);
        }
        self.above(&high.1, low.0).map(|x| x == low.1)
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
            _ if t.by.len() < enough => format!("{enough} are to name it"),
            (Some(true), _) if !self.firm(t) => "what it is built on is not known".to_string(),
            (Some(true), _) => "it stands".to_string(),
            _ => t.why.clone(),
        };
        format!("the newest is #{}, named by {} sessions: {how}", t.number, t.by.len())
    }

    /// What is not firm is let go of after a while (`loose`); and if there are too many, first what has no header, then what is not
    /// firm, and the blocks that are last, of each the oldest first.
    fn forget(&mut self, now: u64, loose: Duration) {
        let none = self.last.is_none();
        self.told.retain(|_, t| (t.stands == Some(true) && (t.linked || none)) || now.saturating_sub(t.first) < loose.as_nanos() as u64);
        if self.told.len() > KEPT {
            let mut all: Vec<(bool, bool, u64, [u8; 32])> = self.told.iter().map(|(h, t)| (self.firm(t), t.header.is_some(), t.first, *h)).collect();
            all.sort_unstable();
            for (.., h) in &all[..all.len() - KEPT * 3 / 4] {
                self.told.remove(h);
            }
        }
    }
}

/// One session's ear.
struct Listener {
    board: Arc<Board>,
    id: u64,
    /// The highest block that its node named, and when that was; and since when it is listened to.
    newest: u64,
    rose: Instant,
    since: Instant,
    /// When it last looked at the board, and whether the session was of no use then.
    looked: Instant,
    spent: bool,
}

impl Listener {
    /// Its node names a block.
    fn rises(&mut self, number: u64) {
        if number > self.newest {
            (self.newest, self.rose) = (number, Instant::now());
        }
    }

    /// Of no use: it names more than its share, again and again; or it had its time, and its node is far behind what is final, or
    /// stands still while others go on, or nobody who is listened to has a block to follow.
    fn spent(&self, g: &Inner) -> bool {
        let (b, old) = (&self.board, self.board.old());
        let behind = (old.as_millis() / b.chain.block.as_millis()) as u64;
        // (behind what is held only where none is known to be final: whoever may make a block could name one far ahead, and have
        // all the others let go)
        let there = b.rule.last().map_or(g.held.0, |l| l.0);
        // (what is final may stand still for hours where another chain says it: then a node that stopped is known by that it names none)
        let still = self.rose.elapsed() > old && g.held.0 > self.newest;
        g.over.get(&self.id).is_some_and(|n| *n > LOOSE) || (self.since.elapsed() > old && (g.deaf || still || there > self.newest.saturating_add(behind)))
    }
}

impl Ear for Listener {
    fn named(&mut self, blocks: &[([u8; 32], u64)]) -> Vec<[u8; 32]> {
        self.rises(blocks.iter().map(|b| b.1).fold(0, u64::max));
        self.board.named(self.id, blocks, shard_base::now_ns())
    }

    fn header(&mut self, raw: &[u8], sent: bool) {
        if let (true, Some(n)) = (sent, Header::read(raw).and_then(|h| h.number())) {
            self.rises(n);
        }
        self.board.header(self.id, raw, sent, shard_base::now_ns());
    }

    fn wants(&mut self) -> Vec<(Start, u64)> {
        // (a look at the board costs a lock: now and then is enough)
        if self.looked.elapsed() < LOOK {
            return Vec::new();
        }
        let board = self.board.clone();
        let Ok(mut g) = board.inner.try_lock() else { return Vec::new() };
        (self.looked, self.spent) = (Instant::now(), self.spent(&g));
        let id = self.id;
        let mut all: Vec<(Start, u64)> = g.told.iter_mut().filter(|(_, t)| t.header.is_none() && t.by.contains(&id)).filter_map(|(h, t)| t.ask(id).then_some((Start::Hash(*h), 1))).collect();
        drop(g);
        all.extend(board.rule.wants());
        all
    }

    fn tired(&self) -> bool {
        self.spent
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Ok(mut g) = self.board.inner.lock() {
            g.over.remove(&self.id);
            g.nodes.remove(&self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shard_base::rlp;
    use std::sync::atomic::AtomicBool;

    /// Who may make a block here is said by the first byte of its `extraData`: 1 may, 2 not yet, 3 never. `turned`: from now on 1
    /// may no more (not yet), and 4 may.
    #[derive(Default)]
    struct Made {
        known: Arc<AtomicBool>,
        turned: Arc<AtomicU64>,
        last: Arc<Mutex<Option<(u64, [u8; 32])>>>,
    }

    impl Rule for Made {
        fn judge(&self, h: &Header, _: u64) -> Result<(), Not> {
            match h.fields[12].body {
                [1] if self.turned.load(Relaxed) == 0 => Ok(()),
                [4] if self.turned.load(Relaxed) > 0 => Ok(()),
                [1 | 4] => Err(Not::Yet("it is another's turn".into())),
                [2] if self.known.load(Relaxed) => Ok(()),
                [2] => Err(Not::Yet("whose turn it is is not known".into())),
                _ => Err(Not::Ever("sealed by nobody".into())),
            }
        }
        fn last(&self) -> Option<(u64, [u8; 32])> {
            *self.last.lock().unwrap()
        }
        fn version(&self) -> u64 {
            self.turned.load(Relaxed)
        }
        fn say(&self) -> String {
            "\"rule\":1".into()
        }
    }

    /// A header of the given number on `parent`, made by `who`; `salt` makes another of the same place.
    fn header(number: u64, parent: [u8; 32], who: u8, salt: u8) -> Vec<u8> {
        header_with(number, parent, &[who], salt)
    }

    fn header_with(number: u64, parent: [u8; 32], extra: &[u8], salt: u8) -> Vec<u8> {
        let (mut f, mut out) = (Vec::new(), Vec::new());
        for (i, len) in [32usize, 32, 20, 32, 32, 32, 256].into_iter().enumerate() {
            rlp::put_bytes(&if i == 0 { parent.to_vec() } else { vec![if i == 3 { number as u8 ^ salt } else { 0 }; len] }, &mut f);
        }
        for n in [1, number, 30_000_000, 21_000, 1_798_000_000 + number] {
            rlp::put_num(n, &mut f);
        }
        rlp::put_bytes(extra, &mut f);
        rlp::put_bytes(&[0; 32], &mut f);
        rlp::put_bytes(&[0; 8], &mut f);
        rlp::put_num(7, &mut f);
        rlp::put_list(&f, &mut out);
        out
    }

    fn board(enough: usize) -> (Arc<Board>, Arc<AtomicBool>, Arc<Mutex<Option<(u64, [u8; 32])>>>) {
        let (b, known, _, last) = board_of(enough, None);
        (b, known, last)
    }

    #[allow(clippy::type_complexity)]
    fn board_of(enough: usize, remember: Option<String>) -> (Arc<Board>, Arc<AtomicBool>, Arc<AtomicU64>, Arc<Mutex<Option<(u64, [u8; 32])>>>) {
        let rule = Made::default();
        let (known, turned, last) = (rule.known.clone(), rule.turned.clone(), rule.last.clone());
        let b = Board { chain: crate::chains::of(137), forks: Vec::new(), rule: Box::new(rule), enough, remember, inner: Mutex::default(), news: Condvar::new(), sessions: AtomicU64::new(0) };
        (Arc::new(b), known, turned, last)
    }

    /// An instant so long ago.
    fn ago(secs: u64) -> Instant {
        Instant::now().checked_sub(Duration::from_secs(secs)).unwrap()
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

    /// The highest block that may be followed.
    fn top(b: &Board) -> Option<Block> {
        b.newest(&Block::default())
    }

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
        assert_eq!(top(&b).unwrap().hash, other[5].1.hash);
        *last.lock().unwrap() = Some((103, c[3].1.hash));
        assert_eq!(top(&b).unwrap().hash, c[5].1.hash, "nor is a contract taken at one");
        assert_eq!(b.newest(&other[5].1).unwrap().hash, c[5].1.hash, "nor taken further at a lower one's cost: it is left");
        let f = b.next(&c[3].1, NOW).unwrap();
        assert!(c.iter().any(|x| x.1.hash == f.b.hash), "{}", f.b.number);
        assert!(b.say().contains(&format!("\"final\":{{\"block\":103,\"hash\":\"0x{}\",\"ours\":true}}", hex(&c[3].1.hash))), "{}", b.say());
    }

    #[test]
    fn a_sealed_block_on_a_parent_that_nobody_knows_is_not_followed_beside_the_chain() {
        let (b, _, last) = board(1);
        let (c, now) = (chain_of(100, 6, [9; 32], 0), shard_base::now_ns());
        *last.lock().unwrap() = Some((102, c[2].1.hash));
        for (raw, _) in &c[2..5] {
            b.header(1, raw, true, now);
        }
        // whoever may make a block can seal one far ahead, on nothing that anybody ever heard of
        b.header(2, &header(160, [8; 32], 1, 0), true, now);
        assert_eq!(b.next(&c[3].1, NOW).unwrap().b.hash, c[4].1.hash);
        assert!(b.next(&c[4].1, NOW).is_none() && b.newest(&c[4].1).is_none(), "not even when there is nothing else");
        assert!(b.say().contains("\"proposed\":{\"block\":104,"), "{}", b.say());
        // but if no block came for long whose way down is known: then the chain may have gone on without this side's knowing how
        b.inner.lock().unwrap().told.values_mut().filter(|t| t.linked).for_each(|t| t.first -= (b.old() / 2).as_nanos() as u64);
        assert_eq!(b.next(&c[4].1, NOW).unwrap().b.number, 160);
        b.header(1, &c[5].0, true, now);
        assert!(b.newest(&c[5].1).is_none(), "and it is over with the chain's next block");
    }

    #[test]
    fn a_held_block_whose_way_down_did_not_come_is_left_for_a_lower_one_that_is_on_the_chain() {
        let (c, now) = (chain_of(100, 6, [9; 32], 0), shard_base::now_ns());
        let lie = header(160, [8; 32], 1, 0);
        let lied = chain::read(&lie).unwrap();
        for (since, left) in [(ASK_ANEW, true), (Duration::ZERO, false)] {
            let (b, _, last) = board(1);
            *last.lock().unwrap() = Some((102, c[2].1.hash));
            // all that is named when this side begins
            b.header(2, &lie, true, now - since.as_nanos() as u64);
            assert_eq!((b.next(&c[0].1, NOW).unwrap().b.number, top(&b).unwrap().number), (160, 160));
            b.held(&lied);
            assert!(b.next(&lied, NOW).is_none());
            for (raw, _) in &c[2..5] {
                b.header(1, raw, true, now + 1);
            }
            // (at once would be too soon: the headers between may be on their way)
            let (next, newest) = (b.next(&lied, NOW), b.newest(&lied));
            assert_eq!((next.map(|f| f.b.hash), newest.map(|b| b.hash)), (left.then_some(c[4].1.hash), left.then_some(c[4].1.hash)));
            assert!(b.say().contains("\"ours\":null"), "{}", b.say());
        }
    }

    #[test]
    fn the_block_of_the_last_run_is_not_left_for_the_lower_head_of_a_node_that_is_behind() {
        let (b, _, last) = board(1);
        let (c, now) = (chain_of(100, 9, [9; 32], 0), shard_base::now_ns());
        *last.lock().unwrap() = Some((102, c[2].1.hash));
        for (raw, _) in &c[3..5] {
            b.header(1, raw, true, now);
        }
        assert!(b.next(&c[7].1, NOW).is_none(), "#107 is held, and the first node has #104");
        for (raw, _) in &c[5..] {
            b.header(2, raw, true, now);
        }
        assert_eq!(b.next(&c[7].1, NOW).unwrap().b.hash, c[8].1.hash);
    }

    #[test]
    fn what_a_named_block_is_built_on_is_asked_of_those_who_named_it_until_it_is_linked() {
        let (b, _, last) = board(1);
        let c = chain_of(100, 32, [9; 32], 0);
        let mut ears = [b.ear(1, 100), b.ear(2, 100), b.ear(3, 100)];
        let asked = |e: &mut Listener| -> Vec<[u8; 32]> {
            e.looked = ago(1);
            e.wants().into_iter().filter_map(|(from, _)| if let Start::Hash(h) = from { Some(h) } else { None }).collect()
        };
        *last.lock().unwrap() = Some((101, c[1].1.hash));
        // the last of them named by two, and nobody told of those between
        Ear::header(&mut ears[0], &c[5].0, true);
        Ear::header(&mut ears[1], &c[5].0, true);
        assert_eq!(b.next(&c[1].1, NOW).unwrap().b.number, 105, "nothing better is known");
        for at in [4, 3] {
            assert_eq!(asked(&mut ears[2]), Vec::<[u8; 32]>::new(), "one who did not name it may not have it");
            assert_eq!([asked(&mut ears[0]), asked(&mut ears[1])], [[c[at].1.hash], [c[at].1.hash]]);
            Ear::header(&mut ears[1], &c[at].0, false);
            top(&b);
        }
        asked(&mut ears[0]);
        Ear::header(&mut ears[0], &c[2].0, false);
        // linked: from now on it is what others are set against
        b.header(3, &header(150, [8; 32], 1, 0), true, shard_base::now_ns());
        assert_eq!(top(&b).unwrap().number, 105);
        assert!(ears.iter_mut().all(|e| asked(e).is_empty()), "of one far above the final one nothing is asked");
        assert_eq!(b.next(&c[3].1, NOW).unwrap().b.number, 104, "and those between are followed one by one");
        // nothing became final for long, and the blocks went on: where they end it is the same
        for (raw, _) in &c[6..30] {
            Ear::header(&mut ears[0], raw, true);
        }
        top(&b);
        Ear::header(&mut ears[1], &c[31].0, true);
        assert_eq!(top(&b).unwrap().number, 129, "one is missing");
        assert_eq!((asked(&mut ears[0]), asked(&mut ears[1])), (vec![], vec![c[30].1.hash]));
    }

    #[test]
    fn sealed_blocks_on_nothing_have_their_share_and_nobody_else_is_let_go_for_them() {
        let (b, _, last) = board(1);
        let c = chain_of(100, 40, [9; 32], 0);
        let (mut liar, mut honest) = (b.ear(1, 100), [b.ear(2, 100), b.ear(3, 100)]);
        honest.iter_mut().for_each(|e| e.since = ago(100));
        let (mut head, mut n) = (c[0].1.clone(), 0u64);
        for i in 1..c.len() {
            let (raw, x) = &c[i];
            *last.lock().unwrap() = Some((x.number - 1, c[i - 1].1.hash));
            for _ in 0..100 {
                n += 1;
                Ear::header(&mut liar, &header(x.number + 2 + n % 200, shard_base::keccak::keccak256(&n.to_be_bytes()), 1, 0), true);
            }
            honest.iter_mut().for_each(|e| Ear::header(e, raw, true));
            assert_eq!(b.next(&head, NOW).map(|f| f.b.number), Some(x.number));
            b.held(x);
            head = x.clone();
        }
        assert!(gone(&mut liar) && !honest.iter_mut().any(gone));
        assert!(b.inner.lock().unwrap().told.len() <= c.len() + LOOSE);
    }

    #[test]
    fn a_header_longer_than_any_is_not_kept() {
        let (b, ..) = board(1);
        for (len, kept) in [(15_000, 1), (17_000, 0), (1 << 20, 0)] {
            b.header(1, &header_with(101, [9; 32], &vec![1; len], 0), true, 5);
            assert_eq!(std::mem::take(&mut b.inner.lock().unwrap().told).len(), kept, "{len}");
        }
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
        top(&b);
        assert!(b.say().contains("\"refused\":0,"), "what one session names is not even looked at: {}", b.say());
        // others are heard all the same; and after a while it is forgotten
        let c = chain_of(6000, 2, [9; 32], 0);
        let later = 5000 + b.loose().as_nanos() as u64;
        b.header(3, &c[1].0, true, 5000);
        b.header(4, &c[1].0, true, 5000);
        assert_eq!(b.next(&c[0].1, NOW).unwrap().b.number, 6001);
        b.named(1, &[([1; 32], 6002)], later);
        assert_eq!(held(&b), 2, "the block that stands, and the one just named");
        // of what stands so many blocks are kept
        for (raw, x) in &chain_of(7000, 2 * KEPT as u64, [9; 32], 0) {
            b.header(5, raw, true, later + x.number);
            b.header(6, raw, true, later + x.number);
            top(&b);
        }
        assert!(held(&b) <= KEPT + 1, "and the one that came last");
    }

    #[test]
    fn two_who_name_the_same_rubbish_crowd_nobody_out_either_and_are_let_go() {
        let (b, ..) = board(2);
        let c = chain_of(100, 40, [9; 32], 0);
        let mut liars = [b.ear(1, 100), b.ear(2, 100)];
        let mut honest = [b.ear(3, 100), b.ear(4, 100)];
        let (mut head, mut n) = (c[0].1.clone(), 0u64);
        for (raw, x) in &c[1..] {
            honest.iter_mut().for_each(|e| {
                Ear::named(e, &[(x.hash, x.number)]);
            });
            // before the header is there: six hundred names more, by both
            for _ in 0..600 {
                n += 1;
                liars.iter_mut().for_each(|e| {
                    Ear::named(e, &[(shard_base::keccak::keccak256(&n.to_be_bytes()), x.number)]);
                });
            }
            Ear::header(&mut honest[0], raw, false);
            assert_eq!(b.next(&head, NOW).map(|f| f.b.number), Some(x.number));
            head = x.clone();
        }
        assert!(liars.iter_mut().all(gone) && !honest.iter_mut().any(gone));
        // what was counted of a session goes with it
        drop(liars);
        assert!(b.inner.lock().unwrap().over.is_empty());
    }

    #[test]
    fn a_header_that_does_not_come_is_asked_of_the_next_who_named_the_block_by_the_clock() {
        let (b, ..) = board(2);
        let c = chain_of(100, 2, [9; 32], 0);
        let hash = c[1].1.hash;
        let mut ears = [b.ear(1, 100), b.ear(2, 100), b.ear(3, 100), b.ear(4, 100)];
        // the first two are asked, and keep silent; the others name it at the same moment, and once only
        let asked: Vec<usize> = ears.iter_mut().map(|e| Ear::named(e, &[(hash, 101)]).len()).collect();
        assert_eq!(asked, [1, 1, 0, 0]);
        let look = |e: &mut Listener| {
            e.looked = ago(1);
            e.wants().iter().map(|(from, n)| matches!(from, Start::Hash(h) if *h == hash) as u64 * n).sum::<u64>()
        };
        assert_eq!(ears.iter_mut().map(look).sum::<u64>(), 0, "it may be on its way");
        std::thread::sleep(ASK_AGAIN);
        assert_eq!(ears.iter_mut().map(look).collect::<Vec<_>>(), [0, 0, 1, 0], "one more, and no other at the same time");
        std::thread::sleep(ASK_AGAIN);
        assert_eq!(ears.iter_mut().map(look).collect::<Vec<_>>(), [0, 0, 0, 1]);
        std::thread::sleep(ASK_ANEW);
        assert_eq!(ears.iter_mut().map(look).collect::<Vec<_>>(), [1, 1, 0, 0], "and all of them again");
        ears[3].header(&c[1].0, false);
        assert_eq!(ears.iter_mut().map(look).sum::<u64>(), 0);
        assert_eq!(b.next(&c[0].1, NOW).unwrap().b.number, 101);
    }

    #[test]
    fn a_held_block_that_left_the_chain_is_left_for_a_lower_one_that_is_on_it() {
        let (b, _, last) = board(1);
        let c = chain_of(100, 8, [9; 32], 0);
        let other = chain_of(103, 2, c[2].1.hash, 0x80);
        for (raw, _) in c.iter().chain(&other) {
            b.header(1, raw, true, 5);
        }
        let held = &c[7].1;
        assert!(b.next(held, NOW).is_none(), "#107 is held, and the other branch ends at #104");
        *last.lock().unwrap() = Some((103, other[0].1.hash));
        assert!(b.say().contains("\"ours\":false"), "it is the held block that is spoken of: {}", b.say());
        let f = b.next(held, NOW).unwrap();
        assert_eq!((f.b.number, f.b.hash, f.jumped), (104, other[1].1.hash, true));
        b.held(&f.b);
        assert!(b.say().contains("\"ours\":true"), "{}", b.say());
        assert!(b.next(&f.b, NOW).is_none(), "nor is there a way back");
        // held below the final block: on one chain with it, or not
        for (at, ours) in [(&c[1].1, "true"), (&c[3].1, "false"), (&c[7].1, "false")] {
            b.held(at);
            assert!(b.say().contains(&format!("\"ours\":{ours}")), "#{}: {}", at.number, b.say());
        }
        *last.lock().unwrap() = Some((110, [7; 32]));
        assert!(b.say().contains("\"ours\":null"), "{}", b.say());
    }

    #[test]
    fn blocks_that_stood_are_judged_again_when_a_turn_is_taken_over_from_below() {
        let (b, _, turned, last) = board_of(1, None);
        let c = chain_of(100, 6, [9; 32], 0);
        for (raw, _) in &c {
            b.header(1, raw, true, 5);
        }
        *last.lock().unwrap() = Some((102, c[2].1.hash));
        assert_eq!(top(&b).unwrap().number, 105);
        // another makes the blocks from #103 on: those of the one before stand no more, but the final one does
        turned.store(1, Relaxed);
        assert_eq!(top(&b).unwrap().number, 102);
        let new = chain::read(&header(103, c[2].1.hash, 4, 0)).unwrap();
        b.header(1, &header(103, c[2].1.hash, 4, 0), true, 6);
        assert_eq!(b.next(&c[5].1, NOW).unwrap().b.hash, new.hash, "and it is lower than what is held");
    }

    /// Whether an ear finds its session to be of no use, when it looks at the board now.
    fn gone(e: &mut Listener) -> bool {
        e.looked = ago(1);
        e.wants();
        e.tired()
    }

    #[test]
    fn a_session_is_let_go_whose_node_is_far_behind_what_is_held() {
        let (b, ..) = board(1);
        let mut e = b.ear(1, 101);
        e.since = ago(61);
        // a block thousands ahead is chosen, and nobody has its state: that makes nobody late
        let head = chain::read(&header(101, [9; 32], 1, 0)).unwrap();
        b.header(9, &header(6000, [8; 32], 1, 0), true, 5);
        assert_eq!(b.next(&head, NOW).unwrap().b.number, 6000);
        assert!(!gone(&mut e));
        b.held(&chain::read(&header(142, [8; 32], 1, 0)).unwrap());
        assert!(gone(&mut e));
        e.since = ago(1);
        assert!(!gone(&mut e), "though not before it had its time");
    }

    #[test]
    fn where_a_block_is_known_to_be_final_it_is_that_one_that_a_node_may_not_be_far_behind() {
        let (b, _, last) = board(1);
        let mut e = b.ear(1, 101);
        e.since = ago(61);
        // a block far ahead is held, whoever sealed it: the nodes that never heard of it are the ones to keep
        *last.lock().unwrap() = Some((101, [7; 32]));
        b.held(&chain::read(&header(6000, [8; 32], 1, 0)).unwrap());
        assert!(!gone(&mut e));
        *last.lock().unwrap() = Some((142, [7; 32]));
        assert!(gone(&mut e));
        // no other is known to be final for long: one that names nothing any more goes, and one that does stays
        *last.lock().unwrap() = Some((101, [7; 32]));
        assert!(!gone(&mut e));
        e.rose = ago(61);
        assert!(gone(&mut e));
        Ear::named(&mut e, &[([1; 32], 102)]);
        assert!(!gone(&mut e));
    }

    #[test]
    fn all_are_let_go_when_none_has_a_block_to_follow_for_long() {
        let head = chain::read(&header(101, [9; 32], 1, 0)).unwrap();
        // for a minute; for half of one if there is a final block that nobody named
        for (last_, secs, deaf) in [(None, 59, false), (None, 61, true), (Some(101), 31, false), (Some(130), 29, false), (Some(130), 31, true)] {
            let (b, _, last) = board(1);
            *last.lock().unwrap() = last_.map(|n| (n, [7; 32]));
            let mut e = b.ear(1, 101);
            e.since = ago(65);
            let waited = |waits, asked| {
                (b.inner.lock().unwrap().waits, b.inner.lock().unwrap().asked) = (Some(waits), Some(asked));
                assert!(b.next(&head, NOW).is_none());
            };
            waited(ago(secs), Instant::now());
            assert_eq!(gone(&mut e), deaf, "{last_:?}, {secs} s");
            // whoever asks was busy with something else all the while: that is no silence
            waited(ago(100), ago(90));
            assert!(!gone(&mut e));
            // and a block ends it
            waited(ago(100), Instant::now());
            b.header(9, &header(131, [7; 32], 1, 0), true, 5);
            assert!(b.next(&head, NOW).is_some() && !gone(&mut e));
        }
    }

    #[test]
    fn a_node_is_written_down_once_a_block_that_it_named_is_held() {
        let file = std::env::temp_dir().join(format!("evm-shard-board-{}", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let (b, ..) = board_of(1, Some(file.to_string_lossy().into_owned()));
        let c = chain_of(100, 3, [9; 32], 0);
        for (id, name) in [(1, "enode://one"), (2, "enode://two"), (3, "enode://three")] {
            b.inner.lock().unwrap().nodes.insert(id, name.into());
        }
        b.header(1, &c[1].0, true, 5);
        b.header(2, &header(4_000_000_000, [1; 32], 1, 0), true, 5);
        b.header(3, &c[1].0, true, 5);
        assert!(b.next(&c[0].1, NOW).is_some() && !file.exists(), "chosen is not held");
        b.held(&c[1].1);
        let mut said: Vec<String> = std::fs::read_to_string(&file).unwrap().lines().map(str::to_string).collect();
        said.sort_unstable();
        assert_eq!(said, ["enode://one", "enode://three"]);
        std::fs::remove_file(&file).unwrap();
        // once: it is not written again with every block
        b.held(&c[1].1);
        assert!(!file.exists());
        // where a block is known to be final it is who named that one, and not who alone knows the one that is held
        let (b, _, _, last) = board_of(1, Some(file.to_string_lossy().into_owned()));
        for (id, name) in [(1, "enode://one"), (2, "enode://two")] {
            b.inner.lock().unwrap().nodes.insert(id, name.into());
        }
        *last.lock().unwrap() = Some((101, c[1].1.hash));
        b.header(1, &c[1].0, true, 5);
        let lie = header(160, [8; 32], 1, 0);
        b.header(2, &lie, true, 5);
        b.held(&chain::read(&lie).unwrap());
        assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), "enode://one");
        std::fs::remove_file(&file).unwrap();
    }
}
