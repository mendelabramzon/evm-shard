//! What the network asks of a signed transaction, asked here before anybody is given it (`run --send`: [`crate::send`]).
//!
//! A node ends its session with whoever gives it a transaction that cannot be valid, and one that is given many which its pool
//! does not take stops listening (`docs/research/2026-12-22/send.md`, 1.2). So all that can be known here is looked at here: what
//! the transaction says of itself ([`read`]), what the rules ask of any in the next block ([`Offer::fits`]), and what its sender
//! has ([`Offer::payable`]). Where one of them says no, the transaction has not left this machine: whoever is told so may sign
//! another in its place.
//!
//! What is said begins with geth's own words where geth has some: the libraries of those who send look for them.

use crate::chain::Block;
use crate::hex::hex;
use crate::rpc::Refusal;
use crate::txs::{self, Tx};
use crate::uni::small;
use shard_base::header::Header;
use shard_base::rlp;
use shard_evm::Acct;

type Word = [u8; 32];

/// The most bytes of one that the nodes' pools take.
const SIZE: usize = 128 << 10;
/// Half the order of the curve: a signature's `s` is at most that (EIP-2), or everybody could make a second transaction of it.
const HALF: Word = [
    0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x5d, 0x57, 0x6e, 0x73, 0x57, 0xa4, 0x50, 0x1d, 0xdf, 0xe9, 0x2f, 0x46, 0x68, 0x1b, 0x20, 0xa0,
];
/// One of a number that is out already takes its place in a node's pool if it pays more by this part, both in all and for its
/// place in the block (percent).
const BUMP: u64 = 10;

/// An amount of wei: 256 bits, the upper half first.
pub type Wei = (u128, u128);

pub fn wei(w: &Word) -> Wei {
    (u128::from_be_bytes(w[..16].try_into().unwrap()), u128::from_be_bytes(w[16..].try_into().unwrap()))
}

/// None: more than there can be.
pub fn sum(a: Wei, b: Wei) -> Option<Wei> {
    let (low, over) = a.1.overflowing_add(b.1);
    Some((a.0.checked_add(b.0)?.checked_add(over as u128)?, low))
}

fn times(price: u128, gas: u64) -> Wei {
    let (high, low) = ((price >> 64) * gas as u128, (price as u64 as u128) * gas as u128);
    let (l, over) = low.overflowing_add(high << 64);
    ((high >> 64) + over as u128, l)
}

/// As it is told: digits, or hex where it is more than a u128.
pub fn digits(a: Wei) -> String {
    if a.0 == 0 { a.1.to_string() } else { format!("0x{:x}{:032x}", a.0, a.1) }
}

/// The base fee of the block after one (EIP-1559): what that one used of its gas against the half of its limit moves it by an
/// eighth at the most.
pub fn next_base_fee(base: u128, used: u64, limit: u64) -> u128 {
    let target = (limit / 2) as u128;
    let by = |away: u128| base * away / target / 8;
    match (used as u128).checked_sub(target) {
        _ if target == 0 => base,
        Some(0) => base,
        Some(more) => base + by(more).max(1),
        None => base - by(target - used as u128),
    }
}

/// What the rules are for the block after the head. They are the head's own: the nodes judge by it as well, and what the first
/// block under other rules does not take is given to nobody once that is the head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules {
    pub amsterdam: bool,
    pub gas_limit: u64,
    pub base_fee: u128,
}

impl Rules {
    /// None: the head's header is not held.
    pub fn after(head: &Block) -> Option<Rules> {
        let limit = Header::read(&head.raw)?.fields[9].uint()?;
        Some(Rules { amsterdam: head.bal_hash.is_some(), gas_limit: limit, base_fee: next_base_fee(head.base_fee as u128, head.gas_used, limit) })
    }
}

/// A transaction that could be somebody's to pass on: signed for this chain, of a kind that is passed on.
#[derive(Clone, Debug)]
pub struct Offer {
    pub tx: Tx,
    /// Accounts and slots that it names beforehand, and accounts that it lets take on code.
    listed: (u64, u64),
    sets: u64,
}

