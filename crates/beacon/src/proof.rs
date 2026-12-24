//! Proofs of several nodes of one tree at once, as a Lodestar node cuts them out of a state
//! (`/eth/v0/beacon/proof/state/{root}?format=0x..`).

use crate::ssz::{pair, Root};
use std::collections::{BTreeMap, BTreeSet};

/// Which nodes a proof has to have: those that are wanted, and those beside their ways up.
pub struct Plan {
    /// Every node on the way, from the root down and from left to right, and whether it is given (or made of the two below).
    order: Vec<(u64, bool)>,
}

impl Plan {
    /// To prove `wanted` (numbered from the root, 1; below n are 2n and 2n + 1; none above another).
    pub fn of(wanted: &[u64]) -> Plan {
        let (mut made, mut given) = (BTreeSet::new(), BTreeSet::new());
        for w in wanted {
            let mut g = *w;
            given.insert(g);
            while g > 1 {
                given.insert(g ^ 1);
                g >>= 1;
                made.insert(g);
            }
        }
        let (mut order, mut todo) = (Vec::new(), vec![1]);
        while let Some(g) = todo.pop() {
            let is = !made.contains(&g);
            debug_assert!(!is || given.contains(&g) || g == 1);
            order.push((g, is));
            if !is {
                todo.extend([2 * g + 1, 2 * g]);
            }
        }
        Plan { order }
    }

    /// How the node is asked: a bit for each, set for those that are given, filled up to whole bytes.
    pub fn format(&self) -> Vec<u8> {
        self.order.chunks(8).map(|c| c.iter().enumerate().fold(0, |b, (i, (_, is))| b | (*is as u8) << (7 - i))).collect()
    }

    /// How many nodes are given.
    pub fn len(&self) -> usize {
        self.order.iter().filter(|(_, is)| *is).count()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// The given nodes by their numbers, if with them the tree's root is `root`.
    pub fn check(&self, given: &[Root], root: &Root) -> Option<BTreeMap<u64, Root>> {
        if given.len() != self.len() {
            return None;
        }
        let (mut all, mut left) = (BTreeMap::new(), given.iter());
        for (g, _) in self.order.iter().filter(|(_, is)| *is) {
            all.insert(*g, *left.next()?);
        }
        let mut made = all.clone();
        // (those below before those above: the order backwards)
        for (g, _) in self.order.iter().rev().filter(|(_, is)| !*is) {
            made.insert(*g, pair(made.get(&(2 * g))?, made.get(&(2 * g + 1))?));
        }
        (made.get(&1) == Some(root)).then_some(all)
    }

    /// A proof made up for a test: the given nodes as `node` says them, and the root of the tree that they are of.
    #[cfg(test)]
    pub(crate) fn made_up(&self, node: impl Fn(u64) -> Root) -> (Vec<Root>, Root) {
        let given: Vec<(u64, Root)> = self.order.iter().filter(|(_, is)| *is).map(|(g, _)| (*g, node(*g))).collect();
        let mut made: BTreeMap<u64, Root> = given.iter().copied().collect();
        for (g, _) in self.order.iter().rev().filter(|(_, is)| !*is) {
            made.insert(*g, pair(&made[&(2 * g)], &made[&(2 * g + 1)]));
        }
        (given.into_iter().map(|(_, r)| r).collect(), made[&1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_nodes_are_proved_at_once_and_a_changed_one_is_not() {
        // eight leaves, 8 to 15
        let leaf = |i: u64| [i as u8; 32];
        let mut tree: BTreeMap<u64, Root> = (8..16).map(|i| (i, leaf(i))).collect();
        for i in (1..8).rev() {
            tree.insert(i, pair(&tree[&(2 * i)], &tree[&(2 * i + 1)]));
        }
        let p = Plan::of(&[9, 14]);
        // 1, 2, 4, [8], [9], [5], 3, [6], 7, [14], [15]
        assert_eq!((p.len(), p.format()), (6, vec![0b0001_1101, 0b0110_0000]));
        let given: Vec<Root> = [8, 9, 5, 6, 14, 15].iter().map(|i| tree[i]).collect();
        let got = p.check(&given, &tree[&1]).unwrap();
        assert_eq!((got[&9], got[&14], got.len()), (leaf(9), leaf(14), 6));
        for i in 0..6 {
            let mut bad = given.clone();
            bad[i][31] ^= 1;
            assert!(p.check(&bad, &tree[&1]).is_none());
        }
        assert!(p.check(&given[..5], &tree[&1]).is_none() && p.check(&given, &leaf(1)).is_none());
        assert_eq!(Plan::of(&[1]).check(&[leaf(3)], &leaf(3)).unwrap()[&1], leaf(3));
    }
}
