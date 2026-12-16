// From cochain at 303ee32 (crates/evm/src/rlp.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
//! RLP read in place: an item is a pair of slices into the message, nothing is copied.
//!
//! Only the canonical encoding is taken (the shortest form of every length and number): a node refuses anything else,
//! and a transaction's hash is the hash of its bytes.

/// One item: a string of bytes, or a list (its `body` is the items inside, one after another).
#[derive(Clone, Copy, Debug)]
pub struct Item<'a> {
    pub list: bool,
    /// The content: a string's bytes, a list's items.
    pub body: &'a [u8],
    /// The item with its header: what a hash or a signature covers.
    pub raw: &'a [u8],
}

fn long_len(b: &[u8]) -> Option<usize> {
    // the long form is for 56 bytes and more, its length written without a leading zero
    if b.is_empty() || b[0] == 0 || b.len() > std::mem::size_of::<usize>() {
        return None;
    }
    let mut v = 0usize;
    for &x in b {
        v = v << 8 | x as usize;
    }
    if v < 56 {
        return None;
    }
    Some(v)
}

/// The item at the head of `b`, and what follows it.
pub fn item(b: &[u8]) -> Option<(Item<'_>, &[u8])> {
    let t = *b.first()?;
    let (list, hdr, len) = match t {
        0x00..=0x7f => return Some((Item { list: false, body: &b[..1], raw: &b[..1] }, &b[1..])),
        0x80..=0xb7 => (false, 1, (t - 0x80) as usize),
        0xb8..=0xbf => {
            let n = (t - 0xb7) as usize;
            (false, 1 + n, long_len(b.get(1..1 + n)?)?)
        }
        0xc0..=0xf7 => (true, 1, (t - 0xc0) as usize),
        0xf8..=0xff => {
            let n = (t - 0xf7) as usize;
            (true, 1 + n, long_len(b.get(1..1 + n)?)?)
        }
    };
    let end = hdr.checked_add(len)?;
    let raw = b.get(..end)?;
    let body = &raw[hdr..];
    if !list && len == 1 && body[0] < 0x80 {
        return None; // a byte below 0x80 stands for itself
    }
    Some((Item { list, body, raw }, &b[end..]))
}

/// Takes the next item off the front of `rest`.
#[inline]
pub fn take<'a>(rest: &mut &'a [u8]) -> Option<Item<'a>> {
    let (it, r) = item(rest)?;
    *rest = r;
    Some(it)
}

impl<'a> Item<'a> {
    /// A string's bytes (`None`: a list).
    #[inline]
    pub fn bytes(&self) -> Option<&'a [u8]> {
        if self.list {
            None
        } else {
            Some(self.body)
        }
    }

    /// A number: big-endian bytes without a leading zero, `max` bytes at most (zero is the empty string).
    #[inline]
    pub fn num(&self, max: usize) -> Option<&'a [u8]> {
        let b = self.bytes()?;
        if b.len() > max || b.first() == Some(&0) {
            return None;
        }
        Some(b)
    }

    #[inline]
    pub fn uint(&self) -> Option<u64> {
        Some(self.num(8)?.iter().fold(0u64, |v, &x| v << 8 | x as u64))
    }

    #[inline]
    pub fn u128(&self) -> Option<u128> {
        Some(self.num(16)?.iter().fold(0u128, |v, &x| v << 8 | x as u128))
    }

    /// How many items a list holds (`None`: not a list, or not well formed).
    pub fn count(&self) -> Option<usize> {
        if !self.list {
            return None;
        }
        let (mut rest, mut n) = (self.body, 0);
        while !rest.is_empty() {
            take(&mut rest)?;
            n += 1;
        }
        Some(n)
    }
}

/// The header of a list whose items take `len` bytes, into `out`; returns its length (9 at most).
pub fn list_header(len: usize, out: &mut [u8; 9]) -> usize {
    if len < 56 {
        out[0] = 0xc0 + len as u8;
        return 1;
    }
    let be = (len as u64).to_be_bytes();
    let skip = be.iter().take_while(|x| **x == 0).count();
    let n = 8 - skip;
    out[0] = 0xf7 + n as u8;
    out[1..1 + n].copy_from_slice(&be[skip..]);
    1 + n
}

/// A number's encoding into `out`; returns its length (9 at most).
pub fn put_uint(v: u64, out: &mut [u8; 9]) -> usize {
    if v == 0 {
        out[0] = 0x80;
        return 1;
    }
    if v < 0x80 {
        out[0] = v as u8;
        return 1;
    }
    let be = v.to_be_bytes();
    let skip = be.iter().take_while(|x| **x == 0).count();
    let n = 8 - skip;
    out[0] = 0x80 + n as u8;
    out[1..1 + n].copy_from_slice(&be[skip..]);
    1 + n
}

/// A string's encoding appended to `out`.
pub fn put_bytes(b: &[u8], out: &mut Vec<u8>) {
    if b.len() == 1 && b[0] < 0x80 {
        out.push(b[0]);
    } else if b.len() < 56 {
        out.push(0x80 + b.len() as u8);
        out.extend_from_slice(b);
    } else {
        let be = (b.len() as u64).to_be_bytes();
        let skip = be.iter().take_while(|x| **x == 0).count();
        out.push(0xb7 + (8 - skip) as u8);
        out.extend_from_slice(&be[skip..]);
        out.extend_from_slice(b);
    }
}

