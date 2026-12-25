//! A contract's storage held WHOLE where no peer hands out state: every slot of it, proved. (On Ethereum its peers have a protocol for
//! that: `sync.rs`, `heal.rs`.) Here is what is held and what proves it; who asks for it, and whom, is in `take.rs`.
//!
//! What is wanted is the list of leaves (the hash of a slot's number, what the slot holds) whose trie has the storage root that the
//! contract's account names, and the account is proved in the state of a block whose hash is signed. One root has one list. So the root
//! proves the list, whoever gave it; and one that is nearly right is worth nearly as much, for the names of the trie's nodes say
//! where it is wrong.
//!
//! ## How the copy, its block and its root belong together
//!
//! The copy ([`Held`]) is a trie of slots and stands at ONE block ([`Held::at`]): the last whose storage root was laid over it
//! ([`Held::lay`]). Under that root some places of the trie are OPEN: hashes that lead down from the root say how the node there is named,
//! but no node of that name came yet, nor do the slots held there make it. So at any time
//!
//! * a slot whose key does NOT begin with an open place is what the contract has after that block, proved: one that is not held is zero;
//! * what is held below an open place is a hint: it was right at another block, or somebody said so;
//! * where nothing is open ([`Held::whole`]) the root of all that is held IS the storage root in the account at that block.
//!
//! [`Held::slot`] keeps to that: of a slot below an open place it says nothing. So a copy is of use before it is whole, and where it stays
//! open in a few places that nobody shows.
//!
//! Three things close a place, and nothing else does: a node of its name, from any proof of any block ([`Held::give`]), whose children
//! are then closed or open themselves; all the slots below it, if they make its name ([`Held::fill`]); and a root under which it is named
//! as what is held there. A newer root opens what changed and no more: from the top down each child's name is set against that of what is
//! held. What is held below an open place stays there, so that all of it that did not change closes when its names are seen.
//!
//! ## For whoever follows a contract from block to block
//!
//! * What is believed to have been written since the copy's block is given to [`Held::lay`] with the new root: the writes that a forecast
//!   made, the slots that a view proved. If that was all, the names are equal at the top, and every slot is proved at the new block for the
//!   price of the hashes on the ways to what was written. If it was not, only what differs is open, and all the rest is proved at the new
//!   block already. What was believed wrongly is found out as well: its place is named otherwise.
//! * What was known at the last blocks that the copy stood at before is known still, where that is wanted ([`Held::keeping`]): whoever began to
//!   read at one of these reads on there ([`Held::slot_at`]), whatever was laid since. It costs what changed since, and nothing for the rest.
//! * A block that the chain left is no matter: the root of any other block is laid over it in the same way, be it an older one.
//! * What is open then is asked for by [`crate::take::Taker::take`]. The copy is behind a lock, which that has only while it puts in what came:
//!   meanwhile others may read it, and lay newer blocks over it. After every step it is right for ONE block, so what is told of it is to be read
//!   with its block under one lock: [`Held::at`] and each [`Held::slot`].

use crate::far::Miss;
use crate::ground::TABLE;
use crate::heads::Said;
use crate::part::{value, Address, Word};
use shard_base::json::Val;
use shard_base::keccak::keccak256;
use shard_state::contract::slot_rlp;
use shard_state::{Account, Contract};
use shard_trie::nibbles::{at as nibble, common, pack, span, starts_with};
use shard_trie::node::{decode, Node};
use shard_trie::part::Nodes;
use shard_trie::{subtree, Bad, Leaf, Link, EMPTY_ROOT};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ops::Bound::{Included, Unbounded};

/// A place in a contract's trie: the nibbles of the way to it, one a byte.
pub type Place = Vec<u8>;

/// A block: its number, its hash, and when it was heard (nanoseconds since 1970).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct At {
    pub number: u64,
    pub hash: Word,
    pub heard: u64,
}

impl From<&Said> for At {
    fn from(b: &Said) -> At {
        At { number: b.number, hash: b.hash, heard: b.heard }
    }
}

/// A slot as a page brings it: its key in the trie, its number (if that is said with it), its value as the trie holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    pub key: Word,
    pub number: Option<Word>,
    pub value: Vec<u8>,
}

/// Keys that changed of late, remembered at the most.
const MOVED: usize = 48;
/// Numbers remembered at the most (64 bytes each).
const NUMBERS: usize = 100_000;
/// Values remembered of past blocks at the most, all of these together. (Where more than that changed the past blocks are known no more.)
const WAS: usize = 20_000;
/// A block at which more places than this were open, or more than half of all, is not remembered.
const OPEN: usize = 1000;

/// A block that the copy stood at before the present one.
struct Past {
    at: At,
    /// What was open when the copy left it ([`Held::tops`]).
    open: Vec<Place>,
    /// What slots held then that changed before the copy left the next of these blocks (the last one: up to now), by their keys.
    was: HashMap<Word, Vec<u8>>,
}

/// Whether a key begins with one of these places, none of which lies in another; they are in their order.
fn covered(places: &[Place], key: &Word) -> bool {
    let way = span(key, 0, 64);
    places[..places.partition_point(|p| **p <= *way)].last().is_some_and(|p| way.starts_with(p))
}

pub struct Held {
    /// The account as it is at that block, and the slots held. (The code is not taken: a view has it.)
    c: Contract,
    at: Option<At>,
    /// The open places, and how the node at each is named.
    open: BTreeMap<Place, Word>,
    /// Places whose node was read while something below it stays open: the slots held there do not make its name, but it need not be
    /// read again while it has that one. (For then what is below it, open or not, is as it was.)
    seen: BTreeMap<Place, Word>,
    /// The keys of slots that were found to hold something else than before, the last ones last: what changes often is there.
    moved: VecDeque<Word>,
    /// The numbers of slots, by their keys, that a key made for the purpose would hardly lead to ([`TABLE`]).
    numbers: BTreeMap<Word, Word>,
    /// How many slots it had when nearly all of it was last known.
    size: Option<usize>,
    /// The last blocks it stood at before this one, the last one last; how many of them are wanted; and the values remembered for them.
    past: VecDeque<Past>,
    keep: usize,
    left: usize,
}

