//! A signed transaction read from its bytes: who sends it (the key its signature recovers), what it calls.

use crate::nitro::signer_of;
use shard_base::keccak::keccak256;
use shard_base::rlp;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tx {
    pub hash: [u8; 32],
    pub from: [u8; 20],
    /// None: it creates a contract.
    pub to: Option<[u8; 20]>,
    pub nonce: u64,
    pub gas: u64,
    /// The most it pays for a unit of gas, and what of it above the block's price (all of it, before EIP-1559).
    pub max_fee: u128,
    pub tip: u128,
    pub value: [u8; 32],
    pub data: Vec<u8>,
    /// It lets accounts take on code (EIP-7702) before it runs.
    pub sets_code: bool,
}

/// What somebody said of a transaction that may have been taken all the same, as it is handed on: without the words by which programs
/// take one for dead and sign another with a later number. (Some search all of an error for them, its `data` too: ethers, web3.py and
/// alloy write that into the text of what they throw.)
pub fn quiet(said: &str) -> String {
    const FROM: &str = "nonce too low";
    const TO: &str = "its number is used";
    // (in whatever letters it is written. Only ASCII is changed by this: so the places are the same in both)
    let (low, mut out, mut at) = (said.to_ascii_lowercase(), String::with_capacity(said.len()), 0);
    while let Some(i) = low[at..].find(FROM) {
        out.push_str(&said[at..at + i]);
        out.push_str(TO);
        at += i + FROM.len();
    }
    out + &said[at..]
}

/// An answer's words as they are compared here. (An "unknown transaction type" is no known transaction.)
pub fn words_of(said: &str) -> String {
    said.to_ascii_lowercase().replace("unknown", "")
}

/// Whoever says one of these may have the transaction, or a block may, or his time was over and he does not know. A no beside them is not
/// certain, wherever in his answer they stand: some tell in an error's `data` what was the matter, and in its message only that
/// something was.
pub const MAY_HAVE: [&str; 10] = [
    "nonce too low",
    "already known",
    "known transaction",
    "already imported",
    "same hash",
    "deadline exceeded",
    "timeout",
    "timed out",
    "canceled",
    "cancelled",
];

/// The words by which Nitro, Geth and Reth say that they looked at a transaction and do not take it; and that they take none now, or
/// none of this sender's. No others are believed to say that: with the same code (-32000) Nitro tells that it reached none of those
/// to whom it passes transactions on, that one of them ended the connection, that it broke, and that one should try again.
/// (Nor is it among these that a pool is full: Reth has shown the transaction to whoever listens there, and to the block that it is
/// building, before it finds that out and lets go of it.)
pub const REFUSALS: [&str; 44] = [
    // its number, its price, its sender's money
    "nonce too low",
    "nonce too high",
    "nonce has max value",
    "less than block base fee",
    "underpriced",
    "gas price below minimum",
    "priority fee below minimum",
    "higher than max fee per gas",
    "higher than 2^256-1",
    "exceeds the configured cap",
    "insufficient funds",
    // its gas and its size
    "intrinsic gas too low",
    "floor data gas",
    "gas uint64 overflow",
    "gas limit too high",
    "gas limit reached",
    "exceeds block gas limit",
    "exceeds block's gas limit",
    "max transaction gas limit",
    "maximum per-transaction gas limit",
    "oversized data",
    "exceeds max_input_bytes",
    "max initcode size",
    // how it is made, and by whom
    "type not supported",
    "typed transaction too short",
    "rlp:",
    "replay-protected",
    "invalid chain id",
    "invalid sender",
    "not an eoa",
    "negative value",
    "predicates are not allowed",
    "authorization list",
    "empty auth list",
    "cannot be used to create contract",
    "gapped-nonce",
    // it was run, and is not kept because it failed
    "execution reverted",
    // there is no place for it
    "queue is full",
    "already reserved",
    "in-flight transaction limit",
    "account limit exceeded",
    "not on the whitelist",
    "expected surplus being below threshold",
    "not supported by this endpoint",
];

/// The chain a signed transaction is for. None: it does not read as one. Some(None): signed for no chain.
pub fn chain_of(raw: &[u8]) -> Option<Option<u64>> {
    let typed = *raw.first()? < 0x80;
    let (list, rest) = rlp::item(if typed { &raw[1..] } else { raw })?;
    if !list.list || !rest.is_empty() || (typed && !(1..=4).contains(&raw[0])) {
        return None;
    }
    let mut f = list.body;
    if typed {
        return Some(Some(rlp::take(&mut f)?.uint()?));
    }
    for _ in 0..6 {
        rlp::take(&mut f)?;
    }
    match rlp::take(&mut f)?.uint()? {
        27 | 28 => Some(None),
        v if v >= 35 => Some(Some((v - 35) / 2)),
        _ => None,
    }
}

