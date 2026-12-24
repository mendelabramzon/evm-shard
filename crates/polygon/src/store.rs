//! What Heimdall keeps, proved: a value under a key of one of its stores, up to the one root of all of them, which every header
//! names ([`crate::Header::app`]).
//!
//! The proof is two climbs (ICS 23): from the value to the root of its store's own tree (IAVL), and from there, under the store's
//! name, to the root of all stores. What the proof says of how it is to be hashed is not looked at: the hashing is done as those
//! trees do it, and every step must have the shape of a node of such a tree -- a leaf can then not be passed off as a branch,
//! nor a key be cut in another place.

use crate::pb::{read_varint, varint, Fields};
use crate::{sha, Root};

/// The value that `proof` (the two climbs) has under a key of a store, and the root that it leads to.
pub fn proved<'a>(store: &str, key: &[u8], proof: [&'a [u8]; 2]) -> Option<(&'a [u8], Root)> {
    let (value, root) = climb(proof[0], key, |p| p.first() == Some(&0) && iavl(p).is_some_and(<[u8]>::is_empty), iavl_branch)?;
    let (held, top) = climb(proof[1], store.as_bytes(), |p| p == [0], |before, after| (before == [1] && after.len() == 32) || (before.len() == 33 && before[0] == 1 && after.is_empty()))?;
    (held == root).then_some((value, top))
}

/// One climb: the value the proof has for `key`, and the root over it. `leaf` and `branch` say whether what stands before a
/// key, and before and after a child's hash, has the tree's shape.
fn climb<'a>(proof: &'a [u8], key: &[u8], leaf: fn(&[u8]) -> bool, branch: fn(&[u8], &[u8]) -> bool) -> Option<(&'a [u8], Root)> {
    let proof = Fields::read(Fields::read(proof)?.bytes(1))?;
    let (value, prefix) = (proof.bytes(2), Fields::read(proof.bytes(3))?.bytes(5));
    if proof.bytes(1) != key || !leaf(prefix) {
        return None;
    }
    let mut length = Vec::new();
    varint(key.len() as u64, &mut length);
    let mut at = sha(&[prefix, &length, key, &[32], &sha(&[value])]);
    for step in proof.each(4) {
        let step = Fields::read(step)?;
        let (before, after) = (step.bytes(2), step.bytes(3));
        if !branch(before, after) {
            return None;
        }
        at = sha(&[before, &at, after]);
    }
    Some((value, at))
}

/// An IAVL node begins with three numbers -- its height (zero for a leaf alone), how many leaves it has, its version --: what
/// follows them.
fn iavl(prefix: &[u8]) -> Option<&[u8]> {
    (0..3).try_fold(prefix, |rest, _| read_varint(rest).map(|(_, r)| r))
}

/// Then a branch has both its children's hashes, each with its length before it.
fn iavl_branch(before: &[u8], after: &[u8]) -> bool {
    let Some(rest) = iavl(before) else { return false };
    let left = rest == [32] && after.len() == 33 && after[0] == 32;
    let right = rest.len() == 34 && rest[0] == 32 && rest[33] == 32 && after.is_empty();
    before[0] != 0 && (left || right)
}