/// The first key that begins with `place` (`with` 0), or the last (15).
pub fn bound(place: &[u8], with: u8) -> Word {
    let mut all = place.to_vec();
    all.resize(64, with);
    pack(&all).try_into().unwrap()
}

/// What is told of `place` and of the places below it.
fn under<'a>(of: &'a BTreeMap<Place, Word>, place: &'a [u8]) -> impl Iterator<Item = (&'a Place, &'a Word)> + 'a {
    of.range::<[u8], _>((Included(place), Unbounded)).take_while(move |(p, _)| p.starts_with(place))
}

impl Held {
    pub fn new(address: Address) -> Held {
        Held { c: Contract::new(address), at: None, open: BTreeMap::new(), seen: BTreeMap::new(), moved: VecDeque::new(), numbers: BTreeMap::new(), size: None, past: VecDeque::new(), keep: 0, left: 0 }
    }

    /// The same, and what was known at so many blocks before the present one stays known.
    pub fn keeping(address: Address, blocks: usize) -> Held {
        Held { keep: blocks, ..Held::new(address) }
    }

    /// The block it stands at. None: no root was laid yet, and nothing is known.
    pub fn at(&self) -> Option<At> {
        self.at
    }

    /// Whether every slot is held, and proved to be what the contract has after the block the copy stands at.
    pub fn whole(&self) -> bool {
        self.at.is_some() && self.open.is_empty()
    }

    /// What is held, proved or not ([`Held::whole`], [`Held::slot`]).
    pub fn contract(&self) -> &Contract {
        &self.c
    }

    /// The root of what is held: where the copy is whole, that of the account.
    pub fn root(&mut self) -> Word {
        self.c.root()
    }

    /// What the contract has in the slot after the block the copy stands at. None: that is not known.
    pub fn slot(&self, slot: &Word) -> Option<Word> {
        self.knows(&keccak256(slot)).then(|| self.c.slot(slot))
    }

    /// What the contract had in the slot after the block of this hash: the one the copy stands at, or one of the last before it. None: that
    /// is not known, or not any more.
    pub fn slot_at(&self, block: &Word, slot: &Word) -> Option<Word> {
        self.had(block, &keccak256(slot)).map(value)
    }

    /// The same by the slot's key, as the trie had it (empty: nothing).
    fn had(&self, block: &Word, key: &Word) -> Option<&[u8]> {
        let now = self.c.storage.get(key).unwrap_or(&[]);
        if self.at?.hash == *block {
            return self.knows(key).then_some(now);
        }
        let i = self.past.iter().rposition(|p| p.at.hash == *block)?;
        // (what it held when it first changed after that; or it did not change)
        let was = || self.past.range(i..).find_map(|p| p.was.get(key)).map_or(now, Vec::as_slice);
        (!covered(&self.past[i].open, key)).then(was)
    }

    /// Whether what is held at this key, or that nothing is, is proved: the key begins with no open place.
    fn knows(&self, key: &Word) -> bool {
        // (of the places up to the key in their order the last lies below each one that the key begins with; if the key does not begin with
        // that one, such a place is as short as what the two have in common, or shorter)
        let mut way = span(key, 0, 64);
        while let Some((p, _)) = self.open.range::<[u8], _>((Unbounded, Included(&way[..]))).next_back() {
            if way.starts_with(p) {
                return false;
            }
            way.truncate(way.iter().zip(p).take_while(|(a, b)| a == b).count());
        }
        self.at.is_some()
    }

    /// How many places are open.
    pub fn places(&self) -> usize {
        self.open.len()
    }

    /// How the node at an open place is named.
    pub fn named(&self, place: &[u8]) -> Option<Word> {
        self.open.get(place).copied()
    }

    /// The open places that lie in no other: together, all that is not known.
    pub fn tops(&self) -> Vec<Place> {
        let mut all: Vec<Place> = Vec::new();
        // (in this order a place comes right before those below it)
        for p in self.open.keys() {
            if !all.last().is_some_and(|l| p.starts_with(l)) {
                all.push(p.clone());
            }
        }
        all
    }

    /// How much of all keys lies below open places: 1 where nothing is known.
    pub fn unknown(&self) -> f64 {
        if self.at.is_none() { 1.0 } else { self.tops().iter().map(|p| 16f64.powi(-(p.len() as i32))).sum() }
    }

    /// The open places that a key is wanted for: those with no other below them, for the way to one of these shows the others. Those
    /// nearest to the root first.
    pub fn wants(&self) -> Vec<Place> {
        let mut all: Vec<Place> = Vec::new();
        for p in self.open.keys() {
            if all.last().is_some_and(|l| p.starts_with(l)) {
                all.pop();
            }
            all.push(p.clone());
        }
        all.sort_by_key(Vec::len);
        all
    }

    /// The open places that this one lies in, the nearest first.
    pub fn around(&self, place: &[u8]) -> Vec<Place> {
        (0..place.len()).rev().map(|n| &place[..n]).filter(|p| self.open.contains_key(*p)).map(<[u8]>::to_vec).collect()
    }

    /// How many slots are held below a place.
    pub fn below(&self, place: &[u8]) -> usize {
        self.c.storage.keys_under(place).len()
    }

    /// How many slots the contract has, or about so many: as many as it had when nearly all of it was last known. None: it never was.
    pub fn size(&self) -> Option<usize> {
        self.size
    }

    /// The keys of slots that changed of late, the last first.
    pub fn moved(&self) -> impl Iterator<Item = &Word> {
        self.moved.iter().rev()
    }

    /// The number of a slot whose key begins with `place`, if one is remembered.
    pub fn number(&self, place: &[u8]) -> Option<Word> {
        self.numbers.range(bound(place, 0)..=bound(place, 15)).next().map(|x| *x.1)
    }

