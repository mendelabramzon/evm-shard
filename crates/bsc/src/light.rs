//! From one trusted header to the newest: who the validators are, and which block is final.

use crate::{Extra, Point, Votes, Wrong, EPOCH, MEMBER};
use shard_base::header::Header;
use shard_beacon::PublicKey;
use std::collections::HashMap;

/// The validators that the header of an epoch names.
#[derive(Clone, Debug)]
pub struct Set {
    /// Each one's account, by which it seals, and its key, by which it votes: in the order of the accounts, by which turns go
    /// and votes are written down. (A key that is none: who has it cannot vote.)
    members: Vec<([u8; 20], Option<PublicKey>)>,
    /// So many blocks in a row are one's turn.
    turn: u64,
}

impl Set {
    /// The validators in an epoch's header.
    pub fn of(h: &Header) -> Result<Set, Wrong> {
        let (raw, turn) = Extra::of(h)?.validators.ok_or(Wrong::Refused("not the header of an epoch"))?;
        let member = |m: &[u8]| (m[..20].try_into().unwrap(), shard_beacon::key(&m[20..]));
        let mut members: Vec<([u8; 20], Option<PublicKey>)> = raw.chunks_exact(MEMBER).map(member).collect();
        members.sort_by_key(|m| m.0);
        // (sixty-four can be written down as voters)
        if members.is_empty() || members.len() > 64 || turn == 0 {
            return Err(Wrong::Refused("an epoch without validators, or with too many"));
        }
        Ok(Set { members, turn: turn as u64 })
    }

    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.members.len()
    }

    /// Two thirds of them, rounded up.
    pub fn enough(&self) -> usize {
        (2 * self.members.len()).div_ceil(3)
    }

    pub(crate) fn key(&self, i: usize) -> Option<&PublicKey> {
        self.members.get(i)?.1.as_ref()
    }

    /// Whose turn a block is; and the first and the last block of that turn.
    pub fn in_turn(&self, number: u64) -> [u8; 20] {
        self.members[(number / self.turn % self.members.len() as u64) as usize].0
    }

    pub fn turn(&self, number: u64) -> (u64, u64) {
        let first = number / self.turn * self.turn;
        (first, first.saturating_add(self.turn - 1))
    }

    /// Whether `who` may make this block: whose turn it is does; if that one does not come, another after a while; and the header says
    /// which of the two it is (`difficulty` 2 or 1).
    pub fn may(&self, who: &[u8; 20], h: &Header) -> Result<(), Wrong> {
        let turn = self.in_turn(h.number().unwrap_or(0)) == *who;
        match h.fields[7].uint() {
            _ if !self.members.iter().any(|m| m.0 == *who) => Err(Wrong::Refused("made by one who is not of the validators")),
            Some(d) if d == 1 + turn as u64 => Ok(()),
            _ => Err(Wrong::Refused("made out of turn, or in turn, and says otherwise")),
        }
    }

    /// For so many blocks of the next epoch these still judge (twenty-one validators and turns of eight: 88).
    fn goes_on(&self) -> u64 {
        (self.members.len() as u64 / 2 + 1) * self.turn
    }
}

/// How many epochs' validators are kept: a block that comes late, or a vote for it, may be of the one before.
const KEPT: usize = 4;

#[derive(Clone, Debug)]
pub struct Light {
    /// The validators known, and from which block on they judge: those of the newest epoch last, without a hole between.
    sets: Vec<(u64, Set)>,
    /// The newest epoch's header that is known to be final: another beginning can be made with it.
    pub epoch: Point,
    /// The newest block that is known to be final; and the newest that two thirds voted for.
    pub last: Point,
    pub justified: Point,
}

impl Light {
    /// From an epoch's header that is trusted: whoever calls this has held it to the hash that was given. (Its validators judge from
    /// the block on from which the ones before them judge no more. Those are not known here, and are taken to be as many: a few
    /// blocks more or less change nothing, since the votes for them are held to the keys that are trusted.)
    pub fn start(h: &Header) -> Result<Light, Wrong> {
        let set = Set::of(h)?;
        let at = (h.number().ok_or(Wrong::Refused("no number"))?, h.hash());
        Ok(Light { sets: vec![(at.0.saturating_add(set.goes_on()), set)], epoch: at, last: at, justified: at })
    }

    /// The first block of the epoch whose validators are not known yet.
    pub fn next(&self) -> u64 {
        self.epoch.0.saturating_add(EPOCH)
    }

    /// The first block that the validators known do not judge, as long as the next epoch's are not known. The votes for one before
    /// it are the last by which those can be proved.
    pub fn judged(&self) -> u64 {
        self.next().saturating_add(self.newest().goes_on())
    }

