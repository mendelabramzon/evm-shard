//! Heads of a chain whose blocks nobody signs in public: the newest block that more than `--agree` of the far sides have, each
//! by its own word. As good as they are together. No side comes before the others, and none waits for another: each is asked over
//! a connection of its own. So one that hangs, is slow, stands still or is far behind costs nothing while enough others are well.
//!
//! * **In rounds**: a side is asked for its newest block once in `--poll`, all of them in the same moment. So they name the same
//!   block, or one next to it: each names its parent as well.
//! * **By its number** a block is asked of a side that is past it already, if another named it: of a few at the most between two
//!   questions for its newest, and seldom where the two are on different chains.
//! * **As many as must agree** are asked in each round: those that had the blocks first and answer the soonest. The others are
//!   asked in each eighth, to know how they are; and in every one while a block waits for longer than a second, or none came for
//!   much longer than usual.
//!
//! [`Agreed`] is rules only, with no socket and no clock but the `now` it is told; [`listen`] asks.

use crate::chain::Block;
use crate::far::{Far, Miss};
use crate::heads::{Heads, Said};
use crate::part::Word;
use crate::turns::{Manners, REST_DOOR};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// In which of the rounds a side is asked that is not needed.
const EIGHTH: u128 = 8;
/// After so long all are asked for a block that was named and not agreed on.
const WAITS: Duration = secs(1);
/// How long an answer is waited for at the least; where the last did not come (some hold a question for three seconds before they
/// say "less often"); and at the most, which is every third time then: one may be that slow.
const WAIT: (Duration, Duration, Duration) = (secs(1), secs(4), secs(8));
/// How long a side that failed again and again is left alone at the most: one that is needed; the same after "less often"; and one
/// that is not.
const REST: (Duration, Duration, Duration) = (secs(2), secs(4), secs(15));
/// What a side said of blocks above its newest is not so any more so long after it said that the last time. (Until then it may be
/// another machine behind its address that answers, and is not as far.) And who failed for so long, or named nothing new above a
/// block for so long, keeps it up no more against others who say that it is gone.
const BACK: Duration = secs(10);
/// Blocks remembered of each side.
const BLOCKS: usize = 64;
/// So many blocks by their numbers a side is asked for at the most before it is asked for its newest again.
const HEIGHTS: u32 = 4;
/// For so many rounds after two sides named different blocks at the last two heights that both spoke of, neither is asked for what
/// the other names: they are on different chains. (Then once: they may be on one again. At one height it may be that the chain
/// turned, and one of the two was the first to see it.)
const APART: u32 = 4;
/// How often it is told that a side does not say which block is its newest.
const TOLD: Duration = secs(60);

/// What a side is asked for: its newest block, or the one at a height.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    Newest,
    At(u64),
}

/// A block as a side named it; when it did so first, and the last time. (One that is only named as another's parent says no more
/// than its hash.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Named {
    pub number: u64,
    pub hash: Word,
    pub parent: Option<Word>,
    pub time: u64,
    pub at: Instant,
    seen: Instant,
}

/// What one side said.
#[derive(Default)]
struct Side {
    chain: BTreeMap<u64, Named>,
    /// How far it is; and the block that it named last as its newest, and when.
    top: u64,
    newest: Option<(u64, Instant)>,
    /// When it was last asked for its newest block, and for how many by their numbers since.
    asked: Option<Instant>,
    heights: u32,
    /// How often in a row it did not answer; when the last time, and whether that was "less often".
    fails: u32,
    failed: Option<(Instant, bool)>,
    /// How long its answers take; and how long ago the first block was named that it had not: as of late, in ms.
    took: f64,
    lacks: f64,
}

pub struct Agreed {
    /// So many must have a block.
    need: usize,
    /// How long a round is, and when the first began.
    every: Duration,
    from: Instant,
    sides: Vec<Side>,
    /// Which two (the lower first) named different blocks at the last height that both spoke of: that height, at how many in a row
    /// they did, and when.
    differed: BTreeMap<(usize, usize), (u64, u32, Instant)>,
    /// The last that enough had; when that was (at first: when this began); and how far apart they come.
    given: Option<(u64, Word)>,
    last: Instant,
    apart: Duration,
    /// How often a side named another block than one of the others at a height.
    pub differ: u64,
}

impl Agreed {
    /// Of so many sides `agree` beside one must have a block.
    pub fn new(sides: usize, agree: usize, every: Duration, now: Instant) -> Agreed {
        Agreed { need: agree + 1, every: every.max(Duration::from_millis(50)), from: now, sides: (0..sides).map(|_| Side::default()).collect(), differed: BTreeMap::new(), given: None, last: now, apart: Duration::ZERO, differ: 0 }
    }

    fn round(&self, t: Instant) -> u128 {
        t.saturating_duration_since(self.from).as_nanos() / self.every.as_nanos()
    }

    /// Whether some block was named a while ago that not enough of them have; or none came for long: those that are asked may stand
    /// still.
    fn waits(&self, now: Instant) -> bool {
        let above = self.given.map_or(0, |g| g.0 + 1);
        let named = self.sides.iter().flat_map(|s| s.chain.range(above..)).any(|(_, b)| now.saturating_duration_since(b.at) > WAITS);
        named || now.saturating_duration_since(self.last) > WAITS.max(self.apart * 5 / 2)
    }

    /// Whether side `i` is asked in every round: it is one of those that are the first to have a block, or a block waits.
    pub fn needed(&self, i: usize, now: Instant) -> bool {
        // (nothing is known of one that never answered: it comes after those that did)
        let cost = |k: usize| match &self.sides[k] {
            s if s.took == 0.0 => (true, f64::MAX, k),
            s => (s.fails > 0, s.took + s.lacks, k),
        };
        (0..self.sides.len()).filter(|k| cost(*k) < cost(i)).count() < self.need || self.waits(now)
    }

