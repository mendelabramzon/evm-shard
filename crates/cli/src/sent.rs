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
//!
//! All this is remembered for as long as the process runs, and of very many those that went within the last hour. So that one is not
//! known here says nothing of whether it went.

use crate::part::{Address, Word};
use crate::rpc::LONGEST;
use crate::warm::Warm;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Arbitrum's sequencers let go of a transaction that they could not put into a block for twelve seconds. (And two for the way
/// there and for the feed's word of the block.)
const QUEUE: Duration = Duration::from_secs(14);
/// One whose number is not the account's next they hold for a second, should the ones before it come. (And half of one for the
/// ways: when those came is known here by when they went, or by the feed.)
const HELD: Duration = Duration::from_millis(1500);
/// An OP Stack chain's pool keeps one for hours. But what no block has taken for a minute no block will take at its price; and
/// its number is the one that its sender needs, to put another in its place.
const POOL: Duration = Duration::from_secs(60);
/// So many are remembered, and past that those that went within the last hour.
const MANY: usize = 10_000;
const HOUR: Duration = Duration::from_secs(3600);

/// A transaction that went from here.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sent {
    /// When it first went (nanoseconds since 1970); how long after it last went somebody said that it is taken (None: nobody
    /// has).
    pub at: u64,
    pub took_ms: Option<f64>,
    /// The numbers that it uses, and whose: its sender's first, then those of the accounts that take on code by it (EIP-7702), one
    /// after the other. None: its signature does not read.
    uses: Vec<(Address, u64)>,
    /// When it went, and until when it is counted for that: each time that was not refused for certain, the last one last. (Of those whose
    /// time is over, and that nobody waits for an answer to any more, only the last is kept.)
    went: Vec<(u64, u64)>,
    /// When it went the last of those times that are kept no more: nobody refused them for certain. 0: there are none.
    once: u64,
    /// A block has it ([`Book::in_blocks`]): what came of the authorizations in it, the blocks say.
    there: bool,
}

impl Sent {
    /// Whether it is counted still, should no block have it.
    pub fn counts(&self, now: u64) -> bool {
        self.went.iter().any(|w| w.1 > now)
    }

    pub fn sender(&self) -> Option<Address> {
        self.uses.first().map(|x| x.0)
    }

    /// When it last went.
    pub fn last(&self) -> u64 {
        self.went.last().map_or(self.once, |w| w.0)
    }
}

/// Which transactions were told as refused for certain, or as not gone, and when. Whoever hears that signs another in its place. And the
/// same one may have come to the door before that a first time, and wait there still: whoever sent it gave up waiting, and sent it
/// again. That one is not to go out afterwards. (One that comes after that is sent anew by somebody who may know it.)
#[derive(Default)]
pub(crate) struct Told(HashMap<Word, Instant>);

impl Told {
    pub fn now(&mut self, hash: &Word) {
        // (nothing waits at a door for longer than that)
        if self.0.len() >= MANY {
            self.0.retain(|_, t| t.elapsed() < 2 * LONGEST);
        }
        self.0.insert(*hash, Instant::now());
    }

    /// Whether that was told since one came to the door that came then.
    pub fn since(&self, hash: &Word, came: Instant) -> bool {
        self.0.get(hash).is_some_and(|t| *t >= came)
    }
}

/// What went, by its hash; and what was refused.
#[derive(Default)]
pub(crate) struct Book(HashMap<Word, Sent>, Told);

impl Book {
    /// It goes now, and is counted for so long. Whether it went before as well, and was not refused for certain then.
    pub fn goes(&mut self, hash: Word, uses: Vec<(Address, u64)>, lasts: Duration, now: u64) -> bool {
        if self.0.len() >= MANY {
            self.0.retain(|_, s| s.last() + HOUR.as_nanos() as u64 > now);
        }
        let s = self.0.entry(hash).or_insert_with(|| Sent { at: now, took_ms: None, uses: Vec::new(), went: Vec::new(), once: 0, there: false });
        (s.uses, s.there) = (uses, false);
        // (of those whose time is over the last one is enough. That there were others is remembered: what is said of that one, and of those
        // to come, is not said of them. But one may be refused for certain after its time was over, while whoever sent it waits)
        let last = s.last();
        let young = |w: &(u64, u64)| w.1 > now || w.0 == last || w.0 + 2 * LONGEST.as_nanos() as u64 > now;
        s.once = s.went.iter().filter(|w| !young(w)).map(|w| w.0).fold(s.once, u64::max);
        s.went.retain(young);
        s.went.push((now, now + lasts.as_nanos() as u64));
        s.went.len() > 1 || s.once > 0
    }

