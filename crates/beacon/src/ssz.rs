//! SSZ, the consensus layer's encoding, as far as hashing goes: a value's root (`hash_tree_root`) from its bytes and its
//! shape, and proofs that a node lies below a root.
//!
//! A shape says all there is to know of a type: how its bytes are cut into fields and how those are hashed together. The
//! blocks' types are written down as shapes in [`crate::block`]; nothing here knows any of them. Bytes that do not fit
//! their shape have no root.
//!
//! Beside the classic types, whose trees are as wide as the most they may hold, Glamsterdam's: lists and containers that
//! grow (EIP-7916, EIP-7495), a chain of trees each four times as wide as the one before.

use sha2::{Digest, Sha256};
use std::sync::OnceLock;

pub type Root = [u8; 32];

/// The shape of a value. `most`: how many a list may hold; none: one that grows.
pub enum Kind {
    /// So many bytes, whatever they are: a number, a hash, a key, a vector of bits.
    Bytes(usize),
    /// A list of numbers (or of bytes) of `size` bytes each.
    Basics { size: usize, most: Option<u64> },
    /// A list of bits.
    Bits { most: Option<u64> },
    List { of: &'static Kind, most: Option<u64> },
    /// So many of a kind that has a size.
    Vector { of: &'static Kind, n: usize },
    Container(&'static [Kind]),
    /// A container that grows (all its fields in use).
    Growing(&'static [Kind]),
}

pub fn pair(a: &Root, b: &Root) -> Root {
    Sha256::new().chain_update(a).chain_update(b).finalize().into()
}

/// The root of a tree of so many levels with nothing in it.
fn empty(levels: usize) -> Root {
    static ALL: OnceLock<[Root; 65]> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut z = [[0; 32]; 65];
        for i in 1..65 {
            z[i] = pair(&z[i - 1], &z[i - 1]);
        }
        z
    })[levels]
}

fn chunks(b: &[u8]) -> Vec<Root> {
    b.chunks(32)
        .map(|c| {
            let mut w = [0; 32];
            w[..c.len()].copy_from_slice(c);
            w
        })
        .collect()
}

/// The root over `level`, in a tree with room for `most`.
fn tree(mut level: Vec<Root>, most: u64) -> Root {
    let levels = most.max(1).next_power_of_two().ilog2() as usize;
    debug_assert!(level.len() as u64 <= most.max(1));
    for below in 0..levels {
        if level.is_empty() {
            break;
        }
        if level.len() % 2 == 1 {
            level.push(empty(below));
        }
        level = level.chunks(2).map(|p| pair(&p[0], &p[1])).collect();
    }
    level.first().copied().unwrap_or(empty(levels))
}

/// The root over what grows: the first `width` in a tree, and beside it the rest in one four times as wide.
fn growing(all: &[Root], width: usize) -> Root {
    if all.is_empty() {
        return [0; 32];
    }
    let (here, rest) = all.split_at(all.len().min(width));
    pair(&tree(here.to_vec(), width as u64), &growing(rest, width.saturating_mul(4)))
}

fn number(n: u64) -> Root {
    let mut w = [0; 32];
    w[..8].copy_from_slice(&n.to_le_bytes());
    w
}

/// A list's root: over its chunks (`most` of them), and its length.
fn list(all: Vec<Root>, most: Option<u64>, n: u64) -> Root {
    pair(&most.map_or_else(|| growing(&all, 1), |m| tree(all.clone(), m)), &number(n))
}

fn offset(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
}

impl Kind {
    /// How many bytes it takes, where that does not depend on the value.
    pub fn size(&self) -> Option<usize> {
        match self {
            Kind::Bytes(n) => Some(*n),
            Kind::Vector { of, n } => Some(of.size()? * n),
            Kind::Container(f) | Kind::Growing(f) => f.iter().map(Kind::size).sum(),
            _ => None,
        }
    }

    /// The root of the value that `b` is. `None`: it is no value of this shape.
    pub fn root(&self, b: &[u8]) -> Option<Root> {
        let within = |n: u64, most: &Option<u64>| most.is_none_or(|m| n <= m);
        Some(match self {
            Kind::Bytes(n) => (b.len() == *n).then(|| tree(chunks(b), (*n as u64).div_ceil(32)))?,
            Kind::Basics { size, most } => {
                let n = (b.len() / size) as u64;
                (b.len() % size == 0 && within(n, most)).then(|| list(chunks(b), most.map(|m| (m * *size as u64).div_ceil(32)), n))?
            }
            Kind::Bits { most } => {
                // (a one is set after the last of them)
                let last = b.last().filter(|x| **x != 0)?.ilog2();
                let n = (b.len() as u64 - 1) * 8 + last as u64;
                let mut v = b.to_vec();
                *v.last_mut().unwrap() ^= 1 << last;
                v.truncate(n.div_ceil(8) as usize);
                within(n, most).then(|| list(chunks(&v), most.map(|m| m.div_ceil(256)), n))?
            }
            Kind::List { of, most } => {
                let each = items(of, b)?;
                let n = each.len() as u64;
                if !within(n, most) {
                    return None;
                }
                list(each.into_iter().map(|x| of.root(x)).collect::<Option<_>>()?, *most, n)
            }
            Kind::Vector { of, n } => {
                let size = of.size()?;
                (b.len() == size * n).then(|| b.chunks(size).map(|x| of.root(x)).collect::<Option<_>>()).flatten().map(|all| tree(all, *n as u64))?
            }
            Kind::Container(f) => tree(roots(f, b)?, f.len() as u64),
            Kind::Growing(f) => {
                let mut used = [0; 32];
                (0..f.len()).for_each(|i| used[i / 8] |= 1 << (i % 8));
                pair(&growing(&roots(f, b)?, 1), &used)
            }
        })
    }
}

fn roots(f: &[Kind], b: &[u8]) -> Option<Vec<Root>> {
    fields(f, b)?.into_iter().zip(f).map(|(x, k)| k.root(x)).collect()
}

/// A container's fields, each its own bytes: those with a size lie where they are, of the others an offset to what
/// follows (in order, the first right after the fixed part, the last to the end).
pub fn fields<'a>(f: &[Kind], b: &'a [u8]) -> Option<Vec<&'a [u8]>> {
    let (mut all, mut later, mut at) = (Vec::with_capacity(f.len()), Vec::new(), 0);
    for k in f {
        let n = k.size().unwrap_or(4);
        if k.size().is_none() {
            later.push((all.len(), offset(b, at)?));
        }
        all.push(b.get(at..at + n)?);
        at += n;
    }
    if later.first().map_or(b.len(), |x| x.1) != at {
        return None;
    }
    for (i, (field, from)) in later.iter().enumerate() {
        let to = later.get(i + 1).map_or(b.len(), |x| x.1);
        all[*field] = b.get(*from..to)?;
    }
    Some(all)
}

