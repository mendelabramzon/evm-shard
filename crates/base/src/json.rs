// From cochain at 815eec8 (crates/core/src/json.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
//! JSON read in place: a value is a slice of the message, a member is found by walking, nothing is built.
//!
//! For what an adapter is handed as JSON -- an RPC's receipts, a sequencer's feed, this project's own lines. It reads
//! well-formed JSON as its writers write it and refuses what is cut or malformed; it is not a validator of every
//! corner (a number's grammar is taken on trust), and a string is given raw: escapes are not undone, which the keys
//! and the hex strings read here never have.

/// A JSON value: the slice that starts at its first byte and ends at its last.
#[derive(Clone, Copy, Debug)]
pub struct Val<'a>(pub &'a [u8]);

#[inline]
fn ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && matches!(b[i], b' ' | b'\n' | b'\t' | b'\r') {
        i += 1;
    }
    i
}

/// The index after the string that opens at `i` (`b[i] == b'"'`).
fn skip_str(b: &[u8], i: usize) -> Option<usize> {
    let mut j = i + 1;
    while j < b.len() {
        match b[j] {
            b'"' => return Some(j + 1),
            b'\\' => j += 2,
            _ => j += 1,
        }
    }
    None
}

/// The index after the value that starts at `i` (after leading space). `None`: cut or malformed.
fn skip(b: &[u8], i: usize, depth: u32) -> Option<usize> {
    if depth > 64 {
        return None;
    }
    let i = ws(b, i);
    match *b.get(i)? {
        b'"' => skip_str(b, i),
        open @ (b'{' | b'[') => {
            let close = if open == b'{' { b'}' } else { b']' };
            let mut j = ws(b, i + 1);
            if *b.get(j)? == close {
                return Some(j + 1);
            }
            loop {
                if open == b'{' {
                    j = ws(b, j);
                    if *b.get(j)? != b'"' {
                        return None;
                    }
                    j = ws(b, skip_str(b, j)?);
                    if *b.get(j)? != b':' {
                        return None;
                    }
                    j += 1;
                }
                j = ws(b, skip(b, j, depth + 1)?);
                match *b.get(j)? {
                    b',' => j += 1,
                    c if c == close => return Some(j + 1),
                    _ => return None,
                }
            }
        }
        b't' => b.get(i..i + 4).filter(|s| *s == b"true").map(|_| i + 4),
        b'f' => b.get(i..i + 5).filter(|s| *s == b"false").map(|_| i + 5),
        b'n' => b.get(i..i + 4).filter(|s| *s == b"null").map(|_| i + 4),
        b'-' | b'0'..=b'9' => {
            let mut j = i + 1;
            while j < b.len() && matches!(b[j], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-') {
                j += 1;
            }
            Some(j)
        }
        _ => None,
    }
}

impl<'a> Val<'a> {
    /// The value at the head of `b`, and what follows it. `None`: not a whole JSON value.
    pub fn parse(b: &'a [u8]) -> Option<(Val<'a>, &'a [u8])> {
        let i = ws(b, 0);
        let end = skip(b, i, 0)?;
        Some((Val(&b[i..end]), &b[end..]))
    }

    #[inline]
    fn first(&self) -> u8 {
        self.0.first().copied().unwrap_or(0)
    }

    pub fn is_null(&self) -> bool {
        self.0 == b"null"
    }

    pub fn bool(&self) -> Option<bool> {
        match self.0 {
            b"true" => Some(true),
            b"false" => Some(false),
            _ => None,
        }
    }

