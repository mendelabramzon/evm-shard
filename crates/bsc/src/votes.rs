//! The validators' votes for a block, as the header of a later one carries them.

use crate::{Extra, Point, Root, Set, Wrong};
use shard_base::header::Header;
use shard_base::keccak::keccak256;
use shard_base::rlp::{self, Item};

/// Whoever voted signed two blocks: the newest that was justified for them, and the one they vote for.
pub struct Votes {
    /// Who voted: the i-th validator by the i-th bit from below.
    by: u64,
    signature: [u8; 96],
    pub source: Point,
    pub target: Point,
    /// What each of them signed: the hash of the two blocks' numbers and hashes.
    message: Root,
}

impl Votes {
    /// The votes in a header. None: its maker had not enough of them in time.
    pub fn of(h: &Header) -> Result<Option<Votes>, Wrong> {
        let raw = Extra::of(h)?.votes;
        if raw.is_empty() {
            return Ok(None);
        }
        let votes = Votes::read(raw).ok_or(Wrong::Refused("votes that do not read"))?;
        if votes.source.0 >= votes.target.0 || votes.target.0 >= h.number().unwrap_or(0) {
            return Err(Wrong::Refused("votes for a block that is not between the one justified and the one that carries them"));
        }
        Ok(Some(votes))
    }

    /// `[who, signature, [source's number, its hash, target's number, its hash], something for later]`.
    fn read(raw: &[u8]) -> Option<Votes> {
        let (all, rest) = rlp::item(raw)?;
        let f = list(all, 4).filter(|_| rest.is_empty())?;
        let d = list(f[2], 4)?;
        // (as much as the chain's nodes allow for later)
        f[3].bytes().filter(|b| b.len() <= 256)?;
        let hash = |i: usize| d[i].bytes()?.try_into().ok();
        let (source, target) = ((d[0].uint()?, hash(1)?), (d[2].uint()?, hash(3)?));
        Some(Votes { by: f[0].uint()?, signature: f[1].bytes()?.try_into().ok()?, source, target, message: keccak256(f[2].raw) })
    }

    /// How many voted, and of how many.
    pub fn count(&self, set: &Set) -> (usize, usize) {
        (self.by.count_ones() as usize, set.len())
    }

    /// Whether two thirds of the validators signed them: how many did.
    pub fn hold(&self, set: &Set) -> Result<usize, Wrong> {
        let (n, all) = self.count(set);
        if n > all || n < set.enough() {
            return Err(Wrong::TooFew(n, all, set.enough()));
        }
        // (one of them that is none, or whose key is none)
        let keys = (0..64).filter(|i| self.by >> i & 1 == 1).map(|i| set.key(i)).collect::<Option<Vec<_>>>().ok_or(Wrong::NotTheirs)?;
        shard_beacon::signed(&keys, &self.message, &self.signature).then_some(n).ok_or(Wrong::NotTheirs)
    }

    /// The block that is final by them: the one that was justified, if the next one now is too.
    pub fn last(&self) -> Option<Point> {
        (self.source.0 + 1 == self.target.0).then_some(self.source)
    }
}

/// The items of a list, if it is one of so many.
fn list(i: Item, n: usize) -> Option<Vec<Item>> {
    let mut rest = i.list.then_some(i.body)?;
    let mut all = Vec::with_capacity(n);
    while !rest.is_empty() {
        all.push(rlp::take(&mut rest)?);
    }
    (all.len() == n).then_some(all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seal::tests::{changed, FIRST, SECOND};

    fn votes(raw: &[u8]) -> Votes {
        Votes::of(&Header::read(raw).unwrap()).unwrap().unwrap()
    }

    #[test]
    fn the_next_header_has_the_votes_for_a_block_and_the_one_after_it_makes_it_final() {
        let point = |raw: &[u8]| Header::read(raw).map(|h| (h.number().unwrap(), h.hash())).unwrap();
        let (a, b, c) = (point(FIRST[0]), point(FIRST[1]), votes(FIRST[2]));
        assert_eq!((c.source, c.target, c.last()), (a, b, Some(a)));
        let set = Set::of(&Header::read(FIRST[0]).unwrap()).unwrap();
        // (its own validators judge from its 88th block on, and vote for it)
        assert_eq!((votes(SECOND[0]).hold(&set), votes(SECOND[2]).hold(&set), votes(SECOND[3]).hold(&set)), (Ok(21), Ok(21), Ok(21)));
        // the last block that the old ones vote for is the 87th of the next epoch; the first of their successors the 88th
        let next = Set::of(&Header::read(SECOND[0]).unwrap()).unwrap();
        let last = votes(SECOND[4]);
        assert_eq!((last.target.0, last.hold(&set), last.hold(&next)), (141_228_087, Ok(21), Err(Wrong::NotTheirs)));
    }

    #[test]
    fn votes_with_one_byte_changed_do_not_hold() {
        let (raw, set) = (SECOND[1], Set::of(&Header::read(FIRST[0]).unwrap()).unwrap());
        assert_eq!(votes(raw).hold(&set), Ok(21));
        let long = Header::read(raw).unwrap().fields[12].body.len();
        for at in 32..long - 65 {
            let raw = changed(raw, 12, at);
            let got = Votes::of(&Header::read(&raw).unwrap());
            assert!(!matches!(got, Ok(Some(v)) if v.hold(&set).is_ok()), "byte {at}");
        }
    }

    #[test]
    fn fewer_than_two_thirds_are_not_enough_and_nobody_who_is_none_counts() {
        let set = Set::of(&Header::read(FIRST[0]).unwrap()).unwrap();
        let mut v = votes(SECOND[1]);
        assert_eq!(set.enough(), 14);
        v.by = (1 << 13) - 1;
        assert_eq!(v.hold(&set), Err(Wrong::TooFew(13, 21, 14)));
        v.by = (1 << 14) - 1;
        assert_eq!(v.hold(&set), Err(Wrong::NotTheirs), "as many as are needed, and they are not all who signed");
        v.by = 0x3f_fffe;
        assert_eq!(v.hold(&set), Err(Wrong::NotTheirs), "a twenty-second");
        v.by = u64::MAX;
        assert_eq!(v.hold(&set), Err(Wrong::TooFew(64, 21, 14)));
    }
}