    /// The copy stands at the block `at` from now on. `account`: what the contract is after it, proved. `writes`: what is believed to
    /// have been written since the block that the copy stood at (each slot's key, and its value as the trie holds it; empty: nothing).
    /// `nodes`: what is there of the trie's nodes, from whatever proof.
    pub fn lay(&mut self, at: At, account: Account, writes: &[(Word, Vec<u8>)], nodes: &Nodes) -> Result<(), Bad> {
        if let Some(last) = self.at.filter(|a| a.hash != at.hash && self.keep > 0 && self.open.len() <= OPEN && self.unknown() <= 0.5) {
            self.past.push_back(Past { at: last, open: self.tops(), was: HashMap::new() });
            if self.past.len() > self.keep {
                self.left -= self.past.pop_front().map_or(0, |p| p.was.len());
            }
        }
        for (key, value) in writes {
            // (what was read above it says how it was before that. Where nothing is open none of that is remembered)
            if !self.seen.is_empty() {
                for d in 0..=64 {
                    self.seen.remove(&span(key, 0, d));
                }
            }
            if value.is_empty() { self.cut(*key) } else { self.set(*key, value) }
        }
        let top = if account.storage_root == EMPTY_ROOT { Link::None } else { Link::Hash(account.storage_root) };
        (self.at, self.c.account) = (Some(at), account);
        let read = self.link(&mut Vec::new(), &top, nodes);
        self.read(read)?;
        self.give(nodes)
    }

    /// A node that has its name and is none: no chain has one. Whatever was being done is half done, so nothing is known then.
    fn read(&mut self, done: Result<(), Bad>) -> Result<(), Bad> {
        if done.is_err() {
            self.forget(&[], None);
            self.open.insert(Vec::new(), self.c.account.storage_root);
        }
        done
    }

    /// Nodes of the trie, from a proof of any block: those that stand at open places say what is there.
    pub fn give(&mut self, nodes: &Nodes) -> Result<(), Bad> {
        let there: Vec<(Place, Word)> = self.open.iter().filter(|(_, h)| nodes.get(h).is_some()).map(|(p, h)| (p.clone(), *h)).collect();
        for (mut place, name) in there {
            if self.open.get(&place) == Some(&name) {
                let read = self.link(&mut place, &Link::Hash(name), nodes);
                self.read(read)?;
            }
        }
        self.tidy();
        Ok(())
    }

    /// All that the contract has from the key `from` on up to `next` (None: to the end), by somebody's word: `slots`, in the order of
    /// their keys. Each open place that this covers is set against it, and closed if these slots make its name. If they do not and nothing is held
    /// there, they are kept as hints; but not if they are said to be of the very block that the copy stands at (`same`): then they
    /// are wrong. How many slots were proved, and how many places are not as it was said.
    pub fn fill(&mut self, from: &Word, next: Option<&Word>, slots: &[Slot], same: bool) -> (usize, usize) {
        let (mut proved, mut other) = (0, 0);
        for place in self.tops() {
            let (first, last) = (bound(&place, 0), bound(&place, 15));
            if first < *from || next.is_some_and(|n| last >= *n) {
                continue;
            }
            let (i, j) = (slots.partition_point(|s| s.key < first), slots.partition_point(|s| s.key <= last));
            let leaves: Vec<Leaf> = slots[i..j].iter().map(|s| Leaf { key: &s.key, value: &s.value }).collect();
            let is = subtree(&leaves, place.len()) == Link::Hash(self.open[&place]);
            if is {
                // (what is held there and is not among them goes; the rest of it stays as it is, with the names that were worked out)
                for k in self.c.storage.keys_under(&place) {
                    if slots[i..j].binary_search_by(|s| s.key[..].cmp(&k)).is_err() {
                        self.cut(k[..].try_into().unwrap());
                    }
                }
                self.forget(&place, None);
                proved += j - i;
            } else {
                other += 1;
                if same || self.below(&place) > 0 {
                    continue;
                }
                // (what was read there said how it was when nothing was held)
                self.forget_seen(&place);
            }
            for (k, s) in slots.iter().enumerate().take(j).skip(i) {
                self.set(s.key, &s.value);
                let alike = |b: Option<&Slot>| b.map_or(0, |b| common(&b.key, &s.key, 0));
                if alike(k.checked_sub(1).map(|b| &slots[b])).max(alike(slots.get(k + 1))) >= TABLE {
                    self.remember(s);
                }
            }
        }
        self.tidy();
        (proved, other)
    }

    fn remember(&mut self, s: &Slot) {
        if let Some(n) = s.number.filter(|n| keccak256(n) == s.key) {
            if self.numbers.len() >= NUMBERS {
                self.numbers.clear();
            }
            self.numbers.insert(s.key, n);
        }
    }

    fn changed(&mut self, key: Word) {
        self.moved.retain(|k| *k != key);
        if self.moved.len() >= MOVED {
            self.moved.pop_front();
        }
        self.moved.push_back(key);
    }

    /// What is held at this key is about to be another: the last of the past blocks remembers it, if there is one.
    fn leaves(&mut self, key: &Word) {
        let Some(last) = self.past.back_mut() else { return };
        if let Entry::Vacant(e) = last.was.entry(*key) {
            e.insert(self.c.storage.get(key).unwrap_or(&[]).to_vec());
            self.left += 1;
        }
        if self.left > WAS {
            self.past.clear();
            self.left = 0;
        }
    }

    fn set(&mut self, key: Word, value: &[u8]) {
        let had = self.c.storage.get(&key).map(|v| v == value);
        if had == Some(true) {
            return;
        }
        self.leaves(&key);
        self.c.storage.insert(&key, value);
        if had.is_some() {
            self.changed(key);
        }
    }

    /// Nothing is held at this key any more.
    fn cut(&mut self, key: Word) {
        if self.c.storage.get(&key).is_some() {
            self.leaves(&key);
            self.c.storage.remove(&key);
            self.changed(key);
        }
    }

    /// Nothing is held below `place` but what is below `keep`.
    fn clear(&mut self, place: &[u8], keep: Option<&[u8]>) {
        for k in self.c.storage.keys_under(place).into_iter().filter(|k| !keep.is_some_and(|q| starts_with(k, 0, q))) {
            self.cut(k[..].try_into().unwrap());
        }
        self.forget(place, keep);
    }

