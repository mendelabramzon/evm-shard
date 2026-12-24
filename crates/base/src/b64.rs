// From cochain at 815eec8 (crates/core/src/b64.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
//! Base64 (RFC 4648): written in the standard alphabet with padding; read in either alphabet (standard or URL-safe),
//! with or without padding -- as feeds and records write it.

const STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// `b` in the standard alphabet, padded, appended to `out`.
pub fn encode(b: &[u8], out: &mut String) {
    for c in b.chunks(3) {
        let v = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            if k <= c.len() {
                out.push(STD[(v >> (18 - 6 * k) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
}

/// `s` read into `out` (appended). False: a byte of neither alphabet, padding before the end, or a length no encoder
/// writes (one character left over).
pub fn decode(s: &[u8], out: &mut Vec<u8>) -> bool {
    let body = match s.iter().position(|c| *c == b'=') {
        // padding: only at the end, at most two, and only where it makes a whole quantum
        Some(p) => {
            if !s[p..].iter().all(|c| *c == b'=') || s.len() - p > 2 || s.len() % 4 != 0 {
                return false;
            }
            &s[..p]
        }
        None => s,
    };
    if body.len() % 4 == 1 {
        return false;
    }
    out.reserve(body.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &c in body {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return false,
        };
        acc = (acc << 6 | v as u32) & 0xff_ffff;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rfc_vectors_both_ways() {
        for (plain, coded) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")] {
            let mut s = String::new();
            encode(plain.as_bytes(), &mut s);
            assert_eq!(s, coded);
            let mut b = Vec::new();
            assert!(decode(coded.as_bytes(), &mut b));
            assert_eq!(b, plain.as_bytes());
            // and without its padding
            b.clear();
            assert!(decode(coded.trim_end_matches('=').as_bytes(), &mut b));
            assert_eq!(b, plain.as_bytes());
        }
    }

    #[test]
    fn both_alphabets_are_read_and_nothing_else() {
        let all: Vec<u8> = (0..=255u8).collect();
        let mut s = String::new();
        encode(&all, &mut s);
        let url: String = s.chars().map(|c| match c { '+' => '-', '/' => '_', c => c }).collect();
        for form in [&s, &url] {
            let mut b = Vec::new();
            assert!(decode(form.as_bytes(), &mut b));
            assert_eq!(b, all);
        }
        let mut b = Vec::new();
        for bad in ["Zm9v!", "Zm=9v", "Zm9vY", "Zg===", "=Zg=", "Zm 9v"] {
            assert!(!decode(bad.as_bytes(), &mut b), "{bad}");
        }
    }
}