/// The number a signed transaction has among its sender's. None: it does not read as one.
pub fn nonce_of(raw: &[u8]) -> Option<u64> {
    let typed = *raw.first()? < 0x80;
    let mut f = rlp::item(if typed { &raw[1..] } else { raw })?.0.body;
    if typed {
        rlp::take(&mut f)?; // the chain
    }
    rlp::take(&mut f)?.uint()
}

/// An authorization that a transaction of type 4 brings with it (EIP-7702): whoever signed it takes on code by that, whoever's
/// transaction it is, and his number goes up as by a transaction of his own -- if it is `number` just then. Else nothing comes of it.
pub struct Authorization<'a> {
    pub number: u64,
    /// The chain, the code's address and the number: what is signed.
    fields: &'a [u8],
    sig: [u8; 65],
}

impl Authorization<'_> {
    /// Whose it is. (That takes a signature's check.)
    pub fn by(&self) -> Option<[u8; 20]> {
        let mut whole = vec![5];
        rlp::put_list(self.fields, &mut whole);
        signer_of(&keccak256(&whole), &self.sig)
    }
}

/// Half the order of the curve: a signature above it says what another below it says, and the chain takes only that one.
const HALF: [u8; 32] = [0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x5d, 0x57, 0x6e, 0x73, 0x57, 0xa4, 0x50, 0x1d, 0xdf, 0xe9, 0x2f, 0x46, 0x68, 0x1b, 0x20, 0xa0];

/// Those of a signed transaction that something can come of on this chain, in their order.
pub fn authorizations(raw: &[u8], chain: u64) -> Vec<Authorization<'_>> {
    let list = || {
        let mut f = rlp::item(raw.strip_prefix(&[4])?)?.0.body;
        for _ in 0..9 {
            rlp::take(&mut f)?; // the chain, the number, three of gas, to whom, how much, the data, the access list
        }
        rlp::take(&mut f).filter(|l| l.list)
    };
    let one = |fields: &rlp::Item<'_>| {
        let mut f = fields.body;
        let (on, _, number) = (rlp::take(&mut f)?.num(32)?, rlp::take(&mut f)?, rlp::take(&mut f)?.uint().filter(|n| *n < u64::MAX)?);
        let signed = fields.body.len() - f.len();
        let mut sig = [0; 65];
        sig[64] = rlp::take(&mut f)?.uint().filter(|y| *y < 2)? as u8;
        for i in [32, 64] {
            let n = rlp::take(&mut f)?.num(32)?;
            sig[i - n.len()..i].copy_from_slice(n);
        }
        // (one for no chain is for every chain)
        let here = on.is_empty() || on.iter().fold(Some(0u64), |n, b| n?.checked_mul(256)?.checked_add(*b as u64)) == Some(chain);
        (here && sig[32..64] <= HALF[..]).then_some((number, signed, sig))
    };
    let (mut rest, mut all) = (list().map_or(&[][..], |l| l.body), Vec::new());
    while let Some(a) = rlp::take(&mut rest) {
        all.extend(one(&a).map(|(number, signed, sig)| Authorization { number, fields: &a.body[..signed], sig }));
    }
    all
}

/// What a signed transaction offers and whom it names, read without a look at whose it is (that takes a signature's check).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Light<'a> {
    pub tip: u128,
    pub max_fee: u128,
    pub gas: u64,
    /// Nobody (an empty one): it creates a contract.
    pub to: &'a [u8],
    pub data: &'a [u8],
    /// It says beforehand what it will touch (an access list that is not empty).
    pub names: bool,
}

impl Light<'_> {
    /// What it pays for a unit of gas above a block's base fee: its place among others is by that.
    pub fn bid(&self, base_fee: u128) -> u128 {
        self.tip.min(self.max_fee.saturating_sub(base_fee))
    }
}