/// How many accounts and slots an access list names. None: it is none.
fn listed(list: &rlp::Item) -> Option<(u64, u64)> {
    let (mut rest, mut n) = (list.list.then_some(list.body)?, (0, 0));
    while !rest.is_empty() {
        let one = rlp::take(&mut rest)?;
        let mut f = one.list.then_some(one.body)?;
        let (a, slots) = (rlp::take(&mut f)?.bytes()?, rlp::take(&mut f)?);
        let mut s = slots.list.then_some(slots.body).filter(|_| a.len() == 20 && f.is_empty())?;
        n.0 += 1;
        while !s.is_empty() {
            rlp::take(&mut s)?.bytes().filter(|k| k.len() == 32)?;
            n.1 += 1;
        }
    }
    Some(n)
}

/// How many accounts a list of authorizations lets take on code: `[chain, address, nonce, parity, r, s]` each. (Who signed them is
/// not looked at: one that is not good is passed over by the chain, and the transaction is valid all the same.)
fn authorizations(list: &rlp::Item) -> Option<u64> {
    let (mut rest, mut n) = (list.list.then_some(list.body)?, 0);
    while !rest.is_empty() {
        let one = rlp::take(&mut rest)?;
        let mut f = one.list.then_some(one.body)?;
        rlp::take(&mut f)?.num(32)?;
        rlp::take(&mut f)?.bytes().filter(|a| a.len() == 20)?;
        for most in [8, 1, 32, 32] {
            rlp::take(&mut f)?.num(most)?;
        }
        f.is_empty().then_some(())?;
        n += 1;
    }
    Some(n)
}

/// Reads a transaction signed for `chain`, or says why it is none that could be passed on.
pub fn read(raw: &[u8], chain: u64) -> Result<Offer, Refusal> {
    let no = |why: &str| Err(Refusal::from((-32602, why.to_string())));
    let kind = match raw.first() {
        None => return no("a signed transaction's bytes are asked for"),
        Some(3) => return no("transaction type not supported: 3: a transaction with blobs goes with the blobs themselves, and in another way: this node does not pass them on"),
        Some(k @ (0 | 5..=0x7f)) => return no(&format!("transaction type not supported: {k}")),
        Some(k) if *k < 0x80 => *k as usize,
        Some(_) => 0,
    };
    if raw.len() > SIZE {
        return no(&format!("oversized data: transaction size {}, limit {SIZE}", raw.len()));
    }
    match txs::chain_of(raw) {
        Some(Some(c)) if c == chain => {}
        Some(None) => return no("only replay-protected (EIP-155) transactions allowed: this one is signed for no chain"),
        Some(Some(c)) => return no(&format!("invalid sender: invalid chain id for signer: have {c} want {chain}")),
        None => return no("not a signed transaction"),
    }
    let Some(tx) = txs::read(raw, chain) else { return no("not a signed transaction: something in it does not read, or its signature is nobody's") };
    // (it was read: these are its fields, all of them)
    let (mut rest, mut fields) = (rlp::item(if kind > 0 { &raw[1..] } else { raw }).map_or(&[][..], |x| x.0.body), Vec::with_capacity(13));
    while let Some(f) = rlp::take(&mut rest) {
        fields.push(f);
    }
    let s = fields.last().and_then(|f| f.num(32)).unwrap_or(&[]);
    if s.len() == 32 && s > &HALF[..] {
        return no("invalid sender: invalid transaction v, r, s values: its s is of the upper half (EIP-2)");
    }
    let names = if kind == 0 { Some((0, 0)) } else { fields.get(if kind == 1 { 7 } else { 8 }).and_then(listed) };
    let sets = if kind == 4 { fields.get(9).and_then(authorizations) } else { Some(0) };
    let (Some(listed), Some(sets)) = (names, sets) else { return no("not a signed transaction: its access list or its authorizations do not read") };
    if kind == 4 && tx.to.is_none() {
        return no("EIP-7702 transaction cannot be used to create contract");
    }
    if kind == 4 && sets == 0 {
        return no("EIP-7702 transaction with empty auth list");
    }
    Ok(Offer { tx, listed, sets })
}

