//! A block's header as an execution client's chain carries it, read in place.
//!
//! An RLP list: parent hash, uncles hash, coinbase, state root, transactions root, receipts root, bloom, difficulty,
//! number, gas limit, gas used, time, extra, mix digest, nonce -- then what forks added, in order: base fee,
//! withdrawals root, blob gas used, excess blob gas, parent beacon root, requests hash, and since Amsterdam the hash
//! of the block's access list. Its hash is the block's.

use crate::keccak::keccak256;
use crate::rlp;

pub struct Header<'a> {
    /// The header as it came (what its hash covers).
    pub raw: &'a [u8],
    pub fields: Vec<rlp::Item<'a>>,
}

impl<'a> Header<'a> {
    /// `raw`, if it is a header: a list of fifteen items at the least, those every chain has of the sizes they have.
    pub fn read(raw: &'a [u8]) -> Option<Header<'a>> {
        let (list, _) = rlp::item(raw)?;
        if !list.list {
            return None;
        }
        let (mut f, mut fields) = (list.body, Vec::with_capacity(24));
        while !f.is_empty() && fields.len() < 32 {
            fields.push(rlp::take(&mut f)?);
        }
        let sized = |i: usize, n: usize| fields[i].bytes().is_some_and(|b| b.len() == n);
        if fields.len() < 15 || !sized(0, 32) || !sized(2, 20) || !sized(3, 32) || !sized(4, 32) || !sized(6, 256) {
            return None;
        }
        Some(Header { raw: list.raw, fields })
    }

    pub fn hash(&self) -> [u8; 32] {
        keccak256(self.raw)
    }

    pub fn parent(&self) -> [u8; 32] {
        self.fields[0].body.try_into().unwrap()
    }

    /// The field at `i`, if it is 32 bytes (a root, a hash).
    pub fn word(&self, i: usize) -> Option<[u8; 32]> {
        self.fields.get(i)?.bytes()?.try_into().ok()
    }

    pub fn number(&self) -> Option<u64> {
        self.fields[8].uint()
    }

    pub fn gas_used(&self) -> Option<u64> {
        self.fields[10].uint()
    }

    /// Seconds.
    pub fn time(&self) -> Option<u64> {
        self.fields[11].uint()
    }
}

/// The items of a `[request-id, [item..]]` answer (`BlockHeaders`), each as it came.
pub fn answer_items(msg: &[u8]) -> Option<Vec<&[u8]>> {
    first_items(msg, usize::MAX)
}

/// The first of them, so many at the most: what comes after these is not looked at. (An item may be a byte long, and what is
/// kept of each is sixteen: of an answer that may be large no more are read than were asked for.)
pub fn first_items(msg: &[u8], most: usize) -> Option<Vec<&[u8]>> {
    let (outer, _) = rlp::item(msg)?;
    let mut f = outer.list.then_some(outer.body)?;
    rlp::take(&mut f)?.uint()?;
    let items = rlp::take(&mut f)?;
    let (mut r, mut out) = (items.list.then_some(items.body)?, Vec::new());
    while !r.is_empty() && out.len() < most {
        out.push(rlp::take(&mut r)?.raw);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_is_its_fields_and_its_hash() {
        let (mut items, mut raw) = (Vec::new(), Vec::new());
        rlp::put_bytes(&[0x11; 32], &mut items); // parent
        rlp::put_bytes(&[0x22; 32], &mut items);
        rlp::put_bytes(&[0x33; 20], &mut items);
        rlp::put_bytes(&[0x44; 32], &mut items); // state root
        rlp::put_bytes(&[0x55; 32], &mut items);
        rlp::put_bytes(&[0x66; 32], &mut items);
        rlp::put_bytes(&[0u8; 256], &mut items);
        rlp::put_num(0, &mut items);
        rlp::put_num(26_643_443, &mut items); // number
        rlp::put_num(60_000_000, &mut items);
        rlp::put_num(21_000, &mut items); // gas used
        rlp::put_num(1_797_500_000, &mut items); // time
        rlp::put_bytes(b"extra", &mut items);
        rlp::put_bytes(&[0x77; 32], &mut items);
        rlp::put_bytes(&[0u8; 8], &mut items);
        rlp::put_list(&items, &mut raw);
        let h = Header::read(&raw).unwrap();
        assert_eq!((h.fields.len(), h.number(), h.time(), h.gas_used()), (15, Some(26_643_443), Some(1_797_500_000), Some(21_000)));
        assert_eq!((h.parent(), h.word(3), h.word(21), h.hash()), ([0x11; 32], Some([0x44; 32]), None, keccak256(&raw)));
        assert!(Header::read(&raw[..raw.len() - 1]).is_none() && Header::read(&[0xc0]).is_none() && Header::read(&[0x80]).is_none());
        // an answer of two headers
        let (mut two, mut ans, mut msg) = (raw.clone(), Vec::new(), Vec::new());
        two.extend_from_slice(&raw);
        rlp::put_num(9, &mut ans);
        rlp::put_list(&two, &mut ans);
        rlp::put_list(&ans, &mut msg);
        assert_eq!(answer_items(&msg), Some(vec![&raw[..], &raw[..]]));
        assert_eq!([0, 1, 2, 3].map(|n| first_items(&msg, n).map(|x| x.len())), [Some(0), Some(1), Some(2), Some(2)]);
    }
}
