//! The producer's signature on a header of Bor's.

use shard_base::header::Header;
use shard_base::keccak::keccak256;
use shard_base::rlp;

/// What `uncles` is in every header of Bor's: the hash of an empty list.
const NO_UNCLES: [u8; 32] = [
    0x1d, 0xcc, 0x4d, 0xe8, 0xde, 0xc7, 0x5d, 0x7a, 0xab, 0x85, 0xb5, 0x67, 0xb6, 0xcc, 0xd4, 0x1a, 0xd3, 0x12, 0x45, 0x1b, 0x94, 0x8a, 0x74, 0x13, 0xf0, 0xa1, 0x42, 0xfd, 0x40, 0xd4, 0x93, 0x47,
];

/// Who sealed a header: the account whose signature -- the last 65 bytes of `extraData` -- is over the hash of the header without
/// them. Whether it was that one's turn is for the span to say ([`crate::Spans::of`]).
///
/// Refused is what every node of the chain refuses on sight: fields that the seal does not cover, uncles, a mix digest, more gas
/// used than there is, a signature written in the other of its two ways (it would give the same block a second hash).
pub fn sealer(h: &Header) -> Result<[u8; 20], &'static str> {
    // the fields of London's header, no others: a sixteenth field, the base fee, and nothing after it
    if h.fields.len() != 16 {
        return Err("not the fields of a header of Bor's");
    }
    let extra = h.fields[12].bytes().ok_or("no extraData")?;
    if extra.len() < 32 + 65 {
        return Err("no room for a seal in extraData");
    }
    if h.word(1) != Some(NO_UNCLES) || h.word(13) != Some([0; 32]) {
        return Err("uncles or a mix digest");
    }
    if h.gas_used().zip(h.fields[9].uint()).is_none_or(|(used, limit)| used > limit) {
        return Err("more gas used than there is");
    }
    let (rest, seal) = extra.split_at(extra.len() - 65);
    let mut fields = Vec::with_capacity(h.raw.len());
    for (i, f) in h.fields.iter().enumerate() {
        match i {
            12 => rlp::put_bytes(rest, &mut fields),
            _ => fields.extend(f.raw),
        }
    }
    let mut signed = Vec::with_capacity(fields.len() + 4);
    rlp::put_list(&fields, &mut signed);
    use secp256k1::ecdsa::{RecoverableSignature, RecoveryId};
    let signature = RecoveryId::from_i32(seal[64] as i32).and_then(|id| RecoverableSignature::from_compact(&seal[..64], id)).map_err(|_| "no signature where the seal is")?;
    let (plain, mut low) = (signature.to_standard(), signature.to_standard());
    low.normalize_s();
    if seal[64] > 1 || plain != low {
        return Err("a seal written in another way than the chain's");
    }
    let message = secp256k1::Message::from_digest(keccak256(&signed));
    crate::secp().recover_ecdsa(&message, &signature).map(|k| crate::account(&k)).map_err(|_| "a seal that is nobody's")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Three blocks of Polygon's in a row, of 2026-12-24.
    pub const HEADERS: [&[u8]; 3] = [include_bytes!("../tests/data/header-99599573.rlp"), include_bytes!("../tests/data/header-99599574.rlp"), include_bytes!("../tests/data/header-99599575.rlp")];
    /// The last of one producer's turn, and the first of the next one's.
    pub const TURN: [&[u8]; 2] = [include_bytes!("../tests/data/header-99605055.rlp"), include_bytes!("../tests/data/header-99605056.rlp")];
    pub const PRODUCER: [u8; 20] = [0x23, 0x3d, 0x59, 0x6e, 0x31, 0xed, 0x17, 0x0d, 0xa6, 0x02, 0x09, 0xfe, 0x57, 0x01, 0x80, 0x0c, 0x6b, 0x08, 0x6c, 0xb7];

    #[test]
    fn a_seal_is_its_producers_and_no_more_so_when_any_part_of_the_header_is_another() {
        for (i, raw) in HEADERS.iter().enumerate() {
            let h = Header::read(raw).unwrap();
            assert_eq!((h.number(), sealer(&h)), (Some(99_599_573 + i as u64), Ok(PRODUCER)));
            if i > 0 {
                assert_eq!(h.parent(), Header::read(HEADERS[i - 1]).unwrap().hash());
            }
        }
        // one byte changed, in the middle of every field: the header does not read, is refused, or is sealed by somebody else
        let h = Header::read(HEADERS[0]).unwrap();
        for (i, f) in h.fields.iter().enumerate() {
            if f.body.is_empty() {
                continue;
            }
            let at = f.body.as_ptr() as usize + f.body.len() / 2 - HEADERS[0].as_ptr() as usize;
            let mut raw = HEADERS[0].to_vec();
            raw[at] ^= 1;
            assert_ne!(Header::read(&raw).map(|h| sealer(&h)), Some(Ok(PRODUCER)), "field {i}");
        }
        // so with every byte of the seal itself
        let extra = h.fields[12].body;
        let seal = extra.as_ptr() as usize + extra.len() - 65 - HEADERS[0].as_ptr() as usize;
        for at in seal..seal + 65 {
            let mut raw = HEADERS[0].to_vec();
            raw[at] ^= 1;
            assert_ne!(sealer(&Header::read(&raw).unwrap()), Ok(PRODUCER), "byte {}", at - seal);
        }
    }

    #[test]
    fn a_seal_written_the_other_way_is_refused_though_it_is_the_same_producers() {
        use secp256k1::ecdsa::{RecoverableSignature, RecoveryId};
        let h = Header::read(HEADERS[0]).unwrap();
        let extra = h.fields[12].body;
        let at = extra.as_ptr() as usize + extra.len() - 65 - HEADERS[0].as_ptr() as usize;
        // s -> n - s, and the other parity: libsecp256k1 takes it, a node of the chain does not
        let mut raw = HEADERS[0].to_vec();
        let s = secp256k1::SecretKey::from_slice(&raw[at + 32..at + 64]).unwrap().negate();
        raw[at + 32..at + 64].copy_from_slice(&s.secret_bytes());
        raw[at + 64] ^= 1;
        assert!(RecoverableSignature::from_compact(&raw[at..at + 64], RecoveryId::from_i32(raw[at + 64] as i32).unwrap()).is_ok());
        assert_eq!(sealer(&Header::read(&raw).unwrap()), Err("a seal written in another way than the chain's"));
    }
}
