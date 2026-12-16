//! A whole trie in memory: a watched contract's storage, every slot of it.
//!
//! It is changed a key at a time and keeps the shape the keys alone decide (a branch with one child left folds into
//! its child, runs of nibbles join), so its root is the root any node computes for the same keys. Every node
//! remembers how its parent names it; a change forgets the names on the way from the key to the root and nothing
//! else, so the root after a block costs a few hashes a changed slot.
//!
//! Nodes live in one vector and name each other by index (0: no node).

use crate::nibbles::{at, common, span, starts_with, tail};
use crate::node::{branch, ext, leaf, root_of, Link};
use crate::EMPTY_ROOT;

enum Kind {
    Free,
    /// The whole key: which of its nibbles the leaf itself holds follows from where it stands.
    Leaf { key: Box<[u8]>, value: Box<[u8]> },
    Ext { path: Vec<u8>, child: u32 },
    Branch { kids: [u32; 16] },
}

struct Slot {
    kind: Kind,
    /// How the parent names this node; `None` after a change below it (or of where it stands).
    link: Option<Link>,
}

pub struct Trie {
    slots: Vec<Slot>,
    free: Vec<u32>,
    root: u32,
    len: usize,
}

impl Default for Trie {
    fn default() -> Self {
        Self::new()
    }
}

impl Trie {
    pub fn new() -> Trie {
        Trie { slots: vec![Slot { kind: Kind::Free, link: None }], free: Vec::new(), root: 0, len: 0 }
    }

    /// How many keys it holds.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// How many nodes it is made of.
    pub fn nodes(&self) -> usize {
        self.slots.len() - 1 - self.free.len()
    }

    fn alloc(&mut self, kind: Kind) -> u32 {
        let slot = Slot { kind, link: None };
        match self.free.pop() {
            Some(i) => {
                self.slots[i as usize] = slot;
                i
            }
            None => {
                self.slots.push(slot);
                (self.slots.len() - 1) as u32
            }
        }
    }

    fn release(&mut self, i: u32) {
        self.slots[i as usize] = Slot { kind: Kind::Free, link: None };
        self.free.push(i);
    }

    fn set(&mut self, i: u32, kind: Kind) {
        self.slots[i as usize] = Slot { kind, link: None };
    }

    pub fn get(&self, key: &[u8]) -> Option<&[u8]> {
        let (mut node, mut depth) = (self.root, 0);
        loop {
            match &self.slots[node as usize].kind {
                Kind::Free => return None,
                Kind::Leaf { key: k, value } => return (&**k == key).then_some(&**value),
                Kind::Ext { path, child } => {
                    if !starts_with(key, depth, path) {
                        return None;
                    }
                    depth += path.len();
                    node = *child;
                }
                Kind::Branch { kids } => {
                    if depth >= key.len() * 2 {
                        return None;
                    }
                    node = kids[at(key, depth) as usize];
                    depth += 1;
                }
            }
        }
    }

    /// Sets what the trie holds at `key` (a value is never empty: a key without one is removed). Returns whether
    /// anything changed.
    pub fn insert(&mut self, key: &[u8], value: &[u8]) -> bool {
        assert!(!value.is_empty(), "a trie holds no empty value");
        let (root, changed) = self.put(self.root, key, 0, value);
        self.root = root;
        changed
    }

    fn new_leaf(&mut self, key: &[u8], value: &[u8]) -> u32 {
        self.len += 1;
        self.alloc(Kind::Leaf { key: key.into(), value: value.into() })
    }