impl Offer {
    /// The most it can take from its sender. None: more than there can be.
    pub fn cost(&self) -> Option<Wei> {
        sum(times(self.tx.max_fee, self.tx.gas), wei(&self.tx.value))
    }

    /// Whether any sender could have it in the next block.
    pub fn fits(&self, r: &Rules) -> Result<(), String> {
        let t = &self.tx;
        let l = shard_evm::least(r.amsterdam, &t.from, t.to.as_ref(), &t.value, &t.data, self.listed, self.sets);
        let needs = l.intrinsic.max(l.floor);
        if t.to.is_none() && t.data.len() > l.initcode {
            return Err(format!("max initcode size exceeded: code size {} limit {}", t.data.len(), l.initcode));
        }
        if !r.amsterdam && t.gas > l.cap {
            return Err(format!("transaction gas limit too high (cap: {}, tx: {})", l.cap, t.gas));
        }
        if t.gas > r.gas_limit {
            return Err(format!("exceeds block gas limit: {} of {}", t.gas, r.gas_limit));
        }
        if t.tip > t.max_fee {
            return Err(format!("max priority fee per gas higher than max fee per gas: {} and {}", t.tip, t.max_fee));
        }
        if t.nonce == u64::MAX {
            return Err("nonce has max value".into());
        }
        if t.gas < l.intrinsic {
            return Err(format!("intrinsic gas too low: have {}, want {needs}", t.gas));
        }
        if t.gas < l.floor {
            return Err(format!("insufficient gas for floor data gas cost: have {}, want {needs}", t.gas));
        }
        if needs > l.cap {
            return Err(format!("transaction gas limit too high: it costs {needs} before its first step, and {} at the most is allowed", l.cap));
        }
        // (the least that a node's pool takes, if nobody told it another)
        if t.tip == 0 {
            return Err("transaction gas price below minimum: gas tip cap 0, minimum needed 1".into());
        }
        Ok(())
    }

    /// Whether this sender can pay for it and it is his next: `next` is his next number and `spent` what those cost that went from
    /// here before and are in no block yet.
    pub fn payable(&self, r: &Rules, who: &Acct, next: u64, spent: Wei) -> Result<(), String> {
        let t = &self.tx;
        if t.nonce < who.nonce {
            return Err(format!("nonce too low: next nonce {}, tx nonce {}", who.nonce, t.nonce));
        }
        if t.nonce > next {
            return Err(format!("nonce too high: next nonce {next}, tx nonce {}: nodes pass on none before the ones before it", t.nonce));
        }
        if who.has_code() && !who.code.as_ref().is_some_and(|c| c.len() == 23 && c.starts_with(&[0xef, 0x01, 0x00])) {
            return Err(format!("sender not an eoa: 0x{} has code (EIP-3607)", hex(&t.from)));
        }
        let (has, cost) = (wei(&who.balance), self.cost());
        if cost.and_then(|c| sum(c, spent)).is_none_or(|all| all > has) {
            let before = if spent == (0, 0) { String::new() } else { format!(", those sent before it {}", digits(spent)) };
            return Err(format!("insufficient funds for gas * price + value: balance {}, tx cost {}{before}", digits(has), cost.map_or("over 2^256".into(), digits)));
        }
        self.wanted(r)
    }

    /// Whether what it pays is enough for the next block at all.
    pub fn wanted(&self, r: &Rules) -> Result<(), String> {
        if self.tx.max_fee < r.base_fee {
            return Err(format!("max fee per gas less than block base fee: {} and {} in the next block", self.tx.max_fee, r.base_fee));
        }
        Ok(())
    }

