//! A PART of a trie: what it holds at the keys that are watched, proved against its root, and of all the rest only how
//! the nodes on the ways to those keys are named. A few slots of a contract that has millions, kept without the
//! millions.
//!
//! It goes from one root to another by whatever nodes it is given -- the nodes of proofs, in any order, from anybody.
//! From the new root down, along the ways to the watched keys: a node named by the hash remembered at its place is as
//! it was, and so is everything below it; one named otherwise must be among those given. So the proofs of the few keys
//! that most likely changed show, for every other watched key, either that it did NOT change (its way leaves the
//! proved ones at a hash that did not move), or that this is not known: then the key is OWED -- the caller asks for
//! its proof, and follows again. Nothing held is changed until nothing is owed.
//!
//! A node is taken only where its parent names it by its hash, the first one by the root: whoever gives the nodes can
//! withhold, and can make nothing up. So they may as well be made here: who believes to know what was written makes
//! the nodes that would come of it ([`Part::after`]), and the new root says whether he was right -- of every key at
//! once, with no proof asked for.

use crate::nibbles::{at, starts_with};
use crate::node::{branch, decode, ext, leaf, Link, Node};
use crate::{Bad, EMPTY_ROOT};
use shard_base::keccak::keccak256;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

/// Nodes by their hashes, as they were given.
#[derive(Default)]
pub struct Nodes {
    by_hash: HashMap<[u8; 32], Arc<Vec<u8>>>,
    /// Given already (the same upper nodes come with every proof): not hashed again.
    seen: HashSet<Arc<Vec<u8>>>,
}

impl Nodes {
    pub fn add(&mut self, node: Vec<u8>) {
        if !self.seen.contains(&node) {
            let node = Arc::new(node);
            self.by_hash.insert(keccak256(&node), node.clone());
            self.seen.insert(node);
        }
    }

    pub fn len(&self) -> usize {
        self.by_hash.len()
    }

    /// Those of `other` as well.
    pub fn join(&mut self, other: Nodes) {
        self.by_hash.extend(other.by_hash);
        self.seen.extend(other.seen);
    }

    pub fn is_empty(&self) -> bool {
        self.by_hash.is_empty()
    }

    pub fn hashes(&self) -> impl Iterator<Item = &[u8; 32]> {
        self.by_hash.keys()
    }

    /// The node of this hash, if it was given.
    pub fn get(&self, hash: &[u8; 32]) -> Option<&[u8]> {
        self.by_hash.get(hash).map(|n| n.as_slice())
    }
}

/// Why a part was not brought to a root: what is held stays as it was.
#[derive(Debug, PartialEq, Eq)]
pub enum Cut {
    /// The nodes given do not say what these keys hold there: their proofs are to be asked for. Each group is the
    /// keys below one node that was not given: the proof of any one of them brings that node, and may show that the
    /// others did not move.
    Owed(Vec<Vec<[u8; 32]>>),
    /// A node named by the root's own chain of hashes does not read as one: no trie of such keys has it.
    Bad(Bad),
}

/// A watched key whose value is another than it was: what it held (`None`: it was not watched), what it holds now
/// (empty: nothing).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub key: [u8; 32],
    pub old: Option<Vec<u8>>,
    pub new: Vec<u8>,
}

/// What of a trie is held.
#[derive(Clone)]
pub struct Part {
    root: [u8; 32],
    /// The node at each place (nibbles from the root) on a watched key's way, and its hash.
    known: BTreeMap<Vec<u8>, ([u8; 32], Arc<Vec<u8>>)>,
    /// Every watched key with what the trie holds there (empty: nothing, and that is proved too).
    held: BTreeMap<[u8; 32], Vec<u8>>,
}

impl Default for Part {
    fn default() -> Self {
        Part { root: EMPTY_ROOT, known: BTreeMap::new(), held: BTreeMap::new() }
    }
}

/// A key on its way down, and whether it is new to the part (nothing remembered speaks for it).
type Way = ([u8; 32], bool);

