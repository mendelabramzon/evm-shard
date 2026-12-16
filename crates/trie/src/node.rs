//! A trie's nodes: read from their RLP, written back, and built for a set of keys.
//!
//! * a branch: sixteen children, one a nibble (and a value, empty where keys have one length);
//! * an extension: a run of nibbles all keys below it share, and the one child they lead to (always a branch);
//! * a leaf: the rest of one key's nibbles, and its value.
//!
//! A parent names a child by the Keccak-256 of its RLP -- or, when that RLP is under 32 bytes, by holding it whole.
//! The root is always named by its hash.

use crate::nibbles::{at, common, compact, from_compact, span, tail};
use crate::EMPTY_ROOT;
use cochain_core::keccak::keccak256;
use cochain_evm::rlp;

/// How a node is named where its parent holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Link {
    /// No child there.
    #[default]
    None,
    Hash([u8; 32]),
    /// A node of under 32 bytes, held whole: its RLP.
    Raw(Vec<u8>),
}

impl Link {
    /// The name of the node whose RLP is `node`.
    pub fn of(node: Vec<u8>) -> Link {
        if node.len() < 32 {
            Link::Raw(node)
        } else {
            Link::Hash(keccak256(&node))
        }
    }

    pub fn is_none(&self) -> bool {
        matches!(self, Link::None)
    }

    /// As an item of the parent's list, appended to `out`.
    pub fn put(&self, out: &mut Vec<u8>) {
        match self {
            Link::None => out.push(0x80),
            Link::Hash(h) => {
                out.push(0xa0);
                out.extend_from_slice(h);
            }
            Link::Raw(r) => out.extend_from_slice(r),
        }
    }

    fn read(it: &rlp::Item) -> Option<Link> {
        if it.list {
            return (it.raw.len() < 32).then(|| Link::Raw(it.raw.to_vec()));
        }
        match it.body.len() {
            0 => Some(Link::None),
            32 => Some(Link::Hash(it.body.try_into().unwrap())),
            _ => None,
        }
    }
}

/// The root a trie has when `link` names its top node.
pub fn root_of(link: &Link) -> [u8; 32] {
    match link {
        Link::None => EMPTY_ROOT,
        Link::Hash(h) => *h,
        Link::Raw(r) => keccak256(r),
    }
}

/// A node read from its RLP. Paths are nibbles, one a byte.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Branch(Box<[Link; 16]>),
    Ext { path: Vec<u8>, child: Link },
    Leaf { path: Vec<u8>, value: Vec<u8> },
}

/// The node `raw` is. `None`: not a node, or one that a trie of keys of one length does not have (a branch with a
/// value, an extension to nowhere, a leaf without a value).
pub fn decode(raw: &[u8]) -> Option<Node> {
    let (list, rest) = rlp::item(raw)?;
    if !list.list || !rest.is_empty() {
        return None;
    }
    let (mut f, mut items) = (list.body, Vec::with_capacity(17));
    while !f.is_empty() {
        if items.len() == 17 {
            return None;
        }
        items.push(rlp::take(&mut f)?);
    }
    match items.len() {
        17 => {
            if !items[16].bytes()?.is_empty() {
                return None;
            }
            let mut kids: Box<[Link; 16]> = Default::default();
            for (k, it) in kids.iter_mut().zip(&items) {
                *k = Link::read(it)?;
            }
            Some(Node::Branch(kids))
        }
        2 => {
            let (path, leaf) = from_compact(items[0].bytes()?)?;
            if leaf {
                let value = items[1].bytes()?;
                (!value.is_empty()).then(|| Node::Leaf { path, value: value.to_vec() })
            } else {
                let child = Link::read(&items[1])?;
                (!path.is_empty() && !child.is_none()).then_some(Node::Ext { path, child })
            }
        }
        _ => None,
    }
}

fn list_of(items: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(items.len() + 3);
    rlp::put_list(items, &mut out);
    out
}

/// A leaf's RLP: the `rest` of its key's nibbles, its value.
pub fn leaf(rest: &[u8], value: &[u8]) -> Vec<u8> {
    let mut items = Vec::with_capacity(rest.len() / 2 + value.len() + 4);
    rlp::put_bytes(&compact(rest, true), &mut items);
    rlp::put_bytes(value, &mut items);
    list_of(&items)
}

/// An extension's RLP.
pub fn ext(path: &[u8], child: &Link) -> Vec<u8> {
    let mut items = Vec::with_capacity(path.len() / 2 + 36);
    rlp::put_bytes(&compact(path, false), &mut items);
    child.put(&mut items);
    list_of(&items)
}