    /// Whether one that came to the door then was told as refused since.
    pub fn refused_since(&self, hash: &Word, came: Instant) -> bool {
        self.1.since(hash, came)
    }

    /// It is told as refused for certain: no other of the same that waits at the door by now goes out after that.
    pub fn end(&mut self, hash: &Word) {
        self.1.now(hash);
    }

    /// The same, if nothing is left of it: whether that is so.
    pub fn ends(&mut self, hash: &Word) -> bool {
        let none = !self.0.contains_key(hash);
        if none {
            self.end(hash);
        }
        none
    }

    /// Somebody says that it is taken.
    pub fn taken(&mut self, hash: &Word, now: u64) {
        if let Some(s) = self.0.get_mut(hash) {
            let last = s.last();
            s.took_ms.get_or_insert(now.saturating_sub(last) as f64 / 1e6);
        }
    }

    /// What went at this time is refused for certain: as if it had not gone. Whether nothing is left of it: false where the same went
    /// another time as well, before that or since, and that was not refused for certain.
    pub fn refused(&mut self, hash: &Word, went: u64) -> bool {
        let Some(s) = self.0.get_mut(hash) else { return true };
        s.went.retain(|w| w.0 != went);
        let none = s.went.is_empty() && s.once == 0;
        if none {
            self.0.remove(hash);
        }
        none
    }

    /// Marks those that bring authorizations and are in a block by now.
    pub fn in_blocks(&mut self, now: u64, has: impl Fn(&Word) -> bool) {
        self.0.iter_mut().filter(|(_, s)| s.uses.len() > 1 && s.counts(now)).for_each(|(h, s)| s.there = has(h));
    }

    pub fn of(&self, hash: &Word) -> Option<Sent> {
        self.0.get(hash).cloned()
    }

    /// The last other one that went from here with this number of its sender's, and was not refused for certain: a block may have it, or come to have it.
    pub fn beside(&self, hash: &Word, of: &Address, number: u64) -> Option<Word> {
        let same = |(h, s): &(&Word, &Sent)| *h != hash && s.uses.first() == Some(&(*of, number));
        self.0.iter().filter(same).max_by_key(|(_, s)| s.last()).map(|(h, _)| *h)
    }

    /// The number of an account's next transaction: `next` by the blocks, or more by those that went from here, one after the
    /// other. `came`: when the one before `next` was heard in a block, if it is known. `held`: how long one waits for the ones
    /// before it, if that is not for as long as any.
    pub fn next(&self, of: &Address, mut next: u64, mut came: u64, held: Option<Duration>, now: u64) -> u64 {
        let mut mine = BTreeMap::new();
        for s in self.0.values() {
            for (i, (_, n)) in s.uses.iter().enumerate().filter(|(_, (a, n))| a == of && *n < u64::MAX) {
                if n + 1 == next {
                    // (the one before went from here as well: it came when it went, however late its block was heard)
                    came = came.min(s.last());
                } else if *n >= next && s.counts(now) && !s.there {
                    // (nobody holds an authorization: nothing comes of it if its number is not the next as its transaction runs)
                    let it = (s.last(), if i == 0 { held } else { Some(Duration::ZERO) });
                    // (two of the same number: the later one took the other's place, or was refused)
                    let last = mine.entry(*n).or_insert(it);
                    *last = it.max(*last);
                }
            }
        }
        while let Some((went, held)) = mine.get(&next) {
            if held.is_some_and(|h| went + (h.as_nanos() as u64) < came) {
                break;
            }
            (next, came) = (next + 1, came.max(*went));
        }
        next
    }

    /// Whether this one is among those that [`Book::next`] counts for its sender, asked the same.
    pub fn among(&self, hash: &Word, next: u64, came: u64, held: Option<Duration>, now: u64) -> bool {
        let Some((s, its)) = self.0.get(hash).filter(|s| s.counts(now)).and_then(|s| Some((s, *s.uses.first()?))) else { return false };
        let later = |o: &Sent| o.last() > s.last() && o.counts(now) && !o.there && o.uses.contains(&its);
        (next..self.next(&its.0, next, came, held, now)).contains(&its.1) && !self.0.values().any(later)
    }
}

/// Where transactions go from here, and which did.
pub(crate) struct Out {
    pub to: Vec<Arc<Warm>>,
    /// Since when that is remembered (seconds since 1970): since this process began.
    pub since: u64,
    book: Mutex<Book>,
}

