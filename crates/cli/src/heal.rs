//! A contract's storage brought from what is held to what a newer state root commits to, by trie nodes (`snap/1`).
//!
//! The newer storage trie is walked from its root; at every child the name the newer trie gives it is set against
//! the name of what is held at the same place. The same name: the same slots below, nothing is asked. Another: the
//! node is asked for, checked by its hash (the parent's word for it), and walked in turn. So a block that changed
//! three slots of a hundred thousand costs the nodes on three ways down, a level a round trip -- and no transaction
//! is run. What the walk meets is made true of the copy: a leaf sets its slot, an absent child clears all that was
//! held under it.
//!
//! It needs nothing but two roots: it heals a copy that is one block old or a hundred, or one that sat on a block
//! the chain then left.

use crate::sync::{Miss, WAIT};
use shard_base::keccak::keccak256;
use shard_net::Peer;
use shard_state::Contract;
use shard_trie::nibbles::{compact, pack};
use shard_trie::node::{decode, Node};
use shard_trie::{Link, EMPTY_ROOT};

/// Nodes asked for in one request, of all contracts together: the nodes that serve look up no more than 1,024.
const BATCH: usize = 384;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Healed {
    /// Requests made (a level of the trie each, unless a level is wider than a request).
    pub rounds: u32,
    /// Trie nodes received and walked, and their bytes.
    pub nodes: u32,
    pub bytes: u64,
    /// Slots set (new, or to another value) and slots that went.
    pub set: u32,
    pub removed: u32,
}

type Wanted = Vec<(Vec<u8>, [u8; 32])>;

/// One thing a walk found must be done to a contract's storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Every slot whose key begins with `under` (nibbles) goes, but those that also begin with `keep`.
    Clear { under: Vec<u8>, keep: Option<Vec<u8>> },
    /// The slot at `key` holds `value`.
    Set { key: [u8; 32], value: Vec<u8> },
}

/// A slot's key (as the chain keys it: the hash of its number) and what it holds now (`None`: nothing).
pub type Change = ([u8; 32], Option<Vec<u8>>);

/// What the newer trie names at `at` (nibbles from the root), set against what is held there.
fn link(c: &Contract, at: &[u8], l: &Link, next: &mut Wanted, ops: &mut Vec<Op>) -> Result<(), Miss> {
    match l {
        Link::None => ops.push(Op::Clear { under: at.to_vec(), keep: None }),
        _ if c.storage.link_at_ro(at) == *l => {}
        Link::Hash(hash) => next.push((at.to_vec(), *hash)),
        Link::Raw(raw) => node(c, at, raw, next, ops)?,
    }
    Ok(())
}

/// A node of the newer trie, standing at `at`: what it asks of the copy.
fn node(c: &Contract, at: &[u8], raw: &[u8], next: &mut Wanted, ops: &mut Vec<Op>) -> Result<(), Miss> {
    match decode(raw).ok_or(Miss::Bad("a trie node that does not read"))? {
        Node::Leaf { path, value } => {
            let full = [at, &path[..]].concat();
            if full.len() != 64 {
                return Err(Miss::Bad("a leaf that is not a slot's"));
            }
            // the one key the newer trie has under here
            ops.push(Op::Clear { under: at.to_vec(), keep: Some(full.clone()) });
            ops.push(Op::Set { key: pack(&full).try_into().unwrap(), value });
        }
        Node::Ext { path, child } => {
            let below = [at, &path[..]].concat();
            if below.len() >= 64 {
                return Err(Miss::Bad("a run of nibbles past a slot's key"));
            }
            ops.push(Op::Clear { under: at.to_vec(), keep: Some(below.clone()) });
            link(c, &below, &child, next, ops)?;
        }
        Node::Branch(kids) => {
            if at.len() >= 64 {
                return Err(Miss::Bad("a branch below a slot's key"));
            }
            let mut below = at.to_vec();
            below.push(0);
            for (n, kid) in kids.iter().enumerate() {
                *below.last_mut().unwrap() = n as u8;
                link(c, &below, kid, next, ops)?;
            }
        }
    }
    Ok(())
}

/// One contract's walk: the nodes of the level being asked for, and those of the level below found so far.
struct Job<'a> {
    c: &'a Contract,
    left: Wanted,
    next: Wanted,
    ops: Vec<Op>,
    h: Healed,
}

/// What must be done to each contract's storage to bring it to the storage root beside it (the one its account
/// names in the state under `root`) -- found by walking, changing nothing: whoever reads the contracts meanwhile
/// reads them as they were. All contracts are walked together: a request carries the nodes wanted of every one of
/// them, so the round trips are those of the deepest walk, not the sum of all.
pub fn plan_all(p: &mut Peer, root: &[u8; 32], contracts: &[(&Contract, [u8; 32])]) -> Result<Vec<(Vec<Op>, Healed)>, Miss> {
    plan_with(
        &mut |sets, _| {
            let before = p.received;
            let got = p.trie_nodes(root, &sets, WAIT)?;
            Ok((got, p.received - before))
        },
        contracts,
    )
}

/// The trie nodes at the places asked (a set an account: its hash, then the compact places in its storage trie),
/// those the node has, in the order asked; and the bytes they took. Told the hash each node must have, in order.
pub type Fetch<'a> = &'a mut dyn FnMut(Vec<Vec<Vec<u8>>>, Vec<[u8; 32]>) -> Result<(Vec<Vec<u8>>, u64), Miss>;

