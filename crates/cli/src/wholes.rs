//! The contracts that a node of a part holds WHOLE beside its views (`part --whole 0xADDRESS`), and how they go with these from block to block.
//!
//! A view ([`View`]) has the slots that are followed, each proved against its block. A copy ([`Held`]) has every slot of its contract, and stands at one
//! block. What joins them is the storage root: each view brings the contract's account, proved, and the root in it says whether the copy is right.
//!
//! * **Taken** once there is a view, for the views come first ([`Taker::take`]). A copy of which little is still open is of use already, and goes with the views
//!   from then on; before that nobody looks at it. A few contracts are seen to at the same time ([`HANDS`]), however many there are: each takes a thread for
//!   every far side, and they all ask the same ones.
//! * **Brought to a view's block for nothing.** What the forecast says that the blocks since the view before wrote ([`Written`]), and what the view itself
//!   proved, is put into the copy. If its root is the account's then, EVERY slot of it is proved at that block, and nobody was asked for that. The nodes of
//!   the view's proofs are given to it as well: where it is known by a block's logs what a pool wrote ([`crate::touched`]), these have all of that.
//! * **Walked** where it is not. The nodes that the view has on the ways to its own slots narrow it down; what is still open is asked for, a few keys at a
//!   time ([`Taker::take`] again), at the copy's own block. A walk begins as soon as something is open, but not before [`PAUSE`] after the last.
//! * **Never whole** is a contract that changes with every block as nobody foresees: something is open whenever it is looked at. So neither the first take nor a walk
//!   goes on until nothing is, whatever comes. The first take ends a while after the copy is of use, a walk once it has shown what was open when it began ([`ENOUGH`]);
//!   and the next one comes the later the more of them came to that ([`after`]). What is open meanwhile is fetched when somebody asks for it.
//! * **Read by a block's hash, never otherwise.** A slot is told as what it is after the block that is asked about: the one the copy stands at, or one of the last
//!   before it ([`Held::slot_at`]). What lies below an open place is told as not known, and is fetched with its proof then, as any slot that is not held. So an
//!   older value is never told as a newer one, and what a call reads is all of its own block.
//! * **Where the chain turned, or a feed stopped** for a while, the next view's root is laid over the copy like any other: what differs is open, and
//!   is walked. There is nothing to go back to first.
//! * **After a restart** a contract is taken again; it is kept in no file. By pages that is half a second for some hundred slots and 7 to 28 seconds for a hundred to
//!   two hundred thousand, and 13 megabytes at the most: not worth a file that has to be kept as well. (Where nobody gives pages it is one to two minutes, and up to
//!   180 megabytes for a hundred thousand. That is the one case for a file.)

