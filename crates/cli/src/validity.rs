//! Base's conditions: a transaction that the sequencer puts into a block only while something holds of the state just before it
//! (`base_sendRawTransactionValidity`: docs.base.org, "Validity Transaction RPC" and "Predicates and Safety", read on
//! 2026-12-24). While it does not hold the transaction waits and pays nothing, until the last block that it names is gone.
//!
//! So who trades with a pool can say at which prices he meant to: where the pool has moved on, nothing happens and nothing is
//! paid, while a transaction that finds out for itself is in a block and pays for having failed. ([`while_between`] writes that
//! condition.)
//!
//! What is passed on is written anew from what was read ([`read`]), and only what is well formed: a condition that means something
//! else than was thought would be the sender's loss.

use crate::hex::{hex, unhex};
use crate::rpc::{data, word_of};
use shard_base::json::{valid, Val};

/// The chains that know them: Base and its test network.
pub(crate) const CHAINS: [u64; 2] = [8453, 84532];
/// So many at the most, and the last block within so many seconds, as Base's documents have it. How many blocks that is goes by
/// how fast they come: five a second, where it is not known better.
const MOST: usize = 64;
pub(crate) const SECONDS: u64 = 60;
pub(crate) const BLOCKS: u64 = 300;

/// The conditions of one transaction: as they are passed on, and the last block it can be in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Conditions {
    pub json: String,
    pub last: u64,
}

/// A number as Base's documents write one.
fn quantity(w: &[u8; 32]) -> String {
    let h = hex(w);
    let h = h.trim_start_matches('0');
    format!("\"0x{}\"", if h.is_empty() { "0" } else { h })
}

/// `v`'s members are these and no others, each once.
fn only(v: &Val, names: &[&str]) -> Result<(), String> {
    if !v.is_object() {
        return Err("an object is asked for".into());
    }
    let mut seen: Vec<&[u8]> = Vec::new();
    for (k, _) in v.members() {
        if !names.iter().any(|n| n.as_bytes() == k) || seen.contains(&k) {
            return Err(format!("{:?} is no field of it, or is there twice: {} are", String::from_utf8_lossy(k), names.join(", ")));
        }
        seen.push(k);
    }
    Ok(())
}

/// Reads `{"validity": [..], "validity_signature": ".."}`. `newest`: the newest block that is known; `ahead`: how many more may
/// be made while the transaction waits. Err: what is not well formed, or can hold in no block.
pub(crate) fn read(said: &str, newest: u64, ahead: u64) -> Result<Conditions, String> {
    let o = Val::parse(said.as_bytes()).filter(|_| valid(said.as_bytes())).ok_or("conditions are asked for: {\"validity\":[..]}")?.0;
    only(&o, &["validity", "validity_signature"])?;
    let all: Vec<Val> = o.get("validity").filter(|v| v.is_array()).ok_or("\"validity\" is a list of conditions")?.items().collect();
    if all.is_empty() || all.len() > MOST {
        return Err(format!("{} conditions: at least one, that says the last block, and {MOST} at the most", all.len()));
    }
    let (mut written, mut low, mut high) = (Vec::new(), 0, None::<u64>);
    for (i, c) in all.iter().enumerate() {
        let one = one(c, &mut low, &mut high).map_err(|e| format!("condition {i}: {e}"))?;
        written.push(one);
    }
    let last = high.ok_or("none of them says the last block (\"block_number\" with <=, < or =): without one Base takes none")?;
    if last < low {
        return Err(format!("no block is both {low} or later and {last} or earlier"));
    }
    if last <= newest {
        return Err(format!("block {last} is gone: {newest} was made already"));
    }
    if last > newest + ahead {
        return Err(format!("block {last} is more than {SECONDS} s away: {} is the last that Base takes now", newest + ahead));
    }
    let signature = match o.get("validity_signature").filter(|v| !v.is_null()) {
        None => String::new(),
        Some(v) => {
            let s: [u8; 65] = v.str().and_then(|s| unhex(std::str::from_utf8(s).ok()?)).ok_or("\"validity_signature\" is 65 bytes")?;
            format!(",\"validity_signature\":{}", data(&s))
        }
    };
    Ok(Conditions { json: format!("{{\"validity\":[{}]{signature}}}", written.join(",")), last })
}

