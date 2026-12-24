//! What is read of a block's header: where it stands, and what it commits to.

use shard_base::header::Header;
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub struct Block {
    pub number: u64,
    pub hash: [u8; 32],
    pub parent: [u8; 32],
    /// The root of the state after the block: every account and slot is checked against it.
    pub state_root: [u8; 32],
    /// Keccak-256 of the block's access list (EIP-7928), on a chain past the fork that added it: the field after
    /// the requests hash.
    pub bal_hash: Option<[u8; 32]>,
    pub time: u64,
    pub gas_used: u64,
    /// Wei a unit of gas (the header's field after the nonce; 0: a header from before the field, or not known).
    pub base_fee: u64,
    /// How many fields the header has (15 before any fork added one).
    pub fields: usize,
    /// The header as it came, its hash checked by whoever read it: what a call run in the block can ask for is in it. Empty: not
    /// held (a block known from the ring or the snapshot).
    pub raw: Arc<Vec<u8>>,
}

pub fn read(raw: &[u8]) -> Option<Block> {
    let h = Header::read(raw)?;
    let word = |i: usize| -> Option<[u8; 32]> { h.fields.get(i)?.bytes()?.try_into().ok() };
    Some(Block { number: h.number()?, hash: h.hash(), parent: h.parent(), state_root: word(3)?, bal_hash: word(21), time: h.time()?, gas_used: h.gas_used()?, base_fee: h.fields.get(15).and_then(|f| f.uint()).unwrap_or(0), fields: h.fields.len(), raw: Arc::new(h.raw.to_vec()) })
}