    /// A string's content, raw (between its quotes).
    pub fn str(&self) -> Option<&'a [u8]> {
        if self.first() == b'"' && self.0.len() >= 2 {
            Some(&self.0[1..self.0.len() - 1])
        } else {
            None
        }
    }

    /// A number's digits.
    pub fn num(&self) -> Option<&'a [u8]> {
        matches!(self.first(), b'-' | b'0'..=b'9').then_some(self.0)
    }

    /// A non-negative whole number that fits 64 bits.
    pub fn u64(&self) -> Option<u64> {
        let d = self.num()?;
        if d.is_empty() || d.len() > 20 {
            return None;
        }
        let mut v = 0u64;
        for &c in d {
            if !c.is_ascii_digit() {
                return None;
            }
            v = v.checked_mul(10)?.checked_add((c - b'0') as u64)?;
        }
        Some(v)
    }

    /// A quantity as the chains' RPCs write one: the string `"0x1a2b"`.
    pub fn hex_u64(&self) -> Option<u64> {
        let d = self.str()?.strip_prefix(b"0x")?;
        if d.is_empty() || d.len() > 16 {
            return None;
        }
        let mut v = 0u64;
        for &c in d {
            v = v << 4 | (c as char).to_digit(16)? as u64;
        }
        Some(v)
    }

    /// Bytes as the chains' RPCs write them (the string `"0x.."`), into `out` (cleared first).
    pub fn hex(&self, out: &mut Vec<u8>) -> bool {
        match self.str() {
            Some(s) if s.starts_with(b"0x") => crate::put::unhex(s, out),
            _ => {
                out.clear();
                false
            }
        }
    }

    /// An object's member (the first of that name). `None`: not an object, or no such member.
    pub fn get(&self, key: &str) -> Option<Val<'a>> {
        self.members().find(|(k, _)| *k == key.as_bytes()).map(|(_, v)| v)
    }

    /// An object's members in order: (the key, raw; the value).
    pub fn members(&self) -> Members<'a> {
        let b = self.0;
        Members { b, i: if self.first() == b'{' { ws(b, 1) } else { b.len() } }
    }

    pub fn is_array(&self) -> bool {
        self.first() == b'['
    }

    pub fn is_object(&self) -> bool {
        self.first() == b'{'
    }

    /// An array's items in order (nothing, if this is not an array).
    pub fn items(&self) -> Items<'a> {
        let b = self.0;
        Items { b, i: if self.first() == b'[' { ws(b, 1) } else { b.len() } }
    }
}

pub struct Members<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Iterator for Members<'a> {
    type Item = (&'a [u8], Val<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        let b = self.b;
        if *b.get(self.i)? != b'"' {
            return None; // the closing brace
        }
        let kend = skip_str(b, self.i)?;
        let key = &b[self.i + 1..kend - 1];
        let mut j = ws(b, kend);
        if *b.get(j)? != b':' {
            return None;
        }
        j = ws(b, j + 1);
        let vend = skip(b, j, 0)?;
        let val = Val(&b[j..vend]);
        j = ws(b, vend);
        self.i = if b.get(j) == Some(&b',') { ws(b, j + 1) } else { b.len() };
        Some((key, val))
    }
}

pub struct Items<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Iterator for Items<'a> {
    type Item = Val<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let b = self.b;
        if matches!(b.get(self.i), None | Some(b']')) {
            return None;
        }
        let vend = skip(b, self.i, 0)?;
        let val = Val(&b[self.i..vend]);
        let j = ws(b, vend);
        self.i = if b.get(j) == Some(&b',') { ws(b, j + 1) } else { b.len() };
        Some(val)
    }
}