impl Out {
    pub fn new(to: &[String]) -> Out {
        Out { to: to.iter().map(|a| Arc::new(Warm::new(a))).collect(), since: shard_base::now_ns() / 1_000_000_000, book: Mutex::default() }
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
        for (tag, uses, now) in [(1, vec![(me, 5)], 100), (2, vec![(me, 6)], 100), (3, vec![(other, 7)], 100), (4, vec![], 100), (5, vec![(me, 8)], 100)] {
            assert!(!b.goes([tag; 32], uses, lasts, now * S));
        }
        // 7 is wanting: 8 waits for it; what is in a block already does not count twice
        let next = |b: &Book, by_blocks: u64, now: u64| b.next(&me, by_blocks, 0, held, now * S);
        assert_eq!([next(&b, 5, 101), next(&b, 6, 101), next(&b, 7, 101), next(&b, 4, 101), next(&b, 9, 101)], [7, 7, 7, 4, 9]);
        assert_eq!(b.next(&other, 7, 0, held, 101 * S), 8);
        let among = |b: &Book, tag: u8, by_blocks: u64, now: u64| b.among(&[tag; 32], by_blocks, 0, held, now * S);
        assert_eq!([1, 2, 3, 4, 5, 9].map(|tag| among(&b, tag, 5, 101)), [true, true, false, false, false, false], "8 is not among them, nor one that is not known");
        assert!(!among(&b, 1, 6, 101) && among(&b, 5, 8, 101) && b.among(&[3; 32], 7, 0, held, 101 * S));
        b.goes([6; 32], vec![(me, 7)], lasts, 101 * S);
        assert!(next(&b, 5, 101) == 9 && among(&b, 5, 5, 101));
        // (another with the number of one that went is told of it: the last such one)
        assert_eq!([(7, me, 6), (2, me, 6), (7, me, 9), (7, other, 7), (3, other, 7)].map(|(tag, of, n)| b.beside(&[tag; 32], &of, n)), [Some([2; 32]), None, None, Some([3; 32]), None]);
        // one is refused for certain: its number is the next again
        assert!(b.refused(&[2; 32], 100 * S));
        assert_eq!(b.beside(&[7; 32], &me, 6), None);
        assert_eq!((next(&b, 5, 101), b.of(&[2; 32])), (6, None));
        // the time of the first ones is over, and the last still counts, should the blocks be so far
        assert_eq!((next(&b, 5, 114), next(&b, 7, 114)), (5, 8));
        assert_eq!(b.of(&[1; 32]).map(|s| (s.at, s.counts(113 * S), s.counts(114 * S))), Some((100 * S, true, false)));
        // sent again: counted anew, and remembered as of the first time; if it is refused then, it is as it was
        b.taken(&[1; 32], 100 * S + S / 5);
        assert!(!among(&b, 1, 5, 114));
        assert!(b.goes([1; 32], vec![(me, 5)], lasts, 120 * S));
        let now = b.of(&[1; 32]).unwrap();
        assert_eq!((now.at, now.took_ms, now.counts(121 * S), next(&b, 5, 121)), (100 * S, Some(200.0), true, 6));
        assert!(!b.refused(&[1; 32], 120 * S));
        assert_eq!((b.of(&[1; 32]).map(|x| x.counts(121 * S)), next(&b, 5, 121)), (Some(false), 5));
    }

    /// The same goes three times, each before the answer to the one before it, and is refused each time: nobody has it, in whatever
    /// order that is told.
    #[test]
    fn what_is_refused_each_time_that_it_went_counts_no_more() {
        let (me, (lasts, held)) = ([1; 20], times(false));
        for order in [[100, 101, 102], [100, 102, 101], [101, 100, 102], [101, 102, 100], [102, 100, 101], [102, 101, 100]] {
            let mut b = Book::default();
            assert_eq!([100, 101, 102].map(|t| b.goes([5; 32], vec![(me, 5)], lasts, t * S)), [false, true, true]);
            for (i, t) in order.into_iter().enumerate() {
                assert_eq!(b.next(&me, 5, 0, held, 103 * S), 6, "{order:?}");
                assert_eq!(b.refused(&[5; 32], t * S), i == 2, "{order:?}");
            }
            assert_eq!((b.next(&me, 5, 0, held, 103 * S), b.of(&[5; 32])), (5, None), "{order:?}");
        }
    }

