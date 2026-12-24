//! Whose turn it is to make Bor's blocks, and which of them are final: two of the things that Heimdall keeps.

use crate::pb::Fields;
use crate::{Root, BOR};
use std::collections::BTreeMap;

/// Where they are kept ([`crate::Light::holds`]): in the store `bor` the number of the last span, and the spans; in the store
/// `milestone` how many there were, and each.
pub fn last_span_key() -> Vec<u8> {
    vec![0x35]
}

pub fn span_key(id: u64) -> Vec<u8> {
    [&[0x36][..], &id.to_be_bytes()].concat()
}

pub fn count_key() -> Vec<u8> {
    vec![0x83]
}

pub fn milestone_key(n: u64) -> Vec<u8> {
    [&[0x81][..], &n.to_be_bytes()].concat()
}

/// A number as such a store keeps it (the last span's, the milestones' count).
pub fn number(value: &[u8]) -> Option<u64> {
    value.try_into().ok().map(u64::from_be_bytes)
}

/// A run of blocks that one producer makes (before the upgrade called Rio there were several, taking turns).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub id: u64,
    pub first: u64,
    pub last: u64,
    pub producers: Vec<[u8; 20]>,
}

impl Span {
    pub fn read(value: &[u8]) -> Option<Span> {
        let f = Fields::read(value)?;
        let mut producers = Vec::new();
        for p in f.each(5) {
            let mut who = Vec::new();
            shard_base::put::unhex(Fields::read(p)?.bytes(7), &mut who).then_some(())?;
            producers.push(who.try_into().ok()?);
        }
        let s = Span { id: f.num(1), first: f.num(2), last: f.num(3), producers };
        (f.bytes(6) == BOR.as_bytes() && s.first <= s.last && !s.producers.is_empty()).then_some(s)
    }
}

/// Bor's blocks up to `last` that two thirds of the stake have agreed on: no node of the chain goes back on them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Milestone {
    pub first: u64,
    pub last: u64,
    /// The hash of `last`.
    pub hash: Root,
    /// When it was agreed on, in seconds since 1970.
    pub time: u64,
}

impl Milestone {
    pub fn read(value: &[u8]) -> Option<Milestone> {
        let f = Fields::read(value)?;
        let m = Milestone { first: f.num(2), last: f.num(3), hash: f.bytes(4).try_into().ok()?, time: f.num(7) };
        (f.bytes(5) == BOR.as_bytes() && m.first <= m.last).then_some(m)
    }
}

/// The last of the spans: as many as are needed to say whose turn a block near the chain's head is.
#[derive(Clone, Default)]
pub struct Spans(BTreeMap<u64, Span>);

/// How many are held.
const KEPT: usize = 8;

impl Spans {
    /// The span that rules a block, among all that Heimdall had made by then: of those that have the block within them the one
    /// made last. (When a producer fails or is about to be down, a new span takes over in the middle of its turn.) `None`:
    /// none that is held has it, or one is not held that was made later and might have it.
    pub fn of(&self, block: u64) -> Option<&Span> {
        let mut id = self.last()?;
        loop {
            let s = self.0.get(&id)?;
            if (s.first..=s.last).contains(&block) {
                return Some(s);
            }
            id = id.checked_sub(1)?;
        }
    }

    /// The number of the last one.
    pub fn last(&self) -> Option<u64> {
        self.0.last_key_value().map(|(id, _)| *id)
    }

    /// Which span is to be read next, when `last` is the number of the last that there is, and blocks from `from` on are to be
    /// judged: from the last one backwards, until one that is held has `from`; and no further back than as many as are held, so that
    /// it comes to an end whatever the spans are. `None`: all are held.
    pub fn missing(&self, last: u64, from: u64) -> Option<u64> {
        for id in (0..=last).rev().take(KEPT) {
            match self.0.get(&id) {
                None => return Some(id),
                Some(s) if (s.first..=s.last).contains(&from) => return None,
                Some(_) => {}
            }
        }
        None
    }

    /// Takes one in; the oldest goes, if there are many.
    pub fn add(&mut self, s: Span) {
        self.0.insert(s.id, s);
        while self.0.len() > KEPT {
            self.0.pop_first();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_span_made_last_rules_and_with_one_unknown_nobody_does() {
        let span = |id, first, last, who: u8| Span { id, first, last, producers: vec![[who; 20]] };
        let mut s = Spans::default();
        assert_eq!((s.of(5), s.last(), s.missing(7, 100)), (None, None, Some(7)));
        s.add(span(7, 200, 299, 7));
        assert_eq!(s.missing(7, 100), Some(6));
        s.add(span(6, 100, 199, 6));
        assert_eq!((s.missing(7, 100), s.missing(7, 250), s.missing(7, 99)), (None, None, Some(5)));
        assert_eq!([99, 100, 199, 200, 299, 300].map(|b| s.of(b).map(|s| s.id)), [None, Some(6), Some(6), Some(7), Some(7), None]);
        // the producer of 6 fails: from 150 on another takes over, up to the end of its turn
        s.add(span(8, 150, 199, 8));
        assert_eq!([149, 150, 199, 200].map(|b| s.of(b).map(|s| s.id)), [Some(6), Some(8), Some(8), Some(7)]);
        // 10 is there before 9 was read: who rules what 10 does not have is not known
        s.add(span(10, 300, 399, 10));
        assert_eq!((s.of(300).map(|s| s.id), s.of(150), s.missing(10, 150)), (Some(10), None, Some(9)));
        assert_eq!(s.missing(10, 300), None, "(it is not needed for what comes after)");
        s.add(span(9, 180, 299, 9));
        assert_eq!([150, 180, 250].map(|b| s.of(b).map(|s| s.id)), [Some(8), Some(9), Some(9)]);
        (11..30).for_each(|i| s.add(span(i, i * 100, i * 100 + 99, 1)));
        assert_eq!((s.0.len(), s.last()), (KEPT, Some(29)));
    }
    #[test]
    fn however_many_producers_are_replaced_in_a_row_reading_the_spans_comes_to_an_end() {
        // the last block that is final is #150, and since then one producer after another failed: each new span begins with #151
        for replaced in [1, 6, 7, 20] {
            let all = |id: u64| match id {
                0 => Span { id, first: 0, last: 99, producers: vec![[0; 20]] },
                1 => Span { id, first: 100, last: 199, producers: vec![[1; 20]] },
                2 => Span { id, first: 200, last: 299, producers: vec![[2; 20]] },
                _ => Span { id, first: 151, last: 299, producers: vec![[id as u8; 20]] },
            };
            let (last, mut s, mut asked) = (2 + replaced, Spans::default(), 0);
            while let Some(id) = s.missing(last, 151) {
                asked += 1;
                assert!(asked <= KEPT, "{replaced}: span {id} is asked for again and again");
                s.add(all(id));
            }
            assert_eq!((asked, s.of(151).map(|s| s.id), s.of(299).map(|s| s.id)), (1, Some(last), Some(last)), "{replaced}");
        }
        // one that has no block to be judged in it: no more are asked for than are held, and each once
        let (mut s, mut asked) = (Spans::default(), Vec::new());
        while let Some(id) = s.missing(30, 5000) {
            asked.push(id);
            s.add(Span { id, first: id * 100, last: id * 100 + 99, producers: vec![[1; 20]] });
        }
        assert_eq!(asked, (31 - KEPT as u64..=30).rev().collect::<Vec<_>>());
    }
}
