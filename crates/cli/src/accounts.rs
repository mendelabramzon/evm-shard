//! The watched accounts kept true by a walk of the account trie (`snap/1`), instead of a proof for each.
//!
//! A proof of one account is the eight or so nodes from the state root down to it; for hundreds of watched contracts
//! that is most of a megabyte a block, nearly all of it nodes that did not change or were sent a hundred times. The
//! walk asks only for what moved: from the new state root down, along the ways to the watched accounts, a node is
//! asked for only if its parent names it by another hash than the one remembered at that place. A remembered hash
//! met again proves everything below it is as it was. A block that touched three of two hundred watched contracts
//! costs the root, the sixteen below it, and the ways to those three.
//!
//! What is remembered is changed only by a walk that reached its end: one cut short leaves everything as it was.

use crate::sync::Miss;
use shard_base::keccak::keccak256;
use shard_state::Account;
use shard_trie::nibbles::{at, compact, span, starts_with};
use shard_trie::node::{decode, Node};
use shard_trie::Link;
use std::collections::BTreeMap;

/// Trie nodes asked for in one request.
const BATCH: usize = 384;

/// What is remembered of the account trie: the hash of the node at each place on a watched account's way, and each
/// watched account as the state last walked has it.
#[derive(Default)]
pub struct Ways {
    known: BTreeMap<Vec<u8>, [u8; 32]>,
    /// By the order of the keys walked: the account (`None`: the state has none there). Empty before the first walk.
    pub accounts: Vec<Option<Account>>,
}

impl Ways {
    /// The places remembered on the way to a watched account, from the root down.
    pub fn way(&self, key: &[u8; 32]) -> Vec<Vec<u8>> {
        (0..=64).map(|d| span(key, 0, d)).filter(|at| self.known.contains_key(at)).collect()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Walked {
    pub rounds: u32,
    pub nodes: u32,
    pub bytes: u64,
    /// Watched accounts the walk came down to (the rest lie under a hash that did not move).
    pub reached: u32,
}

struct Step {
    path: Vec<u8>,
    hash: [u8; 32],
    /// The watched keys (by index) that lie under it.
    keys: Vec<usize>,
}

struct Walk<'a> {
    keys: &'a [[u8; 32]],
    old: &'a BTreeMap<Vec<u8>, [u8; 32]>,
    /// Nodes visited: where, their hash (none for one held inside its parent), and the places below that were found
    /// unmoved (what is remembered under those stays).
    visited: Vec<(Vec<u8>, Option<[u8; 32]>, Vec<Vec<u8>>)>,
    found: Vec<(usize, Option<Account>)>,
    next: Vec<Step>,
}

impl Walk<'_> {
    /// What the trie names at `path`, for the watched `keys` under it. Returns whether it was found unmoved.
    fn link(&mut self, path: Vec<u8>, l: &Link, keys: Vec<usize>) -> Result<bool, Miss> {
        match l {
            Link::None => self.found.extend(keys.into_iter().map(|i| (i, None))),
            Link::Hash(h) if self.old.get(&path) == Some(h) => return Ok(true),
            Link::Hash(h) => self.next.push(Step { path, hash: *h, keys }),
            Link::Raw(raw) => self.node(path, None, raw, keys)?,
        }
        Ok(false)
    }

    fn node(&mut self, path: Vec<u8>, hash: Option<[u8; 32]>, raw: &[u8], keys: Vec<usize>) -> Result<(), Miss> {
        let (depth, mut unmoved) = (path.len(), Vec::new());
        match decode(raw).ok_or(Miss::Bad("a trie node that does not read"))? {
            Node::Leaf { path: rest, value } => {
                if depth + rest.len() != 64 {
                    return Err(Miss::Bad("a leaf that is not an account's"));
                }
                let account = Account::read(&value).ok_or(Miss::Bad("an account that does not read"))?;
                for i in keys {
                    let here = starts_with(&self.keys[i], depth, &rest);
                    self.found.push((i, here.then(|| account.clone())));
                }
            }
            Node::Ext { path: run, child } => {
                if depth + run.len() >= 64 {
                    return Err(Miss::Bad("a run of nibbles past an account's key"));
                }
                let (on, off): (Vec<usize>, Vec<usize>) = keys.into_iter().partition(|i| starts_with(&self.keys[*i], depth, &run));
                self.found.extend(off.into_iter().map(|i| (i, None)));
                let below = [&path[..], &run[..]].concat();
                if !on.is_empty() && self.link(below.clone(), &child, on)? {
                    unmoved.push(below);
                }
            }
            Node::Branch(kids) => {
                if depth >= 64 {
                    return Err(Miss::Bad("a branch below an account's key"));
                }
                for (n, kid) in kids.iter().enumerate() {
                    let under: Vec<usize> = keys.iter().copied().filter(|i| at(&self.keys[*i], depth) as usize == n).collect();
                    if under.is_empty() {
                        continue;
                    }
                    let mut below = path.clone();
                    below.push(n as u8);
                    if self.link(below.clone(), kid, under)? {
                        unmoved.push(below);
                    }
                }
            }
        }
        self.visited.push((path, hash, unmoved));
        Ok(())
    }
}