/// One condition, written anew; the blocks between which it lets the transaction be.
fn one(c: &Val, low: &mut u64, high: &mut Option<u64>) -> Result<String, String> {
    only(c, &["type", "params"])?;
    let kind = c.get("type").and_then(|t| t.str()).ok_or("its type is a word")?;
    let p = c.get("params").ok_or("it has no \"params\"")?;
    let names: &[&str] = match kind {
        b"storage" => &["address", "slot", "mask", "op", "value"],
        b"balance" | b"nonce" => &["address", "op", "value"],
        b"block_number" => &["op", "value"],
        _ => return Err(format!("{:?}: storage, balance, nonce and block_number are what Base knows", String::from_utf8_lossy(kind))),
    };
    only(&p, names)?;
    let word = |k: &str| p.get(k).and_then(|v| word_of(std::str::from_utf8(v.str()?).ok()?)).ok_or(format!("\"{k}\" is a number written 0x.."));
    // (some write `<` as `\u003c`)
    let op = p.get("op").and_then(|v| std::str::from_utf8(v.0).ok()).map(crate::lp::text_of).unwrap_or_default();
    if !["<", "<=", "=", "!=", ">", ">="].contains(&op.as_str()) {
        return Err(format!("\"op\" is one of < <= = != > >=, not {op:?}"));
    }
    let value = word("value")?;
    let mut fields = Vec::new();
    if names[0] == "address" {
        let a: [u8; 20] = p.get("address").and_then(|v| unhex(std::str::from_utf8(v.str()?).ok()?)).ok_or("\"address\" is 20 bytes")?;
        fields.push(format!("\"address\":{}", data(&a)));
    }
    if kind == b"storage" {
        fields.push(format!("\"slot\":{}", quantity(&word("slot")?)));
        if p.get("mask").is_some() {
            let mask = word("mask")?;
            if mask == [0; 32] {
                return Err("a mask of nothing: it says nothing of the slot".into());
            }
            if value.iter().zip(&mask).any(|(v, m)| v & !m != 0) {
                return Err("\"value\" has bits that \"mask\" has not: that is never so".into());
            }
            fields.push(format!("\"mask\":{}", quantity(&mask)));
        }
    } else if kind != b"balance" && value[..24] != [0; 24] {
        return Err("\"value\" is more than any".into());
    }
    if kind == b"block_number" {
        let n = u64::from_be_bytes(value[24..].try_into().unwrap());
        let none = || "no block is before the first".to_string();
        let (from, to) = match op.as_str() {
            "<" => (0, Some(n.checked_sub(1).ok_or_else(none)?)),
            "<=" => (0, Some(n)),
            "=" => (n, Some(n)),
            ">" => (n.saturating_add(1), None),
            ">=" => (n, None),
            _ => (0, None),
        };
        (*low, *high) = ((*low).max(from), [*high, to].into_iter().flatten().min());
    }
    fields.push(format!("\"op\":\"{op}\",\"value\":{}", quantity(&value)));
    Ok(format!("{{\"type\":\"{}\",\"params\":{{{}}}}}", String::from_utf8_lossy(kind), fields.join(",")))
}

/// The conditions that a pool's price is not below `from` and not above `to`, until block `last`. `holder` and `slot`: where the
/// pool keeps its first word, whose lower 160 bits are the price as the pool has it: its square root, times 2^96.
pub(crate) fn while_between(holder: &[u8; 20], slot: &[u8; 32], from: &[u8; 20], to: &[u8; 20], last: u64) -> String {
    let wide = |b: &[u8; 20]| shard_state::bal::word(b);
    let bound = |op: &str, x: &[u8; 20]| format!("{{\"type\":\"storage\",\"params\":{{\"address\":{},\"slot\":{},\"mask\":{},\"op\":\"{op}\",\"value\":{}}}}}", data(holder), quantity(slot), quantity(&wide(&[0xff; 20])), quantity(&wide(x)));
    format!("{{\"validity\":[{},{},{{\"type\":\"block_number\",\"params\":{{\"op\":\"<=\",\"value\":\"0x{last:x}\"}}}}]}}", bound(">=", from), bound("<=", to))
}

