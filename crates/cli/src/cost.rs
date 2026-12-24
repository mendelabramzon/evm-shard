//! What a transaction costs on a rollup beside its gas: the part for its bytes, which Ethereum has to keep. Each kind of chain
//! reckons it in its own way, from words of its own state, and those are proved here like all others.
//!
//! * **OP Stack** (since Fjord): a fee of its own, by the length that FastLZ presses the signed transaction to
//!   ([`pressed`]). That length has to be counted as the chain's nodes count it, to the byte: a compressor that does nearly the
//!   same is wrong for some transactions. The prices are words of the contract `L1Block` ([`L1`]).
//! * **Arbitrum's kind**: gas of its own, by the length that Brotli at its level 1 presses it to. There is no Brotli here, and
//!   no other compressor comes near what it gives: what is told is the most that it can be ([`units_most`]).
//!
//! And the next block's base fee, which an OP Stack chain's header settles ([`next_base_fee`]): on Arbitrum's kind the state
//! says it.
//!
//! The rules are those of op-geth (`core/types/rollup_cost.go`, `consensus/misc/eip1559`) and of ArbOS (`l1pricing`). They were
//! held against receipts and headers of Base, OP Mainnet, Unichain, Ink, World Chain and Arbitrum One: see the tests.

use shard_base::header::Header;
use shard_base::keccak::keccak256;
use shard_base::rlp;

/// The length of `b` once FastLZ (at its level 1) has pressed it, as `FlzCompressLen` of op-geth counts it: the same places
/// looked at, the same matches taken, the same end left alone.
pub(crate) fn pressed(b: &[u8]) -> u32 {
    let three = |i: usize| b[i] as u32 | (b[i + 1] as u32) << 8 | (b[i + 2] as u32) << 16;
    let place = |v: u32| (v.wrapping_mul(2_654_435_769) >> 19) as usize;
    // bytes that are written as they are, 32 at a time, each time with one byte before them
    let plain = |n: usize| (n / 32 * 33 + if n % 32 == 0 { 0 } else { n % 32 + 1 }) as u32;
    let mut seen = [0usize; 1 << 13];
    let (mut n, mut done, mut i) = (0, 0, 2);
    let end = b.len().saturating_sub(13);
    while i < end {
        // the next three bytes that were seen before and not too far back (at the last place there is no looking any more)
        let at = loop {
            let s = three(i);
            let r = std::mem::replace(&mut seen[place(s)], i);
            if i + 1 >= end {
                return n + plain(b.len() - done);
            }
            if i - r <= 0x1fff && s == three(r) {
                break r;
            }
            i += 1;
        };
        n += plain(i - done);
        // how many more are the same (the first that is not is counted with them: so it is done there)
        let most = end + 9 - (i + 3);
        let more = (0..most).find(|k| b[at + 3 + k] != b[i + 3 + k]).map_or(most, |k| k + 1);
        let m = more as u32 - 1;
        n += m / 262 * 3 + if m % 262 >= 6 { 3 } else { 2 };
        i += more;
        for _ in 0..2 {
            seen[place(three(i))] = i;
            i += 1;
        }
        done = i;
    }
    n + plain(b.len() - done)
}

/// Where an OP Stack chain keeps what Ethereum costs it, and which of its slots say so: the base fee there; the weights of
/// that and of the price of blobs; that price; the operator's own fee.
pub(crate) const L1_BLOCK: [u8; 20] = [0x42, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x15];
pub(crate) const L1_SLOTS: [u8; 4] = [1, 3, 7, 8];

/// What these slots say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct L1 {
    base_fee: u128,
    blob_fee: u128,
    /// How much of each a byte costs, in millionths.
    base_weight: u128,
    blob_weight: u128,
    /// The operator's fee: by the gas, and beside it.
    operator: (u128, u128),
}

impl L1 {
    /// The words of [`L1_SLOTS`], in their order.
    pub fn read(w: [[u8; 32]; 4]) -> L1 {
        let n = |b: &[u8]| b.iter().fold(0u128, |v, x| v << 8 | *x as u128);
        L1 { base_fee: n(&w[0][16..]), blob_fee: n(&w[2][16..]), base_weight: n(&w[1][16..20]), blob_weight: n(&w[1][20..24]), operator: (n(&w[3][20..24]), n(&w[3][24..])) }
    }

    /// What the bytes of a transaction cost (wei) that is pressed to so many: by a length that was found to fit what batches of
    /// them come to, a hundred at the least, in millionths of a byte.
    pub fn fee(&self, pressed: u32) -> u128 {
        let size = (pressed as u128 * 836_500).saturating_sub(42_585_600).max(100_000_000);
        let price = (16 * self.base_weight).saturating_mul(self.base_fee).saturating_add(self.blob_weight.saturating_mul(self.blob_fee));
        size.saturating_mul(price) / 1_000_000_000_000
    }

