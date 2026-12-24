//! The header of an OP Stack block, made again from what its sequencer signed.
//!
//! That is the block's payload: nearly every field of the header, the transactions themselves where the header has their root,
//! and the block's hash. Written as a header is written they hash to that hash; or this is a block of a form that is not known
//! here (a fork that added a field), and then its header is asked for, as that of any other chain is.
//!
//! So the header is here as soon as the block is: with the bloom of its logs, which says of most contracts that they logged
//! nothing in it, and the root of its receipts, which what others say of the block can be held to ([`crate::receipts`]).

use crate::gloas::{ordered_root, EMPTY_OMMERS};
use sha2::{Digest, Sha256};
use shard_base::keccak::keccak256;
use shard_base::rlp;
use shard_opp2p::block::Block;

/// The fixed part of a payload that says the root of the withdrawals contract's storage (Isthmus): that far at the least.
const ISTHMUS: usize = 560;

/// The block's time in whole seconds, as its header has it. (On Base the payload says milliseconds, since Denim.)
pub fn seconds(b: &Block) -> u64 {
    if b.timestamp > 100_000_000_000 { b.timestamp / 1000 } else { b.timestamp }
}

/// The header of the block `b`, read from a message (`plain`: with snappy undone), as its hash covers it. None: what is made
/// here does not hash to what was signed.
pub fn header(plain: &[u8], b: &Block) -> Option<Vec<u8>> {
    let fixed = b.fixed as usize;
    if fixed < ISTHMUS {
        return None;
    }
    // (a signature, the root of the beacon chain's block that this one stands on, the payload)
    let (beacon, p) = plain.get(65..)?.split_at_checked(32)?;
    let at = |i: usize| Some(u32::from_le_bytes(p.get(i..i + 4)?.try_into().ok()?) as usize);
    let number = |i: usize| Some(u64::from_le_bytes(p.get(i..i + 8)?.try_into().ok()?));
    let mut f = Vec::with_capacity(700);
    rlp::put_bytes(&b.parent, &mut f);
    rlp::put_bytes(&EMPTY_OMMERS, &mut f);
    rlp::put_bytes(p.get(32..52)?, &mut f); // who is paid
    rlp::put_bytes(&b.state_root, &mut f);
    rlp::put_bytes(&ordered_root(b.txs.iter().copied())?, &mut f);
    rlp::put_bytes(&b.receipts_root, &mut f);
    rlp::put_bytes(p.get(116..372)?, &mut f); // the bloom
    rlp::put_num(0, &mut f); // difficulty
    for n in [b.number, number(412)?, b.gas_used, seconds(b)] {
        rlp::put_num(n, &mut f);
    }
    rlp::put_bytes(p.get(fixed..at(504)?)?, &mut f); // extra data
    rlp::put_bytes(p.get(372..404)?, &mut f); // what PREVRANDAO says
    rlp::put_bytes(&[0; 8], &mut f);
    let mut fee: [u8; 32] = p.get(440..472)?.try_into().ok()?;
    fee.reverse();
    rlp::put_bytes(&fee[fee.iter().take_while(|b| **b == 0).count()..], &mut f);
    rlp::put_bytes(p.get(528..560)?, &mut f); // the withdrawals contract's storage root
    rlp::put_num(number(512)?, &mut f);
    rlp::put_num(number(520)?, &mut f);
    rlp::put_bytes(beacon, &mut f);
    rlp::put_bytes(&Sha256::digest([]), &mut f); // its requests to the layer below: none
    let mut out = Vec::with_capacity(f.len() + 4);
    rlp::put_list(&f, &mut out);
    (keccak256(&out) == b.hash).then_some(out)
}

#[cfg(test)]
pub mod testing {
    use crate::gossip;
    use crate::heads::Said;

    pub const TOPIC: &[u8] = b"/optimism/8453/3/blocks";

    /// Two blocks of Base, of 2026-12-24, as they were gossiped, and their receipts as a node of its network gave them.
    pub fn raw(number: u64) -> (&'static [u8], &'static [u8]) {
        match number {
            74_720_634 => (&include_bytes!("../tests/base/74720634.message")[..], &include_bytes!("../tests/base/74720634.receipts")[..]),
            74_720_961 => (&include_bytes!("../tests/base/74720961.message")[..], &include_bytes!("../tests/base/74720961.receipts")[..]),
            _ => unreachable!(),
        }
    }

    pub fn base(number: u64) -> (Said, &'static [u8]) {
        let (message, receipts) = raw(number);
        (gossip::read(TOPIC, message, &gossip::chain_of("base").unwrap(), 9, 1 << 20).unwrap().unwrap(), receipts)
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{base, raw, TOPIC};
    use super::*;
    use shard_opp2p::block;

    /// The header of a real block, made of what was gossiped, hashes to the block's hash. One changed byte that the signature
    /// covers and nothing else here looks at, and there is none.
    #[test]
    fn a_header_is_made_again_from_the_message_that_was_signed() {
        for number in [74_720_634, 74_720_961] {
            let said = base(number).0;
            let b = crate::chain::read(said.header.as_ref().unwrap()).unwrap();
            assert_eq!((b.number, b.hash, Some(b.parent), Some(b.state_root), b.time, b.fields), (number, said.hash, said.parent, said.state_root, said.time, 21));
            let mut plain = snap::raw::Decoder::new().decompress_vec(raw(number).0).unwrap();
            let of = |plain: &[u8]| block::parse(plain, block::topic_version(TOPIC).unwrap()).and_then(|b| header(plain, &b));
            assert_eq!(of(&plain).as_ref(), said.header.as_deref());
            // (the parent beacon block's root, whoever is paid, the bloom, the base fee)
            for at in [65, 97 + 32, 97 + 116, 97 + 440] {
                plain[at] ^= 1;
                assert_eq!(of(&plain), None, "the byte at {at}");
                plain[at] ^= 1;
            }
        }
    }
}
