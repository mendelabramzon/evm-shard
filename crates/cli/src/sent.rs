//! What was sent from here: when it went, and whether it counts as being on its way still.
//!
//! A rollup's sequencer keeps to itself what it has not put into a block yet: asked for `pending`, it counts an account's
//! transactions as for `latest`. So whoever sends the next one before the last is in a block has to count for himself, and the
//! door does it for him: `eth_getTransactionCount(.., "pending")` is what the blocks say, and what went from here after that.
//!
//! What went is counted no more
//! * once a block has it: then the blocks say it;
//! * once the sequencer refused it for certain. (An answer that did not come refuses nothing: such a one is counted);
//! * once its time is over ([`QUEUE`], [`POOL`]): it may still be in no block, and will not come into one as it is;
//! * and where the one before it is wanting: a number that is missing is the one to be signed next, whatever went after it.

use crate::part::{Address, Word};
use crate::warm::Warm;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// Arbitrum's sequencers let go of a transaction that they could not put into a block for twelve seconds. (And two for the way
/// there and for the feed's word of the block.)
const QUEUE: Duration = Duration::from_secs(14);
/// One whose number is not the account's next they hold for a second, should the ones before it come. (And half of one for the
/// ways: when those came is known here by when they went, or by the feed.)
const HELD: Duration = Duration::from_millis(1500);
/// An OP Stack chain's pool keeps one for hours. But what no block has taken for a minute no block will take at its price; and
/// its number is the one that its sender needs, to put another in its place.
const POOL: Duration = Duration::from_secs(60);
/// So many are remembered, and past that those of the last hour.
const MANY: usize = 10_000;
const HOUR: Duration = Duration::from_secs(3600);

/// A transaction that went from here.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sent {
    /// When it first went (nanoseconds since 1970); how long after it last went somebody said that it is taken (None: nobody
    /// has).
    pub at: u64,
    pub took_ms: Option<f64>,
    /// Whose it is, and its number. None: its signature does not read.
    whose: Option<(Address, u64)>,
    /// When it last went, and until when it is counted.
    last: u64,
    until: u64,
}

impl Sent {
    /// Whether it is counted still, should no block have it.
    pub fn counts(&self, now: u64) -> bool {
        self.until > now
    }
}

#[derive(Default)]
pub(crate) struct Book(HashMap<Word, Sent>);

impl Book {
    /// It goes now, and is counted for so long. What was known of it is returned, if it went before.
    pub fn goes(&mut self, hash: Word, whose: Option<(Address, u64)>, lasts: Duration, now: u64) -> Option<Sent> {
        if self.0.len() >= MANY {
            self.0.retain(|_, s| s.at + HOUR.as_nanos() as u64 > now);
        }
        let new = Sent { at: now, took_ms: None, whose, last: now, until: now + lasts.as_nanos() as u64 };
        let before = self.0.get(&hash).copied();
        self.0.insert(hash, before.map_or(new, |b| Sent { at: b.at, took_ms: b.took_ms, ..new }));
        before
    }

    /// Somebody says that it is taken.
    pub fn taken(&mut self, hash: &Word, now: u64) {
        if let Some(s) = self.0.get_mut(hash) {
            s.took_ms.get_or_insert(now.saturating_sub(s.last) as f64 / 1e6);
        }
    }

    /// It is refused for certain: as if it had not gone, but for what was known of it before.
    pub fn refused(&mut self, hash: &Word, before: Option<Sent>) {
        match before {
            Some(b) => self.0.insert(*hash, b),
            None => self.0.remove(hash),
        };
    }

    pub fn of(&self, hash: &Word) -> Option<Sent> {
        self.0.get(hash).copied()
    }

    /// The number of an account's next transaction: `next` by the blocks, or more by those that went from here, one after the
    /// other. `came`: when the one before `next` was heard in a block, if it is known. `held`: how long one waits for the ones
    /// before it, if that is not for as long as any.
    pub fn next(&self, of: &Address, mut next: u64, mut came: u64, held: Option<Duration>, now: u64) -> u64 {
        // (two of the same number: the later one took the other's place, or was refused)
        let mut mine = BTreeMap::new();
        for s in self.0.values() {
            let Some((_, n)) = s.whose.filter(|(a, n)| a == of && *n < u64::MAX) else { continue };
            if n + 1 == next {
                // (the one before went from here as well: it came when it went, however late its block was heard)
                came = came.min(s.last);
            } else if n >= next && s.counts(now) {
                let last = mine.entry(n).or_insert(s.last);
                *last = s.last.max(*last);
            }
        }
        while let Some(went) = mine.get(&next) {
            if held.is_some_and(|h| went + (h.as_nanos() as u64) < came) {
                break;
            }
            (next, came) = (next + 1, came.max(*went));
        }
        next
    }
}

/// Where transactions go from here, and which did.
pub(crate) struct Out {
    pub to: Vec<Arc<Warm>>,
    book: Mutex<Book>,
}

impl Out {
    pub fn new(to: &[String]) -> Out {
        Out { to: to.iter().map(|a| Arc::new(Warm::new(a))).collect(), book: Mutex::default() }
    }

