//! A key is walked four bits at a time: its nibbles, the high one of each byte first.
//!
//! Inside a node a run of nibbles is written "compact" (hex-prefix): the first nibble says whether the run ends a key
//! (2: the node is a leaf) and whether its length is odd (1: the next nibble is the run's first; else a zero nibble
//! fills the byte), then the nibbles, two a byte.

/// The `i`th nibble of `key`.
#[inline]
pub fn at(key: &[u8], i: usize) -> u8 {
    let b = key[i >> 1];
    if i & 1 == 0 {
        b >> 4
    } else {
        b & 0x0f
    }
}

/// The nibbles of `key` from the `from`th on, one a byte.
pub fn tail(key: &[u8], from: usize) -> Vec<u8> {
    (from..key.len() * 2).map(|i| at(key, i)).collect()
}

/// The nibbles of `key` from the `from`th up to the `to`th, one a byte.
pub fn span(key: &[u8], from: usize, to: usize) -> Vec<u8> {
    (from..to).map(|i| at(key, i)).collect()
}

/// How many nibbles `a` and `b` (keys of one length) have alike from the `from`th on.
pub fn common(a: &[u8], b: &[u8], from: usize) -> usize {
    let n = a.len().min(b.len()) * 2;
    let mut i = from;
    while i < n && at(a, i) == at(b, i) {
        i += 1;
    }
    i - from
}

/// Whether `key`'s nibbles from the `from`th on begin with `path`.
pub fn starts_with(key: &[u8], from: usize, path: &[u8]) -> bool {
    from + path.len() <= key.len() * 2 && path.iter().enumerate().all(|(i, p)| at(key, from + i) == *p)
}

/// `path` against `key`'s nibbles from the `from`th on, as far as `path` goes (`key` must be that long).
pub fn cmp(path: &[u8], key: &[u8], from: usize) -> std::cmp::Ordering {
    for (i, p) in path.iter().enumerate() {
        let k = at(key, from + i);
        if *p != k {
            return p.cmp(&k);
        }
    }
    std::cmp::Ordering::Equal
}

/// A run of nibbles in its compact form.
pub fn compact(path: &[u8], leaf: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(path.len() / 2 + 1);
    let flag = if leaf { 2u8 } else { 0 };
    let rest = if path.len() % 2 == 1 {
        out.push((flag | 1) << 4 | path[0]);
        &path[1..]
    } else {
        out.push(flag << 4);
        path
    };
    for p in rest.chunks_exact(2) {
        out.push(p[0] << 4 | p[1]);
    }
    out
}

/// The run a compact form stands for, and whether it ends a key. `None`: not a compact form.
pub fn from_compact(b: &[u8]) -> Option<(Vec<u8>, bool)> {
    let first = *b.first()?;
    let flag = first >> 4;
    if flag > 3 {
        return None;
    }
    let mut path = Vec::with_capacity(b.len() * 2);
    if flag & 1 == 1 {
        path.push(first & 0x0f);
    } else if first & 0x0f != 0 {
        return None;
    }
    for x in &b[1..] {
        path.push(x >> 4);
        path.push(x & 0x0f);
    }
    Some((path, flag & 2 == 2))
}

/// A run of nibbles (one a byte) packed two a byte, the last filled with a zero nibble if the run is odd; with the
/// run's length, what [`unpack`] needs.
pub fn pack(path: &[u8]) -> Vec<u8> {
    path.chunks(2).map(|p| p[0] << 4 | p.get(1).copied().unwrap_or(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_its_nibbles_and_a_run_of_them_has_a_compact_form() {
        let key = [0x12u8, 0xab, 0xf0];
        assert_eq!(tail(&key, 0), [1, 2, 0xa, 0xb, 0xf, 0]);
        assert_eq!(tail(&key, 3), [0xb, 0xf, 0]);
        assert_eq!(span(&key, 1, 4), [2, 0xa, 0xb]);
        assert_eq!(common(&key, &[0x12, 0xa0, 0xf0], 0), 3);
        assert_eq!(common(&key, &[0x12, 0xa0, 0xf0], 1), 2);
        assert_eq!(common(&key, &key, 2), 4);
        assert!(starts_with(&key, 2, &[0xa, 0xb]) && !starts_with(&key, 2, &[0xa, 0xc]) && !starts_with(&key, 5, &[0, 0]));
        assert_eq!(cmp(&[0xa, 0xb], &key, 2), std::cmp::Ordering::Equal);
        assert_eq!(cmp(&[0xa, 0xa], &key, 2), std::cmp::Ordering::Less);
        assert_eq!(cmp(&[0xb], &key, 2), std::cmp::Ordering::Greater);
        // the specification's own examples of the compact form
        assert_eq!(compact(&[1, 2, 3, 4, 5], false), [0x11, 0x23, 0x45]);
        assert_eq!(compact(&[0, 1, 2, 3, 4, 5], false), [0x00, 0x01, 0x23, 0x45]);
        assert_eq!(compact(&[0, 0xf, 1, 0xc, 0xb, 8], true), [0x20, 0x0f, 0x1c, 0xb8]);
        assert_eq!(compact(&[0xf, 1, 0xc, 0xb, 8], true), [0x3f, 0x1c, 0xb8]);
        assert_eq!(compact(&[], false), [0x00]);
        for (path, leaf) in [(vec![1u8, 2, 3, 4, 5], false), (vec![0, 1, 2, 3], true), (vec![], true), (vec![7], false)] {
            assert_eq!(from_compact(&compact(&path, leaf)), Some((path, leaf)));
        }
        assert_eq!(from_compact(&[]), None);
        assert_eq!(from_compact(&[0x40]), None, "no such flag");
        assert_eq!(from_compact(&[0x01, 0x23]), None, "an even run's filler is zero");
        assert_eq!(pack(&[1, 2, 3]), [0x12, 0x30]);
    }
}