use crate::heads::Heads;
use crate::hex::{hex, size};
use crate::part::{Address, Moved, Piece, View, Word, Written};
use crate::rpc::{data, text};
use crate::take::{End, Taker, Told};
use crate::uni::Def;
use crate::whole::{At, Held};
use shard_base::keccak::keccak256;
use shard_state::contract::slot_rlp;
use shard_trie::part::Nodes;
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Between the end of a walk and the next one, at the least. (Three times that where nothing is open but places that no key leads to: one is looked for as long
/// as it is asked for again within ten seconds.) And between the walks of a contract that is never whole, at the most.
const PAUSE: Duration = Duration::from_secs(2);
const SELDOM: Duration = Duration::from_secs(60);
/// A walk that comes to no end is given up after so long, and another begins at the newest block. So long a first take goes on as well once the copy is of use.
const LONGEST: Duration = Duration::from_secs(10);
/// A walk that had so many answers is over if no more places than this are open. Each answer shows a node more on every way that was open: what is open by then
/// came while it went on, and more of that would come.
const ENOUGH: (u64, usize) = (8, 200);
/// What the walks of one contract may bring over time, in bytes a second; and so much at once after a while with less. (Of some that are never whole much
/// changes in every block: each walk of such a one is megabytes, and that would go on day and night.)
const BEARS: (f64, f64) = (50e3, 20e6);
/// So many contracts are taken or walked at the same time; and one less are taken for the first time, so that no walk waits for these.
const HANDS: usize = 4;
/// So long one is taken for the first time at a stretch, where others wait for their turn. (Whose state nobody gives would keep them waiting for ever.)
const STRETCH: Duration = Duration::from_secs(120);
/// How often it is looked whether there is something to do.
const LOOK: Duration = Duration::from_millis(50);
/// How much of all keys may lie below open places for a copy to be of use while it is taken; and how many places may be open, for each of them is looked at
/// with every view. (By proofs a contract of a hundred thousand slots has ten thousand of them for half a minute, and whoever takes it is at it all the time.)
const LITTLE: (f64, usize) = (0.02, 1000);

/// One contract.
struct One {
    address: Address,
    name: String,
    /// Which pool it is, if it is one of the v3 kind.
    pool: Option<Def>,
    held: Arc<Mutex<Held>>,
    /// Whether the copy is of use: it goes with the views, and is read.
    ready: AtomicBool,
    /// How the first take goes, or went.
    taken: Mutex<Told>,
    went: Mutex<Went>,
}

/// How it went since the contract was taken.
#[derive(Clone, Debug, Default)]
struct Went {
    /// Views whose root the copy had already; whose root it had with what was known to be written; for which the nodes that the view had were needed as
    /// well; that left something open that was not before, or that a walk would close; and those that came when the copy stood at a later block.
    same: u64,
    alone: u64,
    shown: u64,
    open: u64,
    later: u64,
    /// The last block at which every slot was proved. (A view may be made without asking anybody for the contract, where it is known to be as it was: that
    /// proves nothing.)
    whole: u64,
    /// The walks, and what they cost.
    walks: u64,
    requests: u64,
    calls: u64,
    bytes: u64,
    failed: u64,
    walked: Duration,
    why: String,
    /// How many of them in a row left something open though they had their answers; and how long the contract is let be after the last one.
    vain: u32,
    rest: Duration,
    /// How many places were open that no key leads to, when nothing else was; and when that was.
    deep: Option<(usize, Instant)>,
    /// What they brought beyond what they may ([`BEARS`]), in bytes, and when that was counted.
    owed: f64,
    counted: Option<Instant>,
    /// How long the views waited for the copy and its root: in all, and at the most.
    laid: Duration,
    longest: Duration,
}

impl Went {
    /// What a walk cost; or a first take that was broken off, for the next one begins to count again.
    fn adds(&mut self, t: &Told) {
        // (one that had nothing to ask is none)
        if t.requests > 0 {
            (self.walks, self.walked) = (self.walks + 1, self.walked + t.took);
        }
        (self.requests, self.calls, self.bytes, self.failed) = (self.requests + t.requests, self.calls + t.calls, self.bytes + t.bytes, self.failed + t.failed);
        if !t.why.is_empty() {
            self.why.clone_from(&t.why);
        }
    }
}

/// When a contract is seen to: not before this. Or somebody is at it, taking it for the first time or walking it; or it is let be for good.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Turn {
    From(Instant),
    Taken,
    Walked,
    Never,
}

/// How long a contract is let be after a walk that ended so and took so long; and how many in a row left something open then (`vain`: before this one).
/// `had`: whether it had an answer; `open`: how many places are.
fn after(pause: Duration, end: End, took: Duration, had: bool, open: usize, vain: u32) -> (Duration, u32) {
    // (nobody answered; or much changed, and it is not done with that yet; or a key is looked for, and that goes on only while it is asked for now and then)
    if !had || open > ENOUGH.1 || matches!(end, End::TooDeep(_)) {
        return (pause, 0);
    }
    let vain = if end == End::Whole { 0 } else { vain + 1 };
    ((pause * (1 << vain.min(10))).min(SELDOM).max(3 * took), vain)
}

/// What the walks of a contract owe after one more that brought so many bytes, `past` after the last one that was counted; and how long the contract is
/// let be for that.
fn owes(before: f64, past: Duration, bytes: u64) -> (f64, Duration) {
    let now = (before - past.as_secs_f64() * BEARS.0).max(0.0) + bytes as f64;
    (now, Duration::from_secs_f64((now - BEARS.1).max(0.0) / BEARS.0))
}