    /// (Found by a review: once two later comings were refused nothing was known of the first any more, which nobody had refused.)
    #[test]
    fn a_coming_that_nobody_refused_is_remembered_whatever_becomes_of_the_later_ones() {
        let (h, lasts) = ([5; 32], times(false).0);
        let went = |b: &mut Book, t: u64| b.goes(h, vec![], lasts, t * S);
        // it went, and nobody answered; more than a minute later it goes twice, the second time before the first is judged
        let mut b = Book::default();
        assert_eq!([100, 200, 201].map(|t| went(&mut b, t)), [false, true, true]);
        assert_eq!([200, 201].map(|t| b.refused(&h, t * S)), [false, false]);
        assert_eq!(b.of(&h).map(|s| (s.last(), s.counts(202 * S))), Some((100 * S, false)));
        assert!(!b.ends(&h) && went(&mut b, 300) && !b.refused(&h, 300 * S) && !b.ends(&h));
        // each of them refused, however late, nothing is left of it: also where the time of the last was over by then
        let mut b = Book::default();
        assert_eq!([100, 200].map(|t| went(&mut b, t)), [false, true]);
        assert_eq!([100, 200].map(|t| b.refused(&h, t * S)), [false, true]);
        assert!(b.ends(&h) && !went(&mut b, 300));
    }

    /// (Found by a review: its time was over before the server said no. Nobody had it, and it was told as not known for good.)
    #[test]
    fn a_coming_may_be_refused_after_its_time_was_over() {
        let (h, lasts) = ([5; 32], times(true).0);
        for order in [[100, 110, 120], [110, 120, 100], [120, 100, 110], [120, 110, 100]] {
            let mut b = Book::default();
            assert_eq!([100, 110, 120].map(|t| b.goes(h, vec![], lasts, t * S)), [false, true, true]);
            assert_eq!(order.map(|t| b.refused(&h, t * S)), [false, false, true], "{order:?}");
            assert!(b.of(&h).is_none() && !b.goes(h, vec![], lasts, 200 * S));
        }
        // (an answer that comes later than anybody waits for is none, and it is not kept for one)
        let mut b = Book::default();
        assert_eq!([100, 110, 180, 200].map(|t| b.goes(h, vec![], lasts, t * S)), [false, true, true, true]);
        assert_eq!(b.of(&h).map(|s| (s.went.iter().map(|w| w.0 / S).collect::<Vec<_>>(), s.once / S)), Some((vec![180, 200], 110)));
    }

    /// (Found by a review: whoever is told that it is refused may have sent it before and given up waiting, and that one went after it.)
    #[test]
    fn what_was_refused_goes_no_more_for_whoever_came_before_that() {
        let (h, mut b, came) = ([5; 32], Book::default(), Instant::now());
        assert!(!b.refused_since(&h, came) && b.ends(&h));
        assert!(b.refused_since(&h, came) && !b.refused_since(&[6; 32], came) && !b.refused_since(&h, Instant::now()));
        // (it is told so only where nothing is left of it, or its number is used by another)
        let came = Instant::now();
        b.goes(h, vec![], QUEUE, S);
        assert!(!b.ends(&h) && !b.refused_since(&h, came));
        b.end(&h);
        assert!(b.refused_since(&h, came));
        // no longer than anything waits for
        let mut t = Told::default();
        let Some(old) = Instant::now().checked_sub(3 * LONGEST) else { return };
        t.0 = (0..MANY as u64).map(|i| ([i.to_be_bytes(); 4].concat().try_into().unwrap(), old)).collect();
        t.now(&h);
        assert_eq!(t.0.len(), 1);
    }

