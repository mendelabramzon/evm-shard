//! The blocks of a chain as whoever makes them says them: heard, not yet proved of -- the newest of them, for a
//! follower that takes the newest it can prove and passes over the rest.

use crate::beat::{self, Rhythm};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// How many blocks are remembered (a minute and a half of ten a second), and transactions told by their hash.
const BLOCKS: usize = 1024;
const TXS: usize = 1 << 16;
/// How far a signed block's own time may be from this machine's clock, in seconds: behind it, before it. (One signed
/// long ago is as well signed as the newest: whoever passes blocks on could pass that one on again.)
const BEHIND: u64 = 60;
const BEFORE: u64 = 15;

/// A block as its maker says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Said {
    pub number: u64,
    pub hash: [u8; 32],
    /// The block before it, where what was signed says it (an OP Stack payload does).
    pub parent: Option<[u8; 32]>,
    /// The root of the state after it, where what was signed says it (an OP Stack payload does; a Nitro message names
    /// the block's hash, and the root is in the header of that hash).
    pub state_root: Option<[u8; 32]>,
    /// Seconds. 0: not said (a Nitro message that came by way of Ethereum has the time it was sent there).
    pub time: u64,
    /// Ethereum's block as the message has it (Nitro), or 0.
    pub l1_block: u64,
    /// When it was heard: nanoseconds since 1970.
    pub heard: u64,
    /// Its transactions' canonical bytes, in order.
    pub txs: Vec<Vec<u8>>,
}

#[derive(Clone, Debug, Default)]
pub struct Tally {
    pub blocks: u64,
    pub connects: u64,
    /// What did not come (yet) between the first that was heard and the newest: messages of a feed, blocks of a gossip. And
    /// what did not come in its place, and came later: said by another, or fetched.
    pub gaps: u64,
    pub late: u64,
    pub not_theirs: u64,
    pub not_read: u64,
    /// Signed by the right key and not written as its messages are: the block is taken, what else it says is not.
    pub odd: u64,
    /// Blocks said again under another hash: the chain turned.
    pub turned: u64,
    /// Blocks signed by the right key whose time is not the present's; by how many seconds the last was off (more than
    /// 0: behind this machine's clock).
    pub untimely: u64,
    pub off: i64,
}

/// Where a transaction was heard: its block, its place among the block's signed transactions, when.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub block: u64,
    pub index: u32,
    pub heard: u64,
}

#[derive(Default)]
struct Inner {
    /// In the order of their numbers.
    recent: VecDeque<Said>,
    places: HashMap<[u8; 32], Place>,
    order: VecDeque<([u8; 32], u64)>,
    tally: Tally,
    /// Blocks that were the chain's until it turned: said again, they are not.
    gone: VecDeque<[u8; 32]>,
    /// The chain turned at or below this number, and where is not known: what is not remembered up to it may be of
    /// either branch.
    doubt: u64,
    /// The highest number that was said, and which below it did not come (of the last of them).
    high: u64,
    missing: BTreeSet<u64>,
}

impl Inner {
    /// Where the block `number` is or would be.
    fn at(&self, number: u64) -> usize {
        self.recent.partition_point(|b| b.number < number)
    }

    /// The blocks from `i` on are the chain's no more, nor are their transactions.
    fn turn(&mut self, i: usize) {
        for b in self.recent.drain(i..) {
            for t in &b.txs {
                let h = shard_base::keccak::keccak256(t);
                if self.places.get(&h).is_some_and(|p| p.block == b.number) {
                    self.places.remove(&h);
                }
            }
            self.gone.push_back(b.hash);
        }
        while self.gone.len() > BLOCKS {
            self.gone.pop_front();
        }
    }

    /// What a feed or a gossip did not bring is known by the blocks' numbers, until it comes late.
    fn count(&mut self, number: u64) {
        if self.high > 0 && number > self.high {
            self.tally.gaps += number - self.high - 1;
            self.missing.extend((self.high + 1).max(number.saturating_sub(BLOCKS as u64))..number);
        }
        let late = self.missing.remove(&number) as u64;
        (self.tally.gaps, self.tally.late) = (self.tally.gaps - late, self.tally.late + late);
        self.high = self.high.max(number);
        while self.missing.len() > BLOCKS {
            self.missing.pop_first();
        }
    }