pub struct Wholes {
    heads: Arc<Heads>,
    /// (None where there is no contract to take.)
    taker: Option<Arc<Taker>>,
    all: Vec<One>,
    turns: Mutex<Vec<Turn>>,
    /// The v4 pools, by their ids, of which the views themselves hold every tick (`node/whole.rs`): here is only which these are.
    pools: Vec<Word>,
    /// Whether there was a view yet.
    begun: AtomicBool,
    pub(crate) pause: Duration,
    pub(crate) longest: Duration,
}

/// What is to be put into the copy for a view: what the forecast says was written, but of a slot that the view has what the view has; and what is
/// not as it was in the view before. Where the copy did not stand at that one's block (`stood`) it is all that the view has.
fn writes(piece: &Piece, stood: bool, moved: Option<&Moved>, told: Option<&BTreeMap<Word, Word>>) -> Vec<(Word, Vec<u8>)> {
    let rlp = |v: &Word| v.iter().position(|b| *b != 0).map_or(Vec::new(), |i| slot_rlp(&v[i..]));
    let told = told.into_iter().flatten().map(|(n, v)| (keccak256(n), v));
    let mut all: Vec<(Word, Vec<u8>)> = told.map(|(k, v)| (k, piece.storage.get(&k).map_or_else(|| rlp(v), <[u8]>::to_vec))).collect();
    if stood {
        all.extend(moved.into_iter().flat_map(|m| &m.slots).map(|(k, v)| (*k, rlp(v))));
    } else {
        all.extend(piece.storage.iter().map(|(k, v)| (*k, v.to_vec())));
    }
    all
}

impl Wholes {
    /// `which`: each contract with what it is called, and the pool that it is, if it is one of the v3 kind. `blocks`: how many of the last blocks stay known.
    pub fn new(heads: Arc<Heads>, taker: Option<Arc<Taker>>, which: Vec<(Address, String, Option<Def>)>, pools: Vec<Word>, blocks: usize) -> Wholes {
        let one = |(address, name, pool): (Address, String, Option<Def>)| One { address, name, pool: pool.filter(|d| !d.v4), held: Arc::new(Mutex::new(Held::keeping(address, blocks))), ready: AtomicBool::new(false), taken: Mutex::new(Told { address, ..Told::default() }), went: Mutex::default() };
        let turns = Mutex::new(vec![Turn::From(Instant::now()); which.len()]);
        Wholes { heads, taker, all: which.into_iter().map(one).collect(), turns, pools, begun: AtomicBool::new(false), pause: PAUSE, longest: LONGEST }
    }

    /// Takes them, and walks them where that is needed, for as long as the program runs.
    pub fn begin(self: &Arc<Wholes>, stop: &'static AtomicBool) {
        for _ in 0..self.all.len().min(HANDS) {
            let me = self.clone();
            std::thread::spawn(move || {
                while !stop.load(Relaxed) {
                    match me.turn(Instant::now()) {
                        Some(i) => me.sees(i, stop),
                        None => std::thread::sleep(LOOK),
                    }
                }
            });
        }
    }

    /// Which contract is to be seen to now: the one that waits for the longest. (None before there is a view.)
    pub(crate) fn turn(&self, now: Instant) -> Option<usize> {
        let mut turns = self.turns.lock().unwrap();
        let full = turns.iter().filter(|t| **t == Turn::Taken).count() + 1 >= HANDS;
        let held = |i: usize| self.all[i].ready.load(Relaxed);
        let waits = |(i, t): (usize, &Turn)| match t {
            Turn::From(t) if *t <= now && (held(i) || !full) => Some((*t, i)),
            _ => None,
        };
        let i = turns.iter().enumerate().filter_map(waits).min().filter(|_| self.begun.load(Relaxed))?.1;
        turns[i] = if held(i) { Turn::Walked } else { Turn::Taken };
        Some(i)
    }

    /// Whether one waits to be taken for the first time.
    fn others(&self, now: Instant) -> bool {
        self.turns.lock().unwrap().iter().zip(&self.all).any(|(t, one)| matches!(t, Turn::From(t) if *t <= now) && !one.ready.load(Relaxed))
    }

