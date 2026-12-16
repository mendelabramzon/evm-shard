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
    /// Built by [`Trie::from_sorted`] and not changed since: every subtree lies in one run of the nodes.
    fresh: bool,
    /// While a change is under way ([`Trie::begin`]): every key changed, with what it held before (None: nothing).
    journal: Option<Vec<(Box<[u8]>, Option<Box<[u8]>>)>>,
}

/// What [`Trie::diff`] finds: a key, and what the other trie holds there (None: nothing).
pub type Difference = (Box<[u8]>, Option<Box<[u8]>>);

impl Default for Trie {
    fn default() -> Self {
        Self::new()
    }
}

impl Trie {
    pub fn new() -> Trie {
        Trie { slots: vec![Slot { kind: Kind::Free, link: None }], free: Vec::new(), root: 0, len: 0, fresh: false, journal: None }
    }

    /// From now on every change is remembered, until [`Trie::commit`] forgets them or [`Trie::rollback`] undoes them.
    pub fn begin(&mut self) {
        self.journal = Some(Vec::new());
    }

    /// The changes since [`Trie::begin`] are kept.
    pub fn commit(&mut self) {
        self.journal = None;
    }

    /// The changes since [`Trie::begin`] are undone: the trie holds again what it held then (and so has its root).
    pub fn rollback(&mut self) {
        if let Some(j) = self.journal.take() {
            for (key, old) in j.into_iter().rev() {
                match old {
                    Some(v) => {
                        self.put_root(&key, &v);
                    }
                    None => {
                        self.cut_root(&key);
                    }
                }
            }
        }
    }

    fn note(&mut self, key: &[u8]) {
        if self.journal.is_some() {
            let old = self.get(key).map(Box::from);
            self.journal.as_mut().unwrap().push((key.into(), old));
        }
    }

    /// A trie of `leaves` -- keys of one length, rising, none twice, no value empty (else `None`) -- built at once
    /// instead of a key at a time. Each node is placed after the nodes below it, so every subtree lies in one run of
    /// nodes: [`Trie::root_parallel`] hashes them on threads of their own.
    pub fn from_sorted(leaves: Vec<(Box<[u8]>, Box<[u8]>)>) -> Option<Trie> {
        let len = leaves.first().map_or(0, |(k, _)| k.len());
        let ok = len > 0 || leaves.is_empty();
        if !ok || leaves.iter().any(|(k, v)| k.len() != len || v.is_empty()) || leaves.windows(2).any(|w| w[0].0 >= w[1].0) {
            return None;
        }
        let mut t = Trie::new();
        t.len = leaves.len();
        t.slots.reserve(leaves.len() * 3 / 2 + 1);
        let mut items: Vec<Option<(Box<[u8]>, Box<[u8]>)>> = leaves.into_iter().map(Some).collect();
        t.root = t.build(&mut items, 0);
        t.fresh = true;
        Some(t)
    }

    fn build(&mut self, items: &mut [Option<(Box<[u8]>, Box<[u8]>)>], depth: usize) -> u32 {
        let key = |items: &[Option<(Box<[u8]>, Box<[u8]>)>], i: usize| -> Box<[u8]> { items[i].as_ref().unwrap().0.clone() };
        match items.len() {
            0 => 0,
            1 => {
                let (key, value) = items[0].take().unwrap();
                self.alloc(Kind::Leaf { key, value })
            }
            n => {
                let (first, last) = (key(items, 0), key(items, n - 1));
                let c = common(&first, &last, depth);
                let d = depth + c;
                let (mut kids, mut i) = ([0u32; 16], 0);
                while i < n {
                    let nib = at(&items[i].as_ref().unwrap().0, d);
                    let mut j = i + 1;
                    while j < n && at(&items[j].as_ref().unwrap().0, d) == nib {
                        j += 1;
                    }
                    kids[nib as usize] = self.build(&mut items[i..j], d + 1);
                    i = j;
                }
                let fork = self.alloc(Kind::Branch { kids });
                if c == 0 {
                    fork
                } else {
                    self.alloc(Kind::Ext { path: span(&first, depth, depth + c), child: fork })
                }
            }
        }
    }