    pub fn book(&self) -> MutexGuard<'_, Book> {
        self.book.lock().unwrap()
    }

    /// Somebody sends, or asks what one asks who is about to: from now on, and for some minutes, connections stand ready.
    pub fn sends(&self) {
        self.to.iter().for_each(|to| to.sends());
    }
}

/// How long one that went is counted, and one whose number is not the next is held, on a chain of this kind.
pub(crate) fn times(nitro: bool) -> (Duration, Option<Duration>) {
    if nitro { (QUEUE, Some(HELD)) } else { (POOL, None) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1_000_000_000;

    #[test]
    fn what_went_is_counted_one_after_the_other_until_it_is_refused_or_over() {
        let (me, other, (lasts, held)) = ([1; 20], [2; 20], times(true));
        let mut b = Book::default();
        assert_eq!(b.next(&me, 5, 0, held, 0), 5);
        for (tag, whose, now) in [(1, Some((me, 5)), 100), (2, Some((me, 6)), 100), (3, Some((other, 7)), 100), (4, None, 100), (5, Some((me, 8)), 100)] {
            assert_eq!(b.goes([tag; 32], whose, lasts, now * S), None);
        }
        // 7 is wanting: 8 waits for it; what is in a block already does not count twice
        let next = |b: &Book, by_blocks: u64, now: u64| b.next(&me, by_blocks, 0, held, now * S);
        assert_eq!([next(&b, 5, 101), next(&b, 6, 101), next(&b, 7, 101), next(&b, 4, 101), next(&b, 9, 101)], [7, 7, 7, 4, 9]);
        assert_eq!(b.next(&other, 7, 0, held, 101 * S), 8);
        b.goes([6; 32], Some((me, 7)), lasts, 101 * S);
        assert_eq!(next(&b, 5, 101), 9);
        // one is refused for certain: its number is the next again
        b.refused(&[2; 32], None);
        assert_eq!((next(&b, 5, 101), b.of(&[2; 32])), (6, None));
        // the time of the first ones is over, and the last still counts, should the blocks be so far
        assert_eq!((next(&b, 5, 114), next(&b, 7, 114)), (5, 8));
        assert_eq!(b.of(&[1; 32]).map(|s| (s.at, s.counts(113 * S), s.counts(114 * S))), Some((100 * S, true, false)));
        // sent again: counted anew, and remembered as of the first time; if it is refused then, it is as it was
        b.taken(&[1; 32], 100 * S + S / 5);
        let before = b.goes([1; 32], Some((me, 5)), lasts, 120 * S);
        let now = b.of(&[1; 32]).unwrap();
        assert_eq!((now.at, now.took_ms, now.counts(121 * S), next(&b, 5, 121)), (100 * S, Some(200.0), true, 6));
        b.refused(&[1; 32], before);
        assert_eq!((b.of(&[1; 32]).map(|x| x.counts(121 * S)), next(&b, 5, 121)), (Some(false), 5));
    }

    /// Arbitrum's sequencers let one go after a second whose number is not the next: it does not count when the one before it
    /// comes later than that. An OP Stack chain's pool keeps it.
    #[test]
    fn one_that_was_let_go_before_the_one_before_it_came_does_not_count() {
        let me = [1; 20];
        for (nitro, late, says) in [(true, 1, 7), (true, 3, 6), (false, 3, 7)] {
            let (lasts, held) = times(nitro);
            let mut b = Book::default();
            b.goes([6; 32], Some((me, 6)), lasts, 100 * S);
            // the one before it went from here, or was heard in a block
            assert_eq!(b.next(&me, 6, (100 + late) * S, held, 104 * S), says, "{nitro} {late}");
            b.goes([5; 32], Some((me, 5)), lasts, (100 + late) * S);
            assert_eq!(b.next(&me, 5, 0, held, 104 * S), says, "{nitro} {late}");
        }
        // both went from here at once, and the first one's block was heard late: the second was not waiting for that
        let (mut b, (lasts, held)) = (Book::default(), times(true));
        b.goes([5; 32], Some((me, 5)), lasts, 100 * S);
        b.goes([6; 32], Some((me, 6)), lasts, 100 * S);
        assert_eq!(b.next(&me, 6, 103 * S, held, 104 * S), 7);
        // (two of one number: it is the last that counts)
        let (mut b, (lasts, held)) = (Book::default(), times(true));
        b.goes([6; 32], Some((me, 6)), lasts, 100 * S);
        b.goes([7; 32], Some((me, 6)), lasts, 103 * S);
        assert_eq!(b.next(&me, 6, 104 * S, held, 105 * S), 7);
    }

    #[test]
    fn of_very_many_those_of_the_last_hour_are_remembered() {
        let mut b = Book::default();
        for i in 0..MANY as u64 {
            let mut hash = [0; 32];
            hash[..8].copy_from_slice(&i.to_be_bytes());
            b.goes(hash, None, QUEUE, if i < 10 { S } else { 100 * S });
        }
        b.goes([9; 32], None, QUEUE, 3602 * S);
        assert_eq!(b.0.len(), MANY - 10 + 1);
    }
}