    /// Where its transactions are is told from now on.
    fn place(&mut self, b: &Said) {
        for (i, t) in b.txs.iter().enumerate() {
            let h = shard_base::keccak::keccak256(t);
            if self.places.insert(h, Place { block: b.number, index: i as u32, heard: b.heard }).is_none_or(|p| p.block != b.number) {
                self.order.push_back((h, b.number));
            }
        }
        while self.order.len() > TXS {
            let (old, block) = self.order.pop_front().unwrap();
            if self.places.get(&old).is_some_and(|p| p.block == block) {
                self.places.remove(&old);
            }
        }
    }

    /// The same of all blocks up to `number`: their branch ended somewhere at or below it.
    fn turn_below(&mut self, number: u64) {
        let above = self.recent.split_off(self.at(number + 1));
        self.turn(0);
        self.recent = above;
        self.doubt = self.doubt.max(number);
    }
}

#[derive(Default)]
pub struct Heads {
    inner: Mutex<Inner>,
    news: Condvar,
    /// Set when the key the blocks are signed with is not the chain's any more: nothing more is taken.
    shut: AtomicBool,
    /// When that was last asked of Ethereum and answered (nanoseconds since 1970), and the answer.
    signer: Mutex<Option<(u64, bool)>>,
}

impl Heads {
    /// A block signed by its maker, passed on by anybody: taken if its time is the present's. One that says no time has that
    /// of the block before it: it is taken only where blocks near it were heard, and in the last minute. `missed`: it comes
    /// after all that were taken, so it is no old one said again; if it is of a while ago it is no head for that (who passes
    /// it on may be as far behind with all of them), but what is in it is in the chain, and is told. Whether anything was
    /// taken of it.
    pub fn signed(&self, b: Said, missed: bool) -> bool {
        let now = b.heard / 1_000_000_000;
        {
            let mut g = self.inner.lock().unwrap();
            let timely = match b.time {
                0 => g.recent.back().is_some_and(|l| b.number <= l.number + BLOCKS as u64 && l.time + BEHIND >= now),
                t => t + BEHIND >= now && t <= now + BEFORE,
            };
            if !timely {
                g.tally.untimely += 1;
                if b.time > 0 {
                    g.tally.off = now as i64 - b.time as i64;
                }
                if missed && !self.shut.load(Relaxed) {
                    g.place(&b);
                    drop(g);
                    self.news.notify_all();
                    return true;
                }
                return false;
            }
        }
        self.say(b);
        true
    }

    /// The same of a chain whose blocks are all said one after the other by a feed, whoever passes it on: another feed that is some
    /// way behind, or an archive. One that did not come before, or comes after all that did, is no old one said again.
    pub fn fed(&self, b: Said) -> bool {
        let number = b.number;
        let missed = {
            let g = self.inner.lock().unwrap();
            g.high > 0 && (number > g.high || g.missing.contains(&number))
        };
        let took = self.signed(b, missed);
        if took {
            self.inner.lock().unwrap().count(number);
        }
        took
    }

    /// Which blocks did not come, and the newest that did (0: none did).
    pub fn missing(&self) -> (Vec<u64>, u64) {
        let g = self.inner.lock().unwrap();
        (g.missing.iter().copied().collect(), g.high)
    }

    /// Nobody has these any more: they stay counted as what did not come, and are looked for no longer.
    pub fn give_up(&self, numbers: impl Iterator<Item = u64>) {
        let mut g = self.inner.lock().unwrap();
        for n in numbers {
            g.missing.remove(&n);
        }
    }

