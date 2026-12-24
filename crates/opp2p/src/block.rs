// From cochain at 815eec8 (crates/opp2p/src/block.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
//! An OP Stack block as its sequencer gossips it on `/optimism/<chain>/<version>/blocks`: the message's data is
//! snappy-compressed (block form); undone, it is a 65-byte signature and then the payload in SSZ -- from version 2 on
//! (Ecotone) after the parent beacon block's root. The payload's fixed part grows with the forks (508 bytes, 512 with
//! withdrawals, 528 with blob gas, 560 with a withdrawals root ...); its first variable field's offset says how long it
//! is, so a fork that adds fields at the end still reads.
//!
//! The signature is the sequencer's (secp256k1, recoverable) over keccak256(32 zero bytes || the chain id || keccak256
//! of everything after it): `signer` recovers who signed, to be pinned.

use shard_base::keccak::keccak256;
use secp256k1::ecdsa::{RecoverableSignature, RecoveryId};
use secp256k1::{Message, Secp256k1};

#[derive(Debug)]
pub struct Block<'a> {
    pub number: u64,
    pub timestamp: u64,
    pub hash: [u8; 32],
    pub parent: [u8; 32],
    /// The root of the state after it: signed with the rest, so that a proof of any slot can be held to it.
    pub state_root: [u8; 32],
    /// the root of its receipts (what a peer's `Receipts` are checked against)
    pub receipts_root: [u8; 32],
    pub gas_used: u64,
    /// The payload's fixed part, in bytes: which fork's layout it is.
    pub fixed: u32,
    /// Each transaction's canonical bytes.
    pub txs: Vec<&'a [u8]>,
}

/// The version in a blocks topic's name: `/optimism/8453/3/blocks` -> 3.
pub fn topic_version(topic: &[u8]) -> Option<u32> {
    let t = std::str::from_utf8(topic).ok()?;
    let mut parts = t.strip_prefix("/optimism/")?.strip_suffix("/blocks")?.split('/');
    let (_chain, v) = (parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    v.parse().ok()
}

fn u32_at(p: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(p.get(i..i + 4)?.try_into().ok()?))
}

fn u64_at(p: &[u8], i: usize) -> Option<u64> {
    Some(u64::from_le_bytes(p.get(i..i + 8)?.try_into().ok()?))
}

/// A message's data with snappy undone: the block it carries.
pub fn parse(plain: &[u8], version: u32) -> Option<Block<'_>> {
    let body = plain.get(65..)?;
    parse_payload(if version >= 2 { body.get(32..)? } else { body })
}

/// An execution payload in SSZ.
pub fn parse_payload(p: &[u8]) -> Option<Block<'_>> {
    let fixed = u32_at(p, 436)? as usize; // extra_data's offset: the fixed part's length
    if !(508..=4096).contains(&fixed) || fixed > p.len() {
        return None;
    }
    let txs_at = u32_at(p, 504)? as usize;
    // from 512 bytes on, the withdrawals' offset follows: the transactions end where they begin
    let end = if fixed >= 512 { u32_at(p, 508)? as usize } else { p.len() };
    if !(fixed <= txs_at && txs_at <= end && end <= p.len()) || txs_at - fixed > 32 {
        return None; // (extra_data is 32 bytes at the most)
    }
    let list = &p[txs_at..end];
    let mut txs = Vec::new();
    if !list.is_empty() {
        let first = u32_at(list, 0)? as usize;
        if first == 0 || first % 4 != 0 || first > list.len() {
            return None;
        }
        let n = first / 4;
        let mut at = first;
        for i in 0..n {
            let next = if i + 1 < n { u32_at(list, 4 * (i + 1))? as usize } else { list.len() };
            if next < at || next > list.len() {
                return None;
            }
            txs.push(&list[at..next]);
            at = next;
        }
    }
    Some(Block {
        number: u64_at(p, 404)?,
        timestamp: u64_at(p, 428)?,
        hash: p.get(472..504)?.try_into().ok()?,
        parent: p.get(..32)?.try_into().ok()?,
        state_root: p.get(52..84)?.try_into().ok()?,
        receipts_root: p.get(84..116)?.try_into().ok()?,
        gas_used: u64_at(p, 420)?,
        fixed: fixed as u32,
        txs,
    })
}

