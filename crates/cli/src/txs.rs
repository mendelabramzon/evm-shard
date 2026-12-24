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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keep;
    use secp256k1::{Message, Secp256k1, SecretKey};

    fn be(n: u128) -> Vec<u8> {
        let b = n.to_be_bytes();
        b[b.iter().take_while(|x| **x == 0).count()..].to_vec()
    }

    /// A transaction of each kind, signed here, read back: the sender is the key's own address.
    #[test]
    fn each_kind_reads_with_its_sender() {
        let key = SecretKey::from_slice(&[0x42; 32]).unwrap();
        let me = keep::address_of(&key);
        let list = |items: &[Vec<u8>]| {
            let mut o = Vec::new();
            rlp::put_list(&items.concat(), &mut o);
            o
        };
        let b = |x: &[u8]| {
            let mut o = Vec::new();
            rlp::put_bytes(x, &mut o);
            o
        };
        let sign = |m: &[u8]| {
            let (rec, sig) = Secp256k1::signing_only().sign_ecdsa_recoverable(&Message::from_digest(keccak256(m)), &key).serialize_compact();
            let short = |s: &[u8]| s[s.iter().take_while(|x| **x == 0).count()..].to_vec();
            (rec.to_i32() as u64, short(&sig[..32]), short(&sig[32..]))
        };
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
                let (y, r, x) = sign(&list(&s));
                f.extend([b(&be((4663 * 2 + 35 + y) as u128)), b(&r), b(&x)]);
                list(&f)
            } else {
                let (y, r, x) = sign(&[vec![kind], list(&f)].concat());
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
}