/// [`plan_all`], the nodes asked for by `fetch` (a session, or several raced).
pub fn plan_with(fetch: Fetch, contracts: &[(&Contract, [u8; 32])]) -> Result<Vec<(Vec<Op>, Healed)>, Miss> {
    let mut jobs: Vec<Job> = contracts.iter().map(|(c, _)| Job { c, left: Wanted::new(), next: Wanted::new(), ops: Vec::new(), h: Healed::default() }).collect();
    for (j, (_, want)) in jobs.iter_mut().zip(contracts) {
        if *want == EMPTY_ROOT {
            j.ops.push(Op::Clear { under: Vec::new(), keep: None });
        } else if j.c.storage.link_at_ro(&[]) != Link::Hash(*want) {
            j.next.push((Vec::new(), *want));
        }
    }
    let mut empty_handed = 0;
    loop {
        // a contract whose level is done goes a level down
        for j in jobs.iter_mut().filter(|j| j.left.is_empty()) {
            j.left = std::mem::take(&mut j.next);
        }
        // one request: for each contract its hash, then the places of the nodes wanted of it
        let (mut sets, mut asked, mut room) = (Vec::new(), Vec::new(), BATCH);
        for (i, j) in jobs.iter_mut().enumerate() {
            let take = j.left.len().min(room);
            if take == 0 {
                continue;
            }
            let mut set = vec![j.c.key.to_vec()];
            set.extend(j.left[..take].iter().map(|(at, _)| compact(at, false)));
            sets.push(set);
            asked.extend(j.left.drain(..take).map(|(at, hash)| (i, at, hash)));
            room -= take;
        }
        if asked.is_empty() {
            break;
        }
        let hashes: Vec<[u8; 32]> = asked.iter().map(|(_, _, h)| *h).collect();
        let (got, bytes) = fetch(sets, hashes)?;
        // what came is set against what was asked by its hash, in order: a node the peer lacks leaves a gap
        let (mut i, mut had, mut seen) = (0, 0u32, vec![false; jobs.len()]);
        for raw in got.iter().filter(|r| !r.is_empty()) {
            let hash = keccak256(raw);
            let Some(k) = (i..asked.len()).find(|k| asked[*k].2 == hash) else { return Err(Miss::Bad("a trie node that was not asked for")) };
            // those passed over were not given: asked again
            for (ji, at, hash) in asked.drain(i..k) {
                jobs[ji].left.push((at, hash));
            }
            let (ji, at, _) = asked[i].clone();
            let j = &mut jobs[ji];
            node(j.c, &at, raw, &mut j.next, &mut j.ops)?;
            (j.h.nodes, had, i, seen[ji]) = (j.h.nodes + 1, had + 1, i + 1, true);
        }
        for (ji, at, hash) in asked.drain(i..) {
            jobs[ji].left.push((at, hash));
        }
        // the request's bytes and its round trip are counted to every contract that had a node in it
        let sharers = seen.iter().filter(|s| **s).count().max(1) as u64;
        for (j, _) in jobs.iter_mut().zip(&seen).filter(|(_, s)| **s) {
            (j.h.rounds, j.h.bytes) = (j.h.rounds + 1, j.h.bytes + bytes / sharers);
        }
        empty_handed = if had == 0 { empty_handed + 1 } else { 0 };
        if empty_handed == 2 {
            return Err(Miss::NoState);
        }
    }
    Ok(jobs.into_iter().map(|j| (j.ops, j.h)).collect())
}

/// Does to a contract's storage what a walk found, and holds the result to the storage root `want`. Returns the
/// slots that changed. (A result that is not the root leaves the storage as it came out: the next walk mends it.)
pub fn apply(c: &mut Contract, ops: &[Op], want: [u8; 32], h: &mut Healed) -> Result<Vec<Change>, Miss> {
    let mut changes = Vec::new();
    for op in ops {
        match op {
            Op::Clear { under, keep } => {
                for k in c.storage.remove_under(under, keep.as_deref()) {
                    h.removed += 1;
                    changes.push((k[..].try_into().unwrap(), None));
                }
            }
            Op::Set { key, value } => {
                if c.storage.insert(key, value) {
                    h.set += 1;
                    changes.push((*key, Some(value.clone())));
                }
            }
        }
    }
    if c.storage.root() != want {
        return Err(Miss::Bad("healed, and the root is another"));
    }
    Ok(changes)
}

/// Brings each contract's storage to the storage root beside it: [`plan_all`], then [`apply`] to each.
pub fn heal_all(p: &mut Peer, root: &[u8; 32], mut contracts: Vec<(&mut Contract, [u8; 32])>) -> Result<Vec<Healed>, Miss> {
    let plans = {
        let read: Vec<(&Contract, [u8; 32])> = contracts.iter().map(|(c, want)| (&**c, *want)).collect();
        plan_all(p, root, &read)?
    };
    let mut done = Vec::with_capacity(plans.len());
    for ((c, want), (ops, mut h)) in contracts.iter_mut().zip(plans) {
        apply(c, &ops, *want, &mut h)?;
        done.push(h);
    }
    Ok(done)
}
