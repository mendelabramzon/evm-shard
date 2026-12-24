//! Which of Polygon's blocks is its newest, and which are final, by the signatures of those who say so.
//!
//! Polygon PoS is two chains. Bor is the one with the contracts: a block every 1.5 s, sealed by one producer whose turn lasts a
//! span of 6,400 blocks ([`sealer`]). Heimdall is the one that says whose turn it is and which of Bor's blocks are final (a
//! milestone, every few seconds): a chain of its own (CometBFT), each block of it signed by some hundred validators, each
//! weighing as much as its stake.
//!
//! A [`Light`] of Heimdall holds one thing on trust: a header of it, by its height and hash, no older than the time in which
//! a validator can take its stake away ([`LOCKED`]). From there on all else is proved. The header names the set of
//! validators; two thirds of their stake signed the next header that is taken; and that one's root of everything Heimdall
//! keeps proves the [`Span`]s and the [`Milestone`]s, whoever hands them over.
//!
//! What such signatures are worth: whoever has two thirds of the stake can say anything, and Heimdall (0.14.4) has no rule
//! that takes a stake for a false vote. A block that only its producer has sealed is worth the word of that one producer.
//!
//! No clock, no network and no file here: bytes in, what they prove out.

mod light;
mod pb;
mod seal;
mod spans;
mod store;

pub use light::{Header, Light, Wrong};
pub use seal::sealer;
pub use spans::{count_key, last_span_key, milestone_key, number, span_key, Milestone, Span, Spans};

pub type Root = [u8; 32];

/// Heimdall's name for the chain that goes with Polygon's mainnet, and Bor's number as Heimdall writes it.
pub const CHAIN: &str = "heimdallv2-137";
pub const BOR: &str = "137";

/// How old a header that is held on trust may be, in seconds. A validator that leaves gets its stake back 80 checkpoints later
/// (`withdrawalDelay` of the StakeManager on Ethereum, read on 2026-12-24), and has nothing to lose from then on. A thousand
/// checkpoints took 960 s each: 80 of them are 21 hours.
pub const LOCKED: u64 = 18 * 3600;

/// SHA-256 of some pieces of bytes, one after another.
pub(crate) fn sha(parts: &[&[u8]]) -> Root {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    parts.iter().for_each(|p| h.update(p));
    h.finalize().into()
}

/// The curve's tables, made once.
pub(crate) fn secp() -> &'static secp256k1::Secp256k1<secp256k1::VerifyOnly> {
    static CTX: std::sync::OnceLock<secp256k1::Secp256k1<secp256k1::VerifyOnly>> = std::sync::OnceLock::new();
    CTX.get_or_init(secp256k1::Secp256k1::verification_only)
}

/// The account a public key (its 64 bytes) is.
pub(crate) fn account(key: &secp256k1::PublicKey) -> [u8; 20] {
    shard_base::keccak::keccak256(&key.serialize_uncompressed()[1..])[12..].try_into().unwrap()
}
