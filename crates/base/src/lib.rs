//! What everything else in evm-shard stands on.
//!
//! * [`keccak`], [`rlp`], [`put`], [`json`], [`b64`]: Keccak-256, RLP and JSON read in place, hex, base64.
//! * [`lanes`]: Keccak-256 of numbers, four side by side.
//! * [`header`]: a block header's fields.
//! * [`ring`], [`rec`]: the shared-memory ring and the kinds of record on one. The format is cochain's, bit for bit:
//!   evm-shard reads cochain's rings with it (the consensus layer's gossip, the pending transactions) and writes its
//!   own, which cochain -- or anything else -- reads the same way.
//!
//! `b64`, `json`, `keccak`, `put`, `ring` and `rlp` are cochain's own files, copied (each says from where): evm-shard is built alone.

pub mod b64;
pub mod header;
pub mod json;
pub mod keccak;
pub mod lanes;
pub mod put;
pub mod rec;
pub mod ring;
pub mod rlp;

/// The wall clock in nanoseconds since 1970.
pub fn now_ns() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0)
}