/// Brings `ways` to the state under `root` for the accounts at `keys` (the same keys, in the same order, as every
/// walk before). `fetch` hands over the trie nodes standing at the places asked (compact paths), those it has, in
/// the order asked; it is told the hash each must have.
pub fn walk(root: &[u8; 32], keys: &[[u8; 32]], ways: &mut Ways, fetch: &mut dyn FnMut(&[Vec<u8>], &[[u8; 32]]) -> Result<(Vec<Vec<u8>>, u64), Miss>) -> Result<Walked, Miss> {
    let mut w = Walk { keys, old: &ways.known, visited: Vec::new(), found: Vec::new(), next: Vec::new() };
    let (mut done, first) = (Walked::default(), ways.accounts.len() != keys.len());
    if !first && ways.known.get(&[][..]) == Some(root) {
        return Ok(done);
    }
    // (a first walk remembers nothing: every way is walked to its end)
    let empty = BTreeMap::new();
    if first {
        w.old = &empty;
    }
    let mut level = vec![Step { path: Vec::new(), hash: *root, keys: (0..keys.len()).collect() }];
    let mut empty_handed = 0;
    while !level.is_empty() {
        let take = level.len().min(BATCH);
        let asked: Vec<Vec<u8>> = level[..take].iter().map(|s| compact(&s.path, false)).collect();
        let hashes: Vec<[u8; 32]> = level[..take].iter().map(|s| s.hash).collect();
        let (got, bytes) = fetch(&asked, &hashes)?;
        (done.rounds, done.bytes) = (done.rounds + 1, done.bytes + bytes);
        // what came is set against what was asked by its hash, in order: a node the peer lacks leaves a gap
        let (mut i, mut had, mut missed) = (0, 0, Vec::new());
        let mut batch: Vec<Option<Step>> = level.drain(..take).map(Some).collect();
        for raw in got.iter().filter(|r| !r.is_empty()) {
            let hash = keccak256(raw);
            let Some(k) = (i..take).find(|k| batch[*k].as_ref().is_some_and(|s| s.hash == hash)) else { return Err(Miss::Bad("a trie node that was not asked for")) };
            missed.extend(batch[i..k].iter_mut().filter_map(Option::take));
            let s = batch[k].take().unwrap();
            w.node(s.path, Some(s.hash), raw, s.keys)?;
            (done.nodes, had, i) = (done.nodes + 1, had + 1, k + 1);
        }
        missed.extend(batch[i..].iter_mut().filter_map(Option::take));
        empty_handed = if had == 0 { empty_handed + 1 } else { 0 };
        if empty_handed == 2 {
            return Err(Miss::NoState);
        }
        // those not given are asked again, before what lies below
        missed.append(&mut level);
        level = missed;
        if level.is_empty() {
            level = std::mem::take(&mut w.next);
        }
    }
    // the walk reached its end: what it saw is remembered. The root was visited, so every place remembered lies
    // under a node visited: it stays only if it is at or under a place found unmoved (all below such a place is as
    // it was); the rest was of a trie that is no more, and the nodes visited take its place
    let (visited, found) = (w.visited, w.found);
    if first {
        ways.known.clear();
        ways.accounts = vec![None; keys.len()];
    }
    let mut unmoved: Vec<&Vec<u8>> = visited.iter().flat_map(|(_, _, u)| u.iter()).collect();
    unmoved.sort();
    ways.known.retain(|k, _| {
        // the unmoved places are no beginning of one another: the one that could begin `k` is the last not after it
        let i = unmoved.partition_point(|u| u.as_slice() <= k.as_slice());
        i > 0 && k.starts_with(unmoved[i - 1])
    });
    for (path, hash, _) in &visited {
        if let Some(h) = hash {
            ways.known.insert(path.clone(), *h);
        }
    }
    done.reached = found.len() as u32;
    for (i, account) in found {
        ways.accounts[i] = account;
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use shard_trie::nibbles::from_compact;
    use shard_trie::Trie;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn key(&mut self) -> [u8; 32] {
            keccak256(&self.next().to_le_bytes())
        }
        fn account(&mut self) -> Account {
            Account { nonce: self.next() % 1000, balance: vec![1 + (self.next() % 200) as u8, 7], storage_root: self.key(), code_hash: self.key() }
        }
    }

    /// A node of the network, as far as the walk knows one: the trie nodes at the places asked.
    fn serve(t: &mut Trie, asked: &[Vec<u8>]) -> Result<(Vec<Vec<u8>>, u64), Miss> {
        let nodes: Vec<Vec<u8>> = asked.iter().filter_map(|c| t.node_at(&from_compact(c).unwrap().0)).collect();
        let bytes = nodes.iter().map(|n| n.len() as u64).sum();
        Ok((nodes, bytes))
    }

    /// Every node of the trie that stands on the way to a watched key, by its place: what a walk that forgot
    /// nothing would know.
    fn on_the_ways(t: &mut Trie, keys: &[[u8; 32]]) -> BTreeMap<Vec<u8>, [u8; 32]> {
        let mut all = BTreeMap::new();
        for k in keys {
            for depth in 0..=64 {
                let path = shard_trie::nibbles::span(k, 0, depth);
                if let Link::Hash(h) = t.link_at(&path) {
                    all.insert(path, h);
                }
            }
        }
        all
    }

    #[test]
    fn watched_accounts_follow_the_trie_by_the_nodes_that_moved_and_no_others() {
        let (mut rng, mut t, mut all) = (Rng(77), Trie::new(), Vec::new());
        for _ in 0..3000 {
            let (k, a) = (rng.key(), rng.account());
            t.insert(&k, &a.rlp());
            all.push(k);
        }
        // watched: 80 accounts the trie has, 5 it has not
        let mut keys: Vec<[u8; 32]> = all.iter().step_by(37).take(80).copied().collect();
        keys.extend((0..5).map(|_| rng.key()));
        let truth = |t: &Trie, keys: &[[u8; 32]]| -> Vec<Option<Account>> { keys.iter().map(|k| t.get(k).map(|v| Account::read(v).unwrap())).collect() };
        let mut ways = Ways::default();
        let first = walk(&t.root(), &keys, &mut ways, &mut |asked, _| serve(&mut t, asked)).unwrap();
        assert_eq!(ways.accounts, truth(&t, &keys));
        assert_eq!(first.reached, 85);
        // the same root again: nothing is asked
        assert_eq!(walk(&t.root(), &keys, &mut ways, &mut |_, _| panic!("nothing moved")), Ok(Walked::default()));
        let (mut asked_before, mut stood) = (first.nodes, on_the_ways(&mut t, &keys));
        assert_eq!(first.nodes as usize, stood.len(), "a first walk asks for every node on the watched ways");
        for round in 0..40 {
            // a block: some watched accounts change, one goes, one of the absent appears; many others change, come and go
            for j in 0..3 {
                let k = keys[(round * 7 + j * 13) % 80];
                t.insert(&k, &rng.account().rlp());
            }
            if round % 5 == 1 {
                t.remove(&keys[(round * 3) % 80]);
            }
            if round % 7 == 2 {
                t.insert(&keys[80 + round % 5], &rng.account().rlp());
            }
            for _ in 0..60 {
                let k = all[(rng.next() % 3000) as usize];
                match rng.next() % 4 {
                    0 if !keys.contains(&k) => {
                        t.remove(&k);
                    }
                    _ if !keys.contains(&k) => {
                        t.insert(&k, &rng.account().rlp());
                    }
                    _ => {}
                }
                t.insert(&rng.key(), &rng.account().rlp());
            }
            let root = t.root();
            // a walk cut short after its first answer changes nothing of what is remembered ...
            if round % 4 == 0 {
                let (mut calls, before) = (0, ways.accounts.clone());
                let cut = walk(&root, &keys, &mut ways, &mut |asked, _| {
                    calls += 1;
                    if calls > 1 {
                        return Err(Miss::NoState);
                    }
                    serve(&mut t, asked)
                });
                assert_eq!(cut, Err(Miss::NoState));
                assert_eq!(ways.accounts, before);
            }
            // ... and the whole walk brings every watched account to the new state, asking far less than a first walk
            let w = walk(&root, &keys, &mut ways, &mut |asked, hashes| {
                // the hashes told are the hashes of the nodes at the places asked
                let got = serve(&mut t, asked)?;
                for (n, h) in got.0.iter().zip(hashes) {
                    assert_eq!(keccak256(n), *h);
                }
                Ok(got)
            })
            .unwrap();
            assert_eq!(ways.accounts, truth(&t, &keys), "round {round}");
            assert!(w.nodes < first.nodes, "round {round}: {} nodes against {} at first", w.nodes, first.nodes);
            // nothing that did not move is asked for: a walk straight after asks for nothing, and this one asked for
            // exactly the nodes on the watched ways that are not what stood at their place before
            assert_eq!(walk(&root, &keys, &mut ways, &mut |_, _| panic!("nothing moved")), Ok(Walked::default()));
            let now = on_the_ways(&mut t, &keys);
            let moved = now.iter().filter(|(path, hash)| stood.get(*path) != Some(*hash)).count();
            assert_eq!(w.nodes as usize, moved, "round {round}: the nodes asked for are the nodes that moved");
            stood = now;
            asked_before = asked_before.max(w.nodes);
        }
        assert_eq!(asked_before, first.nodes);
        // a node that gives nothing, twice: the state is not held there
        let mut other = Trie::new();
        other.insert(&keys[0], &rng.account().rlp());
        assert_eq!(walk(&other.root(), &keys, &mut ways, &mut |_, _| Ok((Vec::new(), 0))), Err(Miss::NoState));
        // a node that was not asked for
        assert_eq!(walk(&other.root(), &keys, &mut ways, &mut |_, _| Ok((vec![vec![0xc1, 0x80]], 2))), Err(Miss::Bad("a trie node that was not asked for")));
        assert_eq!(ways.accounts, truth(&t, &keys));
    }
}