    /// `key` set below `node` (which stands `depth` nibbles down): the node that stands there now.
    fn put(&mut self, node: u32, key: &[u8], depth: usize, value: &[u8]) -> (u32, bool) {
        if node == 0 {
            return (self.new_leaf(key, value), true);
        }
        match std::mem::replace(&mut self.slots[node as usize].kind, Kind::Free) {
            Kind::Free => unreachable!("a freed node is named by nobody"),
            Kind::Leaf { key: k, value: v } => {
                if &*k == key {
                    let changed = &*v != value;
                    let v = if changed { value.into() } else { v };
                    self.slots[node as usize].kind = Kind::Leaf { key: k, value: v };
                    if changed {
                        self.slots[node as usize].link = None;
                    }
                    return (node, changed);
                }
                assert_eq!(k.len(), key.len(), "the keys of one trie have one length");
                // the two part after `c` more nibbles: a branch there, and a run of nibbles down to it
                let c = common(&k, key, depth);
                let (mut kids, old) = ([0u32; 16], at(&k, depth + c));
                self.set(node, Kind::Leaf { key: k, value: v }); // it stands deeper now: its name is another
                kids[old as usize] = node;
                kids[at(key, depth + c) as usize] = self.new_leaf(key, value);
                let fork = self.alloc(Kind::Branch { kids });
                let top = if c == 0 { fork } else { self.alloc(Kind::Ext { path: span(key, depth, depth + c), child: fork }) };
                (top, true)
            }
            Kind::Ext { path, child } => {
                let c = (0..path.len()).take_while(|j| at(key, depth + j) == path[*j]).count();
                if c == path.len() {
                    let (below, changed) = self.put(child, key, depth + c, value);
                    self.slots[node as usize].kind = Kind::Ext { path, child: below };
                    if changed {
                        self.slots[node as usize].link = None;
                    }
                    return (node, changed);
                }
                // the key leaves the run after `c` nibbles: a branch there, the run's rest on one side, the key on the other
                let rest = if c + 1 == path.len() { child } else { self.alloc(Kind::Ext { path: path[c + 1..].to_vec(), child }) };
                let mut kids = [0u32; 16];
                kids[path[c] as usize] = rest;
                kids[at(key, depth + c) as usize] = self.new_leaf(key, value);
                let fork = self.alloc(Kind::Branch { kids });
                if c == 0 {
                    self.release(node);
                    (fork, true)
                } else {
                    self.set(node, Kind::Ext { path: path[..c].to_vec(), child: fork });
                    (node, true)
                }
            }
            Kind::Branch { mut kids } => {
                let n = at(key, depth) as usize;
                let (below, changed) = self.put(kids[n], key, depth + 1, value);
                kids[n] = below;
                self.slots[node as usize].kind = Kind::Branch { kids };
                if changed {
                    self.slots[node as usize].link = None;
                }
                (node, changed)
            }
        }
    }

    /// Removes `key`. Returns whether the trie held it.
    pub fn remove(&mut self, key: &[u8]) -> bool {
        let (root, changed) = self.cut(self.root, key, 0);
        self.root = root;
        changed
    }