/// A number's encoding appended to `out`.
pub fn put_num(v: u64, out: &mut Vec<u8>) {
    let mut h = [0u8; 9];
    let n = put_uint(v, &mut h);
    out.extend_from_slice(&h[..n]);
}

/// A list whose items' encodings are `items`, appended to `out`.
pub fn put_list(items: &[u8], out: &mut Vec<u8>) {
    let mut h = [0u8; 9];
    let n = list_header(items.len(), &mut h);
    out.extend_from_slice(&h[..n]);
    out.extend_from_slice(items);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_read() {
        for len in [0usize, 1, 2, 55, 56, 255, 256, 70_000] {
            for first in [0x00u8, 0x7f, 0x80, 0xff] {
                let b: Vec<u8> = std::iter::once(first).chain((1..len).map(|i| i as u8)).take(len).collect();
                let mut o = Vec::new();
                put_bytes(&b, &mut o);
                let (it, rest) = item(&o).unwrap();
                assert!(!it.list && it.body == &b[..] && rest.is_empty(), "{len} {first}");
            }
        }
        // a list of a number, a string and a list
        let (mut inner, mut items, mut o) = (Vec::new(), Vec::new(), Vec::new());
        put_num(7, &mut inner);
        put_num(1024, &mut items);
        put_bytes(b"cat", &mut items);
        put_list(&inner, &mut items);
        put_list(&items, &mut o);
        let (it, rest) = item(&o).unwrap();
        assert!(it.list && rest.is_empty());
        let mut f = it.body;
        assert_eq!(take(&mut f).unwrap().uint(), Some(1024));
        assert_eq!(take(&mut f).unwrap().body, b"cat");
        let l = take(&mut f).unwrap();
        assert!(l.list && l.count() == Some(1) && f.is_empty());
    }

    #[test]
    fn the_examples_of_the_specification() {
        // "dog", ["cat","dog"], the empty string, the empty list, 0, 15, 1024
        let (it, rest) = item(&[0x83, b'd', b'o', b'g', 0xff]).unwrap();
        assert_eq!((it.list, it.body, it.raw.len(), rest), (false, &b"dog"[..], 4, &[0xffu8][..]));
        let (it, _) = item(&[0xc8, 0x83, b'c', b'a', b't', 0x83, b'd', b'o', b'g']).unwrap();
        assert!(it.list);
        assert_eq!(it.count(), Some(2));
        let mut rest = it.body;
        assert_eq!(take(&mut rest).unwrap().body, b"cat");
        assert_eq!(take(&mut rest).unwrap().body, b"dog");
        assert!(rest.is_empty() && take(&mut rest).is_none());
        assert_eq!(item(&[0x80]).unwrap().0.uint(), Some(0));
        assert_eq!(item(&[0xc0]).unwrap().0.count(), Some(0));
        assert_eq!(item(&[0x0f]).unwrap().0.uint(), Some(15));
        assert_eq!(item(&[0x82, 0x04, 0x00]).unwrap().0.uint(), Some(1024));
        // a string of 56 bytes takes the long form
        let mut long = vec![0xb8, 56];
        long.extend_from_slice(&[7u8; 56]);
        assert_eq!(item(&long).unwrap().0.body.len(), 56);
    }

    #[test]
    fn what_is_not_canonical_or_not_whole_is_not_read() {
        assert!(item(&[]).is_none());
        assert!(item(&[0x81, 0x05]).is_none(), "5 stands for itself");
        assert!(item(&[0x81, 0x80]).is_some());
        assert!(item(&[0xb8, 55, 0]).is_none(), "the long form below 56");
        assert!(item(&[0xb9, 0, 56]).is_none(), "a length with a leading zero");
        assert!(item(&[0x83, b'd', b'o']).is_none(), "cut short");
        assert!(item(&[0xbf, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]).is_none(), "a length past the message");
        assert_eq!(item(&[0x82, 0x00, 0x01]).unwrap().0.uint(), None, "a number with a leading zero");
        assert_eq!(item(&[0x89, 1, 2, 3, 4, 5, 6, 7, 8, 9]).unwrap().0.uint(), None, "more than 64 bits");
        assert_eq!(item(&[0xc1, 0x83]).unwrap().0.count(), None, "a list whose item is cut");
    }

    #[test]
    fn headers_are_written_as_they_are_read() {
        let mut h = [0u8; 9];
        for len in [0usize, 1, 55, 56, 255, 256, 65_535, 65_536, 1 << 24] {
            let n = list_header(len, &mut h);
            let mut m = h[..n].to_vec();
            m.resize(n + len, 0x80);
            let (it, rest) = item(&m).unwrap();
            assert!(it.list && it.body.len() == len && rest.is_empty(), "{len}");
        }
        for v in [0u64, 1, 0x7f, 0x80, 0xff, 0x100, 999, u64::MAX] {
            let n = put_uint(v, &mut h);
            let (it, rest) = item(&h[..n]).unwrap();
            assert_eq!((it.uint(), rest.len()), (Some(v), 0), "{v}");
        }
    }
}