/// Reads that of a transaction of type 0, 1, 2 or 4. None: it is none of these.
pub fn light(raw: &[u8]) -> Option<Light<'_>> {
    let kind = if *raw.first()? < 0x80 { raw[0] } else { 0 };
    if !matches!(kind, 0..=2 | 4) || kind == 0 && raw[0] < 0xc0 {
        return None;
    }
    let mut f = rlp::item(if kind > 0 { &raw[1..] } else { raw })?.0.body;
    // (the chain, in all but the oldest kind; the number)
    for _ in 0..1 + (kind > 0) as u32 {
        rlp::take(&mut f)?;
    }
    let tip = rlp::take(&mut f)?.u128()?;
    let max_fee = if kind >= 2 { rlp::take(&mut f)?.u128()? } else { tip };
    let gas = rlp::take(&mut f)?.uint()?;
    let to = rlp::take(&mut f)?.bytes()?;
    rlp::take(&mut f)?; // what it sends
    let data = rlp::take(&mut f)?.bytes()?;
    let names = kind > 0 && !rlp::take(&mut f)?.body.is_empty();
    Some(Light { tip, max_fee, gas, to, data, names })
}

/// Reads a transaction of type 0, 1, 2 or 4 signed for `chain`. None: it is not one (or is a legacy one signed for
/// no chain: read too, those are of every chain).
pub fn read(raw: &[u8], chain: u64) -> Option<Tx> {
    of_any_kind(raw, chain).filter(|_| raw[0] != 3)
}

/// The same, and of type 3 too (EIP-4844), whose blobs travel beside it. Nothing here runs one or passes one on: this is for
/// whoever has to know whose it is that a block has.
pub fn of_any_kind(raw: &[u8], chain: u64) -> Option<Tx> {
    let kind = if *raw.first()? < 0x80 { raw[0] } else { 0 };
    if !matches!(chain_of(raw)?, None | Some(_)) || chain_of(raw)?.is_some_and(|c| c != chain) {
        return None;
    }
    let (list, _) = rlp::item(if kind > 0 { &raw[1..] } else { raw })?;
    let mut f = list.body;
    if kind > 0 {
        rlp::take(&mut f)?; // the chain
    }
    let nonce = rlp::take(&mut f)?.uint()?;
    let first = rlp::take(&mut f)?.u128()?;
    let (tip, max_fee) = if kind >= 2 { (first, rlp::take(&mut f)?.u128()?) } else { (first, first) };
    let gas = rlp::take(&mut f)?.uint()?;
    let to = match rlp::take(&mut f)?.bytes()? {
        [] => None,
        b => Some(b.try_into().ok()?),
    };
    let v = rlp::take(&mut f)?.num(32)?;
    let mut value = [0; 32];
    value[32 - v.len()..].copy_from_slice(v);
    let data = rlp::take(&mut f)?.bytes()?.to_vec();
    if kind > 0 {
        rlp::take(&mut f)?.list.then_some(())?; // the access list
    }
    let sets_code = if kind == 4 { !rlp::take(&mut f)?.body.is_empty() } else { false };
    if kind == 3 {
        rlp::take(&mut f)?.num(32)?; // the most it pays for a unit of the blobs' gas
        rlp::take(&mut f)?.list.then_some(())?; // the blobs' hashes
    }
    // what is signed: everything so far, in a list of its own (an old one with its chain and two zeros at the end)
    let mut signed = list.body[..list.body.len() - f.len()].to_vec();
    let y = rlp::take(&mut f)?.uint()?;
    let parity = match (kind, y) {
        (1.., 0 | 1) => y,
        (0, 27 | 28) => y - 27,
        (0, 35..) => {
            rlp::put_num((y - 35) / 2, &mut signed);
            rlp::put_num(0, &mut signed);
            rlp::put_num(0, &mut signed);
            (y - 35) % 2
        }
        _ => return None,
    };
    let mut sig = [0u8; 65];
    for i in 0..2 {
        let n = rlp::take(&mut f)?.num(32)?;
        sig[32 * (i + 1) - n.len()..32 * (i + 1)].copy_from_slice(n);
    }
    sig[64] = parity as u8;
    let mut whole = if kind > 0 { vec![kind] } else { Vec::new() };
    rlp::put_list(&signed, &mut whole);
    let from = signer_of(&keccak256(&whole), &sig).filter(|_| f.is_empty())?;
    Some(Tx { hash: keccak256(raw), from, to, nonce, gas, max_fee, tip, value, data, sets_code })
}

/// Transactions of type 4 for tests: `keep` signs none.
#[cfg(test)]
pub mod testing {
    use super::*;
    use secp256k1::{Message, Secp256k1, SecretKey};

    pub fn be(n: u128) -> Vec<u8> {
        let b = n.to_be_bytes();
        b[b.iter().take_while(|x| **x == 0).count()..].to_vec()
    }

