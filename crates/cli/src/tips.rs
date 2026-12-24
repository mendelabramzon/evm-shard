//! What others pay for their place.
//!
//! The rollups followed here put what waits for a block (or for a round, of which a block has two on Arbitrum One) in the order
//! of what it pays above the base fee for each unit of its gas ([`txs::Light::bid`]), and only then of when it came. The blocks
//! are heard whole. So what a place cost lately can be told: of all transactions, of the first in each block, and of those that
//! have to do with one contract or one pool, each with its place.
//!
//! None of this is proved: it is what the sequencer signed. And a transaction has to do with a pool if it says so or if it was
//! seen to change it when it was run here ([`Seen`]): one that does neither, by way of a contract never met, is missed.

use crate::heads::Said;
use crate::part::{Address, Word};
use crate::rpc::{data, text};
use crate::txs;
use crate::uni::Def;
use shard_base::keccak::keccak256;
use shard_state::bal::word;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

/// Of so many blocks is remembered what the runs of their transactions changed, and what their base fee was: as many as the heard
/// blocks that are kept.
const BLOCKS: usize = 1024;
/// Slots remembered of one contract that one transaction changed, at the most.
const SLOTS: usize = 64;
/// Transactions told one by one, at the most: the last ones.
const LISTED: usize = 500;

/// What was seen here of the last blocks beside what is heard.
#[derive(Default)]
pub(crate) struct Seen {
    /// The base fee of each block whose header was proved.
    fees: Mutex<BTreeMap<u64, u64>>,
    /// The held contracts that a transaction changed, with their slots, when it was last run: by its block and its hash.
    changed: Mutex<BTreeMap<u64, HashMap<Word, Vec<(Address, Vec<Word>)>>>>,
}

fn last_ones<T>(m: &mut BTreeMap<u64, T>) {
    while m.len() > BLOCKS {
        m.pop_first();
    }
}

impl Seen {
    /// A block is proved, with its base fee. (Where the chain turned, what was said of it and of those after it is no more.)
    pub fn proved(&self, number: u64, base_fee: u64) {
        let mut g = self.fees.lock().unwrap();
        g.split_off(&number);
        g.insert(number, base_fee);
        last_ones(&mut g);
    }

    pub fn fees(&self) -> BTreeMap<u64, u64> {
        self.fees.lock().unwrap().clone()
    }

    /// A transaction of a block was run, for the first time or again on newer ground, and wrote this.
    pub fn ran(&self, block: u64, tx: Word, wrote: &shard_evm::Writes, held: impl Fn(&Address) -> bool) {
        let what: Vec<(Address, Vec<Word>)> = wrote.slots.iter().filter(|(a, s)| held(a) && !s.is_empty()).map(|(a, s)| (*a, s.keys().take(SLOTS).copied().collect())).collect();
        let mut g = self.changed.lock().unwrap();
        let of = g.entry(block).or_default();
        if what.is_empty() {
            of.remove(&tx);
        } else {
            of.insert(tx, what);
        }
        last_ones(&mut g);
    }

    /// Those of a block's transactions that changed that when they were run here.
    pub fn changed(&self, block: u64, what: &What) -> HashSet<Word> {
        let g = self.changed.lock().unwrap();
        let did = |all: &[(Address, Vec<Word>)]| all.iter().any(|(a, s)| *a == what.holder && what.words.is_none_or(|w| w.iter().any(|x| s.contains(x))));
        g.get(&block).into_iter().flatten().filter(|(_, all)| did(all)).map(|(tx, _)| *tx).collect()
    }
}

/// Whether `n` stands somewhere in `b`. (Much is looked through: only where the first byte of it that is not zero fits is all of it
/// compared.)
fn stands_in(b: &[u8], n: &[u8]) -> bool {
    let at = n.iter().position(|x| *x != 0).unwrap_or(0);
    b.windows(n.len()).any(|w| w[at] == n[at] && w == n)
}

/// A contract or a pool, and how a transaction names it.
pub(crate) struct What {
    pub key: String,
    pub name: Option<String>,
    holder: Address,
    /// Of a v4 pool: its own words among all those of the contract that holds it.
    words: Option<[Word; 4]>,
    named: Vec<Vec<u8>>,
}

impl What {
    pub fn contract(a: Address) -> What {
        What { key: format!("0x{}", crate::hex::hex(&a)), name: None, holder: a, words: None, named: vec![a.to_vec()] }
    }