/// A price in whole tokens (token1 a token0), as a pool has it: its square root, times 2^96. (A float is exact to one part in
/// some 10^16; whoever needs a bound to the unit gives it as the pool has it.) None: no pool has such a price.
pub(crate) fn root_of(price: f64, decimals: (i32, i32)) -> Option<[u8; 20]> {
    let root = (price * 10f64.powi(decimals.1 - decimals.0)).sqrt() * 2f64.powi(96);
    // (the least and the most that the exchanges' own contracts take)
    if !(root.is_finite() && (4_295_128_739.0..1.461_446_703_485_21e48).contains(&root)) {
        return None;
    }
    let bits = root.to_bits();
    let (shift, digits) = ((bits >> 52) as i32 - 1075, bits & ((1 << 52) - 1) | 1 << 52);
    let mut out = [0; 20];
    for i in (0..53).filter(|i| digits >> i & 1 == 1 && i + shift >= 0) {
        let at = (i + shift) as usize;
        out[19 - at / 8] |= 1 << (at % 8);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNTIL: &str = "{\"type\":\"block_number\",\"params\":{\"op\":\"<=\",\"value\":\"0x3f2\"}}";

    fn slot(params: &str) -> String {
        format!("{{\"validity\":[{{\"type\":\"storage\",\"params\":{{\"address\":\"0x{}\",{params}}}}},{UNTIL}]}}", "Ab".repeat(20))
    }

    #[test]
    fn conditions_are_written_anew_from_what_was_read() {
        // (Base's own example, the numbers with zeros that need not be there, a sign that some write by its number)
        let said = slot(" \"slot\" : \"0x08\", \"mask\":\"0xff\",\"op\":\"\\u003c=\", \"value\":\"0x2A\"");
        let c = read(&said, 1000, 300).unwrap();
        assert_eq!(c.json, format!("{{\"validity\":[{{\"type\":\"storage\",\"params\":{{\"address\":\"0x{}\",\"slot\":\"0x8\",\"mask\":\"0xff\",\"op\":\"<=\",\"value\":\"0x2a\"}}}},{UNTIL}]}}", "ab".repeat(20)));
        assert_eq!((c.last, read(&c.json, 1000, 300).unwrap()), (0x3f2, c.clone()), "and that reads as the same");
        // without a mask, a balance, a number, and the signature some servers ask for
        let all = format!("{{\"validity\":[{{\"type\":\"balance\",\"params\":{{\"address\":\"0x{0}\",\"op\":\">\",\"value\":\"0x{1}\"}}}},{{\"type\":\"nonce\",\"params\":{{\"address\":\"0x{0}\",\"op\":\"!=\",\"value\":\"0x0\"}}}},{UNTIL}],\"validity_signature\":\"0x{2}\"}}", "01".repeat(20), "f".repeat(64), "1b".repeat(65));
        assert_eq!(read(&all, 1000, 300).unwrap().json, all);
        assert!(read(&slot("\"slot\":\"0x8\",\"op\":\"=\",\"value\":\"0x0\""), 1000, 300).unwrap().json.contains("\"slot\":\"0x8\",\"op\":\"=\",\"value\":\"0x0\""));
    }

    #[test]
    fn what_is_not_well_formed_is_not_passed_on() {
        let no = |said: &str, why: &str| {
            let e = read(said, 1000, 300).unwrap_err();
            assert!(e.contains(why), "{said}: {e}");
        };
        no("{\"validity\":[}", "are asked for");
        no("[]", "an object");
        no("{\"validity\":{}}", "a list");
        no("{\"validity\":[]}", "0 conditions");
        no(&format!("{{\"validity\":[{}]}}", vec![UNTIL; 65].join(",")), "65 conditions");
        no(&format!("{{\"validity\":[{UNTIL}],\"maxBlock\":\"0x1\"}}"), "\"maxBlock\" is no field");
        no(&format!("{{\"validity\":[{UNTIL}],\"validity_signature\":\"0x01\"}}"), "65 bytes");
        // the slot's own: a field too many or twice, a sign that is none, numbers that are none
        for (params, why) in [
            ("\"slot\":\"0x8\",\"op\":\"=\",\"value\":\"0x1\",\"not\":\"0x1\"", "\"not\" is no field"),
            ("\"slot\":\"0x8\",\"op\":\"=\",\"op\":\"<\",\"value\":\"0x1\"", "twice"),
            ("\"slot\":\"0x8\",\"op\":\"==\",\"value\":\"0x1\"", "one of"),
            ("\"slot\":\"0x8\",\"value\":\"0x1\"", "one of"),
            ("\"slot\":8,\"op\":\"=\",\"value\":\"0x1\"", "\"slot\""),
            ("\"op\":\"=\",\"value\":\"0x1\"", "\"slot\""),
            ("\"slot\":\"0x8\",\"op\":\"=\",\"value\":\"0x\"", "\"value\""),
            ("\"slot\":\"0x8\",\"mask\":\"0xf0\",\"op\":\"=\",\"value\":\"0x1f\"", "bits that"),
            ("\"slot\":\"0x8\",\"mask\":\"0x0\",\"op\":\"=\",\"value\":\"0x0\"", "a mask of nothing"),
        ] {
            no(&slot(params), &format!("condition 0: {}", if why.starts_with('"') { why } else { "" }));
            no(&slot(params), why);
        }
        no(&slot("\"slot\":\"0x8\",\"op\":\"=\",\"value\":\"0x1\"").replace(&"Ab".repeat(20), "abcd"), "20 bytes");
        no("{\"validity\":[{\"type\":\"flashblock_index\",\"params\":{\"op\":\"<\",\"value\":\"0x1\"}}]}", "block_number are what");
        no(&format!("{{\"validity\":[{{\"type\":\"nonce\",\"params\":{{\"address\":\"0x{}\",\"op\":\"<\",\"value\":\"0x10000000000000000\"}}}}]}}", "01".repeat(20)), "more than any");
    }

    #[test]
    fn the_last_block_is_wanted_and_is_neither_gone_nor_too_far() {
        let blocks = |list: &[(&str, u64)]| {
            let all: Vec<String> = list.iter().map(|(op, n)| format!("{{\"type\":\"block_number\",\"params\":{{\"op\":\"{op}\",\"value\":\"0x{n:x}\"}}}}")).collect();
            read(&format!("{{\"validity\":[{}]}}", all.join(",")), 1000, 300).map(|c| c.last)
        };
        for (list, last) in [(&[("<=", 1001)][..], 1001), (&[("<", 1301)], 1300), (&[("=", 1300)], 1300), (&[("<=", 1200), ("<", 1100), (">", 1050), ("!=", 1099)], 1099)] {
            assert_eq!(blocks(list), Ok(last));
        }
        for (list, why) in [(&[(">=", 1001)][..], "the last block"), (&[("!=", 1001)], "the last block"), (&[("<=", 1000)], "is gone"), (&[("<", 1001)], "is gone"), (&[("<", 0)], "before the first"), (&[("<=", 1301)], "1300 is the last"), (&[("<=", 1100), (">", 1100)], "no block is both"), (&[("=", 1100), ("=", 1101)], "no block is both")] {
            let e = blocks(list).unwrap_err();
            assert!(e.contains(why), "{list:?}: {e}");
        }
    }

    #[test]
    fn a_pools_price_between_two_is_written_as_a_condition_that_reads() {
        // 3,000 USDC (6 decimals) for a WETH (18): the pool's own price at tick -196,255 or so
        let root = root_of(3000.0, (18, 6)).unwrap();
        let back = crate::uni::root_price(&root);
        assert!((back * back * 1e12 / 3000.0 - 1.0).abs() < 1e-15);
        assert_eq!(root_of(1.0, (18, 18)), unhex(&format!("0x{:040x}", 1u128 << 96)));
        assert_eq!([0.0, -1.0, f64::NAN, f64::INFINITY, 1e60, 1e-60].map(|p| root_of(p, (18, 18))), [None; 6]);
        assert_eq!(root_of(2f64.powi(-60), (18, 18)), unhex(&format!("0x{:040x}", 1u128 << 66)), "small ones too");
        let (from, to) = (root_of(2990.0, (18, 6)).unwrap(), root_of(3010.0, (18, 6)).unwrap());
        let c = while_between(&[7; 20], &[0; 32], &from, &to, 1010);
        assert_eq!(read(&c, 1000, 300), Ok(Conditions { json: c.clone(), last: 1010 }));
        assert!(c.contains(&format!("\"slot\":\"0x0\",\"mask\":\"0x{}\",\"op\":\">=\",\"value\":\"0x{}\"", "f".repeat(40), hex(&from).trim_start_matches('0'))), "{c}");
        assert!(from < root && root < to);
    }
}