/// Whether `b` is one JSON value strictly as RFC 8259 writes it (whitespace around it allowed): numbers in its grammar,
/// strings with only its escapes and no control characters, at most 128 levels deep. [`Val`] reads leniently, for
/// speed on what this project's own writers wrote; this is for printing a stranger's bytes as JSON only when a strict
/// reader would take them. UTF-8 is not checked here.
pub fn valid(b: &[u8]) -> bool {
    fn sp(b: &[u8], mut i: usize) -> usize {
        while i < b.len() && matches!(b[i], b' ' | b'\n' | b'\t' | b'\r') {
            i += 1;
        }
        i
    }
    fn digits(b: &[u8], i: usize) -> usize {
        b.get(i..).map_or(0, |r| r.iter().take_while(|c| c.is_ascii_digit()).count())
    }
    fn string(b: &[u8], i: usize) -> Option<usize> {
        let mut j = i + 1;
        loop {
            match *b.get(j)? {
                b'"' => return Some(j + 1),
                b'\\' => match *b.get(j + 1)? {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => j += 2,
                    b'u' if b.get(j + 2..j + 6)?.iter().all(u8::is_ascii_hexdigit) => j += 6,
                    _ => return None,
                },
                0..=0x1f => return None,
                _ => j += 1,
            }
        }
    }
    fn number(b: &[u8], mut i: usize) -> Option<usize> {
        if b.get(i) == Some(&b'-') {
            i += 1;
        }
        match *b.get(i)? {
            b'0' => i += 1,
            b'1'..=b'9' => i += digits(b, i),
            _ => return None,
        }
        if b.get(i) == Some(&b'.') {
            let n = digits(b, i + 1);
            if n == 0 {
                return None;
            }
            i += 1 + n;
        }
        if matches!(b.get(i), Some(b'e' | b'E')) {
            i += 1;
            if matches!(b.get(i), Some(b'+' | b'-')) {
                i += 1;
            }
            let n = digits(b, i);
            if n == 0 {
                return None;
            }
            i += n;
        }
        Some(i)
    }
    fn value(b: &[u8], i: usize, depth: u32) -> Option<usize> {
        match *b.get(i)? {
            // the outermost container is level 1: 128 levels at the most (a scalar is no level)
            b'{' | b'[' if depth >= 128 => None,
            b'{' => {
                let mut j = sp(b, i + 1);
                if b.get(j) == Some(&b'}') {
                    return Some(j + 1);
                }
                loop {
                    if b.get(j) != Some(&b'"') {
                        return None;
                    }
                    j = sp(b, string(b, j)?);
                    if b.get(j) != Some(&b':') {
                        return None;
                    }
                    j = sp(b, value(b, sp(b, j + 1), depth + 1)?);
                    match *b.get(j)? {
                        b',' => j = sp(b, j + 1),
                        b'}' => return Some(j + 1),
                        _ => return None,
                    }
                }
            }
            b'[' => {
                let mut j = sp(b, i + 1);
                if b.get(j) == Some(&b']') {
                    return Some(j + 1);
                }
                loop {
                    j = sp(b, value(b, j, depth + 1)?);
                    match *b.get(j)? {
                        b',' => j = sp(b, j + 1),
                        b']' => return Some(j + 1),
                        _ => return None,
                    }
                }
            }
            b'"' => string(b, i),
            b't' => b[i..].starts_with(b"true").then_some(i + 4),
            b'f' => b[i..].starts_with(b"false").then_some(i + 5),
            b'n' => b[i..].starts_with(b"null").then_some(i + 4),
            b'-' | b'0'..=b'9' => number(b, i),
            _ => None,
        }
    }
    value(b, sp(b, 0), 0).is_some_and(|end| sp(b, end) == b.len())
}

#[cfg(test)]
mod tests {

    #[test]
    fn valid_is_strict_json() {
        for ok in [&br#"{"a":[1,-0.5,2e10,0,-0,1E+2,true,false,null,"x\u00e9\n\/"],"b":{}}"#[..], b" [] ", b"\"\"", b"0", b"-12.5e-3"] {
            assert!(valid(ok), "{}", String::from_utf8_lossy(ok));
        }
        for no in [&br#"{"p":1e}"#[..], br#"{"p":"\q"}"#, br#"{"a":1,}"#, b"[1,]", b"01", b"\"a", br#"{"a" 1}"#, b"tru", b"\"a\x01b\"", b"1 2", b"{}x", b"", b"-", b"1.", b".5", br#"{"a":1"#, br#"{"a":"\u12g4"}"#] {
            assert!(!valid(no), "{}", String::from_utf8_lossy(no));
        }
        let deep = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        assert!(valid(deep(128).as_bytes()) && !valid(deep(129).as_bytes()), "128 levels at the most");
        assert!(valid(format!("{}0{}", "[".repeat(128), "]".repeat(128)).as_bytes()), "a scalar inside the 128th");
    }

