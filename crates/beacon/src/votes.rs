//! The votes of a slot as they come, before any block carries them.
//!
//! Every slot the committee's members sign the root of the newest block they have. They do it in four groups of 128;
//! some in each group add up what they heard and send the sum to everybody, two thirds of the way into the slot (the
//! topic `sync_committee_contribution_and_proof`). So a listener knows some eight seconds into a slot what the next
//! block will say at its earliest four seconds later.
//!
//! Each sum is checked alone, and counts for the members it names and for no others: a false one is worth nothing and
//! takes nothing from a true one. (Who sent it, and whether they were chosen to, is signed beside it and not looked at.
//! The members sign a block's root and no slot: a sum said again as a later slot's is as true of that block, and of no
//! other.)

use crate::light::Light;
use crate::ssz::Root;
use std::collections::BTreeMap;

/// What one group's members signed, added up by one of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Contribution {
    pub slot: u64,
    /// The root of the block they voted for.
    pub root: Root,
    pub group: usize,
    pub bits: [u8; 16],
    pub signature: [u8; 96],
}

impl Contribution {
    /// A `SignedContributionAndProof` as the network carries it, 360 bytes: who added it up (8), slot (8), root (32), group
    /// (8), which of its members (16), their signature (96); two signatures of the sender's.
    pub fn read(b: &[u8]) -> Option<Contribution> {
        let number = |at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
        (b.len() == 360 && number(48) < 4).then(|| Contribution { slot: number(8), root: b[16..48].try_into().unwrap(), group: number(48) as usize, bits: b[56..72].try_into().unwrap(), signature: b[72..168].try_into().unwrap() })
    }

    fn count(&self) -> u32 {
        self.bits.iter().map(|b| b.count_ones()).sum()
    }
}

/// Slots remembered.
const SLOTS: usize = 64;

/// How many are known to have voted for each block's root, slot by slot.
#[derive(Default)]
pub struct Votes {
    /// Of each slot, for each root the greatest sum of each group that was found true.
    slots: BTreeMap<u64, BTreeMap<Root, [u32; 4]>>,
}

impl Votes {
    /// Takes what a group's members signed. How many of the 512 are now known to have voted for that root in that slot, if
    /// this made it more. `may`: whether its signature may be checked now (that is work, and anybody can ask for it).
    pub fn take(&mut self, light: &Light, c: &Contribution, may: impl FnOnce() -> bool) -> Option<u32> {
        if self.slots.len() >= SLOTS && self.slots.keys().next().is_some_and(|first| c.slot < *first) {
            return None;
        }
        let best = self.slots.get(&c.slot).and_then(|s| s.get(&c.root)).map_or(0, |g| g[c.group]);
        if c.count() <= best || !may() {
            return None;
        }
        let n = light.voted(&c.root, c.slot, 128 * c.group, &c.bits, &c.signature).ok()?;
        let g = self.slots.entry(c.slot).or_default().entry(c.root).or_default();
        g[c.group] = n;
        let all = g.iter().sum();
        while self.slots.len() > SLOTS {
            self.slots.pop_first();
        }
        Some(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::light::tests::{root_of, MAIN};
    use crate::light::ENOUGH;
    use crate::Net;

    /// Four sums of one slot, one of each group, as mainnet's gossip carried them on 2026-12-22 -- and false ones between.
    #[test]
    fn a_slots_votes_are_counted_group_by_group_and_false_ones_not_at_all() {
        let all = include_bytes!("../tests/data/mainnet-contributions.ssz");
        let light = Light::start(Net::of(1).unwrap(), &root_of(MAIN.0), MAIN.1).unwrap().0;
        let mut votes = Votes::default();
        let mut sum = 0;
        for b in all.chunks(360) {
            let c = Contribution::read(b).unwrap();
            // named for one member more or less than signed it; for another root; for another group: worth nothing
            let mut bits = c.bits;
            bits[3] ^= 1;
            assert_eq!(votes.take(&light, &Contribution { bits, ..c }, || true), None);
            assert_eq!(votes.take(&light, &Contribution { root: [7; 32], ..c }, || true), None);
            assert_eq!(votes.take(&light, &Contribution { group: (c.group + 1) % 4, ..c }, || true), None);
            assert_eq!(votes.take(&light, &c, || false), None, "not checked now: not taken, and nothing lost");
            let before = sum;
            sum = votes.take(&light, &c, || true).unwrap();
            assert_eq!(sum, before + c.count());
            assert_eq!(votes.take(&light, &c, || panic!("the same again adds nothing, and is not checked")), None);
        }
        assert!(sum >= ENOUGH, "{sum} of 512");
        assert_eq!((Contribution::read(&all[..359]), Contribution::read(&[0xff; 360])), (None, None));
        // false ones leave nothing behind, and slots long past are forgotten
        let c = Contribution::read(&all[..360]).unwrap();
        for i in 0..100 {
            assert_eq!(votes.take(&light, &Contribution { slot: c.slot + 1 + i, root: [i as u8; 32], ..c }, || true), None);
        }
        assert_eq!(votes.slots.keys().collect::<Vec<_>>(), [&c.slot]);
        votes.slots.extend((1..SLOTS as u64 + 1).map(|i| (c.slot + i, BTreeMap::new())));
        votes.slots.pop_first();
        assert_eq!(votes.take(&light, &c, || panic!("too old")), None);
    }
}