    /// Takes the `i`th, or walks it if that is needed; and says when it is its turn again.
    pub(crate) fn sees(&self, i: usize, stop: &AtomicBool) {
        let one = &self.all[i];
        let rest = match one.ready.load(Relaxed) {
            true => self.walk(i, stop).map_or(LOOK, |_| one.went.lock().unwrap().rest),
            false if self.first(i, stop) => Duration::ZERO,
            false => self.pause,
        };
        let large = matches!(one.taken.lock().unwrap().end, Some(End::TooLarge(_)));
        self.turns.lock().unwrap()[i] = if large { Turn::Never } else { Turn::From(Instant::now() + rest) };
    }

    /// Takes the `i`th from nothing, or goes on with that. Returns whether it is held from now on.
    pub(crate) fn first(&self, i: usize, stop: &AtomicBool) -> bool {
        let (one, Some(taker)) = (&self.all[i], &self.taker) else { return false };
        // (however long that is: whoever does not answer now may do so later. But once the copy is of use the rest is as good for a walk; and others may wait)
        let (began, of_use) = (Instant::now(), OnceCell::new());
        let over = |_: &Held, _: &Told| {
            let ready = one.ready.load(Relaxed) && of_use.get_or_init(Instant::now).elapsed() >= self.longest;
            ready || stop.load(Relaxed) || began.elapsed() >= STRETCH && self.others(Instant::now())
        };
        let end = taker.take(&one.held, one.pool.clone(), self.longest, &over, &one.taken);
        let t = one.taken.lock().unwrap().clone();
        let open = match end {
            End::Stopped if stop.load(Relaxed) || !one.ready.load(Relaxed) => {
                one.went.lock().unwrap().adds(&t);
                return false;
            }
            End::TooLarge(n) => {
                self.refuse(one, n);
                return false;
            }
            End::Whole => String::new(),
            End::TooDeep(n) => format!(" but for {n} places that no key was found for"),
            End::Stopped => format!(" but for {} places that are asked for still", t.open),
        };
        if end == End::Whole {
            let mut g = one.went.lock().unwrap();
            g.whole = g.whole.max(t.block);
        }
        one.ready.store(true, Relaxed);
        println!("0x{} is held whole{open}: {} slots, held to its storage root at block {}; {:.1} s, {} requests, {}{}", hex(&one.address), t.slots, t.block, t.took.as_secs_f64(), t.requests, size(t.bytes), if t.by_pages > 0 { "" } else { " (nobody gave pages of it)" });
        true
    }

    /// Asks for what is open of the `i`th, if anything is, and says how that ended.
    pub(crate) fn walk(&self, i: usize, stop: &AtomicBool) -> Option<End> {
        let one = &self.all[i];
        let (whole, open) = { let h = one.held.lock().unwrap(); (h.whole(), h.places()) };
        let deep = |g: &Went| g.deep.is_some_and(|(n, t)| n == open && t.elapsed() < 3 * self.pause);
        let taker = self.taker.as_ref().filter(|_| !whole && !deep(&one.went.lock().unwrap()))?;
        let (told, began) = (Mutex::new(Told::default()), Instant::now());
        let over = |h: &Held, t: &Told| stop.load(Relaxed) || began.elapsed() >= self.longest || t.requests >= t.failed + ENOUGH.0 && h.places() <= ENOUGH.1;
        let end = taker.take(&one.held, one.pool.clone(), Duration::ZERO, &over, &told);
        let (t, whole) = (told.into_inner().unwrap(), { let h = one.held.lock().unwrap(); h.at().filter(|_| h.whole()) });
        {
            let mut g = one.went.lock().unwrap();
            g.whole = g.whole.max(whole.map_or(0, |at| at.number));
            g.adds(&t);
            (g.rest, g.vain) = after(self.pause, end, t.took, t.requests > t.failed, t.open, g.vain);
            let past = g.counted.replace(Instant::now()).map_or(Duration::ZERO, |t| t.elapsed());
            let (owed, dear) = owes(g.owed, past, t.bytes);
            (g.owed, g.rest) = (owed, g.rest.max(dear));
            g.deep = matches!(end, End::TooDeep(_)).then(|| (t.open, Instant::now()));
        }
        if let End::TooLarge(n) = end {
            self.refuse(one, n);
        }
        Some(end)
    }

