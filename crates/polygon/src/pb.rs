//! Protocol buffers, as much of them as Heimdall signs and hashes: numbers, and strings of bytes. Written in the one way its
//! nodes write them (fields in order, what is zero or empty left out); read field by field.

pub fn varint(mut n: u64, out: &mut Vec<u8>) {
    while n > 127 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

/// The number at the head of `b`, and what follows it.
pub fn read_varint(b: &[u8]) -> Option<(u64, &[u8])> {
    let mut n = 0;
    for (i, &c) in b.iter().enumerate().take(10) {
        if i == 9 && c > 1 {
            return None; // more than 64 bits
        }
        n |= ((c & 127) as u64) << (7 * i);
        if c < 128 {
            return Some((n, &b[i + 1..]));
        }
    }
    None
}

/// A field that is a number (left out if zero), a number of eight bytes (so too), bytes (left out if empty), a message (always written).
pub fn num(field: u64, n: u64, out: &mut Vec<u8>) {
    if n != 0 {
        varint(field << 3, out);
        varint(n, out);
    }
}

pub fn fixed(field: u64, n: u64, out: &mut Vec<u8>) {
    if n != 0 {
        varint(field << 3 | 1, out);
        out.extend(n.to_le_bytes());
    }
}

pub fn bytes(field: u64, b: &[u8], out: &mut Vec<u8>) {
    if !b.is_empty() {
        message(field, b, out);
    }
}

pub fn message(field: u64, b: &[u8], out: &mut Vec<u8>) {
    varint(field << 3 | 2, out);
    varint(b.len() as u64, out);
    out.extend(b);
}

#[derive(Clone, Copy)]
enum Of<'a> {
    Num(u64),
    Bytes(&'a [u8]),
}

/// A message's fields, in the order they came.
pub struct Fields<'a>(Vec<(u64, Of<'a>)>);

impl<'a> Fields<'a> {
    pub fn read(mut b: &'a [u8]) -> Option<Fields<'a>> {
        let mut all = Vec::new();
        while !b.is_empty() {
            let (key, rest) = read_varint(b)?;
            let (of, rest) = match key & 7 {
                0 => read_varint(rest).map(|(n, r)| (Of::Num(n), r))?,
                1 => (Of::Num(u64::from_le_bytes(rest.get(..8)?.try_into().ok()?)), &rest[8..]),
                2 => {
                    let (n, r) = read_varint(rest)?;
                    let n = usize::try_from(n).ok()?;
                    (Of::Bytes(r.get(..n)?), &r[n..])
                }
                _ => return None,
            };
            all.push((key >> 3, of));
            b = rest;
        }
        Some(Fields(all))
    }

    /// A field's number: the last one said, as readers of such messages take it; zero, if it was left out.
    pub fn num(&self, field: u64) -> u64 {
        self.0.iter().rev().find_map(|(f, of)| if let (true, Of::Num(n)) = (*f == field, of) { Some(*n) } else { None }).unwrap_or(0)
    }

    /// Every string of bytes said for a field, in order; and the last of them, empty if it was left out.
    pub fn each(&self, field: u64) -> impl DoubleEndedIterator<Item = &'a [u8]> + '_ {
        self.0.iter().filter_map(move |(f, of)| if let (true, Of::Bytes(b)) = (*f == field, of) { Some(*b) } else { None })
    }

    pub fn bytes(&self, field: u64) -> &'a [u8] {
        self.each(field).next_back().unwrap_or(&[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_reads_back_and_what_is_cut_does_not() {
        let mut m = Vec::new();
        num(1, 300, &mut m);
        num(2, 0, &mut m);
        fixed(3, 7, &mut m);
        bytes(4, b"", &mut m);
        message(5, b"", &mut m);
        message(5, b"ab", &mut m);
        assert_eq!(m, [8, 0xac, 2, 0x19, 7, 0, 0, 0, 0, 0, 0, 0, 0x2a, 0, 0x2a, 2, b'a', b'b']);
        let f = Fields::read(&m).unwrap();
        assert_eq!((f.num(1), f.num(2), f.num(3), f.bytes(4), f.bytes(5), f.each(5).count()), (300, 0, 7, &b""[..], &b"ab"[..], 2));
        for cut in [1, 2, 4, 11, 13, 16, 17] {
            assert!(Fields::read(&m[..cut]).is_none(), "{cut}");
        }
        for n in [0, 1, 127, 128, u64::MAX] {
            let mut b = Vec::new();
            varint(n, &mut b);
            assert_eq!(read_varint(&b), Some((n, &[][..])));
        }
        assert!(read_varint(&[0xff; 10]).is_none() && read_varint(&[0xff; 11]).is_none());
    }
}