    /// The operator's fee for a transaction that uses so much gas. `jovian`: whether that fork's rule holds (100 for each
    /// unit), or the one before it (a millionth).
    pub fn operator_fee(&self, gas: u64, jovian: bool) -> u128 {
        let by_gas = gas as u128 * self.operator.0;
        (if jovian { by_gas * 100 } else { by_gas / 1_000_000 }) + self.operator.1
    }
}

/// What an OP Stack chain's header says in its extra data of how the base fee moves: the denominator and the elasticity
/// (since Holocene), the least there may be (since Jovian; None: before it). None: it is no such header.
pub(crate) fn rule(h: &Header) -> Option<(u128, u128, Option<u128>)> {
    let x = h.fields[12].bytes()?;
    let n = |b: &[u8]| b.iter().fold(0u128, |v, x| v << 8 | *x as u128);
    let least = match (x.first()?, x.len()) {
        (0, 9) => None,
        (1, 17) => Some(n(&x[9..])),
        _ => return None,
    };
    Some((n(&x[1..5]), n(&x[5..9]), least)).filter(|r| r.0 > 0 && r.1 > 0)
}

/// The base fee of the block after this one, of an OP Stack chain. None: the header does not say how it moves.
pub(crate) fn next_base_fee(h: &Header) -> Option<u128> {
    let (slow, wide, least) = rule(h)?;
    let field = |i: usize| h.fields.get(i).and_then(|f| f.uint()).map(|x| x as u128);
    let (limit, gas, base) = (field(9)?, field(10)?, field(15)?);
    // (since Jovian what a block's data takes counts as gas does, whichever is more: the header has it where Ethereum's say
    // how much of the blobs a block uses)
    let used = gas.max(if least.is_some() { field(17).unwrap_or(0) } else { 0 });
    let aim = (limit / wide).max(1);
    let next = if used > aim { base + (base * (used - aim) / aim / slow).max(1) } else { base - base * (aim - used) / aim / slow };
    Some(next.max(least.unwrap_or(0)))
}

/// The units a transaction of so many bytes is charged for on a chain of Arbitrum's kind, at the most: 16 for each byte that
/// Brotli leaves of it. What does not get shorter Brotli writes as it is, and its own words around that are 37 bits at the most
/// (the window's size, what stands before each 128 KiB, the end): so there are never more than five bytes more.
pub(crate) fn units_most(bytes: usize) -> u128 {
    16 * (bytes as u128 + 5 * (1 + (bytes as u128 >> 17)))
}

/// What a transaction that nobody has signed yet would be: its bytes tell what they cost.
pub(crate) struct Unsigned<'a> {
    pub chain: u64,
    pub nonce: u64,
    pub tip: u128,
    pub max_fee: u128,
    pub gas: u64,
    pub to: Option<[u8; 20]>,
    pub value: [u8; 32],
    pub data: &'a [u8],
}