    /// A contract with more slots than this is not taken.
    fn most(&self) -> usize {
        self.taker.as_ref().map_or(0, |t| t.most())
    }

    /// It has more slots than are held here: what was taken of it is let go.
    fn refuse(&self, one: &One, slots: u64) {
        one.ready.store(false, Relaxed);
        *one.held.lock().unwrap() = Held::new(one.address);
        one.taken.lock().unwrap().end = Some(End::TooLarge(slots));
        println!("0x{} is not held whole: it has about {slots} slots, and more than {} are not taken (--whole-most)", hex(&one.address), self.most());
    }

    /// One view more, before anybody reads it: the copies go to its block. `moved`: what it changed since `before`; `told`: what the forecast says that
    /// the blocks between the two wrote.
    pub fn view(&self, before: Option<&View>, v: &View, moved: &[Moved], told: Option<&Written>) {
        self.begun.store(true, Relaxed);
        for one in &self.all {
            let taking = one.taken.lock().unwrap().end.is_none();
            if !one.ready.load(Relaxed) {
                if !taking || !one.copy().is_some_and(|h| h.at().is_some() && h.places() <= LITTLE.1 && h.unknown() < LITTLE.0) {
                    continue;
                }
                one.ready.store(true, Relaxed);
            }
            // (a view may be without it for a while: then the copy waits for one that has it)
            let Some(piece) = v.pieces.get(&one.address) else { continue };
            let (t, at) = (Instant::now(), At { number: v.number(), hash: v.hash(), heard: v.heard });
            // (if whoever takes it has it at this moment the next view finds it)
            let Some(mut held) = one.copy() else { continue };
            let last = held.at().filter(|l| !self.heads.dead(l.number, &l.hash));
            let (later, same) = (last.is_some_and(|l| l.number > at.number), held.at().is_some() && held.contract().account.storage_root == piece.account.storage_root);
            // (where nobody gives pages a few places are open for long, or for good, for no number is known whose key leads there. All else is proved)
            let (deep, were) = (self.taker.as_ref().map_or(0, |t| t.depth()), held.tops());
            let closed = |h: &Held| h.tops().iter().all(|p| p.len() > deep && were.contains(p));
            let (mut alone, mut shown) = (false, false);
            if !later {
                let stood = before.is_some_and(|b| last.is_some_and(|l| l.hash == b.hash()));
                let of = moved.iter().find(|m| m.address == one.address);
                let writes = if same { Vec::new() } else { writes(piece, stood, of, told.and_then(|t| t.get(&one.address))) };
                // (a node that does not read would leave all of it open, and it is asked for then: but the view has read these)
                let _ = held.lay(at, piece.account.clone(), &writes, &Nodes::default());
                alone = closed(&held);
                // (first those that came for this very block: where it is known what the blocks wrote, these show all of it)
                if let Some(m) = of.filter(|_| !held.whole()) {
                    let _ = held.give(&m.nodes);
                }
                // (all that the view has is much, and worth it only where some of it was not given before)
                if !closed(&held) && !(same && stood) || !stood && !held.whole() {
                    let _ = held.give(&piece.storage.shown());
                }
                shown = closed(&held);
            }
            let whole = held.whole();
            drop(held);
            // (how it goes is counted from when it was taken: while that lasts there is always something open)
            if taking {
                continue;
            }
            let (took, mut g) = (t.elapsed(), one.went.lock().unwrap());
            *(match (later, same, alone, shown) {
                (true, ..) => &mut g.later,
                (_, true, ..) => &mut g.same,
                (_, _, true, _) => &mut g.alone,
                (_, _, _, true) => &mut g.shown,
                _ => &mut g.open,
            }) += 1;
            if whole && !later {
                g.whole = g.whole.min(at.number).max(v.proved(&one.address));
            }
            (g.laid, g.longest) = (g.laid + took, g.longest.max(took));
        }
    }

    /// Whether a v4 pool is one of those of which every tick is held.
    pub fn inside(&self, id: &Word) -> bool {
        self.pools.contains(id)
    }

    fn one(&self, a: &Address) -> Option<&One> {
        self.all.iter().find(|o| o.address == *a)
    }

