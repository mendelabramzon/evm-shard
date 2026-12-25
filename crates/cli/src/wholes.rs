//! The contracts that a node of a part holds WHOLE beside its views (`part --whole 0xADDRESS`), and how they go with these from block to block.
//!
//! A view ([`View`]) has the slots that are followed, each proved against its block. A copy ([`Held`]) has every slot of its contract, and stands at one
//! block. What joins them is the storage root: each view brings the contract's account, proved, and the root in it says whether the copy is right.
//!
//! * **Taken** once there is a view, for the views come first ([`Taker::take`]). A copy of which little is still open is of use already, and goes with the views
//!   from then on; before that nobody looks at it.
//! * **Brought to a view's block for nothing.** What the forecast says that the blocks since the view before wrote ([`Written`]), and what the view itself
//!   proved, is put into the copy. If its root is the account's then, EVERY slot of it is proved at that block, and nobody was asked for that. The nodes of
//!   the view's proofs are given to it as well: where it is known by a block's logs what a pool wrote ([`crate::touched`]), these have all of that.
//! * **Walked** where it is not. The nodes that the view has on the ways to its own slots narrow it down; what is still open is asked for, a few keys at a
//!   time ([`Taker::take`] again), at the copy's own block. A walk begins as soon as something is open, but not before [`PAUSE`] after the last: a contract
//!   that nobody can forecast would be asked for all the time.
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
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long keys are looked for, at the end of a first take, that lead to the places nobody could show yet.
const PATIENCE: Duration = Duration::from_secs(300);
/// Between the end of a walk and the next one. (Three times that where no key leads to what is open: one is looked for as long as it is asked for again
/// within ten seconds.)
const PAUSE: Duration = Duration::from_secs(2);
/// A walk that comes to no end is given up after so long, and another begins at the newest block.
const LONGEST: Duration = Duration::from_secs(10);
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
    /// How long the views waited for the copy and its root: in all, and at the most.
    laid: Duration,
    longest: Duration,
}

pub struct Wholes {
    heads: Arc<Heads>,
    /// (None where there is no contract to take.)
    taker: Option<Arc<Taker>>,
    all: Vec<One>,
    /// The v4 pools, by their ids, of which the views themselves hold every tick (`node/whole.rs`): here is only which these are.
    pools: Vec<Word>,
    /// Whether there was a view yet.
    begun: AtomicBool,
    pub(crate) patience: Duration,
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
        Wholes { heads, taker, all: which.into_iter().map(one).collect(), pools, begun: AtomicBool::new(false), patience: PATIENCE, pause: PAUSE, longest: LONGEST }
    }

    /// Takes them, and walks them where that is needed, each on a thread of its own, for as long as the program runs.
    pub fn begin(self: &Arc<Wholes>, stop: &'static AtomicBool) {
        for i in 0..self.all.len() {
            let me = self.clone();
            std::thread::spawn(move || {
                while !me.begun.load(Relaxed) && !stop.load(Relaxed) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                if !me.first(i, stop) {
                    return;
                }
                while !stop.load(Relaxed) {
                    match me.walk(i, stop) {
                        None => std::thread::sleep(Duration::from_millis(50)),
                        Some(End::TooLarge(_)) => return,
                        Some(End::TooDeep(_)) => std::thread::sleep(me.pause * 3),
                        Some(_) => std::thread::sleep(me.pause),
                    }
                }
            });
        }
    }

    /// Takes the `i`th from nothing. Returns whether it is held from now on.
    pub(crate) fn first(&self, i: usize, stop: &AtomicBool) -> bool {
        let (one, Some(taker)) = (&self.all[i], &self.taker) else { return false };
        // (however long that is: whoever does not answer now may do so later)
        let end = taker.take(&one.held, one.pool.clone(), self.patience, Instant::now() + Duration::from_secs(1 << 30), stop, &one.taken);
        let t = one.taken.lock().unwrap().clone();
        let open = match end {
            End::Stopped => return false,
            End::TooLarge(n) => {
                self.refuse(one, n);
                return false;
            }
            End::Whole => String::new(),
            End::TooDeep(n) => format!(" but for {n} places that no key was found for"),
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
        let taker = self.taker.as_ref().filter(|_| !one.held.lock().unwrap().whole())?;
        let told = Mutex::new(Told::default());
        let end = taker.take(&one.held, one.pool.clone(), Duration::ZERO, Instant::now() + self.longest, stop, &told);
        let (t, whole) = (told.into_inner().unwrap(), { let h = one.held.lock().unwrap(); h.at().filter(|_| h.whole()) });
        {
            let mut g = one.went.lock().unwrap();
            g.whole = g.whole.max(whole.map_or(0, |at| at.number));
            // (one that had nothing to ask is none)
            g.walks += (t.requests > 0) as u64;
            (g.requests, g.calls, g.bytes, g.failed) = (g.requests + t.requests, g.calls + t.calls, g.bytes + t.bytes, g.failed + t.failed);
            g.walked += if t.requests > 0 { t.took } else { Duration::ZERO };
            if !t.why.is_empty() {
                g.why = t.why;
            }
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

    /// Finds out a pool's tick spacing, where its fee does not say it: from all of its bitmap. Returns whether it is known now, or that no tick is in use.
    pub fn spacing(&self, d: &Def) -> bool {
        let found = || self.one(&d.holder).and_then(One::copy).is_some_and(|h| h.whole() && { d.spacing(h.contract()); true });
        d.known_spacing().is_some() || found()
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
            None | Some(End::Stopped) => "taking",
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