    /// Until when it is left alone, having failed.
    fn rests(&self, i: usize, now: Instant) -> Option<Instant> {
        let s = &self.sides[i];
        let (at, less_often) = s.failed.filter(|_| s.fails > 0)?;
        let doubling = secs(1 << (s.fails - 1).min(4));
        Some(at + match (self.needed(i, now), less_often) {
            // (at first no longer than until the next round)
            (true, false) if s.fails == 1 => Duration::ZERO,
            (true, false) => (doubling / 2).min(REST.0),
            (true, true) => doubling.min(REST.1),
            (false, _) => doubling.min(REST.2),
        })
    }

    /// Whether the last block given is not the chain's any more: as many as must agree have said since that they are not as far, or
    /// have another there; not as many that they are past it; and nobody who has it named a new one above it of late: there the
    /// chain goes on, and the others are only behind (unless as many as must agree have another there). What one said before the
    /// block was given is no word against it.
    fn revoked(&self, now: Instant) -> bool {
        let Some((n, hash)) = self.given else { return false };
        let (mut other, mut short, mut past, mut goes_on) = (0, 0, 0, false);
        for s in self.sides.iter().filter(|s| s.fails == 0) {
            let has = s.chain.get(&n).map(|x| x.hash == hash);
            match s.newest {
                _ if has == Some(false) => other += 1,
                Some((m, _)) if m >= n => {
                    past += 1;
                    let of_late = |x: &Named| now.saturating_duration_since(x.at) < BACK.max(self.apart * 5 / 2);
                    goes_on |= m > n && has == Some(true) && s.chain.get(&m).is_some_and(of_late);
                }
                Some((_, t)) if t > self.last => short += 1,
                _ => {}
            }
        }
        past < self.need && (other >= self.need || !goes_on && other + short >= self.need)
    }

    /// Who has this block, by all that they said.
    fn who(&self, n: u64, hash: Word) -> impl Iterator<Item = &Named> {
        self.sides.iter().filter_map(move |s| s.chain.get(&n).filter(|b| b.hash == hash))
    }

    /// The newest block above the last given that enough of them may have, if side `i` is one that may: it is past it, did not say
    /// which one it has there, and is not known to be on another chain than who named it. (Where the one given is the chain's no
    /// more, below that as well: those that they named last. But not while enough of them count as having it still: nothing would
    /// come of it, and each such question is one less for the newest.)
    fn open(&self, i: usize, now: Instant) -> Option<u64> {
        let (above, all) = (self.given.map_or(1, |g| g.0 + 1), 0..self.sides.len());
        let mut named: BTreeSet<u64> = self.sides.iter().flat_map(|s| s.chain.range(above..).map(|x| *x.0)).collect();
        if self.revoked(now) && self.given.is_some_and(|g| self.who(g.0, g.1).count() < self.need) {
            named.extend(self.sides.iter().filter_map(|s| s.newest).map(|x| x.0));
        }
        let silent = |k: usize, n: u64| self.sides[k].fails == 0 && self.sides[k].top >= n && !self.sides[k].chain.contains_key(&n);
        let apart = |j: usize, k: usize| self.differed.get(&(j.min(k), j.max(k))).is_some_and(|d| d.1 > 1 && now < d.2 + self.every * APART);
        let whom = |n: &u64| -> Vec<usize> {
            let said: Vec<(usize, Word)> = all.clone().filter_map(|k| Some((k, self.sides[k].chain.get(n)?.hash))).collect();
            let mut whom = Vec::new();
            for (_, hash) in &said {
                let have: Vec<usize> = said.iter().filter(|x| x.1 == *hash).map(|x| x.0).collect();
                let may: Vec<usize> = all.clone().filter(|k| silent(*k, *n) && !have.iter().any(|j| apart(*j, *k))).collect();
                if have.len() + may.len() >= self.need {
                    whom.extend(may);
                }
            }
            whom
        };
        named.iter().rev().map(|n| (*n, whom(n))).find(|x| !x.1.is_empty()).filter(|x| x.1.contains(&i)).map(|x| x.0)
    }

    /// What side `i` is asked now, and how long its answer is waited for; or until when it is asked nothing. (If another says
    /// something before that, it may be that there is something to ask.)
    pub fn next(&mut self, i: usize, now: Instant) -> Result<(Ask, Duration), Instant> {
        let s = &self.sides[i];
        let wait = match s.fails {
            0 => Duration::from_secs_f64(6.0 * s.took / 1e3).clamp(WAIT.0, WAIT.2),
            n if n % 3 == 0 => WAIT.2,
            _ => WAIT.1,
        };
        let round = self.round(now);
        let next = self.from + self.every * (round as u32 + 1);
        if let Some(t) = self.rests(i, now).filter(|t| *t > now) {
            // (it may be needed sooner than that)
            return Err(t.min(next));
        }
        if let Some(n) = self.open(i, now).filter(|_| s.heights < HEIGHTS) {
            self.sides[i].heights += 1;
            return Ok((Ask::At(n), wait));
        }
        let since = s.asked.map_or(EIGHTH, |t| round - self.round(t));
        if since == 0 || since < EIGHTH && !self.needed(i, now) {
            return Err(next);
        }
        (self.sides[i].asked, self.sides[i].heights) = (Some(now), 0);
        Ok((Ask::Newest, wait))
    }

    /// Side `i` names a block, and with it the one before.
    fn put(&mut self, i: usize, b: &Block, now: Instant) {
        let parent = b.number.checked_sub(1).map(|n| (n, b.parent, None, 0));
        for (number, hash, parent, time) in parent.into_iter().chain([(b.number, b.hash, Some(b.parent), b.time)]) {
            let s = &mut self.sides[i];
            // (its chain turned there: what it said of the blocks from there on is not so any more)
            if s.chain.get(&number).is_some_and(|x| x.hash != hash) {
                s.chain.split_off(&number);
                s.top = number;
            }
            let new = !s.chain.contains_key(&number);
            let x = s.chain.entry(number).or_insert(Named { number, hash, parent, time, at: now, seen: now });
            (x.parent, x.time, x.seen) = (x.parent.or(parent), x.time.max(time), now);
            // (not the lowest: what it said first may be of blocks that nobody else has. Nor the one given, however long ago that was:
            // whether the chain goes on from there is asked of it)
            while s.chain.len() > BLOCKS {
                let first = s.chain.iter().filter(|x| self.given != Some((*x.0, x.1.hash))).min_by_key(|x| (x.1.at, *x.0)).map(|x| *x.0);
                first.and_then(|n| s.chain.remove(&n));
            }
            self.differ += (new && self.sides.iter().any(|s| s.chain.get(&number).is_some_and(|x| x.hash != hash))) as u64;
        }
        for k in (0..self.sides.len()).filter(|k| *k != i) {
            let (one, other, pair) = (&self.sides[i].chain, &self.sides[k].chain, (i.min(k), i.max(k)));
            match one.iter().rev().find_map(|(n, x)| Some((*n, other.get(n)?.hash == x.hash))) {
                Some((_, true)) => drop(self.differed.remove(&pair)),
                // (not for what was compared before)
                Some((n, false)) if n + 1 >= b.number => {
                    let d = self.differed.entry(pair).or_insert((0, 0, now));
                    *d = (n, d.1 + (d.0 != n) as u32, now);
                }
                _ => {}
            }
        }
    }