    use super::*;

    #[test]
    fn a_receipt_is_walked_without_being_built() {
        let j = br#" {"status":"0x1","blockNumber":"0x32f1d0d","to":null,"ok":true,
            "logs":[{"address":"0x5555555555555555555555555555555555555555","topics":["0xaa","0xbb"],"data":"0x"},
                    {"address":"0x01","topics":[],"data":"0x0102","note":"a \"quoted\" } ] word"}],
            "n": 42, "neg": -7.5e3, "empty": {}, "none": [] } tail"#;
        let (v, rest) = Val::parse(j).unwrap();
        assert_eq!(rest, b" tail");
        assert_eq!(v.get("status").unwrap().hex_u64(), Some(1));
        assert_eq!(v.get("blockNumber").unwrap().hex_u64(), Some(0x32f1d0d));
        assert!(v.get("to").unwrap().is_null());
        assert_eq!(v.get("ok").unwrap().bool(), Some(true));
        assert_eq!(v.get("n").unwrap().u64(), Some(42));
        assert_eq!(v.get("neg").unwrap().num(), Some(&b"-7.5e3"[..]));
        assert_eq!(v.get("neg").unwrap().u64(), None);
        assert!(v.get("nothing").is_none());
        let logs: Vec<Val> = v.get("logs").unwrap().items().collect();
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].get("address").unwrap().str(), Some(&b"0x5555555555555555555555555555555555555555"[..]));
        let topics: Vec<&[u8]> = logs[0].get("topics").unwrap().items().map(|t| t.str().unwrap()).collect();
        assert_eq!(topics, [&b"0xaa"[..], b"0xbb"]);
        let mut d = Vec::new();
        assert!(logs[1].get("data").unwrap().hex(&mut d) && d == [1, 2]);
        assert!(logs[0].get("data").unwrap().hex(&mut d) && d.is_empty());
        assert!(!v.get("n").unwrap().hex(&mut d));
        // a brace and a bracket inside a string do not end anything
        assert_eq!(logs[1].get("note").unwrap().str(), Some(&br#"a \"quoted\" } ] word"#[..]));
        assert_eq!(v.get("empty").unwrap().members().count(), 0);
        assert_eq!(v.get("none").unwrap().items().count(), 0);
        assert_eq!(v.members().count(), 9);
        // asking an array for a member, or a number for items, gives nothing
        assert!(v.get("logs").unwrap().get("x").is_none());
        assert_eq!(v.get("n").unwrap().items().count(), 0);
    }

    #[test]
    fn what_is_cut_or_malformed_is_not_a_value() {
        let whole = br#"{"a":[1,2,{"b":"c"}],"d":null}"#;
        assert!(Val::parse(whole).is_some());
        for cut in 0..whole.len() {
            assert!(Val::parse(&whole[..cut]).is_none(), "cut at {cut}");
        }
        for bad in [&b"{\"a\" 1}"[..], b"{a:1}", b"[1 2]", b"[1,]", b"{\"a\":}", b"tru", b"nul", b"", b"   ", b"}"] {
            assert!(Val::parse(bad).is_none(), "{}", String::from_utf8_lossy(bad));
        }
        // nested too deep to be anything honest
        let deep = vec![b'['; 100];
        assert!(Val::parse(&deep).is_none());
        // quantities
        assert_eq!(Val(b"\"0x\"").hex_u64(), None);
        assert_eq!(Val(b"\"0x10000000000000000\"").hex_u64(), None);
        assert_eq!(Val(b"\"0xffffffffffffffff\"").hex_u64(), Some(u64::MAX));
        assert_eq!(Val(b"\"12\"").hex_u64(), None);
        assert_eq!(Val(b"18446744073709551616").u64(), None);
    }
}