    /// `key` removed below `node`: the node that stands there now (0: none).
    fn cut(&mut self, node: u32, key: &[u8], depth: usize) -> (u32, bool) {
        if node == 0 {
            return (0, false);
        }
        match std::mem::replace(&mut self.slots[node as usize].kind, Kind::Free) {
            Kind::Free => unreachable!("a freed node is named by nobody"),
            Kind::Leaf { key: k, value } => {
                if &*k == key {
                    self.release(node);
                    self.len -= 1;
                    (0, true)
                } else {
                    self.slots[node as usize].kind = Kind::Leaf { key: k, value };
                    (node, false)
                }
            }
            Kind::Ext { mut path, child } => {
                let (below, changed) = if starts_with(key, depth, &path) { self.cut(child, key, depth + path.len()) } else { (child, false) };
                if !changed {
                    self.slots[node as usize].kind = Kind::Ext { path, child };
                    return (node, false);
                }
                if below == 0 {
                    self.release(node);
                    return (0, true);
                }
                // what is left below: a branch still, or -- the branch gone -- the one node it had left
                match std::mem::replace(&mut self.slots[below as usize].kind, Kind::Free) {
                    Kind::Free => unreachable!("a freed node is named by nobody"),
                    Kind::Leaf { key, value } => {
                        self.set(below, Kind::Leaf { key, value }); // it moves up to where the run began
                        self.release(node);
                        (below, true)
                    }
                    Kind::Ext { path: more, child: far } => {
                        path.extend_from_slice(&more);
                        self.release(below);
                        self.set(node, Kind::Ext { path, child: far });
                        (node, true)
                    }
                    b @ Kind::Branch { .. } => {
                        self.slots[below as usize].kind = b;
                        self.set(node, Kind::Ext { path, child: below });
                        (node, true)
                    }
                }
            }
            Kind::Branch { mut kids } => {
                if depth >= key.len() * 2 {
                    self.slots[node as usize].kind = Kind::Branch { kids };
                    return (node, false);
                }
                let n = at(key, depth) as usize;
                let (below, changed) = self.cut(kids[n], key, depth + 1);
                if !changed {
                    self.slots[node as usize].kind = Kind::Branch { kids };
                    return (node, false);
                }
                kids[n] = below;
                let (mut left, mut m) = (0, 0);
                for (j, k) in kids.iter().enumerate() {
                    if *k != 0 {
                        left += 1;
                        m = j;
                    }
                }
                if left >= 2 {
                    self.set(node, Kind::Branch { kids });
                    return (node, true);
                }
                if left == 0 {
                    self.release(node);
                    return (0, true);
                }
                // one child left: no branch -- the child moves up, its nibble going before it
                let only = kids[m];
                match std::mem::replace(&mut self.slots[only as usize].kind, Kind::Free) {
                    Kind::Free => unreachable!("a freed node is named by nobody"),
                    Kind::Leaf { key, value } => {
                        self.set(only, Kind::Leaf { key, value });
                        self.release(node);
                        (only, true)
                    }
                    Kind::Ext { mut path, child } => {
                        path.insert(0, m as u8);
                        self.set(only, Kind::Ext { path, child });
                        self.release(node);
                        (only, true)
                    }
                    b @ Kind::Branch { .. } => {
                        self.slots[only as usize].kind = b;
                        self.set(node, Kind::Ext { path: vec![m as u8], child: only });
                        (node, true)
                    }
                }
            }
        }
    }

    /// The RLP of `node`, which stands `depth` nibbles down.
    fn encode(&mut self, node: u32, depth: usize) -> Vec<u8> {
        match &self.slots[node as usize].kind {
            Kind::Free => unreachable!("a freed node is named by nobody"),
            Kind::Leaf { key, value } => leaf(&tail(key, depth), value),
            Kind::Ext { path, child } => {
                let (path, child) = (path.clone(), *child);
                let below = self.link(child, depth + path.len());
                ext(&path, &below)
            }
            Kind::Branch { kids } => {
                let (kids, mut links): ([u32; 16], [Link; 16]) = (*kids, Default::default());
                for (n, k) in kids.iter().enumerate() {
                    if *k != 0 {
                        links[n] = self.link(*k, depth + 1);
                    }
                }
                branch(&links)
            }
        }
    }

    fn link(&mut self, node: u32, depth: usize) -> Link {
        if let Some(l) = &self.slots[node as usize].link {
            return l.clone();
        }
        let l = Link::of(self.encode(node, depth));
        self.slots[node as usize].link = Some(l.clone());
        l
    }

    /// The root: what a chain's header (the state root) or an account (its storage root) commits to.
    pub fn root(&mut self) -> [u8; 32] {
        if self.root == 0 {
            return EMPTY_ROOT;
        }
        let l = self.link(self.root, 0);
        root_of(&l)
    }

    /// The nodes from the root down to `key`, or to where the way to it ends: the proof of what the trie holds there
    /// ([`crate::proof::get`] reads it). A node its parent holds whole is not given apart.
    pub fn prove(&mut self, key: &[u8]) -> Vec<Vec<u8>> {
        let (mut out, mut node, mut depth) = (Vec::new(), self.root, 0);
        while node != 0 {
            let rlp = self.encode(node, depth);
            if depth == 0 || rlp.len() >= 32 {
                out.push(rlp);
            }
            match &self.slots[node as usize].kind {
                Kind::Free | Kind::Leaf { .. } => break,
                Kind::Ext { path, child } => {
                    if !starts_with(key, depth, path) {
                        break;
                    }
                    depth += path.len();
                    node = *child;
                }
                Kind::Branch { kids } => {
                    if depth >= key.len() * 2 {
                        break;
                    }
                    node = kids[at(key, depth) as usize];
                    depth += 1;
                }
            }
        }
        out
    }