    /// Side `i` answered what it was asked, or did not, in this time. The newest block that enough of them have now, if that is
    /// another than the last time.
    pub fn said(&mut self, i: usize, ask: Ask, got: Result<Block, Miss>, took: Duration, now: Instant) -> Option<Named> {
        let ms = took.as_secs_f64() * 1e3;
        match (ask, got) {
            (_, Ok(b)) => {
                if ask == Ask::Newest {
                    let first = self.sides.iter().flat_map(|s| s.chain.range(b.number + 1..)).map(|x| x.1.at).min();
                    let s = &mut self.sides[i];
                    let lacks = first.map_or(0.0, |t| now.saturating_duration_since(t).min(secs(60)).as_secs_f64() * 1e3);
                    s.lacks = 0.7 * s.lacks + 0.3 * lacks;
                    s.chain.retain(|n, x| *n <= b.number || now.saturating_duration_since(x.seen) < BACK);
                    (s.top, s.newest) = (s.chain.last_key_value().map_or(0, |x| *x.0).max(b.number), Some((b.number, now)));
                }
                self.put(i, &b, now);
                let s = &mut self.sides[i];
                (s.fails, s.took) = (0, 0.8 * s.took.min(4.0 * ms) + 0.2 * ms);
            }
            // (the machine that answered is not as far as the one before it)
            (Ask::At(n), Err(Miss::NoBlock)) => (self.sides[i].top, self.sides[i].fails) = (n.saturating_sub(1), 0),
            (_, Err(m)) => {
                let s = &mut self.sides[i];
                (s.fails, s.failed) = (s.fails + 1, Some((now, m == Miss::Slower)));
                if matches!(m, Miss::Silent | Miss::Slow) {
                    s.took = s.took.max(0.6 * ms);
                }
            }
        }
        // (what one said who failed ever since, for longer than a while, is taken back by nobody: it does not keep up a block that is
        // the chain's no more)
        let revoked = self.revoked(now);
        for s in self.sides.iter_mut().filter(|s| revoked && s.fails > 0 && s.newest.is_some_and(|x| now.saturating_duration_since(x.1) >= BACK)) {
            s.chain.clear();
            s.top = 0;
        }
        // the highest that so many name by the same hash; first of all the one given, if they still have that
        let all: BTreeSet<(u64, bool, Word)> = self.sides.iter().flat_map(|s| s.chain.values()).map(|b| (b.number, self.given == Some((b.number, b.hash)), b.hash)).collect();
        let (number, _, hash) = all.into_iter().rev().find(|(n, _, h)| self.who(*n, *h).count() >= self.need)?;
        if self.given == Some((number, hash)) || self.given.is_some_and(|g| number <= g.0) && !revoked {
            return None;
        }
        self.apart = (self.apart * 4 + now.saturating_duration_since(self.last).min(secs(30))) / 5;
        (self.given, self.last) = (Some((number, hash)), now);
        let at = self.who(number, hash).map(|b| b.at).min()?;
        let whole = self.who(number, hash).max_by_key(|b| b.parent.is_some())?;
        Some(Named { at, ..whole.clone() })
    }
}