    /// What a contract has in a slot after the block of this hash. None: it is not held whole, or that is not known.
    pub fn slot(&self, block: &Word, a: &Address, k: &Word) -> Option<Word> {
        let one = self.one(a).filter(|o| o.ready.load(Relaxed))?;
        one.copy()?.slot_at(block, k)
    }

    /// Why no copy of this contract is read: there is none, or not yet. (None: one is.)
    pub fn lacks(&self, a: &Address) -> Option<(i32, String)> {
        let Some(one) = self.one(a) else { return Some((-32001, format!("0x{} is not held whole (--whole): not all of its slots are known here", hex(a)))) };
        let t = one.taken.lock().unwrap();
        match t.end {
            _ if one.ready.load(Relaxed) => None,
            Some(End::TooLarge(n)) => Some((-32001, format!("0x{} is not held whole: it has about {n} slots, and more than {} are not taken (--whole-most)", hex(a), self.most()))),
            _ => Some((-32010, format!("0x{} is being taken whole: {} slots of about {:.0} are here. Ask again", hex(a), t.slots, t.about))),
        }
    }

    /// The copy of the `i`th, as if it were still being taken.
    #[cfg(test)]
    pub(crate) fn taking(&self, i: usize) -> Arc<Mutex<Held>> {
        self.all[i].taken.lock().unwrap().end = None;
        self.all[i].held.clone()
    }

    /// How each contract stands. (`all`: with all that is known of how it was taken; without it as the status has it: what that cost.)
    pub fn json(&self, all: bool) -> Vec<String> {
        self.all.iter().map(|o| o.json(all)).collect()
    }
}