/// Whether a message's data, snappy undone, is written as the sequencer writes it and the network's nodes pass it on: the layout is
/// that of the topic's version, the recovery id 0 or 1, and `s` the lower of the two that a signature can have. (What is written
/// otherwise can be the same block, as signed as ever: but their nodes hold it against whoever sends it.)
pub fn usual(plain: &[u8], version: u32) -> bool {
    let fixed = plain.get(if version >= 2 { 97.. } else { 65.. }).and_then(|p| u32_at(p, 436));
    let layout = match version {
        0 => fixed == Some(508),
        1 => fixed == Some(512),
        2 => fixed == Some(528),
        3 => fixed == Some(560),
        _ => fixed > Some(560),
    };
    let Some(Ok(sig)) = plain.get(..64).map(secp256k1::ecdsa::Signature::from_compact) else { return false };
    let mut low = sig;
    low.normalize_s();
    layout && plain[64] < 2 && low == sig
}

/// Who signed a message's block (its address), the signature recovered over the OP Stack's block-signing hash.
pub fn signer(plain: &[u8], chain: u64) -> Option<[u8; 20]> {
    let (sig, body) = (plain.get(..65)?, plain.get(65..)?);
    let mut input = [0u8; 96];
    input[56..64].copy_from_slice(&chain.to_be_bytes());
    input[64..].copy_from_slice(&keccak256(body));
    let hash = keccak256(&input);
    let v = match sig[64] {
        0 | 1 => sig[64] as i32,
        27 | 28 => sig[64] as i32 - 27,
        _ => return None,
    };
    let rs = RecoverableSignature::from_compact(&sig[..64], RecoveryId::from_i32(v).ok()?).ok()?;
    let pk = Secp256k1::verification_only().recover_ecdsa(&Message::from_digest(hash), &rs).ok()?;
    keccak256(&pk.serialize_uncompressed()[1..])[12..].try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use secp256k1::SecretKey;

    /// A payload in SSZ with the fixed part `fixed` bytes long and these transactions.
    fn payload(fixed: usize, number: u64, txs: &[&[u8]]) -> Vec<u8> {
        let mut p = vec![0u8; fixed];
        p[..32].copy_from_slice(&[7u8; 32]);
        p[404..412].copy_from_slice(&number.to_le_bytes());
        p[420..428].copy_from_slice(&21_000u64.to_le_bytes());
        p[428..436].copy_from_slice(&1_796_860_000u64.to_le_bytes());
        p[436..440].copy_from_slice(&(fixed as u32).to_le_bytes()); // extra_data: empty, at the end of the fixed part
        p[472..504].copy_from_slice(&[9u8; 32]);
        p[504..508].copy_from_slice(&(fixed as u32).to_le_bytes()); // the transactions right after
        let mut list = Vec::new();
        let mut at = 4 * txs.len();
        for t in txs {
            list.extend_from_slice(&(at as u32).to_le_bytes());
            at += t.len();
        }
        for t in txs {
            list.extend_from_slice(t);
        }
        if fixed >= 512 {
            let w = (fixed + list.len()) as u32; // the withdrawals: none, after the transactions
            p[508..512].copy_from_slice(&w.to_le_bytes());
        }
        p.extend(list);
        p
    }

    #[test]
    fn a_payload_reads_in_every_forks_layout() {
        let txs: [&[u8]; 3] = [b"\x02\xf8\x01", b"\xf8\x02\x03\x04", b"\x7e\x05"];
        for fixed in [508, 512, 528, 560, 600] {
            let p = payload(fixed, 68_360_713, &txs);
            let b = parse_payload(&p).unwrap();
            assert_eq!((b.number, b.timestamp, b.gas_used, b.fixed, b.hash, b.parent), (68_360_713, 1_796_860_000, 21_000, fixed as u32, [9u8; 32], [7u8; 32]));
            assert_eq!(b.txs, txs.to_vec(), "{fixed}");
        }
        // a block of no transaction
        assert!(parse_payload(&payload(560, 1, &[])).unwrap().txs.is_empty());
        // within a message: a signature first, and from version 2 on a beacon root
        let p = payload(560, 5, &txs);
        let mut v3 = vec![0u8; 65 + 32];
        v3.extend(&p);
        assert_eq!(parse(&v3, 3).unwrap().number, 5);
        let mut v1 = vec![0u8; 65];
        v1.extend(&payload(512, 6, &txs));
        assert_eq!(parse(&v1, 1).unwrap().number, 6);
        // what is not a payload
        let mut bad = p.clone();
        bad[436..440].copy_from_slice(&100u32.to_le_bytes());
        assert!(parse_payload(&bad).is_none());
        let mut bad = p.clone();
        let txs_at = u32::from_le_bytes(p[504..508].try_into().unwrap()) as usize;
        bad[txs_at..txs_at + 4].copy_from_slice(&3u32.to_le_bytes()); // an offset that is no multiple of four
        assert!(parse_payload(&bad).is_none());
        for n in [0, 100, 436, 507] {
            assert!(parse_payload(&p[..n]).is_none(), "cut at {n}");
        }
        assert_eq!(topic_version(b"/optimism/8453/3/blocks"), Some(3));
        assert_eq!(topic_version(b"/optimism/8453/blocks"), None);
        assert_eq!(topic_version(b"/eth2/blocks"), None);
    }

    #[test]
    fn the_signer_is_recovered() {
        let sk = SecretKey::from_slice(&[0x42; 32]).unwrap();
        let secp = Secp256k1::new();
        let addr: [u8; 20] = keccak256(&secp256k1::PublicKey::from_secret_key(&secp, &sk).serialize_uncompressed()[1..])[12..].try_into().unwrap();
        let body = payload(560, 9, &[b"\x02\x01"]);
        let mut input = [0u8; 96];
        input[56..64].copy_from_slice(&8453u64.to_be_bytes());
        input[64..].copy_from_slice(&keccak256(&body));
        let sig = secp.sign_ecdsa_recoverable(&Message::from_digest(keccak256(&input)), &sk);
        let (id, compact) = sig.serialize_compact();
        let mut msg = compact.to_vec();
        msg.push(id.to_i32() as u8);
        msg.extend(&body);
        assert_eq!(signer(&msg, 8453), Some(addr));
        assert_ne!(signer(&msg, 10), Some(addr), "another chain's hash");
        assert_eq!(signer(&msg[..40], 8453), None);
    }

    /// The same signature can be written in four ways, and one payload be sent under several topics: all of them read, and one is
    /// as the network writes it.
    #[test]
    fn a_block_has_one_usual_form_among_those_that_read() {
        let sk = SecretKey::from_slice(&[0x42; 32]).unwrap();
        for (version, fixed) in [(0u32, 508usize), (1, 512), (2, 528), (3, 560), (4, 600)] {
            let mut body = if version >= 2 { vec![5u8; 32] } else { Vec::new() };
            body.extend(payload(fixed, 9, &[b"\x02\x01"]));
            let mut input = [0u8; 96];
            input[56..64].copy_from_slice(&8453u64.to_be_bytes());
            input[64..].copy_from_slice(&keccak256(&body));
            let (id, compact) = Secp256k1::signing_only().sign_ecdsa_recoverable(&Message::from_digest(keccak256(&input)), &sk).serialize_compact();
            let form = |high: bool, v: u8| {
                let mut sig = compact;
                if high {
                    let s = SecretKey::from_slice(&sig[32..]).unwrap().negate();
                    sig[32..].copy_from_slice(&s.secret_bytes());
                }
                [&sig[..], &[v + (id.to_i32() as u8 ^ high as u8)], &body].concat()
            };
            let all = [form(false, 0), form(true, 0), form(false, 27), form(true, 27)];
            assert!(all.iter().all(|m| signer(m, 8453) == signer(&all[0], 8453) && signer(m, 8453).is_some() && parse(m, version).unwrap().number == 9));
            assert_eq!(all.each_ref().map(|m| usual(m, version)), [true, false, false, false], "{version}");
            let others: Vec<u32> = (0..8).filter(|v| (*v >= 2) == (version >= 2) && usual(&all[0], *v)).collect();
            assert_eq!(others, if version < 4 { vec![version] } else { vec![4, 5, 6, 7] });
            assert!((0..500).step_by(61).all(|n| !usual(&all[0][..n], version)), "cut short it is none");
        }
    }
}