    /// A pool: by its address (v3) or its id (v4), and by its tokens and its fee as those write them that call the exchanges'
    /// own contracts -- the fields of a pool's key one after the other, or a way from token to token.
    pub fn pool(d: &Def) -> What {
        let mut named = vec![if d.v4 { d.id.to_vec() } else { d.holder.to_vec() }];
        if let (Some(a), Some(b)) = (d.token0, d.token1) {
            let fee = d.fee.to_be_bytes();
            if d.v4 {
                named.extend(d.known_spacing().map(|s| [word(&a), word(&b), word(&fee), word(&s.to_be_bytes())].concat()));
            } else {
                for (a, b) in [(a, b), (b, a)] {
                    named.push([&a[..], &fee[1..], &b[..]].concat());
                    named.push([word(&a), word(&b), word(&fee)].concat());
                }
            }
        }
        What { key: d.key(), name: Some(d.name.clone()), holder: d.holder, words: d.v4.then_some(d.words), named }
    }

    fn is_named(&self, t: &txs::Light) -> bool {
        self.words.is_none() && t.to == self.holder || self.named.iter().any(|n| stands_in(t.data, n))
    }
}

/// One of the transactions that have to do with what was asked for.
struct One {
    block: u64,
    index: usize,
    of: usize,
    hash: Word,
    tip: u128,
    ran: bool,
    named: bool,
}

/// How many of them paid anything above the base fee, and what these paid: in the middle, more than all but a tenth and a
/// hundredth of them, the most.
fn paid(tips: &[u128]) -> String {
    let mut p: Vec<u128> = tips.iter().copied().filter(|t| *t > 0).collect();
    p.sort_unstable();
    let at = |share: usize| (p.len() * share).div_ceil(100).checked_sub(1).map_or("null".to_string(), |i| p[i].to_string());
    let share = if tips.is_empty() { "null".to_string() } else { format!("{:.3}", p.len() as f64 / tips.len() as f64) };
    format!("{{\"all\":{},\"paid\":{},\"share\":{share},\"p50\":{},\"p90\":{},\"p99\":{},\"most\":{}}}", tips.len(), p.len(), at(50), at(90), at(99), at(100))
}