    fn forget_seen(&mut self, place: &[u8]) {
        let gone: Vec<Place> = under(&self.seen, place).map(|x| x.0.clone()).collect();
        for p in gone {
            self.seen.remove(&p);
        }
    }

    /// What was open or seen at `place` and below it is no more, but for what is at `keep` and below that.
    fn forget(&mut self, place: &[u8], keep: Option<&[u8]>) {
        for of in [&mut self.open, &mut self.seen] {
            let gone: Vec<Place> = under(of, place).map(|x| x.0).filter(|p| !keep.is_some_and(|k| p.starts_with(k))).cloned().collect();
            for p in gone {
                of.remove(&p);
            }
        }
    }

    /// A place that was read and has nothing open below it is known by what is held there.
    fn tidy(&mut self) {
        let open = &self.open;
        self.seen.retain(|p, _| under(open, p).next().is_some());
        if self.unknown() < 0.02 {
            self.size = Some(self.c.storage.len());
        }
    }

    /// How the node at `place` would be named if what is held below it were all there is.
    fn name(&mut self, place: &[u8]) -> Link {
        match self.c.storage.link_at(place) {
            // (while something beside it is missing, a leaf or a run of nibbles goes by there that would end there)
            Link::None => {
                let held = self.c.storage.entries_under(place);
                subtree(&held.iter().map(|(key, value)| Leaf { key, value }).collect::<Vec<_>>(), place.len())
            }
            name => name,
        }
    }

    /// The root's own hashes name what stands at `place` so.
    fn link(&mut self, place: &mut Place, link: &Link, nodes: &Nodes) -> Result<(), Bad> {
        match link {
            Link::None => self.clear(place, None),
            Link::Raw(raw) => {
                self.open.remove(place);
                self.node(place, raw, nodes)?;
            }
            Link::Hash(_) if self.name(place) == *link => self.forget(place, None),
            Link::Hash(h) if self.seen.get(place) == Some(h) => drop(self.open.remove(place)),
            Link::Hash(h) => match nodes.get(h) {
                None => drop(self.open.insert(place.clone(), *h)),
                Some(raw) => {
                    self.open.remove(place);
                    self.node(place, raw, nodes)?;
                    self.seen.insert(place.clone(), *h);
                }
            },
        }
        Ok(())
    }

    /// The node that stands at `place`.
    fn node(&mut self, place: &mut Place, raw: &[u8], nodes: &Nodes) -> Result<(), Bad> {
        let depth = place.len();
        match decode(raw).ok_or(Bad::BadNode)? {
            Node::Leaf { path, value } => {
                let key = [&place[..], &path[..]].concat();
                if key.len() != 64 {
                    return Err(Bad::BadNode);
                }
                self.clear(place, Some(&key));
                self.forget(&key, None);
                self.set(pack(&key).try_into().unwrap(), &value);
            }
            Node::Ext { path, child } => {
                if depth + path.len() >= 64 {
                    return Err(Bad::BadNode);
                }
                let below = [&place[..], &path[..]].concat();
                self.clear(place, Some(&below));
                place.extend(&path);
                self.link(place, &child, nodes)?;
                place.truncate(depth);
            }
            Node::Branch(kids) => {
                if depth >= 64 {
                    return Err(Bad::BadNode);
                }
                for (n, kid) in kids.iter().enumerate() {
                    place.push(n as u8);
                    self.link(place, kid, nodes)?;
                    place.pop();
                }
            }
        }
        Ok(())
    }
}

/// An answer to `debug_storageRangeAt`: what the contract has from the key `from` on, in the order of the keys, and the first key that
/// it has after that (None: no other). `most` slots were asked for.
pub fn page(text: &str, from: &Word, most: usize) -> Result<(Vec<Slot>, Option<Word>), Miss> {
    let bad = || Miss::Broken("a page that does not read".into());
    let word = |v: Val| {
        let mut b = Vec::new();
        v.hex(&mut b).then(|| b.try_into().ok()).flatten()
    };
    let (v, _) = Val::parse(text.as_bytes()).ok_or_else(bad)?;
    let next: Option<Word> = match v.get("nextKey").filter(|n| !n.is_null()) {
        Some(n) => Some(word(n).ok_or_else(bad)?),
        None => None,
    };
    let mut slots = Vec::new();
    for (key, s) in v.get("storage").filter(|s| s.is_object()).ok_or_else(bad)?.members() {
        let key: Word = std::str::from_utf8(key).ok().and_then(crate::hex::unhex).ok_or_else(bad)?;
        let value: Word = s.get("value").and_then(word).ok_or_else(bad)?;
        let zeros = value.iter().take_while(|b| **b == 0).count();
        if zeros == 32 || slots.len() == most {
            return Err(Miss::False(if zeros == 32 { "a slot that holds nothing" } else { "more slots than were asked for" }));
        }
        slots.push(Slot { key, number: s.get("key").and_then(word), value: slot_rlp(&value[zeros..]) });
    }
    slots.sort_by(|a, b| a.key.cmp(&b.key));
    let ends = slots.last().zip(next).is_some_and(|(l, n)| n <= l.key) || next.is_some_and(|n| n <= *from);
    if ends || slots.first().is_some_and(|s| s.key < *from) || slots.windows(2).any(|w| w[0].key == w[1].key) {
        return Err(Miss::False("a page that is not what comes after its first key"));
    }
    Ok((slots, next))
}

/// How many slots a contract has, told by the ways to a few keys. The keys are hashes, so its slots lie evenly over the trie: whether
/// there is anything at a place beside such a way says how close together they are. (Of the place that the way goes by it is not asked: there
/// may be something because that key was chosen.)
#[derive(Default)]
pub struct Census {
    /// For each depth: how many places were seen that have something, and how many that have nothing.
    had: [f64; DEEP + 1],
    not: [f64; DEEP + 1],
    places: HashSet<Place>,
}

/// So deep a place has nothing beside it, whatever the contract (sixteen to the ninth: 69 billion).
const DEEP: usize = 9;