    /// The next block; or one that comes late, and goes to its place; or another at a number that was heard: the chain
    /// turned there. A block below the newest is no turn by itself -- anybody can say an old one again.
    pub fn say(&self, mut b: Said) {
        if self.shut.load(Relaxed) {
            return;
        }
        let mut g = self.inner.lock().unwrap();
        if g.gone.contains(&b.hash) {
            return;
        }
        let mut i = g.at(b.number);
        let there = g.recent.get(i).filter(|x| x.number == b.number).map(|x| x.hash);
        let not_its = |child: &Said, of: &Said| child.number == of.number + 1 && child.parent.is_some_and(|p| p != of.hash);
        let mut turned = there.is_some();
        match there {
            Some(h) if h == b.hash => return,
            Some(_) => g.turn(i),
            // before everything that is remembered: of no use
            None if i == 0 && !g.recent.is_empty() => return,
            // late, and not the parent of what was heard to come after it: of another branch, whichever is the chain's
            None if g.recent.get(i).is_some_and(|x| not_its(x, &b)) => return,
            None => {}
        }
        if i > 0 && not_its(&b, &g.recent[i - 1]) {
            // the one before it is of another branch than this one, and so may be all before that
            g.turn_below(b.number - 1);
            (i, turned) = (0, true);
        }
        if let Some(before) = i.checked_sub(1).map(|k| &g.recent[k]) {
            // (as Nitro makes a block of a message that was long under way: neither goes back)
            if b.time == 0 {
                b.time = before.time;
            }
            b.l1_block = b.l1_block.max(before.l1_block);
        }
        g.tally.turned += turned as u64;
        g.tally.blocks += 1;
        if b.state_root.is_some() {
            g.count(b.number);
        }
        g.place(&b);
        g.recent.insert(i, b);
        if g.recent.len() > BLOCKS {
            g.recent.pop_front();
        }
        drop(g);
        self.news.notify_all();
    }

    /// The newest block there is now, where nobody signs one and [`crate::agreed`] finds out which it is: so there is none above
    /// it (any more), whatever was said. And where the chain turned, what was before this one may be of the other branch as well,
    /// unless it is known to be on this one's way.
    pub fn now(&self, b: Said) {
        {
            let mut g = self.inner.lock().unwrap();
            let i = g.at(b.number);
            let known = g.recent.get(i).is_some_and(|x| x.number == b.number && x.hash == b.hash);
            let next = |x: &Said| x.number == b.number + 1 && x.parent == Some(b.hash);
            let follows = known || g.recent.get(i).is_some_and(next) || i.checked_sub(1).is_some_and(|k| b.parent == Some(g.recent[k].hash));
            let turned = i + (known as usize) < g.recent.len();
            if turned && !follows && b.number > 0 {
                g.turn_below(b.number - 1);
            }
            let end = g.at(b.number) + known as usize;
            g.turn(end);
            // (what was given up may be the chain's again: here only the last word counts)
            g.gone.retain(|h| *h != b.hash);
            g.tally.turned += turned as u64;
        }
        self.news.notify_all();
        self.say(b);
    }

    /// The block `number` is proved to follow `parent`. If another was heard before it, the chain turned unheard.
    pub fn linked(&self, number: u64, parent: &[u8; 32]) {
        let mut g = self.inner.lock().unwrap();
        let before = number.saturating_sub(1);
        if g.recent.get(g.at(before)).is_some_and(|x| x.number == before && x.hash != *parent) {
            g.turn_below(before);
            g.tally.turned += 1;
        }
    }

    /// Whether the block is known not to be the chain's any more, or cannot be told from one that is not.
    pub fn dead(&self, number: u64, hash: &[u8; 32]) -> bool {
        let g = self.inner.lock().unwrap();
        match g.recent.get(g.at(number)).filter(|x| x.number == number) {
            Some(x) => x.hash != *hash,
            None => number <= g.doubt || g.gone.contains(hash),
        }
    }

    /// The hash of block `number` on the way down from a block `from` that names `parent` as the one before it: as far as every
    /// block between was heard, each the parent of the next. (What was heard at that number alone may be of a branch that the
    /// chain has left since, where blocks were passed over.)
    pub fn before(&self, from: u64, parent: &[u8; 32], number: u64) -> Option<[u8; 32]> {
        let g = self.inner.lock().unwrap();
        let (mut n, mut hash) = (from.checked_sub(1)?, *parent);
        while n > number {
            let of = g.recent.get(g.at(n)).filter(|x| x.number == n && x.hash == hash)?;
            (n, hash) = (n - 1, of.parent?);
        }
        (n == number).then_some(hash)
    }

    pub fn hash_of(&self, number: u64) -> Option<[u8; 32]> {
        let g = self.inner.lock().unwrap();
        g.recent.get(g.at(number)).filter(|x| x.number == number).map(|x| x.hash)
    }

    /// Whether blocks are taken: not while Ethereum says that their signer is not the chain's.
    pub fn open(&self, is: bool) {
        self.shut.store(!is, Relaxed);
        *self.signer.lock().unwrap() = Some((shard_base::now_ns(), is));
    }

