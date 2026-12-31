//! Slot numbers whose keys begin as somebody wants them to.
//!
//! A proof (`eth_getProof`) shows the way down a contract's storage trie to one key, and that way is the key's nibbles: the hash of
//! the slot's number. So whoever wants to see what stands at a place of that trie needs a number whose hash begins with that
//! place, and finds one by hashing number after number. Whether the slot exists is no matter: the proof that it does not shows the
//! same way. Nor is it which contract it is, or which chain: what was found once serves all of them.
//!
//! * **A table** has a number for every beginning of five nibbles (four megabytes): that takes some 15 million hashes, 2 to 4 seconds
//!   of one thread. It is made when the first take begins, which has its first answers before it is done, and is kept in no
//!   file: that would save next to nothing.
//! * **Deeper places** are looked for when they are wanted, all of them at once: any number tried may be one of them. How many
//!   hashes that takes does not depend on how long it is looked for already, so a place that is wanted later costs no more. For one place
//!   it is 16^n on average, n being its nibbles; for m of them together ln m + 0.6 times as many. At 8 million a second (one thread of a
//!   server of today, [`shard_base::lanes`]; 1.4 million with [`shard_base::keccak`]) one of six nibbles takes 2 seconds, one of seven half a minute, one of
//!   eight nine minutes.
//!
//! One thread does it, of the lowest priority there is. But that counts among the threads of its own service alone: between two services a machine shares its
//! processors out by what each service is given, whatever its threads are, and a service that is given the time of one processor for all of its threads stands
//! still as soon as that is used up, whoever used it. So this one takes two thirds of its time at the most, and after [`EAGER`] a quarter; and where it has to wait
//! for a processor, which says that others want one too, hardly any ([`SHARE`]). It rests when nothing is wanted, and no place is worth more than [`TRIES`]:
//! whoever wants two slots of a contract to part as deep as he likes can have that made for little.

use crate::part::Word;
use shard_base::lanes::{begins, LANES};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

/// The nibbles that the table has every beginning of.
pub const TABLE: usize = 5;
/// Numbers tried in one go (some ten milliseconds), after which it is looked whether anything is still wanted.
const GO: u64 = 1 << 16;
/// A deeper place that was not asked for again for so long is not looked for any more.
const WANTED: Duration = Duration::from_secs(10);
/// So many hashes are made for a deeper place as fast as may be: 2.1 billion, 5 to 8 minutes. That finds every one of seven nibbles, and two of five that have
/// eight. The few that are left are of two slots each, and nobody waits for them.
const EAGER: u64 = 1 << 31;
/// For how long it rests, of the time that it tried: until then, and from then on. (Not while the table is made, which takes some seconds.)
const REST: [f64; 2] = [0.5, 3.0];
/// A go that took so many times as long as it had a processor has waited for one: then no more is taken of one than this share. (Found on a machine with much to do:
/// it had a seventh of a processor there, as much as the thread that makes the views, and that one waited too. In the tests somebody waits for what is looked for.)
const CROWDED: f64 = 1.25;
const SHARE: f64 = if cfg!(test) { 1.0 } else { 0.05 };
/// So many hashes are made for one at the most: 8.6 billion, which finds six of seven that have eight nibbles, in 40 minutes to an hour. One that none was
/// found for then is given up.
const TRIES: u64 = 1 << 33;
/// Deeper places remembered at the most.
const FOUND: usize = 100_000;

/// A place of up to sixteen nibbles: how many, and they themselves as the highest bits of a number.
type Start = (u8, u64);

pub struct Ground {
    /// How many nibbles the table has; for each beginning a number (0: none yet); and how many of them have none.
    depth: usize,
    table: Vec<AtomicU32>,
    left: AtomicUsize,
    /// Of which beginnings of the table's a deeper place is wanted: a bit each. (So a hash is looked up only if it may be one.)
    maybe: Vec<AtomicU64>,
    /// Hashes made for a deeper place before it is no hurry any more, and at the most.
    eager: u64,
    tries: u64,
    deep: Mutex<Deep>,
    news: Condvar,
    /// Hashes made, and nanoseconds spent on them.
    hashes: AtomicU64,
    spent: AtomicU64,
}

#[derive(Default)]
struct Deep {
    /// When each was last asked for, and how many hashes were made for it.
    wanted: HashMap<Start, (Instant, u64)>,
    found: HashMap<Start, u64>,
}