impl Census {
    /// Counts what stands beside the way to `key` in the trie of this root, as far as the nodes show it.
    pub fn count(&mut self, root: &Word, key: &Word, nodes: &Nodes) {
        let (mut depth, mut link) = (0, if *root == EMPTY_ROOT { Link::None } else { Link::Hash(*root) });
        while depth < DEEP {
            let node = match &link {
                Link::None => None,
                Link::Raw(raw) => decode(raw),
                Link::Hash(h) => match nodes.get(h) {
                    Some(raw) => decode(raw),
                    None => return,
                },
            };
            let (path, below) = match node {
                Some(Node::Branch(kids)) => {
                    let has = kids.iter().enumerate().filter(|(_, k)| !k.is_none()).fold(0u16, |m, (n, _)| m | 1 << n);
                    self.beside(key, depth, has);
                    link = kids[nibble(key, depth) as usize].clone();
                    depth += 1;
                    continue;
                }
                Some(Node::Ext { path, child }) => (path, child),
                Some(Node::Leaf { path, .. }) => (path, Link::None),
                None => (Vec::new(), Link::None),
            };
            // a run of nibbles: at each step of it there is one thing only, and nothing at all once the way has left it
            link = below;
            for n in path.into_iter().take(DEEP - depth) {
                self.beside(key, depth, 1 << n);
                depth += 1;
                if nibble(key, depth - 1) != n {
                    link = Link::None;
                    break;
                }
            }
            if link.is_none() {
                (depth..DEEP).for_each(|d| self.beside(key, d, 0));
                return;
            }
        }
    }

    /// Of the sixteen places after the first `depth` nibbles of `key` those in `has` have something.
    fn beside(&mut self, key: &Word, depth: usize, has: u16) {
        for n in (0..16u8).filter(|n| *n != nibble(key, depth)) {
            let mut place = span(key, 0, depth);
            place.push(n);
            if self.places.insert(place) {
                let of = if has >> n & 1 == 1 { &mut self.had } else { &mut self.not };
                of[depth + 1] += 1.0;
            }
        }
    }

    /// How likely all of this is (its logarithm) of a contract of `n` slots.
    fn likely(&self, n: f64) -> f64 {
        let at = |d: usize| {
            let each = n / 16f64.powi(d as i32);
            self.had[d] * (-(-each).exp_m1()).ln() - self.not[d] * each
        };
        (1..=DEEP).map(at).sum()
    }

