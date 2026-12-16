//! One key against a root: the nodes from the root down to the key say what the trie holds there -- or that it holds
//! nothing there (the way ends at a node that leads elsewhere, or at no child).
//!
//! A node is taken only where its parent names it by its hash, so nothing a peer adds to a proof can change what is
//! read; a proof that lacks a node on the way is refused, never read as "nothing there".

use crate::nibbles::{at, starts_with, tail};
use crate::node::{decode, Link, Node};
use crate::{Bad, EMPTY_ROOT};
use shard_base::keccak::keccak256;
use std::collections::HashMap;

/// A proof's nodes by their hashes.
pub fn index(proof: &[Vec<u8>]) -> HashMap<[u8; 32], &[u8]> {
    proof.iter().map(|n| (keccak256(n), n.as_slice())).collect()
}

/// What the trie under `root` holds at `key` (`None`: nothing), by the nodes of `proof` (in any order).
pub fn get(root: &[u8; 32], key: &[u8], proof: &[Vec<u8>]) -> Result<Option<Vec<u8>>, Bad> {
    if *root == EMPTY_ROOT {
        return Ok(None);
    }
    let db = index(proof);
    let (mut link, mut depth) = (Link::Hash(*root), 0);
    loop {
        let node = match &link {
            Link::None => return Ok(None),
            Link::Hash(h) => decode(db.get(h).ok_or(Bad::MissingNode)?),
            Link::Raw(r) => decode(r),
        };
        match node.ok_or(Bad::BadNode)? {
            Node::Branch(kids) => {
                if depth >= key.len() * 2 {
                    return Err(Bad::BadNode);
                }
                link = kids[at(key, depth) as usize].clone();
                depth += 1;
            }
            Node::Ext { path, child } => {
                if !starts_with(key, depth, &path) {
                    return Ok(None);
                }
                depth += path.len();
                link = child;
            }
            Node::Leaf { path, value } => return Ok((tail(key, depth) == path).then_some(value)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Rng;
    use crate::Trie;

    #[test]
    fn a_key_is_proved_present_or_absent_and_a_proof_cut_short_proves_nothing() {
        let (mut rng, mut t) = (Rng(7), Trie::new());
        let keys: Vec<[u8; 32]> = (0..300).map(|_| rng.key()).collect();
        for k in &keys {
            t.insert(k, &rng.value());
        }
        let root = t.root();
        for k in keys.iter().take(40) {
            let proof = t.prove(k);
            assert_eq!(t.prove_ro(k), proof, "a reader's proof is the same");
            assert_eq!(get(&root, k, &proof), Ok(t.get(k).map(|v| v.to_vec())));
            // in any order, with strangers among them
            let mut mixed: Vec<Vec<u8>> = proof.iter().rev().cloned().collect();
            mixed.push(vec![0xc0]);
            assert_eq!(get(&root, k, &mixed), Ok(t.get(k).map(|v| v.to_vec())));
            // without its last node, or against another root
            assert_eq!(get(&root, k, &proof[..proof.len() - 1]), Err(Bad::MissingNode));
            assert_eq!(get(&[1u8; 32], k, &proof), Err(Bad::MissingNode));
            // a node changed is a node missing
            let mut forged = proof.clone();
            let n = forged.len() - 1;
            let m = forged[n].len() - 1;
            forged[n][m] ^= 1;
            assert_eq!(get(&root, k, &forged), Err(Bad::MissingNode));
        }
        for _ in 0..40 {
            let absent = rng.key();
            assert_eq!(get(&root, &absent, &t.prove(&absent)), Ok(None));
        }
        assert_eq!(get(&EMPTY_ROOT, &keys[0], &[]), Ok(None));
    }
}