    /// Whether it takes the place of one of the same number that is out: the nodes keep that one if this pays too little more. (A tenth more in whole wei,
    /// rounded down as they and most programs reckon it.)
    pub fn outbids(&self, old: &Tx) -> Result<(), String> {
        let more = |new: u128, old: u128| new > old && sum(times(new, 100), (0, 99)).is_some_and(|n| n >= times(old, 100 + BUMP));
        let t = &self.tx;
        if more(t.max_fee, old.max_fee) && more(t.tip, old.tip) {
            return Ok(());
        }
        Err(format!("replacement transaction underpriced: 0x{} of the same number is out with {} and a tip of {}: {BUMP}% more of both is needed", hex(&old.hash), old.max_fee, old.tip))
    }
}

/// What is known of a sender, for whoever has to find out why a transaction was refused: as the door writes it. `beside`: another of his with the
/// same number, and what became of it.
pub fn known(head: u64, who: &Acct, next: u64, r: &Rules, beside: Option<(&str, Word)>) -> String {
    let has = small(&who.balance).map_or_else(|| format!("0x{}", hex(&who.balance)), |x| x.to_string());
    format!("{{\"next_nonce\":{next},\"block\":{head},\"nonce\":{},\"balance\":\"{has}\",\"base_fee\":{}{}}}", who.nonce, r.base_fee, named(beside))
}

/// Another transaction with the same number, as a member more of what is known: whoever paid with that one too must not pay again with a later number.
pub fn named(beside: Option<(&str, Word)>) -> String {
    beside.map_or_else(String::new, |(what, h)| format!(",\"{what}\":\"0x{}\"", hex(&h)))
}

#[cfg(test)]
pub mod draft {
    //! Transactions of every kind, signed with keys of the tests' own.

    use super::*;
    use secp256k1::{Message, Secp256k1, SecretKey};
    use shard_base::keccak::keccak256;

    #[derive(Clone)]
    pub struct Draft {
        pub kind: u8,
        pub chain: u64,
        pub nonce: u64,
        pub tip: u128,
        pub max_fee: u128,
        pub gas: u64,
        /// Empty: it creates a contract.
        pub to: Vec<u8>,
        pub value: u128,
        pub data: Vec<u8>,
        /// Its access list and its authorizations, as they are written.
        pub list: Vec<u8>,
        pub sets: Vec<u8>,
    }

    impl Default for Draft {
        fn default() -> Draft {
            Draft { kind: 2, chain: 1, nonce: 9, tip: 1_000_000_000, max_fee: 2_000_000_000, gas: 60_000, to: vec![0x77; 20], value: 5, data: vec![], list: vec![0xc0], sets: vec![0xc0] }
        }
    }

    pub fn key(n: u8) -> SecretKey {
        SecretKey::from_slice(&[n; 32]).unwrap()
    }

    pub fn put(b: &[u8]) -> Vec<u8> {
        let mut o = Vec::new();
        rlp::put_bytes(b, &mut o);
        o
    }

    pub fn number(n: u128) -> Vec<u8> {
        put(&n.to_be_bytes()[n.leading_zeros() as usize / 8..])
    }

    pub fn list(items: &[Vec<u8>]) -> Vec<u8> {
        let mut o = Vec::new();
        rlp::put_list(&items.concat(), &mut o);
        o
    }

    /// One authorization of an account that takes on the code of `to`.
    pub fn sets(to: &[u8]) -> Vec<u8> {
        list(&[number(1), put(to), number(4), number(1), put(&[5; 32]), put(&[6; 32])])
    }

    impl Draft {
        pub fn signed(&self, key: &SecretKey) -> Vec<u8> {
            self.sign(key, false)
        }