    /// About how many slots it has; and how many at the least and at the most, as sure as three standard deviations are.
    pub fn about(&self) -> (f64, f64, f64) {
        if self.had.iter().sum::<f64>() == 0.0 {
            return (0.0, 0.0, 16.0);
        }
        // (by the logarithm of the number it has one top, and falls to either side)
        let of = |x: f64| self.likely(x.exp());
        let (mut a, mut b) = (0f64, 26f64);
        for _ in 0..80 {
            let (l, r) = (a + (b - a) / 3.0, b - (b - a) / 3.0);
            (a, b) = if of(l) < of(r) { (l, b) } else { (a, r) };
        }
        let least = of(a) - 4.5;
        let edge = |mut out: f64| {
            let mut within = a;
            for _ in 0..50 {
                let m = (out + within) / 2.0;
                *(if of(m) < least { &mut out } else { &mut within }) = m;
            }
            within.exp()
        };
        (a.exp(), edge(0.0), edge(26.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shard_trie::Trie;

    /// Numbers that look random and are the same every run.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }

        fn key(&mut self) -> Word {
            keccak256(&self.next().to_be_bytes())
        }

        /// A slot's value as the trie holds it: small ones and large ones.
        fn value(&mut self) -> Vec<u8> {
            let n = [1, 1, 4, 20, 32][self.below(5)];
            slot_rlp(&(0..n).map(|i| self.next() as u8 | (i == 0) as u8).collect::<Vec<_>>())
        }

        /// A key that begins with `place`.
        fn under(&mut self, place: &[u8]) -> Word {
            let mut all = place.to_vec();
            all.extend((all.len()..64).map(|_| self.below(16) as u8));
            pack(&all).try_into().unwrap()
        }
    }

    fn at(number: u64) -> At {
        At { number, hash: keccak256(&number.to_be_bytes()), heard: 0 }
    }

    fn account(t: &mut Trie) -> Account {
        Account { storage_root: t.root(), ..Account::default() }
    }

    fn shown(t: &mut Trie, keys: &[Word]) -> Nodes {
        let mut n = Nodes::default();
        keys.iter().flat_map(|k| t.prove(k)).for_each(|x| n.add(x));
        n
    }

    fn all(t: &Trie) -> Vec<(Word, Vec<u8>)> {
        let mut out = Vec::new();
        t.each(&mut |k, v| out.push((k.try_into().unwrap(), v.to_vec())));
        out
    }

    /// Asks as a taker does until nothing is open: how many keys that took.
    fn walked(h: &mut Held, t: &mut Trie, rng: &mut Rng) -> usize {
        let mut asked = 0;
        while !h.whole() {
            let keys: Vec<Word> = h.wants().iter().map(|p| rng.under(p)).collect();
            asked += keys.len();
            h.give(&shown(t, &keys)).unwrap();
            assert!(asked < 100_000, "it comes to no end: {:?}", h.wants());
        }
        assert_eq!((h.root(), h.contract().storage.len(), h.seen.len()), (t.root(), t.len(), 0));
        asked
    }

    /// Every slot that no open place covers is what the trie has that was laid last, and so is every one that is not there.
    fn right(h: &Held, t: &Trie, others: &[Word]) -> usize {
        let keys: Vec<Word> = all(t).into_iter().map(|x| x.0).chain(all(&h.c.storage).into_iter().map(|x| x.0)).chain(others.iter().copied()).collect();
        let known: Vec<&Word> = keys.iter().filter(|k| h.knows(k)).collect();
        for k in &known {
            assert_eq!(h.c.storage.get(*k), t.get(*k), "{k:02x?}");
        }
        keys.len() - known.len()
    }

    fn copy(t: &Trie) -> Trie {
        Trie::from_sorted(all(t).into_iter().map(|(k, v)| (Box::from(&k[..]), v.into_boxed_slice())).collect()).unwrap()
    }

    /// Blocks after blocks, now and then one before the last in its place, proofs of whichever block, writes believed rightly and wrongly: what
    /// is said to be known is right at the block the copy stands at, always, and so is what is said of the blocks before it; and asking for
    /// what is open comes to an end.
    #[test]
    fn what_no_open_place_covers_is_right_whatever_comes() {
        let mut past = [0; 2];
        for seed in 1..=60u64 {
            let mut rng = Rng(seed * 0x9e37_79b9);
            let (mut t, mut h, mut old) = (Trie::new(), Held::keeping([7; 20], 5), Trie::new());
            let (mut blocks, mut turned): (Vec<(Word, Trie, bool)>, bool) = (Vec::new(), false);
            let mut keys: Vec<Word> = (0..1 + rng.below(400)).map(|_| rng.key()).collect();
            // (some that part only near their end: their leaves are held whole by the nodes above them)
            for i in 0..keys.len() / 8 {
                let mut k = keys[i];
                k[31 - rng.below(3)] ^= 1 + rng.below(255) as u8;
                keys.push(k);
            }
            for number in 0..30 {
                let before = all(&t);
                for _ in 0..if number == 0 { keys.len() } else { rng.below(12) } {
                    let k = keys[rng.below(keys.len())];
                    match rng.below(4) {
                        0 => drop(t.remove(&k)),
                        _ => drop(t.insert(&k, &rng.value())),
                    }
                }
                // what is believed of it: nothing, all, or some with a lie among it
                let mut writes: Vec<(Word, Vec<u8>)> = Vec::new();
                if rng.below(3) > 0 {
                    writes = keys.iter().filter(|k| t.get(*k) != before.iter().find(|b| b.0 == **k).map(|b| &b.1[..])).map(|k| (*k, t.get(k).unwrap_or(&[]).to_vec())).collect();
                }
                if rng.below(3) == 0 {
                    writes.truncate(rng.below(writes.len() + 1));
                    writes.push((keys[rng.below(keys.len())], if rng.below(3) == 0 { Vec::new() } else { rng.value() }));
                }
                let (some, was) = ((0..rng.below(4)).map(|_| rng.key()).collect::<Vec<_>>(), h.whole());
                let shown_ = shown(&mut t, &some);
                h.lay(at(number), account(&mut t), &writes, &shown_).unwrap();
                assert_eq!(h.at(), Some(at(number)));
                right(&h, &t, &keys);
                if was && !std::mem::take(&mut turned) && before == all(&t) && writes.is_empty() {
                    assert!(h.whole(), "nothing changed");
                }
                // some of it is asked for; and proofs of the block before come late
                for _ in 0..rng.below(4) {
                    let some: Vec<Word> = h.wants().iter().take(1 + rng.below(20)).map(|p| rng.under(p)).collect();
                    let of = if rng.below(4) == 0 { &mut old } else { &mut t };
                    let shown_ = shown(of, &some);
                    h.give(&shown_).unwrap();
                    right(&h, &t, &keys);
                }
                // and pages: of this block or of the one before it, of a part of the keys, now and then with something wrong
                for _ in 0..rng.below(3) {
                    let same = rng.below(2) == 0;
                    let (a, b) = (rng.key(), rng.key());
                    let (from, next) = (a.min(b), Some(a.max(b)).filter(|_| rng.below(3) > 0));
                    let from = if rng.below(2) == 0 { [0; 32] } else { from };
                    let of = if same { &t } else { &old };
                    let mut slots: Vec<Slot> = all(of).into_iter().filter(|s| s.0 >= from && next.is_none_or(|n| s.0 < n)).map(|(key, value)| Slot { key, number: None, value }).collect();
                    if rng.below(3) == 0 && !slots.is_empty() {
                        let i = rng.below(slots.len());
                        if rng.below(2) == 0 { slots[i].value = vec![0x7f] } else { drop(slots.remove(i)) }
                    }
                    h.fill(&from, next.as_ref(), &slots, same);
                    right(&h, &t, &keys);
                }
                if rng.below(4) == 0 {
                    walked(&mut h, &mut t, &mut rng);
                    assert_eq!(right(&h, &t, &keys), 0);
                }
                // what was known when the copy left a block is known still, and it is that block's
                blocks.push((at(number).hash, copy(&t), h.whole()));
                for (n, (hash, was, whole)) in blocks.iter().rev().take(9).enumerate() {
                    for k in keys.iter().skip(rng.below(4)).step_by(4) {
                        match h.had(hash, k) {
                            Some(v) => assert_eq!(v, was.get(k).unwrap_or(&[]), "{n} blocks before {number}"),
                            None => assert!(!whole || n > 5, "it was whole {n} blocks ago"),
                        }
                    }
                    past[(*whole && n > 0) as usize] += h.had(hash, &keys[0]).is_some() as u32;
                }
                assert!(h.past.len() <= 5 && h.left == h.past.iter().map(|p| p.was.len()).sum::<usize>());
                old = copy(&t);
                // (the chain turns: the next block goes on from the one before this)
                if rng.below(6) == 0 && (1..29).contains(&number) {
                    (t, turned) = (copy(&blocks[blocks.len() - 2].1), true);
                }
            }
            walked(&mut h, &mut t, &mut rng);
        }
        assert!(past[0] > 1000 && past[1] > 1000, "{past:?}: of blocks at which some was open, and of ones at which nothing was");
    }

    /// What changed since is remembered up to so much: then the past blocks are known no more, and never told wrongly.
    #[test]
    fn past_blocks_are_known_for_as_long_as_little_changed_since() {
        let mut rng = Rng(3);
        let (mut t, mut h) = (Trie::new(), Held::keeping([7; 20], 3));
        let keys: Vec<Word> = (0..WAS + 5).map(|_| rng.key()).collect();
        for k in &keys {
            t.insert(k, &[1]);
        }
        let mut blocks = Vec::new();
        for number in 1..=6u64 {
            let writes: Vec<(Word, Vec<u8>)> = keys.iter().take(if number == 6 { keys.len() } else { 3 }).map(|k| (*k, vec![number as u8 + 1])).collect();
            for (k, v) in &writes {
                t.insert(k, v);
            }
            h.lay(at(number), account(&mut t), &writes, &Nodes::default()).unwrap();
            if number == 1 {
                // (nothing was held: that block was not known, and is not remembered as one that was)
                assert_eq!((h.whole(), h.unknown()), (false, 1.0));
                let all: Vec<Slot> = all(&t).into_iter().map(|(key, value)| Slot { key, number: None, value }).collect();
                h.fill(&[0; 32], None, &all, true);
            }
            assert!(h.whole() && h.unknown() == 0.0);
            blocks.push(at(number).hash);
            let knows = |i: usize| h.had(&blocks[i], &keys[0]).map(|v| v[0]);
            let known: Vec<Option<u8>> = (0..blocks.len()).map(knows).collect();
            match number {
                5 => assert_eq!(known, [None, Some(3), Some(4), Some(5), Some(6)], "the last three before it"),
                6 => assert_eq!(known, [None, None, None, None, None, Some(7)], "too much changed"),
                n => assert_eq!(known, (2..=n as u8 + 1).map(Some).collect::<Vec<_>>()),
            }
        }
        // the block it stands at laid again is no other block
        h.lay(at(6), account(&mut t), &[], &Nodes::default()).unwrap();
        assert!(h.whole() && h.past.is_empty());
        assert_eq!(h.had(&at(9).hash, &keys[0]), None, "a block that it never stood at");
    }

    /// What was written and no more: then the root alone says that all is right. If it was not all, only where it differs is asked for.
    #[test]
    fn writes_that_were_all_need_no_proof_and_others_only_that_of_what_differs() {
        let mut rng = Rng(5);
        let (mut t, mut h) = (Trie::new(), Held::new([7; 20]));
        while t.len() < 3000 {
            t.insert(&rng.key(), &rng.value());
        }
        h.lay(at(1), account(&mut t), &[], &Nodes::default()).unwrap();
        assert_eq!((h.whole(), h.places(), h.wants()), (false, 1, vec![vec![]]));
        let first = walked(&mut h, &mut t, &mut rng);
        assert!((3000..4500).contains(&first), "{first} keys for 3,000 slots");
        let have = all(&t);
        let writes: Vec<(Word, Vec<u8>)> = (0..9).map(|i| (have[i * 300].0, if i == 4 { Vec::new() } else { vec![i as u8 + 1] })).chain([(rng.key(), vec![5])]).collect();
        for (k, v) in &writes {
            if v.is_empty() { t.remove(k) } else { t.insert(k, v) };
        }
        h.lay(at(2), account(&mut t), &writes, &Nodes::default()).unwrap();
        assert!(h.whole() && h.root() == t.root());
        assert_eq!(h.moved().take(3).collect::<Vec<_>>(), [&writes[8].0, &writes[7].0, &writes[6].0], "one that is new is not among them");
        // one more was written than is believed, and another is believed wrongly
        let (one, other) = (have[17].0, have[2500].0);
        t.insert(&one, &[9]);
        h.lay(at(3), account(&mut t), &[(other, vec![9])], &shown(&mut t, &[one, other])).unwrap();
        assert!(h.whole(), "the proofs of both say it: {:?}", h.wants());
        t.insert(&one, &[8]);
        h.lay(at(4), account(&mut t), &[(other, vec![8])], &Nodes::default()).unwrap();
        let asked = walked(&mut h, &mut t, &mut rng);
        assert!(asked < 12, "{asked} keys for two slots");
        assert_eq!(right(&h, &t, &[]), 0);
        // nothing at all is left of it
        h.lay(at(5), Account::default(), &[], &Nodes::default()).unwrap();
        assert!(h.whole() && h.contract().storage.is_empty());
    }

    #[test]
    fn a_page_closes_what_it_has_right_and_nothing_else() {
        let mut rng = Rng(77);
        let mut t = Trie::new();
        while t.len() < 2000 {
            t.insert(&rng.key(), &rng.value());
        }
        let slots: Vec<Slot> = all(&t).into_iter().map(|(key, value)| Slot { key, number: None, value }).collect();
        // (some ways are known: so the root's children are)
        let some: Vec<Word> = (0..16).map(|n| rng.under(&[n])).collect();
        let begun = |t: &mut Trie| {
            let mut h = Held::new([7; 20]);
            h.lay(at(1), account(t), &[], &shown(t, &some)).unwrap();
            h
        };
        let mut h = begun(&mut t);
        let (n, before) = (h.tops().len(), h.contract().storage.len());
        assert_eq!(h.fill(&[0; 32], None, &slots, true), (2000 - before, 0));
        assert!(h.whole() && h.root() == t.root(), "{n} places closed");
        // a part of it: what lies within is closed, what does not is not
        let mut h = begun(&mut t);
        let (from, next) = (bound(&[3], 0), slots[slots.partition_point(|s| s.key < bound(&[9, 9], 0))].key);
        let part: Vec<Slot> = slots.iter().filter(|s| s.key >= from && s.key < next).cloned().collect();
        let (proved, other) = h.fill(&from, Some(&next), &part, true);
        assert!(other == 0 && proved > 500 && h.tops().iter().all(|p| p[0] < 3 || p[..] >= [9, 9][..]), "{proved} {other} {:?}", h.tops());
        right(&h, &t, &[]);
        // one left out, one made up, one changed: of the block itself what is around it is thrown away; of another it is a hint
        let lies: [&dyn Fn(&mut Vec<Slot>); 3] = [&|s| drop(s.remove(700)), &|s| s.insert(701, Slot { key: { let mut k = s[700].key; k[31] ^= 1; k }, number: None, value: vec![1] }), &|s| s[700].value = vec![0x7f]];
        for (i, lie) in lies.iter().enumerate() {
            let mut said = slots.clone();
            lie(&mut said);
            said.sort_by(|a, b| a.key.cmp(&b.key));
            let mut h = begun(&mut t);
            let (proved, other) = h.fill(&[0; 32], None, &said, true);
            assert_eq!((other, h.tops().len(), h.below(&h.tops()[0])), (1, 1, 0), "{i}");
            assert!(proved > 1900 - before);
            right(&h, &t, &[]);
            let mut h = begun(&mut t);
            assert_eq!((h.fill(&[0; 32], None, &said, false), h.places()), ((proved, 1), 1), "{i}");
            assert!(h.below(&h.tops()[0]) > 0);
            right(&h, &t, &[]);
            let asked = walked(&mut h, &mut t, &mut rng);
            assert!(asked < 8, "{asked} keys for one slot");
        }
    }

    #[test]
    fn a_few_keys_say_how_many_slots_there_are() {
        for (seed, n) in [(1, 0usize), (2, 1), (3, 7), (4, 560), (5, 4500), (6, 40_000), (7, 97_000)] {
            let mut rng = Rng(seed);
            let mut keys: Vec<Word> = (0..n).map(|_| rng.key()).collect();
            keys.sort();
            let mut t = Trie::from_sorted(keys.iter().map(|k| (Box::from(&k[..]), Box::from(&[5u8][..]))).collect()).unwrap();
            let mut c = Census::default();
            for i in 0..64u8 {
                let k = rng.under(&[i >> 2, (i & 3) << 2 | i >> 4]);
                c.count(&t.root(), &k, &shown(&mut t, &[k]));
            }
            let (about, least, most) = c.about();
            assert!(least <= n as f64 && n as f64 <= most.max(1.0), "{n}: {least:.0} to {most:.0}");
            assert!(n < 100 || (0.75..1.33).contains(&(about / n as f64)), "{n}: about {about:.0}");
            assert!(n < 1000 || most / least < 1.7, "{n}: {least:.0} to {most:.0}");
        }
    }

    #[test]
    fn a_page_is_read_only_as_what_comes_after_its_first_key() {
        let (one, two) = (keccak256(&[1; 32]), keccak256(&[2; 32]));
        let (one, two) = (one.min(two), one.max(two));
        let slot = |k: &Word, v: u8| format!("\"0x{}\":{{\"key\":null,\"value\":\"0x{}{v:02x}\"}}", crate::hex::hex(k), "00".repeat(31));
        let said = |s: &[String], next: Option<&Word>| format!("{{\"storage\":{{{}}},\"nextKey\":{}}}", s.join(","), next.map_or("null".into(), |n| format!("\"0x{}\"", crate::hex::hex(n))));
        let read = |text: String, from: &Word, most: usize| page(&text, from, most).map(|(s, n)| (s.iter().map(|s| (s.key, s.value.clone())).collect::<Vec<_>>(), n));
        let (a, b) = ((one, vec![5]), (two, vec![0x81, 0xc8]));
        assert_eq!(read(said(&[slot(&one, 5), slot(&two, 200)], None), &[0; 32], 9), Ok((vec![a.clone(), b.clone()], None)));
        assert_eq!(read(said(&[slot(&two, 200), slot(&one, 5)], None), &one, 2), Ok((vec![a.clone(), b], None)), "in whichever order it is written");
        assert_eq!(read(said(&[slot(&one, 5)], Some(&two)), &[0; 32], 1), Ok((vec![a], Some(two))));
        assert_eq!(read(said(&[], None), &one, 1), Ok((vec![], None)));
        let lies = |r: Result<_, Miss>| matches!(r, Err(Miss::False(_)));
        assert!(lies(read(said(&[slot(&one, 0)], None), &[0; 32], 9)), "nothing is no slot");
        assert!(lies(read(said(&[slot(&one, 5), slot(&two, 5)], None), &[0; 32], 1)), "more than were asked for");
        assert!(lies(read(said(&[slot(&one, 5)], None), &two, 9)), "before the first");
        assert!(lies(read(said(&[slot(&two, 5)], Some(&one)), &[0; 32], 9)) && lies(read(said(&[], Some(&one)), &one, 9)), "the next one is no later");
        assert!(lies(read(said(&[slot(&one, 5), slot(&one, 6)], None), &[0; 32], 9)), "twice");
        assert!(matches!(read("{\"storage\":null}".into(), &one, 1), Err(Miss::Broken(_))) && matches!(read("null".into(), &one, 1), Err(Miss::Broken(_))));
        // the number that comes with a slot is kept only where it is that slot's, and only of those that stand deep
        let mut h = Held::new([7; 20]);
        let s = |key: Word, number: Option<Word>| Slot { key, number, value: vec![1] };
        (h.remember(&s(keccak256(&[3; 32]), Some([3; 32]))), h.remember(&s(one, Some([3; 32]))), h.remember(&s(two, None)));
        assert_eq!((h.numbers.len(), h.number(&span(&keccak256(&[3; 32]), 0, 7))), (1, Some([3; 32])));
    }

    /// `cargo test --release -p evm-shard -- --ignored --nocapture what_a_slot_costs`
    #[test]
    #[ignore = "a measurement"]
    fn what_a_slot_costs_in_memory() {
        let resident = || std::fs::read_to_string("/proc/self/statm").unwrap().split(' ').nth(1).unwrap().parse::<u64>().unwrap() * 4096;
        for n in [100_000usize, 300_000] {
            let mut rng = Rng(9);
            let mut slots: Vec<Slot> = (0..n).map(|_| Slot { key: rng.key(), number: None, value: slot_rlp(&rng.key()) }).collect();
            slots.sort_by(|a, b| a.key.cmp(&b.key));
            let root = shard_trie::root_of(&subtree(&slots.iter().map(|s| Leaf { key: &s.key, value: &s.value }).collect::<Vec<_>>(), 0));
            let (before, mut h) = (resident(), Held::new([7; 20]));
            h.lay(at(1), Account { storage_root: root, ..Account::default() }, &[], &Nodes::default()).unwrap();
            assert_eq!(h.fill(&[0; 32], None, &slots, true), (n, 0));
            let t = std::time::Instant::now();
            assert_eq!(h.root(), root);
            println!("{n} slots: {:.0} bytes a slot; the root in {:.0} ms", (resident() - before) as f64 / n as f64, t.elapsed().as_secs_f64() * 1e3);
        }
    }
}
