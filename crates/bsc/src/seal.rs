//! The maker's signature on a header.

use crate::{secp, Extra, Wrong, CHAIN};
use shard_base::header::Header;
use shard_base::keccak::keccak256;
use shard_base::rlp;

/// What `uncles` is in every header: the hash of an empty list. And the root of no withdrawals.
const NO_UNCLES: [u8; 32] = [
    0x1d, 0xcc, 0x4d, 0xe8, 0xde, 0xc7, 0x5d, 0x7a, 0xab, 0x85, 0xb5, 0x67, 0xb6, 0xcc, 0xd4, 0x1a, 0xd3, 0x12, 0x45, 0x1b, 0x94, 0x8a, 0x74, 0x13, 0xf0, 0xa1, 0x42, 0xfd, 0x40, 0xd4, 0x93, 0x47,
];
const NO_WITHDRAWALS: [u8; 32] = [
    0x56, 0xe8, 0x1f, 0x17, 0x1b, 0xcc, 0x55, 0xa6, 0xff, 0x83, 0x45, 0xe6, 0x92, 0xc0, 0xf8, 0x6e, 0x5b, 0x48, 0xe0, 0x1b, 0x99, 0x6c, 0xad, 0xc0, 0x01, 0x62, 0x2f, 0xb5, 0xe3, 0x63, 0xb4, 0x21,
];
/// The fields of a header now: the last is the hash of the requests (Prague's). Two that are to come after it one day (the hash of the
/// block's access list, the slot's number) are not covered by the seal: anybody could add them to a sealed header, and it would be
/// another block's.
const FIELDS: usize = 21;

/// When a block was made, in milliseconds: what is beyond the whole seconds stands in the mix digest, which has no other use here.
pub fn time(h: &Header) -> Option<u64> {
    let (rest, ms) = h.fields.get(13)?.bytes()?.split_last_chunk::<2>()?;
    let ms = u16::from_be_bytes(*ms) as u64;
    if rest.len() != 30 || rest.iter().any(|b| *b != 0) || ms >= 1000 {
        return None;
    }
    h.time()?.checked_mul(1000)?.checked_add(ms)
}