/// A branch's RLP.
pub fn branch(kids: &[Link; 16]) -> Vec<u8> {
    let mut items = Vec::with_capacity(16 * 33 + 1);
    for k in kids {
        k.put(&mut items);
    }
    items.push(0x80);
    list_of(&items)
}

/// One key with what the trie holds at it.
#[derive(Clone, Copy, Debug)]
pub struct Leaf<'a> {
    pub key: &'a [u8],
    pub value: &'a [u8],
}

/// The name of the subtree that holds exactly `leaves`, as it stands `depth` nibbles down. The leaves are in the
/// order of their keys, no key twice, all keys of one length and alike in their first `depth` nibbles (the caller's
/// to see to: [`ordered`]).
pub fn subtree(leaves: &[Leaf], depth: usize) -> Link {
    match leaves {
        [] => Link::None,
        [one] => Link::of(leaf(&tail(one.key, depth), one.value)),
        [first, .., last] => {
            let c = common(first.key, last.key, depth);
            let below = fork(leaves, depth + c);
            if c == 0 {
                below
            } else {
                Link::of(ext(&span(first.key, depth, depth + c), &below))
            }
        }
    }
}

/// The branch whose children part `leaves` by their nibble at `depth`.
fn fork(leaves: &[Leaf], depth: usize) -> Link {
    let (mut kids, mut i): ([Link; 16], usize) = (Default::default(), 0);
    while i < leaves.len() {
        let n = at(leaves[i].key, depth);
        let j = i + leaves[i..].iter().take_while(|l| at(l.key, depth) == n).count();
        kids[n as usize] = subtree(&leaves[i..j], depth + 1);
        i = j;
    }
    Link::of(branch(&kids))
}

/// Whether `leaves` are what [`subtree`] takes: keys of `len` bytes rising strictly, every value non-empty.
pub fn ordered(leaves: &[Leaf], len: usize) -> bool {
    leaves.iter().all(|l| l.key.len() == len && !l.value.is_empty()) && leaves.windows(2).all(|w| w[0].key < w[1].key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::unhex;

    #[test]
    fn nodes_are_read_and_written_back() {
        let hash = Link::Hash([0xab; 32]);
        let mut kids: [Link; 16] = Default::default();
        kids[3] = hash.clone();
        kids[0xf] = Link::Raw(leaf(&[1, 2], b"v"));
        for raw in [leaf(&[1, 2, 3], b"value"), ext(&[4, 5], &hash), branch(&kids)] {
            let n = decode(&raw).expect("a node");
            let back = match &n {
                Node::Leaf { path, value } => leaf(path, value),
                Node::Ext { path, child } => ext(path, child),
                Node::Branch(k) => branch(k),
            };
            assert_eq!(back, raw);
        }
        assert_eq!(decode(&branch(&kids)), Some(Node::Branch(Box::new(kids.clone()))));
        // not nodes: a string, three items, a branch with a value, a leaf without one, an extension to nowhere, a child
        // named by 31 bytes, something after the node
        assert_eq!(decode(&[0x80]), None);
        assert_eq!(decode(&[0xc3, 0x01, 0x02, 0x03]), None);
        let mut with_value = branch(&Default::default());
        let n = with_value.len();
        with_value[n - 1] = 0x01;
        assert_eq!(decode(&with_value), None);
        assert_eq!(decode(&[0xc2, 0x20, 0x80]), None);
        assert_eq!(decode(&[0xc2, 0x11, 0x80]), None);
        let mut short = vec![0xe1, 0x11, 0x9f];
        short.extend_from_slice(&[7u8; 31]);
        assert_eq!(decode(&short), None);
        let mut more = leaf(&[1], b"v");
        more.push(0);
        assert_eq!(decode(&more), None);
    }

    /// ethereum/tests `TrieTests/trieanyorder.json`, "hex": two keys of two bytes.
    #[test]
    fn the_root_of_a_set_of_keys() {
        let (k1, v1, k2, v2) = (unhex("0045"), unhex("0123456789"), unhex("4500"), unhex("9876543210"));
        let leaves = [Leaf { key: &k1, value: &v1 }, Leaf { key: &k2, value: &v2 }];
        assert!(ordered(&leaves, 2));
        assert_eq!(root_of(&subtree(&leaves, 0)).to_vec(), unhex("285505fcabe84badc8aa310e2aae17eddc7d120aabec8a476902c8184b3a3503"));
        assert_eq!(root_of(&subtree(&[], 0)), EMPTY_ROOT);
        assert_eq!(keccak256(&[0x80]), EMPTY_ROOT);
        assert!(!ordered(&[leaves[1], leaves[0]], 2) && !ordered(&[leaves[0], leaves[0]], 2) && !ordered(&leaves, 3));
        assert!(!ordered(&[Leaf { key: &k1, value: &[] }], 2));
    }
}
