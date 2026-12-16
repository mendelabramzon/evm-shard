// From cochain at 303ee32 (crates/core/src/put.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
//! The small writers of a line (no allocation a value) and the reading of hex.

const HX: &[u8; 16] = b"0123456789abcdef";

/// `"0x<hex>"`, quoted.
#[inline]
pub fn put_hex(o: &mut Vec<u8>, b: &[u8]) {
    o.extend_from_slice(b"\"0x");
    put_hex_bare(o, b);
    o.push(b'"');
}

/// The hex digits alone.
#[inline]
pub fn put_hex_bare(o: &mut Vec<u8>, b: &[u8]) {
    for x in b {
        o.push(HX[(x >> 4) as usize]);
        o.push(HX[(x & 15) as usize]);
    }
}

#[inline]
pub fn put_u64(o: &mut Vec<u8>, mut v: u64) {
    let mut t = [0u8; 20];
    let mut i = 20;
    loop {
        i -= 1;
        t[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    o.extend_from_slice(&t[i..]);
}

#[inline]
pub fn put_u128(o: &mut Vec<u8>, mut v: u128) {
    let mut t = [0u8; 40];
    let mut i = 40;
    loop {
        i -= 1;
        t[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    o.extend_from_slice(&t[i..]);
}

/// A JSON string, escaped.
pub fn put_str(o: &mut Vec<u8>, s: &[u8]) {
    o.push(b'"');
    for &c in s {
        match c {
            b'"' => o.extend_from_slice(b"\\\""),
            b'\\' => o.extend_from_slice(b"\\\\"),
            0..=0x1f => {
                o.extend_from_slice(b"\\u00");
                o.push(HX[(c >> 4) as usize]);
                o.push(HX[(c & 15) as usize]);
            }
            _ => o.push(c),
        }
    }
    o.push(b'"');
}

#[inline]
fn nib(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Hex digits (with or without `0x`) into `out`, which is cleared first. `false`: not hex, or an odd number of digits.
pub fn unhex(s: &[u8], out: &mut Vec<u8>) -> bool {
    out.clear();
    let s = s.strip_prefix(b"0x").unwrap_or(s);
    if s.len() % 2 != 0 {
        return false;
    }
    out.reserve(s.len() / 2);
    for p in s.chunks_exact(2) {
        match (nib(p[0]), nib(p[1])) {
            (Some(a), Some(b)) => out.push(a << 4 | b),
            _ => {
                out.clear();
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_writers_write_what_json_reads() {
        let mut o = Vec::new();
        put_hex(&mut o, &[0x00, 0xab, 0xff]);
        o.push(b' ');
        put_u64(&mut o, 0);
        o.push(b' ');
        put_u64(&mut o, u64::MAX);
        o.push(b' ');
        put_u128(&mut o, u128::MAX);
        o.push(b' ');
        put_str(&mut o, b"a\"b\\c\n");
        assert_eq!(
            String::from_utf8(o).unwrap(),
            "\"0x00abff\" 0 18446744073709551615 340282366920938463463374607431768211455 \"a\\\"b\\\\c\\u000a\""
        );
    }

    #[test]
    fn hex_is_read_back() {
        let mut v = Vec::new();
        assert!(unhex(b"0x00abFF", &mut v) && v == [0x00, 0xab, 0xff]);
        assert!(unhex(b"", &mut v) && v.is_empty());
        assert!(!unhex(b"0xabc", &mut v));
        assert!(!unhex(b"zz", &mut v));
    }
}