/// Who made a header: the account that it names as such, and that sealed it -- the last 65 bytes of `extraData` are its signature
/// over the hash of all else. Whether that account may make this block is for the validators to say ([`crate::Set::may`]).
///
/// Refused is what every node of the chain refuses on sight: fields that the seal does not cover, uncles, withdrawals, more gas used
/// than there is, a time that does not read. And a signature written in the other of its two ways, which no validator's node writes:
/// it would give the same block a second hash.
pub fn sealer(h: &Header) -> Result<[u8; 20], Wrong> {
    if h.fields.len() != FIELDS {
        return Err(Wrong::Refused("not the fields of a header of BNB Smart Chain's"));
    }
    if h.word(1) != Some(NO_UNCLES) || h.word(16) != Some(NO_WITHDRAWALS) || h.word(19) != Some([0; 32]) || h.word(20).is_none() {
        return Err(Wrong::Refused("uncles, withdrawals, or a beacon chain"));
    }
    if h.gas_used().zip(h.fields[9].uint()).is_none_or(|(used, limit)| used > limit) {
        return Err(Wrong::Refused("more gas used than there is"));
    }
    if time(h).is_none() {
        return Err(Wrong::Refused("a time that does not read"));
    }
    let seal = Extra::of(h)?.seal;
    let extra = h.fields[12].body;
    let mut fields = Vec::with_capacity(h.raw.len() + 8);
    rlp::put_num(CHAIN, &mut fields);
    for (i, f) in h.fields.iter().enumerate() {
        match i {
            12 => rlp::put_bytes(&extra[..extra.len() - seal.len()], &mut fields),
            _ => fields.extend(f.raw),
        }
    }
    let mut signed = Vec::with_capacity(fields.len() + 4);
    rlp::put_list(&fields, &mut signed);
    use secp256k1::ecdsa::{RecoverableSignature, RecoveryId};
    let none = Wrong::Refused("no signature where the seal is");
    let signature = RecoveryId::from_i32(seal[64] as i32).and_then(|id| RecoverableSignature::from_compact(&seal[..64], id)).map_err(|_| none.clone())?;
    let (plain, mut low) = (signature.to_standard(), signature.to_standard());
    low.normalize_s();
    if seal[64] > 1 || plain != low {
        return Err(Wrong::Refused("a seal written in another way than the validators' own nodes write it"));
    }
    let key = secp().recover_ecdsa(&secp256k1::Message::from_digest(keccak256(&signed)), &signature).map_err(|_| none)?;
    let who: [u8; 20] = keccak256(&key.serialize_uncompressed()[1..])[12..].try_into().unwrap();
    if h.fields[2].body != who {
        return Err(Wrong::Refused("sealed by another account than the one it names as its maker"));
    }
    Ok(who)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Headers of the chain's, of 2026-12-24: three blocks in a row at the beginning of two epochs, and the last block of each that the
    /// validators of the epoch before judge, with the first that the new ones do.
    macro_rules! header {
        ($n:literal) => {
            include_bytes!(concat!("../tests/data/header-", $n, ".rlp"))
        };
    }
    pub const FIRST: [&[u8]; 5] = [header!("141227000"), header!("141227001"), header!("141227002"), header!("141227087"), header!("141227088")];
    pub const SECOND: [&[u8]; 5] = [header!("141228000"), header!("141228001"), header!("141228002"), header!("141228087"), header!("141228088")];

    /// A header with the byte at `at` of its field `field` changed.
    pub fn changed(raw: &[u8], field: usize, at: usize) -> Vec<u8> {
        let h = Header::read(raw).unwrap();
        let at = h.fields[field].body.as_ptr() as usize + at - raw.as_ptr() as usize;
        let mut new = raw.to_vec();
        new[at] ^= 1;
        new
    }

    #[test]
    fn a_seal_is_its_makers_and_no_more_so_when_any_part_of_the_header_is_another() {
        for raw in FIRST.iter().chain(&SECOND) {
            let h = Header::read(raw).unwrap();
            assert_eq!(sealer(&h).unwrap(), h.fields[2].body, "{:?}", h.number());
        }
        let raw = FIRST[1];
        let h = Header::read(raw).unwrap();
        let who = sealer(&h).unwrap();
        // one byte changed, in the middle of every field: the header does not read, or is refused
        for (i, f) in h.fields.iter().enumerate().filter(|(_, f)| !f.body.is_empty()) {
            let raw = changed(raw, i, f.body.len() / 2);
            assert!(!Header::read(&raw).is_some_and(|h| sealer(&h).is_ok()), "field {i}");
        }
        // so with every byte of the seal itself, and of all that it stands behind
        let long = h.fields[12].body.len();
        for at in 0..long {
            assert!(sealer(&Header::read(&changed(raw, 12, at)).unwrap()).is_err(), "byte {at} of {long}");
        }
        assert_eq!(who[..4], [0xd3, 0xb0, 0xd8, 0x38]);
    }

    #[test]
    fn a_field_that_the_seal_does_not_cover_is_refused() {
        // with it the header would have another hash, and the same seal
        let h = Header::read(FIRST[1]).unwrap();
        let mut fields: Vec<u8> = h.fields.iter().flat_map(|f| f.raw.to_vec()).collect();
        rlp::put_bytes(&[7; 32], &mut fields);
        let mut raw = Vec::new();
        rlp::put_list(&fields, &mut raw);
        let more = Header::read(&raw).unwrap();
        assert!(more.fields.len() == 22 && sealer(&more) == Err(Wrong::Refused("not the fields of a header of BNB Smart Chain's")));
    }

    #[test]
    fn a_seal_written_the_other_way_is_refused_though_it_is_the_same_makers() {
        let raw = FIRST[1];
        let h = Header::read(raw).unwrap();
        let at = h.fields[12].body.as_ptr() as usize + h.fields[12].body.len() - 65 - raw.as_ptr() as usize;
        // s -> n - s, and the other parity
        let mut new = raw.to_vec();
        let s = secp256k1::SecretKey::from_slice(&new[at + 32..at + 64]).unwrap().negate();
        new[at + 32..at + 64].copy_from_slice(&s.secret_bytes());
        new[at + 64] ^= 1;
        assert!(matches!(sealer(&Header::read(&new).unwrap()), Err(Wrong::Refused(why)) if why.contains("another way")));
    }

    #[test]
    fn a_blocks_time_is_said_to_the_millisecond() {
        let times: Vec<u64> = FIRST.iter().map(|r| time(&Header::read(r).unwrap()).unwrap()).collect();
        assert_eq!(times, [1_798_119_961_800, 1_798_119_962_250, 1_798_119_962_700, 1_798_120_000_950, 1_798_120_001_400]);
        // a mix digest that is no number of milliseconds
        let h = Header::read(FIRST[0]).unwrap();
        assert_eq!(h.fields[13].body[30..], 800u16.to_be_bytes());
        assert!(time(&Header::read(&changed(FIRST[0], 13, 3)).unwrap()).is_none());
    }
}