/// A list's items, each its own bytes.
fn items<'a>(of: &Kind, b: &'a [u8]) -> Option<Vec<&'a [u8]>> {
    if let Some(n) = of.size() {
        return (b.len() % n == 0).then(|| b.chunks(n).collect());
    }
    if b.is_empty() {
        return Some(Vec::new());
    }
    let first = offset(b, 0).filter(|n| *n > 0 && n % 4 == 0 && *n <= b.len())?;
    (0..first / 4).map(|i| b.get(offset(b, 4 * i)?..if i + 1 < first / 4 { offset(b, 4 * i + 4)? } else { b.len() })).collect()
}

/// Whether `leaf` is the node `index` of the tree whose root is `root`: `path` has the nodes beside its way up. (Nodes are
/// numbered from the root, 1; below node n are 2n and 2n + 1.)
pub fn lies_in(leaf: &Root, path: &[u8], index: u64, root: &Root) -> bool {
    let levels = index.max(1).ilog2() as usize;
    if index == 0 || path.len() != 32 * levels {
        return false;
    }
    let top = path.chunks(32).enumerate().fold(*leaf, |x, (i, beside)| {
        let beside: &Root = beside.try_into().unwrap();
        if index >> i & 1 == 1 { pair(beside, &x) } else { pair(&x, beside) }
    });
    top == *root
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(parts: &[&[u8]]) -> Root {
        Sha256::digest(parts.concat()).into()
    }

    fn w(b: &[u8]) -> Root {
        chunks(b)[0]
    }

    #[test]
    fn a_values_root_is_told_from_its_shape_and_its_bytes() {
        let z = [0u8; 32];
        assert_eq!(Kind::Bytes(8).root(&7u64.to_le_bytes()), Some(w(&[7])));
        assert_eq!(Kind::Bytes(48).root(&[1; 48]), Some(h(&[&[1; 32], &w(&[1; 16])])));
        assert_eq!((Kind::Bytes(8).root(&[0; 7]), Kind::Bytes(8).root(&[0; 9])), (None, None));
        // up to 100 bytes: four chunks, two levels, and the length
        let bytes = Kind::Basics { size: 1, most: Some(100) };
        assert_eq!(bytes.root(b"abc"), Some(h(&[&h(&[&h(&[&w(b"abc"), &z]), &h(&[&z, &z])]), &w(&[3])])));
        assert_eq!(bytes.root(&[]), Some(h(&[&h(&[&h(&[&z, &z]), &h(&[&z, &z])]), &z])));
        assert_eq!(bytes.root(&[0; 101]), None);
        // bits: 1 0 1, and the one that ends them
        let bits = Kind::Bits { most: Some(8) };
        assert_eq!(bits.root(&[0b1101]), Some(h(&[&w(&[0b101]), &w(&[3])])));
        assert_eq!((bits.root(&[0xff, 1]), bits.root(&[0]), bits.root(&[])), (Some(h(&[&w(&[0xff]), &w(&[8])])), None, None));
        assert_eq!(bits.root(&[0xff, 3]), None, "nine of eight");
        // a container with a list in it: number, offset, then the list
        const PAIR: Kind = Kind::Container(&[Kind::Bytes(8), Kind::Basics { size: 8, most: Some(4) }]);
        let mut b = [5u64.to_le_bytes().to_vec(), 12u32.to_le_bytes().to_vec()].concat();
        b.extend(9u64.to_le_bytes());
        let inner = h(&[&w(&[9]), &w(&[1])]);
        assert_eq!(PAIR.root(&b), Some(h(&[&w(&[5]), &inner])));
        b[8] = 13;
        assert_eq!(PAIR.root(&b), None, "its first offset is where the fixed part ends");
        // a list of those: offsets first; none of them, and offsets that run back
        let many = Kind::List { of: &PAIR, most: Some(2) };
        b[8] = 12;
        let two = [&8u32.to_le_bytes()[..], &28u32.to_le_bytes(), &b, &b[..12]].concat();
        let one = h(&[&w(&[5]), &h(&[&z, &z])]);
        assert_eq!(many.root(&two), Some(h(&[&h(&[&h(&[&w(&[5]), &inner]), &one]), &w(&[2])])));
        assert_eq!(many.root(&[]), Some(h(&[&h(&[&z, &z]), &z])));
        for at in [0, 4] {
            let mut bad = two.clone();
            bad[at] += 4;
            assert_eq!(many.root(&bad), None);
        }
    }

    #[test]
    fn what_grows_is_a_chain_of_trees_each_four_times_as_wide() {
        let z = [0u8; 32];
        let list = Kind::List { of: &Kind::Bytes(32), most: None };
        let c = |i: u8| [i; 32];
        let of = |n: u8| list.root(&(1..=n).flat_map(c).collect::<Vec<_>>()).unwrap();
        assert_eq!(of(0), h(&[&z, &z]));
        assert_eq!(of(1), h(&[&h(&[&c(1), &z]), &w(&[1])]));
        let four = |a: [Root; 4]| h(&[&h(&[&a[0], &a[1]]), &h(&[&a[2], &a[3]])]);
        assert_eq!(of(3), h(&[&h(&[&c(1), &h(&[&four([c(2), c(3), z, z]), &z])]), &w(&[3])]));
        let sixteen = h(&[&h(&[&four([c(6), z, z, z]), &four([z; 4])]), &h(&[&four([z; 4]), &four([z; 4])])]);
        assert_eq!(of(6), h(&[&h(&[&c(1), &h(&[&four([c(2), c(3), c(4), c(5)]), &h(&[&sixteen, &z])])]), &w(&[6])]));
        // a container of two fields: the same, and which are in use beside it
        let k = Kind::Growing(&[Kind::Bytes(32), Kind::Bytes(32)]);
        assert_eq!(k.root(&[c(1), c(2)].concat()), Some(h(&[&h(&[&c(1), &h(&[&four([c(2), z, z, z]), &z])]), &w(&[3])])));
    }

    #[test]
    fn a_node_is_proved_to_lie_below_a_root() {
        let c = |i: u8| [i; 32];
        let (l, r) = (h(&[&c(1), &c(2)]), h(&[&c(3), &c(4)]));
        let root = h(&[&l, &r]);
        let path = [c(4), l].concat();
        assert!(lies_in(&c(3), &path, 6, &root) && lies_in(&root, &[], 1, &root));
        assert!(!lies_in(&c(3), &path, 7, &root) && !lies_in(&c(3), &path, 14, &root) && !lies_in(&c(4), &path, 6, &root) && !lies_in(&root, &[], 0, &root));
    }
}