    pub fn signer(&self) -> Option<(u64, bool)> {
        *self.signer.lock().unwrap()
    }

    pub fn tally(&self, f: impl FnOnce(&mut Tally)) {
        f(&mut self.inner.lock().unwrap().tally)
    }

    pub fn told(&self) -> Tally {
        self.inner.lock().unwrap().tally.clone()
    }

    pub fn newest(&self) -> Option<(u64, u64)> {
        self.inner.lock().unwrap().recent.back().map(|b| (b.number, b.heard))
    }

    /// When the first block above this one was heard.
    pub fn first_above(&self, above: u64) -> Option<u64> {
        self.inner.lock().unwrap().recent.iter().find(|b| b.number > above).map(|b| b.heard)
    }

    /// The newest block heard at least so long ago, for each of these ages (the oldest first): how long ago it was, and its
    /// hash. Each block once.
    pub fn ages(&self, ages: &[Duration]) -> Vec<(Duration, [u8; 32])> {
        let (g, now) = (self.inner.lock().unwrap(), shard_base::now_ns());
        let mut out: Vec<(Duration, [u8; 32])> = Vec::new();
        for age in ages {
            let old = |b: &&Said| now.saturating_sub(b.heard) >= age.as_nanos() as u64;
            let Some(b) = g.recent.iter().rev().find(old) else { continue };
            if out.last().is_none_or(|o| o.1 != b.hash) {
                out.push((Duration::from_nanos(now.saturating_sub(b.heard)), b.hash));
            }
        }
        out
    }