/// Asks the far sides `fars` until `stop`: `agree` beside one must have a block. Where one that is needed says "less often" who
/// asks it beside the views yields (`manners`): without a block there is no view.
pub fn listen(fars: &[String], manners: &[Arc<Mutex<Manners>>], heads: Arc<Heads>, agree: usize, every: Duration, stop: &'static AtomicBool) {
    let all = Arc::new((Mutex::new(Agreed::new(fars.len(), agree, every, Instant::now())), Condvar::new()));
    for (i, (addr, manners)) in fars.iter().zip(manners).enumerate() {
        let mut far = Far::new(addr).unwrap_or_else(|e| crate::die(&e));
        let (all, heads, manners, name) = (all.clone(), heads.clone(), manners.clone(), crate::web::shown(addr));
        std::thread::spawn(move || {
            let mut told: Option<Instant> = None;
            while !stop.load(Relaxed) {
                let (agreed, news) = (&all.0, &all.1);
                let mut g = agreed.lock().unwrap();
                let t = Instant::now();
                let (ask, wait) = match g.next(i, t) {
                    Ok(x) => x,
                    Err(until) => {
                        drop(news.wait_timeout(g, until.saturating_duration_since(t).max(Duration::from_millis(1))));
                        continue;
                    }
                };
                drop(g);
                let got = match ask {
                    Ask::Newest => far.latest(wait),
                    Ask::At(n) => far.at_height(n, wait),
                };
                let (now, why) = (Instant::now(), got.as_ref().err().cloned());
                if let (Ask::Newest, Ok(h)) = (ask, &got) {
                    manners.lock().unwrap().named = Some(h.block.number);
                }
                g = agreed.lock().unwrap();
                let differ = g.differ;
                let new = g.said(i, ask, got.map(|h| h.block), now - t, now);
                let differ = g.differ - differ;
                let yields = why == Some(Miss::Slower) && g.needed(i, now);
                let rests = g.rests(i, now).map_or(Duration::ZERO, |t| t.saturating_duration_since(now));
                if let Some(b) = new {
                    let heard = shard_base::now_ns().saturating_sub(now.saturating_duration_since(b.at).as_nanos() as u64);
                    heads.now(Said { number: b.number, hash: b.hash, parent: b.parent, state_root: None, header: None, time: b.time, l1_block: 0, heard, txs: Vec::new() });
                }
                drop(g);
                news.notify_all();
                if differ > 0 {
                    heads.tally(|t| t.not_theirs += differ);
                }
                let Some(m) = why.filter(|m| *m != Miss::NoBlock || ask == Ask::Newest) else { continue };
                heads.tally(|t| t.not_read += 1);
                if yields {
                    manners.lock().unwrap().yields(now, rests.min(REST_DOOR.1) + Duration::from_millis(500));
                } else if m != Miss::Slower {
                    // (behind its address may be a machine that is well)
                    far.anew();
                }
                if told.is_none_or(|t| t.elapsed() > TOLD) {
                    told = Some(now);
                    println!("{name} does not say which block is its newest: {m}");
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ops::Range;

    /// Numbers that look like chance and are the same each time (splitmix64).
    struct Chance(u64);

    impl Chance {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        fn within(&mut self, a: f64, b: f64) -> f64 {
            a + (b - a) * (self.next() >> 11) as f64 / (1u64 << 53) as f64
        }

        fn is(&mut self, share: f64) -> bool {
            self.within(0.0, 1.0) < share
        }

        fn of<T: Copy>(&mut self, some: &[T]) -> T {
            some[(self.next() % some.len() as u64) as usize]
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Trouble {
        Stuck,
        Broken,
        Hangs,
        Tired,
        /// Each answer takes so much longer.
        Slow(f64),
    }

    #[derive(Clone, Debug)]
    struct Made {
        takes: f64,
        behind: f64,
        /// Of the machines behind its address some have the blocks so much later.
        slower: f64,
        trouble: Vec<(Range<f64>, Trouble)>,
        /// In this time another machine behind its address answers, which has the blocks so much later.
        falls: Option<(Range<f64>, f64)>,
        /// It is on a chain of its own from this time on.
        other: Option<f64>,
    }

    fn made(takes: f64) -> Made {
        Made { takes, behind: 0.0, slower: 0.0, trouble: Vec::new(), falls: None, other: None }
    }

    struct World {
        sides: Vec<Made>,
        blocks: f64,
        agreed: Agreed,
        zero: Instant,
        chance: Chance,
        /// The chain turns at these times: the last so many blocks are others. At these it is put back by so many: they are no more.
        /// And in this time no block is made.
        turns: Vec<(f64, u64)>,
        backs: Vec<(f64, u64)>,
        still: Range<f64>,
        /// What each was asked, when, and what came of it, and when.
        asked: Vec<(f64, usize, Ask, String, f64)>,
        came: Vec<(f64, Named)>,
    }

    impl World {
        fn new(blocks: f64, agree: usize, every: f64, sides: Vec<Made>) -> World {
            let zero = Instant::now();
            World { agreed: Agreed::new(sides.len(), agree, Duration::from_secs_f64(every), zero), sides, blocks, zero, chance: Chance(1), turns: Vec::new(), backs: Vec::new(), still: 0.0..0.0, asked: Vec::new(), came: Vec::new() }
        }

        /// The newest block's number at `t`.
        fn height(&self, t: f64) -> u64 {
            let made = t.max(0.0) - (t.min(self.still.end) - self.still.start).max(0.0);
            1000 + (made / self.blocks) as u64 - self.backs.iter().filter(|x| x.0 <= t).map(|x| x.1).sum::<u64>()
        }

        /// Whether the chain has this block at `t`.
        fn is(&self, b: &Named, t: f64) -> bool {
            b.number <= self.height(t) && b.hash == self.block(b.number, t, false).hash
        }

        /// The block at a height as the chain has it at `t`: which branch it is of is told by its hash.
        fn block(&self, number: u64, t: f64, own: bool) -> Block {
            let hash = |n: u64| {
                let mut h = [0; 32];
                h[..8].copy_from_slice(&n.to_be_bytes());
                let of = |x: &(f64, u64), least: u64| x.0 <= t && n > least;
                h[8] = self.turns.iter().filter(|x| of(x, self.height(x.0) - x.1)).chain(self.backs.iter().filter(|x| of(x, self.height(x.0)))).count() as u8;
                h[9] = own as u8;
                h
            };
            Block { number, hash: hash(number), parent: hash(number - 1), state_root: [0; 32], bal_hash: None, time: 1000 + number, gas_used: 0, base_fee: 0, fields: 15, raw: Default::default() }
        }

        fn answer(&mut self, i: usize, ask: Ask, t: f64, wait: f64) -> (Result<Block, Miss>, f64) {
            let slower = if self.chance.is(0.3) { self.sides[i].slower } else { 0.0 };
            let s = &self.sides[i];
            let trouble = s.trouble.iter().find(|x| x.0.contains(&t)).map(|x| (x.0.start, x.1));
            let takes = match trouble.map(|x| x.1) {
                Some(Trouble::Hangs) => return (Err(Miss::Silent), wait),
                Some(Trouble::Broken) => return (Err(Miss::Broken("refused".into())), 0.01),
                Some(Trouble::Tired) => return (Err(Miss::Slower), s.takes),
                Some(Trouble::Slow(x)) => s.takes + x,
                _ => s.takes,
            };
            if takes > wait {
                return (Err(Miss::Silent), wait);
            }
            let falls = s.falls.iter().find(|x| x.0.contains(&t)).map_or(0.0, |x| x.1);
            let sees = trouble.filter(|x| x.1 == Trouble::Stuck).map_or(t + takes / 2.0, |x| x.0) - s.behind - slower - falls;
            let top = self.height(sees);
            let n = if let Ask::At(n) = ask { n } else { top };
            (if n > top { Err(Miss::NoBlock) } else { Ok(self.block(n, sees, s.other.is_some_and(|o| sees > o))) }, takes)
        }

        fn run(&mut self, until: f64) -> &mut World {
            let n = self.sides.len();
            // (what each is asked and when that is answered; or when it is looked at again)
            let mut lines: Vec<(f64, Option<(Ask, Result<Block, Miss>, f64)>)> = vec![(0.0, None); n];
            loop {
                let i = (0..n).min_by(|a, b| lines[*a].0.total_cmp(&lines[*b].0)).unwrap();
                let t = lines[i].0;
                if t > until {
                    return self;
                }
                let now = self.zero + Duration::from_secs_f64(t);
                if let Some((ask, got, took)) = lines[i].1.take() {
                    self.asked.push((t - took, i, ask, got.as_ref().map_or_else(|m| format!("{m:?}"), |b| b.number.to_string()), took));
                    if let Some(b) = self.agreed.said(i, ask, got, Duration::from_secs_f64(took), now) {
                        self.came.push((t, b));
                    }
                    // (all are looked at again)
                    lines.iter_mut().filter(|l| l.1.is_none()).for_each(|l| l.0 = l.0.min(t));
                    continue;
                }
                match self.agreed.next(i, now) {
                    Ok((ask, wait)) => {
                        let (got, took) = self.answer(i, ask, t, wait.as_secs_f64());
                        lines[i] = (t + took, Some((ask, got, took)));
                    }
                    Err(next) => {
                        assert!(next > now, "{i} is looked at for ever at {t}");
                        lines[i].0 = (next - self.zero).as_secs_f64() + 1e-6;
                    }
                }
            }
        }

        /// The longest time without a new block from `a` to `b`, less the time between two blocks.
        fn gap(&self, a: f64, b: f64) -> f64 {
            let times: Vec<f64> = std::iter::once(a).chain(self.came.iter().map(|c| c.0).filter(|t| (a..b).contains(t))).chain([b]).collect();
            times.windows(2).map(|w| w[1] - w[0]).fold(0.0, f64::max) - self.blocks
        }

        /// How old the block is that is the newest given, at each tenth of a second from `a` to `b`: in the mean.
        fn old(&self, a: f64, b: f64) -> f64 {
            let (mut sum, mut n, mut t) = (0.0, 0, a);
            while t < b {
                let last = self.came.iter().rev().find(|c| c.0 <= t).map_or(0.0, |c| (c.1.number - 1000) as f64 * self.blocks);
                (sum, n, t) = (sum + t - last, n + 1, t + 0.1);
            }
            sum / n as f64
        }

        fn calls(&self, i: usize, a: f64, b: f64) -> f64 {
            self.asked.iter().filter(|q| q.1 == i && (a..b).contains(&q.0)).count() as f64 / (b - a)
        }

        fn told(&self, a: f64, b: f64) -> String {
            let asked = self.asked.iter().map(|q| (q.0 + q.4, format!("{:.2}: {} {:?} in {:.2} s: {}", q.0, q.1, q.2, q.4, q.3)));
            let came = self.came.iter().map(|c| (c.0, format!("{:.2}: BLOCK {}", c.0, c.1.number)));
            let mut all: Vec<(f64, String)> = asked.chain(came).filter(|x| (a..b).contains(&x.0)).collect();
            all.sort_by(|a, b| a.0.total_cmp(&b.0));
            all.into_iter().map(|x| x.1).collect::<Vec<_>>().join("\n")
        }
    }

    /// What was wrong when one side was the first, and the others were asked whether they have its blocks: one late answer stopped
    /// the views for 42 s, a short outage made them 30 s old for good, a side that hung or was slow held every block back.
    #[test]
    fn whatever_becomes_of_one_side_blocks_come_while_enough_are_well() {
        let is = |takes: f64, from: f64, to: f64, how: Trouble| Made { trouble: vec![(from..to, how)], ..made(takes) };
        let behind = |by: f64| Made { behind: by, ..made(0.03) };
        let late = || is(0.05, 12.0, 12.6, Trouble::Slow(3.0));
        for (name, sides, gap, old) in [
            ("all are well", vec![made(0.03), made(0.05), made(0.06)], 0.8, 0.6),
            ("one is slow", vec![made(0.03), made(1.6), made(0.05)], 0.8, 0.6),
            ("one late answer, another stands still", vec![made(0.03), is(0.03, 5.0, 999.0, Trouble::Stuck), late()], 2.2, 0.6),
            ("one late answer, another is far behind", vec![made(0.03), behind(30.0), late()], 2.2, 0.6),
            ("one is away for six seconds, another is far behind", vec![is(0.03, 12.0, 18.0, Trouble::Broken), behind(30.0), made(0.05)], 9.0, 0.6),
            ("one is away for six seconds, another is a little behind", vec![is(0.03, 12.0, 18.0, Trouble::Broken), behind(4.0), made(0.05)], 9.0, 0.6),
            ("one is away for six seconds, another stands still", vec![is(0.03, 12.0, 18.0, Trouble::Broken), is(0.03, 5.0, 999.0, Trouble::Stuck), made(0.05)], 9.0, 0.6),
            ("one hangs from then on", vec![is(0.03, 12.0, 999.0, Trouble::Hangs), made(0.03), made(0.05)], 1.8, 0.6),
            ("each answer of one takes six seconds more", vec![is(0.03, 12.0, 999.0, Trouble::Slow(6.0)), made(0.03), made(0.05)], 1.8, 0.6),
            ("one names blocks that nobody has yet", vec![made(0.03), made(0.03), behind(-100.0)], 0.8, 0.6),
            ("the same, and one is away for six seconds", vec![is(0.03, 12.0, 18.0, Trouble::Broken), made(0.03), behind(-100.0)], 9.0, 0.6),
            ("two of three say less often for six seconds", vec![is(0.03, 12.0, 18.0, Trouble::Tired), is(0.03, 12.0, 18.0, Trouble::Tired), made(0.05)], 11.0, 0.6),
        ] {
            let mut w = World::new(0.25, 1, 0.5, sides);
            w.run(140.0);
            let (g, o) = (w.gap(2.0, 140.0), w.old(100.0, 140.0));
            println!("{name}: {g:.1} s without a new block at the most, {o:.2} s old at the end; {:.1} {:.1} {:.1} questions a second", w.calls(0, 100.0, 140.0), w.calls(1, 100.0, 140.0), w.calls(2, 100.0, 140.0));
            assert!(g < gap && o < old, "{name}\n{}", w.told(10.0, 30.0));
        }
    }

    /// Each round costs a question to each of those that must agree, and one more where one is past the other's block. The rest are
    /// asked now and then.
    #[test]
    fn no_more_are_asked_than_must_agree() {
        for (sides, agree) in [(1, 0), (2, 0), (2, 1), (3, 1), (5, 1), (5, 2)] {
            for blocks in [0.1, 0.25, 2.0, 12.0] {
                let mut w = World::new(blocks, agree, 0.5, (0..sides).map(|i| Made { behind: 0.1 * i as f64, ..made(0.03 + 0.01 * i as f64) }).collect());
                w.run(120.0);
                let each: Vec<f64> = (0..sides).map(|i| w.calls(i, 20.0, 120.0)).collect();
                let all = each.iter().sum::<f64>();
                let (o, is) = (w.old(20.0, 120.0), format!("{sides} sides, {agree} beside one, blocks each {blocks} s: {each:.2?} questions a second"));
                println!("{is}, {o:.2} s old");
                assert!(all < 4.2 * (agree + 1) as f64 + 0.6 * (sides - agree - 1) as f64 && o < 0.5 + 0.6 * blocks + 0.1 * agree as f64, "{is}, {o:.2} s old\n{}", w.told(100.0, 104.0));
            }
        }
    }

    #[test]
    fn a_chain_that_turns_is_followed_onto_its_new_way() {
        for blocks in [0.25, 2.0, 12.0] {
            for (sides, agree) in [(1, 0), (3, 1)] {
                let mut w = World::new(blocks, agree, 0.5, (0..sides).map(|i| Made { behind: 0.2 * i as f64, ..made(0.05) }).collect());
                w.turns = vec![(100.3, 1), (150.3, 3)];
                w.run(200.0);
                for (at, branch) in [(100.3, 1), (150.3, 2)] {
                    let new = w.came.iter().find(|c| c.1.hash[8] == branch).map_or(f64::INFINITY, |c| c.0 - at);
                    assert!(new < 1.0 + 3.0 * blocks && w.came.iter().all(|c| c.0 < at + 1.0 + 3.0 * blocks || c.1.hash[8] >= branch), "blocks each {blocks} s, {sides} sides: the first of the new way after {new:.1} s\n{}", w.told(at - 1.0, at + 6.0));
                }
            }
        }
    }

    /// The chain is put back, and goes on from there at once or stands still. The heads follow that when nobody has named the blocks
    /// that are gone for a while: also where the two that must agree name no block in common, being asked at different moments.
    #[test]
    fn a_chain_that_is_put_back_is_followed_down() {
        for (blocks, every, apart) in [(0.1, 0.5, 0.3), (0.25, 0.5, 0.2), (0.25, 2.0, 0.6), (0.45, 2.0, 1.0), (2.0, 0.5, 0.0), (2.0, 0.5, 1.0), (12.0, 0.5, 0.2)] {
            for (still, by) in [(true, 3), (true, 50), (false, 3), (false, 500)] {
                for (sides, agree) in [(1, 0), (2, 1), (3, 1)] {
                    let mut w = World::new(blocks, agree, every, (0..sides).map(|i| Made { behind: apart * i as f64, ..made(0.03 + 0.02 * i as f64) }).collect());
                    (w.backs, w.still) = (vec![(100.3, by)], if still { 100.3..160.0 } else { 0.0..0.0 });
                    w.run(200.0);
                    let right = w.came.iter().find(|c| c.0 > 100.3 && w.is(&c.1, c.0)).map_or(f64::INFINITY, |c| c.0 - 100.3);
                    let is = format!("blocks each {blocks} s, asked each {every} s, {sides} sides {apart} s apart, put back by {by}, still: {still}: {right:.1} s until a block of the chain's is given");
                    println!("{is}");
                    assert!(right < 11.0 + 2.0 * every + 2.0 * apart + if still { 0.0 } else { blocks }, "{is}\n{}", w.told(99.0, 120.0));
                }
            }
        }
    }

    /// Who is only behind, or away, puts nothing back while the chain goes on, though nobody but one well one has the newest. Nor is
    /// anybody asked for their old blocks then.
    #[test]
    fn who_is_only_behind_puts_nothing_back() {
        for blocks in [0.1, 0.25, 2.0] {
            for by in [4.0, 9.0, 11.0, 14.0, 20.0, 30.0] {
                let (well, falls) = (made(0.05), Made { falls: Some((20.0..60.0, by)), ..made(0.03) });
                let away = Made { trouble: vec![(100.0..125.0, Trouble::Broken)], ..made(0.03) };
                let behind = Made { behind: by, ..made(0.04) };
                // (of the machines behind one address some are two seconds late)
                let differs = Made { slower: 2.0, ..made(0.9) };
                for sides in [
                    vec![falls.clone(), well.clone()],
                    vec![well.clone(), falls.clone()],
                    vec![well.clone(), away.clone(), behind.clone()],
                    vec![behind.clone(), behind.clone(), well.clone(), well.clone()],
                    vec![differs, well.clone(), behind.clone()],
                    // (more are behind, or away, than must agree)
                    vec![well.clone(), falls, behind.clone()],
                    vec![well, away, behind.clone(), behind],
                ] {
                    let mut w = World::new(blocks, 1, 0.5, sides);
                    w.run(200.0);
                    let back = w.came.windows(2).find(|x| x[1].1.number < x[0].1.number);
                    assert!(back.is_none(), "blocks each {blocks} s, {by} s behind, {} sides: {back:?}\n{}", w.sides.len(), w.told(back.unwrap()[1].0 - 12.0, back.unwrap()[1].0 + 1.0));
                    let given = |t: f64| w.came.iter().rev().find(|c| c.0 < t).map_or(0, |c| c.1.number);
                    let old = w.asked.iter().find(|q| matches!(q.2, Ask::At(n) if n < given(q.0)));
                    assert!(old.is_none(), "blocks each {blocks} s, {by} s behind, {} sides: {old:?}\n{}", w.sides.len(), w.told(old.unwrap().0 - 3.0, old.unwrap().0 + 5.0));
                }
            }
        }
    }

    /// The last word of one that is away since does not count for ever: not where the chain was put back while it was away, nor
    /// where it was the only one that named the block.
    #[test]
    fn who_is_away_keeps_no_dead_block_up() {
        let away = |from: f64, behind: f64| Made { behind, trouble: vec![(from..250.0, Trouble::Broken)], ..made(0.03) };
        for (blocks, every) in [(0.1, 0.5), (0.25, 0.5), (0.25, 2.0), (2.0, 0.5), (12.0, 0.5)] {
            for (still, by) in [(true, 3), (true, 50), (false, 3), (false, 500)] {
                for sides in [vec![away(100.2, 0.0), away(100.2, 0.0), made(0.04), made(0.05)], vec![made(0.04), away(100.2, 0.0), made(0.05), away(100.1, 0.1)]] {
                    let mut w = World::new(blocks, 1, every, sides);
                    (w.backs, w.still) = (vec![(100.3, by)], if still { 100.3..160.0 } else { 0.0..0.0 });
                    w.run(200.0);
                    // (the last one given may be the chain's still)
                    let stays = w.came.iter().rev().find(|c| c.0 <= 100.3).is_some_and(|c| w.is(&c.1, 100.4));
                    let right = w.came.iter().find(|c| c.0 > 100.3 && w.is(&c.1, c.0)).map_or(f64::INFINITY, |c| c.0 - 100.3).min(if stays { 0.0 } else { f64::INFINITY });
                    let is = format!("blocks each {blocks} s, asked each {every} s, put back by {by}, still: {still}: {right:.1} s until a block of the chain's is given");
                    println!("{is}");
                    assert!(right < 13.0 + 2.0 * every + if still { 0.0 } else { blocks }, "{is}\n{}", w.told(99.0, 120.0));
                    // (and it does not come up again, as long as they are away)
                    let from = 100.3 + right;
                    assert!(w.came.iter().all(|c| c.0 < from || w.is(&c.1, c.0)), "{is}\n{}", w.told(from - 1.0, from + 20.0));
                }
            }
            let mad = Made { falls: Some((20.0..21.0, -1e5)), trouble: vec![(21.0..80.0, Trouble::Broken)], ..made(0.03) };
            let mut w = World::new(blocks, 0, every, vec![mad, made(0.05), made(0.06)]);
            w.run(120.0);
            let gap = w.gap(2.0, 120.0);
            println!("blocks each {blocks} s, asked each {every} s, one names a block that nobody has, and is away: {gap:.1} s without a block");
            assert!(gap < 13.0 + 2.0 * every + blocks, "{gap:.1} s\n{}", w.told(18.0, 50.0));
        }
    }

    /// One turn of the chain is seen by one side before the other. The heads go on with the next rounds.
    #[test]
    fn a_turn_that_one_sees_first_does_not_set_two_apart() {
        for (blocks, every, apart) in [(0.1, 0.5, 0.3), (0.1, 2.0, 1.0), (0.25, 1.0, 1.0), (0.45, 2.0, 1.0)] {
            let mut longest = 0.0f64;
            for k in 0..60 {
                let mut w = World::new(blocks, 1, every, vec![made(0.03), Made { behind: apart, ..made(0.05) }]);
                w.turns = vec![(100.0 + 0.13 * k as f64, 1)];
                w.run(130.0);
                let gap = w.gap(95.0, 130.0);
                longest = longest.max(gap);
                assert!(gap < 3.5 * every + 2.0 * blocks, "blocks each {blocks} s, asked each {every} s: {gap:.1} s\n{}", w.told(98.0, 120.0));
            }
            println!("blocks each {blocks} s, asked each {every} s: {longest:.1} s at the most");
        }
    }

    /// One that is on a chain of its own is not followed, and does not hold the others back; of two, neither is.
    #[test]
    fn a_block_is_taken_only_if_enough_have_it() {
        let own = |takes: f64| Made { other: Some(50.0), ..made(takes) };
        for (sides, stands) in [(vec![own(0.01), made(0.05), made(0.06)], false), (vec![made(0.05), own(0.01)], true)] {
            let mut w = World::new(0.25, 1, 0.5, sides);
            w.run(150.0);
            assert!(w.came.iter().all(|c| c.1.hash[9] == 0) && w.agreed.differ > 0);
            assert_eq!(w.gap(2.0, 150.0) > 90.0, stands, "{}", w.told(48.0, 60.0));
        }
        // a block that is named only as another's parent is enough of it, and it is as old as the first that named it says
        let t = Instant::now();
        let at = |s: u64| t + secs(s);
        let block = |number: u64, tag: u8, parent: u8| Block { number, hash: [tag; 32], parent: [parent; 32], state_root: [0; 32], bal_hash: None, time: number, gas_used: 0, base_fee: 0, fields: 15, raw: Default::default() };
        let mut a = Agreed::new(2, 1, secs(1), t);
        assert_eq!(a.said(0, Ask::Newest, Ok(block(10, 10, 9)), secs(0), at(1)), None);
        let got = a.said(1, Ask::Newest, Ok(block(11, 11, 10)), secs(0), at(2)).unwrap();
        assert_eq!((got.number, got.hash, got.parent, got.time, got.at), (10, [10; 32], Some([9; 32]), 10, at(1)));
        // the other is past it: it is asked for the first's block by its number, and nothing is given twice
        assert_eq!(a.said(0, Ask::Newest, Ok(block(15, 15, 14)), secs(0), at(3)), None);
        assert_eq!(a.said(1, Ask::Newest, Ok(block(13, 13, 12)), secs(0), at(3)), None);
        assert_eq!((a.next(0, at(3)).map(|x| x.0), a.next(1, at(3)).map(|x| x.0)), (Ok(Ask::At(13)), Ok(Ask::Newest)));
        assert_eq!(a.said(0, Ask::At(13), Ok(block(13, 13, 12)), secs(0), at(3)).map(|b| b.number), Some(13));
        assert_eq!(a.said(0, Ask::At(13), Ok(block(13, 13, 12)), secs(0), at(4)), None);
        // it says it has not the block at a height that it was past: another machine. It is asked for that again when it is past it
        assert_eq!(a.said(0, Ask::Newest, Ok(block(20, 20, 19)), secs(0), at(5)), None);
        assert_eq!((a.said(1, Ask::Newest, Ok(block(17, 17, 16)), secs(0), at(5)), a.open(0, at(5)), a.open(1, at(5))), (None, Some(17), None));
        assert_eq!((a.said(0, Ask::At(17), Err(Miss::NoBlock), secs(0), at(5)), a.open(0, at(5))), (None, Some(16)));
        assert_eq!((a.said(0, Ask::Newest, Ok(block(21, 21, 20)), secs(0), at(6)), a.open(0, at(6))), (None, Some(17)));
    }

    /// One is on a chain of its own for good. Two others that have the same blocks go on, however far one is behind the other; and
    /// where there is no other nobody is asked much more often for that than once in each round.
    #[test]
    fn one_on_a_chain_of_its_own_does_not_stop_the_others_and_is_not_asked_without_end() {
        for blocks in [0.1, 0.25, 2.0] {
            for behind in [None, Some(0.3), Some(4.0), Some(8.0), Some(12.0), Some(20.0), Some(40.0)] {
                let own = Made { other: Some(20.0), behind: 0.3, ..made(0.04) };
                let sides = [made(0.03), own].into_iter().chain(behind.map(|b| Made { behind: b, ..made(0.05) })).collect();
                let mut w = World::new(blocks, 1, 0.5, sides);
                w.run(400.0);
                let from = 25.0 + behind.unwrap_or(0.0);
                let (gap, each) = (w.gap(from, 400.0), (0..w.sides.len()).map(|i| w.calls(i, 100.0, 400.0)).collect::<Vec<_>>());
                let is = format!("blocks each {blocks} s, a third {behind:?} s behind: {gap:.1} s without a new block at the most, {each:.1?} questions a second");
                println!("{is}");
                assert!(behind.is_none() || gap < 4.0, "{is}\n{}", w.told(100.0, 104.0));
                assert!(each.iter().all(|n| *n < 5.0) && w.came.iter().all(|c| c.1.hash[9] == 0), "{is}\n{}", w.told(100.0, 104.0));
            }
        }
    }

    /// A situation made by chance; what is promised of it: while enough of them are well no block waits for long.
    #[test]
    fn whatever_is_wrong_with_the_sides_blocks_come_while_enough_are_well() {
        let (many, first) = (std::env::var("SITUATIONS").map_or(300, |n| n.parse().unwrap()), std::env::var("FROM").map_or(0, |n| n.parse().unwrap()));
        let (mut bad, mut of, mut longest) = (Vec::new(), 0, 0.0f64);
        for seed in first..first + many {
            let mut c = Chance(seed);
            let n = c.of(&[1, 2, 2, 3, 3, 4, 5]);
            let agree = c.of(&[0, 1, 1, 2]).min(n - 1);
            let (blocks, every) = (c.of(&[0.1, 0.25, 0.25, 1.0, 2.0, 12.0]), c.of(&[0.5, 0.5, 1.0, 2.0]));
            let (mut sides, mut wrong) = (Vec::new(), 0);
            for _ in 0..n {
                let mut s = Made { behind: c.of(&[0.0, 0.0, 0.1, 0.3, 0.8, 4.0, 30.0]), slower: c.of(&[0.0, 0.0, 0.0, 0.3, 2.0]), ..made(c.of(&[0.02, 0.05, 0.1, 0.3, 0.9])) };
                let mut t = c.within(0.0, 120.0);
                while t < 300.0 && c.is(0.7) {
                    let long = c.of(&[0.5, 1.0, 3.0, 8.0, 20.0, 60.0, 120.0]);
                    s.trouble.push((t..t + long, c.of(&[Trouble::Stuck, Trouble::Broken, Trouble::Hangs, Trouble::Tired, Trouble::Slow(1.3), Trouble::Slow(3.0), Trouble::Slow(6.0)])));
                    t += long + c.within(1.0, 100.0);
                }
                // (so many are not to be believed at the most: they name blocks that nobody has, or are on a chain of their own)
                if c.is(0.1) && wrong < agree {
                    wrong += 1;
                    match c.is(0.5) {
                        true => s.behind = -20.0,
                        false => s.other = Some(c.within(0.0, 300.0)),
                    }
                }
                sides.push(s);
            }
            let is = format!("seed {seed}: {} beside one, blocks each {blocks} s, asked each {every} s: {sides:#?}", agree);
            let mut w = World::new(blocks, agree, every, sides);
            w.chance = Chance(seed + 77);
            w.run(300.0);
            // (well: no trouble, not far behind, on the chain, and quick)
            let well = |s: &Made, a: f64, b: f64| s.behind.abs() < 1.0 && !s.trouble.iter().any(|x| x.0.start < b && x.0.end > a) && s.other.is_none_or(|o| o > b);
            let times: Vec<f64> = std::iter::once(0.0).chain(w.came.iter().map(|c| c.0)).chain([300.0]).collect();
            for x in times.windows(2) {
                let (a, b) = (x[0], x[1]);
                let long = b - a - 2.0 * blocks;
                if w.sides.iter().filter(|s| well(s, a, b)).count() > agree {
                    longest = longest.max(long);
                    if long > 3.0 + 2.0 * every {
                        of += 1;
                        bad.push(format!("{is}\nno block for {:.1} s from {a:.1} on\n{}", b - a, w.told(a - 2.0, (b + 0.1).min(a + 12.0))));
                        break;
                    }
                }
            }
        }
        bad.truncate(std::env::var("SHOWN").map_or(4, |n| n.parse().unwrap()));
        println!("{of} of {many} situations; the longest without a block while enough were well: {longest:.1} s\n{}", bad.join("\n\n"));
        assert!(of * 200 <= many as usize, "{of} of {many}");
    }
}