    pub fn list(items: &[Vec<u8>]) -> Vec<u8> {
        let mut o = Vec::new();
        rlp::put_list(&items.concat(), &mut o);
        o
    }

    pub fn b(x: &[u8]) -> Vec<u8> {
        let mut o = Vec::new();
        rlp::put_bytes(x, &mut o);
        o
    }

    /// The parity, r and s, as they are written.
    pub fn sign(m: &[u8], key: &SecretKey) -> (u64, Vec<u8>, Vec<u8>) {
        let (rec, sig) = Secp256k1::signing_only().sign_ecdsa_recoverable(&Message::from_digest(keccak256(m)), key).serialize_compact();
        let short = |s: &[u8]| s[s.iter().take_while(|x| **x == 0).count()..].to_vec();
        (rec.to_i32() as u64, short(&sig[..32]), short(&sig[32..]))
    }

    /// An authorization by this key's account for this chain, with this number.
    pub fn authorizes(key: &SecretKey, chain: u64, number: u64) -> Vec<u8> {
        let mut f = vec![b(&be(chain as u128)), b(&[0xc0; 20]), b(&be(number as u128))];
        let (y, r, s) = sign(&[vec![5], list(&f)].concat(), key);
        f.extend([b(&be(y as u128)), b(&r), b(&s)]);
        list(&f)
    }