    /// The validators that judge a block, and vote for it.
    pub fn set(&self, number: u64) -> Result<&Set, Wrong> {
        let known = number < self.judged();
        self.sets.iter().rev().find(|(from, _)| known && number >= *from).map(|(_, s)| s).ok_or(Wrong::NoSet(number))
    }

    /// The validators of the newest epoch that is known.
    pub fn newest(&self) -> &Set {
        &self.sets.last().unwrap().1
    }

    /// Whether the newest epoch's validators judge already: before that its header is no beginning for another time, since the
    /// validators of the blocks that come next would not be known.
    pub fn settled(&self) -> bool {
        self.last.0 >= self.sets.last().unwrap().0
    }

    /// The votes in a header taken in: whether another block is final by them.
    pub fn hear(&mut self, votes: &Votes) -> Result<bool, Wrong> {
        // (of what is known already nothing more is asked than that it be the same)
        if votes.target == self.justified && votes.last().is_none_or(|l| l.0 <= self.last.0) {
            return Ok(false);
        }
        votes.hold(self.set(votes.target.0)?)?;
        if votes.target.0 > self.justified.0 {
            self.justified = votes.target;
        }
        let last = votes.last().filter(|l| l.0 > self.last.0);
        self.last = last.unwrap_or(self.last);
        Ok(last.is_some())
    }