        /// `high`: with the other `s` that the same signature can have, which only the oldest nodes took.
        pub fn sign(&self, key: &SecretKey, high: bool) -> Vec<u8> {
            let k = self.kind;
            let mut f = if k > 0 { vec![number(self.chain as u128)] } else { vec![] };
            f.push(number(self.nonce as u128));
            if k >= 2 {
                f.push(number(self.tip));
            }
            f.extend([number(self.max_fee), number(self.gas as u128), put(&self.to), number(self.value), put(&self.data)]);
            if k > 0 {
                f.push(self.list.clone());
            }
            if k == 4 {
                f.push(self.sets.clone());
            }
            if k == 3 {
                // (what it pays for its blobs' gas, and one blob's hash)
                f.extend([number(1), list(&[put(&[1; 32])])]);
            }
            let mut signed = f.clone();
            if k == 0 {
                signed.extend([number(self.chain as u128), number(0), number(0)]);
            }
            let first = if k > 0 { vec![k] } else { vec![] };
            let digest = keccak256(&[&first[..], &list(&signed)].concat());
            let (id, sig) = Secp256k1::signing_only().sign_ecdsa_recoverable(&Message::from_digest(digest), key).serialize_compact();
            let (mut parity, mut s) = (id.to_i32() as u128, sig[32..].to_vec());
            if high {
                (parity, s) = (1 - parity, SecretKey::from_slice(&s).unwrap().negate().secret_bytes().to_vec());
            }
            let bare = |b: &[u8]| put(&b[b.iter().take_while(|x| **x == 0).count()..]);
            f.extend([number(if k > 0 { parity } else { 35 + 2 * self.chain as u128 + parity }), bare(&sig[..32]), bare(&s)]);
            [&first[..], &list(&f)].concat()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::draft::*;
    use super::*;
    use crate::keep::address_of;
    use shard_base::keccak::keccak256;
    use std::sync::Arc;

    const OSAKA: Rules = Rules { amsterdam: false, gas_limit: 60_000_000, base_fee: 1_000_000_000 };
    const AMSTERDAM: Rules = Rules { amsterdam: true, gas_limit: 200_000_000, base_fee: 1_000_000_000 };

    fn why(d: &Draft) -> String {
        let e = read(&d.signed(&key(7)), 1).unwrap_err();
        assert_eq!((e.code, e.data), (-32602, None));
        e.why
    }

    #[test]
    fn each_kind_signed_for_this_chain_is_read() {
        let names = list(&[list(&[put(&[1; 20]), list(&[put(&[2; 32]), put(&[3; 32])])]), list(&[put(&[4; 20]), list(&[])])]);
        for kind in [0, 1, 2, 4] {
            let d = Draft { kind, list: names.clone(), sets: list(&[sets(&[8; 20])]), ..Draft::default() };
            let (raw, me) = (d.signed(&key(7)), address_of(&key(7)));
            let o = read(&raw, 1).unwrap();
            assert_eq!((o.tx.from, o.tx.nonce, o.tx.hash, o.tx.tip), (me, 9, keccak256(&raw), if kind >= 2 { d.tip } else { d.max_fee }), "{kind}");
            assert_eq!((o.listed, o.sets), (if kind > 0 { (2, 2) } else { (0, 0) }, (kind == 4) as u64));
            assert_eq!(o.cost(), Some((0, 60_000 * 2_000_000_000 + 5)));
            // whoever changes the signature's `s` to its other half has another transaction of the same: no node takes it
            let e = read(&d.sign(&key(7), true), 1).unwrap_err();
            assert!(e.why.starts_with("invalid sender: invalid transaction v, r, s values"), "{kind}: {}", e.why);
        }
    }

    #[test]
    fn what_is_none_that_could_be_passed_on_is_refused_with_a_word_why() {
        let d = Draft::default();
        let raw = d.signed(&key(7));
        let no = |raw: &[u8], says: &str| {
            let e = read(raw, 1).unwrap_err();
            assert!(e.code == -32602 && e.why.starts_with(says), "{says}: {}", e.why);
        };
        no(&[], "a signed transaction's bytes are asked for");
        no(&[&[3], &raw[1..]].concat(), "transaction type not supported: 3: a transaction with blobs goes with the blobs themselves");
        no(&Draft { kind: 3, ..d.clone() }.signed(&key(7)), "transaction type not supported: 3");
        for kind in [0, 5, 6, 0x7e] {
            no(&[&[kind], &raw[1..]].concat(), &format!("transaction type not supported: {kind}"));
        }
        // another's kind of the same bytes, a byte less or more, a string, a number with a zero before it
        for bad in [[&[1], &raw[1..]].concat(), raw[..raw.len() - 1].to_vec(), [&raw[..], &[0]].concat(), vec![0x83, 1, 2, 3], vec![0xc0], vec![2, 0xc0], vec![2]] {
            no(&bad, "not a signed transaction");
        }
        let (at, mut zero) = (raw.windows(3).position(|w| w == [0xea, 0x60, 0x94]).unwrap(), raw.clone());
        assert_eq!(zero[at - 1], 0x82);
        (zero[at - 1], zero[2]) = (0x83, raw[2] + 1);
        zero.insert(at, 0);
        no(&zero, "not a signed transaction");
        no(&Draft { chain: 5, ..d.clone() }.signed(&key(7)), "invalid sender: invalid chain id for signer: have 5 want 1");
        no(&Draft { chain: 5, kind: 0, ..d.clone() }.signed(&key(7)), "invalid sender: invalid chain id for signer: have 5 want 1");
        let none = [&[0x80, 9, 0x82, 0x52, 8, 0x94][..], &[7; 20], &[0x80, 0x80, 27, 3, 4]].concat();
        no(&[&[0xc0 + none.len() as u8], &none[..]].concat(), "only replay-protected (EIP-155) transactions allowed");
        let long = Draft { data: vec![1; SIZE], ..d.clone() }.signed(&key(7));
        no(&long, &format!("oversized data: transaction size {}, limit 131072", long.len()));
        // what it names beforehand and whom it lets take on code: written as that is written, or it is none
        let odd = [put(&[1; 20]), list(&[put(&[1; 20])]), list(&[list(&[put(&[1; 19]), list(&[])])]), list(&[list(&[put(&[1; 20]), list(&[put(&[1; 31])])])]), list(&[list(&[put(&[1; 20]), list(&[]), list(&[])])])];
        for l in odd {
            assert!(why(&Draft { list: l, ..d.clone() }).starts_with("not a signed transaction"));
        }
        let d = Draft { kind: 4, ..d };
        let short = list(&[number(1), put(&[8; 20]), number(4), number(1), put(&[5; 32])]);
        let wide = list(&[number(1), put(&[8; 20]), number(4), number(256), put(&[5; 32]), put(&[6; 32])]);
        for l in [put(&[1; 20]), list(&[short]), list(&[wide]), list(&[sets(&[8; 19])])] {
            assert!(why(&Draft { sets: l, ..d.clone() }).starts_with("not a signed transaction"));
        }
        assert_eq!(why(&d), "EIP-7702 transaction with empty auth list");
        assert_eq!(why(&Draft { to: vec![], sets: list(&[sets(&[8; 20])]), ..d }), "EIP-7702 transaction cannot be used to create contract");
    }

    #[test]
    fn what_the_rules_ask_of_any_is_asked_here_first() {
        let says = |d: Draft, r: &Rules| read(&d.signed(&key(7)), 1).unwrap().fits(r).err().unwrap_or_default();
        let d = Draft::default();
        for r in [&OSAKA, &AMSTERDAM] {
            assert_eq!(says(d.clone(), r), "");
            assert_eq!(says(Draft { tip: d.max_fee, ..d.clone() }, r), "");
            assert!(says(Draft { tip: d.max_fee + 1, ..d.clone() }, r).starts_with("max priority fee per gas higher than max fee per gas"));
            assert!(says(Draft { tip: 0, ..d.clone() }, r).starts_with("transaction gas price below minimum: gas tip cap 0"));
            assert!(says(Draft { nonce: u64::MAX, ..d.clone() }, r).starts_with("nonce has max value"));
            assert!(says(Draft { gas: r.gas_limit + 1, ..d.clone() }, &Rules { amsterdam: true, ..*r }).starts_with("exceeds block gas limit"));
            // (its least by the data's own price is more than what it costs to begin)
            let much = |gas| Draft { data: vec![1; 1_000], gas, ..d.clone() };
            let (least, begins) = if r.amsterdam { (21_000 + 64_000, 21_000 + 16_000) } else { (21_000 + 40_000, 21_000 + 16_000) };
            assert_eq!(says(much(least), r), "");
            assert_eq!(says(much(least - 1), r), format!("insufficient gas for floor data gas cost: have {}, want {least}", least - 1));
            assert_eq!(says(much(begins - 1), r), format!("intrinsic gas too low: have {}, want {least}", begins - 1));
            // code that makes a contract may be so long
            let most = if r.amsterdam { 131_072 - 200 } else { 49_152 };
            let makes = |n: usize| Draft { to: vec![], data: vec![0; n], gas: 16_000_000, ..d.clone() };
            assert_eq!(says(makes(most), r), "");
            assert!(r.amsterdam || says(makes(most + 1), r).starts_with("max initcode size exceeded: code size 49153 limit 49152"));
        }
        // sent to somebody for nothing: cheaper from Amsterdam on; and gas above the cap is for new state there
        let nothing = Draft { value: 0, gas: 15_000, ..d.clone() };
        assert_eq!((says(nothing.clone(), &AMSTERDAM), says(nothing, &OSAKA)), (String::new(), "intrinsic gas too low: have 15000, want 21000".into()));
        let much = Draft { gas: (1 << 24) + 1, ..d };
        assert_eq!((says(much.clone(), &AMSTERDAM), says(much, &OSAKA)), (String::new(), "transaction gas limit too high (cap: 16777216, tx: 16777217)".into()));
    }

    #[test]
    fn a_sender_can_have_only_what_he_can_pay_for_and_only_his_next() {
        let o = |d: Draft| read(&d.signed(&key(7)), 1).unwrap();
        let (d, cost) = (Draft::default(), 60_000 * 2_000_000_000 + 5u128);
        let has = |nonce: u64, wei: u128, code: &[u8]| Acct {
            nonce,
            balance: [&[0; 16][..], &wei.to_be_bytes()].concat().try_into().unwrap(),
            code_hash: keccak256(code),
            code: (!code.is_empty()).then(|| Arc::new(code.to_vec())),
        };
        let says = |d: &Draft, who: &Acct, next: u64, spent: u128| o(d.clone()).payable(&OSAKA, who, next, (0, spent)).err().unwrap_or_default();
        assert_eq!(says(&d, &has(9, cost, &[]), 9, 0), "");
        assert_eq!(says(&d, &has(9, cost - 1, &[]), 9, 0), format!("insufficient funds for gas * price + value: balance {}, tx cost {cost}", cost - 1));
        assert_eq!(says(&d, &has(8, cost + 6, &[]), 9, 7), format!("insufficient funds for gas * price + value: balance {}, tx cost {cost}, those sent before it 7", cost + 6));
        assert_eq!(says(&d, &has(8, cost + 7, &[]), 9, 7), "");
        assert_eq!(says(&d, &has(10, cost, &[]), 10, 0), "nonce too low: next nonce 10, tx nonce 9");
        assert!(says(&d, &has(8, cost, &[]), 8, 0).starts_with("nonce too high: next nonce 8, tx nonce 9"));
        // an account with code sends nothing, unless the code is only a word of whose it is (EIP-7702)
        assert!(says(&d, &has(9, cost, &[0x60, 0]), 9, 0).starts_with(&format!("sender not an eoa: 0x{}", hex(&address_of(&key(7))))));
        assert_eq!(says(&d, &has(9, cost, &[&[0xef, 1, 0][..], &[5; 20]].concat()), 9, 0), "");
        assert_eq!(says(&d, &Acct { code: None, ..has(9, cost, &[0x60, 0]) }, 9, 0), says(&d, &has(9, cost, &[0x60, 0]), 9, 0));
        // it pays for the next block, or not
        let low = Draft { max_fee: OSAKA.base_fee - 1, tip: 1, ..d.clone() };
        assert!(says(&low, &has(9, cost, &[]), 9, 0).starts_with("max fee per gas less than block base fee: 999999999 and 1000000000"));
        assert_eq!(says(&Draft { max_fee: OSAKA.base_fee, ..low }, &has(9, cost, &[]), 9, 0), "");
        // more than there can be is nobody's
        let all = o(Draft { max_fee: u128::MAX, gas: u64::MAX, value: u128::MAX, ..d });
        assert!(all.cost().unwrap() > (1 << 63, 0) && all.payable(&OSAKA, &has(9, u128::MAX, &[]), 9, (0, 0)).unwrap_err().starts_with("insufficient funds"));
        assert_eq!(known(77, &has(9, 5, &[]), 10, &OSAKA, None), "{\"next_nonce\":10,\"block\":77,\"nonce\":9,\"balance\":\"5\",\"base_fee\":1000000000}");
        assert!(known(77, &has(9, 5, &[]), 10, &OSAKA, Some(("out", [0xab; 32]))).ends_with(&format!("\"base_fee\":1000000000,\"out\":\"0x{}\"}}", "ab".repeat(32))));
    }

    #[test]
    fn amounts_are_counted_whole() {
        assert_eq!((times(3, 5), times(1 << 100, 1 << 40), times(u128::MAX, 1)), ((0, 15), (1 << 12, 0), (0, u128::MAX)));
        assert_eq!(times(u128::MAX, u64::MAX), (u64::MAX as u128 - 1, u128::MAX - (u64::MAX as u128 - 1)));
        assert_eq!((sum((0, u128::MAX), (0, 1)), sum((u128::MAX, 1), (0, u128::MAX)), sum((1, 2), (3, 4))), (Some((1, 0)), None, Some((4, 6))));
        assert_eq!((digits((0, 77)), digits((1, 5))), ("77".into(), format!("0x1{:032x}", 5)));
        assert_eq!(wei(&[&[0; 15][..], &[2; 1], &[0; 15], &[9; 1]].concat().try_into().unwrap()), (2, 9));
    }

    #[test]
    fn one_takes_anothers_place_only_if_it_pays_a_tenth_more_of_both() {
        let of = |max_fee, tip| read(&Draft { max_fee, tip, ..Draft::default() }.signed(&key(7)), 1).unwrap();
        let old = of(1_000, 100).tx;
        for (max_fee, tip, takes) in [(1_100, 110, true), (1_099, 110, false), (1_100, 109, false), (5_000, 100, false), (1_000, 500, false), (u128::MAX, u128::MAX, true)] {
            let got = of(max_fee, tip).outbids(&old);
            assert_eq!(got.is_ok(), takes, "{max_fee} {tip}");
            assert!(takes || got.unwrap_err().starts_with("replacement transaction underpriced"));
        }
        // (what does not divide evenly is rounded down, as programs write it: `old * 110n / 100n`)
        let odd = of(2_000_000_001, 1_000_000_001).tx;
        for (max_fee, tip, takes) in [(2_200_000_001, 1_100_000_001, true), (2_200_000_000, 1_100_000_001, false), (2_200_000_001, 1_100_000_000, false)] {
            assert_eq!(of(max_fee, tip).outbids(&odd).is_ok(), takes, "{max_fee} {tip}");
        }
        // (a tenth of next to nothing is nothing: it has to be more all the same)
        let one = of(1, 1).tx;
        assert!(of(1, 1).outbids(&one).is_err() && of(2, 2).outbids(&one).is_ok());
    }

    /// Real blocks, two pairs of each: mainnet's 26,700,377 to 26,700,379, Hoodi's 4,277,869 to 4,277,871.
    #[test]
    fn the_next_blocks_base_fee_is_by_what_the_head_used() {
        for (base, used, limit, next) in [
            (102_416_670, 38_091_259, 60_000_000, 105_869_502),
            (105_869_502, 29_237_924, 60_000_000, 105_533_333),
            (932_123_272, 199_956_572, 200_000_000, 1_048_588_080),
            (1_048_588_080, 784_715, 199_804_689, 918_544_129),
        ] {
            assert_eq!(next_base_fee(base, used, limit), next);
        }
        assert_eq!([(7, 30, 60), (7, 31, 60), (7, 29, 60), (0, 60, 60), (5, 1, 1)].map(|(b, u, l)| next_base_fee(b, u, l)), [7, 8, 7, 1, 5]);
    }
}