    /// [`Trie::root`], the subtrees below the first branch hashed on (at most `threads`) threads of their own -- for a
    /// trie fresh from [`Trie::from_sorted`] and large enough to be worth it; any other: [`Trie::root`]. A thread that
    /// cannot be had leaves its subtrees to be hashed here.
    pub fn root_parallel(&mut self, threads: usize) -> [u8; 32] {
        if !self.fresh || self.len < 50_000 || !self.free.is_empty() {
            return self.root();
        }
        let (mut top, mut depth) = (self.root, 0usize);
        if let Kind::Ext { path, child } = &self.slots[top as usize].kind {
            (top, depth) = (*child, path.len());
        }
        let Kind::Branch { kids } = &self.slots[top as usize].kind else { return self.root() };
        // each child's subtree: the run that ends at the child (placed last) and begins after the one before it
        let mut ends: Vec<u32> = kids.iter().copied().filter(|k| *k != 0).collect();
        ends.sort_unstable();
        let mut runs: Vec<(u32, &mut [Slot])> = Vec::with_capacity(ends.len());
        let (mut rest, mut at_) = (&mut self.slots[1..], 1u32);
        for end in ends {
            let (run, tail) = rest.split_at_mut((end + 1 - at_) as usize);
            runs.push((at_, run));
            (rest, at_) = (tail, end + 1);
        }
        // the runs dealt to the threads in turn
        let threads = threads.clamp(1, 16);
        let mut groups: Vec<Vec<(u32, &mut [Slot])>> = (0..threads).map(|_| Vec::new()).collect();
        for (i, r) in runs.into_iter().enumerate() {
            groups[i % threads].push(r);
        }
        std::thread::scope(|s| {
            for group in groups {
                let _ = std::thread::Builder::new().spawn_scoped(s, move || {
                    for (base, run) in group {
                        let last = base + run.len() as u32 - 1;
                        link_in(run, base, last, depth + 1);
                    }
                });
            }
        });
        self.root()
    }

    /// Whether a branch stands exactly at `path` (nibbles from the root).
    pub fn branch_at(&self, path: &[u8]) -> bool {
        match self.covering(path) {
            (0, _) => false,
            (node, depth) => depth == path.len() && matches!(self.slots[node as usize].kind, Kind::Branch { .. }),
        }
    }

    /// The keys that begin with `prefix` (nibbles), each with its value, in order.
    pub fn entries_under(&self, prefix: &[u8]) -> Vec<(Box<[u8]>, Box<[u8]>)> {
        let (mut out, (node, _)) = (Vec::new(), self.covering(prefix));
        self.walk(node, &mut |k, v| {
            if starts_with(k, 0, prefix) {
                out.push((k.into(), v.into()))
            }
        });
        out
    }

    /// Every key whose value is not the same in `self` and `other` (keys of one length), with what `other` holds there
    /// (None: nothing). Where the two name a subtree alike, it is passed over: only where they differ is walked.
    pub fn diff(&mut self, other: &mut Trie) -> Vec<Difference> {
        self.root();
        other.root();
        let mut out = Vec::new();
        diff_at(self, other, &mut Vec::new(), &mut out);
        out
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
        self.fresh = false;
        self.note(key);
        self.put_root(key, value)
    }

    fn put_root(&mut self, key: &[u8], value: &[u8]) -> bool {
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
        self.fresh = false;
        if self.get(key).is_some() {
            self.note(key);
        }
        self.cut_root(key)
    }