/// What is told of the transactions of these blocks (in their order), and of those among them that have to do with `what`:
/// `changed` says which of a block's changed it. None: no base fee is known yet, or there is no transaction.
pub(crate) fn tell(blocks: impl Iterator<Item = Said>, fees: &BTreeMap<u64, u64>, what: Option<&What>, changed: impl Fn(u64, &What) -> HashSet<Word>) -> Option<String> {
    // a block's own base fee, or that of the nearest whose header is proved
    let fee_of = |n: u64| {
        let (below, above) = (fees.range(..=n).next_back(), fees.range(n..).next());
        below.into_iter().chain(above).min_by_key(|(m, _)| m.abs_diff(n)).map(|(m, f)| (*m == n, *f as u128))
    };
    let (mut all, mut first, mut ones) = (Vec::new(), Vec::new(), Vec::new());
    let (mut span, mut n, mut own, mut not_read) = (None, 0, 0, 0);
    for b in blocks {
        let (is, base_fee) = fee_of(b.number)?;
        (span, n, own) = (Some((span.map_or(b.number, |s: (u64, u64)| s.0), b.number)), n + 1, own + is as usize);
        let (mut leads, did) = (true, what.map(|w| changed(b.number, w)).unwrap_or_default());
        // (what an OP Stack chain puts into its blocks by itself, before all others and after them, pays for no place)
        for (index, raw) in b.txs.iter().enumerate().filter(|(_, t)| !matches!(t.first(), Some(0x7d | 0x7e))) {
            let Some(t) = txs::light(raw) else {
                (not_read, leads) = (not_read + 1, false);
                continue;
            };
            let tip = t.bid(base_fee);
            all.push(tip);
            if std::mem::take(&mut leads) {
                first.push(tip);
            }
            let named = what.is_some_and(|w| w.is_named(&t));
            if named || !did.is_empty() {
                let hash = keccak256(raw);
                let ran = did.contains(&hash);
                if ran || named {
                    ones.push(One { block: b.number, index, of: b.txs.len(), hash, tip, ran, named });
                }
            }
        }
    }
    if all.is_empty() {
        return None;
    }
    first.sort_unstable();
    let of = what.map_or(String::new(), |w| {
        let tips: Vec<u128> = ones.iter().map(|o| o.tip).collect();
        let one = |o: &One| format!("{{\"block\":{},\"index\":{},\"of\":{},\"hash\":{},\"tip\":{},\"by\":\"{}\"}}", o.block, o.index, o.of, data(&o.hash), o.tip, match (o.ran, o.named) { (true, true) => "run, name", (true, _) => "run", _ => "name" });
        let list: Vec<String> = ones[ones.len().saturating_sub(LISTED)..].iter().map(one).collect();
        format!(",\"of\":{{\"key\":{},\"name\":{},\"txs\":{},\"list\":[{}]}}", text(&w.key), w.name.as_ref().map_or("null".into(), |n| text(n)), paid(&tips), list.join(","))
    });
    let ((from, to), (last, fee)) = (span?, fees.last_key_value()?);
    Some(format!(
        "{{\"from\":{from},\"to\":{to},\"blocks\":{n},\"base_fee\":{{\"wei\":{fee},\"block\":{last},\"own\":{own}}},\"txs\":{},\"first\":{{\"blocks\":{},\"least\":{},\"p50\":{},\"most\":{}}},\"not_read\":{not_read}{of},\"how\":{{\"txs\":\"heard in blocks that the sequencer signed, without those the chain makes itself\",\"tips\":\"wei a unit of gas above the base fee: min(maxPriorityFeePerGas, maxFeePerGas - base fee), shares of those that paid any\",\"base_fee\":\"of the blocks whose header is proved (own) their own, of the others that of the nearest of these\",\"first\":\"the first transaction of each block\",\"of\":\"name: it goes there, or its data names it; run: it changed it when it was run here; one that shows neither is missed\"}}}}",
        paid(&all),
        first.len(),
        first.first().map_or("null".into(), |x| x.to_string()),
        first.get(first.len().div_ceil(2).saturating_sub(1)).map_or("null".into(), |x| x.to_string()),
        first.last().map_or("null".into(), |x| x.to_string()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc::{elements, member};
    use crate::uni::Tokens;

    fn tx(nonce: u64, tip: u128, max_fee: u128, to: Address, data: &[u8]) -> Vec<u8> {
        crate::cost::Unsigned { chain: 4663, nonce, tip, max_fee, gas: 100_000, to: Some(to), value: [0; 32], data }.as_if_signed()
    }

    fn block(number: u64, txs: Vec<Vec<u8>>) -> Said {
        Said { number, hash: [number as u8; 32], parent: None, state_root: None, header: None, time: 0, l1_block: 0, heard: 1, txs }
    }

    fn part<'a>(told: &'a str, keys: &[&str]) -> &'a str {
        keys.iter().fold(told, |t, k| member(t, k).unwrap_or_else(|| panic!("{k}: {t}")))
    }

    #[test]
    fn what_was_paid_is_told_of_all_of_the_first_and_of_those_that_have_to_do_with_a_pool() {
        let tokens = Tokens::read_text("A 0x0101010101010101010101010101010101010101 6 USD\nB 0x0202020202020202020202020202020202020202 18 ETH").unwrap();
        let (a, b, router) = ([1u8; 20], [2u8; 20], [9u8; 20]);
        let code = [word(&a), word(&b)].concat();
        let v3 = Def::of_line(&format!("0x{}=v3-A-B-500", "77".repeat(20)), &[4; 20], &tokens, &|_| Some(code.clone())).unwrap();
        let id = crate::pools::v4_id(&a, &b, 3000, 60, &[0; 20]);
        let v4 = Def::of_line(&format!("v4:0x{}=v4-A-B-3000-60", crate::hex::hex(&id)), &[4; 20], &tokens, &|_| None).unwrap();
        assert!(v3.proved && v4.proved);
        let key = [word(&a), word(&b), word(&3000u32.to_be_bytes()), word(&[60])].concat();
        let way = [&b[..], &[0, 1, 0xf4], &a[..]].concat();
        let blocks = [
            // the chain's own first; then the one that leads, at 30; one that pays only what its most leaves above the base fee
            block(10, vec![vec![0x7e, 0xc0], tx(1, 30, 1000, router, &way), tx(2, 50, 110, router, &[]), vec![3, 0xc0]]),
            block(11, vec![tx(3, 0, 1000, router, &key), tx(4, 7, 1000, [0x77; 20], &[1])]),
            block(12, vec![]),
            block(14, vec![tx(5, 12, 1000, router, &[5; 40])]),
        ];
        let fees: BTreeMap<u64, u64> = [(10, 100), (13, 995)].into();
        let last = keccak256(&blocks[3].txs[0]);
        let ran = |n: u64, _: &What| if n == 14 { [last].into() } else { HashSet::new() };
        let tell = |some: &[Said], fees: &BTreeMap<u64, u64>, what: Option<&What>| super::tell(some.iter().cloned(), fees, what, ran);
        let told = tell(&blocks, &fees, None).unwrap();
        assert!(shard_base::json::valid(told.as_bytes()), "{told}");
        // (block 11 is nearest to 10: 100; block 14 to 13, whose base fee leaves 5 of 12)
        assert_eq!(part(&told, &["txs"]), "{\"all\":5,\"paid\":4,\"share\":0.800,\"p50\":7,\"p90\":30,\"p99\":30,\"most\":30}");
        assert_eq!(part(&told, &["first"]), "{\"blocks\":3,\"least\":0,\"p50\":5,\"most\":30}");
        assert_eq!((part(&told, &["base_fee"]), part(&told, &["not_read"]), part(&told, &["blocks"])), ("{\"wei\":995,\"block\":13,\"own\":1}", "1", "4"));
        assert!(member(&told, "of").is_none());
        // of a pool: by its address or the way through it, by its key's fields, by what the runs changed
        let of = |w: &What| {
            let told = tell(&blocks, &fees, Some(w)).unwrap();
            assert!(shard_base::json::valid(told.as_bytes()), "{told}");
            elements(part(&told, &["of", "list"])).iter().map(|o| (part(o, &["block"]).to_string(), part(o, &["index"]).to_string(), part(o, &["of"]).to_string(), part(o, &["by"]).to_string())).collect::<Vec<_>>()
        };
        let one = |b: &str, i: &str, of: &str, by: &str| (b.to_string(), i.to_string(), of.to_string(), format!("\"{by}\""));
        assert_eq!(of(&What::pool(&v3)), [one("10", "1", "4", "name"), one("11", "1", "2", "name"), one("14", "0", "1", "run")]);
        assert_eq!(of(&What::pool(&v4)), [one("11", "0", "2", "name"), one("14", "0", "1", "run")]);
        assert_eq!(of(&What::contract([0x77; 20])), [one("11", "1", "2", "name"), one("14", "0", "1", "run")]);
        assert_eq!([&[0, 0, 7][..], &[7, 1], &[0, 0], &[1, 7]].map(|n| stands_in(&[0, 0, 0, 7, 1], n)), [true, true, true, false]);
        assert!(!stands_in(&[7], &[7, 7]) && !stands_in(&[], &[1]));
        // nothing to tell of
        assert!(tell(&blocks, &BTreeMap::new(), None).is_none() && tell(&blocks[2..3], &fees, None).is_none() && tell(&[], &fees, None).is_none());
    }

    /// What the last run of a transaction changed is what counts, and of the contract that holds every v4 pool only the pool's
    /// own words.
    #[test]
    fn what_a_transaction_changed_is_known_by_its_last_run() {
        let tokens = Tokens::default();
        let v4 = Def::of_line(&format!("v4:0x{}=v4-A-B-3000-60", "ab".repeat(32)), &[4; 20], &tokens, &|_| None).unwrap();
        let (pool, manager, seen) = (What::pool(&v4), What::contract([4; 20]), Seen::default());
        let wrote = |slots: &[(Address, Word)]| {
            let mut w = shard_evm::Writes::default();
            for (a, k) in slots {
                w.slots.entry(*a).or_default().insert(*k, [1; 32]);
            }
            w
        };
        let held = |a: &Address| *a == [4; 20];
        let is = |tx: u8| (seen.changed(7, &pool).contains(&[tx; 32]), seen.changed(7, &manager).contains(&[tx; 32]));
        seen.ran(7, [1; 32], &wrote(&[([4; 20], v4.words[0])]), held);
        seen.ran(7, [2; 32], &wrote(&[([4; 20], [9; 32]), ([5; 20], v4.words[0])]), held);
        seen.ran(7, [3; 32], &wrote(&[([5; 20], [9; 32])]), held);
        assert_eq!([is(1), is(2), is(3), is(4)], [(true, true), (false, true), (false, false), (false, false)]);
        seen.ran(7, [1; 32], &wrote(&[]), held);
        assert_eq!((is(1), seen.changed(8, &manager).len()), ((false, false), 0));
        // as many blocks are remembered as are heard; and a base fee goes with its block when the chain turns
        (8..8 + BLOCKS as u64).for_each(|n| seen.ran(n, [1; 32], &wrote(&[([4; 20], [9; 32])]), held));
        assert_eq!((is(2), seen.changed(8, &manager)), ((false, false), [[1; 32]].into()));
        for (n, fee) in [(5, 50), (6, 60), (8, 80), (6, 61), (9, 90)] {
            seen.proved(n, fee);
        }
        assert_eq!(seen.fees(), [(5, 50), (6, 61), (9, 90)].into());
    }
}