impl Unsigned<'_> {
    /// Its bytes (as EIP-1559 has them) with a signature that is nobody's: 64 bytes that no compressor makes shorter, as with
    /// everybody's.
    pub fn as_if_signed(&self) -> Vec<u8> {
        let short = |b: &[u8], out: &mut Vec<u8>| rlp::put_bytes(&b[b.iter().take_while(|x| **x == 0).count()..], out);
        let mut f = Vec::with_capacity(self.data.len() + 200);
        rlp::put_num(self.chain, &mut f);
        rlp::put_num(self.nonce, &mut f);
        short(&self.tip.to_be_bytes(), &mut f);
        short(&self.max_fee.to_be_bytes(), &mut f);
        rlp::put_num(self.gas, &mut f);
        rlp::put_bytes(self.to.as_ref().map_or(&[], |a| &a[..]), &mut f);
        short(&self.value, &mut f);
        rlp::put_bytes(self.data, &mut f);
        rlp::put_list(&[], &mut f);
        let r = keccak256(&f);
        rlp::put_num(1, &mut f);
        short(&r, &mut f);
        short(&keccak256(&r), &mut f);
        let mut raw = vec![2];
        rlp::put_list(&f, &mut raw);
        raw
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hex::unhex;
    use shard_state::{bal::word, contract::slot_word, Account};

    fn bytes(s: &str) -> Vec<u8> {
        let mut b = Vec::new();
        assert!(shard_base::put::unhex(s.as_bytes(), &mut b), "{s}");
        b
    }

    /// Real transactions of Base and OP Mainnet: the prices proved in their block's state, the fee of each as its receipt says it, and
    /// the next block's base fee as that block has it.
    #[test]
    fn the_bytes_of_real_transactions_cost_what_their_receipts_say() {
        let (mut proved, mut right, mut root) = (Vec::new(), Vec::new(), [0; 32]);
        let (mut storage, mut header, mut l1) = ([0; 32], Vec::new(), None);
        for l in include_str!("../tests/fixtures/op-fees.txt").lines().filter(|l| !l.starts_with('#')) {
            let (what, rest) = l.split_once(' ').unwrap();
            let nodes = |s: &str| s.split(' ').map(bytes).collect::<Vec<_>>();
            match what {
                "chain" => {
                    proved.clear();
                    right.push(0);
                }
                "header" => {
                    header = bytes(rest);
                    root = Header::read(&header).unwrap().word(3).unwrap();
                }
                "account" => {
                    let raw = shard_trie::proof::get(&root, &keccak256(&L1_BLOCK), &nodes(rest)).unwrap().unwrap();
                    storage = Account::read(&raw).unwrap().storage_root;
                }
                "slot" => {
                    let (slot, way) = rest.split_once(' ').unwrap();
                    let n = L1_SLOTS[proved.len()];
                    assert_eq!(slot, format!("0x{n:x}"));
                    proved.push(shard_trie::proof::get(&storage, &keccak256(&word(&[n])), &nodes(way)).unwrap().map_or([0; 32], |v| slot_word(&v).unwrap()));
                    l1 = proved.clone().try_into().ok().map(L1::read);
                }
                "next" => {
                    let (this, after) = (Header::read(&header).unwrap(), bytes(rest));
                    let after = Header::read(&after).unwrap();
                    assert_eq!(after.parent(), this.hash());
                    assert_eq!(next_base_fee(&this), after.fields[15].u128());
                }
                "tx" => {
                    let (raw, fee) = rest.split_once(' ').unwrap();
                    assert_eq!(l1.unwrap().fee(pressed(&bytes(raw))), fee.parse().unwrap(), "{} bytes", raw.len() / 2 - 1);
                    *right.last_mut().unwrap() += 1;
                }
                _ => panic!("{what}"),
            }
        }
        assert_eq!(right, [14, 10]);
        assert_eq!(l1.unwrap().operator_fee(1 << 20, true), 0, "nobody asks for one, on 2026-12-24");
    }

    /// The length of data that is easy to follow (a thousand times the same byte: as op-geth's own tests have it).
    #[test]
    fn the_pressed_length_is_counted_to_the_byte() {
        assert_eq!([0, 1, 12, 13, 16, 32, 33, 1000].map(|n| pressed(&vec![0; n])), [0, 2, 13, 14, 17, 12, 12, 21]);
        // nothing in it comes twice: 33 bytes for each 32
        let once: Vec<u8> = (0..=255).collect();
        assert_eq!((pressed(&once), pressed(&once[..64]), pressed(&once[..70])), (264, 66, 73));
        // all the same: a match is told in three bytes for each 262
        assert_eq!((pressed(&[1; 1000]), pressed(&[7; 100_000])), (21, 1155));
        // further back than 8191 bytes nothing is seen
        let far = |gap: usize| pressed(&[&once[..], &vec![0; gap], &once[..]].concat());
        assert_eq!([7000, 7935, 7936, 9000].map(far), [358, 370, 622, 634]);
    }

    #[test]
    fn the_next_base_fee_is_reckoned_from_the_header_as_the_chains_nodes_do() {
        let header = |limit: u64, used: u64, data: u64, extra: &str, base: u64| {
            let mut f = Vec::new();
            for i in 0..18 {
                match i {
                    2 => rlp::put_bytes(&[0; 20], &mut f),
                    6 => rlp::put_bytes(&[0; 256], &mut f),
                    9 => rlp::put_num(limit, &mut f),
                    10 => rlp::put_num(used, &mut f),
                    12 => rlp::put_bytes(&bytes(extra), &mut f),
                    15 => rlp::put_num(base, &mut f),
                    17 => rlp::put_num(data, &mut f),
                    7 | 8 | 11 => rlp::put_num(1, &mut f),
                    14 => rlp::put_bytes(&[0; 8], &mut f),
                    _ => rlp::put_bytes(&[0; 32], &mut f),
                }
            }
            let mut raw = Vec::new();
            rlp::put_list(&f, &mut raw);
            raw
        };
        let next = |limit, used, data, extra: &str, base| next_base_fee(&Header::read(&header(limit, used, data, extra, base)).unwrap());
        // blocks of 2026-12-24 and the base fee of the one after each: of Base (its least one is 5,000,000), Ink, OP Mainnet,
        // Unichain and World Chain
        let (base, ink, op, uni, world) = ("0x01000003e80000000500000000004c4b40", "0x01000000fa000000060000000000000000", "0x01000000fa000000020000000000000000", "0x01000000fa0000000c000000000007a120", "0x010000006400000016000000000007a120");
        for (limit, used, data, extra, is, then) in [
            (40_000_000, 3_092_159, 535_020, base, 5_000_000, 5_000_000),
            (40_000_000, 4_346_865, 532_652, base, 5_038_767, 5_036_467),
            (40_000_000, 10_727_902, 910_792, base, 5_000_000, 5_001_704),
            // (its data takes more than its gas in the second: it is that which is gone by)
            (30_000_000, 16_002_323, 6_490_000, ink, 8_404_156, 8_478_128),
            (30_000_000, 3_279_374, 3_820_400, ink, 8_838_602, 8_830_262),
            (30_000_000, 4_721_628, 3_796_000, ink, 8_860_480, 8_858_507),
            (40_000_000, 19_994_165, 5_036_000, op, 9096, 9096),
            (40_000_000, 26_276_672, 4_016_400, op, 9096, 9107),
            (60_000_000, 1_825_316, 1_654_000, uni, 719_304, 717_478),
            (60_000_000, 1_607_191, 1_614_000, uni, 688_852, 686_987),
            (280_000_000, 2_157_050, 1_314_000, world, 500_000, 500_000),
        ] {
            assert_eq!(next(limit, used, data, extra, is), Some(then), "{limit} {used} {is}");
        }
        // before Jovian: no least one, and the data does not count; and it moves by one at the least where it goes up
        assert_eq!(next(40_000_000, 10_000_000, 30_000_000, "0x00000000fa00000002", 1_000_000), Some(998_000));
        assert_eq!(next(40_000_000, 20_000_001, 0, "0x00000000fa00000002", 1_000_000), Some(1_000_001));
        // no such words: Ethereum's own, Arbitrum's, a rule that divides by nothing
        for extra in ["0x", "0x6265617665726275696c642e6f7267", "0x00000000000000000000", "0x000000000000000002"] {
            assert_eq!(next(30_000_000, 1, 0, extra, 7), None, "{extra}");
        }
    }

    /// Real transactions of Arbitrum One: what their receipts say was charged for their bytes is never more than is told, and not
    /// much less than that where they are short.
    #[test]
    fn the_bytes_of_real_transactions_on_arbitrum_cost_no_more_than_is_told() {
        let mut n = 0;
        for l in include_str!("../tests/fixtures/arbitrum-bytes.txt").lines().filter(|l| !l.starts_with('#')) {
            // the transaction, the price of a unit, the price of its gas, the gas for its bytes
            let f: Vec<&str> = l.split(' ').collect();
            let (raw, [price, gas_price, charged]) = (bytes(f[0]), [1, 2, 3].map(|i| f[i].parse::<u128>().unwrap()));
            let most = price * units_most(raw.len()) / gas_price;
            assert!(charged <= most, "{} bytes: {charged} {most}", raw.len());
            assert!(raw.len() > 200 || charged * 100 >= most * 90, "{} bytes: {charged} {most}", raw.len());
            n += 1;
        }
        assert_eq!(n, 12);
    }

    #[test]
    fn a_call_is_priced_by_the_bytes_it_would_have_once_signed() {
        let data = bytes(&format!("0xa9059cbb{:064x}{:064x}", 0xabcdefu64, 1_000_000u64));
        let tx = Unsigned { chain: 8453, nonce: 7, tip: 1_000_000, max_fee: 20_000_000, gas: 60_000, to: Some([0x83; 20]), value: [0; 32], data: &data };
        let raw = tx.as_if_signed();
        // it reads as what it is, but for who sent it; and it is as long as one that somebody signed
        let light = crate::txs::light(&raw).unwrap();
        assert_eq!((light.tip, light.max_fee, light.gas, light.to, light.data, light.names), (1_000_000, 20_000_000, 60_000, &[0x83; 20][..], &data[..], false));
        assert_eq!(crate::txs::nonce_of(&raw), Some(7));
        let key = secp256k1::SecretKey::from_slice(&[7; 32]).unwrap();
        let real = crate::keep::Tx { chain: 8453, nonce: 7, tip: 1_000_000, max_fee: 20_000_000, gas: 60_000, to: [0x83; 20], value: 0, data: data.clone() }.signed(&key).unwrap().0;
        assert!(real.len().abs_diff(raw.len()) <= 2 && pressed(&real).abs_diff(pressed(&raw)) <= 4, "{} {}", pressed(&real), pressed(&raw));
        // one that makes a contract names nobody
        assert_eq!(crate::txs::light(&Unsigned { to: None, ..tx }.as_if_signed()).unwrap().to, &[] as &[u8]);
        assert_eq!(unhex::<20>("0x4200000000000000000000000000000000000015"), Some(L1_BLOCK));
    }
}
