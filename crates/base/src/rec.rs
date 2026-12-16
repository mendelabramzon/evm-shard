//! The kinds of record on a ring: those of cochain's that evm-shard reads, and evm-shard's own.
//!
//! Every record has the ring's header (`kind`, `src`, `seq`, `ts_ns`: see [`crate::ring`]); what follows depends on the
//! kind. evm-shard's kinds begin at 32, clear of cochain's (0-5 its listeners', 16-20 its market tape's).

/// Padding at the end of a lap. Never handed to a reader.
pub const PAD: u16 = 0;

/// cochain's: a transaction of an EVM chain as it travels -- [`EVM_TX_HEAD`] bytes of header (`chain` u64 LE, `stage`
/// u8, seven bytes of block number), then the raw transaction.
pub const EVM_TX: u16 = 2;
pub const EVM_TX_HEAD: usize = 16;
/// The `stage` of a transaction heard pending.
pub const STAGE_PENDING: u8 = 1;

/// cochain's: a message of a network's gossip, raw -- [`GOSSIP_HEAD`] bytes of header (`net` u64 LE, `topic` u16 LE,
/// `enc` u8, five bytes zero, `slot` u64 LE), then the message's data.
pub const GOSSIP: u16 = 4;
pub const GOSSIP_HEAD: usize = 24;
/// The data with its compression undone.
pub const ENC_PLAIN: u8 = 0;
/// The data as the network carried it: snappy's block format.
pub const ENC_NATIVE_SNAPPY: u8 = 1;

/// A [`GOSSIP`] record's parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gossip<'a> {
    pub net: u64,
    pub topic: u16,
    pub enc: u8,
    pub slot: u64,
    pub data: &'a [u8],
}

pub fn read_gossip(payload: &[u8]) -> Option<Gossip<'_>> {
    let h = payload.get(..GOSSIP_HEAD)?;
    Some(Gossip {
        net: u64::from_le_bytes(h[..8].try_into().ok()?),
        topic: u16::from_le_bytes(h[8..10].try_into().ok()?),
        enc: h[10],
        slot: u64::from_le_bytes(h[16..24].try_into().ok()?),
        data: &payload[GOSSIP_HEAD..],
    })
}

/// The header of a [`GOSSIP`] record.
pub fn gossip_head(net: u64, topic: u16, enc: u8, slot: u64) -> [u8; GOSSIP_HEAD] {
    let mut h = [0u8; GOSSIP_HEAD];
    h[..8].copy_from_slice(&net.to_le_bytes());
    h[8..10].copy_from_slice(&topic.to_le_bytes());
    h[10] = enc;
    h[16..].copy_from_slice(&slot.to_le_bytes());
    h
}
