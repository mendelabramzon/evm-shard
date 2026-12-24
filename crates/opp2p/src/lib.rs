//! A peer of an OP Stack chain's network (Base, OP Mainnet, Unichain, ..): every block as the sequencer gossips it, signed,
//! with the root of the state after it.
//!
//! libp2p, as much of it as a listener needs: TCP, multistream-select, Noise (XX, X25519, ChaCha20-Poly1305,
//! SHA-256) with a secp256k1 identity, yamux, gossipsub (subscribe, graft, IHAVE -> IWANT; nothing of its own is published,
//! and what is passed on is its owner's to say), identify and ping answered. Both ways: a peer is dialled, or calls. The
//! blocks: snappy, a sequencer's signature, SSZ.
//!
//! Its peers are found by node discovery v5 (`discv5`): the chain's bootstrap nodes serve discovery only, and the DHT
//! names the nodes that gossip.

pub mod block;
pub mod discv5;
pub mod noise;
pub mod peer;
pub mod wire;

/// Bytes nobody can guess, from the system, by a file that is opened once: opened for each handshake it could fail while every
/// descriptor is in use, and that would end the process at a stranger's call.
pub(crate) fn random<const N: usize>() -> [u8; N] {
    use std::io::Read;
    static FILE: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();
    let mut file = FILE.get_or_init(|| std::fs::File::open("/dev/urandom").expect("/dev/urandom"));
    let mut b = [0u8; N];
    file.read_exact(&mut b).expect("/dev/urandom");
    b
}