    /// Arbitrum's sequencers let one go after a second whose number is not the next: it does not count when the one before it
    /// comes later than that. An OP Stack chain's pool keeps it.
    #[test]
    fn one_that_was_let_go_before_the_one_before_it_came_does_not_count() {
        let me = [1; 20];
        for (nitro, late, says) in [(true, 1, 7), (true, 3, 6), (false, 3, 7)] {
            let (lasts, held) = times(nitro);
            let mut b = Book::default();
            b.goes([6; 32], vec![(me, 6)], lasts, 100 * S);
            // the one before it went from here, or was heard in a block
            assert_eq!(b.next(&me, 6, (100 + late) * S, held, 104 * S), says, "{nitro} {late}");
            assert_eq!(b.among(&[6; 32], 6, (100 + late) * S, held, 104 * S), says == 7);
            b.goes([5; 32], vec![(me, 5)], lasts, (100 + late) * S);
            assert_eq!(b.next(&me, 5, 0, held, 104 * S), says, "{nitro} {late}");
        }
        // both went from here at once, and the first one's block was heard late: the second was not waiting for that
        let (mut b, (lasts, held)) = (Book::default(), times(true));
        b.goes([5; 32], vec![(me, 5)], lasts, 100 * S);
        b.goes([6; 32], vec![(me, 6)], lasts, 100 * S);
        assert_eq!(b.next(&me, 6, 103 * S, held, 104 * S), 7);
        // (two of one number: it is the last that counts)
        let (mut b, (lasts, held)) = (Book::default(), times(true));
        b.goes([6; 32], vec![(me, 6)], lasts, 100 * S);
        b.goes([7; 32], vec![(me, 6)], lasts, 103 * S);
        assert_eq!(b.next(&me, 6, 104 * S, held, 105 * S), 7);
        assert_eq!([6, 7].map(|tag| b.among(&[tag; 32], 6, 104 * S, held, 105 * S)), [false, true]);
    }

    /// Whoever takes on code uses a number of his by that, in whoever's transaction: his next is one more.
    #[test]
    fn an_authorization_uses_a_number_as_a_transaction_does() {
        let (me, other, (lasts, held)) = ([1; 20], [2; 20], times(true));
        let mut b = Book::default();
        // his own transaction brings one, and somebody else's the next
        b.goes([5; 32], vec![(me, 5), (me, 6), (other, 9)], lasts, 100 * S);
        assert_eq!((b.next(&me, 5, 0, held, 101 * S), b.next(&other, 9, 0, held, 101 * S), b.next(&other, 8, 0, held, 101 * S)), (7, 10, 8));
        b.goes([7; 32], vec![(other, 10), (me, 7)], lasts, 101 * S);
        assert_eq!((b.next(&me, 5, 0, held, 102 * S), b.next(&other, 9, 0, held, 102 * S)), (8, 11));
        assert!(b.among(&[7; 32], 9, 0, held, 102 * S) && b.of(&[7; 32]).unwrap().sender() == Some(other));
        // it is not held until its number is the next: the one before it came a little later, and nothing comes of it (a transaction
        // of that number would have been)
        b.goes([8; 32], vec![(me, 8)], lasts, 101 * S + S / 2);
        for (uses, says) in [(vec![(other, 11), (me, 9)], 9), (vec![(me, 9)], 10)] {
            b.goes([9; 32], uses, lasts, 101 * S);
            assert_eq!(b.next(&me, 5, 0, held, 102 * S), says);
        }
    }

    /// Nothing came of it, for its number was not the next as its transaction ran: the blocks are past that, and say no more of it.
    #[test]
    fn an_authorization_that_is_in_a_block_counts_no_more() {
        let (me, other, (lasts, held)) = ([1; 20], [2; 20], times(false));
        let mut b = Book::default();
        b.goes([7; 32], vec![(other, 70), (me, 6)], lasts, 100 * S);
        b.goes([5; 32], vec![(me, 5)], lasts, 110 * S);
        assert_eq!(b.next(&me, 6, 0, held, 112 * S), 7);
        b.in_blocks(112 * S, |h| *h == [7; 32]);
        assert_eq!(b.next(&me, 6, 0, held, 112 * S), 6);
        // (it goes once more: then it may come into another)
        b.goes([7; 32], vec![(other, 70), (me, 6)], lasts, 113 * S);
        assert_eq!(b.next(&me, 6, 0, held, 114 * S), 7);
    }

    #[test]
    fn of_very_many_those_of_the_last_hour_are_remembered() {
        let mut b = Book::default();
        for i in 0..MANY as u64 {
            let mut hash = [0; 32];
            hash[..8].copy_from_slice(&i.to_be_bytes());
            b.goes(hash, vec![], QUEUE, if i < 10 { S } else { 100 * S });
        }
        // (found by a review: by when it went first, one that had just gone once more was forgotten)
        let first = |b: &Book| b.0.iter().find(|(_, s)| s.at == S).map(|(h, _)| *h).unwrap();
        let again = first(&b);
        assert!(b.goes(again, vec![], QUEUE, 3600 * S));
        assert!(!b.goes([9; 32], vec![], QUEUE, 3602 * S));
        assert_eq!(b.0.len(), MANY - 9 + 1);
        assert!(b.goes(again, vec![], QUEUE, 3603 * S));
    }
}