    /// The next epoch's validators, by its header (the first of `run`) and what makes that one final: a header with the votes that do,
    /// or one with votes that make a later block final, and all between.
    pub fn take(&mut self, run: &[Header]) -> Result<(), Wrong> {
        let first = run.first().ok_or(Wrong::Refused("no header"))?;
        let at = (first.number().unwrap_or(0), first.hash());
        if at.0 != self.next() {
            return Err(Wrong::Refused("not the header of the next epoch"));
        }
        let by: HashMap<Point, &Header> = run.iter().filter_map(|h| Some(((h.number()?, h.hash()), h))).collect();
        let mut why = Wrong::Refused("nothing says that the epoch's header is final");
        for h in run {
            let Ok(Some(votes)) = Votes::of(h) else { continue };
            // (the final block, and from it down)
            let Some(mut p) = votes.last().filter(|p| p.0 >= at.0) else { continue };
            while let Some(h) = by.get(&p).filter(|_| p.0 > at.0) {
                p = (p.0 - 1, h.parent());
            }
            if p != at {
                continue;
            }
            match self.set(votes.target.0).and_then(|s| votes.hold(s)) {
                Ok(_) => {
                    let from = at.0.saturating_add(self.newest().goes_on());
                    self.sets.push((from, Set::of(first)?));
                    self.sets.drain(..self.sets.len().saturating_sub(KEPT));
                    self.epoch = at;
                    if self.last.0 < at.0 {
                        (self.last, self.justified) = (votes.last().unwrap(), votes.target);
                    }
                    return Ok(());
                }
                Err(e) => why = e,
            }
        }
        Err(why)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sealer;
    use crate::seal::tests::{changed, FIRST, SECOND};

    fn read<'a>(raw: &[&'a [u8]]) -> Vec<Header<'a>> {
        raw.iter().map(|r| Header::read(r).unwrap()).collect()
    }

    #[test]
    fn from_one_trusted_epoch_to_the_next_by_the_votes_of_its_validators() {
        let (first, second) = (read(&FIRST), read(&SECOND));
        let mut light = Light::start(&first[0]).unwrap();
        assert_eq!((light.next(), light.judged(), light.last, light.settled()), (141_228_000, 141_228_088, (141_227_000, first[0].hash()), false));
        // the epoch's own validators judge from its 88th block on; those before are not known, and those of the next epoch neither
        for (n, known) in [(141_227_000, false), (141_227_087, false), (141_227_088, true), (141_228_087, true), (141_228_088, false)] {
            assert_eq!(light.set(n).is_ok(), known, "{n}");
        }
        // two headers are enough: the epoch's, and the one two blocks after it
        light.take(&[Header::read(SECOND[0]).unwrap(), Header::read(SECOND[2]).unwrap()]).unwrap();
        assert_eq!((light.epoch, light.last, light.justified.0), ((141_228_000, second[0].hash()), (141_228_000, second[0].hash()), 141_228_001));
        let old = light.set(141_228_087).unwrap().in_turn(141_228_087);
        assert_eq!((old, light.set(141_228_088).unwrap().in_turn(141_228_088)), (sealer(&second[3]).unwrap(), sealer(&second[4]).unwrap()));
        assert_ne!(light.set(141_228_087).unwrap().members[0].0, light.set(141_228_088).unwrap().members[0].0, "some of them are others");
        // whose block it is, by either
        for h in &second {
            assert_eq!(light.set(h.number().unwrap()).unwrap().may(&sealer(h).unwrap(), h), Ok(()), "{:?}", h.number());
        }
        // the votes in later headers: what is final goes on with them, and from the 88th on it is a beginning for another time
        assert_eq!(light.hear(&Votes::of(&second[3]).unwrap().unwrap()), Ok(true));
        assert_eq!((light.last.0, light.justified.0, light.settled()), (141_228_085, 141_228_086, false));
        assert_eq!(light.hear(&Votes::of(&second[4]).unwrap().unwrap()), Ok(true));
        assert_eq!(light.hear(&Votes::of(&second[2]).unwrap().unwrap()), Ok(false), "an older one takes nothing back");
        assert_eq!(light.last.0, 141_228_086);
    }

    #[test]
    fn an_epoch_that_is_not_final_or_not_what_was_voted_for_is_not_taken() {
        let light = Light::start(&Header::read(FIRST[0]).unwrap()).unwrap();
        let take = |run: &[&[u8]]| light.clone().take(&read(run)).unwrap_err();
        // its header alone; with the next one, which has the votes for it but none that make it final
        assert!(matches!(take(&SECOND[..1]), Wrong::Refused(w) if w.contains("final")));
        assert!(matches!(take(&SECOND[..2]), Wrong::Refused(w) if w.contains("final")));
        // another header in its place: a validator of it is somebody else
        let other = changed(SECOND[0], 12, 40);
        assert!(matches!(take(&[&other, SECOND[2]]), Wrong::Refused(w) if w.contains("final")));
        // votes that are not theirs
        let false_votes = changed(SECOND[2], 12, 60);
        assert_eq!(take(&[SECOND[0], &false_votes]), Wrong::NotTheirs);
        // the epoch after the next: there is a hole
        let far = Light::start(&Header::read(SECOND[0]).unwrap()).unwrap();
        assert!(matches!(far.clone().take(&read(&SECOND[..3])), Err(Wrong::Refused(w)) if w.contains("next epoch")));
        // and where the votes are for a later block, the headers between have to be there
        let mut l = light.clone();
        assert_eq!(l.take(&read(&SECOND[..3])), Ok(()));
        assert!(matches!(take(&[SECOND[0], SECOND[3]]), Wrong::Refused(w) if w.contains("final")));
    }

    #[test]
    fn who_is_not_of_the_validators_or_says_that_it_is_in_turn_when_it_is_not_may_make_no_block() {
        let set = Set::of(&Header::read(FIRST[0]).unwrap()).unwrap();
        let h = Header::read(FIRST[4]).unwrap();
        let who = sealer(&h).unwrap();
        assert_eq!((set.len(), set.enough(), set.goes_on(), set.in_turn(141_227_088)), (21, 14, 88, who));
        assert_eq!(set.may(&who, &h), Ok(()));
        assert!(matches!(set.may(&[7; 20], &h), Err(Wrong::Refused(w)) if w.contains("not of the validators")));
        // another of them, whose turn it is not: it would have to say so (difficulty 1, not 2)
        let other = set.members.iter().map(|m| m.0).find(|m| *m != who).unwrap();
        assert!(matches!(set.may(&other, &h), Err(Wrong::Refused(w)) if w.contains("turn")));
        let mut raw = FIRST[4].to_vec();
        raw[h.fields[7].body.as_ptr() as usize - FIRST[4].as_ptr() as usize] = 1;
        let out = Header::read(&raw).unwrap();
        assert!(set.may(&other, &out).is_ok() && set.may(&who, &out).is_err());
        // eight blocks in a row are one's
        assert!((141_227_088..141_227_096).all(|n| set.in_turn(n) == who) && set.in_turn(141_227_096) != who);
        // a header of an epoch without validators, or without a turn
        assert!(matches!(Set::of(&Header::read(FIRST[1]).unwrap()), Err(Wrong::Refused(_))));
        let mut raw = FIRST[0].to_vec();
        let extra = Header::read(FIRST[0]).unwrap().fields[12].body.as_ptr() as usize - FIRST[0].as_ptr() as usize;
        raw[extra + 33 + 21 * MEMBER] = 0;
        assert!(matches!(Set::of(&Header::read(&raw).unwrap()), Err(Wrong::Refused(w)) if w.contains("without validators")));
    }
}
