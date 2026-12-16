//! A run of consecutive keys against a root: what the `snap` protocol's answers are checked by.
//!
//! A peer asked for the keys from `origin` on answers with some of them, in order, and with the nodes that lead from
//! the root to `origin` and to the last key it gave. From these the root is built again: the nodes on the two ways
//! are the proof's (each taken only where its parent names it by hash); what hangs off them OUTSIDE the run -- before
//! `origin`, after the last key -- stays as the proof names it; everything BETWEEN is rebuilt from the keys handed in
//! and from nothing else. The root comes out right only if the keys handed in are exactly the trie's keys from
//! `origin` to the last one: one left out, one slipped in, one value changed, and a hash on the way is another.
//!
//! No keys at all is an answer too: it says the trie holds nothing from `origin` on, and is checked the same way
//! (the run then reaches to the end of the key space).
//!
//! An answer without a proof claims to be the whole trie.

use crate::nibbles::{at, cmp};
use crate::node::{branch, decode, ext, ordered, root_of, subtree, Leaf, Link, Node};
use crate::proof::index;
use crate::Bad;
use std::cmp::Ordering::{Equal, Greater, Less};
use std::collections::HashMap;

struct Walk<'a> {
    db: HashMap<[u8; 32], &'a [u8]>,
    origin: &'a [u8],
    /// The last key of the run (all 0xff when no key was handed in).
    last: &'a [u8],
    /// The trie holds something after `last`.
    more: bool,
}

/// Checks that `leaves` are all the trie under `root` holds from `origin` up to the last of them, by `proof`.
/// Returns whether the trie holds more after the last key (with no leaves: always false -- there is nothing from
/// `origin` on). An empty `proof`: `leaves` are the whole trie.
pub fn verify(root: &[u8; 32], origin: &[u8], leaves: &[Leaf], proof: &[Vec<u8>]) -> Result<bool, Bad> {
    if !ordered(leaves, origin.len()) || leaves.first().is_some_and(|l| l.key < origin) {
        return Err(Bad::BadLeaves);
    }
    if proof.is_empty() {
        return if root_of(&subtree(leaves, 0)) == *root { Ok(false) } else { Err(Bad::RootMismatch) };
    }
    let end = vec![0xffu8; origin.len()];
    let mut w = Walk { db: index(proof), origin, last: leaves.last().map_or(&end[..], |l| l.key), more: false };
    let rebuilt = w.node(&Link::Hash(*root), 0, true, true, leaves)?;
    if root_of(&rebuilt) != *root {
        return Err(Bad::RootMismatch);
    }
    Ok(w.more)
}