    /// The node that covers every key beginning with `prefix` (nibbles), and how deep it stands: the node at the
    /// prefix, or the leaf or run that passes through it. 0: no key begins so.
    fn covering(&self, prefix: &[u8]) -> (u32, usize) {
        let (mut node, mut depth) = (self.root, 0);
        while node != 0 && depth < prefix.len() {
            match &self.slots[node as usize].kind {
                Kind::Free => return (0, depth),
                Kind::Leaf { key, .. } => return (if starts_with(key, 0, prefix) { node } else { 0 }, depth),
                Kind::Ext { path, child } => {
                    let n = path.len().min(prefix.len() - depth);
                    if path[..n] != prefix[depth..depth + n] {
                        return (0, depth);
                    }
                    // (a run that reaches past the prefix: everything below it begins with the prefix)
                    depth += path.len();
                    node = *child;
                }
                Kind::Branch { kids } => {
                    node = kids[prefix[depth] as usize];
                    depth += 1;
                }
            }
        }
        (node, depth)
    }

    /// How the node standing exactly at `path` (nibbles from the root) is named. `Link::None`: no node stands there
    /// -- nothing begins so, or a leaf or a run of nibbles passes through.
    pub fn link_at(&mut self, path: &[u8]) -> Link {
        match self.covering(path) {
            (0, _) => Link::None,
            (node, depth) if depth == path.len() => self.link(node, depth),
            _ => Link::None,
        }
    }

    /// The RLP of the node standing exactly at `path` (nibbles from the root), if one stands there: what a peer that
    /// asks for a trie node by its place is given.
    pub fn node_at(&mut self, path: &[u8]) -> Option<Vec<u8>> {
        match self.covering(path) {
            (0, _) => None,
            (node, depth) if depth == path.len() => Some(self.encode(node, depth)),
            _ => None,
        }
    }

    /// [`Trie::link_at`] for one who may not change the trie (a reader beside a writer's lock): names remembered are
    /// used, one not remembered is worked out and not kept. After [`Trie::root`] every name is remembered.
    pub fn link_at_ro(&self, path: &[u8]) -> Link {
        match self.covering(path) {
            (0, _) => Link::None,
            (node, depth) if depth == path.len() => self.link_ro(node, depth),
            _ => Link::None,
        }
    }

    fn link_ro(&self, node: u32, depth: usize) -> Link {
        if let Some(l) = &self.slots[node as usize].link {
            return l.clone();
        }
        Link::of(self.encode_ro(node, depth))
    }

    fn encode_ro(&self, node: u32, depth: usize) -> Vec<u8> {
        match &self.slots[node as usize].kind {
            Kind::Free => unreachable!("a freed node is named by nobody"),
            Kind::Leaf { key, value } => leaf(&tail(key, depth), value),
            Kind::Ext { path, child } => ext(path, &self.link_ro(*child, depth + path.len())),
            Kind::Branch { kids } => {
                let mut links: [Link; 16] = Default::default();
                for (n, k) in kids.iter().enumerate() {
                    if *k != 0 {
                        links[n] = self.link_ro(*k, depth + 1);
                    }
                }
                branch(&links)
            }
        }
    }

    /// The proof of what the trie holds at `key`, as [`Trie::prove`] gives it, by one who may not change the trie.
    pub fn prove_ro(&self, key: &[u8]) -> Vec<Vec<u8>> {
        let (mut out, mut node, mut depth) = (Vec::new(), self.root, 0);
        while node != 0 {
            let rlp = self.encode_ro(node, depth);
            if depth == 0 || rlp.len() >= 32 {
                out.push(rlp);
            }
            match &self.slots[node as usize].kind {
                Kind::Free | Kind::Leaf { .. } => break,
                Kind::Ext { path, child } => {
                    if !starts_with(key, depth, path) {
                        break;
                    }
                    depth += path.len();
                    node = *child;
                }
                Kind::Branch { kids } => {
                    if depth >= key.len() * 2 {
                        break;
                    }
                    node = kids[at(key, depth) as usize];
                    depth += 1;
                }
            }
        }
        out
    }