fn start(place: &[u8]) -> Start {
    (place.len() as u8, place.iter().enumerate().fold(0, |s, (i, n)| s | (*n as u64) << (60 - 4 * i)))
}

/// A slot's number as it is hashed.
fn word(n: u64) -> Word {
    let mut w = [0; 32];
    w[24..].copy_from_slice(&n.to_be_bytes());
    w
}

impl Ground {
    /// With a table of `depth` nibbles ([`TABLE`]; fewer to try it), which is begun at once.
    pub fn begin(depth: usize) -> Arc<Ground> {
        Ground::with(depth, EAGER, TRIES)
    }

    fn with(depth: usize, eager: u64, tries: u64) -> Arc<Ground> {
        let n = 1usize << (4 * depth);
        let g = Arc::new(Ground {
            depth,
            table: (0..n).map(|_| AtomicU32::new(0)).collect(),
            left: AtomicUsize::new(n),
            maybe: (0..n.div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            eager,
            tries,
            deep: Mutex::default(),
            news: Condvar::new(),
            hashes: AtomicU64::new(0),
            spent: AtomicU64::new(0),
        });
        let weak = Arc::downgrade(&g);
        std::thread::spawn(move || {
            // SAFETY: it says of the thread that calls it how little it matters, and touches no memory (if it is refused, it is as it was)
            #[cfg(target_os = "linux")]
            unsafe {
                libc::setpriority(libc::PRIO_PROCESS, 0, 19)
            };
            grind(&weak)
        });
        g
    }

    /// How many nibbles a place may have to be in the table.
    pub fn depth(&self) -> usize {
        self.depth
    }

    /// The number of a slot whose key begins with `place` (nibbles), if one is known. If none is, it is looked for from now on, for as long
    /// as it is asked for again.
    pub fn key(&self, place: &[u8]) -> Option<Word> {
        if place.len() > 16 {
            return None;
        }
        let id = start(place);
        if place.len() <= self.depth {
            let (at, n) = (self.at(id.1), 1usize << (4 * (self.depth - place.len())));
            return self.table[at..at + n].iter().map(|c| c.load(Relaxed)).find(|c| *c != 0).map(|c| word(c as u64));
        }
        let mut g = self.deep.lock().unwrap();
        if let Some(n) = g.found.get(&id) {
            return Some(word(*n));
        }
        if g.wanted.len() >= FOUND {
            g.wanted.clear();
        }
        let w = g.wanted.entry(id).or_insert((Instant::now(), 0));
        w.0 = Instant::now();
        if w.1 < self.tries {
            let at = self.at(id.1);
            self.maybe[at / 64].fetch_or(1 << (at % 64), Relaxed);
            self.news.notify_all();
        }
        None
    }

    /// Whether a number may still be found for a place that has none: it is looked for, and not given up.
    pub fn seeks(&self, place: &[u8]) -> bool {
        place.len() <= 16 && self.deep.lock().unwrap().wanted.get(&start(place)).is_none_or(|w| w.1 < self.tries)
    }

    /// Hashes made, and how long that took.
    pub fn told(&self) -> (u64, Duration) {
        (self.hashes.load(Relaxed), Duration::from_nanos(self.spent.load(Relaxed)))
    }

    /// Where in the table what begins so is.
    fn at(&self, bits: u64) -> usize {
        (bits >> (64 - 4 * self.depth)) as usize
    }

    /// So many hashes more are to be made for each deeper place that is wanted. How many were made before for the one that has had the fewest; None: none is
    /// wanted. (What nobody asked for again is not, nor what was given up.)
    fn wanted(&self, deep: &mut Deep, more: u64) -> Option<u64> {
        let all = deep.wanted.values_mut().filter(|w| w.1 < self.tries && w.0.elapsed() < WANTED);
        all.map(|w| {
            w.1 += more;
            w.1 - more
        })
        .min()
    }

    /// Tries the numbers from `from` on.
    fn go(&self, from: u64) {
        let fill = self.left.load(Relaxed) > 0 && from + GO <= u32::MAX as u64;
        for n in (from..from + GO).step_by(LANES) {
            for (l, hash) in begins(n).into_iter().enumerate() {
                let (n, at) = (n + l as u64, self.at(hash));
                if fill && self.table[at].load(Relaxed) == 0 {
                    self.table[at].store(n as u32, Relaxed);
                    self.left.fetch_sub(1, Relaxed);
                }
                if self.maybe[at / 64].load(Relaxed) >> (at % 64) & 1 == 1 {
                    let mut g = self.deep.lock().unwrap();
                    for nibbles in self.depth as u8 + 1..=16 {
                        let id = (nibbles, hash & u64::MAX << (64 - 4 * nibbles as u32));
                        if g.wanted.remove(&id).is_some() {
                            if g.found.len() >= FOUND {
                                g.found.clear();
                            }
                            g.found.insert(id, n);
                        }
                    }
                }
            }
        }
    }
}

/// For how long this thread has had a processor. (If the machine does not say so: for as long as it is there.)
fn ran() -> Option<Duration> {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: it writes the time to where it is told, which is there until it has returned
    let ok = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) } == 0;
    ok.then(|| Duration::new(t.tv_sec as u64, t.tv_nsec as u32))
}