impl Walk<'_> {
    /// The node `link` names, `depth` nibbles down, rebuilt: `lo` -- the way to it is the way to `origin` so far;
    /// `hi` -- the same for the last key; `leaves` -- the keys handed in that lie under it. Called only for a node on
    /// one of the two ways.
    fn node(&mut self, link: &Link, depth: usize, lo: bool, hi: bool, leaves: &[Leaf]) -> Result<Link, Bad> {
        let node = match link {
            // nothing there in the trie: whatever was handed in for this place makes the root another
            Link::None => return Ok(subtree(leaves, depth)),
            Link::Hash(h) => decode(self.db.get(h).ok_or(Bad::MissingNode)?),
            Link::Raw(r) => decode(r),
        };
        let nibbles = self.origin.len() * 2;
        match node.ok_or(Bad::BadNode)? {
            Node::Branch(mut kids) => {
                if depth >= nibbles {
                    return Err(Bad::BadNode);
                }
                let (first, last, mut i) = (at(self.origin, depth), at(self.last, depth), 0);
                for n in 0..16u8 {
                    let j = i + leaves[i..].iter().take_while(|l| at(l.key, depth) == n).count();
                    let (under, kid) = (&leaves[i..j], &mut kids[n as usize]);
                    i = j;
                    if (lo && n < first) || (hi && n > last) {
                        // outside the run: kept as the proof names it
                        if !under.is_empty() {
                            return Err(Bad::BadLeaves);
                        }
                        self.more |= hi && n > last && !kid.is_none();
                    } else if (lo && n == first) || (hi && n == last) {
                        *kid = self.node(&kid.clone(), depth + 1, lo && n == first, hi && n == last, under)?;
                    } else {
                        *kid = subtree(under, depth + 1);
                    }
                }
                Ok(Link::of(branch(&kids)))
            }
            Node::Ext { path, child } => {
                let end = depth + path.len();
                if end >= nibbles {
                    return Err(Bad::BadNode);
                }
                let (to_first, to_last) = (lo.then(|| cmp(&path, self.origin, depth)), hi.then(|| cmp(&path, self.last, depth)));
                if to_first == Some(Less) || to_last == Some(Greater) {
                    return self.kept(link, to_last == Some(Greater), leaves);
                }
                if to_first != Some(Equal) && to_last != Some(Equal) {
                    return Ok(subtree(leaves, depth)); // wholly inside the run
                }
                // every key below shares the extension's nibbles: one handed in that does not is not the trie's
                if leaves.iter().any(|l| cmp(&path, l.key, depth) != Equal) {
                    return Err(Bad::ExtraLeaf);
                }
                let below = self.node(&child, end, to_first == Some(Equal), to_last == Some(Equal), leaves)?;
                Ok(Link::of(ext(&path, &below)))
            }
            Node::Leaf { path, .. } => {
                if depth + path.len() != nibbles {
                    return Err(Bad::BadNode);
                }
                let (to_first, to_last) = (lo.then(|| cmp(&path, self.origin, depth)), hi.then(|| cmp(&path, self.last, depth)));
                if to_first == Some(Less) || to_last == Some(Greater) {
                    return self.kept(link, to_last == Some(Greater), leaves);
                }
                Ok(subtree(leaves, depth))
            }
        }
    }

    /// A node outside the run stays as it is named -- and no key handed in may lie in its place.
    fn kept(&mut self, link: &Link, after: bool, leaves: &[Leaf]) -> Result<Link, Bad> {
        if !leaves.is_empty() {
            return Err(Bad::ExtraLeaf);
        }
        self.more |= after;
        Ok(link.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Rng;
    use crate::{Trie, EMPTY_ROOT};

    type Kv = Vec<([u8; 32], Vec<u8>)>;

    fn leaves(kv: &[([u8; 32], Vec<u8>)]) -> Vec<Leaf<'_>> {
        kv.iter().map(|(k, v)| Leaf { key: k, value: v }).collect()
    }

    fn short(run: &[(Vec<u8>, Vec<u8>)]) -> Vec<Leaf<'_>> {
        run.iter().map(|(k, v)| Leaf { key: k, value: v }).collect()
    }

    /// A trie of `n` keys, and its keys in order with their values.
    fn trie(rng: &mut Rng, n: usize) -> (Trie, Kv) {
        let mut t = Trie::new();
        let mut kv: Kv = (0..n).map(|_| (rng.key(), rng.value())).collect();
        kv.sort();
        for (k, v) in &kv {
            t.insert(k, v);
        }
        (t, kv)
    }

    /// The answer a peer gives for the keys from `origin` on, `count` of them at the most: the run and its proof.
    fn answer(t: &mut Trie, kv: &Kv, origin: &[u8; 32], count: usize) -> (Kv, Vec<Vec<u8>>) {
        let run: Kv = kv.iter().filter(|(k, _)| k >= origin).take(count).cloned().collect();
        let mut proof = t.prove(origin);
        if let Some((last, _)) = run.last() {
            proof.extend(t.prove(last));
        }
        (run, proof)
    }

    #[test]
    fn a_run_of_keys_is_taken_only_whole_and_true() {
        let mut rng = Rng(11);
        for n in [1usize, 2, 3, 17, 400] {
            let (mut t, kv) = trie(&mut rng, n);
            let root = t.root();
            for round in 0..60 {
                // from a key of the trie, from just after one, from anywhere, from the very start, from past the end
                let origin = match round % 5 {
                    0 => kv[rng.below(n)].0,
                    1 => {
                        let mut k = kv[rng.below(n)].0;
                        k[31] = k[31].wrapping_add(1);
                        k
                    }
                    2 => rng.key(),
                    3 => [0u8; 32],
                    _ => [0xff; 32],
                };
                let count = 1 + rng.below(n + 2);
                let (run, proof) = answer(&mut t, &kv, &origin, count);
                let left = kv.iter().filter(|(k, _)| k >= &origin).count();
                assert_eq!(verify(&root, &origin, &leaves(&run), &proof), Ok(left > run.len()), "n {n} round {round}");
                if run.is_empty() {
                    continue;
                }
                // one key left out, from the middle or the first: never taken
                for drop in [run.len() / 2, 0] {
                    if drop + 1 < run.len() || run.len() == 1 {
                        let mut cut = run.clone();
                        cut.remove(drop);
                        assert!(verify(&root, &origin, &leaves(&cut), &proof).is_err(), "n {n} round {round}: a key left out");
                    }
                }
                // the last left out: a shorter run. It is refused where the proof does not lead to its own last key,
                // and where it does, it is a true answer -- one that says the trie holds more
                let shorter = verify(&root, &origin, &leaves(&run[..run.len() - 1]), &proof);
                assert!(shorter.is_err() || (run.len() > 1 && shorter == Ok(true)), "n {n} round {round}: the last key left out");
                // a value changed
                let mut forged = run.clone();
                let i = rng.below(run.len());
                forged[i].1[0] ^= 0x01;
                assert!(verify(&root, &origin, &leaves(&forged), &proof).is_err(), "n {n} round {round}: a value changed");
                // a key slipped in: between two, and after the last
                let mut extra = run.clone();
                let mut k = run[i].0;
                k[31] ^= 0x01;
                if !kv.iter().any(|(x, _)| *x == k) && k >= origin {
                    extra.push((k, vec![1]));
                    extra.sort();
                    assert!(verify(&root, &origin, &leaves(&extra), &proof).is_err(), "n {n} round {round}: a key slipped in");
                }
                // against another root
                assert!(verify(&[9u8; 32], &origin, &leaves(&run), &proof).is_err());
            }
            // the whole trie needs no proof; less than the whole does
            assert_eq!(verify(&root, &[0u8; 32], &leaves(&kv), &[]), Ok(false));
            if n > 1 {
                assert_eq!(verify(&root, &[0u8; 32], &leaves(&kv[..n - 1]), &[]), Err(Bad::RootMismatch));
            }
        }
    }

    /// Keys of three bytes with a value of one: leaves, and whole branches of them, are under 32 bytes and are held
    /// inside their parents instead of being named by a hash.
    #[test]
    fn nodes_held_inside_their_parents_are_walked_like_any_other() {
        let mut rng = Rng(21);
        for n in [2usize, 5, 30, 300] {
            let (mut t, mut kv): (Trie, Vec<(Vec<u8>, Vec<u8>)>) = (Trie::new(), Vec::new());
            while kv.len() < n {
                // (few first nibbles: long shared beginnings, so runs of nibbles too)
                let mut k = rng.key()[..3].to_vec();
                k[0] &= 0x13;
                if !kv.iter().any(|(x, _)| *x == k) {
                    kv.push((k, vec![1 + rng.below(100) as u8]));
                }
            }
            kv.sort();
            for (k, v) in &kv {
                t.insert(k, v);
            }
            let root = t.root();
            let of = |run: &[(Vec<u8>, Vec<u8>)]| -> Vec<(Vec<u8>, Vec<u8>)> { run.to_vec() };
            for (k, v) in &kv {
                assert_eq!(crate::proof::get(&root, k, &t.prove(k)), Ok(Some(v.clone())));
            }
            for round in 0..120 {
                let origin: Vec<u8> = match round % 4 {
                    0 => kv[rng.below(n)].0.clone(),
                    1 => rng.key()[..3].to_vec(),
                    2 => vec![0, 0, 0],
                    _ => vec![0xff; 3],
                };
                let run: Vec<(Vec<u8>, Vec<u8>)> = kv.iter().filter(|(k, _)| *k >= origin).take(1 + rng.below(n + 1)).cloned().collect();
                let mut proof = t.prove(&origin);
                if let Some((last, _)) = run.last() {
                    proof.extend(t.prove(last));
                }
                let left = kv.iter().filter(|(k, _)| *k >= origin).count();
                assert_eq!(verify(&root, &origin, &short(&run), &proof), Ok(left > run.len()), "n {n} round {round}");
                assert_eq!(crate::proof::get(&root, &origin, &t.prove(&origin)), Ok(kv.iter().find(|(k, _)| *k == origin).map(|(_, v)| v.clone())));
                if run.len() >= 3 {
                    let mut cut = of(&run);
                    cut.remove(run.len() / 2);
                    assert!(verify(&root, &origin, &short(&cut), &proof).is_err(), "n {n} round {round}: a key left out");
                    let mut first = of(&run);
                    first.remove(0);
                    assert!(verify(&root, &origin, &short(&first), &proof).is_err(), "n {n} round {round}: the first left out");
                }
                if !run.is_empty() {
                    let mut forged = of(&run);
                    let i = rng.below(run.len());
                    forged[i].1[0] ^= 0x80;
                    assert!(verify(&root, &origin, &short(&forged), &proof).is_err(), "n {n} round {round}: a value changed");
                    // a key slipped in beside one of the run
                    let mut k = run[i].0.clone();
                    k[2] ^= 0x01;
                    if !kv.iter().any(|(x, _)| *x == k) && k >= origin {
                        let mut extra = of(&run);
                        extra.push((k, vec![7]));
                        extra.sort();
                        assert!(verify(&root, &origin, &short(&extra), &proof).is_err(), "n {n} round {round}: a key slipped in");
                    }
                }
            }
            assert_eq!(verify(&root, &[0u8; 3], &short(&kv), &[]), Ok(false));
        }
    }

    #[test]
    fn nothing_from_the_origin_on_is_an_answer_only_where_it_is_true() {
        let mut rng = Rng(3);
        let (mut t, kv) = trie(&mut rng, 50);
        let root = t.root();
        // past the last key: nothing, and it is proved
        let mut past = kv[49].0;
        past[31] = past[31].wrapping_add(1);
        assert!(past > kv[49].0, "the test's key did not wrap");
        assert_eq!(verify(&root, &past, &[], &t.prove(&past)), Ok(false));
        // from the middle: an empty answer is a lie, whichever proof comes with it
        let mid = kv[20].0;
        assert!(verify(&root, &mid, &[], &t.prove(&mid)).is_err());
        assert!(verify(&root, &mid, &[], &t.prove(&past)).is_err());
        // an empty trie
        assert_eq!(verify(&EMPTY_ROOT, &[0u8; 32], &[], &[]), Ok(false));
        // keys out of order, a key before the origin, a key with no value, a key of another length
        let (run, proof) = answer(&mut t, &kv, &mid, 5);
        let mut swapped = run.clone();
        swapped.swap(1, 2);
        assert_eq!(verify(&root, &mid, &leaves(&swapped), &proof), Err(Bad::BadLeaves));
        assert_eq!(verify(&root, &run[1].0, &leaves(&run), &proof), Err(Bad::BadLeaves));
        let mut empty = run.clone();
        empty[2].1.clear();
        assert_eq!(verify(&root, &mid, &leaves(&empty), &proof), Err(Bad::BadLeaves));
        assert_eq!(verify(&root, &mid[..31], &leaves(&run), &proof), Err(Bad::BadLeaves));
        // the proof of the origin alone does not carry a run that goes on past it
        assert!(verify(&root, &mid, &leaves(&run), &t.prove(&mid)).is_err());
    }
}