    /// The keys that begin with `prefix` (nibbles), in order.
    pub fn keys_under(&self, prefix: &[u8]) -> Vec<Box<[u8]>> {
        let (mut out, (node, _)) = (Vec::new(), self.covering(prefix));
        self.walk(node, &mut |k, _| out.push(k.into()));
        out
    }

    fn walk(&self, node: u32, each: &mut dyn FnMut(&[u8], &[u8])) {
        match &self.slots[node as usize].kind {
            Kind::Free => {}
            Kind::Leaf { key, value } => each(key, value),
            Kind::Ext { child, .. } => self.walk(*child, each),
            Kind::Branch { kids } => {
                for k in kids {
                    if *k != 0 {
                        self.walk(*k, each);
                    }
                }
            }
        }
    }

    /// Every key with its value, in the order of the keys.
    pub fn each(&self, each: &mut dyn FnMut(&[u8], &[u8])) {
        self.walk(self.root, each)
    }

    /// Removes every key that begins with `prefix` (nibbles) except those that also begin with `keep`. Returns the
    /// keys that went.
    pub fn remove_under(&mut self, prefix: &[u8], keep: Option<&[u8]>) -> Vec<Box<[u8]>> {
        let gone: Vec<Box<[u8]>> = self.keys_under(prefix).into_iter().filter(|k| !keep.is_some_and(|q| starts_with(k, 0, q))).collect();
        for k in &gone {
            self.remove(k);
        }
        gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::{subtree, Leaf};
    use crate::testing::{unhex, Rng};
    use std::collections::BTreeMap;

    /// The root the keys alone decide: built from them in order, by the code that builds no trie.
    fn canonical(model: &BTreeMap<Vec<u8>, Vec<u8>>) -> [u8; 32] {
        let leaves: Vec<Leaf> = model.iter().map(|(k, v)| Leaf { key: k, value: v }).collect();
        root_of(&subtree(&leaves, 0))
    }

    #[test]
    fn its_root_is_the_root_of_its_keys_whatever_was_done_to_it() {
        for (seed, n, check_every) in [(1u64, 60usize, 1usize), (2, 3_000, 97), (3, 400, 7)] {
            let (mut rng, mut t, mut model) = (Rng(seed), Trie::new(), BTreeMap::new());
            assert_eq!(t.root(), EMPTY_ROOT);
            // keys that share long beginnings too: runs of nibbles are made, split and joined
            let key = |rng: &mut Rng, model: &BTreeMap<Vec<u8>, Vec<u8>>| -> Vec<u8> {
                let mut k = rng.key();
                if rng.below(3) == 0 && !model.is_empty() {
                    let other: &Vec<u8> = model.keys().nth(rng.below(model.len())).unwrap();
                    let share = rng.below(32);
                    k[..share].copy_from_slice(&other[..share]);
                    if rng.below(2) == 0 {
                        k[share] = (other[share] & 0xf0) | (k[share] & 0x0f); // and half a byte more
                    }
                }
                k.to_vec()
            };
            for step in 0..n {
                match rng.below(10) {
                    // a new key, or (rarely) one it has, with another value or the same
                    0..=5 => {
                        let (k, v) = (key(&mut rng, &model), rng.value());
                        assert_eq!(t.insert(&k, &v), model.insert(k, v.clone()) != Some(v));
                    }
                    6 if !model.is_empty() => {
                        let k = model.keys().nth(rng.below(model.len())).unwrap().clone();
                        let v = if rng.below(2) == 0 { model[&k].clone() } else { rng.value() };
                        assert_eq!(t.insert(&k, &v), model.insert(k, v.clone()) != Some(v));
                    }
                    7..=8 if !model.is_empty() => {
                        let k = model.keys().nth(rng.below(model.len())).unwrap().clone();
                        model.remove(&k);
                        assert!(t.remove(&k));
                        assert_eq!(t.get(&k), None);
                    }
                    _ => assert!(!t.remove(&key(&mut rng, &model)), "a key it never held"),
                }
                assert_eq!(t.len(), model.len());
                if step % check_every == 0 {
                    assert_eq!(t.root(), canonical(&model), "seed {seed} step {step}");
                }
            }
            assert_eq!(t.root(), canonical(&model));
            for (k, v) in &model {
                assert_eq!(t.get(k), Some(&v[..]));
            }
            let mut seen = Vec::new();
            t.each(&mut |k, v| seen.push((k.to_vec(), v.to_vec())));
            assert_eq!(seen, model.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>(), "in the order of the keys");
            // taken apart to nothing: no node is left, and its root is the empty one
            for k in model.keys() {
                assert!(t.remove(k));
            }
            assert_eq!((t.len(), t.nodes(), t.root()), (0, 0, EMPTY_ROOT));
        }
    }

    #[test]
    fn keys_of_two_bytes_as_the_test_suite_has_them() {
        let mut t = Trie::new();
        t.insert(&unhex("0045"), &unhex("0123456789"));
        t.insert(&unhex("4500"), &unhex("9876543210"));
        assert_eq!(t.root().to_vec(), unhex("285505fcabe84badc8aa310e2aae17eddc7d120aabec8a476902c8184b3a3503"));
    }

    #[test]
    fn what_stands_at_a_path_and_what_lies_under_it() {
        let (mut rng, mut t, mut model) = (Rng(5), Trie::new(), BTreeMap::new());
        for _ in 0..500 {
            let (k, v) = (rng.key().to_vec(), rng.value());
            t.insert(&k, &v);
            model.insert(k, v);
        }
        let nibbles = |k: &[u8], n: usize| crate::nibbles::span(k, 0, n);
        for (k, _) in model.iter().take(50) {
            for n in [0usize, 1, 2, 3, 5, 64] {
                let prefix = nibbles(k, n);
                let under: Vec<Vec<u8>> = model.keys().filter(|x| starts_with(x, 0, &prefix)).cloned().collect();
                assert_eq!(t.keys_under(&prefix).iter().map(|x| x.to_vec()).collect::<Vec<_>>(), under);
                // a node stands at the path exactly when its name there is the name of the subtree of those keys
                let leaves: Vec<Leaf> = under.iter().map(|x| Leaf { key: x, value: &model[x] }).collect();
                let link = t.link_at(&prefix);
                assert_eq!(t.link_at_ro(&prefix), link, "a reader's name for it is the same");
                if !link.is_none() {
                    assert_eq!(link, subtree(&leaves, n), "the node at {n} nibbles");
                }
                if n <= 2 {
                    assert!(!link.is_none(), "500 keys part within two nibbles");
                }
            }
        }
        assert_eq!(t.link_at(&[]), Link::Hash(t.root()));
        // everything under a nibble goes, but for one key; then that one too
        let first = model.keys().next().unwrap().clone();
        let prefix = nibbles(&first, 1);
        let under = model.keys().filter(|x| starts_with(x, 0, &prefix)).count();
        assert!(under > 1);
        assert_eq!(t.remove_under(&prefix, Some(&nibbles(&first, 64))).len(), under - 1);
        assert_eq!(t.keys_under(&prefix).iter().map(|x| x.to_vec()).collect::<Vec<_>>(), [first.clone()]);
        model.retain(|k, _| !starts_with(k, 0, &prefix) || *k == first);
        assert_eq!(t.root(), canonical(&model));
        assert_eq!(t.remove_under(&prefix, None), vec![first.clone().into_boxed_slice()]);
        assert_eq!(t.keys_under(&prefix).len(), 0);
        assert_eq!(t.link_at(&prefix), Link::None);
    }
}