    /// The newest block heard at least `lag` ago and above `above`, waited for until `until`.
    pub fn pick(&self, above: u64, lag: Duration, until: Instant) -> Option<Said> {
        let mut g = self.inner.lock().unwrap();
        loop {
            let now = shard_base::now_ns();
            let old = |b: &Said| now.saturating_sub(b.heard) >= lag.as_nanos() as u64;
            if let Some(b) = g.recent.iter().rev().take_while(|b| b.number > above).find(|b| old(b)) {
                return Some(b.clone());
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            // the first block above ripens in a while; or none was heard yet
            let ripe = g.recent.iter().find(|b| b.number > above).map(|b| Duration::from_nanos((b.heard + lag.as_nanos() as u64).saturating_sub(now)));
            let wait = ripe.unwrap_or(left).clamp(Duration::from_millis(1), left.max(Duration::from_millis(1)));
            g = self.news.wait_timeout(g, wait).unwrap().0;
        }
    }

    /// When the blocks come, as the last ones together say.
    pub fn rhythm(&self) -> Option<Rhythm> {
        let last: Vec<(u64, u64)> = self.inner.lock().unwrap().recent.iter().rev().take(beat::LAST).map(|b| (b.number, b.heard)).collect();
        Rhythm::of(&last)
    }

    /// The newest block above `above` after which the state's root is one of these, where the blocks' maker signs it; and whether one
    /// of them is no block's that was heard. That is waited for until `until`: whoever proves the newest state may have the block
    /// before the word of it comes here. But no longer than until the last block that it may be (`upto`) is heard, or a later one:
    /// then nobody told of it.
    pub fn of_roots(&self, roots: &[[u8; 32]], above: u64, upto: Option<u64>, until: Instant) -> (Option<Said>, bool) {
        let mut g = self.inner.lock().unwrap();
        loop {
            let of = |root: &[u8; 32]| g.recent.iter().rev().find(|b| b.state_root.as_ref() == Some(root));
            let known: Vec<&Said> = roots.iter().filter_map(of).collect();
            let (all, left) = (known.len() == roots.len(), until.saturating_duration_since(Instant::now()));
            let passed = g.recent.back().is_some_and(|b| upto.is_some_and(|n| b.number >= n));
            if all || passed || left.is_zero() {
                return (known.into_iter().max_by_key(|b| b.number).filter(|b| b.number > above).cloned(), !all);
            }
            g = self.news.wait_timeout(g, left).unwrap().0;
        }
    }

    /// Waits until a block above `above` is heard, or somebody nudges, or `most` has passed.
    pub fn wait_news(&self, above: u64, most: Duration) {
        let g = self.inner.lock().unwrap();
        if g.recent.back().is_none_or(|b| b.number <= above) {
            let _ = self.news.wait_timeout(g, most);
        }
    }

    /// A transaction's bytes by its hash, while its block is remembered.
    pub fn tx(&self, hash: &[u8; 32]) -> Option<Vec<u8>> {
        let g = self.inner.lock().unwrap();
        let p = g.places.get(hash)?;
        g.recent.iter().rev().find(|b| b.number == p.block)?.txs.get(p.index as usize).cloned()
    }

    /// The same of one that is in a block from the first to the second.
    pub fn tx_in(&self, hash: &[u8; 32], from: u64, to: u64) -> Option<Vec<u8>> {
        let is = self.inner.lock().unwrap().places.get(hash).is_some_and(|p| (from..=to).contains(&p.block));
        is.then(|| self.tx(hash))?
    }

    /// Wakes whoever waits for news.
    pub fn nudge(&self) {
        self.news.notify_all();
    }

    pub fn of(&self, number: u64) -> Option<Said> {
        let g = self.inner.lock().unwrap();
        g.recent.get(g.at(number)).filter(|b| b.number == number).cloned()
    }

    /// Whether the blocks above `above`, up to the last of `ran`, are still these and no others (as far back as blocks are
    /// remembered).
    pub fn still(&self, above: u64, ran: &[(u64, [u8; 32])]) -> bool {
        let g = self.inner.lock().unwrap();
        let Some(last) = ran.last() else { return true };
        let first = g.recent.front().map_or(u64::MAX, |b| b.number);
        // (blocks that were taken back with all before them: only up to where is remembered)
        if ran.iter().any(|r| r.0 < first && r.0 <= g.doubt) {
            return false;
        }
        let heard = g.recent.iter().skip(g.at(above + 1)).take_while(|b| b.number <= last.0).map(|b| (b.number, b.hash));
        heard.eq(ran.iter().filter(|r| r.0 >= first).copied())
    }

    /// The blocks heard above `above`, in order.
    pub fn since(&self, above: u64) -> Vec<Said> {
        self.inner.lock().unwrap().recent.iter().filter(|b| b.number > above).cloned().collect()
    }

    /// Where the transaction is heard to be, waited for until `until`.
    pub fn wait_for(&self, tx: &[u8; 32], until: Instant) -> Option<Place> {
        let mut g = self.inner.lock().unwrap();
        loop {
            if let Some(p) = g.places.get(tx) {
                return Some(*p);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            g = self.news.wait_timeout(g, left).unwrap().0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(number: u64, tag: u8, ago_ms: u64) -> Said {
        Said { number, hash: [tag; 32], parent: None, state_root: None, time: 0, l1_block: 0, heard: shard_base::now_ns() - ago_ms * 1_000_000, txs: vec![vec![tag, number as u8]] }
    }

    fn numbers(h: &Heads) -> Vec<(u64, u8)> {
        h.since(0).iter().map(|b| (b.number, b.hash[0])).collect()
    }

    /// Whoever proves the newest state may have it before the word of its block comes here: that is waited for, and not for ever.
    #[test]
    fn the_block_that_a_state_is_of_is_waited_for() {
        let h = std::sync::Arc::new(Heads::default());
        let at = |number: u64| Said { state_root: Some([number as u8; 32]), ..said(number, number as u8, 0) };
        (h.say(at(100)), h.say(at(101)));
        let upto = |roots: &[u8], above: u64, upto: Option<u64>, ms: u64| {
            let (said, not) = h.of_roots(&roots.iter().map(|r| [*r; 32]).collect::<Vec<_>>(), above, upto, Instant::now() + Duration::from_millis(ms));
            (said.map(|b| b.number), not)
        };
        let of = |roots: &[u8], above: u64, ms: u64| upto(roots, above, None, ms);
        assert_eq!([of(&[100], 99, 0), of(&[101, 100], 99, 0), of(&[101], 101, 0), of(&[7], 99, 0)], [(Some(100), false), (Some(101), false), (None, false), (None, true)]);
        let (later, b) = (h.clone(), at(102));
        let word = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            later.say(b);
        });
        assert_eq!(upto(&[101, 102], 99, Some(102), 5000), (Some(102), false));
        word.join().unwrap();
        let t = Instant::now();
        assert_eq!(of(&[7, 102], 99, 60), (Some(102), true));
        assert!((Duration::from_millis(60)..Duration::from_secs(3)).contains(&t.elapsed()));
        // (nobody told of it, and a later one is here, or the last that it may be: so its word does not come any more)
        let t = Instant::now();
        assert_eq!([upto(&[7], 99, Some(101), 5000), upto(&[7], 99, Some(102), 5000), upto(&[7, 102], 102, Some(102), 5000)], [(None, true); 3]);
        assert!(t.elapsed() < Duration::from_secs(3));
    }

    /// What a peer or a relay passes on again, or late, is no turn of the chain.
    #[test]
    fn an_old_block_said_again_or_late_is_not_the_newest() {
        let h = Heads::default();
        let now = shard_base::now_ns() / 1_000_000_000;
        let at = |number: u64, tag: u8, time: u64| Said { time, ..said(number, tag, 0) };
        // an old one, though nothing else was heard yet; one of the future; one that says no time, with nothing near it
        for b in [at(5, 5, now - 61), at(6, 6, now + 60), at(7, 7, 0)] {
            h.signed(b, false);
        }
        assert!(h.newest().is_none() && h.told().untimely == 3 && (-60..-50).contains(&h.told().off));
        h.signed(at(100, 100, now - 2), false);
        h.signed(at(102, 102, now), false);
        h.signed(at(103, 103, 0), false);
        assert_eq!((numbers(&h), h.of(103).unwrap().time), (vec![(100, 100), (102, 102), (103, 103)], now), "its time is the one's before it");
        // 101 late: in its place; heard before, too old, below all: nothing
        h.signed(at(101, 101, now - 1), false);
        for b in [at(101, 101, now - 1), at(102, 102, now), at(40, 40, now - 900), at(99, 99, now - 3), at(50, 50, 0)] {
            h.signed(b, false);
        }
        assert_eq!((numbers(&h), h.told().turned, h.told().blocks), (vec![(100, 100), (101, 101), (102, 102), (103, 103)], 0, 4));
        // no time said, and the newest is a minute old: who passes these on may be far behind (its transactions are told)
        let mut late = Said { heard: (now + 61) * 1_000_000_000, ..said(104, 104, 0) };
        assert!(!h.signed(late.clone(), false) && h.signed(late.clone(), true) && h.newest().unwrap().0 == 103);
        assert_eq!(h.wait_for(&shard_base::keccak::keccak256(&[104, 104]), Instant::now()).map(|p| p.block), Some(104));
        late.heard = (now + 60) * 1_000_000_000;
        assert!(h.signed(late, false) && h.newest().unwrap().0 == 104);
        // another 102: the chain turned there. The first 102 and its 103, said again, do not turn it back
        let tx = shard_base::keccak::keccak256(&[102, 102]);
        assert!(h.tx(&tx).is_some() && !h.dead(102, &[102; 32]));
        h.signed(at(102, 7, now), false);
        for b in [at(102, 102, now), at(103, 103, now)] {
            h.signed(b, false);
        }
        assert_eq!((numbers(&h), h.told().turned), (vec![(100, 100), (101, 101), (102, 7)], 1));
        assert_eq!((h.dead(102, &[102; 32]), h.dead(103, &[103; 32]), h.dead(101, &[101; 32]), h.dead(102, &[7; 32]), h.dead(90, &[90; 32])), (true, true, false, false, false));
        assert_eq!((h.tx(&tx), h.wait_for(&tx, Instant::now()), h.hash_of(102), h.hash_of(103)), (None, None, Some([7; 32]), None), "a transaction of a block that is no more is in none");
        // what was run after 100 is still what the chain did, or is not: another block, one more between, one that is gone
        let ran = |list: &[(u64, u8)]| h.still(100, &list.iter().map(|(n, t)| (*n, [*t; 32])).collect::<Vec<_>>());
        assert!(ran(&[]) && ran(&[(101, 101)]) && ran(&[(101, 101), (102, 7)]));
        assert!(!ran(&[(101, 101), (102, 102)]) && !ran(&[(102, 7)]) && !ran(&[(101, 101), (102, 7), (103, 103)]));
        // (what is so long ago that it is remembered no more was right then)
        assert!(h.still(90, &[(91, [91; 32]), (100, [100; 32]), (101, [101; 32])]));
    }

    /// Where nobody signs, the last word counts: a higher block that is not said any more is gone, and may come again; and what may be
    /// of another branch than the newest is given up.
    #[test]
    fn the_newest_block_by_word_may_be_a_lower_one() {
        let h = Heads::default();
        let now = |number: u64, tag: u8, parent: u8| {
            h.now(Said { parent: Some([parent; 32]), ..said(number, tag, 0) });
            numbers(&h)
        };
        for n in [100, 101, 103] {
            now(n, n as u8, n as u8 - 1);
        }
        // one far above that nobody else has, and then the chain's own next one, or the one after that
        assert_eq!(now(1 << 40, 7, 6).last(), Some(&(1 << 40, 7)));
        assert_eq!(now(104, 104, 103), [(100, 100), (101, 101), (103, 103), (104, 104)]);
        now(1 << 40, 7, 6);
        assert_eq!((now(106, 106, 105), h.told().turned), (vec![(106, 106)], 2));
        assert!(h.dead(104, &[104; 32]) && h.dead(1 << 40, &[7; 32]) && !h.dead(106, &[106; 32]));
        // the chain is put back to one that was heard, or that was passed over: what followed it is gone, what was before it stays
        for n in [107, 109, 110] {
            now(n, n as u8, n as u8 - 1);
        }
        let all = [106, 107, 108].map(|n| (n, n as u8));
        assert_eq!((now(108, 108, 107), h.dead(109, &[109; 32]), h.told().turned), (all.to_vec(), true, 3));
        assert_eq!((now(107, 107, 106), h.dead(108, &[108; 32]), h.told().turned), (all[..2].to_vec(), true, 4));
        // on by the same ones, or by another; that one's place taken by the first again; and below all that is remembered
        assert_eq!((now(108, 108, 107), h.dead(108, &[108; 32]), h.told().turned), (all.to_vec(), false, 4));
        assert_eq!((now(108, 8, 107), h.dead(108, &[108; 32]), h.told().turned), (vec![(106, 106), (107, 107), (108, 8)], true, 5));
        assert_eq!((now(108, 108, 107), h.dead(108, &[108; 32])), (all.to_vec(), false));
        assert_eq!((now(50, 50, 49), now(52, 52, 51)), (vec![(50, 50)], vec![(50, 50), (52, 52)]));
        assert_eq!((h.newest().unwrap().0, h.hash_of(107), h.told().turned), (52, None, 7));
    }

    #[test]
    fn what_gossip_did_not_bring_is_counted_until_it_comes() {
        let h = Heads::default();
        let gaps = |number: u64, branch: u8, whole: bool| {
            h.say(Said { number, hash: [number as u8 ^ branch; 32], parent: None, state_root: whole.then_some([1; 32]), time: 100, l1_block: 0, heard: 1, txs: vec![] });
            h.told().gaps
        };
        assert_eq!([10, 13, 12, 13].map(|n| gaps(n, 0, true)), [0, 2, 1, 1]);
        // (the chain turned: nothing more is missed for that, and the one that is may come yet)
        assert_eq!([13, 14].map(|n| gaps(n, 0x80, true)), [1, 1]);
        assert_eq!([11, 11, 16, 5000, 4990, 17].map(|n| gaps(n, 0, true)), [0, 0, 1, 4984, 4983, 4983]);
        assert_eq!(h.told().late, 3, "12, 11 and 4990: that 17 did not come was forgotten by then");
        // (what a feed did not bring is counted where it is said: see `fed`)
        assert_eq!(gaps(6000, 0, false), 4983);
    }

    /// Where blocks name their parents, a turn is seen from the first block after it, and what cannot be told to be of the
    /// new branch is given up.
    #[test]
    fn a_block_whose_parent_is_another_ends_the_branch_before_it() {
        let child = |number: u64, tag: u8, parent: u8| Said { parent: Some([parent; 32]), ..said(number, tag, 0) };
        let h = Heads::default();
        for b in [child(100, 100, 99), child(101, 101, 100), child(103, 103, 102)] {
            h.say(b);
        }
        // what is before one of them is known as far down as each names the next
        let before = |from: u64, parent: u8, number: u64| h.before(from, &[parent; 32], number).map(|x| x[0]);
        assert_eq!([(103, 102, 102), (103, 102, 101), (102, 101, 101), (102, 101, 100), (102, 101, 99), (102, 101, 98)].map(|x| before(x.0, x.1, x.2)), [Some(102), None, Some(101), Some(100), Some(99), None]);
        assert_eq!([(102, 77, 101), (102, 77, 100), (102, 101, 102), (0, 0, 0)].map(|x| before(x.0, x.1, x.2)), [Some(77), None, None, None], "from a block of another branch, or not below it");
        // a 102 that is not 103's parent: of some other branch. The one that is goes to its place
        h.say(child(102, 50, 101));
        assert_eq!((numbers(&h).len(), h.told().turned), (3, 0));
        h.say(child(102, 102, 101));
        assert_eq!((numbers(&h), h.told().turned), (vec![(100, 100), (101, 101), (102, 102), (103, 103)], 0));
        // 104 with another parent than 103: where the branches part is not known
        h.say(child(104, 204, 203));
        assert_eq!((numbers(&h), h.told().turned), (vec![(104, 204)], 1));
        assert!((90..104).all(|n| h.dead(n, &[n as u8; 32])) && !h.dead(104, &[204; 32]));
        // (what was run of them is not what the chain did, though none of them is remembered)
        assert!(!h.still(100, &[(101, [101; 32]), (102, [102; 32])]) && !h.still(104, &[(105, [105; 32])]) && h.still(103, &[(104, [204; 32])]) && h.still(100, &[]));
        // the same found by a proved header, where nothing heard says it
        let h = Heads::default();
        (10..15).for_each(|n| h.say(said(n, n as u8, 0)));
        h.linked(14, &[13; 32]);
        h.linked(20, &[19; 32]);
        assert_eq!((numbers(&h).len(), h.told().turned), (5, 0));
        h.linked(14, &[77; 32]);
        assert_eq!((numbers(&h), h.told().turned, h.dead(12, &[12; 32]), h.dead(9, &[9; 32]), h.dead(14, &[14; 32])), (vec![(14, 14)], 1, true, true, false));
        // (and where nothing is remembered after it at all)
        h.linked(15, &[88; 32]);
        assert!(numbers(&h).is_empty() && !h.still(13, &[(14, [14; 32])]) && h.still(14, &[(15, [15; 32])]));
    }

    #[test]
    fn the_newest_block_old_enough_is_picked_and_a_turn_drops_what_was_above() {
        let h = Heads::default();
        let soon = || Instant::now() + Duration::from_millis(5);
        assert_eq!((h.newest(), h.pick(0, Duration::ZERO, soon())), (None, None));
        for (n, ago) in [(10, 900), (11, 600), (12, 300), (14, 10)] {
            h.say(said(n, n as u8, ago));
        }
        let pick = |above, lag| h.pick(above, Duration::from_millis(lag), soon()).map(|b| b.number);
        assert_eq!((pick(0, 500), pick(0, 0), pick(11, 500), pick(12, 200), pick(14, 0)), (Some(11), Some(14), None, None, None));
        // one not old enough yet is waited for
        let b = h.pick(12, Duration::from_millis(60), Instant::now() + Duration::from_secs(2)).unwrap();
        let age = (shard_base::now_ns() - b.heard) / 1_000_000;
        assert!(b.number == 14 && (60..500).contains(&age), "{age} ms old");
        assert_eq!((h.of(12).map(|b| b.number), h.of(14).map(|b| b.number), h.of(13), h.of(9), h.since(11).len()), (Some(12), Some(14), None, None, 2));
        // heard again: nothing new. Another block at 12: 12 and 14 are no more
        h.say(said(12, 12, 0));
        assert_eq!((h.newest().unwrap().0, h.told().turned), (14, 0));
        h.say(said(12, 99, 0));
        assert_eq!((h.newest().unwrap().0, h.told().turned, h.of(12).unwrap().hash), (12, 1, [99; 32]));
        // a transaction by its hash
        let tx = shard_base::keccak::keccak256(&[11, 11]);
        assert_eq!(h.wait_for(&tx, soon()).map(|p| (p.block, p.index)), Some((11, 0)));
        assert_eq!(h.wait_for(&[0; 32], soon()), None);
    }
}