struct Walk<'a> {
    old: &'a BTreeMap<Vec<u8>, ([u8; 32], Arc<Vec<u8>>)>,
    nodes: &'a HashMap<[u8; 32], Arc<Vec<u8>>>,
    /// Places whose node was read, and places found as they were (all below them is too).
    read: Vec<(Vec<u8>, ([u8; 32], Arc<Vec<u8>>))>,
    unmoved: Vec<Vec<u8>>,
    found: Vec<([u8; 32], Vec<u8>)>,
    owed: Vec<Vec<[u8; 32]>>,
}

impl Walk<'_> {
    fn link(&mut self, path: Vec<u8>, link: &Link, keys: &[Way]) -> Result<(), Bad> {
        match link {
            Link::None => self.found.extend(keys.iter().map(|(k, _)| (*k, Vec::new()))),
            Link::Raw(raw) => self.node(path, raw, keys)?,
            Link::Hash(h) => {
                let new: Vec<Way>;
                let mut keys = keys;
                if self.old.get(&path).is_some_and(|(was, _)| was == h) {
                    self.unmoved.push(path.clone());
                    new = keys.iter().copied().filter(|(_, new)| *new).collect();
                    if new.is_empty() {
                        return Ok(());
                    }
                    keys = &new;
                }
                match self.nodes.get(h) {
                    None => self.owed.push(keys.iter().map(|(k, _)| *k).collect()),
                    Some(raw) => {
                        self.read.push((path.clone(), (*h, raw.clone())));
                        self.node(path, raw, keys)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// `keys` in order, all alike down to `path`.
    fn node(&mut self, path: Vec<u8>, raw: &[u8], keys: &[Way]) -> Result<(), Bad> {
        let depth = path.len();
        match decode(raw).ok_or(Bad::BadNode)? {
            Node::Leaf { path: rest, value } => {
                if depth + rest.len() != 64 {
                    return Err(Bad::BadNode);
                }
                self.found.extend(keys.iter().map(|(k, _)| (*k, if starts_with(k, depth, &rest) { value.clone() } else { Vec::new() })));
            }
            Node::Ext { path: run, child } => {
                if depth + run.len() >= 64 {
                    return Err(Bad::BadNode);
                }
                let (on, off): (Vec<Way>, Vec<Way>) = keys.iter().copied().partition(|(k, _)| starts_with(k, depth, &run));
                self.found.extend(off.into_iter().map(|(k, _)| (k, Vec::new())));
                if !on.is_empty() {
                    self.link([&path[..], &run[..]].concat(), &child, &on)?;
                }
            }
            Node::Branch(kids) => {
                if depth >= 64 {
                    return Err(Bad::BadNode);
                }
                let mut rest = keys;
                while let Some((first, _)) = rest.first() {
                    let n = at(first, depth);
                    let (here, after) = rest.split_at(rest.iter().take_while(|(k, _)| at(k, depth) == n).count());
                    let mut below = path.clone();
                    below.push(n);
                    self.link(below, &kids[n as usize], here)?;
                    rest = after;
                }
            }
        }
        Ok(())
    }
}

impl Part {
    /// The root of the trie this is a part of.
    pub fn root(&self) -> [u8; 32] {
        self.root
    }

    /// What the trie holds at a watched key (empty: nothing). `None`: the key is not watched -- not known.
    pub fn get(&self, key: &[u8; 32]) -> Option<&[u8]> {
        self.held.get(key).map(Vec::as_slice)
    }

    /// How many keys are watched.
    pub fn len(&self) -> usize {
        self.held.len()
    }

    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&[u8; 32], &[u8])> {
        self.held.iter().map(|(k, v)| (k, v.as_slice()))
    }

    /// How many places are remembered (each a hash).
    pub fn places(&self) -> usize {
        self.known.len()
    }

    /// The nodes that are remembered: those on the ways to all watched keys, under the root as it is. Whoever holds more of the same trie learns
    /// from them where his is another.
    pub fn shown(&self) -> Nodes {
        Nodes { by_hash: self.known.values().cloned().collect(), seen: HashSet::new() }
    }

    /// No longer watched. (What is remembered of its way stays true, and goes when that way next moves.)
    pub fn forget(&mut self, key: &[u8; 32]) {
        self.held.remove(key);
    }

    /// The nodes the trie has on the ways to `writes` if they are all that changed: held to the root by
    /// [`Part::follow`], as anybody's are. And the keys of `writes` that this cannot be told of: one that is not
    /// watched; one that comes or goes, which moves its neighbours. The proofs of these say the rest: they have the
    /// nodes in common with all other ways, and what is made here has those below, where the ways part.
    pub fn after(&self, writes: &BTreeMap<[u8; 32], Vec<u8>>) -> (Nodes, Vec<[u8; 32]>) {
        let (mut out, mut open) = (Nodes::default(), Vec::new());
        let mut all: Vec<(&[u8; 32], &[u8])> = Vec::new();
        for (k, v) in writes {
            match self.held.get(k) {
                Some(was) if was == v => {}
                Some(was) if !was.is_empty() && !v.is_empty() => all.push((k, v)),
                _ => open.push(*k),
            }
        }
        if !all.is_empty() {
            // (it always can: what is held has all the nodes on its way. If not, they are owed)
            self.rebuilt(&mut Vec::new(), &Link::Hash(self.root), &all, &mut out);
        }
        (out, open)
    }

    /// Whether the nodes `made` (by their hashes: [`Part::after`]'s) and the proofs of `keys` would have been enough to
    /// come here from `was`: every node on the ways held that is another now is one of these, or on the way to a key
    /// of those.
    pub fn enough(&self, was: &Part, made: &HashSet<[u8; 32]>, keys: &[[u8; 32]]) -> bool {
        let same = |place: &Vec<u8>, h: &[u8; 32]| was.known.get(place).is_some_and(|(old, _)| old == h);
        self.known.iter().all(|(place, (h, _))| same(place, h) || made.contains(h) || keys.iter().any(|k| starts_with(k, 0, place)))
    }

    /// The node at `path` with `writes` (all below it, in order) in it, and those under it that change.
    fn rebuilt(&self, path: &mut Vec<u8>, link: &Link, writes: &[(&[u8; 32], &[u8])], out: &mut Nodes) -> Option<Link> {
        let raw: &[u8] = match link {
            Link::None => return None,
            Link::Hash(h) => self.known.get(path).filter(|(was, _)| was == h).map(|(_, raw)| raw.as_slice())?,
            Link::Raw(r) => r,
        };
        let depth = path.len();
        let new = match decode(raw)? {
            Node::Leaf { path: rest, .. } => match writes {
                [(k, v)] if starts_with(*k, depth, &rest) => leaf(&rest, v),
                _ => return None,
            },
            Node::Ext { path: run, child } => {
                path.extend_from_slice(&run);
                let below = self.rebuilt(path, &child, writes, out)?;
                path.truncate(depth);
                ext(&run, &below)
            }
            Node::Branch(mut kids) => {
                let mut rest = writes;
                while let Some((first, _)) = rest.first() {
                    let n = at(*first, depth);
                    let (here, after) = rest.split_at(rest.iter().take_while(|(k, _)| at(*k, depth) == n).count());
                    path.push(n);
                    kids[n as usize] = self.rebuilt(path, &kids[n as usize], here, out)?;
                    path.pop();
                    rest = after;
                }
                branch(&kids)
            }
        };
        if new.len() >= 32 || depth == 0 {
            out.add(new.clone());
        }
        Some(Link::of(new))
    }

    /// Brings the part to the trie under `root`, and takes the keys of `more` into it. Every key's value after is
    /// proved by `nodes` -- or by what was held, where the hashes show that nothing on its way moved. Says what
    /// changed; or, when that cannot be told of some key, changes nothing and says which ([`Cut::Owed`]).
    pub fn follow(&mut self, root: [u8; 32], more: &[[u8; 32]], nodes: &Nodes) -> Result<Vec<Change>, Cut> {
        let mut keys: BTreeMap<[u8; 32], bool> = self.held.keys().map(|k| (*k, false)).collect();
        for k in more {
            keys.entry(*k).or_insert(true);
        }
        let keys: Vec<Way> = keys.into_iter().collect();
        let new_keys = keys.iter().any(|(_, new)| *new);
        if root == self.root && !new_keys {
            return Ok(Vec::new());
        }
        let mut w = Walk { old: &self.known, nodes: &nodes.by_hash, read: Vec::new(), unmoved: Vec::new(), found: Vec::new(), owed: Vec::new() };
        let top = if root == EMPTY_ROOT { Link::None } else { Link::Hash(root) };
        if !keys.is_empty() {
            w.link(Vec::new(), &top, &keys).map_err(Cut::Bad)?;
        }
        if !w.owed.is_empty() {
            return Err(Cut::Owed(w.owed));
        }
        let Walk { read, mut unmoved, found, .. } = w;
        // what stays remembered: the places at or under one found unmoved. The rest was of a trie that is no more
        unmoved.sort();
        unmoved.dedup_by(|b, a| b.starts_with(a));
        self.known.retain(|place, _| {
            let i = unmoved.partition_point(|u| u.as_slice() <= place.as_slice());
            i > 0 && place.starts_with(unmoved[i - 1].as_slice())
        });
        self.known.extend(read);
        self.root = root;
        let mut changes = Vec::new();
        for (key, new) in found {
            let old = self.held.insert(key, new.clone());
            if old.as_ref() != Some(&new) {
                changes.push(Change { key, old, new });
            }
        }
        Ok(changes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Rng;
    use crate::Trie;

    fn proofs(t: &mut Trie, keys: &[[u8; 32]]) -> Nodes {
        let mut n = Nodes::default();
        for k in keys {
            t.prove(k).into_iter().for_each(|x| n.add(x));
        }
        n
    }

    fn truth(t: &Trie, k: &[u8; 32]) -> Vec<u8> {
        t.get(k).map(|v| v.to_vec()).unwrap_or_default()
    }

    /// The whole of it, against a trie that is known: the proofs of a guess at what changed, then of what is owed; at
    /// every block every watched key holds what the trie holds, and the changes said are the changes made.
    #[test]
    fn a_part_follows_its_trie_by_a_guess_and_what_the_guess_leaves_owed() {
        for size in [3usize, 40, 3000] {
            let (mut rng, mut t, mut all) = (Rng(41 + size as u64), Trie::new(), Vec::new());
            for _ in 0..size {
                let k = rng.key();
                t.insert(&k, &rng.value());
                all.push(k);
            }
            // watched: some the trie has, some it has not
            let mut watched: Vec<[u8; 32]> = all.iter().step_by(1 + size / 60).copied().collect();
            watched.extend((0..6).map(|_| rng.key()));
            let mut p = Part::default();
            let first = proofs(&mut t, &watched);
            let said = p.follow(t.root(), &watched, &first).unwrap();
            assert_eq!((said.len(), p.len(), p.root()), (watched.len(), watched.len(), t.root()));
            assert!(said.iter().all(|c| c.old.is_none() && c.new == truth(&t, &c.key)));
            let (mut rounds_owed, mut quiet) = (0, 0);
            for round in 0..120 {
                let before: Vec<Vec<u8>> = watched.iter().map(|k| truth(&t, k)).collect();
                // a block: a watched key or two change, go or come; others all over the trie do as well
                let mut touched = Vec::new();
                for _ in 0..rng.below(3) {
                    let k = watched[rng.below(watched.len())];
                    if rng.below(4) == 0 {
                        t.remove(&k);
                    } else {
                        t.insert(&k, &rng.value());
                    }
                    touched.push(k);
                }
                for _ in 0..rng.below(8) {
                    let k = all[rng.below(all.len())];
                    if !watched.contains(&k) {
                        if rng.below(3) == 0 { t.remove(&k); } else { t.insert(&k, &rng.value()); }
                    }
                    if rng.below(2) == 0 {
                        let k = rng.key();
                        t.insert(&k, &rng.value());
                        all.push(k);
                    }
                }
                let root = t.root();
                // the guess: right, half right, or wrong
                let guess: Vec<[u8; 32]> = match round % 3 { 0 => touched.clone(), 1 => touched.iter().take(1).copied().collect(), _ => vec![watched[rng.below(watched.len())]] };
                let mut nodes = proofs(&mut t, &guess);
                let (held, places) = (p.held.clone(), p.known.clone());
                let said = match p.follow(root, &[], &nodes) {
                    Ok(s) => s,
                    Err(Cut::Owed(groups)) => {
                        rounds_owed += 1;
                        let keys = groups.concat();
                        // one key of each group: its node is there, and fewer are owed than were
                        let mut some = Nodes::default();
                        guess.iter().chain(groups.iter().map(|g| &g[0])).for_each(|k| t.prove(k).into_iter().for_each(|x| some.add(x)));
                        match p.clone().follow(root, &[], &some) {
                            Ok(_) => {}
                            Err(Cut::Owed(less)) => assert!(less.concat().len() < keys.len() && less.concat().iter().all(|k| keys.contains(k))),
                            Err(e) => panic!("{e:?}"),
                        }
                        assert!(p.held == held && p.known == places, "what is owed changes nothing");
                        // nobody is owed who was proved, and once what is owed is proved nothing is
                        assert!(keys.iter().all(|k| watched.contains(k) && !guess.contains(k)));
                        for k in &keys {
                            t.prove(k).into_iter().for_each(|x| nodes.add(x));
                        }
                        p.follow(root, &[], &nodes).expect("nothing is owed after its proofs")
                    }
                    Err(e) => panic!("{e:?}"),
                };
                quiet += said.is_empty() as u32;
                for (k, was) in watched.iter().zip(&before) {
                    assert_eq!(p.get(k), Some(&truth(&t, k)[..]), "size {size}, round {round}");
                    let c = said.iter().find(|c| c.key == *k);
                    assert_eq!(c.is_some(), *was != truth(&t, k), "a change said is a change made");
                    assert!(c.is_none_or(|c| c.old.as_ref() == Some(was)));
                }
                assert_eq!(p.root(), root);
                // what is remembered is the trie's own, place by place
                for (place, (h, raw)) in &p.known {
                    assert_eq!(t.link_at(place), Link::Hash(*h), "a remembered place");
                    assert_eq!(keccak256(raw), *h);
                }
            }
            assert!(size < 3000 || (rounds_owed > 10 && quiet > 10), "{rounds_owed} rounds owed, {quiet} quiet");
        }
    }

    /// Who knows what was written needs no proof: the nodes made of it hash to the new root -- if that was all, and
    /// told right.
    #[test]
    fn what_is_known_to_be_written_is_proved_by_the_root_alone() {
        for size in [1usize, 2, 17, 2000] {
            let (mut rng, mut t) = (Rng(77 + size as u64), Trie::new());
            let all: Vec<[u8; 32]> = (0..size).map(|_| rng.key()).collect();
            all.iter().for_each(|k| {
                t.insert(k, &rng.value());
            });
            let (watched, nobody) = (&all[..size.div_ceil(2).min(60)], rng.key());
            let mut p = Part::default();
            let keys: Vec<[u8; 32]> = watched.iter().copied().chain([nobody]).collect();
            let n = proofs(&mut t, &keys);
            p.follow(t.root(), &keys, &n).unwrap();
            for round in 0..60 {
                let mut writes: BTreeMap<[u8; 32], Vec<u8>> = BTreeMap::new();
                for _ in 0..1 + rng.below(5) {
                    writes.insert(watched[rng.below(watched.len())], [&[1 + rng.below(100) as u8, round][..], &rng.value()].concat());
                }
                // (said too: a key that holds already what is written)
                let same = watched[rng.below(watched.len())];
                writes.entry(same).or_insert_with(|| truth(&t, &same));
                writes.iter().for_each(|(k, v)| {
                    t.insert(k, v);
                });
                let (nodes, open) = p.after(&writes);
                assert!(open.is_empty());
                // one value told wrongly, one not told: nothing is taken
                let (k, v) = writes.iter().find(|(k, v)| p.get(*k) != Some(&v[..])).unwrap();
                let mut wrong = writes.clone();
                wrong.insert(*k, [&v[..], &[1]].concat());
                assert!(matches!(p.clone().follow(t.root(), &[], &p.after(&wrong).0), Err(Cut::Owed(_))));
                wrong.remove(k);
                assert!(matches!(p.clone().follow(t.root(), &[], &p.after(&wrong).0), Err(Cut::Owed(_))));
                let changed = writes.iter().filter(|(k, v)| p.get(*k) != Some(&v[..])).count();
                let (was, made) = (p.clone(), nodes.hashes().copied().collect());
                assert_eq!(p.follow(t.root(), &[], &nodes).unwrap().len(), changed, "size {size}, round {round}");
                assert!(keys.iter().all(|k| p.get(k) == Some(&truth(&t, k)[..])));
                assert!(p.enough(&was, &made, &[]) && !p.enough(&was, &HashSet::new(), &[]));
                // and it can be done again from there: what was made here is remembered as what was given is
                p.known.iter().for_each(|(place, (h, _))| assert_eq!(t.link_at(place), Link::Hash(*h)));
            }
            let open = |k: [u8; 32], v: &[u8]| {
                let (nodes, open) = p.after(&[(k, v.to_vec())].into());
                assert!(nodes.is_empty());
                open
            };
            let other = rng.key();
            assert_eq!(open(other, b"x"), [other], "a key not watched");
            assert_eq!((open(nobody, b"x"), open(watched[0], b"")), (vec![nobody], vec![watched[0]]), "one that comes, one that goes");
            assert_eq!((open(nobody, b""), p.after(&BTreeMap::new()).1), (vec![], vec![]));
        }
    }

    /// Where keys are written that are not watched, or come, or go, their proofs and what is made here are enough
    /// together, but for a neighbour moved by one that came or went.
    #[test]
    fn what_cannot_be_told_is_proved_and_the_rest_is_told_beside_it() {
        let (mut rng, mut t) = (Rng(5), Trie::new());
        let all: Vec<[u8; 32]> = (0..1500).map(|_| rng.key()).collect();
        all.iter().for_each(|k| {
            t.insert(k, &rng.value());
        });
        // watched: some that are there, some that are not yet
        let keys: Vec<[u8; 32]> = all[..80].iter().copied().chain((0..40).map(|_| rng.key())).collect();
        let mut p = Part::default();
        let n = proofs(&mut t, &keys);
        p.follow(t.root(), &keys, &n).unwrap();
        let (mut once, mut proved) = (0, 0);
        for round in 0..400 {
            let mut writes: BTreeMap<[u8; 32], Vec<u8>> = BTreeMap::new();
            for _ in 0..1 + rng.below(6) {
                writes.insert(keys[rng.below(keys.len())], if rng.below(6) == 0 { Vec::new() } else { rng.value() });
            }
            for _ in 0..rng.below(4) {
                writes.insert(all[80 + rng.below(all.len() - 80)], rng.value());
            }
            for (k, v) in &writes {
                if v.is_empty() {
                    t.remove(k);
                } else {
                    t.insert(k, v);
                }
            }
            let (mut nodes, open) = p.after(&writes);
            let (was, made) = (p.clone(), nodes.hashes().copied().collect());
            nodes.join(proofs(&mut t, &open));
            proved += open.len();
            let mut rounds = 0;
            while let Err(cut) = p.follow(t.root(), &[], &nodes) {
                let Cut::Owed(groups) = cut else { panic!("{cut:?}") };
                nodes.join(proofs(&mut t, &groups.iter().map(|g| g[0]).collect::<Vec<_>>()));
                rounds += 1;
                assert!(rounds < 5, "round {round}");
            }
            once += (rounds == 0) as u32;
            // (and that is told afterwards of any keys: without the proofs it would not have been)
            assert_eq!(p.enough(&was, &made, &open), rounds == 0, "round {round}");
            assert!(open.is_empty() || !p.enough(&was, &made, &[]), "round {round}");
            assert!(keys.iter().all(|k| p.get(k) == Some(&truth(&t, k)[..])), "round {round}");
            assert_eq!(p.len(), keys.len(), "what was proved on the way is not watched");
        }
        assert!(once > 360 && proved > 400, "{once} of 400 at once, {proved} proofs");
    }

    #[test]
    fn keys_are_taken_in_at_the_root_held_or_with_the_next_and_forgotten() {
        let (mut rng, mut t) = (Rng(5), Trie::new());
        let all: Vec<[u8; 32]> = (0..500).map(|_| rng.key()).collect();
        for k in &all {
            t.insert(k, &rng.value());
        }
        let mut p = Part::default();
        let n = proofs(&mut t, &all[..5]);
        p.follow(t.root(), &all[..5], &n).unwrap();
        // at the root held: without its proof a new key is owed, and only it
        assert_eq!(p.follow(t.root(), &all[7..8], &Nodes::default()), Err(Cut::Owed(vec![vec![all[7]]])));
        let n = proofs(&mut t, &all[7..8]);
        assert_eq!(p.follow(t.root(), &all[7..8], &n).unwrap(), vec![Change { key: all[7], old: None, new: truth(&t, &all[7]) }]);
        assert_eq!(p.len(), 6);
        // with the next root: the new key's proof alone; what did not move needs none
        t.insert(&all[300], b"moved");
        let n = proofs(&mut t, &[all[9], all[300]]);
        let said = p.follow(t.root(), &all[9..10], &n).unwrap();
        assert_eq!(said, vec![Change { key: all[9], old: None, new: truth(&t, &all[9]) }]);
        for k in all[..5].iter().chain([&all[7], &all[9]]) {
            assert_eq!(p.get(k), Some(&truth(&t, k)[..]));
        }
        // forgotten: not known any more, never "nothing"
        p.forget(&all[7]);
        assert_eq!((p.get(&all[7]), p.len()), (None, 6));
        // a trie emptied: everything watched holds nothing, and that is proved by the root alone
        let said = p.follow(EMPTY_ROOT, &[], &Nodes::default()).unwrap();
        assert!(said.len() == 6 && said.iter().all(|c| c.new.is_empty()) && p.places() == 0);
    }

    /// Whoever gives the nodes can withhold them and can make nothing up.
    #[test]
    fn a_node_changed_or_withheld_leaves_its_keys_owed() {
        let (mut rng, mut t) = (Rng(99), Trie::new());
        let all: Vec<[u8; 32]> = (0..800).map(|_| rng.key()).collect();
        for k in &all {
            t.insert(k, &rng.value());
        }
        let watched = &all[..50];
        let mut p = Part::default();
        let n = proofs(&mut t, watched);
        p.follow(t.root(), watched, &n).unwrap();
        for i in 0..40 {
            let k = watched[i];
            let mut new = rng.value();
            new[0] ^= 1;
            t.insert(&k, &new);
            let (root, proof, held) = (t.root(), t.prove(&k), p.held.clone());
            for cut in 0..proof.len() {
                // its node at `cut` left out, or changed in one place
                for forge in [false, true] {
                    let mut n = Nodes::default();
                    for (j, x) in proof.iter().enumerate() {
                        let mut x = x.clone();
                        if j == cut {
                            if !forge { continue; }
                            let m = x.len() - 1 - rng.below(8);
                            x[m] ^= 1 << rng.below(8);
                        }
                        n.add(x);
                    }
                    let Err(Cut::Owed(owed)) = p.follow(root, &[], &n) else { panic!("a cut proof was taken") };
                    assert!(owed.concat().contains(&k) && p.held == held);
                }
            }
            // an older proof of the same key, honest once: it speaks of another root
            let mut old = Trie::from_sorted(p.held.iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| (Box::from(&k[..]), Box::from(&v[..]))).collect()).unwrap();
            assert!(matches!(p.follow(root, &[], &proofs(&mut old, &[k])), Err(Cut::Owed(_))));
            let n = proofs(&mut t, &[k]);
            p.follow(root, &[], &n).unwrap();
            assert_eq!(p.get(&k), Some(&truth(&t, &k)[..]));
        }
    }
}