impl One {
    /// The copy, for whoever makes the views and whoever answers. While it is taken for the first time, which may last for minutes, whoever does that has it for
    /// long at a time, and it is not waited for: None then, as if nothing were known.
    fn copy(&self) -> Option<MutexGuard<'_, Held>> {
        let taking = self.taken.lock().unwrap().end.is_none();
        if taking { self.held.try_lock().ok() } else { Some(self.held.lock().unwrap()) }
    }

    fn json(&self, all: bool) -> String {
        let (t, w) = (self.taken.lock().unwrap().clone(), self.went.lock().unwrap().clone());
        let of = |h: &Held| (h.at().map_or(0, |a| a.number), h.at().map(|a| a.hash), h.places(), h.contract().storage.len(), h.contract().account.storage_root);
        // (or as the take told it a moment ago)
        let (block, hash, open, slots, root) = self.copy().map_or((t.block, None, t.open, t.slots, t.root), |h| of(&h));
        let is = match t.end {
            Some(End::TooLarge(_)) => "too large",
            None => "taking",
            // (others had their turn: it goes on after them)
            Some(End::Stopped) if !self.ready.load(Relaxed) => "taking",
            _ if open == 0 => "whole",
            _ => "open",
        };
        let ms = |d: Duration, n: u64| d.as_secs_f64() * 1e3 / n.max(1) as f64;
        let views = w.same + w.alone + w.shown + w.open + w.later;
        let more = match all {
            true => format!(",\"name\":{},\"hash\":{},\"root\":{},\"taken\":{}", text(&self.name), hash.map_or("null".into(), |h| data(&h)), data(&root), t.json()),
            false => format!(",\"taken\":{{\"requests\":{},\"received\":{},\"took_ms\":{}}}", t.requests, t.bytes, t.took.as_millis()),
        };
        let why = if all && !w.why.is_empty() { format!(",\"last\":{}", text(&w.why)) } else { String::new() };
        format!(
            "{{\"address\":{},\"is\":\"{is}\",\"slots\":{slots},\"block\":{},\"open\":{open},\"whole_at\":{},\"views\":{{\"same\":{},\"alone\":{},\"shown\":{},\"open\":{},\"later\":{},\"ms\":{:.2},\"ms_most\":{:.1}}},\"walks\":{{\"walks\":{},\"requests\":{},\"calls\":{},\"received\":{},\"failed\":{},\"ms\":{:.0}{why}}}{more}}}",
            data(&self.address), block, w.whole, w.same, w.alone, w.shown, w.open, w.later, ms(w.laid, views), ms(w.longest, 1), w.walks, w.requests, w.calls, w.bytes, w.failed, ms(w.walked, w.walks)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_contract_that_is_never_whole_is_walked_ever_more_seldom() {
        let (secs, ms) = (Duration::from_secs, Duration::from_millis);
        let mut vain = 0;
        let rests: Vec<Duration> = (0..7).map(|_| { let rest; (rest, vain) = after(PAUSE, End::Stopped, secs(1), true, 3, vain); rest }).collect();
        assert_eq!(rests, [4, 8, 16, 32, 60, 60, 60].map(secs));
        // one that is whole again is looked after as before; and one whose walks are long rests for longer than these last
        assert_eq!(after(PAUSE, End::Whole, ms(300), true, 0, vain), (PAUSE, 0));
        assert_eq!(after(PAUSE, End::Whole, secs(8), true, 0, 0), (secs(24), 0));
        assert_eq!(after(PAUSE, End::Stopped, LONGEST, true, 3, 0), (secs(30), 1));
        // where nobody answered, or much is open still, it goes on soon
        assert_eq!([after(PAUSE, End::Stopped, LONGEST, false, 3, 2), after(PAUSE, End::Stopped, LONGEST, true, 5000, 2)], [(PAUSE, 0); 2]);
        // places that no key leads to are no reason to wait for longer: one is looked for only as long as it is asked for again within ten seconds
        assert_eq!([after(PAUSE, End::TooDeep(1), LONGEST, true, 1, vain), after(PAUSE, End::TooDeep(1), ms(1), false, 1, vain)], [(PAUSE, 0); 2]);
    }

    #[test]
    fn what_the_walks_of_a_contract_bring_is_held_to_so_much_over_time() {
        // (how long all of them take together, and what they bring)
        let walks = |n: u64, bytes: u64| (0..n).fold((0.0, Duration::ZERO, PAUSE), |(owed, all, rest), _| {
            let (owed, dear) = owes(owed, rest, bytes);
            (owed, all + rest, dear.max(PAUSE))
        }).1.as_secs_f64();
        // small ones are not held up by it, and nor is a large one now and then
        assert_eq!(walks(1000, 90_000), 1000.0 * PAUSE.as_secs_f64());
        assert_eq!((owes(0.0, PAUSE, 18_000_000).1, owes(18e6, Duration::from_secs(400), 18_000_000).1), (Duration::ZERO, Duration::ZERO));
        // where each is large they come as seldom as that needs
        let long = walks(100, 18_000_000);
        assert!((100.0 * 18e6 - BEARS.1 - 18e6..100.0 * 18e6).contains(&(long * BEARS.0)), "{long}");
    }

    #[test]
    fn a_few_contracts_are_taken_at_the_same_time_and_a_walk_waits_for_none_of_these() {
        let which = (0..6).map(|i| ([i; 20], String::new(), None)).collect();
        let w = Wholes::new(Arc::default(), None, which, Vec::new(), 1);
        let next = |n: usize| (0..n).map(|_| w.turn(Instant::now())).collect::<Vec<_>>();
        let done = |i: usize, ready: bool, next: Turn| {
            w.all[i].ready.store(ready, Relaxed);
            w.turns.lock().unwrap()[i] = next;
        };
        assert_eq!(next(1), [None], "there is no view yet");
        w.begun.store(true, Relaxed);
        assert_eq!(next(4), [Some(0), Some(1), Some(2), None]);
        assert!(w.others(Instant::now()));
        // one is held, and walked beside those that are taken. One had its turn and comes after the others that wait
        done(0, true, Turn::From(Instant::now()));
        assert_eq!(next(3), [Some(3), Some(0), None]);
        done(1, false, Turn::From(Instant::now()));
        assert_eq!(next(2), [Some(4), None]);
        // one too large is not looked at again
        done(2, false, Turn::Never);
        assert_eq!(next(2), [Some(5), None]);
        done(3, true, Turn::From(Instant::now() + LONGEST));
        assert_eq!(next(2), [Some(1), None]);
        assert!(!w.others(Instant::now()));
        done(0, true, Turn::From(Instant::now()));
        assert_eq!((next(2), w.turn(Instant::now() + 2 * LONGEST)), (vec![Some(0), None], Some(3)));
    }
}