/// How long is rested after a go that took so long and had a processor for so much of that: this share of the time; or, where others wait for one, so much that no
/// more of a processor is taken than `share`.
fn rest(took: Duration, had: Duration, usual: f64, share: f64) -> Duration {
    let usual = took.mul_f64(usual);
    if took > had.mul_f64(CROWDED) { usual.max(had.div_f64(share).saturating_sub(took)) } else { usual }
}

/// Number after number (from 1 on: slots that contracts do have are among the first), for as long as somebody has the keys.
fn grind(ground: &Weak<Ground>) {
    let mut from = 1;
    while let Some(g) = ground.upgrade() {
        let mut deep = g.deep.lock().unwrap();
        let (fewest, full) = (g.wanted(&mut deep, GO), g.left.load(Relaxed) == 0);
        if fewest.is_none() && full {
            g.maybe.iter().for_each(|m| m.store(0, Relaxed));
            // (not for long: whoever has it may be done with it)
            drop(g.news.wait_timeout(deep, Duration::from_millis(500)));
            continue;
        }
        drop(deep);
        let (t, before) = (Instant::now(), ran());
        g.go(from);
        from += GO;
        let took = t.elapsed();
        let had = ran().zip(before).map_or(took, |(now, before)| now.saturating_sub(before));
        g.hashes.fetch_add(GO, Relaxed);
        g.spent.fetch_add(took.as_nanos() as u64, Relaxed);
        if let Some(n) = fewest.filter(|_| full) {
            let long = rest(took, had, REST[(n >= g.eager) as usize], SHARE);
            drop(g);
            std::thread::sleep(long);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shard_base::keccak::keccak256;
    use shard_trie::nibbles::starts_with;

    fn until(what: &str, mut is: impl FnMut() -> bool) {
        let t = Instant::now();
        while !is() {
            assert!(t.elapsed() < Duration::from_secs(60), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_number_is_found_whose_key_begins_with_any_place() {
        let g = Ground::begin(3);
        until("the table", || g.left.load(Relaxed) == 0);
        let places = (0..4096u32).map(|i| vec![(i >> 8) as u8, (i >> 4) as u8 & 15, i as u8 & 15]);
        for p in places.chain([vec![], vec![7], vec![15, 15]]) {
            assert!(starts_with(&keccak256(&g.key(&p).unwrap()), 0, &p), "{p:?}");
        }
        assert!(g.told().0 < 1 << 19, "{:?}: 4,096 beginnings take some 37,000 hashes", g.told());
        // deeper ones when they are asked for, those that lie in each other too; and what is found stays
        let deep = [vec![1, 2, 3, 4], vec![1, 2, 3, 4, 5], vec![15, 0, 15, 0], vec![0, 0, 0, 0]];
        assert!(deep.iter().all(|p| g.key(p).is_none()));
        until("the deeper ones", || deep.iter().all(|p| g.key(p).is_some()));
        assert!(deep.iter().all(|p| starts_with(&keccak256(&g.key(p).unwrap()), 0, p)));
        assert_eq!(g.key(&[3; 17]), None);
    }

    #[test]
    fn nothing_is_tried_when_nothing_is_wanted() {
        let g = Ground::begin(2);
        until("the table", || g.left.load(Relaxed) == 0);
        let still = |g: &Ground| {
            let before = g.told().0;
            std::thread::sleep(Duration::from_millis(60));
            g.told().0 == before
        };
        until("rest", || still(&g));
        // (sixteen nibbles: nobody finds that)
        assert_eq!(g.key(&[9; 16]), None);
        until("work", || !still(&g));
        // not asked for again it is let go
        g.deep.lock().unwrap().wanted.values_mut().for_each(|w| w.0 = w.0.checked_sub(WANTED * 2).unwrap());
        // (where the machine has much to do one go may take longer than that is looked at)
        until("rest again", || still(&g) && g.maybe.iter().all(|m| m.load(Relaxed) == 0));
        assert_eq!((g.seeks(&[9; 16]), g.key(&[9; 16])), (true, None));
        until("work again", || !still(&g));
        // and with whoever had it goes the thread
        let weak = Arc::downgrade(&g);
        drop(g);
        until("the end", || weak.upgrade().is_none());
    }

    /// What was not found with so many tries is no hurry: the machine is not only for this. What is wanted for the first time is; and even then something of
    /// the time is left for the others.
    #[test]
    fn what_was_looked_for_for_long_is_looked_for_slowly_from_then_on() {
        let g = Ground::with(2, GO * 24, u64::MAX);
        until("the table", || g.left.load(Relaxed) == 0);
        let fewest = |g: &Ground| g.wanted(&mut g.deep.lock().unwrap(), 0);
        assert_eq!((fewest(&g), g.key(&[9; 16])), (None, None));
        let tried = |n: u64| until("the tries", || g.key(&[9; 16]).is_none() && fewest(&g).is_some_and(|had| had >= GO * n));
        // (the time spent, and all the time that went by: from the one count of tries to the other)
        let pace = |from: u64, to: u64| {
            tried(from);
            let (t, before) = (Instant::now(), g.told().1);
            tried(to);
            (g.told().1 - before, t.elapsed())
        };
        let (spent, all) = pace(1, 21);
        assert!(spent.mul_f64(1.35) < all, "{spent:?} of {all:?}");
        let (spent, all) = pace(26, 46);
        assert!(spent * 3 < all, "{spent:?} of {all:?}");
        assert_eq!(g.key(&[8; 16]), None);
        let had = |place: &[u8]| g.deep.lock().unwrap().wanted[&start(place)].1;
        assert!(fewest(&g).unwrap() <= had(&[9; 16]) - GO * 20 && had(&[8; 16]) + GO * 20 <= had(&[9; 16]));
    }

    /// Where others want the processors too it leaves them to these, however little it was tried until then.
    #[test]
    fn where_it_has_to_wait_for_a_processor_it_takes_hardly_any() {
        let ms = Duration::from_millis;
        // (alone on its processor: the shares of its time that it always rests)
        assert_eq!([0.5, 3.0].map(|usual| rest(ms(20), ms(19), usual, 0.05)), [ms(10), ms(60)]);
        // 20 ms of a processor, and that took 30, 100, or 2000
        for (took, usual) in [(30, 0.5), (100, 0.5), (100, 3.0)] {
            assert_eq!(rest(ms(took), ms(20), usual, 0.05), ms(400 - took), "a twentieth of the time");
        }
        assert_eq!([0.5, 3.0].map(|usual| rest(ms(2000), ms(20), usual, 0.05)), [ms(1000), ms(6000)], "never less than it does alone");
        // it is known how long a thread had a processor: not while it sleeps
        let (t, before) = (Instant::now(), ran().unwrap());
        std::thread::sleep(ms(50));
        assert!(ran().unwrap() - before < ms(40) && t.elapsed() >= ms(50));
        while ran().unwrap() - before < ms(20) {}
    }

    #[test]
    fn a_place_that_is_too_deep_is_given_up_after_so_many_tries() {
        let g = Ground::with(2, GO * 20, GO * 20);
        until("the table", || g.left.load(Relaxed) == 0);
        // (four nibbles take one go; sixteen nobody finds)
        assert_eq!((g.key(&[4; 4]), g.key(&[9; 16]), g.seeks(&[9; 16])), (None, None, true));
        until("the end of it", || g.key(&[9; 16]).is_none() && !g.seeks(&[9; 16]));
        assert!(g.key(&[4; 4]).is_some());
        let tried = g.told().0;
        std::thread::sleep(Duration::from_millis(100));
        assert!(g.key(&[9; 16]).is_none() && g.told().0 <= tried + GO, "asked for again it is not looked for");
        // others are
        assert_eq!((g.key(&[5; 4]), g.seeks(&[5; 4])), (None, true));
        until("another", || g.key(&[5; 4]).is_some());
    }
}