    fn cut_root(&mut self, key: &[u8]) -> bool {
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
    /// keys that went. (A change under way remembers each, as [`Trie::remove`] does.)
    pub fn remove_under(&mut self, prefix: &[u8], keep: Option<&[u8]>) -> Vec<Box<[u8]>> {
        let gone: Vec<Box<[u8]>> = self.keys_under(prefix).into_iter().filter(|k| !keep.is_some_and(|q| starts_with(k, 0, q))).collect();
        for k in &gone {
            self.remove(k);
        }
        gone
    }
}

fn diff_at(a: &Trie, b: &Trie, path: &mut Vec<u8>, out: &mut Vec<Difference>) {
    let (la, lb) = (a.link_at_ro(path), b.link_at_ro(path));
    if !la.is_none() && la == lb {
        return;
    }
    if path.len() < 64 && a.branch_at(path) && b.branch_at(path) {
        for n in 0..16u8 {
            path.push(n);
            diff_at(a, b, path, out);
            path.pop();
        }
        return;
    }
    // the two differ here in shape too: every key under the place, both sides
    let (ea, eb) = (a.entries_under(path), b.entries_under(path));
    let (mut i, mut j) = (0, 0);
    while i < ea.len() || j < eb.len() {
        match (ea.get(i), eb.get(j)) {
            (Some(x), Some(y)) if x.0 == y.0 => {
                if x.1 != y.1 {
                    out.push((y.0.clone(), Some(y.1.clone())));
                }
                (i, j) = (i + 1, j + 1);
            }
            (Some(x), Some(y)) if x.0 < y.0 => {
                out.push((x.0.clone(), None));
                i += 1;
            }
            (Some(_), Some(y)) => {
                out.push((y.0.clone(), Some(y.1.clone())));
                j += 1;
            }
            (Some(x), None) => {
                out.push((x.0.clone(), None));
                i += 1;
            }
            (None, Some(y)) => {
                out.push((y.0.clone(), Some(y.1.clone())));
                j += 1;
            }
            (None, None) => break,
        }
    }
}

/// The name of `node` (standing `depth` nibbles down) in a run of nodes that begins at `base` and holds the whole
/// subtree below it: worked out, and remembered, as [`Trie::link`] does.
fn link_in(run: &mut [Slot], base: u32, node: u32, depth: usize) -> Link {
    let i = (node - base) as usize;
    if let Some(l) = &run[i].link {
        return l.clone();
    }
    let rlp = match &run[i].kind {
        Kind::Free => unreachable!("a freed node is named by nobody"),
        Kind::Leaf { key, value } => leaf(&tail(key, depth), value),
        Kind::Ext { path, child } => {
            let (path, child) = (path.clone(), *child);
            let below = link_in(run, base, child, depth + path.len());
            ext(&path, &below)
        }
        Kind::Branch { kids } => {
            let (kids, mut links): ([u32; 16], [Link; 16]) = (*kids, Default::default());
            for (n, k) in kids.iter().enumerate() {
                if *k != 0 {
                    links[n] = link_in(run, base, *k, depth + 1);
                }
            }
            branch(&links)
        }
    };
    let l = Link::of(rlp);
    run[i].link = Some(l.clone());
    l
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
    fn a_trie_built_at_once_is_the_trie_built_a_key_at_a_time() {
        let mut rng = Rng(9);
        for n in [0usize, 1, 2, 17, 3_000, 70_000] {
            let mut kv: Vec<(Vec<u8>, Vec<u8>)> = (0..n).map(|_| (rng.key().to_vec(), rng.value())).collect();
            kv.sort();
            kv.dedup_by(|a, b| a.0 == b.0);
            let mut one = Trie::new();
            for (k, v) in &kv {
                one.insert(k, v);
            }
            let leaves: Vec<(Box<[u8]>, Box<[u8]>)> = kv.iter().map(|(k, v)| (k.clone().into_boxed_slice(), v.clone().into_boxed_slice())).collect();
            let mut at_once = Trie::from_sorted(leaves.clone()).unwrap();
            assert_eq!((at_once.len(), at_once.nodes()), (one.len(), one.nodes()), "n {n}");
            assert_eq!(at_once.root_parallel(4), one.root(), "n {n}");
            assert_eq!(Trie::from_sorted(leaves).unwrap().root(), one.root(), "n {n}: and hashed on one thread");
            // and it goes on as any trie: changed, removed from, its root the root of its keys
            if n > 2 {
                let (k, _) = kv[n / 2].clone();
                assert!(at_once.remove(&k) && one.remove(&k));
                at_once.insert(&kv[0].0, b"changed");
                one.insert(&kv[0].0, b"changed");
                assert_eq!(at_once.root_parallel(4), one.root());
            }
        }
        // what it refuses: out of order, a key twice, keys of two lengths, an empty value
        let l = |k: &[u8], v: &[u8]| (Box::from(k), Box::from(v));
        assert!(Trie::from_sorted(vec![l(&[2, 0], b"a"), l(&[1, 0], b"b")]).is_none());
        assert!(Trie::from_sorted(vec![l(&[1, 0], b"a"), l(&[1, 0], b"b")]).is_none());
        assert!(Trie::from_sorted(vec![l(&[1, 0], b"a"), l(&[1, 0, 0], b"b")]).is_none());
        assert!(Trie::from_sorted(vec![l(&[1, 0], b"")]).is_none());
        assert_eq!(Trie::from_sorted(Vec::new()).unwrap().root(), EMPTY_ROOT);
    }

    #[test]
    fn a_change_undone_leaves_the_trie_as_it_was_and_two_tries_say_how_they_differ() {
        let (mut rng, mut t) = (Rng(41), Trie::new());
        let keys: Vec<[u8; 32]> = (0..2_000).map(|_| rng.key()).collect();
        for k in &keys {
            t.insert(k, &rng.value());
        }
        let before = t.root();
        let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        t.each(&mut |k, v| {
            model.insert(k.to_vec(), v.to_vec());
        });
        // a change: keys set, set twice, removed, added, a whole prefix removed -- then undone
        t.begin();
        for k in keys.iter().take(50) {
            t.insert(k, b"new");
            t.insert(k, b"newer");
        }
        for k in keys.iter().skip(50).take(50) {
            t.remove(k);
        }
        for _ in 0..50 {
            t.insert(&rng.key(), b"added");
        }
        t.remove_under(&[3], None);
        assert_ne!(t.root(), before);
        // the other trie: the changed one, kept apart; the two differ exactly where the change was
        let mut changed = Trie::new();
        t.each(&mut |k, v| {
            changed.insert(k, v);
        });
        t.rollback();
        assert_eq!(t.root(), before, "undone");
        let mut again = BTreeMap::new();
        t.each(&mut |k, v| {
            again.insert(k.to_vec(), v.to_vec());
        });
        assert_eq!(again, model);
        let mut later = BTreeMap::new();
        changed.each(&mut |k, v| {
            later.insert(k.to_vec(), v.to_vec());
        });
        let mut want: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
        for (k, v) in &model {
            match later.get(k) {
                Some(w) if w == v => {}
                Some(w) => want.push((k.clone(), Some(w.clone()))),
                None => want.push((k.clone(), None)),
            }
        }
        for (k, w) in &later {
            if !model.contains_key(k) {
                want.push((k.clone(), Some(w.clone())));
            }
        }
        want.sort();
        let mut got: Vec<(Vec<u8>, Option<Vec<u8>>)> = t.diff(&mut changed).into_iter().map(|(k, v)| (k.to_vec(), v.map(|v| v.to_vec()))).collect();
        got.sort();
        assert_eq!(got, want);
        assert!(t.diff(&mut t_clone(&t)).is_empty(), "a trie and its copy do not differ");
        // committed: kept
        t.begin();
        t.insert(&keys[0], b"kept");
        t.commit();
        t.rollback();
        assert_eq!(t.get(&keys[0]), Some(&b"kept"[..]));
    }

    fn t_clone(t: &Trie) -> Trie {
        let mut c = Trie::new();
        t.each(&mut |k, v| {
            c.insert(k, v);
        });
        c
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