    /// A transaction that brings these with it.
    pub fn bringing(key: &SecretKey, chain: u64, nonce: u64, all: &[Vec<u8>]) -> Vec<u8> {
        let mut f = vec![b(&be(chain as u128)), b(&be(nonce as u128)), b(&be(3)), b(&be(1 << 40)), b(&be(300_000)), b(&[9; 20]), b(&[]), b(&[]), list(&[]), list(all)];
        let (y, r, s) = sign(&[vec![4], list(&f)].concat(), key);
        f.extend([b(&be(y as u128)), b(&r), b(&s)]);
        [vec![4], list(&f)].concat()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::keep;
    use secp256k1::SecretKey;

    /// A transaction of each kind, signed here, read back: the sender is the key's own address.
    #[test]
    fn each_kind_reads_with_its_sender() {
        let key = SecretKey::from_slice(&[0x42; 32]).unwrap();
        let me = keep::address_of(&key);
        let (to, data) = ([7u8; 20], vec![1u8; 70]);
        for kind in [0u8, 1, 2, 3, 4] {
            let mut f: Vec<Vec<u8>> = if kind > 0 { vec![b(&be(4663))] } else { vec![] };
            f.push(b(&be(5)));
            if kind >= 2 {
                f.push(b(&be(3)));
            }
            f.extend([b(&be(20_000_000)), b(&be(90_000)), b(&to), b(&be(1 << 70)), b(&data)]);
            if kind > 0 {
                f.push(list(&[]));
            }
            if kind == 4 {
                f.push(list(&[list(&[b(&be(1))])]));
            }
            if kind == 3 {
                f.extend([b(&be(7)), list(&[b(&[1; 32])])]);
            }
            let raw = if kind == 0 {
                let mut s = f.clone();
                s.extend([b(&be(4663)), b(&[]), b(&[])]);
                let (y, r, x) = sign(&list(&s), &key);
                f.extend([b(&be((4663 * 2 + 35 + y) as u128)), b(&r), b(&x)]);
                list(&f)
            } else {
                let (y, r, x) = sign(&[vec![kind], list(&f)].concat(), &key);
                f.extend([b(&be(y as u128)), b(&r), b(&x)]);
                [vec![kind], list(&f)].concat()
            };
            let t = of_any_kind(&raw, 4663).unwrap_or_else(|| panic!("kind {kind}"));
            // (one with blobs is read only by whoever asks for any)
            assert_eq!(read(&raw, 4663), (kind != 3).then(|| t.clone()));
            assert_eq!((t.from, t.to, t.nonce, t.gas, t.max_fee, t.data.len(), t.sets_code), (me, Some(to), 5, 90_000, 20_000_000, 70, kind == 4), "kind {kind}");
            assert_eq!((t.tip, t.value[23], t.hash), (if kind >= 2 { 3 } else { 20_000_000 }, 64, keccak256(&raw)));
            assert_eq!((chain_of(&raw), nonce_of(&raw), read(&raw, 1)), (Some(Some(4663)), Some(5), None), "of another chain");
            // the same without its signature looked at: what it pays above a base fee, all of it if it is of the old kind
            assert_eq!(light(&raw).is_some(), kind != 3);
            if let Some(l) = light(&raw) {
                assert_eq!((l.tip, l.max_fee, l.gas, l.to, l.data, l.names), (t.tip, t.max_fee, t.gas, &to[..], &data[..], false));
                assert_eq!([0, 19_999_998, 20_000_001].map(|base| l.bid(base)), if kind >= 2 { [3, 2, 0] } else { [20_000_000, 2, 0] });
            }
            // a byte more or less is no transaction; another signature is another sender
            assert!(of_any_kind(&raw[..raw.len() - 1], 4663).is_none() && of_any_kind(&[&raw[..], &[0]].concat(), 4663).is_none());
            let mut other = raw.clone();
            *other.last_mut().unwrap() ^= 1;
            assert!(of_any_kind(&other, 4663).is_none_or(|t| t.from != me));
        }
        assert_eq!((read(&[], 1), read(&[3, 0xc0], 1), chain_of(&[0xc0]), nonce_of(&[]), nonce_of(&[2, 0xc0])), (None, None, None, None, None));
        // (one that is said beforehand what it touches; one that Ethereum sent to an OP Stack chain; the zero byte)
        let listed = |l: Vec<u8>| [vec![1], list(&[vec![b(&[1]), b(&[]), b(&[9]), b(&[9]), b(&to), b(&[]), b(&[])], vec![l]].concat())].concat();
        assert_eq!([listed(list(&[])), listed(list(&[list(&[b(&to), list(&[])])]))].map(|raw| light(&raw).map(|l| l.names)), [Some(false), Some(true)]);
        assert_eq!([&[0x7e, 0xc0][..], &[3, 0xc0], &[0], &[], &[2, 0xc0]].map(light), [None; 5]);
    }

    /// Whose they are and what number each is for; and those that the chain passes over are none.
    #[test]
    fn who_takes_on_code_by_a_transaction_and_with_which_number_is_read_from_it() {
        let [key, other] = [[0x42; 32], [0x43; 32]].map(|k| SecretKey::from_slice(&k).unwrap());
        let read = |raw: &[u8]| authorizations(raw, 4663).iter().map(|a| (a.number, a.by())).collect::<Vec<_>>();
        let (me, it) = (Some(keep::address_of(&key)), Some(keep::address_of(&other)));
        let all = [authorizes(&key, 4663, 6), authorizes(&other, 0, 0), authorizes(&other, 1, 1), authorizes(&key, 4663, u64::MAX), authorizes(&key, 4663, 300)];
        let raw = bringing(&key, 4663, 5, &all);
        assert_eq!(read(&raw), [(6, me), (0, it), (300, me)], "one is for another chain, one has the last number there is");
        assert!(super::read(&raw, 4663).is_some_and(|t| t.sets_code && Some(t.from) == me && t.nonce == 5));
        // the same signature written the other way (s taken from the curve's order, the other parity) is that of the same key, and
        // the chain does not take it; nor one with a parity that is none
        let mut f = vec![b(&be(4663)), b(&[0xc0; 20]), b(&be(6))];
        let (y, r, s) = sign(&[vec![5], list(&f)].concat(), &key);
        let order = secp256k1::constants::CURVE_ORDER;
        let (mut high, mut borrow) = ([0u8; 32], 0i32);
        let s = [vec![0; 32 - s.len()], s].concat();
        for i in (0..32).rev() {
            let d = order[i] as i32 - s[i] as i32 - borrow;
            (high[i], borrow) = (d as u8, (d < 0) as i32);
        }
        for (y, s, says) in [(y, s.clone(), vec![(6, me)]), (1 - y, high.to_vec(), vec![]), (y + 2, s, vec![])] {
            f.truncate(3);
            f.extend([b(&be(y as u128)), b(&r), b(&be_short(&s))]);
            assert_eq!(read(&bringing(&other, 4663, 0, &[list(&f)])), says);
        }
        // nothing in one of another kind, in one that is cut, in a list that is none
        let plain = keep::Tx { chain: 4663, nonce: 5, tip: 3, max_fee: 9, gas: 9, to: [9; 20], value: 0, data: vec![] }.signed(&key).unwrap().0;
        assert!([&plain[..], &raw[..raw.len() - 1], &[4], &[], &bringing(&key, 4663, 5, &[b(&[1; 70])])].iter().all(|raw| read(raw).is_empty()));
    }

    fn be_short(x: &[u8]) -> Vec<u8> {
        x[x.iter().take_while(|b| **b == 0).count()..].to_vec()
    }
}
